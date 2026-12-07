//! "Reduce lag under load" controls (#458, step 2), shown in the Network panel.
//! The daemon does the work (`org.hp.omen.Network`); this only edits and shows
//! its settings.

use gtk::glib;
use gtk::prelude::*;

use crate::i18n;
use crate::settings_backup_ui::on_runtime;

pub(super) fn build() -> gtk::Box {
    let section = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .margin_top(6)
        .build();

    let head = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .build();
    let title_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .hexpand(true)
        .build();
    title_box.append(
        &gtk::Label::builder()
            .label(i18n::t("net_lag_title"))
            .css_classes(["os-mon-key"])
            .halign(gtk::Align::Start)
            .build(),
    );
    title_box.append(
        &gtk::Label::builder()
            .label(i18n::t("net_lag_desc"))
            .css_classes(["os-panel-sub"])
            .halign(gtk::Align::Start)
            .wrap(true)
            .max_width_chars(80)
            .xalign(0.0)
            .build(),
    );
    head.append(&title_box);
    let switch = gtk::Switch::builder().valign(gtk::Align::Center).build();
    head.append(&switch);
    section.append(&head);

    let spin = |tip: &str| {
        let s = gtk::SpinButton::with_range(0.0, 100_000.0, 1.0);
        s.set_digits(0);
        s.set_width_chars(6);
        s.set_tooltip_text(Some(tip));
        s
    };
    let down = spin(i18n::t("net_lag_zero_tip"));
    let up = spin(i18n::t("net_lag_zero_tip"));
    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .build();
    for (label, sb) in [
        (i18n::t("net_lag_down"), &down),
        (i18n::t("net_lag_up"), &up),
    ] {
        row.append(
            &gtk::Label::builder()
                .label(label)
                .css_classes(["os-mon-key"])
                .build(),
        );
        row.append(sb);
        row.append(
            &gtk::Label::builder()
                .label("Mbit/s")
                .css_classes(["os-panel-sub"])
                .build(),
        );
    }
    let apply = gtk::Button::builder()
        .label(i18n::t("net_lag_apply"))
        .halign(gtk::Align::End)
        .hexpand(true)
        .build();
    row.append(&apply);
    section.append(&row);

    section.append(
        &gtk::Label::builder()
            .label(i18n::t("net_lag_hint"))
            .css_classes(["os-panel-sub"])
            .halign(gtk::Align::Start)
            .wrap(true)
            .max_width_chars(80)
            .xalign(0.0)
            .build(),
    );
    let status = gtk::Label::builder()
        .label("")
        .css_classes(["os-mon-kv-val"])
        .halign(gtk::Align::Start)
        .wrap(true)
        .max_width_chars(80)
        .xalign(0.0)
        .build();
    section.append(&status);

    // Ignore switch notifications caused by loading the current state.
    let loading = std::rc::Rc::new(std::cell::Cell::new(true));

    let show = {
        let (switch, down, up, status, loading) = (
            switch.clone(),
            down.clone(),
            up.clone(),
            status.clone(),
            loading.clone(),
        );
        move |res: Result<omen_types::ShapingStatus, String>| {
            loading.set(true);
            match res {
                Ok(st) => {
                    switch.set_active(st.enabled);
                    down.set_value(st.download_mbit as f64);
                    up.set_value(st.upload_mbit as f64);
                    status.set_label(&status_text(&st));
                }
                Err(e) => status.set_label(&format!("{}: {}", i18n::t("net_lag_error"), e)),
            }
            loading.set(false);
        }
    };

    {
        let show = show.clone();
        glib::spawn_future_local(async move {
            let t = std::time::Instant::now();
            let res = on_runtime(crate::daemon_client::get_shaping_async()).await;
            debug_log(&format!(
                "get -> {:?} in {:?}",
                res.as_ref().map(|s| s.enabled),
                t.elapsed()
            ));
            show(res);
        });
    }

    let submit = {
        let (switch, down, up, show) = (switch.clone(), down.clone(), up.clone(), show.clone());
        move || {
            let (en, d, u) = (switch.is_active(), down.value() as u32, up.value() as u32);
            let show = show.clone();
            debug_log(&format!(
                "set requested: enabled={} down={} up={}",
                en, d, u
            ));
            glib::spawn_future_local(async move {
                let t = std::time::Instant::now();
                let res = on_runtime(crate::daemon_client::set_shaping_async(en, d, u)).await;
                debug_log(&format!(
                    "set -> {:?} in {:?}",
                    res.as_ref().map(|s| s.active),
                    t.elapsed()
                ));
                show(res);
            });
        }
    };
    {
        let submit = submit.clone();
        apply.connect_clicked(move |_| submit());
    }
    switch.connect_active_notify(move |sw| {
        debug_log(&format!(
            "switch -> {} (loading={})",
            sw.is_active(),
            loading.get()
        ));
        if !loading.get() {
            submit();
        }
    });

    section
}

fn status_text(st: &omen_types::ShapingStatus) -> String {
    if !st.tools_available {
        return i18n::t("net_lag_no_tools").to_string();
    }
    if let Some(ref e) = st.error {
        return format!("{}: {}", i18n::t("net_lag_error"), e);
    }
    match (st.active, st.device.as_deref()) {
        (true, Some(dev)) => i18n::t("net_lag_active").replace("{dev}", dev),
        _ => i18n::t("net_lag_off").to_string(),
    }
}

/// Timing log for the lag-reduction controls, on stderr when
/// `OMEN_DEBUG_NET=1` is set.
fn debug_log(msg: &str) {
    if std::env::var_os("OMEN_DEBUG_NET").is_some() {
        eprintln!("[omen-gui] shaping: {}", msg);
    }
}
