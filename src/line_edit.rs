//! A one-line text field with a cursor, for the small inputs that live in
//! footers and overlays. Owns the editing keys so each input doesn't have to.

use std::ops::Range;

use gpui::prelude::FluentBuilder;
use gpui::{
    App, Bounds, Context, Div, Entity, FocusHandle, HighlightStyle, InputHandler,
    InteractiveElement, IntoElement, Keystroke, MouseButton, MouseDownEvent, MouseMoveEvent,
    ParentElement, Pixels, Point, SharedString, Styled, StyledText, TextLayout, UTF16Selection,
    UnderlineStyle, Window, canvas, div, fill, px, size,
};

use crate::config::Theme;
use crate::terminal::colors::blend;
use crate::terminal::input::{Marked, byte_at, marked_range, note_composing, utf16_len};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LineEdit {
    pub text: String,
    /// In chars, not bytes.
    cursor: usize,
    /// The other end of the selection, in chars. Nothing is selected when
    /// it's `None` or where the cursor is.
    anchor: Option<usize>,
    /// What an input method or a dead key is composing. It's drawn in place
    /// of the selection, or at the cursor, and is no part of `text` until
    /// it's committed: nobody filters by, or saves, half a word.
    marked: Option<Marked>,
}

impl LineEdit {
    /// Start with `text` and the cursor at its end.
    pub fn new(text: String) -> Self {
        let cursor = text.chars().count();
        Self {
            text,
            cursor,
            ..Self::default()
        }
    }

    /// Start with `text` and the cursor at its start — for prefilled paths
    /// that most often get a directory typed in front.
    pub fn at_start(text: String) -> Self {
        Self {
            text,
            ..Self::default()
        }
    }

    fn byte(&self, at: usize) -> usize {
        self.text
            .char_indices()
            .nth(at)
            .map_or(self.text.len(), |(b, _)| b)
    }

    /// The far edge of the word before or after the cursor: across any
    /// separators first, then across the word. Punctuation separates, so a
    /// path moves a component at a time.
    fn word_edge(&self, forward: bool) -> usize {
        let chars: Vec<char> = self.text.chars().collect();
        let mut at = self.cursor;
        for in_word in [false, true] {
            loop {
                let next = if forward { Some(at) } else { at.checked_sub(1) };
                match next.and_then(|i| chars.get(i)) {
                    Some(c) if c.is_alphanumeric() == in_word => {
                        at = if forward { at + 1 } else { at - 1 }
                    }
                    _ => break,
                }
            }
        }
        at
    }

    /// Remove the chars in `from..to` and leave the cursor where they were.
    fn delete(&mut self, from: usize, to: usize) {
        let (b, e) = (self.byte(from), self.byte(to));
        self.text.replace_range(b..e, "");
        self.cursor = from;
        self.anchor = None;
    }

    /// The selection in chars, low end first, if there is one.
    fn selected(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor.filter(|a| *a != self.cursor)?;
        Some((anchor.min(self.cursor), anchor.max(self.cursor)))
    }

    /// The selection in bytes, if there is one.
    pub fn selection(&self) -> Option<Range<usize>> {
        let (from, to) = self.selected()?;
        Some(self.byte(from)..self.byte(to))
    }

    pub fn selected_text(&self) -> Option<&str> {
        self.selection().map(|range| &self.text[range])
    }

    pub fn select_all(&mut self) {
        self.anchor = Some(0);
        self.cursor = self.text.chars().count();
    }

    /// Type or paste `text` at the cursor, over the selection if there is
    /// one. The field is one line, so line breaks become spaces.
    pub fn insert(&mut self, text: &str) {
        if let Some((from, to)) = self.selected() {
            self.delete(from, to);
        }
        self.anchor = None;
        let text = text.replace(['\r', '\n'], " ");
        self.text.insert_str(self.byte(self.cursor), &text);
        self.cursor += text.chars().count();
    }

    /// Put the cursor at byte offset `byte`, as a click there does; `extend`
    /// selects up to it from where the cursor was, as a drag or shift-click
    /// does.
    pub fn click(&mut self, byte: usize, extend: bool) {
        if extend {
            self.anchor.get_or_insert(self.cursor);
        } else {
            self.anchor = None;
        }
        self.cursor = self
            .text
            .char_indices()
            .take_while(|(b, _)| *b < byte)
            .count();
    }

    pub fn composing(&self) -> bool {
        self.marked.is_some()
    }

    /// The text as it's drawn, with what's being composed in its place, and
    /// where in it that is. To an input method this is the whole document.
    fn shown(&self) -> (String, Option<Range<usize>>) {
        let mut text = self.text.clone();
        let Some(marked) = &self.marked else {
            return (text, None);
        };
        let at = self.byte(self.cursor);
        let over = self.selection().unwrap_or(at..at);
        let start = over.start;
        text.replace_range(over, &marked.text);
        (text, Some(start..start + marked.text.len()))
    }

    /// Select a range an input method gave, in UTF-16 units.
    fn select(&mut self, range: Range<usize>) {
        let chars = |at| self.text[..byte_at(&self.text, at)].chars().count();
        (self.anchor, self.cursor) = (Some(chars(range.start)), chars(range.end));
    }

    /// Show `text` as being composed, over `range` if there is one. None ends
    /// it, and leaves the field as it was.
    fn mark(&mut self, range: Option<Range<usize>>, text: &str, selected: Option<Range<usize>>) {
        if let Some(range) = range.filter(|_| self.marked.is_none()) {
            self.select(range);
        }
        self.marked = Marked::new(text, selected);
    }

    /// Put `text` in place of what was being composed, or else of `range`.
    fn commit(&mut self, range: Option<Range<usize>>, text: &str) {
        let composed = self.marked.take().is_some();
        match range.filter(|_| !composed) {
            Some(range) => self.select(range),
            // Called off: whatever was selected is still there.
            None if text.is_empty() => return,
            None => {}
        }
        self.insert(text);
    }

    /// Apply an editing key. Returns whether it was one; anything else
    /// (enter, escape) is the caller's.
    pub fn handle(&mut self, ks: &Keystroke) -> bool {
        let handled = self.edit(ks);
        if handled {
            // Linux composes dead keys itself, and the `é` comes as a key.
            self.marked = None;
        }
        handled
    }

    fn edit(&mut self, ks: &Keystroke) -> bool {
        let m = ks.modifiers;
        let len = self.text.chars().count();
        // Word-wise: option on macOS, control everywhere else.
        let word = m.alt || (m.control && !cfg!(target_os = "macos"));
        let sel = self.selected();
        // Shift selects as it moves; without it the selection is dropped.
        let to = match ks.key.as_str() {
            "left" if m.platform => 0,
            "right" if m.platform => len,
            "left" if word => self.word_edge(false),
            "right" if word => self.word_edge(true),
            // A plain arrow leaves a selection by the end it points at.
            "left" => match sel {
                Some((from, _)) if !m.shift => from,
                _ => self.cursor.saturating_sub(1),
            },
            "right" => match sel {
                Some((_, to)) if !m.shift => to,
                _ => (self.cursor + 1).min(len),
            },
            "home" => 0,
            "end" => len,
            "a" if m.control => 0,
            "e" if m.control => len,
            key => {
                match (key, sel) {
                    ("backspace" | "delete", Some((from, to))) => self.delete(from, to),
                    ("backspace", _) if m.platform => self.delete(0, self.cursor),
                    ("backspace", _) if word => self.delete(self.word_edge(false), self.cursor),
                    ("backspace", _) => self.delete(self.cursor.saturating_sub(1), self.cursor),
                    ("delete", _) if word => self.delete(self.cursor, self.word_edge(true)),
                    ("delete", _) => self.delete(self.cursor, (self.cursor + 1).min(len)),
                    _ => {
                        let plain = !m.platform && !m.control && !m.function;
                        let Some(c) = ks.key_char.as_deref().filter(|_| plain) else {
                            return false;
                        };
                        self.insert(c);
                    }
                }
                return true;
            }
        };
        if m.shift {
            self.anchor.get_or_insert(self.cursor);
        } else {
            self.anchor = None;
        }
        self.cursor = to;
        true
    }

    /// The text either side of the cursor.
    #[cfg(test)]
    fn split(&self) -> (&str, &str) {
        self.text.split_at(self.byte(self.cursor))
    }
}

/// The byte offset in a laid-out field's text nearest to `position`.
fn index_at(layout: &TextLayout, position: Point<Pixels>) -> usize {
    let Some(line) = layout.line_layout_for_index(0) else {
        return 0;
    };
    let position = position - layout.bounds().origin;
    match line.closest_index_for_position(position, layout.line_height()) {
        Ok(ix) | Err(ix) => ix,
    }
}

/// The platform's way to put text in a field: what an input method or a dead
/// key composed, or the emoji picker's pick. Typed keys don't come this way,
/// `LineEdit::handle` takes them.
struct FieldInput<V> {
    view: Entity<V>,
    get: fn(&mut V) -> Option<&mut LineEdit>,
    changed: fn(&mut V, &mut Context<V>),
    /// The field as last drawn, to list candidates beside.
    layout: TextLayout,
}

impl<V: 'static> FieldInput<V> {
    fn read<R>(&self, cx: &mut App, read: impl FnOnce(&LineEdit) -> R) -> Option<R> {
        self.view
            .update(cx, |view, _| (self.get)(view).map(|edit| read(edit)))
    }

    /// Apply `edit`, and let the view know if that changed the text.
    fn edit(&self, cx: &mut App, edit: impl FnOnce(&mut LineEdit)) {
        self.view.update(cx, |view, cx| {
            let Some(line) = (self.get)(view) else { return };
            let before = line.text.clone();
            edit(line);
            if line.text != before {
                (self.changed)(view, cx);
            }
            cx.notify();
        });
    }
}

impl<V: 'static> InputHandler for FieldInput<V> {
    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<UTF16Selection> {
        self.read(cx, |edit| {
            let (text, marked) = edit.shown();
            let at = edit.byte(edit.cursor);
            let range = match (marked, &edit.marked) {
                (Some(at), Some(marked)) => {
                    at.start + marked.selected.start..at.start + marked.selected.end
                }
                _ => edit.selection().unwrap_or(at..at),
            };
            UTF16Selection {
                reversed: edit.marked.is_none() && at == range.start && !range.is_empty(),
                range: utf16_len(&text[..range.start])..utf16_len(&text[..range.end]),
            }
        })
    }

    fn marked_text_range(&mut self, window: &mut Window, cx: &mut App) -> Option<Range<usize>> {
        let marked = self.read(cx, |edit| {
            let (text, marked) = edit.shown();
            marked.map(|at| utf16_len(&text[..at.start])..utf16_len(&text[..at.end]))
        });
        marked_range(marked.flatten(), window)
    }

    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<String> {
        self.read(cx, |edit| {
            let (text, _) = edit.shown();
            let (start, end) = (byte_at(&text, range.start), byte_at(&text, range.end));
            *adjusted = Some(utf16_len(&text[..start])..utf16_len(&text[..end]));
            text[start..end].to_owned()
        })
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut App,
    ) {
        note_composing("");
        self.edit(cx, |edit| edit.commit(range, text));
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut App,
    ) {
        note_composing(text);
        self.edit(cx, |edit| edit.mark(range, text, selected));
    }

    /// A click ends a composition this way. The text stays, as it does in any
    /// other app's fields.
    fn unmark_text(&mut self, _: &mut Window, cx: &mut App) {
        note_composing("");
        self.edit(cx, |edit| {
            if let Some(marked) = edit.marked.take() {
                edit.insert(&marked.text);
            }
        });
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<Bounds<Pixels>> {
        let at = self.read(cx, |edit| byte_at(&edit.shown().0, range.start))?;
        // Text just composed hasn't been drawn yet.
        let origin = self.layout.position_for_index(at.min(self.layout.len()))?;
        Some(Bounds::new(
            origin,
            size(px(1.5), self.layout.line_height()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<usize> {
        None
    }

    /// Asked only while an input method is selected, which then gets the keys
    /// first: a field is always for typing in.
    fn prefers_ime_for_printable_keys(&mut self, _: &mut Window, _: &mut App) -> bool {
        true
    }
}

/// Draws nothing, and gives a field the text the platform has for it while
/// `focus` is focused. `render` has one; on its own, it's for a field that
/// opens when typed in. `layout` is the text candidates are listed beside.
pub fn listen<V: 'static>(
    edit: &LineEdit,
    layout: TextLayout,
    cx: &Context<V>,
    focus: &FocusHandle,
    get: fn(&mut V) -> Option<&mut LineEdit>,
    changed: fn(&mut V, &mut Context<V>),
) -> impl IntoElement {
    let (focus, composing) = (focus.clone(), edit.composing());
    let input = FieldInput {
        view: cx.entity(),
        get,
        changed,
        layout,
    };
    canvas(
        |_, _, _| (),
        move |_, _, window, cx| {
            if focus.is_focused(window) {
                window.handle_input(&focus, input, cx);
            } else if composing {
                // The rest of it went wherever the focus did.
                cx.defer(move |cx| input.edit(cx, |edit| edit.marked = None));
            }
        },
    )
    .absolute()
    .size_0()
}

/// Draw `edit` — its text, wrapped when it's longer than the field, its
/// selection, and a thin caret (a glyph would take a whole monospace cell) —
/// or a dimmed placeholder. Clicking moves the cursor and dragging selects,
/// in whichever field `get` finds on the view. While `focus` is focused, text
/// from an input method goes there too; `changed` hears of it.
pub fn render<V: 'static>(
    edit: &LineEdit,
    placeholder: &'static str,
    theme: &Theme,
    cx: &Context<V>,
    focus: &FocusHandle,
    get: fn(&mut V) -> Option<&mut LineEdit>,
    changed: fn(&mut V, &mut Context<V>),
) -> Div {
    let (shown, marked) = edit.shown();
    let empty = shown.is_empty();
    let text: SharedString = match (empty, placeholder) {
        (false, _) => shown.into(),
        // Still a line to lay out, so the caret has somewhere to be.
        (true, "") => " ".into(),
        (true, _) => placeholder.into(),
    };
    let mut styled = StyledText::new(text);
    let selection = HighlightStyle {
        background_color: Some(theme.selection_bg),
        color: theme.selection_fg,
        ..Default::default()
    };
    let mut caret_at = edit.byte(edit.cursor);
    if let (Some(at), Some(marked)) = (marked, &edit.marked) {
        // Underlined, with the part being converted selected.
        let underline = HighlightStyle {
            underline: Some(UnderlineStyle {
                thickness: px(1.0),
                ..Default::default()
            }),
            ..Default::default()
        };
        let converting = HighlightStyle {
            underline: underline.underline,
            ..selection
        };
        let (from, to) = (
            at.start + marked.selected.start,
            at.start + marked.selected.end,
        );
        caret_at = to;
        let parts = [
            (at.start..from, underline),
            (from..to, converting),
            (to..at.end, underline),
        ];
        styled = styled.with_highlights(parts.into_iter().filter(|(part, _)| !part.is_empty()));
    } else if let Some(range) = edit.selection() {
        styled = styled.with_highlights([(range, selection)]);
    }
    let layout = styled.layout().clone();
    let input = listen(edit, layout.clone(), cx, focus, get, changed);
    // Painted over the text rather than laid out in it, so the letters
    // don't shift as the caret passes.
    let caret = canvas(|_, _, _| (), {
        let layout = layout.clone();
        move |_, _, window, _| {
            if let Some(origin) = layout.position_for_index(caret_at) {
                let bounds = Bounds::new(origin, size(px(1.5), layout.line_height()));
                window.paint_quad(fill(bounds, window.text_style().color));
            }
        }
    })
    .absolute()
    .size_0();
    let dim = blend(theme.foreground, theme.background, 0.45);
    div()
        .flex_1()
        .overflow_hidden()
        .whitespace_normal()
        .cursor_text()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener({
                let layout = layout.clone();
                move |view, event: &MouseDownEvent, _w, cx| {
                    if let Some(edit) = get(view) {
                        edit.click(index_at(&layout, event.position), event.modifiers.shift);
                        cx.notify();
                    }
                }
            }),
        )
        // ponytail: a drag selects only while the pointer is over the field;
        // following it outside needs a window-level mouse listener.
        .on_mouse_move(cx.listener(move |view, event: &MouseMoveEvent, _w, cx| {
            if event.pressed_button != Some(MouseButton::Left) {
                return;
            }
            if let Some(edit) = get(view) {
                edit.click(index_at(&layout, event.position), true);
                cx.notify();
            }
        }))
        .child(div().when(empty, |d| d.text_color(dim)).child(styled))
        .child(caret)
        .child(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(s: &str) -> Keystroke {
        let mut ks = crate::keymap::resolve::parse_keystroke(s).unwrap();
        if ks.key.chars().count() == 1 && !ks.modifiers.control && !ks.modifiers.platform {
            ks.key_char = Some(ks.key.clone());
        }
        ks
    }

    #[test]
    fn cursor_moves_and_edits_in_the_middle() {
        let mut e = LineEdit::new("tést".into());
        assert_eq!(e.split(), ("tést", ""));
        for _ in 0..4 {
            e.handle(&key("left"));
        }
        assert!(e.handle(&key("x")));
        assert_eq!(e.split(), ("x", "tést"));
        e.handle(&key("cmd-right"));
        e.handle(&key("backspace"));
        e.handle(&key("ctrl-a"));
        e.handle(&key("delete"));
        assert_eq!(e.text, "tés");
        assert!(!e.handle(&key("enter")));
    }

    #[test]
    fn option_moves_and_deletes_by_word() {
        let mut e = LineEdit::new("src/té st.rs".into());
        e.handle(&key("alt-left"));
        assert_eq!(e.split(), ("src/té st.", "rs"));
        e.handle(&key("alt-backspace"));
        assert_eq!(e.split(), ("src/té ", "rs"), "separators go with the word");
        e.handle(&key("alt-left"));
        e.handle(&key("alt-left"));
        assert_eq!(e.split(), ("", "src/té rs"));
        e.handle(&key("alt-right"));
        e.handle(&key("alt-delete"));
        assert_eq!(e.split(), ("src", " rs"));
        e.handle(&key("cmd-backspace"));
        assert_eq!(e.text, " rs");
        // Nothing to cross at either end.
        e.handle(&key("alt-backspace"));
        e.handle(&key("cmd-right"));
        e.handle(&key("alt-delete"));
        assert_eq!(e.text, " rs");
    }

    #[test]
    fn shift_and_the_mouse_select_and_edits_replace_the_selection() {
        let mut e = LineEdit::new("tést one".into());
        e.handle(&key("shift-alt-left"));
        assert_eq!(e.selected_text(), Some("one"));
        e.handle(&key("x"));
        assert_eq!((e.text.as_str(), e.selection()), ("tést x", None));
        // Click before the "s" (byte 3: é is two), drag back to the start.
        e.click(3, false);
        assert_eq!(e.split(), ("té", "st x"));
        e.click(0, true);
        assert_eq!(e.selected_text(), Some("té"));
        // A plain arrow drops the selection at that end of it.
        e.handle(&key("right"));
        assert_eq!((e.split(), e.selection()), (("té", "st x"), None));
        e.handle(&key("shift-left"));
        e.handle(&key("backspace"));
        assert_eq!(e.text, "tst x");
        e.select_all();
        e.insert("a\nb");
        assert_eq!(e.split(), ("a b", ""));
    }

    #[test]
    fn composed_text_joins_the_field_only_when_committed() {
        let mut e = LineEdit::new("ab".into());
        e.handle(&key("left"));
        e.mark(None, "に", Some(1..1));
        e.mark(None, "にほ", Some(0..2));
        assert_eq!(e.text, "ab");
        assert_eq!(e.shown(), ("aにほb".into(), Some(1..7)));
        e.commit(None, "日本");
        assert_eq!((e.split(), &e.marked), (("a日本", "b"), &None));

        // Over a selection: it's replaced, or still there if called off.
        e.select_all();
        e.mark(None, "か", None);
        assert_eq!(e.shown(), ("か".into(), Some(0..3)));
        e.commit(Some(0..1), "");
        assert_eq!(e.selected_text(), Some("a日本b"));
        e.mark(None, "か", None);
        e.commit(None, "蚊");
        assert_eq!(e.text, "蚊");

        // Linux: `´` is shown, then `é` arrives as a key.
        e.mark(None, "´", None);
        e.handle(&key("x"));
        assert_eq!(e.shown(), ("蚊x".into(), None));

        // A range with nothing composed: the accent menu's `e` to `é`.
        let mut e = LineEdit::new("😀e".into());
        e.commit(Some(2..3), "é");
        assert_eq!(e.split(), ("😀é", ""));
    }

    struct Named {
        edit: LineEdit,
        focus: FocusHandle,
        changes: usize,
    }

    impl Named {
        fn changed(&mut self, _: &mut Context<Self>) {
            self.changes += 1;
        }
    }

    impl gpui::Render for Named {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let theme = Theme::resolve(&crate::config::Config::default().colors, true);
            div().size_full().track_focus(&self.focus).child(render(
                &self.edit,
                "name",
                &theme,
                cx,
                &self.focus,
                |view| Some(&mut view.edit),
                Self::changed,
            ))
        }
    }

    /// Through GPUI: a key nobody handles goes to whatever field it finds.
    #[gpui::test]
    fn a_focused_field_takes_text_from_the_platform(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, cx| Named {
            edit: LineEdit::default(),
            focus: cx.focus_handle(),
            changes: 0,
        });
        cx.simulate_keystrokes("a");
        let text =
            |cx: &mut gpui::VisualTestContext| view.read_with(cx, |v, _| v.edit.text.clone());
        assert_eq!(text(cx), "", "not focused");
        cx.update(|window, cx| window.focus(&view.read(cx).focus.clone(), cx));
        cx.simulate_keystrokes("a");
        assert_eq!(text(cx), "a");
        assert_eq!(view.read_with(cx, |v, _| v.changes), 1);

        // Composing isn't a change to the text, whatever it does to what's
        // drawn: this is where it would panic on a bad range.
        for (marked, selected) in [("に", 1..1), ("にほん", 1..3), ("", 0..0), ("か", 0..1)] {
            view.update(cx, |v, cx| {
                v.edit.mark(None, marked, Some(selected));
                cx.notify();
            });
            cx.run_until_parked();
        }
        assert_eq!(view.read_with(cx, |v, _| v.changes), 1);

        // Left half composed, it isn't there on coming back.
        cx.update(|window, cx| window.blur(cx));
        cx.run_until_parked();
        let left = view.read_with(cx, |v, _| (v.edit.composing(), v.edit.text.clone()));
        assert_eq!(left, (false, "a".into()));
    }
}
