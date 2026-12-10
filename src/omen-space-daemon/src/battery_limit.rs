//! HP Battery Charge Limiter engine.
//!
//! Hysteresis state machine, safe firmware mode whitelist (`auto` / `inhibit` /
//! `hold`), and shutdown hold policy adapted from `kralonur/hp-charge-limit-rs`
//! (MIT / Apache-2.0): https://github.com/kralonur/hp-charge-limit-rs
//!
//! Backend priority:
//!   1. Native Linux sysfs threshold (`/sys/class/power_supply/BAT*/charge_control_end_threshold`)
//!   2. `hp-wmi` WMI `0x2B` sysfs attribute (`/sys/devices/platform/hp-wmi/battery_charge_mode`)
//!      with a hysteretic `Auto` (`0x0000`) <-> `Inhibit` (`0x0500`) <-> `Hold` (`0x0300`) loop.

use glob::glob;
use log::{info, warn};
use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};

pub const HP_WMI_BATTERY_CHARGE_MODE_PATH: &str =
    "/sys/devices/platform/hp-wmi/battery_charge_mode";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChargeMode {
    Auto,
    Inhibit,
    Hold,
}

impl ChargeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Inhibit => "inhibit",
            Self::Hold => "hold",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimiterState {
    Disabled,
    Starting,
    Charging,
    Limiting,
    Bypassed,
}

impl LimiterState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Starting => "starting",
            Self::Charging => "charging",
            Self::Limiting => "limiting",
            Self::Bypassed => "bypassed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendKind {
    NativeThreshold,
    HpWmiMode,
    None,
}

impl BackendKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NativeThreshold => "native_threshold",
            Self::HpWmiMode => "hp_wmi_0x2b",
            Self::None => "none",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryLimitConfig {
    pub enabled: bool,
    pub stop_pct: u8,
    pub start_pct: u8,
    pub off_hold: bool,
    pub bypass: bool,
}

impl BatteryLimitConfig {
    pub fn sanitized(mut self) -> Self {
        self.stop_pct = self.stop_pct.clamp(50, 95);
        let max_start = self.stop_pct.saturating_sub(1).max(20);
        self.start_pct = self.start_pct.clamp(20, max_start);
        if !self.enabled {
            self.bypass = false;
        }
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryReading {
    pub capacity: u8,
    pub on_ac: bool,
    pub is_full: bool,
    pub is_charging: bool,
}

fn fw_is_inhibited(mode: &str) -> bool {
    matches!(mode, "inhibit" | "inhibit_variant")
}

fn fw_is_blocking(mode: &str) -> bool {
    matches!(mode, "inhibit" | "inhibit_variant" | "hold")
}

pub trait ChargeModeWriter {
    fn set_mode(&mut self, mode: ChargeMode) -> Result<(), String>;
    fn read_mode(&self) -> Option<String>;
}

pub struct HpWmiSysfsBackend {
    pub path: PathBuf,
}

impl HpWmiSysfsBackend {
    pub fn system() -> Self {
        Self {
            path: PathBuf::from(HP_WMI_BATTERY_CHARGE_MODE_PATH),
        }
    }

    pub fn is_supported(&self) -> bool {
        self.read_mode()
            .map(|m| !m.is_empty() && m != "no_battery")
            .unwrap_or(false)
    }
}

impl ChargeModeWriter for HpWmiSysfsBackend {
    fn set_mode(&mut self, mode: ChargeMode) -> Result<(), String> {
        std::fs::write(&self.path, format!("{}\n", mode.as_str()))
            .map_err(|e| format!("{}: {e}", self.path.display()))
    }

    fn read_mode(&self) -> Option<String> {
        std::fs::read_to_string(&self.path)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
}

/// Returns writable sysfs `charge_control_end_threshold` node paths, if any exist.
pub fn find_native_threshold_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(entries) = glob("/sys/class/power_supply/BAT*/charge_control_end_threshold") {
        for path in entries.filter_map(Result::ok) {
            if OpenOptions::new().write(true).open(&path).is_ok() {
                paths.push(path);
            }
        }
    }
    paths
}

pub fn apply_native_threshold(limit_pct: u8) -> Result<(), String> {
    let paths = find_native_threshold_paths();
    if paths.is_empty() {
        return Err("No writable charge_control_end_threshold node found".to_string());
    }
    let val = limit_pct.clamp(50, 100).to_string();
    let mut wrote = false;
    let mut last_err = None;
    for path in paths {
        match std::fs::write(&path, &val) {
            Ok(()) => wrote = true,
            Err(e) => last_err = Some(format!("{}: {e}", path.display())),
        }
    }
    if wrote {
        Ok(())
    } else {
        Err(last_err.unwrap_or_else(|| "Failed to write threshold".to_string()))
    }
}

pub fn detect_backend() -> BackendKind {
    if !find_native_threshold_paths().is_empty() {
        BackendKind::NativeThreshold
    } else if HpWmiSysfsBackend::system().is_supported() {
        BackendKind::HpWmiMode
    } else {
        BackendKind::None
    }
}

fn cached_hp_wmi_support(cache: &std::sync::OnceLock<bool>, probe: impl FnOnce() -> bool) -> bool {
    *cache.get_or_init(probe)
}

pub fn hp_wmi_charge_mode_supported() -> bool {
    static HP_WMI_CHARGE_MODE_SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    cached_hp_wmi_support(&HP_WMI_CHARGE_MODE_SUPPORTED, || {
        Path::new(HP_WMI_BATTERY_CHARGE_MODE_PATH).exists()
            && HpWmiSysfsBackend::system().is_supported()
    })
}

pub fn read_sysfs_battery_reading() -> Option<BatteryReading> {
    let bat = crate::sysmon::battery::current_battery()?;
    Some(BatteryReading {
        capacity: bat.charge_pct,
        on_ac: bat.ac_online,
        is_full: bat.status == omen_types::BatteryStatus::Full,
        is_charging: bat.status == omen_types::BatteryStatus::Charging,
    })
}

/// Marker recording that this machine's firmware rejects the `hold` (0x0300)
/// charge mode (e.g. OMEN 15-ek0xxx / 878A returns WMI error 0x35).  Lives in
/// the daemon's StateDirectory so it survives restarts and reboots.
pub const HOLD_UNSUPPORTED_MARKER: &str = "/var/lib/omen-space-daemon/battery_hold_unsupported";

/// `false` once the firmware has been seen rejecting `hold`.
pub fn hold_supported() -> bool {
    !Path::new(HOLD_UNSUPPORTED_MARKER).exists()
}

/// Remember that `hold` is rejected so future shutdowns skip it silently.
pub fn mark_hold_unsupported() {
    if let Err(e) = std::fs::write(HOLD_UNSUPPORTED_MARKER, b"0x2B hold (0x0300) rejected\n") {
        warn!("BatteryLimiter: could not record hold-unsupported marker: {e}");
    }
}

/// Hysteretic firmware charge controller modeled after `kralonur/hp-charge-limit-rs`.
#[derive(Debug)]
pub struct HysteresisLimiter {
    pub state: LimiterState,
    last_written_mode: Option<ChargeMode>,
    failing: bool,
    was_on_ac: Option<bool>,
    force_reconcile: bool,
    /// Whether to attempt `hold` on shutdown (false when known unsupported).
    pub hold_supported: bool,
    /// Set by `on_shutdown` when the firmware refused `hold` but accepted the
    /// `auto` fallback, i.e. `hold` is unsupported on this machine.
    pub hold_rejected: bool,
}

impl Default for HysteresisLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl HysteresisLimiter {
    pub fn new() -> Self {
        Self {
            state: LimiterState::Starting,
            last_written_mode: None,
            failing: false,
            was_on_ac: None,
            force_reconcile: false,
            hold_supported: true,
            hold_rejected: false,
        }
    }

    fn write_mode(
        &mut self,
        writer: &mut impl ChargeModeWriter,
        mode: ChargeMode,
        reason: &str,
        capacity: u8,
    ) -> bool {
        match writer.set_mode(mode) {
            Ok(()) => {
                if self.last_written_mode != Some(mode) || self.failing {
                    info!(
                        "BatteryLimiter [{reason}]: cap={capacity}% -> {}",
                        mode.as_str()
                    );
                }
                self.last_written_mode = Some(mode);
                self.failing = false;
                true
            }
            Err(e) => {
                if !self.failing {
                    warn!(
                        "BatteryLimiter [{reason}]: cap={capacity}% -> {} failed: {e}",
                        mode.as_str()
                    );
                }
                self.failing = true;
                false
            }
        }
    }

    /// Force fresh mode reconciliation on the next tick (called when user updates stop/start/enabled).
    /// Preserves `Charging` vs `Limiting` so adjusting `stop` or `off_hold` mid-charge does not
    /// abort an active charge cycle unless a threshold is now crossed.
    pub fn reset_for_reconfigure(&mut self) {
        self.last_written_mode = None;
        self.force_reconcile = true;
    }

    /// Mark firmware state stale after system resume so the next tick re-asserts the expected mode.
    pub fn on_resume(&mut self) {
        self.last_written_mode = None;
        self.force_reconcile = true;
    }

    /// Evaluates one poll cycle against `reading` and `cfg` with firmware drift checks enabled.
    /// Returns `true` if `cfg.bypass` was automatically cleared after reaching full charge.
    #[cfg(test)]
    pub fn tick(
        &mut self,
        reading: BatteryReading,
        cfg: &mut BatteryLimitConfig,
        writer: &mut impl ChargeModeWriter,
    ) -> bool {
        self.tick_with_options(reading, cfg, writer, true)
    }

    /// Evaluates one poll cycle against `reading` and `cfg`.
    /// When `check_fw_drift` is true, reads back `writer.read_mode()` to detect silent EC resets.
    /// Returns `true` if `cfg.bypass` was automatically cleared after reaching full charge.
    pub fn tick_with_options(
        &mut self,
        reading: BatteryReading,
        cfg: &mut BatteryLimitConfig,
        writer: &mut impl ChargeModeWriter,
        check_fw_drift: bool,
    ) -> bool {
        let mut cleared_bypass = false;
        let sanitized = cfg.sanitized();
        *cfg = sanitized;

        if !cfg.enabled {
            if (self.state != LimiterState::Disabled
                || self.last_written_mode != Some(ChargeMode::Auto)
                || self.force_reconcile)
                && self.write_mode(writer, ChargeMode::Auto, "disable", reading.capacity)
            {
                self.state = LimiterState::Disabled;
                self.force_reconcile = false;
            }
            return false;
        }

        if cfg.bypass && (reading.is_full || reading.capacity >= 99) {
            info!("BatteryLimiter: 100% full charge reached; clearing one-shot bypass");
            cfg.bypass = false;
            cleared_bypass = true;
        }

        // Do not alter EC charge flags while unplugged on battery power, but remember that
        // AC disconnected so replugging immediately reconciles the firmware mode.
        if !reading.on_ac {
            self.was_on_ac = Some(false);
            self.force_reconcile = true;
            if self.state == LimiterState::Disabled {
                self.state = LimiterState::Starting;
            }
            return cleared_bypass;
        }

        if self.was_on_ac == Some(false) {
            self.force_reconcile = true;
            self.last_written_mode = None;
        }
        self.was_on_ac = Some(true);

        if cfg.bypass {
            if self.state == LimiterState::Bypassed {
                let fw_blocked =
                    check_fw_drift && writer.read_mode().as_deref().is_some_and(fw_is_blocking);
                if (self.force_reconcile || fw_blocked)
                    && self.write_mode(writer, ChargeMode::Auto, "bypass_keep", reading.capacity)
                {
                    self.force_reconcile = false;
                }
            } else if self.write_mode(writer, ChargeMode::Auto, "bypass", reading.capacity) {
                self.state = LimiterState::Bypassed;
                self.force_reconcile = false;
            }
            return cleared_bypass;
        }

        if matches!(
            self.state,
            LimiterState::Disabled | LimiterState::Starting | LimiterState::Bypassed
        ) {
            let (target_mode, next_state, reason) = if reading.capacity <= cfg.start_pct {
                (ChargeMode::Auto, LimiterState::Charging, "start_below")
            } else {
                (ChargeMode::Inhibit, LimiterState::Limiting, "start_limit")
            };
            if self.write_mode(writer, target_mode, reason, reading.capacity) {
                self.state = next_state;
                self.force_reconcile = false;
            }
            return cleared_bypass;
        }

        match self.state {
            LimiterState::Charging => {
                if reading.capacity >= cfg.stop_pct {
                    if self.write_mode(
                        writer,
                        ChargeMode::Inhibit,
                        "stop_reached",
                        reading.capacity,
                    ) {
                        self.state = LimiterState::Limiting;
                        self.force_reconcile = false;
                    }
                } else {
                    let fw_blocked =
                        check_fw_drift && writer.read_mode().as_deref().is_some_and(fw_is_blocking);
                    if self.force_reconcile || fw_blocked {
                        if fw_blocked {
                            self.last_written_mode = None;
                        }
                        if self.write_mode(
                            writer,
                            ChargeMode::Auto,
                            "reassert_auto",
                            reading.capacity,
                        ) {
                            self.force_reconcile = false;
                        }
                    }
                }
            }
            LimiterState::Limiting => {
                if reading.capacity <= cfg.start_pct {
                    if self.write_mode(writer, ChargeMode::Auto, "resume_charge", reading.capacity)
                    {
                        self.state = LimiterState::Charging;
                        self.force_reconcile = false;
                    }
                } else {
                    let fw_drifted = check_fw_drift
                        && !writer.read_mode().as_deref().is_some_and(fw_is_inhibited);
                    if self.force_reconcile || reading.is_charging || fw_drifted {
                        if reading.is_charging || fw_drifted {
                            self.last_written_mode = None;
                        }
                        if self.write_mode(
                            writer,
                            ChargeMode::Inhibit,
                            "reassert_inhibit",
                            reading.capacity,
                        ) {
                            self.force_reconcile = false;
                        }
                    }
                }
            }
            LimiterState::Disabled | LimiterState::Starting | LimiterState::Bypassed => {}
        }

        cleared_bypass
    }

    /// Applies the configured off-state firmware charge mode before daemon exit / shutdown.
    pub fn on_shutdown(
        &mut self,
        reading: Option<BatteryReading>,
        cfg: &BatteryLimitConfig,
        writer: &mut impl ChargeModeWriter,
    ) -> Option<ChargeMode> {
        let cap = reading.map(|r| r.capacity).unwrap_or(100);
        if !cfg.enabled || cfg.bypass {
            if self.state != LimiterState::Disabled {
                let _ = self.write_mode(writer, ChargeMode::Auto, "shutdown_auto", cap);
            }
            return Some(ChargeMode::Auto);
        }

        let want_hold = cfg.off_hold && cap > cfg.start_pct;
        if want_hold && self.hold_supported {
            match writer.set_mode(ChargeMode::Hold) {
                Ok(()) => {
                    info!("BatteryLimiter [shutdown]: cap={cap}% -> hold");
                    self.last_written_mode = Some(ChargeMode::Hold);
                    return Some(ChargeMode::Hold);
                }
                Err(e) => {
                    // Some firmware (e.g. 878A) refuses `hold` while accepting
                    // `auto`/`inhibit`.  Never leave the EC in a running-only
                    // `inhibit` state we cannot reason about across power-off:
                    // fall back to `auto`, the same as off_hold = false.
                    if self.write_mode(writer, ChargeMode::Auto, "shutdown_hold_fallback", cap) {
                        info!(
                            "BatteryLimiter: firmware rejected 'hold' ({e}); \
                             treating it as unsupported on this machine"
                        );
                        self.hold_rejected = true;
                        return Some(ChargeMode::Auto);
                    }
                    return None;
                }
            }
        }
        self.write_mode(writer, ChargeMode::Auto, "shutdown", cap)
            .then_some(ChargeMode::Auto)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeWriter {
        calls: Vec<ChargeMode>,
        fail_next: bool,
        reject_hold: bool,
        fail_all: bool,
        current: String,
    }

    impl FakeWriter {
        fn new() -> Self {
            Self {
                calls: Vec::new(),
                fail_next: false,
                reject_hold: false,
                fail_all: false,
                current: "auto".to_string(),
            }
        }
    }

    impl ChargeModeWriter for FakeWriter {
        fn set_mode(&mut self, mode: ChargeMode) -> Result<(), String> {
            if self.fail_next {
                self.fail_next = false;
                return Err("simulated WMI error".to_string());
            }
            if self.fail_all {
                return Err("No such file or directory (os error 2)".to_string());
            }
            if self.reject_hold && mode == ChargeMode::Hold {
                return Err("Input/output error (os error 5)".to_string());
            }
            self.calls.push(mode);
            self.current = mode.as_str().to_string();
            Ok(())
        }

        fn read_mode(&self) -> Option<String> {
            Some(self.current.clone())
        }
    }

    fn cfg(stop: u8, start: u8) -> BatteryLimitConfig {
        BatteryLimitConfig {
            enabled: true,
            stop_pct: stop,
            start_pct: start,
            off_hold: true,
            bypass: false,
        }
    }

    fn reading(capacity: u8, on_ac: bool, is_full: bool) -> BatteryReading {
        BatteryReading {
            capacity,
            on_ac,
            is_full,
            is_charging: false,
        }
    }

    #[test]
    fn hysteresis_band_transitions_and_deadband() {
        let mut lim = HysteresisLimiter::new();
        let mut fw = FakeWriter::new();
        let mut c = cfg(80, 75);

        // Starting below start_pct enables charging (`Auto`).
        lim.tick(reading(60, true, false), &mut c, &mut fw);
        assert_eq!(lim.state, LimiterState::Charging);
        assert_eq!(fw.calls.last().copied(), Some(ChargeMode::Auto));

        // At 78% inside deadband while Charging: stays Charging.
        lim.tick(reading(78, true, false), &mut c, &mut fw);
        assert_eq!(lim.state, LimiterState::Charging);

        // Reaching stop_pct (80%) switches to Limiting (`Inhibit`).
        lim.tick(reading(80, true, false), &mut c, &mut fw);
        assert_eq!(lim.state, LimiterState::Limiting);
        assert_eq!(fw.calls.last().copied(), Some(ChargeMode::Inhibit));

        // Dropping to 77% inside deadband stays Limiting.
        lim.tick(reading(77, true, false), &mut c, &mut fw);
        assert_eq!(lim.state, LimiterState::Limiting);

        // Dropping to start_pct (75%) resumes Charging (`Auto`).
        lim.tick(reading(75, true, false), &mut c, &mut fw);
        assert_eq!(lim.state, LimiterState::Charging);
        assert_eq!(fw.calls.last().copied(), Some(ChargeMode::Auto));
    }

    #[test]
    fn unplugged_battery_ticks_leave_firmware_untouched() {
        let mut lim = HysteresisLimiter::new();
        let mut fw = FakeWriter::new();
        let mut c = cfg(80, 75);

        lim.tick(reading(82, true, false), &mut c, &mut fw);
        assert_eq!(fw.calls.len(), 1);

        // Running on battery should not emit WMI writes even below start_pct.
        lim.tick(reading(50, false, false), &mut c, &mut fw);
        assert_eq!(fw.calls.len(), 1);
        assert_eq!(lim.state, LimiterState::Limiting);
    }

    #[test]
    fn bypass_allows_full_charge_and_auto_clears_at_100_pct() {
        let mut lim = HysteresisLimiter::new();
        let mut fw = FakeWriter::new();
        let mut c = cfg(80, 75);

        lim.tick(reading(80, true, false), &mut c, &mut fw);
        assert_eq!(lim.state, LimiterState::Limiting);

        c.bypass = true;
        assert!(!lim.tick(reading(85, true, false), &mut c, &mut fw));
        assert_eq!(lim.state, LimiterState::Bypassed);
        assert_eq!(fw.calls.last().copied(), Some(ChargeMode::Auto));

        // Reaching full charge automatically clears one-shot bypass and resumes limiting.
        let cleared = lim.tick(reading(100, true, true), &mut c, &mut fw);
        assert!(cleared);
        assert!(!c.bypass);
        assert_eq!(lim.state, LimiterState::Limiting);
        assert_eq!(fw.calls.last().copied(), Some(ChargeMode::Inhibit));
    }

    #[test]
    fn write_failure_keeps_state_and_retries_next_tick() {
        let mut lim = HysteresisLimiter::new();
        let mut fw = FakeWriter::new();
        let mut c = cfg(80, 75);

        lim.tick(reading(70, true, false), &mut c, &mut fw);
        assert_eq!(lim.state, LimiterState::Charging);

        fw.fail_next = true;
        lim.tick(reading(80, true, false), &mut c, &mut fw);
        assert_eq!(lim.state, LimiterState::Charging);

        lim.tick(reading(80, true, false), &mut c, &mut fw);
        assert_eq!(lim.state, LimiterState::Limiting);
        assert_eq!(fw.calls.last().copied(), Some(ChargeMode::Inhibit));
    }

    #[test]
    fn shutdown_hold_respects_off_hold_and_low_battery_floor() {
        let mut lim = HysteresisLimiter::new();
        let mut fw = FakeWriter::new();
        let mut c = cfg(80, 75);

        let high = Some(reading(79, false, false));
        assert_eq!(lim.on_shutdown(high, &c, &mut fw), Some(ChargeMode::Hold));

        let low = Some(reading(40, false, false));
        assert_eq!(lim.on_shutdown(low, &c, &mut fw), Some(ChargeMode::Auto));

        c.off_hold = false;
        assert_eq!(lim.on_shutdown(high, &c, &mut fw), Some(ChargeMode::Auto));
    }

    #[test]
    fn shutdown_falls_back_to_auto_when_firmware_rejects_hold() {
        let mut lim = HysteresisLimiter::new();
        let mut fw = FakeWriter::new();
        fw.current = "inhibit".to_string();
        fw.reject_hold = true;
        let c = cfg(80, 75);
        let high = Some(reading(95, true, false));

        assert_eq!(lim.on_shutdown(high, &c, &mut fw), Some(ChargeMode::Auto));
        assert!(lim.hold_rejected);
        assert_eq!(fw.read_mode().as_deref(), Some("auto"));
    }

    #[test]
    fn shutdown_skips_hold_when_known_unsupported() {
        let mut lim = HysteresisLimiter::new();
        lim.hold_supported = false;
        let mut fw = FakeWriter::new();
        fw.reject_hold = true;
        let c = cfg(80, 75);
        let high = Some(reading(95, true, false));

        assert_eq!(lim.on_shutdown(high, &c, &mut fw), Some(ChargeMode::Auto));
        assert!(!lim.hold_rejected);
        assert_eq!(fw.calls, vec![ChargeMode::Auto]);
    }

    #[test]
    fn shutdown_does_not_mark_unsupported_when_every_write_fails() {
        let mut lim = HysteresisLimiter::new();
        let mut fw = FakeWriter::new();
        fw.fail_all = true; // e.g. sysfs node gone: not evidence about `hold`
        let c = cfg(80, 75);
        let high = Some(reading(95, true, false));

        assert_eq!(lim.on_shutdown(high, &c, &mut fw), None);
        assert!(!lim.hold_rejected);
        assert!(fw.calls.is_empty());
    }

    #[test]
    fn ac_replug_inside_deadband_immediately_reasserts_inhibit() {
        let mut lim = HysteresisLimiter::new();
        let mut fw = FakeWriter::new();
        let mut c = cfg(80, 60);

        lim.tick(reading(80, true, false), &mut c, &mut fw);
        assert_eq!(lim.state, LimiterState::Limiting);
        assert_eq!(fw.calls, vec![ChargeMode::Inhibit]);

        // Unplug on battery at 70%, EC resets mode to "auto".
        lim.tick(reading(70, false, false), &mut c, &mut fw);
        fw.current = "auto".to_string();
        assert_eq!(fw.calls.len(), 1);

        // Replug AC at 70% inside deadband (60..80): even with check_fw_drift=false,
        // AC attach must force immediate reconciliation back to Inhibit.
        lim.tick_with_options(reading(70, true, false), &mut c, &mut fw, false);
        assert_eq!(lim.state, LimiterState::Limiting);
        assert_eq!(fw.calls, vec![ChargeMode::Inhibit, ChargeMode::Inhibit]);
    }

    #[test]
    fn silent_firmware_drift_and_is_charging_inside_deadband_reasserts_inhibit() {
        let mut lim = HysteresisLimiter::new();
        let mut fw = FakeWriter::new();
        let mut c = cfg(80, 60);

        lim.tick(reading(80, true, false), &mut c, &mut fw);
        assert_eq!(lim.state, LimiterState::Limiting);
        assert_eq!(fw.calls.len(), 1);

        // Steady-state tick when firmware still reports "inhibit" does not spam writes.
        lim.tick(reading(72, true, false), &mut c, &mut fw);
        assert_eq!(fw.calls.len(), 1);

        // Firmware silently drifted to "auto" -> check_fw_drift=true catches it.
        fw.current = "auto".to_string();
        lim.tick(reading(72, true, false), &mut c, &mut fw);
        assert_eq!(lim.state, LimiterState::Limiting);
        assert_eq!(fw.calls.len(), 2);
        assert_eq!(fw.current, "inhibit");

        // Battery reports Charging inside deadband even on a fast tick (check_fw_drift=false) -> reasserts Inhibit.
        let mut chg = reading(71, true, false);
        chg.is_charging = true;
        lim.tick_with_options(chg, &mut c, &mut fw, false);
        assert_eq!(lim.state, LimiterState::Limiting);
        assert_eq!(fw.calls.len(), 3);
    }

    #[test]
    fn on_resume_reconciles_state_without_collapsing_charging() {
        let mut lim = HysteresisLimiter::new();
        let mut fw = FakeWriter::new();
        let mut c = cfg(80, 60);

        // Enter Charging at 60%, climb to 70% (still Charging).
        lim.tick(reading(60, true, false), &mut c, &mut fw);
        lim.tick(reading(70, true, false), &mut c, &mut fw);
        assert_eq!(lim.state, LimiterState::Charging);

        // Simulate sleep/resume where firmware ended up in "hold".
        fw.current = "hold".to_string();
        lim.on_resume();
        lim.tick_with_options(reading(70, true, false), &mut c, &mut fw, false);
        assert_eq!(lim.state, LimiterState::Charging);
        assert_eq!(fw.current, "auto");

        // Now test Limiting resume.
        lim.tick(reading(80, true, false), &mut c, &mut fw);
        assert_eq!(lim.state, LimiterState::Limiting);
        fw.current = "auto".to_string();
        lim.on_resume();
        lim.tick_with_options(reading(74, true, false), &mut c, &mut fw, false);
        assert_eq!(lim.state, LimiterState::Limiting);
        assert_eq!(fw.current, "inhibit");
    }

    #[test]
    fn reconfigure_preserves_active_charging_until_threshold_crossed() {
        let mut lim = HysteresisLimiter::new();
        let mut fw = FakeWriter::new();
        let mut c = cfg(80, 60);

        lim.tick(reading(60, true, false), &mut c, &mut fw);
        lim.tick(reading(70, true, false), &mut c, &mut fw);
        assert_eq!(lim.state, LimiterState::Charging);

        // Raising stop from 80 -> 85 should keep Charging active at 70%.
        c.stop_pct = 85;
        lim.reset_for_reconfigure();
        lim.tick(reading(70, true, false), &mut c, &mut fw);
        assert_eq!(lim.state, LimiterState::Charging);
        assert_eq!(fw.current, "auto");

        // Lowering stop from 85 -> 70 (<= cap) should immediately switch to Limiting.
        c.stop_pct = 70;
        lim.reset_for_reconfigure();
        lim.tick(reading(70, true, false), &mut c, &mut fw);
        assert_eq!(lim.state, LimiterState::Limiting);
        assert_eq!(fw.current, "inhibit");

        // Raising stop to 80 and start to 72 (>= cap 70) should immediately resume Charging.
        c.stop_pct = 80;
        c.start_pct = 72;
        lim.reset_for_reconfigure();
        lim.tick(reading(70, true, false), &mut c, &mut fw);
        assert_eq!(lim.state, LimiterState::Charging);
        assert_eq!(fw.current, "auto");
    }

    #[test]
    fn hp_wmi_backend_is_supported_stays_uncached_for_temp_paths() {
        let dir = std::env::temp_dir().join(format!(
            "omen-bat-limit-support-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let node = dir.join("battery_charge_mode");
        let backend = HpWmiSysfsBackend { path: node.clone() };

        assert!(!backend.is_supported());
        std::fs::write(&node, "auto\n").unwrap();
        assert!(backend.is_supported());
        std::fs::write(&node, "no_battery\n").unwrap();
        assert!(!backend.is_supported());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cached_hp_wmi_support_probes_only_once() {
        let lock = std::sync::OnceLock::new();
        let mut calls = 0u32;
        assert!(cached_hp_wmi_support(&lock, || {
            calls += 1;
            true
        }));
        assert!(cached_hp_wmi_support(&lock, || {
            calls += 1;
            false
        }));
        assert_eq!(calls, 1);
    }
}
