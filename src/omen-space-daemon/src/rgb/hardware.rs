use crate::capabilities::ModelCapabilities;
use log::{info, warn};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct RgbHardware {
    pub driver_path: Option<String>,
    pub is_new_driver: bool,
    pub zone_count: u32,
    pub available: bool,
    pub board_id: String,
    /// Keyboard zones exposed through the standard LED class (`/sys/class/leds`,
    /// `led-class-multicolor`) by upstream `hp-wmi` or a future `hp-omen-extra`
    /// (#419). When set, keyboard colour and brightness go here instead of the
    /// platform `zoneN` / `all_zones` attributes; `driver_path` may still point at
    /// the platform device for `win_lock` and the lightbar.
    pub kbd_leds: Option<KbdLeds>,
}

/// Software zone order of the upstream 4-zone LED names: 0 = left, 1 = middle,
/// 2 = right, 3 = WASD (the same order the GUI and effects use).
const FOUR_ZONE_LED_SUFFIXES: [&str; 4] = ["left", "center", "right", "wasd"];

/// Keyboard backlight LEDs under `/sys/class/leds`.
#[derive(Debug, Clone, PartialEq)]
pub struct KbdLeds {
    /// One LED directory per software zone; `None` for a zone the driver did not
    /// register. The LED name identifies the zone, so no per-board index mapping
    /// (`map_four_zone_index`) is applied: the driver owns the WMI zone order.
    pub zones: Vec<Option<PathBuf>>,
    pub max_brightness: u32,
    /// For each `multi_intensity` channel, the index into `(r, g, b)` it takes,
    /// read from `multi_index`.
    channel_order: [usize; 3],
    /// The LEDs belong to `hp-omen-extra`, which coalesces writes to several
    /// zones into one WMI call (12 ms delayed work, #442), so effects can run at
    /// the same 40 ms cadence as the old `all_zones` attribute. Other drivers
    /// (e.g. a future upstream `hp-wmi`) are not assumed to batch.
    pub batched: bool,
}

impl KbdLeds {
    /// Find the keyboard LEDs under `leds_root`, in order of preference:
    /// 1. the upstream 4-zone names `hp::kbd_zoned_backlight-{left,center,right,wasd}`;
    /// 2. numbered zones `hp::kbd_zoned_backlight-N` / `hp::kbd_backlight-N`
    ///    (N = 0..7, software order), padded to 4 or 8 zones;
    /// 3. a single-zone `hp::kbd_backlight`.
    ///
    /// Only multicolour LEDs (with `multi_intensity`) count.
    pub fn discover(leds_root: &Path) -> Option<Self> {
        let led = |name: &str| -> Option<PathBuf> {
            let dir = leds_root.join(name);
            dir.join("multi_intensity").exists().then_some(dir)
        };

        let named: Vec<Option<PathBuf>> = FOUR_ZONE_LED_SUFFIXES
            .iter()
            .map(|z| led(&format!("hp::kbd_zoned_backlight-{}", z)))
            .collect();
        let zones = if named.iter().any(Option::is_some) {
            named
        } else {
            let mut numbered: Vec<Option<PathBuf>> = (0..8)
                .map(|i| {
                    led(&format!("hp::kbd_zoned_backlight-{}", i))
                        .or_else(|| led(&format!("hp::kbd_backlight-{}", i)))
                })
                .collect();
            match numbered.iter().rposition(Option::is_some) {
                Some(last) => {
                    numbered.truncate(if last < 4 { 4 } else { 8 });
                    numbered
                }
                None => vec![Some(led("hp::kbd_backlight")?)],
            }
        };

        let first = zones.iter().flatten().next()?.clone();
        let max_brightness = std::fs::read_to_string(first.join("max_brightness"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|&m| m > 0)
            .unwrap_or(255);
        let channel_order = std::fs::read_to_string(first.join("multi_index"))
            .ok()
            .and_then(|s| parse_multi_index(&s))
            .unwrap_or([0, 1, 2]);
        let batched = led_owned_by_omen_extra(&first);
        Some(Self {
            zones,
            max_brightness,
            channel_order,
            batched,
        })
    }

    pub fn zone_count(&self) -> u32 {
        self.zones.len() as u32
    }

    /// Set one zone's colour. The daemon pre-scales colours by its own brightness,
    /// exactly as for the platform attributes.
    pub fn write_color(&self, zone: usize, rgb: (u8, u8, u8)) {
        let Some(Some(dir)) = self.zones.get(zone) else {
            return;
        };
        let c = [rgb.0, rgb.1, rgb.2];
        let v = self.channel_order.map(|i| c[i]);
        let _ = std::fs::write(
            dir.join("multi_intensity"),
            format!("{} {} {}", v[0], v[1], v[2]),
        );
    }

    /// Switch every zone on (`max_brightness`) or off. Colours are already
    /// pre-scaled by the daemon's 0-100 brightness, so `brightness` is only the
    /// on/off gate and dimming is never applied twice.
    pub fn write_on(&self, on: bool) {
        let level = if on { self.max_brightness } else { 0 };
        for dir in self.zones.iter().flatten() {
            let _ = std::fs::write(dir.join("brightness"), level.to_string());
        }
    }
}

/// `multi_index` lists the channel colours, e.g. `red green blue`.
fn parse_multi_index(s: &str) -> Option<[usize; 3]> {
    let mut order = [0usize; 3];
    let mut seen = [false; 3];
    let mut n = 0;
    for (slot, word) in s.split_whitespace().enumerate() {
        if slot >= 3 {
            return None;
        }
        let idx = match word {
            "red" => 0,
            "green" => 1,
            "blue" => 2,
            _ => return None,
        };
        if seen[idx] {
            return None;
        }
        seen[idx] = true;
        order[slot] = idx;
        n += 1;
    }
    (n == 3).then_some(order)
}

/// The daemon's own `uleds` stand-in (`omen::kbd_backlight`).
pub const ULEDS_LED_NAME: &str = "omen::kbd_backlight";

/// True when a kernel driver has registered a keyboard backlight LED that
/// desktops can already use, so the daemon's `uleds` stand-in is not needed.
///
/// UPower (and through it KDE / GNOME) only picks up LEDs whose name contains
/// `kbd_backlight`, e.g. a single-zone `hp::kbd_backlight`. The zoned names
/// `hp::kbd_zoned_backlight-{left,center,right,wasd}` are not recognised, so on
/// 4-zone boards the stand-in must stay or the desktop loses its keyboard
/// brightness slider.
pub fn desktop_kbd_led_present(leds_root: &Path) -> bool {
    std::fs::read_dir(leds_root)
        .map(|entries| {
            entries.flatten().any(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                name.contains("kbd_backlight") && name != ULEDS_LED_NAME
            })
        })
        .unwrap_or(false)
}

/// The LED's parent device is the `hp-omen-extra` platform device.
fn led_owned_by_omen_extra(led_dir: &Path) -> bool {
    std::fs::canonicalize(led_dir.join("device"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .is_some_and(|n| n == "hp-omen-extra" || n == "hp_omen_extra")
}

/// Front lightbar segments `hp::lightbar-0..3` under `leds_root` (#442).
fn lightbar_leds(leds_root: &Path) -> Vec<PathBuf> {
    (0..4)
        .map(|i| leds_root.join(format!("hp::lightbar-{}", i)))
        .filter(|d| d.join("multi_intensity").exists())
        .collect()
}

/// Write lightbar segment colours to the LED class, in segment order. The
/// driver applies any per-board segment order (e.g. the 8E9A swap) itself.
/// Returns false when there are no lightbar LEDs.
pub fn write_lightbar_leds(leds_root: &Path, colors: &[(u8, u8, u8)]) -> bool {
    let leds = lightbar_leds(leds_root);
    if leds.is_empty() {
        return false;
    }
    for (i, dir) in leds.iter().enumerate() {
        let idx: usize = dir
            .file_name()
            .and_then(|n| n.to_string_lossy().rsplit('-').next().map(str::to_string))
            .and_then(|n| n.parse().ok())
            .unwrap_or(i);
        if let Some(&(r, g, b)) = colors.get(idx) {
            let _ = std::fs::write(dir.join("multi_intensity"), format!("{} {} {}", r, g, b));
        }
    }
    true
}

/// Switch the lightbar LEDs on (`max_brightness`) or off. Colours are already
/// scaled by the daemon. Returns false when there are no lightbar LEDs.
pub fn write_lightbar_leds_on(leds_root: &Path, on: bool) -> bool {
    let leds = lightbar_leds(leds_root);
    for dir in &leds {
        let max = std::fs::read_to_string(dir.join("max_brightness"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(255);
        let _ = std::fs::write(dir.join("brightness"), if on { max } else { 0 }.to_string());
    }
    !leds.is_empty()
}

const LEDS_ROOT: &str = "/sys/class/leds";

/// Platform device exposes keyboard zone attributes (`hp-omen-extra` still owns
/// the keyboard rather than yielding it to LED-class drivers).
fn platform_has_kbd_zones(dir: &Path) -> bool {
    ["all_zones", "zone0", "zone00"]
        .iter()
        .any(|a| dir.join(a).exists())
}

pub fn parse_hex_color(hex: &str) -> (u8, u8, u8) {
    let h = hex.trim_start_matches('#');
    if h.len() < 6 {
        return (255, 0, 0);
    }
    let r = u8::from_str_radix(&h[0..2], 16).unwrap_or(255);
    let g = u8::from_str_radix(&h[2..4], 16).unwrap_or(0);
    let b = u8::from_str_radix(&h[4..6], 16).unwrap_or(0);
    (r, g, b)
}

pub fn scale_hex_color(hex: &str, scaler: f64) -> String {
    let (r, g, b) = parse_hex_color(hex);
    format!(
        "{:02X}{:02X}{:02X}",
        ((r as f64) * scaler) as u8,
        ((g as f64) * scaler) as u8,
        ((b as f64) * scaler) as u8
    )
}

fn cached_product_name() -> &'static str {
    static CACHE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        std::fs::read_to_string("/sys/class/dmi/id/product_name").unwrap_or_default()
    })
}

pub fn lightbar_allowed_for(board_id: &str, caps: &ModelCapabilities, product_name: &str) -> bool {
    if caps.disable_wmi_rgb {
        return false;
    }
    let known_board = caps.product_id.eq_ignore_ascii_case(board_id.trim());
    if !known_board || caps.has_light_bar {
        return true;
    }
    let prod = product_name.to_lowercase();
    prod.contains("desktop") || prod.contains("transcend") || prod.contains("max")
}

pub fn map_four_zone_index(board_id: &str, zone: usize) -> usize {
    if matches!(
        board_id.trim().to_uppercase().as_str(),
        "8EEF" | "8EDD" | "8EEC"
    ) {
        // OMEN HyperX 15/16 (boards 8EEF / 8EDD / 8EEC) wire their 4-zone WMI buffer in the
        // reverse order of classic OMEN boards: hw zone0=WASD, zone1=Left,
        // zone2=Middle, zone3=Right (#309, #335).
        match zone {
            0 => 1,
            1 => 2,
            2 => 3,
            3 => 0,
            z => z,
        }
    } else {
        match zone {
            0 => 2, // Software Left   -> Hardware Left (2)
            1 => 1, // Software Middle -> Hardware Middle (1)
            2 => 0, // Software Right  -> Hardware Right (0)
            3 => 3, // Software WASD   -> Hardware WASD (3)
            z => z,
        }
    }
}

pub fn max_zones_for_caps(caps: &ModelCapabilities) -> u32 {
    if caps.rgb_zone_count == Some(1) {
        1
    } else if caps.has_four_zone_rgb {
        4
    } else {
        8
    }
}

impl RgbHardware {
    pub fn detect_with_override(zone_override: Option<u32>) -> Self {
        let mut hw = Self::detect_raw();
        if !hw.available {
            return hw;
        }
        // LED-class zones are counted from the LEDs themselves.
        if !hw.is_new_driver && hw.kbd_leds.is_none() {
            hw.zone_count = match zone_override {
                Some(n) if n == 1 || n == 4 || n == 8 => n,
                _ if hw.zone_count == 1 => 1,
                _ => 4,
            };
        }
        hw
    }

    pub fn detect_with_caps(board_id: &str, caps: &ModelCapabilities, allow_sysfs: bool) -> Self {
        Self::detect_at(Path::new("/sys"), board_id, caps, allow_sysfs)
    }

    /// Detection against a sysfs tree rooted at `sys` (tests use a temp dir).
    pub fn detect_at(
        sys: &Path,
        board_id: &str,
        caps: &ModelCapabilities,
        allow_sysfs: bool,
    ) -> Self {
        if caps.disable_wmi_rgb || !allow_sysfs {
            return Self {
                driver_path: None,
                is_new_driver: false,
                zone_count: 0,
                available: false,
                board_id: board_id.to_string(),
                kbd_leds: None,
            };
        }

        let path_str = |rel: &str| sys.join(rel).to_string_lossy().to_string();
        let new_path = path_str("devices/platform/omen-rgb-keyboard/rgb_zones");
        let custom_path = path_str("devices/platform/hp-omen-extra");
        let hp_path2 = path_str("devices/platform/hp_omen_extra");
        let leds = KbdLeds::discover(&sys.join("class/leds"));
        let max_zones = max_zones_for_caps(caps);

        if Path::new(&new_path).exists() {
            let mut zone_count = if Path::new(&new_path).join("zone04").exists() {
                8
            } else {
                4
            };
            if zone_count > max_zones {
                zone_count = max_zones;
            }
            return Self {
                driver_path: Some(new_path),
                is_new_driver: true,
                zone_count,
                available: true,
                board_id: board_id.to_string(),
                kbd_leds: None,
            };
        }
        let platform = [custom_path, hp_path2]
            .into_iter()
            .find(|p| Path::new(p).exists());

        // Keyboard LEDs win unless the platform device still exposes its own zone
        // attributes (then it owns the keyboard and keeps its batched `all_zones`).
        if let Some(leds) = leds {
            let platform_owns_kbd = platform
                .as_deref()
                .is_some_and(|p| platform_has_kbd_zones(Path::new(p)));
            if platform_owns_kbd {
                warn!(
                    "RGB: keyboard LEDs exist in /sys/class/leds but the platform device also \
                     exposes keyboard zones; using the platform zones. Two drivers may be \
                     driving the keyboard (#419)."
                );
            } else {
                let zone_count = leds.zone_count().min(max_zones).max(1);
                info!(
                    "RGB: keyboard via LED class ({} zone(s), max_brightness {})",
                    leds.zone_count(),
                    leds.max_brightness
                );
                return Self {
                    driver_path: platform,
                    is_new_driver: false,
                    zone_count,
                    available: true,
                    board_id: board_id.to_string(),
                    kbd_leds: Some(leds),
                };
            }
        }

        if let Some(p) = platform {
            let p = p.as_str();
            {
                let mut zone_count = if caps.rgb_zone_count == Some(1) {
                    1
                } else if caps.has_four_zone_rgb {
                    4
                } else if Path::new(&format!("{}/zone4", p)).exists()
                    || Path::new(&format!("{}/zone04", p)).exists()
                {
                    8
                } else {
                    4
                };
                if zone_count > max_zones {
                    zone_count = max_zones;
                }
                return Self {
                    driver_path: Some(p.to_string()),
                    is_new_driver: false,
                    zone_count,
                    available: true,
                    board_id: board_id.to_string(),
                    kbd_leds: None,
                };
            }
        }
        Self {
            driver_path: None,
            is_new_driver: false,
            zone_count: 4,
            available: false,
            board_id: board_id.to_string(),
            kbd_leds: None,
        }
    }

    fn detect_raw() -> Self {
        let board_id = std::fs::read_to_string("/sys/class/dmi/id/board_name")
            .unwrap_or_default()
            .trim()
            .to_uppercase();
        let prod_name = cached_product_name();
        let specs = crate::sysmon::get_hardware_specs();
        let caps = crate::capabilities::detect(&board_id, prod_name.trim(), &specs.cpu_spec);
        if caps.disable_wmi_rgb {
            info!(
                "RGB: WMI RGB sysfs disabled for board {} (caps.disable_wmi_rgb=true, #394)",
                board_id
            );
        }
        Self::detect_with_caps(&board_id, &caps, true)
    }

    pub fn write_zone(&self, zone: usize, hex_color: &str) {
        if let Some(ref leds) = self.kbd_leds {
            leds.write_color(zone, parse_hex_color(hex_color));
            return;
        }
        let Some(ref base) = self.driver_path else {
            return;
        };
        if zone > 7 {
            return;
        }

        let actual_zone = if self.zone_count == 4 {
            map_four_zone_index(&self.board_id, zone)
        } else {
            zone
        };
        let filename = if self.is_new_driver {
            format!("zone{:02}", actual_zone)
        } else {
            format!("zone{}", actual_zone)
        };
        let path = format!("{}/{}", base, filename);
        let _ = std::fs::write(&path, hex_color);
    }

    pub fn write_all(&self, hex_color: &str) {
        if self.kbd_leds.is_some() {
            for i in 0..self.zone_count as usize {
                self.write_zone(i, hex_color);
            }
            return;
        }
        let Some(ref base) = self.driver_path else {
            return;
        };
        if self.is_new_driver {
            let all_path = format!("{}/all", base);
            if Path::new(&all_path).exists() {
                let _ = std::fs::write(&all_path, hex_color);
                return;
            }
        }
        for i in 0..self.zone_count as usize {
            self.write_zone(i, hex_color);
        }
    }

    pub fn write_brightness(&self, value: u32) {
        let Some(ref base) = self.driver_path else {
            return;
        };
        let path = format!("{}/brightness", base);
        if !Path::new(&path).exists() {
            return;
        }
        let val_str = if self.is_new_driver {
            value.to_string()
        } else if value > 0 {
            "1".to_string()
        } else {
            "0".to_string()
        };
        let _ = std::fs::write(&path, val_str);
    }

    /// Keyboard on/off/brightness. With LED-class zones this is an on/off gate on
    /// every zone (colours are pre-scaled); otherwise it is the platform
    /// `brightness` attribute, as before.
    pub fn write_kbd_brightness(&self, value: u32) {
        match self.kbd_leds {
            Some(ref leds) => leds.write_on(value > 0),
            None => self.write_brightness(value),
        }
    }

    /// Lightbar on/off on boards where the WMI zones drive the lightbar
    /// (LampArray keyboards): the platform `brightness` attribute on older
    /// drivers, the `hp::lightbar-N` LEDs on LED-class drivers.
    pub fn write_lightbar_level(&self, value: u32) {
        let platform_brightness = self
            .driver_path
            .as_deref()
            .is_some_and(|b| Path::new(b).join("brightness").exists());
        if platform_brightness {
            self.write_brightness(value);
        } else {
            write_lightbar_leds_on(Path::new(LEDS_ROOT), value > 0);
        }
    }

    pub fn write_win_lock(&self, locked: bool) {
        let Some(ref base) = self.driver_path else {
            return;
        };
        let path = format!("{}/win_lock", base);
        if Path::new(&path).exists() {
            let _ = std::fs::write(&path, if locked { "1" } else { "0" });
        }
    }

    /// Keyboard zone writes reach the firmware as one WMI call per frame: the
    /// platform `all_zones` attribute, or LED-class zones on a batching driver.
    pub fn has_batched_kbd_writes(&self) -> bool {
        self.has_all_zones_node() || self.kbd_leds.as_ref().is_some_and(|l| l.batched)
    }

    pub fn has_all_zones_node(&self) -> bool {
        self.driver_path
            .as_deref()
            .is_some_and(|base| Path::new(base).join("all_zones").exists())
    }

    pub fn write_zones_rgb(&self, colors: &[(u8, u8, u8)]) {
        use std::fmt::Write;
        if let Some(ref leds) = self.kbd_leds {
            for (i, &rgb) in colors.iter().enumerate().take(self.zone_count as usize) {
                leds.write_color(i, rgb);
            }
            return;
        }
        let Some(ref base) = self.driver_path else {
            return;
        };
        let count = self.zone_count.clamp(1, 8) as usize;
        let all_zones_path = format!("{}/all_zones", base);
        if Path::new(&all_zones_path).exists() {
            let mut mapped = [(0u8, 0u8, 0u8); 8];
            for i in 0..count {
                let actual = if self.zone_count == 4 {
                    map_four_zone_index(&self.board_id, i)
                } else {
                    i
                };
                if actual < count {
                    mapped[actual] = colors.get(i).copied().unwrap_or((0, 0, 0));
                }
            }
            let mut payload = String::with_capacity(count * 7);
            for (i, &(r, g, b)) in mapped.iter().take(count).enumerate() {
                if i > 0 {
                    payload.push(' ');
                }
                let _ = write!(payload, "{:02X}{:02X}{:02X}", r, g, b);
            }
            if std::fs::write(&all_zones_path, &payload).is_ok() {
                return;
            }
            warn!("RGB batch write failed; falling back to individual zones");
        }
        let mut hex = String::with_capacity(6);
        for (i, &(r, g, b)) in colors.iter().enumerate().take(count) {
            hex.clear();
            let _ = write!(hex, "{:02X}{:02X}{:02X}", r, g, b);
            self.write_zone(i, &hex);
        }
    }

    pub fn write_zones_batch(&self, colors: &[String]) {
        if self.kbd_leds.is_some() {
            for (i, c) in colors.iter().enumerate().take(self.zone_count as usize) {
                self.write_zone(i, c);
            }
            return;
        }
        let Some(ref base) = self.driver_path else {
            return;
        };
        let all_zones_path = format!("{}/all_zones", base);
        if Path::new(&all_zones_path).exists() {
            let count = self.zone_count.clamp(1, 8) as usize;
            let mut mapped_colors = vec!["000000".to_string(); count];
            for i in 0..count {
                let actual = if self.zone_count == 4 {
                    map_four_zone_index(&self.board_id, i)
                } else {
                    i
                };
                if actual < count {
                    mapped_colors[actual] = colors
                        .get(i)
                        .cloned()
                        .unwrap_or_else(|| "000000".to_string());
                }
            }
            let payload = mapped_colors.join(" ");
            if std::fs::write(&all_zones_path, payload).is_ok() {
                return;
            }
            warn!("RGB batch write failed; falling back to individual zones");
        }
        for (i, c) in colors.iter().enumerate().take(self.zone_count as usize) {
            self.write_zone(i, c);
        }
    }

    pub fn write_lightbar(&self, colors: &[String]) {
        let Some(ref base) = self.driver_path else {
            return;
        };
        let lightbar_path = format!("{}/lightbar", base);
        if Path::new(&lightbar_path).exists() {
            let payload = colors
                .iter()
                .take(4)
                .map(|c| {
                    if c.eq_ignore_ascii_case("FFFFFF") {
                        "FFFFFE".to_string()
                    } else {
                        c.clone()
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            let _ = std::fs::write(&lightbar_path, payload);
            return;
        }
        for (i, c) in colors.iter().take(4).enumerate() {
            let led_path = format!("/sys/class/leds/hp::lightbar-{}/multi_intensity", i);
            if Path::new(&led_path).exists() {
                let (r, g, b) = parse_hex_color(c);
                let _ = std::fs::write(&led_path, format!("{} {} {}", r, g, b));
            }
        }
    }

    /// On per-key OMEN MAX boards (8D88 / 8D42 / 8E9A) the WMI "zones" belong to the
    /// 4-segment front lightbar while the keyboard is driven over USB HID LampArray (#355).
    pub fn write_lightbar_zones(&self, colors: &[String]) {
        let Some(ref base) = self.driver_path else {
            return;
        };
        let format_color = |c: &String| {
            if c.eq_ignore_ascii_case("FFFFFF") {
                "FFFFFE".to_string()
            } else {
                c.clone()
            }
        };
        let mut ordered: Vec<String> = colors.iter().take(4).map(format_color).collect();
        if self.board_id.eq_ignore_ascii_case("8E9A") && ordered.len() >= 3 {
            ordered.swap(0, 2);
        }
        let payload = ordered.join(" ");
        if self.write_all_zones_payload(base, &payload) {
            return;
        }
        let rgb: Vec<(u8, u8, u8)> = colors.iter().take(4).map(|c| parse_hex_color(c)).collect();
        if write_lightbar_leds(Path::new(LEDS_ROOT), &rgb) {
            return;
        }
        for (i, c) in colors.iter().take(4).enumerate() {
            for name in [format!("zone{:02}", i), format!("zone{}", i)] {
                let p = format!("{}/{}", base, name);
                if Path::new(&p).exists() {
                    let _ = std::fs::write(&p, c);
                    break;
                }
            }
        }
    }

    pub fn write_lightbar_zones_rgb(&self, colors: &[(u8, u8, u8); 4]) {
        use std::fmt::Write;
        let Some(ref base) = self.driver_path else {
            return;
        };
        let order: [usize; 4] = if self.board_id.eq_ignore_ascii_case("8E9A") {
            [2, 1, 0, 3]
        } else {
            [0, 1, 2, 3]
        };
        let mut payload = String::with_capacity(28);
        for (pos, &idx) in order.iter().enumerate() {
            if pos > 0 {
                payload.push(' ');
            }
            let (r, g, b) = colors[idx];
            if (r, g, b) == (255, 255, 255) {
                payload.push_str("FFFFFE");
            } else {
                let _ = write!(payload, "{:02X}{:02X}{:02X}", r, g, b);
            }
        }
        if self.write_all_zones_payload(base, &payload) {
            return;
        }
        if write_lightbar_leds(Path::new(LEDS_ROOT), colors) {
            return;
        }
        for (i, &(r, g, b)) in colors.iter().enumerate() {
            let mut hex = String::with_capacity(6);
            if (r, g, b) == (255, 255, 255) {
                hex.push_str("FFFFFE");
            } else {
                let _ = write!(hex, "{:02X}{:02X}{:02X}", r, g, b);
            }
            for name in [format!("zone{:02}", i), format!("zone{}", i)] {
                let p = format!("{}/{}", base, name);
                if Path::new(&p).exists() {
                    let _ = std::fs::write(&p, &hex);
                    break;
                }
            }
        }
    }

    fn write_all_zones_payload(&self, base: &str, payload: &str) -> bool {
        for name in ["all_zones", "zones"] {
            let p = format!("{}/{}", base, name);
            if Path::new(&p).exists() {
                let _ = std::fs::write(&p, payload);
                return true;
            }
        }
        false
    }

    pub fn lightbar_write_allowed(&self) -> bool {
        let prod_name = cached_product_name();
        let caps = crate::capabilities::detect(&self.board_id, "", "");
        lightbar_allowed_for(&self.board_id, &caps, prod_name)
    }

    pub fn has_lightbar(&self) -> bool {
        if !self.available {
            return false;
        }
        if let Some(ref base) = self.driver_path {
            if Path::new(&format!("{}/lightbar", base)).exists() {
                return true;
            }
        }
        Path::new("/sys/class/leds/hp::lightbar-0/multi_intensity").exists()
    }

    pub fn write_mode(&self, mode: &str, speed: u32) {
        if !self.is_new_driver {
            return;
        }
        let Some(ref base) = self.driver_path else {
            return;
        };
        let hw_mode = if mode == "cycle" { "rainbow" } else { mode };
        let _ = std::fs::write(format!("{}/animation_mode", base), hw_mode);
        let mapped_speed = (speed / 10).clamp(1, 10);
        let _ = std::fs::write(
            format!("{}/animation_speed", base),
            mapped_speed.to_string(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_zone_rgb_caps_clamp_max_zones_to_one() {
        let mut single_zone = ModelCapabilities {
            rgb_zone_count: Some(1),
            has_four_zone_rgb: false,
            ..Default::default()
        };
        assert_eq!(max_zones_for_caps(&single_zone), 1);

        single_zone.has_four_zone_rgb = true;
        assert_eq!(max_zones_for_caps(&single_zone), 1);

        let four_zone = ModelCapabilities {
            rgb_zone_count: None,
            has_four_zone_rgb: true,
            ..Default::default()
        };
        assert_eq!(max_zones_for_caps(&four_zone), 4);

        let eight_zone = ModelCapabilities {
            rgb_zone_count: None,
            has_four_zone_rgb: false,
            ..Default::default()
        };
        assert_eq!(max_zones_for_caps(&eight_zone), 8);
    }

    #[test]
    fn write_zones_rgb_formats_mapped_payload_without_dropping_zones() {
        let dir = std::env::temp_dir().join(format!(
            "omen-zones-rgb-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("all_zones"), "").unwrap();

        // 8-zone formatting preserves all 8 zones
        let hw8 = RgbHardware {
            driver_path: Some(dir.to_string_lossy().to_string()),
            is_new_driver: false,
            zone_count: 8,
            available: true,
            board_id: "TEST".into(),
            kbd_leds: None,
        };
        assert!(hw8.has_all_zones_node());
        let cols8: Vec<(u8, u8, u8)> = (0..8).map(|i| (i as u8 + 1, 0x10, 0x20)).collect();
        hw8.write_zones_rgb(&cols8);
        let p8 = std::fs::read_to_string(dir.join("all_zones")).unwrap();
        assert_eq!(
            p8,
            "011020 021020 031020 041020 051020 061020 071020 081020"
        );

        // 4-zone classic board swaps Left (0) -> 2 and Right (2) -> 0
        let hw4 = RgbHardware {
            driver_path: Some(dir.to_string_lossy().to_string()),
            is_new_driver: false,
            zone_count: 4,
            available: true,
            board_id: "TEST".into(),
            kbd_leds: None,
        };
        let cols4 = [
            (0x11, 0x00, 0x00),
            (0x22, 0x00, 0x00),
            (0x33, 0x00, 0x00),
            (0x44, 0x00, 0x00),
        ];
        hw4.write_zones_rgb(&cols4);
        let p4 = std::fs::read_to_string(dir.join("all_zones")).unwrap();
        assert_eq!(p4, "330000 220000 110000 440000");

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── LED-class keyboard backend (#419) ──────────────────────────────────

    struct FakeSys(std::path::PathBuf);

    impl FakeSys {
        fn new(tag: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("omen-leds-{}-{}", tag, std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("class/leds")).unwrap();
            Self(root)
        }
        fn led(&self, name: &str, index: &str) -> std::path::PathBuf {
            let dir = self.0.join("class/leds").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            for (f, v) in [
                ("multi_intensity", "0 0 0"),
                ("multi_index", index),
                ("brightness", "0"),
                ("max_brightness", "255"),
            ] {
                std::fs::write(dir.join(f), v).unwrap();
            }
            dir
        }
        fn platform(&self, attrs: &[&str]) -> std::path::PathBuf {
            let dir = self.0.join("devices/platform/hp-omen-extra");
            std::fs::create_dir_all(&dir).unwrap();
            for a in attrs {
                std::fs::write(dir.join(a), "").unwrap();
            }
            dir
        }
        fn read(dir: &std::path::Path, f: &str) -> String {
            std::fs::read_to_string(dir.join(f)).unwrap()
        }
    }

    impl Drop for FakeSys {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn four_zone_leds_are_written_by_name_without_board_index_mapping() {
        let sys = FakeSys::new("four");
        let dirs: Vec<_> = FOUR_ZONE_LED_SUFFIXES
            .iter()
            .map(|z| sys.led(&format!("hp::kbd_zoned_backlight-{}", z), "red green blue"))
            .collect();
        // 8EDD reverses the WMI zone order on the platform path; the LED names
        // already identify the zones, so that mapping must not be applied here.
        let caps = crate::capabilities::detect("8EDD", "", "");
        let hw = RgbHardware::detect_at(&sys.0, "8EDD", &caps, true);
        assert!(hw.available);
        assert!(hw.kbd_leds.is_some());
        assert_eq!(hw.zone_count, 4);
        assert!(!hw.has_all_zones_node());

        hw.write_zones_rgb(&[(1, 2, 3), (4, 5, 6), (7, 8, 9), (10, 11, 12)]);
        assert_eq!(FakeSys::read(&dirs[0], "multi_intensity"), "1 2 3"); // left
        assert_eq!(FakeSys::read(&dirs[1], "multi_intensity"), "4 5 6"); // center
        assert_eq!(FakeSys::read(&dirs[2], "multi_intensity"), "7 8 9"); // right
        assert_eq!(FakeSys::read(&dirs[3], "multi_intensity"), "10 11 12"); // wasd

        hw.write_zone(3, "FF8000");
        assert_eq!(FakeSys::read(&dirs[3], "multi_intensity"), "255 128 0");
        hw.write_zones_batch(&vec!["00FF00".to_string(); 4]);
        assert_eq!(FakeSys::read(&dirs[0], "multi_intensity"), "0 255 0");

        hw.write_kbd_brightness(1);
        assert!(dirs.iter().all(|d| FakeSys::read(d, "brightness") == "255"));
        hw.write_kbd_brightness(0);
        hw.write_all("000000");
        assert!(dirs.iter().all(|d| FakeSys::read(d, "brightness") == "0"));
        assert!(dirs
            .iter()
            .all(|d| FakeSys::read(d, "multi_intensity") == "0 0 0"));
    }

    #[test]
    fn platform_zone_attributes_keep_priority_over_leds() {
        let sys = FakeSys::new("both");
        sys.led("hp::kbd_zoned_backlight-left", "red green blue");
        let plat = sys.platform(&["all_zones", "zone0"]);
        let caps = crate::capabilities::detect("878A", "", "");
        let hw = RgbHardware::detect_at(&sys.0, "878A", &caps, true);
        assert!(
            hw.kbd_leds.is_none(),
            "hp-omen-extra still owns the keyboard"
        );
        assert_eq!(hw.driver_path.as_deref(), Some(plat.to_str().unwrap()));
        assert!(hw.has_all_zones_node());
    }

    #[test]
    fn yielded_platform_device_keeps_win_lock_while_leds_drive_the_keyboard() {
        let sys = FakeSys::new("yield");
        let left = sys.led("hp::kbd_zoned_backlight-left", "red green blue");
        let plat = sys.platform(&["win_lock", "brightness"]);
        let caps = crate::capabilities::detect("878A", "", "");
        let hw = RgbHardware::detect_at(&sys.0, "878A", &caps, true);
        assert!(hw.kbd_leds.is_some());
        assert_eq!(hw.driver_path.as_deref(), Some(plat.to_str().unwrap()));

        hw.write_win_lock(true);
        assert_eq!(FakeSys::read(&plat, "win_lock"), "1");
        hw.write_kbd_brightness(1);
        assert_eq!(FakeSys::read(&left, "brightness"), "255");
        assert_eq!(
            FakeSys::read(&plat, "brightness"),
            "",
            "keyboard brightness must not go to the platform attribute"
        );
        // Zones the driver did not register are skipped silently.
        hw.write_zone(2, "FFFFFF");
    }

    #[test]
    fn single_zone_led_honours_multi_index_order_and_max_brightness() {
        let sys = FakeSys::new("single");
        let kbd = sys.led("hp::kbd_backlight", "blue green red");
        std::fs::write(kbd.join("max_brightness"), "3").unwrap();
        let caps = crate::capabilities::detect("TEST", "", "");
        let hw = RgbHardware::detect_at(&sys.0, "TEST", &caps, true);
        assert_eq!(hw.zone_count, 1);
        hw.write_zone(0, "102030");
        assert_eq!(FakeSys::read(&kbd, "multi_intensity"), "48 32 16");
        hw.write_kbd_brightness(70);
        assert_eq!(FakeSys::read(&kbd, "brightness"), "3");
    }

    #[test]
    fn numbered_leds_pad_to_a_supported_zone_count() {
        let sys = FakeSys::new("numbered");
        for i in 0..6 {
            sys.led(&format!("hp::kbd_zoned_backlight-{}", i), "red green blue");
        }
        let leds = KbdLeds::discover(&sys.0.join("class/leds")).unwrap();
        assert_eq!(leds.zone_count(), 8);
        assert!(leds.zones[5].is_some() && leds.zones[6].is_none());

        let sys2 = FakeSys::new("numbered2");
        sys2.led("hp::kbd_backlight-0", "red green blue");
        sys2.led("hp::kbd_backlight-1", "red green blue");
        assert_eq!(
            KbdLeds::discover(&sys2.0.join("class/leds"))
                .unwrap()
                .zone_count(),
            4
        );
    }

    #[test]
    fn monochrome_or_missing_leds_are_not_a_keyboard_backend() {
        let sys = FakeSys::new("mono");
        // The daemon's own uleds stand-in and a single-colour LED.
        std::fs::create_dir_all(sys.0.join("class/leds/omen::kbd_backlight")).unwrap();
        let mono = sys.0.join("class/leds/hp::kbd_backlight");
        std::fs::create_dir_all(&mono).unwrap();
        std::fs::write(mono.join("brightness"), "0").unwrap();
        assert!(KbdLeds::discover(&sys.0.join("class/leds")).is_none());
        let caps = crate::capabilities::detect("878A", "", "");
        assert!(!RgbHardware::detect_at(&sys.0, "878A", &caps, true).available);
    }

    #[test]
    fn uleds_stays_unless_upower_can_see_a_native_keyboard_led() {
        let sys = FakeSys::new("native");
        let leds = sys.0.join("class/leds");
        std::fs::create_dir_all(leds.join(ULEDS_LED_NAME)).unwrap();
        std::fs::create_dir_all(leds.join("input3::capslock")).unwrap();
        assert!(!desktop_kbd_led_present(&leds));
        // 4-zone LEDs (#442) are not recognised by UPower: keep the stand-in.
        for z in FOUR_ZONE_LED_SUFFIXES {
            std::fs::create_dir_all(leds.join(format!("hp::kbd_zoned_backlight-{}", z))).unwrap();
        }
        assert!(!desktop_kbd_led_present(&leds));
        // A single-zone keyboard LED is: step aside.
        std::fs::create_dir_all(leds.join("hp::kbd_backlight")).unwrap();
        assert!(desktop_kbd_led_present(&leds));
        assert!(!desktop_kbd_led_present(&sys.0.join("missing")));
    }

    #[test]
    fn only_omen_extra_leds_count_as_batched() {
        let sys = FakeSys::new("batched");
        let left = sys.led("hp::kbd_zoned_backlight-left", "red green blue");
        let leds_root = sys.0.join("class/leds");
        assert!(
            !KbdLeds::discover(&leds_root).unwrap().batched,
            "no parent device"
        );

        let other = sys.0.join("devices/platform/hp-wmi");
        std::fs::create_dir_all(&other).unwrap();
        std::os::unix::fs::symlink(&other, left.join("device")).unwrap();
        assert!(
            !KbdLeds::discover(&leds_root).unwrap().batched,
            "hp-wmi LEDs"
        );

        let plat = sys.platform(&["win_lock"]);
        std::fs::remove_file(left.join("device")).unwrap();
        std::os::unix::fs::symlink(&plat, left.join("device")).unwrap();
        assert!(KbdLeds::discover(&leds_root).unwrap().batched);

        let caps = crate::capabilities::detect("878A", "", "");
        let hw = RgbHardware::detect_at(&sys.0, "878A", &caps, true);
        assert!(!hw.has_all_zones_node());
        assert!(
            hw.has_batched_kbd_writes(),
            "40 ms effects on hp-omen-extra LEDs"
        );
    }

    #[test]
    fn lightbar_leds_get_colours_in_segment_order_and_on_off() {
        let sys = FakeSys::new("lightbar");
        let leds_root = sys.0.join("class/leds");
        assert!(!write_lightbar_leds(&leds_root, &[(1, 1, 1); 4]));
        assert!(!write_lightbar_leds_on(&leds_root, true));

        let segs: Vec<_> = (0..4)
            .map(|i| sys.led(&format!("hp::lightbar-{}", i), "red green blue"))
            .collect();
        let colors = [(10, 0, 0), (0, 20, 0), (0, 0, 30), (40, 40, 40)];
        assert!(write_lightbar_leds(&leds_root, &colors));
        // No 8E9A-style reordering here: the driver owns the segment order.
        assert_eq!(FakeSys::read(&segs[0], "multi_intensity"), "10 0 0");
        assert_eq!(FakeSys::read(&segs[2], "multi_intensity"), "0 0 30");
        assert_eq!(FakeSys::read(&segs[3], "multi_intensity"), "40 40 40");

        assert!(write_lightbar_leds_on(&leds_root, true));
        assert!(segs.iter().all(|d| FakeSys::read(d, "brightness") == "255"));
        assert!(write_lightbar_leds_on(&leds_root, false));
        assert!(segs.iter().all(|d| FakeSys::read(d, "brightness") == "0"));
    }

    #[test]
    fn multi_index_parsing() {
        assert_eq!(parse_multi_index("red green blue\n"), Some([0, 1, 2]));
        assert_eq!(parse_multi_index("blue red green"), Some([2, 0, 1]));
        assert_eq!(parse_multi_index("red green"), None);
        assert_eq!(parse_multi_index("red red blue"), None);
        assert_eq!(parse_multi_index("red green blue white"), None);
    }
}
