use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::config::schema::PromptConfig;

/// The silent-cd and silent-run channels are one file per shell session,
/// keyed by the `OMNIPTY_SESSION` value the app puts in each shell's
/// environment. A shared file would race: restoring a workspace with four
/// startup commands writes four targets at nearly the same instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Cd,
    Run,
}

impl Channel {
    fn dir_name(self) -> &'static str {
        match self {
            Channel::Cd => "cd",
            Channel::Run => "run",
        }
    }
}

/// `~/.cache/omnipty/<cd|run>/<session>` — where the generated shell handlers
/// look for their target, using `$OMNIPTY_SESSION`.
pub fn channel_path(channel: Channel, session: &str) -> Option<PathBuf> {
    Some(cache_dir()?.join(channel.dir_name()).join(session))
}

/// Hand a target to one shell session's widget. The file is consumed by the
/// handler that reads it, so nothing is left behind on the normal path.
pub fn write_channel(channel: Channel, session: &str, payload: &[u8]) -> bool {
    let Some(path) = channel_path(channel, session) else {
        return false;
    };
    let Some(dir) = path.parent() else {
        return false;
    };
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    std::fs::write(&path, payload).is_ok()
}

/// Remove channel files a previous instance left behind (a shell that was
/// killed between the write and the read). Anything older than a minute is
/// stale; a live handoff completes in milliseconds. Called once at launch.
pub fn clean_stale_channels() {
    let Some(cache) = cache_dir() else { return };
    let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    for channel in [Channel::Cd, Channel::Run] {
        let Ok(entries) = std::fs::read_dir(cache.join(channel.dir_name())) else {
            continue;
        };
        for entry in entries.flatten() {
            let stale = entry
                .metadata()
                .and_then(|m| m.modified())
                .map(|t| t < cutoff)
                .unwrap_or(true);
            if stale {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    // The pre-0.5 shared files, if an old shell left one.
    let _ = std::fs::remove_file(cache.join("cd_target"));
    let _ = std::fs::remove_file(cache.join("run_target"));
}

fn cache_dir() -> Option<PathBuf> {
    Some(crate::paths::cache_dir())
}

/// Where `setup` writes its scripts. Tests run side by side with different
/// configs, so each thread has a directory of its own: in a shared one, a
/// shell could start from the scripts another test had just written. (The
/// channels stay put, as the scripts look for them under `$HOME`.)
fn scripts_dir() -> Option<PathBuf> {
    #[cfg(test)]
    {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        thread_local! {
            static DIR: crate::paths::TempDir = crate::paths::TempDir::new(&format!(
                "shell-{}",
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
        }
        Some(DIR.with(|dir| dir.0.clone()))
    }
    #[cfg(not(test))]
    cache_dir()
}

/// Hand a path to a shell without putting it on the command line. Returns the
/// file's name, which is deliberately made of characters every shell leaves
/// alone, so the caller can embed it in a `$HOME/.cache/omnipty/edit/…`
/// reference that needs no quoting anywhere.
///
/// Unique per call: two panes opening files at once must not race, and the
/// consuming shell deletes the file as it reads it.
pub fn write_edit_target(path: &Path) -> Option<String> {
    use std::os::unix::ffi::OsStrExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);

    let dir = cache_dir()?.join("edit");
    std::fs::create_dir_all(&dir).ok()?;
    let name = format!(
        "{}-{}.path",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    );
    // Raw bytes, not a lossy string: a path is not required to be UTF-8.
    std::fs::write(dir.join(&name), path.as_os_str().as_bytes()).ok()?;
    Some(name)
}

#[derive(Default, Clone)]
pub struct ShellIntegration {
    pub env: HashMap<String, String>,
    /// Replacement argv for the shell, when injection needs different flags.
    pub args_override: Option<Vec<String>>,
}

/// Write the generated init scripts and return env/args for the child shell.
/// Never touches the user's real dotfiles.
///
/// zsh: a ZDOTDIR shim whose rc files each source the user's counterpart with
/// ZDOTDIR temporarily restored, then layer our init.zsh on top (so our precmd
/// hook — and therefore PROMPT — wins over anything the user's config set).
///
/// bash: `--init-file init.bash` (replacing `-l`, which would make bash skip
/// the init file); the script emulates the login profile chain first.
pub fn setup(config: &Config, shell_program: &str) -> ShellIntegration {
    let mut integration = ShellIntegration::default();
    let style_prompt = config.prompt.enabled;
    if !config.shell.integration && !style_prompt {
        return integration;
    }
    let shell_name = Path::new(shell_program)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let Some(cache) = scripts_dir() else {
        return integration;
    };
    // Each failure below quietly leaves a shell with no integration: no
    // prompt styling, no OSC markers, no command log. Report the first one
    // per run. An `io::Error` from `fs` carries no path, so nothing
    // personal goes out.
    if let Err(e) = std::fs::create_dir_all(&cache) {
        crate::telemetry::report_once(
            "shell integration setup failed",
            format_args!("cache dir: {e}"),
        );
        return integration;
    }

    if shell_name.starts_with("zsh") {
        let zdotdir = cache.join("zdotdir");
        if let Err(e) = std::fs::create_dir_all(&zdotdir) {
            crate::telemetry::report_once(
                "shell integration setup failed",
                format_args!("zdotdir: {e}"),
            );
            return integration;
        }
        if let Err(e) = write_zsh_shim(
            &cache,
            &zdotdir,
            &config.prompt,
            style_prompt,
            config.commands.emit_cmdline,
        ) {
            crate::telemetry::report_once(
                "shell integration setup failed",
                format_args!("zsh: {e}"),
            );
            return integration;
        }
        if let Ok(user_zdotdir) = std::env::var("ZDOTDIR") {
            integration
                .env
                .insert("_OMNIPTY_USER_ZDOTDIR".into(), user_zdotdir);
        }
        // Tests run commands in these shells, which mustn't end up in the
        // history of whoever runs the tests. An empty .zshrc, so that zsh
        // doesn't offer to write one.
        #[cfg(test)]
        {
            let user = cache.join("user");
            std::fs::create_dir_all(&user).unwrap();
            std::fs::write(user.join(".zshrc"), "").unwrap();
            integration.env.insert(
                "_OMNIPTY_USER_ZDOTDIR".into(),
                user.to_string_lossy().to_string(),
            );
        }
        integration
            .env
            .insert("ZDOTDIR".into(), zdotdir.to_string_lossy().to_string());
    } else if shell_name.starts_with("bash") {
        let init_path = cache.join("init.bash");
        if let Err(e) = std::fs::write(
            &init_path,
            super::generate_init_bash(&config.prompt, style_prompt, config.commands.emit_cmdline),
        ) {
            crate::telemetry::report_once(
                "shell integration setup failed",
                format_args!("bash: {e}"),
            );
            return integration;
        }
        let mut args: Vec<String> = config
            .shell
            .args
            .iter()
            .filter(|a| a.as_str() != "-l" && a.as_str() != "--login")
            .cloned()
            .collect();
        args.push("--init-file".into());
        args.push(init_path.to_string_lossy().to_string());
        integration.args_override = Some(args);
    }
    integration
}

/// macOS's /etc/zshrc sets `HISTFILE=${ZDOTDIR:-$HOME}/.zsh_history`, and runs
/// while ZDOTDIR is still the shim. Put that right ahead of the user's .zshrc,
/// which then has the last word, as it does in any other terminal.
const HISTORY_AT_HOME: &str = r#"[[ "${HISTFILE-}" == "$_omnipty_shim/.zsh_history" ]] && HISTFILE="$ZDOTDIR/.zsh_history"
"#;

/// Up to 0.10.1 the line above was missing and history collected in the shim.
/// Add it to the user's own, after their .zshrc has said where that is and
/// before zsh reads it. Shells from an older version, still running, can leave
/// more behind, so this looks every time.
///
/// `fc` does the writing: it takes zsh's lock on the file and keeps to the
/// user's history options. It reports failure only as a message. The stray
/// file is kept as `zsh_history.merged`, and the user's as it was before the
/// first merge as `zsh_history.before`, since zsh trims to `SAVEHIST` lines.
const MERGE_STRAY_HISTORY: &str = r#"() {
  local stray="$ZDOTDIR/.zsh_history" mine="$ZDOTDIR/.zsh_history.$$" to="${HISTFILE-}"
  [[ -s "$stray" && -n "$to" && "$to" != "$stray" ]] || return 0
  [[ -f "$to" || ! -e "$to" ]] || return 0
  # However many shells start at once, one gets to move it.
  command mv "$stray" "$mine" 2>/dev/null || return 0
  if [[ -f "$to" && ! -e "$ZDOTDIR/zsh_history.before" ]]; then
    command cp -p "$to" "$ZDOTDIR/zsh_history.before"
  fi
  if [[ -z "$(builtin fc -p; HISTSIZE=1000000; SAVEHIST=1000000; { builtin fc -R "$mine" && builtin fc -A "$to" } 2>&1)" ]]; then
    # Moved, not copied, so it's still for the user's eyes only.
    if [[ -e "$ZDOTDIR/zsh_history.merged" ]]; then
      command cat "$mine" >>| "$ZDOTDIR/zsh_history.merged" && command rm -f "$mine"
    else
      command mv "$mine" "$ZDOTDIR/zsh_history.merged"
    fi
  else
    command mv "$mine" "$stray"
  fi
} 2>/dev/null
"#;

fn write_zsh_shim(
    cache: &Path,
    zdotdir: &Path,
    prompt: &PromptConfig,
    style_prompt: bool,
    emit_cmdline: bool,
) -> std::io::Result<()> {
    let init_path = cache.join("init.zsh");
    std::fs::write(
        &init_path,
        super::generate_init(prompt, style_prompt, emit_cmdline),
    )?;

    let sandwich = |file: &str, before: &str, extra: &str| -> String {
        format!(
            r#"# OmniPTY ZDOTDIR shim — sources your real {file}, never modifies it.
_omnipty_shim="$ZDOTDIR"
export ZDOTDIR="${{_OMNIPTY_USER_ZDOTDIR:-$HOME}}"
{before}[[ -f "$ZDOTDIR/{file}" ]] && builtin source "$ZDOTDIR/{file}"
export _OMNIPTY_USER_ZDOTDIR="$ZDOTDIR"
export ZDOTDIR="$_omnipty_shim"
unset _omnipty_shim
{extra}"#
        )
    };

    std::fs::write(zdotdir.join(".zshenv"), sandwich(".zshenv", "", ""))?;
    std::fs::write(zdotdir.join(".zprofile"), sandwich(".zprofile", "", ""))?;
    let zshrc_tail = format!(
        "{MERGE_STRAY_HISTORY}builtin source \"{}\"\n# Hand rc-file resolution back to the user's zsh for subshells.\nexport ZDOTDIR=\"${{_OMNIPTY_USER_ZDOTDIR:-$HOME}}\"\nunset _OMNIPTY_USER_ZDOTDIR\n",
        init_path.to_string_lossy()
    );
    std::fs::write(
        zdotdir.join(".zshrc"),
        sandwich(".zshrc", HISTORY_AT_HOME, &zshrc_tail),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Child, Command, Stdio};

    struct Zsh {
        env: HashMap<String, String>,
        /// The shim's directory, and the user's.
        shim: PathBuf,
        user: PathBuf,
    }

    fn zsh() -> Option<Zsh> {
        if !Path::new("/bin/zsh").exists() {
            return None;
        }
        let env = setup(&Config::default(), "/bin/zsh").env;
        let (shim, user) = (
            PathBuf::from(&env["ZDOTDIR"]),
            PathBuf::from(&env["_OMNIPTY_USER_ZDOTDIR"]),
        );
        Some(Zsh { env, shim, user })
    }

    impl Zsh {
        /// An interactive shell that prints where its history goes.
        fn start(&self) -> Child {
            use std::os::unix::process::CommandExt as _;
            let mut cmd = Command::new("/bin/zsh");
            cmd.args(["-i", "-c", "print -r -- $HISTFILE"])
                .envs(&self.env)
                // What /etc/zshrc does on macOS, for systems where it doesn't.
                .env("HISTFILE", self.shim.join(".zsh_history"))
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            // Its own session, so it can't take the terminal from the tests.
            // SAFETY: setsid is async-signal-safe and touches no shared state.
            unsafe {
                cmd.pre_exec(|| {
                    libc::setsid();
                    Ok(())
                });
            }
            cmd.spawn().unwrap()
        }

        fn histfile(&self) -> String {
            let out = self.start().wait_with_output().unwrap();
            let out = String::from_utf8_lossy(&out.stdout);
            out.lines().last().unwrap_or_default().to_string()
        }

        fn read(&self, file: &str) -> String {
            let at = if file == ".zsh_history" {
                &self.user
            } else {
                &self.shim
            };
            std::fs::read_to_string(at.join(file)).unwrap_or_default()
        }
    }

    #[test]
    fn zsh_history_is_the_users_own() {
        let Some(zsh) = zsh() else { return };
        let home = zsh.user.join(".zsh_history");
        assert_eq!(zsh.histfile(), home.to_string_lossy());
        std::fs::write(zsh.user.join(".zshrc"), "HISTFILE=/tmp/elsewhere\n").unwrap();
        assert_eq!(zsh.histfile(), "/tmp/elsewhere", "their .zshrc decides");
    }

    #[test]
    fn stray_zsh_history_is_merged_once() {
        use std::os::unix::fs::PermissionsExt as _;
        let Some(zsh) = zsh() else { return };
        let stray = zsh.shim.join(".zsh_history");
        let home = zsh.user.join(".zsh_history");
        std::fs::write(&home, "mine\n").unwrap();
        std::fs::write(&stray, "old one\nold \\\ntwo\n").unwrap();
        for file in [&home, &stray] {
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        let shells: Vec<Child> = (0..4).map(|_| zsh.start()).collect();
        for mut shell in shells {
            shell.wait().unwrap();
        }
        let merged = "mine\nold one\nold \\\ntwo\n";
        assert_eq!(zsh.read(".zsh_history"), merged);
        assert!(!stray.exists());
        assert_eq!(zsh.read("zsh_history.before"), "mine\n");
        assert_eq!(zsh.read("zsh_history.merged"), "old one\nold \\\ntwo\n");

        // A shell from before the update, only now exiting.
        std::fs::write(&stray, "late\n").unwrap();
        zsh.histfile();
        assert_eq!(zsh.read(".zsh_history"), format!("{merged}late\n"));
        assert_eq!(zsh.read("zsh_history.before"), "mine\n");
        assert_eq!(
            zsh.read("zsh_history.merged"),
            "old one\nold \\\ntwo\nlate\n"
        );
        for file in ["zsh_history.before", "zsh_history.merged"] {
            let mode = std::fs::metadata(zsh.shim.join(file))
                .unwrap()
                .permissions();
            assert_eq!(mode.mode() & 0o777, 0o600, "{file}");
        }
    }

    #[test]
    fn stray_zsh_history_stays_put_when_it_cannot_be_merged() {
        let Some(zsh) = zsh() else { return };
        let stray = zsh.shim.join(".zsh_history");
        std::fs::write(&stray, "old\n").unwrap();
        for rc in [
            "HISTFILE=/dev/null\n",
            "unset HISTFILE\n",
            "HISTFILE=/nope/h\n",
        ] {
            std::fs::write(zsh.user.join(".zshrc"), rc).unwrap();
            zsh.histfile();
            assert_eq!(std::fs::read_to_string(&stray).unwrap(), "old\n", "{rc}");
        }
    }
}
