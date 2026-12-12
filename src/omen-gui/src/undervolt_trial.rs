//! "Keep these voltage offsets?" (Security tab, step 4).
//!
//! The daemon applies large offsets on trial and reverts them after
//! `trial_secs` unless `Undervolt.Confirm` is called. After a successful
//! apply, this asks the user, with a countdown.

use crate::i18n;
use adw::prelude::*;
use gtk::glib;
use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// D-Bus error text from a refused or cancelled polkit check (step 2).
pub fn is_auth_error(e: &str) -> bool {
    e.contains("AccessDenied") || e.contains("Not authorized")
}

pub fn toast(root: Option<&gtk::Root>, msg: &str) {
    if let Some(win) = root.and_then(|r| r.clone().downcast::<adw::ApplicationWindow>().ok()) {
        crate::toast::show(&win, msg);
    }
}

/// Seconds left on the daemon's trial, if one is running.
async fn trial_remaining() -> Option<u64> {
    let json = crate::daemon_client::get_undervolt_state_async()
        .await
        .ok()?;
    let v: serde_json::Value = serde_json::from_str(&json).ok()?;
    v.get("trial_remaining_s")?.as_u64().filter(|&s| s > 0)
}

pub(crate) fn countdown_text(secs: u64) -> String {
    i18n::t("uv_trial_body").replace("{s}", &secs.to_string())
}

/// If the offsets just applied are on trial, ask to keep them. "Revert now"
/// puts back `prev_core` / `prev_cache`; doing nothing lets the daemon revert.
pub async fn offer_keep(
    root: Option<gtk::Root>,
    prev_core: i32,
    prev_cache: i32,
    loaded_core: Rc<RefCell<i32>>,
    loaded_cache: Rc<RefCell<i32>>,
) {
    let Some(secs) = trial_remaining().await else {
        return;
    };
    let parent = root
        .as_ref()
        .and_then(|r| r.clone().downcast::<gtk::Window>().ok());
    let dialog = adw::MessageDialog::builder()
        .heading(i18n::t("uv_trial_title"))
        .body(countdown_text(secs))
        .modal(true)
        .build();
    if let Some(p) = &parent {
        dialog.set_transient_for(Some(p));
    }
    dialog.add_response("revert", i18n::t("uv_trial_revert"));
    dialog.add_response("keep", i18n::t("uv_trial_keep"));
    dialog.set_response_appearance("keep", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("revert"));
    dialog.set_close_response("revert");

    // Countdown; at 0 the daemon has reverted on its own.
    let left = Rc::new(Cell::new(secs));
    {
        let (d, left) = (dialog.downgrade(), left.clone());
        let (lc, lca) = (loaded_core.clone(), loaded_cache.clone());
        glib::timeout_add_seconds_local(1, move || {
            let Some(d) = d.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let n = left.get().saturating_sub(1);
            left.set(n);
            if n == 0 {
                *lc.borrow_mut() = prev_core;
                *lca.borrow_mut() = prev_cache;
                d.close();
                return glib::ControlFlow::Break;
            }
            d.set_body(&countdown_text(n));
            glib::ControlFlow::Continue
        });
    }

    let root_c = root.clone();
    dialog.connect_response(None, move |d, response| {
        let keep = response == "keep";
        let left = left.clone();
        let (lc, lca, root) = (loaded_core.clone(), loaded_cache.clone(), root_c.clone());
        // Closed by the countdown: nothing to do.
        if left.get() == 0 {
            return;
        }
        left.set(0);
        d.close();
        glib::spawn_future_local(async move {
            if keep {
                match crate::settings_backup_ui::on_runtime(
                    crate::daemon_client::confirm_undervolt_async(),
                )
                .await
                {
                    Ok(_) => toast(root.as_ref(), i18n::t("uv_trial_kept")),
                    Err(e) => toast(root.as_ref(), &e),
                }
            } else {
                let _ = crate::daemon_client::set_offset_async("core".into(), prev_core).await;
                let _ = crate::daemon_client::set_offset_async("cache".into(), prev_cache).await;
                *lc.borrow_mut() = prev_core;
                *lca.borrow_mut() = prev_cache;
                toast(root.as_ref(), i18n::t("uv_trial_reverted"));
            }
        });
    });
    dialog.present();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_errors() {
        assert!(is_auth_error(
            "org.freedesktop.DBus.Error.AccessDenied: Not authorized to change CPU voltage offsets."
        ));
        assert!(!is_auth_error(
            "FAIL: MSR voltage offset readback verification failed"
        ));
    }

    #[test]
    fn countdown_mentions_seconds() {
        assert!(countdown_text(42).contains("42"));
    }
}
