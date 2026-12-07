//! Games from any launcher, recognised through Feral GameMode (#458 follow-up).
//!
//! Steam games are found by the scope the Steam client starts them in, and
//! `omen-cli game-run` puts other games in `omen_games.slice` (step 3). Games
//! started by Heroic, Lutris, Hydra and similar launchers otherwise share the
//! launcher's own cgroup, so the network rules cannot tell them apart from the
//! launcher. Most of those games already run through GameMode (`gamemoderun`,
//! or the launcher's "GameMode" option), which knows their PIDs.
//!
//! While game priority or Dual Force is on, the daemon runs a small helper as
//! the desktop user (like the GameMode trigger, since a root process cannot
//! join the session bus). Every [`SCAN_SECS`] it asks GameMode for the
//! registered games and asks the user's own systemd to move each game's
//! process tree into a scope under `omen_games.slice`, the same thing
//! `omen-cli game-run` does at launch. The existing rules then match the game.
//!
//! Safety:
//! - only processes of this user, inside the user's systemd manager, and only
//!   GameMode-registered processes and their descendants (never the launcher);
//! - never processes under the Steam client (`app-steam…`): Steam scopes its
//!   games itself, and moving them could confuse it;
//! - never starts `gamemoded`: nothing is done unless it is already running.

use std::collections::{BTreeMap, HashMap, HashSet};

/// argv[1] that turns the daemon binary into the unprivileged game-scope helper.
pub const HELPER_ARG: &str = "--game-scope-watch";
pub const SCAN_SECS: u64 = 2;
const GM_NAME: &str = "com.feralinteractive.GameMode";

/// A process as seen in `/proc`: parent and cgroup path (`/user.slice/…`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcInfo {
    pub ppid: u32,
    pub cgroup: String,
}

/// Parent PID from `/proc/<pid>/stat` (the command name may contain spaces
/// and parentheses, so fields are counted after the last `)`).
pub fn parse_ppid(stat: &str) -> Option<u32> {
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(1)?.parse().ok()
}

/// cgroup v2 path from `/proc/<pid>/cgroup` (`0::/path`).
pub fn parse_cgroup(text: &str) -> Option<String> {
    text.lines()
        .find_map(|l| l.strip_prefix("0::"))
        .map(|p| p.trim().to_string())
}

/// Whether a process in `cgroup` may be moved into a game scope.
pub fn movable(cgroup: &str, uid: u32) -> bool {
    let manager = format!("/user@{}.service/", uid);
    cgroup.contains(&manager)
        && !cgroup.contains(&format!("/{}", crate::netprio::SLICE_NAME))
        && !cgroup.contains("/app-steam")
}

/// For each GameMode-registered process tree, the processes still to move,
/// keyed by the topmost registered PID of the tree (which names the scope).
pub fn plan_moves(
    registered: &[u32],
    procs: &HashMap<u32, ProcInfo>,
    uid: u32,
) -> BTreeMap<u32, Vec<u32>> {
    let reg: HashSet<u32> = registered
        .iter()
        .copied()
        .filter(|p| procs.contains_key(p))
        .collect();
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (&pid, info) in procs {
        children.entry(info.ppid).or_default().push(pid);
    }
    // Topmost registered ancestor of a registered PID (gamemoderun chains
    // register several processes of the same game).
    let root_of = |mut pid: u32| {
        let mut root = pid;
        let mut guard = 0;
        while let Some(info) = procs.get(&pid) {
            if info.ppid <= 1 || guard > 64 {
                break;
            }
            pid = info.ppid;
            if reg.contains(&pid) {
                root = pid;
            }
            guard += 1;
        }
        root
    };
    let mut out: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    let mut seen = HashSet::new();
    let mut roots: Vec<u32> = reg.iter().map(|&p| root_of(p)).collect();
    roots.sort_unstable();
    roots.dedup();
    for root in roots {
        let mut stack = vec![root];
        while let Some(pid) = stack.pop() {
            if !seen.insert(pid) {
                continue;
            }
            if let Some(info) = procs.get(&pid) {
                if movable(&info.cgroup, uid) {
                    out.entry(root).or_default().push(pid);
                }
            }
            if let Some(c) = children.get(&pid) {
                stack.extend(c.iter().copied());
            }
        }
    }
    for v in out.values_mut() {
        v.sort_unstable();
    }
    out
}

/// Scope name for the game tree rooted at `root`.
pub fn scope_name(root: u32) -> String {
    format!("omen-game-gm{}.scope", root)
}

/// This user's processes from `/proc`.
fn read_procs(uid: u32) -> HashMap<u32, ProcInfo> {
    use std::os::unix::fs::MetadataExt;
    let mut out = HashMap::new();
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return out;
    };
    for e in dir.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if e.metadata().map(|m| m.uid()).ok() != Some(uid) {
            continue;
        }
        let p = e.path();
        let (Some(ppid), Some(cgroup)) = (
            std::fs::read_to_string(p.join("stat"))
                .ok()
                .and_then(|s| parse_ppid(&s)),
            std::fs::read_to_string(p.join("cgroup"))
                .ok()
                .and_then(|s| parse_cgroup(&s)),
        ) else {
            continue;
        };
        out.insert(pid, ProcInfo { ppid, cgroup });
    }
    out
}

// ── Helper side (runs as the desktop user) ────────────────────────────────────

#[zbus::proxy(
    interface = "com.feralinteractive.GameMode",
    default_service = "com.feralinteractive.GameMode",
    default_path = "/com/feralinteractive/GameMode"
)]
trait GameModeGames {
    fn list_games(&self) -> zbus::Result<Vec<(i32, zbus::zvariant::OwnedObjectPath)>>;
}

#[zbus::proxy(
    interface = "org.freedesktop.systemd1.Manager",
    default_service = "org.freedesktop.systemd1",
    default_path = "/org/freedesktop/systemd1"
)]
trait UserManager {
    fn start_transient_unit(
        &self,
        name: &str,
        mode: &str,
        properties: &[(&str, zbus::zvariant::Value<'_>)],
        aux: &[(&str, &[(&str, zbus::zvariant::Value<'_>)])],
    ) -> zbus::Result<zbus::zvariant::OwnedObjectPath>;
    fn attach_processes_to_unit(
        &self,
        unit: &str,
        subcgroup: &str,
        pids: &[u32],
    ) -> zbus::Result<()>;
}

fn emit(line: &str) -> bool {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    writeln!(out, "{}", line).is_ok() && out.flush().is_ok()
}

/// Entry point for `omen-space-daemon --game-scope-watch`.
pub async fn run_helper() -> i32 {
    match helper().await {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("omen-space game-scope helper: {}", e);
            1
        }
    }
}

async fn helper() -> zbus::Result<()> {
    use zbus::zvariant::Value;
    let uid = unsafe { libc::getuid() };
    let conn = zbus::Connection::session().await?;
    let dbus = zbus::fdo::DBusProxy::new(&conn).await?;
    let gm = GameModeGamesProxy::new(&conn).await?;
    let systemd = UserManagerProxy::new(&conn).await?;
    let gm_name = zbus::names::BusName::try_from(GM_NAME)?;
    // Scopes this helper created, so later stragglers are attached instead.
    let mut created: HashSet<String> = HashSet::new();
    if !emit("ready") {
        return Ok(());
    }
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(SCAN_SECS)).await;
        // Never activate gamemoded: only ask while it already runs.
        if !dbus.name_has_owner(gm_name.clone()).await.unwrap_or(false) {
            continue;
        }
        let Ok(games) = gm.list_games().await else {
            continue;
        };
        let registered: Vec<u32> = games
            .iter()
            .filter_map(|(p, _)| u32::try_from(*p).ok())
            .collect();
        if registered.is_empty() {
            created.clear();
            continue;
        }
        let procs = read_procs(uid);
        for (root, pids) in plan_moves(&registered, &procs, uid) {
            let unit = scope_name(root);
            let res = if created.contains(&unit) {
                systemd.attach_processes_to_unit(&unit, "", &pids).await
            } else {
                let props: [(&str, Value<'_>); 4] = [
                    (
                        "Description",
                        Value::from("Game detected by OMEN Space via GameMode"),
                    ),
                    ("Slice", Value::from(crate::netprio::SLICE_NAME)),
                    ("CollectMode", Value::from("inactive-or-failed")),
                    ("PIDs", Value::from(pids.clone())),
                ];
                systemd
                    .start_transient_unit(&unit, "fail", &props, &[])
                    .await
                    .map(|_| ())
            };
            let line = match res {
                Ok(()) => {
                    created.insert(unit.clone());
                    format!("moved {} {}", unit, pids.len())
                }
                Err(e) => format!("error {} {}", unit, e),
            };
            if !emit(&line) {
                return Ok(());
            }
        }
    }
}

// ── Root side ─────────────────────────────────────────────────────────────────

/// Runs the helper as the desktop user while it is wanted; restarts it if it
/// exits (logout, bus restart), with a pause after a failure.
pub struct HelperSupervisor {
    child: Option<tokio::process::Child>,
    retry_at: Option<std::time::Instant>,
}

impl HelperSupervisor {
    pub fn new() -> Self {
        Self {
            child: None,
            retry_at: None,
        }
    }

    pub fn running(&mut self) -> bool {
        match self.child.as_mut().map(|c| c.try_wait()) {
            Some(Ok(None)) => true,
            Some(_) => {
                self.child = None;
                self.retry_at =
                    Some(std::time::Instant::now() + std::time::Duration::from_secs(30));
                false
            }
            None => false,
        }
    }

    /// Start or stop the helper so it runs exactly when `wanted`.
    pub fn ensure(&mut self, wanted: bool) {
        use log::{info, warn};
        if !wanted {
            if let Some(mut c) = self.child.take() {
                let _ = c.start_kill();
                info!("netgames: stopped GameMode game detection");
            }
            self.retry_at = None;
            return;
        }
        if self.running() || self.retry_at.is_some_and(|t| std::time::Instant::now() < t) {
            return;
        }
        let Some(target) = crate::gamemode::find_session_target() else {
            return;
        };
        match crate::gamemode::spawn_helper(&target, HELPER_ARG) {
            Ok(mut child) => {
                if let Some(stdout) = child.stdout.take() {
                    tokio::spawn(async move {
                        use tokio::io::AsyncBufReadExt;
                        let mut lines = tokio::io::BufReader::new(stdout).lines();
                        while let Ok(Some(l)) = lines.next_line().await {
                            if l.starts_with("error ") {
                                warn!("netgames: {}", l);
                            } else if l != "ready" {
                                info!("netgames: {}", l);
                            }
                        }
                    });
                }
                info!(
                    "netgames: detecting GameMode games in {}'s session",
                    target.user
                );
                self.child = Some(child);
                self.retry_at = None;
            }
            Err(e) => {
                warn!("netgames: cannot start helper as '{}': {}", target.user, e);
                self.retry_at =
                    Some(std::time::Instant::now() + std::time::Duration::from_secs(30));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MGR: &str = "/user.slice/user-1000.slice/user@1000.service";

    fn p(ppid: u32, cg: &str) -> ProcInfo {
        ProcInfo {
            ppid,
            cgroup: format!("{}{}", MGR, cg),
        }
    }

    #[test]
    fn parses_proc_files() {
        assert_eq!(
            parse_ppid("4242 (Main Thread (x)) S 4100 4242 4100 0 -1"),
            Some(4100)
        );
        assert_eq!(
            parse_cgroup(
                "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-x.scope\n"
            ),
            Some(format!("{}/app.slice/app-x.scope", MGR))
        );
    }

    #[test]
    fn movable_only_inside_the_manager_and_not_steam_or_ours() {
        assert!(movable(
            &format!("{}/app.slice/app-hydralauncher-1.scope", MGR),
            1000
        ));
        assert!(!movable(
            &format!("{}/app.slice/app-steam@abc.service", MGR),
            1000
        ));
        assert!(!movable(
            &format!("{}/app.slice/app-steam-app9900-1.scope", MGR),
            1000
        ));
        assert!(!movable(
            &format!("{}/omen_games.slice/omen-game-1.scope", MGR),
            1000
        ));
        assert!(!movable(
            "/user.slice/user-1000.slice/session-2.scope",
            1000
        ));
        assert!(!movable(&format!("{}/app.slice/x.scope", MGR), 1001));
    }

    #[test]
    fn moves_the_game_tree_but_not_the_launcher() {
        let launcher = "/app.slice/app-hydralauncher-77.scope";
        let mut procs = HashMap::new();
        procs.insert(100, p(1, launcher)); // Hydra
        procs.insert(200, p(100, launcher)); // gamemoderun chain (registered)
        procs.insert(201, p(200, launcher)); // umu / wine (registered)
        procs.insert(300, p(201, launcher)); // game.exe (not registered)
        procs.insert(150, p(100, launcher)); // another Hydra child
        let plan = plan_moves(&[201, 200], &procs, 1000);
        assert_eq!(plan.len(), 1, "one scope per game tree");
        assert_eq!(plan[&200], vec![200, 201, 300]);
        assert_eq!(scope_name(200), "omen-game-gm200.scope");
    }

    #[test]
    fn leaves_steam_and_already_moved_processes_alone() {
        let mut procs = HashMap::new();
        procs.insert(10, p(1, "/app.slice/app-steam-app9900-10.scope"));
        procs.insert(11, p(10, "/app.slice/app-steam-app9900-10.scope"));
        procs.insert(20, p(1, "/omen_games.slice/omen-game-gm20.scope"));
        procs.insert(21, p(20, "/app.slice/app-lutris-5.scope")); // straggler
        let plan = plan_moves(&[10, 20, 99], &procs, 1000);
        assert!(!plan.contains_key(&10), "Steam game untouched");
        assert_eq!(plan[&20], vec![21], "only the straggler is attached");
        assert!(plan_moves(&[], &procs, 1000).is_empty());
    }
}
