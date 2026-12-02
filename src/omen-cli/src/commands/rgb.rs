use anyhow::Result;
use clap::Subcommand;
use comfy_table::Table;
use omen_types::RgbProxy;
use zbus::Connection;

#[derive(Subcommand, Debug, Clone)]
pub enum RgbCommand {
    /// Set RGB animation mode and speed
    SetMode {
        /// Mode name (static, breathing, cycle, wave, rain, audio, etc.)
        mode: String,
        /// Animation speed (1 to 100)
        speed: i32,
    },
    /// Set static color for a specific zone (0 to 7, or 8 for all zones)
    SetColor {
        /// Zone ID (0 to 7, or 8 for all)
        zone: i32,
        /// Hex color code (e.g. FF0000)
        hex: String,
    },
    /// Set keyboard power, brightness and effect direction.
    /// Options you leave out keep their current value.
    #[command(arg_required_else_help = true)]
    SetGlobal {
        /// Turn the keyboard backlight on or off (`--power` alone means on)
        #[arg(long, value_name = "on|off", num_args = 0..=1, default_missing_value = "on", value_parser = parse_on_off)]
        power: Option<bool>,
        /// Brightness, 0 to 100
        #[arg(long, value_parser = clap::value_parser!(u8).range(0..=100))]
        brightness: Option<u8>,
        /// Effect direction: ltr or rtl (also accepts right = ltr, left = rtl)
        #[arg(long, value_parser = parse_direction)]
        direction: Option<String>,
    },
    /// Get current RGB configuration and state
    Config,
    /// Start the HID Per-Key RGB Calibration Wizard
    Wizard,
}

pub async fn handle(cmd: &RgbCommand, conn: &Connection) -> Result<()> {
    let proxy = RgbProxy::new(conn).await?;

    match cmd {
        RgbCommand::SetMode { mode, speed } => {
            let res = proxy.set_mode(mode, *speed).await?;
            println!("Response: {}", res);
        }
        RgbCommand::SetColor { zone, hex } => {
            let res = proxy.set_color(*zone, hex).await?;
            println!("Response: {}", res);
        }
        RgbCommand::SetGlobal {
            power,
            brightness,
            direction,
        } => {
            let (p, b, d) =
                set_global_keeping(&proxy, *power, brightness.map(u32::from), direction.clone())
                    .await?;
            println!(
                "Keyboard: {} · brightness {}% · direction {}",
                if p { "on" } else { "off" },
                b,
                d
            );
        }
        RgbCommand::Config => {
            let res = proxy.get_state().await?;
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
        RgbCommand::Wizard => {
            let res = proxy.start_per_key_wizard().await?;
            println!("Wizard Started:\n{}", res);
            println!("Use daemon logs or check /tmp for further wizard instructions.");
        }
    }

    Ok(())
}

/// The keyboard's `power`, `brightness` and `direction` as reported by `GetState`.
#[derive(Debug, Clone, PartialEq)]
pub struct GlobalState {
    pub power: bool,
    pub brightness: u32,
    pub direction: String,
}

impl GlobalState {
    /// Read from a `GetState` JSON reply; missing fields fall back to the
    /// daemon's defaults (on, 100 %, ltr).
    pub fn from_state_json(json: &str) -> Self {
        let v: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
        Self {
            power: v["power"].as_bool().unwrap_or(true),
            brightness: v["brightness"].as_u64().map_or(100, |b| b.min(100) as u32),
            direction: v["direction"]
                .as_str()
                .filter(|d| matches!(*d, "ltr" | "rtl"))
                .unwrap_or("ltr")
                .to_string(),
        }
    }

    /// Apply the values the user gave; everything else keeps its current value.
    pub fn with(
        mut self,
        power: Option<bool>,
        brightness: Option<u32>,
        direction: Option<String>,
    ) -> Self {
        if let Some(p) = power {
            self.power = p;
        }
        if let Some(b) = brightness {
            self.brightness = b.min(100);
        }
        if let Some(d) = direction {
            self.direction = d;
        }
        self
    }
}

/// `SetGlobal` replaces power, brightness and direction together, so read the
/// current state first and only change what was asked for. Fails if the daemon
/// does not answer `OK`. Returns the values that were applied.
pub async fn set_global_keeping(
    proxy: &RgbProxy<'_>,
    power: Option<bool>,
    brightness: Option<u32>,
    direction: Option<String>,
) -> Result<(bool, u32, String)> {
    let current = GlobalState::from_state_json(&proxy.get_state().await?);
    let next = current.with(power, brightness, direction);
    let res = proxy
        .set_global(next.power, next.brightness as i32, &next.direction)
        .await?;
    if res.trim() != "OK" {
        anyhow::bail!("the daemon rejected the change: {}", res.trim());
    }
    Ok((next.power, next.brightness, next.direction))
}

fn parse_on_off(s: &str) -> std::result::Result<bool, String> {
    match s.to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "yes" => Ok(true),
        "off" | "false" | "0" | "no" => Ok(false),
        _ => Err(format!("expected on or off, got '{}'", s)),
    }
}

/// The daemon only accepts `ltr` / `rtl`; `right` / `left` are accepted as the
/// direction the effect moves in.
fn parse_direction(s: &str) -> std::result::Result<String, String> {
    match s.to_ascii_lowercase().as_str() {
        "ltr" | "right" | "left-to-right" => Ok("ltr".to_string()),
        "rtl" | "left" | "right-to-left" => Ok("rtl".to_string()),
        _ => Err(format!(
            "expected ltr or rtl (or right / left), got '{}'",
            s
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser, Debug)]
    struct Cli {
        #[command(subcommand)]
        cmd: RgbCommand,
    }

    fn parse(args: &[&str]) -> Result<RgbCommand, clap::Error> {
        let mut argv = vec!["omen-cli"];
        argv.extend_from_slice(args);
        Cli::try_parse_from(argv).map(|c| c.cmd)
    }

    fn global(args: &[&str]) -> (Option<bool>, Option<u8>, Option<String>) {
        let mut a = vec!["set-global"];
        a.extend_from_slice(args);
        match parse(&a).unwrap() {
            RgbCommand::SetGlobal {
                power,
                brightness,
                direction,
            } => (power, brightness, direction),
            other => panic!("unexpected {:?}", other),
        }
    }

    #[test]
    fn options_left_out_are_not_sent_as_off_or_right() {
        // Used to send power=false and direction="right" (rejected by the daemon).
        assert_eq!(global(&["--brightness", "50"]), (None, Some(50), None));
    }

    #[test]
    fn power_accepts_bare_flag_and_on_off() {
        assert_eq!(global(&["--power"]).0, Some(true));
        assert_eq!(global(&["--power", "off"]).0, Some(false));
        assert_eq!(global(&["--power=on"]).0, Some(true));
        assert!(parse(&["set-global", "--power", "maybe"]).is_err());
    }

    #[test]
    fn direction_maps_to_the_values_the_daemon_accepts() {
        assert_eq!(global(&["--direction", "right"]).2.as_deref(), Some("ltr"));
        assert_eq!(global(&["--direction", "LEFT"]).2.as_deref(), Some("rtl"));
        assert_eq!(global(&["--direction", "rtl"]).2.as_deref(), Some("rtl"));
        assert!(parse(&["set-global", "--direction", "up"]).is_err());
    }

    #[test]
    fn brightness_must_be_0_to_100() {
        assert_eq!(global(&["--brightness", "0"]).1, Some(0));
        assert!(parse(&["set-global", "--brightness", "101"]).is_err());
        assert!(parse(&["set-global", "--brightness", "-5"]).is_err());
    }

    #[test]
    fn set_global_without_options_shows_help() {
        assert!(parse(&["set-global"]).is_err());
    }

    #[test]
    fn current_state_is_kept_for_options_left_out() {
        let cur = GlobalState::from_state_json(
            r#"{"power":true,"brightness":40,"direction":"rtl","mode":"wave"}"#,
        );
        assert_eq!(
            cur.clone().with(None, Some(70), None),
            GlobalState {
                power: true,
                brightness: 70,
                direction: "rtl".into()
            }
        );
        assert_eq!(
            cur.with(Some(false), None, None),
            GlobalState {
                power: false,
                brightness: 40,
                direction: "rtl".into()
            }
        );
        // Unreadable or partial state falls back to the daemon defaults.
        assert_eq!(
            GlobalState::from_state_json("not json"),
            GlobalState {
                power: true,
                brightness: 100,
                direction: "ltr".into()
            }
        );
    }
}
