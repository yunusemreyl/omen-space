//! Security tab, step 1: read-only security status.
//!
//! `org.hp.omen.Security` reports what protects this machine (Secure Boot,
//! signed modules, TPM, kernel lockdown, CPU mitigations, BIOS / firmware
//! updates, disk encryption, firewall). Nothing here changes the system.
//!
//! Local checks are cheap and run on every `GetStatus`. The firmware check
//! (fwupd) can take seconds, so it only runs on `CheckOnline` and its result
//! is cached in memory.

use log::info;
use omen_types::{SecurityCheck, SecurityLevel, SecurityStatus};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;
use zbus::interface;

const EFI_GLOBAL_GUID: &str = "8be4df61-93ca-11d2-aa0d-00e098032b8c";

/// OMEN Space's own kernel modules (`modinfo` names).
const OWN_MODULES: &[&str] = &["hp_wmi", "hp_omen_extra"];

/// Signing keys setup.sh / DKMS may use, first existing one wins.
const MOK_CANDIDATES: &[&str] = &[
    "/var/lib/omen-space/mok/MOK.der",
    "/var/lib/shim-signed/mok/MOK.der",
    "/var/lib/dkms/mok.pub",
];

fn check(
    id: &str,
    level: SecurityLevel,
    value: impl Into<String>,
    details: Vec<String>,
) -> SecurityCheck {
    SecurityCheck {
        id: id.to_string(),
        level,
        value: value.into(),
        details,
    }
}

/// Run a command with a timeout; `None` if it is missing, fails to start or
/// times out. Stdout only.
fn run(cmd: &str, args: &[&str], timeout: Duration) -> Option<(bool, String)> {
    let mut child = Command::new(cmd)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let out = child.wait_with_output().ok()?;
    Some((
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    ))
}

fn which(cmd: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(cmd).is_file()))
        .unwrap_or(false)
}

// ── Secure Boot ──────────────────────────────────────────────────────────────

/// efivarfs content: 4 attribute bytes, then the value byte.
pub(crate) fn parse_efi_bool(raw: &[u8]) -> Option<bool> {
    (raw.len() >= 5).then(|| raw[4] == 1)
}

fn secure_boot_enabled(root: &Path) -> Option<bool> {
    let p = root.join(format!(
        "sys/firmware/efi/efivars/SecureBoot-{}",
        EFI_GLOBAL_GUID
    ));
    parse_efi_bool(&fs::read(p).ok()?)
}

fn check_secure_boot(root: &Path) -> SecurityCheck {
    if !root.join("sys/firmware/efi").exists() {
        return check(
            "secure_boot",
            SecurityLevel::Warn,
            "Legacy BIOS boot",
            vec![],
        );
    }
    let setup_mode = fs::read(root.join(format!(
        "sys/firmware/efi/efivars/SetupMode-{}",
        EFI_GLOBAL_GUID
    )))
    .ok()
    .and_then(|r| parse_efi_bool(&r));
    match secure_boot_enabled(root) {
        Some(true) => check("secure_boot", SecurityLevel::Ok, "Enabled", vec![]),
        Some(false) if setup_mode == Some(true) => check(
            "secure_boot",
            SecurityLevel::Warn,
            "Disabled (Setup Mode)",
            vec![],
        ),
        Some(false) => check("secure_boot", SecurityLevel::Warn, "Disabled", vec![]),
        None => check("secure_boot", SecurityLevel::Unknown, "", vec![]),
    }
}

// ── Module signing ───────────────────────────────────────────────────────────

/// Result of `mokutil --test-key`: `Some(true)` enrolled.
pub(crate) fn parse_mok_test(out: &str) -> Option<bool> {
    let l = out.to_lowercase();
    if l.contains("not enrolled") {
        Some(false)
    } else if l.contains("is already enrolled") || l.contains("is enrolled") {
        Some(true)
    } else {
        None
    }
}

fn check_module_signing(root: &Path, secure_boot: Option<bool>) -> SecurityCheck {
    let mut details = Vec::new();
    let mut unsigned = 0;
    let mut found = 0;
    for m in OWN_MODULES {
        let Some((true, signer)) = run("modinfo", &["-F", "signer", m], Duration::from_secs(5))
        else {
            continue;
        };
        found += 1;
        let signer = signer.trim();
        if signer.is_empty() {
            unsigned += 1;
            details.push(format!("{m}: not signed"));
        } else {
            details.push(format!("{m}: signed by \"{signer}\""));
        }
    }
    if found == 0 {
        return check("module_signing", SecurityLevel::Unknown, "", details);
    }
    if unsigned > 0 {
        // Unsigned modules only load with Secure Boot off.
        return check("module_signing", SecurityLevel::Warn, "Not signed", details);
    }
    if secure_boot != Some(true) {
        return check("module_signing", SecurityLevel::Ok, "Signed", details);
    }
    // With Secure Boot on, the key must be enrolled (otherwise the modules
    // would not have loaded; report it anyway in case they are not loaded).
    let key = MOK_CANDIDATES
        .iter()
        .map(|k| root.join(k.trim_start_matches('/')))
        .find(|p| p.exists());
    let enrolled = key.as_ref().and_then(|k| {
        run(
            "mokutil",
            &["--test-key", &k.to_string_lossy()],
            Duration::from_secs(5),
        )
        .and_then(|(_, out)| parse_mok_test(&out))
    });
    match enrolled {
        Some(false) => check(
            "module_signing",
            SecurityLevel::Bad,
            "Signing key not enrolled",
            details,
        ),
        _ => check("module_signing", SecurityLevel::Ok, "Signed", details),
    }
}

// ── TPM ──────────────────────────────────────────────────────────────────────

fn check_tpm(root: &Path) -> SecurityCheck {
    let dir = root.join("sys/class/tpm/tpm0");
    if !dir.exists() {
        return check("tpm", SecurityLevel::Warn, "Not found", vec![]);
    }
    match fs::read_to_string(dir.join("tpm_version_major"))
        .ok()
        .map(|s| s.trim().to_string())
    {
        Some(v) if v == "2" => check("tpm", SecurityLevel::Ok, "TPM 2.0", vec![]),
        Some(v) if !v.is_empty() => check("tpm", SecurityLevel::Info, format!("TPM {v}.x"), vec![]),
        _ => check("tpm", SecurityLevel::Ok, "Present", vec![]),
    }
}

// ── Kernel lockdown ──────────────────────────────────────────────────────────

/// `/sys/kernel/security/lockdown`: "[none] integrity confidentiality".
pub(crate) fn parse_lockdown(raw: &str) -> Option<String> {
    let start = raw.find('[')?;
    let end = raw[start..].find(']')? + start;
    Some(raw[start + 1..end].to_string())
}

fn check_lockdown(root: &Path) -> SecurityCheck {
    match fs::read_to_string(root.join("sys/kernel/security/lockdown"))
        .ok()
        .and_then(|r| parse_lockdown(&r))
    {
        Some(m) if m == "none" => check("lockdown", SecurityLevel::Info, "Off", vec![]),
        Some(m) if m == "integrity" => check("lockdown", SecurityLevel::Ok, "Integrity", vec![]),
        Some(m) if m == "confidentiality" => {
            check("lockdown", SecurityLevel::Ok, "Confidentiality", vec![])
        }
        Some(m) => check("lockdown", SecurityLevel::Info, m, vec![]),
        None => check("lockdown", SecurityLevel::Unknown, "", vec![]),
    }
}

// ── CPU vulnerabilities ──────────────────────────────────────────────────────

/// (vulnerable, mitigated-with-a-caveat, details) from the
/// `/sys/devices/system/cpu/vulnerabilities/*` entries.
pub(crate) fn classify_vulnerabilities(
    entries: &[(String, String)],
) -> (usize, usize, Vec<String>) {
    let mut vulnerable = 0;
    let mut caveat = 0;
    let mut details = Vec::new();
    for (name, state) in entries {
        let s = state.trim();
        if s.starts_with("Vulnerable") {
            vulnerable += 1;
            details.push(format!("{name}: {s}"));
        } else if s.contains("SMT vulnerable") || s.contains("SMT Host state unknown") {
            caveat += 1;
            details.push(format!("{name}: {s}"));
        }
    }
    (vulnerable, caveat, details)
}

fn check_cpu_vulnerabilities(root: &Path) -> SecurityCheck {
    let dir = root.join("sys/devices/system/cpu/vulnerabilities");
    let Ok(rd) = fs::read_dir(&dir) else {
        return check("cpu_vulnerabilities", SecurityLevel::Unknown, "", vec![]);
    };
    let mut entries: Vec<(String, String)> = rd
        .filter_map(Result::ok)
        .filter_map(|e| {
            let state = fs::read_to_string(e.path()).ok()?;
            Some((e.file_name().to_string_lossy().into_owned(), state))
        })
        .collect();
    entries.sort();
    let total = entries.len();
    let (vulnerable, caveat, details) = classify_vulnerabilities(&entries);
    if vulnerable > 0 {
        check(
            "cpu_vulnerabilities",
            SecurityLevel::Bad,
            format!("{vulnerable} of {total} not mitigated"),
            details,
        )
    } else if caveat > 0 {
        check(
            "cpu_vulnerabilities",
            SecurityLevel::Info,
            format!("All {total} mitigated (SMT caveat)"),
            details,
        )
    } else {
        check(
            "cpu_vulnerabilities",
            SecurityLevel::Ok,
            format!("All {total} mitigated or not affected"),
            details,
        )
    }
}

// ── BIOS ─────────────────────────────────────────────────────────────────────

fn read_trim(p: PathBuf) -> String {
    fs::read_to_string(p)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn check_bios(root: &Path) -> SecurityCheck {
    let dmi = root.join("sys/class/dmi/id");
    let version = read_trim(dmi.join("bios_version"));
    let date = read_trim(dmi.join("bios_date"));
    let board = read_trim(dmi.join("board_name"));
    if version.is_empty() {
        return check("bios", SecurityLevel::Unknown, "", vec![]);
    }
    let mut details = vec![];
    if !date.is_empty() {
        details.push(format!("Release date: {date}"));
    }
    if let Some(latest) = crate::bios_checker::known_latest_bios(&board, &version) {
        details.push(format!("Latest known for {board}: {latest}"));
        return check(
            "bios",
            SecurityLevel::Warn,
            format!("{version} → {latest}"),
            details,
        );
    }
    check("bios", SecurityLevel::Info, version, details)
}

// ── Firmware updates (fwupd) ─────────────────────────────────────────────────

/// `fwupdmgr get-updates --json`: "<device>: <version>" for each pending update.
pub(crate) fn parse_fwupd_updates(json: &str) -> Option<Vec<String>> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let devices = v.get("Devices")?.as_array()?;
    let mut out = Vec::new();
    for d in devices {
        let name = d.get("Name").and_then(|n| n.as_str()).unwrap_or("Device");
        let Some(rels) = d.get("Releases").and_then(|r| r.as_array()) else {
            continue;
        };
        if let Some(r) = rels.first() {
            let ver = r.get("Version").and_then(|n| n.as_str()).unwrap_or("?");
            out.push(format!("{name}: {ver}"));
        }
    }
    Some(out)
}

fn check_firmware_online() -> SecurityCheck {
    if !which("fwupdmgr") {
        return check(
            "firmware",
            SecurityLevel::Unknown,
            "fwupd not installed",
            vec![],
        );
    }
    // Exit code 2 = "no updates" on fwupd; parse stdout either way.
    let Some((_, out)) = run(
        "fwupdmgr",
        &[
            "get-updates",
            "--json",
            "--no-unreported-check",
            "--no-metadata-check",
        ],
        Duration::from_secs(20),
    ) else {
        return check(
            "firmware",
            SecurityLevel::Unknown,
            "fwupd did not answer",
            vec![],
        );
    };
    match parse_fwupd_updates(&out) {
        Some(u) if u.is_empty() => check("firmware", SecurityLevel::Ok, "Up to date", vec![]),
        Some(u) => check(
            "firmware",
            SecurityLevel::Warn,
            format!("{} update(s) available", u.len()),
            u,
        ),
        // No JSON at all: fwupd prints plain text when there is nothing to do.
        None if out.to_lowercase().contains("no updates") => {
            check("firmware", SecurityLevel::Ok, "Up to date", vec![])
        }
        None => check("firmware", SecurityLevel::Unknown, "", vec![]),
    }
}

// ── Disk encryption ──────────────────────────────────────────────────────────

/// "/dev/nvme0n1p2[/@]" → "/dev/nvme0n1p2".
pub(crate) fn strip_subvol(src: &str) -> &str {
    src.split('[').next().unwrap_or(src).trim()
}

/// `lsblk -nso TYPE <dev>` lists the device and its parents: any `crypt`?
pub(crate) fn lsblk_has_crypt(out: &str) -> bool {
    out.lines().any(|l| l.trim() == "crypt")
}

fn check_disk_encryption() -> SecurityCheck {
    let Some((true, src)) = run("findmnt", &["-no", "SOURCE", "/"], Duration::from_secs(5)) else {
        return check("disk_encryption", SecurityLevel::Unknown, "", vec![]);
    };
    let dev = strip_subvol(src.trim()).to_string();
    if !dev.starts_with("/dev/") {
        return check("disk_encryption", SecurityLevel::Unknown, dev, vec![]);
    }
    let Some((true, types)) = run("lsblk", &["-nso", "TYPE", &dev], Duration::from_secs(5)) else {
        return check("disk_encryption", SecurityLevel::Unknown, dev, vec![]);
    };
    if lsblk_has_crypt(&types) {
        check(
            "disk_encryption",
            SecurityLevel::Ok,
            "Encrypted (LUKS)",
            vec![dev],
        )
    } else {
        check(
            "disk_encryption",
            SecurityLevel::Warn,
            "Not encrypted",
            vec![dev],
        )
    }
}

// ── Firewall ─────────────────────────────────────────────────────────────────

/// Does an nftables ruleset filter incoming traffic (an input-hook chain with
/// a drop/reject policy or rule)? OMEN Space's own tables never do.
pub(crate) fn nft_filters_input(ruleset: &str) -> bool {
    let mut in_input_chain = false;
    // OMEN Space's own table (Network Booster per-app limits drop over-limit
    // traffic on the input hook) is not a firewall.
    let mut in_own_table = false;
    for line in ruleset.lines() {
        let l = line.trim();
        if l.starts_with("table ") {
            in_own_table = l.split_whitespace().nth(2) == Some(crate::netprio::TABLE);
            in_input_chain = false;
            continue;
        }
        if in_own_table {
            continue;
        }
        if l.starts_with("chain ") {
            in_input_chain = false;
        }
        if l.contains("hook input") {
            in_input_chain = true;
            if l.contains("policy drop") || l.contains("policy reject") {
                return true;
            }
            continue;
        }
        if in_input_chain
            && (l.ends_with(" drop") || l.ends_with(" reject") || l == "drop" || l == "reject")
        {
            return true;
        }
    }
    false
}

/// `ENABLED=yes` in `/etc/ufw/ufw.conf`.
pub(crate) fn ufw_conf_enabled(conf: &str) -> bool {
    conf.lines().any(|l| {
        let l = l.trim();
        !l.starts_with('#') && l.replace(' ', "").eq_ignore_ascii_case("ENABLED=yes")
    })
}

fn service_active(unit: &str) -> bool {
    matches!(
        run("systemctl", &["is-active", unit], Duration::from_secs(5)),
        Some((true, _))
    )
}

fn check_firewall() -> SecurityCheck {
    if which("ufw") {
        if let Some((_, out)) = run("ufw", &["status"], Duration::from_secs(5)) {
            if out.contains("Status: active") {
                return check("firewall", SecurityLevel::Ok, "ufw", vec![]);
            }
        }
    }
    // ufw's status needs root; also accept "enabled in ufw.conf + unit active".
    if service_active("ufw")
        && fs::read_to_string("/etc/ufw/ufw.conf")
            .map(|c| ufw_conf_enabled(&c))
            .unwrap_or(false)
    {
        return check("firewall", SecurityLevel::Ok, "ufw", vec![]);
    }
    if service_active("firewalld") {
        return check("firewall", SecurityLevel::Ok, "firewalld", vec![]);
    }
    if let Some((true, rs)) = run("nft", &["list", "ruleset"], Duration::from_secs(5)) {
        if nft_filters_input(&rs) {
            return check("firewall", SecurityLevel::Ok, "nftables", vec![]);
        }
    }
    check("firewall", SecurityLevel::Warn, "None active", vec![])
}

// ── Service ──────────────────────────────────────────────────────────────────

/// OMEN Space's own authorization (step 2): is polkit there to ask for a
/// password before sensitive changes?
pub(crate) fn authorization_check(enforced: bool, polkit: bool) -> SecurityCheck {
    let details = vec![
        "Sensitive (administrator password): CPU voltage and temperature limit, power limits, \
         thermal protection, GPU mode, keyboard fixes, settings import, updates"
            .to_string(),
        "Everyday (allowed for the active local session): profiles, fans, lighting, \
         battery care, Network Booster, app profiles"
            .to_string(),
    ];
    match (enforced, polkit) {
        (true, true) => check("authorization", SecurityLevel::Ok, "polkit", details),
        (true, false) => check(
            "authorization",
            SecurityLevel::Warn,
            "polkit not running",
            details,
        ),
        (false, _) => check(
            "authorization",
            SecurityLevel::Info,
            "Development (session bus)",
            vec![],
        ),
    }
}

// ── Undervolt protection (step 4) ────────────────────────────────────────────

fn cpu_model() -> String {
    fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|c| {
            c.lines()
                .find(|l| l.starts_with("model name"))
                .and_then(|l| l.split(':').nth(1))
                .map(|m| m.trim().to_string())
        })
        .unwrap_or_default()
}

pub(crate) fn undervolt_check(lock: Option<&str>) -> SecurityCheck {
    let protections = vec![
        format!(
            "Large offsets (below {} mV, or Curve Optimizer below {}) are reverted after {} s unless kept",
            crate::undervolt::TRIAL_THRESHOLD_INTEL_MV,
            crate::undervolt::TRIAL_THRESHOLD_AMD,
            crate::undervolt::TRIAL_SECS
        ),
        "Offsets are reset to 0 after a crash, freeze or power loss".to_string(),
        "Changing them needs the administrator password".to_string(),
    ];
    match lock {
        None => check("undervolt", SecurityLevel::Ok, "Protected", protections),
        Some("cpu_model") => check("undervolt", SecurityLevel::Ok, "Locked by the CPU", vec![]),
        Some("kernel_lockdown") => check(
            "undervolt",
            SecurityLevel::Ok,
            "Blocked by kernel lockdown",
            vec![],
        ),
        Some("bios") => check("undervolt", SecurityLevel::Ok, "Locked by the BIOS", vec![]),
        _ => check("undervolt", SecurityLevel::Info, "Not available", vec![]),
    }
}

fn check_undervolt() -> SecurityCheck {
    let model = cpu_model();
    let amd = model.to_uppercase().contains("AMD");
    let available = if amd {
        which("ryzenadj")
    } else {
        Path::new("/dev/cpu/0/msr").exists()
    };
    let lockdown = crate::undervolt::kernel_lockdown_mode();
    undervolt_check(crate::undervolt::lock_reason(
        available,
        crate::undervolt::is_cpu_voltage_locked(&model),
        lockdown.as_deref(),
        false,
    ))
}

/// Local checks, in display order (`firmware` is inserted from the cache).
fn local_checks(root: &Path) -> Vec<SecurityCheck> {
    let sb = check_secure_boot(root);
    let sb_on = match sb.level {
        SecurityLevel::Ok => Some(true),
        SecurityLevel::Warn => Some(false),
        _ => None,
    };
    vec![
        sb,
        check_module_signing(root, sb_on),
        check_tpm(root),
        check_lockdown(root),
        check_cpu_vulnerabilities(root),
        check_bios(root),
        check_disk_encryption(),
        check_firewall(),
        check_undervolt(),
    ]
}

#[derive(Default)]
struct OnlineCache {
    firmware: Option<SecurityCheck>,
    checked_at: u64,
}

#[derive(Clone)]
pub struct SecurityService {
    online: Arc<Mutex<OnlineCache>>,
    privacy: Arc<Mutex<crate::privacy::PrivacyConfig>>,
    alerts: crate::alerts::Shared,
}

impl SecurityService {
    async fn get_privacy_for(&self, cfg: crate::privacy::PrivacyConfig) -> String {
        let st = tokio::task::spawn_blocking(move || crate::privacy::status(&cfg))
            .await
            .unwrap_or_default();
        serde_json::to_string(&st).unwrap_or_else(|_| "{}".to_string())
    }

    pub fn new() -> Self {
        let privacy = crate::privacy::PrivacyConfig::load();
        crate::privacy::apply_saved(&privacy);
        Self {
            online: Default::default(),
            privacy: Arc::new(Mutex::new(privacy)),
            alerts: crate::alerts::start(),
        }
    }

    async fn status(&self, conn: &zbus::Connection) -> SecurityStatus {
        let mut checks = vec![authorization_check(
            crate::authz::is_enforced(),
            crate::authz::polkit_available(conn).await,
        )];
        checks.extend(
            tokio::task::spawn_blocking(|| local_checks(Path::new("/")))
                .await
                .unwrap_or_default(),
        );
        let cache = self.online.lock().await;
        let fw = cache.firmware.clone().unwrap_or_else(|| {
            check(
                "firmware",
                SecurityLevel::Unknown,
                "Not checked yet",
                vec![],
            )
        });
        // After the BIOS row.
        let pos = checks
            .iter()
            .position(|c| c.id == "bios")
            .map_or(checks.len(), |i| i + 1);
        checks.insert(pos, fw);
        SecurityStatus {
            checks,
            online_checked_at: cache.checked_at,
        }
    }
}

#[interface(name = "org.hp.omen.Security")]
impl SecurityService {
    /// JSON `SecurityStatus` (local checks + cached online ones).
    async fn get_status(&self, #[zbus(connection)] conn: &zbus::Connection) -> String {
        serde_json::to_string(&self.status(conn).await).unwrap_or_else(|_| "{}".to_string())
    }

    /// Change history (step 3), newest first; `limit` 0 = all.
    async fn get_history(&self, limit: u32) -> String {
        serde_json::to_string(&crate::history::latest(limit as usize))
            .unwrap_or_else(|_| "[]".to_string())
    }

    /// Camera privacy status (step 5) as JSON `PrivacyStatus`.
    async fn get_privacy(&self) -> String {
        let cfg = self.privacy.lock().await.clone();
        self.get_privacy_for(cfg).await
    }

    /// Turn the built-in camera on / off. Off is an everyday action; turning
    /// it back on needs the admin password, so a program running as the user
    /// can't silently undo it.
    async fn set_camera_enabled(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        enabled: bool,
    ) -> zbus::fdo::Result<String> {
        let level = if enabled {
            crate::authz::Level::Sensitive
        } else {
            crate::authz::Level::Everyday
        };
        crate::authz::require(
            conn,
            &hdr,
            level,
            if enabled {
                "turn the camera on"
            } else {
                "turn the camera off"
            },
            "SetCameraEnabled",
            &format!("enabled={enabled:?}"),
        )
        .await?;
        let mut cfg = self.privacy.lock().await;
        let mut next = cfg.clone();
        let next = tokio::task::spawn_blocking(move || {
            crate::privacy::set_camera_enabled(&mut next, enabled).map(|_| next)
        })
        .await
        .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?
        .map_err(zbus::fdo::Error::Failed)?;
        *cfg = next;
        let snapshot = cfg.clone();
        drop(cfg);
        Ok(self.get_privacy_for(snapshot).await)
    }

    /// USB / listening-port alerts (step 6) as JSON `AlertsStatus`.
    async fn get_alerts(&self) -> String {
        serde_json::to_string(&crate::alerts::status(&self.alerts).await)
            .unwrap_or_else(|_| "{}".to_string())
    }

    async fn set_alerts(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        usb: bool,
        listening: bool,
    ) -> zbus::fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Everyday,
            "change security alerts",
            "SetAlerts",
            &format!("usb={usb:?} listening={listening:?}"),
        )
        .await?;
        crate::alerts::set(&self.alerts, usb, listening)
            .await
            .map_err(zbus::fdo::Error::Failed)?;
        Ok(self.get_alerts().await)
    }

    /// Refresh the online checks, then return the full status JSON.
    async fn check_online(&self, #[zbus(connection)] conn: &zbus::Connection) -> String {
        let fw = tokio::task::spawn_blocking(check_firmware_online)
            .await
            .unwrap_or_else(|_| check("firmware", SecurityLevel::Unknown, "", vec![]));
        info!("Security: firmware check: {:?} {}", fw.level, fw.value);
        {
            let mut c = self.online.lock().await;
            c.firmware = Some(fw);
            c.checked_at = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
        }
        self.get_status(conn).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("omen-sec-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn efi_bool_reads_the_value_byte() {
        assert_eq!(parse_efi_bool(&[6, 0, 0, 0, 1]), Some(true));
        assert_eq!(parse_efi_bool(&[6, 0, 0, 0, 0]), Some(false));
        assert_eq!(parse_efi_bool(&[6, 0, 0]), None);
    }

    #[test]
    fn secure_boot_states() {
        let root = tmp("sb");
        // No EFI → legacy boot.
        assert_eq!(check_secure_boot(&root).value, "Legacy BIOS boot");
        let vars = root.join("sys/firmware/efi/efivars");
        fs::create_dir_all(&vars).unwrap();
        let sb = vars.join(format!("SecureBoot-{EFI_GLOBAL_GUID}"));
        fs::write(&sb, [6, 0, 0, 0, 1]).unwrap();
        assert_eq!(check_secure_boot(&root).level, SecurityLevel::Ok);
        fs::write(&sb, [6, 0, 0, 0, 0]).unwrap();
        let c = check_secure_boot(&root);
        assert_eq!(
            (c.level, c.value.as_str()),
            (SecurityLevel::Warn, "Disabled")
        );
        fs::write(
            vars.join(format!("SetupMode-{EFI_GLOBAL_GUID}")),
            [6, 0, 0, 0, 1],
        )
        .unwrap();
        assert_eq!(check_secure_boot(&root).value, "Disabled (Setup Mode)");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn mok_test_output() {
        assert_eq!(
            parse_mok_test("/x/MOK.der is already enrolled\n"),
            Some(true)
        );
        assert_eq!(parse_mok_test("/x/MOK.der is not enrolled\n"), Some(false));
        assert_eq!(parse_mok_test("EFI variables are not supported"), None);
    }

    #[test]
    fn tpm_versions() {
        let root = tmp("tpm");
        assert_eq!(check_tpm(&root).level, SecurityLevel::Warn);
        let d = root.join("sys/class/tpm/tpm0");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("tpm_version_major"), "2\n").unwrap();
        assert_eq!(check_tpm(&root).value, "TPM 2.0");
        fs::write(d.join("tpm_version_major"), "1\n").unwrap();
        assert_eq!(check_tpm(&root).level, SecurityLevel::Info);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn lockdown_mode() {
        assert_eq!(
            parse_lockdown("[none] integrity confidentiality\n").as_deref(),
            Some("none")
        );
        assert_eq!(
            parse_lockdown("none [integrity] confidentiality").as_deref(),
            Some("integrity")
        );
        assert_eq!(parse_lockdown("garbage"), None);
    }

    #[test]
    fn vulnerabilities_are_classified() {
        let e = |a: &str, b: &str| (a.to_string(), b.to_string());
        let entries = vec![
            e("meltdown", "Not affected\n"),
            e("spectre_v2", "Mitigation: Enhanced / Automatic IBRS\n"),
            e(
                "mmio_stale_data",
                "Mitigation: Clear CPU buffers; SMT vulnerable\n",
            ),
            e("srbds", "Vulnerable: No microcode\n"),
        ];
        let (v, c, d) = classify_vulnerabilities(&entries);
        assert_eq!((v, c), (1, 1));
        assert!(d.iter().any(|l| l.starts_with("srbds: Vulnerable")));
    }

    #[test]
    fn fwupd_json() {
        let j = r#"{"Devices":[{"Name":"System Firmware","Releases":[{"Version":"1.2.3"}]},{"Name":"SSD","Releases":[]}]}"#;
        assert_eq!(
            parse_fwupd_updates(j),
            Some(vec!["System Firmware: 1.2.3".to_string()])
        );
        assert_eq!(parse_fwupd_updates(r#"{"Devices":[]}"#), Some(vec![]));
        assert_eq!(parse_fwupd_updates("No updatable devices"), None);
    }

    #[test]
    fn root_device_and_crypt() {
        assert_eq!(strip_subvol("/dev/nvme0n1p2[/@]"), "/dev/nvme0n1p2");
        assert_eq!(strip_subvol("/dev/mapper/root"), "/dev/mapper/root");
        assert!(lsblk_has_crypt("crypt\npart\ndisk\n"));
        assert!(!lsblk_has_crypt("part\ndisk\n"));
    }

    #[test]
    fn authorization_row() {
        assert_eq!(authorization_check(true, true).level, SecurityLevel::Ok);
        assert_eq!(authorization_check(true, false).level, SecurityLevel::Warn);
        assert_eq!(authorization_check(false, true).level, SecurityLevel::Info);
    }

    #[test]
    fn undervolt_row() {
        assert_eq!(undervolt_check(None).value, "Protected");
        assert_eq!(undervolt_check(Some("cpu_model")).level, SecurityLevel::Ok);
        assert_eq!(
            undervolt_check(Some("unavailable")).level,
            SecurityLevel::Info
        );
    }

    #[test]
    fn ufw_conf() {
        assert!(ufw_conf_enabled("# comment\nENABLED=yes\n"));
        assert!(!ufw_conf_enabled("ENABLED=no\n"));
        assert!(!ufw_conf_enabled("#ENABLED=yes\n"));
    }

    #[test]
    fn nft_input_filtering() {
        let fw = "table inet filter {\n\tchain input {\n\t\ttype filter hook input priority filter; policy drop;\n\t}\n}\n";
        assert!(nft_filters_input(fw));
        let rule = "table inet f {\n chain in {\n  type filter hook input priority 0; policy accept;\n  tcp dport 22 drop\n }\n}\n";
        assert!(nft_filters_input(rule));
        // A mangle/output table (like OMEN Space's own) is not a firewall.
        let ours = "table inet omen_space {\n chain out {\n  type route hook output priority mangle; policy accept;\n  meta mark set 1\n }\n}\n";
        assert!(!nft_filters_input(ours));
        let open = "table inet filter {\n chain input {\n  type filter hook input priority 0; policy accept;\n }\n chain forward {\n  type filter hook forward priority 0; policy drop;\n }\n}\n";
        assert!(!nft_filters_input(open));
        // Network Booster's per-app limit drops on the input hook in our own table.
        let limits = "table inet omen_space {\n chain app_in {\n  type filter hook input priority filter; policy accept;\n  ct mark and 0x00ff0000 == 0x00010000 limit rate over 1000000 bytes/second drop\n }\n}\n";
        assert!(!nft_filters_input(limits));
        // …but a real firewall table after it still counts.
        assert!(nft_filters_input(&format!("{limits}{fw}")));
    }
}
