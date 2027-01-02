//! Tasks, bots, and sessions on other machines: the machines hc reaches (`hc machine`), each
//! running hc and Waddle's own binary as `waddle` on hc's `PATH` there (ADR-0003).
//!
//! A path on another machine is written `<machine>:<path>` (`eevee:/home/agent/.waddle/tasks/x`)
//! wherever Waddle keys by folder: a session's `cwd` and `task`, a tab's task, the sidebar's
//! tasks, a terminal's `cwd`. A path on this machine is absolute, so it never reads as one.
//! `split` takes it apart where Waddle calls hc.
//!
//! Waddle asks a machine's `waddle remote …` (see `serve`) for what it reads from disk here:
//! its home, state, task, and bot folders, local sessions, installed agents, making and removing
//! tasks and bots, applying session metadata patches, and its tasks' merge requests.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use waddle_protocol::model::{BotInfo, ProjectInfo, Session, SessionOption};
use waddle_protocol::review::{RepoSnapshot, ReviewDiff};
use serde::{Deserialize, Serialize};

use crate::agent::Agent;
use crate::forge::RepoStatus;
use crate::{bots, control, forge, hc, projects, store};

/// `path` on `machine`, as Waddle keys it.
pub fn place(machine: &str, path: &Path) -> PathBuf {
    PathBuf::from(format!("{machine}:{}", path.display()))
}

/// The machine a path is on (none for this one) and the path there.
pub fn split(path: &Path) -> (Option<&str>, &Path) {
    let text = path.to_str().unwrap_or_default();
    match text.split_once(':') {
        Some((machine, rest)) if !machine.is_empty() && !machine.contains('/') && rest.starts_with('/') =>
            (Some(machine), Path::new(rest)),
        _ => (None, path),
    }
}

/// What `waddle remote tasks` reports: the machine's state folder (where its bridges write
/// transcripts, see `store`), its home and bots folders, its task folders with their repos' names
/// (see `forge::repos`), the checkouts they link to (see `projects::links`), the agents installed
/// on its `PATH`, its bots, and its own started/bot sessions.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Listing {
    pub state: PathBuf,
    #[serde(default)]
    pub home: Option<PathBuf>,
    #[serde(default)]
    pub bots_dir: Option<PathBuf>,
    pub tasks: Vec<(PathBuf, Vec<String>)>,
    pub links: Vec<(PathBuf, PathBuf)>,
    #[serde(default)]
    pub agents: Option<Vec<Agent>>,
    #[serde(default)]
    pub bots: Vec<BotInfo>,
    #[serde(default)]
    pub sessions: Option<Vec<Session>>,
    #[serde(default)]
    pub projects: Vec<ProjectInfo>,
    /// See `store::claude_models`.
    #[serde(default)]
    pub claude_models: Vec<(String, String)>,
}

impl Listing {
    /// The same listing with every path as Waddle keys it on `machine`.
    fn on(self, machine: &str) -> Listing {
        Listing {
            state: place(machine, &self.state),
            home: self.home,
            bots_dir: self.bots_dir.map(|d| place(machine, &d)),
            tasks: self.tasks.into_iter().map(|(t, repos)| (place(machine, &t), repos)).collect(),
            links: self.links.into_iter().map(|(real, link)| (place(machine, &real), place(machine, &link))).collect(),
            agents: self.agents,
            bots: self
                .bots
                .into_iter()
                .map(|mut b| {
                    b.machine = Some(machine.to_string());
                    b
                })
                .collect(),
            sessions: self.sessions.map(|list| {
                list.into_iter()
                    .filter(|s| is_local_session(s) && (!s.title.is_empty() || s.bot.is_some()))
                    .map(|s| place_session(machine, s))
                    .collect()
            }),
            projects: self.projects,
            claude_models: self.claude_models,
        }
    }
}

fn is_local_session(s: &Session) -> bool {
    s.machine().is_none() && s.task.as_deref().is_none_or(|t| split(t).0.is_none())
}

/// Rewrites a machine-local session so its paths and `seen` address carry `machine`.
fn place_session(machine: &str, mut s: Session) -> Session {
    s.cwd = place(machine, &s.cwd);
    s.task = s.task.map(|t| place(machine, &t));
    s.seen = s.seen.map(|(addr, turn)| {
        let addr = if addr.contains('/') { addr } else { format!("{machine}/{addr}") };
        (addr, turn)
    });
    s
}

/// Rewrites a `<machine>:` session back to paths and `seen` address local to `machine`.
fn unplace_session(machine: &str, mut s: Session) -> Session {
    s.cwd = split(&s.cwd).1.to_path_buf();
    s.task = s.task.map(|t| split(&t).1.to_path_buf());
    s.seen = s.seen.map(|(addr, turn)| (strip_machine_addr(machine, &addr), turn));
    s
}

fn strip_machine_addr(machine: &str, addr: &str) -> String {
    addr.strip_prefix(machine)
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or(addr)
        .to_string()
}

/// A session metadata mutation routed to the machine that owns the session.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SessionPatch {
    Upsert {
        session: Session,
    },
    SetTitle {
        id: String,
        title: String,
        titled: bool,
        #[serde(default)]
        only_if_untitled: bool,
    },
    SetArchived {
        id: String,
        archived: bool,
    },
    SetOption {
        id: String,
        option: SessionOption,
        value: Option<String>,
    },
    SetSeen {
        id: String,
        seen: (String, u64),
    },
}

impl SessionPatch {
    pub fn upsert(machine: &str, session: &Session) -> Self {
        Self::Upsert { session: unplace_session(machine, session.clone()) }
    }

    pub fn set_seen(machine: &str, id: String, seen: (String, u64)) -> Self {
        Self::SetSeen { id, seen: (strip_machine_addr(machine, &seen.0), seen.1) }
    }

    /// Applies this patch to a machine's local session list; returns whether anything changed.
    pub fn apply(&self, sessions: &mut Vec<Session>) -> bool {
        match self {
            Self::Upsert { session } => {
                if !is_local_session(session) {
                    return false;
                }
                if let Some(existing) = sessions.iter_mut().find(|s| s.id == session.id) {
                    if !is_local_session(existing) || *existing == *session {
                        false
                    } else {
                        *existing = session.clone();
                        true
                    }
                } else {
                    if session.bot.is_some()
                        && !session.archived
                        && sessions.iter().any(|s| is_local_session(s) && s.bot == session.bot && !s.archived)
                    {
                        return false;
                    }
                    sessions.push(session.clone());
                    true
                }
            }
            Self::SetTitle { id, title, titled, only_if_untitled } => {
                let Some(s) = sessions.iter_mut().find(|s| s.id == *id && is_local_session(s)) else {
                    return false;
                };
                if *only_if_untitled && s.titled && !s.title.is_empty() {
                    return false;
                }
                if s.title == *title && s.titled == *titled {
                    return false;
                }
                s.title = title.clone();
                s.titled = *titled;
                true
            }
            Self::SetArchived { id, archived } => {
                let Some(s) = sessions.iter_mut().find(|s| s.id == *id && is_local_session(s)) else {
                    return false;
                };
                if s.archived == *archived {
                    return false;
                }
                s.archived = *archived;
                true
            }
            Self::SetOption { id, option, value } => {
                let Some(s) = sessions.iter_mut().find(|s| s.id == *id && is_local_session(s)) else {
                    return false;
                };
                match option {
                    SessionOption::Model => {
                        if s.model == *value { return false }
                        s.model = value.clone();
                    }
                    SessionOption::Effort => {
                        if s.effort == *value { return false }
                        s.effort = value.clone();
                    }
                    SessionOption::Mode => {
                        let normalized = s.agent.normalize_mode(value.as_deref());
                        if s.mode == normalized { return false }
                        s.mode = normalized;
                    }
                }
                true
            }
            Self::SetSeen { id, seen } => {
                let Some(s) = sessions.iter_mut().find(|s| s.id == *id && is_local_session(s)) else {
                    return false;
                };
                if s.seen.as_ref().is_some_and(|(a, t)| a == &seen.0 && *t >= seen.1) {
                    return false;
                }
                s.seen = Some(seen.clone());
                true
            }
        }
    }
}

/// The machine's listing (see `Listing`), its paths as Waddle keys them.
pub fn listing(machine: &str) -> Result<Listing, String> {
    let out = remote(machine, &["tasks"], 30)?;
    serde_json::from_str::<Listing>(&out).map(|l| l.on(machine)).map_err(|e| format!("{machine}: {e}"))
}

/// Makes the task folder `slug` on the machine, writes any context `projects`, and returns it.
pub fn create_task(machine: &str, slug: &str, projects: &[String]) -> Result<PathBuf, String> {
    let mut args = vec!["new-task", slug];
    args.extend(projects.iter().map(String::as_str));
    let out = remote(machine, &args, 30)?;
    Ok(place(machine, Path::new(out.trim())))
}

/// What removing a task would leave in its folder (see `projects::leftovers`). Tasks on other
/// machines are not checked: removing one that holds more fails with what it still holds.
pub fn leftovers(task: &Path) -> Vec<String> {
    match split(task) {
        (Some(_), _) => Vec::new(),
        (None, _) => projects::leftovers(task),
    }
}

/// Removes a task on its machine (see `projects::remove_task`); `trash_leftovers` applies to this
/// machine's tasks only (see `leftovers`).
pub fn remove_task(task: &Path, trash_leftovers: bool) -> Result<(), String> {
    let (Some(machine), path) = split(task) else { return projects::remove_task(task, trash_leftovers) };
    remote(machine, &["remove-task", &path.to_string_lossy()], 600).map(|_| ())
}

/// Creates a bot folder on `machine` and returns it keyed by `machine`.
pub fn create_bot(machine: &str, name: &str, agent: Agent) -> Result<PathBuf, String> {
    let out = remote(machine, &["new-bot", name, agent.id()], 30)?;
    Ok(place(machine, Path::new(out.trim())))
}

/// Removes a bot on `machine` (this one when `None`).
pub fn remove_bot(machine: Option<&str>, name: &str) -> Result<(), String> {
    let Some(machine) = machine else { return bots::remove(name) };
    remote(machine, &["remove-bot", name], 30).map(|_| ())
}

/// The merge requests of a task's repos, looked up on its machine. When that fails, each of the
/// repos `names` (its machine's listing) is unknown.
pub fn reviews(task: &Path, names: &[String]) -> Vec<RepoStatus> {
    let (Some(machine), path) = split(task) else { return forge::statuses(task) };
    let out = remote(machine, &["reviews", &path.to_string_lossy()], 600);
    out.ok().and_then(|o| serde_json::from_str(&o).ok()).unwrap_or_else(|| names.iter()
        .map(|repo| RepoStatus { repo: repo.clone(), path: None, branch: None, review: forge::Review::Unknown, main: false, on_default: false, git: None }).collect())
}

/// Routes a session metadata patch to `machine`.
pub fn patch_session(machine: &str, patch: &SessionPatch) -> Result<(), String> {
    let json = serde_json::to_string(patch).map_err(|e| e.to_string())?;
    remote(machine, &["session", &json], 30).map(|_| ())
}

/// Routes a `sudo` approval decision to `machine`'s running `waddle serve`.
pub fn answer_sudo(machine: &str, id: &str, allow: bool) -> Result<(), String> {
    let decision = if allow { "allow" } else { "deny" };
    remote(machine, &["sudo-answer", id, decision], 15).map(|_| ())
}

/// Request handled by `waddle remote transcript <json>`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum TranscriptReq {
    /// Reads the tail (from offset 0) or newly appended complete lines after byte `offset`.
    Read {
        path: PathBuf,
        offset: u64,
        #[serde(default)]
        cut: Option<u64>,
        #[serde(default)]
        carried: Vec<String>,
    },
    /// Reads one ~2 MiB page of whole lines ending at byte `before`.
    History {
        path: PathBuf,
        before: u64,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct HistoryPage {
    start: u64,
    data: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RemoteTranscriptError {
    /// The remote `waddle` binary predates `waddle remote transcript`.
    Unsupported,
    /// Any other failure (`hc`, I/O, JSON).
    Failed(String),
}

fn classify_transcript_err(err: String) -> RemoteTranscriptError {
    if err.contains("usage: waddle remote") {
        RemoteTranscriptError::Unsupported
    } else {
        RemoteTranscriptError::Failed(err)
    }
}

/// Reads the tail (from byte 0) or newly appended bytes of a transcript on `machine`.
pub fn transcript_read(
    machine: &str,
    path: &Path,
    offset: u64,
    cut: Option<u64>,
    carried: Vec<String>,
) -> Result<Option<crate::server::transcripts::Chunk>, RemoteTranscriptError> {
    let req = TranscriptReq::Read { path: path.to_path_buf(), offset, cut, carried };
    let json = serde_json::to_string(&req).map_err(|e| RemoteTranscriptError::Failed(e.to_string()))?;
    let out = remote(machine, &["transcript", &json], 30).map_err(classify_transcript_err)?;
    serde_json::from_str(&out).map_err(|e| RemoteTranscriptError::Failed(format!("{machine}: {e}")))
}

/// Reads the ~2 MiB page of whole lines ending at byte `before` on `machine`.
pub fn transcript_history(
    machine: &str,
    path: &Path,
    before: u64,
) -> Result<Option<(u64, String)>, RemoteTranscriptError> {
    let req = TranscriptReq::History { path: path.to_path_buf(), before };
    let json = serde_json::to_string(&req).map_err(|e| RemoteTranscriptError::Failed(e.to_string()))?;
    let out = remote(machine, &["transcript", &json], 30).map_err(classify_transcript_err)?;
    let page: Option<HistoryPage> =
        serde_json::from_str(&out).map_err(|e| RemoteTranscriptError::Failed(format!("{machine}: {e}")))?;
    Ok(page.map(|p| (p.start, p.data)))
}

/// The text file `path`, here or on its machine.
pub fn read(path: &Path) -> Result<String, String> {
    match split(path) {
        (Some(machine), path) => hc::read_lines(machine, path, 0),
        (None, _) => std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display())),
    }
}

/// Writes the file `path`, here or on its machine, making missing folders.
pub fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    match split(path) {
        (Some(machine), path) => hc::write_file(machine, path, bytes),
        (None, _) => {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            }
            std::fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
        }
    }
}

/// `waddle remote <args>` on `machine`, ended after `timeout` seconds.
fn remote(machine: &str, args: &[&str], timeout: u32) -> Result<String, String> {
    let mut argv = vec!["waddle", "remote"];
    argv.extend(args);
    hc::exec(machine, &argv, timeout).map_err(|e| format!("{machine}: {e}"))
}

#[derive(Serialize, Deserialize)]
pub struct ReviewDiffReq {
    pub session: String,
    pub repos: Vec<RepoSnapshot>,
}

impl ReviewDiffReq {
    fn load(&self) -> ReviewDiff {
        crate::snapshot::load_diff(&crate::snapshot::store_dir(&self.session), &self.repos)
    }
}

/// Loads unified diffs for git snapshot ranges on `machine` (or locally when `machine` is None).
pub fn review_diff(machine: Option<&str>, req: &ReviewDiffReq) -> Result<ReviewDiff, String> {
    let json = serde_json::to_string(req).map_err(|e| e.to_string())?;
    let out = match machine {
        Some(m) => remote(m, &["diff", &json], 30)?,
        None => local(&["diff", &json], Duration::from_secs(30))?,
    };
    serde_json::from_str(&out).map_err(|e| e.to_string())
}

/// `waddle remote` on this machine, killed after `timeout` with the git it runs.
fn local(args: &[&str], timeout: Duration) -> Result<String, String> {
    let exe = hc::own_exe().map_err(|e| e.to_string())?;
    let child = Command::new(exe).arg("remote").args(args).process_group(0).stdout(Stdio::piped())
        .spawn().map_err(|e| e.to_string())?;
    let group = child.id() as i32;
    let (done, wait) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        if wait.recv_timeout(timeout) == Err(RecvTimeoutError::Timeout) {
            unsafe { libc::kill(-group, libc::SIGKILL) };
        }
    });
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    drop(done);
    if !out.status.success() { return Err(format!("waddle remote: {}", out.status)) }
    String::from_utf8(out.stdout).map_err(|e| e.to_string())
}

#[derive(Serialize, Deserialize)]
pub struct ReviewLinesReq {
    pub session: String,
    pub path: String,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub after_tree: Option<String>,
    #[serde(default)]
    pub repo_rel: Option<String>,
    pub start_line: usize,
    pub end_line: usize,
}

impl ReviewLinesReq {
    fn read(&self) -> Vec<String> {
        crate::snapshot::read_lines(
            &crate::snapshot::store_dir(&self.session),
            &self.path,
            self.repo.as_deref(),
            self.after_tree.as_deref(),
            self.repo_rel.as_deref(),
            self.start_line,
            self.end_line,
        )
    }
}

/// Reads 1-based inclusive `[start_line, end_line]` lines on `machine` (or locally).
pub fn review_lines(machine: Option<&str>, req: &ReviewLinesReq) -> Vec<String> {
    match machine {
        None => req.read(),
        Some(m) => {
            let Ok(json) = serde_json::to_string(req) else { return vec![] };
            let Ok(out) = remote(m, &["review-lines", &json], 15) else { return vec![] };
            serde_json::from_str(&out).unwrap_or_default()
        }
    }
}

const USAGE: &str = "usage: waddle remote tasks | new-task <slug> [project...] | remove-task <folder> | reviews <folder> | new-bot <name> [agent] | remove-bot <name> | session <json> | sudo-answer <id> allow|deny | transcript <json> | diff <json> | review-lines <json>";

/// `waddle remote …`, run by another machine's Waddle through `hc exec`: prints JSON (a path for
/// `new-task` / `new-bot`) and exits 0, or prints why to stderr and exits 1.
pub fn serve(args: &[String]) -> i32 {
    // No argument is an option: a slug, name or project path starting with `-` is a typo for one.
    if let Some(flag) = args.iter().find(|a| a.starts_with('-')) {
        if flag == "-h" || flag == "--help" {
            println!("{USAGE}");
            return 0;
        }
        eprintln!("unknown option {flag}\n{USAGE}");
        return 2;
    }
    let arg = |i: usize| args.get(i).map(String::as_str);
    let out = match (arg(0), arg(1), arg(2)) {
        (Some("tasks"), None, None) => {
            let folders = projects::task_folders();
            let tasks = folders.iter().map(|f| (f.clone(), forge::repo_names(f))).collect();
            let sessions = store::load()
                .into_iter()
                .filter(|s| is_local_session(s) && (!s.title.is_empty() || s.bot.is_some()))
                .collect();
            let listing = Listing {
                state: store::state_dir(),
                home: Some(store::home()),
                bots_dir: Some(bots::dir()),
                links: projects::links(&folders),
                tasks,
                agents: Some(crate::agent::installed()),
                bots: bots::list_info(),
                sessions: Some(sessions),
                projects: projects::scan_projects(),
                claude_models: store::claude_models(),
            };
            Ok(serde_json::to_string(&listing).unwrap())
        }
        (Some("new-task"), Some(slug), _) => projects::create_task(slug).and_then(|dir| {
            if let Err(e) = projects::write_projects(&dir, &args[2..]) {
                let _ = std::fs::remove_dir(&dir);
                return Err(e);
            }
            Ok(dir.display().to_string())
        }),
        (Some("remove-task"), Some(task), None) => projects::remove_task(Path::new(task), false).map(|_| String::new()),
        (Some("reviews"), Some(task), None) => Ok(serde_json::to_string(&forge::statuses(Path::new(task))).unwrap()),
        (Some("new-bot"), Some(name), agent_arg) if args.len() <= 3 => match agent_arg {
            None => bots::create(name, Agent::Claude).map(|dir| dir.display().to_string()),
            Some(a) => match Agent::parse(a) {
                Some(agent) => bots::create(name, agent).map(|dir| dir.display().to_string()),
                None => Err(format!("unknown agent {a}")),
            },
        },
        (Some("remove-bot"), Some(name), None) => bots::remove(name).map(|_| String::new()),
        (Some("session"), Some(raw), None) => serde_json::from_str::<SessionPatch>(raw)
            .map_err(|e| format!("invalid session patch: {e}"))
            .map(|patch| {
                if !control::send_session_patch(&patch) {
                    store::update_sessions(|sessions| patch.apply(sessions));
                }
                String::new()
            }),
        (Some("sudo-answer"), Some(id), Some(decision @ ("allow" | "deny"))) if args.len() == 3 => {
            if control::send_sudo_answer(id, decision == "allow") {
                Ok(String::new())
            } else {
                Err("no running waddle serve answered".into())
            }
        }
        (Some("transcript"), Some(raw), None) => serde_json::from_str::<TranscriptReq>(raw)
            .map_err(|e| format!("invalid transcript request: {e}"))
            .and_then(|req| match req {
                TranscriptReq::Read { path, offset, cut, carried } => {
                    let mut carried_set = carried.into_iter().collect();
                    let mut carry = None;
                    let chunk = crate::server::transcripts::read_chunk(&path, offset, cut, &mut carried_set, &mut carry);
                    serde_json::to_string(&chunk).map_err(|e| e.to_string())
                }
                TranscriptReq::History { path, before } => {
                    let page = crate::server::transcripts::history(&path, before)
                        .map(|(start, data)| HistoryPage { start, data });
                    serde_json::to_string(&page).map_err(|e| e.to_string())
                }
            }),
        (Some("diff"), Some(raw), None) => serde_json::from_str::<ReviewDiffReq>(raw)
            .map_err(|e| format!("invalid diff request: {e}"))
            .and_then(|req| serde_json::to_string(&req.load()).map_err(|e| e.to_string())),
        (Some("review-lines"), Some(raw), None) => serde_json::from_str::<ReviewLinesReq>(raw)
            .map_err(|e| format!("invalid review-lines request: {e}"))
            .and_then(|req| serde_json::to_string(&req.read()).map_err(|e| e.to_string())),
        _ => Err(USAGE.to_string()),
    };
    match out {
        Ok(text) => { println!("{text}"); 0 }
        Err(e) => { eprintln!("{e}"); 1 }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[test]
    fn remote_answers_help_and_refuses_options_before_touching_anything() {
        let args = |items: &[&str]| items.iter().map(|i| (*i).to_string()).collect::<Vec<_>>();
        assert_eq!(super::serve(&args(&["new-task", "--help"])), 0);
        assert_eq!(super::serve(&args(&["-h"])), 0);
        assert_eq!(super::serve(&args(&["new-task", "--force"])), 2);
        assert_eq!(super::serve(&args(&["remove-bot", "-x"])), 2);
        assert_eq!(super::serve(&args(&["sudo-answer", "id1", "maybe"])), 1);
    }

    #[test]
    fn a_place_on_a_machine_splits_back_and_a_local_path_stays() {
        let on = super::place("eevee", Path::new("/home/agent/.waddle/tasks/x"));
        assert_eq!(on.to_str(), Some("eevee:/home/agent/.waddle/tasks/x"));
        assert_eq!(super::split(&on), (Some("eevee"), Path::new("/home/agent/.waddle/tasks/x")));
        assert!(on.join("repo").starts_with(&on));
        assert_eq!(super::split(Path::new("/home/a:b/c")), (None, Path::new("/home/a:b/c")));
    }

    #[test]
    fn listing_preserves_agents_bots_sessions_and_defaults_legacy_fields() {
        use crate::agent::Agent;

        let full: super::Listing = serde_json::from_str(
            r#"{"state":"/s","home":"/h","bots_dir":"/c/bots","tasks":[["/t",[]]],"links":[],"agents":["claude","codex"],"bots":[{"name":"helper","agent":"codex"}],"sessions":[{"id":"s1","title":"Fix bug","titled":true,"cwd":"/t/a","task":"/t/a","seen":["t4",2],"created_ms":1},{"id":"draft","title":"","cwd":"/t/a","task":"/t/a","created_ms":2},{"id":"other","title":"Foreign","cwd":"peer:/t/b","task":"peer:/t/b","created_ms":3},{"id":"b1","title":"helper","cwd":"/c/bots/helper","bot":"helper","created_ms":4}]}"#,
        )
        .unwrap();
        let placed = full.on("box");
        assert_eq!(placed.home.as_deref(), Some(Path::new("/h")));
        assert_eq!(placed.bots_dir.as_deref(), Some(Path::new("box:/c/bots")));
        assert_eq!(placed.agents, Some(vec![Agent::Claude, Agent::Codex]));
        assert_eq!(placed.bots.len(), 1);
        assert_eq!(placed.bots[0].name, "helper");
        assert_eq!(placed.bots[0].agent, Agent::Codex);
        assert_eq!(placed.bots[0].machine.as_deref(), Some("box"));
        let sessions = placed.sessions.as_ref().unwrap();
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].id, "s1");
        assert_eq!(sessions[0].cwd, Path::new("box:/t/a"));
        assert_eq!(sessions[0].task.as_deref(), Some(Path::new("box:/t/a")));
        assert_eq!(sessions[0].seen, Some(("box/t4".into(), 2)));
        assert_eq!(sessions[1].id, "b1");
        assert_eq!(sessions[1].cwd, Path::new("box:/c/bots/helper"));
        assert_eq!(sessions[1].bot.as_deref(), Some("helper"));

        let empty_agents: super::Listing =
            serde_json::from_str(r#"{"state":"/s","tasks":[],"links":[],"agents":[]}"#).unwrap();
        assert_eq!(empty_agents.on("box").agents, Some(vec![]));

        let legacy: super::Listing =
            serde_json::from_str(r#"{"state":"/s","tasks":[],"links":[]}"#).unwrap();
        let placed_legacy = legacy.on("box");
        assert_eq!(placed_legacy.agents, None);
        assert_eq!(placed_legacy.home, None);
        assert_eq!(placed_legacy.bots_dir, None);
        assert!(placed_legacy.bots.is_empty());
        assert_eq!(placed_legacy.sessions, None);
    }

    #[test]
    fn session_patch_applies_mutations_and_guards_races() {
        use waddle_protocol::model::{Session, SessionOption};

        let remote_session = Session {
            id: "s1".into(),
            title: "First".into(),
            cwd: Path::new("box:/t/a").into(),
            task: Some(Path::new("box:/t/a").into()),
            seen: Some(("box/t1".into(), 1)),
            agent: crate::agent::Agent::Claude,
            ..Default::default()
        };
        let mut sessions = vec![];
        let upsert = super::SessionPatch::upsert("box", &remote_session);
        assert!(upsert.apply(&mut sessions));
        assert!(!upsert.apply(&mut sessions));
        assert_eq!(sessions[0].cwd, Path::new("/t/a"));
        assert_eq!(sessions[0].task.as_deref(), Some(Path::new("/t/a")));
        assert_eq!(sessions[0].seen, Some(("t1".into(), 1)));

        // Non-local session upserts are ignored.
        assert!(!super::SessionPatch::Upsert { session: remote_session }.apply(&mut sessions));

        // only_if_untitled sets title once, then ignores competing auto-titles.
        assert!(super::SessionPatch::SetTitle {
            id: "s1".into(),
            title: "Auto A".into(),
            titled: true,
            only_if_untitled: true,
        }.apply(&mut sessions));
        assert!(!super::SessionPatch::SetTitle {
            id: "s1".into(),
            title: "Auto B".into(),
            titled: true,
            only_if_untitled: true,
        }.apply(&mut sessions));
        assert_eq!(sessions[0].title, "Auto A");
        // Forced title update (agent-reported) replaces it.
        assert!(super::SessionPatch::SetTitle {
            id: "s1".into(),
            title: "Agent Title".into(),
            titled: true,
            only_if_untitled: false,
        }.apply(&mut sessions));
        assert_eq!(sessions[0].title, "Agent Title");

        // Options and archive.
        assert!(super::SessionPatch::SetOption {
            id: "s1".into(),
            option: SessionOption::Model,
            value: Some("opus".into()),
        }.apply(&mut sessions));
        assert_eq!(sessions[0].model.as_deref(), Some("opus"));
        assert!(super::SessionPatch::SetArchived { id: "s1".into(), archived: true }.apply(&mut sessions));
        assert!(sessions[0].archived);

        // Seen strips machine prefix and never regresses turn on the same terminal.
        assert!(!super::SessionPatch::set_seen("box", "s1".into(), ("box/t1".into(), 1)).apply(&mut sessions));
        assert!(super::SessionPatch::set_seen("box", "s1".into(), ("box/t1".into(), 3)).apply(&mut sessions));
        assert_eq!(sessions[0].seen, Some(("t1".into(), 3)));
        assert!(!super::SessionPatch::set_seen("box", "s1".into(), ("box/t1".into(), 2)).apply(&mut sessions));

        // Duplicate active bot session upserts with a different UUID are ignored.
        let bot_a = Session {
            id: "b1".into(),
            title: "pat".into(),
            cwd: Path::new("/c/bots/pat").into(),
            bot: Some("pat".into()),
            ..Default::default()
        };
        let bot_b = Session { id: "b2".into(), ..bot_a.clone() };
        assert!(super::SessionPatch::Upsert { session: bot_a }.apply(&mut sessions));
        assert!(!super::SessionPatch::Upsert { session: bot_b }.apply(&mut sessions));
        // The owner renames a bot's chat too.
        assert!(super::SessionPatch::SetTitle { id: "b1".into(), title: "Inbox".into(), titled: true, only_if_untitled: false }
            .apply(&mut sessions));
        assert_eq!(sessions.iter().find(|s| s.id == "b1").unwrap().title, "Inbox");
    }

    #[test]
    fn remote_transcript_handles_read_history_and_unsupported_errors() {
        let dir = std::env::temp_dir().join(format!("waddle-machine-transcript-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.jsonl");
        std::fs::write(&path, "{\"a\":1}\n{\"b\":2}\n").unwrap();

        let read_req = serde_json::to_string(&super::TranscriptReq::Read {
            path: path.clone(),
            offset: 0,
            cut: None,
            carried: vec![],
        })
        .unwrap();
        let hist_req = serde_json::to_string(&super::TranscriptReq::History {
            path: path.clone(),
            before: 16,
        })
        .unwrap();
        assert_eq!(super::serve(&["transcript".into(), read_req]), 0);
        assert_eq!(super::serve(&["transcript".into(), hist_req]), 0);
        assert_eq!(
            super::classify_transcript_err("box: usage: waddle remote tasks | ...".into()),
            super::RemoteTranscriptError::Unsupported
        );
        assert!(matches!(
            super::classify_transcript_err("box: ssh timeout".into()),
            super::RemoteTranscriptError::Failed(_)
        ));
        std::fs::remove_dir_all(&dir).ok();
    }
}
