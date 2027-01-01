//! Supported coding agent backends, CLI presence detection, version/update helpers, and
//! `settings.json` default helpers.

use std::ffi::OsStr;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub use waddle_protocol::agent::Agent;

const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
const UPDATE_TIMEOUT: Duration = Duration::from_secs(300);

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

/// The installed CLI version (`<binary> --version`), when readable.
pub fn version(agent: Agent) -> Option<String> {
    let mut cmd = Command::new(agent.binary());
    cmd.arg("--version");
    let (ok, stdout, _) = run_with_timeout(cmd, VERSION_TIMEOUT).ok()?;
    ok.then(|| parse_version(&stdout)).flatten()
}

/// Runs `<binary> update` and returns `(new_version, status_summary)` or a concise error line.
pub fn update(agent: Agent) -> Result<(Option<String>, String), String> {
    let before = version(agent);
    let mut cmd = Command::new(agent.binary());
    cmd.arg("update");
    let (ok, stdout, stderr) = run_with_timeout(cmd, UPDATE_TIMEOUT)?;
    if !ok {
        let detail = clean_output_line(&stderr)
            .or_else(|| clean_output_line(&stdout))
            .unwrap_or_else(|| format!("{} update failed", agent.binary()));
        return Err(detail);
    }
    let after = version(agent);
    let summary = summarize_update(before.as_deref(), after.as_deref(), &stdout, &stderr);
    Ok((after, summary))
}

/// Runs `cmd` with null stdin, draining stdout/stderr until exit or `timeout`.
fn run_with_timeout(mut cmd: Command, timeout: Duration) -> Result<(bool, String, String), String> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_t = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(p) = out_pipe.as_mut() {
            let _ = p.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });
    let err_t = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(p) = err_pipe.as_mut() {
            let _ = p.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_t.join();
                let _ = err_t.join();
                return Err(format!("timed out after {}s", timeout.as_secs()));
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    let stdout = out_t.join().unwrap_or_default();
    let stderr = err_t.join().unwrap_or_default();
    Ok((status.success(), stdout, stderr))
}

/// Pulls the version token from `<binary> --version` output (e.g. `1.6.7`, `codex-cli 0.180.0`,
/// `2.1.45 (Claude Code)`).
fn parse_version(stdout: &str) -> Option<String> {
    let clean = strip_ansi(stdout);
    let line = clean.lines().map(str::trim).find(|l| !l.is_empty())?;
    for token in line.split_whitespace() {
        let t = token.trim_matches(|c: char| matches!(c, '(' | ')' | ',' | ';'));
        let stripped = t.strip_prefix('v').unwrap_or(t);
        if stripped.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            return Some(stripped.to_string());
        }
    }
    Some(line.chars().take(40).collect())
}

fn summarize_update(before: Option<&str>, after: Option<&str>, stdout: &str, stderr: &str) -> String {
    match (before, after) {
        (Some(b), Some(a)) if b != a => format!("{b} → {a}"),
        (Some(b), Some(a)) if b == a => "Up to date".into(),
        (None, Some(a)) => format!("Updated to {a}"),
        _ => clean_output_line(stdout)
            .or_else(|| clean_output_line(stderr))
            .unwrap_or_else(|| "Updated".into()),
    }
}

/// Strips ANSI CSI escape sequences so CLI progress/color output reads cleanly in the UI.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for ch in chars.by_ref() {
                if ('@'..='~').contains(&ch) {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The last meaningful non-empty line from CLI output, stripped of ANSI codes and capped.
fn clean_output_line(text: &str) -> Option<String> {
    let stripped = strip_ansi(text);
    let lines: Vec<&str> = stripped
        .split(['\n', '\r'])
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let picked = lines
        .iter()
        .rev()
        .find(|l| !l.starts_with("WARNING: proceeding, even though we could not create PATH aliases"))
        .or_else(|| lines.last())?;
    let mut s: String = picked.chars().take(120).collect();
    if picked.chars().count() > 120 {
        s.push('…');
    }
    Some(s)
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
        let dir = std::env::temp_dir().join(format!("waddle-agent-test-{}", std::process::id()));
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

    #[test]
    fn parses_cli_versions_and_update_summaries() {
        assert_eq!(parse_version("1.6.7\n").as_deref(), Some("1.6.7"));
        assert_eq!(parse_version("codex-cli 0.180.0\n").as_deref(), Some("0.180.0"));
        assert_eq!(parse_version("2.1.45 (Claude Code)\n").as_deref(), Some("2.1.45"));
        assert_eq!(parse_version("\x1b[32mv3.0.1\x1b[0m\n").as_deref(), Some("3.0.1"));
        assert_eq!(parse_version("   \n"), None);

        assert_eq!(summarize_update(Some("1.6.7"), Some("1.7.0"), "", ""), "1.6.7 → 1.7.0");
        assert_eq!(summarize_update(Some("1.6.7"), Some("1.6.7"), "", ""), "Up to date");
        assert_eq!(summarize_update(None, Some("1.7.0"), "", ""), "Updated to 1.7.0");
        assert_eq!(
            clean_output_line("\x1b[31merror: network down\x1b[0m\nWARNING: proceeding, even though we could not create PATH aliases: Read-only\n").as_deref(),
            Some("error: network down")
        );
    }
}
