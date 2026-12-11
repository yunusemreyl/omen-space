//! "Reduce lag under load" (#458, step 2): CAKE on the default-route adapter.
//!
//! When the link is saturated (a download, an upload, a game update), packets
//! queue up in buffers and latency for everything else jumps ("bufferbloat").
//! Shaping traffic slightly below the line rate with the CAKE qdisc keeps the
//! queue in this machine, where CAKE can schedule it fairly, so latency stays
//! low. Upload is shaped on the adapter itself; download is redirected through
//! an IFB device (`omen-ifb0`) and shaped there.
//!
//! Safety rules:
//! - Off by default, and only ever applied to the adapter carrying the default
//!   route.
//! - Never replaces a root qdisc the user configured: only kernel defaults
//!   (`fq_codel`, `mq`, `noqueue`, `pfifo_fast`, `fq`) or our own CAKE.
//! - What was applied is recorded in a state file *before* changing anything,
//!   so it is removed on disable, on daemon stop, and on the next start after a
//!   crash. `tc qdisc del ... root` returns the adapter to the kernel default.
//! - Uses the `tc` and `ip` tools (iproute2); without them the feature reports
//!   itself as unavailable.

use log::{info, warn};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;
use tokio::sync::Mutex;
use zbus::{fdo, interface};

pub const CONFIG_PATH: &str = "/etc/omen-space/network.json";
const STATE_PATH: &str = "/var/lib/omen-space-daemon/netshape-state.json";
pub const IFB_DEV: &str = "omen-ifb0";
const MAX_MBIT: u32 = 100_000;
/// Root qdiscs the kernel installs by itself; anything else is the user's.
const DEFAULT_ROOT_KINDS: &[&str] = &["fq_codel", "mq", "noqueue", "pfifo_fast", "fq"];
const RECHECK_SECS: u64 = 16;
const GAME_RECHECK_SECS: u64 = 2;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ShapingConfig {
    pub enabled: bool,
    /// 0 = do not shape that direction.
    pub download_mbit: u32,
    pub upload_mbit: u32,
    /// Game traffic priority (step 3): mark the traffic of games started with
    /// `omen-cli game-run` so CAKE sends it first. Independent switch, but it
    /// only has an effect while shaping is on.
    pub game_priority: bool,
    /// Per-app usage & limits (step 4).
    pub app_monitor: bool,
    /// Per-app caps (kbit/s); kept while the app is not running.
    pub app_limits: Vec<crate::netapps::AppLimit>,
    /// Dual Force (step 5): games over Ethernet, everything else over Wi-Fi.
    pub dual_force: bool,
}

impl ShapingConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.download_mbit > MAX_MBIT || self.upload_mbit > MAX_MBIT {
            return Err(format!("bandwidth must be at most {} Mbit/s", MAX_MBIT));
        }
        if self.enabled && self.download_mbit == 0 && self.upload_mbit == 0 {
            return Err("set a download and/or upload bandwidth".to_string());
        }
        if self.app_limits.len() > 100 {
            return Err("at most 100 per-app limits".to_string());
        }
        let mut seen = std::collections::HashSet::new();
        for l in &self.app_limits {
            if l.app.trim().is_empty() || l.app.len() > 200 || l.app.contains('"') {
                return Err(format!("invalid app name {:?}", l.app));
            }
            if !seen.insert(l.app.as_str()) {
                return Err(format!("duplicate limit for {}", l.app));
            }
            if l.download_kbit > MAX_MBIT * 1000 || l.upload_kbit > MAX_MBIT * 1000 {
                return Err(format!("limit for {} is too high", l.app));
            }
        }
        Ok(())
    }

    fn load() -> Self {
        std::fs::read_to_string(CONFIG_PATH)
            .ok()
            .and_then(|t| serde_json::from_str::<Self>(&t).ok())
            .filter(|c| c.validate().is_ok())
            .unwrap_or_default()
    }

    fn save(&self) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        crate::settings_backup::write_atomic(Path::new(CONFIG_PATH), &text)
            .map_err(|e| format!("{}: {}", CONFIG_PATH, e))
    }
}

/// Settings-backup validator for `network.json`.
pub(crate) fn validate_backup_section(v: serde_json::Value) -> Result<serde_json::Value, String> {
    let cfg: ShapingConfig = serde_json::from_value(v).map_err(|e| format!("invalid: {}", e))?;
    cfg.validate()?;
    serde_json::to_value(cfg).map_err(|e| e.to_string())
}

/// What this daemon applied, persisted before applying so it can be undone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AppliedState {
    pub device: String,
    pub egress: bool,
    pub ingress: bool,
}

/// Runs a tool; returns stdout or an error message. Abstracted for tests.
pub trait Runner: Send + Sync {
    fn run(&self, program: &str, args: &[String]) -> Result<String, String>;
    /// Same, with `input` on stdin (`nft -f -`).
    fn run_input(&self, program: &str, args: &[String], input: &str) -> Result<String, String>;
}

pub struct SystemRunner;

impl Runner for SystemRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<String, String> {
        let out = std::process::Command::new(program)
            .args(args)
            .output()
            .map_err(|e| format!("{}: {}", program, e))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).to_string())
        } else {
            Err(format!(
                "{} {}: {}",
                program,
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }

    fn run_input(&self, program: &str, args: &[String], input: &str) -> Result<String, String> {
        use std::io::Write;
        let mut child = std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| format!("{}: {}", program, e))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(input.as_bytes())
                .map_err(|e| format!("{}: {}", program, e))?;
        }
        let out = child
            .wait_with_output()
            .map_err(|e| format!("{}: {}", program, e))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).to_string())
        } else {
            Err(format!(
                "{} {}: {}",
                program,
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

/// Kind of `dev`'s root qdisc, from `tc -j qdisc show dev <dev> root`.
pub fn parse_root_kind(json: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    v.as_array()?
        .iter()
        .find(|q| q["root"].as_bool() == Some(true) || q["parent"].is_null())
        .and_then(|q| q["kind"].as_str())
        .map(str::to_string)
}

/// Whether `dev` already has an ingress qdisc.
pub fn has_ingress(json: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(json)
        .ok()
        .and_then(|v| v.as_array().cloned())
        .is_some_and(|a| a.iter().any(|q| q["kind"].as_str() == Some("ingress")))
}

/// Commands that apply shaping on `dev`. Upload: CAKE as the root qdisc.
/// Download: ingress qdisc redirecting into the IFB device, CAKE on the IFB.
/// `diffserv4` honours DSCP marks (used by game traffic priority, step 3).
pub fn apply_commands(dev: &str, cfg: &ShapingConfig) -> Vec<(&'static str, Vec<String>)> {
    let mut cmds = Vec::new();
    if cfg.upload_mbit > 0 {
        let bw = format!("{}mbit", cfg.upload_mbit);
        cmds.push((
            "tc",
            args(&[
                "qdisc",
                "replace",
                "dev",
                dev,
                "root",
                "cake",
                "bandwidth",
                &bw,
                "diffserv4",
            ]),
        ));
    }
    if cfg.download_mbit > 0 {
        let bw = format!("{}mbit", cfg.download_mbit);
        cmds.push(("ip", args(&["link", "add", "name", IFB_DEV, "type", "ifb"])));
        cmds.push(("ip", args(&["link", "set", "dev", IFB_DEV, "up"])));
        cmds.push((
            "tc",
            args(&["qdisc", "add", "dev", dev, "handle", "ffff:", "ingress"]),
        ));
        cmds.push((
            "tc",
            // `ctinfo` copies the DSCP stored in the connection mark (game
            // traffic priority, step 3) onto incoming packets before they reach
            // CAKE on the IFB; without such a mark it changes nothing.
            args(&[
                "filter",
                "add",
                "dev",
                dev,
                "parent",
                "ffff:",
                "protocol",
                "all",
                "matchall",
                "action",
                "ctinfo",
                "dscp",
                "0xfc000000",
                "0x01000000",
                "action",
                "mirred",
                "egress",
                "redirect",
                "dev",
                IFB_DEV,
            ]),
        ));
        cmds.push((
            "tc",
            args(&[
                "qdisc",
                "replace",
                "dev",
                IFB_DEV,
                "root",
                "cake",
                "bandwidth",
                &bw,
                "diffserv4",
                "ingress",
            ]),
        ));
    }
    cmds
}

/// Commands that undo `state`. Each one may fail harmlessly (already gone).
pub fn remove_commands(state: &AppliedState) -> Vec<(&'static str, Vec<String>)> {
    let mut cmds = Vec::new();
    if state.egress {
        cmds.push(("tc", args(&["qdisc", "del", "dev", &state.device, "root"])));
    }
    if state.ingress {
        cmds.push((
            "tc",
            args(&["qdisc", "del", "dev", &state.device, "ingress"]),
        ));
        cmds.push(("ip", args(&["link", "del", IFB_DEV])));
    }
    cmds
}

/// Default-route interface from `/proc/net/route`.
fn default_device() -> Option<String> {
    std::fs::read_to_string("/proc/net/route")
        .ok()
        .and_then(|t| crate::sysmon::network::parse_default_route(&t))
        .map(|(dev, _)| dev)
}

fn load_state() -> Option<AppliedState> {
    std::fs::read_to_string(STATE_PATH)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
}

fn save_state(state: Option<&AppliedState>) {
    match state {
        Some(s) => {
            if let Ok(text) = serde_json::to_string(s) {
                let _ = crate::settings_backup::write_atomic(Path::new(STATE_PATH), &text);
            }
        }
        None => {
            let _ = std::fs::remove_file(STATE_PATH);
        }
    }
}

/// Status reported over D-Bus.
#[derive(Debug, Clone, Serialize, Default, PartialEq)]
pub struct ShapingStatus {
    pub enabled: bool,
    pub download_mbit: u32,
    pub upload_mbit: u32,
    /// Shaping is in place on `device`.
    pub active: bool,
    pub device: Option<String>,
    pub error: Option<String>,
    /// Enabled, but no default route yet (booting / offline). Not an error.
    pub waiting_for_network: bool,
    pub tools_available: bool,
    pub game_priority: bool,
    /// Users with prioritised games running right now.
    pub games_running: u32,
    pub game_error: Option<String>,
    pub app_monitor: bool,
    pub dual_force: bool,
    /// Dual Force is routing right now: games via `dual_wired`, the rest via
    /// `dual_wireless`.
    pub dual_active: bool,
    pub dual_wired: Option<String>,
    pub dual_wireless: Option<String>,
    pub dual_error: Option<String>,
}

pub struct Shaper {
    runner: Box<dyn Runner>,
    config: ShapingConfig,
    applied: Option<AppliedState>,
    error: Option<String>,
    /// Enabled but offline: no default route to shape yet.
    waiting: bool,
    persist: bool,
    /// Games slices the current nftables table matches (step 3).
    game_slices: Vec<crate::netprio::GameSlice>,
    game_error: Option<String>,
    cgroup_root: std::path::PathBuf,
    /// Per-app state (step 4): units in the loaded table, app numbers, the
    /// limits the table was built with, previous counter samples, rates.
    app_units: Vec<crate::netapps::AppUnit>,
    app_index: crate::netapps::AppIndex,
    loaded_limits: Vec<crate::netapps::AppLimit>,
    app_prev: HashMap<(u32, bool), (std::time::Instant, u64)>,
    app_usage: Vec<omen_types::AppUsage>,
    /// Dual Force (step 5): the adapter pair routed right now, and the wired
    /// device the loaded nftables table was built for.
    dual: Option<crate::netdual::DualPair>,
    dual_error: Option<String>,
    loaded_dual_dev: Option<String>,
    /// Whether the loaded table marks games for priority (step 3).
    loaded_prio: bool,
}

impl Shaper {
    pub fn new(runner: Box<dyn Runner>, config: ShapingConfig, persist: bool) -> Self {
        Self {
            runner,
            config,
            applied: None,
            error: None,
            waiting: false,
            persist,
            game_slices: Vec::new(),
            game_error: None,
            cgroup_root: std::path::PathBuf::from("/sys/fs/cgroup"),
            app_units: Vec::new(),
            app_index: crate::netapps::AppIndex::default(),
            loaded_limits: Vec::new(),
            app_prev: HashMap::new(),
            app_usage: Vec::new(),
            dual: None,
            dual_error: None,
            loaded_dual_dev: None,
            loaded_prio: false,
        }
    }

    /// Keep Dual Force's routing rules in line with the config and the
    /// connected adapters. Removing them when a link drops is not urgent: the
    /// kernel already drops that link's routes from our tables, so lookups
    /// fall through to the normal routing.
    pub fn reconcile_dual(&mut self) {
        use crate::netdual;
        if !self.config.dual_force {
            if self.dual.is_some() {
                self.remove_dual();
            }
            self.dual_error = None;
            return;
        }
        let routes = self
            .runner
            .run("ip", &args(&["-j", "-4", "route", "show", "default"]))
            .map(|j| netdual::parse_default_routes(&j))
            .unwrap_or_default();
        let pair = netdual::select_pair(&routes, &crate::sysmon::network::adapter_kind)
            .and_then(|p| {
                if netdual::rp_filter_mode(&p.wired.dev) == 1 {
                    Err(format!(
                        "strict reverse-path filtering (rp_filter=1) on {} would drop game replies; set it to 2 (loose)",
                        p.wired.dev
                    ))
                } else {
                    Ok(p)
                }
            });
        let pair = match pair {
            Ok(p) => p,
            Err(e) => {
                if self.dual.is_some() {
                    self.remove_dual();
                }
                self.dual_error = Some(e);
                return;
            }
        };
        let rules = self
            .runner
            .run("ip", &args(&["-j", "-4", "rule", "show"]))
            .unwrap_or_default();
        if self.dual.as_ref() == Some(&pair) && netdual::rules_in_place(&rules) {
            self.dual_error = None;
            return;
        }
        if self.dual.is_some() {
            self.remove_dual();
        } else if let Some(e) = netdual::foreign_rule_conflict(&rules) {
            self.dual_error = Some(e);
            return;
        }
        for a in netdual::apply_commands(&pair) {
            if let Err(e) = self.runner.run("ip", &a) {
                warn!("netdual: {}", e);
                self.dual = Some(pair);
                self.remove_dual();
                self.dual_error = Some(e);
                return;
            }
        }
        info!(
            "netdual: games via {}, other traffic via {}",
            pair.wired.dev, pair.wireless.dev
        );
        self.dual = Some(pair);
        self.dual_error = None;
    }

    /// Remove Dual Force's rules and tables. Without a record of applying them
    /// (start-up), only when the rules at our priorities look like ours.
    pub fn remove_dual(&mut self) {
        use crate::netdual;
        if self.dual.is_none() {
            let rules = self
                .runner
                .run("ip", &args(&["-j", "-4", "rule", "show"]))
                .unwrap_or_default();
            if netdual::foreign_rule_conflict(&rules).is_some() {
                return;
            }
        } else {
            info!("netdual: removing routing rules");
        }
        for a in netdual::remove_commands() {
            let _ = self.runner.run("ip", &a);
        }
        self.dual = None;
    }

    /// Keep OMEN Space's nftables table in line with the running games (step
    /// 3) and apps (step 4), and refresh per-app rates.
    pub fn reconcile_games(&mut self) {
        let prio = self.config.game_priority;
        let dual_dev = self.dual.as_ref().map(|p| p.wired.dev.clone());
        let games = if prio || dual_dev.is_some() {
            crate::netprio::find_game_slices(&self.cgroup_root)
        } else {
            Vec::new()
        };
        let apps = if self.config.app_monitor {
            crate::netapps::find_app_units(&self.cgroup_root)
        } else {
            Vec::new()
        };
        let mut ids: Vec<String> = apps.iter().map(|a| a.app_id.clone()).collect();
        ids.dedup();
        self.app_index.assign(&ids);

        let unchanged = games == self.game_slices
            && apps == self.app_units
            && self.config.app_limits == self.loaded_limits
            && (games.is_empty() || (prio == self.loaded_prio && dual_dev == self.loaded_dual_dev))
            && self.game_error.is_none();
        if !unchanged {
            if games.is_empty() && apps.is_empty() {
                self.remove_game_rules();
                self.game_error = None;
            } else {
                let mut extra =
                    crate::netapps::chains(&apps, &self.app_index, &self.config.app_limits);
                if let Some(ref dev) = dual_dev {
                    if !games.is_empty() {
                        extra.push_str(&crate::netdual::chains(&games, dev));
                    }
                }
                let prio_slices: &[crate::netprio::GameSlice] = if prio { &games } else { &[] };
                match self.runner.run_input(
                    "nft",
                    &args(&["-f", "-"]),
                    &crate::netprio::ruleset(prio_slices, &extra),
                ) {
                    Ok(_) => {
                        if games != self.game_slices && !games.is_empty() {
                            info!(
                                "netprio: matching game traffic in {}",
                                games
                                    .iter()
                                    .map(|s| s.path.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            );
                        }
                        if apps.len() != self.app_units.len() {
                            info!("netapps: monitoring {} app unit(s)", apps.len());
                        }
                        self.game_slices = games;
                        self.app_units = apps;
                        self.loaded_limits = self.config.app_limits.clone();
                        self.loaded_prio = prio;
                        self.loaded_dual_dev = dual_dev;
                        // Reloading resets the counters.
                        self.app_prev.clear();
                        self.game_error = None;
                    }
                    Err(e) => {
                        warn!("netprio: {}", e);
                        self.game_error = Some(e);
                    }
                }
            }
        }
        self.refresh_app_usage();
    }

    /// Per-app rates from the counter rules, plus configured apps not running.
    fn refresh_app_usage(&mut self) {
        let mut usage: BTreeMap<String, omen_types::AppUsage> = BTreeMap::new();
        if self.config.app_monitor && !self.app_units.is_empty() {
            let now = std::time::Instant::now();
            let counters = self
                .runner
                .run(
                    "nft",
                    &args(&["-j", "list", "table", "inet", crate::netprio::TABLE]),
                )
                .map(|j| crate::netapps::parse_counters(&j))
                .unwrap_or_default();
            for u in &self.app_units {
                usage
                    .entry(u.app_id.clone())
                    .or_insert_with(|| omen_types::AppUsage {
                        app: u.app_id.clone(),
                        running: true,
                        ..Default::default()
                    });
            }
            for ((n, out), bytes) in counters {
                let prev = self.app_prev.insert((n, out), (now, bytes));
                let r = crate::sysmon::network::rate(prev, now, bytes);
                if let Some(e) = self.app_index.app_of(n).and_then(|a| usage.get_mut(a)) {
                    if out {
                        e.tx_bps = r;
                    } else {
                        e.rx_bps = r;
                    }
                }
            }
        }
        if self.config.app_monitor {
            for l in &self.config.app_limits {
                let e = usage
                    .entry(l.app.clone())
                    .or_insert_with(|| omen_types::AppUsage {
                        app: l.app.clone(),
                        ..Default::default()
                    });
                e.download_kbit = l.download_kbit;
                e.upload_kbit = l.upload_kbit;
            }
        }
        let mut v: Vec<_> = usage.into_values().collect();
        // Busiest first, then by name.
        v.sort_by(|a, b| {
            (b.rx_bps + b.tx_bps)
                .partial_cmp(&(a.rx_bps + a.tx_bps))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.app.cmp(&b.app))
        });
        self.app_usage = v;
    }

    /// Delete OMEN Space's nftables table (also leftovers of a previous run).
    pub fn remove_game_rules(&mut self) {
        if !self.game_slices.is_empty() || !self.app_units.is_empty() {
            info!("netprio: no prioritised games or monitored apps; removing rules");
        }
        let _ = self.runner.run("nft", &crate::netprio::delete_table_args());
        self.game_slices.clear();
        self.app_units.clear();
        self.loaded_limits.clear();
        self.app_prev.clear();
    }

    fn tools_available(&self) -> bool {
        self.runner.run("tc", &args(&["-V"])).is_ok()
            && self.runner.run("ip", &args(&["-V"])).is_ok()
    }

    fn set_applied(&mut self, s: Option<AppliedState>) {
        if self.persist {
            save_state(s.as_ref());
        }
        self.applied = s;
    }

    /// Undo whatever is recorded (this run or a previous, crashed one).
    pub fn remove(&mut self, leftover: Option<AppliedState>) {
        let state = self.applied.clone().or(leftover);
        if let Some(state) = state {
            // Only delete a root qdisc that is still our CAKE.
            let root_is_ours = self
                .runner
                .run(
                    "tc",
                    &args(&["-j", "qdisc", "show", "dev", &state.device, "root"]),
                )
                .ok()
                .and_then(|j| parse_root_kind(&j))
                .is_some_and(|k| k == "cake");
            let state = AppliedState {
                egress: state.egress && root_is_ours,
                ..state
            };
            for (prog, a) in remove_commands(&state) {
                let _ = self.runner.run(prog, &a);
            }
            info!("netshape: removed shaping from {}", state.device);
        }
        self.set_applied(None);
    }

    /// Bring the system in line with the config for the default-route device.
    pub fn reconcile(&mut self, device: Option<String>) {
        self.waiting = false;
        if !self.config.enabled {
            if self.applied.is_some() {
                self.remove(None);
            }
            self.error = None;
            return;
        }
        let Some(dev) = device else {
            // Offline (or still booting): nothing to shape. Not an error; the
            // monitor applies shaping as soon as a default route appears.
            self.error = None;
            self.waiting = true;
            if self.applied.is_some() {
                self.remove(None);
            }
            return;
        };
        if !self.tools_available() {
            self.error = Some("needs the `tc` and `ip` tools (iproute2)".to_string());
            return;
        }
        // Already applied on this device and our CAKE is still there: nothing to do.
        if let Some(ref a) = self.applied {
            if a.device == dev && self.still_in_place(a) {
                self.error = None;
                return;
            }
            self.remove(None);
        }
        if let Err(e) = self.apply(&dev) {
            warn!("netshape: {}", e);
            self.error = Some(e);
        } else {
            self.error = None;
        }
    }

    fn still_in_place(&self, a: &AppliedState) -> bool {
        let root_ok = !a.egress
            || self
                .runner
                .run(
                    "tc",
                    &args(&["-j", "qdisc", "show", "dev", &a.device, "root"]),
                )
                .ok()
                .and_then(|j| parse_root_kind(&j))
                .is_some_and(|k| k == "cake");
        let ingress_ok = !a.ingress
            || self
                .runner
                .run("tc", &args(&["-j", "qdisc", "show", "dev", &a.device]))
                .is_ok_and(|j| has_ingress(&j));
        root_ok && ingress_ok
    }

    fn apply(&mut self, dev: &str) -> Result<(), String> {
        let root = self
            .runner
            .run("tc", &args(&["-j", "qdisc", "show", "dev", dev, "root"]))
            .map_err(|e| format!("cannot read qdisc of {}: {}", dev, e))?;
        if self.config.upload_mbit > 0 {
            if let Some(kind) = parse_root_kind(&root) {
                if !DEFAULT_ROOT_KINDS.contains(&kind.as_str()) {
                    return Err(format!(
                        "{} already has a custom root qdisc ({}); not replacing it",
                        dev, kind
                    ));
                }
            }
        }
        if self.config.download_mbit > 0 {
            let all = self
                .runner
                .run("tc", &args(&["-j", "qdisc", "show", "dev", dev]))
                .unwrap_or_default();
            if has_ingress(&all) {
                return Err(format!(
                    "{} already has an ingress qdisc; not replacing it",
                    dev
                ));
            }
        }
        // Record first, so a crash half-way is still cleaned up.
        self.set_applied(Some(AppliedState {
            device: dev.to_string(),
            egress: self.config.upload_mbit > 0,
            ingress: self.config.download_mbit > 0,
        }));
        for (prog, a) in apply_commands(dev, &self.config) {
            if let Err(e) = self.runner.run(prog, &a) {
                self.remove(None);
                return Err(e);
            }
        }
        info!(
            "netshape: CAKE on {} (download {} Mbit/s, upload {} Mbit/s)",
            dev, self.config.download_mbit, self.config.upload_mbit
        );
        Ok(())
    }

    pub fn status(&self) -> ShapingStatus {
        ShapingStatus {
            enabled: self.config.enabled,
            download_mbit: self.config.download_mbit,
            upload_mbit: self.config.upload_mbit,
            active: self.applied.is_some(),
            device: self.applied.as_ref().map(|a| a.device.clone()),
            error: self.error.clone(),
            waiting_for_network: self.waiting,
            tools_available: self.tools_available(),
            game_priority: self.config.game_priority,
            games_running: crate::netprio::count_game_scopes(&self.cgroup_root, &self.game_slices),
            game_error: self.game_error.clone(),
            app_monitor: self.config.app_monitor,
            dual_force: self.config.dual_force,
            dual_active: self.dual.is_some(),
            dual_wired: self.dual.as_ref().map(|p| p.wired.dev.clone()),
            dual_wireless: self.dual.as_ref().map(|p| p.wireless.dev.clone()),
            dual_error: self.dual_error.clone(),
        }
    }
}

/// D-Bus service `org.hp.omen.Network` at `/org/hp/omen/Network`.
#[derive(Clone)]
pub struct NetworkService {
    shaper: Arc<Mutex<Shaper>>,
}

impl NetworkService {
    /// Clean up after a crashed run, then apply the saved config.
    pub async fn new() -> Self {
        let mut shaper = Shaper::new(Box::new(SystemRunner), ShapingConfig::load(), true);
        let leftover = load_state();
        let svc = tokio::task::spawn_blocking(move || {
            if leftover.is_some() {
                shaper.remove(leftover);
            }
            // Our nftables table is never meant to outlive the daemon.
            shaper.remove_game_rules();
            shaper.remove_dual();
            shaper.reconcile(default_device());
            shaper.reconcile_dual();
            shaper.reconcile_games();
            shaper
        })
        .await
        .unwrap_or_else(|_| Shaper::new(Box::new(SystemRunner), ShapingConfig::default(), true));
        Self {
            shaper: Arc::new(Mutex::new(svc)),
        }
    }

    /// Re-apply when the default route moves to another adapter or something
    /// removed our qdisc (e.g. the adapter was re-created).
    pub fn start_monitor(&self) {
        let shaper = self.shaper.clone();
        tokio::spawn(async move {
            let mut tick: u64 = 0;
            // Scopes GameMode-registered games for the rules below (netgames.rs).
            let mut games_helper = crate::netgames::HelperSupervisor::new();
            loop {
                // Games are checked every 2 s so a starting game is prioritised
                // quickly; the adapter / qdisc every RECHECK_SECS.
                tokio::time::sleep(std::time::Duration::from_secs(GAME_RECHECK_SECS)).await;
                tick += GAME_RECHECK_SECS;
                let mut g = shaper.lock().await;
                games_helper.ensure(g.config.game_priority || g.config.dual_force);
                if g.config.dual_force || g.dual.is_some() {
                    tokio::task::block_in_place(|| g.reconcile_dual());
                }
                if g.config.game_priority
                    || g.config.dual_force
                    || g.config.app_monitor
                    || !g.game_slices.is_empty()
                    || !g.app_units.is_empty()
                {
                    tokio::task::block_in_place(|| g.reconcile_games());
                }
                // While waiting for a network, look every tick (a cheap read of
                // /proc/net/route) so shaping starts right after it comes up.
                let due = tick.is_multiple_of(RECHECK_SECS) || g.waiting;
                if !due || (!g.config.enabled && g.applied.is_none()) {
                    continue;
                }
                let dev = default_device();
                tokio::task::block_in_place(|| g.reconcile(dev));
            }
        });
    }

    /// Remove shaping on daemon shutdown (it is re-applied on the next start).
    pub async fn shutdown(&self) {
        let mut g = self.shaper.lock().await;
        tokio::task::block_in_place(|| {
            g.remove(None);
            g.remove_game_rules();
            g.remove_dual();
        });
    }
}

#[interface(name = "org.hp.omen.Network")]
impl NetworkService {
    /// JSON `ShapingStatus`.
    async fn get_shaping(&self) -> String {
        let g = self.shaper.lock().await;
        let st = tokio::task::block_in_place(|| g.status());
        serde_json::to_string(&st).unwrap_or_else(|_| "{}".to_string())
    }

    /// Enable / disable "reduce lag under load". Bandwidths in Mbit/s, 0 = do
    /// not shape that direction. Returns the new status as JSON.
    async fn set_shaping(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        enabled: bool,
        download_mbit: u32,
        upload_mbit: u32,
    ) -> fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Everyday,
            "change Network Booster settings",
            "SetShaping",
            &format!(
                "enabled={enabled:?} download_mbit={download_mbit:?} upload_mbit={upload_mbit:?}"
            ),
        )
        .await?;
        self.set_shaping_inner(enabled, download_mbit, upload_mbit)
            .await
    }

    /// Enable / disable per-app usage & limits (step 4). Returns the status JSON.
    async fn set_app_monitor(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        enabled: bool,
    ) -> fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Everyday,
            "change Network Booster settings",
            "SetAppMonitor",
            &format!("enabled={enabled:?}"),
        )
        .await?;
        self.set_app_monitor_inner(enabled).await
    }

    /// JSON list of per-app usage (`omen_types::AppUsage`), busiest first.
    async fn get_app_usage(&self) -> String {
        let g = self.shaper.lock().await;
        serde_json::to_string(&g.app_usage).unwrap_or_else(|_| "[]".to_string())
    }

    /// Set an app's caps in kbit/s (0 = none; both 0 removes the entry).
    async fn set_app_limit(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        app: String,
        download_kbit: u32,
        upload_kbit: u32,
    ) -> fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Everyday,
            "change Network Booster settings",
            "SetAppLimit",
            &format!("app={app:?} download_kbit={download_kbit:?} upload_kbit={upload_kbit:?}"),
        )
        .await?;
        self.set_app_limit_inner(app, download_kbit, upload_kbit)
            .await
    }

    /// Enable / disable Dual Force (step 5). Returns the status JSON.
    async fn set_dual_force(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        enabled: bool,
    ) -> fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Everyday,
            "change Network Booster settings",
            "SetDualForce",
            &format!("enabled={enabled:?}"),
        )
        .await?;
        self.set_dual_force_inner(enabled).await
    }

    /// Enable / disable game traffic priority (step 3). Returns the status JSON.
    async fn set_game_priority(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        enabled: bool,
    ) -> fdo::Result<String> {
        crate::authz::require(
            conn,
            &hdr,
            crate::authz::Level::Everyday,
            "change Network Booster settings",
            "SetGamePriority",
            &format!("enabled={enabled:?}"),
        )
        .await?;
        self.set_game_priority_inner(enabled).await
    }
}

/// Bodies of the D-Bus methods above that check authorization (Security
/// step 2). The D-Bus methods call these after `authz::require`; daemon-
/// internal callers and tests call them directly.
impl NetworkService {
    pub(crate) async fn set_shaping_inner(
        &self,
        enabled: bool,
        download_mbit: u32,
        upload_mbit: u32,
    ) -> fdo::Result<String> {
        let mut g = self.shaper.lock().await;
        let cfg = ShapingConfig {
            enabled,
            download_mbit,
            upload_mbit,
            game_priority: g.config.game_priority,
            app_monitor: g.config.app_monitor,
            app_limits: g.config.app_limits.clone(),
            dual_force: g.config.dual_force,
        };
        cfg.validate().map_err(fdo::Error::InvalidArgs)?;
        cfg.save().map_err(fdo::Error::Failed)?;
        g.config = cfg;
        let st = tokio::task::block_in_place(|| {
            // Bandwidth changes need a fresh apply.
            if g.applied.is_some() {
                g.remove(None);
            }
            g.reconcile(default_device());
            g.status()
        });
        Ok(serde_json::to_string(&st).unwrap_or_else(|_| "{}".to_string()))
    }

    pub(crate) async fn set_app_monitor_inner(&self, enabled: bool) -> fdo::Result<String> {
        let mut g = self.shaper.lock().await;
        let mut cfg = g.config.clone();
        cfg.app_monitor = enabled;
        cfg.save().map_err(fdo::Error::Failed)?;
        g.config = cfg;
        let st = tokio::task::block_in_place(|| {
            g.reconcile_games();
            g.status()
        });
        Ok(serde_json::to_string(&st).unwrap_or_else(|_| "{}".to_string()))
    }

    pub(crate) async fn set_app_limit_inner(
        &self,
        app: String,
        download_kbit: u32,
        upload_kbit: u32,
    ) -> fdo::Result<String> {
        let mut g = self.shaper.lock().await;
        let mut cfg = g.config.clone();
        cfg.app_limits.retain(|l| l.app != app);
        if download_kbit > 0 || upload_kbit > 0 {
            cfg.app_limits.push(crate::netapps::AppLimit {
                app,
                download_kbit,
                upload_kbit,
            });
            cfg.app_limits.sort_by(|a, b| a.app.cmp(&b.app));
        }
        cfg.validate().map_err(fdo::Error::InvalidArgs)?;
        cfg.save().map_err(fdo::Error::Failed)?;
        g.config = cfg;
        tokio::task::block_in_place(|| g.reconcile_games());
        Ok(serde_json::to_string(&g.app_usage).unwrap_or_else(|_| "[]".to_string()))
    }

    pub(crate) async fn set_dual_force_inner(&self, enabled: bool) -> fdo::Result<String> {
        let mut g = self.shaper.lock().await;
        let mut cfg = g.config.clone();
        cfg.dual_force = enabled;
        cfg.save().map_err(fdo::Error::Failed)?;
        g.config = cfg;
        let st = tokio::task::block_in_place(|| {
            g.reconcile_dual();
            g.reconcile_games();
            g.status()
        });
        Ok(serde_json::to_string(&st).unwrap_or_else(|_| "{}".to_string()))
    }

    pub(crate) async fn set_game_priority_inner(&self, enabled: bool) -> fdo::Result<String> {
        let mut g = self.shaper.lock().await;
        let mut cfg = g.config.clone();
        cfg.game_priority = enabled;
        cfg.save().map_err(fdo::Error::Failed)?;
        g.config = cfg;
        let st = tokio::task::block_in_place(|| {
            g.reconcile_games();
            g.status()
        });
        Ok(serde_json::to_string(&st).unwrap_or_else(|_| "{}".to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    /// Records commands; answers `tc -j qdisc show` with configurable JSON.
    struct FakeRunner {
        log: Arc<StdMutex<Vec<String>>>,
        /// Root qdisc kind of devices not listed in `cake_on`.
        root_kind: String,
        /// Devices where our CAKE is currently the root qdisc.
        cake_on: Arc<StdMutex<Vec<String>>>,
        all_json: String,
        fail_on: Option<&'static str>,
    }

    impl Runner for FakeRunner {
        fn run_input(&self, program: &str, a: &[String], input: &str) -> Result<String, String> {
            self.log.lock().unwrap().push(format!(
                "{} {} <<{}",
                program,
                a.join(" "),
                input.lines().count()
            ));
            Ok(String::new())
        }

        fn run(&self, program: &str, a: &[String]) -> Result<String, String> {
            let line = format!("{} {}", program, a.join(" "));
            if a.first().map(String::as_str) == Some("-j") {
                if a.last().map(String::as_str) != Some("root") {
                    return Ok(self.all_json.clone());
                }
                let dev = &a[4];
                let kind = if self.cake_on.lock().unwrap().contains(dev) {
                    "cake".to_string()
                } else {
                    self.root_kind.clone()
                };
                return Ok(format!(
                    r#"[{{"kind":"{}","handle":"0:","root":true}}]"#,
                    kind
                ));
            }
            if a.first().map(String::as_str) == Some("-V") {
                return Ok(String::new());
            }
            self.log.lock().unwrap().push(line.clone());
            if let Some(f) = self.fail_on {
                if line.contains(f) {
                    return Err(format!("failed: {}", line));
                }
            }
            if a.len() > 4 && a[0] == "qdisc" && a[4] == "root" {
                let dev = a[3].clone();
                let mut on = self.cake_on.lock().unwrap();
                if a[1] == "replace" && a.get(5).map(String::as_str) == Some("cake") {
                    on.push(dev);
                } else if a[1] == "del" {
                    on.retain(|d| *d != dev);
                }
            }
            Ok(String::new())
        }
    }

    fn shaper(
        root_kind: &str,
        cfg: ShapingConfig,
        fail_on: Option<&'static str>,
    ) -> (Shaper, Arc<StdMutex<Vec<String>>>) {
        let log = Arc::new(StdMutex::new(Vec::new()));
        let runner = FakeRunner {
            log: log.clone(),
            root_kind: root_kind.to_string(),
            cake_on: Arc::new(StdMutex::new(Vec::new())),
            all_json: "[]".to_string(),
            fail_on,
        };
        (Shaper::new(Box::new(runner), cfg, false), log)
    }

    #[test]
    fn dual_force_without_two_links_changes_nothing() {
        let cfg = ShapingConfig {
            dual_force: true,
            ..Default::default()
        };
        let (mut sh, log) = shaper("fq_codel", cfg, None);
        sh.reconcile_dual();
        let st = sh.status();
        assert!(st.dual_force && !st.dual_active);
        assert!(st.dual_error.unwrap().contains("Ethernet"));
        assert!(
            !log.lock().unwrap().iter().any(|l| l.contains(" rule ")),
            "no routing rule touched"
        );
    }

    fn on(down: u32, up: u32) -> ShapingConfig {
        ShapingConfig {
            enabled: true,
            download_mbit: down,
            upload_mbit: up,
            ..Default::default()
        }
    }

    #[test]
    fn applies_cake_both_directions_and_removes_it() {
        let (mut s, log) = shaper("fq_codel", on(300, 30), None);
        s.reconcile(Some("eno1".into()));
        assert!(s.status().active, "{:?}", s.status().error);
        let cmds = log.lock().unwrap().clone();
        assert_eq!(
            cmds,
            vec![
                "tc qdisc replace dev eno1 root cake bandwidth 30mbit diffserv4",
                "ip link add name omen-ifb0 type ifb",
                "ip link set dev omen-ifb0 up",
                "tc qdisc add dev eno1 handle ffff: ingress",
                "tc filter add dev eno1 parent ffff: protocol all matchall action ctinfo dscp 0xfc000000 0x01000000 action mirred egress redirect dev omen-ifb0",
                "tc qdisc replace dev omen-ifb0 root cake bandwidth 300mbit diffserv4 ingress",
            ]
        );
        log.lock().unwrap().clear();
        s.config.enabled = false;
        s.reconcile(Some("eno1".into()));
        assert!(!s.status().active);
        assert_eq!(
            log.lock().unwrap().clone(),
            vec![
                "tc qdisc del dev eno1 root",
                "tc qdisc del dev eno1 ingress",
                "ip link del omen-ifb0",
            ]
        );
    }

    #[test]
    fn never_replaces_a_custom_root_qdisc() {
        let (mut s, log) = shaper("htb", on(0, 30), None);
        s.reconcile(Some("eno1".into()));
        let st = s.status();
        assert!(!st.active);
        assert!(st.error.unwrap().contains("custom root qdisc (htb)"));
        assert!(log.lock().unwrap().is_empty(), "nothing was changed");
    }

    #[test]
    fn a_failed_step_rolls_back() {
        let (mut s, log) = shaper("fq_codel", on(300, 30), Some("type ifb"));
        s.reconcile(Some("eno1".into()));
        let st = s.status();
        assert!(!st.active);
        assert!(st.error.is_some());
        let cmds = log.lock().unwrap().clone();
        // Egress was applied, then everything recorded is removed again.
        assert!(cmds.contains(&"tc qdisc del dev eno1 root".to_string()));
        assert!(cmds.contains(&"ip link del omen-ifb0".to_string()));
    }

    #[test]
    fn moves_to_the_new_default_route_device() {
        let (mut s, log) = shaper("fq_codel", on(0, 20), None);
        s.reconcile(Some("eno1".into()));
        log.lock().unwrap().clear();
        s.reconcile(Some("wlan0".into()));
        let cmds = log.lock().unwrap().clone();
        assert_eq!(cmds[0], "tc qdisc del dev eno1 root");
        assert!(cmds
            .iter()
            .any(|c| c.starts_with("tc qdisc replace dev wlan0 root cake")));
        assert_eq!(s.status().device.as_deref(), Some("wlan0"));
    }

    #[test]
    fn offline_removes_and_waits() {
        let (mut s, _) = shaper("fq_codel", on(0, 20), None);
        s.reconcile(Some("eno1".into()));
        s.reconcile(None);
        let st = s.status();
        assert!(!st.active);
        assert!(st.waiting_for_network);
        // Being offline is not an error.
        assert_eq!(st.error, None);
        // Back online: applied again, and no longer waiting.
        s.reconcile(Some("eno1".into()));
        let st = s.status();
        assert!(st.active);
        assert!(!st.waiting_for_network);
    }

    #[test]
    fn disabled_is_never_waiting() {
        let (mut s, _) = shaper("fq_codel", ShapingConfig::default(), None);
        s.reconcile(None);
        assert!(!s.status().waiting_for_network);
    }

    #[test]
    fn leftover_from_a_crash_is_removed() {
        let (mut s, log) = shaper("cake", ShapingConfig::default(), None);
        s.remove(Some(AppliedState {
            device: "eno1".into(),
            egress: true,
            ingress: true,
        }));
        assert_eq!(
            log.lock().unwrap().clone(),
            vec![
                "tc qdisc del dev eno1 root",
                "tc qdisc del dev eno1 ingress",
                "ip link del omen-ifb0",
            ]
        );
    }

    #[test]
    fn leftover_root_is_kept_if_it_is_no_longer_our_cake() {
        let (mut s, log) = shaper("fq_codel", ShapingConfig::default(), None);
        s.remove(Some(AppliedState {
            device: "eno1".into(),
            egress: true,
            ingress: false,
        }));
        assert!(log.lock().unwrap().is_empty());
    }

    #[test]
    fn game_rules_follow_running_games() {
        let (mut s, log) = shaper("fq_codel", ShapingConfig::default(), None);
        let root = std::env::temp_dir().join(format!("omen-netprio-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mgr = root.join("user.slice/user-1000.slice/user@1000.service");
        std::fs::create_dir_all(&mgr).unwrap();
        s.cgroup_root = root.clone();

        // Off: nothing is loaded even if a game runs.
        std::fs::create_dir_all(mgr.join(crate::netprio::SLICE_NAME)).unwrap();
        s.reconcile_games();
        assert!(log.lock().unwrap().is_empty());

        // On with a running game: the table is loaded once.
        std::fs::create_dir_all(
            mgr.join(crate::netprio::SLICE_NAME)
                .join("omen-game-7.scope"),
        )
        .unwrap();
        s.config.game_priority = true;
        s.reconcile_games();
        s.reconcile_games();
        let cmds = log.lock().unwrap().clone();
        assert_eq!(cmds.len(), 1, "{:?}", cmds);
        assert!(cmds[0].starts_with("nft -f - <<"));
        assert_eq!(s.status().games_running, 1);

        // The slice is gone (systemd stopped it): the table is deleted.
        std::fs::remove_dir_all(mgr.join(crate::netprio::SLICE_NAME)).unwrap();
        s.reconcile_games();
        assert_eq!(
            log.lock().unwrap().last().unwrap(),
            "nft delete table inet omen_space"
        );
        assert_eq!(s.status().games_running, 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn app_rules_count_and_limit_running_apps() {
        let (mut s, log) = shaper("fq_codel", ShapingConfig::default(), None);
        let root = std::env::temp_dir().join(format!("omen-netapps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let apps = root.join("user.slice/user-1000.slice/user@1000.service/app.slice");
        std::fs::create_dir_all(apps.join("app-discord-10949.scope")).unwrap();
        s.cgroup_root = root.clone();
        s.config.app_monitor = true;
        s.reconcile_games();
        let cmds = log.lock().unwrap().clone();
        assert!(
            cmds.iter().any(|c| c.starts_with("nft -f - <<")),
            "{:?}",
            cmds
        );
        assert_eq!(s.app_usage.len(), 1);
        assert!(s.app_usage[0].running);
        assert_eq!(s.app_usage[0].app, "discord");

        // A limit for an app that is not running is listed; limits reload the table.
        log.lock().unwrap().clear();
        s.config.app_limits = vec![crate::netapps::AppLimit {
            app: "steam".into(),
            download_kbit: 50_000,
            upload_kbit: 0,
        }];
        s.reconcile_games();
        assert!(log
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.starts_with("nft -f - <<")));
        let steam = s.app_usage.iter().find(|u| u.app == "steam").unwrap();
        assert!(!steam.running);
        assert_eq!(steam.download_kbit, 50_000);

        // Off: the table goes away.
        s.config.app_monitor = false;
        s.reconcile_games();
        assert_eq!(
            log.lock().unwrap().last().unwrap(),
            "nft delete table inet omen_space"
        );
        assert!(s.app_usage.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn config_validation() {
        assert!(on(300, 30).validate().is_ok());
        assert!(on(0, 0).validate().is_err());
        assert!(on(200_000, 0).validate().is_err());
        assert!(
            ShapingConfig::default().validate().is_ok(),
            "off with zeros"
        );
        let mut c = ShapingConfig {
            app_limits: vec![
                crate::netapps::AppLimit {
                    app: "a".into(),
                    download_kbit: 1,
                    upload_kbit: 0,
                },
                crate::netapps::AppLimit {
                    app: "a".into(),
                    download_kbit: 2,
                    upload_kbit: 0,
                },
            ],
            ..Default::default()
        };
        assert!(c.validate().is_err(), "duplicate app");
        c.app_limits = vec![crate::netapps::AppLimit {
            app: "x\"y".into(),
            download_kbit: 1,
            upload_kbit: 0,
        }];
        assert!(c.validate().is_err(), "quote in app name");
    }

    #[test]
    fn parses_tc_json() {
        assert_eq!(
            parse_root_kind(r#"[{"kind":"fq_codel","handle":"0:","root":true,"refcnt":2}]"#)
                .as_deref(),
            Some("fq_codel")
        );
        assert!(has_ingress(
            r#"[{"kind":"mq","root":true},{"kind":"ingress","handle":"ffff:","parent":"ffff:fff1"}]"#
        ));
        assert!(!has_ingress(r#"[{"kind":"mq","root":true}]"#));
        assert_eq!(parse_root_kind("not json"), None);
    }
}
