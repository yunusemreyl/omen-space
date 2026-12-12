use crate::sysmon::sensors::*;
use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::sync::OnceLock;
fn get_nvidia_dgpu_path() -> Option<std::path::PathBuf> {
    static NVIDIA_PATH: std::sync::OnceLock<Option<std::path::PathBuf>> =
        std::sync::OnceLock::new();
    NVIDIA_PATH
        .get_or_init(|| {
            if let Ok(entries) = std::fs::read_dir("/sys/bus/pci/devices") {
                for entry in entries.flatten() {
                    let path = entry.path();
                    let class = std::fs::read_to_string(path.join("class")).unwrap_or_default();
                    // Class 0x030000 (VGA) or 0x030200 (3D Controller) — ignores audio 0x040300
                    if class.trim().starts_with("0x03") {
                        let vendor =
                            std::fs::read_to_string(path.join("vendor")).unwrap_or_default();
                        if vendor.trim().eq_ignore_ascii_case("0x10de") {
                            return Some(path);
                        }
                    }
                }
            }
            None
        })
        .clone()
}

/// Whether any DRM connector that belongs to the PCI device `pci_dev` reports `connected`.
///
/// Walks `<drm_root>/card*-*` (e.g. `card1-HDMI-A-2`). A connector's `device` link points at its
/// `cardN` node, whose own `device` link points at the PCI function. Reading `status` only
/// returns the kernel's cached connector state; it does not probe the hardware or wake the card.
pub(crate) fn drm_display_connected_in(drm_root: &Path, pci_dev: &Path) -> bool {
    let Ok(pci_dev) = fs::canonicalize(pci_dev) else {
        return false;
    };
    let Ok(entries) = fs::read_dir(drm_root) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return false;
        };
        // Connectors are `card<N>-<type>-<idx>`; skip `cardN`, `renderD*` and `version`.
        if !name.starts_with("card") || !name.contains('-') {
            return false;
        }
        let conn = entry.path();
        let owner = fs::canonicalize(conn.join("device/device"))
            .or_else(|_| fs::canonicalize(conn.join("device")));
        if owner.ok().as_deref() != Some(pci_dev.as_path()) {
            return false;
        }
        fs::read_to_string(conn.join("status")).is_ok_and(|s| s.trim() == "connected")
    })
}

/// Whether a display is connected to an output wired to the NVIDIA dGPU (e.g. the HDMI port on
/// many OMEN laptops). Such a card scans out the display and never runtime-suspends, so sampling
/// it through NVML costs no extra power. Reads /sys only.
pub(crate) fn nvidia_display_connected() -> bool {
    get_nvidia_dgpu_path()
        .is_some_and(|dev| drm_display_connected_in(Path::new("/sys/class/drm"), &dev))
}

/// True for compositor/session processes that hold an idle graphics or compute context on the dGPU.
fn is_desktop_process(pid: u32) -> bool {
    const IGNORED: &[&str] = &[
        "kwin_wayland",
        "kwin_wayland_wr",
        "kwin_x11",
        "Xwayland",
        "Xorg",
        "X",
        "gnome-shell",
        "mutter",
        "plasmashell",
        "Hyprland",
        "sway",
        "weston",
        "cosmic-comp",
        "niri",
        "labwc",
        "wayfire",
    ];
    match fs::read_to_string(format!("/proc/{}/comm", pid)) {
        Ok(name) => IGNORED.contains(&name.trim()),
        Err(_) => false,
    }
}

/// True for a per-GPU NVIDIA device node such as `/dev/nvidia0`. Every process doing real work
/// on the card (GL, Vulkan, CUDA, NVML) opens one; the shared control nodes
/// (`nvidiactl`, `nvidia-modeset`, `nvidia-uvm`) are not counted on their own.
fn is_nvidia_gpu_node(target: &str) -> bool {
    target
        .strip_prefix("/dev/nvidia")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

/// Processes that keep `/dev/nvidia0` open without doing GPU work.
fn is_idle_holder_name(name: &str) -> bool {
    // /proc/<pid>/comm is truncated to 15 bytes.
    const IDLE: &[&str] = &[
        "nvidia-persiste",
        "nvidia-powerd",
        "omen-gui",
        "omen-overlay",
        "gnome-software",
        "gjs",
        "xdg-desktop-por",
        "kded5",
        "kded6",
        "ksmserver",
        "muffin",
        "cinnamon",
        "gala",
        "xfwm4",
        "marco",
        "picom",
        "sddm-greeter",
        "gdm-wayland-ses",
    ];
    IDLE.contains(&name.trim())
}

fn is_idle_holder(pid: u32) -> bool {
    is_desktop_process(pid)
        || fs::read_to_string(format!("/proc/{}/comm", pid))
            .is_ok_and(|name| is_idle_holder_name(&name))
}

/// Returns sorted, deduplicated PIDs of non-idle-holder processes currently holding `/dev/nvidia[0-9]+`.
/// Uses only /proc, so it is safe to call while the card is idle.
pub(crate) fn dgpu_client_pids() -> Vec<u32> {
    let me = std::process::id();
    let Ok(procs) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut pids = Vec::new();
    for entry in procs.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == me {
            continue;
        }
        let Ok(fds) = fs::read_dir(entry.path().join("fd")) else {
            continue;
        };
        let holds_gpu = fds.flatten().any(|fd| {
            fs::read_link(fd.path())
                .ok()
                .and_then(|t| t.to_str().map(is_nvidia_gpu_node))
                .unwrap_or(false)
        });
        if holds_gpu && !is_idle_holder(pid) {
            pids.push(pid);
        }
    }
    pids.sort_unstable();
    pids.dedup();
    pids
}

/// Whether any process other than this daemon, desktop/session idle holders, or NVIDIA system daemons
/// has the dGPU open. Uses only /proc, so it is safe to call while the card is idle.
pub fn has_dgpu_clients() -> bool {
    !dgpu_client_pids().is_empty()
}

/// Tracks PIDs that held `/dev/nvidia[0-9]+` open while NVML reported zero active
/// graphics/compute clients, backing off repeated NVML probes exponentially so
/// idle FD holders cannot keep the card awake in D0.
#[derive(Debug, Default)]
struct IdleFdTracker {
    last_idle_pids: Vec<u32>,
    consecutive_idle: u32,
    next_probe_at: Option<std::time::Instant>,
}

impl IdleFdTracker {
    fn backoff_duration(consecutive_idle: u32) -> std::time::Duration {
        let secs = match consecutive_idle {
            0 | 1 => 15,
            2 => 30,
            3 => 60,
            _ => 120,
        };
        std::time::Duration::from_secs(secs)
    }

    /// Returns `true` when `pids` contains no new PID outside `last_idle_pids` and the
    /// backoff window has not yet elapsed. Any newly launched PID bypasses backoff immediately.
    fn should_skip_probe(&self, pids: &[u32], now: std::time::Instant) -> bool {
        if self.consecutive_idle == 0 {
            return false;
        }
        let has_new_pid = pids.iter().any(|p| !self.last_idle_pids.contains(p));
        if has_new_pid {
            return false;
        }
        self.next_probe_at.is_some_and(|until| now < until)
    }

    fn record_idle(&mut self, pids: Vec<u32>, now: std::time::Instant) {
        self.consecutive_idle = self.consecutive_idle.saturating_add(1);
        self.last_idle_pids = pids;
        self.next_probe_at = Some(now + Self::backoff_duration(self.consecutive_idle));
    }

    fn clear(&mut self) {
        self.last_idle_pids.clear();
        self.consecutive_idle = 0;
        self.next_probe_at = None;
    }
}

static IDLE_FD_TRACKER: Mutex<IdleFdTracker> = Mutex::new(IdleFdTracker {
    last_idle_pids: Vec::new(),
    consecutive_idle: 0,
    next_probe_at: None,
});

/// Drops the cached NVML instance (nvmlShutdown) from the worker thread, acquiring the lock reliably.
pub(crate) fn release_nvml() {
    if let Some(lock) = NVML_INSTANCE.get() {
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        *guard = None;
    }
}

/// Non-blocking NVML release for caller threads that must never stall during D3cold transitions.
pub(crate) fn try_release_nvml() {
    if let Some(lock) = NVML_INSTANCE.get() {
        if let Ok(mut guard) = lock.try_lock() {
            *guard = None;
        }
    }
}

pub fn check_nvidia_state() -> Option<bool> {
    if let Some(path) = get_nvidia_dgpu_path() {
        let status_path = path.join("power/runtime_status");
        if let Ok(status) = fs::read_to_string(status_path) {
            return Some(status.trim() == "active");
        }
    }
    None
}

#[derive(Clone)]
pub struct GpuMetrics {
    pub has_clients: bool,
    /// A display on an NVIDIA-wired output is connected, so the card stays in D0 anyway and is
    /// sampled even without non-desktop clients.
    pub display_attached: bool,
    pub temp: Option<i32>,
    pub power: Option<f64>,
    pub util: Option<f64>,
    /// Graphics clock in MHz, read only while NVML is already being sampled.
    pub clock_mhz: Option<f64>,
}

static NVML_INSTANCE: OnceLock<Mutex<Option<nvml_wrapper::Nvml>>> = OnceLock::new();
static CACHED_GPU_METRICS: Mutex<Option<(GpuMetrics, std::time::Instant)>> = Mutex::new(None);
static FETCHING_GPU: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Keeps `libnvidia-ml.so.1` mapped in process memory after the first successful
/// `Nvml::init()`. NVIDIA's NVML shared library allocates an internal `eventfd`
/// during initialization that is not closed on `nvmlShutdown()` or `dlclose()`,
/// so repeated `Nvml::init()` / `Drop` cycles leak one `eventfd` per cycle until
/// `RLIMIT_NOFILE` (`EMFILE`) is exhausted. Holding an extra `dlopen` reference
/// avoids unloading the library while still letting `nvmlShutdown()` release all
/// `/dev/nvidia*` handles for D3cold.
fn pin_nvml_library() {
    #[cfg(target_os = "linux")]
    {
        static NVML_PIN: OnceLock<usize> = OnceLock::new();
        NVML_PIN.get_or_init(|| unsafe {
            libc::dlopen(c"libnvidia-ml.so.1".as_ptr(), libc::RTLD_LAZY) as usize
        });
    }
}

fn init_nvml() -> Option<nvml_wrapper::Nvml> {
    let nvml = nvml_wrapper::Nvml::init().ok()?;
    pin_nvml_library();
    Some(nvml)
}

pub fn fetch_gpu_metrics_with_timeout() -> Option<GpuMetrics> {
    // 1. Check if cached metrics are still fresh (< 1500ms) to avoid querying NVML every second
    {
        if let Ok(guard) = CACHED_GPU_METRICS.lock() {
            if let Some((ref cached, ref timestamp)) = *guard {
                if timestamp.elapsed() < std::time::Duration::from_millis(1500) {
                    return Some(cached.clone());
                }
            }
        }
    }

    // 2. Prevent thread accumulation: if a query is already in progress, return cached or None
    if FETCHING_GPU
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
        )
        .is_err()
    {
        if let Ok(guard) = CACHED_GPU_METRICS.lock() {
            return guard.as_ref().map(|(c, _)| c.clone());
        }
        return None;
    }

    let (tx, rx) = std::sync::mpsc::channel();

    std::thread::spawn(move || {
        // Ensure flag is reset when thread finishes
        struct FetchGuard;
        impl Drop for FetchGuard {
            fn drop(&mut self) {
                FETCHING_GPU.store(false, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let _guard = FetchGuard;

        // CRITICAL BATTERY SAVER: Do not wake the GPU if it is runtime suspended.
        if check_nvidia_state() == Some(false) {
            release_nvml();
            if let Ok(mut tracker) = IDLE_FD_TRACKER.lock() {
                tracker.clear();
            }
            let res = GpuMetrics {
                has_clients: false,
                display_attached: false,
                temp: None,
                power: None,
                util: None,
                clock_mhz: None,
            };
            let _ = tx.send(res.clone());
            if let Ok(mut c_guard) = CACHED_GPU_METRICS.lock() {
                *c_guard = Some((res, std::time::Instant::now()));
            }
            return;
        }

        // Look for real dGPU clients in /proc before touching NVML. Reading fd links never
        // keeps the card busy, but NVML queries do: polling it while the card was idle-but-awake
        // kept it from staying idle long enough to reach runtime D3.
        let pids = dgpu_client_pids();
        // A connected display keeps the card in D0 regardless, so the idle-probe backoff (which
        // exists to let the card suspend) does not apply.
        let display_attached = nvidia_display_connected();
        let skip_for_backoff = if display_attached {
            false
        } else if pids.is_empty() {
            if let Ok(mut tracker) = IDLE_FD_TRACKER.lock() {
                tracker.clear();
            }
            true
        } else {
            IDLE_FD_TRACKER
                .lock()
                .map(|tracker| tracker.should_skip_probe(&pids, std::time::Instant::now()))
                .unwrap_or(false)
        };
        if skip_for_backoff {
            release_nvml();
            let res = GpuMetrics {
                has_clients: false,
                display_attached: false,
                temp: None,
                power: None,
                util: None,
                clock_mhz: None,
            };
            let _ = tx.send(res.clone());
            if let Ok(mut c_guard) = CACHED_GPU_METRICS.lock() {
                *c_guard = Some((res, std::time::Instant::now()));
            }
            return;
        }

        // Initialized only while clients exist (or a display keeps the card awake) and released
        // when they go away, so the daemon holds no NVML handles on an idle card.
        let nvml_lock = NVML_INSTANCE.get_or_init(|| Mutex::new(None));

        // Use try_lock() to avoid piling up threads if one is blocked in D3cold/D0 transition
        if let Ok(mut nvml_guard) = nvml_lock.try_lock() {
            if nvml_guard.is_none() {
                *nvml_guard = init_nvml();
            }
            let mut idle = false;
            if let Some(nvml) = nvml_guard.as_mut() {
                if let Ok(device) = nvml.device_by_index(0) {
                    // Desktop compositors keep an idle graphics/compute context open on the dGPU even
                    // when the iGPU renders the desktop. Counting them as "clients" means
                    // the idle cooldown never arms and NVML polling keeps the card in D0.
                    let gfx = device
                        .running_graphics_processes()
                        .map(|v| v.iter().filter(|p| !is_desktop_process(p.pid)).count())
                        .unwrap_or(0);
                    let comp = device
                        .running_compute_processes()
                        .map(|v| v.iter().filter(|p| !is_desktop_process(p.pid)).count())
                        .unwrap_or(0);
                    let has_clients = (gfx + comp) > 0;

                    let mut temp = None;
                    let mut power = None;
                    let mut util = None;
                    let mut clock_mhz = None;

                    if has_clients || display_attached {
                        if let Ok(mut tracker) = IDLE_FD_TRACKER.lock() {
                            tracker.clear();
                        }
                        if let Ok(u) = device.utilization_rates() {
                            util = Some(u.gpu as f64 / 100.0);
                        }
                        if let Ok(t) = device.temperature(
                            nvml_wrapper::enum_wrappers::device::TemperatureSensor::Gpu,
                        ) {
                            temp = Some(t as i32);
                        }
                        if let Ok(p) = device.power_usage() {
                            power = Some(p as f64 / 1000.0);
                        }
                        if let Ok(c) =
                            device.clock_info(nvml_wrapper::enum_wrappers::device::Clock::Graphics)
                        {
                            clock_mhz = Some(c as f64);
                        }
                    } else if let Ok(mut tracker) = IDLE_FD_TRACKER.lock() {
                        tracker.record_idle(pids, std::time::Instant::now());
                    }
                    idle = !has_clients && !display_attached;
                    let res = GpuMetrics {
                        has_clients,
                        display_attached,
                        temp,
                        power,
                        util,
                        clock_mhz,
                    };
                    let _ = tx.send(res.clone());
                    if let Ok(mut c_guard) = CACHED_GPU_METRICS.lock() {
                        *c_guard = Some((res, std::time::Instant::now()));
                    }
                }
            }
            if idle {
                *nvml_guard = None;
            }
        }
    });

    let res = rx.recv_timeout(std::time::Duration::from_millis(500)).ok();
    if res.is_none() {
        if let Ok(guard) = CACHED_GPU_METRICS.lock() {
            return guard.as_ref().map(|(c, _)| c.clone());
        }
    }
    res
}

pub fn get_safe_gpu_temp() -> f64 {
    let nvidia_state = check_nvidia_state();
    let is_nvidia_awake = nvidia_state.unwrap_or(false);

    // If card is already asleep in D3cold, return 0.0 without touching it
    if !is_nvidia_awake {
        return 0.0;
    }

    // Check if we are in an intentional quiet window to let the driver enter D3cold
    {
        let guard = GPU_IDLE_COOLDOWN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(until) = *guard {
            if std::time::Instant::now() < until {
                return 0.0;
            }
        }
    }

    let mut gpu_temp = 0.0;
    let has_active_clients;

    // Check for actual running 3D or compute processes with timeout
    // to prevent hanging Tokio's blocking pool during NVIDIA power state transitions
    if let Some(metrics) = fetch_gpu_metrics_with_timeout() {
        has_active_clients = metrics.has_clients || metrics.display_attached;
        if let Some(t) = metrics.temp {
            gpu_temp = t as f64;
        }
        if has_active_clients {
            // Active game/render client: clear cooldown
            let mut guard = GPU_IDLE_COOLDOWN.lock().unwrap_or_else(|e| e.into_inner());
            *guard = None;
        } else {
            // Card is awake in D0, but zero applications are using it.
            // Arm 12s quiet window so the kernel's autosuspend timer can finish cleanly.
            let mut guard = GPU_IDLE_COOLDOWN.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(std::time::Instant::now() + std::time::Duration::from_secs(12));
        }
    } else {
        return 0.0;
    }

    gpu_temp
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Builds a fake sysfs tree shaped like the real one on an OMEN 15 with an i915 iGPU
    /// (`0000:00:02.0`, card2) and an NVIDIA dGPU (`0000:01:00.0`, card1), and returns
    /// `(drm_root, igpu_dev, dgpu_dev)`.
    fn fake_drm_tree(tag: &str, statuses: &[(&str, &str)]) -> (PathBuf, PathBuf, PathBuf) {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!(
            "omen-gpu-drm-{}-{}-{:?}",
            tag,
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&root);
        let igpu = root.join("devices/pci0000:00/0000:00:02.0");
        let dgpu = root.join("devices/pci0000:00/0000:00:01.0/0000:01:00.0");
        let drm_root = root.join("class/drm");
        fs::create_dir_all(&drm_root).unwrap();
        for (dev, card) in [(&igpu, "card2"), (&dgpu, "card1")] {
            let card_dir = dev.join("drm").join(card);
            fs::create_dir_all(&card_dir).unwrap();
            symlink(dev, card_dir.join("device")).unwrap();
            symlink(&card_dir, drm_root.join(card)).unwrap();
        }
        fs::write(drm_root.join("version"), "drm 1.1.0\n").unwrap();
        for (conn, status) in statuses {
            let (card, dev) = if conn.starts_with("card1-") {
                ("card1", &dgpu)
            } else {
                ("card2", &igpu)
            };
            let card_dir = dev.join("drm").join(card);
            let conn_dir = card_dir.join(conn);
            fs::create_dir_all(&conn_dir).unwrap();
            symlink(&card_dir, conn_dir.join("device")).unwrap();
            fs::write(conn_dir.join("status"), format!("{status}\n")).unwrap();
            symlink(&conn_dir, drm_root.join(conn)).unwrap();
        }
        (drm_root, igpu, dgpu)
    }

    #[test]
    fn drm_display_connected_on_nvidia_output() {
        let (drm, igpu, dgpu) = fake_drm_tree(
            "nvidia",
            &[
                ("card1-HDMI-A-2", "connected"),
                ("card1-eDP-2", "disconnected"),
                ("card2-eDP-1", "connected"),
            ],
        );
        assert!(drm_display_connected_in(&drm, &dgpu));
        assert!(drm_display_connected_in(&drm, &igpu));

        let _ = fs::remove_dir_all(drm.join("../.."));
    }

    #[test]
    fn drm_display_connected_on_igpu_only() {
        let (drm, igpu, dgpu) = fake_drm_tree(
            "igpu",
            &[
                ("card1-HDMI-A-2", "disconnected"),
                ("card1-DP-2", "disconnected"),
                ("card2-eDP-1", "connected"),
                ("card2-HDMI-A-1", "connected"),
            ],
        );
        assert!(!drm_display_connected_in(&drm, &dgpu));
        assert!(drm_display_connected_in(&drm, &igpu));

        let _ = fs::remove_dir_all(drm.join("../.."));
    }

    #[test]
    fn drm_display_all_disconnected_or_missing() {
        let (drm, _igpu, dgpu) = fake_drm_tree(
            "none",
            &[
                ("card1-HDMI-A-2", "disconnected"),
                ("card1-DP-3", "unknown"),
                ("card2-eDP-1", "disconnected"),
            ],
        );
        assert!(!drm_display_connected_in(&drm, &dgpu));
        assert!(!drm_display_connected_in(
            &drm.join("does-not-exist"),
            &dgpu
        ));
        assert!(!drm_display_connected_in(&drm, &drm.join("no-such-device")));

        let _ = fs::remove_dir_all(drm.join("../.."));
    }

    #[test]
    fn test_is_desktop_process() {
        // Non-existent PID returns false
        assert!(!is_desktop_process(999_999_999));
        // Current process (cargo test runner) is not a desktop compositor
        assert!(!is_desktop_process(std::process::id()));
    }

    #[test]
    fn test_is_nvidia_gpu_node() {
        assert!(is_nvidia_gpu_node("/dev/nvidia0"));
        assert!(is_nvidia_gpu_node("/dev/nvidia12"));
        assert!(!is_nvidia_gpu_node("/dev/nvidiactl"));
        assert!(!is_nvidia_gpu_node("/dev/nvidia-modeset"));
        assert!(!is_nvidia_gpu_node("/dev/nvidia-uvm"));
        assert!(!is_nvidia_gpu_node("/dev/nvidia"));
        assert!(!is_nvidia_gpu_node("/dev/dri/renderD129"));
        assert!(!is_nvidia_gpu_node("/dev/nvidia0 (deleted)"));
    }

    #[test]
    fn test_has_dgpu_clients_ignores_self() {
        // The test runner holds no NVIDIA nodes; on a machine without an NVIDIA GPU nothing does.
        if !std::path::Path::new("/dev/nvidia0").exists() {
            assert!(!has_dgpu_clients());
        }
    }

    #[test]
    fn test_is_idle_holder_name() {
        assert!(is_idle_holder_name("nvidia-persiste"));
        assert!(is_idle_holder_name("nvidia-powerd"));
        assert!(is_idle_holder_name("omen-gui"));
        assert!(is_idle_holder_name("omen-overlay"));
        assert!(is_idle_holder_name("gnome-software"));
        assert!(is_idle_holder_name("gjs"));
        assert!(is_idle_holder_name("xdg-desktop-por"));
        assert!(!is_idle_holder_name("steam"));
        assert!(!is_idle_holder_name("cyberpunk2077"));
    }

    #[test]
    fn test_idle_fd_tracker_exponential_backoff_and_new_pid_bypass() {
        let t0 = std::time::Instant::now();
        let mut tracker = IdleFdTracker::default();

        // Initially no skip
        assert!(!tracker.should_skip_probe(&[100], t0));

        // 1st idle -> 15s backoff
        tracker.record_idle(vec![100], t0);
        assert!(tracker.should_skip_probe(&[100], t0 + std::time::Duration::from_secs(14)));
        assert!(!tracker.should_skip_probe(&[100], t0 + std::time::Duration::from_secs(15)));

        // Subset of idle PIDs still skips within backoff
        assert!(tracker.should_skip_probe(&[], t0 + std::time::Duration::from_secs(5)));

        // New PID bypasses backoff immediately
        assert!(!tracker.should_skip_probe(&[100, 200], t0 + std::time::Duration::from_secs(1)));

        // Exponential escalation: 30s, 60s, 120s cap
        tracker.record_idle(vec![100], t0);
        assert!(tracker.should_skip_probe(&[100], t0 + std::time::Duration::from_secs(29)));
        assert!(!tracker.should_skip_probe(&[100], t0 + std::time::Duration::from_secs(30)));

        tracker.record_idle(vec![100], t0);
        assert!(tracker.should_skip_probe(&[100], t0 + std::time::Duration::from_secs(59)));
        assert!(!tracker.should_skip_probe(&[100], t0 + std::time::Duration::from_secs(60)));

        tracker.record_idle(vec![100], t0);
        assert!(tracker.should_skip_probe(&[100], t0 + std::time::Duration::from_secs(119)));
        assert!(!tracker.should_skip_probe(&[100], t0 + std::time::Duration::from_secs(120)));

        tracker.record_idle(vec![100], t0);
        assert!(!tracker.should_skip_probe(&[100], t0 + std::time::Duration::from_secs(120)));

        tracker.clear();
        assert!(!tracker.should_skip_probe(&[100], t0));
    }

    #[cfg(target_os = "linux")]
    fn count_open_fds_matching(needle: &str) -> usize {
        let Ok(entries) = fs::read_dir("/proc/self/fd") else {
            return 0;
        };
        entries
            .flatten()
            .filter(|entry| {
                fs::read_link(entry.path())
                    .ok()
                    .and_then(|t| t.to_str().map(|s| s.contains(needle)))
                    .unwrap_or(false)
            })
            .count()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_nvml_init_drop_does_not_leak_eventfd() {
        // Skip gracefully on systems/CI without an NVIDIA driver or libnvidia-ml.so.1.
        let Some(first) = init_nvml() else {
            return;
        };
        drop(first);

        let eventfd_baseline = count_open_fds_matching("eventfd");
        let nvidia_baseline = count_open_fds_matching("/dev/nvidia");
        for _ in 0..30 {
            let nvml = init_nvml().expect("NVML re-init should succeed");
            drop(nvml);
        }
        let eventfd_after = count_open_fds_matching("eventfd");
        let nvidia_after = count_open_fds_matching("/dev/nvidia");
        assert_eq!(
            nvidia_after, nvidia_baseline,
            "dropping Nvml should still release /dev/nvidia* handles"
        );
        // Allow up to 4 transient eventfds in case parallel Tokio tests run concurrently;
        // without the pin, 30 cycles leak ~30 eventfds deterministically.
        assert!(
            eventfd_after <= eventfd_baseline + 4,
            "repeated NVML init/drop leaked eventfds: baseline={eventfd_baseline}, after={eventfd_after}"
        );
    }
}
