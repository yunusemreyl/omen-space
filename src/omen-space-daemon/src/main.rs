mod acpi_diagnostics;
mod alerts;
mod authz;
mod auto_updater;
mod battery_limit;
mod bios_checker;
mod capabilities;
mod config;
mod conflict_detector;
pub mod desktop_rgb;
mod ec;
mod evdev_monitor;
mod fan;
mod fan_cleaning;
mod game_automation;
mod gamemode;
mod hid_wizard;
mod history;
mod hotkey_monitor;
mod mux;
mod netapps;
mod netdual;
mod netgames;
mod netprio;
mod netshape;
mod notifier;
mod platform;
mod power;
mod power_automation;
mod privacy;
mod rapl_baseline;
mod rgb;
mod ryzen;
mod security;
mod settings_backup;
mod sysmon;
mod tuning_limits;
mod undervolt;
mod wmi_diagnostics;

#[cfg(test)]
mod tests;

use futures::StreamExt;
use log::{info, warn};
use std::error::Error;
use zbus::connection::Builder;

#[zbus::proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1"
)]
trait Login1Manager {
    fn inhibit(
        &self,
        what: &str,
        who: &str,
        why: &str,
        mode: &str,
    ) -> zbus::Result<zbus::zvariant::OwnedFd>;

    #[zbus(signal)]
    fn prepare_for_sleep(&self, start: bool) -> zbus::Result<()>;
}

async fn acquire_sleep_inhibitor(
    proxy: &Login1ManagerProxy<'_>,
) -> Option<zbus::zvariant::OwnedFd> {
    match proxy
        .inhibit(
            "sleep",
            "omen-space-daemon",
            "Apply battery charge limit before sleep",
            "delay",
        )
        .await
    {
        Ok(fd) => Some(fd),
        Err(e) => {
            warn!("BatteryLimiter: could not acquire logind sleep delay inhibitor: {e}");
            None
        }
    }
}

fn spawn_sleep_monitor(platform_service: platform::PlatformService) {
    tokio::spawn(async move {
        let Ok(conn) = zbus::Connection::system().await else {
            warn!("BatteryLimiter: system bus unavailable for logind sleep monitor");
            return;
        };
        let Ok(proxy) = Login1ManagerProxy::new(&conn).await else {
            warn!("BatteryLimiter: org.freedesktop.login1.Manager proxy unavailable");
            return;
        };
        let Ok(mut stream) = proxy.receive_prepare_for_sleep().await else {
            warn!("BatteryLimiter: failed to subscribe to PrepareForSleep");
            return;
        };

        let mut lock_fd = acquire_sleep_inhibitor(&proxy).await;
        while let Some(sig) = stream.next().await {
            let Ok(args) = sig.args() else {
                continue;
            };
            if args.start {
                info!("PrepareForSleep(true) — applying battery off-state charge policy...");
                platform_service.prepare_for_sleep().await;
                drop(lock_fd.take());
            } else {
                info!("PrepareForSleep(false) — reconciling battery charge limiter after wake...");
                lock_fd = acquire_sleep_inhibitor(&proxy).await;
                platform_service.resume_from_sleep().await;
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn attach_services<'a>(
    builder: Builder<'a>,
    fan_service: &fan::FanService,
    sysmon_service: &sysmon::SysMonInterface,
    power_service: &power::PowerService,
    rgb_service: &rgb::RgbService,
    mux_service: &mux::MuxService,
    platform_service: &platform::PlatformService,
    undervolt_service: &undervolt::UndervoltService,
    ryzen_service: &ryzen::RyzenService,
    game_auto: &game_automation::GameAutomationService,
    settings_service: &settings_backup::SettingsService,
    network_service: &netshape::NetworkService,
    security_service: &security::SecurityService,
) -> zbus::Result<Builder<'a>> {
    builder
        .name("org.hp.omen")?
        .serve_at("/org/hp/omen/Fan", fan_service.clone())?
        .serve_at("/org/hp/omen/SysMon", sysmon_service.clone())?
        .serve_at("/org/hp/omen/Power", power_service.clone())?
        .serve_at("/org/hp/omen/Rgb", rgb_service.clone())?
        .serve_at("/org/hp/omen/Mux", mux_service.clone())?
        .serve_at("/org/hp/omen/Platform", platform_service.clone())?
        .serve_at("/org/hp/omen/Undervolt", undervolt_service.clone())?
        .serve_at("/org/hp/omen/Ryzen", ryzen_service.clone())?
        .serve_at("/org/hp/omen/AppProfiles", game_auto.clone())?
        .serve_at("/org/hp/omen/Settings", settings_service.clone())?
        .serve_at("/org/hp/omen/Network", network_service.clone())?
        .serve_at("/org/hp/omen/Security", security_service.clone())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    // Unprivileged GameMode watcher, spawned by this daemon as the desktop user (#410).
    if std::env::args().nth(1).as_deref() == Some(gamemode::WATCH_ARG) {
        std::process::exit(gamemode::run_watcher().await);
    }
    // Unprivileged helper that scopes GameMode games for the network rules (#458).
    if std::env::args().nth(1).as_deref() == Some(netgames::HELPER_ARG) {
        std::process::exit(netgames::run_helper().await);
    }

    // Promote hotkey and battery limiter transitions to info; RUST_LOG still overrides this.
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(
        "warn,omen_space_daemon::hotkey_monitor=info,omen_space_daemon::battery_limit=info",
    ))
    .init();
    info!("Starting omen-space-daemon v{}", env!("CARGO_PKG_VERSION"));

    // Run startup conflict detection check
    let conflicts = conflict_detector::ConflictDetector::check_conflicts();
    if conflicts.has_conflicts {
        info!("Conflict Check: {}", conflicts.warning_message);
    }

    // Ensure hp_wmi is loaded if not already present so HP WMI hotkeys and sysfs nodes exist
    if !std::path::Path::new("/sys/devices/platform/hp-wmi").exists() {
        let _ = std::process::Command::new("modprobe")
            .arg("hp_wmi")
            .output();
    }

    // Spawn background BIOS update checker (staggered at 10s)
    tokio::spawn(async {
        tokio::time::sleep(tokio::time::Duration::from_secs(10)).await;
        let _ = bios_checker::BiosUpdateChecker::check_for_updates().await;
    });

    // Spawn background application auto-update checker (staggered at 20s)
    tokio::spawn(async {
        tokio::time::sleep(tokio::time::Duration::from_secs(20)).await;
        let _ = auto_updater::AutoUpdateService::check_for_updates().await;
    });

    let fan_service = fan::FanService::new().await?;
    let sysmon_service = sysmon::SysMonInterface::new();
    let power_service = power::PowerService::new().await?;
    let rgb_service = rgb::RgbService::new().await?;
    let mux_service = mux::MuxService::new().await?;
    let platform_service = platform::PlatformService::new().await?;
    let undervolt_service = undervolt::UndervoltService::new().await?;
    let ryzen_service = ryzen::RyzenService::new().await?;

    let game_auto =
        game_automation::GameAutomationService::new(power_service.clone(), fan_service.clone());
    game_auto.start_monitor();
    game_auto.start_gamemode_monitor();

    let settings_service = settings_backup::SettingsService::new(power_service.clone());

    // "Reduce lag under load" (#458): removes leftovers of a crashed run, then
    // applies the saved config (off by default).
    let network_service = netshape::NetworkService::new().await;
    history::init();
    let security_service = security::SecurityService::new();
    network_service.start_monitor();

    let power_auto = power_automation::PowerAutomationService::new(power_service.clone());
    power_auto.start_monitor();

    let _conn = match attach_services(
        Builder::system()?,
        &fan_service,
        &sysmon_service,
        &power_service,
        &rgb_service,
        &mux_service,
        &platform_service,
        &undervolt_service,
        &ryzen_service,
        &game_auto,
        &settings_service,
        &network_service,
        &security_service,
    )?
    .build()
    .await
    {
        Ok(c) => c,
        Err(e) => {
            info!(
                "System bus registration failed ({}), falling back to session bus...",
                e
            );
            authz::disable_for_session_bus();
            attach_services(
                Builder::session()?,
                &fan_service,
                &sysmon_service,
                &power_service,
                &rgb_service,
                &mux_service,
                &platform_service,
                &undervolt_service,
                &ryzen_service,
                &game_auto,
                &settings_service,
                &network_service,
                &security_service,
            )?
            .build()
            .await?
        }
    };

    // Start zero-overhead hotkey monitor
    hotkey_monitor::HotkeyMonitor::start(_conn.clone());

    // Monitor systemd-logind PrepareForSleep so off-state hold & wake reconciliation work across suspend
    spawn_sleep_monitor(platform_service.clone());

    info!("omen-space-daemon successfully registered all microservices & WMI diagnostic engines on D-Bus.");

    let iface_ref = _conn
        .object_server()
        .interface::<_, sysmon::SysMonInterface>("/org/hp/omen/SysMon")
        .await?;
    let signal_ctx = iface_ref.signal_emitter().clone();

    let fan_ref = _conn
        .object_server()
        .interface::<_, fan::FanService>("/org/hp/omen/Fan")
        .await?;
    fan_service.set_signal_ctx(fan_ref.signal_emitter().clone());
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(tokio::time::Duration::from_secs(3)).await;
            let stats = tokio::task::spawn_blocking(sysmon::fetch_system_stats)
                .await
                .unwrap_or_default();
            let json = serde_json::to_string(&stats).unwrap_or_else(|_| "{}".to_string());
            let _ = sysmon::SysMonInterface::telemetry_updated(&signal_ctx, &json).await;
        }
    });

    let shutdown_fut = async {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            let mut sigterm = signal(SignalKind::terminate()).ok();
            let mut sigint = signal(SignalKind::interrupt()).ok();
            tokio::select! {
                _ = async {
                    if let Some(ref mut s) = sigterm {
                        s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {}
                _ = async {
                    if let Some(ref mut s) = sigint {
                        s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {}
            }
        }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
    };

    shutdown_fut.await;
    info!("Shutdown signal received — applying battery off-state charge policy...");
    platform_service.shutdown_battery_limiter().await;
    network_service.shutdown().await;
    // Last: a clean shutdown keeps the undervolt for the next boot.
    undervolt_service.mark_clean_shutdown().await;
    history::flush();

    Ok(())
}
