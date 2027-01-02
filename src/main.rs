mod app;
mod changelog;
mod cli;
mod config;
mod git;
mod keymap;
mod line_edit;
mod markdown;
mod navigator;
mod notifications;
mod palette;
mod panes;
mod paths;
mod prompt;
mod server;
mod settings;
mod startup;
mod telemetry;
mod terminal;
mod tree;
mod update;
mod workspaces;

use gpui::{App, Menu, MenuItem, SystemMenuType};

use crate::keymap::actions::*;

pub(crate) const WEBSITE_URL: &str = "https://omnipty.com";

/// The application menus. macOS installs them in the menu bar; Linux has no
/// menu bar, so the same list backs the ☰ popover in the window's top-left
/// corner, minus the entries that only AppKit can honour.
pub(crate) fn menus() -> Vec<Menu> {
    let mut omnipty = vec![
        MenuItem::action("About OmniPTY", About),
        MenuItem::action("Check for Updates…", CheckForUpdates),
        MenuItem::separator(),
        MenuItem::action("Settings…", OpenSettings),
        MenuItem::action("Select Theme…", SelectTheme),
    ];
    if cfg!(target_os = "macos") {
        // Services and app hiding are AppKit concepts with no Wayland/X11
        // equivalent; a tiling WM has nowhere to hide a window to.
        omnipty.extend([
            // Linux installs already put the binary on PATH.
            MenuItem::action("Install omnipty CLI", InstallCli),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Hide OmniPTY", Hide),
            MenuItem::action("Hide Others", HideOthers),
        ]);
    }
    omnipty.extend([
        MenuItem::separator(),
        MenuItem::action("Quit OmniPTY", Quit),
        MenuItem::action("Quit and End Sessions", QuitAndEndSessions),
    ]);
    vec![
        Menu {
            disabled: false,
            // The first menu takes the app's name in the menu bar.
            name: "OmniPTY".into(),
            items: omnipty,
        },
        Menu {
            disabled: false,
            name: "File".into(),
            items: vec![
                MenuItem::action("New Tab", NewTab),
                MenuItem::action("New Workspace", NewWorkspace),
                MenuItem::action("New Window", NewWindow),
                MenuItem::separator(),
                MenuItem::action("Rename Tab…", RenameTab),
                MenuItem::action("Reopen Closed Tab", ReopenClosedTab),
                MenuItem::action("Set Startup Command…", SetStartupCommand),
                MenuItem::separator(),
                MenuItem::action("Split Right", SplitRight),
                MenuItem::action("Split Down", SplitDown),
                MenuItem::action("Split Left", SplitLeft),
                MenuItem::action("Split Up", SplitUp),
                MenuItem::separator(),
                MenuItem::action("Close Pane", ClosePane),
                MenuItem::action("Close Other Panes", PaneOnly),
                MenuItem::action("Close Window", CloseWindow),
            ],
        },
        Menu {
            disabled: false,
            name: "Edit".into(),
            items: vec![
                MenuItem::action("Copy", Copy),
                MenuItem::action("Paste", Paste),
                MenuItem::separator(),
                MenuItem::action("Select All", SelectAll),
                MenuItem::separator(),
                MenuItem::action("Copy Last Command's Output", CopyLastOutput),
                MenuItem::action("Copy Last Command", CopyLastCommand),
                MenuItem::action("Copy Last Command and Output", CopyLastBlock),
                MenuItem::separator(),
                MenuItem::action("Find", Search),
                MenuItem::action("Copy Mode", CopyMode),
                MenuItem::action("Command History…", CommandHistory),
            ],
        },
        Menu {
            disabled: false,
            name: "View".into(),
            items: vec![
                MenuItem::action("Command Palette…", CommandPalette),
                MenuItem::action("Go to Workspace, Tab, or Pane…", GoTo),
                MenuItem::separator(),
                MenuItem::action("Toggle File Tree", ToggleDrawer),
                MenuItem::action("Focus File Tree", FocusTree),
                MenuItem::action("Toggle Status Bar", ToggleStatusBar),
                MenuItem::action("Toggle Tab Bar", ToggleTabBar),
                MenuItem::action("Toggle Minimalist View", ToggleMinimalist),
                MenuItem::separator(),
                MenuItem::action("Increase Font Size", FontIncrease),
                MenuItem::action("Decrease Font Size", FontDecrease),
                MenuItem::action("Reset Font Size", FontReset),
                MenuItem::separator(),
                MenuItem::action("Clear Scrollback", ClearScrollback),
                MenuItem::separator(),
                MenuItem::action("Enter Full Screen", ToggleFullscreen),
            ],
        },
        Menu {
            disabled: false,
            name: "Window".into(),
            items: vec![
                MenuItem::action("Minimize", Minimize),
                MenuItem::action("Zoom", Zoom),
                MenuItem::separator(),
                MenuItem::action("Equalize Splits", PaneEqualize),
                MenuItem::action("Zoom Pane", PaneZoom),
                MenuItem::action("Swap Pane with Neighbour", PaneSwap),
                MenuItem::action("Broadcast Input to All Panes", PaneBroadcast),
                MenuItem::separator(),
                MenuItem::action("Show Next Tab", SelectNextTab),
                MenuItem::action("Show Previous Tab", SelectPreviousTab),
                MenuItem::action("Move Tab Left", MoveTabLeft),
                MenuItem::action("Move Tab Right", MoveTabRight),
            ],
        },
        Menu {
            disabled: false,
            name: "Help".into(),
            items: vec![
                MenuItem::action("OmniPTY Help", OpenHelp),
                MenuItem::action("What's New", ShowChangelog),
                MenuItem::action("Report an Issue", ReportIssue),
            ],
        },
    ]
}

/// Blank `XMODIFIERS`, so GPUI's X11 client doesn't connect to an input
/// method, and return what puts it back for the programs we launch. GPUI's XIM
/// client panics on text it can't decode ("å" arrives as Latin-1). Without it,
/// keys come straight from the keyboard layout, its dead keys and compose
/// sequences included. Wayland has its own protocol, and isn't affected.
// ponytail: this leaves X11 without input methods. Drop it once the XIM client
// can decode more than UTF-8: the input handlers are ready for it.
fn hide_xim() -> impl FnOnce() {
    const VAR: &str = "XMODIFIERS";
    let value = std::env::var_os(VAR);
    // SAFETY: other threads (Sentry's, GPUI's) may be reading the environment.
    // Both calls replace a variable that exists, never add or remove one, so
    // glibc swaps one pointer, leaves `environ` where it is, and frees nothing.
    if value.is_some() {
        unsafe { std::env::set_var(VAR, "") };
    }
    move || {
        if let Some(value) = value {
            unsafe { std::env::set_var(VAR, value) };
        }
    }
}

fn main() {
    // Plain CLI queries and bad arguments: answer without touching the
    // display or any state.
    let launch = match cli::parse(std::env::args().skip(1)) {
        Ok(cli::Parsed::Version) => {
            println!("omnipty {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        Ok(cli::Parsed::Help) => {
            println!("{}", cli::USAGE);
            return;
        }
        // The session server: no window, no config, no crash reporting of
        // its own. Exits by itself once it has nothing left to serve.
        Ok(cli::Parsed::Server) => {
            server::install_panic_hook();
            let result = server::run(
                &terminal::remote::endpoint(),
                &terminal::remote::lock_path(),
                || std::process::exit(0),
            );
            if let Err(e) = result {
                eprintln!("omnipty --server: {e}");
                std::process::exit(1);
            }
            return;
        }
        Ok(cli::Parsed::Run(launch)) => launch,
        Err(message) => {
            eprintln!("omnipty: {message}\n{}", cli::USAGE);
            std::process::exit(2);
        }
    };
    // `-e`: the first pane runs this instead of a shell (and the window
    // restores nothing, see `open_omnipty_window`).
    let command = launch.command.clone();
    cli::install(launch);

    // A bundle the old updater wrote OmniPTY into under its former name
    // moves to OmniPTY.app and relaunches from there.
    #[cfg(target_os = "macos")]
    if update::relocate_renamed_bundle() {
        return;
    }

    let (config, config_error) = config::load();
    // After the config, so `[crash_reports] enabled = false` is honoured, and
    // after the early returns above, so `--version` never starts it.
    let _sentry = telemetry::init(&config);
    #[cfg(target_os = "macos")]
    {
        update::check_install_attempt();
        update::prune_updates();
    }
    // Silent-cd/run handoff files a killed shell never consumed.
    prompt::integration::clean_stale_channels();

    // Closing the last window leaves OmniPTY running, the way most macOS apps
    // behave; clicking the Dock icon brings a fresh window back. cmd-q quits.
    let app = gpui_platform::application();
    // AppKit only delivers this when the app has no open windows, so there is
    // nothing further to check — a closed handle can linger in cx.windows().
    app.on_reopen(|cx| {
        let (config, error) = config::load();
        app::open_omnipty_window(config, error, None, None, cx);
    });
    // Folders handed to the app as documents: `open -a OmniPTY <dir>` (what
    // the CLI shim does once the app is running, since `--args` only reaches
    // a fresh launch) or a folder dropped on the Dock icon. Each opens a
    // window there, like New Window.
    let (dir_tx, mut dir_rx) = futures::channel::mpsc::unbounded();
    app.on_open_urls(move |urls| {
        for dir in urls.iter().filter_map(|u| terminal::osc::parse_cwd(u)) {
            if dir.is_dir() {
                dir_tx.unbounded_send(dir).ok();
            }
        }
    });
    // GPUI 0.3 connects to the display server when `run` starts, not when the
    // app is created, and has done so by the time it calls this closure.
    let show_xim = hide_xim();
    app.run(move |cx: &mut App| {
        show_xim();
        // With neither WAYLAND_DISPLAY nor DISPLAY set, GPUI 0.3 doesn't
        // fail: it starts headless, where windows open and draw nothing, and
        // we would sit there running shells nobody can see.
        if cx.compositor_name() == "headless" {
            eprintln!("omnipty: no display to open a window on: set WAYLAND_DISPLAY or DISPLAY");
            telemetry::shutdown();
            std::process::exit(1);
        }
        // macOS quits through [NSApp terminate:], which exits without coming
        // back here, so `_sentry` is never dropped. End the session and flush
        // on quit instead, in the closure body rather than the future: GPUI
        // waits only 100 ms on quit futures.
        cx.on_app_quit(|_| {
            telemetry::shutdown();
            async {}
        })
        .detach();

        // Must happen before launch completes, or banners never show while
        // OmniPTY is frontmost.
        notifications::init();

        // Linux has no Dock to reopen from, and a windowless process is
        // just a stray one under a tiling WM: closing the last window quits.
        // GPUI does that itself once no window is left; this covers the
        // Settings window, which alone isn't a reason to stay.
        if cfg!(target_os = "linux") {
            cx.on_window_closed(|cx, _closed| {
                // Don't call `cx.quit()` from here: on X11 the window
                // manager's close runs this with GPUI's client state
                // borrowed, and quitting borrows it again, which panics.
                // A task runs after that borrow is gone.
                cx.spawn(async move |cx| {
                    cx.update(|cx| {
                        if app::terminal_windows(cx).is_empty() {
                            cx.quit();
                        }
                    });
                })
                .detach();
            })
            .detach();
        }

        // Bundle the default font so a machine with no Nerd Font installed
        // still gets crisp monospace and every powerline/tree glyph. GPUI
        // consults in-memory fonts before system ones, so a user-installed
        // copy of the same family behaves identically.
        cx.text_system()
            .add_fonts(vec![
                std::borrow::Cow::Borrowed(
                    include_bytes!("../assets/fonts/JetBrainsMonoNerdFontMono-Regular.ttf")
                        .as_slice(),
                ),
                std::borrow::Cow::Borrowed(
                    include_bytes!("../assets/fonts/JetBrainsMonoNerdFontMono-Bold.ttf").as_slice(),
                ),
                std::borrow::Cow::Borrowed(
                    include_bytes!("../assets/fonts/JetBrainsMonoNerdFontMono-Italic.ttf")
                        .as_slice(),
                ),
                std::borrow::Cow::Borrowed(
                    include_bytes!("../assets/fonts/JetBrainsMonoNerdFontMono-BoldItalic.ttf")
                        .as_slice(),
                ),
            ])
            .ok();

        // Defaults merged with the user's [keymap]; bad entries are skipped
        // here and reported in the window banner by `OmniPTY::new`.
        let bindings = keymap::resolve(&config.keymap).bindings(cx);
        cx.bind_keys(bindings);

        // App-level actions (no window required).
        // Plain quit leaves pinned workspaces' shells running in the session
        // server; this one ends every shell first.
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_action(|_: &QuitAndEndSessions, cx| {
            if let Err(e) = terminal::remote::shutdown() {
                eprintln!("omnipty: ending sessions: {e}");
            }
            cx.quit();
        });
        cx.on_action(|_: &Hide, cx| cx.hide());
        cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
        // Windows show the About panel; this is the no-window fallback,
        // reachable from the macOS menu bar.
        cx.on_action(|_: &About, cx| cx.open_url(WEBSITE_URL));
        // App-level fallback: with no windows open there is no element tree to
        // dispatch to, so the window-scoped handler cannot run. Without this,
        // closing the last window strands the app with a dead File menu. A
        // terminal window handles the action itself and it stops there, so
        // this only runs with no window, or the Settings window, in front.
        cx.on_action(|_: &NewWindow, cx| {
            let (config, error) = config::load();
            app::open_omnipty_window(config, error, None, None, cx);
        });
        // App-level rather than the window's, so both work from the menu bar
        // with no window open.
        cx.on_action(|_: &OpenSettings, cx| settings::open(cx));
        cx.on_action(|_: &OpenSettingsFile, cx| app::open_config_file(None, cx));
        cx.on_action(|_: &OpenHelp, cx| cx.open_url(&format!("{WEBSITE_URL}/docs/")));
        cx.on_action(|_: &ReportIssue, cx| cx.open_url(&telemetry::issue_url()));

        // The menu bar is a macOS thing; on Linux the window draws its own
        // ☰ menu from the same list (see `OmniPTY::render_app_menu`).
        if cfg!(target_os = "macos") {
            cx.set_menus(menus());
        }

        cx.spawn(async move |cx| {
            use futures::StreamExt as _;
            while let Some(dir) = dir_rx.next().await {
                cx.update(|cx| {
                    let (config, error) = config::load();
                    app::open_omnipty_window(config, error, Some(dir), None, cx);
                });
            }
        })
        .detach();

        // Notification clicks arrive on the AppKit main thread through a
        // channel; whichever window owns the routed pane brings it forward.
        let mut clicks = notifications::install_click_channel();
        cx.spawn(async move |cx| {
            use futures::StreamExt as _;
            while let Some(key) = clicks.next().await {
                cx.update(|cx| {
                    for handle in cx.windows() {
                        let handled = handle
                            .update(cx, |root, window, cx| {
                                root.downcast::<app::OmniPTY>()
                                    .map(|omnipty| {
                                        omnipty.update(cx, |o, cx| {
                                            o.on_notification_click(key, window, cx)
                                        })
                                    })
                                    .unwrap_or(false)
                            })
                            .unwrap_or(false);
                        if handled {
                            break;
                        }
                    }
                });
            }
        })
        .detach();

        app::open_omnipty_window(config, config_error, None, command, cx);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every menu entry must resolve to a registry row: the Linux ☰ menu
    /// looks bindings up that way, and the palette lists the same actions.
    #[test]
    fn menu_actions_have_registry_rows() {
        for menu in menus() {
            for item in &menu.items {
                if let MenuItem::Action { name, action, .. } = item {
                    assert!(
                        crate::keymap::registry::all()
                            .iter()
                            .any(|m| (m.build)().partial_eq(action.as_ref())),
                        "{name} in the {} menu has no registry row",
                        menu.name
                    );
                }
            }
        }
    }

    /// The ☰ popover can't show OS-managed submenus or hide the app, so
    /// those entries are macOS-only.
    #[test]
    fn linux_menus_skip_appkit_only_entries() {
        let appkit_only = menus()
            .into_iter()
            .flat_map(|m| m.items)
            .any(|item| match item {
                MenuItem::SystemMenu(_) => true,
                MenuItem::Action { action, .. } => {
                    action.partial_eq(&Hide) || action.partial_eq(&HideOthers)
                }
                _ => false,
            });
        assert_eq!(appkit_only, cfg!(target_os = "macos"));
    }

    /// Typing "å" crashed the app while GPUI was connected to an input method
    /// (Sentry RUST-8). It must not see one, and our shells still must.
    #[test]
    fn input_method_is_hidden_only_while_gpui_starts() {
        const VALUE: &str = "@im=omnipty-test";
        // In a process of its own: changing the environment isn't safe next
        // to the other tests' threads.
        if std::env::var("XMODIFIERS").as_deref() != Ok(VALUE) {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::input_method_is_hidden_only_while_gpui_starts",
                ])
                .env("XMODIFIERS", VALUE)
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        // GPUI looks for "@im=<name>" and skips XIM without it.
        let show_xim = hide_xim();
        assert_eq!(std::env::var("XMODIFIERS").as_deref(), Ok(""));
        show_xim();
        assert_eq!(std::env::var("XMODIFIERS").as_deref(), Ok(VALUE));
    }
}
