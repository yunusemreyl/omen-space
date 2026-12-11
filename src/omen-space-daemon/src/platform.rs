use glob::glob;
use log::{info, warn};
/// Platform service - matches Python platform_service.py feature-for-feature.
///
/// D-Bus interface: com.yyl.hpmanager.platform (backward compat) +
///                  org.hp.omen.Platform (new canonical name)
///
/// Methods exposed:
///   GetSystemInfo()        -> j: s
///   GetState()             -> j: s
///   SetKeyboardFixes(prtsc: b, f1: b) -> result: s
///   CleanMemory()          -> result: s
///   GenerateHardwareDump() -> dump: s
///   GetHardwareDumpJson()  -> dump: s
///   Ping()                 -> resp: s
///
/// Signals:
///   MacroKeyPressed(key_name: s)
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::Mutex;
use zbus::interface;

const CONFIG_PATH: &str = "/etc/omen-space/platform.json";
const HWDB_PATH: &str = "/etc/udev/hwdb.d/90-hp-keyboard-fixes.hwdb";

// ── Config ─────────────────────────────────────────────────────────────────────

fn default_battery_start() -> u32 {
    75
}
fn default_true() -> bool {
    true
}
fn default_100() -> u32 {
    100
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub(crate) struct PlatformConfig {
    prtsc_fix: bool,
    f1_fix: bool,
    #[serde(default = "default_100")]
    battery_charge_limit: u32,
    #[serde(default)]
    battery_charge_stop_saved: Option<u32>,
    #[serde(default = "default_battery_start")]
    battery_charge_start: u32,
    #[serde(default)]
    battery_charge_bypass: bool,
    #[serde(default = "default_true")]
    battery_off_hold: bool,
}

impl Default for PlatformConfig {
    fn default() -> Self {
        Self {
            prtsc_fix: false,
            f1_fix: false,
            battery_charge_limit: 100,
            battery_charge_stop_saved: None,
            battery_charge_start: 75,
            battery_charge_bypass: false,
            battery_off_hold: true,
        }
    }
}

impl PlatformConfig {
    /// Settings backup: parse an imported `platform.json` section.
    pub(crate) fn validate_backup_section(
        value: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let cfg: Self = serde_json::from_value(value).map_err(|e| e.to_string())?;
        serde_json::to_value(cfg).map_err(|e| e.to_string())
    }

    fn load() -> Self {
        if let Ok(data) = std::fs::read_to_string(CONFIG_PATH) {
            serde_json::from_str(&data).unwrap_or_default()
        } else {
            Self::default()
        }
    }
    fn save(&self) {
        if let Some(dir) = Path::new(CONFIG_PATH).parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(CONFIG_PATH, json);
        }
    }

    fn to_limiter_config(&self) -> crate::battery_limit::BatteryLimitConfig {
        let enabled = self.battery_charge_limit < 100;
        let stop_pct = if enabled {
            self.battery_charge_limit.clamp(50, 95)
        } else {
            self.battery_charge_stop_saved.unwrap_or(80).clamp(50, 95)
        } as u8;
        crate::battery_limit::BatteryLimitConfig {
            enabled,
            stop_pct,
            start_pct: self.battery_charge_start.clamp(20, 94) as u8,
            off_hold: self.battery_off_hold,
            bypass: enabled && self.battery_charge_bypass,
        }
        .sanitized()
    }
}

// ── Static system info ─────────────────────────────────────────────────────────

fn read_dmi(name: &str) -> String {
    for prefix in ["/sys/class/dmi/id/", "/sys/devices/virtual/dmi/id/"] {
        let path = format!("{}{}", prefix, name);
        if let Ok(v) = std::fs::read_to_string(&path) {
            return v.trim().to_string();
        }
    }
    "Unknown".to_string()
}

fn get_cpu_model() -> String {
    if let Ok(data) = std::fs::read_to_string("/proc/cpuinfo") {
        for line in data.lines() {
            if line.starts_with("model name") {
                if let Some(val) = line.split_once(':').map(|x| x.1) {
                    return val.trim().to_string();
                }
            }
        }
    }
    "Unknown".to_string()
}

fn is_nixos() -> bool {
    Path::new("/etc/NIXOS").exists()
        || Path::new("/run/current-system/sw/bin/nixos-version").exists()
}

// ── Temperature detection ──────────────────────────────────────────────────────

fn is_gpu_hwmon_device(hwmon_dir: &Path) -> bool {
    let name = std::fs::read_to_string(hwmon_dir.join("name"))
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if name.contains("nvidia")
        || name.contains("nouveau")
        || name.contains("amdgpu")
        || name.contains("radeon")
        || name.contains("i915")
        || name.contains("xe")
    {
        return true;
    }
    let class = std::fs::read_to_string(hwmon_dir.join("device/class"))
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    class.starts_with("0x03")
}

fn find_best_cpu_temp_path_in(hwmon_root: &Path) -> Option<String> {
    const RANK_DRV: &[(&str, i32)] = &[
        ("zenpower", 100),
        ("coretemp", 90),
        ("k10temp", 90),
        ("cpu_thermal", 80),
        ("hp_wmi", 60),
        ("acpitz", 30),
    ];
    const RANK_LBL: &[(&str, i32)] = &[
        ("tdie", 100),
        ("package id 0", 95),
        ("tctl", 90),
        ("core", 80),
        ("composite", 50),
    ];

    let mut best_score = i32::MIN;
    let mut best_path: Option<String> = None;

    if let Ok(entries) = std::fs::read_dir(hwmon_root) {
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if is_gpu_hwmon_device(&path)
                || crate::sysmon::stats::is_hwmon_device_suspended(&path.join("temp1_input"))
            {
                continue;
            }
            let name = std::fs::read_to_string(path.join("name"))
                .map(|s| s.trim().to_lowercase())
                .unwrap_or_default();
            let d_score = RANK_DRV
                .iter()
                .find(|(n, _)| name.contains(n))
                .map(|(_, s)| *s)
                .unwrap_or(10);

            if let Ok(inputs) = std::fs::read_dir(&path) {
                for inp in inputs.filter_map(Result::ok) {
                    let fname = inp.file_name().to_string_lossy().to_string();
                    if !fname.starts_with("temp") || !fname.ends_with("_input") {
                        continue;
                    }
                    // Skip if zero or negative
                    if let Ok(val) = std::fs::read_to_string(inp.path()) {
                        if val.trim().parse::<i32>().unwrap_or(0) <= 0 {
                            continue;
                        }
                    } else {
                        continue;
                    }
                    let prefix = fname.split('_').next().unwrap_or("");
                    let label_path = path.join(format!("{}_label", prefix));
                    let label = std::fs::read_to_string(&label_path)
                        .map(|s| s.trim().to_lowercase())
                        .unwrap_or_default();
                    let l_score = RANK_LBL
                        .iter()
                        .filter(|(k, _)| label.contains(k))
                        .map(|(_, v)| *v)
                        .max()
                        .unwrap_or(0);
                    let score = d_score + l_score;
                    if score > best_score {
                        best_score = score;
                        best_path = Some(inp.path().to_string_lossy().to_string());
                    }
                }
            }
        }
    }
    best_path
}

fn find_best_cpu_temp_path() -> Option<String> {
    find_best_cpu_temp_path_in(Path::new("/sys/class/hwmon"))
}

fn find_gpu_temp_path() -> Option<String> {
    if let Ok(entries) = std::fs::read_dir("/sys/class/hwmon") {
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if let Ok(name) = std::fs::read_to_string(path.join("name")) {
                let name = name.trim().to_lowercase();
                if ["amdgpu", "i915", "nouveau"].contains(&name.as_str()) {
                    let tp = path.join("temp1_input");
                    if tp.exists() {
                        return Some(tp.to_string_lossy().to_string());
                    }
                }
            }
        }
    }
    None
}

fn read_temp(path: &str) -> f64 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .map(|v| v as f64 / 1000.0)
        .filter(|&t| t > 0.0 && t < 150.0)
        .unwrap_or(0.0)
}

fn read_gpu_temp_safe(path: &str) -> f64 {
    if crate::sysmon::stats::is_hwmon_device_suspended(Path::new(path)) {
        return 0.0;
    }
    read_temp(path)
}

fn get_battery_info() -> serde_json::Value {
    let Some(bat) = crate::sysmon::battery::current_battery() else {
        return serde_json::Value::Object(serde_json::Map::new());
    };

    let mut map = serde_json::Map::new();
    map.insert("name".into(), bat.name.into());
    map.insert(
        "status".into(),
        match bat.status {
            omen_types::BatteryStatus::Charging => "Charging",
            omen_types::BatteryStatus::Discharging => "Discharging",
            omen_types::BatteryStatus::NotCharging => "Not charging",
            omen_types::BatteryStatus::Full => "Full",
            omen_types::BatteryStatus::Unknown => "Unknown",
        }
        .into(),
    );
    map.insert("capacity".into(), (bat.charge_pct as u32).into());
    if let Some(cc) = bat.cycle_count {
        map.insert("cycle_count".into(), cc.into());
    }
    if let Some(h) = bat.health_pct {
        map.insert("health".into(), (h.round() as u64).into());
    }
    map.insert("power_now".into(), bat.power_w.into());
    if let Some(v) = bat.voltage_v {
        map.insert("voltage_now".into(), v.into());
    }
    if let Some(w) = bat.energy_now_wh {
        map.insert("energy_now_wh".into(), w.into());
    }
    if let Some(w) = bat.energy_full_wh {
        map.insert("energy_full_wh".into(), w.into());
    }
    if let Some(w) = bat.energy_design_wh {
        map.insert("energy_design_wh".into(), w.into());
    }
    map.insert("ac_online".into(), bat.ac_online.into());

    serde_json::Value::Object(map)
}

// ── Service ───────────────────────────────────────────────────────────────────

struct PlatformInner {
    config: PlatformConfig,
    static_info: HashMap<String, serde_json::Value>,
    cpu_temp_path: Option<String>,
    gpu_temp_path: Option<String>,
    info_cache: serde_json::Value,
    last_temp_path_refresh: std::time::Instant,
}

#[derive(Clone)]
pub struct PlatformService {
    inner: Arc<Mutex<PlatformInner>>,
    limiter: Arc<std::sync::Mutex<crate::battery_limit::HysteresisLimiter>>,
    limiter_state: Arc<std::sync::Mutex<crate::battery_limit::LimiterState>>,
    battery_op_lock: Arc<Mutex<()>>,
    battery_paused: Arc<AtomicBool>,
}

impl PlatformService {
    fn temp_path_ready(path: Option<&str>) -> bool {
        path.is_some_and(|p| Path::new(p).exists())
    }

    fn should_refresh_temp_paths(
        cpu_ready: bool,
        gpu_ready: bool,
        elapsed: std::time::Duration,
    ) -> bool {
        if !cpu_ready {
            return elapsed >= std::time::Duration::from_secs(5);
        }
        if !gpu_ready {
            return elapsed >= std::time::Duration::from_secs(30);
        }
        false
    }

    pub async fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let config = PlatformConfig::load();

        let mut static_info: HashMap<String, serde_json::Value> = HashMap::new();
        let hostname = if !read_dmi("hostname").is_empty() && read_dmi("hostname") != "Unknown" {
            read_dmi("hostname")
        } else {
            std::fs::read_to_string("/etc/hostname")
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|_| "Linux".to_string())
        };
        static_info.insert("hostname".into(), hostname.into());
        static_info.insert(
            "kernel".into(),
            std::fs::read_to_string("/proc/sys/kernel/osrelease")
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|_| "Linux".to_string())
                .into(),
        );
        static_info.insert("os_name".into(), "Linux".into());

        let prod_name = read_dmi("product_name");
        let board_id = read_dmi("board_name");
        let cpu_name = get_cpu_model();

        static_info.insert("product_name".into(), prod_name.clone().into());
        static_info.insert("board_id".into(), board_id.clone().into());
        static_info.insert("cpu_name".into(), cpu_name.clone().into());
        static_info.insert("bios_version".into(), read_dmi("bios_version").into());
        static_info.insert("bios_date".into(), read_dmi("bios_date").into());

        let caps = crate::capabilities::detect(&board_id, &prod_name, &cpu_name);
        static_info.insert(
            "capabilities".into(),
            serde_json::to_value(caps).unwrap_or_default(),
        );

        let ec = crate::ec::LinuxEcController::new();
        static_info.insert("ec_access".into(), ec.has_ec_access().into());
        static_info.insert("is_unsafe_ec".into(), ec.needs_ec_fallback().into());

        let cpu_temp_path = find_best_cpu_temp_path();
        let gpu_temp_path = find_gpu_temp_path();

        let info_cache = serde_json::json!({
            "cpu_temp": 0.0,
            "gpu_temp": 0.0,
            "gpu_vram": 0.0,
            "battery": {}
        });

        let svc = Self {
            inner: Arc::new(Mutex::new(PlatformInner {
                config,
                static_info,
                cpu_temp_path,
                gpu_temp_path,
                info_cache,
                last_temp_path_refresh: std::time::Instant::now(),
            })),
            limiter: Arc::new(std::sync::Mutex::new(
                crate::battery_limit::HysteresisLimiter::new(),
            )),
            limiter_state: Arc::new(std::sync::Mutex::new(
                crate::battery_limit::LimiterState::Starting,
            )),
            battery_op_lock: Arc::new(Mutex::new(())),
            battery_paused: Arc::new(AtomicBool::new(false)),
        };

        // Restore keyboard fixes
        {
            let g = svc.inner.lock().await;
            if g.config.prtsc_fix || g.config.f1_fix {
                let (prtsc, f1) = (g.config.prtsc_fix, g.config.f1_fix);
                drop(g);
                write_hwdb_rules(prtsc, f1);
            }
        }

        // Background monitor loop
        let inner_clone = svc.inner.clone();
        tokio::spawn(Self::monitor_loop(inner_clone));

        // Background battery charge limiter loop (5s sysfs check, 30s WMI drift check)
        let svc_bat = svc.clone();
        tokio::spawn(svc_bat.battery_limit_loop());

        Ok(svc)
    }

    fn set_cached_limiter_state(&self, state: crate::battery_limit::LimiterState) {
        if let Ok(mut s) = self.limiter_state.lock() {
            *s = state;
        }
    }

    async fn apply_battery_limit_locked(
        &self,
        _op_guard: &tokio::sync::MutexGuard<'_, ()>,
        check_fw_drift: bool,
    ) -> crate::battery_limit::BackendKind {
        use crate::battery_limit::{
            apply_native_threshold, detect_backend, read_sysfs_battery_reading, BackendKind,
            HpWmiSysfsBackend, LimiterState,
        };

        let backend = tokio::task::spawn_blocking(detect_backend)
            .await
            .unwrap_or(BackendKind::None);

        match backend {
            BackendKind::NativeThreshold => {
                let mut cfg = {
                    let g = self.inner.lock().await;
                    g.config.to_limiter_config()
                };
                let reading = tokio::task::spawn_blocking(read_sysfs_battery_reading)
                    .await
                    .unwrap_or(None);
                let mut cleared_bypass = false;
                if cfg.bypass && reading.is_some_and(|r| r.is_full || r.capacity >= 99) {
                    cfg.bypass = false;
                    cleared_bypass = true;
                }
                let target = if !cfg.enabled || cfg.bypass {
                    100
                } else {
                    cfg.stop_pct
                };
                let ok = tokio::task::spawn_blocking(move || apply_native_threshold(target))
                    .await
                    .unwrap_or(Err("join error".to_string()))
                    .is_ok();
                if cleared_bypass {
                    let mut g = self.inner.lock().await;
                    g.config.battery_charge_bypass = false;
                    g.config.save();
                }
                if ok {
                    let next_state = if !cfg.enabled {
                        LimiterState::Disabled
                    } else if cfg.bypass {
                        LimiterState::Bypassed
                    } else {
                        LimiterState::Limiting
                    };
                    if let Ok(mut lim) = self.limiter.lock() {
                        lim.state = next_state;
                    }
                    self.set_cached_limiter_state(next_state);
                }
            }
            BackendKind::HpWmiMode => {
                let mut cfg = {
                    let g = self.inner.lock().await;
                    g.config.to_limiter_config()
                };
                let limiter_arc = self.limiter.clone();
                let (cleared, next_state) = tokio::task::spawn_blocking(move || {
                    let mut cleared = false;
                    let mut lim = limiter_arc.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(reading) = read_sysfs_battery_reading() {
                        let mut writer = HpWmiSysfsBackend::system();
                        cleared =
                            lim.tick_with_options(reading, &mut cfg, &mut writer, check_fw_drift);
                    }
                    (cleared, lim.state)
                })
                .await
                .unwrap_or((false, LimiterState::Starting));

                self.set_cached_limiter_state(next_state);
                if cleared {
                    let mut g = self.inner.lock().await;
                    g.config.battery_charge_bypass = false;
                    g.config.save();
                }
            }
            BackendKind::None => {}
        }

        backend
    }

    async fn apply_battery_limit_once(
        &self,
        check_fw_drift: bool,
    ) -> crate::battery_limit::BackendKind {
        let op_guard = self.battery_op_lock.lock().await;
        if self.battery_paused.load(Ordering::SeqCst) {
            return crate::battery_limit::BackendKind::None;
        }
        self.apply_battery_limit_locked(&op_guard, check_fw_drift)
            .await
    }

    async fn battery_limit_loop(self) {
        self.apply_battery_limit_once(true).await;
        let mut tick_count: u64 = 0;
        loop {
            tokio::time::sleep(tokio::time::Duration::from_secs(5)).await;
            tick_count = tick_count.wrapping_add(1);
            let check_fw = tick_count.is_multiple_of(6);
            self.apply_battery_limit_once(check_fw).await;
        }
    }

    async fn apply_off_state_policy(&self) {
        use crate::battery_limit::{
            detect_backend, read_sysfs_battery_reading, BackendKind, HpWmiSysfsBackend,
        };
        let _op_guard = self.battery_op_lock.lock().await;
        self.battery_paused.store(true, Ordering::SeqCst);

        let backend = tokio::task::spawn_blocking(detect_backend)
            .await
            .unwrap_or(BackendKind::None);
        if backend != BackendKind::HpWmiMode {
            return;
        }
        let cfg = {
            let g = self.inner.lock().await;
            g.config.to_limiter_config()
        };
        let limiter_arc = self.limiter.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let reading = read_sysfs_battery_reading();
            let mut writer = HpWmiSysfsBackend::system();
            let mut lim = limiter_arc.lock().unwrap_or_else(|e| e.into_inner());
            lim.hold_supported = crate::battery_limit::hold_supported();
            let applied = lim.on_shutdown(reading, &cfg, &mut writer);
            if lim.hold_rejected {
                crate::battery_limit::mark_hold_unsupported();
            }
            applied
        })
        .await;
    }

    pub async fn prepare_for_sleep(&self) {
        self.apply_off_state_policy().await;
    }

    pub async fn resume_from_sleep(&self) {
        {
            let _op_guard = self.battery_op_lock.lock().await;
            if let Ok(mut lim) = self.limiter.lock() {
                lim.on_resume();
            }
            self.battery_paused.store(false, Ordering::SeqCst);
        }
        // Give EC/ACPI a brief moment after wake before reconciling WMI 0x2B.
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
        self.apply_battery_limit_once(true).await;
    }

    pub async fn shutdown_battery_limiter(&self) {
        self.apply_off_state_policy().await;
    }

    async fn monitor_loop(inner: Arc<Mutex<PlatformInner>>) {
        loop {
            let (cpu_path, gpu_path) = {
                let mut g = inner.lock().await;
                let cpu_ready = Self::temp_path_ready(g.cpu_temp_path.as_deref());
                let gpu_ready = Self::temp_path_ready(g.gpu_temp_path.as_deref());
                if Self::should_refresh_temp_paths(
                    cpu_ready,
                    gpu_ready,
                    g.last_temp_path_refresh.elapsed(),
                ) {
                    g.last_temp_path_refresh = std::time::Instant::now();
                    if !cpu_ready {
                        g.cpu_temp_path = find_best_cpu_temp_path();
                    }
                    if !gpu_ready {
                        g.gpu_temp_path = find_gpu_temp_path();
                    }
                }
                (g.cpu_temp_path.clone(), g.gpu_temp_path.clone())
            };

            let (cpu_temp, gpu_temp, battery) = tokio::task::spawn_blocking(move || {
                let c_temp = cpu_path.as_deref().map(read_temp).unwrap_or(0.0);
                let g_temp = gpu_path.as_deref().map(read_gpu_temp_safe).unwrap_or(0.0);
                let bat = get_battery_info();
                (c_temp, g_temp, bat)
            })
            .await
            .unwrap_or((0.0, 0.0, serde_json::Value::Object(serde_json::Map::new())));

            {
                let mut g = inner.lock().await;
                // Merge static info + dynamic values
                let mut info: HashMap<String, serde_json::Value> = g.static_info.clone();
                info.insert("cpu_temp".into(), cpu_temp.into());
                info.insert("gpu_temp".into(), gpu_temp.into());
                info.insert("gpu_vram".into(), 0.0_f64.into());
                info.insert("battery".into(), battery);
                g.info_cache = serde_json::to_value(info).unwrap_or_default();
            }

            tokio::time::sleep(tokio::time::Duration::from_secs(2)).await;
        }
    }
}

// ── Hwdb helpers ───────────────────────────────────────────────────────────────

fn write_hwdb_rules(prtsc: bool, f1: bool) {
    if is_nixos() {
        info!("NixOS detected — skipping hwdb write");
        return;
    }
    if !prtsc && !f1 {
        if Path::new(HWDB_PATH).exists() {
            let _ = std::fs::remove_file(HWDB_PATH);
            tokio::spawn(async {
                if tokio::process::Command::new("systemd-hwdb")
                    .arg("update")
                    .output()
                    .await
                    .is_err()
                {
                    let _ = tokio::process::Command::new("udevadm")
                        .args(["hwdb", "--update"])
                        .output()
                        .await;
                }
                let _ = tokio::process::Command::new("udevadm")
                    .args(["trigger", "-s", "input"])
                    .output()
                    .await;
            });
        }
        return;
    }
    let mut lines = vec![
        "# HP Keyboard Fixes & Macro Mappings - Generated by Omen Space".to_string(),
        "evdev:atkbd:dmi:bvn*:bvr*:bd*:svnHP*:pn*:*".to_string(),
    ];
    if prtsc {
        lines.push(" KEYBOARD_KEY_b7=sysrq".to_string());
    }
    if f1 {
        lines.push(" KEYBOARD_KEY_ab=f1".to_string());
    }

    // Always map macro keys to standard keysyms (P1..P6 for Omen 17 / 8A17 etc.)
    lines.push(" KEYBOARD_KEY_8c=calc".to_string()); // 140 -> Calculator
    lines.push(" KEYBOARD_KEY_94=prog1".to_string()); // 148 -> Omen Key
    lines.push(" KEYBOARD_KEY_95=prog2".to_string()); // 149 -> P1/P2/Prog2
    lines.push(" KEYBOARD_KEY_bf=f21".to_string()); // 191 -> f21
    lines.push(" KEYBOARD_KEY_100=prog3".to_string()); // 256 -> P3/Prog3
    lines.push(" KEYBOARD_KEY_101=prog4".to_string());
    lines.push(" KEYBOARD_KEY_102=f16".to_string());
    lines.push(" KEYBOARD_KEY_103=f17".to_string());
    lines.push(" KEYBOARD_KEY_104=f18".to_string());
    lines.push(String::new()); // hwdb records must be separated by a blank line.
                               // Also include DMI-specific matcher for 8A17 / Omen 17 programmable keys
    lines.push("evdev:atkbd:dmi:bvn*:bvr*:bd*:svnHP*:pn*OMEN*17*:*".to_string());
    lines.push(" KEYBOARD_KEY_95=f13".to_string());
    lines.push(" KEYBOARD_KEY_100=f14".to_string());
    lines.push(" KEYBOARD_KEY_101=f15".to_string());
    lines.push(" KEYBOARD_KEY_102=f16".to_string());
    lines.push(" KEYBOARD_KEY_103=f17".to_string());
    lines.push(" KEYBOARD_KEY_104=f18".to_string());

    let content = lines.join("\n") + "\n";

    // Skip if unchanged
    if let Ok(existing) = std::fs::read_to_string(HWDB_PATH) {
        if existing == content {
            return;
        }
    }

    if let Some(dir) = Path::new(HWDB_PATH).parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if std::fs::write(HWDB_PATH, &content).is_ok() {
        tokio::spawn(async {
            if tokio::process::Command::new("systemd-hwdb")
                .arg("update")
                .output()
                .await
                .is_err()
            {
                let _ = tokio::process::Command::new("udevadm")
                    .args(["hwdb", "--update"])
                    .output()
                    .await;
            }
            let _ = tokio::process::Command::new("udevadm")
                .args(["trigger", "-s", "input"])
                .output()
                .await;
            info!("Keyboard fixes applied via hwdb");
        });
    }
}

// ── D-Bus interface ────────────────────────────────────────────────────────────

#[interface(name = "org.hp.omen.Platform")]
impl PlatformService {
    /// GetSystemInfo — mirrors Python GetSystemInfo().
    async fn get_system_info(&self) -> String {
        let g = self.inner.lock().await;
        g.info_cache.to_string()
    }

    /// GetState — mirrors Python GetState().
    async fn get_state(&self) -> String {
        let g = self.inner.lock().await;
        let snap = serde_json::json!({
            "prtsc_fix": g.config.prtsc_fix,
            "f1_fix": g.config.f1_fix,
            "battery_charge_limit": g.config.battery_charge_limit,
        });
        snap.to_string()
    }

    /// SetKeyboardFixes(prtsc, f1) — mirrors Python SetKeyboardFixes().
    async fn set_keyboard_fixes(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        prtsc: bool,
        f1: bool,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Sensitive,
            "change keyboard fixes",
            "SetKeyboardFixes",
            &format!("prtsc={prtsc:?} f1={f1:?}"),
        )
        .await?;
        Ok(self.set_keyboard_fixes_inner(prtsc, f1).await)
    }

    /// SetBatteryCare(limit) — clamps to [50,100], applies via native sysfs or HP WMI 0x2B limiter.
    async fn set_battery_care(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        limit: u32,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Everyday,
            "change battery care",
            "SetBatteryCare",
            &format!("limit={limit:?}"),
        )
        .await?;
        Ok(self.set_battery_care_inner(limit).await)
    }

    /// SetBatteryLimitConfig(enabled, stop, start, off_hold) — full hysteresis configuration.
    async fn set_battery_limit_config(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        enabled: bool,
        stop: u32,
        start: u32,
        off_hold: bool,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Everyday,
            "change battery care",
            "SetBatteryLimitConfig",
            &format!("enabled={enabled:?} stop={stop:?} start={start:?} off_hold={off_hold:?}"),
        )
        .await?;
        Ok(self
            .set_battery_limit_config_inner(enabled, stop, start, off_hold)
            .await)
    }

    /// SetBatteryBypass(enabled) — temporary one-shot full charge bypass (resets at 100%).
    async fn set_battery_bypass(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        enabled: bool,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Everyday,
            "change battery care",
            "SetBatteryBypass",
            &format!("enabled={enabled:?}"),
        )
        .await?;
        Ok(self.set_battery_bypass_inner(enabled).await)
    }

    /// GetBatteryLimitState() -> JSON snapshot of backend & hysteresis state.
    async fn get_battery_limit_state(&self) -> String {
        use crate::battery_limit::{
            detect_backend, BackendKind, ChargeModeWriter, HpWmiSysfsBackend,
        };
        let cfg = {
            let g = self.inner.lock().await;
            g.config.to_limiter_config()
        };
        let state_str = self
            .limiter_state
            .lock()
            .map(|s| s.as_str().to_string())
            .unwrap_or_else(|_| "starting".to_string());
        let (backend, fw_mode) = tokio::task::spawn_blocking(|| {
            let b = detect_backend();
            let fw = if b == BackendKind::HpWmiMode {
                HpWmiSysfsBackend::system().read_mode().unwrap_or_default()
            } else {
                String::new()
            };
            (b, fw)
        })
        .await
        .unwrap_or((BackendKind::None, String::new()));

        serde_json::json!({
            "supported": backend != BackendKind::None,
            "backend": backend.as_str(),
            "enabled": cfg.enabled,
            "stop": cfg.stop_pct,
            "start": cfg.start_pct,
            "off_hold": cfg.off_hold,
            "off_hold_supported": crate::battery_limit::hold_supported(),
            "bypass": cfg.bypass,
            "limiter_state": state_str,
            "firmware_mode": fw_mode,
        })
        .to_string()
    }

    /// CleanMemory — mirrors Python CleanMemory().
    async fn clean_memory(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Everyday,
            "clean memory",
            "CleanMemory",
            "",
        )
        .await?;
        Ok(self.clean_memory_inner().await)
    }

    /// GenerateHardwareDump — mirrors Python GenerateHardwareDump() (Markdown).
    async fn generate_hardware_dump(&self) -> String {
        let g = self.inner.lock().await;
        let mut lines = vec![
            "# Omen Space Hardware Report".to_string(),
            String::new(),
            "Paste this into a new GitHub issue at https://github.com/yunusemreyl/omen-space/issues".to_string(),
            String::new(),
            "## System".to_string(),
        ];
        for (k, v) in &g.static_info {
            lines.push(format!("- **{}:** {}", k, v.as_str().unwrap_or_default()));
        }
        lines.join("\n")
    }

    /// GetHardwareDumpJson — mirrors Python GetHardwareDumpJson().
    async fn get_hardware_dump_json(&self) -> String {
        let g = self.inner.lock().await;

        let mut sys = serde_json::Map::new();
        sys.insert(
            "product_name".into(),
            g.static_info
                .get("product_name")
                .cloned()
                .unwrap_or_default(),
        );
        sys.insert(
            "board_id".into(),
            g.static_info.get("board_id").cloned().unwrap_or_default(),
        );
        sys.insert(
            "cpu_name".into(),
            g.static_info.get("cpu_name").cloned().unwrap_or_default(),
        );
        sys.insert(
            "kernel".into(),
            g.static_info.get("kernel").cloned().unwrap_or_default(),
        );
        sys.insert(
            "bios_version".into(),
            g.static_info
                .get("bios_version")
                .cloned()
                .unwrap_or_default(),
        );
        sys.insert(
            "bios_date".into(),
            g.static_info.get("bios_date").cloned().unwrap_or_default(),
        );

        // Secure Boot check
        let mut secure_boot = "Unknown".to_string();
        if let Ok(mut entries) = glob("/sys/firmware/efi/efivars/SecureBoot-*") {
            if let Some(Ok(p)) = entries.next() {
                if let Ok(b) = tokio::fs::read(&p).await {
                    secure_boot = if *b.last().unwrap_or(&0) == 1 {
                        "Enabled".to_string()
                    } else {
                        "Disabled".to_string()
                    };
                }
            }
        }
        sys.insert("secure_boot".into(), secure_boot.into());

        let json = serde_json::json!({
            "system": sys,
        });
        json.to_string()
    }

    /// RunWmiDiagnostics — Runs 1000-point WMI & EC hardware diagnostic suite.
    async fn run_wmi_diagnostics(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Everyday,
            "run WMI diagnostics",
            "RunWmiDiagnostics",
            "",
        )
        .await?;
        Ok(self.run_wmi_diagnostics_inner().await)
    }

    /// RunFanCleaning — Runs fan dust cleaning sequence.
    async fn run_fan_cleaning(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Everyday,
            "run fan cleaning",
            "RunFanCleaning",
            "",
        )
        .await?;
        Ok(self.run_fan_cleaning_inner().await)
    }

    /// CancelFanCleaning — Cancels an active fan dust cleaning sequence and restores prior mode.
    async fn cancel_fan_cleaning(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Everyday,
            "run fan cleaning",
            "CancelFanCleaning",
            "",
        )
        .await?;
        Ok(self.cancel_fan_cleaning_inner().await)
    }

    /// CheckConflicts — Checks for conflicting thermal background daemons.
    async fn check_conflicts(&self) -> String {
        tokio::task::spawn_blocking(|| {
            let report = crate::conflict_detector::ConflictDetector::check_conflicts();
            serde_json::to_string_pretty(&report).unwrap_or_default()
        })
        .await
        .unwrap_or_default()
    }

    /// AnalyzeAcpi — Dumps and analyzes ACPI DSDT & SSDT tables for WMI GUIDs and methods.
    async fn analyze_acpi(&self) -> String {
        tokio::task::spawn_blocking(|| {
            let report = crate::acpi_diagnostics::AcpiDiagnosticRunner::analyze_acpi_tables();
            serde_json::to_string_pretty(&report).unwrap_or_default()
        })
        .await
        .unwrap_or_default()
    }

    /// GenerateTriageBundle — Generates a complete triage log bundle archive (.tar.gz) & GitHub issue template.
    async fn generate_triage_bundle(&self) -> String {
        let archive_path = tokio::task::spawn_blocking(|| {
            crate::acpi_diagnostics::AcpiDiagnosticRunner::generate_triage_bundle()
        })
        .await
        .unwrap_or_default();
        crate::notifier::DesktopNotifier::send_notification(
            "OMENSpace Triage Bundle Created",
            &format!("Diagnostic bundle saved at {}", archive_path),
            0,
        )
        .await;
        archive_path
    }

    /// CheckBiosUpdate — Queries HP catalog for BIOS updates for the motherboard.
    async fn check_bios_update(&self) -> String {
        let info = crate::bios_checker::BiosUpdateChecker::check_for_updates().await;
        serde_json::to_string_pretty(&info).unwrap_or_default()
    }

    /// CheckAppUpdate — Queries GitHub Releases for Omen Space updates.
    async fn check_app_update(&self) -> String {
        let info = crate::auto_updater::AutoUpdateService::check_for_updates().await;
        serde_json::to_string_pretty(&info).unwrap_or_default()
    }

    /// ApplyAppUpdate — Downloads and installs the latest Omen Space application update.
    async fn apply_app_update(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Sensitive,
            "install OMEN Space updates",
            "ApplyAppUpdate",
            "",
        )
        .await?;
        Ok(self.apply_app_update_inner().await)
    }

    /// ToggleOverlay — Requests the UI/overlay process to toggle visibility.
    async fn toggle_overlay(
        &self,
        #[zbus(signal_emitter)] ctxt: zbus::object_server::SignalEmitter<'_>,
    ) -> String {
        let _ = Self::macro_key_pressed(&ctxt, "overlay").await;
        "OK".to_string()
    }

    #[zbus(signal)]
    pub async fn macro_key_pressed(
        ctxt: &zbus::object_server::SignalEmitter<'_>,
        key_name: &str,
    ) -> zbus::Result<()>;

    async fn ping(&self) -> String {
        "OK".to_string()
    }
}

/// Bodies of the D-Bus methods above that check authorization (Security
/// step 2). The D-Bus methods call these after `authz::require`; daemon-
/// internal callers and tests call them directly.
impl PlatformService {
    pub(crate) async fn set_keyboard_fixes_inner(&self, prtsc: bool, f1: bool) -> String {
        {
            let mut g = self.inner.lock().await;
            g.config.prtsc_fix = prtsc;
            g.config.f1_fix = f1;
            g.config.save();
        }
        write_hwdb_rules(prtsc, f1);
        info!("SetKeyboardFixes: prtsc={}, f1={}", prtsc, f1);
        "OK".to_string()
    }

    pub(crate) async fn apply_app_update_inner(&self) -> String {
        crate::auto_updater::AutoUpdateService::apply_update().await
    }

    pub(crate) async fn set_battery_care_inner(&self, limit: u32) -> String {
        let enabled = limit < 100;
        let stop = if enabled { limit.clamp(50, 95) } else { 100 };
        let op_guard = self.battery_op_lock.lock().await;
        {
            let mut g = self.inner.lock().await;
            if enabled {
                g.config.battery_charge_limit = stop;
                g.config.battery_charge_stop_saved = Some(stop);
                if g.config.battery_charge_start >= stop {
                    g.config.battery_charge_start = stop.saturating_sub(5).max(20);
                }
            } else {
                if g.config.battery_charge_limit < 100 {
                    g.config.battery_charge_stop_saved =
                        Some(g.config.battery_charge_limit.clamp(50, 95));
                }
                g.config.battery_charge_limit = 100;
            }
            g.config.battery_charge_bypass = false;
            if let Ok(mut lim) = self.limiter.lock() {
                lim.reset_for_reconfigure();
            }
            g.config.save();
        }

        let backend = self.apply_battery_limit_locked(&op_guard, true).await;
        if backend != crate::battery_limit::BackendKind::None {
            info!(
                "Battery care updated: enabled={}, stop={}% (backend={})",
                enabled,
                stop,
                backend.as_str()
            );
            "OK".to_string()
        } else {
            warn!("Battery charge limiter backend unavailable on this device");
            "UNSUPPORTED".to_string()
        }
    }

    pub(crate) async fn set_battery_limit_config_inner(
        &self,
        enabled: bool,
        stop: u32,
        start: u32,
        off_hold: bool,
    ) -> String {
        let stop_clamped = if enabled { stop.clamp(50, 95) } else { 100 };
        let op_guard = self.battery_op_lock.lock().await;
        let (saved_stop, saved_start) = {
            let mut g = self.inner.lock().await;
            if enabled {
                let max_start = stop_clamped.saturating_sub(1).max(20);
                let start_clamped = start.clamp(20, max_start);
                g.config.battery_charge_limit = stop_clamped;
                g.config.battery_charge_stop_saved = Some(stop_clamped);
                g.config.battery_charge_start = start_clamped;
            } else {
                if stop < 100 {
                    g.config.battery_charge_stop_saved = Some(stop.clamp(50, 95));
                } else if g.config.battery_charge_limit < 100 {
                    g.config.battery_charge_stop_saved =
                        Some(g.config.battery_charge_limit.clamp(50, 95));
                }
                g.config.battery_charge_limit = 100;
                g.config.battery_charge_bypass = false;
            }
            g.config.battery_off_hold = off_hold;
            if let Ok(mut lim) = self.limiter.lock() {
                lim.reset_for_reconfigure();
            }
            g.config.save();
            (
                g.config.battery_charge_stop_saved.unwrap_or(80),
                g.config.battery_charge_start,
            )
        };
        let backend = self.apply_battery_limit_locked(&op_guard, true).await;
        if backend != crate::battery_limit::BackendKind::None {
            info!(
                "SetBatteryLimitConfig: enabled={}, stop={}%, start={}%, off_hold={} (backend={})",
                enabled,
                if enabled { stop_clamped } else { saved_stop },
                saved_start,
                off_hold,
                backend.as_str()
            );
            "OK".to_string()
        } else {
            "UNSUPPORTED".to_string()
        }
    }

    pub(crate) async fn set_battery_bypass_inner(&self, enabled: bool) -> String {
        let op_guard = self.battery_op_lock.lock().await;
        {
            let mut g = self.inner.lock().await;
            g.config.battery_charge_bypass = enabled && g.config.battery_charge_limit < 100;
            if let Ok(mut lim) = self.limiter.lock() {
                lim.reset_for_reconfigure();
            }
            g.config.save();
        }
        let backend = self.apply_battery_limit_locked(&op_guard, true).await;
        if backend != crate::battery_limit::BackendKind::None {
            "OK".to_string()
        } else {
            "UNSUPPORTED".to_string()
        }
    }

    pub(crate) async fn clean_memory_inner(&self) -> String {
        let _ = tokio::process::Command::new("sync").output().await;
        match tokio::fs::write("/proc/sys/vm/drop_caches", "3\n").await {
            Ok(_) => {
                info!("CleanMemory: page cache dropped");
                "OK".to_string()
            }
            Err(e) => {
                warn!("CleanMemory failed: {}", e);
                format!("Error: {}", e)
            }
        }
    }

    pub(crate) async fn run_fan_cleaning_inner(&self) -> String {
        crate::fan_cleaning::FanCleaningService::run_cleaning_routine().await
    }

    pub(crate) async fn cancel_fan_cleaning_inner(&self) -> String {
        crate::fan_cleaning::FanCleaningService::cancel_cleaning()
    }

    pub(crate) async fn run_wmi_diagnostics_inner(&self) -> String {
        let report = tokio::task::spawn_blocking(|| {
            crate::wmi_diagnostics::WmiDiagnosticRunner::run_full_suite()
        })
        .await
        .unwrap_or_else(|_| crate::wmi_diagnostics::WmiDiagnosticReport {
            total_tests: 0,
            passed_tests: 0,
            failed_tests: 0,
            score_percent: 0.0,
            status_summary: "Diagnostic task panicked".to_string(),
            board_id: "Unknown".to_string(),
            product_name: "Unknown".to_string(),
            bios_version: "Unknown".to_string(),
            kernel_version: "Unknown".to_string(),
            wmi_supported: false,
            ec_supported: false,
            category_scores: std::collections::HashMap::new(),
            test_results: vec![],
        });
        let summary = report.status_summary.clone();

        let report_json = serde_json::to_string_pretty(&report).unwrap_or_default();
        let _ = tokio::fs::write("/tmp/wmi-diagnostics-report.json", &report_json).await;

        crate::notifier::DesktopNotifier::send_notification(
            "OMENSpace WMI Diagnostics Complete",
            &summary,
            if report.score_percent >= 90.0 { 0 } else { 1 },
        )
        .await;

        report_json
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_refresh_temp_paths_cpu_missing() {
        assert!(PlatformService::should_refresh_temp_paths(
            false,
            false,
            std::time::Duration::from_secs(5),
        ));
        assert!(!PlatformService::should_refresh_temp_paths(
            false,
            false,
            std::time::Duration::from_secs(4),
        ));
    }

    #[test]
    fn test_should_refresh_temp_paths_gpu_missing() {
        assert!(PlatformService::should_refresh_temp_paths(
            true,
            false,
            std::time::Duration::from_secs(30),
        ));
        assert!(!PlatformService::should_refresh_temp_paths(
            true,
            false,
            std::time::Duration::from_secs(29),
        ));
        assert!(!PlatformService::should_refresh_temp_paths(
            true,
            true,
            std::time::Duration::from_secs(120),
        ));
    }

    #[test]
    fn find_best_cpu_temp_path_skips_gpu_and_suspended_hwmon() {
        let dir = std::env::temp_dir().join(format!(
            "omen-platform-hwmon-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let gpu_hwmon = dir.join("hwmon0");
        std::fs::create_dir_all(gpu_hwmon.join("device/power")).unwrap();
        std::fs::write(gpu_hwmon.join("name"), "amdgpu\n").unwrap();
        std::fs::write(gpu_hwmon.join("device/class"), "0x038000\n").unwrap();
        std::fs::write(gpu_hwmon.join("device/power/runtime_status"), "suspended\n").unwrap();
        std::fs::write(gpu_hwmon.join("temp1_input"), "90000\n").unwrap();

        let susp_hwmon = dir.join("hwmon1");
        std::fs::create_dir_all(susp_hwmon.join("device/power")).unwrap();
        std::fs::write(susp_hwmon.join("name"), "custom_sensor\n").unwrap();
        std::fs::write(
            susp_hwmon.join("device/power/runtime_status"),
            "suspended\n",
        )
        .unwrap();
        std::fs::write(susp_hwmon.join("temp1_input"), "85000\n").unwrap();

        let cpu_hwmon = dir.join("hwmon2");
        std::fs::create_dir_all(&cpu_hwmon).unwrap();
        std::fs::write(cpu_hwmon.join("name"), "coretemp\n").unwrap();
        std::fs::write(cpu_hwmon.join("temp1_label"), "Package id 0\n").unwrap();
        std::fs::write(cpu_hwmon.join("temp1_input"), "48000\n").unwrap();

        let picked = find_best_cpu_temp_path_in(&dir);
        assert_eq!(
            picked,
            Some(cpu_hwmon.join("temp1_input").to_string_lossy().into_owned())
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_gpu_temp_safe_skips_suspended_device() {
        let dir = std::env::temp_dir().join(format!(
            "omen-platform-gputemp-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let hwmon = dir.join("hwmon4");
        std::fs::create_dir_all(hwmon.join("device/power")).unwrap();
        let t1 = hwmon.join("temp1_input");
        std::fs::write(&t1, "59000\n").unwrap();
        std::fs::write(hwmon.join("device/power/runtime_status"), "suspended\n").unwrap();

        assert_eq!(read_gpu_temp_safe(&t1.to_string_lossy()), 0.0);

        std::fs::write(hwmon.join("device/power/runtime_status"), "active\n").unwrap();
        assert_eq!(read_gpu_temp_safe(&t1.to_string_lossy()), 59.0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_platform_config_preserves_stop_and_start_when_disabled() {
        let mut cfg = PlatformConfig {
            battery_charge_limit: 80,
            battery_charge_stop_saved: Some(80),
            battery_charge_start: 60,
            ..Default::default()
        };
        let lim_on = cfg.to_limiter_config();
        assert!(lim_on.enabled);
        assert_eq!(lim_on.stop_pct, 80);
        assert_eq!(lim_on.start_pct, 60);

        // Simulate disabling Battery Care: limit becomes 100, saved stop remains 80.
        cfg.battery_charge_limit = 100;
        let lim_off = cfg.to_limiter_config();
        assert!(!lim_off.enabled);
        assert_eq!(lim_off.stop_pct, 80);
        assert_eq!(lim_off.start_pct, 60);
    }

    #[test]
    fn test_platform_config_allows_start_94_when_stop_95() {
        let cfg = PlatformConfig {
            battery_charge_limit: 95,
            battery_charge_stop_saved: Some(95),
            battery_charge_start: 94,
            ..Default::default()
        };
        let lim = cfg.to_limiter_config();
        assert!(lim.enabled);
        assert_eq!(lim.stop_pct, 95);
        assert_eq!(lim.start_pct, 94);
    }
}
