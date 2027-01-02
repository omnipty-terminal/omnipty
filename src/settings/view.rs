//! The Settings window's state, its keys, and its layout. What a single
//! control looks like is in controls.rs.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use futures::StreamExt as _;
use gpui::prelude::FluentBuilder;
use gpui::{
    Bounds, ClipboardItem, Context, Div, FocusHandle, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, MouseExitEvent, ParentElement, Pixels, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement, Styled, StyledText, Subscription, Task,
    UniformListScrollHandle, Window, canvas, div, point, px,
};
use toml_edit::DocumentMut;

use super::controls::{KNOB, border, button, dim};
use super::meta::{self, Control, FILE_ONLY, SETTINGS, Section};
use super::write::{self, SettingValue};
use crate::config::schema::ColorsConfig;
use crate::config::theme::PRESET_NAMES;
use crate::config::{self, Config, Theme};
use crate::keymap;
use crate::keymap::actions::*;
use crate::keymap::registry::{self, ActionMeta};
use crate::keymap::resolve::pretty_keys;
use crate::line_edit::{self, LineEdit};
use crate::terminal::colors::blend;
use crate::terminal::input::is_dead_key;

/// A pause in typing this long saves what's been typed.
const TYPING_PAUSE: Duration = Duration::from_millis(500);

/// Where the keyboard goes.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Field {
    Search,
    /// An index into `SETTINGS`, as is every `row` below.
    Row(usize),
}

pub(super) struct Edit {
    pub line: LineEdit,
    /// The text as it was opened or last saved.
    saved: String,
    /// What escape puts back, once a pause in typing has saved over it.
    before: Option<SettingValue>,
    pub error: Option<String>,
}

impl Edit {
    fn new(text: String) -> Self {
        let mut line = LineEdit::new(text.clone());
        line.select_all();
        Self {
            line,
            saved: text,
            before: None,
            error: None,
        }
    }

    /// Whether there's anything to save. Moving the cursor isn't typing.
    fn changed(&self) -> bool {
        self.line.text != self.saved
    }

    /// A pause in typing saved the text, in place of `before`.
    fn paused(&mut self, before: SettingValue) {
        self.saved = self.line.text.clone();
        self.before.get_or_insert(before);
        self.error = None;
    }

    /// The file was given another value, which the field would show as
    /// `text`. Unsaved typing stays, but escape mustn't undo the new value.
    fn overtaken(&mut self, text: String) {
        if self.changed() {
            self.before = None;
        } else {
            *self = Self::new(text);
        }
    }
}

/// A slider being dragged.
#[derive(Clone, Copy)]
pub(super) struct Drag {
    pub row: usize,
    /// Where to. Saved on release.
    pub value: f64,
    /// How far from the knob's middle it was taken hold of.
    grip: Pixels,
}

pub(super) struct Menu {
    pub row: usize,
    /// A fallback to add to the font list, rather than the value itself.
    adds: bool,
    /// Value and label.
    pub items: Vec<(String, SharedString)>,
    /// Indices into `items` that match `query`.
    pub shown: Vec<usize>,
    pub query: LineEdit,
    pub selected: usize,
    pub scroll: UniformListScrollHandle,
}

/// One child of the scrolling pane.
enum Line {
    Heading(String),
    Row(usize),
    FileOnly(usize),
    /// An index into `bindings`.
    Binding(usize),
}

pub struct SettingsView {
    /// What the file says, or said when it last parsed.
    pub(super) config: Config,
    /// The file doesn't parse: nothing can be changed until it does.
    broken: Option<String>,
    read_only: bool,
    /// A value in the file that makes no sense, though it parses.
    warning: Option<String>,
    save_error: Option<String>,
    dark: bool,
    bindings: Vec<(&'static ActionMeta, String)>,
    fonts: Vec<String>,

    section: Section,
    search: LineEdit,
    pub(super) focus: FocusHandle,
    pub(super) active: Option<Field>,
    /// The text of the active row, if it's one that's typed.
    pub(super) edit: Option<Edit>,
    /// Counts keystrokes, so a pause can tell whether it was one.
    typed: usize,
    pub(super) menu: Option<Menu>,
    pub(super) drag: Option<Drag>,
    pub(super) theme_preview: Option<&'static str>,
    /// Where sliders and menu buttons were last painted.
    pub(super) bounds: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    scroll: ScrollHandle,

    _watcher: Option<config::ConfigWatcher>,
    _watch_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl SettingsView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut watcher = None;
        let mut watch_task = None;
        if let Some((w, mut rx)) = config::watch() {
            watcher = Some(w);
            // Kept, not detached: GPUI 0.3 requires a foreground task to be
            // dropped on the main thread, and the watcher's thread would
            // otherwise drop it after the view is gone.
            watch_task = Some(cx.spawn(async move |this, cx| {
                while let Some(()) = rx.next().await {
                    if this.update(cx, |this, cx| this.reload(cx)).is_err() {
                        break;
                    }
                }
            }));
        }

        let mut subscriptions = vec![
            cx.on_app_quit(|this, cx| {
                this.leave(cx);
                async {}
            }),
            cx.observe_window_appearance(window, |this, window, cx| {
                this.dark = crate::app::appearance_is_dark(window.appearance());
                cx.notify();
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() {
                    this.save_typed(false, cx);
                    this.theme_preview = None;
                    cx.notify();
                }
            }),
        ];
        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            this.update(cx, |this, cx| this.leave(cx)).ok();
            true
        });
        // ctrl-w starts the pane chords, so a plain binding would wait for a
        // second key. This runs ahead of the keymap.
        if cfg!(target_os = "linux") {
            let this = cx.weak_entity();
            let here = window.window_handle();
            subscriptions.push(cx.intercept_keystrokes(move |event, window, cx| {
                let ks = &event.keystroke;
                if window.window_handle() == here
                    && ks.key == "w"
                    && ks.modifiers == gpui::Modifiers::control()
                {
                    this.update(cx, |this, cx| this.leave(cx)).ok();
                    window.remove_window();
                    cx.stop_propagation();
                }
            }));
        }

        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let path = config::config_path();
        if !path.exists() {
            // Writes the default one, as a launch would.
            config::load();
        }
        let mut this = Self {
            config: Config::default(),
            broken: None,
            read_only: !write::writable(&path),
            warning: None,
            save_error: None,
            dark: crate::app::appearance_is_dark(window.appearance()),
            bindings: Vec::new(),
            fonts: Vec::new(),
            section: Section::Appearance,
            search: LineEdit::default(),
            focus,
            active: None,
            edit: None,
            typed: 0,
            menu: None,
            drag: None,
            theme_preview: None,
            bounds: Rc::default(),
            scroll: ScrollHandle::new(),
            _watcher: watcher,
            _watch_task: watch_task,
            _subscriptions: subscriptions,
        };
        this.adopt(Config::default(), cx);
        this.reload(cx);
        this
    }

    // --- The file ---

    /// The file changed, by this window's hand or someone else's.
    fn reload(&mut self, cx: &mut Context<Self>) {
        self.read_only = !write::writable(&crate::paths::config_path());
        match config::read() {
            Ok((config, warning)) => {
                self.broken = None;
                self.warning = warning;
                if config != self.config {
                    let row = match self.active {
                        Some(Field::Row(row)) => Some((row, self.value(row))),
                        _ => None,
                    };
                    self.adopt(config, cx);
                    if let Some((row, old)) = row
                        && self.value(row) != old
                    {
                        let text = self.edit_text(row);
                        if let Some(edit) = &mut self.edit {
                            edit.overtaken(text);
                        }
                    }
                }
            }
            Err(message) => {
                self.broken = Some(message);
                self.edit = None;
                self.menu = None;
                self.drag = None;
            }
        }
        // A field that was in use while the file was broken or locked.
        if self.edit.is_none() {
            self.open_edit();
        }
        cx.notify();
    }

    fn adopt(&mut self, config: Config, cx: &mut Context<Self>) {
        // Terminal windows do this too, but there may not be one.
        if self.config.crash_reports.enabled && !config.crash_reports.enabled {
            crate::telemetry::disable();
        }
        let resolved = keymap::resolve(&config.keymap);
        if self.config.keymap != config.keymap {
            keymap::install(&resolved, cx);
        }
        self.bindings = registry::all()
            .iter()
            .filter_map(|meta| {
                let keys: Vec<String> = resolved
                    .entries
                    .iter()
                    .filter(|e| e.action == meta.id)
                    .map(|e| pretty_keys(&e.keys))
                    .collect();
                (!keys.is_empty()).then(|| (meta, keys.join("   ")))
            })
            .collect();
        self.config = config;
    }

    pub(super) fn locked(&self) -> bool {
        self.broken.is_some() || self.read_only
    }

    fn save(
        &mut self,
        change: impl FnOnce(&mut DocumentMut) -> Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        match write::edit_config(change) {
            Ok(config) => {
                self.save_error = None;
                self.adopt(config, cx);
            }
            Err(message) => self.save_error = Some(message),
        }
        cx.notify();
    }

    pub(super) fn value(&self, row: usize) -> SettingValue {
        (SETTINGS[row].get)(&self.config)
    }

    pub(super) fn set(&mut self, row: usize, value: SettingValue, cx: &mut Context<Self>) {
        let setting = &SETTINGS[row];
        if self.locked() || !setting.changes(&self.config, &value) {
            return;
        }
        self.save(
            |doc| match (&setting.control, &value) {
                (Control::Theme, SettingValue::Text(name)) => write::set_preset(doc, name, None),
                _ => write::write_key(doc, setting.path, &value),
            },
            cx,
        );
    }

    fn reset(&mut self, row: usize, cx: &mut Context<Self>) {
        self.leave(cx);
        if !self.locked() {
            let setting = &SETTINGS[row];
            self.save(
                |doc| write::reset_key(doc, setting.path, &setting.default()),
                cx,
            );
        }
    }

    // --- Focus and typing ---

    /// Give the keyboard to a row, opening its text for typing if it has any.
    pub(super) fn enter(&mut self, row: usize, cx: &mut Context<Self>) {
        if self.active == Some(Field::Row(row)) && self.menu.is_none() {
            return;
        }
        self.leave(cx);
        self.active = Some(Field::Row(row));
        self.open_edit();
        cx.notify();
    }

    /// Open the active row's text, if it's typed and can be.
    fn open_edit(&mut self) {
        if let Some(Field::Row(row)) = self.active
            && SETTINGS[row].is_typed()
            && !self.locked()
        {
            self.edit = Some(Edit::new(self.edit_text(row)));
        }
    }

    /// What a row's field starts out with.
    fn edit_text(&self, row: usize) -> String {
        let setting = &SETTINGS[row];
        // A list is added to; its items are there already.
        match setting.control {
            Control::StringList => String::new(),
            _ => setting.show(&self.value(row)),
        }
    }

    /// Put the keyboard down, saving what was typed.
    fn leave(&mut self, cx: &mut Context<Self>) {
        self.save_typed(true, cx);
        self.edit = None;
        self.menu = None;
        self.active = None;
        cx.notify();
    }

    /// `done`: ⏎, or the field was left. Otherwise typing has only paused.
    fn save_typed(&mut self, done: bool, cx: &mut Context<Self>) {
        let (Some(Field::Row(row)), Some(edit)) = (self.active, &self.edit) else {
            return;
        };
        if !edit.changed() {
            return;
        }
        let text = edit.line.text.clone();
        let parsed = if SETTINGS[row].control == Control::StringList {
            if !done || text.is_empty() {
                return;
            }
            let SettingValue::List(mut items) = self.value(row) else {
                return;
            };
            items.push(text);
            Ok(Some(SettingValue::List(items)))
        } else {
            SETTINGS[row].parse(&text, &self.value(row), done)
        };
        match parsed {
            Ok(None) => {}
            Ok(Some(value)) => {
                let before = self.value(row);
                self.set(row, value.clone(), cx);
                // Not always `value` itself: "1500ms" reads back as "1.5s".
                let now = self.value(row);
                let saved = now == value || now != before;
                if done {
                    self.edit = Some(Edit::new(self.edit_text(row)));
                } else if saved && let Some(edit) = &mut self.edit {
                    edit.paused(before);
                }
            }
            Err(message) => {
                if let Some(edit) = &mut self.edit {
                    edit.error = Some(message);
                }
            }
        }
        cx.notify();
    }

    /// The text field the keyboard is in, if it's in one.
    fn line_mut(&mut self) -> Option<&mut LineEdit> {
        if self.menu.is_some() {
            return self.menu_line();
        }
        match self.active? {
            Field::Search => Some(&mut self.search),
            Field::Row(_) => self.edit_line(),
        }
    }

    pub(super) fn edit_line(&mut self) -> Option<&mut LineEdit> {
        self.edit.as_mut().map(|e| &mut e.line)
    }

    pub(super) fn menu_line(&mut self) -> Option<&mut LineEdit> {
        self.menu.as_mut().map(|m| &mut m.query)
    }

    pub(super) fn line_changed(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        if self.menu.is_some() {
            return self.filter_menu();
        }
        match self.active {
            Some(Field::Search) => self.scroll.set_offset(point(px(0.0), px(0.0))),
            Some(Field::Row(_)) => {
                if let Some(edit) = &mut self.edit {
                    edit.error = None;
                }
                self.typed += 1;
                let typed = self.typed;
                let pause = cx.background_executor().timer(TYPING_PAUSE);
                cx.spawn(async move |this, cx| {
                    pause.await;
                    this.update(cx, |this, cx| {
                        if this.typed == typed {
                            this.save_typed(false, cx);
                        }
                    })
                    .ok();
                })
                .detach();
            }
            None => {}
        }
    }

    fn enter_search(&mut self, cx: &mut Context<Self>) {
        if self.active != Some(Field::Search) {
            self.leave(cx);
            self.active = Some(Field::Search);
        }
    }

    /// Text that didn't come as keys may be the first there is to search for.
    fn search_changed(&mut self, cx: &mut Context<Self>) {
        self.enter_search(cx);
        self.line_changed(cx);
    }

    /// Move the keyboard to the next or previous row on screen.
    fn move_row(&mut self, forward: bool, cx: &mut Context<Self>) {
        let rows: Vec<(usize, usize)> = self
            .lines()
            .iter()
            .enumerate()
            .filter_map(|(child, line)| match line {
                Line::Row(row) => Some((child, *row)),
                _ => None,
            })
            .collect();
        let at = rows
            .iter()
            .position(|(_, row)| self.active == Some(Field::Row(*row)));
        let next = match (at, forward) {
            (Some(at), true) => at + 1,
            (Some(at), false) => at.wrapping_sub(1),
            (None, true) => 0,
            (None, false) => rows.len().wrapping_sub(1),
        };
        match rows.get(next) {
            Some((child, row)) => {
                self.enter(*row, cx);
                self.scroll.scroll_to_item(*child);
            }
            // Off either end is the search field.
            None => self.enter_search(cx),
        }
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let m = ks.modifiers;
        let row = match self.active {
            Some(Field::Row(row)) => Some(row),
            _ => None,
        };
        let typing = self.edit.is_some();
        let steps = row.is_some_and(|r| matches!(SETTINGS[r].control, Control::Number { .. }));
        match ks.key.as_str() {
            // Cut has no action of its own; copy, paste and select-all
            // arrive as the terminal's.
            "x" if m.platform || (m.control && m.shift) => {
                self.copy(cx);
                if let Some(line) = self.line_mut() {
                    line.insert("");
                    self.line_changed(cx);
                }
            }
            "escape" => self.escape(cx),
            "up" | "down" if self.menu.is_some() => self.move_menu(ks.key == "down", cx),
            "enter" if self.menu.is_some() => self.choose(None, cx),
            "tab" => self.move_row(!m.shift, cx),
            "up" | "down" if typing && steps => self.step(row.unwrap(), ks.key == "up", cx),
            "up" | "down" => self.move_row(ks.key == "down", cx),
            "enter" if typing => self.save_typed(true, cx),
            "enter" | "space" if row.is_some() && self.menu.is_none() && !typing => {
                self.press(row.unwrap(), cx)
            }
            "enter" => self.move_row(true, cx),
            "left" | "right" if row.is_some() && self.menu.is_none() && !typing => {
                self.step(row.unwrap(), ks.key == "right", cx)
            }
            _ if is_dead_key(event) => return,
            _ => {
                // Letters typed at nothing in particular are a search.
                let plain = !m.platform && !m.control && !m.function;
                if self.line_mut().is_none() && plain && ks.key_char.is_some() {
                    self.enter_search(cx);
                }
                if !self.line_mut().is_some_and(|line| line.handle(ks)) {
                    return;
                }
                self.line_changed(cx);
            }
        }
        cx.stop_propagation();
    }

    fn escape(&mut self, cx: &mut Context<Self>) {
        if self.menu.take().is_none() {
            if self.active == Some(Field::Search) {
                self.search = LineEdit::default();
            }
            // Dropped, not saved: that's what escape is for. What a pause
            // has saved already is put back.
            let before = self.edit.take().and_then(|edit| edit.before);
            if let (Some(Field::Row(row)), Some(before)) = (self.active.take(), before) {
                self.set(row, before, cx);
            }
        }
        cx.notify();
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.line_mut().and_then(|l| l.selected_text()) {
            let item = ClipboardItem::new_string(text.to_string());
            cx.write_to_clipboard(item);
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        let text = cx.read_from_clipboard().and_then(|item| item.text());
        if let (Some(text), Some(line)) = (text, self.line_mut()) {
            line.insert(&text);
            self.line_changed(cx);
        }
    }

    // --- Controls ---

    /// Click or ⏎ on a row that isn't typed into.
    pub(super) fn press(&mut self, row: usize, cx: &mut Context<Self>) {
        self.enter(row, cx);
        match (SETTINGS[row].control, self.value(row)) {
            (Control::Toggle, SettingValue::Bool(on)) => {
                self.set(row, SettingValue::Bool(!on), cx);
            }
            (Control::Choice(_) | Control::ThemeMenu | Control::Font, _) => {
                self.open_menu(row, false, cx);
            }
            _ => {}
        }
    }

    pub(super) fn step(&mut self, row: usize, up: bool, cx: &mut Context<Self>) {
        self.enter(row, cx);
        self.save_typed(true, cx);
        if let Some(value) = SETTINGS[row].step(&self.value(row), up) {
            self.set(row, value, cx);
        }
        if self.edit.is_some() {
            self.edit = Some(Edit::new(self.edit_text(row)));
        }
    }

    pub(super) fn remove_item(&mut self, row: usize, ix: usize, cx: &mut Context<Self>) {
        self.leave(cx);
        match self.value(row) {
            SettingValue::List(mut items) if ix < items.len() => {
                items.remove(ix);
                self.set(row, as_list(row, items), cx);
            }
            _ => {}
        }
    }

    pub(super) fn open_menu(&mut self, row: usize, adds: bool, cx: &mut Context<Self>) {
        if self.locked() {
            return;
        }
        self.enter(row, cx);
        let same = |s: &str| (s.to_string(), SharedString::from(s.to_string()));
        let items: Vec<(String, SharedString)> = match SETTINGS[row].control {
            Control::Choice(options) => options
                .iter()
                .map(|(value, label)| (value.to_string(), (*label).into()))
                .collect(),
            Control::ThemeMenu => std::iter::once((String::new(), "Not set".into()))
                .chain(PRESET_NAMES.iter().map(|p| same(p)))
                .collect(),
            Control::Font => {
                if self.fonts.is_empty() {
                    self.fonts = font_names(cx);
                }
                self.fonts.iter().map(|f| same(f)).collect()
            }
            _ => return,
        };
        let current = match self.value(row) {
            SettingValue::List(items) => items.first().cloned().unwrap_or_default(),
            value => SETTINGS[row].show(&value),
        };
        let selected = items.iter().position(|(v, _)| *v == current);
        let selected = selected.filter(|_| !adds).unwrap_or(0);
        let scroll = UniformListScrollHandle::new();
        scroll.scroll_to_item(selected, gpui::ScrollStrategy::Center);
        self.menu = Some(Menu {
            row,
            adds,
            shown: (0..items.len()).collect(),
            items,
            query: LineEdit::default(),
            selected,
            scroll,
        });
        cx.notify();
    }

    fn filter_menu(&mut self) {
        let Some(menu) = &mut self.menu else {
            return;
        };
        let query = menu.query.text.clone();
        menu.shown = (0..menu.items.len())
            .filter(|ix| meta::mentions(&menu.items[*ix].1, &query))
            .collect();
        menu.selected = 0;
        menu.scroll.scroll_to_item(0, gpui::ScrollStrategy::Top);
    }

    fn move_menu(&mut self, down: bool, cx: &mut Context<Self>) {
        if let Some(menu) = &mut self.menu
            && !menu.shown.is_empty()
        {
            let count = menu.shown.len();
            menu.selected = (menu.selected + if down { 1 } else { count - 1 }) % count;
            menu.scroll
                .scroll_to_item(menu.selected, gpui::ScrollStrategy::Center);
            cx.notify();
        }
    }

    /// Take the menu's item at `at` in its shown list, or the selected one.
    pub(super) fn choose(&mut self, at: Option<usize>, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.take() else {
            return;
        };
        cx.notify();
        let Some(ix) = menu.shown.get(at.unwrap_or(menu.selected)) else {
            return;
        };
        let (row, picked) = (menu.row, menu.items[*ix].0.clone());
        let value = match SETTINGS[row].control {
            Control::Font => {
                let mut families = self.families(row);
                if !menu.adds {
                    families[0] = picked;
                } else if !families.contains(&picked) {
                    families.push(picked);
                }
                as_list(row, families)
            }
            _ if picked.is_empty() => SettingValue::Unset,
            _ => SettingValue::Text(picked),
        };
        self.set(row, value, cx);
    }

    /// The font setting's families, the primary first. Never empty.
    pub(super) fn families(&self, row: usize) -> Vec<String> {
        match self.value(row) {
            SettingValue::List(items) => items,
            value => vec![SETTINGS[row].show(&value)],
        }
    }

    /// The button went down on a slider, at `x`. On its knob that only takes
    /// hold; anywhere else the knob comes to the pointer.
    pub(super) fn start_drag(&mut self, row: usize, x: Pixels, cx: &mut Context<Self>) {
        self.enter(row, cx);
        let (Some((knob, _)), SettingValue::Float(value)) =
            (self.slider(row, px(0.0)), self.value(row))
        else {
            return;
        };
        if self.locked() {
            return;
        }
        let on_knob = (x - knob).abs() <= px(KNOB / 2.0);
        self.drag = Some(Drag {
            row,
            value,
            grip: if on_knob { x - knob } else { px(0.0) },
        });
        if !on_knob {
            self.drag_to(x, cx);
        }
        cx.notify();
    }

    fn drag_to(&mut self, x: Pixels, cx: &mut Context<Self>) {
        if let Some(drag) = self.drag
            && let Some((_, value)) = self.slider(drag.row, x - drag.grip)
        {
            self.drag = Some(Drag { value, ..drag });
            cx.notify();
        }
    }

    /// Where the middle of a slider's knob is, and the value that would put
    /// it at `x`. The knob stays inside the track, so it travels less than
    /// the track's width.
    fn slider(&self, row: usize, x: Pixels) -> Option<(Pixels, f64)> {
        let track = *self.bounds.borrow().get(&row)?;
        let (Control::Slider { min, max }, SettingValue::Float(value)) =
            (SETTINGS[row].control, self.value(row))
        else {
            return None;
        };
        let start = track.origin.x + px(KNOB / 2.0);
        let travel = track.size.width - px(KNOB);
        let along = ((value - min) / (max - min)).clamp(0.0, 1.0) as f32;
        let to = f64::from((x - start) / travel).clamp(0.0, 1.0);
        Some((
            start + travel * along,
            write::round(min + to * (max - min), 2),
        ))
    }

    pub(super) fn end_drag(&mut self, cx: &mut Context<Self>) {
        if let Some(drag) = self.drag.take() {
            self.set(drag.row, SettingValue::Float(drag.value), cx);
            cx.notify();
        }
    }

    // --- Layout ---

    fn lines(&self) -> Vec<Line> {
        let query = self.search.text.trim();
        let searching = !query.is_empty();
        let mut rows = if searching {
            meta::search(query)
        } else {
            (0..SETTINGS.len())
                .filter(|ix| SETTINGS[*ix].shown && SETTINGS[*ix].section == self.section)
                .collect()
        };
        // While following the system, the dark and light themes decide.
        if self.config.colors.follow_system {
            rows.retain(|ix| SETTINGS[*ix].control != Control::Theme);
        }

        let mut lines = Vec::new();
        let mut last = String::new();
        for row in rows {
            let (section, group) = (SETTINGS[row].section.title(), SETTINGS[row].group());
            let heading = match (searching, section == group) {
                (true, false) => format!("{section} › {group}"),
                (false, true) => String::new(),
                _ => group.to_string(),
            };
            if heading != last {
                lines.push(Line::Heading(heading.clone()));
                last = heading;
            }
            lines.push(Line::Row(row));
        }
        let file_only = FILE_ONLY.iter().enumerate().filter(|(_, f)| {
            if searching {
                meta::mentions(&format!("{} {} {}", f.label, f.help, f.table), query)
            } else {
                f.section == self.section
            }
        });
        let file_only: Vec<Line> = file_only.map(|(ix, _)| Line::FileOnly(ix)).collect();
        if !file_only.is_empty() {
            lines.push(Line::Heading("In config.toml".into()));
            lines.extend(file_only);
        }
        let bindings = self.bindings.iter().enumerate().filter(|(_, (meta, _))| {
            if searching {
                meta::mentions(&format!("{} {}", meta.title, meta.id), query)
            } else {
                self.section == Section::Keys
            }
        });
        let bindings: Vec<Line> = bindings.map(|(ix, _)| Line::Binding(ix)).collect();
        if !bindings.is_empty() {
            lines.push(Line::Heading("Keys".into()));
            lines.extend(bindings);
        }
        lines
    }

    fn render_line(&self, line: &Line, theme: &Theme, cx: &Context<Self>) -> Div {
        match line {
            Line::Heading(text) => div()
                .pt_4()
                .pb_1()
                .px_3()
                .text_color(theme.ansi[4])
                .font_weight(gpui::FontWeight::BOLD)
                .child(text.clone()),
            Line::Row(row) => self.render_row(*row, theme, cx),
            Line::FileOnly(ix) => {
                let f = &FILE_ONLY[*ix];
                labelled(f.label, f.help.into(), theme).child(
                    button(("file-only", *ix), "Edit in config.toml", theme).on_click(
                        cx.listener(|_, _, _, cx| crate::app::open_config_file(Some(f.table), cx)),
                    ),
                )
            }
            Line::Binding(ix) => {
                let (meta, keys) = &self.bindings[*ix];
                labelled(meta.title, meta.id.into(), theme)
                    .child(div().flex_none().child(keys.clone()))
            }
        }
    }

    fn render_row(&self, row: usize, theme: &Theme, cx: &Context<Self>) -> Div {
        let setting = &SETTINGS[row];
        let mut help = config::respell_keys(setting.help);
        if let Some(note) = setting.applies.note() {
            help = format!("{help} · {note}");
        }
        // The list, when there is one, gets the row's full width below.
        let below = setting.control == Control::Theme;
        let reset = (self.value(row) != setting.default() && !self.locked()).then(|| {
            div()
                .id(("reset", row))
                .flex_none()
                .px_1()
                .cursor_pointer()
                .text_color(dim(theme))
                .hover(|d| d.text_color(theme.foreground))
                .child("↺")
                .on_click(cx.listener(move |this, _, _, cx| this.reset(row, cx)))
        });
        let line = labelled(setting.label, help, theme)
            .children(reset)
            .when(!below, |d| d.child(self.render_control(row, theme, cx)));
        let error = match self.active {
            Some(Field::Row(active)) if active == row => {
                self.edit.as_ref().and_then(|e| e.error.clone())
            }
            _ => None,
        };
        div()
            .flex()
            .flex_col()
            .rounded_md()
            .when(self.active == Some(Field::Row(row)), |d| {
                d.bg(blend(theme.background, theme.foreground, 0.05))
            })
            .child(line)
            .when_some(error, |d, error| {
                d.child(
                    div()
                        .px_3()
                        .pb_1()
                        .text_size(px(11.0))
                        .text_color(theme.ansi[1])
                        .child(error),
                )
            })
            .when(below, |d| d.child(self.render_control(row, theme, cx)))
    }

    fn render_header(&self, theme: &Theme, cx: &Context<Self>) -> Div {
        // Letters typed at nothing are a search, and so are composed ones.
        // ponytail: not with a row highlighted, where an input method would
        // take the space that presses it. The first letter is lost to it there.
        let idle = self.active.is_none();
        let searching = self.active == Some(Field::Search) || (idle && self.search.composing());
        let text: SharedString = if self.search.text.is_empty() {
            "Search settings".into()
        } else {
            self.search.text.clone().into()
        };
        let field = div()
            .id("search")
            .flex_1()
            .flex()
            .flex_row()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(if searching {
                theme.ansi[4]
            } else {
                border(theme)
            })
            .cursor_text()
            .on_click(cx.listener(|this, _, _, cx| this.enter_search(cx)))
            .child(div().text_color(dim(theme)).child("⌕"))
            .child(if searching {
                line_edit::render(
                    &self.search,
                    "Search settings",
                    theme,
                    cx,
                    &self.focus,
                    |this| Some(&mut this.search),
                    Self::search_changed,
                )
            } else {
                let text = StyledText::new(text);
                let layout = text.layout().clone();
                div()
                    .when(self.search.text.is_empty(), |d| d.text_color(dim(theme)))
                    .child(text)
                    .when(idle, |d| {
                        d.child(line_edit::listen(
                            &self.search,
                            layout,
                            cx,
                            &self.focus,
                            |this| Some(&mut this.search),
                            Self::search_changed,
                        ))
                    })
            });
        div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .p_3()
            .border_b_1()
            .border_color(border(theme))
            .child(field)
            .child(
                button("open-file", "Open config.toml", theme)
                    .on_click(|_, _, cx| crate::app::open_config_file(None, cx)),
            )
    }

    fn render_sidebar(&self, theme: &Theme, cx: &Context<Self>) -> impl IntoElement {
        let searching = !self.search.text.trim().is_empty();
        div()
            .id("sections")
            .flex_none()
            .w(px(170.0))
            .h_full()
            .overflow_y_scroll()
            .p_2()
            .border_r_1()
            .border_color(border(theme))
            .flex()
            .flex_col()
            .gap(px(1.0))
            .children(Section::ALL.iter().enumerate().map(|(ix, section)| {
                div()
                    .id(("section", ix))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .when(self.section == *section && !searching, |d| {
                        d.bg(theme.selection_bg)
                    })
                    .hover(|d| d.bg(blend(theme.background, theme.foreground, 0.08)))
                    .child(section.title())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.leave(cx);
                        this.section = *section;
                        this.search = LineEdit::default();
                        this.scroll.set_offset(point(px(0.0), px(0.0)));
                    }))
            }))
    }

    fn render_banners(&self, theme: &Theme) -> impl Iterator<Item = Div> {
        let broken = self.broken.as_ref().map(|e| {
            let text = format!("{e}\nNothing can be changed here until config.toml is fixed.");
            (theme.ansi[1], text)
        });
        let read_only = (self.read_only && self.broken.is_none()).then(|| {
            let text = "config.toml is read-only, probably managed by your dotfiles. \
                        Changes here can't be saved.";
            (theme.ansi[3], text.to_string())
        });
        let warning = self.warning.as_ref().filter(|_| self.broken.is_none());
        let warning = warning.map(|w| {
            let text =
                format!("{w}\nTerminal windows keep their old settings until this is fixed.");
            (theme.ansi[3], text)
        });
        let save_error = self.save_error.clone().map(|e| (theme.ansi[1], e));
        let banner = blend(theme.background, theme.foreground, 0.05);
        [broken, read_only, warning, save_error]
            .into_iter()
            .flatten()
            .map(move |(color, text)| {
                div()
                    .flex_none()
                    .px_3()
                    .py_2()
                    .border_l_2()
                    .border_color(color)
                    .bg(banner)
                    .children(text.lines().map(|l| div().child(l.to_string())))
            })
    }

    /// Over everything while a slider is dragged, so the pointer can leave it.
    fn render_drag_overlay(&self, cx: &Context<Self>) -> Div {
        div()
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_move(cx.listener(|this, ev: &gpui::MouseMoveEvent, _, cx| {
                if ev.dragging() {
                    this.drag_to(ev.position.x, cx);
                } else {
                    this.end_drag(cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.end_drag(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.end_drag(cx)),
            )
    }
}

/// A label with a line of help under it; what's added next goes at the right.
fn labelled(label: &'static str, help: String, theme: &Theme) -> Div {
    div()
        .px_3()
        .py_1p5()
        .flex()
        .flex_row()
        .items_center()
        .gap_3()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(label)
                .child(div().text_size(px(11.0)).text_color(dim(theme)).child(help)),
        )
}

/// A font setting with one family is written as a string, as the template
/// has it. `shell.args` is always a list.
fn as_list(row: usize, mut items: Vec<String>) -> SettingValue {
    if SETTINGS[row].control == Control::Font && items.len() == 1 {
        return SettingValue::Text(items.remove(0));
    }
    SettingValue::List(items)
}

/// Installed families, the ones that look monospace first.
fn font_names(cx: &gpui::App) -> Vec<String> {
    // ponytail: goes by name. Asking each font means loading every file, and
    // GPUI keeps what it loads. The rest are still listed and searchable.
    const MONOSPACE: &[&str] = &[
        "mono", "code", "consol", "courier", "fixed", "hack", "iosevka", "menlo", "monaco", "term",
    ];
    let mut names = cx.text_system().all_font_names();
    names.retain(|name| !name.starts_with('.'));
    names.sort_by_cached_key(|name| {
        let name = name.to_lowercase();
        (!MONOSPACE.iter().any(|m| name.contains(m)), name)
    });
    names.dedup();
    names
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lines = self.lines();
        // A theme's card says when the pointer leaves it, but not once it's
        // gone, nor when the pointer leaves by the window's edge.
        let cards = |line: &Line| matches!(line, Line::Row(row) if SETTINGS[*row].control == Control::Theme);
        if !lines.iter().any(cards) {
            self.theme_preview = None;
        }
        let this = cx.weak_entity();
        let pointer_left = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                window.on_mouse_event(move |_: &MouseExitEvent, _, _, cx| {
                    this.update(cx, |this, cx| {
                        if this.theme_preview.take().is_some() {
                            cx.notify();
                        }
                    })
                    .ok();
                });
            },
        )
        .absolute()
        .size_0();

        let theme = match self.theme_preview {
            Some(name) => Theme::from_config(&ColorsConfig {
                preset: Some(name.to_string()),
                ..Default::default()
            }),
            None => Theme::resolve(&self.config.colors, self.dark),
        };
        let body = div()
            .id("settings")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p_2()
            .when(self.locked(), |d| d.opacity(0.6))
            .when(lines.is_empty(), |d| {
                let text = format!("No settings match “{}”", self.search.text.trim());
                d.child(div().p_3().text_color(dim(&theme)).child(text))
            })
            .children(lines.iter().map(|line| self.render_line(line, &theme, cx)));

        div()
            .key_context("Root")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(px(13.0))
            .font_family(self.config.font.family.primary().to_string())
            .on_key_down(cx.listener(Self::on_key_down))
            .on_action(cx.listener(|this, _: &CloseWindow, window, cx| {
                this.leave(cx);
                window.remove_window();
            }))
            .on_action(|_: &Minimize, window, _| window.minimize_window())
            .on_action(|_: &Zoom, window, _| window.zoom_window())
            .on_action(cx.listener(|this, _: &Copy, _, cx| this.copy(cx)))
            .on_action(cx.listener(|this, _: &Paste, _, cx| this.paste(cx)))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                if let Some(line) = this.line_mut() {
                    line.select_all();
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &Search, _, cx| this.enter_search(cx)))
            .child(self.render_header(&theme, cx))
            .children(self.render_banners(&theme))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .child(self.render_sidebar(&theme, cx))
                    .child(body),
            )
            .when(self.menu.is_some(), |d| {
                d.child(self.render_menu(&theme, cx))
            })
            .when(self.drag.is_some(), |d| {
                d.child(self.render_drag_overlay(cx))
            })
            .child(pointer_left)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::TempDir;

    fn typed(edit: &mut Edit, text: &str) {
        edit.line.select_all();
        edit.line.insert(text);
    }

    #[test]
    fn moving_the_cursor_is_not_an_edit() {
        let mut edit = Edit::new("5000000".into());
        assert!(edit.line.handle(&gpui::Keystroke::parse("left").unwrap()));
        assert!(!edit.changed());
        typed(&mut edit, "5");
        assert!(edit.changed());
    }

    #[test]
    fn escape_goes_back_past_every_pause() {
        let mut edit = Edit::new("14.0".into());
        typed(&mut edit, "40");
        edit.paused(SettingValue::Float(14.0));
        assert!(!edit.changed());
        typed(&mut edit, "41");
        edit.paused(SettingValue::Float(40.0));
        assert_eq!(edit.before, Some(SettingValue::Float(14.0)));
    }

    #[test]
    fn a_hand_edit_to_the_file_wins_over_an_idle_field() {
        let mut edit = Edit::new("14.0".into());
        edit.overtaken("18.0".into());
        assert_eq!(edit.line.text, "18.0");
        assert!(!edit.changed());

        // Typing under way stays, but escape leaves the file's value alone.
        typed(&mut edit, "20");
        edit.paused(SettingValue::Float(18.0));
        typed(&mut edit, "21");
        edit.overtaken("16.0".into());
        assert_eq!(edit.line.text, "21");
        assert_eq!(edit.before, None);
    }

    thread_local! {
        /// Gone with the test's thread.
        static DIR: RefCell<Option<TempDir>> = const { RefCell::new(None) };
    }

    /// The window, over a config file of the test's own.
    fn open<'a>(
        cx: &'a mut gpui::TestAppContext,
        name: &str,
        text: &str,
    ) -> (gpui::Entity<SettingsView>, &'a mut gpui::VisualTestContext) {
        let dir = TempDir::new(&format!("view-{name}"));
        let path = dir.0.join("config.toml");
        std::fs::write(&path, text).unwrap();
        crate::paths::TEST_CONFIG.set(Some(path));
        DIR.set(Some(dir));
        cx.add_window_view(SettingsView::new)
    }

    fn file() -> String {
        std::fs::read_to_string(config::config_path()).unwrap()
    }

    /// Save the file by hand, and let the window hear of it.
    fn write(view: &gpui::Entity<SettingsView>, cx: &mut gpui::VisualTestContext, text: &str) {
        std::fs::write(config::config_path(), text).unwrap();
        view.update(cx, |this, cx| this.reload(cx));
    }

    fn row(key: &str) -> usize {
        let at = SETTINGS.iter().position(|s| s.path.join(".") == key);
        at.unwrap()
    }

    fn text(view: &gpui::Entity<SettingsView>, cx: &mut gpui::VisualTestContext) -> Option<String> {
        view.update(cx, |this, _| {
            this.edit.as_ref().map(|e| e.line.text.clone())
        })
    }

    #[gpui::test]
    fn escape_undoes_what_a_pause_saved(cx: &mut gpui::TestAppContext) {
        let (view, cx) = open(cx, "escape", "[font]\nsize = 14\n");
        view.update(cx, |this, cx| this.enter(row("font.size"), cx));
        cx.simulate_keystrokes("4 0");
        cx.executor().advance_clock(TYPING_PAUSE);
        cx.run_until_parked();
        assert_eq!(file(), "[font]\nsize = 40\n");
        cx.simulate_keystrokes("escape");
        assert_eq!(file(), "[font]\nsize = 14\n");
    }

    #[gpui::test]
    fn composed_text_opens_the_search(cx: &mut gpui::TestAppContext) {
        let (view, cx) = open(cx, "compose", "");
        // Not a key the window takes, so GPUI gives its text to the field.
        let commit = gpui::Keystroke {
            modifiers: gpui::Modifiers::command(),
            key: "f20".into(),
            key_char: Some("日".into()),
        };
        cx.update(|window, cx| window.dispatch_keystroke(commit, cx));
        cx.run_until_parked();
        view.read_with(cx, |this, _| {
            assert_eq!(this.search.text, "日");
            assert!(this.active == Some(Field::Search));
        });
    }

    #[gpui::test]
    fn a_pause_leaves_scrollback_alone(cx: &mut gpui::TestAppContext) {
        let before = "[shell]\nscrollback = 10000\n";
        let (view, cx) = open(cx, "scrollback", before);
        view.update(cx, |this, cx| this.enter(row("shell.scrollback"), cx));
        cx.simulate_keystrokes("5");
        cx.executor().advance_clock(TYPING_PAUSE);
        cx.run_until_parked();
        assert_eq!(file(), before);
        cx.simulate_keystrokes("0 0 0 0 enter");
        assert_eq!(file(), "[shell]\nscrollback = 50000\n");
    }

    #[gpui::test]
    fn quitting_saves_what_was_typed(cx: &mut gpui::TestAppContext) {
        let app = cx.clone();
        let (view, cx) = open(cx, "quit", "[shell]\nargs = [\"-l\"]\n");
        view.update(cx, |this, cx| this.enter(row("shell.args"), cx));
        cx.simulate_keystrokes("- i");
        app.quit();
        assert_eq!(file(), "[shell]\nargs = [\"-l\", \"-i\"]\n");
    }

    #[gpui::test]
    fn a_field_works_again_once_the_file_does(cx: &mut gpui::TestAppContext) {
        let (view, cx) = open(cx, "broken", "[font]\nsize = 14\n");
        view.update(cx, |this, cx| this.enter(row("font.size"), cx));
        write(&view, cx, "[font\nsize = 14\n");
        assert_eq!(text(&view, cx), None);
        write(&view, cx, "[font]\nsize = 18\n");
        assert_eq!(text(&view, cx).as_deref(), Some("18.0"));
        write(&view, cx, "[font]\nsize = 20\n");
        assert_eq!(text(&view, cx).as_deref(), Some("20.0"), "an idle field");
    }

    #[gpui::test]
    fn the_current_theme_can_be_picked_to_drop_overrides(cx: &mut gpui::TestAppContext) {
        let text = "[colors]\npreset = \"nord\"\nbackground = \"#000011\"\n";
        let (view, cx) = open(cx, "theme", text);
        view.update(cx, |this, cx| {
            this.set(row("colors.preset"), SettingValue::Text("nord".into()), cx);
        });
        assert_eq!(file(), "[colors]\npreset = \"nord\"\n");
    }

    #[gpui::test]
    fn a_theme_preview_ends_with_its_card_and_with_the_pointer(cx: &mut gpui::TestAppContext) {
        let (view, cx) = open(cx, "preview", "");
        let preview = |cx: &mut gpui::VisualTestContext| {
            view.update(cx, |this, cx| {
                this.theme_preview = Some("dracula");
                cx.notify();
            });
            cx.run_until_parked();
        };
        preview(cx);
        assert!(view.update(cx, |this, _| this.theme_preview.is_some()));
        cx.simulate_event(MouseExitEvent::default());
        assert!(view.update(cx, |this, _| this.theme_preview.is_none()));

        preview(cx);
        view.update(cx, |this, cx| this.enter_search(cx));
        cx.simulate_keystrokes("s c r o l l");
        assert!(view.update(cx, |this, _| this.theme_preview.is_none()));
    }

    #[gpui::test]
    fn a_new_key_works_without_a_terminal_window(cx: &mut gpui::TestAppContext) {
        let (view, cx) = open(cx, "keymap", "");
        let bound = |cx: &mut gpui::VisualTestContext| {
            let keymap = cx.update(|_, cx| cx.key_bindings());
            let key = gpui::Keystroke::parse("ctrl-alt-j").unwrap();
            let keymap = keymap.borrow();
            keymap
                .bindings()
                .any(|b| b.match_keystrokes(std::slice::from_ref(&key)) == Some(false))
        };
        assert!(!bound(cx));
        write(&view, cx, "[keymap]\n\"ctrl-alt-j\" = \"app::palette\"\n");
        assert!(bound(cx));
    }

    /// The opacity slider, alone on screen, and the middle of its knob.
    fn slider<'a>(
        cx: &'a mut gpui::TestAppContext,
        name: &str,
        opacity: f64,
    ) -> (
        gpui::Entity<SettingsView>,
        gpui::Point<Pixels>,
        &'a mut gpui::VisualTestContext,
    ) {
        let (view, cx) = open(cx, name, &format!("[window]\nopacity = {opacity:?}\n"));
        view.update(cx, |this, cx| {
            this.search = LineEdit::new("window.opacity".into());
            cx.notify();
        });
        cx.run_until_parked();
        let knob = view.update(cx, |this, _| {
            let row = row("window.opacity");
            let track = this.bounds.borrow()[&row];
            let (x, _) = this.slider(row, px(0.0)).unwrap();
            point(x, track.center().y)
        });
        (view, knob, cx)
    }

    fn down(at: gpui::Point<Pixels>) -> gpui::MouseDownEvent {
        gpui::MouseDownEvent {
            position: at,
            button: MouseButton::Left,
            click_count: 1,
            ..Default::default()
        }
    }

    fn up(at: gpui::Point<Pixels>) -> gpui::MouseUpEvent {
        gpui::MouseUpEvent {
            position: at,
            button: MouseButton::Left,
            click_count: 1,
            ..Default::default()
        }
    }

    fn moved(at: gpui::Point<Pixels>, button: Option<MouseButton>) -> gpui::MouseMoveEvent {
        gpui::MouseMoveEvent {
            position: at,
            pressed_button: button,
            ..Default::default()
        }
    }

    #[gpui::test]
    fn a_click_on_a_sliders_knob_changes_nothing(cx: &mut gpui::TestAppContext) {
        let (view, knob, cx) = slider(cx, "knob", 1.0);
        let before = file();
        for off in [-6.0, 0.0, 6.0] {
            let at = point(knob.x + px(off), knob.y);
            cx.simulate_event(down(at));
            assert!(view.update(cx, |this, _| this.drag.is_some()));
            cx.simulate_event(up(at));
            assert_eq!(file(), before, "{off} from the middle");
        }
        // Taken hold of off its middle, it still doesn't jump.
        let at = point(knob.x - px(6.0), knob.y);
        cx.simulate_event(down(at));
        cx.simulate_event(moved(at, Some(MouseButton::Left)));
        assert!(view.update(cx, |this, _| this.drag.unwrap().value == 1.0));
        let left = point(px(0.0), knob.y);
        cx.simulate_event(moved(left, Some(MouseButton::Left)));
        cx.simulate_event(up(left));
        assert_eq!(file(), "[window]\nopacity = 0.0\n");
    }

    #[gpui::test]
    fn a_click_within_one_frame_lets_go_of_the_slider(cx: &mut gpui::TestAppContext) {
        let (view, knob, cx) = slider(cx, "quick", 1.0);
        let at = point(knob.x - px(60.0), knob.y);
        // Down, and no frame since: nothing has asked for one.
        view.update(cx, |this, _| {
            this.drag = Some(Drag {
                row: row("window.opacity"),
                value: 0.5,
                grip: px(0.0),
            });
        });
        cx.simulate_event(up(at));
        assert!(view.update(cx, |this, _| this.drag.is_none()));
        assert_eq!(file(), "[window]\nopacity = 0.5\n", "the click counts");

        // And a release that never arrives, outside the window say.
        cx.simulate_event(down(at));
        assert!(view.update(cx, |this, _| this.drag.is_some()));
        cx.simulate_event(moved(at, None));
        assert!(view.update(cx, |this, _| this.drag.is_none()));
    }
}
