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
    KeyDownEvent, MouseButton, ParentElement, Pixels, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, Subscription, UniformListScrollHandle, Window, div, point,
    px,
};
use toml_edit::DocumentMut;

use super::controls::{border, button, dim};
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
    focus: FocusHandle,
    pub(super) active: Option<Field>,
    /// The text of the active row, if it's one that's typed.
    pub(super) edit: Option<Edit>,
    /// Counts keystrokes, so a pause can tell whether it was one.
    typed: usize,
    pub(super) menu: Option<Menu>,
    /// A slider being dragged, and where to. Saved on release.
    pub(super) drag: Option<(usize, f64)>,
    pub(super) theme_preview: Option<&'static str>,
    /// Where sliders and menu buttons were last painted.
    pub(super) bounds: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    scroll: ScrollHandle,

    _watcher: Option<config::ConfigWatcher>,
    _subscriptions: Vec<Subscription>,
}

impl SettingsView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut watcher = None;
        if let Some((w, mut rx)) = config::watch() {
            watcher = Some(w);
            cx.spawn(async move |this, cx| {
                while let Some(()) = rx.next().await {
                    if this.update(cx, |this, cx| this.reload(cx)).is_err() {
                        break;
                    }
                }
            })
            .detach();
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
        window.focus(&focus);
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
            _subscriptions: subscriptions,
        };
        this.adopt(Config::default());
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
                    self.adopt(config);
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
        cx.notify();
    }

    fn adopt(&mut self, config: Config) {
        // Terminal windows do this too, but there may not be one.
        if self.config.crash_reports.enabled && !config.crash_reports.enabled {
            crate::telemetry::disable();
        }
        let resolved = keymap::resolve(&config.keymap);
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
                self.adopt(config);
            }
            Err(message) => self.save_error = Some(message),
        }
        cx.notify();
    }

    pub(super) fn value(&self, row: usize) -> SettingValue {
        (SETTINGS[row].get)(&self.config)
    }

    pub(super) fn set(&mut self, row: usize, value: SettingValue, cx: &mut Context<Self>) {
        if self.locked() || self.value(row) == value {
            return;
        }
        let setting = &SETTINGS[row];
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
        if SETTINGS[row].is_typed() && !self.locked() {
            self.edit = Some(Edit::new(self.edit_text(row)));
        }
        cx.notify();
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

    fn line_changed(&mut self, cx: &mut Context<Self>) {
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

    /// A slider's value with the pointer at `x`.
    pub(super) fn drag_to(&mut self, row: usize, x: Pixels, cx: &mut Context<Self>) {
        let bounds = self.bounds.borrow().get(&row).copied();
        if let (Control::Slider { min, max }, Some(b)) = (SETTINGS[row].control, bounds) {
            let along = f64::from((x - b.origin.x) / b.size.width).clamp(0.0, 1.0);
            self.drag = Some((row, write::round(min + along * (max - min), 2)));
            cx.notify();
        }
    }

    fn end_drag(&mut self, cx: &mut Context<Self>) {
        if let Some((row, value)) = self.drag.take() {
            self.set(row, SettingValue::Float(value), cx);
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
        let searching = self.active == Some(Field::Search);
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
                line_edit::render(&self.search, "Search settings", theme, cx, |this| {
                    Some(&mut this.search)
                })
            } else {
                div()
                    .when(self.search.text.is_empty(), |d| d.text_color(dim(theme)))
                    .child(text)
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
    fn render_drag_overlay(&self, row: usize, cx: &Context<Self>) -> Div {
        div()
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_move(cx.listener(move |this, ev: &gpui::MouseMoveEvent, _, cx| {
                this.drag_to(row, ev.position.x, cx);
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
        let theme = match self.theme_preview {
            Some(name) => Theme::from_config(&ColorsConfig {
                preset: Some(name.to_string()),
                ..Default::default()
            }),
            None => Theme::resolve(&self.config.colors, self.dark),
        };
        let lines = self.lines();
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
            .when_some(self.drag, |d, (row, _)| {
                d.child(self.render_drag_overlay(row, cx))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
