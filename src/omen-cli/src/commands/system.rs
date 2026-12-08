use anyhow::{bail, Context, Result};
use clap::Subcommand;
use omen_types::settings_backup as backup;
use omen_types::{PlatformProxy, SettingsProxy};
use std::path::PathBuf;
use zbus::Connection;

#[derive(Subcommand, Debug, Clone)]
pub enum SystemCommand {
    /// Get static hardware and system info
    Info,
    /// Apply hardware keyboard fixes
    FixKeyboard {
        #[arg(long)]
        prtsc: bool,
        #[arg(long)]
        f1: bool,
    },
    /// Set battery charge limit (50 to 100; 100 disables)
    BatteryCare { limit: u32 },
    /// Configure hysteretic battery charge limiter (50-95 stop, or 100 to disable)
    BatteryLimit {
        /// Stop charging percentage (50..=95, or 100 to disable)
        stop: u32,
        /// Resume charging percentage (20..stop)
        #[arg(long)]
        start: Option<u32>,
        /// Hold charge blocking across shutdown/reboot on WMI 0x2B boards
        #[arg(long, default_value_t = true)]
        off_hold: bool,
    },
    /// Toggle temporary one-shot full charge bypass (on/off)
    BatteryBypass {
        /// "on" or "off"
        mode: String,
    },
    /// Show live battery charge, health, and status
    Battery,
    /// "Reduce lag under load": CAKE traffic shaping on the active adapter
    LagReduction {
        /// status (default), on or off
        #[arg(value_parser = ["status", "on", "off"], default_value = "status")]
        action: String,
        /// Download bandwidth in Mbit/s (0 = do not shape downloads)
        #[arg(long)]
        down: Option<u32>,
        /// Upload bandwidth in Mbit/s (0 = do not shape uploads)
        #[arg(long)]
        up: Option<u32>,
    },
    /// Per-app network usage and limits: list (default), on or off
    Apps {
        #[arg(value_parser = ["status", "on", "off"], default_value = "status")]
        action: String,
    },
    /// Cap an app's bandwidth (Mbit/s; 0 = no cap; both 0 removes the limit)
    AppLimit {
        /// App ID as listed by `omen-cli system apps`
        app: String,
        #[arg(long, default_value_t = 0.0)]
        down: f64,
        #[arg(long, default_value_t = 0.0)]
        up: f64,
    },
    /// Prioritise network traffic of games started with `omen-cli game-run`
    GamePriority {
        /// status (default), on or off
        #[arg(value_parser = ["status", "on", "off"], default_value = "status")]
        action: String,
    },
    /// Dual Force: games (started with `omen-cli game-run`) over Ethernet, all other traffic over Wi-Fi
    DualForce {
        /// status (default), on or off
        #[arg(value_parser = ["status", "on", "off"], default_value = "status")]
        action: String,
    },
    /// Show network adapters (throughput, link) and latency to the gateway and internet
    Network {
        /// Seconds to sample before printing (latency pings start on request)
        #[arg(long, default_value_t = 5)]
        seconds: u64,
    },
    /// Run WMI hardware diagnostics suite
    Diagnostics,
    /// Generate a hardware triage bundle for bug reports
    TriageBundle,
    /// Run fan cleaning ritual
    CleanFans,
    /// Check for conflicting daemons
    CheckConflicts,
    /// Check for BIOS updates
    CheckBios,
    /// Check for Omen Space updates
    CheckUpdate,
    /// Apply Omen Space update
    ApplyUpdate,
    /// Clear page cache memory
    CleanMemory,
    /// Back up every OMEN Space setting to one file
    ExportSettings {
        /// Output file ("-" for stdout). Default: omen-space-settings-<board>-<date>.json
        file: Option<PathBuf>,
    },
    /// Restore settings from a backup file (the daemon restarts to apply them)
    ImportSettings {
        file: PathBuf,
        /// Keep this laptop's undervolt, TCC offset and power limits even when the
        /// backup comes from the same laptop and CPU
        #[arg(long)]
        no_tuning: bool,
        /// Do not restore the GUI preferences and fan/keyboard presets
        #[arg(long)]
        no_user: bool,
    },
}

pub async fn handle(cmd: &SystemCommand, conn: &Connection) -> Result<()> {
    let proxy = PlatformProxy::new(conn).await?;

    match cmd {
        SystemCommand::ExportSettings { file } => export_settings(conn, file.as_deref()).await?,
        SystemCommand::ImportSettings {
            file,
            no_tuning,
            no_user,
        } => import_settings(conn, file, !*no_tuning, !*no_user).await?,
        SystemCommand::Info => {
            let res = proxy.get_hardware_dump_json().await?;
            println!("{}", res);
        }
        SystemCommand::FixKeyboard { prtsc, f1 } => {
            let res = proxy.set_keyboard_fixes(*prtsc, *f1).await?;
            println!("Response: {}", res);
        }
        SystemCommand::BatteryCare { limit } => {
            let res = proxy.set_battery_care(*limit).await?;
            println!("Response: {}", res);
        }
        SystemCommand::BatteryLimit {
            stop,
            start,
            off_hold,
        } => {
            let enabled = *stop < 100;
            let s_stop = if enabled { (*stop).clamp(50, 95) } else { 100 };
            let s_start = start.unwrap_or_else(|| s_stop.saturating_sub(5).max(20));
            let res = proxy
                .set_battery_limit_config(enabled, s_stop, s_start, *off_hold)
                .await?;
            println!("Response: {}", res);
        }
        SystemCommand::BatteryBypass { mode } => {
            let enabled = matches!(
                mode.trim().to_ascii_lowercase().as_str(),
                "on" | "1" | "true" | "yes"
            );
            let res = proxy.set_battery_bypass(enabled).await?;
            println!("Response: {}", res);
        }
        SystemCommand::Network { seconds } => network(conn, *seconds).await?,
        SystemCommand::GamePriority { action } => game_priority(conn, action).await?,
        SystemCommand::DualForce { action } => dual_force(conn, action).await?,
        SystemCommand::Apps { action } => apps(conn, action).await?,
        SystemCommand::AppLimit { app, down, up } => app_limit(conn, app, *down, *up).await?,
        SystemCommand::LagReduction { action, down, up } => {
            lag_reduction(conn, action, *down, *up).await?
        }
        SystemCommand::Battery => {
            let sysmon = omen_types::SysMonProxy::new(conn).await?;
            let diag_str = sysmon.get_diagnostics().await?;
            let limit_json: serde_json::Value = match proxy.get_battery_limit_state().await {
                Ok(s) => serde_json::from_str(&s).unwrap_or(serde_json::Value::Null),
                Err(_) => serde_json::Value::Null,
            };
            let json: serde_json::Value =
                serde_json::from_str(&diag_str).unwrap_or(serde_json::Value::Null);
            if let Some(bat) = json.get("battery").filter(|b| !b.is_null()) {
                let name = bat["name"].as_str().unwrap_or("BAT0");
                println!("\x1b[1;36m=== Battery Telemetry ({}) ===\x1b[0m", name);
                let status_raw = bat["status"].as_str().unwrap_or("unknown");
                let (status_color, status_name) = match status_raw.to_lowercase().as_str() {
                    "charging" => ("\x1b[1;32m", "Charging"),
                    "discharging" => ("\x1b[1;33m", "Discharging"),
                    "not_charging" | "not charging" => ("\x1b[1;34m", "Not charging"),
                    "full" => ("\x1b[1;34m", "Full"),
                    _ => ("\x1b[1;37m", status_raw),
                };
                let ac_online = bat["ac_online"].as_bool().unwrap_or(false);
                println!(
                    "  \x1b[1mStatus:\x1b[0m         {}{}\x1b[0m (AC Online: {})",
                    status_color, status_name, ac_online
                );
                println!(
                    "  \x1b[1mCurrent Charge:\x1b[0m {}%",
                    bat["charge_pct"].as_u64().unwrap_or(0)
                );
                if let Some(h) = bat["health_pct"].as_f64() {
                    let health_color = if h >= 80.0 {
                        "\x1b[1;32m"
                    } else if h >= 60.0 {
                        "\x1b[1;33m"
                    } else {
                        "\x1b[1;31m"
                    };
                    println!(
                        "  \x1b[1mBattery Health:\x1b[0m {}{:.1}%\x1b[0m",
                        health_color, h
                    );
                }
                if let (Some(now), Some(full)) = (
                    bat["energy_now_wh"].as_f64(),
                    bat["energy_full_wh"].as_f64(),
                ) {
                    let des_str = bat["energy_design_wh"]
                        .as_f64()
                        .map(|d| format!(" / {:.2} Wh design", d))
                        .unwrap_or_default();
                    println!(
                        "  \x1b[1mCapacity:\x1b[0m       {:.2} / {:.2} Wh{}",
                        now, full, des_str
                    );
                }
                if let Some(cycles) = bat["cycle_count"].as_u64() {
                    println!("  \x1b[1mCycle Count:\x1b[0m    {}", cycles);
                }
                let power_w = bat["power_w"].as_f64().unwrap_or(0.0);
                if power_w > 0.0 {
                    println!("  \x1b[1mPower Rate:\x1b[0m     {:.2} W", power_w);
                }
                if let Some(t) = battery_time_text(bat) {
                    println!("  \x1b[1mTime:\x1b[0m           {}", t);
                }
                if let Some(v) = bat["voltage_v"].as_f64() {
                    println!("  \x1b[1mVoltage:\x1b[0m        {:.2} V", v);
                }
                if let Some(lim) = bat["charge_limit_pct"].as_u64() {
                    println!("  \x1b[1mCare Limit:\x1b[0m     {}%", lim);
                }
                if limit_json["supported"].as_bool().unwrap_or(false) {
                    let backend = limit_json["backend"].as_str().unwrap_or("unknown");
                    let enabled = limit_json["enabled"].as_bool().unwrap_or(false);
                    let stop = limit_json["stop"].as_u64().unwrap_or(100);
                    let start = limit_json["start"].as_u64().unwrap_or(75);
                    let state = limit_json["limiter_state"].as_str().unwrap_or("disabled");
                    let bypass = limit_json["bypass"].as_bool().unwrap_or(false);
                    let off_hold = if limit_json["off_hold_supported"].as_bool().unwrap_or(true) {
                        limit_json["off_hold"].as_bool().unwrap_or(true).to_string()
                    } else {
                        "unsupported".to_string()
                    };
                    let fw = limit_json["firmware_mode"].as_str().unwrap_or("");
                    if enabled {
                        println!(
                            "  \x1b[1mCharge Limiter:\x1b[0m {} ({}%..{}%, off_hold={}, bypass={}, backend={}{})",
                            state,
                            start,
                            stop,
                            off_hold,
                            bypass,
                            backend,
                            if fw.is_empty() { String::new() } else { format!(", fw={}", fw) }
                        );
                    } else {
                        println!("  \x1b[1mCharge Limiter:\x1b[0m off (backend={})", backend);
                    }
                }
            } else {
                println!("No battery detected (desktop system or battery not reporting).");
            }
        }
        SystemCommand::Diagnostics => {
            println!("Running WMI Diagnostics. This may take a few seconds...");
            let res = proxy.run_wmi_diagnostics().await?;
            println!("Report:\n{}", res);
        }
        SystemCommand::TriageBundle => {
            println!("Generating triage bundle...");
            let res = proxy.generate_triage_bundle().await?;
            println!("Archive path: {}", res);
        }
        SystemCommand::CleanFans => {
            println!("Starting fan cleaning routine. Fans will max out for a few seconds.");
            let res = proxy.run_fan_cleaning().await?;
            println!("Response: {}", res);
        }
        SystemCommand::CheckConflicts => {
            let res = proxy.check_conflicts().await?;
            println!("Conflicts:\n{}", res);
        }
        SystemCommand::CheckBios => {
            println!("Checking HP Catalog for BIOS updates...");
            let res = proxy.check_bios_update().await?;
            println!("BIOS Update Info:\n{}", res);
        }
        SystemCommand::CheckUpdate => {
            println!("Checking GitHub for Omen Space updates...");
            let res = proxy.check_app_update().await?;
            println!("Update Info:\n{}", res);
        }
        SystemCommand::ApplyUpdate => {
            println!("Applying Omen Space update...");
            let res = proxy.apply_app_update().await?;
            println!("Response:\n{}", res);
        }
        SystemCommand::CleanMemory => {
            let res = proxy.clean_memory().await?;
            println!("Response: {}", res);
        }
    }

    Ok(())
}

async fn export_settings(conn: &Connection, file: Option<&std::path::Path>) -> Result<()> {
    let settings = SettingsProxy::new(conn).await?;
    let text = settings
        .export_settings()
        .await
        .context("the daemon could not export its settings")?;
    let mut bundle: serde_json::Value =
        serde_json::from_str(&text).context("the daemon returned an invalid backup")?;
    if let Some(dir) = backup::user_config_dir() {
        backup::add_user_settings(&mut bundle, &dir);
    }
    let out = serde_json::to_string_pretty(&bundle)?;

    if file.is_some_and(|f| f.as_os_str() == "-") {
        println!("{}", out);
        return Ok(());
    }
    let path = file
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(backup::default_file_name(&bundle)));
    std::fs::write(&path, out).with_context(|| format!("could not write {}", path.display()))?;
    let (_, summary) =
        backup::summarize(&serde_json::to_string(&bundle)?).map_err(anyhow::Error::msg)?;
    println!("Settings saved to {}", path.display());
    println!("  includes: {}", summary.sections.join(", "));
    for note in bundle["notes"].as_array().into_iter().flatten() {
        println!("  note: {}", note.as_str().unwrap_or_default());
    }
    Ok(())
}

async fn import_settings(
    conn: &Connection,
    file: &std::path::Path,
    include_tuning: bool,
    include_user: bool,
) -> Result<()> {
    let text = std::fs::read_to_string(file)
        .with_context(|| format!("could not read {}", file.display()))?;
    let (bundle, summary) =
        backup::summarize(&text).map_err(|e| anyhow::anyhow!("{}: {}", file.display(), e))?;
    println!(
        "Importing settings from {} ({}), OMEN Space {}{}",
        if summary.product.is_empty() {
            "an unknown laptop"
        } else {
            &summary.product
        },
        if summary.board_id.is_empty() {
            "?"
        } else {
            &summary.board_id
        },
        if summary.app_version.is_empty() {
            "?"
        } else {
            &summary.app_version
        },
        if summary.created.is_empty() {
            String::new()
        } else {
            format!(", saved {}", summary.created)
        },
    );

    let settings = SettingsProxy::new(conn).await?;
    let report = match settings.import_settings(&text, include_tuning).await {
        Ok(r) => r,
        Err(zbus::Error::MethodError(_, Some(msg), _)) => bail!("import refused: {}", msg),
        Err(e) => return Err(e).context("the daemon could not import the settings"),
    };
    let report: serde_json::Value = serde_json::from_str(&report).unwrap_or_default();

    let names = |v: &serde_json::Value| -> Vec<String> {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect()
    };
    println!("  restored: {}", names(&report["imported"]).join(", "));
    for s in report["skipped"].as_array().into_iter().flatten() {
        println!(
            "  skipped {}: {}",
            s["section"].as_str().unwrap_or("?"),
            s["reason"].as_str().unwrap_or("")
        );
    }

    if include_user {
        match backup::user_config_dir().map(|dir| backup::restore_user_settings(&bundle, &dir)) {
            Some(Ok(keys)) if !keys.is_empty() => {
                println!(
                    "  restored for this user: {} (reopen OMEN Space to see them)",
                    keys.join(", ")
                );
            }
            Some(Err(e)) => println!("  could not restore the GUI preferences/presets: {}", e),
            _ => {}
        }
    }

    println!(
        "  previous settings saved in {}",
        report["backup"].as_str().unwrap_or("(unknown)")
    );
    if report["restarting"].as_bool().unwrap_or(false) {
        println!("The daemon is restarting to apply them.");
    } else {
        println!("Restart the daemon (omen-space-daemon) to apply them.");
    }
    Ok(())
}

/// "2 h 15 min left" / "45 min to full" / "1 h to 80%" from a `battery` JSON
/// object, or `None` when the daemon gives no estimate (or is older).
pub(crate) fn battery_time_text(bat: &serde_json::Value) -> Option<String> {
    let fmt = |m: u64| omen_types::format_minutes(m.min(u32::MAX as u64) as u32, "h", "min");
    if let Some(m) = bat["time_to_empty_min"].as_u64() {
        return Some(format!("{} left", fmt(m)));
    }
    let m = bat["time_to_full_min"].as_u64()?;
    Some(
        match bat["charge_limit_pct"].as_u64().filter(|&l| l < 100) {
            Some(lim) => format!("{} to {}%", fmt(m), lim),
            None => format!("{} to full", fmt(m)),
        },
    )
}

#[cfg(test)]
mod battery_time_tests {
    use super::battery_time_text;
    use serde_json::json;

    #[test]
    fn time_text_for_each_state() {
        assert_eq!(
            battery_time_text(&json!({"time_to_empty_min": 135})).as_deref(),
            Some("2 h 15 min left")
        );
        assert_eq!(
            battery_time_text(&json!({"time_to_full_min": 45})).as_deref(),
            Some("45 min to full")
        );
        assert_eq!(
            battery_time_text(&json!({"time_to_full_min": 60, "charge_limit_pct": 80})).as_deref(),
            Some("1 h to 80%")
        );
        // Older daemons send neither field.
        assert_eq!(battery_time_text(&json!({"charge_pct": 50})), None);
    }
}

/// `omen-cli system network`: start latency sampling, wait, then print the
/// daemon's network telemetry.
async fn network(conn: &zbus::Connection, seconds: u64) -> anyhow::Result<()> {
    let sysmon = omen_types::SysMonProxy::new(conn).await?;
    if sysmon.watch_network().await.is_err() {
        println!("(this daemon does not support network telemetry yet; update OMEN Space)");
        return Ok(());
    }
    // Prime the throughput counters, then sample after the wait.
    let _ = sysmon.get_diagnostics().await;
    let secs = seconds.clamp(2, 60);
    println!("Sampling for {} s...", secs);
    tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
    let stats: omen_types::SystemStats =
        serde_json::from_str(&sysmon.get_diagnostics().await?).unwrap_or_default();
    let Some(net) = stats.network else {
        println!("(this daemon does not report network telemetry yet; update OMEN Space)");
        return Ok(());
    };
    print!("{}", network_report(&net));
    Ok(())
}

pub(crate) fn network_report(net: &omen_types::NetworkTelemetry) -> String {
    use std::fmt::Write;
    let mut out = String::from("\x1b[1;36m=== Network ===\x1b[0m\n");
    if net.adapters.is_empty() {
        out.push_str("  No network adapters found\n");
    }
    for a in &net.adapters {
        let kind = match a.kind {
            omen_types::NetKind::Ethernet => "Ethernet",
            omen_types::NetKind::Wifi => "Wi-Fi",
            omen_types::NetKind::Other => "Other",
        };
        let _ = write!(
            out,
            "  \x1b[1m{}\x1b[0m ({}{}): ",
            a.name,
            kind,
            if a.default_route {
                ", default route"
            } else {
                ""
            }
        );
        if !a.connected {
            out.push_str("disconnected\n");
            continue;
        }
        let _ = write!(
            out,
            "down {}  up {}",
            omen_types::format_rate(a.rx_bps),
            omen_types::format_rate(a.tx_bps)
        );
        if let Some(s) = a.speed_mbps {
            let _ = write!(out, "  link {} Mb/s", s);
        }
        if let Some(d) = a.signal_dbm {
            let _ = write!(out, "  signal {} dBm", d);
        }
        out.push('\n');
    }
    for (label, p) in [("Gateway", &net.gateway), ("Internet", &net.internet)] {
        match p {
            Some(p) => {
                let last = p
                    .last_ms
                    .map(|m| format!("{:.1} ms", m))
                    .unwrap_or_else(|| "no reply".into());
                let _ = write!(out, "  \x1b[1m{}\x1b[0m ({}): {}", label, p.target, last);
                if let Some(a) = p.avg_ms {
                    let _ = write!(out, ", avg {:.1} ms", a);
                }
                if let Some(j) = p.jitter_ms {
                    let _ = write!(out, ", jitter {:.1} ms", j);
                }
                let _ = writeln!(out, ", {:.0}% loss over {} pings", p.loss_pct, p.samples);
            }
            None => {
                let _ = writeln!(out, "  \x1b[1m{}\x1b[0m: no data", label);
            }
        }
    }
    out
}

#[cfg(test)]
mod network_report_tests {
    use super::network_report;
    use omen_types::{NetAdapter, NetKind, NetworkTelemetry, PingStats};

    #[test]
    fn report_lists_adapters_and_latency() {
        let net = NetworkTelemetry {
            adapters: vec![
                NetAdapter {
                    name: "eno1".into(),
                    kind: NetKind::Ethernet,
                    connected: true,
                    speed_mbps: Some(1000),
                    default_route: true,
                    rx_bps: 2048.0,
                    tx_bps: 100.0,
                    ..Default::default()
                },
                NetAdapter {
                    name: "wlan0".into(),
                    kind: NetKind::Wifi,
                    ..Default::default()
                },
            ],
            gateway: Some(PingStats {
                target: "192.168.1.1".into(),
                last_ms: Some(0.6),
                avg_ms: Some(0.7),
                jitter_ms: Some(0.1),
                loss_pct: 0.0,
                samples: 3,
            }),
            internet: None,
        };
        let r = network_report(&net);
        assert!(r.contains("(Ethernet, default route): down 2.0 KB/s  up 100 B/s  link 1000 Mb/s"));
        assert!(r.contains("wlan0\x1b[0m (Wi-Fi): disconnected"));
        assert!(
            r.contains("(192.168.1.1): 0.6 ms, avg 0.7 ms, jitter 0.1 ms, 0% loss over 3 pings")
        );
        assert!(r.contains("Internet\x1b[0m: no data"));
    }
}

/// `omen-cli system lag-reduction [status|on|off] [--down N] [--up N]`.
async fn lag_reduction(
    conn: &zbus::Connection,
    action: &str,
    down: Option<u32>,
    up: Option<u32>,
) -> anyhow::Result<()> {
    let proxy = omen_types::NetworkProxy::new(conn).await?;
    let current: omen_types::ShapingStatus = match proxy.get_shaping().await {
        Ok(j) => serde_json::from_str(&j).unwrap_or_default(),
        Err(_) => {
            println!("(this daemon does not support lag reduction yet; update OMEN Space)");
            return Ok(());
        }
    };
    let status = if action == "status" {
        current
    } else {
        let enabled = action == "on";
        let res = proxy
            .set_shaping(
                enabled,
                down.unwrap_or(current.download_mbit),
                up.unwrap_or(current.upload_mbit),
            )
            .await;
        match res {
            Ok(j) => serde_json::from_str(&j).unwrap_or_default(),
            Err(zbus::Error::MethodError(_, Some(msg), _)) => {
                anyhow::bail!("refused: {}", msg)
            }
            Err(e) => return Err(e.into()),
        }
    };
    println!("{}", lag_reduction_text(&status));
    Ok(())
}

pub(crate) fn lag_reduction_text(st: &omen_types::ShapingStatus) -> String {
    let mut out = format!(
        "Lag reduction: {} (download {} Mbit/s, upload {} Mbit/s)",
        if st.enabled { "on" } else { "off" },
        st.download_mbit,
        st.upload_mbit
    );
    if !st.tools_available {
        out.push_str("\n  unavailable: install iproute2 (tc, ip)");
    } else if let Some(ref e) = st.error {
        out.push_str(&format!("\n  not applied: {}", e));
    } else if st.enabled && st.waiting_for_network {
        out.push_str("\n  waiting for a network connection");
    } else if let (true, Some(dev)) = (st.active, st.device.as_deref()) {
        out.push_str(&format!("\n  active on {}", dev));
    }
    out
}

#[cfg(test)]
mod lag_reduction_tests {
    use super::lag_reduction_text;
    use omen_types::ShapingStatus;

    #[test]
    fn status_lines() {
        let on = ShapingStatus {
            enabled: true,
            download_mbit: 300,
            upload_mbit: 30,
            active: true,
            device: Some("eno1".into()),
            tools_available: true,
            ..Default::default()
        };
        assert_eq!(
            lag_reduction_text(&on),
            "Lag reduction: on (download 300 Mbit/s, upload 30 Mbit/s)\n  active on eno1"
        );
        let err = ShapingStatus {
            enabled: true,
            error: Some("eno1 already has a custom root qdisc (htb); not replacing it".into()),
            tools_available: true,
            ..Default::default()
        };
        assert!(lag_reduction_text(&err).contains("not applied: eno1 already has"));
        let waiting = ShapingStatus {
            enabled: true,
            waiting_for_network: true,
            tools_available: true,
            ..Default::default()
        };
        assert!(lag_reduction_text(&waiting).ends_with("waiting for a network connection"));
    }
}

/// `omen-cli system dual-force [status|on|off]`.
async fn dual_force(conn: &zbus::Connection, action: &str) -> anyhow::Result<()> {
    let proxy = omen_types::NetworkProxy::new(conn).await?;
    let json = if action == "status" {
        proxy.get_shaping().await
    } else {
        proxy.set_dual_force(action == "on").await
    };
    let st: omen_types::ShapingStatus = match json {
        Ok(j) => serde_json::from_str(&j).unwrap_or_default(),
        Err(zbus::Error::MethodError(_, Some(msg), _)) => anyhow::bail!("refused: {}", msg),
        Err(_) => {
            println!("(this daemon does not support Dual Force yet; update OMEN Space)");
            return Ok(());
        }
    };
    println!("{}", dual_force_text(&st));
    Ok(())
}

pub(crate) fn dual_force_text(st: &omen_types::ShapingStatus) -> String {
    let mut out = format!("Dual Force: {}", if st.dual_force { "on" } else { "off" });
    if st.dual_force {
        match (&st.dual_error, &st.dual_wired, &st.dual_wireless) {
            (Some(e), _, _) => out.push_str(&format!("\n  not applied: {}", e)),
            (None, Some(w), Some(wl)) if st.dual_active => out.push_str(&format!(
                "\n  games via {}, other traffic via {} (IPv4)\n  games running: {}",
                w, wl, st.games_running
            )),
            _ => out.push_str("\n  not applied yet"),
        }
        out.push_str(&format!(
            "\n  Steam and GameMode games are detected automatically; start other games with: {}",
            omen_types::GAME_RUN_LAUNCH_OPTION
        ));
    }
    out
}

/// `omen-cli system game-priority [status|on|off]`.
async fn game_priority(conn: &zbus::Connection, action: &str) -> anyhow::Result<()> {
    let proxy = omen_types::NetworkProxy::new(conn).await?;
    let json = if action == "status" {
        proxy.get_shaping().await
    } else {
        proxy.set_game_priority(action == "on").await
    };
    let st: omen_types::ShapingStatus = match json {
        Ok(j) => serde_json::from_str(&j).unwrap_or_default(),
        Err(zbus::Error::MethodError(_, Some(msg), _)) => anyhow::bail!("refused: {}", msg),
        Err(_) => {
            println!("(this daemon does not support game priority yet; update OMEN Space)");
            return Ok(());
        }
    };
    println!("{}", game_priority_text(&st));
    Ok(())
}

pub(crate) fn game_priority_text(st: &omen_types::ShapingStatus) -> String {
    let mut out = format!(
        "Game priority: {}",
        if st.game_priority { "on" } else { "off" }
    );
    if st.game_priority {
        out.push_str(&format!(
            "\n  prioritised games running: {}",
            st.games_running
        ));
        if let Some(ref e) = st.game_error {
            out.push_str(&format!("\n  not applied: {}", e));
        }
        if !st.enabled {
            out.push_str("\n  note: turn on lag reduction too, or the marks have no effect");
        }
        out.push_str(&format!(
            "\n  Steam and GameMode games are detected automatically; start other games with: {}",
            omen_types::GAME_RUN_LAUNCH_OPTION
        ));
    }
    out
}

fn mbit_to_kbit(v: f64) -> anyhow::Result<u32> {
    if !(0.0..=100_000.0).contains(&v) {
        anyhow::bail!("bandwidth must be between 0 and 100000 Mbit/s");
    }
    Ok((v * 1000.0).round() as u32)
}

/// `omen-cli system apps [status|on|off]`.
async fn apps(conn: &zbus::Connection, action: &str) -> anyhow::Result<()> {
    let proxy = omen_types::NetworkProxy::new(conn).await?;
    if action != "status" {
        match proxy.set_app_monitor(action == "on").await {
            Ok(_) => {}
            Err(zbus::Error::MethodError(_, Some(msg), _)) => anyhow::bail!("refused: {}", msg),
            Err(_) => {
                println!("(this daemon does not support per-app usage yet; update OMEN Space)");
                return Ok(());
            }
        }
        println!("Per-app usage & limits: {}", action);
        if action == "off" {
            return Ok(());
        }
        // Give the daemon two counter samples.
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    }
    let st: omen_types::ShapingStatus = proxy
        .get_shaping()
        .await
        .ok()
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default();
    if !st.app_monitor {
        println!("Per-app usage & limits: off (turn on with `omen-cli system apps on`)");
        return Ok(());
    }
    let list: Vec<omen_types::AppUsage> =
        serde_json::from_str(&proxy.get_app_usage().await?).unwrap_or_default();
    print!("{}", apps_report(&list));
    Ok(())
}

pub(crate) fn apps_report(list: &[omen_types::AppUsage]) -> String {
    use std::fmt::Write;
    let mut out = String::from("\x1b[1;36m=== Per-app network usage ===\x1b[0m\n");
    if list.is_empty() {
        out.push_str("  no app is using the network yet\n");
    }
    for a in list {
        let rates = if a.running {
            format!(
                "down {:>11}  up {:>11}",
                omen_types::format_rate(a.rx_bps),
                omen_types::format_rate(a.tx_bps)
            )
        } else {
            "not running".to_string()
        };
        let _ = write!(out, "  {:<32} {}", a.app, rates);
        if a.download_kbit > 0 || a.upload_kbit > 0 {
            let _ = write!(
                out,
                "  [limit down {} up {}]",
                if a.download_kbit > 0 {
                    format!("{} kbit/s", a.download_kbit)
                } else {
                    "-".into()
                },
                if a.upload_kbit > 0 {
                    format!("{} kbit/s", a.upload_kbit)
                } else {
                    "-".into()
                }
            );
        }
        out.push('\n');
    }
    out
}

/// `omen-cli system app-limit <app> [--down Mbit] [--up Mbit]`.
async fn app_limit(conn: &zbus::Connection, app: &str, down: f64, up: f64) -> anyhow::Result<()> {
    let (d, u) = (mbit_to_kbit(down)?, mbit_to_kbit(up)?);
    let proxy = omen_types::NetworkProxy::new(conn).await?;
    let list: Vec<omen_types::AppUsage> = match proxy.set_app_limit(app, d, u).await {
        Ok(j) => serde_json::from_str(&j).unwrap_or_default(),
        Err(zbus::Error::MethodError(_, Some(msg), _)) => anyhow::bail!("refused: {}", msg),
        Err(e) => return Err(e.into()),
    };
    if d == 0 && u == 0 {
        println!("Removed the limit for {}", app);
    } else {
        println!(
            "Limit for {} saved (down {} kbit/s, up {} kbit/s; 0 = none)",
            app, d, u
        );
    }
    print!("{}", apps_report(&list));
    Ok(())
}

#[cfg(test)]
mod apps_tests {
    use super::{apps_report, mbit_to_kbit};

    #[test]
    fn report_and_units() {
        let list = vec![
            omen_types::AppUsage {
                app: "discord".into(),
                rx_bps: 2048.0,
                tx_bps: 0.0,
                running: true,
                download_kbit: 8000,
                upload_kbit: 0,
            },
            omen_types::AppUsage {
                app: "steam".into(),
                download_kbit: 50_000,
                ..Default::default()
            },
        ];
        let r = apps_report(&list);
        assert!(r.contains("discord"));
        assert!(r.contains("2.0 KB/s"));
        assert!(r.contains("[limit down 8000 kbit/s up -]"));
        assert!(r.contains("steam                            not running"));
        assert_eq!(mbit_to_kbit(1.5).unwrap(), 1500);
        assert!(mbit_to_kbit(-1.0).is_err());
    }
}
