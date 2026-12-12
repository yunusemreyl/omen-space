//! Security tab, step 2: per-call authorization through polkit.
//!
//! Every method that changes something is tagged with a level:
//!
//! * [`Level::Everyday`] — profiles, fan modes/curves, RGB, battery care,
//!   Network Booster, app profiles. polkit action `org.hp.omen.everyday`:
//!   allowed for the active local session, admin password otherwise.
//! * [`Level::Sensitive`] — voltage offsets / TCC, power limits, disabling
//!   thermal protection, GPU MUX, keyboard fixes, settings import, updates.
//!   polkit action `org.hp.omen.sensitive`: admin password (kept a few
//!   minutes), for everyone.
//!
//! Read-only methods are not checked. Root is always allowed. Without polkit
//! on the bus, Everyday calls are allowed (as before) and Sensitive ones need
//! root (`sudo omen-cli …`). On the session bus (development) nothing is
//! enforced.

use log::{info, warn};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use zbus::fdo;
use zbus::message::Header;
use zbus::zvariant::Value;

pub const ACTION_EVERYDAY: &str = "org.hp.omen.everyday";
pub const ACTION_SENSITIVE: &str = "org.hp.omen.sensitive";

/// polkit `CheckAuthorization` flag: may ask the user for a password.
const ALLOW_USER_INTERACTION: u32 = 1;

/// On from the start, so there is no window between the daemon serving
/// methods and the check being active.
static ENFORCED: AtomicBool = AtomicBool::new(true);

/// The daemon fell back to the **session** bus (development): only the
/// user's own processes can reach it, so nothing is enforced.
pub fn disable_for_session_bus() {
    ENFORCED.store(false, Ordering::SeqCst);
}

pub fn is_enforced() -> bool {
    ENFORCED.load(Ordering::SeqCst)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Everyday,
    Sensitive,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Level::Everyday => "everyday",
            Level::Sensitive => "sensitive",
        }
    }

    pub fn action(self) -> &'static str {
        match self {
            Level::Everyday => ACTION_EVERYDAY,
            Level::Sensitive => ACTION_SENSITIVE,
        }
    }
}

/// Who made the call (also used by the change history, step 3).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Caller {
    pub bus_name: String,
    pub uid: Option<u32>,
    pub pid: Option<u32>,
    /// `/proc/<pid>/comm`, e.g. "omen-gui".
    pub process: String,
}

/// Look up the caller of the current method from its D-Bus header.
pub async fn caller(conn: &zbus::Connection, hdr: &Header<'_>) -> Caller {
    let Some(sender) = hdr.sender() else {
        return Caller::default();
    };
    let mut c = Caller {
        bus_name: sender.to_string(),
        ..Default::default()
    };
    if let Ok(dbus) = fdo::DBusProxy::new(conn).await {
        let name = zbus::names::BusName::Unique(sender.clone());
        c.uid = dbus.get_connection_unix_user(name.clone()).await.ok();
        c.pid = dbus.get_connection_unix_process_id(name).await.ok();
    }
    if let Some(pid) = c.pid {
        c.process = std::fs::read_to_string(format!("/proc/{pid}/comm"))
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
    }
    c
}

/// What to do when polkit isn't there.
pub(crate) fn fallback(level: Level, uid: Option<u32>) -> bool {
    uid == Some(0) || level == Level::Everyday
}

#[derive(Debug)]
enum PolkitAnswer {
    Authorized,
    Denied,
    Unavailable(String),
}

/// One polkit check per action at a time. A desktop polkit agent shows one
/// password dialog at a time and fails a second request made while one is
/// open ("Another client is already authenticating"), which polkit reports
/// as a refusal. The GUI applies several sensitive settings at once (e.g.
/// voltage offsets and power limits), so later checks wait here and then
/// pass without a prompt thanks to `auth_admin_keep`.
static POLKIT_EVERYDAY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static POLKIT_SENSITIVE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn polkit_check(conn: &zbus::Connection, sender: &str, action: &str) -> PolkitAnswer {
    let _one_at_a_time = if action == ACTION_SENSITIVE {
        POLKIT_SENSITIVE.lock().await
    } else {
        POLKIT_EVERYDAY.lock().await
    };
    let mut subject_details: HashMap<&str, Value<'_>> = HashMap::new();
    subject_details.insert("name", Value::from(sender));
    let subject = ("system-bus-name", subject_details);
    let details: HashMap<&str, &str> = HashMap::new();
    let reply = conn
        .call_method(
            Some("org.freedesktop.PolicyKit1"),
            "/org/freedesktop/PolicyKit1/Authority",
            Some("org.freedesktop.PolicyKit1.Authority"),
            "CheckAuthorization",
            &(subject, action, details, ALLOW_USER_INTERACTION, ""),
        )
        .await;
    let msg = match reply {
        Ok(m) => m,
        Err(e) => return PolkitAnswer::Unavailable(e.to_string()),
    };
    match msg
        .body()
        .deserialize::<((bool, bool, HashMap<String, String>),)>()
    {
        Ok(((true, _, _),)) => PolkitAnswer::Authorized,
        Ok(_) => PolkitAnswer::Denied,
        Err(e) => PolkitAnswer::Unavailable(e.to_string()),
    }
}

fn polkit_missing(err: &str) -> bool {
    err.contains("ServiceUnknown") || err.contains("NameHasNoOwner") || err.contains("not provided")
}

/// Fail the current method unless the caller may perform `level` actions.
/// `what` names the action for the log and the error message.
pub async fn require(
    conn: &zbus::Connection,
    hdr: &Header<'_>,
    level: Level,
    what: &str,
    method: &str,
    args: &str,
) -> fdo::Result<()> {
    if !is_enforced() {
        return Ok(());
    }
    let Some(sender) = hdr.sender().map(|s| s.to_string()) else {
        return Err(fdo::Error::AccessDenied("unknown caller".into()));
    };
    // Root (sudo omen-cli, scripts run as root) never needs polkit.
    let who = caller(conn, hdr).await;
    let uid = who.uid;
    let record = |outcome: &str| {
        crate::history::record(method, what, level.label(), args, &who, outcome);
    };
    if uid == Some(0) {
        record("allowed (root)");
        return Ok(());
    }
    match polkit_check(conn, &sender, level.action()).await {
        PolkitAnswer::Authorized => {
            record("allowed");
            Ok(())
        }
        PolkitAnswer::Denied => {
            record("denied");
            info!(
                "authz: denied {what} ({:?}) for uid {:?} ({})",
                level, uid, who.process
            );
            Err(fdo::Error::AccessDenied(format!(
                "Not authorized to {what}. OMEN Space asks for an administrator password for this; \
                 if no password prompt appeared, start a polkit agent or use sudo omen-cli."
            )))
        }
        PolkitAnswer::Unavailable(e) => {
            if !polkit_missing(&e) {
                warn!("authz: polkit check failed ({e}), using the fallback");
            }
            if fallback(level, uid) {
                record("allowed (no polkit)");
                Ok(())
            } else {
                record("denied (no polkit)");
                Err(fdo::Error::AccessDenied(format!(
                    "Not authorized to {what}: polkit is not available, so this needs root (sudo omen-cli …)."
                )))
            }
        }
    }
}

/// For the Security tab: is polkit on the bus, and is authorization on?
pub async fn polkit_available(conn: &zbus::Connection) -> bool {
    match fdo::DBusProxy::new(conn).await {
        Ok(d) => d
            .name_has_owner(zbus::names::BusName::try_from("org.freedesktop.PolicyKit1").unwrap())
            .await
            .unwrap_or(false),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_without_polkit() {
        assert!(fallback(Level::Everyday, Some(1000)));
        assert!(!fallback(Level::Sensitive, Some(1000)));
        assert!(!fallback(Level::Sensitive, None));
        assert!(fallback(Level::Sensitive, Some(0)));
    }

    #[test]
    fn actions_match_the_policy_file() {
        let policy = include_str!("../../../data/org.hp.omen.policy");
        for a in [ACTION_EVERYDAY, ACTION_SENSITIVE] {
            assert!(policy.contains(&format!("<action id=\"{a}\">")), "{a}");
        }
    }

    #[test]
    fn missing_polkit_errors() {
        assert!(polkit_missing(
            "org.freedesktop.DBus.Error.ServiceUnknown: x"
        ));
        assert!(polkit_missing("org.freedesktop.DBus.Error.NameHasNoOwner"));
        assert!(!polkit_missing("org.freedesktop.DBus.Error.NoReply"));
    }
}
