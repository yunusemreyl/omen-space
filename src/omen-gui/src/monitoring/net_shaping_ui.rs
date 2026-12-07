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

    // ── Game traffic priority (step 3) ───────────────────────────────────
    section.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    let g_head = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .build();
    let g_title = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .hexpand(true)
        .build();
    g_title.append(
        &gtk::Label::builder()
            .label(i18n::t("net_game_title"))
            .css_classes(["os-mon-key"])
            .halign(gtk::Align::Start)
            .build(),
    );
    g_title.append(
        &gtk::Label::builder()
            .label(i18n::t("net_game_desc"))
            .css_classes(["os-panel-sub"])
            .halign(gtk::Align::Start)
            .wrap(true)
            .max_width_chars(80)
            .xalign(0.0)
            .build(),
    );
    g_head.append(&g_title);
    let g_switch = gtk::Switch::builder().valign(gtk::Align::Center).build();
    g_head.append(&g_switch);
    section.append(&g_head);
    let g_launch = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .build();
    g_launch.append(
        &gtk::Label::builder()
            .label(i18n::t("net_game_launch"))
            .css_classes(["os-panel-sub"])
            .build(),
    );
    g_launch.append(
        &gtk::Label::builder()
            .label(omen_types::GAME_RUN_LAUNCH_OPTION)
            .css_classes(["os-mon-kv-val", "monospace"])
            .selectable(true)
            .build(),
    );
    section.append(&g_launch);
    let g_status = gtk::Label::builder()
        .label("")
        .css_classes(["os-mon-kv-val"])
        .halign(gtk::Align::Start)
        .wrap(true)
        .max_width_chars(80)
        .xalign(0.0)
        .build();
    section.append(&g_status);

    // ── Dual Force (step 5) ──────────────────────────────────────────────
    section.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    let d_head = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .build();
    let d_title = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .hexpand(true)
        .build();
    d_title.append(
        &gtk::Label::builder()
            .label(i18n::t("net_dual_title"))
            .css_classes(["os-mon-key"])
            .halign(gtk::Align::Start)
            .build(),
    );
    d_title.append(
        &gtk::Label::builder()
            .label(i18n::t("net_dual_desc"))
            .css_classes(["os-panel-sub"])
            .halign(gtk::Align::Start)
            .wrap(true)
            .max_width_chars(80)
            .xalign(0.0)
            .build(),
    );
    d_head.append(&d_title);
    let d_switch = gtk::Switch::builder().valign(gtk::Align::Center).build();
    d_head.append(&d_switch);
    section.append(&d_head);
    let d_status = gtk::Label::builder()
        .label("")
        .css_classes(["os-mon-kv-val"])
        .halign(gtk::Align::Start)
        .wrap(true)
        .max_width_chars(80)
        .xalign(0.0)
        .build();
    section.append(&d_status);

    // Ignore switch notifications caused by loading the current state.
    let loading = std::rc::Rc::new(std::cell::Cell::new(true));

    let show = {
        let (switch, down, up, status, loading, g_switch, g_status) = (
            switch.clone(),
            down.clone(),
            up.clone(),
            status.clone(),
            loading.clone(),
            g_switch.clone(),
            g_status.clone(),
        );
        let (d_switch, d_status) = (d_switch.clone(), d_status.clone());
        move |res: Result<omen_types::ShapingStatus, String>| {
            loading.set(true);
            match res {
                Ok(st) => {
                    switch.set_active(st.enabled);
                    down.set_value(st.download_mbit as f64);
                    up.set_value(st.upload_mbit as f64);
                    status.set_label(&status_text(&st));
                    g_switch.set_active(st.game_priority);
                    g_status.set_label(&game_status_text(&st));
                    d_switch.set_active(st.dual_force);
                    d_status.set_label(&dual_status_text(&st));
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
    {
        let loading = loading.clone();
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
    }
    {
        let (show, loading) = (show.clone(), loading.clone());
        d_switch.connect_active_notify(move |sw| {
            if loading.get() {
                return;
            }
            let en = sw.is_active();
            debug_log(&format!("dual force -> {}", en));
            let show = show.clone();
            glib::spawn_future_local(async move {
                show(on_runtime(crate::daemon_client::set_dual_force_async(en)).await);
            });
        });
    }
    {
        let show = show.clone();
        g_switch.connect_active_notify(move |sw| {
            if loading.get() {
                return;
            }
            let en = sw.is_active();
            debug_log(&format!("game priority -> {}", en));
            let show = show.clone();
            glib::spawn_future_local(async move {
                show(on_runtime(crate::daemon_client::set_game_priority_async(en)).await);
            });
        });
    }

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

fn game_status_text(st: &omen_types::ShapingStatus) -> String {
    if !st.game_priority {
        return i18n::t("net_lag_off").to_string();
    }
    if let Some(ref e) = st.game_error {
        return format!("{}: {}", i18n::t("net_lag_error"), e);
    }
    let mut s = i18n::t("net_game_running").replace("{n}", &st.games_running.to_string());
    if !st.enabled {
        s.push_str(" · ");
        s.push_str(i18n::t("net_game_needs_lag"));
    }
    s
}

fn dual_status_text(st: &omen_types::ShapingStatus) -> String {
    if !st.dual_force {
        return i18n::t("net_lag_off").to_string();
    }
    if let Some(ref e) = st.dual_error {
        return format!("{}: {}", i18n::t("net_lag_error"), e);
    }
    match (st.dual_wired.as_deref(), st.dual_wireless.as_deref()) {
        (Some(w), Some(wl)) if st.dual_active => i18n::t("net_dual_active")
            .replace("{wired}", w)
            .replace("{wifi}", wl),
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
