//! Text that is composed before it's typed: by an input method (Chinese,
//! Japanese, Korean), or by a dead key and the letter after it (`´` `e`). The
//! platform shows it to us as it changes, then commits it.
//!
//! Ordinary keys don't come this way. They reach `on_key_down` first, which
//! stops them there; GPUI gives the input handler only what nobody stopped,
//! and what an input method asks for.

use std::cell::Cell;
use std::ops::Range;
use std::time::Instant;

use alacritty_terminal::grid::Scroll;
use alacritty_terminal::term::TermMode;
use gpui::{
    App, Bounds, Context, Entity, InputHandler, KeyDownEvent, Pixels, Point, UTF16Selection,
    Window, point, px, size,
};
use unicode_width::UnicodeWidthChar;

use super::keys::single_char;
use super::{TerminalEvent, TerminalPane};
use crate::config::schema::OptionAsMeta;

/// Text being composed. It's shown where it will go, but isn't sent to the
/// shell, or part of a text field, until it's committed.
#[derive(Debug, Clone, PartialEq)]
pub struct Marked {
    pub text: String,
    /// The part being converted, or else where the caret is. In bytes.
    pub selected: Range<usize>,
}

impl Marked {
    /// `selected` is as the platform has it, in UTF-16 units. No text is how
    /// a composition is called off.
    pub fn new(text: &str, selected: Option<Range<usize>>) -> Option<Self> {
        let selected = selected.map_or(text.len()..text.len(), |s| {
            byte_at(text, s.start)..byte_at(text, s.end)
        });
        (!text.is_empty()).then(|| Self {
            text: text.to_owned(),
            selected,
        })
    }

    /// The column it's drawn from: the cursor's, or further left when it would
    /// run off the right edge from there. Text wider than the pane starts off
    /// the left edge, but never with the part being converted out of sight.
    pub(super) fn start(&self, cursor: usize, width: usize) -> i32 {
        let edge = width as i32 - columns(&self.text) as i32;
        let converted = columns(&self.text[..self.selected.start]) as i32;
        (cursor as i32).min(edge).max(-converted)
    }
}

/// The byte offset of a UTF-16 one, or the end of `text` if it's past that.
pub fn byte_at(text: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (byte, c) in text.char_indices() {
        if units >= utf16 {
            return byte;
        }
        units += c.len_utf16();
    }
    text.len()
}

pub fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// How many columns `text` takes in the grid: the emulator's own rule, a
/// character at a time.
pub(super) fn columns(text: &str) -> usize {
    text.chars().filter_map(UnicodeWidthChar::width).sum()
}

/// Whether this is a dead key being pressed, or any other key that only adds
/// to what's being composed. Its handler has to leave it alone: the system has
/// it already, or gets it next, and the input handler hears what came of it.
pub fn is_dead_key(event: &KeyDownEvent) -> bool {
    let ks = &event.keystroke;
    if ks.key_char.is_none() {
        // Linux. GPUI has composed by now, but still hands out the key, named
        // for what a US keyboard has there: `'`, or `[` for a French `^`.
        let m = ks.modifiers;
        let chord = m.control || m.alt || m.platform || m.function;
        return !chord && single_char(&ks.key).is_some();
    }
    // macOS. GPUI fills in the bare accent as if it had been typed (and for
    // Option-e on a US layout, a no-break space after it), so only the event
    // tells. Replaying the keys of a chord that came to nothing, GPUI sets
    // `prefer_character_input`: those aren't the key being pressed.
    !event.prefer_character_input && system::key_types_nothing()
}

thread_local! {
    /// Whether the system is composing, going by what it last told a handler.
    static COMPOSING: Cell<bool> = const { Cell::new(false) };
}

/// Each handler notes here what it's told to show as being composed.
pub fn note_composing(text: &str) {
    COMPOSING.set(!text.is_empty());
}

/// End what the system is composing, if it is: the pane or field it was for
/// has dropped it, or lost focus. The system isn't told of that, and would
/// leave its candidates up, then put the rest of the word, accent and all,
/// wherever the next key goes.
pub fn stop_composing() {
    if COMPOSING.replace(false) {
        system::stop_composing();
    }
}

/// What a handler answers when asked what's being composed. GPUI asks before
/// every key, and an input method gets the key first if there is anything.
pub fn marked_range(range: Option<Range<usize>>, window: &Window) -> Option<Range<usize>> {
    if range.is_none() {
        stop_composing();
    }
    // Shortcuts are the app's, and an input method would keep them.
    range.filter(|_| !window.modifiers().platform)
}

#[cfg(target_os = "macos")]
#[allow(unexpected_cfgs)] // objc's macros test a cfg rustc doesn't know
mod system {
    use objc::runtime::Object;
    use objc::{class, msg_send, sel, sel_impl};

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {
        /// Null until there is an application: never, in tests.
        static NSApp: *mut Object;
    }
    const KEY_DOWN: usize = 10;

    /// Whether the key being pressed has no characters: a dead key.
    pub fn key_types_nothing() -> bool {
        unsafe {
            if NSApp.is_null() {
                return false;
            }
            let pressed: *mut Object = msg_send![NSApp, currentEvent];
            if pressed.is_null() {
                return false;
            }
            // Only a key event may be asked for its characters.
            let kind: usize = msg_send![pressed, type];
            if kind != KEY_DOWN {
                return false;
            }
            let characters: *mut Object = msg_send![pressed, characters];
            let length: usize = msg_send![characters, length];
            length == 0
        }
    }

    /// Both halves are needed. Without the discard, Japanese carries on with
    /// what it had (`か`, then `かk`). Without the rest, a context that had a
    /// dead key was seen to swallow every key until it was activated again.
    pub fn stop_composing() {
        unsafe {
            if NSApp.is_null() {
                return;
            }
            let context: *mut Object = msg_send![class!(NSTextInputContext), currentInputContext];
            if !context.is_null() {
                let _: () = msg_send![context, discardMarkedText];
                let _: () = msg_send![context, deactivate];
                let _: () = msg_send![context, activate];
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod system {
    pub fn key_types_nothing() -> bool {
        false
    }

    pub fn stop_composing() {}
}

impl TerminalPane {
    /// Whether text goes to the shell. Search and copy mode take the keys
    /// themselves, and an exited shell takes nothing.
    pub(super) fn takes_text(&self) -> bool {
        self.search.is_none() && self.vi.is_none() && self.child_exited.is_none()
    }

    /// Whether a key may start composing, rather than go to the program as
    /// it is: not with Option held as Meta, nor for a program that asked for
    /// every key as an escape code.
    pub(super) fn composes(&self, alt: bool) -> bool {
        let meta = alt && self.config.shell.option_as_meta != OptionAsMeta::None;
        let all_keys = self.session.as_ref().is_some_and(|session| {
            let mode = *session.term.lock().mode();
            mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC)
        });
        !meta && !all_keys
    }

    /// Show `text` at the cursor as being composed; none ends it, and sends
    /// nothing.
    fn mark_text(&mut self, text: &str, selected: Option<Range<usize>>, cx: &mut Context<Self>) {
        self.marked = Marked::new(text, selected).filter(|_| self.takes_text());
        if self.marked.is_some()
            && let Some(session) = &self.session
        {
            // As typing does: the cursor it's shown at may be out of sight.
            session.term.lock().scroll_display(Scroll::Bottom);
        }
        cx.notify();
    }

    /// Type `text`, in place of what was being composed.
    fn commit_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
        if text.is_empty() || !self.takes_text() {
            return;
        }
        // Dictation can say "new line", which a PTY expects as Enter's CR.
        let bytes = text.replace('\n', "\r").into_bytes();
        if self.broadcast {
            cx.emit(TerminalEvent::Input(bytes.clone()));
        }
        self.write_raw(bytes);
        self.last_input = Instant::now();
        self.blink_show = true;
    }

    /// The cell that UTF-16 offset `at` of the composed text is drawn in, or
    /// the cursor's when there is none. Candidates are listed beside it.
    fn composed_cell(&self, at: usize) -> Option<Bounds<Pixels>> {
        let layout = self.last_layout?;
        let (row, cursor) = layout.cursor;
        let col = self.marked.as_ref().map_or(cursor as i32, |marked| {
            let before = &marked.text[..byte_at(&marked.text, at)];
            marked.start(cursor, self.size.columns) + columns(before) as i32
        });
        let padding = &self.config.window.padding;
        let offset = point(
            px(padding.x + col as f32 * layout.cell_width),
            px(padding.y + row as f32 * layout.cell_height),
        );
        Some(Bounds {
            origin: layout.bounds.origin + offset,
            size: size(px(layout.cell_width), px(layout.cell_height)),
        })
    }
}

/// The platform's way to put text in a pane. To it, the composed text is the
/// whole document: the grid isn't text it may read or edit.
pub(super) struct TerminalInputHandler {
    pub pane: Entity<TerminalPane>,
}

impl InputHandler for TerminalInputHandler {
    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<UTF16Selection> {
        let marked = self.pane.read(cx).marked.as_ref();
        let range = marked.map_or(0..0, |marked| {
            let units = |byte| utf16_len(&marked.text[..byte]);
            units(marked.selected.start)..units(marked.selected.end)
        });
        Some(UTF16Selection {
            range,
            reversed: false,
        })
    }

    fn marked_text_range(&mut self, window: &mut Window, cx: &mut App) -> Option<Range<usize>> {
        let marked = self.pane.read(cx).marked.as_ref();
        marked_range(marked.map(|marked| 0..utf16_len(&marked.text)), window)
    }

    fn text_for_range(
        &mut self,
        range: Range<usize>,
        _adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<String> {
        let text = &self.pane.read(cx).marked.as_ref()?.text;
        Some(text[byte_at(text, range.start)..byte_at(text, range.end)].to_owned())
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut App,
    ) {
        note_composing("");
        self.pane.update(cx, |pane, cx| pane.commit_text(text, cx));
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut App,
    ) {
        note_composing(text);
        self.pane
            .update(cx, |pane, cx| pane.mark_text(text, selected, cx));
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut App) {
        note_composing("");
        self.pane
            .update(cx, |pane, cx| pane.mark_text("", None, cx));
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<Bounds<Pixels>> {
        self.pane.read(cx).composed_cell(range.start)
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<usize> {
        None
    }

    /// A held key repeats (`j` in vim) rather than offering accents.
    fn apple_press_and_hold_enabled(&mut self) -> bool {
        false
    }

    /// Asked only while an input method is selected: choosing one means
    /// typing in its language, so it gets `k` before the program does.
    fn prefers_ime_for_printable_keys(&mut self, window: &mut Window, cx: &mut App) -> bool {
        self.pane.read(cx).composes(window.modifiers().alt)
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::time::Duration;

    use gpui::{TestAppContext, VisualTestContext};

    use super::super::PaneSession;
    use super::*;
    use crate::config::{Config, Theme};
    use crate::paths::TempDir;

    /// A focused pane whose program writes what it's sent to the file.
    fn pane<'a>(
        cx: &'a mut TestAppContext,
        dir: &Path,
        config: Config,
    ) -> (Entity<TerminalPane>, PathBuf, &'a mut VisualTestContext) {
        let typed = dir.join("typed");
        let script = "stty raw -echo; exec cat > \"$0\"";
        let command = ["sh", "-c", script, &typed.to_string_lossy()].map(str::to_owned);
        let theme = Rc::new(Theme::resolve(&config.colors, true));
        let (pane, cx) = cx.add_window_view(|window, cx| {
            let (dir, command) = (dir.to_owned(), Some(command.to_vec()));
            let launch = PaneSession::default();
            TerminalPane::new(Rc::new(config), theme, dir, command, launch, window, cx)
        });
        cx.update(|window, cx| {
            window.activate_window();
            window.focus(&pane.read(cx).focus_handle.clone(), cx);
        });
        wait(|| typed.exists());
        cx.run_until_parked();
        (pane, typed, cx)
    }

    fn pressed(key: &str, key_char: Option<&str>, is_held: bool) -> KeyDownEvent {
        KeyDownEvent {
            keystroke: gpui::Keystroke {
                key: key.into(),
                key_char: key_char.map(str::to_owned),
                ..Default::default()
            },
            is_held,
            prefer_character_input: false,
        }
    }

    fn wait(done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "the pane's program is stuck");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[gpui::test]
    fn what_is_typed_and_composed_arrives_once(cx: &mut TestAppContext) {
        let dir = TempDir::new("input-once");
        let (pane, typed, cx) = pane(cx, &dir.0, Config::default());
        let mut input = TerminalInputHandler { pane: pane.clone() };

        // A key nobody stops is given to the input handler as well.
        cx.simulate_keystrokes("a cmd-a");
        cx.update(|window, cx| {
            input.replace_and_mark_text_in_range(None, "に", Some(1..1), window, cx);
            input.replace_and_mark_text_in_range(None, "にほ", Some(0..2), window, cx);
            assert_eq!(input.marked_text_range(window, cx), Some(0..2));
            let selected = input.selected_text_range(true, window, cx).unwrap();
            assert_eq!(selected.range, 0..2);
            let text = input.text_for_range(1..9, &mut None, window, cx);
            assert_eq!(text.as_deref(), Some("ほ"));
            input.replace_text_in_range(None, "日本", window, cx);
            assert_eq!(input.marked_text_range(window, cx), None);

            // Called off, each way a platform has of saying so.
            for off in 0..3 {
                input.replace_and_mark_text_in_range(None, "か", None, window, cx);
                match off {
                    0 => input.unmark_text(window, cx),
                    1 => input.replace_and_mark_text_in_range(None, "", None, window, cx),
                    _ => input.replace_text_in_range(Some(0..1), "", window, cx),
                }
                assert!(pane.read(cx).marked.is_none());
            }
            input.replace_and_mark_text_in_range(None, "´", None, window, cx);
        });
        // Linux: `´` is shown, its key arrives all the same (and repeats, if
        // it's held), then `é` does as a key.
        for (key, key_char, is_held) in [
            ("'", None, false),
            ("'", None, true),
            ("eacute", Some("é"), false),
        ] {
            let marked = pane.read_with(cx, |pane, _| pane.marked.is_some());
            assert!(marked, "{key}");
            cx.simulate_event(pressed(key, key_char, is_held));
        }
        assert!(pane.read_with(cx, |pane, _| pane.marked.is_none()));
        cx.simulate_keystrokes("z");

        let read = || std::fs::read_to_string(&typed).unwrap();
        wait(|| read().ends_with('z'));
        assert_eq!(read(), "a日本éz");
    }

    #[gpui::test]
    fn candidates_are_listed_beside_the_text_they_replace(cx: &mut TestAppContext) {
        let dir = TempDir::new("input-bounds");
        let (pane, _, cx) = pane(cx, &dir.0, Config::default());
        let mut input = TerminalInputHandler { pane: pane.clone() };
        cx.update(|window, cx| {
            let layout = pane.read(cx).last_layout.unwrap();
            let mut x = |at: usize, cx: &mut App| {
                let bounds = input.bounds_for_range(at..at, window, cx).unwrap();
                f32::from(bounds.origin.x - layout.bounds.origin.x) / layout.cell_width
            };
            let cursor = x(0, cx);
            pane.update(cx, |pane, cx| pane.mark_text("aに😀b", None, cx));
            // One column, two, then two for what is two units of UTF-16.
            let cols: Vec<f32> = [1, 2, 4, 5].map(|at| x(at, cx) - cursor).to_vec();
            for (col, expected) in cols.iter().zip([1.0, 3.0, 5.0, 6.0]) {
                assert!((col - expected).abs() < 0.01, "{cols:?}");
            }
        });
        // Drawn with a part being converted, and longer than the pane.
        for text in ["にほん", &"に".repeat(500)] {
            pane.update(cx, |pane, cx| pane.mark_text(text, Some(1..3), cx));
            cx.run_until_parked();
        }
        // Too long to fit right of the cursor, it ends at the edge instead.
        let start = |text: &str, selected, cursor| {
            let marked = Marked::new(text, selected).unwrap();
            marked.start(cursor, 80)
        };
        assert_eq!(start("にほん", None, 70), 70);
        assert_eq!(start("にほん", None, 78), 74);
        // Wider than the pane: the end shows, or the part being converted.
        let long = "に".repeat(50);
        assert_eq!(start(&long, None, 78), -20);
        assert_eq!(start(&long, Some(3..5), 78), -6);
    }

    #[gpui::test]
    fn nothing_is_composed_from_keys_meant_as_they_are(cx: &mut TestAppContext) {
        let dir = TempDir::new("input-raw");
        let mut config = Config::default();
        config.shell.option_as_meta = OptionAsMeta::Both;
        let (pane, typed, cx) = pane(cx, &dir.0, config);
        let prefers = |cx: &mut VisualTestContext| {
            let mut input = TerminalInputHandler { pane: pane.clone() };
            cx.update(|window, cx| {
                let help = input.text_input_configuration(window, cx);
                assert!(!help.autocorrect && !help.suggestions);
                input.prefers_ime_for_printable_keys(window, cx)
            })
        };
        assert!(prefers(cx));
        assert!(!pane.read_with(cx, |pane, _| pane.composes(true)), "Meta");
        // Option-e on a US layout, as GPUI has it.
        let mut option_e = pressed("e", Some("´\u{a0}"), false);
        option_e.keystroke.modifiers.alt = true;
        cx.simulate_event(option_e);
        let read = || std::fs::read_to_string(&typed).unwrap();
        wait(|| read().ends_with('e'));
        assert_eq!(read(), "\x1be");

        // The program asks for every key as an escape code.
        pane.read_with(cx, |pane, _| {
            use alacritty_terminal::vte::ansi::{
                Handler, KeyboardModes, KeyboardModesApplyBehavior,
            };
            let all = KeyboardModes::REPORT_ALL_KEYS_AS_ESC;
            let mut term = pane.session.as_ref().unwrap().term.lock();
            term.set_keyboard_mode(all, KeyboardModesApplyBehavior::Union);
        });
        assert!(!prefers(cx));
    }

    #[gpui::test]
    fn search_ends_a_composition(cx: &mut TestAppContext) {
        let dir = TempDir::new("input-search");
        let (pane, typed, cx) = pane(cx, &dir.0, Config::default());
        let mut input = TerminalInputHandler { pane: pane.clone() };
        cx.update(|window, cx| {
            input.replace_and_mark_text_in_range(None, "か", None, window, cx);
        });
        cx.dispatch_action(crate::keymap::actions::Search);
        cx.run_until_parked();
        assert!(pane.read_with(cx, |pane, _| pane.marked.is_none()));
        assert!(!COMPOSING.get(), "the system hears of it");
        cx.update(|window, cx| input.replace_text_in_range(None, "か", window, cx));
        cx.dispatch_action(crate::keymap::actions::Search);
        cx.simulate_keystrokes("z");
        let read = || std::fs::read_to_string(&typed).unwrap();
        wait(|| read().ends_with('z'));
        assert_eq!(read(), "z", "not typed at the shell behind the search bar");
    }

    #[gpui::test]
    fn shortcuts_work_while_composing(cx: &mut TestAppContext) {
        let dir = TempDir::new("input-shortcut");
        let (pane, _, cx) = pane(cx, &dir.0, Config::default());
        let mut input = TerminalInputHandler { pane: pane.clone() };
        let mut asked = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| input.marked_text_range(window, cx))
        };
        cx.update(|window, cx| {
            let mut input = TerminalInputHandler { pane: pane.clone() };
            input.replace_and_mark_text_in_range(None, "か", None, window, cx);
        });
        cx.simulate_modifiers_change(gpui::Modifiers::command());
        assert_eq!(asked(cx), None);
        // One that leads nowhere leaves the composition as it was.
        cx.simulate_modifiers_change(gpui::Modifiers::none());
        assert_eq!(asked(cx), Some(0..1));
        assert!(COMPOSING.get());

        // One that moves the focus ends it.
        cx.update(|window, cx| window.blur(cx));
        cx.run_until_parked();
        assert!(pane.read_with(cx, |pane, _| pane.marked.is_none()));
        assert!(!COMPOSING.get());

        // Whatever else dropped one, the next key finds out.
        note_composing("か");
        assert_eq!(asked(cx), None);
        assert!(!COMPOSING.get());
    }

    #[test]
    fn utf16_offsets_become_bytes() {
        let text = "aに😀b";
        let bytes: Vec<usize> = (0..7).map(|at| byte_at(text, at)).collect();
        // 3 is halfway through the emoji: the far side of it.
        assert_eq!(bytes, [0, 1, 4, 8, 8, 9, 9]);
        assert_eq!(utf16_len(text), 5);
    }
}
