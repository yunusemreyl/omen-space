//! Per-app network usage and bandwidth limits (#458, step 4).
//!
//! Desktop sessions start every app in its own systemd unit under the user
//! manager's `app.slice` (`app-<AppID>-<random>.scope`,
//! `app-<AppID>@<random>.service`). While "Per-app usage & limits" is on, the
//! daemon gives each app ID a number, marks the app's connections with it
//! (connection-mark bits 16-23, separate from game priority's DSCP bits), and
//! keeps one counter rule per app and direction in OMEN Space's nftables table.
//! The counters give per-app download / upload rates; an optional limit adds a
//! `limit rate over … drop` rule before the counter (policing: TCP backs off
//! to the allowed rate). No qdisc is touched, so this works with or without
//! "Reduce lag under load".

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

/// Connection-mark bits that carry the app number.
pub const APP_MARK_MASK: u32 = 0x00ff_0000;
pub const APP_MARK_SHIFT: u32 = 16;
/// App numbers 1..=MAX_APPS (0 = unmarked).
pub const MAX_APPS: usize = 250;

/// One running unit of an app.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct AppUnit {
    pub app_id: String,
    /// cgroup path relative to the cgroup2 root.
    pub path: String,
    pub level: usize,
    pub inode: u64,
}

/// App ID from a systemd unit name, following the desktop naming convention:
/// `app[-<launcher>]-<AppID>-<RANDOM>.scope` / `app[-<launcher>]-<AppID>@<RANDOM>.service`.
/// `\x2d` escapes are decoded. Autostart helpers (`@autostart`) are kept: they
/// are apps too (tray icons, sync clients).
pub fn parse_app_id(unit: &str) -> Option<String> {
    let rest = unit.strip_prefix("app-")?;
    let id = if let Some(base) = rest.strip_suffix(".service") {
        base.split('@').next()?.to_string()
    } else {
        let base = rest.strip_suffix(".scope")?;
        // Drop the trailing "-<RANDOM>" (a PID or hex id).
        match base.rsplit_once('-') {
            Some((id, tail))
                if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_alphanumeric()) =>
            {
                id.to_string()
            }
            _ => base.to_string(),
        }
    };
    let id = id.replace("\\x2d", "-");
    (!id.is_empty()).then_some(id)
}

/// All app units under every user manager's `app.slice`.
pub fn find_app_units(cgroup_root: &Path) -> Vec<AppUnit> {
    use std::os::unix::fs::MetadataExt;
    let mut out = Vec::new();
    let Ok(users) = std::fs::read_dir(cgroup_root.join("user.slice")) else {
        return out;
    };
    for us in users.flatten() {
        let us_name = us.file_name().to_string_lossy().to_string();
        if !us_name.starts_with("user-") || !us_name.ends_with(".slice") {
            continue;
        }
        let Ok(managers) = std::fs::read_dir(us.path()) else {
            continue;
        };
        for m in managers.flatten() {
            let m_name = m.file_name().to_string_lossy().to_string();
            if !m_name.starts_with("user@") || !m_name.ends_with(".service") {
                continue;
            }
            let Ok(units) = std::fs::read_dir(m.path().join("app.slice")) else {
                continue;
            };
            for u in units.flatten() {
                let name = u.file_name().to_string_lossy().to_string();
                let Some(app_id) = parse_app_id(&name) else {
                    continue;
                };
                let Ok(meta) = u.metadata() else { continue };
                if !meta.is_dir() {
                    continue;
                }
                let path = format!("user.slice/{}/{}/app.slice/{}", us_name, m_name, name);
                out.push(AppUnit {
                    app_id,
                    level: path.split('/').count(),
                    path,
                    inode: meta.ino(),
                });
            }
        }
    }
    out.sort();
    out
}

/// Stable app numbers for the daemon's lifetime: an app keeps its number while
/// it runs; numbers of apps that stopped are reused when the table is full.
#[derive(Debug, Default, Clone)]
pub struct AppIndex {
    map: BTreeMap<String, u32>,
}

impl AppIndex {
    pub fn assign(&mut self, running: &[String]) {
        for id in running {
            if self.map.contains_key(id) {
                continue;
            }
            let used: std::collections::BTreeSet<u32> = self.map.values().copied().collect();
            if let Some(free) = (1..=MAX_APPS as u32).find(|n| !used.contains(n)) {
                self.map.insert(id.clone(), free);
            } else if let Some(stale) = self.map.keys().find(|k| !running.contains(k)).cloned() {
                let n = self.map.remove(&stale).unwrap_or(0);
                self.map.insert(id.clone(), n);
            }
        }
    }

    pub fn get(&self, id: &str) -> Option<u32> {
        self.map.get(id).copied()
    }

    pub fn app_of(&self, n: u32) -> Option<&str> {
        self.map
            .iter()
            .find(|(_, v)| **v == n)
            .map(|(k, _)| k.as_str())
    }
}

/// Upload / download caps for one app, in kbit/s (0 = no cap).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
#[serde(default)]
pub struct AppLimit {
    pub app: String,
    pub download_kbit: u32,
    pub upload_kbit: u32,
}

/// nftables chains (to place inside OMEN Space's table) that mark, count and
/// optionally limit each running app's traffic.
pub fn chains(units: &[AppUnit], index: &AppIndex, limits: &[AppLimit]) -> String {
    let mut mark = String::from(
        "  chain app_mark {\n    type filter hook output priority mangle; policy accept;\n",
    );
    for u in units {
        let Some(n) = index.get(&u.app_id) else {
            continue;
        };
        mark.push_str(&format!(
            "    socket cgroupv2 level {} \"{}\" ct mark set ct mark and 0x{:08x} or 0x{:08x}\n",
            u.level,
            u.path,
            !APP_MARK_MASK,
            n << APP_MARK_SHIFT
        ));
    }
    mark.push_str("  }\n");

    let mut apps: Vec<(&str, u32)> = units
        .iter()
        .filter_map(|u| index.get(&u.app_id).map(|n| (u.app_id.as_str(), n)))
        .collect();
    apps.sort();
    apps.dedup();

    let mut out = String::from(
        "  chain app_out {\n    type filter hook output priority filter; policy accept;\n",
    );
    let mut inp = String::from(
        "  chain app_in {\n    type filter hook input priority filter; policy accept;\n",
    );
    for (id, n) in &apps {
        let m = format!(
            "ct mark and 0x{:08x} == 0x{:08x}",
            APP_MARK_MASK,
            n << APP_MARK_SHIFT
        );
        let lim = limits.iter().find(|l| l.app == *id);
        if let Some(up) = lim.map(|l| l.upload_kbit).filter(|&k| k > 0) {
            out.push_str(&format!(
                "    {} limit rate over {} bytes/second drop\n",
                m,
                up as u64 * 125
            ));
        }
        if let Some(down) = lim.map(|l| l.download_kbit).filter(|&k| k > 0) {
            inp.push_str(&format!(
                "    {} limit rate over {} bytes/second drop\n",
                m,
                down as u64 * 125
            ));
        }
        out.push_str(&format!("    {} counter comment \"app {} out\"\n", m, n));
        inp.push_str(&format!("    {} counter comment \"app {} in\"\n", m, n));
    }
    out.push_str("  }\n");
    inp.push_str("  }\n");
    mark + &out + &inp
}

/// Byte counters per (app number, outgoing?) from `nft -j list table inet omen_space`.
pub fn parse_counters(json: &str) -> HashMap<(u32, bool), u64> {
    let mut out = HashMap::new();
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        return out;
    };
    let Some(items) = v["nftables"].as_array() else {
        return out;
    };
    for it in items {
        let rule = &it["rule"];
        let Some(comment) = rule["comment"].as_str() else {
            continue;
        };
        let mut parts = comment.split_whitespace();
        if parts.next() != Some("app") {
            continue;
        }
        let (Some(n), Some(dir)) = (
            parts.next().and_then(|n| n.parse::<u32>().ok()),
            parts.next(),
        ) else {
            continue;
        };
        let bytes = rule["expr"]
            .as_array()
            .into_iter()
            .flatten()
            .find_map(|e| e["counter"]["bytes"].as_u64());
        if let Some(b) = bytes {
            out.insert((n, dir == "out"), b);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_ids_from_unit_names() {
        assert_eq!(
            parse_app_id("app-org.chromium.Chromium-2814.scope").as_deref(),
            Some("org.chromium.Chromium")
        );
        assert_eq!(
            parse_app_id("app-discord@de27513f8fa0455a.service").as_deref(),
            Some("discord")
        );
        assert_eq!(
            parse_app_id("app-opera\\x2dgx@49367fbd.service").as_deref(),
            Some("opera-gx")
        );
        assert_eq!(
            parse_app_id("app-omenspace\\x2dtray@autostart.service").as_deref(),
            Some("omenspace-tray")
        );
        assert_eq!(
            parse_app_id("app-firefox-a1b2c3.scope").as_deref(),
            Some("firefox")
        );
        assert_eq!(parse_app_id("dconf.service"), None);
        assert_eq!(parse_app_id("app-.scope"), None);
    }

    #[test]
    fn index_is_stable_and_reuses_stale_numbers() {
        let mut ix = AppIndex::default();
        ix.assign(&["a".into(), "b".into()]);
        let a = ix.get("a").unwrap();
        ix.assign(&["b".into(), "a".into(), "c".into()]);
        assert_eq!(ix.get("a"), Some(a), "kept while running");
        assert_eq!(ix.app_of(ix.get("c").unwrap()), Some("c"));
        // Fill the table, then a new app takes a stale app's number.
        let many: Vec<String> = (0..MAX_APPS).map(|i| format!("x{}", i)).collect();
        let mut ix = AppIndex::default();
        ix.assign(&many);
        ix.assign(&["new".to_string()]);
        assert!(ix.get("new").is_some());
    }

    #[test]
    fn chains_mark_count_and_limit() {
        let units = vec![
            AppUnit {
                app_id: "discord".into(),
                path: "user.slice/user-1000.slice/user@1000.service/app.slice/app-discord-10949.scope".into(),
                level: 5,
                inode: 1,
            },
            AppUnit {
                app_id: "discord".into(),
                path: "user.slice/user-1000.slice/user@1000.service/app.slice/app-discord@de27.service".into(),
                level: 5,
                inode: 2,
            },
        ];
        let mut ix = AppIndex::default();
        ix.assign(&["discord".into()]);
        let limits = vec![AppLimit {
            app: "discord".into(),
            download_kbit: 8000,
            upload_kbit: 0,
        }];
        let c = chains(&units, &ix, &limits);
        assert_eq!(
            c.matches("socket cgroupv2 level 5").count(),
            2,
            "both units marked"
        );
        assert!(c.contains("ct mark set ct mark and 0xff00ffff or 0x00010000"));
        assert!(c.contains("chain app_in {\n    type filter hook input priority filter; policy accept;\n    ct mark and 0x00ff0000 == 0x00010000 limit rate over 1000000 bytes/second drop\n"));
        assert!(!c.contains("chain app_out {\n    type filter hook output priority filter; policy accept;\n    ct mark and 0x00ff0000 == 0x00010000 limit"), "no upload cap");
        assert_eq!(
            c.matches("counter comment \"app 1 out\"").count(),
            1,
            "one counter per app"
        );
    }

    #[test]
    fn counters_from_nft_json() {
        let json = r#"{"nftables":[{"metainfo":{}},
          {"rule":{"family":"inet","table":"omen_space","chain":"app_in","comment":"app 3 in","expr":[{"match":{}},{"counter":{"packets":10,"bytes":15000}}]}},
          {"rule":{"family":"inet","table":"omen_space","chain":"app_out","comment":"app 3 out","expr":[{"counter":{"packets":2,"bytes":120}}]}},
          {"rule":{"chain":"game_out","expr":[]}}]}"#;
        let c = parse_counters(json);
        assert_eq!(c.get(&(3, false)), Some(&15000));
        assert_eq!(c.get(&(3, true)), Some(&120));
        assert_eq!(c.len(), 2);
    }
}
