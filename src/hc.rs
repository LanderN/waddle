//! herdr-core through its CLI (`hc ... --json`). Every Paddock session is an hc terminal labelled
//! `app=paddock` and `session=<id>`, named by `terminal_name`, running `paddock bridge` (see
//! `bridge`). Paddock finds a session's terminal by that name (`hc ls` leaves labels out). Shells
//! Paddock starts for terminal panes carry `app=paddock` too.

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use serde::Deserialize;

use crate::store::Session;

pub const APP_LABEL: &str = "app=paddock";

#[derive(Clone, Debug, Deserialize)]
pub struct Terminal {
    pub address: String,
    #[serde(default)]
    pub name: Option<String>,
    /// "live" or "finished".
    pub state: String,
    /// idle, working, done, blocked or error; `hc ls` gives the word, `hc get` an object with it.
    #[serde(default)]
    status: Option<serde_json::Value>,
    /// The program kind hc sees: bash, claude, …
    /// Turns the program has started; the last one ended when the status is done.
    #[serde(default)]
    pub turn: u64,
    #[serde(default)]
    pub agent: String,
    #[serde(default)]
    pub cwd: std::path::PathBuf,
    /// A finished program's exit code; none when a signal ended it.
    #[serde(default)]
    pub exit_code: Option<i64>,
    /// Why it finished: "exited" on its own, "killed" by `hc kill`.
    #[serde(default)]
    pub reason: Option<String>,
}

impl Terminal {
    pub fn live(&self) -> bool {
        self.state == "live"
    }

    pub fn word(&self) -> &str {
        match &self.status {
            Some(serde_json::Value::String(word)) => word,
            Some(v) => v["state"].as_str().unwrap_or("idle"),
            None => "idle",
        }
    }
}

fn hc(args: &[&str]) -> Result<String, String> {
    hc_kind(args).map_err(|(_, message)| message)
}

/// Like `hc`, with the error's kind (`not_found`, `usage`, …) beside its message; empty when hc
/// gave none.
fn hc_kind(args: &[&str]) -> Result<String, (String, String)> {
    let out = Command::new("hc").args(args).stdin(Stdio::null()).output().map_err(|e| (String::new(), format!("hc: {e}")))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let v = serde_json::from_str::<serde_json::Value>(&err).unwrap_or_default();
        let kind = v["error"]["kind"].as_str().unwrap_or_default().to_string();
        Err((kind, v["error"]["message"].as_str().map(String::from).unwrap_or_else(|| err.trim().to_string())))
    }
}

/// Every terminal, live and finished.
pub fn list() -> Result<Vec<Terminal>, String> {
    #[derive(Deserialize)]
    struct Ls { terminals: Vec<Terminal> }
    serde_json::from_str::<Ls>(&hc(&["ls", "--all", "--json"])?)
        .map(|ls| ls.terminals).map_err(|e| e.to_string())
}

/// Starts this machine's shell in `cwd` for a terminal pane; it is removed once it exits.
pub fn shell(cwd: &std::path::Path) -> Result<String, String> {
    let cwd = cwd.to_string_lossy();
    let out = hc(&["run", "--bg", "--json", "--no-parent", "--no-notify", "--outlive-parent", "--rm",
        "--cwd", &cwd, "--label", APP_LABEL])?;
    let v: serde_json::Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    v["address"].as_str().map(String::from).ok_or_else(|| format!("hc run: {out}"))
}

/// Starts `argv` in `cwd` for an agent's split (see `control`). It stays listed after it exits,
/// so the agent can still `hc read` it.
pub fn run(cwd: &std::path::Path, name: Option<&str>, argv: &[String]) -> Result<String, String> {
    let cwd = cwd.to_string_lossy();
    let mut args = vec!["run", "--bg", "--json", "--no-parent", "--no-notify", "--outlive-parent",
        "--cwd", &cwd, "--label", APP_LABEL];
    if let Some(name) = name { args.extend(["--name", name]) }
    args.push("--");
    args.extend(argv.iter().map(String::as_str));
    let out = hc(&args)?;
    let v: serde_json::Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    v["address"].as_str().map(String::from).ok_or_else(|| format!("hc run: {out}"))
}

/// The name a session's terminal goes by, so other agents can `hc send` it.
pub fn terminal_name(session: &Session) -> String {
    match &session.bot {
        Some(bot) => format!("bot-{bot}"),
        None => format!("pd-{}", &session.id[..8]),
    }
}

/// Starts a session's bridge in a new terminal; `resume` continues its claude conversation.
pub fn start(session: &Session, resume: bool) -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let name = terminal_name(session);
    // A finished terminal keeps its name until removed.
    let _ = hc(&["rm", &name]);
    let label = format!("session={}", session.id);
    let cwd = session.cwd.to_string_lossy();
    let mut args = vec!["run", "--bg", "--json", "--no-parent", "--no-notify", "--outlive-parent",
        "--name", &name, "--cwd", &cwd, "--label", APP_LABEL, "--label", &label, "--"];
    let exe = exe.to_string_lossy();
    // hc starts programs with its own environment; the bridge must write where Paddock reads, and
    // its agents' `paddock split` must reach this Paddock.
    let mut env = vec![format!("PADDOCK_SOCKET={}", crate::control::socket().display())];
    env.extend(std::env::var("XDG_STATE_HOME").ok().map(|d| format!("XDG_STATE_HOME={d}")));
    args.push("env");
    args.extend(env.iter().map(String::as_str));
    args.extend([exe.as_ref(), "bridge", "--session", &session.id]);
    let task = session.task.as_ref().map(|t| t.to_string_lossy());
    if let Some(task) = &task { args.extend(["--task", task]) }
    if resume { args.push("--resume") }
    if session.bot.is_some() { args.push("--bot") }
    for (flag, value) in [("--model", &session.model), ("--effort", &session.effort), ("--permission-mode", &session.mode)] {
        if let Some(value) = value { args.extend([flag, value.as_str()]) }
    }
    let out = hc(&args)?;
    let v: serde_json::Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    v["address"].as_str().map(String::from).ok_or_else(|| format!("hc run: {out}"))
}

/// Pastes text into the terminal and submits it. `force` types even while it waits on a permission.
pub fn send(address: &str, text: &str, force: bool) -> Result<(), String> {
    let mut args = vec!["send", "--json"];
    if force { args.push("--force") }
    args.extend([address, text]);
    hc(&args).map(|_| ())
}

pub fn interrupt(address: &str) -> Result<(), String> {
    hc(&["interrupt", "--json", address]).map(|_| ())
}

/// Ends the terminal's program. A terminal hc no longer has counts as ended: a shell run with
/// `--rm` is removed the moment it dies, so hc answers the kill with `not_found`.
pub fn kill(address: &str) -> Result<(), String> {
    match hc_kind(&["kill", "--json", address]) {
        Ok(_) => Ok(()),
        Err((kind, _)) if kind == "not_found" => Ok(()),
        Err((_, message)) => Err(message),
    }
}

/// Calls `changed` whenever a terminal changes, until `changed` returns false.
pub fn watch(mut changed: impl FnMut() -> bool + Send + 'static) {
    std::thread::spawn(move || loop {
        let child = Command::new("hc").args(["events", "--json"])
            .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
        if let Ok(mut child) = child {
            for line in BufReader::new(child.stdout.take().unwrap()).lines() {
                if line.is_err() || !changed() {
                    child.kill().ok();
                    return;
                }
            }
            child.wait().ok();
        }
        // The core restarted or hc is missing: try again shortly.
        std::thread::sleep(std::time::Duration::from_secs(2));
        if !changed() { return }
    });
}
