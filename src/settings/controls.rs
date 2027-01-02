//! What each kind of control looks like.

use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, Context, Div, ElementId, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, anchored, canvas,
    div, point, px, relative, uniform_list,
};

use super::meta::{Control, SETTINGS, has_overrides};
use super::view::{Field, SettingsView};
use super::write::SettingValue;
use crate::app::theme_swatches;
use crate::config::Theme;
use crate::config::theme::PRESET_NAMES;
use crate::line_edit;
use crate::terminal::colors::blend;

const FIELD_WIDTH: f32 = 230.0;
/// Across a slider's knob.
pub(super) const KNOB: f32 = 14.0;
const MENU_ROW: f32 = 26.0;
/// Menus longer than this scroll, and can be filtered by typing.
const MENU_ROWS: usize = 12;

pub(super) fn dim(theme: &Theme) -> gpui::Hsla {
    blend(theme.foreground, theme.background, 0.45)
}

pub(super) fn border(theme: &Theme) -> gpui::Hsla {
    blend(theme.foreground, theme.background, 0.8)
}

pub(super) fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    theme: &Theme,
) -> Stateful<Div> {
    let hover = blend(theme.background, theme.foreground, 0.1);
    div()
        .id(id)
        .flex_none()
        .px_2()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(border(theme))
        .cursor_pointer()
        .hover(move |d| d.bg(hover))
        .child(label.into())
}

impl SettingsView {
    pub(super) fn render_control(
        &self,
        row: usize,
        theme: &Theme,
        cx: &Context<Self>,
    ) -> AnyElement {
        let setting = &SETTINGS[row];
        let value = self.value(row);
        match setting.control {
            Control::Toggle => {
                self.render_toggle(row, value == SettingValue::Bool(true), theme, cx)
            }
            Control::Choice(options) => {
                let value = setting.show(&value);
                let label = options.iter().find(|(v, _)| *v == value);
                self.render_menu_button(row, label.map_or("", |(_, l)| *l).into(), theme, cx)
            }
            Control::ThemeMenu => {
                let label = match value {
                    SettingValue::Unset => "Not set".to_string(),
                    value => setting.show(&value),
                };
                self.render_menu_button(row, label, theme, cx)
            }
            Control::Theme => self.render_themes(row, theme, cx),
            Control::Slider { min, max } => self.render_slider(row, min, max, theme, cx),
            Control::Number { .. } => div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .child(self.render_field(row, 90.0, theme, cx))
                .child(
                    button(("less", row), "−", theme)
                        .on_click(cx.listener(move |this, _, _, cx| this.step(row, false, cx))),
                )
                .child(
                    button(("more", row), "+", theme)
                        .on_click(cx.listener(move |this, _, _, cx| this.step(row, true, cx))),
                )
                .into_any_element(),
            Control::Text { .. } | Control::Duration => {
                self.render_field(row, FIELD_WIDTH, theme, cx)
            }
            Control::StringList => {
                let SettingValue::List(items) = value else {
                    return div().into_any_element();
                };
                column()
                    .child(self.render_items(row, 0, &items, theme, cx))
                    .child(self.render_field(row, FIELD_WIDTH, theme, cx))
                    .into_any_element()
            }
            Control::Font => {
                let families = self.families(row);
                column()
                    .child(self.render_menu_button(row, families[0].clone(), theme, cx))
                    .child(self.render_items(row, 1, &families, theme, cx))
                    .child(
                        button(("add", row), "Add a fallback", theme).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.open_menu(row, true, cx);
                            },
                        )),
                    )
                    .into_any_element()
            }
        }
    }

    fn render_toggle(&self, row: usize, on: bool, theme: &Theme, cx: &Context<Self>) -> AnyElement {
        div()
            .id(("toggle", row))
            .flex_none()
            .w(px(34.0))
            .h(px(18.0))
            .p(px(2.0))
            .rounded_full()
            .flex()
            .flex_row()
            .when(on, |d| d.justify_end())
            .bg(if on { theme.ansi[4] } else { border(theme) })
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.press(row, cx)))
            .child(div().size(px(14.0)).rounded_full().bg(theme.background))
            .into_any_element()
    }

    /// A box with the value in it, or the text being typed.
    fn render_field(
        &self,
        row: usize,
        width: f32,
        theme: &Theme,
        cx: &Context<Self>,
    ) -> AnyElement {
        let setting = &SETTINGS[row];
        let placeholder = match setting.control {
            Control::Text { placeholder, .. } => placeholder,
            Control::StringList => "add one, then ⏎",
            _ => "",
        };
        let active = self.active == Some(Field::Row(row));
        let edit = self.edit.as_ref().filter(|_| active);
        let frame = div()
            .id(("field", row))
            .flex_none()
            .w(px(width))
            .min_h(px(26.0))
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(match edit {
                Some(e) if e.error.is_some() => theme.ansi[1],
                Some(_) => theme.ansi[4],
                None => border(theme),
            })
            .overflow_hidden()
            .cursor_text()
            .on_click(cx.listener(move |this, _, _, cx| this.enter(row, cx)));
        if let Some(edit) = edit {
            let line = line_edit::render(
                &edit.line,
                placeholder,
                theme,
                cx,
                &self.focus,
                Self::edit_line,
                Self::line_changed,
            );
            return frame.child(line).into_any_element();
        }
        let text = match setting.control {
            Control::StringList => String::new(),
            _ => setting.show(&self.value(row)),
        };
        if text.is_empty() {
            return frame
                .text_color(dim(theme))
                .child(placeholder)
                .into_any_element();
        }
        frame.child(text).into_any_element()
    }

    /// Removable items, from `from` on.
    fn render_items(
        &self,
        row: usize,
        from: usize,
        items: &[String],
        theme: &Theme,
        cx: &Context<Self>,
    ) -> Div {
        column().children(items.iter().enumerate().skip(from).map(|(ix, item)| {
            div()
                .w_full()
                .px_2()
                .py(px(2.0))
                .rounded_md()
                .bg(blend(theme.background, theme.foreground, 0.08))
                .flex()
                .flex_row()
                .gap_2()
                .child(div().flex_1().min_w_0().child(item.clone()))
                .child(
                    div()
                        .id(SharedString::from(format!("remove-{row}-{ix}")))
                        .flex_none()
                        .cursor_pointer()
                        .text_color(dim(theme))
                        .child("×")
                        .on_click(cx.listener(move |this, _, _, cx| this.remove_item(row, ix, cx))),
                )
        }))
    }

    fn render_slider(
        &self,
        row: usize,
        min: f64,
        max: f64,
        theme: &Theme,
        cx: &Context<Self>,
    ) -> AnyElement {
        let value = match (self.drag, self.value(row)) {
            (Some(drag), _) if drag.row == row => drag.value,
            (_, SettingValue::Float(value)) => value,
            _ => min,
        };
        let along = ((value - min) / (max - min)).clamp(0.0, 1.0) as f32;
        let bar = |color| {
            div()
                .absolute()
                .left_0()
                .top(px(7.0))
                .h(px(4.0))
                .rounded_full()
                .bg(color)
        };
        div()
            .flex_none()
            .w(px(FIELD_WIDTH))
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .h(px(18.0))
                    .relative()
                    .cursor_pointer()
                    .child(self.record_bounds(row))
                    .child(bar(border(theme)).w_full())
                    .child(bar(theme.ansi[4]).w(relative(along)))
                    .child(
                        div()
                            .absolute()
                            .left(relative(along))
                            // Inside the track even at the ends, where
                            // half a knob couldn't be grabbed.
                            .ml(px(-KNOB * along))
                            .top(px(2.0))
                            .size(px(KNOB))
                            .rounded_full()
                            .bg(theme.foreground),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                            this.start_drag(row, ev.position.x, cx);
                        }),
                    )
                    // A click can be over before the overlay that follows
                    // the drag is there to see it end.
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.end_drag(cx)),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.end_drag(cx)),
                    ),
            )
            .child(div().flex_none().child(format!("{value:.2}")))
            .into_any_element()
    }

    fn render_themes(&self, row: usize, theme: &Theme, cx: &Context<Self>) -> AnyElement {
        let current = SETTINGS[row].show(&self.value(row));
        let overridden = has_overrides(&self.config.colors);
        let cards = PRESET_NAMES.iter().enumerate().map(|(ix, name)| {
            div()
                .id(("theme", ix))
                .w(px(290.0))
                .px_2()
                .py_1()
                .rounded_md()
                .flex()
                .flex_row()
                .items_center()
                .cursor_pointer()
                .when(*name == current, |d| d.bg(theme.selection_bg))
                .child(div().flex_1().child(*name))
                .child(theme_swatches(name))
                .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                    if *over && !this.locked() {
                        this.theme_preview = Some(name);
                    } else if this.theme_preview == Some(name) {
                        this.theme_preview = None;
                    }
                    cx.notify();
                }))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.enter(row, cx);
                    this.set(row, SettingValue::Text(name.to_string()), cx);
                }))
        });
        div()
            .px_3()
            .pb_2()
            .when(overridden, |d| {
                d.child(
                    div()
                        .pb_1()
                        .text_size(px(11.0))
                        .text_color(theme.ansi[3])
                        .child(
                            "Picking a theme removes the individual colors set under [colors] \
                             in config.toml",
                        ),
                )
            })
            .child(div().flex().flex_row().flex_wrap().gap_1().children(cards))
            .into_any_element()
    }

    fn render_menu_button(
        &self,
        row: usize,
        label: String,
        theme: &Theme,
        cx: &Context<Self>,
    ) -> AnyElement {
        button(("menu", row), "", theme)
            .relative()
            .w(px(FIELD_WIDTH))
            .flex()
            .flex_row()
            .gap_2()
            .child(self.record_bounds(row))
            .child(div().flex_1().min_w_0().child(label))
            .child(div().flex_none().text_color(dim(theme)).child("▾"))
            .on_click(cx.listener(move |this, _, _, cx| this.press(row, cx)))
            .into_any_element()
    }

    /// The open menu, under the button it belongs to, with the rest of the
    /// window covered so a click anywhere else only closes it.
    pub(super) fn render_menu(&self, theme: &Theme, cx: &Context<Self>) -> Div {
        let (Some(menu), bounds) = (&self.menu, self.bounds.borrow()) else {
            return div();
        };
        let Some(under) = bounds.get(&menu.row) else {
            return div();
        };
        let long = menu.items.len() > MENU_ROWS;
        let rows = menu.shown.len().clamp(1, MENU_ROWS);
        let (selected_bg, dimmed) = (theme.selection_bg, dim(theme));
        let list = uniform_list(
            "menu-items",
            menu.shown.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                let Some(menu) = &this.menu else {
                    return Vec::new();
                };
                range
                    .map(|at| {
                        div()
                            .id(at)
                            .w_full()
                            .h(px(MENU_ROW))
                            .px_2()
                            .flex()
                            .items_center()
                            .rounded_md()
                            .whitespace_nowrap()
                            .cursor_pointer()
                            .when(at == menu.selected, |d| d.bg(selected_bg))
                            .child(menu.items[menu.shown[at]].1.clone())
                            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                                if let Some(menu) = &mut this.menu
                                    && menu.selected != at
                                {
                                    menu.selected = at;
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(move |this, _, _, cx| this.choose(Some(at), cx)))
                    })
                    .collect()
            }),
        )
        .track_scroll(&menu.scroll)
        .h(px(MENU_ROW * rows as f32));
        let panel = div()
            .occlude()
            .w(under.size.width.max(px(if long { 300.0 } else { 0.0 })))
            .p_1()
            .rounded_md()
            .border_1()
            .border_color(border(theme))
            .bg(blend(theme.background, theme.foreground, 0.04))
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(long, |d| {
                d.child(div().px_2().pb_1().child(line_edit::render(
                    &menu.query,
                    "Type to filter",
                    theme,
                    cx,
                    &self.focus,
                    Self::menu_line,
                    Self::line_changed,
                )))
            })
            .when(menu.shown.is_empty(), |d| {
                d.child(div().px_2().text_color(dimmed).child("No matches"))
            })
            .child(list);
        div()
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.menu = None;
                    cx.notify();
                }),
            )
            .child(
                anchored()
                    .position(under.bottom_left() + point(px(0.0), px(4.0)))
                    .snap_to_window_with_margin(px(8.0))
                    .child(panel),
            )
    }

    /// Note where the parent is painted, for sliders and menus.
    fn record_bounds(&self, row: usize) -> impl IntoElement {
        let recorded = self.bounds.clone();
        canvas(
            move |bounds, _, _| {
                recorded.borrow_mut().insert(row, bounds);
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
    }
}

fn column() -> Div {
    div()
        .flex_none()
        .w(px(FIELD_WIDTH))
        .flex()
        .flex_col()
        .items_start()
        .gap_1()
}
