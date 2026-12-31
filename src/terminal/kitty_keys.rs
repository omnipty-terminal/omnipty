//! Key encoding for programs that asked for the kitty keyboard protocol
//! (<https://sw.kovidgoyal.net/kitty/keyboard-protocol/>). `Term` tracks the
//! flags a program pushed and reflects them in `TermMode`; this turns a key
//! event into the bytes those flags call for.

use std::collections::{HashMap, HashSet};

use alacritty_terminal::term::TermMode;
use gpui::Keystroke;

use super::keys;
use crate::config::schema::OptionAsMeta;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    Press,
    Repeat,
    Release,
}

/// Encode a key event for `mode`, which carries the protocol flags the
/// program set (none of them: the legacy encoding, and no releases).
/// None: send nothing (a release the flags don't ask for, cmd chords).
pub fn encode(
    ks: &Keystroke,
    kind: KeyKind,
    mode: TermMode,
    option_as_meta: OptionAsMeta,
) -> Option<Vec<u8>> {
    let m = &ks.modifiers;
    // cmd never reaches the PTY; it belongs to the app.
    if m.platform || m.function {
        return None;
    }
    let events = mode.contains(TermMode::REPORT_EVENT_TYPES);
    let all = mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC);
    let release = kind == KeyKind::Release;
    if release && !events {
        return None;
    }
    let event = match kind {
        KeyKind::Repeat if events => ":2",
        KeyKind::Release => ":3",
        _ => "",
    };
    // Flags 4 and 16 change nothing alone, and flag 2 only adds repeats and
    // releases: everything else keeps its legacy bytes.
    if !all && !mode.contains(TermMode::DISAMBIGUATE_ESC_CODES) && event.is_empty() {
        let legacy = mode.difference(TermMode::KITTY_KEYBOARD_PROTOCOL);
        return keys::to_bytes(ks, &legacy, option_as_meta);
    }

    let functional = functional(&ks.key);
    // Option composes a character on macOS unless it is Meta; then the
    // program gets that character, and no alt.
    let composed = m.alt
        && cfg!(target_os = "macos")
        && option_as_meta == OptionAsMeta::None
        && functional.is_none()
        && ks.key_char.is_some();
    let alt = m.alt && !composed;
    // 1 + shift(1) + alt(2) + ctrl(4). Super is cmd's bit, and never sent.
    let mods = 1 + (m.shift as u8) + ((alt as u8) << 1) + ((m.control as u8) << 2);

    if let Some((code, trailer)) = functional {
        // Bare Enter, Tab and Backspace stay as they were, and have no
        // release, so a shell left in this mode by a crashed program can
        // still be typed at.
        let plain: Option<&[u8]> = match ks.key.as_str() {
            "enter" => Some(b"\r"),
            "tab" => Some(b"\t"),
            "backspace" => Some(b"\x7f"),
            _ => None,
        };
        if let Some(plain) = plain
            && !all
            && mods == 1
        {
            return (!release).then(|| plain.to_vec());
        }
        return Some(csi(code, None, mods, event, None, trailer));
    }

    let ch = if ks.key == "space" {
        Some(' ')
    } else {
        keys::single_char(&ks.key)
    };
    // What the key types: nothing while ctrl or alt make it a chord.
    let typed = match &ks.key_char {
        _ if m.control || alt => None,
        Some(key_char) => Some(key_char.clone()),
        None => ch.map(|c| if m.shift { keys::shifted(c) } else { c }.to_string()),
    };
    if !all && !release && typed.is_some() {
        return typed.map(String::into_bytes);
    }
    let Some(ch) = ch else {
        // Text with no key to name (a key GPUI has no single character
        // for): there is nothing to report but the text.
        return typed.filter(|_| !release).map(String::into_bytes);
    };
    // GPUI keeps shift only on letters, so the shifted key is the capital.
    let shifted = (m.shift && mode.contains(TermMode::REPORT_ALTERNATE_KEYS))
        .then(|| ch.to_uppercase().next())
        .flatten()
        .filter(|&upper| upper != ch && ch.to_uppercase().count() == 1);
    let text = typed.filter(|text| {
        mode.contains(TermMode::REPORT_ASSOCIATED_TEXT)
            && !release
            && !text.is_empty()
            && !text.chars().any(char::is_control)
    });
    Some(csi(ch as u32, shifted, mods, event, text.as_deref(), 'u'))
}

/// `CSI code:shifted ; mods:event ; text trailer`, leaving out what the
/// protocol lets a terminal leave out.
fn csi(
    code: u32,
    shifted: Option<char>,
    mods: u8,
    event: &str,
    text: Option<&str>,
    trailer: char,
) -> Vec<u8> {
    let second = mods != 1 || !event.is_empty();
    let mut out = String::from("\x1b[");
    // `CSI 1 A` is written `CSI A`.
    if code != 1 || second || text.is_some() {
        out.push_str(&code.to_string());
    }
    if let Some(shifted) = shifted {
        out.push_str(&format!(":{}", shifted as u32));
    }
    if second || text.is_some() {
        out.push(';');
    }
    if second {
        out.push_str(&format!("{mods}{event}"));
    }
    if let Some(text) = text {
        let points: Vec<String> = text.chars().map(|c| (c as u32).to_string()).collect();
        out.push(';');
        out.push_str(&points.join(":"));
    }
    out.push(trailer);
    out.into_bytes()
}

/// The protocol's functional keys: the number and the final byte of their
/// CSI form. F3 is `13 ~` because `CSI R` is a cursor position report.
fn functional(key: &str) -> Option<(u32, char)> {
    Some(match key {
        "escape" => (27, 'u'),
        "enter" => (13, 'u'),
        "tab" => (9, 'u'),
        "backspace" => (127, 'u'),
        "insert" => (2, '~'),
        "delete" => (3, '~'),
        "pageup" => (5, '~'),
        "pagedown" => (6, '~'),
        "up" => (1, 'A'),
        "down" => (1, 'B'),
        "right" => (1, 'C'),
        "left" => (1, 'D'),
        "home" => (1, 'H'),
        "end" => (1, 'F'),
        "f1" => (1, 'P'),
        "f2" => (1, 'Q'),
        "f3" => (13, '~'),
        "f4" => (1, 'S'),
        "f5" => (15, '~'),
        "f6" => (17, '~'),
        "f7" => (18, '~'),
        "f8" => (19, '~'),
        "f9" => (20, '~'),
        "f10" => (21, '~'),
        "f11" => (23, '~'),
        "f12" => (24, '~'),
        _ => {
            // F13 to F35 have private-use codes, in order.
            let n: u32 = key.strip_prefix('f')?.parse().ok()?;
            if !(13..=35).contains(&n) {
                return None;
            }
            (57376 + n - 13, 'u')
        }
    })
}

/// The keys a program has been told are down, so each press gets one release
/// and nothing is released that was never pressed.
#[derive(Default)]
pub struct Held {
    /// The name each key was pressed under, by its [`base`] name.
    down: HashMap<String, String>,
    /// Keys let go while a chord (`ctrl-w …`) held their press back.
    early: HashSet<String>,
}

impl Held {
    /// A press of a key that is already down is a repeat. X11 doesn't mark
    /// them: GPUI drops the release the server makes up and passes the press
    /// on as a first one.
    // ponytail: when X11 delivers that release and press in separate reads
    // GPUI lets the release through and the repeat goes out as a release and
    // a press. Hold releases back a few ms here if that turns out to matter.
    pub fn is_down(&self, key: &str) -> bool {
        self.down.contains_key(&base(key))
    }

    /// The program was sent this key's press. True when its release has
    /// come already, so it is due now: a chord that fell through hands back
    /// the keys it swallowed, by then let go.
    pub fn press(&mut self, key: &str) -> bool {
        let name = base(key);
        if self.early.remove(&name) {
            return true;
        }
        self.down.insert(name, key.to_owned());
        false
    }

    /// The name this key was pressed under, if the program saw its press.
    /// `pending` is the chord in progress, whose presses may come later.
    pub fn release(&mut self, key: &str, pending: &[Keystroke]) -> Option<String> {
        let name = base(key);
        if pending.is_empty() {
            // Whatever a chord held back has been delivered or dropped.
            self.early.clear();
        }
        let pressed = self.down.remove(&name);
        if pressed.is_none() && pending.iter().any(|held_back| base(&held_back.key) == name) {
            self.early.insert(name);
        }
        pressed
    }
}

/// One name for a key whether or not shift is down. GPUI names a symbol key
/// by the character it types, so `1` pressed with shift is `!`, and is `1`
/// again when shift is let go before it.
// ponytail: US layout, like `keys::shifted`. On another layout a symbol key
// let go after shift gets no release, until the pane loses focus.
fn base(key: &str) -> String {
    keys::single_char(key)
        .and_then(|ch| {
            "`1234567890-=[]\\;',./"
                .chars()
                .find(|&unshifted| keys::shifted(unshifted) == ch)
        })
        .map_or_else(|| key.to_owned(), String::from)
}

#[cfg(test)]
mod tests {
    use super::KeyKind::{Press, Release, Repeat};
    use super::*;

    const DISAMBIGUATE: TermMode = TermMode::DISAMBIGUATE_ESC_CODES;
    const EVENTS: TermMode = TermMode::REPORT_EVENT_TYPES;
    const ALTERNATES: TermMode = TermMode::REPORT_ALTERNATE_KEYS;
    const ALL: TermMode = TermMode::REPORT_ALL_KEYS_AS_ESC;
    const TEXT: TermMode = TermMode::REPORT_ASSOCIATED_TEXT;

    /// A keystroke as GPUI delivers it: `typed` is its `key_char`.
    fn ks(source: &str, typed: Option<&str>) -> Keystroke {
        let mut ks = crate::keymap::resolve::parse_keystroke(source).unwrap();
        ks.key_char = typed.map(str::to_owned);
        ks
    }

    #[track_caller]
    fn check(mode: TermMode, rows: &[(&str, Option<&str>, KeyKind, Option<&str>)]) {
        for &(source, typed, kind, want) in rows {
            let got = encode(&ks(source, typed), kind, mode, OptionAsMeta::Both);
            let got = got.map(|bytes| String::from_utf8(bytes).unwrap());
            assert_eq!(got.as_deref(), want, "{source} {kind:?} in {mode:?}");
        }
    }

    #[test]
    fn disambiguate() {
        check(
            DISAMBIGUATE,
            &[
                ("ctrl-i", None, Press, Some("\x1b[105;5u")),
                ("ctrl-[", None, Press, Some("\x1b[91;5u")),
                ("ctrl-shift-x", None, Press, Some("\x1b[120;6u")),
                ("ctrl-space", None, Press, Some("\x1b[32;5u")),
                ("alt-a", Some("å"), Press, Some("\x1b[97;3u")),
                ("a", None, Press, Some("a")),
                ("a", Some("a"), Repeat, Some("a")),
                ("shift-a", Some("A"), Press, Some("A")),
                ("shift-a", None, Press, Some("A")),
                ("space", Some(" "), Press, Some(" ")),
                ("escape", None, Press, Some("\x1b[27u")),
                ("enter", Some("\n"), Press, Some("\r")),
                ("tab", Some("\t"), Press, Some("\t")),
                ("backspace", None, Press, Some("\x7f")),
                ("shift-tab", None, Press, Some("\x1b[9;2u")),
                ("ctrl-enter", None, Press, Some("\x1b[13;5u")),
                ("alt-backspace", None, Press, Some("\x1b[127;3u")),
                ("up", None, Press, Some("\x1b[A")),
                ("ctrl-up", None, Press, Some("\x1b[1;5A")),
                // No ESC b / ESC f here: the program reads alt-left itself.
                ("alt-left", None, Press, Some("\x1b[1;3D")),
                ("pageup", None, Press, Some("\x1b[5~")),
                ("shift-delete", None, Press, Some("\x1b[3;2~")),
                ("f1", None, Press, Some("\x1b[P")),
                ("f3", None, Press, Some("\x1b[13~")),
                ("ctrl-f5", None, Press, Some("\x1b[15;5~")),
                ("f13", None, Press, Some("\x1b[57376u")),
                ("cmd-a", None, Press, None),
                // Releases were not asked for.
                ("ctrl-a", None, Release, None),
                ("ctrl-a", None, Repeat, Some("\x1b[97;5u")),
            ],
        );
    }

    #[test]
    fn event_types() {
        check(
            DISAMBIGUATE | EVENTS,
            &[
                ("ctrl-a", None, Press, Some("\x1b[97;5u")),
                ("ctrl-a", None, Repeat, Some("\x1b[97;5:2u")),
                ("ctrl-a", None, Release, Some("\x1b[97;5:3u")),
                // A text key repeats as its text, and its release is the
                // one event that needs an escape code.
                ("a", Some("a"), Repeat, Some("a")),
                ("a", Some("a"), Release, Some("\x1b[97;1:3u")),
                ("shift-a", Some("A"), Release, Some("\x1b[97;2:3u")),
                ("up", None, Release, Some("\x1b[1;1:3A")),
                ("escape", None, Release, Some("\x1b[27;1:3u")),
                ("enter", Some("\n"), Release, None),
                ("tab", Some("\t"), Release, None),
                ("backspace", None, Release, None),
                ("ctrl-enter", None, Release, Some("\x1b[13;5:3u")),
            ],
        );
    }

    #[test]
    fn alternate_keys() {
        check(
            DISAMBIGUATE | ALTERNATES,
            &[
                ("ctrl-shift-a", None, Press, Some("\x1b[97:65;6u")),
                ("ctrl-a", None, Press, Some("\x1b[97;5u")),
                ("shift-a", Some("A"), Press, Some("A")),
                ("shift-up", None, Press, Some("\x1b[1;2A")),
            ],
        );
    }

    #[test]
    fn all_keys_with_text() {
        check(
            ALL | TEXT,
            &[
                ("a", Some("a"), Press, Some("\x1b[97;;97u")),
                ("shift-a", Some("A"), Press, Some("\x1b[97;2;65u")),
                ("ctrl-a", None, Press, Some("\x1b[97;5u")),
                ("enter", Some("\n"), Press, Some("\x1b[13u")),
                ("tab", Some("\t"), Press, Some("\x1b[9u")),
                ("backspace", None, Press, Some("\x1b[127u")),
                ("up", None, Press, Some("\x1b[A")),
                ("a", Some("a"), Release, None),
            ],
        );
        check(
            ALL,
            &[
                ("a", Some("a"), Press, Some("\x1b[97u")),
                ("a", Some("a"), Repeat, Some("\x1b[97u")),
            ],
        );
        check(
            ALL | TEXT | EVENTS,
            &[
                ("a", Some("a"), Repeat, Some("\x1b[97;1:2;97u")),
                ("a", Some("a"), Release, Some("\x1b[97;1:3u")),
                ("enter", Some("\n"), Release, Some("\x1b[13;1:3u")),
            ],
        );
    }

    #[test]
    fn option_composes_unless_meta() {
        let encode = |ks: &Keystroke| {
            encode(ks, Press, DISAMBIGUATE, OptionAsMeta::None)
                .map(|bytes| String::from_utf8(bytes).unwrap())
        };
        // Option-e e: the composed character arrives as a plain keystroke.
        assert_eq!(encode(&ks("e", Some("é"))).as_deref(), Some("é"));
        let composed = if cfg!(target_os = "macos") {
            "å"
        } else {
            "\x1b[97;3u"
        };
        assert_eq!(encode(&ks("alt-a", Some("å"))).as_deref(), Some(composed));
        // Nothing composes with ctrl held, or on a functional key.
        assert_eq!(
            encode(&ks("ctrl-alt-a", None)).as_deref(),
            Some("\x1b[97;7u")
        );
        assert_eq!(
            encode(&ks("alt-enter", Some("\n"))).as_deref(),
            Some("\x1b[13;3u")
        );
    }

    #[test]
    fn legacy_bytes_without_the_flags_that_change_them() {
        let legacy = |ks: &Keystroke, mode: TermMode| keys::to_bytes(ks, &mode, OptionAsMeta::Both);
        for source in ["ctrl-i", "escape", "alt-b", "shift-tab", "up", "f3", "a"] {
            let ks = ks(source, None);
            let want = legacy(&ks, TermMode::APP_CURSOR);
            for flags in [TermMode::empty(), EVENTS, ALTERNATES, TEXT] {
                let mode = TermMode::APP_CURSOR | flags;
                assert_eq!(legacy(&ks, mode), want, "{source} in {flags:?}");
                assert_eq!(
                    encode(&ks, Press, mode, OptionAsMeta::Both),
                    want,
                    "{source} in {flags:?}"
                );
            }
            assert_eq!(
                encode(&ks, Release, TermMode::empty(), OptionAsMeta::Both),
                None
            );
        }
        // Flag 2 alone still reports the release.
        assert_eq!(
            encode(&ks("ctrl-a", None), Release, EVENTS, OptionAsMeta::Both),
            Some(b"\x1b[97;5:3u".to_vec())
        );
    }

    #[test]
    fn presses_and_releases_pair_up() {
        let mut held = Held::default();
        // Shift let go first: the release arrives under the unshifted name.
        assert!(!held.press("!"));
        assert_eq!(held.release("1", &[]), Some("!".into()));
        assert_eq!(held.release("1", &[]), None);
        // And the other way round.
        held.press("1");
        assert_eq!(held.release("!", &[]), Some("1".into()));

        // Down again with no release in between: a repeat.
        assert!(!held.is_down("w"));
        held.press("w");
        assert!(held.is_down("w"));
        assert_eq!(held.release("w", &[]), Some("w".into()));

        // `ctrl-w` waits for the rest of a chord, `w` is let go, the chord
        // falls through: the press arrives owing its release.
        let chord = [ks("ctrl-w", None)];
        assert_eq!(held.release("w", &chord), None);
        assert!(held.press("w"));
        assert!(!held.is_down("w"));

        // A chord that ran its binding leaves nothing owed.
        assert_eq!(held.release("w", &chord), None);
        assert_eq!(held.release("h", &[]), None);
        assert!(!held.press("w"));
    }
}
