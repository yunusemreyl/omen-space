//! Game traffic priority (#458, step 3).
//!
//! Games started with `omen-cli game-run <command>` (e.g. the Steam launch
//! option `omen-cli game-run %command%`) run in their own systemd scope under a
//! fixed user slice, `omen_games.slice`. While a game runs, that slice exists in
//! the cgroup tree, and this module keeps an `nftables` table that marks the
//! game's packets:
//!
//! - outgoing packets get DSCP CS4, which CAKE's `diffserv4` (step 2) puts in
//!   its highest-priority "Voice" tin (CS4–CS7, EF), ahead of best-effort and
//!   bulk traffic. That tin is guaranteed a quarter of the bandwidth under
//!   contention; anything above that is still sent, at normal priority;
//! - the connection mark records the same DSCP (`ctinfo` layout: DSCP in the
//!   top 6 bits, validity bit 0x01000000), so the ingress filter of step 2 can
//!   restore it on *incoming* packets before they reach the IFB / CAKE.
//!
//! Everything lives in OMEN Space's own table (`inet omen_space`); no other
//! table is read or changed. The table is replaced atomically (`nft -f`) when
//! the set of running games changes, and deleted when none runs, when the
//! feature is turned off, on daemon stop, and at start-up (leftovers).

use std::path::{Path, PathBuf};

pub const SLICE_NAME: &str = "omen_games.slice";
pub const TABLE: &str = "omen_space";
/// DSCP CS4 (32): CAKE diffserv4 "Voice" (highest-priority) tin.
pub const GAME_DSCP: &str = "cs4";
/// `ctinfo` connection mark for CS4: DSCP << 26 | valid bit.
pub const GAME_CT_MARK: u32 = (32 << 26) | 0x0100_0000;
/// Bits of the connection mark this feature uses (DSCP + valid bit).
pub const CT_MARK_MASK: u32 = 0xfd00_0000;

/// A running games slice: cgroup path relative to the cgroup2 root, and its
/// depth (number of path components, as `socket cgroupv2 level` counts).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct GameSlice {
    pub path: String,
    pub level: usize,
    /// Inode of the cgroup directory: a re-created slice gets a new one, and
    /// nftables resolves the path at load time, so the rule must be reloaded.
    pub inode: u64,
}

/// Find `omen_games.slice` under every user manager in `cgroup_root`
/// (normally `/sys/fs/cgroup`).
pub fn find_game_slices(cgroup_root: &Path) -> Vec<GameSlice> {
    use std::os::unix::fs::MetadataExt;
    let mut out = Vec::new();
    let users = cgroup_root.join("user.slice");
    let Ok(user_slices) = std::fs::read_dir(&users) else {
        return out;
    };
    for us in user_slices.flatten() {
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
            let slice: PathBuf = m.path().join(SLICE_NAME);
            let Ok(meta) = std::fs::metadata(&slice) else {
                continue;
            };
            if !meta.is_dir() {
                continue;
            }
            let rel = format!("user.slice/{}/{}/{}", us_name, m_name, SLICE_NAME);
            out.push(GameSlice {
                level: rel.split('/').count(),
                path: rel,
                inode: meta.ino(),
            });
        }
    }
    out.sort();
    out
}

/// Running games: scopes (`*.scope` directories) inside the given slices.
pub fn count_game_scopes(cgroup_root: &Path, slices: &[GameSlice]) -> u32 {
    slices
        .iter()
        .filter_map(|sl| std::fs::read_dir(cgroup_root.join(&sl.path)).ok())
        .flat_map(|d| d.flatten())
        .filter(|e| {
            e.file_name().to_string_lossy().ends_with(".scope")
                && e.file_type().is_ok_and(|t| t.is_dir())
        })
        .count() as u32
}

/// The complete `nft -f` input that (re)creates OMEN Space's table with one
/// rule pair per games slice. Declaring and then deleting the table first makes
/// the replacement atomic and works whether or not it existed.
pub fn ruleset(slices: &[GameSlice], extra_chains: &str) -> String {
    let mut s = format!(
        "table inet {t}\ndelete table inet {t}\ntable inet {t} {{\n",
        t = TABLE
    );
    s.push_str("  chain game_out {\n    type filter hook output priority mangle; policy accept;\n");
    let mark = format!(
        "ct mark set ct mark and 0x{:08x} or 0x{:08x}",
        !CT_MARK_MASK, GAME_CT_MARK
    );
    for sl in slices {
        let m = format!("socket cgroupv2 level {} \"{}\"", sl.level, sl.path);
        s.push_str(&format!(
            "    meta nfproto ipv4 {} ip dscp set {} {}\n",
            m, GAME_DSCP, mark
        ));
        s.push_str(&format!(
            "    meta nfproto ipv6 {} ip6 dscp set {} {}\n",
            m, GAME_DSCP, mark
        ));
    }
    s.push_str("  }\n");
    s.push_str(extra_chains);
    s.push_str("}\n");
    s
}

/// `nft` arguments that delete OMEN Space's table (fails harmlessly if absent).
pub fn delete_table_args() -> Vec<String> {
    vec!["delete".into(), "table".into(), "inet".into(), TABLE.into()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ct_mark_layout_matches_ctinfo() {
        // tc ... action ctinfo dscp 0xfc000000 0x01000000
        assert_eq!(GAME_CT_MARK >> 26, 32, "DSCP CS4");
        assert_eq!(GAME_CT_MARK & 0x0100_0000, 0x0100_0000, "valid bit");
        assert_eq!(GAME_CT_MARK & !CT_MARK_MASK, 0);
    }

    #[test]
    fn ruleset_marks_each_slice_for_v4_and_v6() {
        let sl = GameSlice {
            path: "user.slice/user-1000.slice/user@1000.service/omen_games.slice".into(),
            level: 4,
            inode: 7,
        };
        let r = ruleset(&[sl], "");
        assert!(r.starts_with("table inet omen_space\ndelete table inet omen_space\n"));
        assert!(r.contains("type filter hook output priority mangle; policy accept;"));
        assert!(r.contains(
            "meta nfproto ipv4 socket cgroupv2 level 4 \"user.slice/user-1000.slice/user@1000.service/omen_games.slice\" ip dscp set cs4 ct mark set ct mark and 0x02ffffff or 0x81000000"
        ));
        assert!(r.contains("meta nfproto ipv6 socket cgroupv2 level 4"));
        // No games: an empty chain (the table still parses).
        assert!(ruleset(&[], "").contains("policy accept;\n  }\n}"));
    }

    #[test]
    fn finds_games_slices_per_user() {
        let root = std::env::temp_dir().join(format!("omen-cg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mgr = root.join("user.slice/user-1000.slice/user@1000.service");
        std::fs::create_dir_all(mgr.join("app.slice")).unwrap();
        assert!(find_game_slices(&root).is_empty());
        std::fs::create_dir_all(mgr.join(SLICE_NAME)).unwrap();
        std::fs::create_dir_all(
            root.join("user.slice/user-1001.slice/user@1001.service")
                .join(SLICE_NAME),
        )
        .unwrap();
        // Not a user manager: ignored.
        std::fs::create_dir_all(
            root.join("user.slice/user-1000.slice/session-2.scope")
                .join(SLICE_NAME),
        )
        .unwrap();
        let found = find_game_slices(&root);
        assert_eq!(found.len(), 2);
        assert_eq!(
            count_game_scopes(&root, &found),
            0,
            "slice left over, no game"
        );
        std::fs::create_dir_all(mgr.join(SLICE_NAME).join("omen-game-42.scope")).unwrap();
        assert_eq!(count_game_scopes(&root, &found), 1);
        assert_eq!(
            found[0].path,
            "user.slice/user-1000.slice/user@1000.service/omen_games.slice"
        );
        assert_eq!(found[0].level, 4);
        let _ = std::fs::remove_dir_all(&root);
    }
}
