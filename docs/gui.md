# OMEN Space GUI (`omen-gui`)

Built with **Rust**, **GTK4**, and **Libadwaita**, `omen-gui` provides a responsive desktop control center without root privileges.

## Navigation Layout (`main.rs`)

- **Core Hardware Tabs (Sidebar):**
  1. **Performance** (`performance_control.rs` + `monitoring::build_telemetry_dock()`): Eco / Balanced / Performance profiles with bespoke SVG icons and compact header power-sync pills (**System PM** / **Battery Eco** with `TLP`/`auto-cpufreq` detection), Fan Auto / Max / Custom / Presets / **+ New Preset** / Delegate to EC, full-width theme-adaptive CPU & GPU curve editor, and a boxless **CPU | GPU | Device Status** telemetry dock pinned to the bottom of the viewport.
  2. **Power & Battery** (`undervolt.rs`): **Battery Charge Limiter** at the top (hysteresis stop/start thresholds, shutdown hold protection, one-shot 100% bypass), followed by CPU voltage offsets, RAPL `PL1`/`PL2`, and TCC ceiling.
  3. **Graphics Switcher** (`mux.rs`): Hardware-gated mode cards (Advanced Optimus & Integrated appear only if supported by BIOS), connected display routing, passive D3cold status, and one-click PRIME Offload launch copy.
  4. **System Monitor** (`monitoring/`): Segmented **Hardware | Network** header switcher and live summary strip (**System Power**, **Power Profile**, **Fan Mode**, and live **Network** throughput). **Hardware** displays unified CPU & GPU telemetry panels with switchable 60-second **Power / Temp / Load** Cairo area charts, **Memory & Storage**, **Battery & Power**, and firmware metadata; **Network** hosts 3 standalone panels (3-minute network speed/latency telemetry with mapped-only `WatchNetwork` pinging, Network Booster controls with progressive disclosure and `omen-cli game-run` copy, and per-app traffic/limits).
  5. **RGB Studio** (`keyboardrgb/` + `desktop_rgb_gui.rs`): Interactive daemon-hydrated keyboard with automatic OS layout detection (`EN / DE / TR-Q / IT / ES`), lightbar, and desktop zone painter + animation presets.
  6. **Profile Manager** (`appprofiles.rs`): Automatic per-app performance & fan rules (Wayland & X11).
- **Pinned Bottom Item — Unified Settings Hub (`settings.rs`):**
  - Segmented pill tabs (**General | Updates | Diagnostics**) housing application preferences (`General`), OTA + `fwupd` firmware updates (`updater/`), and one-click GitHub diagnostic dumps (`debug_center.rs`).

## Interface Scaling & Localization

- **UI Scale (`ui_scale.rs`):** `Ctrl+Shift+Plus` / `Minus` / `0` rescales CSS `px` lengths and `gtk-xft-dpi` cleanly between `80%` and `200%`.
- **Localization (`i18n/`):** Runtime-switchable **English**, **Türkçe**, **Español**, **简体中文**, and **Italiano**.
