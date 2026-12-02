//! In-window toast notifications.
//!
//! The main window's content is an `adw::ToastOverlay` wrapping the
//! `adw::ToolbarView` that `render_ui` builds, so any page can show a short,
//! non-blocking message with [`show`].

use adw::prelude::*;
use libadwaita as adw;

/// Seconds a toast stays visible.
const TOAST_TIMEOUT_S: u32 = 3;

/// Wrap the window's main view in a toast overlay and make it the window content.
pub fn set_window_content(window: &adw::ApplicationWindow, view: &adw::ToolbarView) {
    let overlay = adw::ToastOverlay::new();
    overlay.set_child(Some(view));
    window.set_content(Some(&overlay));
}

fn overlay(window: &adw::ApplicationWindow) -> Option<adw::ToastOverlay> {
    window.content()?.downcast::<adw::ToastOverlay>().ok()
}

/// The `ToolbarView` inside the overlay, e.g. to add a banner above the pages.
pub fn toolbar_view(window: &adw::ApplicationWindow) -> Option<adw::ToolbarView> {
    overlay(window)?
        .child()?
        .downcast::<adw::ToolbarView>()
        .ok()
}

/// Show `msg` as a toast at the bottom of the main window.
pub fn show(window: &adw::ApplicationWindow, msg: &str) {
    let Some(overlay) = overlay(window) else {
        eprintln!(
            "[omen-gui] toast: main window has no ToastOverlay, dropping {:?}",
            msg
        );
        return;
    };
    let toast = adw::Toast::new(msg);
    toast.set_timeout(TOAST_TIMEOUT_S);
    overlay.add_toast(toast);
}
