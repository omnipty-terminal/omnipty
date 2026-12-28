//! The Settings window: every option in config.toml, with controls. The file
//! stays the one source of truth. The window edits single keys in it, and the
//! live reload every terminal window already does applies them.

mod controls;
pub mod meta;
mod view;
pub mod write;

use gpui::{App, AppContext as _, Bounds, px, size};

use view::SettingsView;

/// Open the Settings window, or bring the open one to the front.
pub fn open(cx: &mut App) {
    // Deferred: this runs from an action, with a window mid-update, and that
    // window may be the one to activate.
    cx.defer(|cx| {
        let existing = cx
            .windows()
            .into_iter()
            .filter_map(|w| w.downcast::<SettingsView>())
            .any(|w| {
                w.update(cx, |_, window, _| window.activate_window())
                    .is_ok()
            });
        if !existing {
            open_window(cx);
        }
        cx.activate(true);
    });
}

fn open_window(cx: &mut App) {
    let size = size(px(860.0), px(600.0));
    let front = cx.active_window().and_then(|w| {
        w.update(cx, |_, window, cx| {
            let display = window.display(cx).map(|d| d.id());
            (window.bounds().center(), display)
        })
        .ok()
    });
    let (bounds, display_id) = match front {
        Some((center, display)) => (Bounds::centered_at(center, size), display),
        None => (Bounds::centered(None, size, cx), None),
    };
    let opened = cx.open_window(
        gpui::WindowOptions {
            window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
            display_id,
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("OmniPTY Settings".into()),
                ..Default::default()
            }),
            window_min_size: Some(gpui::size(px(640.0), px(420.0))),
            app_id: Some(
                crate::cli::cli()
                    .app_id
                    .clone()
                    .unwrap_or_else(|| "omnipty".into()),
            ),
            ..Default::default()
        },
        |window, cx| cx.new(|cx| SettingsView::new(window, cx)),
    );
    cx.spawn(async move |_| {
        if let Err(e) = opened.await {
            eprintln!("omnipty: couldn't open the Settings window: {e}");
        }
    })
    .detach();
}
