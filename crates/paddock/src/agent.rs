//! Supported coding agent backends, CLI presence detection, and `settings.json` default helpers.

use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;

pub use paddock_protocol::agent::Agent;

/// Agents whose CLI executable is currently on `PATH`.
pub fn installed() -> Vec<Agent> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    installed_in(&path)
}

fn installed_in(path: &OsStr) -> Vec<Agent> {
    let dirs: Vec<_> = std::env::split_paths(path).collect();
    Agent::ALL
        .into_iter()
        .filter(|a| {
            dirs.iter().any(|dir| {
                let candidate = dir.join(a.binary());
                std::fs::metadata(candidate)
                    .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
                    .unwrap_or(false)
            })
        })
        .collect()
}

/// The last-picked default agent from `settings.json`, falling back to the first installed agent.
pub fn preferred() -> Agent {
    let avail = installed();
    let saved = crate::store::settings()["agent"].as_str().and_then(Agent::parse);
    if let Some(a) = saved
        && (avail.is_empty() || avail.contains(&a))
    {
        return a;
    }
    avail.first().copied().or(saved).unwrap_or(Agent::Claude)
}

pub fn set_preferred(agent: Agent) -> Result<(), String> {
    crate::store::save_setting("agent", agent.id().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_only_executable_agents_on_path() {
        let dir = std::env::temp_dir().join(format!("paddock-agent-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let agy = dir.join("agy");
        std::fs::write(&agy, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Non-executable file named `claude` must be ignored.
        let claude = dir.join("claude");
        std::fs::write(&claude, "not executable").unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o644)).unwrap();

        assert_eq!(installed_in(dir.as_os_str()), vec![Agent::Antigravity]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
