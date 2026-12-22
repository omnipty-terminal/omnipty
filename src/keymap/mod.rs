pub mod actions;
pub mod default;
pub mod registry;
pub mod resolve;

pub use resolve::{ResolvedKeymap, resolve};

/// Swap the app's key bindings for these. GPUI's keymap is app-global, so
/// this also refreshes the menu bar's key equivalents.
pub fn install(keymap: &ResolvedKeymap, cx: &mut gpui::App) {
    cx.clear_key_bindings();
    let bindings = keymap.bindings(cx);
    cx.bind_keys(bindings);
    if cfg!(target_os = "macos") {
        cx.set_menus(crate::menus());
    }
}
