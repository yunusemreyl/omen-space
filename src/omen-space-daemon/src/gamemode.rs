//! Feral GameMode integration (#410).
//!
//! GameMode (`gamemoded`) lives on the desktop user's **session** bus, which a
//! root process cannot join (dbus-broker drops connections from a foreign uid).
//! So the daemon re-executes itself as that user with [`WATCH_ARG`]; that
//! unprivileged helper watches `com.feralinteractive.GameMode` and reports a tiny
//! line protocol on stdout (`available 0|1`, `count N`). The root side only parses
//! those lines and drives the existing App Profiles switching path
//! (`game_automation.rs`), so no new hardware-write path is added.

use serde::{Deserialize, Serialize};
use std::path::Path;

/// argv[1] that turns the daemon binary into the unprivileged GameMode watcher.
pub const WATCH_ARG: &str = "--gamemode-watch";

pub const CONFIG_PATH: &str = "/etc/omen-space/gamemode_trigger.json";

const GM_NAME: &str = "com.feralinteractive.GameMode";
const GM_PATH: &str = "/com/feralinteractive/GameMode";

// ── Persisted settings ─────────────────────────────────────────────────────────

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct GameModeConfig {
    /// Opt-in; nothing happens unless the user enables it.
    pub enabled: bool,
    /// Canonical power profile: `performance` | `balanced` | `power-saver`.
    pub power_profile: String,
    /// Canonical fan mode: `auto` | `max` | `custom`.
    pub fan_mode: String,
    /// Also switch while running on battery (off by default so it does not fight
    /// the AC/battery automation).
    pub allow_on_battery: bool,
}

impl Default for GameModeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            power_profile: "performance".to_string(),
            fan_mode: "auto".to_string(),
            allow_on_battery: false,
        }
    }
}

impl GameModeConfig {
    pub fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str::<Self>(&s).ok())
            .map(Self::sanitized)
            .unwrap_or_default()
    }

    /// Never trust a hand-edited (or imported) file with values the switchers reject.
    fn sanitized(mut self) -> Self {
        self.power_profile = canonical_power_profile(&self.power_profile)
            .unwrap_or("performance")
            .to_string();
        self.fan_mode = canonical_fan_mode(&self.fan_mode)
            .unwrap_or("auto")
            .to_string();
        self
    }

    /// Settings backup: parse an imported `gamemode_trigger.json` section.
    pub(crate) fn validate_backup_section(
        value: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let cfg: Self = serde_json::from_value(value).map_err(|e| e.to_string())?;
        serde_json::to_value(cfg.sanitized()).map_err(|e| e.to_string())
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(path, json).map_err(|e| format!("{}: {}", path.display(), e))
    }
}

/// Map user input to the profile names `PowerService::set_profile_internal`
/// understands. Note `normalize_profile` maps anything unknown (including "eco")
/// to balanced, so the trigger validates up front instead.
pub fn canonical_power_profile(raw: &str) -> Option<&'static str> {
    match raw.trim().to_lowercase().as_str() {
        "performance" => Some("performance"),
        "balanced" => Some("balanced"),
        "power-saver" | "eco" | "low-power" | "quiet" => Some("power-saver"),
        _ => None,
    }
}

/// Fan modes accepted by `FanService::apply_mode_internal` (lowercase only).
pub fn canonical_fan_mode(raw: &str) -> Option<&'static str> {
    match raw.trim().to_lowercase().as_str() {
        "auto" => Some("auto"),
        "max" => Some("max"),
        "custom" => Some("custom"),
        _ => None,
    }
}

// ── Helper ↔ daemon line protocol ─────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchEvent {
    /// Whether GameMode is installed (activatable) or currently running.
    Available(bool),
    /// Number of registered games (`ClientCount`).
    Count(u32),
}

pub fn parse_watch_line(line: &str) -> Option<WatchEvent> {
    let (key, value) = line.trim().split_once(' ')?;
    match key {
        "available" => match value {
            "0" => Some(WatchEvent::Available(false)),
            "1" => Some(WatchEvent::Available(true)),
            _ => None,
        },
        // ClientCount is an `i`; clamp a nonsensical negative value to 0.
        "count" => value
            .parse::<i64>()
            .ok()
            .map(|n| WatchEvent::Count(n.clamp(0, u32::MAX as i64) as u32)),
        _ => None,
    }
}

// ── Root side: find the desktop user and spawn the helper as them ─────────────

/// `(uid, gid, home)` for `user` from passwd-formatted text.
pub fn passwd_ids(passwd: &str, user: &str) -> Option<(u32, u32, String)> {
    passwd.lines().find_map(|line| {
        let f: Vec<&str> = line.split(':').collect();
        if f.len() < 6 || f[0] != user {
            return None;
        }
        Some((f[2].parse().ok()?, f[3].parse().ok()?, f[5].to_string()))
    })
}

pub struct SessionTarget {
    pub user: String,
    pub uid: u32,
    pub gid: u32,
    pub home: String,
    pub dbus_addr: String,
    pub xdg_runtime: String,
}

pub fn find_session_target() -> Option<SessionTarget> {
    let (user, dbus_addr, xdg_runtime) = crate::notifier::DesktopNotifier::active_session_bus()?;
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    let (uid, gid, home) = passwd_ids(&passwd, &user)?;
    // Never "drop" to root: the whole point is to run unprivileged.
    if uid == 0 || dbus_addr.is_empty() {
        return None;
    }
    Some(SessionTarget {
        user,
        uid,
        gid,
        home,
        dbus_addr,
        xdg_runtime,
    })
}

/// Spawn the watcher helper as the session user. `/proc/self/exe` keeps working
/// even after an update replaced the binary on disk.
pub fn spawn_watcher(target: &SessionTarget) -> std::io::Result<tokio::process::Child> {
    spawn_helper(target, WATCH_ARG)
}

/// Spawn this binary as the session user with `arg` (an unprivileged helper
/// mode), stdout piped, killed with the daemon.
pub fn spawn_helper(target: &SessionTarget, arg: &str) -> std::io::Result<tokio::process::Child> {
    let mut cmd = tokio::process::Command::new("/proc/self/exe");
    cmd.arg(arg)
        .env_clear()
        .env("DBUS_SESSION_BUS_ADDRESS", &target.dbus_addr)
        .env("HOME", &target.home)
        .env("USER", &target.user)
        .env("RUST_LOG", "warn")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true)
        // std drops supplementary groups (setgroups(0)) before setuid.
        .gid(target.gid)
        .uid(target.uid);
    if !target.xdg_runtime.is_empty() {
        cmd.env("XDG_RUNTIME_DIR", &target.xdg_runtime);
    }
    // SAFETY: prctl is async-signal-safe; it only asks the kernel to SIGTERM the
    // helper if the daemon dies, so a crashed daemon never leaves it behind.
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    cmd.spawn()
}

// ── Helper side (runs as the desktop user) ────────────────────────────────────

#[zbus::proxy(
    interface = "com.feralinteractive.GameMode",
    default_service = "com.feralinteractive.GameMode",
    default_path = "/com/feralinteractive/GameMode"
)]
trait GameMode {
    #[zbus(property)]
    fn client_count(&self) -> zbus::Result<i32>;
}

fn emit(line: &str) -> bool {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    writeln!(out, "{}", line).is_ok() && out.flush().is_ok()
}

/// Entry point for `omen-space-daemon --gamemode-watch`. Never activates
/// `gamemoded` itself: it only reads `ClientCount` while the service already runs.
pub async fn run_watcher() -> i32 {
    match watch().await {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("omen-space gamemode watcher: {}", e);
            1
        }
    }
}

async fn watch() -> zbus::Result<()> {
    use futures::StreamExt;
    use zbus::fdo::{DBusProxy, PropertiesProxy};
    use zbus::names::BusName;
    use zbus::proxy::CacheProperties;

    let conn = zbus::Connection::session().await?;
    let dbus = DBusProxy::new(&conn).await?;
    let name = BusName::try_from(GM_NAME)?;

    let installed = dbus
        .list_activatable_names()
        .await
        .map(|names| names.iter().any(|n| n.as_str() == GM_NAME))
        .unwrap_or(false);
    let mut running = dbus.name_has_owner(name.clone()).await.unwrap_or(false);
    if !emit(&format!("available {}", (installed || running) as u8)) {
        return Ok(());
    }

    let gm = GameModeProxy::builder(&conn)
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    let props = PropertiesProxy::builder(&conn)
        .destination(GM_NAME)?
        .path(GM_PATH)?
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    let mut changed = props.receive_properties_changed().await?;
    let mut owners = dbus
        .receive_name_owner_changed_with_args(&[(0, GM_NAME)])
        .await?;

    let initial = if running {
        gm.client_count().await.unwrap_or(0)
    } else {
        0
    };
    if !emit(&format!("count {}", initial)) {
        return Ok(());
    }

    loop {
        tokio::select! {
            sig = changed.next() => {
                let Some(sig) = sig else { break };
                let Ok(args) = sig.args() else { continue };
                if args.interface_name.as_str() != GM_NAME {
                    continue;
                }
                let count = match args.changed_properties.get("ClientCount") {
                    Some(v) => i32::try_from(v).ok(),
                    None if args.invalidated_properties.contains(&"ClientCount") => {
                        gm.client_count().await.ok()
                    }
                    None => None,
                };
                if let Some(n) = count {
                    if !emit(&format!("count {}", n)) {
                        break;
                    }
                }
            }
            sig = owners.next() => {
                let Some(sig) = sig else { break };
                let Ok(args) = sig.args() else { continue };
                let now_running = args.new_owner.is_some();
                if now_running != running {
                    running = now_running;
                    // gamemoded exiting (or crashing) means no game holds it any more.
                    let n = if running { gm.client_count().await.unwrap_or(0) } else { 0 };
                    if !emit("available 1") || !emit(&format!("count {}", n)) {
                        break;
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_protocol_lines() {
        assert_eq!(
            parse_watch_line("available 1"),
            Some(WatchEvent::Available(true))
        );
        assert_eq!(
            parse_watch_line("available 0\n"),
            Some(WatchEvent::Available(false))
        );
        assert_eq!(parse_watch_line("count 2"), Some(WatchEvent::Count(2)));
        assert_eq!(parse_watch_line("count -1"), Some(WatchEvent::Count(0)));
        assert_eq!(parse_watch_line("count x"), None);
        assert_eq!(parse_watch_line("available 2"), None);
        assert_eq!(parse_watch_line("garbage"), None);
        assert_eq!(parse_watch_line(""), None);
    }

    #[test]
    fn canonicalizes_profile_and_fan_names() {
        assert_eq!(canonical_power_profile("Performance"), Some("performance"));
        assert_eq!(canonical_power_profile("Eco"), Some("power-saver"));
        assert_eq!(canonical_power_profile(" balanced "), Some("balanced"));
        assert_eq!(canonical_power_profile("turbo"), None);
        assert_eq!(canonical_fan_mode("Max"), Some("max"));
        assert_eq!(canonical_fan_mode("ec"), None);
        assert_eq!(canonical_fan_mode(""), None);
    }

    #[test]
    fn reads_uid_gid_home_from_passwd() {
        let passwd = "root:x:0:0::/root:/bin/bash\n\
                      alice:x:1000:1000:Alice:/home/alice:/usr/bin/fish\n\
                      broken:x:abc:1:::/bin/sh\n";
        assert_eq!(
            passwd_ids(passwd, "alice"),
            Some((1000, 1000, "/home/alice".to_string()))
        );
        assert_eq!(passwd_ids(passwd, "broken"), None);
        assert_eq!(passwd_ids(passwd, "bob"), None);
    }

    #[test]
    fn config_defaults_and_sanitizes_hand_edits() {
        let dir = std::env::temp_dir().join(format!("omen-gm-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gm.json");

        assert_eq!(GameModeConfig::load_from(&path), GameModeConfig::default());
        assert!(!GameModeConfig::default().enabled);

        std::fs::write(
            &path,
            r#"{"enabled":true,"power_profile":"Eco","fan_mode":"bogus"}"#,
        )
        .unwrap();
        let c = GameModeConfig::load_from(&path);
        assert!(c.enabled);
        assert_eq!(c.power_profile, "power-saver");
        assert_eq!(c.fan_mode, "auto");
        assert!(!c.allow_on_battery);

        c.save_to(&path).unwrap();
        assert_eq!(GameModeConfig::load_from(&path), c);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
