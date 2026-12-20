//! Single-key edits to config.toml that leave the rest of the file — layout,
//! comments, other keys — as the user wrote it. No GPUI in here.

use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, TableLike, Value};

use crate::config::{self, Config};

/// A setting's value, in the few shapes TOML needs to hold one.
#[derive(Debug, Clone, PartialEq)]
pub enum SettingValue {
    /// No value: the key isn't in the file. Writing this removes it.
    Unset,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    List(Vec<String>),
}

impl SettingValue {
    /// `0.9_f32` widened is `0.8999999761581421`, and that's what would land
    /// in the file. No option needs more than four places.
    pub fn float(f: f32) -> Self {
        Self::Float(round(f64::from(f), 4))
    }

    fn to_toml(&self) -> Option<Value> {
        Some(match self {
            Self::Unset => return None,
            Self::Bool(b) => (*b).into(),
            Self::Int(i) => (*i).into(),
            Self::Float(f) => (*f).into(),
            Self::Text(s) => s.as_str().into(),
            Self::List(items) => items.iter().map(String::as_str).collect::<Array>().into(),
        })
    }
}

pub fn round(value: f64, decimals: u8) -> f64 {
    let scale = 10f64.powi(i32::from(decimals));
    (value * scale).round() / scale
}

/// Apply `change` to config.toml and save it. Returns the config the file
/// now holds. A file that doesn't parse, before or after, is left alone.
pub fn edit_config(
    change: impl FnOnce(&mut DocumentMut) -> Result<(), String>,
) -> Result<Config, String> {
    let path = config::config_path();
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => config::default_config_file(),
        Err(e) => return Err(format!("couldn't read config: {e}")),
    };
    let mut doc = text
        .parse::<DocumentMut>()
        .map_err(|e| format!("couldn't edit config: {e}"))?;
    change(&mut doc)?;
    let edited = doc.to_string();
    let config =
        toml::from_str::<Config>(&edited).map_err(|e| format!("couldn't edit config: {e}"))?;
    save(&path, &edited).map_err(|e| format!("couldn't write config: {e}"))?;
    Ok(config)
}

/// Set the key at `path`, keeping its line's comment and spacing. A key that
/// isn't there yet goes into its table, or a new table at the end.
pub fn write_key(doc: &mut DocumentMut, path: &[&str], value: &SettingValue) -> Result<(), String> {
    let Some(mut new) = value.to_toml() else {
        remove_key(doc, path);
        return Ok(());
    };
    if let Some(item) = find_mut(doc, path) {
        let Some(old) = item.as_value_mut() else {
            return Err(format!("{} is a table in config.toml", path.join(".")));
        };
        // `x = 12` stays an integer while the new value is whole.
        if let (Value::Integer(_), SettingValue::Float(f)) = (&*old, value)
            && f.fract() == 0.0
        {
            new = Value::from(*f as i64);
        }
        *new.decor_mut() = old.decor().clone();
        *old = new;
        return Ok(());
    }

    // The deepest table on the way that does exist, and what's missing.
    let mut depth = 0;
    while depth + 1 < path.len() && find_mut(doc, &path[..=depth]).is_some() {
        depth += 1;
    }
    let (found, missing) = path.split_at(depth);
    if found.is_empty() && missing.len() > 1 {
        return append_table(doc, missing, new);
    }
    let (key, value) = nest(missing, new);

    // Where the key lands if its table has a header, for the comments below.
    let mut section = None;
    if found.is_empty() {
        let bare = doc
            .iter()
            .all(|(_, item)| !item.is_value() && !item.as_table().is_some_and(Table::is_dotted));
        section = Some((0, if bare { header_comment } else { continuation }));
    } else if let Some(table) = find_mut(doc, found).and_then(|i| i.as_table())
        && let Some(position) = table.position()
    {
        section = Some((position, continuation as fn(&str) -> (String, String)));
    }

    let Some(table) = table_mut(doc, found) else {
        return Err(format!("{} isn't a table in config.toml", found.join(".")));
    };
    table.insert(key, Item::Value(value));
    // Comments under a table's last line belong, as far as TOML goes, to
    // whatever follows. Keep the ones about this table above the new key.
    if let Some((position, split)) = section {
        let mut moved = edit_text_after(doc, position, split);
        // A file can end without a newline; the key can't go on that line.
        if !moved.is_empty() && !moved.ends_with('\n') {
            moved.push('\n');
        }
        if !moved.is_empty()
            && let Some(mut k) = table_mut(doc, found).and_then(|t| t.key_mut(key))
        {
            k.leaf_decor_mut().set_prefix(moved);
        }
    }
    Ok(())
}

/// Put the default back, in place. A key that isn't in the file already has
/// its default, so nothing changes; an optional key is removed.
pub fn reset_key(
    doc: &mut DocumentMut,
    path: &[&str],
    default: &SettingValue,
) -> Result<(), String> {
    if find_mut(doc, path).is_none() {
        return Ok(());
    }
    write_key(doc, path, default)
}

/// Switch `[colors]` to a preset. Explicit color keys are dropped on purpose:
/// they override presets, so leaving them would make the new theme a no-op.
///
/// With `variant` (`preset_dark` / `preset_light`, when following the system
/// appearance) only that key changes.
pub fn set_preset(doc: &mut DocumentMut, name: &str, variant: Option<&str>) -> Result<(), String> {
    let value = SettingValue::Text(name.to_string());
    if let Some(variant) = variant {
        return write_key(doc, &["colors", variant], &value);
    }
    let overrides: Vec<String> = table_mut(doc, &["colors"])
        .map(|t| t.iter().map(|(k, _)| k.to_string()).collect())
        .unwrap_or_default();
    for key in &overrides {
        if !["preset", "preset_dark", "preset_light", "follow_system"].contains(&key.as_str()) {
            remove_key(doc, &["colors", key]);
        }
    }
    write_key(doc, &["colors", "preset"], &value)
}

/// Whether the file can be written: Nix's home-manager, for one, makes it a
/// read-only link into its store. Asked rather than tried: on Linux, closing a
/// file opened for writing counts as a change to whoever is watching it, and
/// the Settings window asks on every change.
pub fn writable(path: &Path) -> bool {
    !path.exists()
        || CString::new(path.as_os_str().as_bytes())
            .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0)
}

/// Write a temporary file and rename it into place, so a crash can't leave
/// half a config. Symlinks are followed first: renaming over the link itself
/// would swap a dotfiles setup's link for a plain file.
pub fn save(path: &Path, text: &str) -> io::Result<()> {
    save_by(path, text, |from, to| std::fs::rename(from, to))
}

fn save_by(
    path: &Path,
    text: &str,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !writable(&target) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "it's read-only",
        ));
    }
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let temp = target.with_extension(format!("{}.tmp", std::process::id()));
    let written = std::fs::write(&temp, text).and_then(|()| {
        if let Ok(meta) = std::fs::metadata(&target) {
            std::fs::set_permissions(&temp, meta.permissions())?;
        }
        rename(&temp, &target)
    });
    match written {
        // A writable file in a directory that isn't: in place is all there is.
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied && !temp.exists() => {
            std::fs::write(&target, text)
        }
        // The file is a mount of its own (a container's, say), and nothing
        // can be renamed over one of those.
        Err(e) if e.kind() == io::ErrorKind::ResourceBusy => {
            let _ = std::fs::remove_file(&temp);
            std::fs::write(&target, text)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&temp);
            Err(e)
        }
        ok => ok,
    }
}

fn find_mut<'a>(doc: &'a mut DocumentMut, path: &[&str]) -> Option<&'a mut Item> {
    let (key, parents) = path.split_last()?;
    table_mut(doc, parents)?.get_mut(key)
}

/// The table at `path`, however it's written: `[a]`, `a.b = …`, `a = { … }`.
fn table_mut<'a>(doc: &'a mut DocumentMut, path: &[&str]) -> Option<&'a mut dyn TableLike> {
    let mut table: &mut dyn TableLike = doc.as_table_mut();
    for key in path {
        table = table.get_mut(key)?.as_table_like_mut()?;
    }
    Some(table)
}

/// `["padding", "x"]` and `16` as `padding` and `{ x = 16 }`.
fn nest<'a>(path: &[&'a str], mut value: Value) -> (&'a str, Value) {
    for key in path[1..].iter().rev() {
        let mut table = InlineTable::new();
        table.insert(*key, value);
        value = table.into();
    }
    (path[0], value)
}

fn append_table(doc: &mut DocumentMut, path: &[&str], value: Value) -> Result<(), String> {
    let (key, value) = nest(&path[1..], value);
    let mut table = Table::new();
    table.insert(key, Item::Value(value));
    // Comments at the end of the file stay above the new table.
    let mut above = doc.trailing().as_str().unwrap_or_default().to_string();
    if !above.is_empty() && !above.ends_with('\n') {
        above.push('\n');
    }
    if !(above.is_empty() && doc.is_empty()) {
        above.push('\n');
    }
    doc.set_trailing("");
    table.decor_mut().set_prefix(above);
    let mut last = 0;
    each_table(doc.as_table_mut(), &mut |t| {
        last = last.max(t.position().unwrap_or(0));
    });
    table.set_position(last + 1);
    doc.insert(path[0], Item::Table(table));
    Ok(())
}

/// Remove a key. Comments above it stay, in front of whatever came next.
fn remove_key(doc: &mut DocumentMut, path: &[&str]) {
    let Some((key, parents)) = path.split_last() else {
        return;
    };
    let position = match parents {
        [] => Some(0),
        _ => find_mut(doc, parents)
            .and_then(|i| i.as_table())
            .and_then(Table::position),
    };
    let Some(table) = table_mut(doc, parents) else {
        return;
    };
    let above = table
        .key(key)
        .and_then(|k| k.leaf_decor().prefix())
        .and_then(|p| p.as_str())
        .unwrap_or_default()
        .to_string();
    let next = table
        .iter()
        .skip_while(|(k, _)| k != key)
        .skip(1)
        .find(|(_, item)| item.is_value())
        .map(|(k, _)| k.to_string());
    table.remove(key);
    if !above.contains('#') {
        return;
    }
    if let Some(mut k) = next.and_then(|next| table.key_mut(&next)) {
        let decor = k.leaf_decor_mut();
        let own = decor.prefix().and_then(|p| p.as_str()).unwrap_or_default();
        let joined = format!("{above}{own}");
        decor.set_prefix(joined);
    } else if let Some(position) = position {
        edit_text_after(doc, position, |text| {
            (String::new(), format!("{above}{text}"))
        });
    }
}

/// Every table with a place of its own in the file, the root excepted.
fn each_table(table: &mut Table, f: &mut dyn FnMut(&mut Table)) {
    for (_, item) in table.iter_mut() {
        match item {
            Item::Table(t) => {
                if !t.is_dotted() {
                    f(t);
                }
                each_table(t, f);
            }
            Item::ArrayOfTables(tables) => {
                for t in tables.iter_mut() {
                    f(t);
                    each_table(t, f);
                }
            }
            _ => {}
        }
    }
}

/// Rewrite the blank lines and comments between the table at `position` (0:
/// the root) and the next header, or the end of the file. `split` gets that
/// text and returns what to take out and what to leave.
fn edit_text_after(
    doc: &mut DocumentMut,
    position: usize,
    split: impl Fn(&str) -> (String, String),
) -> String {
    let mut next = None;
    each_table(doc.as_table_mut(), &mut |t| {
        if let Some(p) = t.position().filter(|p| *p > position) {
            next = Some(next.map_or(p, |n: usize| n.min(p)));
        }
    });
    let Some(next) = next else {
        let (taken, left) = split(doc.trailing().as_str().unwrap_or_default());
        doc.set_trailing(left);
        return taken;
    };
    let mut taken = String::new();
    each_table(doc.as_table_mut(), &mut |t| {
        if t.position() == Some(next) {
            let text = t.decor().prefix().and_then(|p| p.as_str());
            let (take, left) = split(text.unwrap_or("\n"));
            t.decor_mut().set_prefix(left);
            taken = take;
        }
    });
    taken
}

/// Indented comment lines continue the comment on the line above them.
fn continuation(text: &str) -> (String, String) {
    let end: usize = text
        .split_inclusive('\n')
        .take_while(|l| l.starts_with([' ', '\t']) && l.trim_start().starts_with('#'))
        .map(str::len)
        .sum();
    (text[..end].to_string(), text[end..].to_string())
}

/// The file's opening comment, for the first key written above any table: up
/// to the last blank line, since a comment right on a header is the table's.
fn header_comment(text: &str) -> (String, String) {
    let end = text.rfind("\n\n").map_or(0, |at| at + 1);
    let (header, rest) = text.split_at(end);
    let gap = if rest.is_empty() || rest.starts_with('\n') {
        ""
    } else {
        "\n"
    };
    (header.to_string(), format!("{gap}{rest}"))
}

#[cfg(test)]
mod tests {
    use super::SettingValue::{Bool, Float, Int, Text, Unset};
    use super::*;

    fn edited(text: &str, path: &[&str], value: SettingValue) -> String {
        let mut doc = text.parse::<DocumentMut>().unwrap();
        write_key(&mut doc, path, &value).unwrap();
        let out = doc.to_string();
        out.parse::<DocumentMut>().expect(&out);
        out
    }

    #[test]
    fn one_number_changes_and_nothing_else() {
        let text = config::default_config_file();
        assert_eq!(
            edited(&text, &["window", "opacity"], SettingValue::float(0.9)),
            text.replace("opacity  = 1.0 ", "opacity  = 0.9 ")
        );
        assert_eq!(
            edited(&text, &["window", "padding", "x"], Float(16.0)),
            text.replace("x = 12", "x = 16"),
            "an integer stays one while the value is whole"
        );
        assert!(edited("[a]\nx = 12 # c\n", &["a", "x"], Float(1.5)).contains("x = 1.5 # c"));
    }

    #[test]
    fn a_missing_key_joins_its_table_or_starts_one() {
        assert_eq!(
            edited(
                "[window]\nblur = true\n\n[font]\nsize = 12\n",
                &["window", "opacity"],
                Float(0.9)
            ),
            "[window]\nblur = true\nopacity = 0.9\n\n[font]\nsize = 12\n"
        );
        assert_eq!(
            edited(
                "[font]\nsize = 12\n# the end\n",
                &["window", "opacity"],
                Float(0.9)
            ),
            "[font]\nsize = 12\n# the end\n\n[window]\nopacity = 0.9\n"
        );
        assert_eq!(
            edited("", &["window", "padding", "x"], Float(4.0)),
            "[window]\npadding = { x = 4.0 }\n"
        );
        // `[prompt]` only implied by its segments.
        let text = "[[prompt.segments]]\nkind = \"cwd\"\n";
        let out = edited(text, &["prompt", "enabled"], Bool(false));
        let config: Config = toml::from_str(&out).expect(&out);
        assert!(!config.prompt.enabled);
        assert_eq!(config.prompt.segments.len(), 1);
    }

    #[test]
    fn a_new_key_leaves_comments_with_what_they_describe() {
        let text = config::default_config_file();
        let out = edited(&text, &["bell"], Text("sound".into()));
        assert!(out.starts_with("# OmniPTY configuration.\n"), "{out}");
        assert_eq!(out.replacen("bell = \"sound\"\n", "", 1), text);

        let text = "[shell]\nintegration = true # markers\n    # and more\n\n# tree\n[tree]\n";
        let out = edited(text, &["shell", "program"], Text("/bin/zsh".into()));
        assert_eq!(
            out,
            "[shell]\nintegration = true # markers\n    # and more\nprogram = \"/bin/zsh\"\n\n# tree\n[tree]\n"
        );
        assert_eq!(edited(&out, &["shell", "program"], Unset), text);

        // Nothing after the comment, not even a newline.
        assert_eq!(
            edited(
                "[window]\nblur = true\n  # and more",
                &["window", "opacity"],
                Float(0.5)
            ),
            "[window]\nblur = true\n  # and more\nopacity = 0.5\n"
        );
    }

    #[test]
    fn dotted_keys_and_inline_tables_update_in_place() {
        assert_eq!(
            edited(
                "window.opacity = 1.0 # see-through\n",
                &["window", "opacity"],
                Float(0.5)
            ),
            "window.opacity = 0.5 # see-through\n"
        );
        assert_eq!(
            edited("window.opacity = 1.0\n", &["window", "blur"], Bool(true)),
            "window.opacity = 1.0\nwindow.blur = true\n"
        );
        assert_eq!(
            edited(
                "window = { opacity = 1.0 }\n",
                &["window", "opacity"],
                Float(0.5)
            ),
            "window = { opacity = 0.5 }\n"
        );
    }

    #[test]
    fn reset_restores_the_default_only_where_the_key_is() {
        let mut doc = "[window]\nopacity = 0.5 # see-through\n"
            .parse::<DocumentMut>()
            .unwrap();
        reset_key(&mut doc, &["window", "opacity"], &Float(1.0)).unwrap();
        reset_key(&mut doc, &["window", "blur"], &Bool(false)).unwrap();
        reset_key(&mut doc, &["tree", "width"], &Int(280)).unwrap();
        assert_eq!(doc.to_string(), "[window]\nopacity = 1.0 # see-through\n");
    }

    #[test]
    fn a_preset_replaces_overrides_but_not_comments() {
        let text = "[colors]\npreset = \"nord\" # mine\npreset_dark = \"lumon\"\n# bluer\nbackground = \"#000011\"\n\n[tree]\n";
        let mut doc = text.parse::<DocumentMut>().unwrap();
        set_preset(&mut doc, "dracula", None).unwrap();
        assert_eq!(
            doc.to_string(),
            "[colors]\npreset = \"dracula\" # mine\npreset_dark = \"lumon\"\n# bluer\n\n[tree]\n"
        );
        let mut doc = text.parse::<DocumentMut>().unwrap();
        set_preset(&mut doc, "white", Some("preset_light")).unwrap();
        assert!(doc.to_string().contains("background = \"#000011\""));
        assert!(doc.to_string().contains("preset_light = \"white\""));
    }

    #[test]
    fn save_writes_in_place_over_a_mount_point() {
        let dir = std::env::temp_dir().join(format!("omnipty-mount-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, "a = 1").unwrap();
        save_by(&path, "a = 2", |_, _| {
            Err(io::ErrorKind::ResourceBusy.into())
        })
        .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a = 2");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "left its temp");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn save_keeps_symlinks_and_refuses_read_only_files() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = std::env::temp_dir().join(format!("omnipty-write-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("dotfiles")).unwrap();
        let (real, link) = (dir.join("dotfiles/config.toml"), dir.join("config.toml"));
        std::fs::write(&real, "a = 1").unwrap();
        std::fs::set_permissions(&real, PermissionsExt::from_mode(0o600)).unwrap();
        symlink(&real, &link).unwrap();

        save(&link, "a = 2").unwrap();
        assert!(link.symlink_metadata().unwrap().is_symlink());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "a = 2");
        let mode = std::fs::metadata(&real).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(std::fs::read_dir(dir.join("dotfiles")).unwrap().count(), 1);

        std::fs::set_permissions(&real, PermissionsExt::from_mode(0o400)).unwrap();
        assert!(!writable(&link));
        assert!(save(&link, "a = 3").is_err());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "a = 2");
        let _ = std::fs::remove_dir_all(dir);
    }
}
