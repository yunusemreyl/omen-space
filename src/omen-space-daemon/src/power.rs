use log::{debug, info, warn};
/// Power management service - matches Python power_service.py feature-for-feature.
///
/// D-Bus interface: com.yyl.hpmanager.power  (backward compat) +
///                  org.hp.omen.Power          (new canonical name)
///
/// Methods exposed:
///   SetPowerProfile(profile: s) -> resp: s
///   GetPowerProfile()           -> j: s  (JSON)
///   SetPowerLimits(enabled: b, pl1: i, pl2: i) -> resp: s
///   SetUndervolt(mv: i)         -> resp: s
///   SetTccOffset(val: i)        -> resp: s
///   SetAppProfilesEnabled(enabled: b) -> resp: s
///   SetAppProfiles(profiles_json: s)  -> resp: s
///   Ping()                      -> resp: s
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Mutex;
use zbus::interface;

// ── Sysfs backend & helpers ────────────────────────────────────────────────────

#[derive(Clone, Debug)]
pub struct PowerSysfsPaths {
    pub acpi_platform_profile: PathBuf,
    pub hp_wmi_platform_profile: PathBuf,
    pub hp_wmi_platform_profile_hyphen: PathBuf,
    pub class_platform_profile_dir: PathBuf,
    pub thermal_profile_paths: Vec<PathBuf>,
    pub gpu_mux_mode: PathBuf,
}

impl Default for PowerSysfsPaths {
    fn default() -> Self {
        Self::system()
    }
}

impl PowerSysfsPaths {
    pub fn system() -> Self {
        Self {
            acpi_platform_profile: PathBuf::from("/sys/firmware/acpi/platform_profile"),
            hp_wmi_platform_profile: PathBuf::from("/sys/devices/platform/hp-wmi/platform_profile"),
            hp_wmi_platform_profile_hyphen: PathBuf::from(
                "/sys/devices/platform/hp-wmi/platform-profile",
            ),
            class_platform_profile_dir: PathBuf::from("/sys/class/platform-profile"),
            thermal_profile_paths: vec![
                PathBuf::from("/sys/devices/platform/hp-wmi/thermal_profile"),
                PathBuf::from("/sys/devices/platform/hp-wmi/thermal-profile"),
                PathBuf::from("/sys/devices/platform/hp-omen/thermal_profile"),
                PathBuf::from("/sys/devices/platform/hp-omen/thermal-profile"),
            ],
            gpu_mux_mode: PathBuf::from("/sys/devices/platform/hp-wmi/gpu_mux_mode"),
        }
    }

    pub fn platform_profile_candidates(&self, io: &dyn PowerSysfsIo) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for p in [
            &self.acpi_platform_profile,
            &self.hp_wmi_platform_profile,
            &self.hp_wmi_platform_profile_hyphen,
        ] {
            if io.exists(p) {
                out.push(p.clone());
            }
        }
        if let Some(hp_class) = find_hp_class_platform_profile(&self.class_platform_profile_dir, io)
        {
            if !out.contains(&hp_class) {
                out.push(hp_class);
            }
        }
        out
    }

    pub fn any_hw_node_exists(&self, io: &dyn PowerSysfsIo) -> bool {
        self.platform_profile_candidates(io)
            .iter()
            .any(|p| io.exists(p))
            || self.thermal_profile_paths.iter().any(|p| io.exists(p))
    }
}

/// Explicitly ignore non-HP platform_profile providers such as `amd-pmf` whose
/// sysfs writes may succeed as no-ops on HP OMEN laptops in UMA mode (#396).
fn find_hp_class_platform_profile(dir: &Path, io: &dyn PowerSysfsIo) -> Option<PathBuf> {
    let entries = io.list_class_profiles(dir);
    for entry in entries {
        if let Ok(name) = io.read_trimmed(&entry.join("name")) {
            let trimmed = name.trim();
            if trimmed.eq_ignore_ascii_case("hp-wmi") || trimmed.eq_ignore_ascii_case("hp-omen") {
                let profile_path = entry.join("profile");
                if io.exists(&profile_path) {
                    return Some(profile_path);
                }
            }
        }
    }
    None
}

pub trait PowerSysfsIo: Send + Sync {
    fn exists(&self, path: &Path) -> bool;
    fn read_trimmed(&self, path: &Path) -> std::io::Result<String>;
    fn write_value(&self, path: &Path, value: &str) -> std::io::Result<()>;
    fn list_class_profiles(&self, dir: &Path) -> Vec<PathBuf>;
}

#[derive(Clone, Default)]
pub struct RealSysfsIo;

impl PowerSysfsIo for RealSysfsIo {
    fn exists(&self, path: &Path) -> bool {
        path.is_file()
    }

    fn read_trimmed(&self, path: &Path) -> std::io::Result<String> {
        Ok(std::fs::read_to_string(path)?.trim().to_string())
    }

    fn write_value(&self, path: &Path, value: &str) -> std::io::Result<()> {
        std::fs::write(path, value.as_bytes())
    }

    fn list_class_profiles(&self, dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                out.push(e.path());
            }
        }
        out.sort();
        out
    }
}

fn sysfs_exists(path: &str) -> bool {
    Path::new(path).exists()
}

async fn sysfs_write_async(path: &str, value: &str) -> bool {
    tokio::fs::write(path, value.as_bytes()).await.is_ok()
}

async fn sysfs_read_async(path: &str) -> Option<String> {
    tokio::fs::read_to_string(path)
        .await
        .ok()
        .map(|s| s.trim().to_string())
}

/// Parse a hp-wmi boolean sysfs attribute (`gpu_tgp` / `gpu_ppab` print 0/1).
fn parse_sysfs_bool(raw: Option<&str>) -> Option<bool> {
    match raw?.trim() {
        "1" | "Y" | "y" => Some(true),
        "0" | "N" | "n" => Some(false),
        _ => None,
    }
}

/// Live NVIDIA cTGP / Dynamic Boost (PPAB) state from hp-wmi, `None` where the
/// attribute is absent or unreadable (non Victus-S/OMEN thermal-profile boards).
async fn read_gpu_boost_state() -> (Option<bool>, Option<bool>) {
    let base = if sysfs_exists("/sys/devices/platform/hp-wmi") {
        "/sys/devices/platform/hp-wmi"
    } else {
        "/sys/devices/platform/hp-omen"
    };
    let ctgp = sysfs_read_async(&format!("{}/gpu_tgp", base)).await;
    let ppab = sysfs_read_async(&format!("{}/gpu_ppab", base)).await;
    (
        parse_sysfs_bool(ctgp.as_deref()),
        parse_sysfs_bool(ppab.as_deref()),
    )
}

// ── ACPI health guard ──────────────────────────────────────────────────────────
/// Returns `true` if ACPI platform_profile sysfs responds within the timeout.
/// If ACPI is stuck (AE_AML_LOOP_TIMEOUT / AE_AML_BUFFER_LIMIT storm), the
/// read either hangs or returns an I/O error — in that case we must NOT send
/// further WMI commands or we make the freeze worse.
async fn acpi_is_healthy_at(paths: &PowerSysfsPaths, io: Arc<dyn PowerSysfsIo>) -> bool {
    for p in paths.platform_profile_candidates(io.as_ref()) {
        if !io.exists(&p) {
            continue;
        }
        let io_c = io.clone();
        // Wrap the read in a short timeout so a frozen ACPI doesn't block us.
        let result = tokio::time::timeout(
            tokio::time::Duration::from_millis(500),
            tokio::task::spawn_blocking(move || io_c.read_trimmed(&p)),
        )
        .await;
        return matches!(result, Ok(Ok(Ok(_))));
    }
    // No platform_profile node — not an ACPI-driven board, assume healthy.
    true
}

// ── Config persistence ────────────────────────────────────────────────────────

const CONFIG_PATH: &str = "/etc/omen-space/power.json";

fn default_true() -> bool {
    true
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub(crate) struct PowerConfig {
    power_profile: String,
    app_profiles_enabled: bool,
    app_profiles: HashMap<String, serde_json::Value>,
    undervolt_mv: i32,
    tcc_offset: i32,
    pl1_w: u32,
    pl2_w: u32,
    pl_enabled: bool,
    gpu_w: u32,
    #[serde(default)]
    ac_auto_switch: bool,
    #[serde(default = "default_true")]
    system_power_sync: bool,
}

impl Default for PowerConfig {
    fn default() -> Self {
        Self {
            power_profile: "balanced".to_string(),
            app_profiles_enabled: false,
            app_profiles: HashMap::new(),
            undervolt_mv: 0,
            tcc_offset: 0,
            pl1_w: 45,
            pl2_w: 80,
            pl_enabled: false,
            gpu_w: 0,
            ac_auto_switch: false,
            system_power_sync: true,
        }
    }
}

impl PowerConfig {
    fn load_from(path: &Path) -> Self {
        if let Ok(data) = std::fs::read_to_string(path) {
            serde_json::from_str(&data).unwrap_or_default()
        } else {
            Self::default()
        }
    }

    /// Settings backup: parse an imported `power.json` section strictly (every
    /// field this version needs must be present) and normalise the profile name.
    pub(crate) fn validate_backup_section(
        value: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let mut cfg: Self = serde_json::from_value(value).map_err(|e| e.to_string())?;
        cfg.power_profile = PowerService::normalize_profile(&cfg.power_profile);
        serde_json::to_value(cfg).map_err(|e| e.to_string())
    }

    pub(crate) fn default_backup_section() -> serde_json::Value {
        serde_json::to_value(Self::default()).unwrap_or_default()
    }

    fn save_to(&self, path: &Path) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, json);
        }
    }
}

const RAPL_COLLAPSE_THRESHOLD_UW: u64 = 5_000_000;

/// Detect collapsed (`< 5 W`, e.g. `0 W`) Intel RAPL limits across MSR and MMIO
/// powercap domains and restore safe target wattage limits (#435).
pub(crate) fn recover_collapsed_rapl_in(
    rapl_roots: &[&Path],
    target_pl1_w: u32,
    target_pl2_w: u32,
) -> bool {
    let target_pl1_w = target_pl1_w.clamp(5, 250);
    let target_pl2_w = target_pl2_w.clamp(target_pl1_w, 250);
    let pl1_target_uw = u64::from(target_pl1_w) * 1_000_000;
    let pl2_target_uw = u64::from(target_pl2_w) * 1_000_000;
    let mut recovered_any = false;

    for root in rapl_roots {
        if !root.is_dir() {
            continue;
        }
        if std::fs::read_to_string(root.join("enabled")).is_ok_and(|raw| raw.trim() == "0") {
            continue;
        }

        let pl1_path = root.join("constraint_0_power_limit_uw");
        let pl2_path = root.join("constraint_1_power_limit_uw");
        let pl1_uw = std::fs::read_to_string(&pl1_path)
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok());
        let pl2_uw = std::fs::read_to_string(&pl2_path)
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok());

        let pl1_collapsed = pl1_uw.is_some_and(|uw| uw < RAPL_COLLAPSE_THRESHOLD_UW);
        let pl2_collapsed = pl2_uw.is_some_and(|uw| uw < RAPL_COLLAPSE_THRESHOLD_UW);
        if !pl1_collapsed && !pl2_collapsed {
            continue;
        }

        warn!(
            "Detected collapsed RAPL power limit under {} (PL1={:?}uW, PL2={:?}uW); restoring PL1={}W / PL2={}W",
            root.display(),
            pl1_uw,
            pl2_uw,
            target_pl1_w,
            target_pl2_w
        );

        let mut wrote = false;
        if pl1_collapsed {
            wrote |= std::fs::write(&pl1_path, pl1_target_uw.to_string()).is_ok();
        }
        if pl2_collapsed {
            wrote |= std::fs::write(&pl2_path, pl2_target_uw.to_string()).is_ok();
        }
        if wrote {
            recovered_any = true;
        }
    }

    recovered_any
}

// ── Service state ─────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct PowerService {
    config: Arc<Mutex<PowerConfig>>,
    config_path: PathBuf,
    sysfs_paths: PowerSysfsPaths,
    sysfs_io: Arc<dyn PowerSysfsIo>,
    rapl_baseline: Option<(crate::rapl_baseline::Baseline, bool)>,
    last_error: Arc<Mutex<Option<String>>>,
    apply_lock: Arc<Mutex<()>>,
    ppd_suppress_until: Arc<Mutex<Option<std::time::Instant>>>,
    /// Feral GameMode currently holds the CPU governor at `performance` (#410).
    gamemode_holds_governor: Arc<std::sync::atomic::AtomicBool>,
    /// A PPD sync was skipped while GameMode held the governor.
    ppd_resync_pending: Arc<std::sync::atomic::AtomicBool>,
}

/// While GameMode pins the governor to `performance`, the kernel (intel_pstate /
/// amd-pstate) rejects any EPP other than `performance` with EBUSY. Asking
/// power-profiles-daemon for another profile then fails (and PPD keeps
/// announcing its old profile), so only `performance` is synced to PPD during
/// that time; the rest is synced once GameMode releases the governor (#410).
pub(crate) fn defer_ppd_sync(gamemode_holds_governor: bool, profile: &str) -> bool {
    gamemode_holds_governor && profile != "performance"
}

impl PowerService {
    pub fn set_gamemode_holds_governor(&self, held: bool) {
        self.gamemode_holds_governor
            .store(held, std::sync::atomic::Ordering::SeqCst);
    }

    /// Push the current profile to PPD if a sync was deferred while GameMode
    /// held the governor.
    pub async fn resync_ppd_if_pending(&self) {
        if !self
            .ppd_resync_pending
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return;
        }
        if !self.is_system_power_sync_enabled().await || Self::has_custom_power_manager() {
            return;
        }
        let active = self.current_profile().await;
        info!(
            "[PPD sync] GameMode released the CPU governor; syncing deferred '{}'",
            active
        );
        self.arm_ppd_suppression().await;
        let _ = Self::sync_ppd(&active).await;
    }

    pub async fn check_acpi_healthy() -> bool {
        acpi_is_healthy_at(&PowerSysfsPaths::system(), Arc::new(RealSysfsIo)).await
    }

    pub async fn is_app_profiles_enabled(&self) -> bool {
        self.config.lock().await.app_profiles_enabled
    }

    pub async fn is_ac_auto_switch_enabled(&self) -> bool {
        self.config.lock().await.ac_auto_switch
    }

    pub async fn is_system_power_sync_enabled(&self) -> bool {
        self.config.lock().await.system_power_sync
    }

    pub async fn current_profile(&self) -> String {
        self.config.lock().await.power_profile.clone()
    }

    /// Arm echo suppression so our own `sync_ppd` write doesn't feed back
    /// through the PPD PropertiesChanged listener (#395).
    async fn arm_ppd_suppression(&self) {
        let mut guard = self.ppd_suppress_until.lock().await;
        *guard = Some(std::time::Instant::now() + std::time::Duration::from_millis(1800));
    }

    async fn is_ppd_echo_suppressed(&self) -> bool {
        let guard = self.ppd_suppress_until.lock().await;
        guard.is_some_and(|until| std::time::Instant::now() < until)
    }

    pub async fn set_profile_result(&self, profile: &str, sync_to_ppd: bool) -> Result<(), String> {
        let _guard = self.apply_lock.lock().await;
        let normalized = Self::normalize_profile(profile);

        match self.sync_omen_profile_with(&normalized, sync_to_ppd).await {
            Ok(()) => {
                *self.last_error.lock().await = None;
                {
                    let mut cfg = self.config.lock().await;
                    cfg.power_profile = normalized.clone();
                    cfg.save_to(&self.config_path);
                }
                if self.sysfs_paths.acpi_platform_profile
                    == Path::new("/sys/firmware/acpi/platform_profile")
                {
                    let p = normalized.clone();
                    let sync_epp = !Self::has_custom_power_manager();
                    let svc_recover = self.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
                        Self::sync_gpu_power(&p).await;
                        if sync_epp {
                            let p_epp = p;
                            let _ = tokio::task::spawn_blocking(move || Self::sync_cpu_epp(&p_epp))
                                .await;
                        }
                        let _ = svc_recover.recover_collapsed_rapl_if_needed().await;
                    });
                }
                info!("Power profile set to '{}'", normalized);
                Ok(())
            }
            Err(err_msg) => {
                let real_hw = self.detect_current_profile_with().await;
                {
                    let mut cfg = self.config.lock().await;
                    cfg.power_profile = real_hw;
                }
                *self.last_error.lock().await = Some(err_msg.clone());
                Err(err_msg)
            }
        }
    }

    pub async fn set_profile_internal(&self, profile: &str) -> bool {
        self.set_profile_result(profile, true).await.is_ok()
    }

    /// Handle external `net.hadess.PowerProfiles` `ActiveProfile` updates without
    /// echoing back to `powerprofilesctl` and while suppressing self-triggered signals (#395).
    pub async fn set_profile_from_ppd(&self, profile: &str) -> bool {
        if !self.is_system_power_sync_enabled().await || Self::has_custom_power_manager() {
            debug!(
                "[PPD sync] Ignoring external ActiveProfile '{}' (system_power_sync disabled or external manager active)",
                profile
            );
            return true;
        }
        if self
            .gamemode_holds_governor
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            // PPD cannot apply non-performance profiles while GameMode pins the
            // governor; when the platform profile changes under it, it fails and
            // re-announces its stale profile. Adopting that would undo our (or
            // the user's) switch, so ignore it and resync once released (#410).
            info!(
                "[PPD sync] Ignoring ActiveProfile '{}' while GameMode holds the CPU governor",
                profile
            );
            self.ppd_resync_pending
                .store(true, std::sync::atomic::Ordering::SeqCst);
            return true;
        }
        if self.is_ppd_echo_suppressed().await {
            debug!(
                "[PPD sync] Ignoring echo ActiveProfile '{}' during suppression window",
                profile
            );
            return true;
        }
        let target = Self::normalize_profile(profile);
        let current_hw = self.detect_current_profile_with().await;
        let current_cfg = self.config.lock().await.power_profile.clone();
        if current_hw == target && current_cfg == target {
            return true;
        }
        self.set_profile_result(profile, false).await.is_ok()
    }

    async fn read_current_rapl_limits() -> (Option<u32>, Option<u32>) {
        let p1 = sysfs_read_async(
            "/sys/class/powercap/intel-rapl/intel-rapl:0/constraint_0_power_limit_uw",
        )
        .await
        .and_then(|v| v.parse::<u64>().ok())
        .map(|uw| (uw / 1_000_000) as u32)
        .filter(|&w| (5..=250).contains(&w));
        let p2 = sysfs_read_async(
            "/sys/class/powercap/intel-rapl/intel-rapl:0/constraint_1_power_limit_uw",
        )
        .await
        .and_then(|v| v.parse::<u64>().ok())
        .map(|uw| (uw / 1_000_000) as u32)
        .filter(|&w| (5..=250).contains(&w));
        (p1, p2)
    }

    async fn load_or_capture_boot_rapl_baseline() -> Option<(crate::rapl_baseline::Baseline, bool)>
    {
        let boot_id =
            std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
        let (pl1, pl2) = Self::read_current_rapl_limits().await;
        crate::rapl_baseline::load_or_capture(
            std::path::Path::new("/var/lib/omen-space-daemon/rapl_baseline.json"),
            std::path::Path::new("/run/omen-space/rapl_baseline.json"),
            std::path::Path::new("/var/lib/omen-space/firmware_rapl_baseline.json"),
            boot_id.trim(),
            pl1.zip(pl2),
        )
    }

    pub async fn new() -> Result<Self, Box<dyn std::error::Error>> {
        Self::new_with_paths(
            PathBuf::from(CONFIG_PATH),
            PowerSysfsPaths::system(),
            Arc::new(RealSysfsIo),
            true,
        )
        .await
    }

    pub async fn new_with_paths(
        config_path: PathBuf,
        sysfs_paths: PowerSysfsPaths,
        sysfs_io: Arc<dyn PowerSysfsIo>,
        load_rapl: bool,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let mut config = PowerConfig::load_from(&config_path);
        // Detect real hardware profile on start
        config.power_profile =
            Self::detect_current_profile_for(&sysfs_paths, sysfs_io.as_ref()).await;

        let rapl_baseline = if load_rapl {
            let b = Self::load_or_capture_boot_rapl_baseline().await;
            if !config.pl_enabled {
                if let Some((ref base, _)) = b {
                    config.pl1_w = base.pl1_w;
                    config.pl2_w = base.pl2_w;
                }
            }
            b
        } else {
            None
        };

        let svc = Self {
            config: Arc::new(Mutex::new(config)),
            config_path,
            sysfs_paths,
            sysfs_io,
            rapl_baseline,
            last_error: Arc::new(Mutex::new(None)),
            apply_lock: Arc::new(Mutex::new(())),
            ppd_suppress_until: Arc::new(Mutex::new(None)),
            gamemode_holds_governor: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            ppd_resync_pending: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };

        if load_rapl {
            svc.apply_startup_tuning().await;
        }
        Ok(svc)
    }

    async fn apply_startup_tuning(&self) {
        let cfg = self.config.lock().await.clone();
        if cfg.pl_enabled {
            Self::apply_rapl_limits(cfg.pl1_w, cfg.pl2_w).await;
        }
        let _ = self.recover_collapsed_rapl_if_needed().await;
    }

    // ── Profile detection ──────────────────────────────────────────────────────

    pub(crate) fn format_external_power_manager(
        has_tlp: bool,
        has_auto_cpufreq: bool,
    ) -> Option<String> {
        match (has_tlp, has_auto_cpufreq) {
            (true, true) => Some("TLP & auto-cpufreq".to_string()),
            (true, false) => Some("TLP".to_string()),
            (false, true) => Some("auto-cpufreq".to_string()),
            (false, false) => None,
        }
    }

    fn systemd_unit_active_or_enabled(unit: &str) -> bool {
        if let Ok(status) = std::process::Command::new("systemctl")
            .args(["is-active", "--quiet", unit])
            .status()
        {
            if status.success() {
                return true;
            }
        }
        if let Ok(out) = std::process::Command::new("systemctl")
            .args(["is-enabled", unit])
            .output()
        {
            if out.status.success() {
                let state = String::from_utf8_lossy(&out.stdout);
                let trimmed = state.trim();
                return trimmed == "enabled" || trimmed == "enabled-runtime";
            }
        }
        false
    }

    /// Detect active/enabled TLP or auto-cpufreq with zero-subprocess fast path and 10s cache.
    pub(crate) fn detect_external_power_manager() -> Option<String> {
        type ExtPmCache =
            std::sync::OnceLock<std::sync::Mutex<Option<(std::time::Instant, Option<String>)>>>;
        static EXT_PM_CACHE: ExtPmCache = std::sync::OnceLock::new();
        let cache = EXT_PM_CACHE.get_or_init(|| std::sync::Mutex::new(None));
        let now = std::time::Instant::now();
        if let Ok(guard) = cache.lock() {
            if let Some((ts, ref cached)) = *guard {
                if now.duration_since(ts) < std::time::Duration::from_secs(10) {
                    return cached.clone();
                }
            }
        }

        let tlp_bin = [
            "/usr/bin/tlp",
            "/usr/sbin/tlp",
            "/sbin/tlp",
            "/run/current-system/sw/bin/tlp",
        ]
        .iter()
        .any(|p| Path::new(p).exists());
        let tlp_unit = [
            "/usr/lib/systemd/system/tlp.service",
            "/lib/systemd/system/tlp.service",
            "/etc/systemd/system/tlp.service",
        ]
        .iter()
        .any(|p| Path::new(p).exists());
        let tlp_run = Path::new("/run/tlp").exists();

        let ac_bin = [
            "/usr/bin/auto-cpufreq",
            "/usr/local/bin/auto-cpufreq",
            "/snap/bin/auto-cpufreq",
            "/var/lib/snapd/snap/bin/auto-cpufreq",
            "/opt/auto-cpufreq/venv/bin/auto-cpufreq",
            "/run/current-system/sw/bin/auto-cpufreq",
        ]
        .iter()
        .any(|p| Path::new(p).exists());
        let ac_unit = [
            "/usr/lib/systemd/system/auto-cpufreq.service",
            "/lib/systemd/system/auto-cpufreq.service",
            "/etc/systemd/system/auto-cpufreq.service",
            "/etc/systemd/system/snap.auto-cpufreq.service.service",
        ]
        .iter()
        .any(|p| Path::new(p).exists());
        let ac_run = Path::new("/run/auto-cpufreq.pid").exists()
            || Path::new("/var/run/auto-cpufreq.pid").exists();

        let detected = if !tlp_bin && !tlp_unit && !tlp_run && !ac_bin && !ac_unit && !ac_run {
            None
        } else {
            let has_systemd = Path::new("/run/systemd/system").exists();
            let has_tlp = if tlp_run {
                true
            } else if has_systemd && (tlp_bin || tlp_unit) {
                Self::systemd_unit_active_or_enabled("tlp.service")
            } else {
                tlp_bin
            };
            let has_auto_cpufreq = if ac_run {
                true
            } else if has_systemd && (ac_bin || ac_unit) {
                Self::systemd_unit_active_or_enabled("auto-cpufreq.service")
                    || Self::systemd_unit_active_or_enabled("snap.auto-cpufreq.service.service")
            } else {
                ac_bin
            };
            Self::format_external_power_manager(has_tlp, has_auto_cpufreq)
        };

        if let Ok(mut guard) = cache.lock() {
            *guard = Some((now, detected.clone()));
        }
        detected
    }

    fn has_custom_power_manager() -> bool {
        Self::detect_external_power_manager().is_some()
    }

    // ── PPD two-way sync (fix #283) ────────────────────────────────────────────
    /// Notify power-profiles-daemon of the new profile so desktop environments
    /// (GNOME, KDE, Noctalia, etc.) that subscribe to PPD stay in sync.
    /// Returns `true` when either `powerprofilesctl` or the PPD D-Bus call succeeded.
    async fn sync_ppd_once(ppd_profile: &str) -> Result<(), bool> {
        let mut rejected = false;
        // 1. Try powerprofilesctl CLI (works on most distros).
        let cli_result = tokio::time::timeout(
            tokio::time::Duration::from_secs(3),
            tokio::process::Command::new("powerprofilesctl")
                .args(["set", ppd_profile])
                .output(),
        )
        .await;
        match cli_result {
            Ok(Ok(out)) if out.status.success() => {
                info!("[PPD sync] powerprofilesctl set '{}' OK", ppd_profile);
                return Ok(());
            }
            Ok(Ok(out)) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                if out.status.code() == Some(2) || stderr.contains("choose from ") {
                    rejected = true;
                    log::debug!(
                        "[PPD sync] powerprofilesctl set '{}' unavailable (exit {}): {}",
                        ppd_profile,
                        out.status,
                        stderr.trim()
                    );
                } else {
                    warn!(
                        "[PPD sync] powerprofilesctl set '{}' failed (exit {}): {}",
                        ppd_profile,
                        out.status,
                        stderr.trim()
                    );
                }
            }
            _ => {
                // Not installed or timed out — fall through to D-Bus path.
            }
        }

        // 2. Fallback: D-Bus call to net.hadess.PowerProfiles.
        if let Ok(conn) = zbus::Connection::system().await {
            let result = tokio::time::timeout(
                tokio::time::Duration::from_secs(3),
                conn.call_method(
                    Some("net.hadess.PowerProfiles"),
                    "/net/hadess/PowerProfiles",
                    Some("org.freedesktop.DBus.Properties"),
                    "Set",
                    &(
                        "net.hadess.PowerProfiles",
                        "ActiveProfile",
                        zbus::zvariant::Value::from(ppd_profile),
                    ),
                ),
            )
            .await;
            match result {
                Ok(Ok(_)) => {
                    info!("[PPD sync] D-Bus ActiveProfile set to '{}' OK", ppd_profile);
                    return Ok(());
                }
                Ok(Err(e)) => {
                    let msg = e.to_string();
                    if msg.contains("Invalid")
                        || msg.contains("not valid")
                        || msg.contains("performance")
                    {
                        rejected = true;
                    }
                    if msg.contains("NameHasNoOwner")
                        || msg.contains("ServiceUnknown")
                        || msg.contains("unit is masked")
                    {
                        log::debug!("[PPD sync] PPD service inactive/masked: {}", msg);
                    } else {
                        warn!("[PPD sync] D-Bus call failed: {}", msg);
                    }
                }
                Err(_) => warn!("[PPD sync] D-Bus call to net.hadess.PowerProfiles timed out"),
            }
        }
        Err(rejected)
    }

    async fn sync_ppd(profile: &str) -> bool {
        // Map omen-space profile names to the PPD profile IDs.
        let ppd_profile = match profile {
            "performance" => "performance",
            "power-saver" => "power-saver",
            _ => "balanced",
        };

        match Self::sync_ppd_once(ppd_profile).await {
            Ok(()) => true,
            Err(true) if ppd_profile == "performance" => {
                // Many HP laptops expose only `power-saver` and `balanced` in PPD; fall back to
                // `balanced` so PPD does not remain stuck in `power-saver` after AC reconnect (#398).
                Self::sync_ppd_once("balanced").await.is_ok()
            }
            Err(_) => false,
        }
    }

    async fn detect_current_profile_with(&self) -> String {
        Self::detect_current_profile_for(&self.sysfs_paths, self.sysfs_io.as_ref()).await
    }

    async fn detect_current_profile_for(paths: &PowerSysfsPaths, io: &dyn PowerSysfsIo) -> String {
        // 1. Prefer direct OMEN/ACPI hardware state (never amd-pmf!)
        // so placeholder power-profiles-daemon states never mask the real OMEN mode (#293, #297, #396).
        for p in paths.platform_profile_candidates(io) {
            if let Ok(raw) = io.read_trimmed(&p) {
                return Self::normalize_profile(&raw);
            }
        }
        // Fallback: thermal_profile (both naming styles)
        for p in &paths.thermal_profile_paths {
            if let Ok(raw) = io.read_trimmed(p) {
                if raw.trim() == "1" {
                    return "performance".to_string();
                }
                return "balanced".to_string();
            }
        }

        if paths.acpi_platform_profile == Path::new("/sys/firmware/acpi/platform_profile")
            && !Self::has_custom_power_manager()
        {
            if let Ok(out) = tokio::process::Command::new("system76-power")
                .arg("profile")
                .output()
                .await
            {
                if out.status.success() {
                    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_lowercase();
                    if stdout.contains("performance") {
                        return "performance".to_string();
                    }
                    if stdout.contains("battery") {
                        return "power-saver".to_string();
                    }
                    if stdout.contains("balanced") {
                        return "balanced".to_string();
                    }
                }
            }

            if let Ok(out) = tokio::process::Command::new("powerprofilesctl")
                .arg("get")
                .output()
                .await
            {
                if out.status.success() {
                    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_lowercase();
                    return Self::normalize_profile(&stdout);
                }
            }
        }

        "balanced".to_string()
    }

    async fn get_available_profiles_for(
        paths: &PowerSysfsPaths,
        io: &dyn PowerSysfsIo,
    ) -> Vec<String> {
        for p in paths.platform_profile_candidates(io) {
            if !io.exists(&p) {
                continue;
            }
            for choices_suffix in ["_choices", "-choices"] {
                let choices_path = PathBuf::from(format!("{}{}", p.display(), choices_suffix));
                if let Ok(choices_raw) = io.read_trimmed(&choices_path) {
                    let choices: Vec<String> = choices_raw
                        .split_whitespace()
                        .map(|s| s.trim_matches(|c| c == '[' || c == ']').to_lowercase())
                        .map(|s| Self::normalize_profile(&s))
                        .collect();
                    if !choices.is_empty() {
                        let mut unique = Vec::new();
                        for c in choices {
                            if !unique.contains(&c) {
                                unique.push(c);
                            }
                        }
                        return unique;
                    }
                }
            }
        }

        // Fallback to standard 3 profiles if WMI choices are missing
        vec![
            "power-saver".to_string(),
            "balanced".to_string(),
            "performance".to_string(),
        ]
    }

    fn normalize_profile(raw: &str) -> String {
        match raw.to_lowercase().as_str() {
            "performance" => "performance".to_string(),
            "low-power" | "quiet" | "cool" | "power-saver" => "power-saver".to_string(),
            // "custom" is what the firmware leaves behind when it refuses a
            // write (seen in UMA mode on 8D88, #396). It is not performance:
            // mapping it there made a failed switch report itself as success
            // and the GUI reverted to the wrong card.
            _ => "balanced".to_string(),
        }
    }

    // ── Profile application ────────────────────────────────────────────────────

    /// Writes `platform_profile` / `thermal_profile`, verifies readback from sysfs
    /// so firmware rejections (`EINVAL` in UMA mode on 8D88, or silent no-ops)
    /// fail loudly instead of returning `"OK"`, and only then syncs PPD (#396, #395).
    async fn sync_omen_profile_with(&self, profile: &str, sync_to_ppd: bool) -> Result<(), String> {
        let paths = &self.sysfs_paths;
        let io = self.sysfs_io.as_ref();

        if !acpi_is_healthy_at(paths, self.sysfs_io.clone()).await {
            let msg = format!(
                "Aborted profile switch '{}': ACPI platform_profile is unresponsive (timeout)",
                profile
            );
            warn!("{}", msg);
            return Err(msg);
        }

        let is_real_sys =
            paths.acpi_platform_profile == Path::new("/sys/firmware/acpi/platform_profile");
        let mux_mode = io.read_trimmed(&paths.gpu_mux_mode).ok();
        let is_uma_mode = mux_mode.as_deref() == Some("3");

        let mut platform_found = false;
        let mut platform_ok = false;
        let mut thermal_found = false;
        let mut thermal_ok = false;
        let mut first_error: Option<String> = None;

        for p in paths.platform_profile_candidates(io) {
            if !io.exists(&p) {
                continue;
            }
            platform_found = true;

            let mut choices_raw = String::new();
            for sfx in ["_choices", "-choices"] {
                let cp = PathBuf::from(format!("{}{}", p.display(), sfx));
                if let Ok(raw) = io.read_trimmed(&cp) {
                    choices_raw = raw;
                    break;
                }
            }

            let choices: std::collections::HashSet<String> = if choices_raw.is_empty() {
                std::collections::HashSet::new()
            } else {
                choices_raw
                    .split_whitespace()
                    .map(|s| s.trim_matches(|c| c == '[' || c == ']').to_lowercase())
                    .collect()
            };

            let candidates: &[&str] = match profile.to_lowercase().as_str() {
                "performance" => &["performance"],
                "power-saver" => &["low-power", "quiet", "cool", "power-saver"],
                _ => &["balanced"],
            };

            let to_write = if choices.is_empty() {
                candidates[0]
            } else {
                candidates
                    .iter()
                    .find(|&&c| choices.contains(c))
                    .copied()
                    .unwrap_or_else(|| {
                        if choices.contains("balanced") {
                            "balanced"
                        } else {
                            candidates[0]
                        }
                    })
            };

            let current = io.read_trimmed(&p).ok();
            if current.as_deref() == Some(to_write) {
                info!(
                    "platform_profile='{}' already set via {} — skipping write",
                    to_write,
                    p.display()
                );
                platform_ok = true;
                continue;
            }

            let p_c = p.clone();
            let io_c = self.sysfs_io.clone();
            let val_s = to_write.to_string();
            let write_res = tokio::task::spawn_blocking(move || io_c.write_value(&p_c, &val_s))
                .await
                .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())));

            match write_res {
                Ok(()) => match io.read_trimmed(&p) {
                    Ok(readback)
                        if readback == to_write
                            || Self::normalize_profile(&readback)
                                == Self::normalize_profile(to_write) =>
                    {
                        info!(
                            "Set platform_profile='{}' via {} (verified)",
                            readback,
                            p.display()
                        );
                        platform_ok = true;
                    }
                    Ok(readback) => {
                        let msg = if is_uma_mode {
                            format!(
                                "Firmware did not apply platform_profile='{}' on {} (hardware remained '{}' in UMA/integrated-GPU mode, gpu_mux_mode=3).",
                                to_write,
                                p.display(),
                                readback
                            )
                        } else {
                            format!(
                                "Firmware ignored platform_profile='{}' on {} (readback stayed '{}').",
                                to_write,
                                p.display(),
                                readback
                            )
                        };
                        warn!("{}", msg);
                        if first_error.is_none() {
                            first_error = Some(msg);
                        }
                    }
                    Err(e) => {
                        let msg = format!(
                            "Failed to verify platform_profile readback on {}: {}",
                            p.display(),
                            e
                        );
                        warn!("{}", msg);
                        if first_error.is_none() {
                            first_error = Some(msg);
                        }
                    }
                },
                Err(e) => {
                    let remained = current.unwrap_or_else(|| "unknown".to_string());
                    let is_einval = e.raw_os_error() == Some(libc::EINVAL)
                        || e.kind() == std::io::ErrorKind::InvalidInput;
                    let msg = if is_uma_mode && is_einval {
                        format!(
                            "BIOS rejected platform_profile='{}' on {} ({}): HP firmware disables thermal profile switching in UMA/integrated-GPU mode (gpu_mux_mode=3); hardware remained '{}'. Switch GPU MUX back to Hybrid or Discrete to change power profiles.",
                            to_write,
                            p.display(),
                            e,
                            remained
                        )
                    } else {
                        format!(
                            "Failed to write platform_profile='{}' to {}: {} (hardware remained '{}')",
                            to_write,
                            p.display(),
                            e,
                            remained
                        )
                    };
                    warn!("{}", msg);
                    if first_error.is_none() {
                        first_error = Some(msg);
                    }
                }
            }
        }

        let thermal_val = if profile == "performance" { "1" } else { "0" };
        for p in &paths.thermal_profile_paths {
            if !io.exists(p) {
                continue;
            }
            thermal_found = true;
            let current = io.read_trimmed(p).ok();
            if current.as_deref() == Some(thermal_val) {
                info!(
                    "thermal_profile={} already set via {} — skipping write",
                    thermal_val,
                    p.display()
                );
                thermal_ok = true;
                continue;
            }
            let p_c = p.clone();
            let io_c = self.sysfs_io.clone();
            let val_s = thermal_val.to_string();
            let write_res = tokio::task::spawn_blocking(move || io_c.write_value(&p_c, &val_s))
                .await
                .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())));

            match write_res {
                Ok(()) => match io.read_trimmed(p) {
                    Ok(rb) if rb == thermal_val => {
                        info!("Set thermal_profile={} via {} (verified)", rb, p.display());
                        thermal_ok = true;
                    }
                    Ok(rb) => {
                        let msg = format!(
                            "thermal_profile={} ignored on {} (readback stayed '{}')",
                            thermal_val,
                            p.display(),
                            rb
                        );
                        warn!("{}", msg);
                        if first_error.is_none() {
                            first_error = Some(msg);
                        }
                    }
                    Err(e) => {
                        if first_error.is_none() {
                            first_error = Some(format!(
                                "Failed to read back thermal_profile on {}: {}",
                                p.display(),
                                e
                            ));
                        }
                    }
                },
                Err(e) => {
                    if first_error.is_none() {
                        first_error = Some(format!(
                            "Failed to write thermal_profile={} to {}: {}",
                            thermal_val,
                            p.display(),
                            e
                        ));
                    }
                }
            }
        }

        let hw_found = platform_found || thermal_found;
        let hw_succeeded = if platform_found {
            platform_ok
        } else if thermal_found {
            thermal_ok
        } else {
            false
        };

        let allow_sys_sync =
            self.is_system_power_sync_enabled().await && !Self::has_custom_power_manager();

        if hw_found {
            if !hw_succeeded {
                return Err(first_error
                    .unwrap_or_else(|| format!("Hardware rejected power profile '{}'", profile)));
            }
            let deferred = defer_ppd_sync(
                self.gamemode_holds_governor
                    .load(std::sync::atomic::Ordering::SeqCst),
                profile,
            );
            if is_real_sys && sync_to_ppd && allow_sys_sync && deferred {
                info!(
                    "[PPD sync] deferring '{}' until GameMode releases the CPU governor",
                    profile
                );
                self.ppd_resync_pending
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            } else if is_real_sys && sync_to_ppd && allow_sys_sync {
                self.ppd_resync_pending
                    .store(false, std::sync::atomic::Ordering::SeqCst);
                let s76_profile = match profile {
                    "performance" => "performance",
                    "power-saver" => "battery",
                    _ => "balanced",
                };
                if let Ok(mut child) = tokio::process::Command::new("system76-power")
                    .args(["profile", s76_profile])
                    .spawn()
                {
                    let _ = child.wait().await;
                }
                self.arm_ppd_suppression().await;
                let _ = Self::sync_ppd(profile).await;
            }
            return Ok(());
        }

        // Fallback when no hardware platform_profile/thermal_profile node exists:
        if is_real_sys && allow_sys_sync {
            if sync_to_ppd {
                self.arm_ppd_suppression().await;
                if Self::sync_ppd(profile).await {
                    return Ok(());
                }
            } else {
                return Ok(());
            }
        }

        Err(format!(
            "No OMEN thermal/platform_profile sysfs interface is available to apply '{}'",
            profile
        ))
    }

    /// Sync GPU TGP + PPAB — mirrors Python _sync_kernel_gpu_power().
    async fn sync_gpu_power(profile: &str) {
        let base = if sysfs_exists("/sys/devices/platform/hp-wmi") {
            "/sys/devices/platform/hp-wmi"
        } else {
            "/sys/devices/platform/hp-omen"
        };
        let tgp = format!("{}/gpu_tgp", base);
        let ppab = format!("{}/gpu_ppab", base);
        if !sysfs_exists(&tgp) {
            return;
        }
        match profile {
            "performance" => {
                let _ = sysfs_write_async(&tgp, "1").await;
                let _ = sysfs_write_async(&ppab, "1").await;
            }
            "balanced" => {
                let _ = sysfs_write_async(&tgp, "0").await;
                let _ = sysfs_write_async(&ppab, "1").await;
            }
            _ => {
                let _ = sysfs_write_async(&tgp, "0").await;
                let _ = sysfs_write_async(&ppab, "0").await;
            }
        }
        info!("GPU TGP/PPAB synced for profile '{}'", profile);
    }

    pub async fn set_ac_auto_switch_enabled(&self, enabled: bool) {
        let mut cfg = self.config.lock().await;
        cfg.ac_auto_switch = enabled;
        cfg.save_to(&self.config_path);
        info!("AC/Battery auto-switch set to {}", enabled);
    }

    pub async fn set_system_power_sync_enabled(&self, enabled: bool) {
        {
            let mut cfg = self.config.lock().await;
            cfg.system_power_sync = enabled;
            cfg.save_to(&self.config_path);
        }
        info!("System power management sync set to {}", enabled);
        if enabled
            && self.sysfs_paths.acpi_platform_profile
                == Path::new("/sys/firmware/acpi/platform_profile")
            && !Self::has_custom_power_manager()
        {
            let svc = self.clone();
            tokio::spawn(async move {
                let active = svc.current_profile().await;
                svc.arm_ppd_suppression().await;
                let _ = Self::sync_ppd(&active).await;
            });
        }
    }

    /// Sync CPU `energy_performance_preference` (EPP) under a given `cpufreq` sysfs root so
    /// switching out of Eco / Power Saver never leaves CPUs throttled in `power` EPP (#398).
    pub(crate) fn sync_cpu_epp_in(cpufreq_root: &Path, profile: &str) {
        let candidates: &[&str] = match profile {
            "performance" => &["performance", "balance_performance"],
            "power-saver" | "quiet" | "low-power" => &["power", "balance_power"],
            _ => &["balance_performance", "default", "balance_power"],
        };

        let Ok(entries) = std::fs::read_dir(cpufreq_root) else {
            return;
        };
        for entry in entries.filter_map(Result::ok) {
            let dir = entry.path();
            let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !name.starts_with("policy") || !dir.is_dir() {
                continue;
            }
            let epp_path = dir.join("energy_performance_preference");
            if !epp_path.exists() {
                continue;
            }

            let target = {
                let avail_path = dir.join("energy_performance_available_preferences");
                if let Ok(avail_raw) = std::fs::read_to_string(&avail_path) {
                    let tokens: Vec<&str> = avail_raw.split_whitespace().collect();
                    if tokens.is_empty() {
                        candidates[0]
                    } else {
                        match candidates.iter().copied().find(|c| tokens.contains(c)) {
                            Some(found) => found,
                            None => continue,
                        }
                    }
                } else {
                    candidates[0]
                }
            };

            let already_set = std::fs::read_to_string(&epp_path)
                .ok()
                .is_some_and(|cur| cur.trim() == target);
            if !already_set {
                let _ = std::fs::write(&epp_path, target);
            }
        }
    }

    pub fn sync_cpu_epp(profile: &str) {
        Self::sync_cpu_epp_in(Path::new("/sys/devices/system/cpu/cpufreq"), profile);
    }

    /// Restore full AC performance state after AC attach: optionally switch to `target_profile`,
    /// re-sync PPD + GPU TGP/PPAB + CPU EPP, and unclamp RAPL PL1/PL2 if firmware left them low (#398).
    pub async fn restore_ac_power_state(&self, target_profile: Option<&str>) {
        if let Some(target) = target_profile {
            let _ = self.set_profile_result(target, true).await;
        }
        let active = self.current_profile().await;
        let is_real_sys = self.sysfs_paths.acpi_platform_profile
            == Path::new("/sys/firmware/acpi/platform_profile");
        if !is_real_sys {
            return;
        }

        if !Self::has_custom_power_manager() {
            if self.is_system_power_sync_enabled().await {
                self.arm_ppd_suppression().await;
                let _ = Self::sync_ppd(&active).await;
            }
            let active_epp = active.clone();
            let _ = tokio::task::spawn_blocking(move || Self::sync_cpu_epp(&active_epp)).await;
        }
        Self::sync_gpu_power(&active).await;

        let (pl_enabled, pl1_w, pl2_w) = {
            let cfg = self.config.lock().await;
            (cfg.pl_enabled, cfg.pl1_w, cfg.pl2_w)
        };
        if pl_enabled {
            Self::apply_rapl_limits(pl1_w, pl2_w).await;
        } else if let Some((baseline, _)) = &self.rapl_baseline {
            if baseline.pl1_w >= 35 {
                if let Some(val) = sysfs_read_async(
                    "/sys/class/powercap/intel-rapl/intel-rapl:0/constraint_0_power_limit_uw",
                )
                .await
                {
                    if let Ok(uw) = val.parse::<u64>() {
                        let current_w = (uw / 1_000_000).min(u64::from(u32::MAX)) as u32;
                        if current_w < baseline.pl1_w.saturating_sub(10) {
                            info!(
                                "AC reconnect: RAPL PL1 clamped at {}W (baseline {}W); restoring baseline limits",
                                current_w, baseline.pl1_w
                            );
                            Self::apply_rapl_limits(baseline.pl1_w, baseline.pl2_w).await;
                        }
                    }
                }
            }
        }
        let _ = self.recover_collapsed_rapl_if_needed().await;
    }

    pub(crate) fn resolve_rapl_recovery_targets(&self, cfg: &PowerConfig) -> (u32, u32) {
        if cfg.pl_enabled
            && (5..=250).contains(&cfg.pl1_w)
            && (cfg.pl1_w..=250).contains(&cfg.pl2_w)
        {
            return (cfg.pl1_w, cfg.pl2_w);
        }
        if let Some((baseline, _)) = self
            .rapl_baseline
            .as_ref()
            .filter(|(b, _)| (5..=250).contains(&b.pl1_w) && (b.pl1_w..=250).contains(&b.pl2_w))
        {
            return (baseline.pl1_w, baseline.pl2_w);
        }
        let bounds = self.resolve_power_bounds(None);
        let (hw_max_pl1, hw_max_pl2) = crate::tuning_limits::read_rapl_hw_max_w();
        let pl1 = hw_max_pl1
            .filter(|w| (15..=250).contains(w))
            .unwrap_or(45)
            .clamp(bounds.pl1_min_w, bounds.pl1_max_w);
        let pl2 = hw_max_pl2
            .filter(|w| (pl1..=250).contains(w))
            .unwrap_or_else(|| pl1.saturating_add(20).max(65))
            .clamp(bounds.pl2_min_w.max(pl1), bounds.pl2_max_w);
        (pl1, pl2)
    }

    /// Recover from firmware-induced 0 W (`< 5 W`) RAPL PL1/PL2 collapses on Intel
    /// platforms across both MSR and MMIO powercap domains (#435).
    pub async fn recover_collapsed_rapl_if_needed(&self) -> bool {
        if self.sysfs_paths.acpi_platform_profile
            != Path::new("/sys/firmware/acpi/platform_profile")
        {
            return false;
        }
        let specs = crate::sysmon::get_hardware_specs();
        if specs.cpu_spec.to_uppercase().contains("AMD") {
            return false;
        }
        let cfg = self.config.lock().await.clone();
        let (target_pl1, target_pl2) = self.resolve_rapl_recovery_targets(&cfg);
        tokio::task::spawn_blocking(move || {
            let roots = [
                Path::new("/sys/class/powercap/intel-rapl/intel-rapl:0"),
                Path::new("/sys/class/powercap/intel-rapl-mmio/intel-rapl-mmio:0"),
            ];
            recover_collapsed_rapl_in(&roots, target_pl1, target_pl2)
        })
        .await
        .unwrap_or(false)
    }

    // ── Intel RAPL power limits ────────────────────────────────────────────────

    fn resolve_power_bounds(
        &self,
        current_pl: Option<(u32, u32)>,
    ) -> crate::tuning_limits::PowerLimitBounds {
        let specs = crate::sysmon::get_hardware_specs();
        let caps =
            crate::capabilities::detect(&specs.board_name, &specs.product_name, &specs.cpu_spec);
        let hw_rapl_max = crate::tuning_limits::read_rapl_hw_max_w();
        let baseline = self.rapl_baseline.as_ref().map(|(b, _)| (b.pl1_w, b.pl2_w));
        crate::tuning_limits::resolve_power_limits(
            &caps,
            &specs.cpu_spec,
            &specs.product_name,
            hw_rapl_max,
            baseline,
            current_pl,
        )
    }

    async fn apply_rapl_limits(pl1: u32, pl2: u32) {
        let specs = crate::sysmon::get_hardware_specs();
        let is_amd = specs.cpu_spec.to_uppercase().contains("AMD");

        if is_amd {
            let mw1 = pl1 * 1000;
            let mw2 = pl2 * 1000;
            let _ = tokio::process::Command::new("ryzenadj")
                .arg(format!("--stapm-limit={}", mw1))
                .arg(format!("--slow-limit={}", mw1))
                .arg(format!("--fast-limit={}", mw2))
                .output()
                .await;
            info!("AMD RyzenAdj limits set: STAPM/Slow={}W Fast={}W", pl1, pl2);
        } else {
            let rapl1 = "/sys/class/powercap/intel-rapl/intel-rapl:0/constraint_0_power_limit_uw";
            let rapl2 = "/sys/class/powercap/intel-rapl/intel-rapl:0/constraint_1_power_limit_uw";
            let pl1_uw = (u64::from(pl1) * 1_000_000).to_string();
            let pl2_uw = (u64::from(pl2) * 1_000_000).to_string();
            if sysfs_exists(rapl1) {
                let _ = sysfs_write_async(rapl1, &pl1_uw).await;
            }
            if sysfs_exists(rapl2) {
                let _ = sysfs_write_async(rapl2, &pl2_uw).await;
            }
            info!("Intel RAPL limits set: PL1={}W PL2={}W", pl1, pl2);
        }
    }
}

// ── D-Bus interface ────────────────────────────────────────────────────────────

#[interface(name = "org.hp.omen.Power")]
impl PowerService {
    /// GetPowerProfile — returns JSON matching Python GetPowerProfile().
    async fn get_power_profile(&self) -> String {
        let cfg = self.config.lock().await.clone();
        let mut active = self.detect_current_profile_with().await;

        let available_profiles =
            Self::get_available_profiles_for(&self.sysfs_paths, self.sysfs_io.as_ref()).await;
        let has_hw_profile_node = self.sysfs_paths.any_hw_node_exists(self.sysfs_io.as_ref());

        // If hardware doesn't expose a sysfs profile readback node (e.g. #297 on 8786 when
        // stock hp-wmi is loaded) or doesn't support power-saver/performance natively in PPD,
        // report the user-selected profile so the UI doesn't bounce back to "Balanced" (#293, #297).
        if !has_hw_profile_node && !cfg.power_profile.is_empty() {
            active = Self::normalize_profile(&cfg.power_profile);
        } else if active == "balanced" {
            if cfg.power_profile == "power-saver"
                && !available_profiles
                    .iter()
                    .any(|c| c == "power-saver" || c == "low-power" || c == "quiet" || c == "cool")
            {
                active = "power-saver".to_string();
            } else if cfg.power_profile == "performance"
                && !available_profiles.iter().any(|c| c == "performance")
            {
                active = "performance".to_string();
            }
        }

        let mut real_pl1 = cfg.pl1_w;
        let mut real_pl2 = cfg.pl2_w;
        if let Some(val) = sysfs_read_async(
            "/sys/class/powercap/intel-rapl/intel-rapl:0/constraint_0_power_limit_uw",
        )
        .await
        {
            if let Ok(uw) = val.parse::<u64>() {
                real_pl1 = (uw / 1_000_000).min(u64::from(u32::MAX)) as u32;
            }
        }
        if let Some(val) = sysfs_read_async(
            "/sys/class/powercap/intel-rapl/intel-rapl:0/constraint_1_power_limit_uw",
        )
        .await
        {
            if let Ok(uw) = val.parse::<u64>() {
                real_pl2 = (uw / 1_000_000).min(u64::from(u32::MAX)) as u32;
            }
        }

        let (gpu_ctgp, gpu_ppab) = read_gpu_boost_state().await;
        let pl_bounds = self.resolve_power_bounds(Some((real_pl1, real_pl2)));

        let last_error = self.last_error.lock().await.clone();
        let json = serde_json::json!({
            "available": true,
            "active": active,
            "profiles": available_profiles,
            "app_profiles_enabled": cfg.app_profiles_enabled,
            "app_profiles": cfg.app_profiles,
            "active_app": null,
            "last_error": last_error,
            "undervolt_mv": cfg.undervolt_mv,
            "tcc_offset": cfg.tcc_offset,
            "pl1_w": real_pl1,
            "pl2_w": real_pl2,
            "pl1_min_w": pl_bounds.pl1_min_w,
            "pl1_max_w": pl_bounds.pl1_max_w,
            "pl2_min_w": pl_bounds.pl2_min_w,
            "pl2_max_w": pl_bounds.pl2_max_w,
            "power_limits_source": pl_bounds.source,
            "boot_pl1_w": self.rapl_baseline.as_ref().map(|(b,_)| b.pl1_w),
            "boot_pl2_w": self.rapl_baseline.as_ref().map(|(b,_)| b.pl2_w),
            "baseline_available": self.rapl_baseline.is_some(),
            "baseline_provenance": self.rapl_baseline.as_ref().map(|(b,_)| &b.provenance),
            "baseline_persisted": self.rapl_baseline.as_ref().is_some_and(|(_,persisted)| *persisted),
            "pl_enabled": cfg.pl_enabled,
            // Legacy field: never written by any code path, always 0. Kept for
            // JSON compatibility; use gpu_ctgp / gpu_ppab for the live state.
            "gpu_w": cfg.gpu_w,
            "gpu_ctgp": gpu_ctgp,
            "gpu_ppab": gpu_ppab,
            "ac_auto_switch": cfg.ac_auto_switch,
            "system_power_sync": cfg.system_power_sync,
            "external_power_manager": Self::detect_external_power_manager(),
        });
        json.to_string()
    }
    async fn set_ac_auto_switch(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        enabled: bool,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Everyday,
            "change power settings",
            "SetAcAutoSwitch",
            &format!("enabled={enabled:?}"),
        )
        .await?;

        Ok(self.set_ac_auto_switch_inner(enabled).await)
    }
    async fn set_system_power_sync(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        enabled: bool,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Everyday,
            "change power settings",
            "SetSystemPowerSync",
            &format!("enabled={enabled:?}"),
        )
        .await?;

        Ok(self.set_system_power_sync_inner(enabled).await)
    }

    /// SetPowerProfile — applies and verifies hardware profile, returning a D-Bus
    /// error (`Failed`) whenever firmware rejects or ignores the write (#396).
    async fn set_power_profile(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        profile: String,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Everyday,
            "change the performance profile",
            "SetPowerProfile",
            &format!("profile={profile:?}"),
        )
        .await?;
        self.set_power_profile_inner(profile).await
    }

    /// SetPowerLimits — mirrors Python SetPowerLimits(enabled, pl1, pl2).
    async fn set_power_limits(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        enabled: bool,
        pl1: i32,
        pl2: i32,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Sensitive,
            "change CPU power limits",
            "SetPowerLimits",
            &format!("enabled={enabled:?} pl1={pl1:?} pl2={pl2:?}"),
        )
        .await?;
        Ok(self.set_power_limits_inner(enabled, pl1, pl2).await)
    }

    /// SetUndervolt — mirrors Python SetUndervolt(mv).
    /// Saves to config; actual MSR write done by undervolt.rs.
    async fn set_undervolt(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        mv: i32,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Sensitive,
            "change the undervolt setting",
            "SetUndervolt",
            &format!("mv={mv:?}"),
        )
        .await?;
        Ok(self.set_undervolt_inner(mv).await)
    }

    /// SetTccOffset — mirrors Python SetTccOffset(val).
    async fn set_tcc_offset(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        val: i32,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Sensitive,
            "change the CPU temperature limit",
            "SetTccOffset",
            &format!("val={val:?}"),
        )
        .await?;
        Ok(self.set_tcc_offset_inner(val).await)
    }

    /// SetAppProfilesEnabled — mirrors Python SetAppProfilesEnabled(enabled).
    async fn set_app_profiles_enabled(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        enabled: bool,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Everyday,
            "change app profiles",
            "SetAppProfilesEnabled",
            &format!("enabled={enabled:?}"),
        )
        .await?;
        Ok(self.set_app_profiles_enabled_inner(enabled).await)
    }

    /// SetAppProfiles — mirrors Python SetAppProfiles(profiles_json).
    async fn set_app_profiles(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        profiles_json: String,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Everyday,
            "change app profiles",
            "SetAppProfiles",
            &format!("profiles_json={profiles_json:?}"),
        )
        .await?;
        Ok(self.set_app_profiles_inner(profiles_json).await)
    }

    async fn ping(&self) -> String {
        "OK".to_string()
    }
}

/// Bodies of the D-Bus methods above that check authorization (Security
/// step 2). The D-Bus methods call these after `authz::require`; daemon-
/// internal callers and tests call them directly.
impl PowerService {
    pub(crate) async fn set_power_limits_inner(&self, enabled: bool, pl1: i32, pl2: i32) -> String {
        let (target_pl1, target_pl2) = if enabled {
            let live_pl = if self.sysfs_paths.acpi_platform_profile
                == Path::new("/sys/firmware/acpi/platform_profile")
            {
                let (cur_pl1, cur_pl2) = Self::read_current_rapl_limits().await;
                cur_pl1.zip(cur_pl2)
            } else {
                None
            };
            let bounds = self.resolve_power_bounds(live_pl);
            if !(bounds.pl1_min_w as i32..=bounds.pl1_max_w as i32).contains(&pl1) {
                warn!(
                    "SetPowerLimits: pl1={}W out of device range [{}W, {}W]",
                    pl1, bounds.pl1_min_w, bounds.pl1_max_w
                );
                return format!(
                    "FAIL: pl1={}W out of device range [{}W, {}W]",
                    pl1, bounds.pl1_min_w, bounds.pl1_max_w
                );
            }
            if !(bounds.pl2_min_w as i32..=bounds.pl2_max_w as i32).contains(&pl2) {
                warn!(
                    "SetPowerLimits: pl2={}W out of device range [{}W, {}W]",
                    pl2, bounds.pl2_min_w, bounds.pl2_max_w
                );
                return format!(
                    "FAIL: pl2={}W out of device range [{}W, {}W]",
                    pl2, bounds.pl2_min_w, bounds.pl2_max_w
                );
            }
            let pl2 = pl2.max(pl1); // clamp: pl2 must >= pl1
            (pl1 as u32, pl2 as u32)
        } else if let Some((b, _)) = &self.rapl_baseline {
            (b.pl1_w, b.pl2_w)
        } else {
            return "FAIL: no observed power-limit baseline is available".to_string();
        };

        {
            let mut cfg = self.config.lock().await;
            cfg.pl_enabled = enabled;
            cfg.pl1_w = target_pl1;
            cfg.pl2_w = target_pl2;
            cfg.save_to(&self.config_path);
        }

        Self::apply_rapl_limits(target_pl1, target_pl2).await;
        let _ = self.recover_collapsed_rapl_if_needed().await;

        info!(
            "SetPowerLimits: enabled={}, PL1={}W, PL2={}W",
            enabled, target_pl1, target_pl2
        );
        "OK".to_string()
    }

    pub(crate) async fn set_undervolt_inner(&self, mv: i32) -> String {
        let mv = mv.clamp(-250, 250);
        let mut cfg = self.config.lock().await;
        cfg.undervolt_mv = mv;
        cfg.save_to(&self.config_path);
        info!(
            "SetUndervolt: {}mV (saved; apply via undervolt service)",
            mv
        );
        "OK".to_string()
    }

    pub(crate) async fn set_tcc_offset_inner(&self, val: i32) -> String {
        let val = val.clamp(0, 15);
        let mut cfg = self.config.lock().await;
        cfg.tcc_offset = val;
        cfg.save_to(&self.config_path);
        info!("SetTccOffset: {} (saved)", val);
        "OK".to_string()
    }

    pub(crate) async fn set_ac_auto_switch_inner(&self, enabled: bool) -> String {
        self.set_ac_auto_switch_enabled(enabled).await;
        "OK".to_string()
    }

    pub(crate) async fn set_system_power_sync_inner(&self, enabled: bool) -> String {
        self.set_system_power_sync_enabled(enabled).await;
        "OK".to_string()
    }

    pub(crate) async fn set_power_profile_inner(
        &self,
        profile: String,
    ) -> zbus::fdo::Result<String> {
        match self.set_profile_result(&profile, true).await {
            Ok(()) => Ok("OK".to_string()),
            Err(err_msg) => {
                let is_tr = std::env::var("LANG").unwrap_or_default().starts_with("tr");
                let title = if is_tr {
                    "Güç Profili Değiştirilemedi"
                } else {
                    "Failed to Change Power Profile"
                };
                warn!("{}", err_msg);
                crate::notifier::DesktopNotifier::notify_error(title, &err_msg).await;
                Err(zbus::fdo::Error::Failed(err_msg))
            }
        }
    }

    pub(crate) async fn set_app_profiles_enabled_inner(&self, enabled: bool) -> String {
        let mut cfg = self.config.lock().await;
        cfg.app_profiles_enabled = enabled;
        cfg.save_to(&self.config_path);
        info!("SetAppProfilesEnabled: {}", enabled);
        "OK".to_string()
    }

    pub(crate) async fn set_app_profiles_inner(&self, profiles_json: String) -> String {
        match serde_json::from_str::<HashMap<String, serde_json::Value>>(&profiles_json) {
            Ok(data) => {
                let mut cfg = self.config.lock().await;
                cfg.app_profiles = data;
                cfg.save_to(&self.config_path);
                info!("SetAppProfiles: updated {} entries", cfg.app_profiles.len());
                "OK".to_string()
            }
            Err(e) => {
                warn!("SetAppProfiles: JSON parse error: {}", e);
                "FAIL".to_string()
            }
        }
    }
}

#[cfg(test)]
mod gpu_boost_tests {
    use super::parse_sysfs_bool;

    #[test]
    fn parses_hp_wmi_boolean_attributes() {
        assert_eq!(parse_sysfs_bool(Some("1")), Some(true));
        assert_eq!(parse_sysfs_bool(Some("0\n")), Some(false));
        assert_eq!(parse_sysfs_bool(Some("Y")), Some(true));
        assert_eq!(parse_sysfs_bool(Some("")), None);
        assert_eq!(parse_sysfs_bool(Some("80")), None);
        assert_eq!(parse_sysfs_bool(None), None);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[derive(Default)]
    pub(crate) struct MockSysfsState {
        files: BTreeMap<PathBuf, String>,
        einval_paths: Vec<PathBuf>,
        silent_noop_paths: Vec<PathBuf>,
        class_dirs: Vec<PathBuf>,
        writes: Vec<(PathBuf, String)>,
    }

    #[derive(Clone, Default)]
    pub(crate) struct MockSysfsIo(Arc<std::sync::Mutex<MockSysfsState>>);

    impl MockSysfsIo {
        pub(crate) fn set_file(&self, path: impl AsRef<Path>, val: &str) {
            self.0
                .lock()
                .unwrap()
                .files
                .insert(path.as_ref().to_path_buf(), val.to_string());
        }

        fn fail_einval(&self, path: impl AsRef<Path>) {
            self.0
                .lock()
                .unwrap()
                .einval_paths
                .push(path.as_ref().to_path_buf());
        }

        fn make_silent_noop(&self, path: impl AsRef<Path>) {
            self.0
                .lock()
                .unwrap()
                .silent_noop_paths
                .push(path.as_ref().to_path_buf());
        }

        fn add_class_dir(&self, dir: impl AsRef<Path>) {
            self.0
                .lock()
                .unwrap()
                .class_dirs
                .push(dir.as_ref().to_path_buf());
        }

        fn writes(&self) -> Vec<(PathBuf, String)> {
            self.0.lock().unwrap().writes.clone()
        }
    }

    impl PowerSysfsIo for MockSysfsIo {
        fn exists(&self, path: &Path) -> bool {
            self.0.lock().unwrap().files.contains_key(path)
        }

        fn read_trimmed(&self, path: &Path) -> std::io::Result<String> {
            self.0
                .lock()
                .unwrap()
                .files
                .get(path)
                .map(|s| s.trim().to_string())
                .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "missing"))
        }

        fn write_value(&self, path: &Path, value: &str) -> std::io::Result<()> {
            let mut st = self.0.lock().unwrap();
            st.writes.push((path.to_path_buf(), value.to_string()));
            if st.einval_paths.iter().any(|p| p == path) {
                return Err(std::io::Error::from_raw_os_error(libc::EINVAL));
            }
            if !st.files.contains_key(path) {
                return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "missing"));
            }
            if st.silent_noop_paths.iter().any(|p| p == path) {
                // Accepts write cleanly without changing firmware state.
                return Ok(());
            }
            st.files.insert(path.to_path_buf(), value.to_string());
            Ok(())
        }

        fn list_class_profiles(&self, _dir: &Path) -> Vec<PathBuf> {
            self.0.lock().unwrap().class_dirs.clone()
        }
    }

    pub(crate) fn mock_paths(root: &Path) -> PowerSysfsPaths {
        PowerSysfsPaths {
            acpi_platform_profile: root.join("acpi/platform_profile"),
            hp_wmi_platform_profile: root.join("hp-wmi/platform_profile"),
            hp_wmi_platform_profile_hyphen: root.join("hp-wmi/platform-profile"),
            class_platform_profile_dir: root.join("class/platform-profile"),
            thermal_profile_paths: vec![root.join("hp-wmi/thermal_profile")],
            gpu_mux_mode: root.join("hp-wmi/gpu_mux_mode"),
        }
    }

    #[tokio::test]
    async fn sim_8d88_uma_einval_fails_loudly_and_ignores_amd_pmf() {
        let dir = std::env::temp_dir().join(format!("omen-power-8d88-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cfg_path = dir.join("power.json");
        let paths = mock_paths(&dir);
        let io = MockSysfsIo::default();

        // Simulate 8D88 in UMA mode (gpu_mux_mode=3): acpi platform_profile stays balanced
        // and rejects writes with EINVAL, while amd-pmf sits on platform-profile-1.
        io.set_file(&paths.acpi_platform_profile, "balanced");
        io.set_file(
            dir.join("acpi/platform_profile_choices"),
            "low-power balanced performance",
        );
        io.fail_einval(&paths.acpi_platform_profile);
        io.set_file(&paths.gpu_mux_mode, "3");

        let amd_pmf_dir = paths.class_platform_profile_dir.join("platform-profile-1");
        io.add_class_dir(&amd_pmf_dir);
        io.set_file(amd_pmf_dir.join("name"), "amd-pmf");
        io.set_file(amd_pmf_dir.join("profile"), "low-power");

        let svc = PowerService::new_with_paths(
            cfg_path.clone(),
            paths.clone(),
            Arc::new(io.clone()),
            false,
        )
        .await
        .unwrap();

        let err = svc
            .set_profile_result("power-saver", true)
            .await
            .expect_err("EINVAL in UMA mode must fail loudly (#396)");
        assert!(err.contains("gpu_mux_mode=3"), "err was: {}", err);
        assert!(
            io.writes()
                .iter()
                .all(|(p, _)| p != &amd_pmf_dir.join("profile")),
            "amd-pmf must never be written"
        );

        let state_json: serde_json::Value =
            serde_json::from_str(&svc.get_power_profile().await).unwrap();
        assert_eq!(state_json["active"], "balanced");
        assert!(
            state_json["last_error"]
                .as_str()
                .is_some_and(|s| s.contains("UMA")),
            "GetPowerProfile must report last_error: {}",
            state_json
        );
        assert!(
            !cfg_path.exists(),
            "rejected profile must not persist to power.json"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn sim_silent_firmware_noop_is_caught_by_readback_verification() {
        let dir = std::env::temp_dir().join(format!("omen-power-noop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = mock_paths(&dir);
        let io = MockSysfsIo::default();

        io.set_file(&paths.acpi_platform_profile, "balanced");
        io.set_file(
            dir.join("acpi/platform_profile_choices"),
            "low-power balanced performance",
        );
        io.make_silent_noop(&paths.acpi_platform_profile);

        let svc = PowerService::new_with_paths(dir.join("power.json"), paths, Arc::new(io), false)
            .await
            .unwrap();

        let err = svc
            .set_profile_result("performance", true)
            .await
            .expect_err("silent firmware no-op must fail readback check (#396)");
        assert!(
            err.contains("readback stayed 'balanced'") || err.contains("remained 'balanced'"),
            "unexpected msg: {}",
            err
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ppd_announcements_are_ignored_while_gamemode_holds_governor() {
        let dir = std::env::temp_dir().join(format!("omen-power-gm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = mock_paths(&dir);
        let io = MockSysfsIo::default();
        io.set_file(&paths.acpi_platform_profile, "balanced");
        io.set_file(
            dir.join("acpi/platform_profile_choices"),
            "low-power balanced performance",
        );
        let svc = PowerService::new_with_paths(
            dir.join("power.json"),
            paths.clone(),
            Arc::new(io.clone()),
            false,
        )
        .await
        .unwrap();
        svc.set_profile_result("power-saver", false).await.unwrap();

        // PPD re-announcing its stale "performance" mid-game must not undo the switch (#410).
        svc.set_gamemode_holds_governor(true);
        let writes_before = io.writes().len();
        assert!(svc.set_profile_from_ppd("performance").await);
        assert_eq!(svc.current_profile().await, "power-saver");
        assert_eq!(io.writes().len(), writes_before);
        assert!(svc
            .ppd_resync_pending
            .load(std::sync::atomic::Ordering::SeqCst));

        // Once released, PPD changes are followed again.
        svc.set_gamemode_holds_governor(false);
        *svc.ppd_suppress_until.lock().await = None;
        assert!(svc.set_profile_from_ppd("balanced").await);
        assert_eq!(svc.current_profile().await, "balanced");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn sim_valid_switch_verifies_readback_and_suppresses_ppd_echo_loop() {
        let dir = std::env::temp_dir().join(format!("omen-power-ok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cfg_path = dir.join("power.json");
        let paths = mock_paths(&dir);
        let io = MockSysfsIo::default();

        io.set_file(&paths.acpi_platform_profile, "balanced");
        io.set_file(
            dir.join("acpi/platform_profile_choices"),
            "low-power balanced performance",
        );

        let svc = PowerService::new_with_paths(
            cfg_path.clone(),
            paths.clone(),
            Arc::new(io.clone()),
            false,
        )
        .await
        .unwrap();

        // Successful switch persists and clears last_error
        svc.set_profile_result("performance", true).await.unwrap();
        assert_eq!(svc.current_profile().await, "performance");
        let state_json: serde_json::Value =
            serde_json::from_str(&svc.get_power_profile().await).unwrap();
        assert_eq!(state_json["active"], "performance");
        assert!(state_json["last_error"].is_null());

        // Arm suppression (as real sync_ppd does) -> immediate echo back to "balanced" MUST be ignored (#395)
        svc.arm_ppd_suppression().await;
        let writes_before = io.writes().len();
        assert!(svc.set_profile_from_ppd("balanced").await);
        assert_eq!(
            svc.current_profile().await,
            "performance",
            "echo during suppression window must not oscillate back to balanced"
        );
        assert_eq!(io.writes().len(), writes_before);

        // Once suppression expires, an external PPD change updates hardware without extra writes if repeated
        *svc.ppd_suppress_until.lock().await = None;
        assert!(svc.set_profile_from_ppd("power-saver").await);
        assert_eq!(svc.current_profile().await, "power-saver");
        let count_after = io.writes().len();
        assert!(svc.set_profile_from_ppd("power-saver").await);
        assert_eq!(
            io.writes().len(),
            count_after,
            "idempotent PPD signal must not re-write sysfs"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sim_epp_sync_restores_cpu_preference_out_of_power_saver() {
        let dir = std::env::temp_dir().join(format!("omen-epp-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p0 = dir.join("policy0");
        let p1 = dir.join("policy1");
        std::fs::create_dir_all(&p0).unwrap();
        std::fs::create_dir_all(&p1).unwrap();

        std::fs::write(
            p0.join("energy_performance_available_preferences"),
            "default performance balance_performance balance_power power\n",
        )
        .unwrap();
        std::fs::write(p0.join("energy_performance_preference"), "power\n").unwrap();
        std::fs::write(
            p1.join("energy_performance_available_preferences"),
            "performance balance_performance power\n",
        )
        .unwrap();
        std::fs::write(p1.join("energy_performance_preference"), "power\n").unwrap();

        PowerService::sync_cpu_epp_in(&dir, "balanced");
        assert_eq!(
            std::fs::read_to_string(p0.join("energy_performance_preference")).unwrap(),
            "balance_performance"
        );
        assert_eq!(
            std::fs::read_to_string(p1.join("energy_performance_preference")).unwrap(),
            "balance_performance"
        );

        PowerService::sync_cpu_epp_in(&dir, "performance");
        assert_eq!(
            std::fs::read_to_string(p0.join("energy_performance_preference")).unwrap(),
            "performance"
        );
        assert_eq!(
            std::fs::read_to_string(p1.join("energy_performance_preference")).unwrap(),
            "performance"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The firmware leaves platform_profile at "custom" when it rejects a
    /// write (UMA mode on 8D88, #396). It must not be read back as
    /// "performance": that made a failed switch look applied and the GUI
    /// reverted to the Performance card instead of the real mode.
    #[test]
    fn firmware_custom_profile_maps_to_balanced_not_performance() {
        assert_eq!(PowerService::normalize_profile("custom"), "balanced");
        assert_eq!(PowerService::normalize_profile("custom\n"), "balanced");
        assert_eq!(
            PowerService::normalize_profile("PERFORMANCE"),
            "performance"
        );
        assert_eq!(PowerService::normalize_profile("low-power"), "power-saver");
    }

    #[test]
    fn external_power_manager_formatting_identifies_tlp_and_auto_cpufreq() {
        assert_eq!(
            PowerService::format_external_power_manager(false, false),
            None
        );
        assert_eq!(
            PowerService::format_external_power_manager(true, false).as_deref(),
            Some("TLP")
        );
        assert_eq!(
            PowerService::format_external_power_manager(false, true).as_deref(),
            Some("auto-cpufreq")
        );
        assert_eq!(
            PowerService::format_external_power_manager(true, true).as_deref(),
            Some("TLP & auto-cpufreq")
        );
    }

    #[tokio::test]
    async fn sim_system_power_sync_toggle_controls_ppd_listener_and_persists() {
        let dir = std::env::temp_dir().join(format!("omen-power-syssync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cfg_path = dir.join("power.json");
        let paths = mock_paths(&dir);
        let io = MockSysfsIo::default();

        io.set_file(&paths.acpi_platform_profile, "balanced");
        io.set_file(
            dir.join("acpi/platform_profile_choices"),
            "low-power balanced performance",
        );

        let svc = PowerService::new_with_paths(
            cfg_path.clone(),
            paths.clone(),
            Arc::new(io.clone()),
            false,
        )
        .await
        .unwrap();

        assert!(!svc.is_ac_auto_switch_enabled().await);
        assert!(svc.is_system_power_sync_enabled().await);

        // Disable system power sync -> incoming PPD ActiveProfile events must be ignored
        svc.set_system_power_sync_enabled(false).await;
        assert!(!svc.is_system_power_sync_enabled().await);
        assert!(svc.set_profile_from_ppd("power-saver").await);
        assert_eq!(svc.current_profile().await, "balanced");
        assert_eq!(
            io.read_trimmed(&paths.acpi_platform_profile).unwrap(),
            "balanced"
        );

        let state_json: serde_json::Value =
            serde_json::from_str(&svc.get_power_profile().await).unwrap();
        assert_eq!(state_json["system_power_sync"], false);
        assert_eq!(state_json["ac_auto_switch"], false);

        // Re-enable system power sync -> PPD ActiveProfile updates hardware/config again
        svc.set_system_power_sync_enabled(true).await;
        assert!(svc.is_system_power_sync_enabled().await);
        assert!(svc.set_profile_from_ppd("power-saver").await);
        assert_eq!(svc.current_profile().await, "power-saver");
        assert_eq!(
            io.read_trimmed(&paths.acpi_platform_profile).unwrap(),
            "low-power"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn real_sysfs_io_skips_hp_wmi_platform_profile_directory_and_writes_acpi_profile() {
        let dir = std::env::temp_dir().join(format!("omen-power-614-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = mock_paths(&dir);

        // Linux 6.14+: /sys/devices/platform/hp-wmi/platform-profile is a directory.
        let hp_sub = paths
            .hp_wmi_platform_profile_hyphen
            .join("platform-profile-0");
        std::fs::create_dir_all(&hp_sub).unwrap();
        std::fs::write(hp_sub.join("profile"), "balanced\n").unwrap();

        // /sys/class/platform-profile exposes hp-wmi (and amd-pmf which must be ignored).
        let hp_class_dir = paths.class_platform_profile_dir.join("platform-profile-0");
        let amd_class_dir = paths.class_platform_profile_dir.join("platform-profile-1");
        std::fs::create_dir_all(&hp_class_dir).unwrap();
        std::fs::create_dir_all(&amd_class_dir).unwrap();
        std::fs::write(hp_class_dir.join("name"), "hp-wmi\n").unwrap();
        std::fs::write(hp_class_dir.join("profile"), "balanced\n").unwrap();
        std::fs::write(amd_class_dir.join("name"), "amd-pmf\n").unwrap();
        std::fs::write(amd_class_dir.join("profile"), "low-power\n").unwrap();

        // /sys/firmware/acpi/platform_profile is absent initially: health check must still pass
        // instead of failing with EISDIR on the hp-wmi/platform-profile directory.
        assert!(!RealSysfsIo.exists(&paths.hp_wmi_platform_profile_hyphen));
        assert!(acpi_is_healthy_at(&paths, Arc::new(RealSysfsIo)).await);

        std::fs::create_dir_all(paths.acpi_platform_profile.parent().unwrap()).unwrap();
        std::fs::write(&paths.acpi_platform_profile, "balanced\n").unwrap();
        let choices_path = dir.join("acpi/platform_profile_choices");
        std::fs::write(choices_path, "low-power balanced performance\n").unwrap();

        let candidates = paths.platform_profile_candidates(&RealSysfsIo);
        assert!(!candidates.contains(&paths.hp_wmi_platform_profile_hyphen));
        assert!(candidates.contains(&paths.acpi_platform_profile));
        assert!(candidates.contains(&hp_class_dir.join("profile")));
        assert!(!candidates.contains(&amd_class_dir.join("profile")));

        let svc = PowerService::new_with_paths(
            dir.join("power.json"),
            paths.clone(),
            Arc::new(RealSysfsIo),
            false,
        )
        .await
        .unwrap();
        let res = svc.set_profile_result("performance", false).await;
        assert!(res.is_ok(), "must skip dir and write files: {:?}", res);
        let acpi_val = std::fs::read_to_string(&paths.acpi_platform_profile).unwrap();
        assert_eq!(acpi_val.trim(), "performance");
        let class_val = std::fs::read_to_string(hp_class_dir.join("profile")).unwrap();
        assert_eq!(class_val.trim(), "performance");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recover_collapsed_rapl_restores_zero_limits_on_msr_and_mmio_only() {
        let dir = std::env::temp_dir().join(format!("omen-rapl-recover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let msr_dir = dir.join("intel-rapl:0");
        let mmio_dir = dir.join("intel-rapl-mmio:0");
        let disabled_dir = dir.join("disabled:0");
        std::fs::create_dir_all(&msr_dir).unwrap();
        std::fs::create_dir_all(&mmio_dir).unwrap();
        std::fs::create_dir_all(&disabled_dir).unwrap();

        std::fs::write(msr_dir.join("enabled"), "1\n").unwrap();
        std::fs::write(msr_dir.join("constraint_0_power_limit_uw"), "0\n").unwrap();
        std::fs::write(msr_dir.join("constraint_1_power_limit_uw"), "0\n").unwrap();

        std::fs::write(mmio_dir.join("enabled"), "1\n").unwrap();
        std::fs::write(mmio_dir.join("constraint_0_power_limit_uw"), "0\n").unwrap();
        std::fs::write(mmio_dir.join("constraint_1_power_limit_uw"), "115000000\n").unwrap();

        std::fs::write(disabled_dir.join("enabled"), "0\n").unwrap();
        std::fs::write(disabled_dir.join("constraint_0_power_limit_uw"), "0\n").unwrap();
        std::fs::write(disabled_dir.join("constraint_1_power_limit_uw"), "0\n").unwrap();

        let roots = [
            msr_dir.as_path(),
            mmio_dir.as_path(),
            disabled_dir.as_path(),
        ];
        assert!(recover_collapsed_rapl_in(&roots, 55, 95));

        assert_eq!(
            std::fs::read_to_string(msr_dir.join("constraint_0_power_limit_uw")).unwrap(),
            "55000000"
        );
        assert_eq!(
            std::fs::read_to_string(msr_dir.join("constraint_1_power_limit_uw")).unwrap(),
            "95000000"
        );
        assert_eq!(
            std::fs::read_to_string(mmio_dir.join("constraint_0_power_limit_uw")).unwrap(),
            "55000000"
        );
        // Healthy PL2 on MMIO domain must stay untouched.
        assert_eq!(
            std::fs::read_to_string(mmio_dir.join("constraint_1_power_limit_uw"))
                .unwrap()
                .trim(),
            "115000000"
        );
        // Disabled domain must not be modified.
        assert_eq!(
            std::fs::read_to_string(disabled_dir.join("constraint_0_power_limit_uw"))
                .unwrap()
                .trim(),
            "0"
        );

        // Second pass finds everything healthy (>= 5 W) and makes no writes.
        assert!(!recover_collapsed_rapl_in(&roots, 55, 95));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn resolve_rapl_recovery_targets_respects_priority() {
        let dir = std::env::temp_dir().join(format!("omen-rapl-target-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = mock_paths(&dir);
        let io = MockSysfsIo::default();
        io.set_file(&paths.acpi_platform_profile, "balanced");

        let cfg_path = dir.join("power.json");
        let mut svc = PowerService::new_with_paths(cfg_path, paths, Arc::new(io), false)
            .await
            .unwrap();

        let mut cfg = PowerConfig {
            pl_enabled: true,
            pl1_w: 60,
            pl2_w: 100,
            ..PowerConfig::default()
        };
        assert_eq!(svc.resolve_rapl_recovery_targets(&cfg), (60, 100));

        cfg.pl_enabled = false;
        svc.rapl_baseline = Some((
            crate::rapl_baseline::Baseline {
                pl1_w: 75,
                pl2_w: 115,
                provenance: crate::rapl_baseline::Provenance::FirstObserved,
            },
            true,
        ));
        assert_eq!(svc.resolve_rapl_recovery_targets(&cfg), (75, 115));

        svc.rapl_baseline = None;
        let (fallback_pl1, fallback_pl2) = svc.resolve_rapl_recovery_targets(&cfg);
        assert!(fallback_pl1 >= 15 && fallback_pl2 >= fallback_pl1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn set_power_limits_enforces_bounds_and_clamps_pl2_ge_pl1() {
        let dir = std::env::temp_dir().join(format!("omen-pl-enforce-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = mock_paths(&dir);
        let io = MockSysfsIo::default();
        io.set_file(&paths.acpi_platform_profile, "balanced");

        let cfg_path = dir.join("power.json");
        let svc = PowerService::new_with_paths(cfg_path, paths, Arc::new(io), false)
            .await
            .unwrap();

        let bounds = svc.resolve_power_bounds(None);
        let too_low = bounds.pl1_min_w as i32 - 1;
        let bad_res = svc
            .set_power_limits_inner(true, too_low, bounds.pl2_min_w as i32)
            .await;
        assert!(bad_res.starts_with("FAIL:"), "got {}", bad_res);

        let high_pl1 = bounds.pl1_max_w.min(bounds.pl2_max_w) as i32;
        let low_pl2 = bounds.pl2_min_w as i32;
        if high_pl1 > low_pl2 {
            let ok_res = svc.set_power_limits_inner(true, high_pl1, low_pl2).await;
            assert_eq!(ok_res, "OK");
            let cfg = svc.config.lock().await;
            assert!(cfg.pl_enabled);
            assert_eq!(cfg.pl1_w, high_pl1 as u32);
            assert_eq!(cfg.pl2_w, high_pl1 as u32);
        }

        let no_base = svc.set_power_limits_inner(false, 45, 80).await;
        assert!(no_base.starts_with("FAIL:"), "got {}", no_base);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod gamemode_ppd_tests {
    use super::defer_ppd_sync;

    #[test]
    fn only_non_performance_profiles_are_deferred_while_gamemode_holds_governor() {
        assert!(!defer_ppd_sync(false, "balanced"));
        assert!(!defer_ppd_sync(false, "power-saver"));
        assert!(!defer_ppd_sync(true, "performance"));
        assert!(defer_ppd_sync(true, "balanced"));
        assert!(defer_ppd_sync(true, "power-saver"));
    }
}
