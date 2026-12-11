use log::{info, warn};
/// Undervolt service - matches Python intel_undervolt.py feature-for-feature.
///
/// D-Bus interface: com.yyl.hpmanager.undervolt (backward compat) +
///                  org.hp.omen.Undervolt (new canonical name)
///
/// Methods exposed:
///   SetOffset(plane: s, offset_mv: i) -> resp: s
///   GetState()  -> j: s   (offsets per plane + TCC + availability)
///   SetTccOffset(val: i)  -> resp: s
///   ReadOffsets()         -> j: s   (live read from MSR)
///   Ping()                -> resp: s
///
/// Intel MSR 0x150 layout matches intel_undervolt.py exactly:
///   pack_offset(plane, offset) = (1<<63) | (plane<<40) | (1<<36) | (1<<32) | offset_bits
///   offset_bits = 0xFFE00000 & ((x & 0xFFF) << 21)  where x = round(mV * 1.024)
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;
use tokio::sync::Mutex;
use zbus::interface;

const CONFIG_PATH: &str = "/etc/omen-space/undervolt.json";

// Intel MSR addresses matching intel_undervolt.py ADDRESSES
const MSR_VOLTAGE_OFFSETS: u64 = 0x150;
const MSR_TEMPERATURE: u64 = 0x1a2;

// Voltage plane indices matching Python PLANES dict
const PLANE_CORE: u32 = 0;
const PLANE_GPU: u32 = 1;
const PLANE_CACHE: u32 = 2;
const PLANE_UNCORE: u32 = 3;
const PLANE_ANALOGIO: u32 = 4;

fn plane_index(plane: &str) -> Option<u32> {
    match plane.to_lowercase().as_str() {
        "core" => Some(PLANE_CORE),
        "gpu" => Some(PLANE_GPU),
        "cache" => Some(PLANE_CACHE),
        "uncore" => Some(PLANE_UNCORE),
        "analogio" => Some(PLANE_ANALOGIO),
        _ => None,
    }
}

// ── MSR math — direct port of intel_undervolt.py ──────────────────────────────

/// convert_offset(mV) → offset bits
/// Python: convert_rounded_offset(round(mV * 1.024))
fn convert_offset(mv: i32) -> u64 {
    let rounded = (mv as f64 * 1.024).round() as i32;
    // convert_rounded_offset
    0xFFE00000u64 & (((rounded as u64) & 0xFFF) << 21)
}

/// pack_offset(plane, offset_bits) for write
/// Python: (1<<63) | (plane<<40) | (1<<36) | (1<<32) | offset
fn pack_offset_write(plane: u32, offset_bits: u64) -> u64 {
    (1u64 << 63) | ((plane as u64) << 40) | (1u64 << 36) | (1u64 << 32) | offset_bits
}

/// pack_offset(plane) for read (no offset bits, no write flag)
fn pack_offset_read(plane: u32) -> u64 {
    (1u64 << 63) | ((plane as u64) << 40) | (1u64 << 36)
}

/// unconvert_offset: offset bits → mV (approximate)
fn unconvert_offset(bits: u64) -> f64 {
    let x = (bits >> 21) as i32;
    let rounded = if x <= 1024 { x } else { -(2048 - x) };
    rounded as f64 / 1.024
}

/// unpack_offset: from MSR read response → mV
fn unpack_offset(msr_response: u64) -> f64 {
    let plane_index = msr_response >> 40;
    let offset_bits = msr_response ^ (plane_index << 40);
    unconvert_offset(offset_bits)
}

// ── MSR I/O ───────────────────────────────────────────────────────────────────

fn msr_path(cpu: usize) -> String {
    format!("/dev/cpu/{}/msr", cpu)
}

fn count_cpus() -> usize {
    static CPU_COUNT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CPU_COUNT.get_or_init(|| {
        (0..256)
            .filter(|&i| Path::new(&msr_path(i)).exists())
            .count()
            .max(1)
    })
}

fn write_msr(val: u64, addr: u64) -> bool {
    let cpu_count = count_cpus();
    let mut ok = false;
    for cpu in 0..cpu_count {
        let path = msr_path(cpu);
        if let Ok(mut f) = OpenOptions::new().write(true).open(&path) {
            if f.seek(SeekFrom::Start(addr)).is_ok() {
                let bytes = val.to_le_bytes();
                if f.write_all(&bytes).is_ok() {
                    ok = true;
                }
            }
        }
    }
    ok
}

fn read_msr(addr: u64, cpu: usize) -> Option<u64> {
    let path = msr_path(cpu);
    let mut f = File::open(&path).ok()?;
    f.seek(SeekFrom::Start(addr)).ok()?;
    let mut buf = [0u8; 8];
    f.read_exact(&mut buf).ok()?;
    Some(u64::from_le_bytes(buf))
}

fn ensure_msr_module() {
    if !Path::new("/dev/cpu/0/msr").exists() {
        let _ = std::process::Command::new("modprobe").arg("msr").output();
    }
}

// ── Config ─────────────────────────────────────────────────────────────────────

#[derive(Serialize, Deserialize, Debug, Clone)]
pub(crate) struct UndervoltConfig {
    offsets: HashMap<String, i32>,
    tcc_offset: i32,
    pending_confirmation: bool,
}

impl Default for UndervoltConfig {
    fn default() -> Self {
        let mut offsets = HashMap::new();
        for p in ["core", "gpu", "cache", "uncore", "analogio"] {
            offsets.insert(p.to_string(), 0);
        }
        Self {
            offsets,
            tcc_offset: 0,
            pending_confirmation: false,
        }
    }
}

impl UndervoltConfig {
    /// Settings backup: parse an imported `undervolt.json` section. Offsets in a
    /// backup were confirmed on the machine that exported them, so the crash
    /// guard flag is cleared (otherwise the next start would zero them again).
    pub(crate) fn validate_backup_section(
        value: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let mut cfg: Self = serde_json::from_value(value).map_err(|e| e.to_string())?;
        cfg.pending_confirmation = false;
        serde_json::to_value(cfg).map_err(|e| e.to_string())
    }

    /// TuningStartupRecoveryGuard: the flag is set while offsets are applied
    /// and cleared only by a clean shutdown (or an explicit `Confirm`). If it is
    /// still set at startup, the previous session crashed, froze or lost power
    /// with offsets applied: zero them. Returns the planes that were non-zero,
    /// or `None` if there was nothing to recover.
    fn recover_after_unclean_shutdown(&mut self) -> Option<Vec<String>> {
        if !self.pending_confirmation {
            return None;
        }
        let mut was_set: Vec<String> = self
            .offsets
            .iter()
            .filter(|(_, &mv)| mv != 0)
            .map(|(p, _)| p.clone())
            .collect();
        was_set.sort();
        for mv in self.offsets.values_mut() {
            *mv = 0;
        }
        self.pending_confirmation = false;
        Some(was_set)
    }

    /// Offsets are applied for this session.
    fn arm(&mut self) {
        self.pending_confirmation = true;
    }

    /// Clean shutdown. Returns true if the flag was set (config needs saving).
    fn disarm_on_clean_shutdown(&mut self) -> bool {
        std::mem::replace(&mut self.pending_confirmation, false)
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
}

// ── Service ───────────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct UndervoltService {
    config: Arc<Mutex<UndervoltConfig>>,
    available: bool,
    is_amd: bool,
    voltage_locked: bool,
    /// Large offsets being tried out (Security step 4).
    trial: Arc<Mutex<Option<Trial>>>,
    /// A write was ignored by the CPU (readback mismatch): locked by BIOS.
    bios_locked: Arc<std::sync::atomic::AtomicBool>,
}

// ── Trial window for large offsets (Security tab, step 4) ────────────────────

/// Seconds a large offset is kept before it is reverted, unless `Confirm`ed.
pub const TRIAL_SECS: u64 = 60;
/// Intel: offsets below this (mV) are tried first.
pub const TRIAL_THRESHOLD_INTEL_MV: i32 = -50;
/// AMD Curve Optimizer: counts below this are tried first.
pub const TRIAL_THRESHOLD_AMD: i32 = -15;

#[derive(Debug, Clone)]
pub(crate) struct Trial {
    id: u64,
    deadline: std::time::Instant,
    /// (plane, value to go back to), in the order they joined the trial.
    revert: Vec<(String, i32)>,
}

/// A new offset needs the trial window when it is large and goes further
/// than the value it replaces (making it smaller never needs one).
pub(crate) fn needs_trial(is_amd: bool, previous: i32, new: i32) -> bool {
    let threshold = if is_amd {
        TRIAL_THRESHOLD_AMD
    } else {
        TRIAL_THRESHOLD_INTEL_MV
    };
    new < threshold && new < previous
}

/// Add a plane to the running trial (or start one), keeping the first
/// value to go back to. Returns the new trial id.
pub(crate) fn join_trial(
    trial: &mut Option<Trial>,
    plane: &str,
    previous: i32,
    next_id: u64,
) -> u64 {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(TRIAL_SECS);
    let t = trial.get_or_insert_with(|| Trial {
        id: next_id,
        deadline,
        revert: Vec::new(),
    });
    if !t.revert.iter().any(|(p, _)| p == plane) {
        t.revert.push((plane.to_string(), previous));
    }
    t.id = next_id;
    t.deadline = deadline;
    next_id
}

/// A plane on trial was set again. If the new value wouldn't need a trial
/// compared with the value the trial goes back to (e.g. "Revert now" or a
/// smaller offset), it leaves the trial; the trial ends when none are left.
pub(crate) fn leave_trial(trial: &mut Option<Trial>, is_amd: bool, plane: &str, new: i32) {
    let Some(t) = trial.as_mut() else { return };
    t.revert
        .retain(|(p, back_to)| p != plane || needs_trial(is_amd, *back_to, new));
    if t.revert.is_empty() {
        *trial = None;
    }
}

static TRIAL_IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Why voltage offsets can't be changed, if they can't.
pub(crate) fn lock_reason(
    available: bool,
    voltage_locked: bool,
    lockdown: Option<&str>,
    bios_locked: bool,
) -> Option<&'static str> {
    if !available {
        Some("unavailable")
    } else if voltage_locked {
        Some("cpu_model")
    } else if lockdown.is_some_and(|m| m != "none") {
        Some("kernel_lockdown")
    } else if bios_locked {
        Some("bios")
    } else {
        None
    }
}

pub(crate) fn kernel_lockdown_mode() -> Option<String> {
    std::fs::read_to_string("/sys/kernel/security/lockdown")
        .ok()
        .and_then(|r| crate::security::parse_lockdown(&r))
}

pub(crate) fn is_cpu_voltage_locked(cpu_spec: &str) -> bool {
    let cpu_upper = cpu_spec.to_uppercase();
    if cpu_upper.contains("AMD") {
        return false;
    }
    // Intel Core Ultra (Meteor Lake / Arrow Lake / Lunar Lake, including HX SKUs)
    // does not support legacy FIVR MSR 0x150 voltage offsets (#338).
    if cpu_upper.contains("CORE ULTRA") || cpu_upper.contains("ULTRA ") {
        return true;
    }
    let is_unlocked_hx =
        cpu_upper.contains("HX") || cpu_upper.contains("HK") || cpu_upper.contains("-K ");
    let is_locked_gen = cpu_upper.contains("12TH GEN")
        || cpu_upper.contains("13TH GEN")
        || cpu_upper.contains("14TH GEN")
        || cpu_upper.contains("I5-12")
        || cpu_upper.contains("I7-12")
        || cpu_upper.contains("I9-12")
        || cpu_upper.contains("I5-13")
        || cpu_upper.contains("I7-13")
        || cpu_upper.contains("I9-13")
        || cpu_upper.contains("I5-14")
        || cpu_upper.contains("I7-14")
        || cpu_upper.contains("I9-14");
    is_locked_gen && !is_unlocked_hx
}

const INTEL_TCC_SYSFS_PATH: &str = "/sys/bus/pci/devices/0000:00:04.0/tcc_offset_degree_celsius";

/// Read `(tj_max, hw_tcc_offset, tcc_locked)` from Intel MSR 0x1a2 (`MSR_IA32_TEMPERATURE_TARGET`)
/// and/or the kernel's `processor_thermal_device_pci` sysfs node.
/// MSR 0x1a2 layout on modern Intel:
///   - Bit 31: Locked (1 = locked by BIOS/firmware until reset)
///   - Bits 29:24: TCC Activation Offset (6-bit unsigned degree offset)
///   - Bits 23:16: Temperature Target / TjMax (8-bit °C, e.g. 100 or 105)
fn read_intel_tcc_hw() -> (i32, Option<i32>, bool) {
    let mut tj_max = 100;
    let mut hw_offset = None;
    let mut locked = false;

    if let Some(raw) = read_msr(MSR_TEMPERATURE, 0) {
        locked = ((raw >> 31) & 1) != 0;
        let tj = ((raw >> 16) & 0xFF) as i32;
        if (70..=130).contains(&tj) {
            tj_max = tj;
        }
        let off = ((raw >> 24) & 0x3F) as i32;
        hw_offset = Some(off);
    }

    if let Ok(s) = std::fs::read_to_string(INTEL_TCC_SYSFS_PATH) {
        if let Ok(sysfs_off) = s.trim().parse::<i32>() {
            if sysfs_off >= 0 {
                hw_offset = Some(sysfs_off);
            }
        }
    }

    (tj_max, hw_offset, locked)
}

fn has_ryzenadj() -> bool {
    const COMMON_PATHS: &[&str] = &[
        "/usr/bin/ryzenadj",
        "/usr/local/bin/ryzenadj",
        "/bin/ryzenadj",
        "/usr/sbin/ryzenadj",
        "/usr/local/sbin/ryzenadj",
    ];

    if COMMON_PATHS.iter().any(|path| Path::new(path).is_file()) {
        return true;
    }

    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths)
                .map(|dir| dir.join("ryzenadj"))
                .any(|path| path.is_file())
        })
        .unwrap_or(false)
}

impl UndervoltService {
    pub async fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let specs = crate::sysmon::get_hardware_specs();
        let is_amd = specs.cpu_spec.to_uppercase().contains("AMD");
        let voltage_locked = is_cpu_voltage_locked(&specs.cpu_spec);
        ensure_msr_module();

        let available = if is_amd {
            has_ryzenadj()
        } else {
            Path::new("/dev/cpu/0/msr").exists() || Path::new(INTEL_TCC_SYSFS_PATH).exists()
        };

        let config = UndervoltConfig::load();

        let svc = Self {
            config: Arc::new(Mutex::new(config)),
            available,
            is_amd,
            voltage_locked,
            trial: Arc::new(Mutex::new(None)),
            bios_locked: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };

        if available {
            svc.check_startup_recovery().await;
            if svc.apply_all_offsets().await > 0 {
                // Re-arm the crash guard for this session: the offsets are kept
                // only if it ends with a clean shutdown (`mark_clean_shutdown`).
                let mut cfg = svc.config.lock().await;
                cfg.arm();
                cfg.save();
            }
            svc.restore_saved_tcc_offset().await;
        } else {
            if is_amd {
                warn!("Undervolt: ryzenadj is not installed. AMD tuning unavailable.");
            } else {
                warn!("Undervolt: /dev/cpu/0/msr not available (is msr module loaded?)");
            }
        }

        Ok(svc)
    }

    /// Re-apply the saved voltage offsets. Returns how many non-zero offsets
    /// were applied.
    async fn apply_all_offsets(&self) -> usize {
        if self.voltage_locked {
            info!("Undervolt: CPU voltage control is hardware-locked on this SKU; skipping MSR 0x150 startup restore (#313).");
            return 0;
        }
        let mut applied = 0;
        let cfg = self.config.lock().await.clone();
        for (plane, &mv) in &cfg.offsets {
            if mv == 0 {
                continue;
            }
            if self.is_amd {
                if plane == "core" {
                    let count = mv.clamp(-30, 30);
                    let _ = std::process::Command::new("ryzenadj")
                        .arg(format!("--set-coall={}", count))
                        .output();
                    info!("Undervolt: AMD Curve Optimizer restored to {}", count);
                    applied += 1;
                }
            } else {
                if let Some(idx) = plane_index(plane) {
                    let bits = convert_offset(mv);
                    let val = pack_offset_write(idx, bits);
                    if write_msr(val, MSR_VOLTAGE_OFFSETS) {
                        info!("Undervolt: restored {} = {}mV", plane, mv);
                        applied += 1;
                    } else {
                        warn!("Undervolt: failed to restore {} = {}mV", plane, mv);
                    }
                }
            }
        }
        applied
    }

    /// The TCC offset lives in MSR 0x1a2, which firmware resets on every boot, so a saved
    /// offset was silently lost after a reboot while the config still showed it. Re-apply it
    /// at startup. Only a non-zero saved value is restored: 0 is also the "never set" default,
    /// and writing it could lower a firmware-provided offset.
    async fn restore_saved_tcc_offset(&self) {
        let saved = self.config.lock().await.tcc_offset;
        if !Self::should_restore_tcc(
            saved,
            if self.is_amd {
                None
            } else {
                read_intel_tcc_hw().1
            },
        ) {
            return;
        }
        let result = self.set_tcc_offset_inner(saved).await;
        if result == "OK" {
            info!("Undervolt: restored saved TCC offset {}°C", saved);
        } else {
            warn!(
                "Undervolt: could not restore saved TCC offset {}°C: {}",
                saved, result
            );
        }
    }

    pub(crate) fn should_restore_tcc(saved: i32, hw_offset: Option<i32>) -> bool {
        saved > 0 && hw_offset != Some(saved)
    }

    async fn check_startup_recovery(&self) {
        let mut cfg = self.config.lock().await;
        let Some(was_set) = cfg.recover_after_unclean_shutdown() else {
            return;
        };
        warn!(
            "Undervolt: the last session with voltage offsets did not end with a clean shutdown (crash, freeze or power loss)."
        );
        warn!("Undervolt: TuningStartupRecoveryGuard triggered. Resetting all offsets to 0.");
        cfg.save();
        drop(cfg);
        // A full crash or power loss resets the CPU anyway, but if only the
        // daemon died the old offsets are still applied in hardware: write 0
        // explicitly so the CPU matches the reset config.
        if self.voltage_locked {
            return;
        }
        for plane in was_set {
            if self.is_amd {
                if plane == "core" {
                    let _ = std::process::Command::new("ryzenadj")
                        .arg("--set-coall=0")
                        .output();
                }
            } else if let Some(idx) = plane_index(&plane) {
                if write_msr(
                    pack_offset_write(idx, convert_offset(0)),
                    MSR_VOLTAGE_OFFSETS,
                ) {
                    info!("Undervolt: reset {} to 0mV in hardware", plane);
                } else {
                    warn!("Undervolt: could not reset {} to 0mV in hardware", plane);
                }
            }
        }
    }

    /// Clean daemon shutdown (normal reboot / power-off / service stop): the
    /// offsets survived the session, so they are kept for the next boot.
    /// A crash, freeze or power loss never gets here, so the flag stays set and
    /// the next start resets the offsets (`check_startup_recovery`).
    pub async fn mark_clean_shutdown(&self) {
        // An offset still on trial was never confirmed: don't carry it over.
        if let Some(t) = self.trial.lock().await.take() {
            self.revert_planes(&t.revert, "reverted (not confirmed before shutdown)")
                .await;
        }
        let mut cfg = self.config.lock().await;
        if cfg.disarm_on_clean_shutdown() {
            cfg.save();
            info!("Undervolt: clean shutdown; keeping voltage offsets for the next boot.");
        }
    }

    fn detect_external_controller(&self) -> Option<String> {
        let procs = ["intel-undervolt", "throttled", "thermald"];
        for p in procs {
            if let Ok(output) = std::process::Command::new("pgrep")
                .arg("-x")
                .arg(p)
                .output()
            {
                if output.status.success() {
                    return Some(
                        if p == "thermald" {
                            "thermald (may override TCC)"
                        } else {
                            p
                        }
                        .to_string(),
                    );
                }
            }
        }
        None
    }

    fn resolve_bounds(
        &self,
        tj_max: i32,
        current_core: Option<i32>,
        current_cache: Option<i32>,
        current_tcc: Option<i32>,
    ) -> crate::tuning_limits::UndervoltBounds {
        let specs = crate::sysmon::get_hardware_specs();
        let caps =
            crate::capabilities::detect(&specs.board_name, &specs.product_name, &specs.cpu_spec);
        let kernel_tcc_max = if self.is_amd {
            None
        } else {
            crate::tuning_limits::read_intel_tcc_cooling_max()
        };
        crate::tuning_limits::resolve_undervolt_limits(
            &caps,
            &specs.cpu_spec,
            self.is_amd,
            tj_max,
            kernel_tcc_max,
            current_core,
            current_cache,
            current_tcc,
        )
    }

    fn live_tj_max(&self) -> (i32, Option<i32>, bool) {
        if self.is_amd {
            let specs = crate::sysmon::get_hardware_specs();
            (
                crate::tuning_limits::read_amd_tj_max_c(&specs.cpu_spec),
                None,
                false,
            )
        } else {
            read_intel_tcc_hw()
        }
    }
}

// ── D-Bus interface ────────────────────────────────────────────────────────────

#[interface(name = "org.hp.omen.Undervolt")]
impl UndervoltService {
    /// SetOffset(plane, offset_mv) — write voltage offset to Intel MSR 0x150.
    /// Mirrors Python intel_undervolt.set_offset().
    async fn set_offset(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        plane: String,
        offset_mv: i32,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Sensitive,
            "change CPU voltage offsets",
            "SetOffset",
            &format!("plane={plane:?} offset_mv={offset_mv:?}"),
        )
        .await?;
        Ok(self.set_offset_inner(plane, offset_mv).await)
    }

    /// SetTccOffset(val) — write Intel TCC (thermal throttle) offset to native sysfs or MSR 0x1a2,
    /// or AMD RyzenAdj `--tctl-temp` relative to detected TjMax.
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

    /// GetState — returns persisted offsets and live MSR reads if available.
    async fn get_state(&self) -> String {
        let cfg = self.config.lock().await.clone();
        let external = self.detect_external_controller();
        let mut warning = None;
        if let Some(ref ext) = external {
            warning = Some(format!(
                "External controller detected: {}. This may conflict with Omen Space.",
                ext
            ));
        }
        if self.is_amd && !self.available {
            warning = Some("RyzenAdj is not installed. Please install ryzenadj to use AMD Undervolting & Power Limits.".to_string());
        }

        let (tj_max, hw_tcc_offset, tcc_locked) = self.live_tj_max();
        let trial_remaining = self.trial.lock().await.as_ref().map(|t| {
            t.deadline
                .saturating_duration_since(std::time::Instant::now())
                .as_secs()
        });
        let effective_tcc = hw_tcc_offset.unwrap_or(cfg.tcc_offset);
        let bounds = self.resolve_bounds(
            tj_max,
            cfg.offsets.get("core").copied(),
            cfg.offsets.get("cache").copied(),
            Some(effective_tcc),
        );

        let json = serde_json::json!({
            "available": self.available,
            "is_amd": self.is_amd,
            "voltage_locked": self.voltage_locked,
            "offsets": cfg.offsets,
            "core_min": bounds.core_min,
            "core_max": bounds.core_max,
            "core_step": bounds.core_step,
            "cache_min": bounds.cache_min,
            "cache_max": bounds.cache_max,
            "cache_step": bounds.cache_step,
            "co_supported": bounds.co_supported,
            "tcc_offset": effective_tcc,
            "saved_tcc_offset": cfg.tcc_offset,
            "hw_tcc_offset": hw_tcc_offset,
            "tcc_locked": tcc_locked,
            "tcc_min": bounds.tcc_min,
            "tcc_max": bounds.tcc_max,
            "tj_max": bounds.tj_max,
            "limits_source": bounds.source,
            "external_controller": external,
            "warning": warning,
            "trial_remaining_s": trial_remaining,
            "trial_secs": TRIAL_SECS,
            "lock_reason": lock_reason(
                self.available,
                self.voltage_locked,
                kernel_lockdown_mode().as_deref(),
                self.bios_locked.load(std::sync::atomic::Ordering::Relaxed),
            ),
        });
        json.to_string()
    }

    /// ReadOffsets — live read of all plane offsets from MSR 0x150.
    async fn read_offsets(&self) -> String {
        if !self.available {
            return serde_json::json!({ "error": "MSR/Ryzenadj not available" }).to_string();
        }
        let mut result = serde_json::Map::new();
        if self.is_amd {
            let cfg = self.config.lock().await.clone();
            for (plane, &val) in &cfg.offsets {
                result.insert(plane.to_string(), (val as f64).into());
            }
            let (tj_max, _, _) = self.live_tj_max();
            result.insert(
                "tcc_target_c".into(),
                ((tj_max - cfg.tcc_offset).max(0) as u64).into(),
            );
        } else {
            if !self.voltage_locked {
                for (plane, idx) in &[
                    ("core", PLANE_CORE),
                    ("gpu", PLANE_GPU),
                    ("cache", PLANE_CACHE),
                    ("uncore", PLANE_UNCORE),
                ] {
                    let read_req = pack_offset_read(*idx);
                    if write_msr(read_req, MSR_VOLTAGE_OFFSETS) {
                        if let Some(resp) = read_msr(MSR_VOLTAGE_OFFSETS, 0) {
                            let mv = unpack_offset(resp);
                            result.insert(plane.to_string(), mv.into());
                        }
                    }
                }
            }
            let (tj_max, hw_off, locked) = read_intel_tcc_hw();
            let off = hw_off.unwrap_or(0);
            result.insert("tj_max_c".into(), (tj_max as i64).into());
            result.insert("tcc_offset_c".into(), (off as i64).into());
            result.insert("tcc_locked".into(), locked.into());
            result.insert("tcc_target_c".into(), ((tj_max - off).max(0) as u64).into());
        }
        serde_json::Value::Object(result).to_string()
    }

    async fn ping(&self) -> String {
        "OK".to_string()
    }

    /// Keep voltage offsets that are on trial (they are reverted after
    /// `TRIAL_SECS` otherwise).
    async fn confirm(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Sensitive,
            "confirm voltage offsets",
            "Confirm",
            "",
        )
        .await?;
        Ok(self.confirm_inner().await)
    }
}

/// Bodies of the D-Bus methods above that check authorization (Security
/// step 2). The D-Bus methods call these after `authz::require`; daemon-
/// internal callers and tests call them directly.
impl UndervoltService {
    pub(crate) async fn set_offset_inner(&self, plane: String, offset_mv: i32) -> String {
        let Some(idx) = plane_index(&plane) else {
            warn!("SetOffset: unknown plane '{}'", plane);
            return "FAIL".to_string();
        };

        if !self.available {
            warn!("SetOffset: MSR or ryzenadj not available");
            return "FAIL".to_string();
        }

        let (tj_max, _, _) = self.live_tj_max();
        let bounds = self.resolve_bounds(tj_max, None, None, None);
        if self.is_amd && !bounds.co_supported {
            warn!("SetOffset: Curve Optimizer is not supported on this AMD processor");
            return "FAIL: Curve Optimizer is not supported on this AMD processor".to_string();
        }
        let (min_v, max_v) = if plane.eq_ignore_ascii_case("core") {
            (bounds.core_min, bounds.core_max)
        } else {
            (bounds.cache_min, bounds.cache_max)
        };
        let mv = offset_mv.clamp(min_v, max_v);

        if self.voltage_locked {
            if mv == 0 {
                return "OK".to_string();
            }
            warn!("SetOffset: rejected plane='{}' val={}mV — CPU voltage offsets are hardware-locked on this processor (#313)", plane, mv);
            return "FAIL: CPU voltage offset is locked by hardware on this processor".to_string();
        }

        // Avoid touching MSR 0x150 when asked to set 0 mV and the saved offset for this plane is already 0 (#313).
        if mv == 0 {
            let prev = self
                .config
                .lock()
                .await
                .offsets
                .get(&plane.to_lowercase())
                .copied()
                .unwrap_or(0);
            if prev == 0 {
                return "OK".to_string();
            }
        }

        if let Err(e) = self.write_plane(&plane, idx, mv) {
            return e;
        }

        // Persist with pending confirmation (TuningStartupRecoveryGuard)
        let previous = {
            let mut cfg = self.config.lock().await;
            let previous = cfg.offsets.insert(plane.to_lowercase(), mv).unwrap_or(0);
            cfg.pending_confirmation = true;
            cfg.save();
            previous
        };
        if needs_trial(self.is_amd, previous, mv) {
            self.start_trial(&plane.to_lowercase(), previous).await;
        } else {
            leave_trial(
                &mut *self.trial.lock().await,
                self.is_amd,
                &plane.to_lowercase(),
                mv,
            );
        }

        info!("SetOffset: plane='{}' val={}", plane, mv);
        "OK".to_string()
    }

    pub(crate) async fn set_tcc_offset_inner(&self, val: i32) -> String {
        if !self.available {
            return "FAIL: TCC offset interface unavailable".to_string();
        }

        let (tj_max, hw_off, locked) = self.live_tj_max();
        let bounds = self.resolve_bounds(tj_max, None, None, hw_off);
        let val = val.clamp(bounds.tcc_min, bounds.tcc_max);

        if self.is_amd {
            let max_temp = (bounds.tj_max - val).max(65);
            let ok = std::process::Command::new("ryzenadj")
                .arg(format!("--tctl-temp={}", max_temp))
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            if !ok {
                return "FAIL: ryzenadj failed to set tctl-temp".to_string();
            }
        } else {
            if locked {
                if hw_off == Some(val) {
                    return "OK".to_string();
                }
                warn!(
                    "SetTccOffset({}): MSR 0x1a2 bit 31 is locked by firmware (current hardware offset: {:?}°C)",
                    val, hw_off
                );
                return format!(
                    "FAIL: TCC offset is locked by firmware at {}°C",
                    hw_off.unwrap_or(0)
                );
            }

            // 1. Prefer the kernel's native processor_thermal_device_pci sysfs attribute when available (#313).
            //    If the native sysfs attribute exists and rejects the write, fail cleanly instead of falling
            //    back to raw MSR 0x1a2 writes that may have a different register layout (#338).
            if Path::new(INTEL_TCC_SYSFS_PATH).exists() {
                if std::fs::write(INTEL_TCC_SYSFS_PATH, format!("{}\n", val)).is_ok() {
                    let (_, new_hw, _) = read_intel_tcc_hw();
                    if new_hw == Some(val) {
                        {
                            let mut cfg = self.config.lock().await;
                            cfg.tcc_offset = val;
                            cfg.save();
                        }
                        info!("SetTccOffset (sysfs): {}", val);
                        return "OK".to_string();
                    }
                }
                warn!(
                    "SetTccOffset({}): native sysfs {} rejected write or readback mismatch",
                    val, INTEL_TCC_SYSFS_PATH
                );
                return "FAIL: Native sysfs TCC offset write rejected".to_string();
            }

            // 2. Fallback to MSR 0x1a2 read-modify-write (bits 29:24, preserving TjMax in bits 23:16) with readback verification
            {
                let mut write_ok = true;
                let cpu_count = count_cpus();
                for cpu in 0..cpu_count {
                    let path = msr_path(cpu);
                    if let Ok(mut f) = std::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .open(&path)
                    {
                        use std::io::{Read, Seek, SeekFrom, Write};
                        if f.seek(SeekFrom::Start(MSR_TEMPERATURE)).is_ok() {
                            let mut bytes = [0u8; 8];
                            if f.read_exact(&mut bytes).is_ok() {
                                let cur_val = u64::from_le_bytes(bytes);
                                // Clear bits 29:24 (mask 0x3F000000), then set them to the new offset
                                let new_val =
                                    (cur_val & !0x3F000000u64) | ((val as u64 & 0x3F) << 24);
                                if f.seek(SeekFrom::Start(MSR_TEMPERATURE)).is_ok() {
                                    if f.write_all(&new_val.to_le_bytes()).is_err() {
                                        warn!(
                                            "SetTccOffset: MSR 0x1a2 write failed on CPU {}",
                                            cpu
                                        );
                                        write_ok = false;
                                    }
                                } else {
                                    write_ok = false;
                                }
                            } else {
                                write_ok = false;
                            }
                        } else {
                            write_ok = false;
                        }
                    } else {
                        write_ok = false;
                    }
                }
                let (_, verify_off, _) = read_intel_tcc_hw();
                if !write_ok || verify_off != Some(val) {
                    warn!(
                        "SetTccOffset({}): write or readback verification failed (readback={:?})",
                        val, verify_off
                    );
                    return "FAIL: Failed to apply or verify TCC offset in hardware".to_string();
                }
            }
        }

        {
            let mut cfg = self.config.lock().await;
            cfg.tcc_offset = val;
            cfg.save();
        }
        info!("SetTccOffset: {}", val);
        "OK".to_string()
    }

    /// Keep offsets that are on trial (step 4). The crash guard (#485) stays
    /// armed: offsets are still reset if this session ends uncleanly.
    pub(crate) async fn confirm_inner(&self) -> String {
        if self.trial.lock().await.take().is_some() {
            info!("Undervolt: offsets on trial confirmed by the user; keeping them.");
        }
        "OK".to_string()
    }
}

impl UndervoltService {
    /// Write one plane's offset to the hardware (Intel MSR 0x150 with a
    /// readback check, or AMD Curve Optimizer through ryzenadj).
    fn write_plane(&self, plane: &str, idx: u32, mv: i32) -> Result<(), String> {
        if self.is_amd {
            if plane.eq_ignore_ascii_case("core") {
                let _ = std::process::Command::new("ryzenadj")
                    .arg(format!("--set-coall={}", mv))
                    .output();
            }
            return Ok(());
        }
        let bits = convert_offset(mv);
        let write_val = pack_offset_write(idx, bits);
        if !write_msr(write_val, MSR_VOLTAGE_OFFSETS) {
            warn!("SetOffset: MSR write failed for plane '{}'", plane);
            return Err("FAIL".to_string());
        }
        // Verify: read back and confirm
        let read_val = pack_offset_read(idx);
        if write_msr(read_val, MSR_VOLTAGE_OFFSETS) {
            if let Some(readback) = read_msr(MSR_VOLTAGE_OFFSETS, 0) {
                let read_mv = unpack_offset(readback);
                let want_mv = unconvert_offset(bits);
                if (read_mv - want_mv).abs() > 2.0 {
                    warn!(
                        "SetOffset: verify failed: wrote {}mV, read {}mV",
                        want_mv, read_mv
                    );
                    self.bios_locked
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    return Err("FAIL: MSR voltage offset readback verification failed".to_string());
                }
            }
        }
        Ok(())
    }

    async fn start_trial(&self, plane: &str, previous: i32) {
        let id = TRIAL_IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        join_trial(&mut *self.trial.lock().await, plane, previous, id);
        info!("Undervolt: {plane} offset on trial; reverting in {TRIAL_SECS} s unless confirmed");
        let svc = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(TRIAL_SECS)).await;
            svc.expire_trial(id).await;
        });
    }

    async fn expire_trial(&self, id: u64) {
        let t = {
            let mut g = self.trial.lock().await;
            match g.as_ref() {
                Some(t) if t.id == id => g.take(),
                _ => None,
            }
        };
        if let Some(t) = t {
            self.revert_planes(&t.revert, "reverted (not confirmed)")
                .await;
        }
    }

    /// Put planes back to their previous values (hardware and config) and
    /// note it in the change history.
    async fn revert_planes(&self, planes: &[(String, i32)], outcome: &str) {
        for (plane, mv) in planes {
            let Some(idx) = plane_index(plane) else {
                continue;
            };
            if let Err(e) = self.write_plane(plane, idx, *mv) {
                warn!("Undervolt: could not revert {plane} to {mv} mV: {e}");
                continue;
            }
            {
                let mut cfg = self.config.lock().await;
                cfg.offsets.insert(plane.clone(), *mv);
                cfg.save();
            }
            warn!("Undervolt: {plane} offset {outcome}; back to {mv} mV");
            crate::history::record(
                "SetOffset",
                "change CPU voltage offsets",
                "sensitive",
                &format!("plane={plane:?} offset_mv={mv:?}"),
                &crate::authz::Caller {
                    uid: Some(0),
                    process: "omen-space-daemon".into(),
                    ..Default::default()
                },
                outcome,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    fn cfg_with_cache(mv: i32) -> super::UndervoltConfig {
        let mut c = super::UndervoltConfig::default();
        c.offsets.insert("cache".into(), mv);
        c
    }

    #[test]
    fn offsets_survive_a_clean_reboot() {
        // Session 1: the user applies an offset, then reboots normally.
        let mut c = cfg_with_cache(-50);
        c.arm();
        assert!(c.disarm_on_clean_shutdown());
        // Boot 2: nothing to recover, offset kept.
        assert_eq!(c.recover_after_unclean_shutdown(), None);
        assert_eq!(c.offsets["cache"], -50);
    }

    #[test]
    fn offsets_are_reset_after_a_crash() {
        let mut c = cfg_with_cache(-50);
        c.arm();
        // No clean shutdown (crash / freeze / power loss): the planes that
        // were set are reported so they can be zeroed in hardware too.
        assert_eq!(
            c.recover_after_unclean_shutdown(),
            Some(vec!["cache".to_string()])
        );
        assert!(c.offsets.values().all(|&v| v == 0));
        assert!(!c.pending_confirmation);
    }

    #[test]
    fn a_crash_in_a_later_session_still_resets() {
        let mut c = cfg_with_cache(-50);
        c.arm();
        assert!(c.disarm_on_clean_shutdown()); // clean reboot
        assert_eq!(c.recover_after_unclean_shutdown(), None); // boot 2: kept...
        c.arm(); // ...and re-armed when re-applied at startup
        assert!(c.recover_after_unclean_shutdown().is_some()); // boot 2 crashes -> reset on boot 3
        assert_eq!(c.offsets["cache"], 0);
    }

    #[test]
    fn clean_shutdown_without_offsets_changes_nothing() {
        let mut c = super::UndervoltConfig::default();
        assert!(!c.disarm_on_clean_shutdown());
    }

    #[test]
    fn saved_tcc_offset_is_restored_only_when_set_and_different() {
        use super::UndervoltService as U;
        assert!(
            U::should_restore_tcc(15, Some(3)),
            "boot reset to firmware default must be restored"
        );
        assert!(U::should_restore_tcc(15, None));
        assert!(!U::should_restore_tcc(15, Some(15)), "already applied");
        assert!(
            !U::should_restore_tcc(0, Some(3)),
            "0 is the never-set default; keep firmware offset"
        );
    }

    use super::is_cpu_voltage_locked;

    #[test]
    fn core_ultra_hx_is_voltage_locked() {
        assert!(is_cpu_voltage_locked("Intel(R) Core(TM) Ultra 9 275HX"));
        assert!(is_cpu_voltage_locked("Intel Core Ultra 7 155H"));
        assert!(is_cpu_voltage_locked(
            "13th Gen Intel(R) Core(TM) i7-13700H"
        ));
        assert!(!is_cpu_voltage_locked(
            "14th Gen Intel(R) Core(TM) i7-14700HX"
        ));
        assert!(!is_cpu_voltage_locked("AMD Ryzen 9 8940HX"));
    }
}

#[cfg(test)]
mod trial_tests {
    use super::*;

    #[test]
    fn only_large_and_deeper_offsets_are_tried() {
        // Intel: below -50 mV and deeper than before.
        assert!(needs_trial(false, 0, -60));
        assert!(needs_trial(false, -60, -80));
        assert!(!needs_trial(false, 0, -50));
        assert!(!needs_trial(false, -80, -60)); // backing off
        assert!(!needs_trial(false, -80, -80)); // re-applying
                                                // AMD Curve Optimizer counts.
        assert!(needs_trial(true, 0, -20));
        assert!(!needs_trial(true, 0, -15));
    }

    #[test]
    fn going_back_to_a_safe_value_leaves_the_trial() {
        let mut t = None;
        join_trial(&mut t, "core", 0, 1);
        join_trial(&mut t, "cache", 0, 2);
        // "Revert now": core back to 0 leaves; cache still on trial.
        leave_trial(&mut t, false, "core", 0);
        assert_eq!(t.as_ref().unwrap().revert, vec![("cache".to_string(), 0)]);
        // Still large compared with where it goes back to: stays.
        leave_trial(&mut t, false, "cache", -70);
        assert!(t.is_some());
        leave_trial(&mut t, false, "cache", -40);
        assert!(t.is_none());
        // No trial: nothing happens.
        leave_trial(&mut t, false, "core", 0);
        assert!(t.is_none());
    }

    #[test]
    fn planes_join_one_trial_keeping_the_first_value() {
        let mut t = None;
        join_trial(&mut t, "core", 0, 1);
        join_trial(&mut t, "cache", -10, 2);
        join_trial(&mut t, "core", -60, 3); // core again: keep 0
        let t = t.unwrap();
        assert_eq!(t.id, 3);
        assert_eq!(
            t.revert,
            vec![("core".to_string(), 0), ("cache".to_string(), -10)]
        );
    }

    #[test]
    fn lock_reasons() {
        assert_eq!(lock_reason(false, false, None, false), Some("unavailable"));
        assert_eq!(lock_reason(true, true, None, false), Some("cpu_model"));
        assert_eq!(
            lock_reason(true, false, Some("integrity"), false),
            Some("kernel_lockdown")
        );
        assert_eq!(lock_reason(true, false, Some("none"), true), Some("bios"));
        assert_eq!(lock_reason(true, false, Some("none"), false), None);
    }
}
