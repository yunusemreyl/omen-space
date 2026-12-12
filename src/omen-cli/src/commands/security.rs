use anyhow::Result;
use clap::Subcommand;
use crossterm::style::Stylize;
use omen_types::{
    AlertsStatus, HistoryEntry, PrivacyStatus, SecurityLevel, SecurityProxy, SecurityStatus,
};

#[derive(Subcommand, Debug, Clone)]
pub enum SecurityCommand {
    /// Secure Boot, module signing, TPM, lockdown, CPU mitigations, BIOS,
    /// firmware updates, disk encryption and firewall (read-only)
    Status {
        /// Also check for firmware updates through fwupd (slower)
        #[arg(long)]
        online: bool,
        /// Print the raw JSON
        #[arg(long)]
        json: bool,
    },
    /// Recent changes to hardware settings: what, when, by which program,
    /// and whether it was allowed
    History {
        /// How many entries (newest first)
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: u32,
        /// Print the raw JSON
        #[arg(long)]
        json: bool,
    },
    /// Built-in camera: turn it off at the USB level (no app can use it), back
    /// on (asks for the admin password), or show its state and who uses it
    Camera {
        #[arg(value_parser = ["on", "off", "status"], default_value = "status")]
        action: String,
    },
    /// Alerts for new USB devices and programs that start accepting network
    /// connections: show them, or turn them on / off
    Alerts {
        /// on / off for USB device alerts
        #[arg(long, value_parser = ["on", "off"])]
        usb: Option<String>,
        /// on / off for listening-port alerts
        #[arg(long, value_parser = ["on", "off"])]
        listening: Option<String>,
    },
}

pub fn alerts_text(st: &AlertsStatus) -> String {
    let onoff = |b: bool| if b { "on" } else { "off" };
    let mut out = format!(
        "USB device alerts: {}\nListening-port alerts: {}\n",
        onoff(st.usb),
        onoff(st.listening)
    );
    if let Some(g) = &st.usbguard {
        out.push_str(&format!("USBGuard: {g}\n"));
    }
    for a in st.recent.iter().take(10) {
        out.push_str(&format!(
            "{} {}{}: {}\n",
            local_time(a.time),
            if a.warning { "! " } else { "" },
            a.title,
            a.body
        ));
    }
    out
}

pub fn camera_text(st: &PrivacyStatus) -> String {
    if !st.camera_present {
        return "Camera: no built-in camera found".to_string();
    }
    let state = if !st.camera_enabled {
        "off (no app can use it)".to_string()
    } else if st.camera_users.is_empty() {
        "on, not in use".to_string()
    } else {
        format!("on, in use by {}", st.camera_users.join(", "))
    };
    format!("Camera ({}): {state}", st.camera_name)
}

/// Local time "YYYY-MM-DD HH:MM:SS".
fn local_time(t: u64) -> String {
    chrono::DateTime::from_timestamp(t as i64, 0)
        .map(|d| {
            d.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| t.to_string())
}

/// One history line, without colours.
pub fn history_line(e: &HistoryEntry, time: &str) -> String {
    let who = match (e.process.is_empty(), e.user.is_empty()) {
        (false, false) => format!("{} ({})", e.process, e.user),
        (false, true) => e.process.clone(),
        (true, false) => e.user.clone(),
        _ => e.uid.map(|u| format!("uid {u}")).unwrap_or_default(),
    };
    let count = if e.count > 1 {
        format!(" ×{}", e.count)
    } else {
        String::new()
    };
    let mut line = format!("{time}  {:<8} {}{count}  by {who}", e.outcome, e.action);
    if !e.args.is_empty() {
        line.push_str(&format!("\n      {}", e.args));
    }
    line
}

fn title(id: &str) -> &str {
    match id {
        "authorization" => "Authorization",
        "secure_boot" => "Secure Boot",
        "module_signing" => "OMEN Space modules",
        "tpm" => "TPM",
        "lockdown" => "Kernel lockdown",
        "cpu_vulnerabilities" => "CPU vulnerabilities",
        "bios" => "BIOS",
        "firmware" => "Firmware updates",
        "disk_encryption" => "Disk encryption",
        "firewall" => "Firewall",
        "undervolt" => "Undervolt protection",
        other => other,
    }
}

fn mark(level: SecurityLevel) -> String {
    match level {
        SecurityLevel::Ok => "✓".green().bold().to_string(),
        SecurityLevel::Info => "i".blue().bold().to_string(),
        SecurityLevel::Warn => "!".yellow().bold().to_string(),
        SecurityLevel::Bad => "✗".red().bold().to_string(),
        SecurityLevel::Unknown => "?".dark_grey().bold().to_string(),
    }
}

/// Plain-text report (no colours), for tests and piping.
pub fn render(st: &SecurityStatus, mark: impl Fn(SecurityLevel) -> String) -> String {
    let mut out = String::new();
    for c in &st.checks {
        let value = if c.value.is_empty() {
            "unknown"
        } else {
            &c.value
        };
        out.push_str(&format!(
            "{} {:<22} {}\n",
            mark(c.level),
            title(&c.id),
            value
        ));
        if matches!(c.level, SecurityLevel::Warn | SecurityLevel::Bad) {
            for d in &c.details {
                out.push_str(&format!("    {d}\n"));
            }
        }
    }
    let review = st
        .checks
        .iter()
        .filter(|c| matches!(c.level, SecurityLevel::Warn | SecurityLevel::Bad))
        .count();
    if review == 0 {
        out.push_str("\nAll good.\n");
    } else {
        out.push_str(&format!(
            "\n{review} to review. The Security tab in OMEN Space explains how to fix each one.\n"
        ));
    }
    out
}

pub async fn handle(cmd: &SecurityCommand, conn: &zbus::Connection) -> Result<()> {
    match cmd {
        SecurityCommand::Status { online, json } => {
            let proxy = SecurityProxy::new(conn).await?;
            let raw = if *online {
                proxy.check_online().await?
            } else {
                proxy.get_status().await?
            };
            if *json {
                println!("{raw}");
                return Ok(());
            }
            let st: SecurityStatus = serde_json::from_str(&raw)?;
            println!("{}", "=== Security status ===".cyan().bold());
            print!("{}", render(&st, mark));
            if !online && st.online_checked_at == 0 {
                println!("Firmware updates not checked yet: run with --online.");
            }
        }
        SecurityCommand::Camera { action } => {
            let proxy = SecurityProxy::new(conn).await?;
            let raw = match action.as_str() {
                "on" => proxy.set_camera_enabled(true).await?,
                "off" => proxy.set_camera_enabled(false).await?,
                _ => proxy.get_privacy().await?,
            };
            let st: PrivacyStatus = serde_json::from_str(&raw)?;
            println!("{}", camera_text(&st));
        }
        SecurityCommand::Alerts { usb, listening } => {
            let proxy = SecurityProxy::new(conn).await?;
            let mut st: AlertsStatus = serde_json::from_str(&proxy.get_alerts().await?)?;
            if usb.is_some() || listening.is_some() {
                let u = usb.as_deref().map_or(st.usb, |v| v == "on");
                let l = listening.as_deref().map_or(st.listening, |v| v == "on");
                st = serde_json::from_str(&proxy.set_alerts(u, l).await?)?;
            }
            print!("{}", alerts_text(&st));
        }
        SecurityCommand::History { limit, json } => {
            let proxy = SecurityProxy::new(conn).await?;
            let raw = proxy.get_history(*limit).await?;
            if *json {
                println!("{raw}");
                return Ok(());
            }
            let entries: Vec<HistoryEntry> = serde_json::from_str(&raw)?;
            println!("{}", "=== Change history (newest first) ===".cyan().bold());
            if entries.is_empty() {
                println!("No changes recorded yet.");
            }
            for e in &entries {
                let line = history_line(e, &local_time(e.time));
                if e.outcome.starts_with("denied") {
                    println!("{}", line.red());
                } else {
                    println!("{line}");
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use omen_types::SecurityCheck;

    #[test]
    fn camera_lines() {
        let mut st = PrivacyStatus {
            camera_present: true,
            camera_enabled: true,
            camera_name: "HP Wide Vision HD Camera".into(),
            camera_users: vec![],
        };
        assert_eq!(
            camera_text(&st),
            "Camera (HP Wide Vision HD Camera): on, not in use"
        );
        st.camera_users = vec!["zoom".into()];
        assert!(camera_text(&st).ends_with("in use by zoom"));
        st.camera_enabled = false;
        assert!(camera_text(&st).contains("off"));
    }

    #[test]
    fn history_lines() {
        let e = HistoryEntry {
            action: "change CPU voltage offsets".into(),
            args: "plane=\"cache\" offset_mv=-50".into(),
            process: "omen-cli".into(),
            user: "alice".into(),
            outcome: "allowed".into(),
            count: 2,
            ..Default::default()
        };
        let l = history_line(&e, "T");
        assert!(l.starts_with("T  allowed  change CPU voltage offsets ×2  by omen-cli (alice)"));
        assert!(l.ends_with("plane=\"cache\" offset_mv=-50"));
    }

    #[test]
    fn report_lists_rows_and_details_to_review() {
        let st = SecurityStatus {
            checks: vec![
                SecurityCheck {
                    id: "tpm".into(),
                    level: SecurityLevel::Ok,
                    value: "TPM 2.0".into(),
                    details: vec![],
                },
                SecurityCheck {
                    id: "disk_encryption".into(),
                    level: SecurityLevel::Warn,
                    value: "Not encrypted".into(),
                    details: vec!["/dev/nvme0n1p2".into()],
                },
            ],
            online_checked_at: 0,
        };
        let out = render(&st, |l| format!("{l:?}"));
        assert!(out.contains("Ok TPM"));
        assert!(out.contains("Warn Disk encryption"));
        assert!(out.contains("    /dev/nvme0n1p2"));
        assert!(out.contains("1 to review"));
    }
}
