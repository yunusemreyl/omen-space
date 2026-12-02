use anyhow::Result;
use clap::Subcommand;
use comfy_table::Table;
use omen_types::{AppProfilesProxy, MuxProxy, PowerProxy};
use zbus::Connection;

#[derive(Subcommand, Debug, Clone)]
pub enum PowerCommand {
    /// Set power profile (power-saver, balanced, performance)
    SetProfile { profile: String },
    /// Set CPU power limits PL1 & PL2 in Watts
    SetLimits {
        #[arg(long)]
        enabled: bool,
        #[arg(long)]
        pl1: i32,
        #[arg(long)]
        pl2: i32,
    },
    /// Apply CPU undervolt offset in mV (e.g. -50)
    Undervolt { mv: i32 },
    /// Set GPU Mux mode (hybrid, discrete, advanced, integrated)
    SetMux { mode: String },
    /// Enable or disable automatic AC/Battery Eco profile switching (on/off)
    AutoSwitch {
        #[arg(value_parser = ["on", "off", "true", "false"])]
        state: String,
    },
    /// Enable or disable two-way synchronization with system power management (PPD)
    SystemSync {
        #[arg(value_parser = ["on", "off", "true", "false"])]
        state: String,
    },
    /// Feral GameMode trigger: switch profile/fans while a game uses GameMode
    /// (e.g. `gamemode on --profile performance --fan auto`, or `gamemode status`)
    Gamemode {
        #[arg(value_parser = ["status", "on", "off"], default_value = "status")]
        state: String,
        /// Power profile while a game is running: performance, balanced, power-saver
        #[arg(long)]
        profile: Option<String>,
        /// Fan mode while a game is running: auto, max, custom
        #[arg(long)]
        fan: Option<String>,
        /// Also switch while on battery (on/off)
        #[arg(long, value_parser = ["on", "off", "true", "false"])]
        on_battery: Option<String>,
    },
    /// Get current power profile and limits
    Info,
}

fn print_gamemode_status(json: &str) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        println!("{}", json);
        return;
    };
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("?").to_string();
    let b = |k: &str| v.get(k).and_then(|x| x.as_bool()).unwrap_or(false);
    let onoff = |x: bool| if x { "on" } else { "off" };
    println!("GameMode trigger: {}", onoff(b("enabled")));
    println!(
        "  while gaming:   power={}  fan={}  on battery={}",
        s("power_profile"),
        s("fan_mode"),
        onoff(b("allow_on_battery"))
    );
    let games = v.get("client_count").and_then(|x| x.as_u64()).unwrap_or(0);
    let watcher = match s("watcher").as_str() {
        "watching" => format!("watching ({} game(s) using GameMode)", games),
        "not_installed" => "GameMode (gamemoded) is not installed".to_string(),
        "no_session" => "no desktop session found yet".to_string(),
        "disabled" => "idle (trigger is off)".to_string(),
        "starting" => "starting…".to_string(),
        other => other.to_string(),
    };
    println!("  status:         {}", watcher);
    if let Some(app) = v.get("app_profile_override").and_then(|x| x.as_str()) {
        println!(
            "  note:           App Profile '{}' has priority right now",
            app
        );
    }
}

pub async fn handle(cmd: &PowerCommand, conn: &Connection) -> Result<()> {
    let proxy = PowerProxy::new(conn).await?;

    match cmd {
        PowerCommand::SetProfile { profile } => match proxy.set_power_profile(profile).await {
            Ok(res) if res.starts_with("FAIL") => {
                eprintln!("Failed to set power profile '{}': {}", profile, res);
                std::process::exit(1);
            }
            Ok(res) => println!("Response: {}", res),
            Err(e) => {
                eprintln!("Failed to set power profile '{}': {}", profile, e);
                std::process::exit(1);
            }
        },
        PowerCommand::SetLimits { enabled, pl1, pl2 } => {
            let res = proxy.set_power_limits(*enabled, *pl1, *pl2).await?;
            if res.starts_with("FAIL") {
                eprintln!("{}", res);
                std::process::exit(1);
            }
            println!("Response: {}", res);
        }
        PowerCommand::Undervolt { mv } => {
            let res = proxy.set_undervolt(*mv).await?;
            println!("Response: {}", res);
        }
        PowerCommand::SetMux { mode } => {
            let mode_lower = mode.to_lowercase();
            if !matches!(
                mode_lower.as_str(),
                "hybrid" | "discrete" | "advanced" | "integrated"
            ) {
                eprintln!("{} {}", crate::i18n::t("mux_invalid"), mode);
                std::process::exit(1);
            }
            let mux_proxy = MuxProxy::new(conn).await?;
            let res = mux_proxy.set_gpu_mode(&mode_lower).await?;
            println!("Response: {}", res);
        }
        PowerCommand::AutoSwitch { state } => {
            let enabled = matches!(state.as_str(), "on" | "true");
            let res = proxy.set_ac_auto_switch(enabled).await?;
            println!("Response: {}", res);
        }
        PowerCommand::SystemSync { state } => {
            let enabled = matches!(state.as_str(), "on" | "true");
            let res = proxy.set_system_power_sync(enabled).await?;
            println!("Response: {}", res);
        }
        PowerCommand::Gamemode {
            state,
            profile,
            fan,
            on_battery,
        } => {
            let ap = AppProfilesProxy::new(conn).await?;
            let current = ap.get_game_mode_trigger().await?;
            if state == "status" && profile.is_none() && fan.is_none() && on_battery.is_none() {
                print_gamemode_status(&current);
                return Ok(());
            }
            let cur: serde_json::Value = serde_json::from_str(&current).unwrap_or_default();
            let enabled = match state.as_str() {
                "on" => true,
                "off" => false,
                _ => cur
                    .get("enabled")
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false),
            };
            let profile = profile.clone().unwrap_or_else(|| {
                cur.get("power_profile")
                    .and_then(|x| x.as_str())
                    .unwrap_or("performance")
                    .to_string()
            });
            let fan = fan.clone().unwrap_or_else(|| {
                cur.get("fan_mode")
                    .and_then(|x| x.as_str())
                    .unwrap_or("auto")
                    .to_string()
            });
            let on_battery = match on_battery.as_deref() {
                Some(v) => matches!(v, "on" | "true"),
                None => cur
                    .get("allow_on_battery")
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false),
            };
            if let Err(e) = ap
                .set_game_mode_trigger(enabled, &profile, &fan, on_battery)
                .await
            {
                eprintln!("Failed to configure the GameMode trigger: {}", e);
                std::process::exit(1);
            }
            print_gamemode_status(&ap.get_game_mode_trigger().await?);
        }
        PowerCommand::Info => {
            let res = proxy.get_power_profile().await?;
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(&res) {
                let mut table = Table::new();
                table.set_header(vec!["Key", "Value"]);

                if let Some(obj) = json.as_object() {
                    for (k, v) in obj {
                        table.add_row(vec![k, &v.to_string()]);
                    }
                }

                println!("{}", table);
            } else {
                println!("{}", res);
            }
        }
    }

    Ok(())
}
