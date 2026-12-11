//! Security tab, step 6: USB and network alerts (opt-in, alerts only).
//!
//! * **USB:** a desktop notification when a USB device is connected, with
//!   what it presents itself as. A device that acts as a keyboard is
//!   flagged, since that is how "BadUSB" attacks type commands.
//! * **Listening ports:** a notification when a program starts accepting
//!   TCP connections from the network (a listening socket not bound to
//!   loopback), the first time that program/port pair is seen.
//!
//! Both are polled every few seconds from `/sys` and `/proc`. Nothing is
//! blocked by OMEN Space; if USBGuard is installed its state is reported.

use log::{info, warn};
use omen_types::{AlertEntry, AlertsStatus};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

const CONFIG_PATH: &str = "/etc/omen-space/alerts.json";
const KNOWN_PORTS_PATH: &str = "/var/lib/omen-space-daemon/known-listeners.json";
const POLL_SECS: u64 = 3;
const MAX_RECENT: usize = 50;

#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertsConfig {
    pub usb: bool,
    pub listening: bool,
}

impl AlertsConfig {
    fn load() -> Self {
        fs::read_to_string(CONFIG_PATH)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }
    fn save(&self) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(CONFIG_PATH, json).map_err(|e| e.to_string())
    }
}

// ── USB ──────────────────────────────────────────────────────────────────────

/// USB devices (not interfaces, not root hubs) → "vvvv:pppp product".
pub(crate) fn usb_devices(root: &Path) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Ok(rd) = fs::read_dir(root) else {
        return out;
    };
    for e in rd.filter_map(Result::ok) {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.contains(':') || name.starts_with("usb") {
            continue;
        }
        out.insert(name, e.path().display().to_string());
    }
    out
}

fn read(p: &Path) -> String {
    fs::read_to_string(p)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// What a USB device presents itself as, from its interfaces
/// (class/subclass/protocol). Returns (kinds, acts_as_keyboard).
pub(crate) fn classify(interfaces: &[(String, String, String)]) -> (Vec<&'static str>, bool) {
    let mut kinds = BTreeSet::new();
    let mut keyboard = false;
    for (class, sub, proto) in interfaces {
        let k = match class.as_str() {
            "03" if sub == "01" && proto == "01" => {
                keyboard = true;
                "keyboard"
            }
            "03" if sub == "01" && proto == "02" => "mouse",
            "03" => "input device",
            "08" => "storage",
            "01" => "audio",
            "0e" => "camera",
            "02" | "0a" => "network / modem",
            "e0" => "wireless adapter",
            "07" => "printer",
            "09" => "hub",
            "0b" => "smart card reader",
            _ => "other",
        };
        kinds.insert(k);
    }
    (kinds.into_iter().collect(), keyboard)
}

fn usb_details(dev: &Path) -> (String, Vec<&'static str>, bool) {
    let product = read(&dev.join("product"));
    let maker = read(&dev.join("manufacturer"));
    let id = format!(
        "{}:{}",
        read(&dev.join("idVendor")),
        read(&dev.join("idProduct"))
    );
    let name = match (maker.is_empty(), product.is_empty()) {
        (false, false) => format!("{maker} {product}"),
        (true, false) => product,
        _ => format!("USB device {id}"),
    };
    let ifaces: Vec<(String, String, String)> = fs::read_dir(dev)
        .map(|it| {
            it.filter_map(Result::ok)
                .filter(|i| i.file_name().to_string_lossy().contains(':'))
                .map(|i| {
                    let p = i.path();
                    (
                        read(&p.join("bInterfaceClass")),
                        read(&p.join("bInterfaceSubClass")),
                        read(&p.join("bInterfaceProtocol")),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let (kinds, keyboard) = classify(&ifaces);
    (name, kinds, keyboard)
}

// ── Listening sockets ────────────────────────────────────────────────────────

/// (port, inode) of TCP sockets listening on a non-loopback address, from
/// `/proc/net/tcp` or `tcp6` content.
pub(crate) fn parse_listeners(table: &str, v6: bool) -> Vec<(u16, u64)> {
    let mut out = Vec::new();
    for line in table.lines().skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 10 || f[3] != "0A" {
            continue;
        }
        let Some((addr, port)) = f[1].split_once(':') else {
            continue;
        };
        let loopback = if v6 {
            // ::1 (as four little-endian words) or ::ffff:127.x
            addr == "00000000000000000000000001000000"
                || (addr.starts_with("0000000000000000FFFF0000") && addr.ends_with("7F"))
        } else {
            addr.ends_with("7F") // 127.x.x.x, little-endian
        };
        if loopback {
            continue;
        }
        if let (Ok(p), Ok(inode)) = (u16::from_str_radix(port, 16), f[9].parse::<u64>()) {
            out.push((p, inode));
        }
    }
    out
}

/// socket inode → program name, from `/proc/<pid>/fd`.
fn socket_owners(proc_root: &Path, wanted: &BTreeSet<u64>) -> HashMap<u64, String> {
    let mut out = HashMap::new();
    if wanted.is_empty() {
        return out;
    }
    let Ok(rd) = fs::read_dir(proc_root) else {
        return out;
    };
    for p in rd.filter_map(Result::ok) {
        if !p
            .file_name()
            .to_string_lossy()
            .chars()
            .all(|c| c.is_ascii_digit())
        {
            continue;
        }
        let Ok(fds) = fs::read_dir(p.path().join("fd")) else {
            continue;
        };
        for fd in fds.filter_map(Result::ok) {
            let Ok(t) = fs::read_link(fd.path()) else {
                continue;
            };
            let t = t.to_string_lossy();
            if let Some(inode) = t
                .strip_prefix("socket:[")
                .and_then(|r| r.strip_suffix(']'))
                .and_then(|n| n.parse::<u64>().ok())
            {
                if wanted.contains(&inode) {
                    out.insert(inode, read(&p.path().join("comm")));
                }
            }
        }
    }
    out
}

/// Current "program:port" listeners.
fn listeners() -> BTreeSet<String> {
    let mut socks = Vec::new();
    for (file, v6) in [("/proc/net/tcp", false), ("/proc/net/tcp6", true)] {
        if let Ok(t) = fs::read_to_string(file) {
            socks.extend(parse_listeners(&t, v6));
        }
    }
    let inodes: BTreeSet<u64> = socks.iter().map(|(_, i)| *i).collect();
    let owners = socket_owners(Path::new("/proc"), &inodes);
    socks
        .into_iter()
        .map(|(port, inode)| {
            let prog = owners
                .get(&inode)
                .cloned()
                .unwrap_or_else(|| "unknown".into());
            format!("{prog}:{port}")
        })
        .collect()
}

// ── USBGuard ─────────────────────────────────────────────────────────────────

fn usbguard_state() -> Option<String> {
    let out = std::process::Command::new("systemctl")
        .args(["is-active", "usbguard"])
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let installed =
        Path::new("/usr/bin/usbguard").exists() || Path::new("/usr/sbin/usbguard").exists();
    installed.then_some(s)
}

// ── Service state ────────────────────────────────────────────────────────────

pub struct Alerts {
    config: AlertsConfig,
    recent: VecDeque<AlertEntry>,
    known_usb: Option<HashMap<String, String>>,
    known_listeners: BTreeSet<String>,
}

pub type Shared = Arc<Mutex<Alerts>>;

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn start() -> Shared {
    let known_listeners = fs::read_to_string(KNOWN_PORTS_PATH)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let shared = Arc::new(Mutex::new(Alerts {
        config: AlertsConfig::load(),
        recent: VecDeque::new(),
        known_usb: None,
        known_listeners,
    }));
    let s = shared.clone();
    tokio::spawn(async move {
        loop {
            tick(&s).await;
            tokio::time::sleep(Duration::from_secs(POLL_SECS)).await;
        }
    });
    shared
}

async fn push(s: &Shared, kind: &str, title: String, body: String, urgent: bool) {
    info!("Alert ({kind}): {title} — {body}");
    {
        let mut g = s.lock().await;
        g.recent.push_back(AlertEntry {
            time: now(),
            kind: kind.into(),
            title: title.clone(),
            body: body.clone(),
            warning: urgent,
        });
        while g.recent.len() > MAX_RECENT {
            g.recent.pop_front();
        }
    }
    crate::notifier::DesktopNotifier::send_notification(&title, &body, if urgent { 2 } else { 1 })
        .await;
}

async fn tick(s: &Shared) {
    let cfg = s.lock().await.config.clone();

    // USB: always track the current set so enabling later doesn't alert on
    // devices that were already there.
    let now_usb = tokio::task::spawn_blocking(|| usb_devices(Path::new("/sys/bus/usb/devices")))
        .await
        .unwrap_or_default();
    let new_usb: Vec<String> = {
        let mut g = s.lock().await;
        let new = match &g.known_usb {
            Some(k) => now_usb
                .keys()
                .filter(|d| !k.contains_key(*d))
                .cloned()
                .collect(),
            None => vec![],
        };
        g.known_usb = Some(now_usb.clone());
        new
    };
    if cfg.usb {
        for d in new_usb {
            let path = now_usb[&d].clone();
            // Give the kernel a moment to create the interfaces.
            tokio::time::sleep(Duration::from_millis(500)).await;
            let (name, kinds, keyboard) =
                tokio::task::spawn_blocking(move || usb_details(Path::new(&path)))
                    .await
                    .unwrap_or_default();
            let mut body = format!("{} ({})", name, kinds.join(", "));
            if keyboard {
                body.push_str(
                    ". It acts as a keyboard: if you didn't plug in a keyboard, unplug it now.",
                );
            }
            push(s, "usb", "New USB device connected".into(), body, keyboard).await;
        }
    }

    if cfg.listening {
        let cur = tokio::task::spawn_blocking(listeners)
            .await
            .unwrap_or_default();
        let new: Vec<String> = {
            let mut g = s.lock().await;
            let new: Vec<String> = cur.difference(&g.known_listeners).cloned().collect();
            if !new.is_empty() {
                g.known_listeners.extend(new.iter().cloned());
                if let Ok(json) = serde_json::to_string(&g.known_listeners) {
                    if let Err(e) = fs::write(KNOWN_PORTS_PATH, json) {
                        warn!("alerts: could not save known listeners: {e}");
                    }
                }
            }
            new
        };
        for l in new {
            let (prog, port) = l.rsplit_once(':').unwrap_or((&l, ""));
            push(
                s,
                "listening",
                "A program is accepting network connections".into(),
                format!("{prog} is listening on TCP port {port} from the network"),
                false,
            )
            .await;
        }
    }
}

/// Turning "listening" on: remember what is already listening, so only new
/// ones alert.
pub async fn set(s: &Shared, usb: bool, listening: bool) -> Result<(), String> {
    let baseline = if listening {
        Some(
            tokio::task::spawn_blocking(listeners)
                .await
                .unwrap_or_default(),
        )
    } else {
        None
    };
    let mut g = s.lock().await;
    if let (Some(b), false) = (baseline, g.config.listening) {
        g.known_listeners.extend(b);
        let _ = fs::write(
            KNOWN_PORTS_PATH,
            serde_json::to_string(&g.known_listeners).unwrap_or_default(),
        );
    }
    let cfg = AlertsConfig { usb, listening };
    cfg.save()?;
    g.config = cfg;
    Ok(())
}

pub async fn status(s: &Shared) -> AlertsStatus {
    let usbguard = tokio::task::spawn_blocking(usbguard_state)
        .await
        .ok()
        .flatten();
    let g = s.lock().await;
    AlertsStatus {
        usb: g.config.usb,
        listening: g.config.listening,
        usbguard,
        recent: g.recent.iter().rev().cloned().collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn i(c: &str, s: &str, p: &str) -> (String, String, String) {
        (c.into(), s.into(), p.into())
    }

    #[test]
    fn usb_classes() {
        // Logitech receiver: keyboard + mouse + other HID.
        let (k, kb) = classify(&[
            i("03", "01", "01"),
            i("03", "01", "02"),
            i("03", "00", "00"),
        ]);
        assert!(kb);
        assert_eq!(k, vec!["input device", "keyboard", "mouse"]);
        let (k, kb) = classify(&[i("08", "06", "50")]);
        assert!(!kb);
        assert_eq!(k, vec!["storage"]);
        // A "flash drive" that is also a keyboard: the BadUSB pattern.
        let (_, kb) = classify(&[i("08", "06", "50"), i("03", "01", "01")]);
        assert!(kb);
    }

    #[test]
    fn listeners_skip_loopback_and_non_listen() {
        let t = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 0100007F:0277 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 20549 1 0\n\
   1: 00000000:075B 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 31808 1 0\n\
   2: 0A00A8C0:0016 0500A8C0:C350 01 00000000:00000000 00:00000000 00000000     0        0 4444 1 0\n";
        assert_eq!(parse_listeners(t, false), vec![(0x075B, 31808)]);
        let t6 = "  sl  local_address remote_address st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 00000000000000000000000001000000:0277 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 1 1 0\n\
   1: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 2 1 0\n";
        assert_eq!(parse_listeners(t6, true), vec![(8080, 2)]);
    }
}
