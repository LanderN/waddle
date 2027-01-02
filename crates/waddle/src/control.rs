// Parts of this file are adapted from herdr-app's `src/control.rs`
// (https://github.com/herdrdev/herdr-app), Copyright the herdr-app authors, licensed under the
// Apache License, Version 2.0 (http://www.apache.org/licenses/LICENSE-2.0). Changed for Waddle:
// splits and todo list changes (no reply), read-only session listing, remote session patches
// (`ok`), new and removed tasks, new chats, and images to show. See THIRD-PARTY-NOTICES.

//! `waddle.sock`: `$XDG_RUNTIME_DIR/waddle/waddle.sock`, else `waddle/run/waddle.sock` in
//! the state folder (both dirs mode 0700); `WADDLE_SOCKET` overrides both. One JSON line per request:
//! - `waddle split` (`Split`, no reply): tells Waddle where to place a split terminal pane
//!   beside the caller's chat (`WADDLE_SESSION`). Without a running Waddle the terminal still
//!   starts, and the sidebar lists it under its task.
//! - `waddle split --name`/`--pane` (`{"op":"replacing","address":…}`, replies `ok`): before it ends the
//!   terminal its `Split` then `replaces`, so that terminal's pane stays open until the new one
//!   takes it.
//! - `waddle ls` (`{"op":"list","all":false}`): replies with one JSON line of `Vec<ListedSession>`.
//! - `waddle panes` (`{"op":"panes","session":…}`): replies with one JSON line of the
//!   `Vec<ListedPane>` in the session's tab, or `{"error":"…"}`. `waddle split --pane` asks it too.
//! - `waddle todo` (`{"op":"todos"}`, no reply): the todo list changed; Waddle reloads it.
//! - `waddle task new` (`{"op":"new_task","task":NewTask}`): starts a task as the New task
//!   dialog does and replies, once its chat is made, with one JSON line: `Created`, or
//!   `{"error":"…"}`.
//! - `waddle chat new` (`{"op":"new_chat","session":…,"chat":NewChat}`): adds a chat to the
//!   session's task as "New pane" does, opens it beside the session's pane and replies with one
//!   JSON line: `Opened`, or `{"error":"…"}`.
//! - `waddle task remove` (`{"op":"remove_task","task":…,"session":…,"trash_leftovers":bool}`):
//!   removes the task (its folder, else the session's task) as Remove task does and replies with
//!   one JSON line, `{"task":"…"}` or `{"error":"…"}`; the task's sessions end once the caller
//!   has hung up.
//! - `waddle task issue` (`{"op":"task_issue","session":…,"dir":…,"issue":…}`) and `waddle task
//!   title` (`{"op":"task_title",…,"title":…}`): set the timer target or the title of the
//!   session's task, else of the task holding `dir`, or clear it when the value is null; reply
//!   `{"task":"…"}` or `{"error":"…"}`.
//! - `waddle show` (`{"op":"show","paths":[…],"session":…}`): reads the images and opens them in
//!   the windows viewing that session (all windows when none is); replies `{"shown":N}` or
//!   `{"error":"…"}`.
//! - `waddle remote session`: forwards a `SessionPatch` to the running `waddle serve` so it
//!   updates in memory, saves `sessions.json`, and replies `ok`.
//!
//! A bridge on another machine has `RELAY` set instead: there splits go into the hc document
//! `SPLITS` on that machine, whose change reaches Waddle as an hc event (see `take`).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use waddle_protocol::chat::ImageKind;
pub use waddle_protocol::model::Split;
use waddle_protocol::model::SudoRequest;
use serde::{Deserialize, Serialize};

use crate::agent::Agent;
use crate::machine::SessionPatch;

/// Set for a bridge on another machine (see `hc::start`).
pub const RELAY: &str = "WADDLE_RELAY";
/// The hc document holding a machine's splits until Waddle places them: a list of `Split`s.
pub const SPLITS: &str = "waddle-splits";
/// The hc document holding a machine's in-flight `sudo` approval requests: a list of `SudoRequest`s.
pub const SUDO: &str = "waddle-sudo";

/// One Waddle session returned by `waddle ls`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedSession {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    pub task: String,
    pub title: String,
    pub agent: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<String>,
}

/// One pane returned by `waddle panes`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedPane {
    /// Its side of the caller's chat (see `Layout::around`).
    pub position: String,
    /// "terminal", "chat", "subagent", "review", "todos" or "empty".
    pub kind: String,
    /// The hc address of a terminal or chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// The `--name` of a `waddle split`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A chat's status word; a terminal's "running" or "exited <code>".
    #[serde(default)]
    pub status: String,
    /// A chat's title; a terminal's title or program.
    #[serde(default)]
    pub title: String,
}

/// A local task for `waddle serve` to start: the New task dialog's fields without images or a
/// machine. `None` takes the dialog's default.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewTask {
    pub prompt: String,
    #[serde(default)]
    pub agent: Option<Agent>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    /// Context project folders, as the dialog sends them.
    #[serde(default)]
    pub projects: Vec<String>,
}

/// The task folder and chat session `waddle task new` made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Created {
    pub task: PathBuf,
    pub session: String,
}

/// A chat for `waddle serve` to add to the caller's task and open beside the caller's pane.
/// `None` takes the default of "New pane" on a task card.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewChat {
    #[serde(default)]
    pub agent: Option<Agent>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    /// The first message.
    #[serde(default)]
    pub prompt: Option<String>,
    /// Under the caller's pane rather than right of it, as `Split::down`.
    #[serde(default)]
    pub down: bool,
}

/// The chat session `waddle chat new` made and its hc address.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Opened {
    pub session: String,
    pub address: String,
}

/// The answer to `waddle task remove`: the removed folder or the error. The server ends the task's
/// sessions once `closed` closes, after the caller has read the answer and hung up.
pub struct Removal {
    pub result: mpsc::SyncSender<Result<PathBuf, String>>,
    pub closed: async_channel::Receiver<()>,
}

/// How long `waddle task remove` waits: removing a task on another machine may take 600 s.
const REMOVE_TASK_WAIT: Duration = Duration::from_secs(610);

/// How long `waddle serve` waits for a new task: naming it asks an agent CLI for a slug.
const NEW_TASK_WAIT: Duration = Duration::from_secs(300);

/// The largest file `waddle show` sends to the windows.
const MAX_IMAGE: u64 = 20 << 20;

/// What `waddle task issue` and `waddle task title` set on a task. Its name is the subcommand,
/// the request's op after `task_` and the request's key for the value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskField {
    Issue,
    Title,
}

impl TaskField {
    pub fn name(self) -> &'static str {
        match self {
            TaskField::Issue => "issue",
            TaskField::Title => "title",
        }
    }
}

/// A request arriving on `waddle.sock`.
pub enum Request {
    Split(Split),
    /// Keeps the pane of terminal `address` open when it ends (see `Split::replaces`).
    Replacing {
        address: String,
        reply: mpsc::SyncSender<()>,
    },
    Todos,
    List {
        all: bool,
        reply: mpsc::SyncSender<Vec<ListedSession>>,
    },
    Panes {
        session: String,
        reply: mpsc::SyncSender<Result<Vec<ListedPane>, String>>,
    },
    Session {
        patch: SessionPatch,
        reply: mpsc::SyncSender<()>,
    },
    NewTask {
        task: NewTask,
        reply: mpsc::SyncSender<Result<Created, String>>,
    },
    /// Adds `chat` to the task of `session` and opens it beside that session's pane.
    NewChat {
        session: String,
        chat: NewChat,
        reply: mpsc::SyncSender<Result<Opened, String>>,
    },
    /// No `task` means the task of `session`.
    RemoveTask {
        task: Option<PathBuf>,
        session: Option<String>,
        trash_leftovers: bool,
        reply: Removal,
    },
    /// Sets (or with no `value` clears) `field` of `session`'s task, else of the task holding
    /// `dir`; replies with the task folder.
    TaskMeta {
        field: TaskField,
        session: Option<String>,
        dir: PathBuf,
        value: Option<String>,
        reply: mpsc::SyncSender<Result<PathBuf, String>>,
    },
    /// Images (PNG, JPEG, GIF or WebP bytes) to open in the image viewer; replies how many
    /// windows got them.
    Show {
        session: Option<String>,
        images: Vec<Vec<u8>>,
        reply: mpsc::SyncSender<usize>,
    },
    /// Delivers a remote peer's Allow/Deny decision for a local `sudo` approval request.
    SudoAnswer {
        id: String,
        allow: bool,
        reply: mpsc::SyncSender<()>,
    },
}

pub fn socket() -> PathBuf {
    if let Some(path) = std::env::var_os("WADDLE_SOCKET") { return path.into() }
    let dir = match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(runtime) => PathBuf::from(runtime).join("waddle"),
        None => crate::store::state_dir().join("run"),
    };
    std::fs::create_dir_all(&dir).ok();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).ok();
    dir.join("waddle.sock")
}

fn candidate_sockets() -> Vec<PathBuf> {
    if let Some(path) = std::env::var_os("WADDLE_SOCKET") {
        return vec![path.into()];
    }
    let mut paths = vec![socket()];
    let state_sock = crate::store::state_dir().join("run").join("waddle.sock");
    if !paths.contains(&state_sock) {
        paths.push(state_sock);
    }
    #[cfg(unix)]
    {
        // SAFETY: `geteuid` has no preconditions.
        let uid = unsafe { libc::geteuid() };
        for runtime_sock in [
            PathBuf::from(format!("/run/user/{uid}/waddle/waddle.sock")),
            PathBuf::from(format!("/run/user/{uid}/waddle.sock")),
        ] {
            if !paths.contains(&runtime_sock) {
                paths.push(runtime_sock);
            }
        }
    }
    paths
}

/// Sends a session patch to the running local `waddle serve` over `waddle.sock` and waits for it
/// to apply and save it; returns `false` when no compatible server answers.
pub fn send_session_patch(patch: &SessionPatch) -> bool {
    send_session_patch_to(&candidate_sockets(), patch)
}

fn send_session_patch_to(paths: &[PathBuf], patch: &SessionPatch) -> bool {
    send_ok_to(paths, &serde_json::json!({ "session_patch": patch }))
}

/// Sends a remote peer's `sudo` approval decision to the running local `waddle serve` over
/// `waddle.sock`; returns `false` when no server answers.
pub fn send_sudo_answer(id: &str, allow: bool) -> bool {
    send_sudo_answer_to(&candidate_sockets(), id, allow)
}

fn send_sudo_answer_to(paths: &[PathBuf], id: &str, allow: bool) -> bool {
    send_ok_to(paths, &serde_json::json!({ "op": "sudo_answer", "id": id, "allow": allow }))
}

fn send_ok_to(paths: &[PathBuf], payload: &serde_json::Value) -> bool {
    let Ok(line) = serde_json::to_string(payload) else { return false };
    let write_timeout = Some(Duration::from_secs(2));
    // Longer than the server's reply wait (3 s) so we do not fall back to disk mid-apply.
    let read_timeout = Some(Duration::from_secs(6));
    for path in paths {
        let Ok(mut stream) = UnixStream::connect(path) else { continue };
        stream.set_write_timeout(write_timeout).ok();
        stream.set_read_timeout(read_timeout).ok();
        if writeln!(stream, "{line}").is_err() { continue }
        stream.shutdown(Shutdown::Write).ok();
        let mut reply = String::new();
        if BufReader::new(&stream).read_line(&mut reply).is_ok() && reply.trim() == "ok" {
            return true;
        }
    }
    false
}

/// Serves the socket, passing each request on. A live socket means another Waddle serves it.
pub fn listen(tx: async_channel::Sender<Request>) -> Result<(), String> {
    listen_at(socket(), tx)
}

fn listen_at(path: PathBuf, tx: async_channel::Sender<Request>) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    if UnixStream::connect(&path).is_ok() {
        return Err(format!("another Waddle serves {}", path.display()));
    }
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).map_err(|e| format!("cannot serve {}: {e}", path.display()))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).ok();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let tx = tx.clone();
            // Each client on its own thread, with a time and size limit, so one cannot hold up the rest.
            std::thread::spawn(move || handle_client(stream, &tx));
        }
    });
    Ok(())
}

fn handle_client(mut stream: UnixStream, tx: &async_channel::Sender<Request>) {
    let timeout = Some(Duration::from_secs(2));
    stream.set_read_timeout(timeout).ok();
    stream.set_write_timeout(timeout).ok();
    let mut line = String::new();
    if BufReader::new((&stream).take(64 * 1024)).read_line(&mut line).is_err() {
        return;
    }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else { return };
    if v["op"].as_str() == Some("list") {
        let all = v["all"].as_bool().unwrap_or(false);
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        if tx.send_blocking(Request::List { all, reply: reply_tx }).is_ok()
            && let Ok(items) = reply_rx.recv_timeout(Duration::from_secs(2))
            && let Ok(encoded) = serde_json::to_string(&items)
        {
            let _ = writeln!(stream, "{encoded}");
            let _ = stream.flush();
        }
    } else if v["op"].as_str() == Some("panes") {
        let (reply, rx) = mpsc::sync_channel(1);
        let session = v["session"].as_str().unwrap_or_default().to_string();
        if tx.send_blocking(Request::Panes { session, reply }).is_err() { return }
        let reply = match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok(panes)) => serde_json::to_value(panes).unwrap(),
            Ok(Err(e)) => serde_json::json!({ "error": e }),
            Err(_) => serde_json::json!({ "error": "timed out" }),
        };
        let _ = writeln!(stream, "{reply}");
        let _ = stream.flush();
    } else if v["op"].as_str() == Some("replacing") {
        let Some(address) = v["address"].as_str().map(String::from) else { return };
        let (reply, rx) = mpsc::sync_channel(1);
        if tx.send_blocking(Request::Replacing { address, reply }).is_ok()
            && rx.recv_timeout(Duration::from_secs(2)).is_ok()
        {
            let _ = writeln!(stream, "ok");
            let _ = stream.flush();
        }
    } else if v["op"].as_str() == Some("todos") {
        tx.send_blocking(Request::Todos).ok();
    } else if v["op"].as_str() == Some("new_task") {
        let reply = match serde_json::from_value::<NewTask>(v["task"].clone()) {
            Err(e) => serde_json::json!({ "error": format!("invalid task: {e}") }),
            Ok(task) => {
                let (reply, rx) = mpsc::sync_channel(1);
                if tx.send_blocking(Request::NewTask { task, reply }).is_err() { return }
                match rx.recv_timeout(NEW_TASK_WAIT) {
                    Ok(Ok(created)) => serde_json::to_value(created).unwrap(),
                    Ok(Err(e)) => serde_json::json!({ "error": e }),
                    Err(_) => serde_json::json!({ "error": "timed out; the task may still appear" }),
                }
            }
        };
        let _ = writeln!(stream, "{reply}");
        let _ = stream.flush();
    } else if v["op"].as_str() == Some("new_chat") {
        let reply = match (v["session"].as_str(), serde_json::from_value::<NewChat>(v["chat"].clone())) {
            (None, _) => serde_json::json!({ "error": "no session given" }),
            (_, Err(e)) => serde_json::json!({ "error": format!("invalid chat: {e}") }),
            (Some(session), Ok(chat)) => {
                let (reply, rx) = mpsc::sync_channel(1);
                if tx.send_blocking(Request::NewChat { session: session.to_string(), chat, reply }).is_err() { return }
                match rx.recv_timeout(Duration::from_secs(5)) {
                    Ok(Ok(opened)) => serde_json::to_value(opened).unwrap(),
                    Ok(Err(e)) => serde_json::json!({ "error": e }),
                    Err(_) => serde_json::json!({ "error": "timed out" }),
                }
            }
        };
        let _ = writeln!(stream, "{reply}");
        let _ = stream.flush();
    } else if v["op"].as_str() == Some("remove_task") {
        let (result, rx) = mpsc::sync_channel(1);
        let (hung_up, closed) = async_channel::bounded(1);
        let req = Request::RemoveTask {
            task: v["task"].as_str().map(PathBuf::from),
            session: v["session"].as_str().map(String::from),
            trash_leftovers: v["trash_leftovers"].as_bool().unwrap_or(false),
            reply: Removal { result, closed },
        };
        if tx.send_blocking(req).is_err() { return }
        let reply = match rx.recv_timeout(REMOVE_TASK_WAIT) {
            Ok(Ok(task)) => serde_json::json!({ "task": task }),
            Ok(Err(e)) => serde_json::json!({ "error": e }),
            Err(_) => serde_json::json!({ "error": "timed out; the task may still be removed" }),
        };
        let _ = writeln!(stream, "{reply}");
        let _ = stream.flush();
        // Wait (up to the read timeout) for the caller to hang up: it may run in a session that
        // ends when `hung_up` drops.
        let _ = stream.read(&mut [0u8; 1]);
        drop(hung_up);
    } else if let Some(field) = [TaskField::Issue, TaskField::Title]
        .into_iter()
        .find(|f| v["op"].as_str().and_then(|op| op.strip_prefix("task_")) == Some(f.name()))
    {
        let (reply, rx) = mpsc::sync_channel(1);
        let req = Request::TaskMeta {
            field,
            session: v["session"].as_str().map(String::from),
            dir: v["dir"].as_str().map(PathBuf::from).unwrap_or_default(),
            value: v[field.name()].as_str().map(String::from),
            reply,
        };
        if tx.send_blocking(req).is_err() { return }
        let reply = match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(task)) => serde_json::json!({ "task": task }),
            Ok(Err(e)) => serde_json::json!({ "error": e }),
            Err(_) => serde_json::json!({ "error": "timed out" }),
        };
        let _ = writeln!(stream, "{reply}");
        let _ = stream.flush();
    } else if v["op"].as_str() == Some("show") {
        let paths: Vec<PathBuf> = serde_json::from_value(v["paths"].clone()).unwrap_or_default();
        let session = v["session"].as_str().map(String::from);
        let reply = match load_images(&paths) {
            Err(e) => serde_json::json!({ "error": e }),
            Ok(images) => {
                let (reply, rx) = mpsc::sync_channel(1);
                if tx.send_blocking(Request::Show { session, images, reply }).is_err() { return }
                match rx.recv_timeout(Duration::from_secs(5)) {
                    Ok(0) => serde_json::json!({ "error": "no Waddle window is open" }),
                    Ok(shown) => serde_json::json!({ "shown": shown }),
                    Err(_) => serde_json::json!({ "error": "timed out" }),
                }
            }
        };
        let _ = writeln!(stream, "{reply}");
        let _ = stream.flush();
    } else if v["op"].as_str() == Some("sudo_answer") {
        if let (Some(id), Some(allow)) = (v["id"].as_str(), v["allow"].as_bool()) {
            let (reply, rx) = mpsc::sync_channel(1);
            if tx.send_blocking(Request::SudoAnswer { id: id.to_string(), allow, reply }).is_ok()
                && rx.recv_timeout(Duration::from_secs(3)).is_ok()
            {
                let _ = writeln!(stream, "ok");
                let _ = stream.flush();
            }
        }
    } else if let Some(raw_patch) = v.get("session_patch") {
        if let Ok(patch) = serde_json::from_value::<SessionPatch>(raw_patch.clone()) {
            let (reply, rx) = mpsc::sync_channel(1);
            if tx.send_blocking(Request::Session { patch, reply }).is_ok()
                && rx.recv_timeout(Duration::from_secs(3)).is_ok()
            {
                let _ = writeln!(stream, "ok");
                let _ = stream.flush();
            }
        }
    } else if let Ok(split) = serde_json::from_value::<Split>(v) {
        tx.send_blocking(Request::Split(split)).ok();
    }
}

const USAGE: &str = "usage: waddle split [--place right|down] [--folder <dir>] [--name <name> | --pane <address>] -- <command> [args…]

--name <name>  a-z, 0-9, - and _, at most 25: runs the command in this task's split of that name,
               ending what still runs there, else opens one by that name.
--pane <address>  runs the command in the terminal pane that `waddle panes` lists with that
               address, ending what still runs there.";
const PANES_USAGE: &str = "usage: waddle panes [--json]

Lists the panes beside this chat, left to right and top to bottom.";
const LS_USAGE: &str = "usage: waddle ls [--all] [--json]";
const SHOW_USAGE: &str = "usage: waddle show <file>…";
const TASK_USAGE: &str = "usage: waddle task new [--project <dir>]… [--agent claude|antigravity|codex] [--model <m>] [--effort <e>] [--mode <mode>] --prompt <text>|-
       waddle task remove [--trash-leftovers] [<folder>]
       waddle task issue <key>|clear
       waddle task title <text>|clear";
const CHAT_USAGE: &str = "usage: waddle chat new [--place right|down] [--agent claude|antigravity|codex] [--model <m>] [--effort <e>] [--mode <mode>] [--prompt <text>|-]";

/// The `waddle split` command: prints the terminal's hc address.
pub fn split(args: &[String]) -> i32 {
    let (mut down, mut folder, mut name, mut pane, mut argv) = (false, None, None, None, vec![]);
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            "--place" => match it.next().map(String::as_str) {
                Some("right") => down = false,
                Some("down") => down = true,
                _ => return fail(USAGE),
            },
            "--folder" => match it.next() { Some(f) => folder = Some(f.clone()), None => return fail(USAGE) },
            "--name" => match it.next() { Some(n) => name = Some(n.clone()), None => return fail(USAGE) },
            "--pane" => match it.next() { Some(p) => pane = Some(p.clone()), None => return fail(USAGE) },
            "--" => { argv = it.by_ref().cloned().collect(); }
            _ => return fail(USAGE),
        }
    }
    if argv.is_empty() || (name.is_some() && pane.is_some()) { return fail(USAGE) }
    let here = std::env::current_dir().unwrap_or_else(|_| crate::store::home());
    let name = match name {
        Some(name) => {
            let scope = ["WADDLE_TASK", "WADDLE_SESSION"].into_iter().find_map(std::env::var_os)
                .unwrap_or_else(|| here.clone().into_os_string());
            match terminal_name(&name, &scope.to_string_lossy()) {
                Some(n) => Some(n),
                None => return fail(USAGE),
            }
        }
        None => None,
    };
    let (name, replaces) = match pane {
        Some(address) => match end_pane(&address) {
            Ok(name) => (name, Some(address)),
            Err(e) => return fail(&e),
        },
        None => match name.as_deref().map(end_named) {
            Some(Ok(old)) => (name, old),
            Some(Err(e)) => return fail(&format!("hc: {e}")),
            None => (None, None),
        },
    };
    let folder = folder.map_or_else(|| here.clone(), |f| here.join(f));
    let address = match crate::hc::run(&folder, name.as_deref(), &argv) {
        Ok(a) => a,
        Err(e) => return fail(&format!("hc: {e}")),
    };
    let split = Split { address: address.clone(), session: std::env::var("WADDLE_SESSION").ok(), down, replaces };
    if std::env::var_os(RELAY).is_some() {
        if let Err(e) = relay(&split) { eprintln!("waddle split: the pane is not placed: {e}") }
    } else if let Ok(mut stream) = UnixStream::connect(socket()) {
        // No running Waddle: the sidebar lists the terminal under its task when it opens.
        writeln!(stream, "{}", serde_json::to_string(&split).unwrap()).ok();
    }
    println!("{address}");
    0
}

/// The hc name of the split `name` in `scope` (the caller's task): hc names are unique among
/// live terminals on a machine, and two tasks may each have a `build`. `None` for a name hc
/// would refuse once suffixed.
fn terminal_name(name: &str, scope: &str) -> Option<String> {
    let valid = (1..=25).contains(&name.len()) && name.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_'));
    valid.then(|| format!("{name}-{}", scope_code(scope)))
}

/// What `terminal_name` appends for `scope`.
pub fn scope_code(scope: &str) -> String {
    // FNV-1a: the same code from every build of `waddle`.
    let hash = scope.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    format!("{:06x}", hash & 0xff_ffff)
}

/// Ends the terminal going by `name`, if hc has one, so a new one can take the name; returns its
/// address.
fn end_named(name: &str) -> Result<Option<String>, String> {
    let Some(old) = crate::hc::named(name)? else { return Ok(None) };
    end(&old)?;
    Ok(Some(old))
}

/// Ends the terminal at `address`, which must be in a terminal pane beside the caller's chat, and
/// returns its hc name for the one that takes its pane.
fn end_pane(address: &str) -> Result<Option<String>, String> {
    let panes = own_panes()?;
    if !panes.iter().any(|p| p.kind == "terminal" && p.address.as_deref() == Some(address)) {
        return Err(format!("no terminal pane {address} beside this chat; `waddle panes` lists them"));
    }
    let name = crate::hc::name_of(address).map_err(|e| format!("hc: {e}"))?;
    end(address).map_err(|e| format!("hc: {e}"))?;
    Ok(name)
}

/// Ends and removes a terminal. A running Waddle first keeps its pane open for a new one.
fn end(old: &str) -> Result<(), String> {
    if std::env::var_os(RELAY).is_none() && let Ok(mut stream) = UnixStream::connect(socket()) {
        stream.set_read_timeout(Some(Duration::from_secs(3))).ok();
        writeln!(stream, "{}", serde_json::json!({"op": "replacing", "address": old})).ok();
        // Waits for `ok` (or the timeout) so the pane is kept before the terminal ends.
        let _ = BufReader::new(&stream).read_line(&mut String::new());
    }
    crate::hc::remove(old)
}

/// The panes beside the caller's chat (`WADDLE_SESSION`), from the running Waddle.
fn own_panes() -> Result<Vec<ListedPane>, String> {
    if std::env::var_os(RELAY).is_some() && std::env::var_os("WADDLE_SOCKET").is_none() {
        return Err("panes are not available on a relayed machine".into());
    }
    let session = std::env::var("WADDLE_SESSION").map_err(|_| "not in a Waddle chat")?;
    query_panes(&socket(), &session)
}

/// The `waddle panes` command.
pub fn panes(args: &[String]) -> i32 {
    let json = match args {
        [] => false,
        [flag] if flag == "--json" => true,
        [flag] if flag == "-h" || flag == "--help" => {
            println!("{PANES_USAGE}");
            return 0;
        }
        _ => {
            eprintln!("{PANES_USAGE}");
            return 2;
        }
    };
    match own_panes() {
        Ok(panes) if json => println!("{}", serde_json::to_string_pretty(&panes).unwrap()),
        Ok(panes) => print!("{}", panes_table(&panes)),
        Err(e) => {
            eprintln!("waddle panes: {e}");
            return 1;
        }
    }
    0
}

/// The `waddle ls` command: queries the running Waddle over `waddle.sock`.
pub fn ls(args: &[String]) -> i32 {
    let (mut all, mut json) = (false, false);
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{LS_USAGE}");
                return 0;
            }
            "-a" | "--all" => all = true,
            "--json" => json = true,
            _ => {
                eprintln!("waddle ls: {LS_USAGE}");
                return 2;
            }
        }
    }
    if std::env::var_os(RELAY).is_some() && std::env::var_os("WADDLE_SOCKET").is_none() {
        eprintln!("waddle ls: not available on a relayed machine; use `hc ls`");
        return 1;
    }
    let path = socket();
    let items = match query_list(&path, all) {
        Ok(items) => items,
        Err(e) => {
            eprintln!("waddle ls: {e}");
            return 1;
        }
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&items).unwrap());
    } else if items.is_empty() {
        println!("No active sessions.");
    } else {
        let current = std::env::var("WADDLE_SESSION").ok();
        print!("{}", format_table(&items, current.as_deref()));
    }
    0
}

/// The `waddle task new` command: starts a local task through the running `waddle serve` and
/// prints the `Created` JSON.
pub fn task(args: &[String]) -> i32 {
    let here = std::env::current_dir().unwrap_or_else(|_| crate::store::home());
    if args.first().map(String::as_str) == Some("remove") {
        return task_remove(&args[1..], &here);
    }
    if args.first().map(String::as_str) == Some("issue") {
        return task_meta(TaskField::Issue, &args[1..], &here);
    }
    if args.first().map(String::as_str) == Some("title") {
        return task_meta(TaskField::Title, &args[1..], &here);
    }
    let mut task = match parse_task(args, &here) {
        Ok(Some(task)) => task,
        Ok(None) => {
            println!("{TASK_USAGE}");
            return 0;
        }
        Err(e) => {
            eprintln!("waddle task: {e}\n{TASK_USAGE}");
            return 2;
        }
    };
    if task.prompt == "-" {
        task.prompt.clear();
        if let Err(e) = std::io::stdin().read_to_string(&mut task.prompt) {
            eprintln!("waddle task: stdin: {e}");
            return 1;
        }
    }
    task.prompt = task.prompt.trim().to_string();
    if task.prompt.is_empty() {
        eprintln!("waddle task: the prompt is empty");
        return 2;
    }
    if std::env::var_os(RELAY).is_some() && std::env::var_os("WADDLE_SOCKET").is_none() {
        eprintln!("waddle task: not available on a relayed machine");
        return 1;
    }
    match send_new_task(&socket(), &task) {
        Ok(created) => {
            println!("{}", serde_json::to_string(&created).unwrap());
            0
        }
        Err(e) => {
            eprintln!("waddle task: {e}");
            1
        }
    }
}

/// The `waddle chat new` command: adds an agent chat to the caller's task (`WADDLE_SESSION`)
/// beside the caller's pane through the running `waddle serve` and prints the `Opened` JSON.
pub fn chat(args: &[String]) -> i32 {
    let mut chat = match parse_chat(args) {
        Ok(Some(chat)) => chat,
        Ok(None) => {
            println!("{CHAT_USAGE}");
            return 0;
        }
        Err(e) => {
            eprintln!("waddle chat: {e}\n{CHAT_USAGE}");
            return 2;
        }
    };
    if let Some(prompt) = &mut chat.prompt {
        if prompt == "-" {
            prompt.clear();
            if let Err(e) = std::io::stdin().read_to_string(prompt) {
                eprintln!("waddle chat: stdin: {e}");
                return 1;
            }
        }
        *prompt = prompt.trim().to_string();
        if prompt.is_empty() {
            eprintln!("waddle chat: the prompt is empty");
            return 2;
        }
    }
    let Ok(session) = std::env::var("WADDLE_SESSION") else {
        eprintln!("waddle chat: not in a Waddle chat (WADDLE_SESSION is not set)");
        return 2;
    };
    if std::env::var_os(RELAY).is_some() && std::env::var_os("WADDLE_SOCKET").is_none() {
        eprintln!("waddle chat: not available on a relayed machine");
        return 1;
    }
    match send_new_chat(&socket(), &session, &chat) {
        Ok(opened) => {
            println!("{}", serde_json::to_string(&opened).unwrap());
            0
        }
        Err(e) => {
            eprintln!("waddle chat: {e}");
            1
        }
    }
}

/// `None` for `--help`.
fn parse_chat(args: &[String]) -> Result<Option<NewChat>, String> {
    match args.first().map(String::as_str) {
        Some("new") => {}
        Some("-h" | "--help") => return Ok(None),
        Some(other) => return Err(format!("unknown subcommand {other}")),
        None => return Err("missing subcommand".into()),
    }
    let mut chat = NewChat::default();
    let mut it = args[1..].iter();
    while let Some(arg) = it.next() {
        let mut value = || it.next().cloned().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--place" => match value()?.as_str() {
                "right" => chat.down = false,
                "down" => chat.down = true,
                other => return Err(format!("unknown place {other}")),
            },
            "--agent" => {
                let name = value()?;
                chat.agent = Some(Agent::parse(&name).ok_or_else(|| format!("unknown agent {name}"))?);
            }
            "--model" => chat.model = Some(value()?),
            "--effort" => chat.effort = Some(value()?),
            "--mode" => chat.mode = Some(value()?),
            "--prompt" => chat.prompt = Some(value()?),
            other => return Err(format!("unknown option {other}")),
        }
    }
    Ok(Some(chat))
}

fn send_new_chat(path: &Path, session: &str, chat: &NewChat) -> Result<Opened, String> {
    let mut stream = UnixStream::connect(path)
        .map_err(|e| format!("cannot connect to {}: {e} (is waddle serve running?)", path.display()))?;
    stream.set_write_timeout(Some(Duration::from_secs(2))).ok();
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    writeln!(stream, "{}", serde_json::json!({"op": "new_chat", "session": session, "chat": chat}))
        .map_err(|e| format!("write failed: {e}"))?;
    let mut line = String::new();
    BufReader::new((&stream).take(64 * 1024))
        .read_line(&mut line)
        .map_err(|e| format!("read failed: {e}"))?;
    if line.is_empty() {
        return Err("empty response from Waddle (server may need restart)".into());
    }
    let v: serde_json::Value = serde_json::from_str(&line).map_err(|e| format!("invalid response: {e}"))?;
    if let Some(e) = v["error"].as_str() {
        return Err(e.to_string());
    }
    serde_json::from_value(v).map_err(|e| format!("invalid response: {e}"))
}

/// The `waddle task remove` command: removes a task through the running `waddle serve`, by
/// default the caller's (`WADDLE_SESSION`), and prints `{"task":"<folder>"}`.
fn task_remove(args: &[String], here: &Path) -> i32 {
    let (folder, trash_leftovers) = match parse_remove(args, here) {
        Ok(Some(parsed)) => parsed,
        Ok(None) => {
            println!("{TASK_USAGE}");
            return 0;
        }
        Err(e) => {
            eprintln!("waddle task: {e}\n{TASK_USAGE}");
            return 2;
        }
    };
    let session = std::env::var("WADDLE_SESSION").ok();
    if folder.is_none() && session.is_none() {
        eprintln!("waddle task: give a task folder; WADDLE_SESSION is not set");
        return 2;
    }
    if std::env::var_os(RELAY).is_some() && std::env::var_os("WADDLE_SOCKET").is_none() {
        eprintln!("waddle task: not available on a relayed machine");
        return 1;
    }
    match send_remove_task(&socket(), folder.as_deref(), session.as_deref(), trash_leftovers) {
        Ok(task) => {
            println!("{}", serde_json::json!({ "task": task }));
            0
        }
        Err(e) => {
            eprintln!("waddle task: {e}");
            1
        }
    }
}

/// The `waddle task issue` and `waddle task title` commands: set or clear `field` of the caller's
/// task (`WADDLE_SESSION`, else the task holding this folder) and print `{"task":"<folder>"}`.
/// A title may come as several words.
fn task_meta(field: TaskField, args: &[String], here: &Path) -> i32 {
    let value = match (field, args) {
        (_, [a]) if a == "-h" || a == "--help" => {
            println!("{TASK_USAGE}");
            return 0;
        }
        (_, [a]) if a == "clear" => None,
        (TaskField::Issue, [a]) if !a.starts_with('-') && !a.trim().is_empty() => Some(a.trim().to_string()),
        (TaskField::Title, [a, ..]) if !a.starts_with('-') && !args.join(" ").trim().is_empty() => {
            Some(args.join(" ").trim().to_string())
        }
        (TaskField::Issue, _) => {
            eprintln!("waddle task: give one issue key, or clear\n{TASK_USAGE}");
            return 2;
        }
        (TaskField::Title, _) => {
            eprintln!("waddle task: give a title, or clear\n{TASK_USAGE}");
            return 2;
        }
    };
    if std::env::var_os(RELAY).is_some() && std::env::var_os("WADDLE_SOCKET").is_none() {
        eprintln!("waddle task: not available on a relayed machine");
        return 1;
    }
    let session = std::env::var("WADDLE_SESSION").ok();
    match send_task_meta(&socket(), field, session.as_deref(), here, value.as_deref()) {
        Ok(task) => {
            println!("{}", serde_json::json!({ "task": task }));
            0
        }
        Err(e) => {
            eprintln!("waddle task: {e}");
            1
        }
    }
}

fn send_task_meta(path: &Path, field: TaskField, session: Option<&str>, dir: &Path, value: Option<&str>) -> Result<PathBuf, String> {
    let mut stream = UnixStream::connect(path)
        .map_err(|e| format!("cannot connect to {}: {e} (is waddle serve running?)", path.display()))?;
    stream.set_write_timeout(Some(Duration::from_secs(2))).ok();
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let mut request = serde_json::json!({"op": format!("task_{}", field.name()), "session": session, "dir": dir});
    request[field.name()] = value.into();
    writeln!(stream, "{request}").map_err(|e| format!("write failed: {e}"))?;
    let mut line = String::new();
    BufReader::new((&stream).take(64 * 1024)).read_line(&mut line).map_err(|e| format!("read failed: {e}"))?;
    if line.is_empty() {
        return Err("empty response from Waddle (server may need restart)".into());
    }
    let v: serde_json::Value = serde_json::from_str(&line).map_err(|e| format!("invalid response: {e}"))?;
    if let Some(e) = v["error"].as_str() {
        return Err(e.to_string());
    }
    v["task"].as_str().map(PathBuf::from).ok_or_else(|| "invalid response: no task".into())
}

/// `None` for `--help`; else the folder (relative to `here`), if given, and `--trash-leftovers`.
fn parse_remove(args: &[String], here: &Path) -> Result<Option<(Option<PathBuf>, bool)>, String> {
    let (mut folder, mut trash) = (None, false);
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--trash-leftovers" => trash = true,
            other if other.starts_with('-') => return Err(format!("unknown option {other}")),
            _ if folder.is_some() => return Err("more than one folder".into()),
            dir => folder = Some(here.join(dir)),
        }
    }
    Ok(Some((folder, trash)))
}

/// The removed folder, read before this returns; the stream closes when it does.
fn send_remove_task(path: &Path, task: Option<&Path>, session: Option<&str>, trash_leftovers: bool) -> Result<PathBuf, String> {
    let mut stream = UnixStream::connect(path)
        .map_err(|e| format!("cannot connect to {}: {e} (is waddle serve running?)", path.display()))?;
    stream.set_write_timeout(Some(Duration::from_secs(2))).ok();
    stream.set_read_timeout(Some(REMOVE_TASK_WAIT + Duration::from_secs(5))).ok();
    let request = serde_json::json!({"op": "remove_task", "task": task, "session": session, "trash_leftovers": trash_leftovers});
    writeln!(stream, "{request}").map_err(|e| format!("write failed: {e}"))?;
    let mut line = String::new();
    BufReader::new((&stream).take(64 * 1024))
        .read_line(&mut line)
        .map_err(|e| format!("read failed: {e}"))?;
    if line.is_empty() {
        return Err("empty response from Waddle (server may need restart)".into());
    }
    let v: serde_json::Value = serde_json::from_str(&line).map_err(|e| format!("invalid response: {e}"))?;
    if let Some(e) = v["error"].as_str() {
        return Err(e.to_string());
    }
    v["task"].as_str().map(PathBuf::from).ok_or_else(|| "invalid response: no task".into())
}

/// `None` for `--help`. A relative project folder is taken from `here`.
fn parse_task(args: &[String], here: &Path) -> Result<Option<NewTask>, String> {
    match args.first().map(String::as_str) {
        Some("new") => {}
        Some("-h" | "--help") => return Ok(None),
        Some(other) => return Err(format!("unknown subcommand {other}")),
        None => return Err("missing subcommand".into()),
    }
    let mut task = NewTask::default();
    let mut prompt = None;
    let mut it = args[1..].iter();
    while let Some(arg) = it.next() {
        let mut value = || it.next().cloned().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--prompt" => prompt = Some(value()?),
            "--agent" => {
                let name = value()?;
                task.agent = Some(Agent::parse(&name).ok_or_else(|| format!("unknown agent {name}"))?);
            }
            "--model" => task.model = Some(value()?),
            "--effort" => task.effort = Some(value()?),
            "--mode" => task.mode = Some(value()?),
            "--project" => {
                let dir = value()?;
                // `~/…` is the dialog's form; `waddle serve` expands it.
                task.projects.push(if dir.starts_with('~') { dir } else { here.join(dir).to_string_lossy().into_owned() });
            }
            other => return Err(format!("unknown option {other}")),
        }
    }
    task.prompt = prompt.ok_or("missing --prompt")?;
    Ok(Some(task))
}

fn send_new_task(path: &Path, task: &NewTask) -> Result<Created, String> {
    let mut stream = UnixStream::connect(path)
        .map_err(|e| format!("cannot connect to {}: {e} (is waddle serve running?)", path.display()))?;
    stream.set_write_timeout(Some(Duration::from_secs(2))).ok();
    stream.set_read_timeout(Some(NEW_TASK_WAIT + Duration::from_secs(5))).ok();
    writeln!(stream, "{}", serde_json::json!({"op": "new_task", "task": task}))
        .map_err(|e| format!("write failed: {e}"))?;
    let mut line = String::new();
    BufReader::new((&stream).take(64 * 1024))
        .read_line(&mut line)
        .map_err(|e| format!("read failed: {e}"))?;
    if line.is_empty() {
        return Err("empty response from Waddle (server may need restart)".into());
    }
    let v: serde_json::Value = serde_json::from_str(&line).map_err(|e| format!("invalid response: {e}"))?;
    if let Some(e) = v["error"].as_str() {
        return Err(e.to_string());
    }
    serde_json::from_value(v).map_err(|e| format!("invalid response: {e}"))
}

/// The `waddle show` command: opens images in Waddle's image viewer, beside this chat when
/// `WADDLE_SESSION` names one.
pub fn show(args: &[String]) -> i32 {
    if args.is_empty() {
        eprintln!("waddle show: {SHOW_USAGE}");
        return 2;
    }
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{SHOW_USAGE}");
        return 0;
    }
    if std::env::var_os(RELAY).is_some() && std::env::var_os("WADDLE_SOCKET").is_none() {
        eprintln!("waddle show: not available on a relayed machine");
        return 1;
    }
    let here = std::env::current_dir().unwrap_or_else(|_| crate::store::home());
    let paths: Vec<PathBuf> = args.iter().map(|a| here.join(a)).collect();
    match send_show(&socket(), &paths, std::env::var("WADDLE_SESSION").ok().as_deref()) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("waddle show: {e}");
            1
        }
    }
}

fn send_show(path: &Path, paths: &[PathBuf], session: Option<&str>) -> Result<(), String> {
    let mut stream = UnixStream::connect(path)
        .map_err(|e| format!("cannot connect to {}: {e} (is waddle serve running?)", path.display()))?;
    stream.set_write_timeout(Some(Duration::from_secs(2))).ok();
    // Longer than the server's wait for the windows (5 s) plus reading the files.
    stream.set_read_timeout(Some(Duration::from_secs(15))).ok();
    writeln!(stream, "{}", serde_json::json!({"op": "show", "paths": paths, "session": session}))
        .map_err(|e| format!("write failed: {e}"))?;
    let mut line = String::new();
    BufReader::new((&stream).take(64 * 1024))
        .read_line(&mut line)
        .map_err(|e| format!("read failed: {e}"))?;
    if line.is_empty() {
        return Err("empty response from Waddle (server may need restart)".into());
    }
    let v: serde_json::Value = serde_json::from_str(&line).map_err(|e| format!("invalid response: {e}"))?;
    match v["error"].as_str() {
        Some(e) => Err(e.to_string()),
        None => Ok(()),
    }
}

/// Reads each file for the image viewer, refusing what it cannot show.
fn load_images(paths: &[PathBuf]) -> Result<Vec<Vec<u8>>, String> {
    if paths.is_empty() { return Err("no files given".into()) }
    paths.iter().map(|p| load_image(p)).collect()
}

/// Reads one image file the image viewer can show, refusing any other file.
pub(crate) fn load_image(p: &Path) -> Result<Vec<u8>, String> {
    let mut file = std::fs::File::open(p).map_err(|e| format!("{}: {e}", p.display()))?;
    let len = file.metadata().map_err(|e| format!("{}: {e}", p.display()))?.len();
    if len > MAX_IMAGE {
        return Err(format!("{}: larger than {} MB", p.display(), MAX_IMAGE >> 20));
    }
    let mut bytes = Vec::with_capacity(len as usize);
    file.read_to_end(&mut bytes).map_err(|e| format!("{}: {e}", p.display()))?;
    if ImageKind::sniff(&bytes).is_none() {
        return Err(format!("{}: not a PNG, JPEG, GIF or WebP image", p.display()));
    }
    Ok(bytes)
}

fn query_list(path: &Path, all: bool) -> Result<Vec<ListedSession>, String> {
    let mut stream = UnixStream::connect(path)
        .map_err(|e| format!("cannot connect to {}: {e} (is waddle serve running?)", path.display()))?;
    let timeout = Some(Duration::from_secs(2));
    stream.set_read_timeout(timeout).ok();
    stream.set_write_timeout(timeout).ok();
    writeln!(stream, "{}", serde_json::json!({"op": "list", "all": all}))
        .map_err(|e| format!("write failed: {e}"))?;
    stream.flush().map_err(|e| format!("flush failed: {e}"))?;
    let mut line = String::new();
    BufReader::new((&stream).take(4 * 1024 * 1024))
        .read_line(&mut line)
        .map_err(|e| format!("read failed: {e}"))?;
    if line.is_empty() {
        return Err("empty response from Waddle (server may need restart)".into());
    }
    serde_json::from_str(&line).map_err(|e| format!("invalid response: {e}"))
}

fn query_panes(path: &Path, session: &str) -> Result<Vec<ListedPane>, String> {
    let mut stream = UnixStream::connect(path)
        .map_err(|e| format!("cannot connect to {}: {e} (is waddle serve running?)", path.display()))?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
    writeln!(stream, "{}", serde_json::json!({"op": "panes", "session": session}))
        .map_err(|e| format!("write failed: {e}"))?;
    let mut line = String::new();
    BufReader::new((&stream).take(1024 * 1024))
        .read_line(&mut line)
        .map_err(|e| format!("read failed: {e}"))?;
    if line.is_empty() {
        return Err("empty response from Waddle (server may need restart)".into());
    }
    let v: serde_json::Value = serde_json::from_str(&line).map_err(|e| format!("invalid response: {e}"))?;
    if let Some(e) = v["error"].as_str() {
        return Err(e.to_string());
    }
    serde_json::from_value(v).map_err(|e| format!("invalid response: {e}"))
}

fn panes_table(panes: &[ListedPane]) -> String {
    let or_dash = |s: &str| if s.is_empty() { "-".to_string() } else { s.to_string() };
    let rows: Vec<[String; 6]> = panes
        .iter()
        .map(|p| [
            p.position.clone(),
            p.kind.clone(),
            or_dash(p.address.as_deref().unwrap_or_default()),
            or_dash(p.name.as_deref().unwrap_or_default()),
            or_dash(&p.status),
            or_dash(&single_line(&p.title, 72)),
        ])
        .collect();
    table(["POSITION", "KIND", "ADDRESS", "NAME", "STATUS", "TITLE"], &rows)
}

fn format_table(items: &[ListedSession], current: Option<&str>) -> String {
    let rows: Vec<[String; 6]> = items
        .iter()
        .map(|item| {
            let mut addr = match (&item.address, &item.machine) {
                (Some(a), _) => a.clone(),
                (None, Some(m)) => format!("{m}/-"),
                (None, None) => "-".into(),
            };
            if current == Some(item.id.as_str()) {
                addr.push_str(" *");
            }
            let repos = if item.repos.is_empty() { "-".into() } else { item.repos.join(", ") };
            let title = single_line(&item.title, 72);
            [addr, item.status.clone(), item.agent.clone(), item.task.clone(), repos, title]
        })
        .collect();
    table(["ADDRESS", "STATUS", "AGENT", "TASK", "REPOS", "TITLE"], &rows)
}

fn table(headers: [&str; 6], rows: &[[String; 6]]) -> String {
    let mut widths = headers.map(str::len);
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }
    let mut out = String::new();
    let push_row = |out: &mut String, cols: &[&str; 6]| {
        for (i, col) in cols.iter().enumerate() {
            if i > 0 {
                out.push_str("  ");
            }
            out.push_str(col);
            if i < 5 {
                for _ in col.chars().count()..widths[i] {
                    out.push(' ');
                }
            }
        }
        out.push('\n');
    };
    push_row(&mut out, &headers);
    for row in rows {
        push_row(&mut out, &row.each_ref().map(String::as_str));
    }
    out
}

fn single_line(text: &str, max_chars: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max_chars {
        flat
    } else {
        let mut s: String = flat.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

/// Adds the split to this machine's `SPLITS` document, retrying when another write got in first.
fn relay(split: &Split) -> Result<(), String> {
    let mut last = String::new();
    for _ in 0..5 {
        let doc = crate::hc::call("doc.get", serde_json::json!({"name": SPLITS}))?;
        let mut splits: Vec<Split> = serde_json::from_value(doc["value"].clone()).unwrap_or_default();
        splits.push(split.clone());
        match crate::hc::call("doc.set", serde_json::json!({"name": SPLITS, "value": splits, "version": doc["version"]})) {
            Ok(_) => return Ok(()),
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn relayed_doc(event: &str, name: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(event).ok()?;
    let p = &v["params"];
    (p["type"] == "doc" && p["data"]["name"] == name).then(|| p["machine"].as_str().map(String::from))?
}

/// The machine whose `SPLITS` document an `hc events` line says changed.
pub fn relayed(event: &str) -> Option<String> {
    relayed_doc(event, SPLITS)
}

/// The machine whose `SUDO` document an `hc events` line says changed.
pub fn relayed_sudo(event: &str) -> Option<String> {
    relayed_doc(event, SUDO)
}

/// Publishes this machine's in-flight `sudo` requests to its `SUDO` hc document (or clears it when
/// empty) so peer `waddle serve` instances see them live.
pub fn publish_sudo(requests: &[SudoRequest]) -> Result<(), String> {
    let mut last = String::new();
    for _ in 0..3 {
        let doc = crate::hc::call("doc.get", serde_json::json!({"name": SUDO}))?;
        if requests.is_empty() && doc["value"].is_null() {
            return Ok(());
        }
        let value = if requests.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::to_value(requests).map_err(|e| e.to_string())?
        };
        match crate::hc::call("doc.set", serde_json::json!({"name": SUDO, "value": value, "version": doc["version"]})) {
            Ok(_) => return Ok(()),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Reads the unexpired `sudo` approval requests published in `machine`'s `SUDO` hc document.
pub fn read_sudo(machine: &str) -> Result<Vec<SudoRequest>, String> {
    let doc = crate::hc::call("doc.get", serde_json::json!({"name": SUDO, "on": machine}))?;
    let requests: Vec<SudoRequest> = serde_json::from_value(doc["value"].clone()).unwrap_or_default();
    let now = crate::store::now_ms();
    Ok(requests.into_iter().filter(|r| r.expires_ms > now).collect())
}

/// Takes the splits waiting in `machine`'s `SPLITS` document, their addresses as this machine's hc
/// reaches them. None when another write got in first; its event brings them back.
pub fn take(machine: &str) -> Result<Vec<Split>, String> {
    let doc = crate::hc::call("doc.get", serde_json::json!({"name": SPLITS, "on": machine}))?;
    let splits: Vec<Split> = serde_json::from_value(doc["value"].clone()).unwrap_or_default();
    if splits.is_empty() { return Ok(vec![]) }
    let cleared = serde_json::json!({"name": SPLITS, "on": machine, "value": null, "version": doc["version"]});
    if crate::hc::call("doc.set", cleared).is_err() { return Ok(vec![]) }
    Ok(splits.into_iter().map(|s| Split {
        address: format!("{machine}/{}", s.address),
        replaces: s.replaces.map(|old| format!("{machine}/{old}")),
        ..s
    }).collect())
}

fn fail(message: &str) -> i32 {
    eprintln!("waddle split: {message}");
    2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_machines_splits_document_event_names_the_machine() {
        let doc = |name: &str| format!(r#"{{"jsonrpc":"2.0","method":"event","params":{{"data":{{"name":"{name}","version":4}},"machine":"eevee","seq":181,"type":"doc"}}}}"#);
        assert_eq!(relayed(&doc(SPLITS)).as_deref(), Some("eevee"));
        assert_eq!(relayed_sudo(&doc(SUDO)).as_deref(), Some("eevee"));
        assert_eq!(relayed(&doc(SUDO)), None);
        assert_eq!(relayed_sudo(&doc(SPLITS)), None);
        assert_eq!(relayed(&doc("other")), None);
        assert_eq!(relayed(r#"{"jsonrpc":"2.0","method":"event","params":{"terminal":"t1","type":"status"}}"#), None);
    }

    #[test]
    fn a_split_name_is_scoped_to_its_task_within_hcs_name_rules() {
        let build = terminal_name("build", "/tasks/a").unwrap();
        assert_eq!(build, terminal_name("build", "/tasks/a").unwrap());
        assert_ne!(build, terminal_name("build", "/tasks/b").unwrap());
        assert!(build.starts_with("build-") && build.len() == 12);
        assert_eq!(terminal_name(&"x".repeat(25), "/t").unwrap().len(), 32);
        for bad in ["", "Build", "a b", "a/b", &"x".repeat(26)] {
            assert_eq!(terminal_name(bad, "/t"), None, "{bad:?}");
        }
    }

    #[test]
    fn control_socket_handles_list_and_split_requests() {
        let dir = std::env::temp_dir().join(format!("waddle-ctrl-list-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sock = dir.join("waddle.sock");
        let (tx, rx) = async_channel::unbounded();
        listen_at(sock.clone(), tx).unwrap();

        let expected = vec![ListedSession {
            id: "sess-1".into(),
            address: Some("t20".into()),
            task: "waddle-feature-dev".into(),
            title: "Build waddle ls".into(),
            agent: "antigravity".into(),
            status: "working".into(),
            machine: None,
            bot: None,
            repos: vec!["waddle@main".into()],
        }];
        let expected_clone = expected.clone();

        let server = std::thread::spawn(move || {
            match rx.recv_blocking().unwrap() {
                Request::List { all, reply } => {
                    assert!(all);
                    reply.send(expected_clone).unwrap();
                }
                _ => panic!("expected list request"),
            }
            match rx.recv_blocking().unwrap() {
                Request::Split(s) => s,
                _ => panic!("expected split request"),
            }
        });

        let got = query_list(&sock, true).unwrap();
        assert_eq!(got, expected);

        let mut stream = UnixStream::connect(&sock).unwrap();
        let sent = Split { address: "t99".into(), session: Some("sess-1".into()), down: true, replaces: Some("t98".into()) };
        writeln!(stream, "{}", serde_json::to_string(&sent).unwrap()).unwrap();
        assert_eq!(server.join().unwrap(), sent);

        let table = format_table(&got, Some("sess-1"));
        assert!(table.contains("t20 *"));
        assert!(table.contains("waddle@main"));
        assert!(table.contains("Build waddle ls"));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn session_patch_round_trips_over_control_socket_and_falls_back_when_absent() {
        let dir = std::env::temp_dir().join(format!("waddle-ctrl-patch-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("waddle.sock");
        let patch = super::SessionPatch::SetArchived { id: "s1".into(), archived: true };

        assert!(!super::send_session_patch_to(std::slice::from_ref(&sock), &patch));

        let (tx, rx) = async_channel::unbounded();
        super::listen_at(sock.clone(), tx).unwrap();
        let expected = patch.clone();
        let rx_patch = rx.clone();
        let worker = std::thread::spawn(move || match rx_patch.recv_blocking().unwrap() {
            super::Request::Session { patch, reply } => {
                assert_eq!(patch, expected);
                reply.send(()).unwrap();
            }
            _ => panic!("expected session patch"),
        });

        assert!(super::send_session_patch_to(std::slice::from_ref(&sock), &patch));
        worker.join().unwrap();

        let sudo_worker = std::thread::spawn(move || match rx.recv_blocking().unwrap() {
            super::Request::SudoAnswer { id, allow, reply } => {
                assert_eq!((id.as_str(), allow), ("req-42", true));
                reply.send(()).unwrap();
            }
            _ => panic!("expected sudo answer"),
        });
        assert!(super::send_sudo_answer_to(std::slice::from_ref(&sock), "req-42", true));
        sudo_worker.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn show_refuses_missing_large_and_non_image_files() {
        let dir = std::env::temp_dir().join(format!("waddle-ctrl-show-load-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (png, text, large) = (dir.join("a.png"), dir.join("a.txt"), dir.join("big.png"));
        std::fs::write(&png, b"\x89PNG\r\n\x1a\nrest").unwrap();
        std::fs::write(&text, b"hello").unwrap();
        std::fs::File::create(&large).unwrap().set_len(MAX_IMAGE + 1).unwrap();
        assert_eq!(load_images(std::slice::from_ref(&png)).unwrap()[0], std::fs::read(&png).unwrap());
        for bad in [&[][..], &[text], &[large], &[png, dir.join("missing.png")]] {
            assert!(load_images(bad).is_err(), "{bad:?}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn show_round_trips_over_control_socket_and_fails_without_a_window() {
        let dir = std::env::temp_dir().join(format!("waddle-ctrl-show-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("waddle.sock");
        let png = dir.join("a.png");
        std::fs::write(&png, b"\x89PNG\r\n\x1a\n").unwrap();
        let (tx, rx) = async_channel::unbounded();
        listen_at(sock.clone(), tx).unwrap();
        let server = std::thread::spawn(move || {
            for windows in [1, 0] {
                match rx.recv_blocking().unwrap() {
                    Request::Show { session, images, reply } => {
                        assert_eq!(session.as_deref(), Some("s1"));
                        assert_eq!(images, vec![b"\x89PNG\r\n\x1a\n".to_vec()]);
                        reply.send(windows).unwrap();
                    }
                    _ => panic!("expected show request"),
                }
            }
        });
        let paths = std::slice::from_ref(&png);
        assert_eq!(send_show(&sock, paths, Some("s1")), Ok(()));
        assert!(send_show(&sock, paths, Some("s1")).is_err());
        server.join().unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|i| (*i).to_string()).collect()
    }

    #[test]
    fn task_new_parses_every_option_and_takes_relative_projects_from_here() {
        let here = Path::new("/work");
        let got = parse_task(
            &args(&["new", "--project", "repo", "--project", "/abs/r", "--project", "~/dev/x", "--agent", "agy",
                "--model", "m", "--effort", "high", "--mode", "plan", "--prompt", "Do it"]),
            here,
        );
        let want = NewTask {
            prompt: "Do it".into(),
            agent: Some(Agent::Antigravity),
            model: Some("m".into()),
            effort: Some("high".into()),
            mode: Some("plan".into()),
            projects: vec!["/work/repo".into(), "/abs/r".into(), "~/dev/x".into()],
        };
        assert_eq!(got, Ok(Some(want)));
    }

    #[test]
    fn task_new_shows_help_and_rejects_bad_arguments() {
        let here = Path::new("/work");
        assert_eq!(parse_task(&args(&["--help"]), here), Ok(None));
        assert_eq!(parse_task(&args(&["new", "--prompt", "x", "--help"]), here), Ok(None));
        for bad in [&["new"][..], &["new", "--prompt"], &["new", "--prompt", "x", "--agent", "gpt"],
            &["new", "--prompt", "x", "--bogus"], &["old", "--prompt", "x"], &[]]
        {
            assert!(parse_task(&args(bad), here).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn new_task_round_trips_over_control_socket_with_its_result_or_error() {
        let dir = std::env::temp_dir().join(format!("waddle-ctrl-newtask-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sock = dir.join("waddle.sock");
        let (tx, rx) = async_channel::unbounded();
        listen_at(sock.clone(), tx).unwrap();
        let task = NewTask { prompt: "Fix it".into(), projects: vec!["/r".into()], ..NewTask::default() };
        let created = Created { task: "/t/fix-it".into(), session: "s1".into() };
        let (sent, made) = (task.clone(), created.clone());
        let server = std::thread::spawn(move || {
            for result in [Ok(made), Err("no slug".to_string())] {
                match rx.recv_blocking().unwrap() {
                    Request::NewTask { task, reply } => {
                        assert_eq!(task, sent);
                        reply.send(result).unwrap();
                    }
                    _ => panic!("expected new task request"),
                }
            }
        });
        assert_eq!(send_new_task(&sock, &task), Ok(created));
        assert_eq!(send_new_task(&sock, &task), Err("no slug".into()));
        server.join().unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn task_meta_and_new_chat_round_trip_over_control_socket() {
        let dir = std::env::temp_dir().join(format!("waddle-ctrl-taskissue-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sock = dir.join("waddle.sock");
        let (tx, rx) = async_channel::unbounded();
        listen_at(sock.clone(), tx).unwrap();
        let chat = parse_chat(&args(&["new", "--place", "down", "--agent", "codex", "--model", "m", "--effort", "high",
            "--mode", "plan", "--prompt", "say hi"]))
        .unwrap()
        .unwrap();
        let want = NewChat {
            agent: Some(Agent::Codex),
            model: Some("m".into()),
            effort: Some("high".into()),
            mode: Some("plan".into()),
            prompt: Some("say hi".into()),
            down: true,
        };
        assert_eq!(chat, want);
        assert_eq!(parse_chat(&args(&["new"])), Ok(Some(NewChat::default())));
        assert_eq!(parse_chat(&args(&["--help"])), Ok(None));
        for bad in [&[][..], &["old"], &["new", "--place", "left"], &["new", "--prompt"], &["new", "--agent", "gpt"]] {
            assert!(parse_chat(&args(bad)).is_err(), "{bad:?}");
        }
        let opened = Opened { session: "s2".into(), address: "waddle-s2".into() };
        let made = opened.clone();
        let server = std::thread::spawn(move || {
            for (want, answer) in [
                ((TaskField::Issue, Some("COR-1")), Ok(PathBuf::from("/t/fix-it"))),
                ((TaskField::Issue, None), Err("not in a task".to_string())),
                ((TaskField::Title, Some("Boot from the network")), Ok(PathBuf::from("/t/fix-it"))),
            ] {
                let Request::TaskMeta { field, session, dir, value, reply } = rx.recv_blocking().unwrap() else {
                    panic!("expected task meta request");
                };
                assert_eq!((session.as_deref(), dir.as_path()), (Some("s1"), Path::new("/w")));
                assert_eq!((field, value.as_deref()), want);
                reply.send(answer).unwrap();
            }
            for answer in [Ok(made), Err("this chat is not in a task".to_string())] {
                let Request::NewChat { session, chat, reply } = rx.recv_blocking().unwrap() else {
                    panic!("expected new chat request");
                };
                assert_eq!((session.as_str(), chat), ("s1", want.clone()));
                reply.send(answer).unwrap();
            }
        });
        let send = |field, value| send_task_meta(&sock, field, Some("s1"), Path::new("/w"), value);
        assert_eq!(send(TaskField::Issue, Some("COR-1")), Ok("/t/fix-it".into()));
        assert_eq!(send(TaskField::Issue, None), Err("not in a task".into()));
        assert_eq!(send(TaskField::Title, Some("Boot from the network")), Ok("/t/fix-it".into()));
        assert_eq!(send_new_chat(&sock, "s1", &chat), Ok(opened));
        assert_eq!(send_new_chat(&sock, "s1", &chat), Err("this chat is not in a task".into()));
        server.join().unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn task_remove_parses_and_answers_before_the_caller_hangs_up() {
        let here = Path::new("/work");
        assert_eq!(parse_remove(&args(&["--trash-leftovers", "t"]), here), Ok(Some((Some("/work/t".into()), true))));
        assert_eq!(parse_remove(&args(&[]), here), Ok(Some((None, false))));
        assert_eq!(parse_remove(&args(&["--help"]), here), Ok(None));
        assert!(parse_remove(&args(&["a", "b"]), here).is_err());
        assert!(parse_remove(&args(&["--bogus"]), here).is_err());

        let dir = std::env::temp_dir().join(format!("waddle-ctrl-removetask-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sock = dir.join("waddle.sock");
        let (tx, rx) = async_channel::unbounded();
        listen_at(sock.clone(), tx).unwrap();
        let (answered_tx, answered_rx) = mpsc::channel();
        let server = std::thread::spawn(move || {
            for answer in [Err("dirty worktree".to_string()), Ok(PathBuf::from("/t/fix-it"))] {
                let Request::RemoveTask { task, session, trash_leftovers: false, reply } = rx.recv_blocking().unwrap() else {
                    panic!("expected remove task request");
                };
                assert_eq!((task, session.as_deref()), (None, Some("s1")));
                let ok = answer.is_ok();
                reply.result.send(answer).unwrap();
                // Sessions end only after this closes, which is after the caller has its answer.
                assert!(reply.closed.recv_blocking().is_err());
                if ok { assert!(answered_rx.try_recv().is_ok()) }
            }
        });
        assert_eq!(send_remove_task(&sock, None, Some("s1"), false), Err("dirty worktree".into()));
        let mut stream = UnixStream::connect(&sock).unwrap();
        writeln!(stream, r#"{{"op":"remove_task","task":null,"session":"s1"}}"#).unwrap();
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line).unwrap();
        assert_eq!(line.trim(), r#"{"task":"/t/fix-it"}"#);
        answered_tx.send(()).unwrap();
        drop(stream);
        server.join().unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }
}
