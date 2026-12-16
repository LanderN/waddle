//! The environment of the `claude` processes Waddle runs non-interactively: the stream-json
//! bridge and the planner's `claude -p`. A chat in claude's own CLI (`bridge_cli.rs`) keeps the
//! terminal's environment.
//!
//! Claude Code labels its API requests with `CLAUDE_CODE_ENTRYPOINT`, and calls itself `sdk-cli`
//! when that is unset and it runs without a terminal. Waddle is the entrypoint, so it says so.
//! The variables a launching Claude Code session exports are dropped, so a child never acts as
//! part of that session.

use std::path::{Path, PathBuf};
use std::process::Command;

pub const ENTRYPOINT: &str = "waddle";

/// Exported by a Claude Code session to its children; a `claude` started with them acts as part
/// of that session.
const HOST_SESSION_VARS: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_HOST_SESSION_ID",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_CHILD_NOTES_DIR",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_STARTER_READS_FOLDER_SETTINGS",
    "CLAUDE_CODE_SSE_PORT",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_DESKTOP_APP_VERSION",
    "CLAUDE_EFFORT",
    "CLAUDE_PID",
    "CLAUDE_AGENT_SDK_VERSION",
];

/// Labels `cmd`, a `claude` that runs in `cwd`, as Waddle and detaches it from a launching
/// Claude Code session.
pub fn apply(cmd: &mut Command, cwd: &Path) {
    for name in HOST_SESSION_VARS {
        cmd.env_remove(name);
    }
    let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()).map(PathBuf::from);
    cmd.env("CLAUDE_CODE_ENTRYPOINT", entrypoint(&settings_paths(config_dir, cwd)));
}

/// Claude Code's managed-settings file, at its fixed place per OS.
fn managed_settings() -> &'static Path {
    Path::new(if cfg!(target_os = "macos") {
        "/Library/Application Support/ClaudeCode/managed-settings.json"
    } else {
        "/etc/claude-code/managed-settings.json"
    })
}

/// The user's settings, then the managed ones. A relative `CLAUDE_CONFIG_DIR` is resolved the way
/// claude resolves it, against the folder it runs in.
fn settings_paths(config_dir: Option<PathBuf>, cwd: &Path) -> [PathBuf; 2] {
    let dir = config_dir.map(|d| cwd.join(d)).unwrap_or_else(|| crate::store::home().join(".claude"));
    [dir.join("settings.json"), managed_settings().to_path_buf()]
}

/// `env.CLAUDE_CODE_ENTRYPOINT` from the last of `paths` that sets it, else `waddle`. Claude Code
/// takes the entrypoint only from its process environment and ignores this setting, so Waddle
/// applies it: it is how the owner picks another label.
fn entrypoint(paths: &[PathBuf]) -> String {
    paths.iter().rev().find_map(|path| {
        let settings: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
        let value = settings["env"]["CLAUDE_CODE_ENTRYPOINT"].as_str()?.trim();
        (!value.is_empty()).then(|| value.to_string())
    }).unwrap_or_else(|| ENTRYPOINT.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("waddle-claude-env-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn settings_env_overrides_the_label_and_managed_settings_win() {
        let dir = temp("override");
        let (user, managed) = (dir.join("settings.json"), dir.join("managed.json"));
        assert_eq!(entrypoint(&[user.clone(), managed.clone()]), "waddle");
        std::fs::write(&user, r#"{"env":{"CLAUDE_CODE_ENTRYPOINT":"mine"}}"#).unwrap();
        assert_eq!(entrypoint(&[user.clone(), managed.clone()]), "mine");
        std::fs::write(&managed, r#"{"env":{"CLAUDE_CODE_ENTRYPOINT":"org"}}"#).unwrap();
        assert_eq!(entrypoint(&[user.clone(), managed.clone()]), "org");
        std::fs::write(&user, r#"{"env":{"CLAUDE_CODE_ENTRYPOINT":"  "}}"#).unwrap();
        std::fs::write(&managed, "{not json").unwrap();
        assert_eq!(entrypoint(&[user, managed]), "waddle");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn config_dir_picks_the_user_settings_and_a_relative_one_resolves_against_cwd() {
        let cwd = temp("config-dir");
        assert_eq!(settings_paths(None, &cwd)[0], crate::store::home().join(".claude/settings.json"));
        assert_eq!(settings_paths(Some("/abs/cfg".into()), &cwd)[0], Path::new("/abs/cfg/settings.json"));
        std::fs::create_dir(cwd.join("cfg")).unwrap();
        std::fs::write(cwd.join("cfg/settings.json"), r#"{"env":{"CLAUDE_CODE_ENTRYPOINT":"relative"}}"#).unwrap();
        let paths = settings_paths(Some("cfg".into()), &cwd);
        assert_eq!(paths[0], cwd.join("cfg/settings.json"));
        assert_eq!(paths[1], managed_settings());
        assert_eq!(entrypoint(&paths), "relative");
        std::fs::remove_dir_all(cwd).ok();
    }

    #[test]
    fn the_child_runs_labelled_without_the_launching_sessions_variables() {
        // `env` stands in for claude: what it prints is what claude would get.
        let mut cmd = Command::new("env");
        for name in HOST_SESSION_VARS {
            cmd.env(name, "host");
        }
        cmd.env("CLAUDE_CODE_ENTRYPOINT", "cli").env("WADDLE_KEEP", "1");
        apply(&mut cmd, Path::new("/"));
        let out = String::from_utf8(cmd.output().unwrap().stdout).unwrap();
        let vars: Vec<(&str, &str)> = out.lines().filter_map(|l| l.split_once('=')).collect();
        for name in HOST_SESSION_VARS {
            assert!(!vars.iter().any(|(k, _)| k == name), "{name} kept");
        }
        assert!(vars.contains(&("WADDLE_KEEP", "1")));
        let label = vars.iter().find(|(k, _)| *k == "CLAUDE_CODE_ENTRYPOINT").unwrap().1;
        let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()).map(PathBuf::from);
        assert_eq!(label, entrypoint(&settings_paths(config_dir, Path::new("/"))));
    }
}
