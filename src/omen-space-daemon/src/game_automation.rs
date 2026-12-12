use crate::fan::FanService;
use crate::gamemode::{self, GameModeConfig, WatchEvent};
use crate::notifier::DesktopNotifier;
use crate::power::PowerService;
use log::{error, info, warn};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use tokio::io::AsyncBufReadExt;
use tokio::sync::{Mutex, Notify};
use tokio::time::{sleep, Duration, Instant};

const APP_PROFILES_PATH: &str = "/etc/omen-space/app_profiles.json";
const LEGACY_APP_PROFILES_PATH: &str = "/etc/omenspace/app_profiles.json";
const PROFILE_SWITCH_COOLDOWN: Duration = Duration::from_secs(30);
/// How long `ClientCount` must stay at 0 before restoring, so a game that
/// unregisters and re-registers (launcher -> game, Proton re-exec) does not
/// bounce the profile.
const GAMEMODE_OFF_GRACE: Duration = Duration::from_secs(3);

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AppProfile {
    pub process_name: String,
    pub power_profile: String,
    pub fan_mode: String,
}

#[derive(Clone)]
pub struct GameAutomationService {
    game_profiles: Arc<Mutex<HashMap<String, AppProfile>>>,
    active_game: Arc<Mutex<Option<String>>>,
    pre_app_state: Arc<Mutex<Option<(String, String)>>>,
    last_profile_switch: Arc<Mutex<Option<std::time::Instant>>>,
    /// `(power, fan)` read back right after automation applied its target, so a
    /// restore can tell whether the user changed something manually meanwhile.
    applied_state: Arc<Mutex<Option<(String, String)>>>,
    gamemode_cfg: Arc<Mutex<GameModeConfig>>,
    /// At least one game currently holds Feral GameMode (after the off-grace).
    gamemode_active: Arc<Mutex<bool>>,
    gamemode_status: Arc<Mutex<GameModeStatus>>,
    gamemode_wakeup: Arc<Notify>,
    power_service: PowerService,
    fan_service: FanService,
}

#[derive(Clone, Debug)]
struct GameModeStatus {
    /// `disabled` | `starting` | `no_session` | `not_installed` | `watching` | `error`
    watcher: &'static str,
    client_count: u32,
}

/// What to restore for `(power, fan)` when automation ends. A component is `None`
/// when its current value no longer matches what automation applied, i.e. the
/// user (or another automation) changed it meanwhile: keep their choice.
pub(crate) fn restore_plan(
    prev: &(String, String),
    applied: Option<&(String, String)>,
    current: &(String, String),
) -> (Option<String>, Option<String>) {
    match applied {
        None => (Some(prev.0.clone()), Some(prev.1.clone())),
        Some(a) => (
            (current.0 == a.0).then(|| prev.0.clone()),
            (current.1 == a.1).then(|| prev.1.clone()),
        ),
    }
}

/// Settings backup: parse an imported `app_profiles.json` section (a list of
/// profiles). Names must be non-empty and unique, as the daemon keys them by name.
pub(crate) fn validate_backup_section(
    value: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let profiles: Vec<AppProfile> = serde_json::from_value(value).map_err(|e| e.to_string())?;
    let mut seen = std::collections::HashSet::new();
    for p in &profiles {
        let name = p.process_name.trim();
        if name.is_empty() {
            return Err("an App Profile has an empty process name".to_string());
        }
        if !seen.insert(name.to_string()) {
            return Err(format!("duplicate App Profile '{}'", name));
        }
    }
    serde_json::to_value(profiles).map_err(|e| e.to_string())
}

pub(crate) fn load_profiles_from_paths(
    primary: &Path,
    legacy: &Path,
) -> HashMap<String, AppProfile> {
    for path in [primary, legacy] {
        if let Ok(content) = fs::read_to_string(path) {
            if let Ok(profiles) = serde_json::from_str::<Vec<AppProfile>>(&content) {
                let mut map = HashMap::new();
                for p in profiles {
                    map.insert(p.process_name.to_lowercase(), p);
                }
                return map;
            }
        }
    }
    HashMap::new()
}

pub(crate) fn match_running_profile(
    running_procs: &[String],
    profiles: &HashMap<String, AppProfile>,
) -> Option<AppProfile> {
    for (proc_name, profile) in profiles {
        let needle = proc_name.trim().to_lowercase();
        if !needle.is_empty() && running_procs.iter().any(|p| p.contains(&needle)) {
            return Some(profile.clone());
        }
    }
    None
}

/// Map an App Profile's stored values to what the switchers accept.
///
/// The GUI's "Add Profile" dialog stores display labels (`Eco` / `Balanced` /
/// `Performance`, `Auto` / `Max` / `Custom`). `FanService::set_mode_internal`
/// only matches lowercase modes, so `Max` was rejected and the fan never
/// changed; and `PowerService::normalize_profile` maps unknown names such as
/// `eco` to balanced. Stored values are left untouched (the GUI shows them as
/// labels); only what gets applied is translated.
pub(crate) fn app_profile_targets(profile: &AppProfile) -> (String, String) {
    let power = match profile.power_profile.trim().to_lowercase().as_str() {
        "eco" | "power-saver" | "low-power" | "quiet" => "power-saver".to_string(),
        other => other.to_string(),
    };
    let fan = profile.fan_mode.trim().to_lowercase();
    (power, fan)
}

impl GameAutomationService {
    pub fn new(power_service: PowerService, fan_service: FanService) -> Self {
        let default_games = load_profiles_from_paths(
            Path::new(APP_PROFILES_PATH),
            Path::new(LEGACY_APP_PROFILES_PATH),
        );
        Self {
            game_profiles: Arc::new(Mutex::new(default_games)),
            active_game: Arc::new(Mutex::new(None)),
            pre_app_state: Arc::new(Mutex::new(None)),
            last_profile_switch: Arc::new(Mutex::new(None)),
            applied_state: Arc::new(Mutex::new(None)),
            gamemode_cfg: Arc::new(Mutex::new(GameModeConfig::load_from(Path::new(
                gamemode::CONFIG_PATH,
            )))),
            gamemode_active: Arc::new(Mutex::new(false)),
            gamemode_status: Arc::new(Mutex::new(GameModeStatus {
                watcher: "disabled",
                client_count: 0,
            })),
            gamemode_wakeup: Arc::new(Notify::new()),
            power_service,
            fan_service,
        }
    }

    fn save_profiles(map: &HashMap<String, AppProfile>) {
        let path = Path::new(APP_PROFILES_PATH);
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let profiles: Vec<AppProfile> = map.values().cloned().collect();
        if let Ok(json) = serde_json::to_string_pretty(&profiles) {
            if let Err(e) = fs::write(path, json) {
                error!("Failed to save app profiles: {}", e);
            }
        }
    }

    async fn current_state(&self) -> (String, String) {
        (
            self.power_service.current_profile().await,
            self.fan_service.get_mode_internal().await,
        )
    }

    async fn record_applied_state(&self) {
        let now = self.current_state().await;
        *self.applied_state.lock().await = Some(now);
    }

    async fn restore_previous_state(&self) {
        let prev = self.pre_app_state.lock().await.take();
        let applied = self.applied_state.lock().await.take();
        *self.active_game.lock().await = None;
        if let Some(prev) = prev {
            let current = self.current_state().await;
            let (power, fan) = restore_plan(&prev, applied.as_ref(), &current);
            match power {
                Some(p) => {
                    let _ = self.power_service.set_profile_internal(&p).await;
                }
                None => info!(
                    "Automation: power profile was changed to '{}' meanwhile; keeping it",
                    current.0
                ),
            }
            match fan {
                Some(f) => {
                    let _ = self.fan_service.apply_mode_internal(&f).await;
                }
                None => info!(
                    "Automation: fan mode was changed to '{}' meanwhile; keeping it",
                    current.1
                ),
            }
        }
    }

    /// The GameMode trigger's `(power, fan)` if it should be in effect right now.
    async fn gamemode_target(&self) -> Option<(String, String)> {
        if !*self.gamemode_active.lock().await {
            return None;
        }
        let cfg = self.gamemode_cfg.lock().await.clone();
        if !cfg.enabled {
            return None;
        }
        if !cfg.allow_on_battery && !crate::power_automation::is_ac_power_connected() {
            info!("GameMode trigger: on battery and 'switch on battery' is off; not switching");
            return None;
        }
        Some((cfg.power_profile, cfg.fan_mode))
    }

    /// Save the user's state (once) and apply an automation target.
    async fn apply_automation_target(&self, power: &str, fan: &str) -> bool {
        if !PowerService::check_acpi_healthy().await {
            warn!("Automation: ACPI platform_profile unresponsive — skipping switch (#282)");
            return false;
        }
        {
            let mut pre = self.pre_app_state.lock().await;
            if pre.is_none() {
                *pre = Some(self.current_state().await);
            }
        }
        let _ = self.power_service.set_profile_internal(power).await;
        let _ = self.fan_service.apply_mode_internal(fan).await;
        self.record_applied_state().await;
        true
    }

    /// An App Profile stopped applying: hand over to GameMode if a game still
    /// holds it, otherwise restore the user's state.
    async fn after_app_profile_ended(&self) {
        *self.active_game.lock().await = None;
        if let Some((power, fan)) = self.gamemode_target().await {
            info!(
                "App Profiles: GameMode is still active -> power='{}', fan='{}'",
                power, fan
            );
            self.apply_automation_target(&power, &fan).await;
        } else {
            self.restore_previous_state().await;
        }
    }

    /// GameMode became active/inactive, or its settings changed while active.
    async fn update_gamemode(&self, active: bool) {
        let was_active = std::mem::replace(&mut *self.gamemode_active.lock().await, active);
        if let Some(app) = self.active_game.lock().await.clone() {
            if was_active != active {
                info!(
                    "GameMode trigger: {} (App Profile '{}' has priority)",
                    if active {
                        "game registered"
                    } else {
                        "no games left"
                    },
                    app
                );
            }
            return;
        }
        match self.gamemode_target().await {
            Some((power, fan)) => {
                info!(
                    "GameMode trigger: game registered -> power='{}', fan='{}'",
                    power, fan
                );
                if self.apply_automation_target(&power, &fan).await && !was_active {
                    DesktopNotifier::send_notification(
                        "OMENSpace GameMode Profile Activated",
                        &format!(
                            "A game enabled GameMode. Power: '{}', Fan: '{}'.",
                            power, fan
                        ),
                        1,
                    )
                    .await;
                }
            }
            None => {
                if self.pre_app_state.lock().await.is_some() {
                    info!("GameMode trigger: restoring previous power and fan modes");
                    self.restore_previous_state().await;
                    DesktopNotifier::send_notification(
                        "OMENSpace GameMode Profile Deactivated",
                        "No game is using GameMode any more. Restored previous profile.",
                        0,
                    )
                    .await;
                }
            }
        }
    }

    async fn set_gamemode_status(&self, watcher: &'static str, client_count: Option<u32>) {
        let mut st = self.gamemode_status.lock().await;
        st.watcher = watcher;
        if let Some(n) = client_count {
            st.client_count = n;
        }
    }

    /// Watch Feral GameMode through the unprivileged helper (see `gamemode.rs`).
    pub fn start_gamemode_monitor(&self) {
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                if !this.gamemode_cfg.lock().await.enabled {
                    this.set_gamemode_status("disabled", Some(0)).await;
                    if *this.gamemode_active.lock().await {
                        this.update_gamemode(false).await;
                    }
                    this.gamemode_wakeup.notified().await;
                    continue;
                }

                let Some(target) = gamemode::find_session_target() else {
                    this.set_gamemode_status("no_session", Some(0)).await;
                    if *this.gamemode_active.lock().await {
                        this.update_gamemode(false).await;
                    }
                    tokio::select! {
                        _ = sleep(Duration::from_secs(15)) => {}
                        _ = this.gamemode_wakeup.notified() => {}
                    }
                    continue;
                };

                let mut child = match gamemode::spawn_watcher(&target) {
                    Ok(c) => c,
                    Err(e) => {
                        warn!(
                            "GameMode trigger: cannot start watcher as '{}': {}",
                            target.user, e
                        );
                        this.set_gamemode_status("error", Some(0)).await;
                        tokio::select! {
                            _ = sleep(Duration::from_secs(30)) => {}
                            _ = this.gamemode_wakeup.notified() => {}
                        }
                        continue;
                    }
                };
                info!(
                    "GameMode trigger: watching GameMode in {}'s session",
                    target.user
                );
                let Some(stdout) = child.stdout.take() else {
                    let _ = child.kill().await;
                    continue;
                };
                let mut lines = tokio::io::BufReader::new(stdout).lines();
                let mut off_deadline: Option<Instant> = None;
                let mut still_enabled = true;
                let mut client_count: u32 = 0;
                // Trigger was switched off while games still hold GameMode: we
                // already restored, but keep watching until they exit so the
                // deferred PPD sync happens once the governor is released.
                let mut draining = false;

                loop {
                    tokio::select! {
                        line = lines.next_line() => {
                            let Ok(Some(line)) = line else { break };
                            match gamemode::parse_watch_line(&line) {
                                Some(WatchEvent::Available(true)) => {
                                    this.set_gamemode_status("watching", None).await;
                                }
                                Some(WatchEvent::Available(false)) => {
                                    this.set_gamemode_status("not_installed", None).await;
                                }
                                Some(WatchEvent::Count(n)) => {
                                    client_count = n;
                                    {
                                        let mut st = this.gamemode_status.lock().await;
                                        st.client_count = n;
                                        if n > 0 {
                                            st.watcher = "watching";
                                        }
                                    }
                                    if n > 0 {
                                        this.power_service.set_gamemode_holds_governor(true);
                                    }
                                    if draining {
                                        if n == 0 {
                                            break;
                                        }
                                        continue;
                                    }
                                    let active = *this.gamemode_active.lock().await;
                                    if n > 0 {
                                        off_deadline = None;
                                        if !active {
                                            this.update_gamemode(true).await;
                                        }
                                    } else if active && off_deadline.is_none() {
                                        off_deadline = Some(Instant::now() + GAMEMODE_OFF_GRACE);
                                    } else if !active {
                                        this.power_service.set_gamemode_holds_governor(false);
                                        this.power_service.resync_ppd_if_pending().await;
                                    }
                                }
                                None => {}
                            }
                        }
                        _ = async {
                            match off_deadline {
                                Some(d) => tokio::time::sleep_until(d).await,
                                None => std::future::pending::<()>().await,
                            }
                        } => {
                            off_deadline = None;
                            // gamemoded restores the governor when the last game
                            // unregisters, so PPD can follow our restore again.
                            this.power_service.set_gamemode_holds_governor(false);
                            this.update_gamemode(false).await;
                            this.power_service.resync_ppd_if_pending().await;
                        }
                        _ = this.gamemode_wakeup.notified() => {
                            let enabled = this.gamemode_cfg.lock().await.enabled;
                            if !enabled {
                                if *this.gamemode_active.lock().await {
                                    this.update_gamemode(false).await;
                                }
                                off_deadline = None;
                                if client_count == 0 {
                                    still_enabled = false;
                                    break;
                                }
                                draining = true;
                                this.set_gamemode_status("disabled", None).await;
                            } else {
                                draining = false;
                                // Settings changed (or re-enabled): re-evaluate.
                                if client_count > 0 {
                                    this.update_gamemode(true).await;
                                }
                            }
                        }
                    }
                }

                let _ = child.kill().await;
                // The helper is gone (logout, gamemoded/bus restart, or disabled):
                // no game can be relying on us any more.
                if *this.gamemode_active.lock().await {
                    this.update_gamemode(false).await;
                }
                this.power_service.set_gamemode_holds_governor(false);
                this.power_service.resync_ppd_if_pending().await;
                if draining || !this.gamemode_cfg.lock().await.enabled {
                    still_enabled = false;
                }
                if still_enabled {
                    this.set_gamemode_status("error", Some(0)).await;
                    tokio::select! {
                        _ = sleep(Duration::from_secs(5)) => {}
                        _ = this.gamemode_wakeup.notified() => {}
                    }
                }
            }
        });
    }

    pub fn start_monitor(&self) {
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                sleep(Duration::from_secs(5)).await;

                if !this.power_service.is_app_profiles_enabled().await {
                    if this.active_game.lock().await.is_some() {
                        info!("App Profiles disabled; restoring previous power and fan state.");
                        this.after_app_profile_ended().await;
                    }
                    continue;
                }

                let game_map = this.game_profiles.lock().await.clone();
                if game_map.is_empty() {
                    if this.active_game.lock().await.is_some() {
                        this.after_app_profile_ended().await;
                    }
                    continue;
                }

                let running_procs =
                    tokio::task::spawn_blocking(crate::sysmon::get_running_process_names)
                        .await
                        .unwrap_or_default();
                let found_game = match_running_profile(&running_procs, &game_map);
                let current_active = this.active_game.lock().await.clone();

                match (current_active, found_game) {
                    (None, Some(profile)) => {
                        let cooldown_ok = this
                            .last_profile_switch
                            .lock()
                            .await
                            .is_none_or(|t| t.elapsed() >= PROFILE_SWITCH_COOLDOWN);
                        if !cooldown_ok {
                            warn!(
                                "App Profiles: switch throttled by cooldown (#282) for '{}'",
                                profile.process_name
                            );
                            *this.active_game.lock().await = Some(profile.process_name.clone());
                            continue;
                        }
                        if !PowerService::check_acpi_healthy().await {
                            warn!(
                                "App Profiles: ACPI platform_profile unresponsive — skipping switch (#282)"
                            );
                            *this.active_game.lock().await = Some(profile.process_name.clone());
                            continue;
                        }

                        {
                            let mut pre = this.pre_app_state.lock().await;
                            if pre.is_none() {
                                let prev_power = this.power_service.current_profile().await;
                                let prev_fan = this.fan_service.get_mode_internal().await;
                                *pre = Some((prev_power, prev_fan));
                            }
                        }

                        *this.active_game.lock().await = Some(profile.process_name.clone());
                        *this.last_profile_switch.lock().await = Some(std::time::Instant::now());

                        let (power, fan) = app_profile_targets(&profile);
                        info!(
                            "App Profiles: '{}' launched -> power='{}', fan='{}'",
                            profile.process_name, power, fan
                        );
                        if !this.power_service.set_profile_internal(&power).await {
                            warn!("App Profiles: power profile '{}' was not applied", power);
                        }
                        if !this.fan_service.apply_mode_internal(&fan).await {
                            warn!("App Profiles: fan mode '{}' was not applied", fan);
                        }
                        this.record_applied_state().await;

                        DesktopNotifier::send_notification(
                            "OMENSpace App Profile Activated",
                            &format!(
                                "App '{}' launched. Power: '{}', Fan: '{}'.",
                                profile.process_name, profile.power_profile, profile.fan_mode
                            ),
                            1,
                        )
                        .await;
                    }
                    (Some(current), None) => {
                        info!(
                            "App Profiles: '{}' closed. Restoring previous power and fan modes.",
                            current
                        );
                        this.after_app_profile_ended().await;
                        DesktopNotifier::send_notification(
                            "OMENSpace App Profile Deactivated",
                            &format!("App '{}' closed. Restored previous profile.", current),
                            0,
                        )
                        .await;
                    }
                    _ => {}
                }
            }
        });
    }
}

#[zbus::interface(name = "org.hp.omen.AppProfiles")]
impl GameAutomationService {
    pub async fn get_profiles(&self) -> String {
        let map = self.game_profiles.lock().await;
        let profiles: Vec<AppProfile> = map.values().cloned().collect();
        serde_json::to_string(&profiles).unwrap_or_default()
    }
    pub async fn add_profile(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        process_name: String,
        power_profile: String,
        fan_mode: String,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(conn, &hdr, crate::authz::Level::Everyday, "change app profiles", "AddProfile", &format!("process_name={process_name:?} power_profile={power_profile:?} fan_mode={fan_mode:?}")).await?;

        Ok(self
            .add_profile_inner(process_name, power_profile, fan_mode)
            .await)
    }
    pub async fn remove_profile(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        process_name: String,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Everyday,
            "change app profiles",
            "RemoveProfile",
            &format!("process_name={process_name:?}"),
        )
        .await?;

        Ok(self.remove_profile_inner(process_name).await)
    }

    /// GameMode trigger settings plus live state, as JSON (#410).
    pub async fn get_game_mode_trigger(&self) -> String {
        let cfg = self.gamemode_cfg.lock().await.clone();
        let st = self.gamemode_status.lock().await.clone();
        let active = *self.gamemode_active.lock().await;
        let app_override = self.active_game.lock().await.clone();
        serde_json::json!({
            "enabled": cfg.enabled,
            "power_profile": cfg.power_profile,
            "fan_mode": cfg.fan_mode,
            "allow_on_battery": cfg.allow_on_battery,
            "watcher": st.watcher,
            "client_count": st.client_count,
            "active": active,
            "app_profile_override": app_override,
        })
        .to_string()
    }

    /// Configure the GameMode trigger. `power_profile`: performance | balanced |
    /// power-saver (eco); `fan_mode`: auto | max | custom.
    pub async fn set_game_mode_trigger(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        enabled: bool,
        power_profile: String,
        fan_mode: String,
        allow_on_battery: bool,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(conn, &hdr, crate::authz::Level::Everyday, "change app profiles", "SetGameModeTrigger", &format!("enabled={enabled:?} power_profile={power_profile:?} fan_mode={fan_mode:?} allow_on_battery={allow_on_battery:?}")).await?;
        self.set_game_mode_trigger_inner(enabled, power_profile, fan_mode, allow_on_battery)
            .await
    }
}

/// Bodies of the D-Bus methods above that check authorization (Security
/// step 2). The D-Bus methods call these after `authz::require`; daemon-
/// internal callers and tests call them directly.
impl GameAutomationService {
    pub(crate) async fn add_profile_inner(
        &self,
        process_name: String,
        power_profile: String,
        fan_mode: String,
    ) -> String {
        let mut map = self.game_profiles.lock().await;
        let proc_lower = process_name.to_lowercase();
        map.insert(
            proc_lower.clone(),
            AppProfile {
                process_name: proc_lower,
                power_profile,
                fan_mode,
            },
        );
        Self::save_profiles(&map);
        "OK".to_string()
    }

    pub(crate) async fn remove_profile_inner(&self, process_name: String) -> String {
        let mut map = self.game_profiles.lock().await;
        map.remove(&process_name.to_lowercase());
        Self::save_profiles(&map);
        "OK".to_string()
    }

    pub(crate) async fn set_game_mode_trigger_inner(
        &self,
        enabled: bool,
        power_profile: String,
        fan_mode: String,
        allow_on_battery: bool,
    ) -> zbus::fdo::Result<String> {
        let power = gamemode::canonical_power_profile(&power_profile).ok_or_else(|| {
            zbus::fdo::Error::InvalidArgs(format!(
                "unknown power profile '{}' (use performance, balanced or power-saver)",
                power_profile
            ))
        })?;
        let fan = gamemode::canonical_fan_mode(&fan_mode).ok_or_else(|| {
            zbus::fdo::Error::InvalidArgs(format!(
                "unknown fan mode '{}' (use auto, max or custom)",
                fan_mode
            ))
        })?;
        let cfg = GameModeConfig {
            enabled,
            power_profile: power.to_string(),
            fan_mode: fan.to_string(),
            allow_on_battery,
        };
        cfg.save_to(Path::new(gamemode::CONFIG_PATH))
            .map_err(zbus::fdo::Error::Failed)?;
        info!(
            "GameMode trigger: enabled={} power='{}' fan='{}' on_battery={}",
            cfg.enabled, cfg.power_profile, cfg.fan_mode, cfg.allow_on_battery
        );
        let enabled = cfg.enabled;
        *self.gamemode_cfg.lock().await = cfg;
        {
            // Reflect the change immediately; the monitor refines it shortly.
            let mut st = self.gamemode_status.lock().await;
            if !enabled {
                st.watcher = "disabled";
            } else if st.watcher == "disabled" {
                st.watcher = "starting";
            }
        }
        self.gamemode_wakeup.notify_one();
        Ok("OK".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_legacy_app_profiles_when_canonical_path_absent() {
        let dir = std::env::temp_dir().join(format!("omen-appprof-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let canonical = dir.join("canonical.json");
        let legacy = dir.join("legacy.json");
        fs::write(
            &legacy,
            r#"[{"process_name":"cyberpunk2077","power_profile":"performance","fan_mode":"max"}]"#,
        )
        .unwrap();

        let map = load_profiles_from_paths(&canonical, &legacy);
        let procs = vec!["steam".to_string(), "cyberpunk2077".to_string()];
        let matched = match_running_profile(&procs, &map).unwrap();
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(matched.power_profile, "performance");
        assert_eq!(matched.fan_mode, "max");
    }

    fn st(p: &str, f: &str) -> (String, String) {
        (p.to_string(), f.to_string())
    }

    #[test]
    fn restore_plan_restores_everything_when_untouched() {
        let prev = st("balanced", "auto");
        let applied = st("performance", "max");
        assert_eq!(
            restore_plan(&prev, Some(&applied), &applied),
            (Some("balanced".into()), Some("auto".into()))
        );
    }

    #[test]
    fn restore_plan_keeps_manual_changes() {
        let prev = st("balanced", "auto");
        let applied = st("performance", "max");
        // User picked Eco mid-game but left the fans alone.
        assert_eq!(
            restore_plan(&prev, Some(&applied), &st("power-saver", "max")),
            (None, Some("auto".into()))
        );
        // ...or changed only the fans.
        assert_eq!(
            restore_plan(&prev, Some(&applied), &st("performance", "custom")),
            (Some("balanced".into()), None)
        );
    }

    #[test]
    fn restore_plan_without_record_restores_both() {
        let prev = st("balanced", "auto");
        assert_eq!(
            restore_plan(&prev, None, &st("performance", "max")),
            (Some("balanced".into()), Some("auto".into()))
        );
    }

    fn profile(power: &str, fan: &str) -> AppProfile {
        AppProfile {
            process_name: "game".into(),
            power_profile: power.into(),
            fan_mode: fan.into(),
        }
    }

    #[test]
    fn gui_labels_map_to_values_the_switchers_accept() {
        // Exactly what the GUI "Add Profile" dialog stores.
        assert_eq!(
            app_profile_targets(&profile("Eco", "Auto")),
            ("power-saver".into(), "auto".into())
        );
        assert_eq!(
            app_profile_targets(&profile("Balanced", "Max")),
            ("balanced".into(), "max".into())
        );
        assert_eq!(
            app_profile_targets(&profile("Performance", "Custom")),
            ("performance".into(), "custom".into())
        );
    }

    #[test]
    fn lowercase_and_legacy_values_pass_through() {
        assert_eq!(
            app_profile_targets(&profile("performance", "max")),
            ("performance".into(), "max".into())
        );
        assert_eq!(
            app_profile_targets(&profile("power-saver", "auto")),
            ("power-saver".into(), "auto".into())
        );
        assert_eq!(
            app_profile_targets(&profile(" Quiet ", " MAX ")),
            ("power-saver".into(), "max".into())
        );
    }
}
