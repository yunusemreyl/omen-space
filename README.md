<div align="center">
  <img src="images/omenspace.png" alt="OMEN Space Logo" width="110" />

  # OMEN Space

  **Native Linux hardware control center for HP OMEN, Victus & Transcend laptops.**  
  Built from the ground up in **Rust** with **GTK4 & Libadwaita** for near-zero overhead.

  <p>
    <a href="https://github.com/yunusemreyl/omen-space/releases/latest">
      <img src="https://img.shields.io/badge/Release-v2.7.0-e11d48?style=flat-square" alt="Release v2.7.0" />
    </a>
    <a href="LICENSE">
      <img src="https://img.shields.io/badge/License-GPL--3.0-10b981?style=flat-square" alt="License" />
    </a>
    <img src="https://img.shields.io/badge/Written%20in-Rust-f97316?style=flat-square" alt="Rust" />
    <img src="https://img.shields.io/badge/UI-GTK4%20%2B%20Libadwaita-3b82f6?style=flat-square" alt="GTK4" />
  </p>

  <p>
    <b>English</b> · <a href="README.tr.md">Türkçe</a> · <a href="README.es.md">Español</a> · <a href="README.zh-CN.md">简体中文</a>
  </p>

  <br />
  <img src="images/perf.png" width="92%" alt="OMEN Space — Performance & Pinned Telemetry Dock" />
</div>

---

## Overview

**OMEN Space** replaces bloated background utilities with a ~3 MB native Rust daemon and a responsive GTK4 desktop interface. It talks directly to HP WMI/ACPI interfaces, Embedded Controller (EC) registers, Intel RAPL / MSR, AMD Ryzen SMU, and USB HID lighting controllers over a privileged D-Bus service.

| Module | Capabilities |
| :--- | :--- |
| **Performance & Cooling** | `Eco`, `Balanced`, and `Performance` BIOS thermal profiles; software-smart `Auto` cooling, `Max` fan mode, independent CPU & GPU custom multi-point fan curves with one-click **New Preset** creation, **Delegate to EC**, fan dust-cleaning mode, and a boxless **pinned bottom telemetry dock** (`CPU`, `GPU`, `RAM`, `NVMe`, `Battery`). |
| **System Monitor** | Live **Power / Temp / Load** 60-second area charts for CPU & GPU, live system power & active mode summary strip, per-drive storage utilization (`NVMe`/`SSD`/`HDD`), detailed **Battery & Power** health telemetry, and firmware metadata (`OS`, `BIOS`, `EC`, `NVIDIA`). |
| **Power & Battery** | HP WMI `0x2B` / native battery charge limiter with hysteresis (`stop`/`start` thresholds, shutdown `hold` protection, one-shot 100% bypass), real-time Intel RAPL `PL1`/`PL2` power limits, `TCC Offset`, MSR undervolting (`UV_LOCK` detection), GPU Dynamic Boost (`cTGP`/`PPAB`), and AMD Ryzen SMU tuning. |
| **Graphics Switcher (MUX & PRIME)** | Hardware-gated **Hybrid**, **Discrete (dGPU)**, **Advanced Optimus**, and **Integrated** switching backed by BIOS `/sys/devices/platform/hp-wmi/gpu_mux_supported_modes`, live display routing, passive `D3cold` state, and one-click Steam/app **PRIME Offload** launch copy. |
| **RGB Studio** | 4-Zone OMEN, Single-Zone Victus, chassis Lightbar, Desktop RGB, and HID Per-Key RGB (Darfon `0d62:54bf` / `0d62:30bf` + Primax `0xFF13` McuSDK2) with daemon-hydrated preview, named per-key colour presets, physical lamp calibration, EN/DE/TR-Q/IT layout selector, and low-latency animations. |
| **Quick Control HUD (`Shift+F2`, configurable)** | Native Libadwaita floating overlay with keyboard shortcuts (`1–3`, `Q/W/E`), cross-device evdev hotkey support, and a live telemetry bar synchronized with the system tray and main GUI. |
| **Unified Settings Hub** | Clean **General \| Updates \| Diagnostics** segmented hub with one-click GitHub **Full System Dump**, OTA + `fwupd` (LVFS) update checks, conflict detection, and per-app profiles. |

---

## Installation

Run the one-line installer to automatically detect your distribution, install build dependencies, compile the workspace, and register the DKMS kernel drivers (`hp-wmi` & `hp-omen-extra`):

```bash
curl -sSL https://raw.githubusercontent.com/yunusemreyl/omen-space/main/install.sh | sudo bash -s -- --stable
```

To track the latest commits directly from `main`:

```bash
curl -sSL https://raw.githubusercontent.com/yunusemreyl/omen-space/main/install.sh | sudo bash -s -- --canary
```

<details>
<summary><b>Manual Build, Arch Linux (PKGBUILD), NixOS & Uninstall</b></summary>

#### Manual Install (Ubuntu/Debian, Fedora, Arch, openSUSE)
```bash
git clone https://github.com/yunusemreyl/omen-space.git
cd omen-space
sudo ./setup.sh install
```

#### Arch Linux (`makepkg`)
```bash
git clone https://github.com/yunusemreyl/omen-space.git
cd omen-space
makepkg -si
```

#### NixOS (Flakes)
```bash
nix profile install github:yunusemreyl/omen-space
```

#### Update or Uninstall
```bash
sudo ./setup.sh update      # Pull latest changes, rebuild, and reinstall
sudo ./setup.sh uninstall   # Remove daemon, UI, and DKMS modules cleanly
```
</details>

---

## Interface Gallery

<p align="center">
  <img src="images/monitor.png" width="49%" alt="System Monitor" />
  <img src="images/undervolt.png" width="49%" alt="Power & Battery" />
</p>
<p align="center">
  <img src="images/mux.png" width="49%" alt="Graphics Switcher (MUX)" />
  <img src="images/keyboard.png" width="49%" alt="RGB Studio" />
</p>
<p align="center">
  <img src="images/appprofiles.png" width="49%" alt="Profile Manager" />
  <img src="images/settings.png" width="49%" alt="Settings Hub" />
</p>

<details>
<summary><b>More Views (Quick Control HUD, Updates, Diagnostics & Interactive CLI)</b></summary>
<br />
<p align="center">
  <img src="images/updater.png" width="49%" alt="Settings — Updates" />
  <img src="images/diagnostic.png" width="49%" alt="Settings — Diagnostics" />
</p>
<p align="center">
  <img src="images/overlay.png" width="46%" alt="OMEN Quick Control HUD" />
  <img src="images/cli.png" width="49%" alt="Interactive CLI" />
</p>
</details>

---

## Architecture

| Component | Role |
| :--- | :--- |
| **`omen-space-daemon`** | Root service (`systemd` & native `OpenRC`) managing WMI, ACPI, sysfs, EC, MSR/RAPL, and HID devices over D-Bus (`org.hp.omen.*`). |
| **`omen-gui`** | Native GTK4 + Libadwaita desktop application with lazy page startup, scalable UI (`Ctrl+Shift+Plus` / `Minus`), and instant localization (**English**, **Türkçe**, **Español**, **简体中文**, **Italiano**). |
| **`omen-overlay`** | Lightweight Quick Control HUD (default `Shift+F2`, configurable in Settings) synchronized in real time with the daemon and main GUI. |
| **`omen-tray`** | StatusNotifierItem system tray applet for quick profile switching and background hotkey handling. |
| **`omen-cli`** | Scriptable command-line interface and interactive TUI (`omen-cli system info`, `omen-cli overlay toggle`, `omen-cli system check-update`). |
| **`hp-omen-extra`** | Custom DKMS kernel driver package (`hp-wmi` + `hp-omen-extra`) with Secure Boot MOK auto-signing (`.ko.xz`/`.ko.zst`) exposing fan PWM, thermal profiles, GPU TGP/PPAB, and RGB zones. |

---

## What's New in v2.7.0

- **Standard `/sys/class/leds` Driver Migration & Follow-ups (`#419`, `#442`, `#443`):** Migrates `hp-omen-extra` keyboard & lightbar RGB to `led-class-multicolor` (`hp::kbd_backlight`, `hp::kbd_zoned_backlight-{left,center,right,wasd}`, `hp::lightbar-0..3`) with 12 ms batched WMI flushes, restores KDE/GNOME keyboard brightness slider sync via `omen::kbd_backlight`, keeps 40 ms animation cadence, fixes per-key OMEN MAX (`8D88`/`8D42`/`8E9A`) lightbar routing, and updates `8D41` per-key HID driver gating (`#451`).
- **Italian (`Italiano (IT)`) Localization & IT Keyboard Layout (`#454`):** Full `omen-gui` and `omen-overlay` Italian translations plus an `IT` physical keyboard layout in RGB Studio (contributed by [@has2903](https://github.com/has2903)).
- **Interactive Custom Fan Curve Editing (`#456`):** Double-click to add points (2–16), right-click to remove points, and drag points horizontally & vertically between neighbours in both the Performance page and custom preset editor (contributed by [@has2903](https://github.com/has2903)).
- **Channel-Aware Updater (`#447`, `#449`):** Separates `stable` (published release tags) and `canary` (`main` commits) update channels cleanly in `setup.sh`, `install.sh`, `omen-gui`, and `omen-space-daemon`, fetching from upstream rather than user forks and preserving local contributor tags.
- **RGB, dGPU Power, Hotkey, Icon & Board Fixes (`#444`, `#445`, `#446`, `#448`, `#450`, `#452`, `#453`):** Refreshes static per-key `LampArray` colours every 1 s (`Fn` safety), fixes GUI crash when editing RGB while Off and preserves boot backlight state across desktop off, skips NVML polling when no clients are connected so dGPUs stay in `D3cold`, ignores Bluetooth AVRCP `KEY_PLAYCD` (`200`) on media devices, adds KDE/Breeze `Adwaita` icon fallback + replaces invalid icon names, relabels the Lightbar switch, and verifies OMEN 16 `8A4D`.

---

## Previously in v2.6.4

- **0 W CPU PL1/PL2 & 400 MHz Collapse Prevention & Auto-Recovery (`#435`, `#439`):** Excludes `8D40`, `8D3F`, `8EDF`, and `8F21` (alongside `8D2F`/`8EDD`/`8EEC`/`8EEF`) from firmware `0x29 / 0x00` default PL resets, removes `0x29 / 0x00` from boot init and the 90 s fan keep-alive, adds automatic Intel MSR `0x610` (`MSR_PKG_POWER_LIMIT`) 0 W collapse recovery + `disable_pl_default_actualization` latch, adds continuous daemon MSR & MMIO (`intel-rapl:0` / `intel-rapl-mmio:0`) recovery, and aligns `SetPowerLimits` live-bound parity with GUI/CLI error reporting.
- **Device-Aware Undervolt, `PL1`/`PL2` & `TCC Offset` Slider Bounds (`#437`):** Populates `pl1_min_w`..`pl2_max_w` across all 105 board profiles (`boards.json`) and dynamically adapts GUI/daemon slider bounds and enforcement from board traits, CPU SKU, and live `intel-rapl` / `TCC Offset` / `k10temp` telemetry with interactive `PL1 <= PL2` coupling.
- **Simplified Chinese (`简体中文 (ZH)`) Localization (`#436`) & 4-Language READMEs (`#438`):** Full `omen-gui` & `omen-overlay` translations contributed by [@Lusty1455](https://github.com/Lusty1455), alongside synchronized **English / Türkçe / Español / 简体中文** README documentation.
- **Verified HyperX OMEN 16-ap1xxx (`8F21`, `#430`) & `8D40` Updates:** Adds `8F21` (`driver/hp-wmi.c` + `boards.json`) with `platform_profile`, Dynamic Boost (`gpu_tgp`/`gpu_ppab`), dual-fan WMI, MUX, and 4-zone RGB support, and updates `8D40` MUX/RGB/`F.14` BIOS metadata.
- **`/sys/class/leds` Keyboard Backend (`#419`, `#431`), Battery Time Remaining, GUI Toasts (`#432`) & CLI RGB Fixes (`#433`):** Adds `led-class-multicolor` keyboard support with automatic `uleds` yield, smoothed `time_to_empty_min` / `time_to_full_min` battery estimates, `adw::ToastOverlay` + Pango fixes in `omen-gui`, and optional/preserved flags in `omen-cli rgb set-global` & `fetch`.

---

## Previously in v2.6.3

- **Left-Sidebar Update Notification (`#427`):** `omen-gui` checks GitHub updates asynchronously in the background and surfaces a quiet notification in the left sidebar whenever a new version or commit is published; clicking navigates directly to **Settings → Updates** and syncs across manual refreshes, post-update completion, and language switches (TR/EN/ES/ZH).
- **Settings Backup & Restore (`#420`, `#421`):** Export and import all daemon settings, GUI preferences, and fan/keyboard presets in one JSON file via **Settings → Backup & Restore**, `omen-cli system export-settings|import-settings`, or D-Bus `org.hp.omen.Settings`, with schema validation, CPU/board gating for tuning, and atomic pre-import backups.
- **Feral GameMode Trigger & App Profile Fixes (`#410`, `#413`, `#414`):** Automatically switches power profile and fan mode while games run under `gamemoded` (`omen-space-daemon --gamemode-watch`, `omen-cli power gamemode`, PPD governor conflict protection) and fixes App Profile `"Eco"` / fan mode label mapping.
- **Driver Safety Guard, Updater Repair, `uleds` Sync & Battery `hold` Fallback (`#405`–`#408`):** Build-first kernel driver upgrades with **Settings → Updates → Repair**, `uleds` desktop keyboard backlight sync, live `cTGP`/`Boost` reporting in `omen-cli fetch`, and safe `auto` shutdown fallback when `hold` (`0x2B`) is rejected.
- **`8EDD` 0W PL1/PL2 & `platform-profile` Fix, `8D88` Startup Optimization, `88F7` / `8C2F` Boards, AMD dGPU & RGB Fixes (`#404`, `#409`, `#412`, `#415`, `#416`, `#428`):** Prevents `8EDD`/`8EEC`/`8EEF` `0x29`/`0x00` 0W CPU caps, skips directory `platform-profile` nodes, caches battery capability & GUI specs (`8D88` ~18 s startup fix), verifies OMEN `88F7` and Victus `8C2F`, detects discrete AMD GPUs safely without waking D3cold, and fixes Reactive retry, Primax `hw_effects` release, and `Starlight`/`Raindrop`/`Ripple` patterns.

---

## Previously in v2.6.2

- **Performance Page Power Sync & Opt-In Battery Eco Switching (`#398`):** Moved AC/battery switching directly onto the **Performance** page as **Sync with Battery Status** (now opt-in / off by default so unplugging never unexpectedly throttles manual setups) alongside **Sync with System Power Management** (`SetSystemPowerSync`, `omen-cli power system-sync on|off`). When `TLP` or `auto-cpufreq` is active or enabled on the host, the system-sync switch automatically hides and displays which manager controls system power.
- **Native Hardware `LampArray` Grid Effect Rendering & Column Fix (`#401`):** Software RGB effects now render natively onto the physical `LampArray` `(x, y)` row/column grid (`build_lamp_grid`, `compute_point_effect_rgb`) instead of quantizing through the fixed 104-slot `KEY_COORDS` map, eliminating the two dead columns on OMEN MAX 16 (`8D88`, 120 lamps in 6×20) and fixing the 104-slot `KEY_COORDS` `.5` rounding column holes (`[15, 17, 19]`).
- **Primax McuSDK2 (`0461:4F03`) Effect Latch, Reactive Wakeup & Paint Sync (`#364`):** Fixed `plan_primax_packets` so every changed frame writes all 9 ordered R/G/B pages ending with the `0x07` chunk 2 firmware latch (fixing frozen `Starlight`/`Marquee`/`Ripple`/`Raindrop` and dark `Reactive`/`Breathing`/`Blinking` on `B == 0` colors while still sending zero packets on idle frames), changed `evdev` keypress wakeups to `Notify::notify_one()`, and synced RGB Studio's effect dropdown to **Per-Key Custom** when painting individual keys/zones so re-selecting **Wave** always works immediately.
- **Verified Victus 15-fb2xxx (`8D07`) Support (`#399`, `#402`) & Firmware Custom Profile Fix (`#400`):** Added board `8D07` to `driver/hp-wmi.c` and `boards.json` (`verified_boards`, dual-fan WMI, single-zone RGB, best-effort GPU cTGP/PPAB handling on AMD iGPU builds), and incorporated [@Dmitriy-Romanov](https://github.com/Dmitriy-Romanov)'s PR `#400` mapping firmware `"custom"` profile readbacks to `"balanced"`.

---

## Documentation & Security

- **[Changelog](CHANGELOG.md)** · **[Security Policy](SECURITY.md)**
- **[Architecture Map](docs/architecture.md)** · **[Backend Daemon](docs/backend.md)** · **[Kernel Driver](docs/driver.md)** · **[GUI](docs/gui.md)** · **[CLI](docs/cli.md)** · **[Contributing](docs/CONTRIBUTING.md)**

---

## Credits & License

Licensed under the **GPL-3.0 License**.

- **[yunusemreyl](https://github.com/yunusemreyl)** — Lead Developer
- **[tuxov](https://github.com/tuxov)** — Kernel Module Lead
- Community contributors: [@aloshy0](https://github.com/aloshy0), [@henfiber](https://github.com/henfiber), [@adrianatencia](https://github.com/adrianatencia), [@CodesRahul96](https://github.com/CodesRahul96), [@xcellsior](https://github.com/xcellsior), [@TitoTFP](https://github.com/TitoTFP), [@SafSaf0999](https://github.com/SafSaf0999), [@yijean34-source](https://github.com/yijean34-source), [@ManOfDiamond](https://github.com/ManOfDiamond), [@ASPRNG-PRGMR](https://github.com/ASPRNG-PRGMR), [@WoofahRayetCode](https://github.com/WoofahRayetCode), [@ktarxhun](https://github.com/ktarxhun), [@Dmitriy-Romanov](https://github.com/Dmitriy-Romanov), [@Megh-Rana](https://github.com/Megh-Rana), [@GarsGeekGM](https://github.com/GarsGeekGM), [@ShyVortex](https://github.com/ShyVortex), [@CrosserGamer](https://github.com/CrosserGamer), [@rayyanekaputra](https://github.com/rayyanekaputra), [@darmovys](https://github.com/darmovys), [@elsinoro](https://github.com/elsinoro), [@NotPittan](https://github.com/NotPittan), [@EttoreCSenatore](https://github.com/EttoreCSenatore), [@Lusty1455](https://github.com/Lusty1455), [@Alvaromarr](https://github.com/Alvaromarr), [@corruptnova](https://github.com/corruptnova), and [@has2903](https://github.com/has2903).

*Disclaimer: OMEN Space is an independent open-source project and is not affiliated with or endorsed by HP Inc.*
