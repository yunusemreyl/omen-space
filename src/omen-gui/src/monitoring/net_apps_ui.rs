//! Per-app network usage and limits (#458, step 4), in the Network panel.
//! The daemon counts and limits (`org.hp.omen.Network`); this shows the list
//! and edits limits.

use adw::prelude::*;
use gtk::glib;
use gtk::prelude::*;
use libadwaita as adw;
use std::cell::RefCell;
use std::rc::Rc;

use crate::i18n;
use crate::settings_backup_ui::on_runtime;

/// "8 Mbit/s" / "500 kbit/s".
pub(super) fn format_kbit(kbit: u32) -> String {
    if kbit >= 1000 {
        let m = kbit as f64 / 1000.0;
        if (m - m.round()).abs() < 0.05 {
            format!("{:.0} Mbit/s", m)
        } else {
            format!("{:.1} Mbit/s", m)
        }
    } else {
        format!("{} kbit/s", kbit)
    }
}

pub(super) fn build() -> gtk::Box {
    let section = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .css_classes(["os-panel"])
        .build();
    let head = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .build();
    head.append(
        &gtk::Image::builder()
            .icon_name("network-transmit-receive-symbolic")
            .pixel_size(17)
            .build(),
    );
    head.append(
        &gtk::Label::builder()
            .label(i18n::t("net_apps_title"))
            .css_classes(["os-panel-title"])
            .halign(gtk::Align::Start)
            .hexpand(true)
            .build(),
    );
    let switch = gtk::Switch::builder().valign(gtk::Align::Center).build();
    head.append(&switch);
    section.append(&head);

    section.append(
        &gtk::Label::builder()
            .label(i18n::t("net_apps_desc"))
            .css_classes(["os-panel-sub"])
            .halign(gtk::Align::Start)
            .wrap(true)
            .max_width_chars(80)
            .xalign(0.0)
            .build(),
    );

    let list_sep = gtk::Separator::builder()
        .orientation(gtk::Orientation::Horizontal)
        .visible(false)
        .build();
    section.append(&list_sep);

    let list = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(0)
        .visible(false)
        .build();
    section.append(&list);

    let loading = Rc::new(std::cell::Cell::new(true));
    let last: Rc<RefCell<Vec<omen_types::AppUsage>>> = Rc::new(RefCell::new(Vec::new()));

    let render: Render = {
        let (list, last) = (list.clone(), last.clone());
        Rc::new(move |apps: Vec<omen_types::AppUsage>| {
            // Rebuild only when the set of apps or their limits changed; rates
            // are updated in place.
            let same_shape = {
                let prev = last.borrow();
                prev.len() == apps.len()
                    && prev.iter().zip(&apps).all(|(a, b)| {
                        a.app == b.app
                            && a.download_kbit == b.download_kbit
                            && a.upload_kbit == b.upload_kbit
                            && a.running == b.running
                    })
            };
            if same_shape {
                let mut row = list.first_child();
                for a in &apps {
                    if let Some(r) = row.clone() {
                        if let Some(val) = r
                            .first_child()
                            .and_then(|k| k.next_sibling())
                            .and_then(|w| w.downcast::<gtk::Label>().ok())
                        {
                            val.set_label(&rates_text(a));
                        }
                        row = r.next_sibling();
                    }
                }
                *last.borrow_mut() = apps;
                return;
            }
            while let Some(c) = list.first_child() {
                list.remove(&c);
            }
            if apps.is_empty() {
                list.append(
                    &gtk::Label::builder()
                        .label(i18n::t("net_apps_none"))
                        .css_classes(["os-panel-sub"])
                        .halign(gtk::Align::Start)
                        .build(),
                );
            }
            for a in &apps {
                list.append(&app_row(a));
            }
            *last.borrow_mut() = apps;
        })
    };

    let refresh: Rc<dyn Fn()> = {
        let render = render.clone();
        let switch = switch.clone();
        Rc::new(move || {
            if !switch.is_active() {
                return;
            }
            let render = render.clone();
            glib::spawn_future_local(async move {
                if let Ok(apps) = on_runtime(crate::daemon_client::get_app_usage_async()).await {
                    render(apps);
                }
            });
        })
    };

    // Initial state.
    {
        let (switch, loading, refresh, list, list_sep) = (
            switch.clone(),
            loading.clone(),
            refresh.clone(),
            list.clone(),
            list_sep.clone(),
        );
        glib::spawn_future_local(async move {
            if let Ok(st) = on_runtime(crate::daemon_client::get_shaping_async()).await {
                switch.set_active(st.app_monitor);
            }
            let active = switch.is_active();
            list_sep.set_visible(active);
            list.set_visible(active);
            loading.set(false);
            refresh();
        });
    }
    {
        let (loading, refresh, list, list_sep) = (
            loading.clone(),
            refresh.clone(),
            list.clone(),
            list_sep.clone(),
        );
        switch.connect_active_notify(move |sw| {
            let active = sw.is_active();
            list_sep.set_visible(active);
            list.set_visible(active);
            if loading.get() {
                return;
            }
            let refresh = refresh.clone();
            glib::spawn_future_local(async move {
                let _ = on_runtime(crate::daemon_client::set_app_monitor_async(active)).await;
                refresh();
            });
        });
    }
    // Refresh every 3 s while visible.
    {
        let (section_w, refresh) = (section.downgrade(), refresh.clone());
        glib::timeout_add_seconds_local(3, move || {
            match section_w.upgrade() {
                Some(s) if s.is_mapped() => refresh(),
                Some(_) => {}
                None => return glib::ControlFlow::Break,
            }
            glib::ControlFlow::Continue
        });
    }
    // Limit edits come back through this hook to redraw the list.
    LIST_RENDER.with(|r| *r.borrow_mut() = Some(render));

    section
}

/// Redraws the app list with a fresh usage list.
type Render = Rc<dyn Fn(Vec<omen_types::AppUsage>)>;

thread_local! {
    static LIST_RENDER: RefCell<Option<Render>> = const { RefCell::new(None) };
}

fn rates_text(a: &omen_types::AppUsage) -> String {
    let mut s = if a.running {
        format!(
            "↓ {}  ↑ {}",
            omen_types::format_rate(a.rx_bps),
            omen_types::format_rate(a.tx_bps)
        )
    } else {
        i18n::t("net_apps_not_running").to_string()
    };
    if a.download_kbit > 0 || a.upload_kbit > 0 {
        s.push_str(&format!(
            " · {} {}{}",
            i18n::t("net_apps_limited"),
            if a.download_kbit > 0 {
                format!("↓ {}", format_kbit(a.download_kbit))
            } else {
                String::new()
            },
            if a.upload_kbit > 0 {
                format!(" ↑ {}", format_kbit(a.upload_kbit))
            } else {
                String::new()
            }
        ));
    }
    s
}

fn app_row(a: &omen_types::AppUsage) -> gtk::Box {
    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .margin_top(3)
        .margin_bottom(3)
        .build();
    row.append(
        &gtk::Label::builder()
            .label(&a.app)
            .css_classes(["os-mon-key"])
            .halign(gtk::Align::Start)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .tooltip_text(&a.app)
            .build(),
    );
    row.append(
        &gtk::Label::builder()
            .label(rates_text(a))
            .css_classes(["os-mon-kv-val"])
            .halign(gtk::Align::End)
            .build(),
    );
    let btn = gtk::Button::builder()
        .icon_name("preferences-system-time-symbolic")
        .tooltip_text(i18n::t("net_apps_limit_btn"))
        .css_classes(["flat"])
        .valign(gtk::Align::Center)
        .build();
    let app = a.clone();
    btn.connect_clicked(move |b| edit_limit(b, &app));
    row.append(&btn);
    row
}

fn edit_limit(anchor: &gtk::Button, a: &omen_types::AppUsage) {
    let Some(window) = anchor.root().and_then(|r| r.downcast::<gtk::Window>().ok()) else {
        return;
    };
    let spin = |kbit: u32| {
        let s = gtk::SpinButton::with_range(0.0, 100_000.0, 0.5);
        s.set_digits(1);
        s.set_value(kbit as f64 / 1000.0);
        s
    };
    let down = spin(a.download_kbit);
    let up = spin(a.upload_kbit);
    let grid = gtk::Grid::builder()
        .row_spacing(8)
        .column_spacing(8)
        .margin_top(6)
        .build();
    for (i, (label, sb)) in [
        (i18n::t("net_lag_down"), &down),
        (i18n::t("net_lag_up"), &up),
    ]
    .into_iter()
    .enumerate()
    {
        grid.attach(
            &gtk::Label::builder()
                .label(label)
                .halign(gtk::Align::Start)
                .build(),
            0,
            i as i32,
            1,
            1,
        );
        grid.attach(sb, 1, i as i32, 1, 1);
        grid.attach(&gtk::Label::new(Some("Mbit/s")), 2, i as i32, 1, 1);
    }
    let dialog = adw::MessageDialog::builder()
        .transient_for(&window)
        .modal(true)
        .heading(i18n::t("net_apps_limit_title").replace("{app}", &a.app))
        .body(i18n::t("net_apps_limit_body"))
        .extra_child(&grid)
        .build();
    dialog.add_response("cancel", i18n::t("btn_cancel"));
    dialog.add_response("remove", i18n::t("net_apps_limit_remove"));
    dialog.add_response("save", i18n::t("net_apps_limit_save"));
    dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("save"));
    dialog.set_close_response("cancel");
    let app = a.app.clone();
    dialog.connect_response(None, move |_, resp| {
        let (d, u) = match resp {
            "save" => (
                (down.value() * 1000.0).round() as u32,
                (up.value() * 1000.0).round() as u32,
            ),
            "remove" => (0, 0),
            _ => return,
        };
        let app = app.clone();
        glib::spawn_future_local(async move {
            if let Ok(apps) = on_runtime(crate::daemon_client::set_app_limit_async(app, d, u)).await
            {
                LIST_RENDER.with(|r| {
                    if let Some(render) = r.borrow().as_ref() {
                        render(apps);
                    }
                });
            }
        });
    });
    dialog.present();
}

#[cfg(test)]
mod tests {
    use super::format_kbit;

    #[test]
    fn kbit_formatting() {
        assert_eq!(format_kbit(500), "500 kbit/s");
        assert_eq!(format_kbit(8000), "8 Mbit/s");
        assert_eq!(format_kbit(1500), "1.5 Mbit/s");
    }
}
