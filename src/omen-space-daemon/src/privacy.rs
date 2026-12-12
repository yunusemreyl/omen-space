//! Security tab, step 5: camera privacy.
//!
//! "Camera off" de-authorizes the built-in webcam at the USB level
//! (`/sys/bus/usb/devices/<dev>/authorized = 0`): the kernel unbinds its
//! driver and no app can open it until it is authorized again. The choice is
//! saved and re-applied at daemon start. Rebooting without the daemon (or
//! uninstalling) brings the camera back, since the kernel authorizes devices
//! again when they are re-enumerated.
//!
//! "Camera in use" lists the processes holding `/dev/video*` open.
//!
//! The microphone is per user (PipeWire), so the GUI mutes it itself.

use log::{info, warn};
use omen_types::PrivacyStatus;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

const CONFIG_PATH: &str = "/etc/omen-space/privacy.json";
/// USB interface class: Video.
const USB_CLASS_VIDEO: &str = "0e";

#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrivacyConfig {
    pub camera_disabled: bool,
    /// "vvvv:pppp" of the camera that was turned off, to find it again while
    /// it is de-authorized (its interfaces are gone then).
    pub camera_id: Option<String>,
}

impl PrivacyConfig {
    pub fn load() -> Self {
        fs::read_to_string(CONFIG_PATH)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        if let Some(dir) = Path::new(CONFIG_PATH).parent() {
            let _ = fs::create_dir_all(dir);
        }
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(CONFIG_PATH, json).map_err(|e| e.to_string())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Camera {
    pub path: PathBuf,
    pub id: String,
    pub name: String,
    pub authorized: bool,
}

fn read(p: &Path) -> String {
    fs::read_to_string(p)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// Built-in USB cameras under `usb_root` (`/sys/bus/usb/devices`): a device
/// that is not removable ("fixed") with a Video interface, or, while
/// de-authorized, the device whose id matches `known_id`.
pub fn find_cameras(usb_root: &Path, known_id: Option<&str>) -> Vec<Camera> {
    let Ok(rd) = fs::read_dir(usb_root) else {
        return vec![];
    };
    let mut out = Vec::new();
    for e in rd.filter_map(Result::ok) {
        let name = e.file_name().to_string_lossy().into_owned();
        // Interfaces ("1-6:1.0") and root hubs ("usb1") are not devices.
        if name.contains(':') || name.starts_with("usb") {
            continue;
        }
        let dev = e.path();
        let id = format!(
            "{}:{}",
            read(&dev.join("idVendor")),
            read(&dev.join("idProduct"))
        );
        let authorized = read(&dev.join("authorized")) != "0";
        let has_video = fs::read_dir(&dev)
            .map(|it| {
                it.filter_map(Result::ok).any(|i| {
                    i.file_name().to_string_lossy().contains(':')
                        && read(&i.path().join("bInterfaceClass")) == USB_CLASS_VIDEO
                })
            })
            .unwrap_or(false);
        let fixed = read(&dev.join("removable")) == "fixed";
        let is_known = !authorized && known_id == Some(id.as_str());
        if (has_video && fixed) || is_known {
            out.push(Camera {
                path: dev,
                name: read(&e.path().join("product")),
                id,
                authorized,
            });
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// Programs that have a `/dev/video*` node open, from `/proc` (sorted, unique).
pub fn camera_users(proc_root: &Path) -> Vec<String> {
    let mut users = Vec::new();
    let Ok(rd) = fs::read_dir(proc_root) else {
        return users;
    };
    for p in rd.filter_map(Result::ok) {
        let pid = p.file_name();
        if !pid.to_string_lossy().chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let Ok(fds) = fs::read_dir(p.path().join("fd")) else {
            continue;
        };
        let uses = fds.filter_map(Result::ok).any(|fd| {
            fs::read_link(fd.path())
                .map(|t| t.to_string_lossy().starts_with("/dev/video"))
                .unwrap_or(false)
        });
        if uses {
            let comm = read(&p.path().join("comm"));
            if !comm.is_empty() && !users.contains(&comm) {
                users.push(comm);
            }
        }
    }
    users.sort();
    users
}

fn set_authorized(cam: &Camera, on: bool) -> Result<(), String> {
    fs::write(cam.path.join("authorized"), if on { "1" } else { "0" })
        .map_err(|e| format!("{}: {e}", cam.path.display()))
}

pub fn status(cfg: &PrivacyConfig) -> PrivacyStatus {
    let cams = find_cameras(Path::new("/sys/bus/usb/devices"), cfg.camera_id.as_deref());
    let cam = cams.first();
    PrivacyStatus {
        camera_present: cam.is_some(),
        camera_enabled: cam.is_some_and(|c| c.authorized),
        camera_name: cam.map(|c| c.name.clone()).unwrap_or_default(),
        camera_users: camera_users(Path::new("/proc")),
    }
}

/// Turn the built-in camera(s) on or off and save the choice.
pub fn set_camera_enabled(cfg: &mut PrivacyConfig, enabled: bool) -> Result<(), String> {
    let cams = find_cameras(Path::new("/sys/bus/usb/devices"), cfg.camera_id.as_deref());
    if cams.is_empty() {
        return Err("No built-in camera found".to_string());
    }
    for c in &cams {
        set_authorized(c, enabled)?;
    }
    cfg.camera_disabled = !enabled;
    cfg.camera_id = if enabled {
        None
    } else {
        cams.first().map(|c| c.id.clone())
    };
    cfg.save()?;
    info!(
        "Privacy: camera {} ({})",
        if enabled { "on" } else { "off" },
        cams.iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(())
}

/// At daemon start: keep the camera off if the user turned it off.
pub fn apply_saved(cfg: &PrivacyConfig) {
    if !cfg.camera_disabled {
        return;
    }
    for c in find_cameras(Path::new("/sys/bus/usb/devices"), cfg.camera_id.as_deref()) {
        if c.authorized {
            match set_authorized(&c, false) {
                Ok(()) => info!("Privacy: camera kept off ({})", c.name),
                Err(e) => warn!("Privacy: could not turn the camera off: {e}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("omen-priv-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn dev(
        root: &Path,
        name: &str,
        id: (&str, &str),
        removable: &str,
        iface: Option<&str>,
        auth: &str,
    ) {
        let d = root.join(name);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("idVendor"), id.0).unwrap();
        fs::write(d.join("idProduct"), id.1).unwrap();
        fs::write(d.join("removable"), removable).unwrap();
        fs::write(d.join("authorized"), auth).unwrap();
        fs::write(d.join("product"), format!("{name} product")).unwrap();
        if let Some(class) = iface {
            let i = d.join(format!("{name}:1.0"));
            fs::create_dir_all(&i).unwrap();
            fs::write(i.join("bInterfaceClass"), class).unwrap();
        }
    }

    #[test]
    fn finds_only_the_built_in_camera() {
        let root = tmp("cams");
        dev(
            &root,
            "1-6",
            ("30c9", "000e"),
            "fixed\n",
            Some("0e\n"),
            "1\n",
        );
        dev(&root, "1-4", ("1038", "22a1"), "removable", Some("01"), "1"); // headset
        dev(&root, "1-3", ("046d", "0825"), "removable", Some("0e"), "1"); // USB webcam
        fs::create_dir_all(root.join("usb1")).unwrap();
        let c = find_cameras(&root, None);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].id, "30c9:000e");
        assert!(c[0].authorized);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn finds_a_deauthorized_camera_by_id() {
        let root = tmp("off");
        // De-authorized: no interfaces left.
        dev(&root, "1-6", ("30c9", "000e"), "fixed", None, "0");
        assert!(find_cameras(&root, None).is_empty());
        let c = find_cameras(&root, Some("30c9:000e"));
        assert_eq!(c.len(), 1);
        assert!(!c[0].authorized);
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn lists_programs_using_the_camera() {
        let root = tmp("proc");
        for (pid, comm, target) in [
            ("100", "zoom", "/dev/video0"),
            ("101", "firefox", "/dev/null"),
            ("102", "zoom", "/dev/video1"),
        ] {
            let p = root.join(pid);
            fs::create_dir_all(p.join("fd")).unwrap();
            fs::write(p.join("comm"), format!("{comm}\n")).unwrap();
            std::os::unix::fs::symlink(target, p.join("fd/3")).unwrap();
        }
        fs::create_dir_all(root.join("self")).unwrap();
        assert_eq!(camera_users(&root), vec!["zoom".to_string()]);
        let _ = fs::remove_dir_all(&root);
    }
}
