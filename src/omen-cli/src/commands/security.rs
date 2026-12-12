use anyhow::Result;
use clap::Subcommand;
use crossterm::style::Stylize;
use omen_types::{SecurityLevel, SecurityProxy, SecurityStatus};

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
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use omen_types::SecurityCheck;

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
