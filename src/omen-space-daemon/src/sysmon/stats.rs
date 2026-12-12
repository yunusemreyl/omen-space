use crate::sysmon::gpu::*;
use crate::sysmon::sensors::*;
use crate::sysmon::utils::*;
pub use omen_types::SystemStats;
use std::fs;
use std::path::Path;

#[derive(Debug, PartialEq)]
pub(crate) struct HwmonGpuReading {
    pub suspended: bool,
    pub temp: Option<i32>,
    pub power_w: Option<f64>,
}

/// Check `hwmon/device/power/runtime_status` (or `../power/runtime_status` under PCI sysfs)
/// so an idle AMD/open-source dGPU in D3cold/BOCO is never woken by polling its hwmon files.
pub(crate) fn is_hwmon_device_suspended(sensor_path: &Path) -> bool {
    let Some(hwmon_dir) = sensor_path.parent() else {
        return false;
    };
    let direct = hwmon_dir.join("device/power/runtime_status");
    let fallback = hwmon_dir
        .parent()
        .filter(|p| p.file_name().and_then(|n| n.to_str()) == Some("hwmon"))
        .and_then(|p| p.parent())
        .map(|dev| dev.join("power/runtime_status"));

    let status = fs::read_to_string(&direct)
        .ok()
        .or_else(|| fallback.and_then(|p| fs::read_to_string(p).ok()));

    status.is_some_and(|s| s.trim() == "suspended")
}

pub(crate) fn read_hwmon_gpu_metrics(
    temp_path: Option<&Path>,
    pwr_path: Option<&Path>,
) -> HwmonGpuReading {
    if temp_path.is_some_and(is_hwmon_device_suspended)
        || pwr_path.is_some_and(is_hwmon_device_suspended)
    {
        return HwmonGpuReading {
            suspended: true,
            temp: None,
            power_w: None,
        };
    }

    let temp = temp_path.and_then(|p| {
        fs::read_to_string(p)
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .map(|milli| (milli / 1000.0) as i32)
    });
    let power_w = pwr_path.and_then(|p| {
        fs::read_to_string(p)
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .map(|micro| micro / 1_000_000.0)
    });

    HwmonGpuReading {
        suspended: false,
        temp,
        power_w,
    }
}
/// Instantaneous, Zero-Fork Telemetry Fetch
pub fn fetch_system_stats() -> SystemStats {
    let mut stats = SystemStats::default();
    let paths = {
        let mut guard = SENSOR_PATHS.lock().unwrap_or_else(|e| e.into_inner());
        let (cached_paths, last_update) =
            guard.get_or_insert_with(|| (init_sensor_paths(), std::time::Instant::now()));
        if (cached_paths.fan1_path.is_none() || cached_paths.fan2_path.is_none())
            && last_update.elapsed().as_secs() > 5
        {
            *cached_paths = init_sensor_paths();
            *last_update = std::time::Instant::now();
        }
        cached_paths.clone()
    };

    // ── 0. Average CPU frequency across cores (MHz) ──
    // scaling_cur_freq is per-policy and already in kHz; averaging the policies
    // is close enough for a readout and costs one directory scan.
    {
        let mut sum = 0u64;
        let mut n = 0u64;
        if let Ok(entries) = fs::read_dir("/sys/devices/system/cpu/cpufreq") {
            for entry in entries.flatten() {
                let path = entry.path().join("scaling_cur_freq");
                if let Ok(raw) = fs::read_to_string(&path) {
                    if let Ok(khz) = raw.trim().parse::<u64>() {
                        sum += khz;
                        n += 1;
                    }
                }
            }
        }
        if n > 0 {
            stats.cpu_freq_mhz = Some(sum as f64 / n as f64 / 1000.0);
        }
    }

    // ── 1. Instantaneous CPU Load from /proc/stat (Delta Calculation) ──
    if let Ok(stat_content) = fs::read_to_string("/proc/stat") {
        if let Some(first_line) = stat_content.lines().next() {
            if first_line.starts_with("cpu ") {
                let parts: Vec<u64> = first_line
                    .split_whitespace()
                    .skip(1)
                    .filter_map(|s| s.parse::<u64>().ok())
                    .collect();
                if parts.len() >= 4 {
                    let idle = parts[3] + parts.get(4).unwrap_or(&0); // idle + iowait
                    let total: u64 = parts.iter().sum();

                    let mut prev_guard = PREV_JIFFIES.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(ref prev) = *prev_guard {
                        let total_diff = total.saturating_sub(prev.total);
                        let idle_diff = idle.saturating_sub(prev.idle);
                        if total_diff > 0 {
                            let load = 1.0 - (idle_diff as f64 / total_diff as f64);
                            stats.cpu_load = load.clamp(0.0, 1.0);
                        }
                    }
                    *prev_guard = Some(CpuJiffies { total, idle });
                }
            }
        }
    }

    // ── 2. RAM from /proc/meminfo ──────────────────────────────
    if let Ok(meminfo) = fs::read_to_string("/proc/meminfo") {
        let mut total = 0.0;
        let mut available = 0.0;
        for line in meminfo.lines() {
            if line.starts_with("MemTotal:") {
                total = parse_kb(line);
            } else if line.starts_with("MemAvailable:") {
                available = parse_kb(line);
            }
        }
        let used = (total - available).max(0.0);
        stats.ram_total_gb = total / (1024.0 * 1024.0);
        stats.ram_used_gb = used / (1024.0 * 1024.0);
        if total > 0.0 {
            stats.ram_frac = used / total;
        }
    }

    // ── 3. Drive usage: per internal drive, from sysfs + mountinfo + statvfs ──
    // The scalar `disk_*` fields keep describing the first drive for clients that predate
    // the per-drive list.
    {
        let drives = crate::sysmon::drives::current_drives();
        stats.drives = crate::sysmon::drives::current_usage(&drives);
        let (used_gb, total_gb, frac) = crate::sysmon::drives::legacy_disk_fields(&stats.drives);
        stats.disk_used_gb = used_gb;
        stats.disk_total_gb = total_gb;
        stats.disk_frac = frac;
    }

    // ── 4. CPU Temp & Power from Direct Cached Paths ───────────
    if let Some(ref p) = paths.cpu_temp_path {
        if let Ok(s) = fs::read_to_string(p) {
            if let Ok(milli) = s.trim().parse::<f64>() {
                let raw = (milli / 1000.0) as i32;
                // Apply EWMA smoothing: fast up, slow down
                stats.cpu_temp = smooth_cpu_temp(raw);
            }
        }
    }
    if let Some(ref p) = paths.rapl_energy_path {
        if let Ok(s) = fs::read_to_string(p) {
            if let Ok(energy) = s.trim().parse::<u64>() {
                let now = std::time::Instant::now();
                let mut prev_guard = PREV_RAPL.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(ref prev) = *prev_guard {
                    let elapsed = now.duration_since(prev.time).as_secs_f64();
                    if elapsed > 0.0 {
                        let diff = energy.saturating_sub(prev.energy_uj);
                        stats.cpu_pwr = (diff as f64 / elapsed) / 1_000_000.0;
                    }
                }
                *prev_guard = Some(RaplState {
                    energy_uj: energy,
                    time: now,
                });
            }
        }
    } else if let Some(ref p) = paths.cpu_pwr_path {
        if let Ok(s) = fs::read_to_string(p) {
            if let Ok(micro) = s.trim().parse::<f64>() {
                stats.cpu_pwr = micro / 1_000_000.0;
            }
        }
    }

    // ── 5. Fan Speeds from Direct Cached Paths ─────────────────
    if let Some(ref p) = paths.fan1_path {
        if let Ok(s) = fs::read_to_string(p) {
            if let Ok(rpm) = s.trim().parse::<i32>() {
                stats.fan1_rpm = rpm;
            }
        }
    }
    if let Some(ref p) = paths.fan2_path {
        if let Ok(s) = fs::read_to_string(p) {
            if let Ok(rpm) = s.trim().parse::<i32>() {
                stats.fan2_rpm = rpm;
            }
        }
    }
    // ── EC duty-cycle RPM fallback for boards without hwmon fan_input ──────
    // Board 8A42 (and siblings like 8A43, 8E35) have no fan1_input/fan2_input
    // in the hp_wmi hwmon; the amdgpu sensor reports 0. Read EC registers 0x2E
    // (fan1 duty %) and 0x2F (fan2 duty %) and approximate RPM as duty×50
    // (range 0–5000, typical max ~4800 RPM). Tagged "(EC approx)" in the
    // diagnostic report. Closes #233.
    if stats.fan1_rpm == 0 && stats.fan2_rpm == 0 {
        let board_id = std::fs::read_to_string("/sys/class/dmi/id/board_name").unwrap_or_default();
        if crate::ec::LinuxEcController::needs_ec_fallback_for_board(board_id.trim()) {
            use std::io::{Read, Seek, SeekFrom};
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .read(true)
                .open("/sys/kernel/debug/ec/ec0/io")
            {
                let mut buf = [0u8; 1];
                // Fan 1 duty %
                if f.seek(SeekFrom::Start(0x2E)).is_ok()
                    && f.read_exact(&mut buf).is_ok()
                    && buf[0] > 0
                {
                    stats.fan1_rpm = (buf[0] as i32).saturating_mul(50);
                }
                // Fan 2 duty %
                if f.seek(SeekFrom::Start(0x2F)).is_ok()
                    && f.read_exact(&mut buf).is_ok()
                    && buf[0] > 0
                {
                    stats.fan2_rpm = (buf[0] as i32).saturating_mul(50);
                }
            }
        }
    }
    stats.fan_rpm = stats.fan1_rpm.max(stats.fan2_rpm);

    // ── 6. Thermal Throttle Count ──────────────────────────────
    for p in &paths.throttle_paths {
        if let Ok(s) = fs::read_to_string(p) {
            if let Ok(c) = s.trim().parse::<u32>() {
                stats.cpu_throttle_count += c;
            }
        }
    }

    // ── 7. GPU Telemetry ───────────────────────────────────────────
    let nvidia_state = check_nvidia_state();
    let is_nvidia_awake = nvidia_state.unwrap_or(false);
    let has_nvidia = nvidia_state.is_some();
    let mut nvml_timed_out = false;

    // 1. Check if we are in an intentional quiet window to let the driver sleep
    let in_cooldown = {
        let guard = GPU_IDLE_COOLDOWN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(until) = *guard {
            std::time::Instant::now() < until
        } else {
            false
        }
    };

    // 2. If NVIDIA is sleeping (D3cold) OR in cooldown, DO NOT TOUCH NVML OR HWMON AT ALL
    if has_nvidia && !is_nvidia_awake {
        try_release_nvml();
        stats.gpu_temp = 0;
        stats.gpu_pwr = -1.0;
        stats.gpu_sample_state = omen_types::GpuSampleState::Suspended;
    } else if has_nvidia && in_cooldown {
        stats.gpu_temp = 0;
        stats.gpu_pwr = -2.0;
        stats.gpu_sample_state = omen_types::GpuSampleState::Deferred;
    } else if is_nvidia_awake {
        // 3. GPU is active AND cooldown expired. Safe to sample NVML for active processes.
        let mut has_active_clients = false;

        if let Some(metrics) = fetch_gpu_metrics_with_timeout() {
            stats.gpu_sample_state = if metrics.temp.is_some() || metrics.power.is_some() {
                omen_types::GpuSampleState::Active
            } else if !metrics.has_clients && !metrics.display_attached {
                // No dGPU clients: NVML is deliberately not queried so the card can suspend.
                omen_types::GpuSampleState::Deferred
            } else {
                omen_types::GpuSampleState::Unavailable
            };
            // A display on the dGPU keeps it in D0 anyway: keep sampling, no quiet window.
            has_active_clients = metrics.has_clients || metrics.display_attached;
            if let Some(t) = metrics.temp {
                stats.gpu_temp = t;
            }
            if let Some(p) = metrics.power {
                stats.gpu_pwr = p;
            }
            if let Some(u) = metrics.util {
                stats.gpu_load = u;
            }
            stats.gpu_freq_mhz = metrics.clock_mhz;

            if has_active_clients {
                // Workload running: clear cooldown
                let mut guard = GPU_IDLE_COOLDOWN.lock().unwrap_or_else(|e| e.into_inner());
                *guard = None;
            }
        } else {
            // NVML timed out! The NVIDIA driver is busy/hanging.
            stats.gpu_sample_state = omen_types::GpuSampleState::Unavailable;
            nvml_timed_out = true;
        }
        if !has_active_clients {
            // Zero game/render clients detected. Arm 12s quiet window so kernel can suspend.
            let mut guard = GPU_IDLE_COOLDOWN.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(std::time::Instant::now() + std::time::Duration::from_secs(12));
            if stats.gpu_pwr <= 0.0 {
                stats.gpu_pwr = -2.0;
            }
        }
    }

    // Fallback to sysfs hwmon GPU paths if NVML did not yield metrics (e.g. open source drivers like nouveau/amdgpu)
    if !has_nvidia && !nvml_timed_out {
        let hwmon_gpu = read_hwmon_gpu_metrics(
            paths.gpu_temp_path.as_deref(),
            paths.gpu_pwr_path.as_deref(),
        );
        if hwmon_gpu.suspended {
            stats.gpu_temp = 0;
            stats.gpu_pwr = -1.0;
            stats.gpu_sample_state = omen_types::GpuSampleState::Suspended;
        } else {
            if stats.gpu_temp == 0 {
                if let Some(t) = hwmon_gpu.temp {
                    stats.gpu_temp = t;
                }
            }
            if stats.gpu_pwr <= 0.0 {
                if let Some(p) = hwmon_gpu.power_w {
                    stats.gpu_pwr = p;
                }
            }
            if stats.gpu_temp > 0 || stats.gpu_pwr > 0.0 {
                stats.gpu_sample_state = omen_types::GpuSampleState::Active;
            }
        }
    }
    // Total System Power: expose the provenance instead of presenting a fixed overhead as measured.
    stats.total_power_estimated = Some(true);
    stats.total_power_partial = Some(
        stats.cpu_pwr <= 0.0
            || !matches!(
                stats.gpu_sample_state,
                omen_types::GpuSampleState::Active | omen_types::GpuSampleState::Suspended
            ),
    );
    let mut real_pwr = false;
    if stats.cpu_pwr > 0.0 || stats.gpu_pwr > 0.0 {
        stats.total_pwr = stats.cpu_pwr.max(0.0) + stats.gpu_pwr.max(0.0) + 11.5;
        real_pwr = true;
    } else {
        // Fallback to battery discharge wattage
        if let Some(ref p) = paths.battery_pwr_path {
            if let Ok(s) = fs::read_to_string(p) {
                if let Ok(micro) = s.trim().parse::<f64>() {
                    stats.total_pwr = micro / 1_000_000.0;
                    stats.total_power_estimated = Some(false);
                    stats.total_power_partial = Some(false);
                    real_pwr = true;
                }
            }
        }
        if stats.total_pwr == 0.0 {
            stats.total_pwr = 16.0;
        }
    }

    if stats.cpu_temp == 0 {
        stats.cpu_temp = 45;
    }
    // gpu_temp == 0 means "unavailable" (asleep / unsampled); do not fabricate a reading.
    if stats.cpu_pwr == 0.0 && !real_pwr {
        stats.cpu_pwr = stats.total_pwr * 0.45;
    }
    if stats.gpu_pwr == 0.0 && !real_pwr {
        stats.gpu_pwr = stats.total_pwr * 0.15;
    }

    if has_nvidia && !is_nvidia_awake {
        stats.gpu_pwr = -1.0;
        stats.gpu_sample_state = omen_types::GpuSampleState::Suspended;
    }

    // Sanitize any NaNs that might crash JSON serialization
    if stats.cpu_load.is_nan() {
        stats.cpu_load = 0.0;
    }
    if stats.cpu_pwr.is_nan() {
        stats.cpu_pwr = 0.0;
    }
    if stats.gpu_load.is_nan() {
        stats.gpu_load = 0.0;
    }
    if stats.gpu_pwr.is_nan() {
        stats.gpu_pwr = 0.0;
    }
    if stats.ram_frac.is_nan() {
        stats.ram_frac = 0.0;
    }
    if stats.disk_frac.is_nan() {
        stats.disk_frac = 0.0;
    }
    if stats.total_pwr.is_nan() {
        stats.total_pwr = 0.0;
    }

    // ── 8. Chassis / IR Temperature (WMI 0x23 via hp-wmi sysfs) ──────────
    // The file is only created when the firmware supports the query, so a
    // missing file is a normal "not supported" condition, not an error.
    // Querying it triggers an ACPI WMI call which causes AE_AML_BUFFER_LIMIT BIOS
    // errors on boards like 8D87. Cache the value for 60 seconds to prevent
    // flooding journald with 36 error lines/min while preserving UI telemetry.
    static CHASSIS_CACHE: std::sync::Mutex<Option<(std::time::Instant, i32)>> =
        std::sync::Mutex::new(None);
    if let Ok(mut cache) = CHASSIS_CACHE.lock() {
        let now = std::time::Instant::now();
        let should_read = match *cache {
            Some((last_read, _)) => now.duration_since(last_read).as_secs() >= 60,
            None => true,
        };
        if should_read {
            let val = fs::read_to_string("/sys/devices/platform/hp-wmi/chassis_temp")
                .ok()
                .and_then(|s| s.trim().parse::<i32>().ok())
                .unwrap_or(0);
            *cache = Some((now, val));
            stats.chassis_temp = val;
        } else if let Some((_, val)) = *cache {
            stats.chassis_temp = val;
        }
    }

    // ── 9. Board verification flag ────────────────────────────────────────
    let board_id = fs::read_to_string("/sys/class/dmi/id/board_name").unwrap_or_default();
    stats.board_verified =
        crate::capabilities::LinuxCapabilityClassifier::is_board_verified(board_id.trim());

    // ── 10. Live Battery Telemetry ─────────────────────────────────────────
    stats.battery = crate::sysmon::battery::current_battery();

    // ── 11. Network adapters and (on-demand) latency ──────────────────────
    stats.network = Some(crate::sysmon::network::current_network());

    stats
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amdgpu_hwmon_skips_reading_when_device_runtime_suspended() {
        let dir = std::env::temp_dir().join(format!(
            "omen-stats-amdgpu-susp-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let hwmon = dir.join("hwmon4");
        fs::create_dir_all(hwmon.join("device/power")).unwrap();
        fs::write(hwmon.join("name"), "amdgpu\n").unwrap();
        fs::write(hwmon.join("device/power/runtime_status"), "suspended\n").unwrap();
        let t1 = hwmon.join("temp1_input");
        let p1 = hwmon.join("power1_average");
        fs::write(&t1, "58000\n").unwrap();
        fs::write(&p1, "21000000\n").unwrap();

        let reading = read_hwmon_gpu_metrics(Some(&t1), Some(&p1));
        assert_eq!(
            reading,
            HwmonGpuReading {
                suspended: true,
                temp: None,
                power_w: None,
            }
        );

        // Once active, temperature and power are read normally.
        fs::write(hwmon.join("device/power/runtime_status"), "active\n").unwrap();
        let active = read_hwmon_gpu_metrics(Some(&t1), Some(&p1));
        assert_eq!(
            active,
            HwmonGpuReading {
                suspended: false,
                temp: Some(58),
                power_w: Some(21.0),
            }
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn amdgpu_hwmon_walks_up_pci_device_power_when_device_symlink_absent() {
        let dir = std::env::temp_dir().join(format!(
            "omen-stats-amdgpu-pci-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let hwmon = dir.join("hwmon/hwmon4");
        fs::create_dir_all(&hwmon).unwrap();
        fs::create_dir_all(dir.join("power")).unwrap();
        fs::write(dir.join("power/runtime_status"), "suspended\n").unwrap();
        let t1 = hwmon.join("temp1_input");
        fs::write(&t1, "45000\n").unwrap();

        assert!(is_hwmon_device_suspended(&t1));
        fs::remove_file(dir.join("power/runtime_status")).unwrap();
        assert!(!is_hwmon_device_suspended(&t1));

        let _ = fs::remove_dir_all(&dir);
    }
}
