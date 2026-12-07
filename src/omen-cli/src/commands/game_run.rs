//! `omen-cli game-run <command…>`: start a game with network priority (#458,
//! step 3), e.g. as a launch option in Heroic / Lutris or a command prefix.
//! Steam games need no wrapper: the daemon recognises the scope the Steam
//! client starts each game in (`app-steam-app<AppID>-<pid>.scope`).
//!
//! The game is started in its own systemd scope under the user slice
//! `omen_games.slice`. While the daemon's "Prioritise games" switch is on, the
//! daemon marks traffic from that slice so CAKE sends it first. This needs no
//! daemon connection and no privileges; if `systemd-run` is unavailable the
//! game is simply started as is, so a launch option never breaks a game.

use std::os::unix::process::CommandExt;
use std::process::Command;

/// `systemd-run` arguments that start `cmd` in a scope under the games slice.
pub fn systemd_run_args(cmd: &[String], id: u32) -> Vec<String> {
    let mut a: Vec<String> = [
        "--user",
        "--scope",
        "--quiet",
        "--collect",
        &format!("--slice={}", omen_types::GAME_SLICE),
        &format!("--unit=omen-game-{}", id),
        "--",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    a.extend(cmd.iter().cloned());
    a
}

/// Replace this process with the game (inside a scope when possible).
/// Only returns on failure.
pub fn exec(cmd: &[String]) -> anyhow::Error {
    let Some((program, rest)) = cmd.split_first() else {
        return anyhow::anyhow!("usage: omen-cli game-run <command> [args...]");
    };
    let user_manager = std::env::var_os("XDG_RUNTIME_DIR")
        .map(|d| std::path::Path::new(&d).join("systemd/private").exists())
        .unwrap_or(false);
    if user_manager {
        let err = Command::new("systemd-run")
            .args(systemd_run_args(cmd, std::process::id()))
            .exec();
        eprintln!(
            "omen-cli game-run: could not start systemd-run ({}); starting the game without network priority",
            err
        );
    } else {
        eprintln!(
            "omen-cli game-run: no systemd user session; starting the game without network priority"
        );
    }
    let err = Command::new(program).args(rest).exec();
    anyhow::anyhow!("could not start {}: {}", program, err)
}

#[cfg(test)]
mod tests {
    use super::systemd_run_args;

    #[test]
    fn wraps_the_command_in_a_scope_under_the_games_slice() {
        let cmd: Vec<String> = ["/home/u/.steam/game", "-novid", "--flag=x"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            systemd_run_args(&cmd, 42),
            vec![
                "--user",
                "--scope",
                "--quiet",
                "--collect",
                "--slice=omen_games.slice",
                "--unit=omen-game-42",
                "--",
                "/home/u/.steam/game",
                "-novid",
                "--flag=x",
            ]
        );
    }
}
