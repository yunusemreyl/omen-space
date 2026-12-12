//! Security tab, step 6: Alerts group (new USB devices, programs that
//! start accepting network connections). Alerts only: nothing is blocked.

use crate::i18n;
use crate::settings_backup_ui::on_runtime;
use adw::prelude::*;
use gtk::glib;
use libadwaita as adw;
use omen_types::{AlertEntry, AlertsStatus};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// How many recent alerts are listed.
const RECENT_ROWS: usize = 10;

pub(crate) fn usbguard_text(state: Option<&str>) -> Option<&'static str> {
    Some(match state? {
        "active" => i18n::t("alerts_usbguard_active"),
        _ => i18n::t("alerts_usbguard_inactive"),
    })
}

fn alert_row(a: &AlertEntry) -> gtk::Widget {
    let time = glib::DateTime::from_unix_local(a.time as i64)
        .and_then(|d| d.format("%x %H:%M"))
        .map(|s| s.to_string())
        .unwrap_or_default();
    let row = adw::ActionRow::builder()
        .title(glib::markup_escape_text(&a.title).as_str())
        .subtitle(glib::markup_escape_text(&format!("{time} · {}", a.body)).as_str())
        .subtitle_lines(3)
        .build();
    if a.warning {
        row.add_prefix(
            &gtk::Image::builder()
                .icon_name("dialog-warning-symbolic")
                .css_classes(["warning"])
                .build(),
        );
    }
    row.upcast()
}

pub fn build_group() -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title(i18n::t("alerts_title"))
        .description(i18n::t("alerts_desc"))
        .build();
    let usb = adw::SwitchRow::builder()
        .title(i18n::t("alerts_usb"))
        .subtitle(i18n::t("alerts_usb_sub"))
        .build();
    let listening = adw::SwitchRow::builder()
        .title(i18n::t("alerts_listening"))
        .subtitle(i18n::t("alerts_listening_sub"))
        .build();
    let usbguard = adw::ActionRow::builder()
        .title("USBGuard")
        .visible(false)
        .build();
    let recent = adw::ExpanderRow::builder()
        .title(i18n::t("alerts_recent"))
        .build();
    group.add(&usb);
    group.add(&listening);
    group.add(&usbguard);
    group.add(&recent);

    let syncing = Rc::new(Cell::new(false));
    let recent_rows: Rc<RefCell<Vec<gtk::Widget>>> = Rc::new(RefCell::new(Vec::new()));

    let show: Rc<dyn Fn(Result<AlertsStatus, String>)> = {
        let (usb, listening, usbguard, recent, syncing, rows) = (
            usb.clone(),
            listening.clone(),
            usbguard.clone(),
            recent.clone(),
            syncing.clone(),
            recent_rows.clone(),
        );
        Rc::new(move |res| {
            let Ok(st) = res else { return };
            syncing.set(true);
            usb.set_active(st.usb);
            listening.set_active(st.listening);
            syncing.set(false);
            match usbguard_text(st.usbguard.as_deref()) {
                Some(t) => {
                    usbguard.set_subtitle(t);
                    usbguard.set_visible(true);
                }
                None => usbguard.set_visible(false),
            }
            for r in rows.borrow_mut().drain(..) {
                recent.remove(&r);
            }
            recent.set_subtitle(&if st.recent.is_empty() {
                i18n::t("alerts_none").to_string()
            } else {
                st.recent.len().to_string()
            });
            recent.set_enable_expansion(!st.recent.is_empty());
            for a in st.recent.iter().take(RECENT_ROWS) {
                let r = alert_row(a);
                recent.add_row(&r);
                rows.borrow_mut().push(r);
            }
        })
    };

    let apply: Rc<dyn Fn()> = {
        let (usb, listening, show, syncing) = (
            usb.clone(),
            listening.clone(),
            show.clone(),
            syncing.clone(),
        );
        Rc::new(move || {
            if syncing.get() {
                return;
            }
            let (u, l) = (usb.is_active(), listening.is_active());
            let (show, usb) = (show.clone(), usb.clone());
            glib::spawn_future_local(async move {
                let res = on_runtime(crate::daemon_client::set_alerts_async(u, l)).await;
                if let Err(e) = &res {
                    crate::undervolt_trial::toast(usb.root().as_ref(), e);
                    show(on_runtime(crate::daemon_client::get_alerts_async()).await);
                } else {
                    show(res);
                }
            });
        })
    };
    {
        let apply = apply.clone();
        usb.connect_active_notify(move |_| apply());
    }
    {
        let apply = apply.clone();
        listening.connect_active_notify(move |_| apply());
    }

    let refresh: Rc<dyn Fn()> = {
        let show = show.clone();
        Rc::new(move || {
            let show = show.clone();
            glib::spawn_future_local(async move {
                show(on_runtime(crate::daemon_client::get_alerts_async()).await);
            });
        })
    };
    {
        let refresh = refresh.clone();
        group.connect_map(move |_| refresh());
    }
    {
        let (g, refresh) = (group.downgrade(), refresh.clone());
        glib::timeout_add_seconds_local(5, move || {
            let Some(g) = g.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if g.is_mapped() {
                refresh();
            }
            glib::ControlFlow::Continue
        });
    }
    group
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usbguard_states() {
        assert_eq!(usbguard_text(None), None);
        assert_eq!(
            usbguard_text(Some("active")),
            Some(i18n::t("alerts_usbguard_active"))
        );
        assert_eq!(
            usbguard_text(Some("inactive")),
            Some(i18n::t("alerts_usbguard_inactive"))
        );
    }
}
