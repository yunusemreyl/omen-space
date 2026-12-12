mod charts;
mod drives_ui;
mod net_apps_ui;
mod net_chart;
mod net_shaping_ui;

use gtk::glib;
use gtk::prelude::*;
use libadwaita as adw;
use omen_types::{GpuSampleState, HardwareSpecs, SystemStats};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use crate::daemon_client;
use crate::i18n;
use charts::{
    attach_chart_draw_callback, build_metric_switcher, push_history_sample, ChartMetric,
    HistorySample,
};
use drives_ui::{build_storage_row, drive_blocks, update_drive_rows, DriveRowUI};

/* ─────────────────────────────────────────────────────────
monitoring/mod.rs
1. `build_telemetry_dock()` — Boxless pinned bottom live
   telemetry strip for the Performance landing page.
2. `build_monitor_page()`   — Full System Monitor console
   with unified CPU/GPU live 60s charts, Memory & Storage,
   Battery & Power Health, and Hardware metadata.
───────────────────────────────────────────────────────── */

// ── Shared helpers ──────────────────────────────────────────

fn estimate_max_watts(specs: &HardwareSpecs) -> (f64, f64) {
    let cpu_lower = specs.cpu_spec.to_lowercase();
    let cpu_max_watt = if cpu_lower.contains("i9") || cpu_lower.contains("hx") {
        157.0_f64
    } else if cpu_lower.contains("i7") {
        115.0_f64
    } else if cpu_lower.contains("ryzen 9") || cpu_lower.contains("ryzen 7") {
        85.0_f64
    } else {
        65.0_f64
    };

    let gpu_lower = specs.gpu_spec.to_lowercase();
    let gpu_max_watt = if gpu_lower.contains("4090") || gpu_lower.contains("4080") {
        175.0_f64
    } else if gpu_lower.contains("4070") {
        140.0_f64
    } else if gpu_lower.contains("4060") {
        120.0_f64
    } else if gpu_lower.contains("3080") || gpu_lower.contains("3070") {
        140.0_f64
    } else if gpu_lower.contains("3060") {
        115.0_f64
    } else if gpu_lower.contains("radeon") {
        120.0_f64
    } else {
        80.0_f64
    };

    (cpu_max_watt, gpu_max_watt)
}

/// True when the daemon is deliberately not sampling the dGPU (quiet window or
/// runtime suspend), including older daemons that only send negative `gpu_pwr`.
fn gpu_is_idle(stats: &SystemStats) -> bool {
    matches!(
        stats.gpu_sample_state,
        GpuSampleState::Deferred | GpuSampleState::Suspended
    ) || (stats.gpu_sample_state == GpuSampleState::Unknown && stats.gpu_pwr < 0.0)
}

/// Text for the GPU column's Freq stat: the graphics clock while the dGPU is
/// sampled, the shared idle text while the daemon deliberately leaves it
/// alone, and dashes when there is no clock reading.
fn format_gpu_freq(stats: &SystemStats) -> String {
    match stats.gpu_freq_mhz {
        Some(mhz) if mhz > 0.0 => format!("{:.0} MHz", mhz),
        _ if gpu_is_idle(stats) => i18n::t("mon_gpu_idle").to_string(),
        _ => "── MHz".to_string(),
    }
}

fn format_gpu_power(stats: &SystemStats) -> String {
    if stats.gpu_sample_state == GpuSampleState::Unavailable && stats.gpu_pwr < 0.0 {
        // Real sampling failure (e.g. NVML timeout), not an idle GPU.
        "──".to_string()
    } else if stats.gpu_sample_state == GpuSampleState::Deferred || stats.gpu_pwr <= -1.5 {
        i18n::t("mon_gpu_not_in_use").to_string()
    } else if stats.gpu_sample_state == GpuSampleState::Suspended || stats.gpu_pwr < 0.0 {
        i18n::t("mon_gpu_suspended").to_string()
    } else {
        format!("{:.1} W", stats.gpu_pwr)
    }
}

fn format_battery_status_short(status: omen_types::BatteryStatus) -> &'static str {
    match status {
        omen_types::BatteryStatus::Charging => i18n::t("bat_charging"),
        omen_types::BatteryStatus::Discharging => i18n::t("bat_discharging"),
        omen_types::BatteryStatus::NotCharging => i18n::t("bat_not_charging"),
        omen_types::BatteryStatus::Full => i18n::t("bat_full"),
        omen_types::BatteryStatus::Unknown => "──",
    }
}

/// "2 h 15 min left", "45 min to full" or "1 h to 80%", or `None` when the
/// daemon has no estimate (idle, full, held at the limit, older daemon).
fn format_battery_time(bat: &omen_types::BatteryTelemetry) -> Option<String> {
    let fmt =
        |m: u32| omen_types::format_minutes(m, i18n::t("unit_hours"), i18n::t("unit_minutes"));
    if let Some(m) = bat.time_to_empty_min {
        return Some(i18n::t("bat_time_left").replace("{time}", &fmt(m)));
    }
    let m = bat.time_to_full_min?;
    Some(match bat.charge_limit_pct.filter(|&l| l < 100) {
        Some(lim) => i18n::t("bat_time_to_limit")
            .replace("{time}", &fmt(m))
            .replace("{pct}", &lim.to_string()),
        None => i18n::t("bat_time_to_full").replace("{time}", &fmt(m)),
    })
}

fn format_battery_tooltip(bat: &omen_types::BatteryTelemetry) -> Option<String> {
    let mut parts = Vec::new();
    if let (Some(now), Some(full)) = (bat.energy_now_wh, bat.energy_full_wh) {
        parts.push(format!("{:.1} / {:.1} Wh", now, full));
    }
    if let Some(des) = bat.energy_design_wh {
        parts.push(format!("Design: {:.1} Wh", des));
    }
    if let Some(h) = bat.health_pct {
        parts.push(format!("{}: {:.0}%", i18n::t("battery_health"), h));
    }
    if let Some(cycles) = bat.cycle_count {
        parts.push(format!("{}: {}", i18n::t("bat_cycles"), cycles));
    }
    if let Some(v) = bat.voltage_v {
        parts.push(format!("{:.2} V", v));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("  ·  "))
    }
}

fn update_temp_sma(
    cpu_temp_hist: &Rc<RefCell<VecDeque<i32>>>,
    gpu_temp_hist: &Rc<RefCell<VecDeque<i32>>>,
    cpu_temp: i32,
    gpu_temp: i32,
) -> (i32, i32) {
    let mut c_th = cpu_temp_hist.borrow_mut();
    c_th.push_back(cpu_temp);
    if c_th.len() > 5 {
        c_th.pop_front();
    }
    let c_avg = c_th.iter().sum::<i32>() / c_th.len() as i32;

    let mut g_th = gpu_temp_hist.borrow_mut();
    if gpu_temp > 0 {
        g_th.push_back(gpu_temp);
        if g_th.len() > 5 {
            g_th.pop_front();
        }
    } else {
        g_th.clear();
    }
    let g_avg = if g_th.is_empty() {
        0
    } else {
        g_th.iter().sum::<i32>() / g_th.len() as i32
    };

    (c_avg, g_avg)
}

// ═══════════════════════════════════════════════════════════
// 1. PINNED BOXLESS TELEMETRY DOCK (Performance Landing Page)
// ═══════════════════════════════════════════════════════════

struct DockProcCol {
    container: gtk::Box,
    temp_label: gtk::Label,
    load_bar: gtk::ProgressBar,
    load_val: gtk::Label,
    freq_val: gtk::Label,
    pwr_val: gtk::Label,
    fan_val: gtk::Label,
}

fn build_dock_proc_column(icon_path: &str, title: &str, bar_class: &str) -> DockProcCol {
    let col = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(14)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .css_classes(["os-dock-col"])
        .build();

    // Row 1: Icon + Name + Live Temperature
    let head = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .build();
    head.append(&gtk::Image::builder().file(icon_path).pixel_size(20).build());
    head.append(
        &gtk::Label::builder()
            .label(title)
            .css_classes(["os-dock-title"])
            .halign(gtk::Align::Start)
            .hexpand(true)
            .build(),
    );
    let temp_label = gtk::Label::builder()
        .label("──°C")
        .css_classes(["os-dock-temp"])
        .halign(gtk::Align::End)
        .build();
    head.append(&temp_label);
    col.append(&head);

    // Row 2: Slim utilization bar
    let load_bar = gtk::ProgressBar::builder()
        .fraction(0.0)
        .css_classes([bar_class, "os-dock-bar"])
        .build();
    col.append(&load_bar);

    // Row 3: Inline tabular telemetry readouts (Load · Power · Fan)
    let stats_row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(10)
        .homogeneous(true)
        .build();

    let make_stat = |lbl: &str, initial: &str| -> (gtk::Box, gtk::Label) {
        let b = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(1)
            .hexpand(true)
            .build();
        b.append(
            &gtk::Label::builder()
                .label(lbl)
                .css_classes(["os-dock-key"])
                .halign(gtk::Align::Start)
                .build(),
        );
        let val = gtk::Label::builder()
            .label(initial)
            .css_classes(["os-dock-val"])
            .halign(gtk::Align::Start)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        b.append(&val);
        (b, val)
    };

    let (b_load, load_val) = make_stat(i18n::t("mon_label_load"), "0%");
    let (b_freq, freq_val) = make_stat(i18n::t("mon_label_freq"), "── MHz");
    let (b_pwr, pwr_val) = make_stat(i18n::t("mon_label_power"), "── W");
    let (b_fan, fan_val) = make_stat(i18n::t("mon_label_fan"), "── RPM");

    stats_row.append(&b_load);
    stats_row.append(&b_freq);
    stats_row.append(&b_pwr);
    stats_row.append(&b_fan);
    col.append(&stats_row);

    DockProcCol {
        container: col,
        temp_label,
        load_bar,
        load_val,
        freq_val,
        pwr_val,
        fan_val,
    }
}

fn build_dock_meter_row(
    title: &str,
    tooltip: Option<&str>,
    bar_class: &str,
    initial_val: &str,
) -> (gtk::Box, gtk::ProgressBar, gtk::Label) {
    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .build();

    let head = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .build();
    let title_lbl = gtk::Label::builder()
        .label(title)
        .css_classes(["os-dock-key"])
        .halign(gtk::Align::Start)
        .build();
    if let Some(tip) = tooltip {
        title_lbl.set_tooltip_text(Some(tip));
    }
    let val_lbl = gtk::Label::builder()
        .label(initial_val)
        .css_classes(["os-dock-val-sm"])
        .halign(gtk::Align::End)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    head.append(&title_lbl);
    head.append(&val_lbl);
    row.append(&head);

    let bar = gtk::ProgressBar::builder()
        .fraction(0.0)
        .css_classes([bar_class, "os-dock-bar-thin"])
        .build();
    row.append(&bar);

    (row, bar, val_lbl)
}

/// Boxless, unified bottom telemetry dock pinned flush to the bottom of the Performance page.
pub fn build_telemetry_dock() -> gtk::Box {
    let specs = daemon_client::get_hardware_specs_sync();

    let dock_outer = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .hexpand(true)
        .vexpand(false)
        .css_classes(["os-telemetry-dock"])
        .build();

    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(0)
        .hexpand(true)
        .css_classes(["os-dock-inner"])
        .build();

    // Column 1: CPU
    let cpu_col = build_dock_proc_column(
        &crate::asset_resolver::get_asset_path("cpu.svg"),
        "CPU",
        "os-prog-cpu",
    );

    // Column 2: GPU
    let gpu_col = build_dock_proc_column(
        &crate::asset_resolver::get_asset_path("gpu.svg"),
        "GPU",
        "os-prog-gpu",
    );

    // Column 3: Device Status (RAM + Drives + Battery) — zero outer card, clean stacked meters
    let dev_col = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(14)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .css_classes(["os-dock-col"])
        .build();

    let (ram_row, ram_bar, ram_val) = build_dock_meter_row(
        i18n::t("mon_ram"),
        Some(&specs.ram_spec),
        "os-prog-ram",
        "─.─ / ─.─ GB",
    );
    dev_col.append(&ram_row);

    let blocks = drive_blocks(&specs);
    let legacy = specs.drives.is_empty();
    let mut drive_rows = Vec::with_capacity(blocks.len());
    for block in &blocks {
        let (d_row, d_bar, d_val) = build_dock_meter_row(
            &block.title,
            Some(&block.spec),
            "os-prog-disk",
            "─.─ / ─.─ GB",
        );
        dev_col.append(&d_row);
        drive_rows.push(DriveRowUI {
            name: block.name.clone(),
            bar: d_bar,
            val_label: d_val,
        });
    }

    let has_battery = !specs.battery_spec.is_empty();
    let (bat_row, bat_bar, bat_val) = build_dock_meter_row(
        i18n::t("mon_label_battery"),
        if has_battery {
            Some(&specs.battery_spec)
        } else {
            None
        },
        "os-prog-bat",
        "──%",
    );
    bat_row.set_visible(has_battery);
    dev_col.append(&bat_row);

    let vsep1 = gtk::Separator::builder()
        .orientation(gtk::Orientation::Vertical)
        .css_classes(["os-dock-vsep"])
        .build();
    let vsep2 = gtk::Separator::builder()
        .orientation(gtk::Orientation::Vertical)
        .css_classes(["os-dock-vsep"])
        .build();

    row.append(&cpu_col.container);
    row.append(&vsep1);
    row.append(&gpu_col.container);
    row.append(&vsep2);
    row.append(&dev_col);

    let clamp = adw::Clamp::builder()
        .maximum_size(1040)
        .tightening_threshold(760)
        .child(&row)
        .build();
    dock_outer.append(&clamp);

    // Subscribe to live telemetry stream
    let cpu_temp_hist = Rc::new(RefCell::new(VecDeque::<i32>::new()));
    let gpu_temp_hist = Rc::new(RefCell::new(VecDeque::<i32>::new()));

    daemon_client::subscribe_telemetry(move |stats| {
        let (c_avg, g_avg) = update_temp_sma(
            &cpu_temp_hist,
            &gpu_temp_hist,
            stats.cpu_temp,
            stats.gpu_temp,
        );

        // CPU
        cpu_col.temp_label.set_label(&format!("{}°C", c_avg));
        cpu_col
            .load_bar
            .set_fraction(stats.cpu_load.clamp(0.0, 1.0));
        cpu_col
            .load_val
            .set_label(&format!("{}%", (stats.cpu_load * 100.0).round() as i32));
        match stats.cpu_freq_mhz {
            Some(mhz) => cpu_col.freq_val.set_label(&format!("{:.0} MHz", mhz)),
            None => cpu_col.freq_val.set_label("── MHz"),
        }
        cpu_col
            .pwr_val
            .set_label(&format!("{:.1} W", stats.cpu_pwr));
        let f1 = if stats.fan1_rpm > 0 {
            stats.fan1_rpm
        } else {
            stats.fan_rpm
        };
        cpu_col
            .fan_val
            .set_label(&format!("{} {}", f1, i18n::t("mon_rpm")));

        // GPU
        if gpu_is_idle(&stats) {
            gpu_col.temp_label.set_label(i18n::t("mon_gpu_idle"));
        } else if stats.gpu_temp <= 0 || g_avg <= 0 {
            gpu_col.temp_label.set_label("──");
        } else {
            gpu_col.temp_label.set_label(&format!("{}°C", g_avg));
        }
        gpu_col
            .load_bar
            .set_fraction(stats.gpu_load.clamp(0.0, 1.0));
        gpu_col
            .load_val
            .set_label(&format!("{}%", (stats.gpu_load * 100.0).round() as i32));
        gpu_col.freq_val.set_label(&format_gpu_freq(&stats));
        gpu_col.pwr_val.set_label(&format_gpu_power(&stats));
        let f2 = if stats.fan2_rpm > 0 {
            stats.fan2_rpm
        } else {
            stats.fan_rpm
        };
        gpu_col
            .fan_val
            .set_label(&format!("{} {}", f2, i18n::t("mon_rpm")));

        // RAM
        ram_bar.set_fraction(stats.ram_frac.clamp(0.0, 1.0));
        ram_val.set_label(&format!(
            "{:.1} / {:.1} GB",
            stats.ram_used_gb, stats.ram_total_gb
        ));

        // Drives
        update_drive_rows(&drive_rows, legacy, &stats);

        // Battery
        if let Some(ref bat) = stats.battery {
            bat_row.set_visible(true);
            bat_bar.set_fraction((bat.charge_pct as f64 / 100.0).clamp(0.0, 1.0));
            if bat.charge_pct < 20 {
                bat_bar.remove_css_class("os-prog-bat");
                bat_bar.add_css_class("os-prog-bat-low");
            } else {
                bat_bar.remove_css_class("os-prog-bat-low");
                bat_bar.add_css_class("os-prog-bat");
            }

            let status = match bat.status {
                omen_types::BatteryStatus::Charging if bat.power_w > 0.0 => {
                    format!("+{:.1} W", bat.power_w)
                }
                omen_types::BatteryStatus::Discharging if bat.power_w > 0.0 => {
                    format!("-{:.1} W", bat.power_w)
                }
                other => format_battery_status_short(other).to_string(),
            };
            let health_suffix = bat
                .health_pct
                .map(|h| format!(" · {:.0}%", h))
                .unwrap_or_default();
            let time_suffix = format_battery_time(bat)
                .map(|t| format!(" · {}", t))
                .unwrap_or_default();
            bat_val.set_label(&format!(
                "{}% · {}{}{}",
                bat.charge_pct, status, time_suffix, health_suffix
            ));

            let tip = format_battery_tooltip(bat);
            bat_val.set_tooltip_text(tip.as_deref());
            bat_bar.set_tooltip_text(tip.as_deref());
        } else {
            bat_row.set_visible(false);
        }
    });

    dock_outer
}

// ═══════════════════════════════════════════════════════════
// 2. REDESIGNED SYSTEM MONITOR PAGE (Sistem İzleyici)
// ═══════════════════════════════════════════════════════════

struct ProcPanelUI {
    container: gtk::Box,
    temp_label: gtk::Label,
    status_badge: gtk::Label,
    drawing_area: gtk::DrawingArea,
    load_val: gtk::Label,
    freq_val: gtk::Label,
    load_bar: gtk::ProgressBar,
    pwr_val: gtk::Label,
    fan_val: gtk::Label,
}

fn build_proc_panel(
    icon_path: &str,
    title: &str,
    model_spec: &str,
    bar_class: &str,
) -> ProcPanelUI {
    let panel = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .css_classes(["os-panel"])
        .hexpand(true)
        .build();

    // Header: Icon + Name/Model + Badge + Large Tabular Temp
    let head = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(10)
        .valign(gtk::Align::Center)
        .build();

    head.append(&gtk::Image::builder().file(icon_path).pixel_size(22).build());

    let name_col = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(1)
        .hexpand(true)
        .build();
    name_col.append(
        &gtk::Label::builder()
            .label(title)
            .css_classes(["os-panel-title"])
            .halign(gtk::Align::Start)
            .build(),
    );
    let model_clean = model_spec.split('·').next().unwrap_or(model_spec).trim();
    name_col.append(
        &gtk::Label::builder()
            .label(model_clean)
            .css_classes(["os-panel-sub"])
            .halign(gtk::Align::Start)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .tooltip_text(model_spec)
            .build(),
    );
    head.append(&name_col);

    let status_badge = gtk::Label::builder()
        .css_classes(["badge-warn"])
        .valign(gtk::Align::Center)
        .visible(false)
        .build();
    head.append(&status_badge);

    let temp_label = gtk::Label::builder()
        .label("──°C")
        .css_classes(["os-mon-hero-temp"])
        .halign(gtk::Align::End)
        .valign(gtk::Align::Center)
        .build();
    head.append(&temp_label);

    panel.append(&head);

    // Live 60s Cairo telemetry chart
    let drawing_area = gtk::DrawingArea::builder()
        .hexpand(true)
        .height_request(116)
        .build();
    panel.append(&drawing_area);

    // Hairline divider
    panel.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

    // Inline 3-column metrics footer (Load | Power | Fan)
    let metrics = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(16)
        .homogeneous(true)
        .build();

    // Load column with slim bar
    let load_col = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .build();
    let load_top = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .build();
    load_top.append(
        &gtk::Label::builder()
            .label(i18n::t("mon_label_load"))
            .css_classes(["os-mon-key"])
            .halign(gtk::Align::Start)
            .hexpand(true)
            .build(),
    );
    let load_val = gtk::Label::builder()
        .label("0%")
        .css_classes(["os-mon-stat"])
        .halign(gtk::Align::End)
        .build();
    load_top.append(&load_val);
    let load_bar = gtk::ProgressBar::builder()
        .fraction(0.0)
        .css_classes([bar_class])
        .margin_top(2)
        .build();
    load_col.append(&load_top);
    load_col.append(&load_bar);

    // Frequency column (between Load and Power)
    let freq_col = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .build();
    freq_col.append(
        &gtk::Label::builder()
            .label(i18n::t("mon_label_freq"))
            .css_classes(["os-mon-key"])
            .halign(gtk::Align::Start)
            .build(),
    );
    let freq_val = gtk::Label::builder()
        .label("── MHz")
        .css_classes(["os-mon-stat"])
        .halign(gtk::Align::Start)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    freq_col.append(&freq_val);

    // Power column
    let pwr_col = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .build();
    pwr_col.append(
        &gtk::Label::builder()
            .label(i18n::t("mon_label_power"))
            .css_classes(["os-mon-key"])
            .halign(gtk::Align::Start)
            .build(),
    );
    let pwr_val = gtk::Label::builder()
        .label("── W")
        .css_classes(["os-mon-stat"])
        .halign(gtk::Align::Start)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    pwr_col.append(&pwr_val);

    // Fan column
    let fan_col = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .build();
    fan_col.append(
        &gtk::Label::builder()
            .label(i18n::t("mon_label_fan"))
            .css_classes(["os-mon-key"])
            .halign(gtk::Align::Start)
            .build(),
    );
    let fan_val = gtk::Label::builder()
        .label(format!("── {}", i18n::t("mon_rpm")))
        .css_classes(["os-mon-stat"])
        .halign(gtk::Align::Start)
        .build();
    fan_col.append(&fan_val);

    metrics.append(&load_col);
    metrics.append(&freq_col);
    metrics.append(&pwr_col);
    metrics.append(&fan_col);
    panel.append(&metrics);

    ProcPanelUI {
        container: panel,
        temp_label,
        status_badge,
        drawing_area,
        load_val,
        freq_val,
        load_bar,
        pwr_val,
        fan_val,
    }
}

fn make_summary_cell(label: &str, initial: &str) -> (gtk::Box, gtk::Label) {
    let cell = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .hexpand(true)
        .css_classes(["os-summary-cell"])
        .build();
    cell.append(
        &gtk::Label::builder()
            .label(label)
            .css_classes(["os-mon-key"])
            .halign(gtk::Align::Start)
            .build(),
    );
    let val = gtk::Label::builder()
        .label(initial)
        .css_classes(["os-summary-val"])
        .halign(gtk::Align::Start)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    cell.append(&val);
    (cell, val)
}

fn make_kv_row(key: &str, initial: &str) -> (gtk::Box, gtk::Label) {
    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .margin_top(4)
        .margin_bottom(4)
        .build();
    row.append(
        &gtk::Label::builder()
            .label(key)
            .css_classes(["os-mon-key"])
            .halign(gtk::Align::Start)
            .hexpand(true)
            .build(),
    );
    let val = gtk::Label::builder()
        .label(initial)
        .css_classes(["os-mon-kv-val"])
        .halign(gtk::Align::End)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    row.append(&val);
    (row, val)
}

struct NetPanel {
    panel: gtk::Box,
    route_badge: gtk::Label,
    history: net_chart::NetHistory,
    throughput_chart: gtk::DrawingArea,
    latency_chart: gtk::DrawingArea,
    adapters: gtk::Box,
    /// `(adapter name, key label, value label)` of the rows in `adapters`, so a
    /// refresh only updates labels and rebuilds rows only when the list changes.
    adapter_rows: RefCell<Vec<(String, gtk::Label, gtk::Label)>>,
    gateway_val: gtk::Label,
    internet_key: gtk::Label,
    internet_val: gtk::Label,
    gateway_key: gtk::Label,
}

fn build_network_panel() -> NetPanel {
    let panel = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .css_classes(["os-panel"])
        .build();
    let hdr = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .build();
    hdr.append(
        &gtk::Image::builder()
            .icon_name("network-wired-symbolic")
            .pixel_size(17)
            .build(),
    );
    hdr.append(
        &gtk::Label::builder()
            .label(i18n::t("mon_network"))
            .css_classes(["os-panel-title"])
            .halign(gtk::Align::Start)
            .hexpand(true)
            .build(),
    );
    let route_badge = gtk::Label::builder()
        .label(i18n::t("net_disconnected"))
        .css_classes(["badge-neutral"])
        .valign(gtk::Align::Center)
        .build();
    hdr.append(&route_badge);
    panel.append(&hdr);

    let adapters = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(0)
        .build();
    panel.append(&adapters);
    panel.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

    let (r_gw, gateway_val) = make_kv_row(i18n::t("net_gateway"), "──");
    let (r_inet, internet_val) = make_kv_row(i18n::t("net_internet"), "──");
    // make_kv_row's first child is the key label; keep it to show the address.
    let key_of = |row: &gtk::Box| {
        row.first_child()
            .and_then(|w| w.downcast::<gtk::Label>().ok())
            .unwrap_or_default()
    };
    let gateway_key = key_of(&r_gw);
    let internet_key = key_of(&r_inet);
    panel.append(&r_gw);
    panel.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    panel.append(&r_inet);

    // History charts: throughput (all connected adapters) and internet latency.
    let history = net_chart::new_history();
    let throughput_chart = net_chart::build_throughput_chart(history.clone());
    throughput_chart.set_tooltip_text(Some(i18n::t("net_chart_throughput_tip")));
    let latency_chart = net_chart::build_latency_chart(history.clone());
    latency_chart.set_tooltip_text(Some(i18n::t("net_chart_latency_tip")));
    let charts = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(14)
        .homogeneous(true)
        .margin_top(4)
        .build();
    charts.append(&throughput_chart);
    charts.append(&latency_chart);
    panel.append(&charts);

    NetPanel {
        panel,
        route_badge,
        adapter_rows: RefCell::new(Vec::new()),
        history,
        throughput_chart,
        latency_chart,
        adapters,
        gateway_val,
        gateway_key,
        internet_val,
        internet_key,
    }
}

/// "12.3 ms · avg 11.8 · jitter 0.9 · 0% loss"
fn format_ping(p: &omen_types::PingStats) -> String {
    let last = match p.last_ms {
        Some(ms) => format!("{:.1} ms", ms),
        None => i18n::t("net_no_reply").to_string(),
    };
    let mut parts = vec![last];
    if let Some(avg) = p.avg_ms {
        parts.push(format!("{} {:.1}", i18n::t("net_avg"), avg));
    }
    if let Some(j) = p.jitter_ms {
        parts.push(format!("{} {:.1}", i18n::t("net_jitter"), j));
    }
    parts.push(format!("{:.0}% {}", p.loss_pct, i18n::t("net_loss")));
    parts.join(" · ")
}

fn update_network_panel(net: &NetPanel, data: Option<&omen_types::NetworkTelemetry>) {
    let Some(data) = data else {
        net.panel.set_visible(false);
        return;
    };
    net.panel.set_visible(true);
    let active_adapter = data
        .adapters
        .iter()
        .find(|a| a.connected && a.default_route)
        .or_else(|| data.adapters.iter().find(|a| a.connected));
    if let Some(a) = active_adapter {
        let kind = match a.kind {
            omen_types::NetKind::Ethernet => i18n::t("net_ethernet"),
            omen_types::NetKind::Wifi => i18n::t("net_wifi"),
            omen_types::NetKind::Other => i18n::t("net_other"),
        };
        net.route_badge.set_label(&format!("{} · {}", a.name, kind));
        net.route_badge.set_css_classes(&["badge-ok"]);
    } else {
        net.route_badge.set_label(i18n::t("net_disconnected"));
        net.route_badge.set_css_classes(&["badge-neutral"]);
    }
    net_chart::push(
        &net.history,
        net_chart::sample_from(data),
        &[&net.throughput_chart, &net.latency_chart],
    );

    // Rebuild the rows only when the set of adapters changes; otherwise just
    // update their labels (recreating widgets every 3 s forces a relayout of
    // the whole page).
    let names: Vec<String> = data.adapters.iter().map(|a| a.name.clone()).collect();
    let same = {
        let rows = net.adapter_rows.borrow();
        rows.len() == names.len() && rows.iter().zip(&names).all(|(r, n)| r.0 == *n)
    };
    if !same || (names.is_empty() && net.adapters.first_child().is_none()) {
        while let Some(child) = net.adapters.first_child() {
            net.adapters.remove(&child);
        }
        let mut rows = net.adapter_rows.borrow_mut();
        rows.clear();
        if data.adapters.is_empty() {
            let (row, _) = make_kv_row(i18n::t("net_no_adapters"), "");
            net.adapters.append(&row);
        }
        for (i, name) in names.iter().enumerate() {
            if i > 0 {
                net.adapters
                    .append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            }
            let (row, val) = make_kv_row(name, "");
            let key = row
                .first_child()
                .and_then(|w| w.downcast::<gtk::Label>().ok())
                .unwrap_or_default();
            net.adapters.append(&row);
            rows.push((name.clone(), key, val));
        }
    }
    for (a, (_, key_lbl, val_lbl)) in data.adapters.iter().zip(net.adapter_rows.borrow().iter()) {
        let kind = match a.kind {
            omen_types::NetKind::Ethernet => i18n::t("net_ethernet"),
            omen_types::NetKind::Wifi => i18n::t("net_wifi"),
            omen_types::NetKind::Other => i18n::t("net_other"),
        };
        let mut key = format!("{} · {}", a.name, kind);
        if a.default_route {
            key.push_str(" ★");
        }
        let value = if !a.connected {
            i18n::t("net_disconnected").to_string()
        } else {
            let mut v = format!(
                "↓ {}  ↑ {}",
                omen_types::format_rate(a.rx_bps),
                omen_types::format_rate(a.tx_bps)
            );
            if let Some(s) = a.speed_mbps {
                v.push_str(&format!(" · {} Mb/s", s));
            }
            if let Some(dbm) = a.signal_dbm {
                v.push_str(&format!(" · {} dBm", dbm));
            }
            v
        };
        if key_lbl.label() != key {
            key_lbl.set_label(&key);
        }
        if val_lbl.label() != value {
            val_lbl.set_label(&value);
        }
        key_lbl.set_tooltip_text(a.default_route.then_some(i18n::t("net_default_route")));
    }

    match &data.gateway {
        Some(p) => {
            net.gateway_key
                .set_label(&format!("{} ({})", i18n::t("net_gateway"), p.target));
            net.gateway_val.set_label(&format_ping(p));
        }
        None => {
            net.gateway_key.set_label(i18n::t("net_gateway"));
            net.gateway_val.set_label(i18n::t("net_measuring"));
        }
    }
    match &data.internet {
        Some(p) => {
            net.internet_key
                .set_label(&format!("{} ({})", i18n::t("net_internet"), p.target));
            net.internet_val.set_label(&format_ping(p));
        }
        None => {
            net.internet_key.set_label(i18n::t("net_internet"));
            net.internet_val.set_label(i18n::t("net_measuring"));
        }
    }
}

/// Complete, redesigned System Monitor page.
pub fn build_monitor_page() -> gtk::Box {
    let page = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(13)
        .build();

    let specs = daemon_client::get_hardware_specs_sync();
    let (cpu_max_watt, gpu_max_watt) = estimate_max_watts(&specs);

    // ── Header Row + Section Switcher (Hardware | Network) ────────────────────
    let header_row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .build();

    let title_col = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(3)
        .hexpand(true)
        .build();
    title_col.append(
        &gtk::Label::builder()
            .label(i18n::t("title_monitoring"))
            .css_classes(["page-title"])
            .halign(gtk::Align::Start)
            .build(),
    );
    let sub_text = if !specs.product_name.is_empty() && specs.product_name != "HP Device" {
        specs.product_name.clone()
    } else {
        i18n::t("monitoring_desc").to_string()
    };
    title_col.append(
        &gtk::Label::builder()
            .label(&sub_text)
            .css_classes(["os-section-desc"])
            .halign(gtk::Align::Start)
            .build(),
    );
    header_row.append(&title_col);

    let tab_pill = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(2)
        .css_classes(["curve-pill"])
        .valign(gtk::Align::Center)
        .build();
    let btn_hw = gtk::ToggleButton::builder()
        .label(i18n::t("mon_tab_hardware"))
        .css_classes(["curve-pill-btn"])
        .active(true)
        .build();
    let btn_net = gtk::ToggleButton::builder()
        .label(i18n::t("mon_tab_network"))
        .css_classes(["curve-pill-btn"])
        .group(&btn_hw)
        .build();
    tab_pill.append(&btn_hw);
    tab_pill.append(&btn_net);
    header_row.append(&tab_pill);
    page.append(&header_row);

    let mon_stack = gtk::Stack::builder()
        .transition_type(gtk::StackTransitionType::Crossfade)
        .hhomogeneous(false)
        .vhomogeneous(false)
        .build();
    let hw_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(13)
        .build();
    let net_tab_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(13)
        .build();
    mon_stack.add_named(&hw_box, Some("hardware"));
    mon_stack.add_named(&net_tab_box, Some("network"));
    mon_stack.set_visible_child_name("hardware");
    page.append(&mon_stack);

    {
        let st = mon_stack.downgrade();
        btn_hw.connect_toggled(move |b| {
            if b.is_active() {
                if let Some(st) = st.upgrade() {
                    st.set_visible_child_name("hardware");
                }
            }
        });
    }
    {
        let st = mon_stack.downgrade();
        btn_net.connect_toggled(move |b| {
            if b.is_active() {
                if let Some(st) = st.upgrade() {
                    st.set_visible_child_name("network");
                }
            }
        });
    }

    // ── Live System Summary Strip (Total Power · Profile · Fan · Chassis · Net)
    let summary_strip = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(0)
        .css_classes(["os-summary-strip"])
        .build();

    let (c_tot, total_watt_val) = make_summary_cell(i18n::t("mon_system_total"), "──.─ W");
    let (c_prof, power_mode_val) = make_summary_cell(i18n::t("mon_power_mode"), "──");
    let (c_fan, fan_mode_val) = make_summary_cell(i18n::t("mon_fan_mode"), "──");
    let (c_chassis, chassis_val) = make_summary_cell(i18n::t("mon_chassis"), "──°C");
    let chassis_sep = gtk::Separator::builder()
        .orientation(gtk::Orientation::Vertical)
        .css_classes(["os-dock-vsep"])
        .visible(false)
        .build();
    c_chassis.set_visible(false);
    let (c_net_sum, net_sum_val) = make_summary_cell(i18n::t("mon_network"), "──");
    let net_sum_sep = gtk::Separator::builder()
        .orientation(gtk::Orientation::Vertical)
        .css_classes(["os-dock-vsep"])
        .visible(false)
        .build();
    c_net_sum.set_visible(false);

    summary_strip.append(&c_tot);
    summary_strip.append(
        &gtk::Separator::builder()
            .orientation(gtk::Orientation::Vertical)
            .css_classes(["os-dock-vsep"])
            .build(),
    );
    summary_strip.append(&c_prof);
    summary_strip.append(
        &gtk::Separator::builder()
            .orientation(gtk::Orientation::Vertical)
            .css_classes(["os-dock-vsep"])
            .build(),
    );
    summary_strip.append(&c_fan);
    summary_strip.append(&chassis_sep);
    summary_strip.append(&c_chassis);
    summary_strip.append(&net_sum_sep);
    summary_strip.append(&c_net_sum);

    // Poll active power profile & fan mode for the summary strip
    {
        let pl = power_mode_val.clone();
        let fl = fan_mode_val.clone();
        let refresh = move || {
            let pl = pl.clone();
            let fl = fl.clone();
            glib::spawn_future_local(async move {
                let power = daemon_client::get_power_profile_async()
                    .await
                    .unwrap_or_else(|_| "balanced".to_string());
                pl.set_label(match power.as_str() {
                    "power-saver" => i18n::t("mode_eco"),
                    "performance" => i18n::t("mode_performance"),
                    _ => i18n::t("mode_balanced"),
                });
                let fan = daemon_client::get_fan_mode_async()
                    .await
                    .unwrap_or_else(|_| "auto".to_string());
                fl.set_label(match fan.as_str() {
                    "max" => i18n::t("fan_max"),
                    "manual" | "custom" => i18n::t("fan_custom"),
                    "ec" => "EC",
                    _ => i18n::t("fan_auto"),
                });
            });
        };
        refresh();
        let anchor = summary_strip.clone();
        glib::timeout_add_local(std::time::Duration::from_secs(3), move || {
            if anchor.is_mapped() {
                refresh();
            }
            glib::ControlFlow::Continue
        });
    }

    // ── Hero Row: Unified CPU & GPU Telemetry Panels ──────────────────────────
    let proc_row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(14)
        .homogeneous(true)
        .build();

    let cpu_panel = build_proc_panel(
        &crate::asset_resolver::get_asset_path("cpu.svg"),
        "CPU",
        &specs.cpu_spec,
        "os-prog-cpu",
    );
    let gpu_panel = build_proc_panel(
        &crate::asset_resolver::get_asset_path("gpu.svg"),
        "GPU",
        &specs.gpu_spec,
        "os-prog-gpu",
    );

    proc_row.append(&cpu_panel.container);
    proc_row.append(&gpu_panel.container);

    // Chart metric segmented pill (Power / Temp / Load)
    let active_metric = Rc::new(RefCell::new(ChartMetric::Power));
    let metric_pill = build_metric_switcher(
        &cpu_panel.drawing_area,
        &gpu_panel.drawing_area,
        &active_metric,
    );
    let compute_hdr = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .build();
    compute_hdr.append(
        &gtk::Label::builder()
            .label(i18n::t("mon_compute_heading"))
            .css_classes(["os-section-header"])
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Center)
            .hexpand(true)
            .build(),
    );
    compute_hdr.append(&metric_pill);

    hw_box.append(&summary_strip);
    hw_box.append(&compute_hdr);
    hw_box.append(&proc_row);

    // ── Lower Split: Memory & Storage (Left) + Battery & Power (Right) ────────
    let lower_row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(14)
        .build();

    // Left: Memory & Storage panel
    let mem_panel = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .css_classes(["os-panel"])
        .hexpand(true)
        .build();

    let mem_hdr = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .build();
    mem_hdr.append(
        &gtk::Image::builder()
            .icon_name("drive-harddisk-symbolic")
            .pixel_size(17)
            .build(),
    );
    mem_hdr.append(
        &gtk::Label::builder()
            .label(i18n::t("mon_memory_storage"))
            .css_classes(["os-panel-title"])
            .halign(gtk::Align::Start)
            .hexpand(true)
            .build(),
    );
    mem_panel.append(&mem_hdr);

    let (ram_row, ram_bar, ram_val) = build_storage_row(
        i18n::t("mon_ram"),
        &specs.ram_spec,
        &specs.ram_spec,
        "os-prog-ram",
    );
    mem_panel.append(&ram_row);

    let blocks = drive_blocks(&specs);
    let legacy = specs.drives.is_empty();
    let mut drive_rows = Vec::with_capacity(blocks.len());
    for block in &blocks {
        mem_panel.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let (d_row, d_bar, d_val) =
            build_storage_row(&block.title, &block.card_spec, &block.spec, "os-prog-disk");
        mem_panel.append(&d_row);
        drive_rows.push(DriveRowUI {
            name: block.name.clone(),
            bar: d_bar,
            val_label: d_val,
        });
    }
    lower_row.append(&mem_panel);

    // Right: Battery & Power Health panel (auto-hidden on desktops)
    let has_battery = !specs.battery_spec.is_empty();
    let bat_panel = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .css_classes(["os-panel"])
        .width_request(330)
        .visible(has_battery)
        .build();

    let bat_hdr = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .build();
    bat_hdr.append(
        &gtk::Image::builder()
            .icon_name("battery-symbolic")
            .pixel_size(17)
            .build(),
    );
    bat_hdr.append(
        &gtk::Label::builder()
            .label(i18n::t("mon_battery_power"))
            .css_classes(["os-panel-title"])
            .halign(gtk::Align::Start)
            .hexpand(true)
            .build(),
    );
    let bat_status_pill = gtk::Label::builder()
        .label("──")
        .css_classes(["badge-neutral"])
        .valign(gtk::Align::Center)
        .build();
    bat_hdr.append(&bat_status_pill);
    bat_panel.append(&bat_hdr);

    let bat_hero = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .build();
    let bat_charge_lbl = gtk::Label::builder()
        .label("──%")
        .css_classes(["os-mon-hero-temp"])
        .halign(gtk::Align::Start)
        .build();
    let bat_wh_lbl = gtk::Label::builder()
        .label("")
        .css_classes(["os-panel-sub"])
        .halign(gtk::Align::End)
        .valign(gtk::Align::End)
        .hexpand(true)
        .margin_bottom(4)
        .build();
    bat_hero.append(&bat_charge_lbl);
    bat_hero.append(&bat_wh_lbl);
    bat_panel.append(&bat_hero);

    let bat_bar = gtk::ProgressBar::builder()
        .fraction(0.0)
        .css_classes(["os-prog-bat", "os-storage-bar"])
        .build();
    bat_panel.append(&bat_bar);

    let bat_details = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(0)
        .margin_top(2)
        .build();
    let (r_health, bat_health_val) = make_kv_row(i18n::t("battery_health"), "──");
    let (r_cycles, bat_cycles_val) = make_kv_row(i18n::t("bat_cycles"), "──");
    let (r_power, bat_power_val) = make_kv_row(i18n::t("bat_power"), "──");
    let (r_time, bat_time_val) = make_kv_row(i18n::t("bat_time_row"), "──");
    let (r_src, bat_src_val) = make_kv_row(i18n::t("mon_power_source"), "──");

    bat_details.append(&r_health);
    bat_details.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    bat_details.append(&r_cycles);
    bat_details.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    bat_details.append(&r_power);
    bat_details.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    bat_details.append(&r_time);
    bat_details.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    bat_details.append(&r_src);
    bat_panel.append(&bat_details);

    lower_row.append(&bat_panel);
    hw_box.append(&lower_row);

    // ── Network tab: live telemetry + booster controls + per-app limits ───────
    let net = build_network_panel();
    net_tab_box.append(&net.panel);
    net_tab_box.append(&net_shaping_ui::build());
    net_tab_box.append(&net_apps_ui::build());
    {
        // Pings only run while a client asks for them: renew every 10 s while
        // the Network tab is on screen (the daemon stops 30 s after the last call).
        let net_tab_w = net_tab_box.downgrade();
        let tick = move || {
            if net_tab_w.upgrade().is_some_and(|b| b.is_mapped()) {
                crate::daemon_client::watch_network();
            }
        };
        tick();
        glib::timeout_add_seconds_local(10, move || {
            tick();
            glib::ControlFlow::Continue
        });
        net_tab_box.connect_map(|_| crate::daemon_client::watch_network());
    }

    // ── Quiet Hardware & Firmware Metadata Strip ──────────────────────────────
    let mut meta_items: Vec<(&str, String)> = Vec::new();
    if !specs.os_spec.is_empty() && specs.os_spec != "Linux" {
        meta_items.push(("OS", specs.os_spec.clone()));
    }
    if !specs.bios_version.is_empty() {
        meta_items.push(("BIOS", specs.bios_version.clone()));
    }
    if !specs.ec_version.is_empty() {
        meta_items.push(("EC", specs.ec_version.clone()));
    }
    if !specs.nvidia_driver.is_empty() {
        meta_items.push(("NVIDIA", specs.nvidia_driver.clone()));
    }
    if !meta_items.is_empty() {
        let meta_strip = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .max_children_per_line(6)
            .column_spacing(18)
            .row_spacing(6)
            .css_classes(["os-hw-meta-strip"])
            .build();
        for (k, v) in meta_items {
            let item = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(6)
                .build();
            item.append(
                &gtk::Label::builder()
                    .label(k)
                    .css_classes(["os-hw-meta-key"])
                    .build(),
            );
            item.append(
                &gtk::Label::builder()
                    .label(&v)
                    .css_classes(["os-hw-meta-val"])
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .tooltip_text(&v)
                    .build(),
            );
            meta_strip.append(&item);
        }
        hw_box.append(&meta_strip);
    }

    // ── Live History Buffers + Chart Callbacks ────────────────────────────────
    let cpu_history = Rc::new(RefCell::new(vec![HistorySample::default(); 60]));
    let gpu_history = Rc::new(RefCell::new(vec![HistorySample::default(); 60]));
    let cpu_temp_hist = Rc::new(RefCell::new(VecDeque::<i32>::new()));
    let gpu_temp_hist = Rc::new(RefCell::new(VecDeque::<i32>::new()));
    let last_throttle = Rc::new(RefCell::new(0u32));

    attach_chart_draw_callback(
        &cpu_panel.drawing_area,
        cpu_history.clone(),
        active_metric.clone(),
        cpu_max_watt,
        (0.88, 0.27, 0.38),
    );
    attach_chart_draw_callback(
        &gpu_panel.drawing_area,
        gpu_history.clone(),
        active_metric,
        gpu_max_watt,
        (0.17, 0.60, 0.95),
    );

    // ── Subscribe to Telemetry Stream ─────────────────────────────────────────
    daemon_client::subscribe_telemetry(move |stats| {
        let (c_avg, g_avg) = update_temp_sma(
            &cpu_temp_hist,
            &gpu_temp_hist,
            stats.cpu_temp,
            stats.gpu_temp,
        );

        // Summary strip
        let prefix = if stats.total_power_estimated == Some(true) {
            "~"
        } else {
            ""
        };
        total_watt_val.set_label(&format!("{}{:.1} W", prefix, stats.total_pwr));
        total_watt_val.set_tooltip_text(Some(if stats.total_power_partial == Some(true) {
            "Estimated total; one or more power components are unavailable."
        } else if stats.total_power_estimated == Some(true) {
            "Estimated from sampled CPU/GPU power plus a fixed overhead."
        } else {
            "System power"
        }));

        if (15..=120).contains(&stats.chassis_temp) {
            chassis_sep.set_visible(true);
            c_chassis.set_visible(true);
            chassis_val.set_label(&format!("{}°C", stats.chassis_temp));
        } else {
            chassis_sep.set_visible(false);
            c_chassis.set_visible(false);
        }

        if let Some(ref net_data) = stats.network {
            net_sum_sep.set_visible(true);
            c_net_sum.set_visible(true);
            let (rx, tx, any_conn) = net_data
                .adapters
                .iter()
                .filter(|a| a.connected)
                .fold((0.0_f64, 0.0_f64, false), |(r, t, _), a| {
                    (r + a.rx_bps.max(0.0), t + a.tx_bps.max(0.0), true)
                });
            if any_conn {
                net_sum_val.set_label(&format!(
                    "↓ {}  ↑ {}",
                    omen_types::format_rate(rx),
                    omen_types::format_rate(tx)
                ));
            } else {
                net_sum_val.set_label(i18n::t("net_disconnected"));
            }
        } else {
            net_sum_sep.set_visible(false);
            c_net_sum.set_visible(false);
        }

        // Throttle detection
        let mut last = last_throttle.borrow_mut();
        let cpu_throttled = (stats.cpu_throttle_count > *last && *last > 0) || stats.cpu_temp >= 95;
        let gpu_throttled = stats.gpu_temp >= 87
            || (stats.gpu_load > 0.9 && stats.gpu_pwr >= 0.0 && stats.gpu_pwr < 20.0);
        *last = stats.cpu_throttle_count;

        // CPU panel update
        cpu_panel.temp_label.set_label(&format!("{}°C", c_avg));
        cpu_panel
            .load_bar
            .set_fraction(stats.cpu_load.clamp(0.0, 1.0));
        cpu_panel
            .load_val
            .set_label(&format!("{}%", (stats.cpu_load * 100.0).round() as i32));
        match stats.cpu_freq_mhz {
            Some(mhz) => cpu_panel.freq_val.set_label(&format!("{:.0} MHz", mhz)),
            None => cpu_panel.freq_val.set_label("── MHz"),
        }
        cpu_panel
            .pwr_val
            .set_label(&format!("{:.1} W", stats.cpu_pwr));
        let f1 = if stats.fan1_rpm > 0 {
            stats.fan1_rpm
        } else {
            stats.fan_rpm
        };
        cpu_panel
            .fan_val
            .set_label(&format!("{} {}", f1, i18n::t("mon_rpm")));
        if cpu_throttled {
            cpu_panel
                .status_badge
                .set_label(i18n::t("throttle_warning"));
            cpu_panel.status_badge.set_css_classes(&["badge-warn"]);
            cpu_panel.status_badge.set_visible(true);
        } else {
            cpu_panel.status_badge.set_visible(false);
        }

        // GPU panel update
        // The daemon deliberately stops polling an idle dGPU so it can sleep.
        // Say so instead of showing placeholder dashes that look like an error.
        if gpu_is_idle(&stats) {
            gpu_panel.temp_label.set_label(i18n::t("mon_gpu_idle"));
        } else if stats.gpu_temp <= 0 || g_avg <= 0 {
            gpu_panel.temp_label.set_label("──");
        } else {
            gpu_panel.temp_label.set_label(&format!("{}°C", g_avg));
        }
        gpu_panel
            .load_bar
            .set_fraction(stats.gpu_load.clamp(0.0, 1.0));
        gpu_panel
            .load_val
            .set_label(&format!("{}%", (stats.gpu_load * 100.0).round() as i32));
        gpu_panel.freq_val.set_label(&format_gpu_freq(&stats));
        gpu_panel.pwr_val.set_label(&format_gpu_power(&stats));
        let f2 = if stats.fan2_rpm > 0 {
            stats.fan2_rpm
        } else {
            stats.fan_rpm
        };
        gpu_panel
            .fan_val
            .set_label(&format!("{} {}", f2, i18n::t("mon_rpm")));
        if gpu_throttled {
            gpu_panel
                .status_badge
                .set_label(i18n::t("throttle_warning"));
            gpu_panel.status_badge.set_css_classes(&["badge-warn"]);
            gpu_panel.status_badge.set_visible(true);
        } else if stats.gpu_sample_state == GpuSampleState::Suspended
            || (stats.gpu_pwr < 0.0 && stats.gpu_pwr > -1.5)
        {
            gpu_panel
                .status_badge
                .set_label(i18n::t("mon_gpu_suspended"));
            gpu_panel.status_badge.set_css_classes(&["badge-neutral"]);
            gpu_panel.status_badge.set_visible(true);
        } else {
            gpu_panel.status_badge.set_visible(false);
        }

        // Update 60s ring buffers
        push_history_sample(
            &cpu_history,
            HistorySample {
                power: stats.cpu_pwr.max(0.0),
                temp: c_avg.max(0) as f64,
                load_pct: (stats.cpu_load * 100.0).clamp(0.0, 100.0),
                throttled: cpu_throttled,
            },
            &cpu_panel.drawing_area,
        );
        push_history_sample(
            &gpu_history,
            HistorySample {
                power: if stats.gpu_pwr < 0.0 {
                    0.0
                } else {
                    stats.gpu_pwr
                },
                temp: g_avg.max(0) as f64,
                load_pct: (stats.gpu_load * 100.0).clamp(0.0, 100.0),
                throttled: gpu_throttled,
            },
            &gpu_panel.drawing_area,
        );

        // Memory
        let ram_pct = (stats.ram_frac * 100.0).round() as i32;
        ram_bar.set_fraction(stats.ram_frac.clamp(0.0, 1.0));
        ram_val.set_label(&format!(
            "{:.1} / {:.1} GB  ({}%)",
            stats.ram_used_gb, stats.ram_total_gb, ram_pct
        ));

        // Drives
        update_drive_rows(&drive_rows, legacy, &stats);

        update_network_panel(&net, stats.network.as_ref());

        // Battery panel
        if let Some(ref bat) = stats.battery {
            bat_panel.set_visible(true);
            bat_charge_lbl.set_label(&format!("{}%", bat.charge_pct));
            bat_bar.set_fraction((bat.charge_pct as f64 / 100.0).clamp(0.0, 1.0));
            if bat.charge_pct < 20 {
                bat_bar.remove_css_class("os-prog-bat");
                bat_bar.add_css_class("os-prog-bat-low");
            } else {
                bat_bar.remove_css_class("os-prog-bat-low");
                bat_bar.add_css_class("os-prog-bat");
            }

            bat_status_pill.set_label(format_battery_status_short(bat.status));
            let badge_cls = match bat.status {
                omen_types::BatteryStatus::Charging | omen_types::BatteryStatus::Full => "badge-ok",
                omen_types::BatteryStatus::Discharging if bat.charge_pct < 20 => "badge-err",
                omen_types::BatteryStatus::Discharging => "badge-warn",
                _ => "badge-neutral",
            };
            bat_status_pill.set_css_classes(&[badge_cls]);

            match (bat.energy_now_wh, bat.energy_full_wh) {
                (Some(now), Some(full)) => {
                    bat_wh_lbl.set_label(&format!("{:.1} / {:.1} Wh", now, full))
                }
                _ => bat_wh_lbl.set_label(""),
            }

            if let Some(h) = bat.health_pct {
                let cap = match (bat.energy_full_wh, bat.energy_design_wh) {
                    (Some(f), Some(d)) => format!(" ({:.1} / {:.1} Wh)", f, d),
                    _ => String::new(),
                };
                bat_health_val.set_label(&format!("{:.1}%{}", h, cap));
            } else {
                bat_health_val.set_label("──");
            }

            if let Some(cycles) = bat.cycle_count {
                bat_cycles_val.set_label(&cycles.to_string());
            } else {
                bat_cycles_val.set_label("──");
            }

            let pwr_str = if bat.power_w > 0.0 {
                format!("{:.1} W", bat.power_w)
            } else {
                "0.0 W".to_string()
            };
            let volt_str = bat
                .voltage_v
                .map(|v| format!(" · {:.2} V", v))
                .unwrap_or_default();
            bat_power_val.set_label(&format!("{}{}", pwr_str, volt_str));
            bat_time_val.set_label(format_battery_time(bat).as_deref().unwrap_or("──"));

            let src_base = if bat.ac_online {
                i18n::t("mon_ac_adapter")
            } else {
                i18n::t("mon_on_battery")
            };
            if let Some(lim) = bat.charge_limit_pct {
                bat_src_val.set_label(&format!(
                    "{} ({}: {}%)",
                    src_base,
                    i18n::t("mon_charge_limit"),
                    lim
                ));
            } else {
                bat_src_val.set_label(src_base);
            }
        } else {
            bat_panel.set_visible(false);
        }
    });

    page
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(state: GpuSampleState, pwr: f64, freq: Option<f64>) -> SystemStats {
        SystemStats {
            gpu_sample_state: state,
            gpu_pwr: pwr,
            gpu_freq_mhz: freq,
            ..Default::default()
        }
    }

    #[test]
    fn gpu_freq_shows_clock_when_sampled() {
        let s = stats(GpuSampleState::Active, 45.0, Some(1395.4));
        assert_eq!(format_gpu_freq(&s), "1395 MHz");
    }

    #[test]
    fn gpu_freq_shows_idle_text_when_not_sampled() {
        for s in [
            stats(GpuSampleState::Suspended, -1.0, None),
            stats(GpuSampleState::Deferred, -2.0, None),
            stats(GpuSampleState::Unknown, -1.0, None),
        ] {
            assert_eq!(format_gpu_freq(&s), i18n::t("mon_gpu_idle"));
        }
    }

    #[test]
    fn gpu_freq_shows_dashes_without_a_reading() {
        // Active but no clock (e.g. amdgpu/i915 hwmon path, older daemon).
        assert_eq!(
            format_gpu_freq(&stats(GpuSampleState::Active, 20.0, None)),
            "── MHz"
        );
        // A real sampling failure is not "idle".
        assert_eq!(
            format_gpu_freq(&stats(GpuSampleState::Unavailable, -1.0, None)),
            "── MHz"
        );
        // A zero clock is not a meaningful reading.
        assert_eq!(
            format_gpu_freq(&stats(GpuSampleState::Active, 20.0, Some(0.0))),
            "── MHz"
        );
    }
    /// A dGPU kept awake by an external display is sampled at near-zero load. It must show its
    /// temperature and power, not "Idle".
    #[test]
    fn sampled_low_load_gpu_is_not_idle() {
        let stats = SystemStats {
            gpu_sample_state: GpuSampleState::Active,
            gpu_temp: 46,
            gpu_pwr: 7.5,
            gpu_load: 0.0,
            ..Default::default()
        };
        assert!(!gpu_is_idle(&stats));
        assert_eq!(format_gpu_power(&stats), "7.5 W");
    }

    #[test]
    fn deferred_and_suspended_gpu_are_idle() {
        for state in [GpuSampleState::Deferred, GpuSampleState::Suspended] {
            let stats = SystemStats {
                gpu_sample_state: state,
                gpu_pwr: -2.0,
                ..Default::default()
            };
            assert!(gpu_is_idle(&stats));
        }
    }
}
