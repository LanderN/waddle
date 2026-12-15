//! herdr-core through its CLI (`hc ... --json`). Every Paddock session is an hc terminal labelled
//! `app=paddock` and `session=<id>`, named by `terminal_name`, running `paddock bridge` (see
//! `bridge`). Paddock finds a session's terminal by that name (`hc ls` leaves labels out). Shells
//! Paddock starts for terminal panes carry `app=paddock` too. A session or shell in a folder on
//! another machine runs there (see `machine`); its terminal's address is `<machine>/t7`.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde::Deserialize;

use crate::machine;
use crate::store::Session;

pub const APP_LABEL: &str = "app=paddock";

pub use paddock_protocol::model::TerminalInfo as Terminal;

/// Builds an `hc` invocation without `HC_TERMINAL_ID`: if Paddock or `paddock serve` was started
/// inside an hc terminal, keeping it makes `hc send` wrap payloads in `<hc from="...">...</hc>`,
/// breaking Paddock's JSON control/queue messages and misattributing user messages.
pub(crate) fn command() -> Command {
    let mut cmd = Command::new("hc");
    cmd.env_remove("HC_TERMINAL_ID");
    cmd
}

fn hc(args: &[&str]) -> Result<String, String> {
    hc_kind(args).map_err(|(_, message)| message)
}

/// Like `hc`, with the error's kind (`not_found`, `usage`, …) beside its message; empty when hc
/// gave none.
fn hc_kind(args: &[&str]) -> Result<String, (String, String)> {
    let out = command().args(args).stdin(Stdio::null()).output().map_err(|e| (String::new(), format!("hc: {e}")))?;
    outcome(out)
}

fn outcome(out: std::process::Output) -> Result<String, (String, String)> {
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let v = serde_json::from_str::<serde_json::Value>(&err).unwrap_or_default();
        let kind = v["error"]["kind"].as_str().unwrap_or_default().to_string();
        Err((kind, v["error"]["message"].as_str().map(String::from).unwrap_or_else(|| err.trim().to_string())))
    }
}

/// Every terminal, live and finished, on this machine and the connected ones; a `cwd` on another
/// machine is written as `machine` keys it.
pub fn list() -> Result<Vec<Terminal>, String> {
    #[derive(Deserialize)]
    struct Ls { terminals: Vec<Terminal> }
    let mut list = serde_json::from_str::<Ls>(&hc(&["ls", "--all", "--json"])?)
        .map(|ls| ls.terminals).map_err(|e| e.to_string())?;
    for t in &mut list {
        if let Some(m) = t.machine() { t.cwd = machine::place(m, &t.cwd) }
    }
    Ok(list)
}

/// The machines hc is connected to now.
pub fn machines() -> Result<Vec<String>, String> {
    let v: serde_json::Value = serde_json::from_str(&hc(&["machine", "ls", "--json"])?).map_err(|e| e.to_string())?;
    Ok(v["machines"].as_array().into_iter().flatten().filter(|m| m["state"] == "connected")
        .filter_map(|m| m["name"].as_str().map(String::from)).collect())
}

/// Runs `argv` on `machine` without a terminal (`hc exec`), ended after `timeout` seconds, and
/// returns its stdout; a non-zero exit gives its stderr.
pub fn exec(machine: &str, argv: &[&str], timeout: u32) -> Result<String, String> {
    let timeout = timeout.to_string();
    let mut args = vec!["exec", "--json", "--on", machine, "--timeout", &timeout, "--"];
    args.extend(argv);
    let v: serde_json::Value = serde_json::from_str(&hc(&args)?).map_err(|e| e.to_string())?;
    let text = |key: &str| {
        let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, v[key].as_str().unwrap_or_default());
        String::from_utf8_lossy(&bytes.unwrap_or_default()).into_owned()
    };
    if v["code"] == 0 { Ok(text("stdout")) } else { Err(text("stderr").trim().to_string()) }
}

/// Writes `bytes` as the file `path` on `machine` (`hc file write`).
pub fn write_file(machine: &str, path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    let mut child = command().args(["file", "write", "--json", "--on", machine]).arg(path)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("hc: {e}"))?;
    child.stdin.take().unwrap().write_all(bytes).map_err(|e| e.to_string())?;
    outcome(child.wait_with_output().map_err(|e| e.to_string())?).map(|_| ()).map_err(|(_, message)| message)
}

/// Lines of the text file `path` on `machine` from line `from` (counted from 0), `hc file read`.
pub fn read_lines(machine: &str, path: &std::path::Path, from: u64) -> Result<String, String> {
    let offset = (from + 1).to_string();
    let path = path.to_string_lossy();
    let v: serde_json::Value = serde_json::from_str(&hc(&["file", "read", "--json", "--on", machine, "--offset", &offset, &path])?)
        .map_err(|e| e.to_string())?;
    Ok(v["text"].as_str().unwrap_or_default().to_string())
}

/// One call of hc's API (`hc schema`) for what the CLI has no command for, over `hc connect`.
pub fn call(method: &str, params: serde_json::Value) -> Result<serde_json::Value, String> {
    let mut child = command().arg("connect")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| format!("hc connect: {e}"))?;
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let request = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":0,"method":"hello","params":{{}}}}"#).map_err(|e| e.to_string())?;
    writeln!(stdin, "{request}").map_err(|e| e.to_string())?;
    let mut line = String::new();
    // The hello's reply, then the call's.
    for _ in 0..2 {
        line.clear();
        reader.read_line(&mut line).map_err(|e| e.to_string())?;
    }
    drop(stdin);
    child.kill().ok();
    child.wait().ok();
    let reply: serde_json::Value = serde_json::from_str(&line).map_err(|_| format!("hc {method}: no answer"))?;
    match reply.get("result") {
        Some(result) => Ok(result.clone()),
        None => Err(format!("hc {method}: {}", reply["error"]["message"].as_str().unwrap_or("failed"))),
    }
}

/// Starts the shell of `cwd`'s machine in `cwd` for a terminal pane; it is removed once it exits.
pub fn shell(cwd: &std::path::Path) -> Result<String, String> {
    let (on, cwd) = machine::split(cwd);
    shell_at(on, Some(cwd))
}

/// Starts a shell on `machine` (this one when `None`) in its home directory for a terminal pane.
pub fn shell_home(machine: Option<&str>) -> Result<String, String> {
    match machine {
        None => shell_at(None, Some(&crate::store::home())),
        Some(m) => shell_at(Some(m), None),
    }
}

/// The shell is hc's own (`terminal.run` without argv). On this machine it gets `desktop_env`
/// through the API's `env`, which the CLI lacks; hc keeps that `env` for a recovered shell too.
fn shell_at(machine: Option<&str>, cwd: Option<&std::path::Path>) -> Result<String, String> {
    let cwd = cwd.map(|p| p.to_string_lossy().into_owned());
    let desktop = if machine.is_none() { desktop_env(std::env::vars_os()) } else { Vec::new() };
    if !desktop.is_empty() {
        let v = call("terminal.run", shell_params(cwd.as_deref(), &desktop))?;
        return v["address"].as_str().map(String::from).ok_or_else(|| format!("hc terminal.run: {v}"));
    }
    let mut args = vec!["run", "--bg", "--json", "--no-parent", "--no-notify", "--outlive-parent", "--rm",
        "--label", APP_LABEL];
    if let Some(cwd) = cwd.as_deref() { args.extend(["--cwd", cwd]) }
    if let Some(m) = machine { args.extend(["--on", m]) }
    let out = hc(&args)?;
    let v: serde_json::Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    v["address"].as_str().map(String::from).ok_or_else(|| format!("hc run: {out}"))
}

/// `terminal.run`'s params for a shell on this machine with `env` (`KEY=value` each), matching
/// `shell_at`'s CLI flags.
fn shell_params(cwd: Option<&str>, env: &[String]) -> serde_json::Value {
    let (key, value) = APP_LABEL.split_once('=').unwrap();
    let env: serde_json::Map<_, _> = env.iter().filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_string(), v.into())).collect();
    serde_json::json!({"cwd": cwd, "no_parent": true, "no_notify": true, "outlive_parent": true, "rm": true,
        "labels": {key: value}, "env": env})
}

/// Starts `argv` in `cwd` for an agent's split (see `control`). It stays listed after it exits,
/// so the agent can still `hc read` it.
pub fn run(cwd: &std::path::Path, name: Option<&str>, argv: &[String]) -> Result<String, String> {
    let cwd = cwd.to_string_lossy();
    let mut args = vec!["run", "--bg", "--json", "--no-parent", "--no-notify", "--outlive-parent",
        "--cwd", &cwd, "--label", APP_LABEL];
    if let Some(name) = name { args.extend(["--name", name]) }
    let desktop = desktop_env(std::env::vars_os());
    args.extend(["--", "env"]);
    args.extend(desktop.iter().map(String::as_str));
    args.extend(argv.iter().map(String::as_str));
    let out = hc(&args)?;
    let v: serde_json::Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    v["address"].as_str().map(String::from).ok_or_else(|| format!("hc run: {out}"))
}

/// `KEY=value` for each `KDE_*` and `QT_*` variable, to pass to a program started through hc on
/// this machine: hc passes on only a fixed list of desktop variables, and without
/// `KDE_SESSION_VERSION` `xdg-open` falls back to `kfmclient` and opens nothing.
fn desktop_env(vars: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>) -> Vec<String> {
    vars.filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .filter(|(k, _)| k.starts_with("KDE_") || k.starts_with("QT_"))
        .map(|(k, v)| format!("{k}={v}"))
        .collect()
}

/// The name a session's terminal goes by, so other agents can `hc send` it.
pub fn terminal_name(session: &Session) -> String {
    match &session.bot {
        Some(bot) => format!("bot-{bot}"),
        None => format!("pd-{}", &session.id[..8]),
    }
}

/// How hc reaches a session's terminal by name: `<machine>/<name>` on another machine.
pub fn session_address(session: &Session) -> String {
    match session.machine() {
        Some(m) => format!("{m}/{}", terminal_name(session)),
        None => terminal_name(session),
    }
}

/// This binary's path. Linux appends " (deleted)" to it once a rebuild replaced the running file;
/// children must start the file now at that path.
pub fn own_exe() -> std::io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    Ok(match exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
        Some(live) => PathBuf::from(live),
        None => exe,
    })
}

/// Starts a session's bridge in a new terminal on its folder's machine; `resume` continues its
/// claude conversation. On another machine that is the `paddock` on hc's `PATH` there.
pub fn start(session: &Session, resume: bool) -> Result<String, String> {
    let name = terminal_name(session);
    // A finished terminal keeps its name until removed.
    let _ = hc(&["rm", &session_address(session)]);
    let label = format!("session={}", session.id);
    let (on, cwd) = machine::split(&session.cwd);
    let cwd = cwd.to_string_lossy();
    let mut args = vec!["run", "--bg", "--json", "--no-parent", "--no-notify", "--outlive-parent",
        "--name", &name, "--cwd", &cwd, "--label", APP_LABEL, "--label", &label];
    if let Some(m) = on { args.extend(["--on", m]) }
    args.extend(["--", "env"]);
    // hc starts programs with its own environment; the bridge must write where Paddock reads, and
    // its agents' `paddock split` must reach this Paddock: over the socket here, through an hc
    // document from another machine (see `control`).
    let (exe, env) = match on {
        None => {
            let exe = own_exe().map_err(|e| e.to_string())?.to_string_lossy().into_owned();
            let mut env = vec![format!("PADDOCK_SOCKET={}", crate::control::socket().display())];
            env.extend(std::env::var("XDG_STATE_HOME").ok().map(|d| format!("XDG_STATE_HOME={d}")));
            env.extend(desktop_env(std::env::vars_os()));
            (exe, env)
        }
        Some(_) => ("paddock".to_string(), vec![format!("{}=1", crate::control::RELAY)]),
    };
    args.extend(env.iter().map(String::as_str));
    args.extend([exe.as_str(), "bridge", "--session", &session.id]);
    if session.agent != crate::agent::Agent::Claude {
        args.extend(["--agent", session.agent.id()]);
    }
    let task = session.task.as_deref().map(|t| machine::split(t).1.to_string_lossy().into_owned());
    if let Some(task) = &task { args.extend(["--task", task]) }
    if resume { args.push("--resume") }
    if session.bot.is_some() { args.push("--bot") }
    if session.cli { args.push("--cli") }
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

/// Calls `changed` with each of `hc events`' lines (a terminal or document changed, here or on a
/// connected machine), and with an empty one when hc restarted, until `changed` returns false.
pub fn watch(mut changed: impl FnMut(&str) -> bool + Send + 'static) {
    std::thread::spawn(move || loop {
        let child = command().args(["events", "--json"])
            .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
        if let Ok(mut child) = child {
            for line in BufReader::new(child.stdout.take().unwrap()).lines() {
                if line.as_deref().map_or(true, |l| !changed(l)) {
                    child.kill().ok();
                    return;
                }
            }
            child.wait().ok();
        }
        // The core restarted or hc is missing: try again shortly.
        std::thread::sleep(std::time::Duration::from_secs(2));
        if !changed("") { return }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_strips_hc_terminal_id() {
        let cmd = command();
        assert!(cmd.get_envs().any(|(k, v)| k == "HC_TERMINAL_ID" && v.is_none()));
    }

    #[test]
    fn desktop_env_keeps_kde_and_qt_vars() {
        let vars = [("KDE_SESSION_VERSION", "6"), ("QT_QPA_PLATFORM", "wayland"), ("PATH", "/bin"), ("XKDE_X", "1")]
            .map(|(k, v)| (k.into(), v.into()));
        assert_eq!(desktop_env(vars.into_iter()), ["KDE_SESSION_VERSION=6", "QT_QPA_PLATFORM=wayland"]);
    }

    #[test]
    fn shell_params_pass_env_as_a_map() {
        let params = shell_params(Some("/home/u"), &["KDE_SESSION_VERSION=6".into(), "QT_X=a=b".into()]);
        assert_eq!(params, serde_json::json!({"cwd": "/home/u", "no_parent": true, "no_notify": true,
            "outlive_parent": true, "rm": true, "labels": {"app": "paddock"},
            "env": {"KDE_SESSION_VERSION": "6", "QT_X": "a=b"}}));
    }
}
