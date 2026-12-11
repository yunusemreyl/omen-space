use crate::i18n;
use adw::prelude::*;
use gtk::prelude::*;
use libadwaita as adw;
use std::cell::RefCell;
use std::rc::Rc;

/* ─────────────────────────────────────────────────────────────
undervolt.rs — Intel 13th Gen Undervolt & Power Limits
───────────────────────────────────────────────────────────── */

fn is_cpu_locked(cpu: &str) -> bool {
    let name_part = cpu.split('·').next().unwrap_or(cpu).to_uppercase();
    if name_part.contains("AMD") {
        return false;
    } // AMD handled by ryzenadj in daemon
    if !name_part.contains("INTEL") {
        return false;
    }

    // Check for 12, 13, 14th gen
    if name_part.contains("-12")
        || name_part.contains("-13")
        || name_part.contains("-14")
        || name_part.contains(" 12")
        || name_part.contains(" 13")
        || name_part.contains(" 14")
    {
        if name_part.contains("HK") || name_part.contains("HX") {
            return false;
        }
        if name_part.contains("H") || name_part.contains("P") || name_part.contains("U") {
            return true;
        }
    }
    // Check for Core Ultra
    name_part.contains("ULTRA")
}

fn format_power_sub(key: &'static str, min_w: f64, max_w: f64, observed_w: Option<f64>) -> String {
    let base = i18n::t(key)
        .replace("{min}", &(min_w.round() as i32).to_string())
        .replace("{max}", &(max_w.round() as i32).to_string());
    match observed_w {
        Some(obs) => {
            let obs_txt =
                i18n::t("pl_observed_suffix").replace("{}", &(obs.round() as i32).to_string());
            format!("{} ({})", base, obs_txt)
        }
        None => base,
    }
}

fn format_core_offset_label(val: i32, is_amd: bool) -> String {
    if is_amd {
        if val > 0 {
            format!("+{} CO", val)
        } else {
            format!("{} CO", val)
        }
    } else {
        format!("{} mV", val)
    }
}

fn save_battery_settings(enabled: bool, stop: f64, start: f64, off_hold: bool) {
    if let Ok(home) = std::env::var("HOME") {
        let dir = format!("{}/.config/omenspace", home);
        let _ = std::fs::create_dir_all(&dir);
        let path = format!("{}/settings.json", dir);
        let mut json = serde_json::json!({});
        if let Ok(js) = std::fs::read_to_string(&path) {
            if let Ok(j) = serde_json::from_str::<serde_json::Value>(&js) {
                json = j;
            }
        }
        json["battery_care"] = serde_json::json!(enabled);
        json["battery_stop"] = serde_json::json!(stop);
        json["battery_start"] = serde_json::json!(start);
        json["battery_off_hold"] = serde_json::json!(off_hold);
        let _ = std::fs::write(
            path,
            serde_json::to_string_pretty(&json).unwrap_or_default(),
        );
    }
}

pub fn build_page() -> gtk::Box {
    let mut init_battery_care = false;
    let mut init_battery_stop = 80.0_f64;
    let mut init_battery_start = 75.0_f64;
    let mut init_battery_off_hold = true;

    if let Ok(home) = std::env::var("HOME") {
        let path = format!("{}/.config/omenspace/settings.json", home);
        if let Ok(json_str) = std::fs::read_to_string(&path) {
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(&json_str) {
                if let Some(bc) = json.get("battery_care").and_then(|v| v.as_bool()) {
                    init_battery_care = bc;
                }
                if let Some(bs) = json.get("battery_stop").and_then(|v| v.as_f64()) {
                    init_battery_stop = bs.clamp(50.0, 95.0);
                }
                if let Some(br) = json.get("battery_start").and_then(|v| v.as_f64()) {
                    init_battery_start = br.clamp(20.0, (init_battery_stop - 1.0).max(20.0));
                }
                if let Some(bh) = json.get("battery_off_hold").and_then(|v| v.as_bool()) {
                    init_battery_off_hold = bh;
                }
            }
        }
    }

    let specs = crate::daemon_client::get_hardware_specs_sync();

    let page = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(16)
        .build();

    // ── Header ───────────────────────────────────────────────
    let hdr = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .margin_bottom(4)
        .build();
    hdr.append(
        &gtk::Label::builder()
            .label(i18n::t("title_undervolt"))
            .css_classes(["page-title"])
            .halign(gtk::Align::Start)
            .build(),
    );
    hdr.append(
        &gtk::Label::builder()
            .label(i18n::t("uv_desc"))
            .css_classes(["os-section-desc"])
            .halign(gtk::Align::Start)
            .build(),
    );
    page.append(&hdr);

    // ── Battery Charge Limiter (Top) ─────────────────────────
    let bat_status_badge = gtk::Label::builder()
        .label(if init_battery_care {
            i18n::t("battery_limit_status_limiting")
        } else {
            i18n::t("battery_limit_status_off")
        })
        .css_classes([if init_battery_care {
            "badge-ok"
        } else {
            "badge-neutral"
        }])
        .valign(gtk::Align::Center)
        .build();

    let bat_group = adw::PreferencesGroup::builder()
        .title(i18n::t("battery_limit_group"))
        .header_suffix(&bat_status_badge)
        .build();

    let bat_sub = if !specs.battery_spec.is_empty() {
        format!("{} ({})", i18n::t("battery_care_sub"), specs.battery_spec)
    } else {
        i18n::t("battery_care_sub").to_string()
    };
    let battery_row = adw::SwitchRow::builder()
        .title(i18n::t("battery_care"))
        .subtitle(&bat_sub)
        .build();
    battery_row.set_active(init_battery_care);
    bat_group.add(&battery_row);

    let stop_row = adw::ActionRow::builder()
        .title(i18n::t("battery_limit_stop"))
        .subtitle(i18n::t("battery_limit_stop_sub"))
        .build();
    let stop_spin = gtk::SpinButton::with_range(50.0, 95.0, 5.0);
    stop_spin.set_value(init_battery_stop);
    stop_spin.set_valign(gtk::Align::Center);
    stop_row.add_suffix(&stop_spin);
    stop_row.set_sensitive(init_battery_care);
    bat_group.add(&stop_row);

    let start_row = adw::ActionRow::builder()
        .title(i18n::t("battery_limit_start"))
        .subtitle(i18n::t("battery_limit_start_sub"))
        .build();
    let init_max_start = (init_battery_stop - 1.0).max(20.0);
    let start_spin = gtk::SpinButton::with_range(20.0, init_max_start, 5.0);
    start_spin.set_value(init_battery_start.clamp(20.0, init_max_start));
    start_spin.set_valign(gtk::Align::Center);
    start_row.add_suffix(&start_spin);
    start_row.set_sensitive(init_battery_care);
    bat_group.add(&start_row);

    let off_hold_row = adw::SwitchRow::builder()
        .title(i18n::t("battery_limit_off_hold"))
        .subtitle(i18n::t("battery_limit_off_hold_sub"))
        .build();
    off_hold_row.set_active(init_battery_off_hold);
    off_hold_row.set_sensitive(init_battery_care);
    bat_group.add(&off_hold_row);
    // Tracked from daemon GetBatteryLimitState so UI updates never re-enable unsupported rows.
    let bat_supported = Rc::new(std::cell::Cell::new(true));
    let native_only = Rc::new(std::cell::Cell::new(false));
    let off_hold_supported = Rc::new(std::cell::Cell::new(true));

    let bypass_row = adw::SwitchRow::builder()
        .title(i18n::t("battery_limit_bypass"))
        .subtitle(i18n::t("battery_limit_bypass_sub"))
        .build();
    bypass_row.set_active(false);
    bypass_row.set_sensitive(init_battery_care);
    bat_group.add(&bypass_row);

    page.append(&bat_group);

    let syncing_battery = Rc::new(std::cell::Cell::new(false));
    let bat_debounce_timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));

    let update_bat_ui = {
        let stop_r = stop_row.clone();
        let start_r = start_row.clone();
        let hold_r = off_hold_row.clone();
        let sup_flag = bat_supported.clone();
        let native_flag = native_only.clone();
        let hold_ok = off_hold_supported.clone();
        let byp_r = bypass_row.clone();
        let badge = bat_status_badge.clone();
        let bat_sw = battery_row.clone();
        Rc::new(move || {
            let supported = sup_flag.get();
            let active = supported && bat_sw.is_active();
            let byp = byp_r.is_active();
            bat_sw.set_sensitive(supported);
            stop_r.set_sensitive(active);
            start_r.set_sensitive(active && !native_flag.get());
            hold_r.set_sensitive(active && !native_flag.get() && hold_ok.get());
            byp_r.set_sensitive(active);
            if !supported {
                badge.set_label(i18n::t("battery_limit_status_unsupported"));
                badge.set_css_classes(&["badge-warn"]);
            } else if !active {
                badge.set_label(i18n::t("battery_limit_status_off"));
                badge.set_css_classes(&["badge-neutral"]);
            } else if byp {
                badge.set_label(i18n::t("battery_limit_status_bypassed"));
                badge.set_css_classes(&["badge-accent"]);
            } else {
                badge.set_label(i18n::t("battery_limit_status_limiting"));
                badge.set_css_classes(&["badge-ok"]);
            }
        })
    };

    let apply_bat_state = {
        let guard = syncing_battery.clone();
        let bat_sw = battery_row.clone();
        let stop_sp = stop_spin.clone();
        let start_sp = start_spin.clone();
        let hold_sw = off_hold_row.clone();
        let byp_sw = bypass_row.clone();
        let stop_r = stop_row.clone();
        let start_r = start_row.clone();
        let hold_r = off_hold_row.clone();
        let sup_flag = bat_supported.clone();
        let native_flag = native_only.clone();
        let hold_ok = off_hold_supported.clone();
        let byp_r = bypass_row.clone();
        let badge = bat_status_badge.clone();
        Rc::new(move |val: &serde_json::Value| {
            let supported = val
                .get("supported")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let enabled = val
                .get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let stop = val
                .get("stop")
                .and_then(|v| v.as_f64())
                .unwrap_or(80.0)
                .clamp(50.0, 95.0);
            let max_start = (stop - 1.0).max(20.0);
            let start = val
                .get("start")
                .and_then(|v| v.as_f64())
                .unwrap_or(75.0)
                .clamp(20.0, max_start);
            let off_hold = val
                .get("off_hold")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let bypass = val.get("bypass").and_then(|v| v.as_bool()).unwrap_or(false);
            let off_hold_sup = val
                .get("off_hold_supported")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let lim_state = val
                .get("limiter_state")
                .and_then(|v| v.as_str())
                .unwrap_or("off");
            let backend = val
                .get("backend")
                .and_then(|v| v.as_str())
                .unwrap_or("none");

            guard.set(true);
            bat_sw.set_active(enabled);
            stop_sp.set_value(stop);
            start_sp.set_range(20.0, max_start);
            start_sp.set_value(start);
            hold_sw.set_active(off_hold);
            byp_sw.set_active(bypass);
            guard.set(false);

            save_battery_settings(enabled, stop, start, off_hold);

            let is_native = backend == "native_threshold";
            sup_flag.set(supported);
            native_flag.set(is_native);
            hold_ok.set(off_hold_sup);

            bat_sw.set_sensitive(supported);
            stop_r.set_sensitive(supported && enabled);
            start_r.set_sensitive(supported && enabled && !is_native);
            if !off_hold_sup {
                hold_r.set_subtitle(i18n::t("battery_limit_off_hold_unsupported"));
            }
            hold_r.set_sensitive(supported && enabled && !is_native && off_hold_sup);
            byp_r.set_sensitive(supported && enabled);

            if !supported {
                badge.set_label(i18n::t("battery_limit_status_unsupported"));
                badge.set_css_classes(&["badge-warn"]);
            } else if !enabled {
                badge.set_label(i18n::t("battery_limit_status_off"));
                badge.set_css_classes(&["badge-neutral"]);
            } else if bypass {
                badge.set_label(i18n::t("battery_limit_status_bypassed"));
                badge.set_css_classes(&["badge-accent"]);
            } else if lim_state == "charging" {
                badge.set_label(i18n::t("battery_limit_status_charging"));
                badge.set_css_classes(&["badge-accent"]);
            } else {
                badge.set_label(i18n::t("battery_limit_status_limiting"));
                badge.set_css_classes(&["badge-ok"]);
            }
        })
    };

    let send_bat_cfg = {
        let bat_sw = battery_row.clone();
        let stop_sp = stop_spin.clone();
        let start_sp = start_spin.clone();
        let hold_sw = off_hold_row.clone();
        let ui = update_bat_ui.clone();
        let guard = syncing_battery.clone();
        let apply_state = apply_bat_state.clone();
        Rc::new(move || {
            if guard.get() {
                return;
            }
            let stop_v = (stop_sp.value().round() as u32).clamp(50, 95);
            let max_start = stop_v.saturating_sub(1).max(20);
            let start_v = (start_sp.value().round() as u32).clamp(20, max_start);
            guard.set(true);
            start_sp.set_range(20.0, max_start as f64);
            if start_sp.value().round() as u32 != start_v {
                start_sp.set_value(start_v as f64);
            }
            guard.set(false);
            let enabled = bat_sw.is_active();
            let off_hold = hold_sw.is_active();
            save_battery_settings(enabled, stop_v as f64, start_v as f64, off_hold);
            ui();
            let apply_after = apply_state.clone();
            glib::spawn_future_local(async move {
                if crate::daemon_client::set_battery_limit_config_async(
                    enabled, stop_v, start_v, off_hold,
                )
                .await
                .is_ok()
                {
                    if let Ok(state_json) =
                        crate::daemon_client::get_battery_limit_state_async().await
                    {
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&state_json) {
                            apply_after(&val);
                        }
                    }
                }
            });
        })
    };

    let schedule_bat_cfg = {
        let timer = bat_debounce_timer.clone();
        let send = send_bat_cfg.clone();
        Rc::new(move || {
            if let Some(id) = timer.borrow_mut().take() {
                id.remove();
            }
            let timer_done = timer.clone();
            let send_done = send.clone();
            let id =
                glib::timeout_add_local_once(std::time::Duration::from_millis(250), move || {
                    *timer_done.borrow_mut() = None;
                    send_done();
                });
            *timer.borrow_mut() = Some(id);
        })
    };

    {
        let f = send_bat_cfg.clone();
        let timer = bat_debounce_timer.clone();
        battery_row.connect_active_notify(move |_| {
            if let Some(id) = timer.borrow_mut().take() {
                id.remove();
            }
            f();
        });
    }
    {
        let sched = schedule_bat_cfg.clone();
        let guard = syncing_battery.clone();
        let start_sp = start_spin.clone();
        stop_spin.connect_value_changed(move |sp| {
            if guard.get() {
                return;
            }
            let stop_v = (sp.value().round() as u32).clamp(50, 95);
            let max_s = (stop_v.saturating_sub(1).max(20)) as f64;
            guard.set(true);
            start_sp.set_range(20.0, max_s);
            if start_sp.value() > max_s {
                start_sp.set_value(max_s);
            }
            guard.set(false);
            sched();
        });
    }
    {
        let sched = schedule_bat_cfg.clone();
        let guard = syncing_battery.clone();
        let stop_sp = stop_spin.clone();
        start_spin.connect_value_changed(move |sp| {
            if guard.get() {
                return;
            }
            let max_s = ((stop_sp.value().round() as u32).clamp(50, 95))
                .saturating_sub(1)
                .max(20) as f64;
            if sp.value() > max_s {
                guard.set(true);
                sp.set_value(max_s);
                guard.set(false);
            }
            sched();
        });
    }
    {
        let f = send_bat_cfg.clone();
        let timer = bat_debounce_timer.clone();
        off_hold_row.connect_active_notify(move |_| {
            if let Some(id) = timer.borrow_mut().take() {
                id.remove();
            }
            f();
        });
    }
    {
        let guard = syncing_battery.clone();
        let ui = update_bat_ui.clone();
        let apply_after = apply_bat_state.clone();
        bypass_row.connect_active_notify(move |r| {
            if guard.get() {
                return;
            }
            ui();
            let active = r.is_active();
            let apply_done = apply_after.clone();
            glib::spawn_future_local(async move {
                if crate::daemon_client::set_battery_bypass_async(active)
                    .await
                    .is_ok()
                {
                    if let Ok(state_json) =
                        crate::daemon_client::get_battery_limit_state_async().await
                    {
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&state_json) {
                            apply_done(&val);
                        }
                    }
                }
            });
        });
    }
    {
        let apply_init = apply_bat_state.clone();
        glib::spawn_future_local(async move {
            if let Ok(state_json) = crate::daemon_client::get_battery_limit_state_async().await {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&state_json) {
                    apply_init(&val);
                }
            }
        });

        let weak_group = bat_group.downgrade();
        let timer_ref = bat_debounce_timer.clone();
        let apply_poll = apply_bat_state.clone();
        glib::timeout_add_local(std::time::Duration::from_secs(10), move || {
            if weak_group.upgrade().is_none() {
                return glib::ControlFlow::Break;
            }
            if timer_ref.borrow().is_some() {
                return glib::ControlFlow::Continue;
            }
            let apply_done = apply_poll.clone();
            let timer_inner = timer_ref.clone();
            glib::spawn_future_local(async move {
                if let Ok(state_json) = crate::daemon_client::get_battery_limit_state_async().await
                {
                    if timer_inner.borrow().is_none() {
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&state_json) {
                            apply_done(&val);
                        }
                    }
                }
            });
            glib::ControlFlow::Continue
        });
    }

    // ── Protection / Warning Banner ───────────────────────────
    let warn_card = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .css_classes(["os-card"])
        .build();

    let warn_icon = gtk::Image::builder()
        .icon_name("dialog-warning-symbolic")
        .pixel_size(24)
        .valign(gtk::Align::Center)
        .build();
    warn_card.append(&warn_icon);

    let warn_text_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .hexpand(true)
        .build();
    let warn_title = gtk::Label::builder()
        .label(i18n::t("uv_lock_title"))
        .css_classes(["chip-title"])
        .halign(gtk::Align::Start)
        .build();
    warn_text_box.append(&warn_title);

    let warn_desc = gtk::Label::builder()
        .label(i18n::t("uv_lock_desc"))
        .css_classes(["os-section-desc"])
        .halign(gtk::Align::Start)
        .wrap(true)
        .build();
    warn_text_box.append(&warn_desc);

    warn_card.append(&warn_text_box);

    let status_badge = gtk::Label::builder()
        .label(i18n::t("msr_protected"))
        .css_classes(["badge-warn"])
        .valign(gtk::Align::Center)
        .build();
    warn_card.append(&status_badge);

    page.append(&warn_card);

    // ── Voltage Offsets Section ───────────────────────────────
    let volt_group = adw::PreferencesGroup::builder()
        .title(i18n::t("voltage_offsets_group"))
        .description(i18n::t("voltage_offsets_desc"))
        .build();

    // 1. Core Voltage Offset — initialize then load from daemon
    let core_val = Rc::new(RefCell::new(0i32));
    let is_amd_state = Rc::new(std::cell::Cell::new(false));
    let core_row = adw::ActionRow::builder()
        .title(i18n::t("core_offset_title"))
        .subtitle(i18n::t("core_offset_sub"))
        .build();
    let core_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, -150.0, 0.0, 5.0);
    core_scale.set_value(0.0);
    core_scale.set_hexpand(true);
    core_scale.set_size_request(200, -1);
    core_scale.set_valign(gtk::Align::Center);
    let core_lbl = gtk::Label::builder()
        .label("0 mV")
        .css_classes(["os-monitor-val-sm"])
        .valign(gtk::Align::Center)
        .margin_start(8)
        .build();
    let core_lbl_clone = core_lbl.clone();
    let core_val_clone = core_val.clone();
    let is_amd_for_core = is_amd_state.clone();
    core_scale.connect_value_changed(move |s| {
        let val = s.value().round() as i32;
        *core_val_clone.borrow_mut() = val;
        core_lbl_clone.set_label(&format_core_offset_label(val, is_amd_for_core.get()));
    });
    core_row.add_suffix(&core_scale);
    core_row.add_suffix(&core_lbl);
    volt_group.add(&core_row);

    // 2. CPU Cache (Ring) Offset
    let cache_row = adw::ActionRow::builder()
        .title(i18n::t("cache_offset_title"))
        .subtitle(i18n::t("cache_offset_sub"))
        .build();
    let cache_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, -150.0, 0.0, 5.0);
    cache_scale.set_value(0.0);
    cache_scale.set_hexpand(true);
    cache_scale.set_size_request(200, -1);
    cache_scale.set_valign(gtk::Align::Center);
    let cache_lbl = gtk::Label::builder()
        .label("0 mV")
        .css_classes(["os-monitor-val-sm"])
        .valign(gtk::Align::Center)
        .margin_start(8)
        .build();
    let cache_lbl_clone = cache_lbl.clone();
    cache_scale.connect_value_changed(move |s| {
        let val = s.value().round() as i32;
        cache_lbl_clone.set_label(&format!("{} mV", val));
    });
    cache_row.add_suffix(&cache_scale);
    cache_row.add_suffix(&cache_lbl);
    volt_group.add(&cache_row);

    page.append(&volt_group);

    // ── Power Limits (PL1 / PL2 / Tau / TCC) ───────────────────
    let pwr_group = adw::PreferencesGroup::builder()
        .title(i18n::t("power_limits_title"))
        .description(i18n::t("power_limits_desc"))
        .build();

    let syncing_pl = Rc::new(std::cell::Cell::new(false));

    // PL1 (Sürekli Güç Limiti)
    let pl1_row = adw::ActionRow::builder()
        .title(i18n::t("pl1_label"))
        .subtitle(format_power_sub("pl1_sub", 15.0, 95.0, None))
        .build();
    let pl1_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 15.0, 95.0, 1.0);
    pl1_scale.set_value(45.0);
    pl1_scale.set_hexpand(true);
    pl1_scale.set_size_request(200, -1);
    pl1_scale.set_valign(gtk::Align::Center);
    let pl1_lbl = gtk::Label::builder()
        .label("45 W")
        .css_classes(["os-monitor-val-sm"])
        .valign(gtk::Align::Center)
        .margin_start(8)
        .build();
    pl1_row.add_suffix(&pl1_scale);
    pl1_row.add_suffix(&pl1_lbl);
    pwr_group.add(&pl1_row);

    // PL2 (Kısa Süreli Turbo Güç Limiti)
    let pl2_row = adw::ActionRow::builder()
        .title(i18n::t("pl2_label"))
        .subtitle(format_power_sub("pl2_sub", 25.0, 130.0, None))
        .build();
    let pl2_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 25.0, 130.0, 1.0);
    pl2_scale.set_value(95.0);
    pl2_scale.set_hexpand(true);
    pl2_scale.set_size_request(200, -1);
    pl2_scale.set_valign(gtk::Align::Center);
    let pl2_lbl = gtk::Label::builder()
        .label("95 W")
        .css_classes(["os-monitor-val-sm"])
        .valign(gtk::Align::Center)
        .margin_start(8)
        .build();
    pl2_row.add_suffix(&pl2_scale);
    pl2_row.add_suffix(&pl2_lbl);
    pwr_group.add(&pl2_row);

    {
        let pl1_lbl_clone = pl1_lbl.clone();
        let pl2_s_for_pl1 = pl2_scale.clone();
        let syncing_pl_1 = syncing_pl.clone();
        pl1_scale.connect_value_changed(move |s| {
            let val = s.value().round() as i32;
            pl1_lbl_clone.set_label(&format!("{} W", val));
            if syncing_pl_1.get() {
                return;
            }
            if pl2_s_for_pl1.value() < val as f64 {
                syncing_pl_1.set(true);
                pl2_s_for_pl1.set_value(val as f64);
                syncing_pl_1.set(false);
            }
        });
    }
    {
        let pl2_lbl_clone = pl2_lbl.clone();
        let pl1_s_for_pl2 = pl1_scale.clone();
        let syncing_pl_2 = syncing_pl.clone();
        pl2_scale.connect_value_changed(move |s| {
            let val = s.value().round() as i32;
            pl2_lbl_clone.set_label(&format!("{} W", val));
            if syncing_pl_2.get() {
                return;
            }
            if pl1_s_for_pl2.value() > val as f64 {
                syncing_pl_2.set(true);
                pl1_s_for_pl2.set_value(val as f64);
                syncing_pl_2.set(false);
            }
        });
    }

    // TCC Offset (Termal Tetikleme Sıcaklığı)
    let tj_max_state = Rc::new(RefCell::new(100i32));
    let is_voltage_locked = Rc::new(RefCell::new(false));
    let is_tcc_locked = Rc::new(RefCell::new(false));
    let loaded_core_mv = Rc::new(RefCell::new(0i32));
    let loaded_cache_mv = Rc::new(RefCell::new(0i32));
    let loaded_tcc = Rc::new(RefCell::new(0i32));

    let tcc_row = adw::ActionRow::builder()
        .title(i18n::t("tcc_label"))
        .subtitle(i18n::t("tcc_sub"))
        .build();
    let tcc_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 15.0, 1.0);
    tcc_scale.set_value(0.0);
    tcc_scale.set_hexpand(true);
    tcc_scale.set_size_request(200, -1);
    tcc_scale.set_valign(gtk::Align::Center);
    let tcc_lbl = gtk::Label::builder()
        .label(format!("100°C ({}: 0°C)", i18n::t("tcc_offset_str")))
        .css_classes(["os-monitor-val-sm"])
        .valign(gtk::Align::Center)
        .margin_start(8)
        .build();
    let tcc_lbl_clone = tcc_lbl.clone();
    let tj_max_for_scale = tj_max_state.clone();
    let tcc_locked_for_scale = is_tcc_locked.clone();
    tcc_scale.connect_value_changed(move |s| {
        let val = s.value().round() as i32;
        let max_temp = *tj_max_for_scale.borrow() - val;
        if *tcc_locked_for_scale.borrow() {
            tcc_lbl_clone.set_label(&format!(
                "{}°C ({}: {}°C · Locked)",
                max_temp,
                i18n::t("tcc_offset_str"),
                val
            ));
        } else {
            tcc_lbl_clone.set_label(&format!(
                "{}°C ({}: {}°C)",
                max_temp,
                i18n::t("tcc_offset_str"),
                val
            ));
        }
    });
    tcc_row.add_suffix(&tcc_scale);
    tcc_row.add_suffix(&tcc_lbl);
    pwr_group.add(&tcc_row);

    page.append(&pwr_group);

    // ── Action Buttons Row ────────────────────────────────────
    let actions_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .halign(gtk::Align::End)
        .margin_top(4)
        .margin_bottom(12)
        .build();

    let default_pl1 = Rc::new(RefCell::new(45.0_f64));
    let default_pl2 = Rc::new(RefCell::new(95.0_f64));

    let reset_btn = gtk::Button::builder()
        .label("Restore initial power limits")
        .sensitive(false)
        .tooltip_text("Restore the first observed limits, which may include earlier tuning; these are not verified firmware defaults.")
        .css_classes(["ec-btn"])
        .build();
    let pl1_s_c = pl1_scale.clone();
    let pl2_s_c = pl2_scale.clone();
    let pl1_l_c = pl1_lbl.clone();
    let pl2_l_c = pl2_lbl.clone();
    let syncing_pl_reset = syncing_pl.clone();
    let def_pl1_reset = default_pl1.clone();
    let def_pl2_reset = default_pl2.clone();
    reset_btn.connect_clicked(move |_| {
        let def1_i = def_pl1_reset.borrow().round() as i32;
        let def2_i = (def_pl2_reset.borrow().round() as i32).max(def1_i);
        syncing_pl_reset.set(true);
        pl1_s_c.set_value(f64::from(def1_i));
        pl2_s_c.set_value(f64::from(def2_i));
        pl1_l_c.set_label(&format!("{} W", def1_i));
        pl2_l_c.set_label(&format!("{} W", def2_i));
        syncing_pl_reset.set(false);
        crate::daemon_client::reset_power_limits_sync(def1_i, def2_i);
    });

    let apply_btn = gtk::Button::builder()
        .label(i18n::t("apply_save"))
        .css_classes(["suggested-action"])
        .build();

    let core_val_c = core_val.clone();
    let pl1_s_apply = pl1_scale.clone();
    let pl2_s_apply = pl2_scale.clone();
    let cache_s_apply = cache_scale.clone();
    let tcc_s_apply = tcc_scale.clone();
    let v_locked_apply = is_voltage_locked.clone();
    let tcc_locked_apply = is_tcc_locked.clone();
    let loaded_core_apply = loaded_core_mv.clone();
    let loaded_cache_apply = loaded_cache_mv.clone();
    let loaded_tcc_apply = loaded_tcc.clone();
    let warn_title_apply = warn_title.clone();
    let warn_desc_apply = warn_desc.clone();
    let badge_apply = status_badge.clone();
    apply_btn.connect_clicked(move |btn| {
        let core_mv = *core_val_c.borrow();
        let cache_mv = cache_s_apply.value().round() as i32;
        let pl1 = pl1_s_apply.value().round() as i32;
        let pl2 = pl2_s_apply.value().round() as i32;
        let tcc = tcc_s_apply.value().round() as i32;

        // Only call SetOffset when voltage controls are supported and changed (#313)
        if !*v_locked_apply.borrow()
            && (core_mv != *loaded_core_apply.borrow() || cache_mv != *loaded_cache_apply.borrow())
        {
            let loaded_c = loaded_core_apply.clone();
            let loaded_ca = loaded_cache_apply.clone();
            let wt = warn_title_apply.clone();
            let wd = warn_desc_apply.clone();
            let bd = badge_apply.clone();
            let root = btn.root();
            let (prev_core, prev_cache) = (*loaded_c.borrow(), *loaded_ca.borrow());
            glib::spawn_future_local(async move {
                let r1 = crate::daemon_client::set_offset_async("core".to_string(), core_mv).await;
                let r2 =
                    crate::daemon_client::set_offset_async("cache".to_string(), cache_mv).await;
                let ok1 = r1.as_deref().is_ok_and(|s| s == "OK");
                let ok2 = r2.as_deref().is_ok_and(|s| s == "OK");
                // A refused password prompt is not a hardware lock (Security step 2).
                let denied = [&r1, &r2].iter().any(|r| {
                    r.as_ref()
                        .is_err_and(|e| crate::undervolt_trial::is_auth_error(&e.to_string()))
                });
                if ok1 && ok2 {
                    *loaded_c.borrow_mut() = core_mv;
                    *loaded_ca.borrow_mut() = cache_mv;
                    // Large offsets are on trial: ask whether to keep them.
                    crate::undervolt_trial::offer_keep(
                        root, prev_core, prev_cache, loaded_c, loaded_ca,
                    )
                    .await;
                } else if denied {
                    crate::undervolt_trial::toast(root.as_ref(), i18n::t("uv_not_authorized"));
                } else {
                    wt.set_label(i18n::t("uv_lock_title"));
                    wd.set_label(i18n::t("uv_lock_desc"));
                    bd.set_label(i18n::t("msr_protected"));
                    bd.set_css_classes(&["badge-warn"]);
                }
            });
        }

        crate::daemon_client::set_power_limits_sync(pl1, pl2);

        // Only call SetTccOffset when TCC is unlocked and changed (#313)
        if !*tcc_locked_apply.borrow() && tcc != *loaded_tcc_apply.borrow() {
            crate::daemon_client::set_tcc_offset_sync(tcc);
            *loaded_tcc_apply.borrow_mut() = tcc;
        }
    });

    actions_box.append(&reset_btn);
    actions_box.append(&apply_btn);

    page.append(&actions_box);

    // ── Load current state from daemon (async) ────────────────
    let core_s_load = core_scale.clone();
    let core_lbl_load = core_lbl.clone();
    let core_val_load = core_val.clone();
    let is_amd_load = is_amd_state.clone();
    let cache_s_load = cache_scale.clone();
    let pl1_s_load = pl1_scale.clone();
    let pl2_s_load = pl2_scale.clone();
    let pl1_lbl_load = pl1_lbl.clone();
    let pl2_lbl_load = pl2_lbl.clone();
    let syncing_pl_load = syncing_pl.clone();
    let tcc_s_load = tcc_scale.clone();
    let tcc_lbl_load = tcc_lbl.clone();
    let tcc_row_load = tcc_row.clone();
    let pl1_row_load = pl1_row.clone();
    let pl2_row_load = pl2_row.clone();
    let badge_load = status_badge.clone();
    let reset_btn_load = reset_btn.clone();
    let def_pl1_load = default_pl1.clone();
    let def_pl2_load = default_pl2.clone();

    let cache_row_clone = cache_row.clone();
    let core_row_clone = core_row.clone();

    let warn_title_clone = warn_title.clone();
    let warn_desc_clone = warn_desc.clone();
    let volt_group_clone = volt_group.clone();

    let tj_max_load = tj_max_state.clone();
    let v_locked_load = is_voltage_locked.clone();
    let tcc_locked_load = is_tcc_locked.clone();
    let loaded_core_load = loaded_core_mv.clone();
    let loaded_cache_load = loaded_cache_mv.clone();
    let loaded_tcc_load = loaded_tcc.clone();

    glib::spawn_future_local(async move {
        // First check CPU lock
        let mut locked = false;
        let mut is_amd = false;
        let mut cpu_spec_str = String::new();
        if let Ok(hw_json) = crate::daemon_client::get_hardware_specs_async().await {
            if let Ok(hw) = serde_json::from_str::<crate::daemon_client::HardwareSpecs>(&hw_json) {
                cpu_spec_str = hw.cpu_spec.clone();
                is_amd = hw.cpu_spec.to_uppercase().contains("AMD");
                if is_cpu_locked(&hw.cpu_spec) {
                    locked = true;
                }
            }
        }

        if let Ok(json) = crate::daemon_client::get_undervolt_state_async().await {
            if let Ok(state) = serde_json::from_str::<serde_json::Value>(&json) {
                if let Some(amd_flag) = state.get("is_amd").and_then(|v| v.as_bool()) {
                    is_amd = amd_flag;
                }
                is_amd_load.set(is_amd);
                if let Some(v_locked) = state.get("voltage_locked").and_then(|v| v.as_bool()) {
                    locked = locked || v_locked;
                }
                *v_locked_load.borrow_mut() = locked;

                if let Some(tj) = state.get("tj_max").and_then(|v| v.as_i64()) {
                    *tj_max_load.borrow_mut() = tj as i32;
                }
                let tj = *tj_max_load.borrow();

                let co_supported = state
                    .get("co_supported")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let core_min = state
                    .get("core_min")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(if is_amd { -30.0 } else { -150.0 });
                let core_max = state
                    .get("core_max")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(if is_amd { 30.0 } else { 0.0 });
                let core_step = state
                    .get("core_step")
                    .and_then(|v| v.as_f64())
                    .filter(|&s| s >= 1.0)
                    .unwrap_or(if is_amd { 1.0 } else { 5.0 });
                let cache_min = state
                    .get("cache_min")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(-150.0);
                let cache_max = state
                    .get("cache_max")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0);
                let cache_step = state
                    .get("cache_step")
                    .and_then(|v| v.as_f64())
                    .filter(|&s| s >= 1.0)
                    .unwrap_or(5.0);
                let tcc_min = state.get("tcc_min").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let tcc_max = state
                    .get("tcc_max")
                    .and_then(|v| v.as_f64())
                    .filter(|&m| m >= tcc_min)
                    .unwrap_or(15.0);

                if core_max > core_min {
                    core_s_load.set_range(core_min, core_max);
                    core_s_load.set_increments(core_step, core_step * 5.0);
                } else {
                    core_s_load.set_sensitive(false);
                }
                if cache_max > cache_min {
                    cache_s_load.set_range(cache_min, cache_max);
                    cache_s_load.set_increments(cache_step, cache_step * 5.0);
                }
                if tcc_max > tcc_min {
                    tcc_s_load.set_range(tcc_min, tcc_max);
                }

                if locked && !is_amd {
                    warn_title_clone.set_label(i18n::t("uv_unsupported_title"));
                    warn_desc_clone
                        .set_label(&i18n::t("uv_unsupported_desc").replace("{}", &cpu_spec_str));
                    badge_load.set_label("Locked");
                    badge_load.set_css_classes(&["badge-err"]);
                    volt_group_clone.set_sensitive(false);
                } else if is_amd {
                    warn_title_clone.set_label("AMD Curve Optimizer & PBO");
                    if let Some(w) = state.get("warning").and_then(|v| v.as_str()) {
                        warn_desc_clone.set_label(w);
                        badge_load.set_label("RyzenAdj Missing");
                        badge_load.set_css_classes(&["badge-err"]);
                    } else {
                        warn_desc_clone
                            .set_label("RyzenAdj is managing Curve Optimizer and Power Limits.");
                        badge_load.set_label("RyzenAdj OK");
                        badge_load.set_css_classes(&["badge-ok"]);
                    }
                    cache_row_clone.set_visible(false);
                    core_row_clone.set_title("Curve Optimizer (All Core)");
                    if co_supported {
                        core_row_clone.set_subtitle(&format!(
                            "Negative values = Undervolt. Range: {} to +{} CO.",
                            core_min as i32, core_max as i32
                        ));
                    } else {
                        core_s_load.set_sensitive(false);
                        core_row_clone.set_subtitle(
                            "Curve Optimizer is not supported on this AMD Ryzen generation.",
                        );
                    }
                } else if state.get("lock_reason").and_then(|v| v.as_str())
                    == Some("kernel_lockdown")
                {
                    // Kernel lockdown blocks MSR writes (Security step 4).
                    warn_title_clone.set_label(i18n::t("uv_lock_title"));
                    warn_desc_clone.set_label(i18n::t("uv_lock_kernel_desc"));
                    badge_load.set_label(i18n::t("msr_protected"));
                    badge_load.set_css_classes(&["badge-warn"]);
                    volt_group_clone.set_sensitive(false);
                } else {
                    badge_load.set_label("MSR OK");
                    badge_load.set_css_classes(&["badge-ok"]);
                    core_row_clone.set_subtitle(&format!(
                        "{} ({} mV – {} mV)",
                        i18n::t("core_offset_sub"),
                        core_min as i32,
                        core_max as i32
                    ));
                    cache_row_clone.set_subtitle(&format!(
                        "{} ({} mV – {} mV)",
                        i18n::t("cache_offset_sub"),
                        cache_min as i32,
                        cache_max as i32
                    ));
                }

                let tcc_locked = state
                    .get("tcc_locked")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                *tcc_locked_load.borrow_mut() = tcc_locked;

                let core = state
                    .get("offsets")
                    .and_then(|v| v.get("core"))
                    .and_then(|v| v.as_f64())
                    .or_else(|| state.get("core").and_then(|v| v.as_f64()))
                    .unwrap_or(0.0);
                let clamped_core = core.clamp(core_min, core_max);
                core_s_load.set_value(clamped_core);
                let core_i = clamped_core.round() as i32;
                *loaded_core_load.borrow_mut() = core_i;
                *core_val_load.borrow_mut() = core_i;
                core_lbl_load.set_label(&format_core_offset_label(core_i, is_amd));

                if let Some(cache) = state
                    .get("offsets")
                    .and_then(|v| v.get("cache"))
                    .and_then(|v| v.as_f64())
                    .or_else(|| state.get("cache").and_then(|v| v.as_f64()))
                {
                    let clamped_cache = cache.clamp(cache_min, cache_max);
                    cache_s_load.set_value(clamped_cache);
                    *loaded_cache_load.borrow_mut() = clamped_cache.round() as i32;
                }

                let effective_tcc = state
                    .get("hw_tcc_offset")
                    .and_then(|v| v.as_f64())
                    .or_else(|| state.get("tcc_offset").and_then(|v| v.as_f64()))
                    .unwrap_or(0.0)
                    .clamp(tcc_min, tcc_max);
                let saved_tcc = state.get("saved_tcc_offset").and_then(|v| v.as_i64());

                tcc_s_load.set_value(effective_tcc);
                *loaded_tcc_load.borrow_mut() = effective_tcc.round() as i32;

                let target_temp = tj - (effective_tcc.round() as i32);
                if tcc_locked {
                    tcc_s_load.set_sensitive(false);
                    tcc_lbl_load.set_label(&format!(
                        "{}°C ({}: {}°C · Locked)",
                        target_temp,
                        i18n::t("tcc_offset_str"),
                        effective_tcc.round() as i32
                    ));
                    let lock_note = if let Some(saved) = saved_tcc {
                        if saved != effective_tcc.round() as i64 {
                            format!(
                                "TjMax: {}°C · Hardware TCC offset is locked at {}°C by firmware (effective target: {}°C; saved config: {}°C).",
                                tj,
                                effective_tcc.round() as i32,
                                target_temp,
                                saved
                            )
                        } else {
                            format!(
                                "TjMax: {}°C · Hardware TCC offset is locked at {}°C by firmware (effective target: {}°C).",
                                tj,
                                effective_tcc.round() as i32,
                                target_temp
                            )
                        }
                    } else {
                        format!(
                            "TjMax: {}°C · Hardware TCC offset is locked at {}°C by firmware (effective target: {}°C).",
                            tj,
                            effective_tcc.round() as i32,
                            target_temp
                        )
                    };
                    tcc_row_load.set_subtitle(&lock_note);
                } else {
                    tcc_lbl_load.set_label(&format!(
                        "{}°C ({}: {}°C)",
                        target_temp,
                        i18n::t("tcc_offset_str"),
                        effective_tcc.round() as i32
                    ));
                    let min_target = tj - (tcc_max.round() as i32);
                    tcc_row_load.set_subtitle(&format!(
                        "{} (TjMax: {}°C · {}°C–{}°C)",
                        i18n::t("tcc_sub"),
                        tj,
                        min_target,
                        tj
                    ));
                }
            }
        }

        // Load Power Limits separately
        if let Ok(json) = crate::daemon_client::get_power_profile_raw_async().await {
            if let Ok(state) = serde_json::from_str::<serde_json::Value>(&json) {
                reset_btn_load.set_sensitive(
                    state
                        .get("baseline_available")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                );
                let pl1_min = state
                    .get("pl1_min_w")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(15.0);
                let pl1_max = state
                    .get("pl1_max_w")
                    .and_then(|v| v.as_f64())
                    .filter(|&m| m > pl1_min)
                    .unwrap_or(160.0);
                let pl2_min = state
                    .get("pl2_min_w")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(25.0);
                let pl2_max = state
                    .get("pl2_max_w")
                    .and_then(|v| v.as_f64())
                    .filter(|&m| m > pl2_min)
                    .unwrap_or(200.0);

                syncing_pl_load.set(true);
                if pl1_max > pl1_min {
                    pl1_s_load.set_range(pl1_min, pl1_max);
                }
                if pl2_max > pl2_min {
                    pl2_s_load.set_range(pl2_min, pl2_max);
                }

                let boot_pl1 = state.get("boot_pl1_w").and_then(|v| v.as_f64());
                if let Some(b1) = boot_pl1 {
                    *def_pl1_load.borrow_mut() = b1.clamp(pl1_min, pl1_max);
                }
                pl1_row_load.set_subtitle(&format_power_sub("pl1_sub", pl1_min, pl1_max, boot_pl1));

                let boot_pl2 = state.get("boot_pl2_w").and_then(|v| v.as_f64());
                if let Some(b2) = boot_pl2 {
                    *def_pl2_load.borrow_mut() = b2.clamp(pl2_min, pl2_max);
                }
                pl2_row_load.set_subtitle(&format_power_sub("pl2_sub", pl2_min, pl2_max, boot_pl2));

                if let Some(pl1) = state.get("pl1_w").and_then(|v| v.as_f64()) {
                    pl1_s_load.set_value(pl1.clamp(pl1_min, pl1_max));
                }
                if let Some(pl2) = state.get("pl2_w").and_then(|v| v.as_f64()) {
                    pl2_s_load.set_value(pl2.clamp(pl2_min, pl2_max));
                }
                pl1_lbl_load.set_label(&format!("{} W", pl1_s_load.value().round() as i32));
                pl2_lbl_load.set_label(&format!("{} W", pl2_s_load.value().round() as i32));
                syncing_pl_load.set(false);
            }
        }
    });

    page
}
