//! Settings backup: export every daemon setting into one JSON bundle and import
//! it again, e.g. after a reinstall or on a second laptop.
//!
//! * Each section is validated against the owning module's own config type
//!   before anything is written. The loaders fall back to defaults on a parse
//!   error, so writing a bad file would silently reset that service.
//! * CPU tuning (undervolt, TCC offset, power limits, RyzenAdj) is only imported
//!   on the same board **and** CPU: values tuned for another chip can crash or
//!   throttle this one.
//! * Machine state (GPU MUX mode, RAPL baselines, build info) is never exported.
//! * Before importing, the current settings are saved to
//!   [`PRE_IMPORT_BACKUP`] so an import can be undone.
//! * Services read their files at startup, so the daemon restarts itself after
//!   writing them (systemd only; elsewhere the caller is told to restart it).

use log::{info, warn};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use zbus::interface;

pub const FORMAT: &str = "omen-space-settings";
pub const FORMAT_VERSION: u64 = 1;
/// Real bundles are a few KiB; refuse anything absurd before parsing it.
pub const MAX_BUNDLE_BYTES: usize = 1 << 20;
pub const PRE_IMPORT_BACKUP: &str = "/var/lib/omen-space-daemon/settings-before-import.json";
const SERVICE_UNIT: &str = "omen-space-daemon.service";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tuning {
    /// Safe on any machine.
    None,
    /// The whole section is CPU tuning.
    Whole,
    /// Only these fields are CPU tuning; the rest of the section is safe.
    Fields(&'static [&'static str]),
}

struct Section {
    key: &'static str,
    path: &'static str,
    tuning: Tuning,
    validate: fn(Value) -> Result<Value, String>,
    /// Base to merge a section's safe fields into when its tuning fields must be
    /// kept and no valid current file exists.
    default: Option<fn() -> Value>,
}

const POWER_TUNING_FIELDS: &[&str] = &[
    "undervolt_mv",
    "tcc_offset",
    "pl1_w",
    "pl2_w",
    "pl_enabled",
    "gpu_w",
];

const SECTIONS: &[Section] = &[
    Section {
        key: "power",
        path: "/etc/omen-space/power.json",
        tuning: Tuning::Fields(POWER_TUNING_FIELDS),
        validate: crate::power::PowerConfig::validate_backup_section,
        default: Some(crate::power::PowerConfig::default_backup_section),
    },
    Section {
        key: "fan",
        path: "/var/lib/omen-space-daemon/fan_config.json",
        tuning: Tuning::None,
        validate: crate::config::FanConfig::validate_backup_section,
        default: None,
    },
    Section {
        key: "rgb",
        path: "/etc/omen-space/rgb.json",
        tuning: Tuning::None,
        validate: crate::rgb::RgbConfig::validate_backup_section,
        default: None,
    },
    Section {
        key: "platform",
        path: "/etc/omen-space/platform.json",
        tuning: Tuning::None,
        validate: crate::platform::PlatformConfig::validate_backup_section,
        default: None,
    },
    Section {
        key: "app_profiles",
        path: "/etc/omen-space/app_profiles.json",
        tuning: Tuning::None,
        validate: crate::game_automation::validate_backup_section,
        default: None,
    },
    Section {
        key: "gamemode",
        path: "/etc/omen-space/gamemode_trigger.json",
        tuning: Tuning::None,
        validate: crate::gamemode::GameModeConfig::validate_backup_section,
        default: None,
    },
    Section {
        key: "network",
        path: crate::netshape::CONFIG_PATH,
        tuning: Tuning::None,
        validate: crate::netshape::validate_backup_section,
        default: None,
    },
    Section {
        key: "undervolt",
        path: "/etc/omen-space/undervolt.json",
        tuning: Tuning::Whole,
        validate: crate::undervolt::UndervoltConfig::validate_backup_section,
        default: None,
    },
    Section {
        key: "ryzen",
        path: "/etc/omen-space/ryzen.json",
        tuning: Tuning::Whole,
        validate: crate::ryzen::RyzenConfig::validate_backup_section,
        default: None,
    },
];

/// Map an absolute settings path under `root` ("/" in production, a temp dir in tests).
fn resolve(root: &Path, abs: &str) -> PathBuf {
    root.join(abs.trim_start_matches('/'))
}

/// Identity of the machine a bundle was made on, used to gate CPU tuning.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Machine {
    pub board_id: String,
    pub product: String,
    pub cpu: String,
}

impl Machine {
    pub fn detect() -> Self {
        let read = |p: &str| {
            std::fs::read_to_string(p)
                .map(|s| s.trim().to_string())
                .unwrap_or_default()
        };
        let cpu = std::fs::read_to_string("/proc/cpuinfo")
            .ok()
            .and_then(|text| {
                text.lines()
                    .find(|l| l.starts_with("model name"))
                    .and_then(|l| l.split_once(':'))
                    .map(|(_, v)| v.trim().to_string())
            })
            .unwrap_or_default();
        Self {
            board_id: read("/sys/class/dmi/id/board_name").to_uppercase(),
            product: read("/sys/class/dmi/id/product_name"),
            cpu,
        }
    }

    fn from_bundle(bundle: &Value) -> Self {
        let m = &bundle["machine"];
        let s = |k: &str| m[k].as_str().unwrap_or("").trim().to_string();
        Self {
            board_id: s("board_id").to_uppercase(),
            product: s("product"),
            cpu: s("cpu"),
        }
    }
}

/// An unconfirmed undervolt (`pending_confirmation`) is exactly what the crash
/// guard would discard on the next start, so never export it as a good value.
fn neutralise_unconfirmed_undervolt(v: &mut Value) {
    if v["pending_confirmation"].as_bool() != Some(true) {
        return;
    }
    if let Some(offsets) = v["offsets"].as_object_mut() {
        for mv in offsets.values_mut() {
            *mv = json!(0);
        }
    }
    v["pending_confirmation"] = json!(false);
}

/// Build a bundle from the settings files under `root`. Missing files are left
/// out; unreadable ones are listed in `notes`.
pub fn export_bundle(root: &Path, machine: &Machine, app_version: &str, now_unix: u64) -> Value {
    let mut settings = Map::new();
    let mut notes = Vec::new();
    for s in SECTIONS {
        let Ok(text) = std::fs::read_to_string(resolve(root, s.path)) else {
            continue;
        };
        match serde_json::from_str::<Value>(&text) {
            Ok(mut v) => {
                if s.key == "undervolt" {
                    neutralise_unconfirmed_undervolt(&mut v);
                }
                settings.insert(s.key.to_string(), v);
            }
            Err(e) => notes.push(format!(
                "{}: not exported, {} is not valid JSON ({})",
                s.key, s.path, e
            )),
        }
    }
    json!({
        "format": FORMAT,
        "version": FORMAT_VERSION,
        "app_version": app_version,
        "created_unix": now_unix,
        "machine": {
            "board_id": machine.board_id,
            "product": machine.product,
            "cpu": machine.cpu,
        },
        "settings": settings,
        "notes": notes,
    })
}

#[derive(Debug, Default)]
pub struct ImportPlan {
    /// Validated file contents, in [`SECTIONS`] order.
    pub writes: Vec<(PathBuf, String)>,
    pub imported: Vec<String>,
    pub skipped: Vec<(String, String)>,
    /// The imported power profile. Applied before restarting, because the power
    /// service adopts the live hardware profile at startup instead of the file's.
    pub power_profile: Option<String>,
    pub source: Machine,
}

/// Why CPU tuning must not be imported, or `None` if it may be.
fn tuning_block_reason(source: &Machine, here: &Machine, include_tuning: bool) -> Option<String> {
    if !include_tuning {
        return Some("CPU tuning was not requested".to_string());
    }
    if source.board_id.is_empty() || !source.board_id.eq_ignore_ascii_case(&here.board_id) {
        return Some(format!(
            "CPU tuning is only imported on the same laptop (file: board {}, this laptop: {})",
            if source.board_id.is_empty() {
                "unknown"
            } else {
                &source.board_id
            },
            here.board_id
        ));
    }
    if source.cpu.is_empty() || source.cpu != here.cpu {
        return Some(format!(
            "CPU tuning is only imported on the same CPU (file: {}, this laptop: {})",
            if source.cpu.is_empty() {
                "unknown"
            } else {
                &source.cpu
            },
            here.cpu
        ));
    }
    None
}

/// Validate a bundle and work out what to write. Writes nothing.
pub fn plan_import(
    bundle_text: &str,
    root: &Path,
    here: &Machine,
    include_tuning: bool,
) -> Result<ImportPlan, String> {
    if bundle_text.len() > MAX_BUNDLE_BYTES {
        return Err("the file is too large to be an OMEN Space settings backup".to_string());
    }
    let bundle: Value = serde_json::from_str(bundle_text)
        .map_err(|e| format!("the file is not valid JSON ({})", e))?;
    if bundle["format"].as_str() != Some(FORMAT) {
        return Err("the file is not an OMEN Space settings backup".to_string());
    }
    let version = bundle["version"].as_u64().unwrap_or(0);
    if version == 0 || version > FORMAT_VERSION {
        return Err(format!(
            "the backup uses format version {} but this OMEN Space understands up to {}; update OMEN Space first",
            version, FORMAT_VERSION
        ));
    }
    let settings = bundle["settings"]
        .as_object()
        .filter(|m| !m.is_empty())
        .ok_or_else(|| "the backup contains no settings".to_string())?;

    let source = Machine::from_bundle(&bundle);
    let tuning_block = tuning_block_reason(&source, here, include_tuning);
    let mut plan = ImportPlan {
        source,
        ..Default::default()
    };

    for (key, _) in settings {
        if !SECTIONS.iter().any(|s| s.key == key) {
            plan.skipped.push((
                key.clone(),
                "unknown section (made by a newer OMEN Space?)".to_string(),
            ));
        }
    }

    for s in SECTIONS {
        let Some(imported) = settings.get(s.key) else {
            continue;
        };
        let candidate = match (s.tuning, &tuning_block) {
            (Tuning::Whole, Some(reason)) => {
                plan.skipped.push((s.key.to_string(), reason.clone()));
                continue;
            }
            (Tuning::Fields(fields), Some(_)) => {
                // Keep this machine's tuning fields, take everything else from the file.
                let current = std::fs::read_to_string(resolve(root, s.path))
                    .ok()
                    .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                    .and_then(|v| (s.validate)(v).ok());
                let mut base = current
                    .or_else(|| s.default.map(|d| d()))
                    .unwrap_or_else(|| json!({}));
                match (base.as_object_mut(), imported.as_object()) {
                    (Some(base_obj), Some(imp_obj)) => {
                        for (k, v) in imp_obj {
                            if !fields.contains(&k.as_str()) {
                                base_obj.insert(k.clone(), v.clone());
                            }
                        }
                    }
                    _ => {
                        plan.skipped
                            .push((s.key.to_string(), "invalid: not a JSON object".to_string()));
                        continue;
                    }
                }
                base
            }
            _ => imported.clone(),
        };
        match (s.validate)(candidate) {
            Ok(valid) => {
                if s.key == "power" {
                    plan.power_profile = valid["power_profile"].as_str().map(str::to_string);
                }
                let text = serde_json::to_string_pretty(&valid).map_err(|e| e.to_string())?;
                plan.writes.push((resolve(root, s.path), text));
                plan.imported.push(s.key.to_string());
            }
            Err(e) => plan
                .skipped
                .push((s.key.to_string(), format!("invalid: {}", e))),
        }
    }

    if plan.writes.is_empty() {
        let reasons: Vec<String> = plan
            .skipped
            .iter()
            .map(|(k, r)| format!("{}: {}", k, r))
            .collect();
        return Err(format!("nothing to import ({})", reasons.join("; ")));
    }
    Ok(plan)
}

/// Write via a temporary file + rename so a crash never leaves a half-written
/// file (which the loaders would silently replace with defaults).
pub fn write_atomic(path: &Path, contents: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".import-tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, contents)?;
    std::fs::rename(&tmp, path)
}

pub fn apply_plan(plan: &ImportPlan) -> Result<(), String> {
    for (path, text) in &plan.writes {
        write_atomic(path, text)
            .map_err(|e| format!("could not write {}: {}", path.display(), e))?;
    }
    Ok(())
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ── D-Bus interface ─────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct SettingsService {
    power: crate::power::PowerService,
}

impl SettingsService {
    pub fn new(power: crate::power::PowerService) -> Self {
        Self { power }
    }
}

#[interface(name = "org.hp.omen.Settings")]
impl SettingsService {
    /// ExportSettings — the current settings as a JSON bundle.
    async fn export_settings(&self) -> String {
        tokio::task::spawn_blocking(|| {
            let bundle = export_bundle(
                Path::new("/"),
                &Machine::detect(),
                env!("CARGO_PKG_VERSION"),
                now_unix(),
            );
            serde_json::to_string_pretty(&bundle).unwrap_or_else(|_| "{}".to_string())
        })
        .await
        .unwrap_or_else(|_| "{}".to_string())
    }

    /// ImportSettings — validate and write a bundle, then restart the daemon so
    /// every service reloads it. Returns a JSON report; invalid bundles are
    /// rejected with `InvalidArgs` before anything is changed.
    async fn import_settings(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        bundle: String,
        include_tuning: bool,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Sensitive,
            "import settings",
            "ImportSettings",
            &format!("bundle={bundle:?} include_tuning={include_tuning:?}"),
        )
        .await?;
        self.import_settings_inner(bundle, include_tuning).await
    }

    async fn ping(&self) -> String {
        "pong".to_string()
    }
}

/// Bodies of the D-Bus methods above that check authorization (Security
/// step 2). The D-Bus methods call these after `authz::require`; daemon-
/// internal callers and tests call them directly.
impl SettingsService {
    pub(crate) async fn import_settings_inner(
        &self,
        bundle: String,
        include_tuning: bool,
    ) -> zbus::fdo::Result<String> {
        let plan = tokio::task::spawn_blocking(move || {
            plan_import(&bundle, Path::new("/"), &Machine::detect(), include_tuning)
        })
        .await
        .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?
        .map_err(zbus::fdo::Error::InvalidArgs)?;

        // Keep what we are about to replace, so the import can be undone.
        let backup = export_bundle(
            Path::new("/"),
            &Machine::detect(),
            env!("CARGO_PKG_VERSION"),
            now_unix(),
        );
        let backup_text = serde_json::to_string_pretty(&backup).unwrap_or_default();
        write_atomic(Path::new(PRE_IMPORT_BACKUP), &backup_text).map_err(|e| {
            zbus::fdo::Error::Failed(format!(
                "could not save the current settings to {} first: {}",
                PRE_IMPORT_BACKUP, e
            ))
        })?;

        let mut skipped = plan.skipped.clone();
        if let Some(profile) = &plan.power_profile {
            if let Err(e) = self.power.set_profile_result(profile, true).await {
                skipped.push((
                    "power profile".to_string(),
                    format!("saved, but could not be applied now: {}", e),
                ));
            }
        }

        apply_plan(&plan).map_err(zbus::fdo::Error::Failed)?;
        info!(
            "Settings import: wrote {:?} from {} ({}); skipped {:?}",
            plan.imported, plan.source.product, plan.source.board_id, skipped
        );

        // systemd sets INVOCATION_ID for services; elsewhere (OpenRC, a manual
        // run) restarting ourselves is not safe, so the caller is told to do it.
        let restarting = std::env::var_os("INVOCATION_ID").is_some();
        if restarting {
            tokio::spawn(async {
                // Let the D-Bus reply go out first.
                tokio::time::sleep(std::time::Duration::from_millis(750)).await;
                match tokio::process::Command::new("systemctl")
                    .args(["--no-block", "restart", SERVICE_UNIT])
                    .status()
                    .await
                {
                    Ok(s) if s.success() => info!("Settings import: restarting the daemon"),
                    Ok(s) => warn!("Settings import: systemctl restart exited with {}", s),
                    Err(e) => warn!("Settings import: could not run systemctl: {}", e),
                }
            });
        }

        let skipped_json: Vec<Value> = skipped
            .iter()
            .map(|(k, r)| json!({ "section": k, "reason": r }))
            .collect();
        Ok(json!({
            "imported": plan.imported,
            "skipped": skipped_json,
            "restarting": restarting,
            "backup": PRE_IMPORT_BACKUP,
            "source": {
                "board_id": plan.source.board_id,
                "product": plan.source.product,
                "cpu": plan.source.cpu,
            },
        })
        .to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "omen-settings-test-{}-{}",
            name,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn put(root: &Path, abs: &str, v: &Value) {
        let p = resolve(root, abs);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, serde_json::to_string_pretty(v).unwrap()).unwrap();
    }

    fn read(root: &Path, abs: &str) -> Value {
        serde_json::from_str(&std::fs::read_to_string(resolve(root, abs)).unwrap()).unwrap()
    }

    fn machine(board: &str, cpu: &str) -> Machine {
        Machine {
            board_id: board.into(),
            product: "OMEN Test".into(),
            cpu: cpu.into(),
        }
    }

    fn power(profile: &str, pl1: u32) -> Value {
        json!({
            "power_profile": profile, "app_profiles_enabled": false, "app_profiles": {},
            "undervolt_mv": 0, "tcc_offset": 0, "pl1_w": pl1, "pl2_w": pl1 + 30,
            "pl_enabled": true, "gpu_w": 0, "ac_auto_switch": true, "system_power_sync": true
        })
    }

    fn undervolt(core: i32, pending: bool) -> Value {
        json!({ "offsets": { "core": core, "gpu": 0, "cache": core, "uncore": 0, "analogio": 0 },
                "tcc_offset": 10, "pending_confirmation": pending })
    }

    fn fan(mode: &str) -> Value {
        json!({ "fan_mode": mode, "custom_curve": "[]", "thermal_protection_enabled": true })
    }

    /// Export from one tree and import into another, as on a second laptop.
    fn roundtrip(src: &Path, dst: &Path, from: &Machine, to: &Machine, tuning: bool) -> ImportPlan {
        let bundle = export_bundle(src, from, "2.6.2", 1);
        let plan = plan_import(&bundle.to_string(), dst, to, tuning).unwrap();
        apply_plan(&plan).unwrap();
        plan
    }

    #[test]
    fn same_machine_round_trip_restores_everything() {
        let (src, dst) = (tmp_root("same-src"), tmp_root("same-dst"));
        put(
            &src,
            "/etc/omen-space/power.json",
            &power("performance", 60),
        );
        put(
            &src,
            "/etc/omen-space/undervolt.json",
            &undervolt(-50, false),
        );
        put(
            &src,
            "/var/lib/omen-space-daemon/fan_config.json",
            &fan("max"),
        );
        put(
            &src,
            "/etc/omen-space/app_profiles.json",
            &json!([
                { "process_name": "game", "power_profile": "Eco", "fan_mode": "Max" }
            ]),
        );
        let m = machine("878A", "Intel i7");
        let plan = roundtrip(&src, &dst, &m, &m, true);

        assert_eq!(
            plan.imported,
            vec!["power", "fan", "app_profiles", "undervolt"]
        );
        assert!(plan.skipped.is_empty(), "{:?}", plan.skipped);
        assert_eq!(plan.power_profile.as_deref(), Some("performance"));
        assert_eq!(read(&dst, "/etc/omen-space/power.json")["pl1_w"], 60);
        assert_eq!(
            read(&dst, "/etc/omen-space/undervolt.json")["offsets"]["core"],
            -50
        );
        assert_eq!(
            read(&dst, "/var/lib/omen-space-daemon/fan_config.json")["fan_mode"],
            "max"
        );
    }

    #[test]
    fn other_laptop_gets_settings_but_keeps_its_own_cpu_tuning() {
        let (src, dst) = (tmp_root("other-src"), tmp_root("other-dst"));
        put(
            &src,
            "/etc/omen-space/power.json",
            &power("power-saver", 90),
        );
        put(
            &src,
            "/etc/omen-space/undervolt.json",
            &undervolt(-80, false),
        );
        put(&dst, "/etc/omen-space/power.json", &power("balanced", 45));
        put(
            &dst,
            "/etc/omen-space/undervolt.json",
            &undervolt(-20, false),
        );

        let plan = roundtrip(
            &src,
            &dst,
            &machine("8EDD", "Intel i7-14650HX"),
            &machine("878A", "Intel i7-10750H"),
            true,
        );

        // Profile comes from the file, PL1 stays this laptop's.
        let p = read(&dst, "/etc/omen-space/power.json");
        assert_eq!(p["power_profile"], "power-saver");
        assert_eq!(p["pl1_w"], 45);
        // Undervolt is untouched and reported as skipped.
        assert_eq!(
            read(&dst, "/etc/omen-space/undervolt.json")["offsets"]["core"],
            -20
        );
        assert!(plan
            .skipped
            .iter()
            .any(|(k, r)| k == "undervolt" && r.contains("same laptop")));
    }

    #[test]
    fn same_board_different_cpu_still_blocks_tuning() {
        let here = machine("878A", "Intel i7-10750H");
        let other_cpu = machine("878A", "Intel i9-10885H");
        assert!(tuning_block_reason(&other_cpu, &here, true)
            .unwrap()
            .contains("same CPU"));
        assert!(tuning_block_reason(&here, &here, true).is_none());
        assert!(tuning_block_reason(&here, &here, false).is_some());
    }

    #[test]
    fn opting_out_of_tuning_on_the_same_machine_keeps_current_power_limits() {
        let (src, dst) = (tmp_root("optout-src"), tmp_root("optout-dst"));
        put(
            &src,
            "/etc/omen-space/power.json",
            &power("performance", 80),
        );
        put(&dst, "/etc/omen-space/power.json", &power("balanced", 50));
        let m = machine("878A", "Intel i7");
        roundtrip(&src, &dst, &m, &m, false);
        let p = read(&dst, "/etc/omen-space/power.json");
        assert_eq!(p["power_profile"], "performance");
        assert_eq!(p["pl1_w"], 50);
    }

    #[test]
    fn tuning_fields_fall_back_to_defaults_when_no_current_file_exists() {
        let (src, dst) = (tmp_root("nofile-src"), tmp_root("nofile-dst"));
        put(
            &src,
            "/etc/omen-space/power.json",
            &power("performance", 120),
        );
        roundtrip(
            &src,
            &dst,
            &machine("8EDD", "a"),
            &machine("878A", "b"),
            true,
        );
        let p = read(&dst, "/etc/omen-space/power.json");
        assert_eq!(p["power_profile"], "performance");
        assert_eq!(
            p["pl_enabled"], false,
            "defaults, not the other laptop's 120 W"
        );
    }

    #[test]
    fn invalid_section_is_skipped_and_its_file_left_alone() {
        let dst = tmp_root("invalid-dst");
        put(
            &dst,
            "/var/lib/omen-space-daemon/fan_config.json",
            &fan("auto"),
        );
        let bundle = json!({
            "format": FORMAT, "version": 1, "machine": {},
            "settings": {
                "fan": { "fan_mode": "turbo", "custom_curve": "[]", "thermal_protection_enabled": true },
                "platform": { "battery_charge_limit": 80 },
                "app_profiles": [ { "process_name": "a", "power_profile": "x", "fan_mode": "y" },
                                  { "process_name": "a", "power_profile": "x", "fan_mode": "y" } ]
            }
        });
        let plan = plan_import(&bundle.to_string(), &dst, &machine("878A", "x"), true).unwrap();
        apply_plan(&plan).unwrap();
        assert_eq!(plan.imported, vec!["platform"]);
        assert!(plan
            .skipped
            .iter()
            .any(|(k, r)| k == "fan" && r.contains("turbo")));
        assert!(plan
            .skipped
            .iter()
            .any(|(k, r)| k == "app_profiles" && r.contains("duplicate")));
        assert_eq!(
            read(&dst, "/var/lib/omen-space-daemon/fan_config.json")["fan_mode"],
            "auto"
        );
        // Missing platform fields are filled with this version's defaults.
        assert_eq!(
            read(&dst, "/etc/omen-space/platform.json")["battery_off_hold"],
            true
        );
    }

    #[test]
    fn incomplete_power_section_is_rejected_rather_than_reset_to_defaults() {
        let dst = tmp_root("power-incomplete");
        // Same machine with tuning allowed: the whole section comes from the file,
        // so a section missing required fields must fail instead of loading as defaults.
        let bundle = json!({ "format": FORMAT, "version": 1,
                             "machine": { "board_id": "878A", "cpu": "x" },
                             "settings": { "power": { "power_profile": "performance" } } });
        let err = plan_import(&bundle.to_string(), &dst, &machine("878A", "x"), true).unwrap_err();
        assert!(err.contains("nothing to import"), "{}", err);
    }

    #[test]
    fn rejects_foreign_newer_and_empty_files() {
        let dst = tmp_root("reject");
        let m = Machine::default();
        assert!(plan_import("not json", &dst, &m, true)
            .unwrap_err()
            .contains("not valid JSON"));
        assert!(plan_import(r#"{"format":"other"}"#, &dst, &m, true)
            .unwrap_err()
            .contains("not an OMEN Space"));
        let newer =
            json!({ "format": FORMAT, "version": FORMAT_VERSION + 1, "settings": { "rgb": {} } });
        assert!(plan_import(&newer.to_string(), &dst, &m, true)
            .unwrap_err()
            .contains("update OMEN Space"));
        let empty = json!({ "format": FORMAT, "version": 1, "settings": {} });
        assert!(plan_import(&empty.to_string(), &dst, &m, true)
            .unwrap_err()
            .contains("no settings"));
        let huge = "x".repeat(MAX_BUNDLE_BYTES + 1);
        assert!(plan_import(&huge, &dst, &m, true)
            .unwrap_err()
            .contains("too large"));
    }

    #[test]
    fn unconfirmed_undervolt_is_exported_as_zero() {
        let src = tmp_root("pending");
        put(
            &src,
            "/etc/omen-space/undervolt.json",
            &undervolt(-120, true),
        );
        let bundle = export_bundle(&src, &machine("878A", "x"), "2.6.2", 1);
        let uv = &bundle["settings"]["undervolt"];
        assert_eq!(uv["offsets"]["core"], 0);
        assert_eq!(uv["pending_confirmation"], false);
    }

    #[test]
    fn export_skips_missing_files_and_notes_corrupt_ones() {
        let src = tmp_root("export-notes");
        let p = resolve(&src, "/etc/omen-space/rgb.json");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, "{ broken").unwrap();
        let bundle = export_bundle(&src, &machine("878A", "x"), "2.6.2", 1);
        assert!(bundle["settings"].as_object().unwrap().is_empty());
        assert!(bundle["notes"][0].as_str().unwrap().starts_with("rgb:"));
        // Machine state is never part of a backup.
        assert!(bundle["settings"].get("mux").is_none());
    }

    #[test]
    fn imported_files_are_written_atomically_and_parse_back() {
        let dst = tmp_root("atomic");
        let path = resolve(&dst, "/etc/omen-space/gamemode_trigger.json");
        write_atomic(&path, "{\"enabled\":true}").unwrap();
        assert!(!PathBuf::from(format!("{}.import-tmp", path.display())).exists());
        assert_eq!(
            read(&dst, "/etc/omen-space/gamemode_trigger.json")["enabled"],
            true
        );
    }
}
