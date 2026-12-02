//! Per-device power, voltage, and TCC slider/enforcement bounds.
//!
//! Combines board capabilities (`boards.json`), CPU SKU traits, and live kernel
//! telemetry (`intel-rapl`, `TCC Offset` cooling device, `k10temp`, observed
//! boot baseline) so every laptop exposes realistic, hardware-grounded bounds.

use crate::capabilities::ModelCapabilities;
use std::path::Path;

const RAPL_PL1_MAX_PATH: &str =
    "/sys/class/powercap/intel-rapl/intel-rapl:0/constraint_0_max_power_uw";
const RAPL_PL2_MAX_PATH: &str =
    "/sys/class/powercap/intel-rapl/intel-rapl:0/constraint_1_max_power_uw";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PowerLimitBounds {
    pub pl1_min_w: u32,
    pub pl1_max_w: u32,
    pub pl2_min_w: u32,
    pub pl2_max_w: u32,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndervoltBounds {
    pub core_min: i32,
    pub core_max: i32,
    pub core_step: u32,
    pub cache_min: i32,
    pub cache_max: i32,
    pub cache_step: u32,
    pub co_supported: bool,
    pub tcc_min: i32,
    pub tcc_max: i32,
    pub tj_max: i32,
    pub source: String,
}

/// Read `constraint_{0,1}_max_power_uw` from Linux `intel-rapl` sysfs as watts.
pub fn read_rapl_hw_max_w() -> (Option<u32>, Option<u32>) {
    read_rapl_hw_max_w_at(
        Path::new(RAPL_PL1_MAX_PATH),
        Path::new(RAPL_PL2_MAX_PATH),
    )
}

fn read_rapl_hw_max_w_at(pl1_path: &Path, pl2_path: &Path) -> (Option<u32>, Option<u32>) {
    let parse_w = |p: &Path| -> Option<u32> {
        let raw = std::fs::read_to_string(p).ok()?;
        let uw = raw.trim().parse::<u64>().ok()?;
        let w = (uw / 1_000_000) as u32;
        (15..=350).contains(&w).then_some(w)
    };
    (parse_w(pl1_path), parse_w(pl2_path))
}

/// Read the maximum TCC offset exposed by Linux `processor_thermal_device_pci`
/// (`TCC Offset` thermal cooling device), if present.
pub fn read_intel_tcc_cooling_max() -> Option<i32> {
    read_intel_tcc_cooling_max_at(Path::new("/sys/class/thermal"))
}

fn read_intel_tcc_cooling_max_at(thermal_root: &Path) -> Option<i32> {
    let entries = std::fs::read_dir(thermal_root).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("cooling_device") {
            continue;
        }
        let dir = entry.path();
        let Ok(kind) = std::fs::read_to_string(dir.join("type")) else {
            continue;
        };
        if kind.trim() != "TCC Offset" {
            continue;
        }
        if let Ok(state) = std::fs::read_to_string(dir.join("max_state")) {
            if let Ok(v) = state.trim().parse::<i32>() {
                if (1..=63).contains(&v) {
                    return Some(v);
                }
            }
        }
    }
    None
}

/// Returns true when a 4-digit Ryzen SKU model token starts with `digit`
/// (e.g., `4` for `4600H`, `5` for `5800H`, `6` for `6800H`), ignoring 3-digit
/// SKUs like `Ryzen AI 9 HX 475` or `Ryzen 7 260`.
fn has_ryzen_4digit_series(cpu_upper: &str, digit: char) -> bool {
    cpu_upper
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| {
            let bytes = tok.as_bytes();
            bytes.len() >= 4
                && bytes[0] == digit as u8
                && bytes[1..4].iter().all(|b| b.is_ascii_digit())
                && (bytes.len() == 4 || !bytes[4].is_ascii_digit())
        })
}

/// Nominal AMD `TjMax` (°C) inferred from the Ryzen CPU model string.
pub fn amd_tj_max_from_cpu_spec(cpu_spec: &str) -> i32 {
    let upper = cpu_spec.to_uppercase();
    if has_ryzen_4digit_series(&upper, '4') || has_ryzen_4digit_series(&upper, '5') {
        105
    } else if has_ryzen_4digit_series(&upper, '6') {
        95
    } else {
        100
    }
}

/// Read AMD `k10temp` `temp1_crit` in °C, falling back to [`amd_tj_max_from_cpu_spec`].
pub fn read_amd_tj_max_c(cpu_spec: &str) -> i32 {
    read_amd_tj_max_c_at(Path::new("/sys/class/hwmon"), cpu_spec)
}

fn read_amd_tj_max_c_at(hwmon_root: &Path, cpu_spec: &str) -> i32 {
    if let Ok(entries) = std::fs::read_dir(hwmon_root) {
        for entry in entries.flatten() {
            let dir = entry.path();
            let Ok(name) = std::fs::read_to_string(dir.join("name")) else {
                continue;
            };
            if name.trim() != "k10temp" {
                continue;
            }
            if let Ok(crit) = std::fs::read_to_string(dir.join("temp1_crit")) {
                if let Ok(mc) = crit.trim().parse::<i64>() {
                    let c = (mc / 1000) as i32;
                    if (85..=115).contains(&c) {
                        return c;
                    }
                }
            }
        }
    }
    amd_tj_max_from_cpu_spec(cpu_spec)
}

/// Whether the AMD Ryzen generation supports SMU Curve Optimizer (Zen 3 / Zen 4 / Zen 5).
pub fn amd_co_supported(cpu_spec: &str) -> bool {
    let upper = cpu_spec.to_uppercase();
    !(has_ryzen_4digit_series(&upper, '2') || has_ryzen_4digit_series(&upper, '3'))
}

fn is_low_power_u_sku(cpu_upper: &str) -> bool {
    cpu_upper
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| {
            tok.len() >= 4
                && tok.as_bytes()[0].is_ascii_digit()
                && (tok.ends_with('U') || tok.ends_with('V'))
        })
}

fn cpu_sku_power_bounds(cpu_upper: &str, prod_upper: &str) -> (u32, u32, u32, u32) {
    if prod_upper.contains("DESKTOP") {
        return (35, 220, 65, 280);
    }
    if prod_upper.contains("TRANSCEND 14") {
        return (15, 65, 25, 85);
    }
    if prod_upper.contains("SLIM") || prod_upper.contains("TRANSCEND") {
        return (15, 85, 25, 115);
    }
    if is_low_power_u_sku(cpu_upper) && !cpu_upper.contains("HX") && !cpu_upper.contains("HS") {
        return (15, 65, 25, 85);
    }
    if cpu_upper.contains("HX") || cpu_upper.contains("I9") {
        if cpu_upper.contains("ULTRA") && cpu_upper.contains("HX") {
            return (25, 180, 45, 225);
        }
        return (25, 140, 45, 175);
    }
    let is_amd = cpu_upper.contains("AMD") || cpu_upper.contains("RYZEN");
    let is_victus = prod_upper.contains("VICTUS");
    if is_amd {
        if is_victus {
            (15, 70, 25, 95)
        } else {
            (15, 85, 25, 110)
        }
    } else if is_victus {
        (15, 80, 25, 115)
    } else if cpu_upper.contains("INTEL") || cpu_upper.contains("CORE") {
        (15, 100, 25, 135)
    } else {
        (15, 95, 25, 135)
    }
}

/// Resolve per-device PL1/PL2 bounds by combining `boards.json` limits, CPU SKU
/// characteristics, and live hardware telemetry (`hw_rapl_max`, `baseline`, `current`).
/// Never shrinks an already-observed hardware baseline or active limit.
pub fn resolve_power_limits(
    caps: &ModelCapabilities,
    cpu_spec: &str,
    product_name: &str,
    hw_rapl_max: (Option<u32>, Option<u32>),
    baseline: Option<(u32, u32)>,
    current: Option<(u32, u32)>,
) -> PowerLimitBounds {
    let cpu_upper = cpu_spec.to_uppercase();
    let prod_upper = product_name.to_uppercase();

    let (mut pl1_min_w, mut pl1_max_w, mut pl2_min_w, mut pl2_max_w, mut source) = match (
        caps.pl1_min_w,
        caps.pl1_max_w,
        caps.pl2_min_w,
        caps.pl2_max_w,
    ) {
        (Some(p1_min), Some(p1_max), Some(p2_min), Some(p2_max)) => {
            (p1_min, p1_max, p2_min, p2_max, "board".to_string())
        }
        _ => {
            let (p1_min, p1_max, p2_min, p2_max) = cpu_sku_power_bounds(&cpu_upper, &prod_upper);
            (p1_min, p1_max, p2_min, p2_max, "cpu_sku".to_string())
        }
    };

    // Shared board IDs can ship with higher-TDP HX CPUs than the base board profile.
    if cpu_upper.contains("HX")
        && !prod_upper.contains("TRANSCEND")
        && !prod_upper.contains("SLIM")
        && pl1_max_w < 125
    {
        let (hx_p1, hx_p2) = if cpu_upper.contains("ULTRA") {
            (175, 215)
        } else {
            (140, 175)
        };
        pl1_max_w = pl1_max_w.max(hx_p1);
        pl2_max_w = pl2_max_w.max(hx_p2);
    }

    let mut hw_adjusted = false;
    if let Some(m) = hw_rapl_max.0 {
        if (15..=250).contains(&m) && m > pl1_max_w {
            pl1_max_w = m;
            hw_adjusted = true;
        }
    }
    if let Some(m) = hw_rapl_max.1 {
        if (15..=300).contains(&m) && m > pl2_max_w {
            pl2_max_w = m;
            hw_adjusted = true;
        }
    }

    for (obs_pl1, obs_pl2) in [baseline, current].into_iter().flatten() {
        if (5..=250).contains(&obs_pl1) {
            if obs_pl1 < pl1_min_w {
                pl1_min_w = ((obs_pl1 / 5) * 5).max(5);
                hw_adjusted = true;
            }
            if obs_pl1 > pl1_max_w {
                pl1_max_w = obs_pl1;
                hw_adjusted = true;
            }
        }
        if (5..=300).contains(&obs_pl2) {
            if obs_pl2 < pl2_min_w {
                pl2_min_w = ((obs_pl2 / 5) * 5).max(5);
                hw_adjusted = true;
            }
            if obs_pl2 > pl2_max_w {
                pl2_max_w = obs_pl2;
                hw_adjusted = true;
            }
        }
    }

    pl1_min_w = pl1_min_w.clamp(5, 245);
    pl1_max_w = pl1_max_w.clamp(pl1_min_w + 5, 250);
    pl2_min_w = pl2_min_w.clamp(pl1_min_w, 295);
    pl2_max_w = pl2_max_w.clamp(pl1_max_w.max(pl2_min_w + 5), 300);

    if hw_adjusted {
        source.push_str("+hardware");
    }

    PowerLimitBounds {
        pl1_min_w,
        pl1_max_w,
        pl2_min_w,
        pl2_max_w,
        source,
    }
}

/// Resolve per-device voltage offset / Curve Optimizer and TCC bounds.
#[allow(clippy::too_many_arguments)]
pub fn resolve_undervolt_limits(
    caps: &ModelCapabilities,
    cpu_spec: &str,
    is_amd: bool,
    tj_max: i32,
    kernel_tcc_max: Option<i32>,
    current_core: Option<i32>,
    current_cache: Option<i32>,
    current_tcc: Option<i32>,
) -> UndervoltBounds {
    let tj_max = tj_max.clamp(70, 125);
    let mut hw_adjusted = false;
    let has_board_uv = caps.undervolt_min_mv.is_some() || caps.tcc_max_offset.is_some();
    let mut source = if has_board_uv {
        "board".to_string()
    } else if is_amd {
        "amd_cpu".to_string()
    } else {
        "intel_cpu".to_string()
    };

    if is_amd {
        let co_supported = amd_co_supported(cpu_spec);
        let (core_min, core_max) = if co_supported { (-30, 30) } else { (0, 0) };
        let mut tcc_max = caps
            .tcc_max_offset
            .unwrap_or_else(|| (tj_max - 75).clamp(15, 25))
            .clamp(10, 30);
        if let Some(t) = current_tcc {
            if (1..=30).contains(&t) && t > tcc_max {
                tcc_max = t;
                hw_adjusted = true;
            }
        }
        if hw_adjusted {
            source.push_str("+hardware");
        }
        return UndervoltBounds {
            core_min,
            core_max,
            core_step: 1,
            cache_min: 0,
            cache_max: 0,
            cache_step: 1,
            co_supported,
            tcc_min: 0,
            tcc_max,
            tj_max,
            source,
        };
    }

    let cpu_upper = cpu_spec.to_uppercase();
    let is_12_13_14 = cpu_upper.contains("-12")
        || cpu_upper.contains("-13")
        || cpu_upper.contains("-14")
        || cpu_upper.contains("12TH GEN")
        || cpu_upper.contains("13TH GEN")
        || cpu_upper.contains("14TH GEN");
    let is_10_11 = cpu_upper.contains("-10")
        || cpu_upper.contains("-11")
        || cpu_upper.contains("10TH GEN")
        || cpu_upper.contains("11TH GEN");
    let is_unlocked_k =
        cpu_upper.contains("HX") || cpu_upper.contains("HK") || cpu_upper.contains("-K ");

    let (mut core_min, mut cache_min) = if is_12_13_14 && is_unlocked_k {
        (-175, -150)
    } else if is_10_11 {
        (-125, -100)
    } else {
        (-150, -150)
    };

    if let Some(board_min) = caps.undervolt_min_mv {
        core_min = board_min.clamp(-250, -25);
        cache_min = cache_min.max(core_min);
    }

    let mut tcc_max = caps
        .tcc_max_offset
        .unwrap_or_else(|| (tj_max - 85).clamp(15, 25));
    if let Some(k_max) = kernel_tcc_max {
        if (1..=63).contains(&k_max) && k_max < tcc_max {
            tcc_max = k_max;
            hw_adjusted = true;
        }
    }

    if let Some(c) = current_core {
        if (-250..0).contains(&c) && c < core_min {
            core_min = c;
            hw_adjusted = true;
        }
    }
    if let Some(c) = current_cache {
        if (-250..0).contains(&c) && c < cache_min {
            cache_min = c;
            hw_adjusted = true;
        }
    }
    if let Some(t) = current_tcc {
        if (1..=63).contains(&t) && t > tcc_max {
            tcc_max = t;
            hw_adjusted = true;
        }
    }

    tcc_max = tcc_max.clamp(1, 63);
    if hw_adjusted {
        source.push_str("+hardware");
    }

    UndervoltBounds {
        core_min,
        core_max: 0,
        core_step: 5,
        cache_min,
        cache_max: 0,
        cache_step: 5,
        co_supported: false,
        tcc_min: 0,
        tcc_max,
        tj_max,
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capabilities::detect;

    #[test]
    fn victus_15_amd_and_omen_max_resolve_distinct_chassis_bounds() {
        let victus_caps = detect(
            "8D07",
            "Victus by HP Gaming Laptop 15-fb2xxx",
            "AMD Ryzen 5 7535HS",
        );
        let victus = resolve_power_limits(
            &victus_caps,
            "AMD Ryzen 5 7535HS",
            "Victus by HP Gaming Laptop 15-fb2xxx",
            (None, None),
            None,
            None,
        );
        assert_eq!((victus.pl1_min_w, victus.pl1_max_w), (15, 55));
        assert_eq!((victus.pl2_min_w, victus.pl2_max_w), (25, 75));
        assert_eq!(victus.source, "board");

        let max_caps = detect(
            "8D41",
            "OMEN MAX Gaming Laptop 16-ah0xxx",
            "Intel Core Ultra 9 275HX",
        );
        let max = resolve_power_limits(
            &max_caps,
            "Intel Core Ultra 9 275HX",
            "OMEN MAX Gaming Laptop 16-ah0xxx",
            (None, None),
            None,
            None,
        );
        assert_eq!((max.pl1_min_w, max.pl1_max_w), (25, 210));
        assert_eq!((max.pl2_min_w, max.pl2_max_w), (45, 250));
        assert_eq!(max.source, "board");
    }

    #[test]
    fn hardware_rapl_baseline_and_current_never_get_clipped() {
        let caps = detect(
            "878A",
            "OMEN Laptop 15-ek0xxx",
            "Intel Core i7-10750H",
        );
        // Nominal 878A is 15..75 / 25..110; hardware baseline or RAPL max expands cleanly,
        // while a low RAPL max (e.g. 45 W TDP reported by MSR_PKG_POWER_INFO) never shrinks it.
        let bounds = resolve_power_limits(
            &caps,
            "Intel Core i7-10750H",
            "OMEN Laptop 15-ek0xxx",
            (Some(45), Some(140)),
            Some((12, 120)),
            Some((82, 125)),
        );
        assert_eq!(bounds.pl1_min_w, 10);
        assert_eq!(bounds.pl1_max_w, 82);
        assert_eq!(bounds.pl2_min_w, 25);
        assert_eq!(bounds.pl2_max_w, 140);
        assert_eq!(bounds.source, "board+hardware");
    }

    #[test]
    fn shared_board_with_hx_cpu_raises_pl_ceiling() {
        let caps = detect(
            "8DD0",
            "OMEN 17-cm3xxx",
            "14th Gen Intel Core i9-14900HX",
        );
        let bounds = resolve_power_limits(
            &caps,
            "14th Gen Intel Core i9-14900HX",
            "OMEN 17-cm3xxx",
            (None, None),
            None,
            None,
        );
        assert!(bounds.pl1_max_w >= 140);
        assert!(bounds.pl2_max_w >= 175);
    }

    #[test]
    fn unknown_board_uses_cpu_sku_classification() {
        let caps = detect(
            "FFFF",
            "HyperX OMEN Gaming Laptop 16-ap1xxx",
            "AMD Ryzen 9 8940HX",
        );
        let bounds = resolve_power_limits(
            &caps,
            "AMD Ryzen 9 8940HX",
            "HyperX OMEN Gaming Laptop 16-ap1xxx",
            (None, None),
            None,
            None,
        );
        assert_eq!((bounds.pl1_min_w, bounds.pl1_max_w), (25, 140));
        assert_eq!((bounds.pl2_min_w, bounds.pl2_max_w), (45, 175));
        assert_eq!(bounds.source, "cpu_sku");
    }

    #[test]
    fn intel_and_amd_undervolt_bounds_match_generation_and_tjmax() {
        let caps14 = detect(
            "8C77",
            "OMEN 16-wf1xxx",
            "14th Gen Intel Core i7-14700HX",
        );
        let uv14 = resolve_undervolt_limits(
            &caps14,
            "14th Gen Intel Core i7-14700HX",
            false,
            100,
            Some(15),
            None,
            None,
            None,
        );
        assert_eq!((uv14.core_min, uv14.core_max, uv14.core_step), (-175, 0, 5));
        assert_eq!(
            (uv14.cache_min, uv14.cache_max, uv14.cache_step),
            (-150, 0, 5)
        );
        assert_eq!((uv14.tcc_min, uv14.tcc_max, uv14.tj_max), (0, 15, 100));
        assert!(!uv14.co_supported);

        let caps10 = detect("878A", "OMEN 15-ek0xxx", "Intel Core i7-10750H");
        let uv10 = resolve_undervolt_limits(
            &caps10,
            "Intel Core i7-10750H",
            false,
            100,
            None,
            Some(-140),
            None,
            None,
        );
        assert_eq!(uv10.core_min, -140);
        assert_eq!(uv10.cache_min, -100);
        assert_eq!(uv10.source, "intel_cpu+hardware");

        // Ryzen 5000 (TjMax 105 -> tcc_max 25) vs Ryzen AI 9 HX 475 (3-digit 475 -> TjMax 100, CO supported)
        let caps_amd = detect("88D1", "OMEN 15-en1xxx", "AMD Ryzen 7 5800H");
        assert_eq!(amd_tj_max_from_cpu_spec("AMD Ryzen 7 5800H"), 105);
        assert_eq!(amd_tj_max_from_cpu_spec("AMD Ryzen 7 6800H"), 95);
        assert_eq!(amd_tj_max_from_cpu_spec("AMD Ryzen AI 9 HX 475"), 100);
        assert!(amd_co_supported("AMD Ryzen AI 9 365"));
        assert!(!amd_co_supported("AMD Ryzen 5 3550H"));

        let uv_amd = resolve_undervolt_limits(
            &caps_amd,
            "AMD Ryzen 7 5800H",
            true,
            105,
            None,
            None,
            None,
            None,
        );
        assert_eq!((uv_amd.core_min, uv_amd.core_max, uv_amd.core_step), (-30, 30, 1));
        assert!(uv_amd.co_supported);
        assert_eq!(uv_amd.tcc_max, 25);
        assert_eq!(uv_amd.tj_max, 105);
    }

    #[test]
    fn sysfs_probes_read_fake_trees_cleanly() {
        let root = std::env::temp_dir().join(format!("omen-limits-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let thermal = root.join("thermal");
        let cooling = thermal.join("cooling_device7");
        std::fs::create_dir_all(&cooling).unwrap();
        std::fs::write(cooling.join("type"), "TCC Offset\n").unwrap();
        std::fs::write(cooling.join("max_state"), "20\n").unwrap();
        assert_eq!(read_intel_tcc_cooling_max_at(&thermal), Some(20));

        let hwmon = root.join("hwmon");
        let k10 = hwmon.join("hwmon4");
        std::fs::create_dir_all(&k10).unwrap();
        std::fs::write(k10.join("name"), "k10temp\n").unwrap();
        std::fs::write(k10.join("temp1_crit"), "95000\n").unwrap();
        assert_eq!(read_amd_tj_max_c_at(&hwmon, "AMD Ryzen 7 6800H"), 95);

        let rapl1 = root.join("c0");
        let rapl2 = root.join("c1");
        std::fs::write(&rapl1, "140000000\n").unwrap();
        std::fs::write(&rapl2, "175000000\n").unwrap();
        assert_eq!(read_rapl_hw_max_w_at(&rapl1, &rapl2), (Some(140), Some(175)));

        let _ = std::fs::remove_dir_all(&root);
    }
}
