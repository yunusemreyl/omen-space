use super::key_layout::slot_coords;

/// Returns true when the animation loop should render & stream software frames
/// rather than letting `hw_effects` autonomous MCU animations hold the device.
pub fn should_stream_software_frame(hw_effects: bool, has_mcu_effect: bool) -> bool {
    !hw_effects || !has_mcu_effect
}

#[inline]
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn sparkle_hash(eff_idx: usize, tick: u64) -> f64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    (eff_idx as u64, tick).hash(&mut h);
    let val = h.finish();
    if val.is_multiple_of(4) {
        0.1 + (val % 90) as f64 / 100.0
    } else {
        0.2
    }
}

/// Compute animation color per zone or column.
#[allow(clippy::too_many_arguments)]
pub fn compute_anim_color(
    mode: &str,
    step: f64,
    eff_idx: usize,
    zone_count: usize,
    r1: u8,
    g1: u8,
    b1: u8,
    r2: u8,
    g2: u8,
    b2: u8,
) -> (u8, u8, u8) {
    use std::f64::consts::PI;
    let count = zone_count.max(1) as f64;
    match mode {
        "wave" => {
            let phase = step + (eff_idx as f64 * (2.0 * PI / count));
            let factor = (phase.sin() * 0.5) + 0.5;
            let (tr, tg, tb) = if (r1, g1, b1) == (r2, g2, b2) {
                (
                    (r1 as f64 * 0.08) as u8,
                    (g1 as f64 * 0.08) as u8,
                    (b1 as f64 * 0.08) as u8,
                )
            } else {
                (r2, g2, b2)
            };
            let r = (r1 as f64 * factor + tr as f64 * (1.0 - factor)) as u8;
            let g = (g1 as f64 * factor + tg as f64 * (1.0 - factor)) as u8;
            let b = (b1 as f64 * factor + tb as f64 * (1.0 - factor)) as u8;
            (r, g, b)
        }
        "cycle" => {
            let hue = step;
            let r = ((hue.sin() * 127.0) + 128.0) as u8;
            let g = (((hue + 2.0 * PI / 3.0).sin() * 127.0) + 128.0) as u8;
            let b = (((hue + 4.0 * PI / 3.0).sin() * 127.0) + 128.0) as u8;
            (r, g, b)
        }
        "rainbow" | "wave_rainbow" => {
            let hue = step + (eff_idx as f64 * (2.0 * PI / count));
            let r = ((hue.sin() * 127.0) + 128.0) as u8;
            let g = (((hue + 2.0 * PI / 3.0).sin() * 127.0) + 128.0) as u8;
            let b = (((hue + 4.0 * PI / 3.0).sin() * 127.0) + 128.0) as u8;
            (r, g, b)
        }
        "breathing" | "pulse" => {
            let factor = ((step * 1.8).sin() * 0.5) + 0.5;
            (
                (r1 as f64 * factor) as u8,
                (g1 as f64 * factor) as u8,
                (b1 as f64 * factor) as u8,
            )
        }
        "blinking" => {
            let on = (step * 2.5).sin() >= 0.0;
            if on {
                (r1, g1, b1)
            } else {
                (0, 0, 0)
            }
        }
        "marquee" => {
            let head = (step * 4.0) % count;
            let direct = (eff_idx as f64 - head).abs();
            let dist = direct.min(count - direct);
            let width = (count * 0.16).max(1.5);
            let factor = (1.0 - (dist / width)).clamp(0.0, 1.0);
            let bg = 0.02;
            let blend = bg + (1.0 - bg) * factor;
            (
                (r1 as f64 * blend) as u8,
                (g1 as f64 * blend) as u8,
                (b1 as f64 * blend) as u8,
            )
        }
        "chase" => {
            let head = (step * 2.5).rem_euclid(count);
            let direct = (eff_idx as f64 - head).abs();
            let dist = direct.min(count - direct);
            let factor = 0.12 + 0.88 * (1.0 - dist / 1.35).clamp(0.0, 1.0);
            (
                (r1 as f64 * factor) as u8,
                (g1 as f64 * factor) as u8,
                (b1 as f64 * factor) as u8,
            )
        }
        "sparkle" => {
            let base_f = step.floor();
            let base = base_f as i64 as u64;
            let frac = step - base_f;
            let smooth = frac * frac * (3.0 - 2.0 * frac);
            let f0 = sparkle_hash(eff_idx, base);
            let f1 = sparkle_hash(eff_idx, base.wrapping_add(1));
            let factor = f0 + (f1 - f0) * smooth;
            (
                (r1 as f64 * factor) as u8,
                (g1 as f64 * factor) as u8,
                (b1 as f64 * factor) as u8,
            )
        }
        "candle" => {
            let noise = (step.sin() * 0.3) + ((step * 2.3).sin() * 0.15);
            let factor = (0.6 + noise).clamp(0.3, 1.0);
            (
                (r1 as f64 * factor) as u8,
                (g1 as f64 * 0.6 * factor) as u8,
                (b1 as f64 * 0.2 * factor) as u8,
            )
        }
        "aurora" => {
            let hs = (step * 0.3) + (eff_idx as f64 * 0.5);
            let r = ((hs.sin() * 40.0) + 40.0) as u8;
            let g = (((hs + 1.0).cos() * 100.0) + 120.0) as u8;
            let b = (((hs + 2.0).sin() * 90.0) + 140.0) as u8;
            (r, g, b)
        }
        "disco" => {
            let beat = (step * 1.5) as u64;
            let seed = beat.wrapping_add(eff_idx as u64);
            let lcg = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let r = (lcg >> 56) as u8;
            let g = (lcg >> 48) as u8;
            let b = (lcg >> 40) as u8;
            (r, g, b)
        }
        "gradient" => {
            let blend = ((step + eff_idx as f64 * 0.7).sin() * 0.5) + 0.5;
            let r = (r1 as f64 * (1.0 - blend) + r2 as f64 * blend) as u8;
            let g = (g1 as f64 * (1.0 - blend) + g2 as f64 * blend) as u8;
            let b = (b1 as f64 * (1.0 - blend) + b2 as f64 * blend) as u8;
            (r, g, b)
        }
        _ => (r1, g1, b1),
    }
}

/// Compute a single key or physical lamp RGB color from normalized coordinates and grid column,
/// performing zero heap allocations. `recent_keys` supplies `(x, y, age_secs)` for `reactive`/`ripple`.
#[allow(clippy::too_many_arguments)]
pub fn compute_point_effect_rgb(
    mode: &str,
    step: f64,
    speed: u32,
    direction: &str,
    point_idx: usize,
    col: usize,
    col_count: usize,
    key_x: f64,
    key_y: f64,
    primary: (u8, u8, u8),
    secondary: (u8, u8, u8),
    scaler: f64,
    recent_keys: &[(f64, f64, f64)],
) -> (u8, u8, u8) {
    let (r1, g1, b1) = primary;
    let (r2, g2, b2) = secondary;
    let clamped_speed = speed.clamp(1, 100) as f64 / 100.0;
    let (mut rf, mut gf, mut bf) = (0.0f64, 0.0f64, 0.0f64);

    match mode {
        "reactive" => {
            let decay_rate = 1.2 + clamped_speed * 4.8;
            let mut max_intensity = 0.0f64;
            for &(kx, ky, age) in recent_keys {
                let dist = ((kx - key_x).powi(2) + (ky - key_y).powi(2)).sqrt();
                if dist < 0.85 {
                    let intensity = (1.0 - age * decay_rate).clamp(0.0, 1.0);
                    max_intensity = max_intensity.max(intensity);
                }
            }
            rf = r1 as f64 * max_intensity;
            gf = g1 as f64 * max_intensity;
            bf = b1 as f64 * max_intensity;
        }
        "ripple" => {
            let wave_speed = 6.0 + clamped_speed * 10.0;
            let fade_rate = 0.55 + clamped_speed * 1.1;
            let thickness = 1.85;
            for &(kx, ky, age) in recent_keys {
                let dist = ((kx - key_x).powi(2) + (ky - key_y).powi(2)).sqrt();
                let radius = age * wave_speed;
                let delta = (dist - radius).abs();
                if delta < thickness {
                    let ring = 1.0 - delta / thickness;
                    let fade = (1.0 - age * fade_rate).clamp(0.0, 1.0);
                    let intensity = ring * fade;
                    rf += r1 as f64 * intensity;
                    gf += g1 as f64 * intensity;
                    bf += b1 as f64 * intensity;
                }
            }
            rf = rf.clamp(0.0, 255.0);
            gf = gf.clamp(0.0, 255.0);
            bf = bf.clamp(0.0, 255.0);
        }
        "starlight" => {
            let h1 = splitmix64(point_idx as u64);
            let h2 = splitmix64(h1);
            let u_phase = (h1 & 0xFFFF_FFFF) as f64 / (u32::MAX as f64);
            let u_freq = ((h1 >> 32) & 0xFFFF_FFFF) as f64 / (u32::MAX as f64);
            let phase = u_phase * std::f64::consts::TAU;
            let freq = 0.85 + u_freq * 1.35;
            let s = (((step * freq + phase).sin() - 0.62) / 0.38).clamp(0.0, 1.0);
            let intensity = s * s;

            let hue_w = (((h2 & 0xFF) as f64 / 255.0) - 0.5) * 0.28;
            let (cr, cg, cb) = (r1 as f64, g1 as f64, b1 as f64);
            let tr = (cr + (cg - cb) * hue_w).clamp(0.0, 255.0)
                * (0.88 + (((h2 >> 8) & 0xFF) as f64 / 255.0) * 0.12);
            let tg = (cg + (cb - cr) * hue_w).clamp(0.0, 255.0)
                * (0.88 + (((h2 >> 16) & 0xFF) as f64 / 255.0) * 0.12);
            let tb = (cb + (cr - cg) * hue_w).clamp(0.0, 255.0)
                * (0.88 + (((h2 >> 24) & 0xFF) as f64 / 255.0) * 0.12);

            rf = tr * intensity;
            gf = tg * intensity;
            bf = tb * intensity;
        }
        "raindrop" => {
            let h = splitmix64((col as u64) ^ 0x5241_494E);
            let phase_offset = ((h & 0xFFFF_FFFF) as f64 / (u32::MAX as f64)) * 8.0;
            let speed_mult = 0.70 + (((h >> 32) & 0xFFFF_FFFF) as f64 / (u32::MAX as f64)) * 0.75;
            let drop_pos = (step * 4.0 * speed_mult + phase_offset).rem_euclid(8.0);
            let dy = (key_y - drop_pos).abs();
            if dy < 1.25 {
                let f = 1.0 - dy / 1.25;
                let intensity = f * f;
                rf = r1 as f64 * intensity;
                gf = g1 as f64 * intensity;
                bf = b1 as f64 * intensity;
            }
        }
        _ => {
            let n_cols = col_count.max(1);
            let c = col.min(n_cols - 1);
            let eff_idx = if direction == "rtl" {
                n_cols - 1 - c
            } else {
                c
            };
            let (rc, gc, bc) =
                compute_anim_color(mode, step, eff_idx, n_cols, r1, g1, b1, r2, g2, b2);
            rf = rc as f64;
            gf = gc as f64;
            bf = bc as f64;
        }
    }

    (
        (rf * scaler) as u8,
        (gf * scaler) as u8,
        (bf * scaler) as u8,
    )
}

#[inline]
pub(crate) fn slot_x_to_col(x: f64) -> usize {
    (((x - 0.5).clamp(0.0, 18.0) / 18.0) * 19.0).round() as usize
}

/// Render a full 104-slot per-key RGB array with zero heap allocations.
/// `recent_keys` supplies `(x, y, age_secs)` for `reactive` and `ripple`.
#[allow(clippy::too_many_arguments)]
pub fn render_per_key_rgb(
    mode: &str,
    step: f64,
    speed: u32,
    direction: &str,
    primary: (u8, u8, u8),
    secondary: (u8, u8, u8),
    scaler: f64,
    recent_keys: &[(f64, f64, f64)],
) -> [(u8, u8, u8); 104] {
    let mut out = [(0u8, 0u8, 0u8); 104];

    for (i, slot) in out.iter_mut().enumerate() {
        let (x, y) = slot_coords(i);
        let col = slot_x_to_col(x);
        *slot = compute_point_effect_rgb(
            mode,
            step,
            speed,
            direction,
            i,
            col,
            20,
            x,
            y,
            primary,
            secondary,
            scaler,
            recent_keys,
        );
    }

    out
}

/// Render a full 104-slot per-key frame for any animated or interactive RGB mode.
/// `recent_keys` supplies `(x, y, age_secs)` for `reactive` and `ripple`.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn render_per_key_frame(
    mode: &str,
    step: f64,
    speed: u32,
    direction: &str,
    primary: (u8, u8, u8),
    secondary: (u8, u8, u8),
    scaler: f64,
    recent_keys: &[(f64, f64, f64)],
) -> Vec<String> {
    let rgb = render_per_key_rgb(
        mode,
        step,
        speed,
        direction,
        primary,
        secondary,
        scaler,
        recent_keys,
    );
    let mut out = Vec::with_capacity(104);
    for (r, g, b) in rgb {
        out.push(format!("{:02X}{:02X}{:02X}", r, g, b));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hw_effects_only_blocks_streaming_when_mcu_supports_the_mode() {
        // #385: Even if hw_effects is ON, marquee/reactive/ripple have no MCU opcode so software streaming MUST run.
        assert!(!should_stream_software_frame(true, true));
        assert!(should_stream_software_frame(true, false));
        assert!(should_stream_software_frame(false, true));
        assert!(should_stream_software_frame(false, false));
    }

    #[test]
    fn marquee_moves_lit_band_across_keyboard_columns() {
        let f_t0 = render_per_key_frame(
            "marquee",
            0.0,
            50,
            "ltr",
            (0, 128, 255),
            (0, 0, 0),
            1.0,
            &[],
        );
        let f_t1 = render_per_key_frame(
            "marquee",
            2.0,
            50,
            "ltr",
            (0, 128, 255),
            (0, 0, 0),
            1.0,
            &[],
        );
        assert_ne!(f_t0, f_t1, "marquee frame must advance over time (#385)");
        // At t=0 (head=0), Esc (slot 0, x=0.5) should be brighter than Enter (slot 65, x=13.87).
        assert_ne!(
            f_t0[0], f_t0[65],
            "marquee must light a partial band, not uniform static"
        );
    }

    #[test]
    fn blinking_toggles_between_lit_and_off() {
        // Compute at phase >0 vs <0
        let lit = compute_anim_color("blinking", 0.5, 0, 4, 200, 100, 50, 0, 0, 0);
        let dark = compute_anim_color("blinking", 2.0, 0, 4, 200, 100, 50, 0, 0, 0);
        assert_eq!(lit, (200, 100, 50));
        assert_eq!(dark, (0, 0, 0));
    }

    #[test]
    fn reactive_lights_exact_pressed_physical_key_and_leaves_distant_keys_off() {
        let w_pos = slot_coords(37); // W
        let frame = render_per_key_frame(
            "reactive",
            0.0,
            50,
            "ltr",
            (255, 0, 0),
            (0, 0, 0),
            1.0,
            &[(w_pos.0, w_pos.1, 0.05)],
        );
        assert_ne!(frame[37], "000000", "pressed W key must light up (#385)");
        assert_eq!(frame[85], "000000", "distant numpad Enter must remain off");
    }

    #[test]
    fn ripple_expands_ring_over_time_around_pressed_key() {
        let s_pos = slot_coords(55); // S
        let early = render_per_key_frame(
            "ripple",
            0.0,
            50,
            "ltr",
            (0, 255, 128),
            (0, 0, 0),
            1.0,
            &[(s_pos.0, s_pos.1, 0.02)],
        );
        let later = render_per_key_frame(
            "ripple",
            0.0,
            50,
            "ltr",
            (0, 255, 128),
            (0, 0, 0),
            1.0,
            &[(s_pos.0, s_pos.1, 0.42)],
        );
        assert_ne!(early[55], "000000", "ring center lights up immediately");
        assert_eq!(early[60], "000000", "key J far away not yet reached");
        assert_ne!(
            later[60], "000000",
            "expanding ring reaches J at t=0.42s (#385)"
        );
    }

    #[test]
    fn reactive_and_ripple_scale_with_speed_slider() {
        let w_pos = slot_coords(37); // W
        let slow_reactive = render_per_key_frame(
            "reactive",
            0.0,
            15,
            "ltr",
            (255, 0, 0),
            (0, 0, 0),
            1.0,
            &[(w_pos.0, w_pos.1, 0.25)],
        );
        let fast_reactive = render_per_key_frame(
            "reactive",
            0.0,
            100,
            "ltr",
            (255, 0, 0),
            (0, 0, 0),
            1.0,
            &[(w_pos.0, w_pos.1, 0.25)],
        );
        assert_ne!(
            slow_reactive[37], "000000",
            "slow reactive key stays lit longer at t=0.25s"
        );
        assert_eq!(
            fast_reactive[37], "000000",
            "fast reactive key has already decayed at t=0.25s"
        );

        let s_pos = slot_coords(55); // S (x=3.25)
        let slow_ripple = render_per_key_frame(
            "ripple",
            0.0,
            15,
            "ltr",
            (0, 200, 255),
            (0, 0, 0),
            1.0,
            &[(s_pos.0, s_pos.1, 0.42)],
        );
        let fast_ripple = render_per_key_frame(
            "ripple",
            0.0,
            100,
            "ltr",
            (0, 200, 255),
            (0, 0, 0),
            1.0,
            &[(s_pos.0, s_pos.1, 0.42)],
        );
        // At t=0.42s: speed=15 -> radius=3.15 (hits G slot 58, dist=3.0; misses L slot 62, dist=7.0).
        // At t=0.42s: speed=100 -> radius=6.72 (hits L slot 62, dist=7.0; passed G slot 58).
        assert_ne!(slow_ripple[58], "000000");
        assert_eq!(slow_ripple[62], "000000");
        assert_eq!(fast_ripple[58], "000000");
        assert_ne!(fast_ripple[62], "000000");
    }

    #[test]
    fn wave_with_identical_primary_and_secondary_produces_varying_brightness() {
        let mut distinct = std::collections::HashSet::new();
        for col in 0..8 {
            distinct.insert(compute_anim_color(
                "wave", 0.3, col, 8, 0, 153, 237, 0, 153, 237,
            ));
        }
        assert!(
            distinct.len() > 1,
            "wave must animate across columns even when primary == secondary"
        );
    }

    #[test]
    fn render_per_key_rgb_matches_hex_wrapper() {
        let rgb = render_per_key_rgb(
            "wave",
            0.75,
            60,
            "ltr",
            (255, 128, 32),
            (10, 40, 220),
            0.85,
            &[],
        );
        let hex = render_per_key_frame(
            "wave",
            0.75,
            60,
            "ltr",
            (255, 128, 32),
            (10, 40, 220),
            0.85,
            &[],
        );
        assert_eq!(hex.len(), 104);
        for (i, &(r, g, b)) in rgb.iter().enumerate() {
            assert_eq!(hex[i], format!("{:02X}{:02X}{:02X}", r, g, b));
        }
    }

    #[test]
    fn starlight_raindrop_and_chase_interpolate_smoothly_between_substeps() {
        // Chase should vary continuously across fractional steps and have intermediate fade levels.
        let mut chase_vals = std::collections::HashSet::new();
        for k in 0..10 {
            let c = compute_anim_color("chase", k as f64 * 0.05, 1, 8, 255, 0, 0, 0, 0, 0);
            chase_vals.insert(c.0);
        }
        assert!(
            chase_vals.len() > 3,
            "chase must interpolate smoothly across substeps: {:?}",
            chase_vals
        );

        // Starlight should shimmer smoothly instead of binary on/off snapping.
        let mut star_levels = std::collections::HashSet::new();
        for k in 0..80 {
            let f = render_per_key_rgb(
                "starlight",
                k as f64 * 0.05,
                50,
                "ltr",
                (255, 255, 255),
                (0, 0, 0),
                1.0,
                &[],
            );
            for &(r, _, _) in &f {
                if r > 0 && r < 255 {
                    star_levels.insert(r);
                }
            }
        }
        assert!(
            star_levels.len() > 5,
            "starlight must produce intermediate twinkle levels: {:?}",
            star_levels
        );

        // Raindrop should produce intermediate tail brightness rather than binary on/off.
        let mut rain_levels = std::collections::HashSet::new();
        for k in 0..40 {
            let f = render_per_key_rgb(
                "raindrop",
                k as f64 * 0.04,
                50,
                "ltr",
                (0, 200, 255),
                (0, 0, 0),
                1.0,
                &[],
            );
            for &(_, _, b) in &f {
                if b > 0 && b < 255 {
                    rain_levels.insert(b);
                }
            }
        }
        assert!(
            rain_levels.len() > 3,
            "raindrop must fade smoothly over vertical distance: {:?}",
            rain_levels
        );

        // Sparkle should interpolate smoothly between integer ticks.
        let mut sparkle_vals = std::collections::HashSet::new();
        for k in 0..10 {
            let c = compute_anim_color("sparkle", k as f64 * 0.1, 0, 4, 255, 255, 255, 0, 0, 0);
            sparkle_vals.insert(c.0);
        }
        assert!(
            sparkle_vals.len() >= 2,
            "sparkle must cross-fade across substeps: {:?}",
            sparkle_vals
        );
    }

    #[test]
    fn key_coords_column_mapping_covers_all_twenty_columns_without_holes() {
        let mut cols = std::collections::BTreeSet::new();
        for slot in 0..99usize {
            let (x, _) = slot_coords(slot);
            let col = slot_x_to_col(x);
            assert!(col < 20, "slot {slot} col {col} out of range");
            cols.insert(col);
        }
        let expected: std::collections::BTreeSet<usize> = (0..20).collect();
        assert_eq!(
            cols, expected,
            "104-slot column quantization must cover every column 0..=19 with no holes (#401)"
        );
    }

    #[test]
    fn starlight_scatters_without_monotonic_bands_and_varies_hue() {
        // Record the first step each key slot reaches bright intensity across slots 0..30.
        let mut peak_steps = Vec::with_capacity(30);
        let mut blue_green_ratios = std::collections::BTreeSet::new();

        for idx in 0..30usize {
            let (x, y) = slot_coords(idx);
            let col = slot_x_to_col(x);
            let mut best_step = 0usize;
            let mut best_sum = 0u16;
            for tick in 0..120usize {
                let c = compute_point_effect_rgb(
                    "starlight",
                    tick as f64 * 0.08,
                    50,
                    "ltr",
                    idx,
                    col,
                    20,
                    x,
                    y,
                    (0, 160, 255),
                    (0, 0, 0),
                    1.0,
                    &[],
                );
                let sum = c.0 as u16 + c.1 as u16 + c.2 as u16;
                if sum > best_sum {
                    best_sum = sum;
                    best_step = tick;
                }
                if c.2 > 180 {
                    blue_green_ratios.insert((c.0, ((c.1 as u16 * 100) / c.2 as u16) as u8));
                }
            }
            assert!(best_sum > 100, "slot {idx} should twinkle brightly");
            peak_steps.push(best_step as isize);
        }

        // Adjacent keys must NOT step linearly/monotonically (which created diagonal stripes).
        let diffs: Vec<isize> = peak_steps.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(diffs.iter().any(|&d| d > 0) && diffs.iter().any(|&d| d < 0));
        let unique_diffs: std::collections::BTreeSet<isize> = diffs.into_iter().collect();
        assert!(
            unique_diffs.len() > 8,
            "starlight peak steps must scatter across keys, got diffs {:?}",
            unique_diffs
        );
        assert!(
            blue_green_ratios.len() > 3,
            "starlight must add subtle per-star RGB hue variation"
        );
    }

    #[test]
    fn raindrop_columns_have_non_monotonic_staggered_drop_offsets() {
        let mut peak_rows_t0 = Vec::with_capacity(20);
        let mut peak_rows_t1 = Vec::with_capacity(20);
        for col in 0..20usize {
            let mut best_y0 = 0usize;
            let mut best_b0 = 0u8;
            let mut best_y1 = 0usize;
            let mut best_b1 = 0u8;
            for y_step in 0..=50usize {
                let y = y_step as f64 * 0.1;
                let c0 = compute_point_effect_rgb(
                    "raindrop",
                    0.0,
                    50,
                    "ltr",
                    col,
                    col,
                    20,
                    col as f64,
                    y,
                    (0, 200, 255),
                    (0, 0, 0),
                    1.0,
                    &[],
                );
                if c0.2 > best_b0 {
                    best_b0 = c0.2;
                    best_y0 = y_step;
                }
                let c1 = compute_point_effect_rgb(
                    "raindrop",
                    0.45,
                    50,
                    "ltr",
                    col,
                    col,
                    20,
                    col as f64,
                    y,
                    (0, 200, 255),
                    (0, 0, 0),
                    1.0,
                    &[],
                );
                if c1.2 > best_b1 {
                    best_b1 = c1.2;
                    best_y1 = y_step;
                }
            }
            peak_rows_t0.push(best_y0 as isize);
            peak_rows_t1.push(best_y1 as isize);
        }

        let diffs: Vec<isize> = peak_rows_t0.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(
            diffs.iter().any(|&d| d > 0) && diffs.iter().any(|&d| d < 0),
            "raindrop column vertical positions must not advance monotonically: {:?}",
            peak_rows_t0
        );
        // Independent fall speeds + offsets produce varied positions over time.
        assert_ne!(peak_rows_t0, peak_rows_t1);
    }

    #[test]
    fn ripple_reaches_intermediate_keys_smoothly_without_skipping() {
        let s_pos = slot_coords(55); // S (x=3.25, y=3.0)
        let row_slots = [56usize, 57, 58, 59, 60, 61, 62]; // D, F, G, H, J, K, L
        let mut lit_frames = [0usize; 7];

        for tick in 0..24usize {
            let age = tick as f64 * 0.025; // 25ms interactive frame step at max speed=100
            let frame = render_per_key_rgb(
                "ripple",
                0.0,
                100,
                "ltr",
                (0, 255, 180),
                (0, 0, 0),
                1.0,
                &[(s_pos.0, s_pos.1, age)],
            );
            for (idx, &slot) in row_slots.iter().enumerate() {
                if frame[slot].1 > 0 {
                    lit_frames[idx] += 1;
                }
            }
        }

        for (idx, &count) in lit_frames.iter().enumerate() {
            assert!(
                count >= 3,
                "ripple at max speed skipped or clipped intermediate slot {} (lit {} frames)",
                row_slots[idx],
                count
            );
        }

        // Smooth falloff: at t=0.25s (speed=100, radius=4.0), H (dist=4.0) is brightest,
        // G (dist=3.0, delta=1.0) is brighter than F (dist=2.0, delta=2.0 -> off).
        let mid = render_per_key_rgb(
            "ripple",
            0.0,
            100,
            "ltr",
            (0, 255, 180),
            (0, 0, 0),
            1.0,
            &[(s_pos.0, s_pos.1, 0.25)],
        );
        assert!(mid[59].1 > mid[58].1);
        assert!(mid[58].1 > mid[57].1);
    }
}
