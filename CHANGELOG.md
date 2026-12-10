# Changelog

All notable changes to **OMEN Space** are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

---

## [Unreleased]

### Fixed
- **Undervolt offsets reset on every reboot (`omen-space-daemon`):** The crash guard (`TuningStartupRecoveryGuard`) saved every voltage offset as `pending_confirmation` and zeroed it at the next start unless a `Confirm` D-Bus call cleared the flag, but nothing ever called `Confirm`, so every normal reboot was treated as a crash and offsets were lost. The flag is now cleared on a clean daemon shutdown (normal reboot / power-off / service stop) and re-armed whenever offsets are re-applied at startup, so offsets survive normal reboots while a crash, freeze or power loss in *any* session still resets them to 0.
- **Network Booster status no longer stuck on "no default route" (`omen-gui`, `omen-space-daemon`, `omen-cli`):** The Network page read the lag-reduction / game-priority / Dual Force status only once when it opened, so an error from the first seconds after boot (before NetworkManager brings up a route) stayed on screen after the daemon had already applied CAKE. The page now refreshes its badges every 3 s while visible (without touching the bandwidth fields being edited). Having no default route is no longer reported as an error: the daemon reports a new `waiting_for_network` status (GUI badge **Waiting for network**, CLI `waiting for a network connection`) and re-checks every 2 s instead of 16 s, so shaping starts right after the network comes up.

## [2.8.1] - 2026-12-08

### Changed
- **Performance Header Sync Pills (`omen-gui`):** Replaced the stacked two-row **Sync with System Power Management** / **Sync with Battery Status** `PreferencesGroup` with two compact header toggle pills (**System PM** / **Battery Eco**) alongside the **Performance Modes** heading, keeping their tooltips and `TLP` / `auto-cpufreq` conflict handling intact across all 5 languages (`EN` / `TR` / `ES` / `ZH` / `IT`).
- **System Monitor Hardware | Network Reorganization (`omen-gui`):** Split System Monitor into dedicated **Hardware** and **Network** tabs using a segmented header switcher, added a live **Network** throughput cell to the top summary strip, restructured Network telemetry and Network Booster (`Lag Reduction`, `Game Priority`, `Dual Force`, `Per-App Usage & Limits`) into clean standalone cards with progressive disclosure, status badges, and one-click `omen-cli game-run` command copy with toast feedback, and scoped `SysMon.WatchNetwork` ICMP pings strictly to when the Network tab is mapped.
- **RGB Studio Automatic Keyboard Layout Detection (`omen-gui`):** Removed the manual keyboard layout dropdown from RGB Studio; `KeyboardLayout::detect_system()` now detects the user's active OS layout (`EN`, `DE`, `TR-Q`, `IT`, `ES`) across GNOME/GTK, KDE Plasma (`kxkbrc`), COSMIC, Hyprland/Sway/labwc, `/etc/default/keyboard` / `vconsole.conf`, and X11 (`setxkbmap`, gated away from XWayland).
- **Dependencies & Packaging Maintenance (`#468`–`#473`, `PKGBUILD`, `flake.nix`):** Updated `zbus` to `5.19.0`, `evdev` to `0.13.2`, `actions/cache` to `v6`, `anyhow` to `1.0.105`, `env_logger` to `0.11.11`, and `clap` to `4.6.10`; updated `PKGBUILD` (`GPL-3.0-only`, Network Booster / `gamemode` / `fwupd` `optdepends`) and `flake.nix` (`iproute2` and `nftables` in `omen-space-daemon` `PATH`).

### Fixed
- **Hybrid GPU `D3cold` Wakeup Protection (`omen-gui`, `omen-overlay`, `omen-space-daemon`):**
  - Automatically defaults `GSK_RENDERER=gl` on hybrid-graphics setups when neither `GSK_RENDERER` nor `LIBGL_ALWAYS_SOFTWARE` is overridden, avoiding Vulkan/EGL GPU device wakes on GTK startup while honoring user overrides and hybrid-aware environment detection.
  - Added sysfs runtime-suspend (`runtime_status == "suspended"`) and suspended DRM connector guards across `fan`, `mux`, `platform`, and `sysmon` so polling NVML, DRM, or GPU hwmon never wakes a sleeping dGPU out of `D3cold`.
  - Replaced NVML hardware queries for static GPU metadata (VRAM/VBIOS/model/PCI ID lookup) with passive PCI sysfs + local `pci.ids` resolution and expanded the idle-holder / client tracking filter (`sway`, `hyprland`, `kwin_wayland`, `gnome-shell`, etc.).

---

## [2.8.0] - 2026-12-07

### Added
- **Games from any launcher via GameMode (`#458` follow-up, `#464`):** while **Prioritise games** or **Dual Force** is on, games registered with Feral GameMode (`gamemoderun`, or the GameMode option in Lutris / Heroic) are now recognised automatically, so Hydra / Lutris / Heroic games need no `omen-cli game-run`. A small helper runs as the desktop user (like the GameMode trigger) and every 2 s asks GameMode for the registered games, then asks the user's own systemd (`StartTransientUnit` / `AttachProcessesToUnit`) to move each game's process tree into a scope under `omen_games.slice`, which the existing rules match. Only GameMode-registered processes and their descendants are moved (never the launcher), never anything under the Steam client (Steam scopes its games itself), only the user's own processes, and `gamemoded` is never started by it (contributed by [@EttoreCSenatore](https://github.com/EttoreCSenatore)).
- **Dual Force (`#458`, step 5 of 5, `#463`, opt-in):** with an Ethernet and a Wi-Fi connection both up, a **Dual Force** switch in the Network panel (also `omen-cli system dual-force [status|on|off]`, D-Bus `SetDualForce`) sends games (Steam games automatically, others started with `omen-cli game-run`) over **Ethernet** and all other traffic (downloads, updates, streaming) over **Wi-Fi**, so the two never share a link. The daemon adds its own IPv4 policy-routing rules (priorities 4400–4403: normal routing for LAN / specific routes, marked game traffic → table 4410 via Ethernet, connections already bound to the Ethernet address → 4410, everything else → table 4411 via Wi-Fi), marks game packets in an nftables `route` chain of the same `inet omen_space` table, and masquerades them to the Ethernet address. Refuses (with the reason shown) when a VPN or other virtual link carries the default route, when either link has no default route, when another program already uses those rule priorities or tables, or when strict reverse-path filtering (`rp_filter=1`) on the Ethernet adapter would drop the replies. Removed when switched off, on daemon stop and at start-up; if a link drops, the kernel removes its routes and lookups fall through to normal routing until the daemon removes the rules (within 2 s). IPv6 keeps the system's routing (contributed by [@EttoreCSenatore](https://github.com/EttoreCSenatore)).
- **Per-app network usage & limits (`#458`, step 4 of 5, `#462`, opt-in):** a **Per-app usage & limits** switch in the Network panel lists every desktop app (from its systemd unit under `app.slice`, e.g. `app-org.chromium.Chromium-2814.scope` → `org.chromium.Chromium`) with live download / upload rates, busiest first, and lets you cap each app's download and upload (Mbit/s). The daemon marks each app's connections with an app number (connection-mark bits 16–23, alongside game priority's DSCP bits), counts them per app and direction, and enforces caps with `limit rate over … drop` rules (policing, TCP backs off) in the same `inet omen_space` nftables table, so no qdisc is changed and it works with or without lag reduction. Also `omen-cli system apps [status|on|off]` and `omen-cli system app-limit <app> --down N --up N`; D-Bus `SetAppMonitor` / `GetAppUsage` / `SetAppLimit`; limits are kept in `network.json` (settings backup included) while the app is not running (contributed by [@EttoreCSenatore](https://github.com/EttoreCSenatore)).
- **Prioritise games (`#458`, step 3 of 5, `#461`, opt-in):** with the new **Prioritise games** switch on (Network panel, `omen-cli system game-priority [status|on|off]`, D-Bus `SetGamePriority`), games' traffic is sent ahead of downloads and other traffic. **Steam games are recognised automatically** from the systemd scope the Steam client starts each game in (`app.slice/app-steam-app<AppID>-<pid>.scope`); other games can be started with the new wrapper **`omen-cli game-run <command>`** (Heroic wrapper command / Lutris command prefix), which runs them in their own scope under the user slice `omen_games.slice`. The daemon keeps an `nftables` table of its own (`inet omen_space`) that marks the games' packets with DSCP **CS4**, which CAKE's `diffserv4` sends in its highest-priority tin, and stores the same value in the connection mark so the lag-reduction ingress filter restores it on incoming packets (`tc … action ctinfo`). Takes effect together with **Reduce lag under load**. The table is the only nftables state touched; it is loaded within 2 s of a game starting, replaced atomically, and deleted when the switch is off, on daemon stop and at start-up. The wrapper needs no daemon or privileges and starts the game unchanged if `systemd-run` is unavailable (contributed by [@EttoreCSenatore](https://github.com/EttoreCSenatore)).
- **Reduce lag under load (`#458`, step 2 of 5, `#460`, opt-in):** a switch in the **Network** panel (and `omen-cli system lag-reduction [status|on|off] [--down N] [--up N]`) that puts the **CAKE** queue discipline on the adapter carrying the default route, shaped slightly below the line rate, so latency stays low while downloads or uploads fill the connection ("bufferbloat"). Upload is shaped on the adapter itself; download is redirected through an IFB device (`omen-ifb0`) and shaped there; `diffserv4` honours DSCP priority marks. Off by default and fully reversible: it never replaces a root or ingress qdisc the user configured, records what it applied in `/var/lib/omen-space-daemon/netshape-state.json` before changing anything, removes it on disable and on daemon stop, cleans up leftovers of a crashed run on the next start, rolls back a half-applied setup, and follows the default route to another adapter. Uses the `tc` / `ip` tools (iproute2); new D-Bus interface `org.hp.omen.Network` (`GetShaping` / `SetShaping`); settings in `/etc/omen-space/network.json`, included in settings backup (contributed by [@EttoreCSenatore](https://github.com/EttoreCSenatore)).
- **Network monitor, latency and graphs (`#458`, step 1 of 5, `#459`):** a new **Network** panel on the Monitoring page (TR/EN/ES/IT/ZH) lists the physical network adapters (Ethernet / Wi-Fi, connected or not, link speed, Wi-Fi signal in dBm, which one carries the default route) with live download / upload rates, plus latency to the **default gateway** and to the **internet** (`1.1.1.1`): last reply, average, jitter and packet loss over the last 15 pings, with **history charts** for throughput (all connected adapters) and internet latency over the last 3 minutes, lost pings marked. Also in `omen-cli system network [--seconds N]`. The daemon adds a `network` block to its telemetry (`NetworkTelemetry`), read from `/sys/class/net` and `/proc/net`; virtual links (loopback, bridges, veth, Docker) are left out. Pings use an unprivileged ICMP socket and **only run on demand**: clients call the new `SysMon.WatchNetwork` (the GUI every 10 s while the Monitoring page is on screen) and the daemon stops 30 s after the last call, so it never pings in the background (contributed by [@EttoreCSenatore](https://github.com/EttoreCSenatore)).

### Fixed
- **Primax `0461:4F03` Reactive/Ripple stuck keys (`#385`, `#455`, `#465`):** paced Primax McuSDK2 HID chunks at 1 ms to match the USB HID polling interval, kept 40 FPS frame pacing during rapid typing while preserving instant wake from idle/settled state, and scheduled a 120 ms cache-bypassing settle refresh after interactive effects fade to black so a dropped final HID write never leaves keys stuck lit.

## [2.7.0] - 2026-12-07

### Added
- **Italian (`Italiano (IT)`) localization & IT keyboard layout (`#454`):** added `Lang::It` / `Language::It` locale parsing (`it`, `it_IT`, `it-CH`, `Italian`) in `omen-types` and `omen-gui`, full `omen-gui` (`src/omen-gui/src/i18n/it.rs`) and `omen-overlay` translations, **Settings → Appearance & Language** selector entry, fallback mappings in `omen-cli` / `omen-tray`, key-parity tests, and an `IT` physical keycap layout in RGB Studio (contributed by [@has2903](https://github.com/has2903)).
- **Interactive custom fan curve point editing (`#456`):** double-click an empty spot in **Custom Fan Curve** (both the Performance page graph and the custom preset editor) to insert a point (2–16 points, 2 °C minimum gap), right-click a point to remove it, and drag points horizontally as well as vertically between neighbouring temperatures, with localized hints across EN/TR/ES/ZH/IT (contributed by [@has2903](https://github.com/has2903)).
- **Verified OMEN 16-k0001sa (`8A4D`, `#444`):** added `8A4D` (`i7-12700H` + `RTX 3060`) to `boards.json` (`verified_boards`, dual-fan WMI, performance profiles, 4-zone RGB, `supports_battery_care: false`) and to `broken_omen_hpc_guid_boards` in `driver/hp-wmi.c`, and documented `8F21` USB Microdia `0c45:7d1c` RGB notes (`#430`).

### Changed
- **Separate stable and canary update channels (`#449`):** `setup.sh` / `install.sh` now record `update_channel` (`stable` or `canary`) in `/etc/omen-space/build_info.json`; stable installs only follow published GitHub releases and check out release tags in an isolated `refs/omen-upstream-tags/` namespace (without pruning local contributor tags or switching to `main`), while canary installs follow upstream `main` commits with fast-forward safety preserved, and both `omen-gui` and `omen-space-daemon` propagate channel selection and release-check failures accurately.
- **Fetch updates from upstream instead of fork origin (`#447`):** `setup.sh` now resolves `upstream` (or the official `yunusemreyl/omen-space` URL when `origin` points to a user fork) before pulling updates.
- **Lightbar power switch wording (`#453`):** renamed the lightbar toggle in RGB Studio from *"Show in UI"* to *"Lightbar"* (*"Turn the lightbar on or off"*) across EN/TR/ES/ZH/IT (contributed by [@has2903](https://github.com/has2903)).

### Fixed
- **Board `8D41` per-key HID keyboard driver handling (`#451`):** added `8D41` (OMEN MAX 16-ah0xxx) to `hp_omen_board_is_per_key()` and `hp_omen_board_is_per_key_lightbar()` in `driver/hp-omen-extra.c` so WMI skips fake keyboard zones while still exposing `hp::lightbar-0..3` (contributed by [@has2903](https://github.com/has2903)).
- **Periodic static per-key RGB refresh (`#452`):** periodically re-applies `static` and `per_key_custom` HID `LampArray` colours every 1 s when software controls lighting, restoring custom colours after pressing `Fn` (contributed by [@has2903](https://github.com/has2903)).
- **Avoid waking RTD3-suspended NVIDIA dGPUs during sysmon polling (`#445`):** skips NVML polling when no D-Bus telemetry clients are connected so `nvidia-smi` / NVML queries do not keep discrete GPUs out of `D3cold` (contributed by [@corruptnova](https://github.com/corruptnova)).
- **Bluetooth AVRCP Play (`KEY_PLAYCD` = 200) false OMEN key trigger (`#448`):** `hotkey_monitor.rs` now ignores raw evdev code `200` from media devices that also advertise `KEY_PAUSECD`, stopping Bluetooth earbuds from opening OMENSpace on Play/Pause while keeping OMEN key detection intact.
- **Missing symbolic icons on KDE Plasma / Breeze (`#450`):** `omen-gui` now falls back to the `Adwaita` icon theme when standard symbolic icons are absent from the active theme, and replaces three non-existent icon names (`firmware-motherboard-symbolic` → `computer-symbolic`, `cpu-symbolic` → `cpu`, `multimedia-audio-player-symbolic` → `audio-x-generic-symbolic`).
- **GUI closed when changing the keyboard effect or colour while the keyboard was Off (`#446`):** the Keyboard RGB page switches the selection back to Zone / Key before applying the change, but it did so inside a `match` on a `RefCell` borrow of the selection mode. That borrow lives until the end of the `match`, and `set_active(true)` runs the toggle handler, which borrows it mutably, so the GUI aborted with `RefCell already borrowed` (`keyboard.rs:258`). The mode is now copied out before the `match`, in both the effect and the colour picker.
- **Keyboard stayed off after a reboot when the desktop had switched it off (`#446`):** KDE / GNOME switch the keyboard backlight off through `omen::kbd_backlight` (UPower) on lid close, idle or screen off, and the daemon saved that to `rgb.json` as `power: false`. If the desktop never switched it back on (lid closed, then suspend or shutdown), the keyboard came up dark on the next boot. An "off" from the desktop is now kept for the current session only; brightness levels set from the desktop are still saved, and OMEN Space's own Off (GUI, CLI, D-Bus) is saved as before.
- **LED-class RGB follow-ups for the new `hp-omen-extra` driver (`#419`, `#442`, `#443`):**
  - **KDE / GNOME keyboard brightness slider restored on 4-zone keyboards:** the `uleds` stand-in (`omen::kbd_backlight`) stepped aside as soon as any `hp::kbd_*` LED existed, but UPower only recognises LEDs named `*kbd_backlight*`, not `hp::kbd_zoned_backlight-*`, so desktops lost the slider, the keyboard-brightness keys and idle/battery dimming. The stand-in now steps aside only when a desktop-visible keyboard LED (e.g. a single-zone `hp::kbd_backlight`) exists.
  - **Effects back at 40 ms per frame:** LED-class zones owned by `hp-omen-extra` are written as one WMI call per frame (12 ms batching, `#442`), so software effects use the same 40 ms cadence as the old `all_zones` attribute instead of 120 ms. LEDs from other drivers keep the conservative 120 ms.
  - **Lightbar on per-key OMEN MAX boards (8D88 / 8D42 / 8E9A):** colours and on/off fall back to `hp::lightbar-0..3` now that the platform `all_zones` / `zoneN` / `brightness` attributes are gone; the driver applies the 8E9A segment order itself.
  - **Diagnostics:** the system dump lists every `hp::*` / `omen::*` LED with its brightness and `multi_intensity`, and the Debug page checks the LED paths instead of the removed `all_zones` / `lightbar` attributes.

## [2.6.4] - 2026-12-02

### Added
- **Verified HyperX OMEN Gaming Laptop 16-ap1xxx (`8F21`, `#430`) Support:** Added `8F21` (Ryzen 9 8940HX + RTX 5060) to `victus_s_thermal_profile_boards` and `broken_omen_hpc_guid_boards` in `driver/hp-wmi.c` and to `boards.json` (`verified_boards`, dual-fan WMI, MUX, Dynamic Boost, 4-zone RGB, and HX power limit bounds).
- **Simplified Chinese (`简体中文 (ZH)`) localization (`#436`) & 4-language README hub (`#438`):** added `Lang::Zh` / `Language::Zh` locale parsing (`zh`, `zh_CN`, `zh-Hans`, `Chinese`) in `omen-types` and `omen-gui`, full translations in `omen-gui` and `omen-overlay`, **Settings → Appearance & Language** selector entry, fallback mappings in `omen-cli`/`omen-tray`, key-parity tests (contributed by [@Lusty1455](https://github.com/Lusty1455)), and synchronized **English / Türkçe / Español / 简体中文** READMEs.
- **Device-aware Undervolt, Power Limit & TCC slider bounds (`#437`):** populated `pl1_min_w`, `pl1_max_w`, `pl2_min_w`, `pl2_max_w` across all 105 board profiles in `boards.json` and added a single-source-of-truth resolver (`tuning_limits.rs`) combining board profiles, CPU SKU traits, and live `intel-rapl` / `TCC Offset` / `k10temp` telemetry. `PowerService` (`GetPowerProfile`, `SetPowerLimits`) and `UndervoltService` (`GetState`, `SetOffset`, `SetTccOffset`) expose and enforce each device's bounds (including live hardware limit parity), and the Undervolt GUI (`omen-gui/src/undervolt.rs`) dynamically adapts slider ranges, increments, localized range labels, AMD `CO` units, and interactive `PL1 <= PL2` coupling.
- **Battery time remaining:** the daemon now estimates `time_to_empty_min` while discharging and `time_to_full_min` while charging (new fields in `BatteryTelemetry`, `null` when there is no estimate). The estimate uses the power draw averaged over ~30 s, so it does not jump with every 3 s sample, and restarts the average when the charger is plugged in or out; charging counts up to the battery charge limit when one is set. No estimate is given when full, held at the limit, idle (< 0.5 W) or beyond 24 h. Shown in **Monitoring** (new *Time Remaining* row and in the compact battery line, TR/EN/ES), in `omen-cli system battery` and in `omen-cli fetch`. Older daemons simply send no estimate.
- **Keyboard backlight through the standard LED class (`#419`, daemon side):** the daemon now drives the keyboard through `/sys/class/leds` (`led-class-multicolor`) when a driver exposes it: the upstream `hp-wmi` names `hp::kbd_zoned_backlight-{left,center,right,wasd}`, numbered `hp::kbd_zoned_backlight-N` / `hp::kbd_backlight-N` zones, or a single-zone `hp::kbd_backlight`. Each zone's colour goes to its LED's `multi_intensity` (channel order from `multi_index`); `brightness` is set to 0 or the LED's `max_brightness`, because colours are already scaled by the daemon's own brightness. While `hp-omen-extra` still exposes its `zoneN` / `all_zones` attributes those keep priority, so nothing changes with today's drivers; `win_lock` and the lightbar keep using the platform device. The `uleds` stand-in (`omen::kbd_backlight`, `#406`) is no longer registered when a real `hp::kbd_*` LED exists, and `GetState` reports `kbd_led_class`. This replaces a fallback that wrote `zoneN` files inside the LED directory, where they do not exist.
- **Keyboard/lightbar RGB driver migrated to `led-class-multicolor` (`#419`, driver side):** `hp-omen-extra` now registers `hp::kbd_backlight`, `hp::kbd_zoned_backlight-{left,center,right,wasd}`, or numbered 8-zone LEDs (opt-in `zone_count=8`) plus `hp::lightbar-0..3` instead of the legacy `zoneN`/`all_zones`/`lightbar`/`brightness` platform attributes. It also uses a 512-byte WMI input buffer for newer HyperX BIOSes, skips WMI keyboard RGB on known per-key HID boards, and exposes their front lightbar through the correct color table. Writes are coalesced in a 12 ms `delayed_work` into one WMI color-table update, per-board physical order is applied in the driver (including reversed `8EEF`/`8EDD`/`8EEC`), upstream `hp-wmi` owns the keyboard automatically when its `hp::kbd_*` LEDs already exist, and `win_lock` remains on the platform device with groups assigned before registration to avoid the udev race.

### Fixed
- **RGB LED-class integration review fixes (`#419`):** fixed the driver callback/worker race, suspend/resume state invalidation, the 512-byte WMI input buffer requirement for newer HyperX BIOSes, lightbar color-table header handling, LED name-collision rejection, and the deprecated global workqueue usage.
- **0 W CPU PL1/PL2 & 400 MHz Clamp Prevention & Auto-Recovery (`#435`, `#439`):** Hardened `driver/hp-wmi.c` against HP firmware interpreting WMI `0x29` (`HP_POWER_LIMIT_DEFAULT = 0x00`) literally as `0 W` — added DMI exclusions for `8D40`, `8D3F`, `8EDF`, and `8F21` (alongside `8D2F`/`8EDD`/`8EEC`/`8EEF`), stopped sending `0x29 / 0x00` during boot probe and 90 s fan keep-alive, added an automatic Intel `MSR_PKG_POWER_LIMIT` (`0x610`) 0 W collapse detector that restores pre-call MSR limits and latches `disable_pl_default_actualization=1`, and added daemon-side RAPL collapse monitoring (`recover_collapsed_rapl_in` across both MSR and MMIO powercap domains, including startup/reset/profile/AC paths and `SetPowerLimits` live-bound parity + GUI/CLI `FAIL` reporting) in `power.rs`, `power_automation.rs`, `undervolt.rs`, and `omen-cli`. Also updated `8D40` (`OMEN Slim 16-an0xxx`) `boards.json` MUX/4-zone RGB flags and `F.14` BIOS entry.
- **GUI toasts were never shown:** the main window's content was the `adw::ToolbarView` itself, so `debug_center::show_toast` found no `adw::ToastOverlay` and silently dropped every message ("Full system dump copied to clipboard", "Command copied to clipboard", the daemon restart result). The view is now wrapped in an `adw::ToastOverlay` (new `omen-gui/src/toast.rs`, `toast::show(window, msg)` for any page), and the unverified-board banner finds the toolbar inside it.
- **"Backup & Restore" settings group title (EN):** the title is parsed as Pango markup, so the bare `&` made GTK reject it (`Gtk-WARNING … Entity did not end with a semicolon`) and leave the group without a title; it is now escaped as `&amp;` like the other group titles.
- **`omen-cli rgb set-global` always failed, and could turn the keyboard off:** the CLI's default `--direction right` is not a direction the daemon accepts (`ltr` / `rtl`), so the command printed `Response: FAIL` unless `--direction ltr` was given; and `--power` was a plain flag, so leaving it out sent "off". All three options are now optional and keep their current value when left out (`--power [on|off]`, `--brightness 0-100`, `--direction ltr|rtl`, with `right` / `left` accepted as aliases); invalid values are refused by the CLI, and a rejected change is reported as an error instead of `Response: FAIL`. The `fetch` console's `rgb on` / `rgb off` had the same direction bug (reporting success while nothing changed) and now go through the same path, keeping the brightness.
- **RGB `SetGlobal` / `SetLightbarGlobal` brightness range:** values outside 0-100 are now rejected; a negative value used to wrap to a huge number and end up as 100 %. The lightbar speed is clamped before conversion for the same reason.

## [2.6.3] - 2026-12-01

### Added
- **Left-Sidebar Update Notification (`#427`):** Background cached update check (`check_github_updates_cached_async`, 300 s TTL) reveals a quiet notification button in the left sidebar whenever a newer version or upstream commit is available. Clicking navigates directly to **Settings → Updates**, collapses cleanly with the sidebar toggle, preserves localization parity across **TR / EN / ES**, and hides automatically once updated.
- **`setup.sh repair-driver`:** rebuilds and reloads only the kernel driver (same build-first path as `driver/setup.sh install`) and restarts the daemon, without rebuilding the Rust workspace.
- **Feral GameMode trigger (`#410`, opt-in):** while at least one game has GameMode enabled (Steam `gamemoderun %command%`, Lutris, Heroic, …) the daemon applies a configurable power profile and fan mode, and restores the previous ones 3 s after the last game exits. GameMode lives on the user's session bus, which root cannot join, so the daemon runs a small watcher helper as the desktop user (`omen-space-daemon --gamemode-watch`, event-driven, never starts `gamemoded` itself). A matching App Profile keeps priority; settings changed by hand mid-game are kept on restore; off on battery unless allowed. Configure it in **Profile Manager → Feral GameMode** (TR/EN/ES), with `omen-cli power gamemode [status|on|off] [--profile] [--fan] [--on-battery]`, or over D-Bus (`GetGameModeTrigger` / `SetGameModeTrigger` on `org.hp.omen.AppProfiles`).
- **Settings backup & restore (`#420`, `#421`):** export every setting to one JSON file and import it again after a reinstall or on another laptop — **Settings → Backup & Restore** (TR/EN/ES), `omen-cli system export-settings [FILE]` / `import-settings FILE [--no-tuning] [--no-user]`, or D-Bus `ExportSettings` / `ImportSettings` on the new `org.hp.omen.Settings` interface. Covers power, fans, RGB, battery care and keyboard fixes, App Profiles, the GameMode trigger, undervolt/RyzenAdj, plus the user's GUI preferences and fan/keyboard presets. Each section is validated against the daemon's own config type before anything is written (a malformed file would otherwise load as defaults); **CPU tuning (undervolt, TCC offset, power limits, RyzenAdj) is only restored on the same board and CPU**; GPU MUX mode and power-limit baselines are never exported. The current settings are saved to `/var/lib/omen-space-daemon/settings-before-import.json` first, files are written atomically, and the daemon restarts itself to apply them (systemd; other init systems are told to restart it).
- **Updater "Repair" button (`#405`):** the Updater's *DKMS Kernel Driver* row shows a **Repair** button when `hp_wmi`/`hp_omen_extra` are not loaded. It runs `setup.sh repair-driver` through `pkexec` — the same privilege path the Updater already uses for `setup.sh update` — and shows the result inline (TR/EN/ES).
- **Verified OMEN 17-ck0xxx (`88F7`, `#416`) & Victus 15-fb2xxx (`8C2F`, `#412`) Board Support:** Added `88F7` to `boards.json` (`verified_boards`, dual-fan WMI, MUX, 4-zone RGB, undervolt/power limits) and added `8C2F` Dynamic Boost, fan table, and `0xFF` auto-handoff support in `driver/hp-wmi.c` and `boards.json` (contributed by [@NotPittan](https://github.com/NotPittan)).

### Changed
- **Dependency Upgrades (`#422`–`#426`):** Upgraded `tokio` to `1.54.1` (migrated `AsyncFd::new` → `AsyncFd::register`), `ksni` to `0.3.8` (async `TrayMethods::spawn` + `handle.update(...).await` in `omen-tray`), `comfy-table` to `8.0.1`, `serde_json` to `1.0.154`, and `libc` to `0.2.191`.

### Fixed
- **`8EDD` / HyperX OMEN `0W` PL1/PL2 Collapse & Linux 6.14+ `platform-profile` Directory Error (`#415`, `#428`):** Excluded `8EDD`, `8EEC`, and `8EEF` (alongside `8D2F`) from `HPWMI_SET_POWER_LIMITS_QUERY` (`0x29`/`0x00`) default resets in `driver/hp-wmi.c`, and switched `power.rs` sysfs existence checks (`RealSysfsIo::exists`, `platform_profile_candidates`, `acpi_is_healthy_at`) to `path.is_file()` so Linux 6.14+ directory nodes like `/sys/devices/platform/hp-wmi/platform-profile/` are skipped cleanly instead of failing with `os error 21: Is a directory`.
- **`8D88` ~18 s GUI Startup Latency (`#403`, `#428`):** Cached `hp_wmi_charge_mode_supported()` once for the daemon's lifetime via `OnceLock<bool>` (`battery_limit.rs`), offloaded `get_diagnostics` and `get_hardware_specs` blocking sysfs reads onto `tokio::task::spawn_blocking` (`sysmon/interface.rs`), and added a 30 s `SPECS_CACHE` in `omen-gui` (`daemon_client.rs`).
- **AMD Discrete GPU Monitoring, D3cold Guard & Idle Labels (`#404`, `#409`, `#428`):** Preferred discrete `amdgpu` (`boot_vga == 0`, PCI class `0x0380`/`0x0302`) over integrated Radeon graphics in `sensors.rs` (`hwmon` + `lspci` `Display controller` / `Radeon RX` ranking), guarded `amdgpu` temp/power reads against waking `runtime_status == "suspended"` dGPUs in `stats.rs`, and displayed idle state instead of `"Not sampled"` for unused dGPUs (contributed by [@ktarxhun](https://github.com/ktarxhun)).
- **RGB Reactive Retry, Primax `hw_effects` Release & Ripple / Starlight / Raindrop Patterns (`#364`, `#385`, `#411`, `#428`):** Cleared cached frames on failed HID writes in `rgb/mod.rs` so `Reactive` retries cleanly instead of parking stuck lit, released Primax per-key mode (`0x09 0x00 0x01 0x00`) once when switching `hw_effects` on, widened/smoothed `Ripple` (`thickness = 1.85`), and replaced linear progressions in `Starlight` & `Raindrop` with `splitmix64` per-key / per-column hash scatter (`rgb/effects.rs`).
- **Profile switches no longer bounce back while GameMode is active:** GameMode pins the CPU governor to `performance`, so `intel_pstate`/`amd-pstate` reject any other EPP and power-profiles-daemon cannot switch away from performance. PPD then re-announced its stale profile and the system power sync adopted it, undoing switches to Balanced/Eco made mid-game. While GameMode holds the governor the daemon now syncs only `performance` to PPD, ignores PPD's announcements, and syncs the current profile once GameMode releases the governor.
- **App Profiles now apply their fan mode and the "Eco" profile:** the GUI's *Add Profile* dialog stores display labels (`Eco`/`Balanced`/`Performance`, `Auto`/`Max`/`Custom`), but the fan switcher only accepts lowercase modes, so an App Profile's fan mode was always rejected, and `Eco` is not a profile name the power switcher knows, so it fell back to **Balanced**. Values are now translated when a profile is applied (`Eco` → `power-saver`, fan modes lowercased); saved profiles keep their labels, and a value that still fails to apply is logged as a warning instead of being ignored silently.
- **`omen-cli fetch` no longer shows a fake "TGP: 0W":** the value came from the `gpu_w` power-config field, which no code path ever writes, so it read 0 W on every machine. `GetPowerState` now also reports the live NVIDIA **cTGP** (`gpu_tgp`) and **Dynamic Boost / PPAB** (`gpu_ppab`) states read from hp-wmi (`null` where the board does not expose them), and `fetch` prints `cTGP: On|Off | Boost: On|Off`, omitting the segment on boards without those attributes. `gpu_w` stays in the JSON for compatibility.
- **Updates no longer leave the system without a kernel driver:** `setup.sh install|update` now refuse to run while a kernel upgrade is pending a reboot (running kernel's module tree gone), before anything is changed. Previously `do_update` removed every `hp-omen-extra` DKMS version — including the one the package manager's DKMS hook had just built for the new kernel — and then `driver/setup.sh` aborted, so the next boot had no RGB/hp-omen-extra.
- **Driver install is now build-first:** `driver/setup.sh install` test-builds the module against the running kernel in a temporary directory (`preflight_build`) and only removes the previously installed driver once that succeeds. Old-version cleanup moved here from `do_update`; superseded `/usr/src/hp-omen-extra-*` trees are removed too.
- **No more root-owned files in the user's checkout:** `setup.sh` hands any root-owned files (from `git pull`, `cargo build`) back to the checkout's owner on exit, so the user's own `git`/`cargo` keep working after a GUI update.
- **Keyboard backlight in desktop power managers (KDE Plasma / GNOME via UPower):** the daemon's existing `uleds` integration (`omen::kbd_backlight`) never activated because nothing loaded the `uleds` kernel module. The daemon now runs `modprobe uleds` when `/dev/uleds` is missing, publishes the real brightness right after registering (a fresh uleds LED reports 0, which desktops could "restore" and switch the keyboard off), and mirrors GUI/CLI/tray brightness changes to the LED so the desktop slider and OSD stay in sync. Turning the backlight off from the desktop now keeps the stored brightness, so turning it back on restores the previous level.
- **Battery "Hold Limit While Powered Off" on firmware that rejects `hold`:** some models (verified: OMEN 15-ek0xxx / `878A`) accept WMI `0x2B` `auto`/`inhibit` but reject `hold` (`0x0300`, WMI error `0x35`), so every daemon stop logged `hold failed: Input/output error` and left the EC in the running-only `inhibit` state. On shutdown the limiter now falls back to `auto` when `hold` is rejected but `auto` is accepted, records that `hold` is unsupported (`/var/lib/omen-space-daemon/battery_hold_unsupported`) so later shutdowns skip it silently, and reports `off_hold_supported` in `GetBatteryLimitState`. The GUI greys out the switch with an explanation (TR/EN/ES) and `omen-cli` shows `off_hold=unsupported`.

---

## [2.6.2] - 2026-11-27

### Added
- **Performance Page Power Sync Controls (`#398`):** Added **Sync with System Power Management** (`SetSystemPowerSync`, `omen-cli power system-sync on|off`, two-way PPD/`system76-power` toggle that automatically hides its switch and displays an active `TLP` / `auto-cpufreq` badge notice when detected via fast-path + 10 s cache) and moved **Sync with Battery Status** directly onto the **Performance** page (`performance_control.rs`, removed duplicate Settings row), making automatic battery Eco switching opt-in (`ac_auto_switch = false` by default).
- **Verified Victus 15-fb2xxx (`8D07`) Support (`#399`, `#402`):** Added board `8D07` to `driver/hp-wmi.c` (`victus_s_thermal_profile_boards`, `broken_omen_hpc_guid_boards`, and best-effort GPU cTGP/PPAB update on AMD iGPU builds) and `boards.json` (`verified_boards`, dual-fan WMI, single-zone backlight).

### Changed
- **Hardware-Native `LampArray` Grid Effect Rendering (`#401`):** Precomputed physical `(row, col, key_x, key_y)` grids from `GetLampMap` (`build_lamp_grid`, `render_effect_slice`) so animated/interactive effects drive every physical lamp (fixing missing columns on OMEN MAX 16 `8D88`'s 6×20 layout) with zero heap allocations and zero new locks, while keeping `slot_for_lamp` for static 104-key presets.

### Fixed
- **Firmware `"custom"` Profile Readback (`#400`):** Merged PR `#400` by [@Dmitriy-Romanov](https://github.com/Dmitriy-Romanov) mapping `"custom"` platform_profile readbacks to `"balanced"` instead of `"performance"`.
- **104-Slot `KEY_COORDS` Column Quantization Holes (`#401`):** Evenly mapped `KEY_COORDS` `x` coordinates across all 20 columns `0..=19` (`slot_x_to_col`), eliminating dead columns `[15, 17, 19]`.
- **Primax McuSDK2 (`0461:4F03`) Effect Latch, Wakeup & Dropdown Sync (`#364`):** Fixed `plan_primax_packets` to emit all 9 ordered pages ending with `0x07` chunk 2 on changed frames while emitting 0 packets on idle frames, switched `evdev_monitor::record_key_press` to `Notify::notify_one()`, and synced `effects_dropdown` to `per_key_custom` (matching GUI `breathing`/`blinking` floors) when painting keys or zones.

---

## [2.6.1] - 2026-11-27

### Added
- **Configurable AC / Battery Profile Automation (`#398`):** Added `ac_auto_switch` setting (`PowerConfig`, `SetAcAutoSwitch` D-Bus method, `omen-cli power auto-switch on|off`, and **Auto-Switch Profile on AC / Battery** `SwitchRow` in GUI Settings with EN/TR/ES translations) plus simulation tests covering both enabled (save & restore `pre_battery_profile`) and disabled (preserve manual profile on unplug and refresh AC hardware state on reconnect) modes.
- **RGB & GUI Resource Benchmarks:** Added automated `--release` resource verification (`resource_streaming_cpu_time_stays_under_strict_budget`, `resource_idle_and_inactive_reactive_consume_zero_background_writes`, `resource_set_gui_frame_reuses_scratch_buffers_with_zero_reallocations`, and `resource_preview_phase_and_color_math_stays_microsecond_fast`).

### Changed
- **Smooth, Zero-Allocation Daemon RGB Pipeline (Zero New Locks):**
  - Merged keyboard and lightbar streaming into a single-writer `rgb_engine_loop` (`rgb/mod.rs`) using `tokio::sync::Notify` zero-CPU idle parking (including `reactive`/`ripple` with no active keys), wall-clock `dt` pacing (`advance_anim_step`), Copy snapshot metadata (`CompactStr24`), debounced 400 ms config writes, and lock-free `AtomicU64` GUI `set_mode_sync` coalescing (`daemon_client.rs`).
  - Added stack-allocated `render_per_key_rgb(...) -> [(u8, u8, u8); 104]` and continuous sub-step interpolation for `chase`, `sparkle`, `starlight`, and `raindrop` (`rgb/effects.rs`).
  - Precomputed `LampArrayBackend::slot_for_lamp` at probe time, added zero-reallocation `diff_frame_reports_into` + `set_gui_frame` (`rgb/lamparray.rs`), batched `O_NONBLOCK` Darfon/Primax/HP HID writes (`rgb/hid_per_key.rs`), and added single-write `write_zones_rgb` & `write_lightbar_zones_rgb` (`rgb/hardware.rs`).
- **Smooth 40 FPS GUI RGB Studio Preview (`keyboard.rs`, `helpers.rs`):** Precomputed `KeyGeom::zone`, maintained flat `parsed_rgb` cache, cached Cairo glyph extents per layout, hoisted frame borrows, prevented phase jumps during speed slider drags (`advance_anim_phase`), skipped occluded/suspended draws, and capped preview ticks at 40 FPS.

### Fixed
- **Sluggish Performance After Unplugging & Replugging AC Adapter (`#398`):**
  - `driver/hp-wmi.c`: Restored Victus-S default `PL1/PL2` limits on AC attach and EC profile switches for both `Balanced` and `Performance` profiles (previously only triggered for `Performance`, leaving `Balanced` laptops battery-clamped after Eco auto-switch until reboot).
  - `src/omen-space-daemon/src/power.rs` & `power_automation.rs`: Restored CPU `energy_performance_preference` (EPP) out of `power`, unclamped RAPL limits below boot baseline after a 600 ms AC attach settle delay, added `power-profiles-daemon` `performance -> balanced` fallback when PPD lacks a `performance` profile, and switched AC adapter detection to `sysmon::battery::probe_ac_online`.

---

## [2.6.0] - 2026-11-27

### Added
- **Saved Per-Key RGB Colour Presets (`#397`):** Merged and hardened PR #397 by [@Dmitriy-Romanov](https://github.com/Dmitriy-Romanov) (`src/omen-gui/src/keyboardrgb/presets.rs` + `keyboard.rs`), allowing users to save, load, overwrite, and delete named 104-key layouts in `~/.config/omenspace/key_presets.json` with `Custom` dirty-edit tracking, exiting `Off` or active software animations cleanly on load, WeakRef timer lifecycle safety, and unit tests.
- **Instant Fan Dust Cleaning Stop Override (`#364`, `#385`):** Added `CancelFanCleaning` (`fan_cleaning.rs`, `platform.rs`, `omen-types`, `omen-gui` Diagnostics modal **Stop & Restore Auto** button) so users can interrupt the high-airflow cleaning cycle immediately and restore their prior fan mode.
- **Native EC `Auto` Delegation Capability (`prefer_ec_auto_fan`, `#395`):** Added `prefer_ec_auto_fan` in `capabilities.rs` / `boards.json` (enabled on OMEN 16-wf1xxx `8C76`, `8C77`, and `8C78`) so `Auto` fan mode delegates cleanly to firmware (`pwm1_enable = 2`) without tripping `WMI 0x2E` thermal-guard latches under sustained load.

### Fixed
- **Power Profile Sysfs Readback Verification & UMA Error Handling (`#396`):** Refactored `PowerService` (`power.rs`) with `PowerSysfsPaths`/`PowerSysfsIo` (`MockSysfsIo` hardware simulations), excluded non-HP providers (`amd-pmf`) from `/sys/class/platform-profile`, added sysfs readback verification + UMA (`gpu_mux_mode=3`) BIOS diagnostic errors instead of returning `"OK"`, changed `SetPowerProfile` to return `zbus::fdo::Result<String>`, exposed `last_error` in `GetPowerProfile`, and updated `omen-gui`, `omen-tray`, `omen-overlay`, and `omen-cli` to surface failures and revert UI state to hardware reality.
- **1-Second Mode Oscillation & `8C77` Max-Fan Latch (`#395`):**
  - Added `apply_lock`, `ppd_suppress_until` echo suppression, and `set_profile_from_ppd` (`power.rs`, `power_automation.rs`) so `net.hadess.PowerProfiles` `ActiveProfile` signals never bounce `Balanced <-> Performance` indefinitely.
  - Stopped `fan/hwmon.rs` from rewriting `/sys/firmware/acpi/platform_profile` or spamming `pwm1_enable = 2` on 1 Hz idle `0%` ticks, and changed `Max` mode entry in `fan/mod.rs` to write `pwm1_enable = 0` directly without poisoning `pwm1 = 255` first.
  - Updated `driver/hp-wmi.c`: restricted 90s `PWM_MODE_AUTO` `WMI 0x10` keepalives strictly to `PLATFORM_PROFILE_PERFORMANCE`, and added a safe low step-down `HPWMI_VICTUS_S_FAN_SPEED_SET_QUERY` (`max(min_rpm, 12)`) in `hp_wmi_fan_speed_reset()` when leaving `PWM_MODE_MAX`.
- **Primax `0461:4F03` Reactive & Ripple RGB Latency (`#385`):** Added immediate `evdev` keypress wakeup (`EvdevMonitor::wakeup` + `tokio::select!` in `rgb/mod.rs`), single-open HID batching + dirty-page packet diffing in `rgb/hid_per_key.rs` (reducing frames from 10 hidraw opens/transfers down to 1–3 changed pages), and `speed`-scaled fade/wavefront timing in `rgb/effects.rs`.
- **Single-Zone `omen-rgb-keyboard` Clamping (`#369`):** Fixed `max_zones_for_caps` in `rgb/hardware.rs` so boards with `rgb_zone_count = 1` (e.g. `8DCF`) clamp to 1 zone even when using the canonical `omen-rgb-keyboard` sysfs driver.

---

## [2.5.4] - 2026-11-26

### Fixed
- **GitHub Update Check Timeout (`Could not verify the upstream commit`):** Replaced the single-commit `/commits/main` endpoint (which embeds full file diffs — ~923 KB on `v2.5.3` — causing `curl --max-time 15` timeouts in both `omen-gui` and `omen-space-daemon`) with the lightweight `/commits?sha=main&per_page=30` list endpoint (`~3 KB`), added `--compressed` to `curl` fetches, computed local `commits_ahead` / changelog entries via `omen_types::parse_commits_list_ahead` with `?per_page=1` compare fallback, and prevented non-fatal compare errors or unknown local SHAs from hiding a newer semver release.

---

## [2.5.3] - 2026-11-26

### Added
- **Turkish Q (`TR-Q`) Keyboard Keycap Layout:** Added `TR-Q` alongside `EN` and `DE` in the RGB Studio keycap layout dropdown (`KeyboardLayout` in `keyboardrgb/helpers.rs` & `keyboard.rs`), persisted cleanly in `~/.config/omenspace/settings.json` without affecting HID usage mapping.
- **Authoritative Primax `0xFF13` McuSDK2 Key-to-LED Matrix (`#385`):** Added exact hardware key-to-LED slot maps in `rgb/primax_map.rs` (`Ralph` 167-slot map for `0461:4F03`/`4E9B`/`4F11`/`4F1E`/`4ECB` and `Cybug` 168-slot map for `0461:4E9A`) with strict null-slot zeroing, non-blocking hidraw report draining, and corrected `evdev` navigation key coordinates in `rgb/key_layout.rs`.
- **Automated Translation Parity & CI Formatting Gates:** Added a unit test enforcing 100% key-set parity across `en`, `tr`, and `es` GUI translations (fixing missing Spanish strings and two untranslated English labels), and added `cargo fmt --all -- --check` to GitHub Actions CI.

### Fixed
- **RGB Solid Color, Custom Wave, Effect Timing & Toggle Sync (`#385`):**
  - Eliminated right-side `#00FFAA` Zone 4 bleed in Per-Key `Static` mode by applying `colors[0]` uniformly across all 104 key slots.
  - Fixed `Wave (Custom Colors)` rendering static when primary and secondary colors match (added shaded trough modulation in both daemon `effects.rs` and GUI preview), and tuned `Breathing`, `Blinking`, `Marquee`, and `Ripple` animations.
  - Synced the `Off / Key / Zone / All` toggle bar when initializing from `power = false` or selecting effects/colors from `Off`, and yielded cleanly to native keyboard `Fn` lighting presets when `Hardware Effects` is enabled on Primax `0xFF13` boards.
- **Fan Dust Cleaning & `leave_max_boost` Recovery (`#385`, `#364`):** Added `refresh_active_platform_profile()` (`WMI 0x1A` refresh) inside `leave_max_boost`, immediately wrote a safe initial duty when transitioning from `max` to manual/curve modes, and seeded `PWM_MODE_MAX -> PWM_MODE_MANUAL` target RPMs from `priv->min_rpm * 100` in `driver/hp-wmi.c`.

### Changed
- **Workspace Unification & Dead-Code Cleanup:** Consolidated D-Bus proxies, `is_newer_semver`, and locale detection in `omen-types` (fixing stale `omen-cli` proxy method names); modularized `i18n/`, `monitoring/`, `updater/`, and `fan/protection.rs`; removed unused legacy assets (`omen_laptop.png`, `victus_laptop.png`, `custom.svg`), empty `omen-gui/src/lib.rs`, unused Cargo dependencies, legacy CSS selectors, and all `#[allow(dead_code)]` items.

---

## [2.5.2] - 2026-11-26

### Fixed
- **Settings Heartbeat GUI Crash (`#395`):** Fixed `settings.rs` invoking blocking `ping_daemon_sync()` from inside a Tokio worker thread (`Cannot start a runtime from within a runtime` abort every ~20–30s after opening Settings while `omen-tray` stayed running) by adding `ping_daemon_async()`, and hardened `daemon_client::block_with_timeout()` to offload cleanly whenever an active Tokio context is present on the calling thread.
- **Board `8C77` EC Max-Fan Latch, Temperature Sensor Selection & Thermal-Protection Restore (`#395`):**
  - Switched fan monitor temperature sampling (`fan/mod.rs` / `curves.rs`) to prefer real CPU package `temp1_input` sensors (`coretemp`, `k10temp`, `zenpower`) instead of transient per-core HX junction or noisy ACPI/PCH/DIMM nodes.
  - Added automatic EC max-fan latch recovery (`should_recover_ec_max_latch` + `handle_ec_override_recovery`): when actual fan speed remains >=90% max well after cooling down (<80°C) despite <=75% commanded duty, the daemon refreshes the active `platform_profile` (`WMI 0x1A`) and pulses `pwm1_enable` to release firmware VRM/chassis guard latches without user intervention.
  - Updated `set_thermal_protection(false)` to immediately restore `pre_protection_mode` if Thermal Protection was actively forcing Max Fan.
  - Moved `8C76`/`8C77`/`8C78` in `driver/hp-wmi.c` to `omen_v1_unknown_ec_thermal_params` (avoiding invalid EC `0x59` `'0'` board-revision readback) and extended `hp_wmi_hwmon_keep_alive_handler()` to refresh `platform_profile_victus_s_set_ec()` in `PWM_MODE_MANUAL` as well as `PWM_MODE_AUTO`.

---

## [2.5.1] - 2026-11-26

### Added
- **Hardware Support & Verified Boards (`#394`, `#358`):** Added full support and `boards.json` capability entries for **HyperX OMEN Gaming Laptop 15-ga0xxx (`8EDF`)** (via `victus_s_thermal_profile_boards`, `broken_omen_hpc_guid_boards`, and `no_wmi_rgb_boards` / `disable_wmi_rgb`) and promoted both **`8EDF`** and **OMEN MAX 16-ah0xxx (`8D42`)** to `verified_boards`.
- **Sonix/Microdia USB Diagnostic Detection (`#394`):** Expanded `sysmon` `lsusb` filtering to include `0c45` / `microdia` / `sonix` keyboard backlight controllers, and improved `setup.sh` error diagnostics for OpenRC systems (`#361`).

### Changed
- **Modular Daemon & GUI Refactoring:** Split `fan/mod.rs` into `fan/{mod.rs,curves.rs,hwmon.rs}` and `rgb/mod.rs` into `rgb/{mod.rs,hardware.rs,lamparray.rs,hid_per_key.rs,effects.rs,key_layout.rs}`, unified per-app & power automation loops (`game_automation.rs`, `power.rs`, `power_automation.rs`, `main.rs`) around canonical `/etc/omen-space/app_profiles.json` with legacy fallback, and streamlined `omen-gui/src/daemon_client.rs` with localized TR/EN/ES D-Bus error messages.
- **Balanced `Auto` Fan Curve Tuning (`#395`):** Refined Balanced `default_auto_step_curve()` to ramp smoothly (`88°C -> 88%`, `93°C -> 100%`) instead of pegging fans at 100% under sub-90°C load.

### Fixed
- **Max-Fan Latch & Raw EC Write Safety (`#395`, `#364`):** Added `hp_wmi_fan_speed_max_reset()` on `PWM_MODE_MAX -> PWM_MODE_MANUAL` transitions in `driver/hp-wmi.c`, avoided latching `pwm1_enable = 0` during manual/curve 100% duty (`pwm1_enable = 1, pwm1 = 255`), transitioned `0 -> 2` (`PWM_MODE_AUTO`) cleanly when leaving `Max` / Fan Dust Cleaning, restricted raw `ec_sys` writes strictly to legacy EC-fallback boards (`8E35`, `8A43`, `8A42`), and deduplicated `No HP hwmon device found` log spam.
- **Board `8EDF` Thermal Profile & Keyboard Backlight (`#394`):** Fixed `victus_s_gpu_thermal_profile_set` uninitialized status variable and tolerated positive WMI unsupported return codes (`0x05`) to eliminate `-22` setup failures on `8EDF`; guarded `no_wmi_rgb_boards` (`-ENODEV` in `hp-omen-extra.c`), removed `HPWMI_COLOR_*` fallback from `lightbar_show`/`lightbar_store`, and downgraded `0x02`/`0x03`/`0x05` probe codes to `pr_debug` so `hp_omen_extra` no longer turns off USB keyboard backlights.
- **Primax `0xFF13` & 4-Zone / LampArray RGB Fixes (`#385`, `#393`, `#358`):** Streamed software animation frames for `marquee`, `reactive`, `ripple`, `wave`, and `blinking` when `hw_effects` is set; implemented `Marquee` and `Blinking` engines; mapped all 104 slots + evdev keycodes to `(x, y)` coordinates and accepted composite USB keyboards for `Reactive`/`Ripple`; synced `config.colors` in `PerKey`/`All` mode to eliminate stale `#00FFAA` Zone 4 tinting; fixed `8A17` 4-zone boundaries & numpad key disambiguation in GUI RGB Studio; and extended OMEN MAX 16 120-lamp overrides to `8D42`, `8D87`, `8D88`, `8E9A`, and `8E9F`.
- **MUX Sysfs Readback Fallback (`#369`):** Added `write_mux_sysfs_with_fallback` in `mux.rs` to fall back cleanly to `graphics_mode` when `gpu_mux_mode` readback does not reflect the target state.

---

## [2.5.0] - 2026-11-25

### Added
- **Bespoke Performance & Fan Icon Set:** Added custom, crisp dual-tone SVG icons for every mode and control (`eco.svg`, `balanced.svg`, `performance.svg`, `fan_auto.svg`, `fan_max.svg`, `fan_custom.svg`, `fan_quiet.svg`, `fan_preset.svg`, `fan_ec.svg`, `fan_add_preset.svg`), with workspace-first dev resolution in `asset_resolver.rs` while preserving packaged `/usr/share/omen-space/assets` paths.
- **One-Click `+ New Preset` Action:** Added a dedicated **New Preset** button in the **Fan Control** header that opens the custom fan curve editor and focuses the preset name input immediately.
- **Interactive System Monitor Metric Switcher:** Added a **Power / Temp / Load** segmented toggle on the System Monitor page that switches both CPU and GPU 60-second live Cairo charts simultaneously while recording all three histories continuously.

### Changed
- **Redesigned Performance Landing & Pinned Telemetry Dock:** Replaced the three floating boxed telemetry cards with a full-width, boxless **CPU | GPU | Device Status** telemetry dock pinned flush to the bottom of the page; refreshed the Performance header with a concise hardware identity line, equal-height sculpted mode cards, a 4-column edge-aligned fan control row, and a full-width theme-adaptive custom fan curve editor.
- **Redesigned System Monitor Page:** Replaced the legacy 8-card grid with a live top summary strip (**System Power · Power Profile · Fan Mode**), unified CPU & GPU telemetry panels with theme-adaptive Cairo area charts, split **Memory & Storage** + **Battery & Power** panels, and a compact hardware/firmware footer (`OS`, `BIOS`, `EC`, `NVIDIA`).
- **Redesigned GNOME Quick Control Overlay & Cross-Device Hotkeys:** Rebuilt `omen-overlay` around native Libadwaita surfaces, keycap shortcut hints, and a live telemetry strip, with expanded cross-device evdev hotkey support.

### Fixed
- **RGB Studio Color Hydration:** Hydrated the interactive keyboard preview and color swatch directly from the current daemon state on startup with zero extra overhead.
- **Bogus Chassis Sensor Filtering & Settings Focus:** Filtered invalid `< 15°C` dummy ACPI chassis readings from the System Monitor summary strip, fixed fan subtitle truncation on wide cards, and preserved Settings selection focus across runtime language changes.

---

## [2.4.3] - 2026-11-24

### Added
- **Unified Settings Hub:** Consolidated **Update Center** and **Debug Center** as segmented sub-tabs (**General | Updates | Diagnostics**) inside **Settings**, reducing the sidebar to 6 core hardware tabs plus 1 pinned Settings item with lazy sub-tab initialization.
- **Repository Governance & Quality Tooling:** Added `SECURITY.md`, `CHANGELOG.md`, `.github/dependabot.yml`, structured GitHub Issue/PR templates, least-privilege CI `permissions`, strict `-D warnings` Clippy enforcement in CI, and modernized developer documentation under `docs/`.

### Changed
- **Streamlined Graphics Switcher (MUX & PRIME):** Redesigned `mux.rs` around a compact status pill in the header, compact mode cards aligned with the Performance page, and a single unified **Hardware & Display** group combining GPU/driver info, connected display routing, passive D3cold status, and copyable PRIME Offload launch options.
- **Codebase & Asset Cleanup:** Removed unused crate dependencies (`clap` in `omen-overlay`, `lazy_static` in `omen-space-daemon`, `glib` in `omen-tray`), dead code, unused legacy assets, and resolved all remaining workspace Clippy warnings cleanly.

---

## [2.4.2] - 2026-11-24

### Added
- **HP WMI Battery Charge Limiter (`0x2B` GBCC/SBCC):** Imported kernel `hp-wmi` `battery_charge_mode` support and daemon hysteresis limiter (`stop` / `start` thresholds, shutdown `hold` mode, and one-time full-charge bypass), supporting both firmware WMI and native `charge_control_end_threshold`.
- **Hardware-Gated GPU MUX & Advanced Optimus (`gpu_mux_supported_modes`):** Exposed real BIOS MUX mode capabilities from `hp-wmi`, gated unsupported Advanced Optimus options across GUI, Tray, and daemon (`SetGpuMode`), and exposed connected displays and passive NVIDIA dGPU `D3cold` runtime status.
- **Primax `0xFF13` Per-Key RGB Backend:** Added McuSDK2 HID lighting support for Primax per-key keyboards (`0461:4F03`, `4E9A`, `4E9B`, `4F11`, `4F1E`, `4ECB`, #385).

### Changed
- **Unified Power & Battery Page:** Moved Battery Care controls from Settings to the top of the renamed **Power & Battery** page above voltage offsets, RAPL `PL1`/`PL2`, and TCC controls.

### Fixed
- **Shift+F2 / Quick Overlay Deadlock on Wayland/X11:** Converted `omen_types::is_unix_socket_alive` to non-blocking `SOCK_NONBLOCK | SOCK_CLOEXEC` probing to avoid KDE Wayland `/tmp/.X11-unix/X1` connection stalls, preferred `:0` over `:1`, and added 250 ms hotkey debounce.

---

## [2.4.1] - 2026-11-24

### Changed
- **UI Consistency & Full TR/EN/ES Localization:** Unified CSS surface/badge tokens and tabular numerals (`tnum`), standardized `adw::Clamp` layouts across all pages, completed TR/EN/ES translations for Debug Center and RGB Studio, and aligned Quick HUD styling with the dark slate theme.

---

## [2.4.0] - 2026-11-24

### Added
- **Configurable Quick HUD Hotkey:** Rebind the global Quick HUD shortcut directly in **Settings → Quick HUD Hotkey** using physical evdev keycodes with live daemon reload (no restart required).
- **Independent CPU & GPU Custom Fan Curves:** Separate CPU and GPU curves persisted and applied independently via `fan1_target` / `fan2_target`.
- **RGB Studio & LampArray Upgrades:** Support for Darfon `0d62:30bf` (`8E9A`), physical lamp calibration, EN/DE layout toggle, and low-CPU sysfs `cycle` animations (#376, #378, #379).
- **Native OpenRC & Verified Boards:** Added native OpenRC service support (#364), Secure Boot `.ko.xz` signing improvements (#380), Debug Center clipboard full dump fix, and verified boards **8E9A**, **8E9F**, **8D2D**, **8912**, **8DCF**, **8D42**, **88F4**.

### Changed
- **~33% Faster GUI Startup:** Secondary pages built lazily on first selection (#384, #386).
- **Thermal Protection Debounce:** Requires 3 consecutive 1-second samples above critical threshold to avoid turbo-spike false triggers (#371).
