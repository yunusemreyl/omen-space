//! Client side of the settings backup (`org.hp.omen.Settings`), shared by the
//! GUI and CLI.
//!
//! The daemon exports and imports everything under `settings`. The desktop
//! user's own files (GUI preferences and the fan / keyboard presets in
//! `~/.config/omenspace/`) are added under `user` by the client, because the
//! daemon runs as root and must not write into a home directory.

use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

/// `(bundle key, file name in ~/.config/omenspace/)`.
pub const USER_FILES: &[(&str, &str)] = &[
    ("gui", "settings.json"),
    ("fan_presets", "fan_presets.json"),
    ("key_presets", "key_presets.json"),
];

pub fn user_config_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/omenspace"))
}

/// Add the user's own files to a bundle returned by `ExportSettings`.
/// Missing files are skipped; a file that is not valid JSON is skipped too.
pub fn add_user_settings(bundle: &mut Value, dir: &Path) {
    let mut user = Map::new();
    for (key, file) in USER_FILES {
        if let Some(v) = std::fs::read_to_string(dir.join(file))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        {
            user.insert((*key).to_string(), v);
        }
    }
    if !user.is_empty()
        && let Some(obj) = bundle.as_object_mut()
    {
        obj.insert("user".to_string(), Value::Object(user));
    }
}

/// Write the `user` part of a bundle back to `dir`. Returns the keys restored.
pub fn restore_user_settings(bundle: &Value, dir: &Path) -> Result<Vec<String>, String> {
    let Some(user) = bundle.get("user").and_then(Value::as_object) else {
        return Ok(Vec::new());
    };
    let mut restored = Vec::new();
    for (key, file) in USER_FILES {
        let Some(v) = user.get(*key) else { continue };
        let text = serde_json::to_string_pretty(v).map_err(|e| e.to_string())?;
        let path = dir.join(file);
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {}", dir.display(), e))?;
        let tmp = dir.join(format!("{}.import-tmp", file));
        std::fs::write(&tmp, text).map_err(|e| format!("{}: {}", tmp.display(), e))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {}", path.display(), e))?;
        restored.push((*key).to_string());
    }
    Ok(restored)
}

/// What a bundle contains, for a confirmation prompt.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BundleSummary {
    pub product: String,
    pub board_id: String,
    pub cpu: String,
    pub app_version: String,
    /// `YYYY-MM-DD` (UTC), empty if unknown.
    pub created: String,
    pub sections: Vec<String>,
}

/// Parse and sanity-check a backup file before sending it to the daemon.
pub fn summarize(text: &str) -> Result<(Value, BundleSummary), String> {
    let bundle: Value =
        serde_json::from_str(text).map_err(|e| format!("not valid JSON ({})", e))?;
    if bundle["format"].as_str() != Some("omen-space-settings") {
        return Err("not an OMEN Space settings backup".to_string());
    }
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    let mut sections: Vec<String> = bundle["settings"]
        .as_object()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    if let Some(user) = bundle["user"].as_object() {
        sections.extend(user.keys().cloned());
    }
    let summary = BundleSummary {
        product: s(&bundle["machine"]["product"]),
        board_id: s(&bundle["machine"]["board_id"]),
        cpu: s(&bundle["machine"]["cpu"]),
        app_version: s(&bundle["app_version"]),
        created: bundle["created_unix"]
            .as_u64()
            .filter(|&t| t > 0)
            .map(utc_date)
            .unwrap_or_default(),
        sections,
    };
    Ok((bundle, summary))
}

/// `omen-space-settings-878A-2026-11-30.json`
pub fn default_file_name(bundle: &Value) -> String {
    let board = bundle["machine"]["board_id"]
        .as_str()
        .filter(|b| !b.is_empty() && b.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or("laptop");
    match bundle["created_unix"].as_u64().filter(|&t| t > 0) {
        Some(t) => format!("omen-space-settings-{}-{}.json", board, utc_date(t)),
        None => format!("omen-space-settings-{}.json", board),
    }
}

/// Format a Unix timestamp as a UTC `YYYY-MM-DD` date (civil-from-days).
pub fn utc_date(unix: u64) -> String {
    let z = (unix / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{:04}-{:02}-{:02}", year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn utc_date_matches_known_days() {
        assert_eq!(utc_date(0), "1970-01-01");
        assert_eq!(utc_date(951_782_400), "2000-02-29");
        assert_eq!(utc_date(1_798_675_200), "2026-12-31");
    }

    #[test]
    fn user_files_round_trip_and_missing_ones_are_skipped() {
        let base = std::env::temp_dir().join(format!("omen-user-backup-{}", std::process::id()));
        let (src, dst) = (base.join("src"), base.join("dst"));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("fan_presets.json"), r#"[{"name":"quiet"}]"#).unwrap();
        std::fs::write(src.join("settings.json"), "{ not json").unwrap();

        let mut bundle = json!({ "format": "omen-space-settings", "settings": {} });
        add_user_settings(&mut bundle, &src);
        assert_eq!(bundle["user"]["fan_presets"][0]["name"], "quiet");
        assert!(
            bundle["user"].get("gui").is_none(),
            "invalid JSON is not exported"
        );

        let restored = restore_user_settings(&bundle, &dst).unwrap();
        assert_eq!(restored, vec!["fan_presets"]);
        let back: Value =
            serde_json::from_str(&std::fs::read_to_string(dst.join("fan_presets.json")).unwrap())
                .unwrap();
        assert_eq!(back[0]["name"], "quiet");
        assert!(!dst.join("settings.json").exists());
    }

    #[test]
    fn summary_and_file_name() {
        let text = json!({
            "format": "omen-space-settings", "version": 1, "app_version": "2.6.2",
            "created_unix": 1_798_675_200u64,
            "machine": { "board_id": "878A", "product": "OMEN 15", "cpu": "i7" },
            "settings": { "power": {}, "rgb": {} }, "user": { "fan_presets": [] }
        })
        .to_string();
        let (bundle, s) = summarize(&text).unwrap();
        assert_eq!(s.board_id, "878A");
        assert_eq!(s.created, "2026-12-31");
        assert_eq!(s.sections, vec!["power", "rgb", "fan_presets"]);
        assert_eq!(
            default_file_name(&bundle),
            "omen-space-settings-878A-2026-12-31.json"
        );
        assert!(summarize(r#"{"format":"x"}"#).is_err());
    }

    #[test]
    fn file_name_never_contains_path_characters() {
        let b = json!({ "machine": { "board_id": "../../x" } });
        assert_eq!(default_file_name(&b), "omen-space-settings-laptop.json");
    }
}
