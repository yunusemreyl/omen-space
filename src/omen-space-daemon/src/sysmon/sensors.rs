pub use omen_types::HardwareSpecs;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::OnceLock;
// ── Sensor Path Cache for Zero-Glob Overhead ────────────────
#[derive(Clone)]
pub struct SensorPaths {
    pub cpu_temp_path: Option<PathBuf>,
    pub cpu_pwr_path: Option<PathBuf>,
    pub fan1_path: Option<PathBuf>,
    pub fan2_path: Option<PathBuf>,
    pub throttle_paths: Vec<PathBuf>,
    pub gpu_temp_path: Option<PathBuf>,
    pub gpu_pwr_path: Option<PathBuf>,
    pub battery_pwr_path: Option<PathBuf>,
    pub rapl_energy_path: Option<PathBuf>,
}

pub static SENSOR_PATHS: Mutex<Option<(SensorPaths, std::time::Instant)>> = Mutex::new(None);
pub static SPECS_CACHE: OnceLock<HardwareSpecs> = OnceLock::new();

// State for Instantaneous CPU load delta calculation
pub struct CpuJiffies {
    pub total: u64,
    pub idle: u64,
}
pub static PREV_JIFFIES: Mutex<Option<CpuJiffies>> = Mutex::new(None);

pub struct RaplState {
    pub energy_uj: u64,
    pub time: std::time::Instant,
}
pub static PREV_RAPL: Mutex<Option<RaplState>> = Mutex::new(None);
pub static GPU_IDLE_COOLDOWN: Mutex<Option<std::time::Instant>> = Mutex::new(None);

// ── CPU Temperature EWMA Smoother ───────────────────────────────────────────
// Rising temps are accepted immediately (safety-first: fans must respond).
// Falling temps decay at 40 % per tick to prevent fan hunting caused by
// short-lived sensor noise spikes (matches ohman's AutoTick algorithm).
static SMOOTHED_CPU_TEMP: Mutex<Option<f64>> = Mutex::new(None);

pub fn smooth_cpu_temp(raw_celsius: i32) -> i32 {
    let raw = raw_celsius as f64;
    let mut guard = SMOOTHED_CPU_TEMP.lock().unwrap_or_else(|e| e.into_inner());
    let smoothed = match *guard {
        None => raw,
        Some(prev) => {
            if raw >= prev {
                // Rising: take the new value immediately
                raw
            } else {
                // Falling: decay 40 % toward the new value per tick
                prev + 0.40 * (raw - prev)
            }
        }
    };
    *guard = Some(smoothed);
    smoothed.round() as i32
}
/// Returns true when `path` exists and reads back as a plausible RPM value.
pub(crate) fn fan_input_reads_ok(path: &std::path::Path) -> bool {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .is_some_and(|rpm| (0..=20_000).contains(&rpm))
}

/// One-shot verdict for WMAA-abort-prone boards: probe fan1_input once and remember the
/// answer, so a board whose fan query really does abort is not re-queried on every rescan.
/// Nothing is cached while the node is absent (hp-wmi may not have finished probing yet).
fn abort_prone_fan_readback_ok(fan1_input: &std::path::Path) -> bool {
    static VERDICT: OnceLock<bool> = OnceLock::new();
    if let Some(ok) = VERDICT.get() {
        return *ok;
    }
    if !fan1_input.exists() {
        return false;
    }
    *VERDICT.get_or_init(|| fan_input_reads_ok(fan1_input))
}

fn read_trimmed_file(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn gpu_hwmon_priority(hwmon_dir: &Path, driver_name: &str) -> u8 {
    let boot_vga = read_trimmed_file(&hwmon_dir.join("device/boot_vga"));
    let pci_class =
        read_trimmed_file(&hwmon_dir.join("device/class")).map(|c| c.to_ascii_lowercase());
    let is_non_boot = boot_vga.as_deref() == Some("0");
    let is_boot_vga = boot_vga.as_deref() == Some("1");
    let is_secondary_class = pci_class
        .as_deref()
        .is_some_and(|c| c.starts_with("0x0380") || c.starts_with("0x0302"));

    if driver_name.contains("amdgpu") {
        if is_non_boot && is_secondary_class {
            4
        } else if is_non_boot || (is_secondary_class && !is_boot_vga) {
            3
        } else if !is_boot_vga {
            2
        } else {
            1
        }
    } else if is_non_boot || is_secondary_class {
        4
    } else {
        3
    }
}

pub(crate) fn find_gpu_hwmon_in(hwmon_root: &Path) -> (Option<PathBuf>, Option<PathBuf>) {
    let Ok(entries) = fs::read_dir(hwmon_root) else {
        return (None, None);
    };
    let mut dirs: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    dirs.sort();

    let mut best_priority = 0u8;
    let mut best_temp = None;
    let mut best_pwr = None;

    for entry in dirs {
        let Some(name) = read_trimmed_file(&entry.join("name")) else {
            continue;
        };
        if !name.contains("nouveau") && !name.contains("amdgpu") && !name.contains("nvidia") {
            continue;
        }

        let t1 = entry.join("temp1_input");
        let temp = t1.exists().then_some(t1);
        let p1_avg = entry.join("power1_average");
        let p1_inp = entry.join("power1_input");
        let pwr = if p1_avg.exists() {
            Some(p1_avg)
        } else if p1_inp.exists() {
            Some(p1_inp)
        } else {
            None
        };
        if temp.is_none() && pwr.is_none() {
            continue;
        }

        let prio = gpu_hwmon_priority(&entry, &name);
        if prio > best_priority {
            best_priority = prio;
            best_temp = temp;
            best_pwr = pwr;
        }
    }

    (best_temp, best_pwr)
}

pub(crate) fn pick_preferred_lspci_gpu(lspci_output: &str) -> Option<String> {
    let mut best: Option<(u8, String)> = None;

    for line in lspci_output.lines() {
        let is_vga = line.contains("VGA compatible controller");
        let is_3d = line.contains("3D controller");
        let is_display = line.contains("Display controller");
        if !is_vga && !is_3d && !is_display {
            continue;
        }

        let is_nvidia = line.contains("NVIDIA");
        let is_amd = line.contains("AMD");
        let is_intel = line.contains("Intel");
        if !is_nvidia && !is_amd && !is_intel {
            continue;
        }

        let Some(pos) = line.find(": ") else {
            continue;
        };
        let desc = &line[pos + 2..];
        let clean = if let Some(bracket_end) = desc.find("]: ") {
            &desc[bracket_end + 3..]
        } else {
            desc
        }
        .trim();
        if clean.is_empty() {
            continue;
        }

        let lower = clean.to_ascii_lowercase();
        let is_known_amd_igpu = lower.contains("radeon 680m")
            || lower.contains("radeon 780m")
            || lower.contains("radeon 760m")
            || lower.contains("radeon 740m")
            || lower.contains("radeon 660m")
            || lower.contains("rembrandt")
            || lower.contains("phoenix")
            || lower.contains("radeon graphics");
        let is_known_intel_igpu = lower.contains("uhd graphics")
            || lower.contains("iris")
            || lower.contains("integrated graphics");

        let priority = if is_nvidia {
            4
        } else if is_amd
            && !is_known_amd_igpu
            && (is_display || is_3d || lower.contains("radeon rx"))
        {
            3
        } else if (is_display || is_3d) && !is_known_amd_igpu && !is_known_intel_igpu {
            2
        } else {
            1
        };

        if best.as_ref().is_none_or(|(p, _)| priority > *p) {
            best = Some((priority, clean.to_string()));
        }
    }

    best.map(|(_, s)| s)
}

pub fn init_sensor_paths() -> SensorPaths {
    let mut cpu_temp_path = None;
    let mut cpu_pwr_path = None;
    let mut fan1_path = None;
    let mut fan2_path = None;
    let mut throttle_paths = Vec::new();

    let mut battery_pwr_path = None;
    let mut rapl_energy_path = None;

    if let Ok(entries) = glob::glob("/sys/class/hwmon/hwmon*") {
        for entry in entries.filter_map(Result::ok) {
            let name_path = entry.join("name");
            if let Ok(name) = fs::read_to_string(&name_path) {
                let name = name.trim();
                if name == "coretemp" || name == "k10temp" || name == "zenpower" {
                    let t1 = entry.join("temp1_input");
                    if t1.exists() {
                        cpu_temp_path = Some(t1);
                    }
                    let p1 = entry.join("power1_input");
                    if p1.exists() {
                        cpu_pwr_path = Some(p1);
                    }
                } else if name == "hp_wmi" || name == "hp" || name == "omen" {
                    let board_id =
                        std::fs::read_to_string("/sys/class/dmi/id/board_name").unwrap_or_default();
                    let abort_prone =
                        crate::capabilities::LinuxCapabilityClassifier::is_wmaa_abort_prone_board(
                            &board_id,
                        );
                    let f1 = entry.join("fan1_input");
                    let f2 = entry.join("fan2_input");
                    // WMAA-abort-prone boards (878A etc.) used to be denied hwmon RPM outright,
                    // which left the monitor at 0 RPM even when the legacy fan-speed query works.
                    // hp-wmi only exposes fan*_input when that query succeeded at probe, so a
                    // single cached read-back check is enough to tell working boards apart.
                    if !abort_prone || abort_prone_fan_readback_ok(&f1) {
                        if f1.exists() {
                            fan1_path = Some(f1);
                        }
                        if f2.exists() {
                            fan2_path = Some(f2);
                        }
                    }
                } else if name == "acpi_fan" && fan1_path.is_none() {
                    // Fallback when hp_wmi hwmon is absent (e.g. Secure Boot blocking
                    // out-of-tree hp-wmi on 8D88 / 8D42): ACPI fan tachometer still
                    // reports real RPM; hp_wmi remains authoritative whenever present.
                    let f1 = entry.join("fan1_input");
                    if f1.exists() {
                        fan1_path = Some(f1);
                    }
                    let f2 = entry.join("fan2_input");
                    if f2.exists() {
                        fan2_path = Some(f2);
                    }
                }
            }
        }
    }

    let (gpu_temp_path, gpu_pwr_path) = find_gpu_hwmon_in(Path::new("/sys/class/hwmon"));

    if let Ok(entries) =
        glob::glob("/sys/devices/system/cpu/cpu*/thermal_throttle/package_throttle_count")
    {
        for entry in entries.filter_map(Result::ok) {
            throttle_paths.push(entry);
        }
    }

    if let Ok(mut entries) = glob::glob("/sys/class/powercap/intel-rapl:0/energy_uj") {
        if let Some(Ok(entry)) = entries.next() {
            rapl_energy_path = Some(entry);
        }
    }

    // Check battery power for total wattage fallback
    let bat0 = PathBuf::from("/sys/class/power_supply/BAT0/power_now");
    let bat1 = PathBuf::from("/sys/class/power_supply/BAT1/power_now");
    if bat0.exists() {
        battery_pwr_path = Some(bat0);
    } else if bat1.exists() {
        battery_pwr_path = Some(bat1);
    }

    SensorPaths {
        cpu_temp_path,
        cpu_pwr_path,
        fan1_path,
        fan2_path,
        throttle_paths,
        gpu_temp_path,
        gpu_pwr_path,
        battery_pwr_path,
        rapl_energy_path,
    }
}

pub fn get_hardware_specs() -> HardwareSpecs {
    SPECS_CACHE
        .get_or_init(|| {
            let mut specs = HardwareSpecs::default();

            // 1. Product Name
            let mut prod = fs::read_to_string("/sys/class/dmi/id/product_name")
                .unwrap_or_else(|_| "Victus by HP Gaming Laptop".to_string())
                .trim()
                .to_string();
            if prod.is_empty() {
                prod = "Victus by HP Gaming Laptop 16".to_string();
            }
            specs.product_name = prod;
            specs.board_name = fs::read_to_string("/sys/class/dmi/id/board_name")
                .map(|s| s.trim().to_string())
                .unwrap_or_default();

            // 2. CPU info
            let mut cpu_name = String::from("Intel Core Processor");
            let mut cpu_cores = 0;
            if let Ok(cpuinfo) = fs::read_to_string("/proc/cpuinfo") {
                for line in cpuinfo.lines() {
                    if line.starts_with("model name")
                        && cpu_name.starts_with("Intel Core Processor")
                    {
                        if let Some(name) = line.split(':').nth(1) {
                            cpu_name = name.trim().to_string();
                        }
                    }
                    if line.starts_with("processor") {
                        cpu_cores += 1;
                    }
                }
            }
            let clean_cpu = cpu_name
                .replace("(R)", "")
                .replace("(TM)", "")
                .replace("12th Gen ", "")
                .replace("13th Gen ", "")
                .replace("14th Gen ", "")
                .replace("15th Gen ", "")
                .trim()
                .to_string();
            specs.cpu_spec = if cpu_cores > 0 {
                format!("{}  ·  {} Threads", clean_cpu, cpu_cores)
            } else {
                clean_cpu
            };

            // 3. GPU info
            let mut gpu_str = String::from("Unknown GPU");
            if let Ok(output) = Command::new("nvidia-smi")
                .args([
                    "--query-gpu=name,memory.total",
                    "--format=csv,noheader,nounits",
                ])
                .output()
            {
                let out_str = String::from_utf8_lossy(&output.stdout);
                let parts: Vec<&str> = out_str.trim().split(',').collect();
                if parts.len() >= 2 {
                    let name = parts[0].trim();
                    if let Ok(mb) = parts[1].trim().parse::<f64>() {
                        let gb = (mb / 1024.0).round() as i32;
                        gpu_str = format!("{}  ·  {} GB VRAM", name, gb);
                    } else {
                        gpu_str = name.to_string();
                    }
                } else if !parts.is_empty() && !parts[0].is_empty() {
                    gpu_str = parts[0].trim().to_string();
                }
            }
            if gpu_str == "Unknown GPU" {
                if let Ok(output) = Command::new("lspci").output() {
                    let out_str = String::from_utf8_lossy(&output.stdout);
                    if let Some(picked) = pick_preferred_lspci_gpu(&out_str) {
                        gpu_str = picked;
                    }
                }
            }
            specs.gpu_spec = gpu_str;

            // 4. RAM info
            let mut total_gb = 16;
            if let Ok(meminfo) = fs::read_to_string("/proc/meminfo") {
                for line in meminfo.lines() {
                    if line.starts_with("MemTotal:") {
                        if let Some(val_str) = line.split_whitespace().nth(1) {
                            if let Ok(kb) = val_str.parse::<f64>() {
                                total_gb = (kb / 1024.0 / 1024.0).round() as i32;
                            }
                        }
                        break;
                    }
                }
            }
            specs.ram_spec = format!("{} GB RAM", total_gb);

            // 5. Internal drives. `GetHardwareSpecs` re-probes these on every call (see
            // interface.rs) so a hot-added drive shows up; this seeds the cached copy.
            crate::sysmon::drives::refresh_specs(&mut specs);

            // 6. OS & Kernel
            let mut os_name = String::from("Linux");
            if let Ok(os_release) = fs::read_to_string("/etc/os-release") {
                for line in os_release.lines() {
                    if line.starts_with("PRETTY_NAME=") {
                        let val = line.trim_start_matches("PRETTY_NAME=").trim_matches('"');
                        os_name = val.to_string();
                        break;
                    }
                }
            }
            let kernel = fs::read_to_string("/proc/sys/kernel/osrelease")
                .unwrap_or_else(|_| "Linux".to_string())
                .trim()
                .to_string();
            specs.kernel_version = kernel.clone();
            specs.os_spec = format!("{}  ·  Linux {}", os_name, kernel);

            // 7. BIOS Version
            if let Ok(bios) = fs::read_to_string("/sys/class/dmi/id/bios_version") {
                specs.bios_version = bios.trim().to_string();
            } else {
                specs.bios_version = "Unknown".to_string();
            }

            // 7.1 EC Version
            if let Ok(ec) = fs::read_to_string("/sys/class/dmi/id/ec_firmware_release") {
                specs.ec_version = ec.trim().to_string();
            } else {
                specs.ec_version = "Unknown".to_string();
            }

            // 8. vBIOS Version
            if let Ok(output) = Command::new("nvidia-smi")
                .args(["--query-gpu=vbios_version", "--format=csv,noheader"])
                .output()
            {
                let vbios = String::from_utf8_lossy(&output.stdout).trim().to_string();
                specs.vbios_version = if !vbios.is_empty() {
                    vbios
                } else {
                    "Unknown".to_string()
                };
            } else {
                specs.vbios_version = "Unknown".to_string();
            }

            // 9. NVIDIA Driver Version
            specs.nvidia_driver = fs::read_to_string("/proc/driver/nvidia/version")
                .ok()
                .and_then(|content| {
                    for line in content.lines() {
                        if line.contains("NVRM version:") {
                            let parts: Vec<&str> = line.split_whitespace().collect();
                            for part in parts {
                                if part.contains('.')
                                    && part.chars().next().is_some_and(|c| c.is_ascii_digit())
                                {
                                    return Some(part.to_string());
                                }
                            }
                        }
                    }
                    None
                })
                .unwrap_or_else(|| "Unknown".to_string());

            // 10. Battery Spec
            if let Some(bat) = crate::sysmon::battery::current_battery() {
                let cap_wh = bat.energy_full_wh.or(bat.energy_design_wh).unwrap_or(0.0);
                let health_str = bat
                    .health_pct
                    .map(|h| format!(" · {:.0}% Health", h))
                    .unwrap_or_default();
                let cycles_str = bat
                    .cycle_count
                    .map(|c| format!(" ({} cycles)", c))
                    .unwrap_or_default();
                if cap_wh > 0.0 {
                    specs.battery_spec =
                        format!("{:.1} Wh Li-ion{}{}", cap_wh, health_str, cycles_str);
                } else {
                    specs.battery_spec = format!("{}%{}", bat.charge_pct, health_str);
                }
            }

            specs
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fan_input_readback_accepts_only_parseable_rpm() {
        let dir = std::env::temp_dir().join(format!("omen-sensors-fan-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let ok = dir.join("fan1_input");
        let stopped = dir.join("fan2_input");
        let garbage = dir.join("fan3_input");
        fs::write(&ok, "2591\n").unwrap();
        fs::write(&stopped, "0\n").unwrap();
        fs::write(&garbage, "Invalid argument\n").unwrap();

        let results = (
            fan_input_reads_ok(&ok),
            fan_input_reads_ok(&stopped),
            fan_input_reads_ok(&garbage),
            fan_input_reads_ok(&dir.join("fan4_input")),
        );
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(results, (true, true, false, false));
    }

    #[test]
    fn lspci_gpu_picker_prefers_discrete_amd_display_controller_over_igpu() {
        let lspci_victus_8d07 = "\
03:00.0 Display controller: Advanced Micro Devices, Inc. [AMD/ATI] Navi 24 [Radeon RX 6550M] (rev c1)
07:00.0 VGA compatible controller: Advanced Micro Devices, Inc. [AMD/ATI] Rembrandt [Radeon 680M] (rev 0b)";
        assert_eq!(
            pick_preferred_lspci_gpu(lspci_victus_8d07).as_deref(),
            Some("Advanced Micro Devices, Inc. [AMD/ATI] Navi 24 [Radeon RX 6550M] (rev c1)")
        );

        // Even if the iGPU appears first in lspci output, discrete Radeon RX still wins.
        let reversed = "\
07:00.0 VGA compatible controller: Advanced Micro Devices, Inc. [AMD/ATI] Rembrandt [Radeon 680M] (rev 0b)
03:00.0 Display controller: Advanced Micro Devices, Inc. [AMD/ATI] Navi 24 [Radeon RX 6550M] (rev c1)";
        assert_eq!(
            pick_preferred_lspci_gpu(reversed).as_deref(),
            Some("Advanced Micro Devices, Inc. [AMD/ATI] Navi 24 [Radeon RX 6550M] (rev c1)")
        );

        // NVIDIA dGPU beats integrated AMD Phoenix / 780M.
        let amd_nvidia = "\
c4:00.0 VGA compatible controller: Advanced Micro Devices, Inc. [AMD/ATI] Phoenix1 (rev c1)
01:00.0 3D controller: NVIDIA Corporation AD107M [GeForce RTX 4060 Max-Q / Mobile] (rev a1)";
        assert_eq!(
            pick_preferred_lspci_gpu(amd_nvidia).as_deref(),
            Some("NVIDIA Corporation AD107M [GeForce RTX 4060 Max-Q / Mobile] (rev a1)")
        );

        // Single integrated GPU falls back cleanly.
        let igpu_only = concat!(
            "07:00.0 VGA compatible controller: ",
            "Advanced Micro Devices, Inc. [AMD/ATI] Rembrandt [Radeon 680M] (rev 0b)",
        );
        assert_eq!(
            pick_preferred_lspci_gpu(igpu_only).as_deref(),
            Some("Advanced Micro Devices, Inc. [AMD/ATI] Rembrandt [Radeon 680M] (rev 0b)")
        );

        // Non-GPU output returns None.
        let non_gpu = "00:1f.3 Audio device: Intel Corporation";
        assert_eq!(pick_preferred_lspci_gpu(non_gpu), None);
    }

    #[test]
    fn find_gpu_hwmon_prefers_discrete_amdgpu_over_igpu_and_falls_back() {
        let dir = std::env::temp_dir().join(format!(
            "omen-sensors-amdgpu-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);

        // hwmon0: integrated Radeon 680M (boot_vga=1, class=0x030000)
        let igpu = dir.join("hwmon0");
        fs::create_dir_all(igpu.join("device")).unwrap();
        fs::write(igpu.join("name"), "amdgpu\n").unwrap();
        fs::write(igpu.join("device/boot_vga"), "1\n").unwrap();
        fs::write(igpu.join("device/class"), "0x030000\n").unwrap();
        fs::write(igpu.join("temp1_input"), "42000\n").unwrap();
        fs::write(igpu.join("power1_average"), "9000000\n").unwrap();

        // Single iGPU fallback works when dGPU is absent.
        let (t_only, p_only) = find_gpu_hwmon_in(&dir);
        assert_eq!(t_only, Some(igpu.join("temp1_input")));
        assert_eq!(p_only, Some(igpu.join("power1_average")));

        // hwmon1: discrete RX 6550M (boot_vga=0, class=0x038000)
        let dgpu = dir.join("hwmon1");
        fs::create_dir_all(dgpu.join("device")).unwrap();
        fs::write(dgpu.join("name"), "amdgpu\n").unwrap();
        fs::write(dgpu.join("device/boot_vga"), "0\n").unwrap();
        fs::write(dgpu.join("device/class"), "0x038000\n").unwrap();
        fs::write(dgpu.join("temp1_input"), "55000\n").unwrap();
        fs::write(dgpu.join("power1_average"), "25000000\n").unwrap();

        let (t_both, p_both) = find_gpu_hwmon_in(&dir);
        assert_eq!(t_both, Some(dgpu.join("temp1_input")));
        assert_eq!(p_both, Some(dgpu.join("power1_average")));

        let _ = fs::remove_dir_all(&dir);
    }
}
