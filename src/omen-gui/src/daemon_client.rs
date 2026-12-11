pub use omen_types::*;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use tokio::runtime::Runtime;
use tokio::time::Duration;

// ── Runtime Management ───────────────────────────────────────────────────────

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

pub fn get_runtime() -> &'static Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("Failed to build tokio runtime for D-Bus client")
    })
}

fn block_with_timeout<T, E, F>(timeout_ms: u64, default: T, fut: F) -> T
where
    F: Future<Output = Result<T, E>> + Send + 'static,
    T: Send + 'static,
    E: 'static,
{
    let run = move || {
        get_runtime().block_on(async move {
            tokio::time::timeout(Duration::from_millis(timeout_ms), fut)
                .await
                .ok()
                .and_then(Result::ok)
        })
    };
    // Avoid entering Runtime::block_on directly from any active Tokio context (both
    // main()'s Runtime::enter guard and worker tasks spawned onto get_runtime()).
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::spawn(run)
            .join()
            .ok()
            .flatten()
            .unwrap_or(default)
    } else {
        run().unwrap_or(default)
    }
}

// ── Shared D-Bus Connection ──────────────────────────────────────────────────

static SHARED_CONN: tokio::sync::Mutex<Option<zbus::Connection>> =
    tokio::sync::Mutex::const_new(None);

pub async fn get_conn() -> Result<zbus::Connection, zbus::Error> {
    let mut guard = SHARED_CONN.lock().await;
    if let Some(conn) = &*guard {
        return Ok(conn.clone());
    }
    let conn = match zbus::Connection::system().await {
        Ok(c) => c,
        Err(_) => zbus::Connection::session().await?,
    };
    *guard = Some(conn.clone());
    Ok(conn)
}

// ── Desktop Notification Helper ──────────────────────────────────────────────

async fn notify_dbus_error(context: &str, err: impl std::fmt::Display) {
    let title = crate::i18n::t("dbus_err_title");
    let body = format!("{}: {}", context, err);
    eprintln!("[omen-gui] {}", body);

    if let Ok(conn) = zbus::Connection::session().await {
        let mut hints = std::collections::HashMap::<&str, zbus::zvariant::Value>::new();
        hints.insert("urgency", zbus::zvariant::Value::U8(1));

        let _ = conn
            .call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "Notify",
                &(
                    "OMEN Space",
                    0u32,
                    "dialog-error",
                    title,
                    body.as_str(),
                    Vec::<&str>::new(),
                    hints,
                    7000i32,
                ),
            )
            .await;
    }
}

fn spawn_dbus<F, Fut>(op: F)
where
    F: FnOnce(zbus::Connection) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    get_runtime().spawn(async move {
        if let Ok(conn) = get_conn().await {
            op(conn).await;
        }
    });
}

// ── Synchronous / Background UI Callbacks ────────────────────────────────────

fn format_dbus_error_message(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((_, rest)) = trimmed.split_once("org.freedesktop.DBus.Error.Failed:") {
        return rest.trim().to_string();
    }
    trimmed.to_string()
}

pub fn set_power_profile_with_result<F>(profile: String, mut on_done: F)
where
    F: FnMut(Result<(), (String, String)>) + 'static,
{
    #[allow(deprecated)]
    let (tx, rx) =
        glib::MainContext::channel::<Result<(), (String, String)>>(glib::Priority::default());
    rx.attach(None, move |res| {
        on_done(res);
        glib::ControlFlow::Break
    });

    get_runtime().spawn(async move {
        let Ok(conn) = get_conn().await else {
            let msg = crate::i18n::t("dbus_err_no_bus").to_string();
            notify_dbus_error(crate::i18n::t("dbus_err_ctx_power_conn"), &msg).await;
            let _ = tx.send(Err((msg, "balanced".to_string())));
            return;
        };
        match PowerProxy::new(&conn).await {
            Ok(proxy) => match proxy.set_power_profile(&profile).await {
                Ok(resp) if !resp.starts_with("FAIL") => {
                    let _ = tx.send(Ok(()));
                }
                Ok(resp) => {
                    let msg = format_dbus_error_message(&resp);
                    notify_dbus_error(crate::i18n::t("dbus_err_ctx_power"), &msg).await;
                    let actual = get_power_profile_async()
                        .await
                        .unwrap_or_else(|_| "balanced".to_string());
                    let _ = tx.send(Err((msg, actual)));
                }
                Err(e) => {
                    let msg = format_dbus_error_message(&e.to_string());
                    notify_dbus_error(crate::i18n::t("dbus_err_ctx_power"), &msg).await;
                    let actual = get_power_profile_async()
                        .await
                        .unwrap_or_else(|_| "balanced".to_string());
                    let _ = tx.send(Err((msg, actual)));
                }
            },
            Err(_) => {
                let msg = crate::i18n::t("dbus_err_daemon_down").to_string();
                notify_dbus_error(crate::i18n::t("dbus_err_ctx_power_conn"), &msg).await;
                let _ = tx.send(Err((msg, "balanced".to_string())));
            }
        }
    });
}

#[allow(dead_code)]
pub fn set_power_profile_sync(profile: String) {
    set_power_profile_with_result(profile, |_| {});
}

/// Returns whether the given board_id is in the community-verified list.
pub fn is_board_verified_sync(board_id: &str) -> bool {
    static VERIFIED: OnceLock<std::collections::HashSet<String>> = OnceLock::new();
    let set = VERIFIED.get_or_init(|| {
        let raw = include_str!("../../omen-space-daemon/src/boards.json");
        serde_json::from_str::<serde_json::Value>(raw)
            .ok()
            .and_then(|v| v.get("verified_boards")?.as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|x| x.as_str().map(|s| s.trim().to_uppercase()))
            .collect()
    });
    set.contains(&board_id.trim().to_uppercase())
}

pub fn set_fan_mode_sync(mode: String) {
    spawn_dbus(move |conn| async move {
        match FanProxy::new(&conn).await {
            Ok(proxy) => {
                if let Err(e) = proxy.set_fan_mode(&mode).await {
                    notify_dbus_error(crate::i18n::t("dbus_err_ctx_fan"), &e).await;
                }
            }
            Err(_) => {
                notify_dbus_error(
                    crate::i18n::t("dbus_err_ctx_fan_conn"),
                    crate::i18n::t("dbus_err_daemon_down"),
                )
                .await;
            }
        }
    });
}

pub fn set_thermal_protection_sync(enabled: bool) {
    spawn_dbus(move |conn| async move {
        if let Ok(proxy) = FanProxy::new(&conn).await {
            if let Err(e) = proxy.set_thermal_protection(enabled).await {
                notify_dbus_error(crate::i18n::t("dbus_err_ctx_thermal"), &e).await;
            }
        }
    });
}

pub fn set_app_profiles_enabled_sync(enabled: bool) {
    spawn_dbus(move |conn| async move {
        if let Ok(proxy) = PowerProxy::new(&conn).await {
            let _ = proxy.set_app_profiles_enabled(enabled).await;
        }
    });
}

pub async fn get_app_profiles_async() -> Result<String, Box<dyn std::error::Error>> {
    let conn = get_conn().await?;
    let proxy = AppProfilesProxy::new(&conn).await?;
    Ok(proxy.get_profiles().await?)
}

pub fn add_app_profile_sync(process_name: String, power_profile: String, fan_mode: String) {
    spawn_dbus(move |conn| async move {
        if let Ok(proxy) = AppProfilesProxy::new(&conn).await {
            if let Err(e) = proxy
                .add_profile(&process_name, &power_profile, &fan_mode)
                .await
            {
                notify_dbus_error(crate::i18n::t("dbus_err_ctx_app_add"), &e).await;
            }
        }
    });
}

pub async fn get_game_mode_trigger_async() -> Result<String, Box<dyn std::error::Error>> {
    let conn = get_conn().await?;
    let proxy = AppProfilesProxy::new(&conn).await?;
    Ok(proxy.get_game_mode_trigger().await?)
}

/// Ask the daemon to keep latency pings running for the next 30 s. Fire and
/// forget: errors (older daemon without the method) are ignored.
pub fn watch_network() {
    get_runtime().spawn(async {
        if let Ok(conn) = get_conn().await {
            if let Ok(proxy) = SysMonProxy::new(&conn).await {
                let _ = proxy.watch_network().await;
            }
        }
    });
}

/// "Reduce lag under load": current status.
pub async fn get_shaping_async() -> Result<omen_types::ShapingStatus, String> {
    let conn = get_conn().await.map_err(|e| e.to_string())?;
    let proxy = omen_types::NetworkProxy::new(&conn)
        .await
        .map_err(|e| e.to_string())?;
    let json = proxy.get_shaping().await.map_err(settings_error_text)?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

/// "Reduce lag under load": apply settings and return the new status.
pub async fn set_shaping_async(
    enabled: bool,
    download_mbit: u32,
    upload_mbit: u32,
) -> Result<omen_types::ShapingStatus, String> {
    let conn = get_conn().await.map_err(|e| e.to_string())?;
    let proxy = omen_types::NetworkProxy::new(&conn)
        .await
        .map_err(|e| e.to_string())?;
    let json = proxy
        .set_shaping(enabled, download_mbit, upload_mbit)
        .await
        .map_err(settings_error_text)?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

/// Game traffic priority: enable / disable, returns the new status.
pub async fn set_game_priority_async(enabled: bool) -> Result<omen_types::ShapingStatus, String> {
    let conn = get_conn().await.map_err(|e| e.to_string())?;
    let proxy = omen_types::NetworkProxy::new(&conn)
        .await
        .map_err(|e| e.to_string())?;
    let json = proxy
        .set_game_priority(enabled)
        .await
        .map_err(settings_error_text)?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

/// Dual Force: enable / disable, returns the new status.
pub async fn set_dual_force_async(enabled: bool) -> Result<omen_types::ShapingStatus, String> {
    let conn = get_conn().await.map_err(|e| e.to_string())?;
    let proxy = omen_types::NetworkProxy::new(&conn)
        .await
        .map_err(|e| e.to_string())?;
    let json = proxy
        .set_dual_force(enabled)
        .await
        .map_err(settings_error_text)?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

/// Per-app usage & limits: enable / disable, returns the new status.
pub async fn set_app_monitor_async(enabled: bool) -> Result<omen_types::ShapingStatus, String> {
    let conn = get_conn().await.map_err(|e| e.to_string())?;
    let proxy = omen_types::NetworkProxy::new(&conn)
        .await
        .map_err(|e| e.to_string())?;
    let json = proxy
        .set_app_monitor(enabled)
        .await
        .map_err(settings_error_text)?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

/// Per-app usage list (busiest first).
pub async fn get_app_usage_async() -> Result<Vec<omen_types::AppUsage>, String> {
    let conn = get_conn().await.map_err(|e| e.to_string())?;
    let proxy = omen_types::NetworkProxy::new(&conn)
        .await
        .map_err(|e| e.to_string())?;
    let json = proxy.get_app_usage().await.map_err(settings_error_text)?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

/// Set an app's caps in kbit/s (0 = none; both 0 removes the limit).
pub async fn set_app_limit_async(
    app: String,
    download_kbit: u32,
    upload_kbit: u32,
) -> Result<Vec<omen_types::AppUsage>, String> {
    let conn = get_conn().await.map_err(|e| e.to_string())?;
    let proxy = omen_types::NetworkProxy::new(&conn)
        .await
        .map_err(|e| e.to_string())?;
    let json = proxy
        .set_app_limit(&app, download_kbit, upload_kbit)
        .await
        .map_err(settings_error_text)?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

/// Settings backup: the daemon's settings bundle (JSON).
/// Security tab: local checks plus the cached online ones.
pub async fn get_security_status_async() -> Result<omen_types::SecurityStatus, String> {
    let conn = get_conn().await.map_err(|e| e.to_string())?;
    let proxy = omen_types::SecurityProxy::new(&conn)
        .await
        .map_err(|e| e.to_string())?;
    let json = proxy.get_status().await.map_err(settings_error_text)?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

/// Security tab: change history, newest first.
pub async fn get_security_history_async(
    limit: u32,
) -> Result<Vec<omen_types::HistoryEntry>, String> {
    let conn = get_conn().await.map_err(|e| e.to_string())?;
    let proxy = omen_types::SecurityProxy::new(&conn)
        .await
        .map_err(|e| e.to_string())?;
    let json = proxy
        .get_history(limit)
        .await
        .map_err(settings_error_text)?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

/// Security tab: camera privacy status.
pub async fn get_privacy_async() -> Result<omen_types::PrivacyStatus, String> {
    let conn = get_conn().await.map_err(|e| e.to_string())?;
    let proxy = omen_types::SecurityProxy::new(&conn)
        .await
        .map_err(|e| e.to_string())?;
    let json = proxy.get_privacy().await.map_err(settings_error_text)?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

/// Security tab: turn the built-in camera on / off.
pub async fn set_camera_enabled_async(enabled: bool) -> Result<omen_types::PrivacyStatus, String> {
    let conn = get_conn().await.map_err(|e| e.to_string())?;
    let proxy = omen_types::SecurityProxy::new(&conn)
        .await
        .map_err(|e| e.to_string())?;
    let json = proxy
        .set_camera_enabled(enabled)
        .await
        .map_err(settings_error_text)?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

/// Security tab: USB / listening-port alerts.
pub async fn get_alerts_async() -> Result<omen_types::AlertsStatus, String> {
    let conn = get_conn().await.map_err(|e| e.to_string())?;
    let proxy = omen_types::SecurityProxy::new(&conn)
        .await
        .map_err(|e| e.to_string())?;
    let json = proxy.get_alerts().await.map_err(settings_error_text)?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

pub async fn set_alerts_async(
    usb: bool,
    listening: bool,
) -> Result<omen_types::AlertsStatus, String> {
    let conn = get_conn().await.map_err(|e| e.to_string())?;
    let proxy = omen_types::SecurityProxy::new(&conn)
        .await
        .map_err(|e| e.to_string())?;
    let json = proxy
        .set_alerts(usb, listening)
        .await
        .map_err(settings_error_text)?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

/// Security tab: refresh the firmware-update check, then the full status.
pub async fn check_security_online_async() -> Result<omen_types::SecurityStatus, String> {
    let conn = get_conn().await.map_err(|e| e.to_string())?;
    let proxy = omen_types::SecurityProxy::new(&conn)
        .await
        .map_err(|e| e.to_string())?;
    let json = proxy.check_online().await.map_err(settings_error_text)?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

pub async fn export_settings_async() -> Result<String, String> {
    let conn = get_conn().await.map_err(|e| e.to_string())?;
    let proxy = SettingsProxy::new(&conn).await.map_err(|e| e.to_string())?;
    proxy.export_settings().await.map_err(settings_error_text)
}

/// Settings backup: validate and apply a bundle. Returns the daemon's JSON report.
pub async fn import_settings_async(bundle: String, include_tuning: bool) -> Result<String, String> {
    let conn = get_conn().await.map_err(|e| e.to_string())?;
    let proxy = SettingsProxy::new(&conn).await.map_err(|e| e.to_string())?;
    proxy
        .import_settings(&bundle, include_tuning)
        .await
        .map_err(settings_error_text)
}

/// The daemon's own message for a refused import, not zbus's wrapper text.
fn settings_error_text(e: zbus::Error) -> String {
    match e {
        zbus::Error::MethodError(_, Some(msg), _) => msg,
        other => other.to_string(),
    }
}

pub fn set_game_mode_trigger_sync(
    enabled: bool,
    power_profile: &'static str,
    fan_mode: &'static str,
    allow_on_battery: bool,
) {
    spawn_dbus(move |conn| async move {
        if let Ok(proxy) = AppProfilesProxy::new(&conn).await {
            if let Err(e) = proxy
                .set_game_mode_trigger(enabled, power_profile, fan_mode, allow_on_battery)
                .await
            {
                notify_dbus_error(crate::i18n::t("dbus_err_ctx_gamemode"), &e).await;
            }
        }
    });
}

pub fn remove_app_profile_sync(process_name: String) {
    spawn_dbus(move |conn| async move {
        if let Ok(proxy) = AppProfilesProxy::new(&conn).await {
            if let Err(e) = proxy.remove_profile(&process_name).await {
                notify_dbus_error(crate::i18n::t("dbus_err_ctx_app_rem"), &e).await;
            }
        }
    });
}

pub fn save_custom_curve_sync(curve_json: String) {
    spawn_dbus(move |conn| async move {
        if let Ok(proxy) = FanProxy::new(&conn).await {
            if let Err(e) = proxy.save_custom_curve(&curve_json).await {
                notify_dbus_error(crate::i18n::t("dbus_err_ctx_fan_curve"), &e).await;
            }
        }
    });
}

pub fn save_custom_gpu_curve_sync(curve_json: String) {
    spawn_dbus(move |conn| async move {
        if let Ok(proxy) = FanProxy::new(&conn).await {
            if let Err(e) = proxy.save_custom_gpu_curve(&curve_json).await {
                notify_dbus_error(crate::i18n::t("dbus_err_ctx_gpu_curve"), &e).await;
            }
        }
    });
}

pub fn set_mode_sync(mode_str: &str, speed_val: i32) {
    static GENERATION: AtomicU64 = AtomicU64::new(0);
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let mode = mode_str.to_string();
    get_runtime().spawn(async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        if GENERATION.load(Ordering::SeqCst) != generation {
            return;
        }
        if let Ok(conn) = get_conn().await {
            if let Ok(proxy) = RgbProxy::new(&conn).await {
                let _ = proxy.set_mode(&mode, speed_val).await;
            }
        }
    });
}

pub fn set_ac_auto_switch_sync(enabled: bool) {
    spawn_dbus(move |conn| async move {
        if let Ok(proxy) = PowerProxy::new(&conn).await {
            if let Err(e) = proxy.set_ac_auto_switch(enabled).await {
                notify_dbus_error(crate::i18n::t("dbus_err_ctx_power"), &e).await;
            }
        }
    });
}

pub fn set_system_power_sync_sync(enabled: bool) {
    spawn_dbus(move |conn| async move {
        if let Ok(proxy) = PowerProxy::new(&conn).await {
            if let Err(e) = proxy.set_system_power_sync(enabled).await {
                notify_dbus_error(crate::i18n::t("dbus_err_ctx_power"), &e).await;
            }
        }
    });
}

pub fn set_hw_effects_sync(enabled: bool) {
    spawn_dbus(move |conn| async move {
        if let Ok(proxy) = RgbProxy::new(&conn).await {
            let _ = proxy.set_hw_effects(enabled).await;
        }
    });
}

pub fn set_global_sync(power_val: bool, brightness_val: i32, direction_str: &str) {
    static GENERATION: AtomicU64 = AtomicU64::new(0);
    static IO: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let direction = direction_str.to_string();
    get_runtime().spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        let _io = IO.lock().await;
        if GENERATION.load(Ordering::SeqCst) != generation {
            return;
        }
        if let Ok(conn) = get_conn().await {
            if let Ok(proxy) = RgbProxy::new(&conn).await {
                let _ = proxy
                    .set_global(power_val, brightness_val, &direction)
                    .await;
            }
        }
    });
}

pub fn set_lightbar_color_sync(zone_val: i32, hex_color: String) {
    spawn_dbus(move |conn| async move {
        if let Ok(proxy) = RgbProxy::new(&conn).await {
            let _ = proxy.set_lightbar_color(zone_val, &hex_color).await;
        }
    });
}

pub fn set_lightbar_global_sync(
    power_val: bool,
    brightness_val: i32,
    mode_str: &str,
    speed_val: i32,
) {
    static IO: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    static GENERATION: AtomicU64 = AtomicU64::new(0);
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let mode = mode_str.to_string();
    get_runtime().spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        let _io = IO.lock().await;
        if GENERATION.load(Ordering::SeqCst) != generation {
            return;
        }
        if let Ok(conn) = get_conn().await {
            if let Ok(proxy) = RgbProxy::new(&conn).await {
                let _ = proxy
                    .set_lightbar_global(power_val, brightness_val, &mode, speed_val)
                    .await;
            }
        }
    });
}

pub async fn run_fan_cleaning_async() -> Result<String, Box<dyn std::error::Error>> {
    let conn = get_conn().await?;
    let proxy = PlatformProxy::new(&conn).await?;
    Ok(proxy.run_fan_cleaning().await?)
}

pub fn cancel_fan_cleaning_sync() {
    spawn_dbus(|conn| async move {
        if let Ok(proxy) = PlatformProxy::new(&conn).await {
            let _ = proxy.cancel_fan_cleaning().await;
        }
    });
}

// ── Daemon Status ─────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq)]
pub enum DaemonStatus {
    Online,
    Offline,
}

static TELEMETRY_SENDERS: OnceLock<std::sync::Mutex<Vec<glib::Sender<SystemStats>>>> =
    OnceLock::new();
static DAEMON_STATUS_SENDERS: OnceLock<std::sync::Mutex<Vec<glib::Sender<DaemonStatus>>>> =
    OnceLock::new();
static CURRENT_DAEMON_STATUS: OnceLock<std::sync::Mutex<Option<DaemonStatus>>> = OnceLock::new();
static TELEMETRY_STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[allow(deprecated)]
pub fn subscribe_daemon_status<F>(mut callback: F)
where
    F: FnMut(DaemonStatus) + 'static,
{
    let (tx, rx) = glib::MainContext::channel(glib::Priority::default());
    rx.attach(None, move |status| {
        callback(status);
        glib::ControlFlow::Continue
    });
    let senders = DAEMON_STATUS_SENDERS.get_or_init(|| std::sync::Mutex::new(Vec::new()));
    senders
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(tx.clone());

    if let Some(cur) = CURRENT_DAEMON_STATUS.get() {
        let status = cur.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(status) = status {
            let _ = tx.send(status);
        }
    }
}

fn broadcast_daemon_status(status: DaemonStatus) {
    let cur = CURRENT_DAEMON_STATUS.get_or_init(|| std::sync::Mutex::new(None));
    {
        let mut previous = cur.lock().unwrap_or_else(|e| e.into_inner());
        if previous.as_ref() == Some(&status) {
            return;
        }
        *previous = Some(status.clone());
    }

    if let Some(mutex) = DAEMON_STATUS_SENDERS.get() {
        let mut senders = mutex.lock().unwrap_or_else(|e| e.into_inner());
        senders.retain(|tx| tx.send(status.clone()).is_ok());
    }
}

#[allow(deprecated)]
pub fn subscribe_telemetry<F>(mut callback: F)
where
    F: FnMut(SystemStats) + 'static,
{
    let (tx, rx) = glib::MainContext::channel(glib::Priority::default());
    rx.attach(None, move |stats| {
        callback(stats);
        glib::ControlFlow::Continue
    });

    let senders = TELEMETRY_SENDERS.get_or_init(|| std::sync::Mutex::new(Vec::new()));
    senders.lock().unwrap_or_else(|e| e.into_inner()).push(tx);

    if !TELEMETRY_STARTED.swap(true, Ordering::SeqCst) {
        get_runtime().spawn(async move {
            use futures::StreamExt;
            loop {
                let timeout = Duration::from_secs(3);
                if let Ok(Ok(conn)) = tokio::time::timeout(timeout, get_conn()).await {
                    if let Ok(Ok(proxy)) =
                        tokio::time::timeout(timeout, SysMonProxy::new(&conn)).await
                    {
                        if let Ok(Ok(mut stream)) =
                            tokio::time::timeout(timeout, proxy.receive_telemetry_updated()).await
                        {
                            let mut deadline =
                                tokio::time::Instant::now() + Duration::from_secs(10);
                            loop {
                                let Ok(Some(signal)) =
                                    tokio::time::timeout_at(deadline, stream.next()).await
                                else {
                                    break;
                                };
                                if let Ok(args) = signal.args() {
                                    if let Ok(stats) =
                                        serde_json::from_str::<SystemStats>(args.json_stats())
                                    {
                                        deadline =
                                            tokio::time::Instant::now() + Duration::from_secs(10);
                                        broadcast_daemon_status(DaemonStatus::Online);
                                        if let Some(mutex) = TELEMETRY_SENDERS.get() {
                                            let mut senders =
                                                mutex.lock().unwrap_or_else(|e| e.into_inner());
                                            senders.retain(|tx| tx.send(stats.clone()).is_ok());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                broadcast_daemon_status(DaemonStatus::Offline);
                *SHARED_CONN.lock().await = None;
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        });
    }
}

pub async fn get_hardware_specs_async() -> Result<String, Box<dyn std::error::Error + Send + Sync>>
{
    let conn = get_conn().await?;
    let proxy = SysMonProxy::new(&conn).await?;
    Ok(proxy.get_hardware_specs().await?)
}

pub async fn generate_diagnostic_report_async() -> Result<String, Box<dyn std::error::Error>> {
    let conn = get_conn().await?;
    let proxy = SysMonProxy::new(&conn).await?;
    Ok(proxy.generate_diagnostic_report().await?)
}

fn parse_and_normalize_hardware_specs(json_str: &str) -> (HardwareSpecs, bool) {
    let trimmed = json_str.trim();
    let (mut specs, valid) = if trimmed == "{}" {
        (HardwareSpecs::default(), false)
    } else {
        match serde_json::from_str::<HardwareSpecs>(trimmed) {
            Ok(s) => {
                let has_identity = !s.product_name.is_empty()
                    || !s.cpu_spec.is_empty()
                    || !s.gpu_spec.is_empty()
                    || !s.os_spec.is_empty()
                    || !s.board_name.is_empty();
                (s, has_identity)
            }
            Err(e) => {
                eprintln!("HardwareSpecs parse error: {} | JSON: {}", e, json_str);
                (HardwareSpecs::default(), false)
            }
        }
    };
    if specs.product_name.is_empty() {
        specs.product_name = "HP Device".to_string();
    }
    if specs.cpu_spec.is_empty() {
        specs.cpu_spec = "Unknown CPU".to_string();
    }
    if specs.gpu_spec.is_empty() {
        specs.gpu_spec = "Unknown GPU".to_string();
    }
    if specs.ram_spec.is_empty() {
        specs.ram_spec = "Unknown RAM".to_string();
    }
    if specs.ssd_spec.is_empty() {
        specs.ssd_spec = "Unknown SSD".to_string();
    }
    if specs.os_spec.is_empty() {
        specs.os_spec = "Linux".to_string();
    }
    (specs, valid)
}

fn get_hardware_specs_cached_with<F>(
    cache: &std::sync::Mutex<Option<(std::time::Instant, HardwareSpecs)>>,
    ttl: std::time::Duration,
    now: std::time::Instant,
    fetch_json: F,
) -> HardwareSpecs
where
    F: FnOnce() -> String,
{
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((cached_at, ref specs)) = *guard {
            if now
                .checked_duration_since(cached_at)
                .is_some_and(|age| age < ttl)
            {
                return specs.clone();
            }
        }
    }

    let json_str = fetch_json();
    let (specs, valid) = parse_and_normalize_hardware_specs(&json_str);
    if valid {
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some((now, specs.clone()));
    }
    specs
}

pub fn get_hardware_specs_sync() -> HardwareSpecs {
    static SPECS_CACHE: std::sync::Mutex<Option<(std::time::Instant, HardwareSpecs)>> =
        std::sync::Mutex::new(None);
    get_hardware_specs_cached_with(
        &SPECS_CACHE,
        std::time::Duration::from_secs(30),
        std::time::Instant::now(),
        || block_with_timeout(2500, "{}".to_string(), get_hardware_specs_async()),
    )
}

pub fn set_color_sync(zone_val: i32, hex_color: String) {
    spawn_dbus(move |conn| async move {
        if let Ok(proxy) = RgbProxy::new(&conn).await {
            if let Err(e) = proxy.set_color(zone_val, &hex_color).await {
                notify_dbus_error(crate::i18n::t("dbus_err_ctx_rgb_color"), &e).await;
            }
        }
    });
}

pub async fn get_power_profile_async() -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let res = get_power_profile_raw_async().await?;
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&res) {
        if let Some(active) = val.get("active").and_then(|v| v.as_str()) {
            return Ok(active.to_string());
        }
    }
    Ok(res)
}

pub async fn get_power_profile_raw_async(
) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let conn = get_conn().await?;
    let proxy = PowerProxy::new(&conn).await?;
    Ok(proxy.get_power_profile().await?)
}

pub fn get_power_profile_sync() -> String {
    block_with_timeout(500, "balanced".to_string(), get_power_profile_async())
}

pub async fn get_fan_mode_async() -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let conn = get_conn().await?;
    let proxy = FanProxy::new(&conn).await?;
    Ok(proxy.get_fan_mode().await?)
}

pub fn get_fan_mode_sync() -> String {
    block_with_timeout(500, "auto".to_string(), get_fan_mode_async())
}

pub async fn get_fan_info_async() -> Result<String, Box<dyn std::error::Error>> {
    let conn = get_conn().await?;
    let proxy = FanProxy::new(&conn).await?;
    Ok(proxy.get_fan_info().await?)
}

// ── Mux wrappers ─────────────────────────────────────────────────────────────

pub async fn set_gpu_mode_async(mode: String) -> Result<String, Box<dyn std::error::Error>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    get_runtime().spawn(async move {
        let res: Result<String, String> = async {
            let conn = get_conn().await.map_err(|e| e.to_string())?;
            let proxy = MuxProxy::new(&conn).await.map_err(|e| e.to_string())?;
            let r = proxy.set_gpu_mode(&mode).await.map_err(|e| e.to_string())?;
            if r != "OK_REBOOT_REQUIRED" {
                notify_dbus_error(crate::i18n::t("dbus_err_ctx_mux"), &r).await;
            }
            Ok(r)
        }
        .await;
        let _ = tx.send(res);
    });
    match rx.await {
        Ok(Ok(s)) => Ok(s),
        Ok(Err(e)) => Err(e.into()),
        Err(e) => Err(e.into()),
    }
}

pub async fn get_gpu_info_async() -> Result<String, Box<dyn std::error::Error>> {
    let conn = get_conn().await?;
    let proxy = MuxProxy::new(&conn).await?;
    Ok(proxy.get_gpu_info().await?)
}

// ── Undervolt wrappers ───────────────────────────────────────────────────────

pub async fn set_offset_async(
    plane: String,
    mv: i32,
) -> Result<String, Box<dyn std::error::Error>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    get_runtime().spawn(async move {
        let res: Result<String, String> = async {
            let conn = get_conn().await.map_err(|e| e.to_string())?;
            let proxy = UndervoltProxy::new(&conn)
                .await
                .map_err(|e| e.to_string())?;
            let r = proxy
                .set_offset(&plane, mv)
                .await
                .map_err(|e| e.to_string())?;
            if r.starts_with("FAIL") {
                notify_dbus_error(
                    &format!("{} ({})", crate::i18n::t("dbus_err_ctx_uv"), plane),
                    &r,
                )
                .await;
            }
            Ok(r)
        }
        .await;
        let _ = tx.send(res);
    });
    match rx.await {
        Ok(Ok(s)) => Ok(s),
        Ok(Err(e)) => Err(e.into()),
        Err(e) => Err(e.into()),
    }
}

pub fn set_power_limits_sync(pl1: i32, pl2: i32) {
    spawn_dbus(move |conn| async move {
        if let Ok(proxy) = PowerProxy::new(&conn).await {
            match proxy.set_power_limits(true, pl1, pl2).await {
                Ok(resp) if resp.starts_with("FAIL") => {
                    notify_dbus_error(crate::i18n::t("dbus_err_ctx_rapl_set"), &resp).await;
                }
                Err(e) => {
                    notify_dbus_error(crate::i18n::t("dbus_err_ctx_rapl_set"), &e).await;
                }
                _ => {}
            }
        }
    });
}

pub fn reset_power_limits_sync(pl1: i32, pl2: i32) {
    spawn_dbus(move |conn| async move {
        if let Ok(proxy) = PowerProxy::new(&conn).await {
            match proxy.set_power_limits(false, pl1, pl2).await {
                Ok(resp) if resp.starts_with("FAIL") => {
                    notify_dbus_error(crate::i18n::t("dbus_err_ctx_rapl_reset"), &resp).await;
                }
                Err(e) => {
                    notify_dbus_error(crate::i18n::t("dbus_err_ctx_rapl_reset"), &e).await;
                }
                _ => {}
            }
        }
    });
}

pub fn set_tcc_offset_sync(val: i32) {
    spawn_dbus(move |conn| async move {
        if let Ok(proxy) = UndervoltProxy::new(&conn).await {
            match proxy.set_tcc_offset(val).await {
                Ok(resp) if resp.starts_with("FAIL") => {
                    notify_dbus_error(crate::i18n::t("dbus_err_ctx_tcc"), &resp).await;
                }
                Err(e) => {
                    notify_dbus_error(crate::i18n::t("dbus_err_ctx_tcc"), &e).await;
                }
                _ => {}
            }
        }
    });
}

/// Keep voltage offsets that are on trial (Security step 4).
pub async fn confirm_undervolt_async() -> Result<String, String> {
    let conn = get_conn().await.map_err(|e| e.to_string())?;
    let proxy = UndervoltProxy::new(&conn)
        .await
        .map_err(|e| e.to_string())?;
    proxy.confirm().await.map_err(settings_error_text)
}

pub async fn get_undervolt_state_async() -> Result<String, Box<dyn std::error::Error>> {
    let conn = get_conn().await?;
    let proxy = UndervoltProxy::new(&conn).await?;
    Ok(proxy.get_state().await?)
}

pub async fn get_rgb_state_async() -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let conn = get_conn().await?;
    let proxy = RgbProxy::new(&conn).await?;
    Ok(proxy.get_state().await?)
}

pub fn get_rgb_state_sync() -> String {
    block_with_timeout(500, "{}".to_string(), get_rgb_state_async())
}

pub async fn ping_daemon_async() -> bool {
    matches!(
        tokio::time::timeout(Duration::from_millis(500), get_fan_mode_async()).await,
        Ok(Ok(_))
    )
}

pub fn ping_daemon_sync() -> bool {
    block_with_timeout(500, false, async {
        get_fan_mode_async().await.map(|_| true)
    })
}

pub fn set_per_key_colors_sync(colors: Vec<String>) {
    spawn_dbus(move |conn| async move {
        if let Ok(proxy) = RgbProxy::new(&conn).await {
            let json = serde_json::to_string(&colors).unwrap_or_else(|_| "[]".to_string());
            if let Err(e) = proxy.set_per_key_colors(&json).await {
                notify_dbus_error(crate::i18n::t("dbus_err_ctx_rgb_perkey"), &e).await;
            }
        }
    });
}

pub fn light_key_index_sync(index: u32, hex_color: String) {
    spawn_dbus(move |conn| async move {
        if let Ok(proxy) = RgbProxy::new(&conn).await {
            let _ = proxy.light_key_index(index, &hex_color).await;
        }
    });
}

pub async fn set_battery_limit_config_async(
    enabled: bool,
    stop: u32,
    start: u32,
    off_hold: bool,
) -> Result<String, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    get_runtime().spawn(async move {
        let res = match get_conn().await {
            Ok(conn) => match PlatformProxy::new(&conn).await {
                Ok(proxy) => match proxy
                    .set_battery_limit_config(enabled, stop, start, off_hold)
                    .await
                {
                    Ok(v) => Ok(v),
                    Err(e) => {
                        notify_dbus_error(crate::i18n::t("dbus_err_ctx_bat_limit"), &e).await;
                        Err(format!("{}", e))
                    }
                },
                Err(e) => Err(format!("{}", e)),
            },
            Err(e) => Err(format!("{}", e)),
        };
        let _ = tx.send(res);
    });
    rx.await
        .unwrap_or_else(|_| Err(crate::i18n::t("dbus_err_daemon_aborted").to_string()))
}

pub async fn set_battery_bypass_async(enabled: bool) -> Result<String, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    get_runtime().spawn(async move {
        let res = match get_conn().await {
            Ok(conn) => match PlatformProxy::new(&conn).await {
                Ok(proxy) => match proxy.set_battery_bypass(enabled).await {
                    Ok(v) => Ok(v),
                    Err(e) => {
                        notify_dbus_error(crate::i18n::t("dbus_err_ctx_bat_bypass"), &e).await;
                        Err(format!("{}", e))
                    }
                },
                Err(e) => Err(format!("{}", e)),
            },
            Err(e) => Err(format!("{}", e)),
        };
        let _ = tx.send(res);
    });
    rx.await
        .unwrap_or_else(|_| Err(crate::i18n::t("dbus_err_daemon_aborted").to_string()))
}

pub async fn get_battery_limit_state_async() -> Result<String, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    get_runtime().spawn(async move {
        let res = match get_conn().await {
            Ok(conn) => match PlatformProxy::new(&conn).await {
                Ok(proxy) => proxy
                    .get_battery_limit_state()
                    .await
                    .map_err(|e| format!("{}", e)),
                Err(e) => Err(format!("{}", e)),
            },
            Err(e) => Err(format!("{}", e)),
        };
        let _ = tx.send(res);
    });
    rx.await
        .unwrap_or_else(|_| Err(crate::i18n::t("dbus_err_daemon_aborted").to_string()))
}

#[cfg(test)]
mod runtime_safety_tests {
    use super::*;

    #[test]
    fn block_with_timeout_is_panic_free_from_plain_entered_and_worker_threads() {
        assert_eq!(block_with_timeout(100, 0, async { Ok::<i32, ()>(11) }), 11);

        {
            let _guard = get_runtime().enter();
            assert_eq!(block_with_timeout(100, 0, async { Ok::<i32, ()>(22) }), 22);
        }

        let res = get_runtime().block_on(async {
            get_runtime()
                .spawn(async { block_with_timeout(100, 0, async { Ok::<i32, ()>(33) }) })
                .await
                .unwrap()
        });
        assert_eq!(res, 33);
    }

    #[test]
    fn hardware_specs_cache_hits_within_ttl_and_skips_invalid_fallback() {
        let cache = std::sync::Mutex::new(None);
        let ttl = std::time::Duration::from_secs(30);
        let t0 = std::time::Instant::now();
        let mut calls = 0u32;

        // 1. Transient timeout ("{}") must NOT be cached.
        let fallback = get_hardware_specs_cached_with(&cache, ttl, t0, || {
            calls += 1;
            "{}".to_string()
        });
        assert_eq!(fallback.product_name, "HP Device");
        assert_eq!(calls, 1);

        // 2. Malformed or empty-fields payload must also NOT be cached.
        let empty = get_hardware_specs_cached_with(&cache, ttl, t0, || {
            calls += 1;
            r#"{"product_name":"","cpu_spec":""}"#.to_string()
        });
        assert_eq!(empty.product_name, "HP Device");
        assert_eq!(calls, 2);

        // 3. Valid daemon payload is cached; subsequent calls within 30s reuse it.
        let valid_json = concat!(
            r#"{"product_name":"OMEN 16","board_name":"8D88","#,
            r#""cpu_spec":"Ryzen 9","gpu_spec":"RTX 4070"}"#,
        );
        for sec in [1u64, 5, 10, 20, 29] {
            let later = t0 + std::time::Duration::from_secs(sec);
            let specs = get_hardware_specs_cached_with(&cache, ttl, later, || {
                calls += 1;
                valid_json.to_string()
            });
            assert_eq!(specs.product_name, "OMEN 16");
            assert_eq!(specs.board_name, "8D88");
        }
        assert_eq!(
            calls, 3,
            "5 calls within 30s TTL after valid fetch must reuse cached specs"
        );

        // 4. After TTL expires, cache refreshes.
        let expired = t0 + std::time::Duration::from_secs(31);
        let refreshed_json = r#"{"product_name":"OMEN 16 Refreshed","board_name":"8D88"}"#;
        let refreshed = get_hardware_specs_cached_with(&cache, ttl, expired, || {
            calls += 1;
            refreshed_json.to_string()
        });
        assert_eq!(refreshed.product_name, "OMEN 16 Refreshed");
        assert_eq!(calls, 4);
    }
}
