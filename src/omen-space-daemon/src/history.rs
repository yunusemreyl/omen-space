//! Security tab, step 3: change history.
//!
//! Every authorization decision from [`crate::authz::require`] is recorded:
//! what was asked, with which arguments, by which user and program, and
//! whether it was allowed. Kept in memory (last [`MAX_ENTRIES`]) and written
//! to `/var/lib/omen-space-daemon/history.json` at most every few seconds.
//!
//! Repeated calls (a slider being dragged, a colour being painted) from the
//! same program within [`COALESCE_SECS`] are merged into one entry with a
//! count, so the history stays readable.

use log::warn;
use omen_types::HistoryEntry;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const MAX_ENTRIES: usize = 500;
pub const COALESCE_SECS: u64 = 10;
/// Longest argument text kept per entry (curves and per-key maps are long).
pub const MAX_ARGS_LEN: usize = 160;
const DEFAULT_PATH: &str = "/var/lib/omen-space-daemon/history.json";

struct History {
    entries: VecDeque<HistoryEntry>,
    path: PathBuf,
    dirty: bool,
}

static HISTORY: OnceLock<Mutex<History>> = OnceLock::new();

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(crate) fn truncate_args(s: &str) -> String {
    if s.chars().count() <= MAX_ARGS_LEN {
        return s.to_string();
    }
    let cut: String = s.chars().take(MAX_ARGS_LEN).collect();
    format!("{cut}…")
}

/// Same call repeated by the same program shortly after: merge.
pub(crate) fn coalesces(last: &HistoryEntry, new: &HistoryEntry) -> bool {
    last.method == new.method
        && last.uid == new.uid
        && last.process == new.process
        && last.outcome == new.outcome
        && new.time.saturating_sub(last.time) <= COALESCE_SECS
}

pub(crate) fn push(entries: &mut VecDeque<HistoryEntry>, mut e: HistoryEntry) {
    if let Some(last) = entries.back_mut() {
        if coalesces(last, &e) {
            e.count = last.count + 1;
            *last = e;
            return;
        }
    }
    e.count = e.count.max(1);
    entries.push_back(e);
    while entries.len() > MAX_ENTRIES {
        entries.pop_front();
    }
}

fn load(path: &Path) -> VecDeque<HistoryEntry> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<HistoryEntry>>(&s).ok())
        .map(VecDeque::from)
        .unwrap_or_default()
}

fn save(path: &Path, entries: &VecDeque<HistoryEntry>) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_string(entries).unwrap_or_else(|_| "[]".to_string());
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)
}

/// Load the saved history and start the background writer.
pub fn init() {
    init_at(PathBuf::from(DEFAULT_PATH));
    tokio::spawn(async {
        loop {
            tokio::time::sleep(Duration::from_secs(3)).await;
            flush();
        }
    });
}

fn init_at(path: PathBuf) {
    let entries = load(&path);
    let _ = HISTORY.set(Mutex::new(History {
        entries,
        path,
        dirty: false,
    }));
}

/// Write pending entries (also called on shutdown).
pub fn flush() {
    let Some(h) = HISTORY.get() else { return };
    let Ok(mut h) = h.lock() else { return };
    if !h.dirty {
        return;
    }
    match save(&h.path, &h.entries) {
        Ok(()) => h.dirty = false,
        Err(e) => warn!("history: could not save {}: {e}", h.path.display()),
    }
}

/// `/etc/passwd` name for a uid.
pub(crate) fn user_name(passwd: &str, uid: u32) -> Option<String> {
    passwd.lines().find_map(|l| {
        let mut f = l.split(':');
        let name = f.next()?;
        let _pw = f.next()?;
        (f.next()?.parse::<u32>().ok()? == uid).then(|| name.to_string())
    })
}

pub fn record(
    method: &str,
    action: &str,
    level: &str,
    args: &str,
    caller: &crate::authz::Caller,
    outcome: &str,
) {
    let Some(h) = HISTORY.get() else { return };
    let user = caller
        .uid
        .and_then(|u| {
            std::fs::read_to_string("/etc/passwd")
                .ok()
                .and_then(|p| user_name(&p, u))
        })
        .unwrap_or_default();
    let e = HistoryEntry {
        time: now(),
        method: method.to_string(),
        action: action.to_string(),
        level: level.to_string(),
        args: truncate_args(args),
        uid: caller.uid,
        user,
        process: caller.process.clone(),
        outcome: outcome.to_string(),
        count: 1,
    };
    if let Ok(mut h) = h.lock() {
        push(&mut h.entries, e);
        h.dirty = true;
    }
}

/// Newest first, at most `limit` (0 = all).
pub fn latest(limit: usize) -> Vec<HistoryEntry> {
    let Some(h) = HISTORY.get() else {
        return Vec::new();
    };
    let Ok(h) = h.lock() else { return Vec::new() };
    let n = if limit == 0 { h.entries.len() } else { limit };
    h.entries.iter().rev().take(n).cloned().collect()
}

/// Markdown section for the Debug Center dump.
pub fn dump_section(limit: usize) -> String {
    let mut out = format!("\n## Change History (last {limit})\n\n");
    let entries = latest(limit);
    if entries.is_empty() {
        out.push_str("_No changes recorded._\n");
        return out;
    }
    out.push_str("| Time (UTC) | Action | Args | By | Result |\n|---|---|---|---|---|\n");
    for e in entries {
        let by = if e.process.is_empty() {
            e.user.clone()
        } else {
            format!("{} ({})", e.process, e.user)
        };
        let count = if e.count > 1 {
            format!(" ×{}", e.count)
        } else {
            String::new()
        };
        out.push_str(&format!(
            "| {} | {}{} | `{}` | {} | {} |\n",
            format_utc(e.time),
            e.action,
            count,
            e.args.replace('|', "\\|").replace('`', "'"),
            by,
            e.outcome
        ));
    }
    out
}

/// "2026-12-11 14:02:05" (UTC), without a date crate.
pub(crate) fn format_utc(t: u64) -> String {
    let (days, rem) = (t / 86_400, t % 86_400);
    // Civil-from-days (Howard Hinnant).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(method: &str, time: u64, process: &str) -> HistoryEntry {
        HistoryEntry {
            time,
            method: method.into(),
            process: process.into(),
            outcome: "allowed".into(),
            count: 1,
            ..Default::default()
        }
    }

    #[test]
    fn repeats_are_merged() {
        let mut q = VecDeque::new();
        push(&mut q, e("SetFanTarget", 100, "omen-gui"));
        push(&mut q, e("SetFanTarget", 105, "omen-gui"));
        push(&mut q, e("SetFanTarget", 110, "omen-gui"));
        assert_eq!(q.len(), 1);
        assert_eq!((q[0].count, q[0].time), (3, 110));
        // Different program, later, or different method: new entries.
        push(&mut q, e("SetFanTarget", 111, "omen-cli"));
        push(&mut q, e("SetFanTarget", 200, "omen-cli"));
        push(&mut q, e("SetOffset", 201, "omen-cli"));
        assert_eq!(q.len(), 4);
    }

    #[test]
    fn capped() {
        let mut q = VecDeque::new();
        for i in 0..(MAX_ENTRIES as u64 + 20) {
            push(&mut q, e(&format!("M{i}"), i * 100, "x"));
        }
        assert_eq!(q.len(), MAX_ENTRIES);
        assert_eq!(q[0].method, "M20");
    }

    #[test]
    fn args_are_truncated() {
        let long = "x".repeat(500);
        let t = truncate_args(&long);
        assert_eq!(t.chars().count(), MAX_ARGS_LEN + 1);
        assert!(t.ends_with('…'));
        assert_eq!(truncate_args("plane=\"cache\""), "plane=\"cache\"");
    }

    #[test]
    fn passwd_lookup() {
        let p = "root:x:0:0::/root:/bin/bash\nalice:x:1000:1000::/home/alice:/bin/fish\n";
        assert_eq!(user_name(p, 1000).as_deref(), Some("alice"));
        assert_eq!(user_name(p, 0).as_deref(), Some("root"));
        assert_eq!(user_name(p, 5), None);
    }

    #[test]
    fn utc_formatting() {
        assert_eq!(format_utc(0), "1970-01-01 00:00:00");
        assert_eq!(format_utc(1_796_996_363), "2026-12-11 13:39:23");
        assert_eq!(format_utc(951_782_400), "2000-02-29 00:00:00");
    }

    #[test]
    fn saved_and_loaded() {
        let dir = std::env::temp_dir().join(format!("omen-hist-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("history.json");
        let mut q = VecDeque::new();
        push(&mut q, e("SetOffset", 1, "omen-cli"));
        save(&path, &q).unwrap();
        assert_eq!(load(&path), q);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
