//! Dual Force (#458, step 5): games over Ethernet, everything else over Wi-Fi.
//!
//! With an Ethernet and a Wi-Fi connection both up (each with an IPv4 default
//! route), the daemon adds three policy-routing rules and two routing tables of
//! its own:
//!
//! | pref | rule                                          |
//! |------|-----------------------------------------------|
//! | 4400 | `lookup main suppress_prefixlength 0`         | LAN, Docker, other specific routes as usual
//! | 4401 | `fwmark 0x4f4d/0xffff lookup 4410`            | marked (game) traffic → Ethernet default route
//! | 4402 | `from <Ethernet address> lookup 4410`         | connections already bound to the Ethernet address stay there
//! | 4403 | `lookup 4411`                                 | everything else → Wi-Fi default route
//!
//! Game connections (Steam game scopes and `omen_games.slice`, see step 3) are
//! flagged in their connection mark when they *start*, and every packet of a
//! flagged connection gets the packet mark in an nftables `route` chain, which
//! makes the kernel route it again with the mark. A game socket picked its
//! source address before the mark existed (the Wi-Fi address), so a masquerade
//! rule rewrites it to the Ethernet address on the way out; replies then come
//! back on Ethernet and are mapped back. Connections a game opened before it
//! was recognised (or before Dual Force was switched on) are left on their
//! original link: re-routing them without source NAT would send their packets
//! out on Ethernet while the replies keep arriving on Wi-Fi.
//!
//! IPv4 only (IPv6 keeps the system's routing). Not applied while a VPN or any
//! non-physical link carries the default route, in the main table or in a
//! routing table of its own (Proton VPN, `wg-quick` and NetworkManager's
//! WireGuard put theirs in a separate table that a rule after ours looks up,
//! so rule 4403 would send everything around the VPN), when the rule priorities /
//! table IDs it needs are already used by something else, or when strict
//! reverse-path filtering (`rp_filter=1`) on the Ethernet adapter would drop
//! the game's replies (most distributions use loose mode, 2). Everything is removed
//! when the switch is off, on daemon stop, at start-up, and as soon as either
//! link loses its default route.

use serde::Deserialize;

pub const RULE_PREFS: [u32; 4] = [4400, 4401, 4402, 4403];
pub const TABLE_GAME: u32 = 4410;
pub const TABLE_REST: u32 = 4411;
/// Packet mark for game traffic (low 16 bits of the packet mark).
pub const GAME_FWMARK: u32 = 0x4f4d;
pub const FWMARK_MASK: u32 = 0xffff;
/// Connection-mark bit flagging a game connection routed over Ethernet (not
/// used by game priority's DSCP bits 24, 26-31 or the per-app bits 16-23).
pub const CT_DUAL_BIT: u32 = 0x0200_0000;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DefaultRoute {
    pub dev: String,
    pub gateway: Option<String>,
    pub prefsrc: Option<String>,
    #[serde(default)]
    pub metric: u32,
    /// Routing table (`None` = main), from `ip -j route show table all`.
    #[serde(default)]
    pub table: Option<String>,
}

/// IPv4 default routes from `ip -j -4 route show [table all] default`.
/// Entries without a device (`unreachable`, `blackhole`) are skipped instead
/// of making the whole list unreadable.
pub fn parse_default_routes(json: &str) -> Vec<DefaultRoute> {
    serde_json::from_str::<Vec<serde_json::Value>>(json)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| serde_json::from_value(v).ok())
        .collect()
}

/// A VPN (or any non-physical link) with a default route in a routing table
/// other than main and Dual Force's own. Proton VPN, `wg-quick` and
/// NetworkManager's WireGuard work this way: their table is looked up by a
/// rule with a higher priority number than ours, so with Dual Force's rules
/// in place no traffic would ever reach the VPN. `routes` is
/// `ip -j -4 route show table all default`.
pub fn vpn_in_other_table(
    routes: &[DefaultRoute],
    kind_of: &dyn Fn(&str) -> Option<omen_types::NetKind>,
) -> Option<String> {
    let ours = [TABLE_GAME.to_string(), TABLE_REST.to_string()];
    routes
        .iter()
        .filter(|r| {
            matches!(r.table.as_deref(), Some(t) if t != "main" && t != "local" && !ours.iter().any(|o| o == t))
        })
        .find(|r| kind_of(&r.dev).is_none())
        .map(|r| {
            format!(
                "a VPN or virtual link ({}) carries the default route in routing table {}; not changing routing while it's connected",
                r.dev,
                r.table.as_deref().unwrap_or("?")
            )
        })
}

/// The Ethernet and Wi-Fi routes to split between.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DualPair {
    pub wired: DefaultRoute,
    pub wireless: DefaultRoute,
}

/// Pick the pair, or explain why Dual Force cannot run. `kind_of` tells the
/// adapter type (physical Ethernet / Wi-Fi) of a device name, `None` for
/// virtual links.
pub fn select_pair(
    routes: &[DefaultRoute],
    kind_of: &dyn Fn(&str) -> Option<omen_types::NetKind>,
) -> Result<DualPair, String> {
    let mut sorted: Vec<&DefaultRoute> = routes.iter().collect();
    sorted.sort_by_key(|r| r.metric);
    if let Some(best) = sorted.first() {
        if kind_of(&best.dev).is_none() {
            return Err(format!(
                "the default route goes through {} (a VPN or virtual link); not changing routing",
                best.dev
            ));
        }
    }
    let usable = |r: &&DefaultRoute| r.gateway.is_some() && r.prefsrc.is_some();
    let wired = sorted
        .iter()
        .copied()
        .filter(usable)
        .find(|r| kind_of(&r.dev) == Some(omen_types::NetKind::Ethernet));
    let wireless = sorted
        .iter()
        .copied()
        .filter(usable)
        .find(|r| kind_of(&r.dev) == Some(omen_types::NetKind::Wifi));
    match (wired, wireless) {
        (Some(w), Some(wl)) => Ok(DualPair {
            wired: w.clone(),
            wireless: wl.clone(),
        }),
        (None, _) => Err("needs a connected Ethernet adapter with internet".to_string()),
        (_, None) => Err("needs a connected Wi-Fi adapter with internet".to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct RuleJson {
    priority: Option<u32>,
    table: Option<String>,
}

/// Whether our rule priorities or tables are used by rules that are not ours
/// (`ip -j rule show`). Rules at our priorities that look up our tables (or
/// `main`, for 4400) are leftovers of ours.
pub fn foreign_rule_conflict(json: &str) -> Option<String> {
    let rules: Vec<RuleJson> = serde_json::from_str(json).unwrap_or_default();
    for r in rules {
        let ours_table = matches!(
            r.table.as_deref(),
            Some(t) if t == TABLE_GAME.to_string() || t == TABLE_REST.to_string() || t == "main"
        );
        if let Some(p) = r.priority {
            if RULE_PREFS.contains(&p) && !ours_table {
                return Some(format!("rule priority {} is already in use", p));
            }
        }
        if !RULE_PREFS.contains(&r.priority.unwrap_or(0))
            && matches!(r.table.as_deref(), Some(t) if t == TABLE_GAME.to_string() || t == TABLE_REST.to_string())
        {
            return Some(format!(
                "routing table {} is already used by another rule",
                r.table.unwrap_or_default()
            ));
        }
    }
    None
}

/// Whether our rules are all present (`ip -j rule show`).
pub fn rules_in_place(json: &str) -> bool {
    let rules: Vec<RuleJson> = serde_json::from_str(json).unwrap_or_default();
    RULE_PREFS
        .iter()
        .all(|p| rules.iter().any(|r| r.priority == Some(*p)))
}

/// Effective reverse-path filter mode of `dev`: the higher of `all` and the
/// device's own setting (`/proc/sys/net/ipv4/conf/*/rp_filter`).
pub fn rp_filter_mode(dev: &str) -> u32 {
    let read = |name: &str| {
        std::fs::read_to_string(format!("/proc/sys/net/ipv4/conf/{}/rp_filter", name))
            .ok()
            .and_then(|t| t.trim().parse::<u32>().ok())
            .unwrap_or(0)
    };
    read("all").max(read(dev))
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

/// `ip` commands that set up Dual Force for `pair`.
pub fn apply_commands(pair: &DualPair) -> Vec<Vec<String>> {
    let route = |r: &DefaultRoute, table: u32| {
        s(&[
            "-4",
            "route",
            "replace",
            "default",
            "via",
            r.gateway.as_deref().unwrap_or_default(),
            "dev",
            &r.dev,
            "src",
            r.prefsrc.as_deref().unwrap_or_default(),
            "table",
            &table.to_string(),
        ])
    };
    vec![
        route(&pair.wired, TABLE_GAME),
        route(&pair.wireless, TABLE_REST),
        s(&[
            "-4",
            "rule",
            "add",
            "pref",
            "4400",
            "lookup",
            "main",
            "suppress_prefixlength",
            "0",
        ]),
        s(&[
            "-4",
            "rule",
            "add",
            "pref",
            "4401",
            "fwmark",
            &format!("0x{:x}/0x{:x}", GAME_FWMARK, FWMARK_MASK),
            "lookup",
            &TABLE_GAME.to_string(),
        ]),
        s(&[
            "-4",
            "rule",
            "add",
            "pref",
            "4402",
            "from",
            pair.wired.prefsrc.as_deref().unwrap_or_default(),
            "lookup",
            &TABLE_GAME.to_string(),
        ]),
        s(&[
            "-4",
            "rule",
            "add",
            "pref",
            "4403",
            "lookup",
            &TABLE_REST.to_string(),
        ]),
    ]
}

/// `ip` commands that remove everything Dual Force may have added. Each may
/// fail harmlessly.
pub fn remove_commands() -> Vec<Vec<String>> {
    let mut v: Vec<Vec<String>> = RULE_PREFS
        .iter()
        .map(|p| s(&["-4", "rule", "del", "pref", &p.to_string()]))
        .collect();
    for t in [TABLE_GAME, TABLE_REST] {
        v.push(s(&["-4", "route", "flush", "table", &t.to_string()]));
    }
    v
}

/// nftables chains (inside OMEN Space's table) that mark game packets for
/// re-routing and fix their source address on the wired link.
pub fn chains(game_slices: &[crate::netprio::GameSlice], wired_dev: &str) -> String {
    let mut c = String::from(
        "  chain dual_route {\n    type route hook output priority mangle; policy accept;\n",
    );
    for sl in game_slices {
        c.push_str(&format!(
            "    meta nfproto ipv4 ct state new socket cgroupv2 level {} \"{}\" ct mark set ct mark or 0x{:08x}\n",
            sl.level, sl.path, CT_DUAL_BIT
        ));
    }
    c.push_str(&format!(
        "    meta nfproto ipv4 ct mark and 0x{:08x} == 0x{:08x} meta mark set meta mark and 0x{:08x} or 0x{:08x}\n",
        CT_DUAL_BIT, CT_DUAL_BIT, !FWMARK_MASK, GAME_FWMARK
    ));
    c.push_str("  }\n");
    c.push_str(&format!(
        "  chain dual_nat {{\n    type nat hook postrouting priority srcnat; policy accept;\n    meta nfproto ipv4 meta mark and 0x{:08x} == 0x{:08x} oifname \"{}\" masquerade\n  }}\n",
        FWMARK_MASK, GAME_FWMARK, wired_dev
    ));
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use omen_types::NetKind;

    fn kinds(dev: &str) -> Option<NetKind> {
        match dev {
            "eno1" => Some(NetKind::Ethernet),
            "wlan0" => Some(NetKind::Wifi),
            _ => None,
        }
    }

    const ROUTES: &str = r#"[
      {"dst":"default","gateway":"192.168.15.1","dev":"eno1","protocol":"dhcp","prefsrc":"192.168.15.9","metric":100,"flags":[]},
      {"dst":"default","gateway":"192.168.15.1","dev":"wlan0","protocol":"dhcp","prefsrc":"192.168.15.4","metric":600,"flags":[]}]"#;

    #[test]
    fn picks_ethernet_and_wifi() {
        let r = parse_default_routes(ROUTES);
        let p = select_pair(&r, &kinds).unwrap();
        assert_eq!(p.wired.dev, "eno1");
        assert_eq!(p.wireless.prefsrc.as_deref(), Some("192.168.15.4"));
    }

    fn physical(dev: &str) -> Option<omen_types::NetKind> {
        match dev {
            "eno1" => Some(omen_types::NetKind::Ethernet),
            "wlan0" => Some(omen_types::NetKind::Wifi),
            _ => None,
        }
    }

    #[test]
    fn notices_a_vpn_in_a_table_of_its_own() {
        // Proton VPN / NetworkManager WireGuard: default route in its own table,
        // main table still shows the physical links.
        let all = parse_default_routes(
            r#"[{"dst":"default","gateway":"192.168.15.1","dev":"eno1","prefsrc":"192.168.15.9","metric":100},
                {"dst":"default","gateway":"192.168.15.1","dev":"wlan0","prefsrc":"192.168.15.4","metric":600},
                {"dst":"default","dev":"proton0","table":"1886350457","protocol":"static","scope":"link"}]"#,
        );
        let e = vpn_in_other_table(&all, &physical).unwrap();
        assert!(e.contains("proton0") && e.contains("1886350457"), "{e}");
        // wg-quick
        let wg = parse_default_routes(
            r#"[{"dst":"default","dev":"wg0","table":"51820","scope":"link"}]"#,
        );
        assert!(vpn_in_other_table(&wg, &physical).unwrap().contains("wg0"));
    }

    #[test]
    fn ignores_our_tables_main_and_physical_links_elsewhere() {
        let all = parse_default_routes(
            r#"[{"dst":"default","gateway":"192.168.15.1","dev":"eno1","table":"4410","prefsrc":"192.168.15.9"},
                {"dst":"default","gateway":"192.168.15.1","dev":"wlan0","table":"4411","prefsrc":"192.168.15.4"},
                {"dst":"default","gateway":"192.168.15.1","dev":"eno1","prefsrc":"192.168.15.9","metric":100},
                {"dst":"default","gateway":"10.0.0.1","dev":"wlan0","table":"200"}]"#,
        );
        assert_eq!(vpn_in_other_table(&all, &physical), None);
    }

    #[test]
    fn a_route_without_a_device_does_not_hide_the_others() {
        let all = parse_default_routes(
            r#"[{"type":"unreachable","dst":"default","table":"300","metric":4278198272},
                {"dst":"default","dev":"tun0","table":"300"}]"#,
        );
        assert_eq!(all.len(), 1);
        assert!(vpn_in_other_table(&all, &physical).is_some());
    }

    #[test]
    fn refuses_without_both_links_or_with_a_vpn() {
        let only_eth = parse_default_routes(
            r#"[{"dst":"default","gateway":"10.0.0.1","dev":"eno1","prefsrc":"10.0.0.2","metric":100}]"#,
        );
        assert!(select_pair(&only_eth, &kinds)
            .unwrap_err()
            .contains("Wi-Fi"));
        let vpn = parse_default_routes(
            r#"[{"dst":"default","dev":"wg0","metric":50},
                {"dst":"default","gateway":"192.168.15.1","dev":"eno1","prefsrc":"192.168.15.9","metric":100},
                {"dst":"default","gateway":"192.168.15.1","dev":"wlan0","prefsrc":"192.168.15.4","metric":600}]"#,
        );
        assert!(select_pair(&vpn, &kinds).unwrap_err().contains("VPN"));
    }

    #[test]
    fn commands_and_cleanup() {
        let p = select_pair(&parse_default_routes(ROUTES), &kinds).unwrap();
        let cmds: Vec<String> = apply_commands(&p).iter().map(|c| c.join(" ")).collect();
        assert_eq!(
            cmds,
            vec![
                "-4 route replace default via 192.168.15.1 dev eno1 src 192.168.15.9 table 4410",
                "-4 route replace default via 192.168.15.1 dev wlan0 src 192.168.15.4 table 4411",
                "-4 rule add pref 4400 lookup main suppress_prefixlength 0",
                "-4 rule add pref 4401 fwmark 0x4f4d/0xffff lookup 4410",
                "-4 rule add pref 4402 from 192.168.15.9 lookup 4410",
                "-4 rule add pref 4403 lookup 4411",
            ]
        );
        let rm: Vec<String> = remove_commands().iter().map(|c| c.join(" ")).collect();
        assert!(rm.contains(&"-4 rule del pref 4401".to_string()));
        assert!(rm.contains(&"-4 route flush table 4411".to_string()));
    }

    #[test]
    fn detects_foreign_rules() {
        let normal = r#"[{"priority":0,"src":"all","table":"local"},{"priority":32766,"src":"all","table":"main"}]"#;
        assert_eq!(foreign_rule_conflict(normal), None);
        let ours = r#"[{"priority":4400,"src":"all","table":"main","suppress_prefixlength":0},{"priority":4402,"src":"all","table":"4411"}]"#;
        assert_eq!(foreign_rule_conflict(ours), None, "leftovers of ours");
        let other = r#"[{"priority":4401,"src":"all","table":"200"}]"#;
        assert!(foreign_rule_conflict(other).is_some());
        let table = r#"[{"priority":100,"src":"all","table":"4410"}]"#;
        assert!(foreign_rule_conflict(table).is_some());
        assert!(!rules_in_place(ours), "4401 and 4403 missing");
        let all = r#"[{"priority":4400,"table":"main"},{"priority":4401,"table":"4410"},{"priority":4402,"table":"4410"},{"priority":4403,"table":"4411"}]"#;
        assert!(rules_in_place(all));
    }

    #[test]
    fn nft_chains() {
        let sl = crate::netprio::GameSlice {
            path: "user.slice/user-1000.slice/user@1000.service/omen_games.slice".into(),
            level: 4,
            inode: 1,
        };
        let c = chains(&[sl], "eno1");
        assert!(c.contains("type route hook output priority mangle"));
        assert!(c.contains(
            "meta nfproto ipv4 ct state new socket cgroupv2 level 4 \"user.slice/user-1000.slice/user@1000.service/omen_games.slice\" ct mark set ct mark or 0x02000000"
        ));
        assert!(c.contains(
            "meta nfproto ipv4 ct mark and 0x02000000 == 0x02000000 meta mark set meta mark and 0xffff0000 or 0x00004f4d"
        ));
        // Bit is free in the other features' connection-mark layouts.
        assert_eq!(CT_DUAL_BIT & crate::netprio::CT_MARK_MASK, 0);
        assert_eq!(CT_DUAL_BIT & crate::netapps::APP_MARK_MASK, 0);
        assert!(c.contains("meta mark and 0x0000ffff == 0x00004f4d oifname \"eno1\" masquerade"));
    }
}
