//! Authoritative Waddle server state: owns sessions, synced layout, hc terminals, tasks, bots,
//! merge-request reviews, probes, transcripts, and server-side ghostty-vt terminals.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use waddle_protocol::agent::Agent;
use waddle_protocol::chat::image_message;
use waddle_protocol::layout::{Content, Dir, Layout};
use waddle_protocol::model::{
    AgentUpdateInfo, AgentUpdateState, Automation, BotInfo, Closing, MachineStatus, PendingTask, ProbesSnapshot,
    ProjectInfo, RepoStatus, Session, SessionOption, SessionView, SharedSettings, Split, Status, SudoRequest,
    TaskInfo, TerminalInfo, TimerState, notify_event,
};
use waddle_protocol::wire::{ClientMsg, LayoutOp, ServerMsg, Snapshot};
use serde_json::Value;
use tokio::sync::{Mutex, mpsc, oneshot};

use crate::push::PushHub;
use crate::server::terminals::{ClientId, ClientSink, TerminalHub};
use crate::server::transcripts::{TranscriptHub, read_background_tail, transcript_path};
use crate::control::TaskField;
use crate::{automations, bots, bridge, control, forge, hc, layout, links, machine, planner, probes, projects, schedules, store, timer, titles, todos};
use waddle_protocol::todo::{LinkState, Todo};

mod auto_runs;

pub type SharedState = Arc<Mutex<ServerState>>;

/// Who asked to remove a task: a window, `waddle task remove`, or the cleanup of task
/// automation `name`'s run `at`.
enum Remover {
    Client(ClientId),
    Control(control::Removal),
    Automation { name: String, at: i64 },
}

impl Remover {
    fn fail(self, st: &mut ServerState, message: String) {
        match self {
            Remover::Client(_) => st.broadcast(ServerMsg::Error { message }),
            Remover::Control(r) => {
                let _ = r.result.send(Err(message));
            }
            Remover::Automation { name, at } => st.note_run(&name, at, message),
        }
    }
}

struct PendingSudo {
    info: SudoRequest,
    reply: oneshot::Sender<bool>,
}

pub struct ServerState {
    next_client: ClientId,
    clients: HashMap<ClientId, ClientSink>,
    /// Active session currently viewed in each connected client's focused window.
    viewing: HashMap<ClientId, Option<String>>,
    push: PushHub,
    sessions: Vec<Session>,
    /// Pending remote session patches sent in FIFO order by the background writer.
    remote_patch_tx: mpsc::UnboundedSender<(String, String, machine::SessionPatch)>,
    /// In-flight remote session patch counts per session id (guards against stale poll overwrites).
    pending_remote_ops: HashMap<String, usize>,
    /// Last start/completion time of a remote session patch per session id.
    remote_dirty_at: HashMap<String, Instant>,
    /// Remote sessions whose initial `Upsert` failed and should be retried on the next listing.
    needs_upsert: HashSet<String>,
    /// Sessions currently running background auto-title generation.
    naming: HashSet<String>,
    /// All terminals from the last `hc ls --all --json` (with linked cwds normalized).
    all_terminals: Vec<TerminalInfo>,
    /// Matched session_id -> TerminalInfo (live wins over finished).
    session_terms: HashMap<String, TerminalInfo>,
    /// Live terminals that are not sessions.
    others: Vec<TerminalInfo>,
    /// Finished terminals (for agent split exit codes).
    finished: Vec<TerminalInfo>,
    listed: bool,
    starting: HashMap<String, Instant>,
    last_status: HashMap<String, Status>,
    /// The terminal and turn each session was last seen done in (see `name_chats`).
    done_turns: HashMap<String, (String, u64)>,
    /// Agent splits a `waddle split --name` is ending to show its new terminal in their pane:
    /// their panes stay open when they end (see `place_split`).
    replacing: HashSet<String>,
    layout: Layout,
    layout_rev: u64,
    /// A split's empty pane: the folder it starts in, and the transcript of the local Claude chat
    /// it was split from, whose folder now a shell there starts in (see `bridge::claude_cwd`).
    split_from: HashMap<u64, (PathBuf, Option<PathBuf>)>,
    folders: Vec<PathBuf>,
    links: Vec<(PathBuf, PathBuf)>,
    projects: Vec<ProjectInfo>,
    listings: HashMap<String, Result<machine::Listing, String>>,
    reviews: HashMap<PathBuf, Vec<RepoStatus>>,
    looking: HashSet<PathBuf>,
    bots: Vec<BotInfo>,
    bot_conflicts: HashSet<(String, String)>,
    creating_bots: HashSet<String>,
    pending: Vec<PendingTask>,
    next_pending: u64,
    probes: ProbesSnapshot,
    settings: SharedSettings,
    /// What the Todos pane shows (see `shown_todos`).
    todos: Vec<Todo>,
    link_states: HashMap<String, LinkState>,
    /// See `store::claude_models`.
    claude_models: Vec<(String, String)>,
    /// See `links::teams`.
    issue_teams: Vec<String>,
    linear_url_key: Option<String>,
    /// Bots' scheduled prompts.
    automations: Vec<Automation>,
    /// Wakes the schedules loop to read the files again now, after a save.
    schedules_saved: Arc<tokio::sync::Notify>,
    /// Task automations, with their runs (see `auto_runs`).
    task_automations: Vec<Automation>,
    /// Wakes the task automations loop now, after a save or a run started.
    automations_saved: Arc<tokio::sync::Notify>,
    /// The task automation and run time of each task a run made.
    auto_tasks: HashMap<PathBuf, (String, i64)>,
    /// Run tasks being made, which have no chat yet.
    auto_making: HashSet<PathBuf>,
    /// Locked before the state, never while holding it.
    tracker: Arc<Mutex<timer::Tracker>>,
    /// None while not paired (see `timer`).
    timer: Option<TimerState>,
    timer_pairing: bool,
    /// Installed local agent CLI versions and latest update runs.
    agent_updates: Vec<AgentUpdateInfo>,
    /// In-flight local `sudo` approval requests (in memory only; server restart fails closed).
    pending_sudo: Vec<PendingSudo>,
    /// In-flight `sudo` approval requests mirrored from peer machines via `waddle-sudo` hc docs.
    remote_sudo: HashMap<String, Vec<SudoRequest>>,
    /// Serializes publishes of local `pending_sudo` to this machine's `waddle-sudo` hc doc.
    sudo_pub_tx: mpsc::UnboundedSender<Vec<SudoRequest>>,
    _dirty: Arc<AtomicBool>,
    transcripts: TranscriptHub,
    term_hub: TerminalHub,
    rt: tokio::runtime::Handle,
}

impl ServerState {
    pub fn new(rt: tokio::runtime::Handle, push: PushHub) -> SharedState {
        let dirty = Arc::new(AtomicBool::new(true));
        let raw_settings = store::settings();
        let last_projects = projects_per_machine(&raw_settings["last_projects"]);
        let recent_projects = projects_per_machine(&raw_settings["recent_projects"]);
        let settings = SharedSettings {
            agent: crate::agent::preferred(),
            mode: raw_settings["mode"]
                .as_str()
                .map(str::trim)
                .filter(|m| !m.is_empty() && *m != "default")
                .map(String::from),
            notifications: raw_settings["notifications"].as_bool() != Some(false),
            last_projects,
            recent_projects,
            agent_cli: raw_settings["agent_cli"].as_bool() == Some(true),
            auto_resume: raw_settings["auto_resume"].as_bool() != Some(false),
            terminal_right_click_to_pane: raw_settings["terminal_right_click_to_pane"].as_bool() == Some(true),
            project_roots: strings(&raw_settings["project_roots"]),
            fonts: store::fonts(&raw_settings),
            chat_width: store::chat_width(&raw_settings),
        };
        let ended_flag = dirty.clone();
        let term_hub = TerminalHub::new(
            Arc::new(move || ended_flag.store(true, Ordering::Relaxed)),
            rt.clone(),
        );
        let (remote_patch_tx, remote_patch_rx) = mpsc::unbounded_channel();
        let (sudo_pub_tx, sudo_pub_rx) = mpsc::unbounded_channel();
        let _ = sudo_pub_tx.send(Vec::new());
        let mut st = ServerState {
            next_client: 1,
            clients: HashMap::new(),
            viewing: HashMap::new(),
            push,
            sessions: store::load(),
            remote_patch_tx,
            pending_remote_ops: HashMap::new(),
            remote_dirty_at: HashMap::new(),
            needs_upsert: HashSet::new(),
            naming: HashSet::new(),
            all_terminals: vec![],
            session_terms: HashMap::new(),
            others: vec![],
            finished: vec![],
            listed: false,
            starting: HashMap::new(),
            last_status: HashMap::new(),
            done_turns: HashMap::new(),
            replacing: HashSet::new(),
            layout: layout::load(),
            layout_rev: 1,
            split_from: HashMap::new(),
            folders: vec![],
            links: vec![],
            projects: projects::scan_projects(),
            listings: HashMap::new(),
            reviews: HashMap::new(),
            looking: HashSet::new(),
            bots: bots::list_info(),
            bot_conflicts: HashSet::new(),
            creating_bots: HashSet::new(),
            pending: vec![],
            next_pending: 0,
            probes: ProbesSnapshot::default(),
            settings,
            todos: shown_todos().unwrap_or_else(|e| {
                eprintln!("waddle serve: todos: {e}");
                vec![]
            }),
            link_states: HashMap::new(),
            claude_models: store::claude_models(),
            issue_teams: Vec::new(),
            linear_url_key: None,
            automations: vec![],
            schedules_saved: Arc::default(),
            task_automations: vec![],
            automations_saved: Arc::default(),
            auto_tasks: HashMap::new(),
            auto_making: HashSet::new(),
            tracker: Arc::new(Mutex::new(timer::Tracker::local())),
            timer: None,
            timer_pairing: false,
            agent_updates: crate::agent::installed()
                .into_iter()
                .map(|agent| AgentUpdateInfo { agent, version: None, state: AgentUpdateState::Idle })
                .collect(),
            pending_sudo: Vec::new(),
            remote_sudo: HashMap::new(),
            sudo_pub_tx,
            _dirty: dirty.clone(),
            transcripts: TranscriptHub::new(),
            term_hub,
            rt: rt.clone(),
        };
        st.load_folders();
        if let Ok(list) = hc::list() {
            st.apply_terminals(list);
        }
        let shared = Arc::new(Mutex::new(st));
        spawn_background_loops(shared.clone(), dirty, remote_patch_rx, sudo_pub_rx, rt.clone());
        let st_ver = shared.clone();
        rt.spawn(async move {
            let mut st = st_ver.lock().await;
            st.refresh_agent_versions(&st_ver);
        });
        shared
    }

    pub fn connect(&mut self, sink: ClientSink) -> ClientId {
        let id = self.next_client;
        self.next_client += 1;
        let snap = self.snapshot();
        let _ = sink.send(ServerMsg::Snapshot(Box::new(snap)));
        self.clients.insert(id, sink);
        id
    }

    pub fn disconnect(&mut self, client: ClientId) {
        self.clients.remove(&client);
        self.viewing.remove(&client);
        self.transcripts.disconnect(client);
        self.term_hub.disconnect(client);
        self.prune_terminals();
    }

    fn broadcast(&mut self, msg: ServerMsg) {
        self.clients.retain(|_, tx| tx.send(msg.clone()).is_ok());
    }

    /// Opens `images` in the windows viewing `session`, else in every window; returns how many
    /// windows got them.
    fn show_images(&mut self, session: Option<&str>, images: &[Vec<u8>]) -> usize {
        use base64::Engine as _;
        let images = images.iter().map(|b| base64::engine::general_purpose::STANDARD.encode(b)).collect();
        let msg = ServerMsg::ShowImages { images };
        let clients: Vec<ClientId> = self.clients.keys().copied().collect();
        image_windows(&clients, &self.viewing, session)
            .into_iter()
            .filter(|c| self.clients.get(c).is_some_and(|tx| tx.send(msg.clone()).is_ok()))
            .count()
    }

    fn send_to(&self, client: ClientId, msg: ServerMsg) {
        if let Some(tx) = self.clients.get(&client) {
            let _ = tx.send(msg);
        }
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            server_version: env!("CARGO_PKG_VERSION").to_string(),
            home: store::home(),
            bots_dir: bots::dir(),
            layout: self.layout.clone(),
            layout_rev: self.layout_rev,
            sessions: self.session_views(),
            terminals: self.all_terminals.clone(),
            tasks: self.task_infos(),
            links: self.links.clone(),
            machines: self.machine_statuses(),
            projects: self.projects.clone(),
            claude_models: self.claude_models.clone(),
            reviews: self.reviews.clone(),
            bots: self.bots.clone(),
            pending_tasks: self.pending.clone(),
            probes: self.probes.clone(),
            settings: self.settings.clone(),
            available_agents: crate::agent::installed(),
            agent_updates: self.agent_updates.clone(),
            sudo_requests: self.all_sudo_requests(),
            listed: self.listed,
            todos: self.todos.clone(),
            link_states: self.link_states.clone(),
            issue_teams: self.issue_teams.clone(),
            linear_url_key: self.linear_url_key.clone(),
            automations: self.all_automations(),
            timer: self.timer.clone(),
            timer_pairing: self.timer_pairing,
        }
    }

    fn session_views(&self) -> Vec<SessionView> {
        self.sessions
            .iter()
            .map(|s| SessionView {
                session: s.clone(),
                activity_ms: session_activity_ms(s),
                has_transcript: self.has_transcript(s),
                starting: self.starting.contains_key(&s.id),
            })
            .collect()
    }

    fn task_infos(&self) -> Vec<TaskInfo> {
        self.folders
            .iter()
            .map(|path| {
                let repos = self.repo_names(path).unwrap_or_default();
                let local = machine::split(path).0.is_none();
                TaskInfo {
                    path: path.clone(),
                    repos,
                    worktrees: if local { projects::own_worktrees(path).len() } else { 0 },
                    modified_ms: modified_ms(path),
                    issue: if local { projects::task_issue(path) } else { None },
                    title: if local { projects::task_title(path) } else { None },
                    automation: self.auto_tasks.get(path).cloned(),
                }
            })
            .collect()
    }

    fn agents_on(&self, machine: Option<&str>) -> Vec<Agent> {
        let local = crate::agent::installed();
        match machine {
            None => local,
            Some(name) => self
                .listings
                .get(name)
                .and_then(|res| res.as_ref().ok())
                .map(|l| l.agents.clone().unwrap_or(local))
                .unwrap_or_default(),
        }
    }

    fn default_agent_on(&self, machine: Option<&str>) -> Agent {
        let avail = self.agents_on(machine);
        if avail.contains(&self.settings.agent) {
            self.settings.agent
        } else {
            avail.first().copied().unwrap_or(self.settings.agent)
        }
    }

    fn machine_statuses(&self) -> Vec<MachineStatus> {
        let local = crate::agent::installed();
        let mut out: Vec<MachineStatus> = self
            .listings
            .iter()
            .map(|(name, res)| MachineStatus {
                name: name.clone(),
                error: res.as_ref().err().cloned(),
                agents: res
                    .as_ref()
                    .ok()
                    .map(|l| l.agents.clone().unwrap_or_else(|| local.clone()))
                    .unwrap_or_default(),
                home: res.as_ref().ok().and_then(|l| l.home.clone()),
                bots_dir: res.as_ref().ok().and_then(|l| l.bots_dir.clone()),
                projects: res.as_ref().ok().map(|l| l.projects.clone()).unwrap_or_default(),
                claude_models: res.as_ref().ok().map(|l| l.claude_models.clone()).unwrap_or_default(),
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    fn emit_layout(&mut self) {
        self.layout_rev += 1;
        self.layout.prune_folds();
        // Forget chats closed before their first message (matching original app::sync).
        let open_panes = self.layout.all();
        let before = self.sessions.len();
        self.sessions.retain(|s| {
            !s.title.is_empty()
                || open_panes.iter().any(|p| p.2 == Content::Chat(s.id.clone()))
        });
        if self.sessions.len() != before {
            store::save(&self.sessions);
            self.emit_sessions();
        }
        self.split_from
            .retain(|pane, _| open_panes.iter().any(|p| p.1 == *pane && p.2 == Content::Empty));
        layout::save(&self.layout);
        self.prune_terminals();
        let msg = ServerMsg::LayoutChanged {
            rev: self.layout_rev,
            layout: self.layout.clone(),
        };
        self.broadcast(msg);
    }

    fn emit_sessions(&mut self) {
        let sessions = self.session_views();
        self.broadcast(ServerMsg::SessionsChanged { sessions });
    }

    fn emit_tasks(&mut self) {
        let tasks = self.task_infos();
        let links = self.links.clone();
        let machines = self.machine_statuses();
        let projects = self.projects.clone();
        let claude_models = self.claude_models.clone();
        self.broadcast(ServerMsg::TasksChanged { tasks, links, machines, projects, claude_models });
    }

    fn remote_legacy_sessions(&self, machine: &str) -> bool {
        self.listings
            .get(machine)
            .is_some_and(|r| r.as_ref().is_ok_and(|l| l.sessions.is_none()))
    }

    fn sync_remote_session(&mut self, session: &Session, patch: machine::SessionPatch) {
        let Some(machine) = session.machine().map(str::to_string) else { return };
        if self.remote_legacy_sessions(&machine) {
            return;
        }
        if !matches!(patch, machine::SessionPatch::Upsert { .. })
            && session.title.is_empty()
            && session.bot.is_none()
        {
            return;
        }
        *self.pending_remote_ops.entry(session.id.clone()).or_default() += 1;
        self.remote_dirty_at.insert(session.id.clone(), Instant::now());
        let _ = self.remote_patch_tx.send((machine, session.id.clone(), patch));
    }

    fn finish_remote_session_op(&mut self, id: &str, was_upsert: bool, succeeded: bool) {
        if let Some(count) = self.pending_remote_ops.get_mut(id) {
            if *count <= 1 {
                self.pending_remote_ops.remove(id);
            } else {
                *count -= 1;
            }
        }
        if was_upsert {
            if succeeded {
                self.needs_upsert.remove(id);
            } else {
                self.needs_upsert.insert(id.to_string());
            }
        }
        self.remote_dirty_at.insert(id.to_string(), Instant::now());
    }

    fn refresh_remote_sessions(&mut self, poll_started: Instant) -> bool {
        // Clear `needs_upsert` if the remote already has it, or retry once the machine is back.
        let mut retries: Vec<(String, Session)> = Vec::new();
        for (machine, res) in &self.listings {
            let Some(incoming) = res.as_ref().ok().and_then(|l| l.sessions.as_deref()) else { continue };
            for s in &self.sessions {
                if s.machine() == Some(machine.as_str())
                    && self.needs_upsert.contains(&s.id)
                    && !self.pending_remote_ops.contains_key(&s.id)
                {
                    if incoming.iter().any(|r| r.id == s.id) {
                        retries.push((String::new(), s.clone()));
                    } else {
                        retries.push((machine.clone(), s.clone()));
                    }
                }
            }
        }
        for (machine, session) in retries {
            if machine.is_empty() {
                self.needs_upsert.remove(&session.id);
            } else {
                self.sync_remote_session(&session, machine::SessionPatch::upsert(&machine, &session));
            }
        }
        let remote: Vec<(&str, &[Session])> = self
            .listings
            .iter()
            .filter_map(|(m, res)| Some((m.as_str(), res.as_ref().ok()?.sessions.as_deref()?)))
            .collect();
        let mut protected: HashSet<String> = self.pending_remote_ops.keys().cloned().collect();
        protected.extend(self.needs_upsert.iter().cloned());
        for (id, at) in &self.remote_dirty_at {
            if *at >= poll_started {
                protected.insert(id.clone());
            }
        }
        self.remote_dirty_at
            .retain(|id, at| self.pending_remote_ops.contains_key(id) || *at >= poll_started);
        reconcile_remote_sessions(&mut self.sessions, remote, &self.bots, &protected)
    }

    fn apply_incoming_session_patch(&mut self, patch: machine::SessionPatch) {
        if patch.apply(&mut self.sessions) {
            store::save(&self.sessions);
            self.emit_sessions();
            if self.listed {
                let terms = self.all_terminals.clone();
                self.apply_terminals(terms);
                self.notify_changes();
            }
        }
    }

    fn refresh_bots(&mut self) -> bool {
        let remote: Vec<(&str, &[BotInfo])> = self
            .listings
            .iter()
            .filter_map(|(m, res)| Some((m.as_str(), res.as_ref().ok()?.bots.as_slice())))
            .collect();
        let (bots, conflicts) = merge_bots(bots::list_info(), remote);
        let new_conflicts: HashSet<(String, String)> = conflicts.into_iter().collect();
        let prev = std::mem::replace(&mut self.bot_conflicts, new_conflicts);
        let added: Vec<(String, String)> = self
            .bot_conflicts
            .difference(&prev)
            .cloned()
            .collect();
        for (name, machine) in added {
            let msg = format!("Bot {name} on {machine} ignored: duplicate name");
            self.broadcast(ServerMsg::Error { message: msg });
        }
        let changed = self.bots != bots;
        self.bots = bots;
        changed
    }

    fn emit_bots(&mut self) {
        self.refresh_bots();
        let bots = self.bots.clone();
        self.broadcast(ServerMsg::BotsChanged { bots });
    }

    /// Folder (`<machine>:<path>` on another machine) where files dropped on a chat's composer in
    /// the browser are saved: `uploads/<id>/` in the state folder of the machine the chat runs on.
    pub fn uploads_dir(&self, id: &str) -> Result<PathBuf, String> {
        let session = self.session(id).ok_or("no such chat")?;
        Ok(self.state_of(session)?.join("uploads").join(id))
    }

    /// Folder (`<machine>:<path>` on another machine) holding a bot's `SOUL.md` and `MEMORY.md`.
    pub fn bot_folder(&self, name: &str) -> Option<PathBuf> {
        if let Some(bot) = self.bots.iter().find(|b| b.name == name) {
            return match &bot.machine {
                None => Some(bots::dir().join(name)),
                Some(m) => self
                    .listings
                    .get(m)?
                    .as_ref()
                    .ok()?
                    .bots_dir
                    .as_ref()
                    .map(|d| d.join(name)),
            };
        }
        self.sessions
            .iter()
            .rev()
            .find(|s| s.bot.as_deref() == Some(name) && !s.archived)
            .map(|s| s.cwd.clone())
    }

    fn is_bot_dir(&self, path: &Path) -> bool {
        if path.starts_with(bots::dir()) {
            return true;
        }
        if self
            .listings
            .values()
            .flatten()
            .any(|l| l.bots_dir.as_deref().is_some_and(|d| path.starts_with(d)))
        {
            return true;
        }
        self.sessions.iter().any(|s| s.bot.is_some() && s.folder() == path)
    }

    fn reload_todos(&mut self) {
        match shown_todos() {
            Ok(todos) => {
                self.todos = todos.clone();
                self.broadcast(ServerMsg::TodosChanged { todos });
            }
            Err(e) => self.broadcast(ServerMsg::Error { message: format!("todos: {e}") }),
        }
    }

    fn emit_pending(&mut self) {
        let pending = self.pending.clone();
        self.broadcast(ServerMsg::PendingTasksChanged { pending });
    }

    fn prune_terminals(&mut self) {
        let keep: Vec<String> = self
            .layout
            .all()
            .into_iter()
            .filter_map(|(_, _, c)| match c {
                Content::Terminal { address, .. } => Some(address),
                _ => None,
            })
            .collect();
        self.term_hub.retain(&keep);
    }

    fn load_folders(&mut self) {
        self.folders = projects::task_folders();
        self.links = projects::links(&self.folders);
        for listing in self.listings.values().flatten() {
            self.folders.extend(listing.tasks.iter().map(|t| t.0.clone()));
            self.links.extend(listing.links.iter().cloned());
        }
    }

    fn repo_names(&self, task: &Path) -> Option<Vec<String>> {
        let Some(m) = machine::split(task).0 else {
            return Some(forge::repo_names(task));
        };
        let listing = self.listings.get(m)?.as_ref().ok()?;
        Some(
            listing
                .tasks
                .iter()
                .find(|t| t.0 == task)
                .map(|t| t.1.clone())
                .unwrap_or_default(),
        )
    }

    fn state_of(&self, s: &Session) -> Result<PathBuf, String> {
        match s.machine() {
            None => Ok(store::state_dir()),
            Some(m) => match self.listings.get(m) {
                Some(listing) => listing.as_ref().map(|l| l.state.clone()).map_err(Clone::clone),
                None => Err(format!("{m} is not connected")),
            },
        }
    }

    fn transcript_of(&self, id: &str) -> Option<PathBuf> {
        let s = self.session(id)?;
        Some(transcript_path(&self.state_of(s).ok()?, id))
    }

    fn has_transcript(&self, s: &Session) -> bool {
        s.machine().is_some() || store::transcript_path(&s.id).exists()
    }

    fn session(&self, id: &str) -> Option<&Session> {
        self.sessions.iter().find(|s| s.id == id)
    }

    fn live_or_starting(&self, id: &str) -> bool {
        self.starting.contains_key(id) || self.session_terms.get(id).is_some_and(|t| t.live())
    }

    fn word(&self, id: &str) -> &str {
        match self.session_terms.get(id) {
            Some(t) if t.live() => t.word(),
            _ if self.starting.contains_key(id) => "working",
            _ if self.session(id).is_some_and(|s| s.title.is_empty()) => "new",
            _ => "ended",
        }
    }

    pub(crate) fn listed_sessions(&self, all: bool) -> Vec<control::ListedSession> {
        let mut items: Vec<(bool, control::ListedSession)> = self
            .sessions
            .iter()
            .filter(|s| !s.archived)
            .filter_map(|s| {
                let live = self.live_or_starting(&s.id);
                if !all && !live {
                    return None;
                }
                let folder = s.folder();
                let address = self.session_terms.get(&s.id).filter(|t| t.live()).map(|t| t.address.clone());
                let repos = match self.reviews.get(folder) {
                    Some(list) if !list.is_empty() => list
                        .iter()
                        .map(|r| match &r.branch {
                            Some(b) => format!("{}@{b}", r.repo),
                            None => r.repo.clone(),
                        })
                        .collect(),
                    _ => self.repo_names(folder).unwrap_or_default(),
                };
                Some((
                    live,
                    control::ListedSession {
                        id: s.id.clone(),
                        address,
                        task: s.bot.clone().unwrap_or_else(|| projects::name(folder)),
                        title: s.title.clone(),
                        agent: s.agent.id().to_string(),
                        status: self.word(&s.id).to_string(),
                        machine: s.machine().map(String::from),
                        bot: s.bot.clone(),
                        repos,
                    },
                ))
            })
            .collect();
        items.sort_by(|(live_a, a), (live_b, b)| {
            a.machine
                .is_some()
                .cmp(&b.machine.is_some())
                .then_with(|| a.machine.cmp(&b.machine))
                .then_with(|| live_b.cmp(live_a))
                .then_with(|| Status::of(&a.status).rank().cmp(&Status::of(&b.status).rank()))
                .then_with(|| a.task.cmp(&b.task))
                .then_with(|| a.title.cmp(&b.title))
                .then_with(|| a.id.cmp(&b.id))
        });
        items.into_iter().map(|(_, item)| item).collect()
    }

    /// Fills in titles programs set since the last list; whether any changed.
    fn refill_titles(&mut self) -> bool {
        let mut changed = false;
        for t in &mut self.all_terminals {
            let title = self.term_hub.title(&t.address);
            if t.title != title {
                t.title = title;
                changed = true;
            }
        }
        changed
    }

    fn apply_terminals(&mut self, mut list: Vec<TerminalInfo>) {
        name_splits(&mut list, &self.sessions);
        for t in &mut list {
            t.cwd = projects::through_links(&t.cwd, &self.links);
            t.title = self.term_hub.title(&t.address);
        }
        self.all_terminals = list.clone();
        self.session_terms.clear();
        self.listed = true;
        let names: Vec<(Option<&str>, String)> = self
            .sessions
            .iter()
            .map(|s| (s.machine(), hc::terminal_name(s)))
            .collect();
        let is = |t: &TerminalInfo, (m, name): &(Option<&str>, String)| {
            t.machine() == *m && t.name.as_deref() == Some(name.as_str())
        };
        for (s, name) in self.sessions.iter().zip(&names) {
            let named: Vec<&TerminalInfo> = list.iter().filter(|t| is(t, name)).collect();
            if let Some(t) = named.iter().find(|t| t.live()).or(named.first()) {
                self.session_terms.insert(s.id.clone(), (*t).clone());
            }
        }
        self.finished = list.iter().filter(|t| !t.live()).cloned().collect();
        self.others = list
            .into_iter()
            .filter(|t| t.live() && !names.iter().any(|n| is(t, n)))
            .collect();
        let others = &self.others;
        self.layout.seen.retain(|a, _| others.iter().any(|t| t.address == *a));
        if settle_starting(&mut self.starting, &self.session_terms) {
            self.emit_sessions();
        }
    }

    fn focused_folder(&self) -> Option<PathBuf> {
        match self.layout.focused().1 {
            Content::Chat(id) | Content::Subagent { session: id, .. } | Content::Review { session: id, .. } => {
                self.session(&id).map(|s| s.cwd.clone())
            }
            Content::Terminal { address, .. } => self
                .others
                .iter()
                .chain(self.session_terms.values())
                .find(|t| t.address == address)
                .map(|t| t.cwd.clone()),
            Content::Empty | Content::Todos => None,
        }
    }

    fn cwd_in(&self, task: &Path) -> PathBuf {
        self.focused_folder()
            .filter(|f| self.layout.tab().task.as_deref() == Some(task) && f.starts_with(task))
            .unwrap_or_else(|| task.to_path_buf())
    }

    fn tasks_ordered(&self) -> Vec<PathBuf> {
        let mut tasks: Vec<(u64, PathBuf)> = self
            .folders
            .iter()
            .map(|f| (modified_ms(f), f.clone()))
            .collect();
        for s in self.sessions.iter().filter(|s| !s.archived && s.bot.is_none()) {
            let at = session_activity_ms(s);
            match tasks.iter_mut().find(|t| t.1 == s.folder()) {
                Some(t) => t.0 = t.0.max(at),
                None => tasks.push((at, s.folder().to_path_buf())),
            }
        }
        for task in self.layout.tabs.iter().filter_map(|t| t.task.as_ref()) {
            if !self.is_bot_dir(task) && !tasks.iter().any(|t| &t.1 == task) {
                tasks.push((0, task.clone()));
            }
        }
        tasks.sort_by_key(|t| std::cmp::Reverse(t.0));
        tasks.into_iter().map(|t| t.1).collect()
    }

    fn new_chat(
        &mut self,
        cwd: PathBuf,
        task: Option<PathBuf>,
        agent: Agent,
        model: Option<String>,
        effort: Option<String>,
        mode: Option<&str>,
    ) -> String {
        let session = Session {
            id: bridge::new_uuid(),
            title: String::new(),
            cwd,
            task,
            bot: None,
            agent,
            model,
            effort,
            mode: agent.normalize_mode(mode),
            created_ms: store::now_ms(),
            cli: self.settings.agent_cli,
            ..Default::default()
        };
        let id = session.id.clone();
        self.sessions.push(session);
        store::save(&self.sessions);
        self.emit_sessions();
        id
    }

    /// A chat with the default mode, as the layout's "New chat" makes one. One in the agent's own
    /// CLI (see `Session::cli`) starts right away: its pane has no composer to start it with a first
    /// message.
    fn add_chat(&mut self, shared: &SharedState, cwd: PathBuf, task: Option<PathBuf>, agent: Agent) -> String {
        let mode = self.settings.mode.clone();
        let id = self.new_chat(cwd, task, agent, None, None, mode.as_deref());
        if self.settings.agent_cli && let Err(e) = self.start_session(shared, &id, None, false) {
            self.broadcast(ServerMsg::Error { message: e });
        }
        id
    }

    fn start_session(&mut self, shared: &SharedState, id: &str, first: Option<String>, mut resume: bool) -> Result<(), String> {
        let Some(session) = self.session(id) else { return Ok(()) };
        let state = self.state_of(session)?;
        // A bot follows the setting each time it starts, afresh when that changes how it runs; one
        // on another machine follows that machine's setting, so it runs as its own record says.
        let agent_cli = self.settings.agent_cli;
        if let Some(s) = self
            .sessions
            .iter_mut()
            .find(|s| s.id == id && s.bot.is_some() && s.machine().is_none() && s.cli != agent_cli)
        {
            s.cli = agent_cli;
            resume = false;
            store::save(&self.sessions);
        }
        let session = self.session(id).expect("found above").clone();
        let first = first.map(|text| (store::session_file(&state, id, "first"), text));
        self.starting.insert(id.to_string(), Instant::now());
        self.emit_sessions();
        let shared = shared.clone();
        self.rt.spawn(async move {
            let res = tokio::task::spawn_blocking(move || {
                if let Some((path, text)) = first {
                    machine::write(&path, text.as_bytes())?;
                }
                hc::start(&session, resume).map(|_| ())
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            if let Err(e) = res {
                let mut st = shared.lock().await;
                st.broadcast(ServerMsg::Error { message: e });
            }
        });
        Ok(())
    }

    fn start_shell(&mut self, shared: &SharedState, pane: u64, cwd: PathBuf) {
        self.start_shell_with(shared, pane, move || hc::shell(&cwd), |_, _, _| {});
    }

    fn start_shell_home(&mut self, shared: &SharedState, pane: u64, machine: Option<String>) {
        self.start_shell_with(shared, pane, move || hc::shell_home(machine.as_deref()), |_, _, _| {});
    }

    /// Starts fish in `session`'s folder in `pane`, which joins the session's task, and types
    /// `code` into it (a code block's Run).
    fn run_code(&mut self, shared: &SharedState, pane: u64, session: &Session, code: String) {
        let (cwd, task) = (session.cwd.clone(), session.task.clone());
        self.start_shell_with(shared, pane, move || hc::fish(&cwd), move |st, shared, address| {
            if let Some(task) = task {
                st.layout.split_tasks.insert(address.to_string(), task);
            }
            let address = address.to_string();
            spawn_hc_bg(shared, &st.rt, move || hc::send(&address, &code, false));
        });
    }

    /// Starts a shell with `launch` and shows it in `pane`; `then` gets its address before the
    /// layout goes out.
    fn start_shell_with(
        &mut self,
        shared: &SharedState,
        pane: u64,
        launch: impl FnOnce() -> Result<String, String> + Send + 'static,
        then: impl FnOnce(&mut Self, &SharedState, &str) + Send + 'static,
    ) {
        let shared = shared.clone();
        self.rt.spawn(async move {
            let res = tokio::task::spawn_blocking(launch)
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            let mut st = shared.lock().await;
            match res {
                Ok(address) => {
                    then(&mut st, &shared, &address);
                    st.layout.set(pane, Content::Terminal { address, owned: true, split: false });
                    st.emit_layout();
                }
                Err(e) => st.broadcast(ServerMsg::Error { message: e }),
            }
        });
    }

    fn end_session(&self, shared: &SharedState, id: &str) {
        if let Some(t) = self.session_terms.get(id).filter(|t| t.live()) {
            let address = t.address.clone();
            spawn_hc_bg(shared, &self.rt, move || hc::kill(&address));
        }
    }

    /// Ends `id` if it runs, then moves it between claude's CLI (`cli`) and Waddle's chat and
    /// resumes it there. The chat's bridge first copies the turns that ran in the CLI into the
    /// transcript (see `bridge::cli_turns`); the CLI replays the chat's turns itself.
    fn switch_mode(&mut self, shared: &SharedState, id: &str, cli: bool) {
        if !self.session(id).is_some_and(|s| s.can_switch_mode() && s.cli != cli) { return }
        let address = self.session_terms.get(id).filter(|t| t.live()).map(|t| t.address.clone());
        let (shared, id) = (shared.clone(), id.to_string());
        self.rt.spawn(async move {
            let ended = tokio::task::spawn_blocking(move || address.map_or(Ok(()), |a| hc::kill(&a)))
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            let mut st = shared.lock().await;
            if let Err(message) = ended { return st.broadcast(ServerMsg::Error { message }) }
            if !set_cli(&mut st.sessions, &id, cli) { return }
            store::save(&st.sessions);
            let resume = st.session(&id).is_some_and(|s| st.has_transcript(s));
            if let Err(message) = st.start_session(&shared, &id, None, resume) {
                st.broadcast(ServerMsg::Error { message });
            }
        });
    }

    fn retire_session(&mut self, shared: &SharedState, id: &str) {
        self.end_session(shared, id);
        let archived = self
            .sessions
            .iter_mut()
            .find(|s| s.id == id && s.bot.is_none())
            .and_then(|s| {
                if s.archived { return None }
                s.archived = true;
                Some(s.clone())
            });
        if let Some(session) = archived {
            store::save(&self.sessions);
            let id = session.id.clone();
            self.sync_remote_session(&session, machine::SessionPatch::SetArchived { id, archived: true });
        }
    }

    fn end_owned(&self, shared: &SharedState, closing: &[(u64, Content)]) {
        let ids: Vec<u64> = closing.iter().map(|p| p.0).collect();
        let rest = self.layout.all();
        for (_, content) in closing {
            if let Content::Terminal { address, owned: true, .. } = content
                && !rest.iter().any(|p| {
                    !ids.contains(&p.1)
                        && matches!(&p.2, Content::Terminal { address: a, .. } if a == address)
                })
            {
                let address = address.clone();
                spawn_hc_bg(shared, &self.rt, move || hc::kill(&address));
            }
        }
    }

    fn listed_panes(&self, session: &str) -> Result<Vec<control::ListedPane>, String> {
        let s = self.session(session).ok_or("this session is not one of Waddle's")?;
        let chat = |id: &str| {
            let title = self.session(id).map(|s| s.title.clone()).unwrap_or_default();
            let address = self.session_terms.get(id).filter(|t| t.live()).map(|t| t.address.clone());
            (address, None, self.word(id).to_string(), title)
        };
        Ok(self.layout.around(session, s.folder()).into_iter().map(|(position, content)| {
            let (kind, (address, name, status, title)) = match content {
                Content::Empty => ("empty", Default::default()),
                Content::Todos => ("todos", Default::default()),
                Content::Review { .. } => ("review", Default::default()),
                Content::Subagent { .. } => ("subagent", Default::default()),
                Content::Chat(id) => ("chat", chat(&id)),
                Content::Terminal { address, .. } => {
                    let t = self.all_terminals.iter().find(|t| t.address == address);
                    let status = match t {
                        Some(t) if t.live() => "running".to_string(),
                        t => match t.and_then(|t| t.exit_code) {
                            Some(code) => format!("exited {code}"),
                            None => "exited".to_string(),
                        },
                    };
                    let (name, title) = t.map(|t| (t.split_name.clone(), t.title.clone().unwrap_or_else(|| t.agent.clone()))).unwrap_or_default();
                    ("terminal", (Some(address), name, status, title))
                }
            };
            control::ListedPane { position: position.into(), kind: kind.into(), address, name, status, title }
        }).collect())
    }

    /// The pane showing `session`'s chat; else its task's tab comes up and that tab's focused pane,
    /// or with no session the focused pane.
    fn pane_beside(&mut self, session: Option<&Session>) -> u64 {
        let shown = session.and_then(|s| self.layout.showing(&Content::Chat(s.id.clone())));
        match (shown, session) {
            (Some(pane), _) => pane,
            (None, Some(s)) => {
                self.layout.show_task(s.folder());
                self.layout.tab().focus
            }
            (None, None) => self.layout.tab().focus,
        }
    }

    fn place_split(&mut self, split: Split) {
        let session = split.session.as_deref().and_then(|id| self.session(id)).cloned();
        if let Some(task) = session.as_ref().and_then(|s| s.task.clone()) {
            self.layout.split_tasks.insert(split.address.clone(), task);
        }
        let content = Content::Terminal { address: split.address, owned: true, split: true };
        let replaced = split.replaces.is_some_and(|old| {
            self.replacing.remove(&old);
            self.layout.split_tasks.remove(&old);
            self.layout.replace_terminal(&old, content.clone())
        });
        if !replaced {
            let pane = self.pane_beside(session.as_ref());
            if split.down { self.layout.split_beside(pane, Dir::Down, content) } else { self.layout.stack_beside(pane, content) };
        }
        self.emit_layout();
    }

    fn settle_panes(&mut self) {
        let mut closed = false;
        for (_, _, content) in self.layout.all() {
            let Content::Terminal { address, .. } = content else { continue };
            if self.replacing.contains(&address) { continue }
            let Some((true, attached)) = self.term_hub.status(&address) else { continue };
            if self.others.iter().chain(self.session_terms.values()).any(|t| t.address == address && t.live()) {
                continue;
            }
            if address.split_once('/').is_some_and(|(m, _)| !self.listings.contains_key(m)) {
                continue;
            }
            let exited = self
                .finished
                .iter()
                .any(|t| t.address == address && t.reason.as_deref() == Some("exited"));
            closed |= self.layout.close_terminal(&address, attached && exited);
        }
        if closed {
            self.emit_layout();
        }
    }

    fn name_chats(&mut self, shared: &SharedState) {
        let mut ended = vec![];
        for s in &self.sessions {
            let Some(t) = self.session_terms.get(&s.id).filter(|_| Status::of(self.word(&s.id)) == Status::Done) else { continue };
            let now = (t.address.clone(), t.turn);
            // A turn that starts and ends between two polls (a `/rename`) leaves the status done
            // with a later turn.
            let turn_ended = match self.done_turns.insert(s.id.clone(), now.clone()) {
                Some(before) => before != now,
                None => self.last_status.get(&s.id).is_some_and(|old| *old != Status::Done),
            };
            if turn_ended && (auto_titles(s) || follows_rename(s)) && !self.naming.contains(&s.id) {
                ended.push(s.id.clone());
            }
        }
        for id in ended {
            let Some(path) = self.transcript_of(&id) else { continue };
            let s = self.sessions.iter().find(|s| s.id == id).expect("listed");
            let before_title = s.title.clone();
            let in_task = s.task.is_some();
            let (agent, cli, auto, renames) = (s.agent, s.cli, auto_titles(s), follows_rename(s));
            let cwd = s.cwd.clone();
            let claude = (cli || renames).then(bridge::claude_config_dir);
            self.naming.insert(id.clone());
            let shared = shared.clone();
            self.rt.spawn(async move {
                // Whether the title is one the owner gave the conversation in claude, else Waddle's own.
                let res = tokio::task::spawn_blocking(move || {
                    if renames
                        && let Some((_, tail)) = super::transcripts::history(&path, u64::MAX)
                        && let Some(title) = claude.as_deref()
                            .and_then(|config| bridge::latest_claude_transcript(config, &cwd, &tail))
                            .and_then(|log| titles::claude_rename(&log))
                    {
                        return Ok((title, true));
                    }
                    if !auto { return Err("no title to follow".to_string()) }
                    let read = |path: &Path| std::fs::read(path).unwrap_or_default();
                    let transcript = read(&path);
                    let config = match claude { Some(config) if cli => config, _ => return titles::generate(agent, &transcript, in_task).map(|t| (t, false)) };
                    // The CLI starts in the session's cwd (see `hc::start`) with the id of its `started` line.
                    let claude_id = bridge::last_session_id_in(&String::from_utf8_lossy(&transcript))
                        .ok_or("the transcript has no claude session id")?;
                    let paths = bridge::claude_transcripts(&config, &cwd, &claude_id);
                    let claude_log: Vec<u8> = paths.iter().flat_map(|p| [read(p), b"\n".to_vec()].concat()).collect();
                    titles::generate_from_claude(&claude_log, in_task).map(|t| (t, false))
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
                let mut st = shared.lock().await;
                st.naming.remove(&id);
                if let Ok((title, renamed)) = res
                    && let Some(s) = st.sessions.iter_mut().find(|s| s.id == id && match renamed {
                        true => s.title != title || !s.titled,
                        false => !s.titled && s.title == before_title,
                    })
                {
                    s.title = title;
                    s.titled = true;
                    store::save(&st.sessions);
                    st.emit_sessions();
                }
            });
        }
    }

    fn badge_count(&self) -> u32 {
        self.sessions
            .iter()
            .filter(|s| !s.archived)
            .filter(|s| {
                let raw = Status::of(self.word(&s.id));
                let status = match self.session_terms.get(&s.id) {
                    Some(t)
                        if raw == Status::Done
                            && s.seen.as_ref().is_some_and(|(a, turn)| a == &t.address && *turn >= t.turn) =>
                    {
                        Status::Idle
                    }
                    _ => raw,
                };
                matches!(status, Status::Blocked | Status::Done)
            })
            .count() as u32
            + self.all_sudo_requests().len() as u32
    }

    fn notify_changes(&mut self) {
        let enabled = self.settings.notifications;
        let mut notifications = Vec::new();
        // Another machine's chat notifies from that machine's server, which sees it too.
        for s in self.sessions.iter().filter(|s| !s.archived && s.machine().is_none()) {
            let new = Status::of(self.word(&s.id));
            let Some(old) = self.last_status.insert(s.id.clone(), new) else { continue };
            // A task automation's run that finishes cleanly only gets its unread dot.
            let quiet = new == Status::Done && self.auto_tasks.contains_key(s.folder());
            if let Some(body) = notify_event(old, new, false).filter(|_| enabled && !quiet) {
                let title = match (&s.bot, s.title.is_empty()) {
                    (Some(bot), _) => bot.clone(),
                    (None, true) => "Waddle".to_string(),
                    (None, false) => s.title.clone(),
                };
                notifications.push((s.id.clone(), title, body.to_string()));
            }
        }
        if notifications.is_empty() {
            return;
        }
        let badge = self.badge_count();
        for (session, title, body) in notifications {
            let someone_viewing = self.viewing.values().any(|v| v.as_deref() == Some(session.as_str()));
            if !someone_viewing {
                self.push.send_all(&self.rt, session.clone(), title.clone(), body.clone(), badge);
            }
            self.broadcast(ServerMsg::Notify { session, title, body });
        }
    }

    fn review_new_repos(&mut self, shared: &SharedState) {
        let changed: Vec<PathBuf> = self
            .reviews
            .iter()
            .filter(|(t, _)| !self.looking.contains(*t))
            .filter(|(t, known)| {
                self.repo_names(t)
                    .is_some_and(|names| names != known.iter().map(|r| r.repo.clone()).collect::<Vec<_>>())
            })
            .map(|(t, _)| t.clone())
            .collect();
        if changed.is_empty() { return }
        self.looking.extend(changed.iter().cloned());
        self.spawn_reviews(shared, changed);
    }

    fn spawn_reviews(&self, shared: &SharedState, tasks: Vec<PathBuf>) {
        let pairs: Vec<(PathBuf, Vec<String>)> = tasks
            .into_iter()
            .map(|t| {
                let names = self.repo_names(&t).unwrap_or_default();
                (t, names)
            })
            .collect();
        let shared = shared.clone();
        self.rt.spawn(async move {
            for (t, names) in pairs {
                let t_bg = t.clone();
                let repos = tokio::task::spawn_blocking(move || machine::reviews(&t_bg, &names))
                    .await
                    .unwrap_or_default();
                let mut st = shared.lock().await;
                st.looking.remove(&t);
                st.reviews.insert(t.clone(), repos.clone());
                st.broadcast(ServerMsg::ReviewsChanged { task: t, repos });
            }
        });
    }

    pub fn handle_client(&mut self, shared: &SharedState, client: ClientId, msg: ClientMsg) {
        match msg {
            ClientMsg::Layout(op) => self.handle_layout(shared, op),
            ClientMsg::SendMessage { session: id, line, force } => {
                if let Err(e) = self.send_message(shared, &id, line, force) {
                    self.send_to(client, ServerMsg::Error { message: e });
                }
            }
            ClientMsg::SetSessionOption { session: id, option, value } => {
                self.set_option(shared, &id, option, value);
            }
            ClientMsg::SetAutoTitle { session: id, title } => {
                if let Some(s) = self.sessions.iter_mut().find(|s| s.id == id && s.bot.is_none())
                    && !(s.titled && s.title == title)
                {
                    s.title = title.clone();
                    s.titled = true;
                    let session = s.clone();
                    store::save(&self.sessions);
                    self.emit_sessions();
                    self.sync_remote_session(
                        &session,
                        machine::SessionPatch::SetTitle { id, title, titled: true, only_if_untitled: false },
                    );
                }
            }
            ClientMsg::Rename { session: id, title } => self.rename(shared, &id, title.trim()),
            ClientMsg::Interrupt { session: id } => {
                if let Some(t) = self.session_terms.get(&id).filter(|t| t.live()) {
                    let addr = t.address.clone();
                    spawn_hc_bg(shared, &self.rt, move || hc::interrupt(&addr));
                }
            }
            ClientMsg::DropUnsent { session: id, uuid } => self.drop_unsent(shared, &id, &uuid),
            ClientMsg::Resume { session: id } => {
                if !self.listed || self.live_or_starting(&id) { return }
                let Some(resume) = self.session(&id).map(|s| self.has_transcript(s)) else { return };
                if let Err(e) = self.start_session(shared, &id, None, resume) {
                    self.send_to(client, ServerMsg::Error { message: e });
                }
            }
            ClientMsg::End { session: id } => self.end_session(shared, &id),
            ClientMsg::SwitchMode { session: id, cli } => self.switch_mode(shared, &id, cli),
            ClientMsg::Archive { session: id } => {
                self.retire_session(shared, &id);
                for (_, pane, content) in self.layout.all() {
                    if matches!(&content, Content::Chat(s) | Content::Subagent { session: s, .. } | Content::Review { session: s, .. } if s == &id) {
                        self.layout.set(pane, Content::Empty);
                    }
                }
                self.layout.drop_blank_tabs();
                self.emit_sessions();
                self.emit_layout();
            }
            ClientMsg::Unarchive { session: id } => {
                let unarchived = self.sessions.iter_mut().find(|s| s.id == id).and_then(|s| {
                    if !s.archived { return None }
                    s.archived = false;
                    Some(s.clone())
                });
                if let Some(session) = unarchived {
                    store::save(&self.sessions);
                    self.emit_sessions();
                    let sid = session.id.clone();
                    self.sync_remote_session(&session, machine::SessionPatch::SetArchived { id: sid, archived: false });
                }
                if self.listed && !self.live_or_starting(&id)
                    && let Some(resume) = self.session(&id).map(|s| self.has_transcript(s))
                {
                    let _ = self.start_session(shared, &id, None, resume);
                }
                let task = self.session(&id).map(|s| s.folder().to_path_buf());
                self.open_content(task.as_deref(), Content::Chat(id));
            }
            ClientMsg::CreateTask { text, images, agent, model, effort, mode, machine: on, projects, area } => {
                // The dialog opens with its last choices; `waddle task new` leaves them alone.
                self.set_preferred_agent(agent);
                self.set_preferred_mode(agent.normalize_mode(mode.as_deref()));
                self.set_projects_used(on.as_deref(), clean_projects(projects.clone()));
                self.create_task(shared, text, images, agent, model, effort, mode, on, projects, Some(area), None);
            }
            ClientMsg::DismissPending { id } => {
                self.pending.retain(|p| p.id != id);
                self.emit_pending();
            }
            ClientMsg::RemoveTask { task, trash_leftovers } => {
                self.remove_task(shared, Remover::Client(client), task, trash_leftovers);
            }
            ClientMsg::SetTaskIssue { task, issue } => {
                if let Err(message) = self.set_task_meta(TaskField::Issue, &task, issue.as_deref()) {
                    self.send_to(client, ServerMsg::Error { message });
                }
            }
            ClientMsg::SetTaskTitle { task, title } => {
                if let Err(message) = self.set_task_meta(TaskField::Title, &task, title.as_deref()) {
                    self.send_to(client, ServerMsg::Error { message });
                }
            }
            ClientMsg::CreateBot { name, agent, machine, area } => {
                self.create_bot(shared, client, name, agent, machine, area);
            }
            ClientMsg::RemoveBot { name } => {
                self.remove_bot(shared, name);
            }
            ClientMsg::CheckCron { cron } => {
                let (schedule, next_run, error) = match schedules::Cron::parse(cron.trim()) {
                    Ok(c) => (Some(schedules::describe(cron.trim())), c.next_after(store::now_ms() as i64 / 1000), None),
                    Err(e) => (None, None, Some(e)),
                };
                self.send_to(client, ServerMsg::CronChecked { cron, schedule, next_run, error });
            }
            ClientMsg::SaveAutomation { bot, index, old_cron, old_prompt, cron, prompt } => {
                let folder = self.bot_folder(&bot);
                let (shared, saved) = (shared.clone(), self.schedules_saved.clone());
                self.rt.spawn(async move {
                    let res = tokio::task::spawn_blocking(move || {
                        let path = folder.ok_or(format!("no bot {bot}"))?.join(schedules::FILE);
                        let text = machine::read(&path)?;
                        let text = schedules::rewrite(&text, index, (&old_cron, &old_prompt), &cron, &prompt)
                            .map_err(|e| format!("{}: {e}", path.display()))?;
                        machine::write(&path, text.as_bytes())
                    }).await.unwrap_or_else(|e| Err(e.to_string()));
                    if res.is_ok() { saved.notify_one() }
                    shared.lock().await.send_to(client, ServerMsg::AutomationSaved { error: res.err() });
                });
            }
            ClientMsg::AddBotAutomation { bot, cron, prompt } => {
                let folder = self.bot_folder(&bot);
                let (shared, saved) = (shared.clone(), self.schedules_saved.clone());
                self.rt.spawn(async move {
                    let res = tokio::task::spawn_blocking(move || {
                        let path = folder.ok_or(format!("no bot {bot}"))?.join(schedules::FILE);
                        // A remote read can't tell a missing file from a failure, so only a local one may be missing.
                        let text = match machine::read(&path) {
                            Err(_) if machine::split(&path).0.is_none() && !path.exists() => String::new(),
                            read => read?,
                        };
                        let text = schedules::append(&text, &cron, &prompt).map_err(|e| format!("{}: {e}", path.display()))?;
                        machine::write(&path, text.as_bytes())
                    }).await.unwrap_or_else(|e| Err(e.to_string()));
                    if res.is_ok() { saved.notify_one() }
                    shared.lock().await.send_to(client, ServerMsg::AutomationSaved { error: res.err() });
                });
            }
            ClientMsg::SaveTaskAutomation { old, automation } => {
                let (shared, saved) = (shared.clone(), self.automations_saved.clone());
                self.rt.spawn(async move {
                    let res = tokio::task::spawn_blocking(move || automations::save(old.as_ref(), &automation))
                        .await.unwrap_or_else(|e| Err(e.to_string()));
                    if res.is_ok() { saved.notify_one() }
                    shared.lock().await.send_to(client, ServerMsg::AutomationSaved { error: res.err() });
                });
            }
            ClientMsg::RunAutomation { name } => match automations::read(&name) {
                Ok(a) => {
                    self.start_run(shared, &a, store::now_ms() as i64 / 1000);
                    self.automations_saved.notify_one();
                }
                Err(message) => self.send_to(client, ServerMsg::Error { message }),
            },
            ClientMsg::SetTodoStatus { id, status } => {
                // Off the state lock: `mutate` waits for a CLI holding the file's lock.
                let shared = shared.clone();
                self.rt.spawn(async move {
                    let patch = todos::Patch { status: Some(status), ..todos::Patch::default() };
                    let res = tokio::task::spawn_blocking(move || {
                        todos::mutate(&todos::file(), |all| todos::update(all, &id, patch, &todos::now()))
                    }).await.unwrap_or_else(|e| Err(e.to_string()));
                    let mut st = shared.lock().await;
                    if let Err(e) = res {
                        st.send_to(client, ServerMsg::Error { message: format!("todo: {e}") });
                    }
                    // Also after a failure, so the window drops the card's move.
                    st.reload_todos();
                });
            }
            ClientMsg::StartTimer { target } => self.run_timer(shared, client, Some(target)),
            ClientMsg::StopTimer => self.run_timer(shared, client, None),
            ClientMsg::SetAgentCli { on } => {
                if self.settings.agent_cli != on {
                    self.settings.agent_cli = on;
                    let _ = store::save_setting("agent_cli", on.into());
                    let settings = self.settings.clone();
                    self.broadcast(ServerMsg::SettingsChanged { settings });
                }
            }
            ClientMsg::SetAutoResume { on } => {
                if self.settings.auto_resume != on {
                    self.settings.auto_resume = on;
                    let _ = store::save_setting("auto_resume", on.into());
                    let settings = self.settings.clone();
                    self.broadcast(ServerMsg::SettingsChanged { settings });
                }
            }
            ClientMsg::SetTerminalRightClick { on } => {
                if self.settings.terminal_right_click_to_pane != on {
                    self.settings.terminal_right_click_to_pane = on;
                    let _ = store::save_setting("terminal_right_click_to_pane", on.into());
                    let settings = self.settings.clone();
                    self.broadcast(ServerMsg::SettingsChanged { settings });
                }
            }
            ClientMsg::SetAgent { agent } => {
                self.set_preferred_agent(agent);
                self.set_preferred_mode(self.settings.agent.normalize_mode(self.settings.mode.as_deref()));
            }
            ClientMsg::SetMode { mode } => self.set_preferred_mode(self.settings.agent.normalize_mode(mode.as_deref())),
            ClientMsg::RefreshAgentVersions => self.refresh_agent_versions(shared),
            ClientMsg::UpdateAgent { agent } => self.update_agents(shared, agent),
            ClientMsg::AnswerSudo { id, allow } => self.answer_sudo(shared, &id, allow),
            ClientMsg::SetProjectRoots { roots } => {
                if self.settings.project_roots != roots {
                    let _ = store::save_setting("project_roots", roots.clone().into());
                    self.settings.project_roots = roots;
                    let settings = self.settings.clone();
                    self.broadcast(ServerMsg::SettingsChanged { settings });
                }
            }
            ClientMsg::PairTimer => self.pair_timer(shared, client),
            ClientMsg::UnpairTimer => {
                let (shared, tracker) = (shared.clone(), self.tracker.clone());
                self.rt.spawn(async move {
                    let res = tracker.lock().await.unpair();
                    if let Err(e) = res {
                        shared.lock().await.send_to(client, ServerMsg::Error { message: format!("Timer: {e}") });
                    }
                    refresh_timer(&shared).await;
                });
            }
            ClientMsg::SetFonts { fonts } => {
                let fonts = fonts.clean();
                if self.settings.fonts != fonts {
                    if let Err(e) = store::save_fonts(&fonts) {
                        self.send_to(client, ServerMsg::Error { message: format!("settings: {e}") });
                    }
                    self.settings.fonts = fonts;
                    let settings = self.settings.clone();
                    self.broadcast(ServerMsg::SettingsChanged { settings });
                }
            }
            ClientMsg::SetChatWidth { width } => {
                if self.settings.chat_width != width {
                    if let Err(e) = store::save_chat_width(width) {
                        self.send_to(client, ServerMsg::Error { message: format!("settings: {e}") });
                    }
                    self.settings.chat_width = width;
                    let settings = self.settings.clone();
                    self.broadcast(ServerMsg::SettingsChanged { settings });
                }
            }
            ClientMsg::SubscribeTranscript { session, from_offset, agent } => {
                if let Some(sink) = self.clients.get(&client).cloned() {
                    self.transcripts.subscribe(session.clone(), (client, agent), sink, from_offset);
                    if let Some(path) = self.transcript_of(&session) {
                        match machine::split(&path) {
                            (None, _) => self.transcripts.poll_one(&session, &path),
                            (Some(m), rp) => {
                                if self.transcripts.try_begin_remote_poll(&session) {
                                    let cursors = self.transcripts.remote_cursors(&session);
                                    let legacy = self.transcripts.is_legacy_machine(m);
                                    spawn_remote_transcript_poll(
                                        shared.clone(),
                                        &self.rt,
                                        session,
                                        m.to_string(),
                                        rp.to_path_buf(),
                                        cursors,
                                        legacy,
                                    );
                                }
                            }
                        }
                    }
                }
            }
            ClientMsg::UnsubscribeTranscript { session, agent } => {
                self.transcripts.unsubscribe(&session, &(client, agent));
            }
            ClientMsg::LoadTranscriptHistory { session, before, agent } => {
                if let Some(path) = self.transcript_of(&session) {
                    match machine::split(&path) {
                        (None, _) => {
                            let (start, data) = crate::server::transcripts::history(&path, before).unwrap_or((before, String::new()));
                            self.send_to(client, ServerMsg::TranscriptHistory { session, start, before, data, agent });
                        }
                        (Some(m), rp) => {
                            let (m, rp) = (m.to_string(), rp.to_path_buf());
                            let shared = shared.clone();
                            self.rt.spawn(async move {
                                let page = tokio::task::spawn_blocking(move || machine::transcript_history(&m, &rp, before))
                                    .await
                                    .ok()
                                    .and_then(Result::ok)
                                    .flatten();
                                let (start, data) = page.unwrap_or((before, String::new()));
                                let st = shared.lock().await;
                                st.send_to(client, ServerMsg::TranscriptHistory { session, start, before, data, agent });
                            });
                        }
                    }
                }
            }
            ClientMsg::ReadBackgroundOutput { session, task_id, path, lines } => {
                let sess_machine = self.session(&session).and_then(|s| s.machine().map(String::from));
                let shared = shared.clone();
                self.rt.spawn(async move {
                    let text = tokio::task::spawn_blocking(move || {
                        read_background_tail(sess_machine.as_deref(), &path, lines)
                    })
                    .await
                    .ok()
                    .flatten();
                    let st = shared.lock().await;
                    st.send_to(client, ServerMsg::BackgroundOutput { session, task_id, text });
                });
            }
            ClientMsg::LoadReviewDiff { session, request_id, repos } => {
                let sess_machine = self.session(&session).and_then(|s| s.machine().map(String::from));
                let shared = shared.clone();
                let req = machine::ReviewDiffReq { session: session.clone(), repos };
                self.rt.spawn(async move {
                    let load = tokio::task::spawn_blocking(move || machine::review_diff(sess_machine.as_deref(), &req));
                    // A git stuck on a dead mount can outlive being killed.
                    let diff = tokio::time::timeout(Duration::from_secs(40), load).await.ok()
                        .and_then(Result::ok).and_then(Result::ok);
                    let st = shared.lock().await;
                    st.send_to(client, ServerMsg::ReviewDiff { session, request_id, diff });
                });
            }
            ClientMsg::ReadReviewLines { session, request_id, path, repo, after_tree, repo_rel, start_line, end_line } => {
                let sess_machine = self.session(&session).and_then(|s| s.machine().map(String::from));
                let shared = shared.clone();
                let req = machine::ReviewLinesReq { session: session.clone(), path, repo, after_tree, repo_rel, start_line, end_line };
                self.rt.spawn(async move {
                    let lines = tokio::task::spawn_blocking(move || {
                        machine::review_lines(sess_machine.as_deref(), &req)
                    })
                    .await
                    .unwrap_or_default();
                    let st = shared.lock().await;
                    st.send_to(client, ServerMsg::ReviewLines { session, request_id, lines });
                });
            }
            ClientMsg::TermAttach { address, cols, rows } => {
                if let Some(sink) = self.clients.get(&client).cloned() {
                    self.term_hub.attach(address, client, sink, cols, rows);
                }
            }
            ClientMsg::TermDetach { address } => self.term_hub.detach(&address, client),
            ClientMsg::TermKey { address, event } => self.term_hub.key(&address, client, event),
            ClientMsg::TermPaste { address, text } => self.term_hub.paste(&address, client, text),
            ClientMsg::TermResize { address, cols, rows } => self.term_hub.resize(&address, client, cols, rows),
            ClientMsg::TermScroll { address, delta } => self.term_hub.scroll(&address, client, delta),
            ClientMsg::TermCopy { address, from, to } => self.term_hub.copy(&address, client, from.zip(to)),
            ClientMsg::TermSelect { address, step, pointer } => self.term_hub.select(&address, client, step, pointer),
            ClientMsg::TermSelectAll { address } => self.term_hub.select_all(&address),
            ClientMsg::TermMouse { address, action, button, mods, pointer } => {
                self.term_hub.mouse(&address, client, action, button, mods, pointer)
            }
            ClientMsg::SetViewing { session } => {
                self.viewing.insert(client, session);
            }
            ClientMsg::Ping => self.send_to(client, ServerMsg::Pong),
        }
    }

    /// Sets or clears a task's timer target (see `projects::task_issue`) or title (see
    /// `projects::task_title`); kept for this machine's tasks only.
    fn set_task_meta(&mut self, field: TaskField, task: &Path, value: Option<&str>) -> Result<(), String> {
        if machine::split(task).0.is_some() {
            return Err(format!("A task's {} is kept for this machine's tasks only", field.name()));
        }
        if !projects::is_task_folder(task) {
            return Err(format!("Not a task folder: {}", task.display()));
        }
        match field {
            TaskField::Issue => projects::set_task_issue(task, value)?,
            TaskField::Title => projects::set_task_title(task, value)?,
        }
        self.emit_tasks();
        Ok(())
    }

    /// The local task of session `id` when it has one, else the deepest local task folder holding
    /// `dir`, seen through the task links.
    fn task_of(&self, session: Option<&str>, dir: &Path) -> Option<PathBuf> {
        let local = |f: &&PathBuf| machine::split(f).0.is_none();
        if let Some(folder) = session.and_then(|id| self.session(id)).map(|s| s.folder().to_path_buf())
            && self.folders.iter().filter(local).any(|f| *f == folder)
        {
            return Some(folder);
        }
        let dir = projects::through_links(dir, &self.links);
        self.folders.iter().filter(local).filter(|f| dir.starts_with(f)).max_by_key(|f| f.components().count()).cloned()
    }

    /// Starts the timer on `target`, or stops it without one, off the state lock.
    fn run_timer(&self, shared: &SharedState, client: ClientId, target: Option<String>) {
        let (shared, tracker) = (shared.clone(), self.tracker.clone());
        self.rt.spawn(async move {
            let res = {
                let tracker = tracker.lock().await;
                match &target {
                    Some(target) => tracker.start(target).await,
                    None => tracker.stop().await,
                }
            };
            if let Err(e) = res {
                shared.lock().await.send_to(client, ServerMsg::Error { message: format!("Timer: {e}") });
            }
            refresh_timer(&shared).await;
        });
    }

    /// Asks for MetroGnome's token, off the state lock, unless there is one or the question is out.
    fn pair_timer(&mut self, shared: &SharedState, client: ClientId) {
        if self.timer_pairing || self.timer.is_some() { return }
        self.set_timer(None, true);
        let (shared, tracker) = (shared.clone(), self.tracker.clone());
        self.rt.spawn(async move {
            let res = tracker.lock().await.pair().await;
            refresh_timer(&shared).await;
            let mut st = shared.lock().await;
            let timer = st.timer.clone();
            st.set_timer(timer, false);
            if let Err(error) = res {
                st.send_to(client, ServerMsg::PairTimerFailed { error });
            }
        });
    }

    fn set_timer(&mut self, timer: Option<TimerState>, pairing: bool) {
        if self.timer != timer || self.timer_pairing != pairing {
            self.timer = timer.clone();
            self.timer_pairing = pairing;
            self.broadcast(ServerMsg::TimerChanged { timer, pairing });
        }
    }

    fn emit_agent_updates(&mut self) {
        let agents = self.agent_updates.clone();
        self.broadcast(ServerMsg::AgentUpdatesChanged { agents });
    }

    fn local_sudo_infos(&self) -> Vec<SudoRequest> {
        self.pending_sudo.iter().map(|p| p.info.clone()).collect()
    }

    fn all_sudo_requests(&self) -> Vec<SudoRequest> {
        merge_sudo_requests(&self.local_sudo_infos(), &self.remote_sudo, store::now_ms())
    }

    fn publish_local_sudo(&self) {
        let _ = self.sudo_pub_tx.send(self.local_sudo_infos());
    }

    fn emit_sudo_requests(&mut self) {
        let requests = self.all_sudo_requests();
        self.broadcast(ServerMsg::SudoRequestsChanged { requests });
    }

    /// Registers a pending remote `sudo` approval request, notifies connected windows and Web Push
    /// subscribers, and returns `(id, decision_rx)`.
    pub fn begin_sudo(
        &mut self,
        host: String,
        user: String,
        rhost: Option<String>,
        command: String,
        timeout_s: u64,
    ) -> Result<(String, oneshot::Receiver<bool>), String> {
        let id = crate::sudo::random_hex(16)?;
        let created_ms = store::now_ms();
        let expires_ms = created_ms.saturating_add(timeout_s.saturating_mul(1000));
        let info = SudoRequest { id: id.clone(), host: host.clone(), user: user.clone(), rhost, command: command.clone(), created_ms, expires_ms };
        let (tx, rx) = oneshot::channel();
        self.pending_sudo.push(PendingSudo { info, reply: tx });
        self.emit_sudo_requests();
        self.publish_local_sudo();
        if self.settings.notifications {
            let (title, body) = sudo_notification(&host, &user, &command);
            self.push.send_all(&self.rt, String::new(), title.clone(), body.clone(), self.badge_count());
            self.broadcast(ServerMsg::Notify { session: String::new(), title, body });
        }
        Ok((id, rx))
    }

    /// Delivers the owner's `allow`/`deny` decision to a local waiting HTTP handler or routes it
    /// to the peer machine that published the prompt.
    pub fn answer_sudo(&mut self, shared: &SharedState, id: &str, allow: bool) {
        if let Some(pos) = self.pending_sudo.iter().position(|p| p.info.id == id) {
            let pending = self.pending_sudo.remove(pos);
            let _ = pending.reply.send(allow);
            self.emit_sudo_requests();
            self.publish_local_sudo();
            return;
        }
        let target = self.remote_sudo.iter().find_map(|(m, list)| {
            list.iter().any(|r| r.id == id).then(|| m.clone())
        });
        let Some(machine) = target else { return };
        if let Some(list) = self.remote_sudo.get_mut(&machine) {
            list.retain(|r| r.id != id);
            if list.is_empty() {
                self.remote_sudo.remove(&machine);
            }
        }
        self.emit_sudo_requests();
        let shared = shared.clone();
        let id = id.to_string();
        self.rt.spawn(async move {
            let m_bg = machine.clone();
            let id_bg = id.clone();
            let res = tokio::task::spawn_blocking(move || machine::answer_sudo(&m_bg, &id_bg, allow))
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            if let Err(e) = res {
                shared.lock().await.broadcast(ServerMsg::Error { message: format!("sudo on {machine}: {e}") });
            }
        });
    }

    /// Withdraws a timed-out or disconnected `sudo` request from every connected client.
    pub fn cancel_sudo(&mut self, id: &str) {
        let before = self.pending_sudo.len();
        self.pending_sudo.retain(|p| p.info.id != id);
        if self.pending_sudo.len() != before {
            self.emit_sudo_requests();
            self.publish_local_sudo();
        }
    }

    /// Replaces the mirrored `sudo` requests for `machine` and notifies local windows of new ones.
    fn apply_remote_sudo(&mut self, machine: String, requests: Vec<SudoRequest>) {
        let prev = self.remote_sudo.get(&machine).cloned().unwrap_or_default();
        if prev == requests {
            return;
        }
        let newly_arrived: Vec<SudoRequest> = requests
            .iter()
            .filter(|r| !prev.iter().any(|p| p.id == r.id) && !self.pending_sudo.iter().any(|p| p.info.id == r.id))
            .cloned()
            .collect();
        if requests.is_empty() {
            self.remote_sudo.remove(&machine);
        } else {
            self.remote_sudo.insert(machine, requests);
        }
        self.emit_sudo_requests();
        if self.settings.notifications {
            for r in newly_arrived {
                let (title, body) = sudo_notification(&r.host, &r.user, &r.command);
                self.broadcast(ServerMsg::Notify { session: String::new(), title, body });
            }
        }
    }

    fn prune_expired_remote_sudo(&mut self) {
        let now = store::now_ms();
        let mut changed = false;
        self.remote_sudo.retain(|_, list| {
            let before = list.len();
            list.retain(|r| r.expires_ms > now);
            changed |= list.len() != before;
            !list.is_empty()
        });
        if changed {
            self.emit_sudo_requests();
        }
    }

    /// Re-reads `<binary> --version` for each installed local agent not currently updating.
    fn refresh_agent_versions(&mut self, shared: &SharedState) {
        let installed = crate::agent::installed();
        if sync_agent_updates(&mut self.agent_updates, &installed) {
            self.emit_agent_updates();
        }
        let targets: Vec<Agent> = self
            .agent_updates
            .iter()
            .filter(|u| u.state != AgentUpdateState::Updating)
            .map(|u| u.agent)
            .collect();
        if targets.is_empty() {
            return;
        }
        let shared = shared.clone();
        self.rt.spawn(async move {
            let versions: Vec<(Agent, Option<String>)> = tokio::task::spawn_blocking(move || {
                targets.into_iter().map(|a| (a, crate::agent::version(a))).collect()
            })
            .await
            .unwrap_or_default();
            let mut st = shared.lock().await;
            let mut changed = false;
            for (agent, version) in versions {
                if let Some(entry) = st.agent_updates.iter_mut().find(|u| u.agent == agent)
                    && entry.state != AgentUpdateState::Updating
                    && entry.version != version
                {
                    entry.version = version;
                    changed = true;
                }
            }
            if changed {
                st.emit_agent_updates();
            }
        });
    }

    /// Runs `<binary> update` for `agent` (or every installed local agent when `None`).
    fn update_agents(&mut self, shared: &SharedState, agent: Option<Agent>) {
        let installed = crate::agent::installed();
        let mut changed = sync_agent_updates(&mut self.agent_updates, &installed);
        let targets: Vec<Agent> = match agent {
            Some(a) => self
                .agent_updates
                .iter()
                .filter(|u| u.agent == a && u.state != AgentUpdateState::Updating)
                .map(|u| u.agent)
                .collect(),
            None => self
                .agent_updates
                .iter()
                .filter(|u| u.state != AgentUpdateState::Updating)
                .map(|u| u.agent)
                .collect(),
        };
        for target in &targets {
            if let Some(entry) = self.agent_updates.iter_mut().find(|u| u.agent == *target) {
                entry.state = AgentUpdateState::Updating;
                changed = true;
            }
        }
        if changed {
            self.emit_agent_updates();
        }
        for target in targets {
            let shared = shared.clone();
            self.rt.spawn(async move {
                let res = tokio::task::spawn_blocking(move || crate::agent::update(target))
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()));
                let mut st = shared.lock().await;
                if let Some(entry) = st.agent_updates.iter_mut().find(|u| u.agent == target) {
                    match res {
                        Ok((version, message)) => {
                            if version.is_some() {
                                entry.version = version;
                            }
                            entry.state = AgentUpdateState::Done { message };
                        }
                        Err(error) => {
                            entry.state = AgentUpdateState::Failed { error };
                        }
                    }
                    st.emit_agent_updates();
                }
            });
        }
    }

    pub fn fonts(&self) -> waddle_protocol::model::Fonts {
        self.settings.fonts.clone()
    }

    fn set_preferred_agent(&mut self, agent: Agent) {
        let local = crate::agent::installed();
        if !local.is_empty() && !local.contains(&agent) {
            return;
        }
        if self.settings.agent != agent {
            self.settings.agent = agent;
            let _ = crate::agent::set_preferred(agent);
            let settings = self.settings.clone();
            self.broadcast(ServerMsg::SettingsChanged { settings });
        }
    }

    fn set_preferred_mode(&mut self, mode: Option<String>) {
        let mode = mode.filter(|m| !m.is_empty() && m != "default");
        if self.settings.mode != mode {
            self.settings.mode = mode.clone();
            let _ = store::save_setting("mode", mode.map(Into::into).unwrap_or(serde_json::Value::Null));
            let settings = self.settings.clone();
            self.broadcast(ServerMsg::SettingsChanged { settings });
        }
    }

    /// Saves the dialog's picked projects as `last_projects` and moves them to the front of
    /// `recent_projects` (`waddle task new` changes neither).
    fn set_projects_used(&mut self, machine: Option<&str>, projects: Vec<String>) {
        let key = machine.unwrap_or("").to_string();
        let old_recent = self.settings.recent_projects.get(&key).map(Vec::as_slice).unwrap_or_default();
        let recent = projects::remember_recent(old_recent, &projects);
        let mut changed = false;
        if recent != old_recent {
            self.settings.recent_projects.insert(key.clone(), recent);
            if let Ok(value) = serde_json::to_value(&self.settings.recent_projects) {
                let _ = store::save_setting("recent_projects", value);
            }
            changed = true;
        }
        if self.settings.last_projects.get(&key) != Some(&projects) {
            self.settings.last_projects.insert(key, projects);
            if let Ok(value) = serde_json::to_value(&self.settings.last_projects) {
                let _ = store::save_setting("last_projects", value);
            }
            changed = true;
        }
        if changed {
            let settings = self.settings.clone();
            self.broadcast(ServerMsg::SettingsChanged { settings });
        }
    }

    fn open_content(&mut self, task: Option<&Path>, content: Content) {
        if let Some(pane) = self.layout.showing(&content) {
            self.layout.focus(pane);
        } else {
            match task {
                Some(task) => self.layout.show_task(task),
                None if !self.layout.tab().blank() => self.layout.new_tab(),
                None => {}
            }
            self.layout.place(content);
        }
        self.emit_layout();
    }

    fn create_bot(
        &mut self,
        shared: &SharedState,
        client: ClientId,
        name: String,
        agent: Agent,
        on: Option<String>,
        area: (f32, f32),
    ) {
        if !bots::valid_name(&name) {
            self.send_to(client, ServerMsg::BotError { message: "a bot name is a-z, 0-9 and -".into() });
            return;
        }
        if self.creating_bots.contains(&name) {
            self.send_to(client, ServerMsg::BotError { message: format!("{name} is already being created") });
            return;
        }
        self.refresh_bots();
        if let Some(existing) = self.bots.iter().find(|b| b.name == name) {
            let message = match &existing.machine {
                Some(m) => format!("{name} already exists on {m}"),
                None => format!("{name} already exists"),
            };
            self.send_to(client, ServerMsg::BotError { message });
            return;
        }
        if let Some(m) = &on {
            match self.listings.get(m) {
                Some(Ok(l)) if l.bots_dir.is_some() => {}
                Some(Ok(_)) => {
                    self.send_to(client, ServerMsg::BotError { message: format!("{m}: update waddle to create remote bots") });
                    return;
                }
                Some(Err(e)) => {
                    self.send_to(client, ServerMsg::BotError { message: e.clone() });
                    return;
                }
                None => {
                    self.send_to(client, ServerMsg::BotError { message: format!("{m} is not connected") });
                    return;
                }
            }
        }
        if !self.agents_on(on.as_deref()).contains(&agent) {
            let target = on.as_deref().unwrap_or("this machine");
            self.send_to(client, ServerMsg::BotError { message: format!("Selected agent is not available on {target}") });
            return;
        }
        let Some(m) = on else {
            match bots::create(&name, agent) {
                Ok(_) => {
                    self.set_preferred_agent(agent);
                    self.emit_bots();
                    self.layout.area = area;
                    self.open_bot(shared, &name);
                }
                Err(e) => self.send_to(client, ServerMsg::BotError { message: e }),
            }
            return;
        };
        self.creating_bots.insert(name.clone());
        let shared = shared.clone();
        self.rt.spawn(async move {
            let (m_bg, name_bg) = (m.clone(), name.clone());
            let res = tokio::task::spawn_blocking(move || machine::create_bot(&m_bg, &name_bg, agent))
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            let mut st = shared.lock().await;
            st.creating_bots.remove(&name);
            match res {
                Ok(_) => {
                    if let Some(Ok(listing)) = st.listings.get_mut(&m)
                        && !listing.bots.iter().any(|b| b.name == name)
                    {
                        listing.bots.push(BotInfo { name: name.clone(), agent, machine: Some(m.clone()), avatar: None, subtitle: None, timer: None });
                    }
                    st.emit_bots();
                    st.layout.area = area;
                    st.open_bot(&shared, &name);
                }
                Err(e) => st.send_to(client, ServerMsg::BotError { message: e }),
            }
        });
    }

    fn open_bot(&mut self, shared: &SharedState, name: &str) {
        let Some((id, created)) = self.bot_session(name) else { return };
        if (created || self.listed) && !self.live_or_starting(&id) {
            let resume = self.session(&id).is_some_and(|s| self.has_transcript(s));
            let _ = self.start_session(shared, &id, None, resume);
        }
        let task = self.session(&id).map(|s| s.folder().to_path_buf());
        self.open_content(task.as_deref(), Content::Chat(id));
    }

    /// The bot's chat, made when it has none (`true`), without starting it.
    fn bot_session(&mut self, name: &str) -> Option<(String, bool)> {
        let bot = self.bots.iter().find(|b| b.name == name).cloned();
        let existing = self
            .sessions
            .iter()
            .rev()
            .find(|s| {
                s.bot.as_deref() == Some(name)
                    && !s.archived
                    && bot.as_ref().is_none_or(|b| s.machine() == b.machine.as_deref())
            })
            .cloned();
        match existing {
            Some(s) => Some((s.id, false)),
            None => {
                let Some(cwd) = self.bot_folder(name) else {
                    self.broadcast(ServerMsg::Error { message: format!("Bot {name}: machine unavailable") });
                    return None;
                };
                let agent = bot.map(|b| b.agent).unwrap_or_else(|| bots::agent(name));
                let session = new_bot_session(name, cwd, agent, self.settings.mode.as_deref());
                let id = session.id.clone();
                let created = session.clone();
                self.sessions.push(session);
                store::save(&self.sessions);
                self.emit_sessions();
                if let Some(m) = created.machine().map(str::to_string) {
                    self.sync_remote_session(&created, machine::SessionPatch::upsert(&m, &created));
                }
                Some((id, true))
            }
        }
    }

    /// Sends a bot its scheduled prompt (see `schedules`): a running bot gets it after its turn,
    /// one that isn't running is started with it.
    fn run_scheduled(&mut self, shared: &SharedState, name: &str, prompt: &str) {
        let Some((id, _)) = self.bot_session(name) else { return };
        let queue = self.live_or_starting(&id) && self.session(&id).is_some_and(|s| !s.cli);
        let line = if queue {
            serde_json::json!({"type": "waddle_queue", "message": waddle_protocol::chat::user_message(prompt, &[])}).to_string()
        } else {
            prompt.to_string()
        };
        if let Err(e) = self.send_message(shared, &id, line, false) {
            self.broadcast(ServerMsg::Error { message: format!("Bot {name}: scheduled prompt: {e}") });
        }
    }

    fn handle_layout(&mut self, shared: &SharedState, op: LayoutOp) {
        match op {
            LayoutOp::Split { dir, area } => {
                self.layout.set_area(area);
                let from = self
                    .focused_folder()
                    .or(self.layout.tab().task.clone())
                    .unwrap_or_else(store::home);
                let claude = match self.layout.focused().1 {
                    Content::Chat(id) => self
                        .session(&id)
                        .filter(|s| s.agent == Agent::Claude && s.machine().is_none())
                        .and_then(|_| self.transcript_of(&id)),
                    _ => None,
                };
                let pane = self.layout.split(dir, Content::Empty);
                self.split_from.insert(pane, (from, claude));
                self.emit_layout();
            }
            LayoutOp::Choose { pane, agent } => {
                let task = self.layout.tab().task.clone();
                let (from, claude) = self.split_from.remove(&pane).unzip();
                let cwd = from.or(task.clone()).unwrap_or_else(store::home);
                let Some(agent) = agent else {
                    // A Claude chat's `from` is its session's cwd, where its claude started.
                    let claude = claude.flatten();
                    self.start_shell_with(shared, pane, move || {
                        let now = claude.and_then(|t| bridge::claude_cwd(&bridge::claude_config_dir(), &cwd, &t));
                        hc::shell(&now.unwrap_or(cwd))
                    }, |_, _, _| {});
                    return;
                };
                if task.is_none() {
                    return;
                }
                self.set_preferred_agent(agent);
                let id = self.add_chat(shared, cwd, task, agent);
                self.layout.set(pane, Content::Chat(id));
                self.layout.focus(pane);
                self.emit_layout();
            }
            LayoutOp::Open { task, content, area } => {
                self.layout.set_area(area);
                self.open_content(task.as_deref(), content);
            }
            LayoutOp::OpenTask { task, area } => {
                self.layout.set_area(area);
                if self.layout.task_focus(&task).is_some() {
                    self.layout.show_task(&task);
                    self.emit_layout();
                    return;
                }
                let latest = self
                    .sessions
                    .iter()
                    .filter(|s| !s.archived && s.bot.is_none() && s.folder() == task)
                    .max_by_key(|s| session_activity_ms(s))
                    .map(|s| s.id.clone());
                match latest {
                    Some(id) => self.open_content(Some(&task), Content::Chat(id)),
                    None => {
                        let machine = machine::split(&task).0;
                        if self.agents_on(machine).is_empty() {
                            self.layout.show_task(&task);
                            self.emit_layout();
                        } else {
                            let agent = self.default_agent_on(machine);
                            let id = self.add_chat(shared, self.cwd_in(&task), Some(task.clone()), agent);
                            self.layout.show_task(&task);
                            self.layout.place(Content::Chat(id));
                            self.emit_layout();
                        }
                    }
                }
            }
            LayoutOp::OpenSubagent { session, tool, area } => {
                self.layout.set_area(area);
                let content = Content::Subagent { session: session.clone(), tool };
                let pane = self.layout.showing(&content).unwrap_or_else(|| {
                    let chat = self
                        .layout
                        .showing(&Content::Chat(session))
                        .unwrap_or(self.layout.tab().focus);
                    self.layout.split_beside(chat, Dir::Right, content)
                });
                self.layout.focus(pane);
                self.emit_layout();
            }
            LayoutOp::OpenReview { session, turn, area } => {
                self.layout.set_area(area);
                let content = Content::Review { session: session.clone(), turn };
                let pane = if let Some(pane) = self.layout.showing(&content) {
                    self.layout.set(pane, content);
                    pane
                } else {
                    let chat = self
                        .layout
                        .showing(&Content::Chat(session))
                        .unwrap_or(self.layout.tab().focus);
                    self.layout.split_beside(chat, Dir::Right, content)
                };
                self.layout.focus(pane);
                self.emit_layout();
            }
            LayoutOp::RunCode { session, code, area } => {
                self.layout.set_area(area);
                let Some(session) = self.session(&session).cloned() else { return };
                let chat = self.pane_beside(Some(&session));
                let pane = self.layout.split_beside(chat, Dir::Right, Content::Empty);
                self.layout.focus(pane);
                self.emit_layout();
                self.run_code(shared, pane, &session, code);
            }
            LayoutOp::OpenBot { name, area } => {
                self.layout.set_area(area);
                self.open_bot(shared, &name);
            }
            LayoutOp::AddAgent { task, agent, area } => {
                self.layout.set_area(area);
                let machine = machine::split(&task).0;
                let agent = match agent {
                    Some(a) => {
                        self.set_preferred_agent(a);
                        a
                    }
                    None => self.default_agent_on(machine),
                };
                let id = self.add_chat(shared, self.cwd_in(&task), Some(task.clone()), agent);
                self.layout.show_task(&task);
                self.layout.place(Content::Chat(id));
                self.emit_layout();
            }
            LayoutOp::AddTerminal { task, area } => {
                self.layout.set_area(area);
                let cwd = self.cwd_in(&task);
                self.layout.show_task(&task);
                let pane = self.layout.place(Content::Empty);
                self.emit_layout();
                self.start_shell(shared, pane, cwd);
            }
            LayoutOp::AddPane { task, area } => {
                self.layout.set_area(area);
                let from = self.cwd_in(&task);
                self.layout.show_task(&task);
                let pane = self.layout.place(Content::Empty);
                self.split_from.entry(pane).or_insert((from, None));
                self.emit_layout();
            }
            LayoutOp::ShellTab { machine } => {
                self.layout.new_tab();
                let pane = self.layout.tab().focus;
                self.emit_layout();
                self.start_shell_home(shared, pane, machine);
            }
            LayoutOp::Focus { pane } => {
                self.layout.focus(pane);
                self.emit_layout();
            }
            LayoutOp::FocusToward { dx, dy } => {
                self.layout.focus_toward(dx, dy);
                self.emit_layout();
            }
            LayoutOp::Resize { dir, delta } => {
                self.layout.resize(dir, delta);
                self.emit_layout();
            }
            LayoutOp::SetRatio { path, ratio } => {
                self.layout.set_ratio(&path, ratio);
                self.emit_layout();
            }
            LayoutOp::MovePane { pane, target, drop } => {
                if self.layout.move_pane(pane, target, drop) {
                    self.emit_layout();
                }
            }
            LayoutOp::Fold { pane, focus } => {
                self.layout.fold(pane);
                if let Some(focus) = focus { self.layout.focus(focus) }
                self.emit_layout();
            }
            LayoutOp::Pin { pane, on } => {
                self.layout.pin(pane, on);
                self.emit_layout();
            }
            LayoutOp::StepTask { by, nth } => {
                let tasks = self.tasks_ordered();
                if tasks.is_empty() { return }
                let at = self
                    .layout
                    .tab()
                    .task
                    .as_ref()
                    .and_then(|t| tasks.iter().position(|x| x == t));
                let i = match (nth, at) {
                    (Some(n), _) if n < tasks.len() => n,
                    (Some(_), _) => return,
                    (None, Some(i)) => (i as isize + by).rem_euclid(tasks.len() as isize) as usize,
                    (None, None) => 0,
                };
                self.layout.show_task(&tasks[i]);
                self.emit_layout();
            }
            LayoutOp::Close { what } => {
                let panes = match what {
                    Closing::Pane => vec![self.layout.focused()],
                    Closing::Tab => {
                        let mut p = Vec::new();
                        self.layout.tab().root.panes(&mut p);
                        p
                    }
                };
                let chats: Vec<String> = panes
                    .iter()
                    .filter_map(|p| match &p.1 {
                        Content::Chat(id) => Some(id.clone()),
                        _ => None,
                    })
                    .collect();
                self.end_owned(shared, &panes);
                for id in &chats {
                    self.retire_session(shared, id);
                }
                if !chats.is_empty() {
                    self.emit_sessions();
                }
                match what {
                    Closing::Pane => self.layout.close(),
                    Closing::Tab => self.layout.close_tab(),
                }
                self.emit_layout();
            }
            LayoutOp::MarkSeen { content } => match content {
                Content::Chat(id) => {
                    let Some(t) = self.session_terms.get(&id).filter(|t| t.word() == "done") else {
                        return;
                    };
                    let seen = Some((t.address.clone(), t.turn));
                    let updated = self.sessions.iter_mut().find(|s| s.id == id).and_then(|s| {
                        if s.seen == seen { return None }
                        s.seen = seen.clone();
                        Some(s.clone())
                    });
                    if let Some(session) = updated {
                        store::save(&self.sessions);
                        self.emit_sessions();
                        if let (Some(m), Some(seen)) = (session.machine().map(str::to_string), seen) {
                            let sid = session.id.clone();
                            self.sync_remote_session(&session, machine::SessionPatch::set_seen(&m, sid, seen));
                        }
                    }
                }
                Content::Terminal { address, .. } => {
                    let Some(t) = self
                        .others
                        .iter()
                        .find(|t| t.address == address && t.word() == "done")
                    else {
                        return;
                    };
                    if self.layout.seen.insert(address, t.turn) != Some(t.turn) {
                        self.emit_layout();
                    }
                }
                _ => {}
            },
        }
    }

    fn send_message(&mut self, shared: &SharedState, id: &str, line: String, force: bool) -> Result<(), String> {
        let Some(existing) = self.session(id).cloned() else {
            return Err("This chat is gone; its message was not sent".into());
        };
        if !self.listed {
            return Err("hc has not listed its terminals yet; the message was not sent".into());
        }
        // Validate remote machine reachability before mutating a draft session into a titled one.
        if !self.live_or_starting(id) || line.len() > 64 * 1024 {
            self.state_of(&existing)?;
        }
        let mut titled_session = None;
        if let Some(s) = self.sessions.iter_mut().find(|s| s.id == id)
            && s.title.is_empty()
        {
            s.title = title_of(&line);
            titled_session = Some(s.clone());
            store::save(&self.sessions);
        }
        if let Some(session) = titled_session {
            self.emit_sessions();
            if let Some(m) = session.machine().map(str::to_string) {
                self.sync_remote_session(&session, machine::SessionPatch::upsert(&m, &session));
            }
        }
        let session = self.session(id).expect("found above").clone();
        if self.live_or_starting(id) {
            let name = hc::session_address(&session);
            let line = if line.len() > 64 * 1024 {
                // Only a bridge reads the spooled file back (see `bridge::to_input_line`).
                if session.cli { return Err("Message too large to paste into the agent's CLI".into()) }
                let state = self.state_of(&session)?;
                let path = store::spool_path(&state, id);
                machine::write(&path, line.as_bytes()).map_err(|e| format!("message not sent: {e}"))?;
                serde_json::json!({"type": "waddle_file", "path": machine::split(&path).1}).to_string()
            } else {
                line
            };
            spawn_hc_bg(shared, &self.rt, move || hc::send(&name, &line, force));
            Ok(())
        } else {
            let resume = self.has_transcript(&session);
            self.start_session(shared, id, Some(line), resume)
        }
    }

    /// Gives a chat the owner's title and records it where the agent would otherwise bring back
    /// its own: claude keeps a conversation's title in its transcript (see `follows_rename`), set
    /// through `rename_session` while Waddle's chat runs claude, else written there on this
    /// machine; a Codex or Antigravity chat's transcript holds the title its agent reported, which
    /// an open chat view sends back (`SetAutoTitle`).
    fn rename(&mut self, shared: &SharedState, id: &str, title: &str) {
        let Some(s) = self.sessions.iter_mut().find(|s| s.id == id) else { return };
        if title.is_empty() || (s.titled && s.title == title) { return }
        s.title = title.to_string();
        s.titled = true;
        let session = s.clone();
        store::save(&self.sessions);
        self.emit_sessions();
        self.sync_remote_session(
            &session,
            machine::SessionPatch::SetTitle { id: id.into(), title: title.into(), titled: true, only_if_untitled: false },
        );
        let claude = session.agent == Agent::Claude;
        if claude && !session.cli && self.live_or_starting(id) {
            let line = serde_json::json!({
                "type": "control_request",
                "request_id": bridge::new_uuid(),
                "request": {"subtype": "rename_session", "title": title, "source": "host"},
            });
            let _ = self.send_message(shared, id, line.to_string(), true);
            return;
        }
        if session.machine().is_some() || (!claude && session.cli) { return }
        let Some(path) = self.transcript_of(id) else { return };
        let (title, cwd) = (title.to_string(), session.cwd.clone());
        self.rt.spawn_blocking(move || {
            let written = match claude {
                true => super::transcripts::history(&path, u64::MAX)
                    .and_then(|(_, tail)| bridge::latest_claude_transcript(&bridge::claude_config_dir(), &cwd, &tail))
                    .map(|log| titles::write_claude_title(&log, &title)),
                false => Some(std::fs::OpenOptions::new().append(true).open(&path).and_then(|mut f| {
                    let line = serde_json::json!({"type": "waddle", "event": "title", "title": title});
                    std::io::Write::write_all(&mut f, format!("{line}\n").as_bytes())
                })),
            };
            if let Some(Err(e)) = written {
                eprintln!("waddle serve: rename {}: {e}", path.display());
            }
        });
    }

    /// Drops a message claude never took in: a running bridge logs it `dropped` (and lets go of
    /// it if it still holds it); for a chat that isn't running, or runs in the agent's CLI, the
    /// server appends that line to the transcript itself, on this machine only.
    fn drop_unsent(&mut self, shared: &SharedState, id: &str, uuid: &str) {
        let Some(session) = self.session(id).cloned() else { return };
        if self.live_or_starting(id) && !session.cli {
            let line = serde_json::json!({"type": "waddle_queue_drop", "uuid": uuid}).to_string();
            if let Err(e) = self.send_message(shared, id, line, true) { eprintln!("waddle serve: drop {uuid}: {e}") }
            return;
        }
        if session.machine().is_some() { return }
        let Some(path) = self.transcript_of(id) else { return };
        let line = format!("{}\n", serde_json::json!({"type": "waddle", "event": "dropped", "uuid": uuid}));
        self.rt.spawn_blocking(move || {
            let appended = std::fs::OpenOptions::new().append(true).open(&path)
                .and_then(|mut f| std::io::Write::write_all(&mut f, line.as_bytes()));
            if let Err(e) = appended { eprintln!("waddle serve: drop in {}: {e}", path.display()) }
        });
    }

    fn set_option(&mut self, shared: &SharedState, id: &str, option: SessionOption, value: Option<String>) {
        let (request, updated_value, preferred_mode, changed, session) = {
            let Some(s) = self.sessions.iter_mut().find(|s| s.id == id) else { return };
            let mut preferred_mode = None;
            let (request, updated_value, changed) = match option {
                SessionOption::Model => {
                    let changed = s.model != value;
                    s.model = value.clone();
                    (
                        serde_json::json!({"subtype": "set_model", "model": value.as_deref().unwrap_or("default")}),
                        value,
                        changed,
                    )
                }
                SessionOption::Effort => {
                    let changed = s.effort != value;
                    s.effort = value.clone();
                    (
                        serde_json::json!({"subtype": "apply_flag_settings", "settings": {"effortLevel": value}}),
                        value,
                        changed,
                    )
                }
                SessionOption::Mode => {
                    let normalized = s.agent.normalize_mode(value.as_deref());
                    let changed = s.mode != normalized;
                    s.mode = normalized.clone();
                    preferred_mode = Some(normalized.clone());
                    (
                        serde_json::json!({"subtype": "set_permission_mode", "mode": normalized.as_deref().unwrap_or("default")}),
                        normalized,
                        changed,
                    )
                }
            };
            (request, updated_value, preferred_mode, changed, s.clone())
        };
        if changed {
            store::save(&self.sessions);
            self.emit_sessions();
            self.sync_remote_session(
                &session,
                machine::SessionPatch::SetOption { id: session.id.clone(), option, value: updated_value },
            );
        }
        if let Some(mode) = preferred_mode {
            self.set_preferred_mode(mode);
        }
        // A CLI takes the change at its next start; the request is the bridge's protocol.
        if changed && self.live_or_starting(id) && self.session(id).is_some_and(|s| !s.cli) {
            let line = serde_json::json!({
                "type": "control_request",
                "request_id": bridge::new_uuid(),
                "request": request,
            });
            let _ = self.send_message(shared, id, line.to_string(), true);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn create_task(
        &mut self,
        shared: &SharedState,
        text: String,
        images: Vec<(String, Vec<u8>)>,
        agent: Agent,
        model: Option<String>,
        effort: Option<String>,
        mode: Option<String>,
        on: Option<String>,
        projects: Vec<String>,
        area: Option<(f32, f32)>,
        reply: Option<std::sync::mpsc::SyncSender<Result<control::Created, String>>>,
    ) {
        let model = chosen(model);
        let effort = chosen(effort);
        let mode = agent.normalize_mode(mode.as_deref());
        let projects = clean_projects(projects);
        let taken: Vec<String> = on
            .as_ref()
            .and_then(|m| self.listings.get(m)?.as_ref().ok())
            .map(|l| l.tasks.iter().map(|t| projects::name(&t.0)).collect())
            .unwrap_or_default();
        self.next_pending += 1;
        let id = self.next_pending;
        let title = text.lines().next().unwrap_or_default().to_string();
        self.pending.push(PendingTask {
            id,
            text: text.clone(),
            images: images.clone(),
            title,
            agent,
            model: model.clone(),
            effort: effort.clone(),
            mode: mode.clone(),
            machine: on.clone(),
            projects: projects.clone(),
            error: None,
        });
        self.emit_pending();
        let shared = shared.clone();
        self.rt.spawn(async move {
            let asked = text.clone();
            let on_bg = on.clone();
            let projects_bg = projects.clone();
            let made = tokio::task::spawn_blocking(move || match &on_bg {
                None => planner::plan(agent, &asked, &projects_bg, projects::taken)
                    .and_then(|slug| projects::create_task(&slug))
                    .and_then(|dir| {
                        if let Err(e) = projects::write_projects(&dir, &projects_bg) {
                            let _ = std::fs::remove_dir(&dir);
                            return Err(e);
                        }
                        Ok(dir)
                    }),
                Some(m) => planner::plan(agent, &asked, &projects_bg, |slug| taken.iter().any(|t| t == slug))
                    .and_then(|slug| machine::create_task(m, &slug, &projects_bg)),
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            let mut st = shared.lock().await;
            match made {
                Ok(dir) => {
                    st.pending.retain(|p| p.id != id);
                    st.emit_pending();
                    st.add_task(&dir);
                    if let Some(area) = area {
                        st.layout.area = area;
                    }
                    let cwd = st.cwd_in(&dir);
                    let chat_id = st.new_chat(cwd, Some(dir.clone()), agent, model, effort, mode.as_deref());
                    if let Some(reply) = &reply {
                        let _ = reply.send(Ok(control::Created { task: dir.clone(), session: chat_id.clone() }));
                    }
                    st.layout.show_task(&dir);
                    st.layout.place(Content::Chat(chat_id.clone()));
                    st.emit_layout();
                    let line = if images.is_empty() { text } else { image_message(&text, &images) };
                    let _ = st.send_message(&shared, &chat_id, line, false);
                }
                Err(e) => {
                    if let Some(reply) = &reply {
                        let _ = reply.send(Err(e.clone()));
                    }
                    if let Some(p) = st.pending.iter_mut().find(|p| p.id == id) {
                        p.error = Some(e);
                    }
                    st.emit_pending();
                }
            }
        });
    }

    /// Shows a task folder just made, before the next folder scan finds it.
    fn add_task(&mut self, dir: &Path) {
        if let (Some(m), _) = machine::split(dir)
            && let Some(Ok(listing)) = self.listings.get_mut(m)
        {
            listing.tasks.push((dir.to_path_buf(), vec![]));
        }
        self.load_folders();
        self.reviews.insert(dir.to_path_buf(), vec![]);
        self.emit_tasks();
        self.broadcast(ServerMsg::ReviewsChanged { task: dir.to_path_buf(), repos: vec![] });
    }

    /// Adds a chat to session `caller`'s task as "New pane" on a task card does, in the task folder,
    /// and shows it beside the caller's pane as `place_split` does. With a prompt it starts with
    /// that as its first message.
    fn open_chat(&mut self, shared: &SharedState, caller: &str, chat: control::NewChat) -> Result<control::Opened, String> {
        let caller = self.session(caller).cloned().ok_or("this session is not one of Waddle's")?;
        let task = caller.task.clone().ok_or("this chat is not in a task")?;
        let agent = chat.agent.unwrap_or_else(|| self.default_agent_on(machine::split(&task).0));
        let mode = chosen(chat.mode).or_else(|| self.settings.mode.clone());
        let id = self.new_chat(task.clone(), Some(task), agent, chosen(chat.model), chosen(chat.effort), mode.as_deref());
        let pane = self.pane_beside(Some(&caller));
        let dir = if chat.down { Dir::Down } else { Dir::Right };
        self.layout.split_beside(pane, dir, Content::Chat(id.clone()));
        self.emit_layout();
        match chat.prompt {
            Some(text) => self.send_message(shared, &id, text, false)?,
            None if self.settings.agent_cli => self.start_session(shared, &id, None, false)?,
            None => {}
        }
        let address = hc::session_address(self.session(&id).expect("made above"));
        Ok(control::Opened { session: id, address })
    }

    /// Removes the task's folder and worktrees (`machine::remove_task`), then ends its sessions and
    /// closes its tab. `waddle task remove` gets its answer before that and the sessions end once
    /// it has hung up, so a caller in one of them still prints the result.
    fn remove_task(&mut self, shared: &SharedState, remover: Remover, task: PathBuf, trash_leftovers: bool) {
        if !projects::is_task_folder(&task) {
            remover.fail(self, format!("Not a task folder: {}", task.display()));
            return;
        }
        if !trash_leftovers {
            let leftovers = machine::leftovers(&task);
            if !leftovers.is_empty() {
                match remover {
                    Remover::Client(client) => self.send_to(client, ServerMsg::TaskLeftovers { task, leftovers }),
                    Remover::Control(r) => {
                        let _ = r.result.send(Err(format!(
                            "{} holds {}; pass --trash-leftovers to move them to the trash",
                            task.display(),
                            leftovers.join(", ")
                        )));
                    }
                    automation => automation.fail(self, format!("the task folder holds {}", leftovers.join(", "))),
                }
                return;
            }
        }
        let gone = task.clone();
        let shared = shared.clone();
        self.rt.spawn(async move {
            let res = tokio::task::spawn_blocking(move || machine::remove_task(&gone, trash_leftovers))
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            let closed = {
                let mut st = shared.lock().await;
                if res.is_ok() {
                    for listing in st.listings.values_mut().flatten() {
                        listing.tasks.retain(|t| t.0 != task);
                    }
                }
                st.load_folders();
                st.emit_tasks();
                match (res, remover) {
                    (Err(e), remover) => return remover.fail(&mut st, format!("Remove task: {e}")),
                    (Ok(()), Remover::Client(_) | Remover::Automation { .. }) => None,
                    (Ok(()), Remover::Control(r)) => {
                        let _ = r.result.send(Ok(task.clone()));
                        Some(r.closed)
                    }
                }
            };
            if let Some(closed) = closed {
                let _ = closed.recv().await;
            }
            shared.lock().await.end_task(&shared, &task);
        });
    }

    /// Ends a removed task's sessions and closes its tab.
    fn end_task(&mut self, shared: &SharedState, task: &Path) {
        let ids: Vec<String> = self
            .sessions
            .iter()
            .filter(|s| !s.archived && s.folder() == task)
            .map(|s| s.id.clone())
            .collect();
        for id in &ids {
            self.retire_session(shared, id);
            for (_, pane, content) in self.layout.all() {
                if matches!(&content, Content::Chat(s) | Content::Subagent { session: s, .. } | Content::Review { session: s, .. } if s == id) {
                    self.layout.set(pane, Content::Empty);
                }
            }
        }
        if !ids.is_empty() {
            self.emit_sessions();
        }
        if self.layout.tab().task.as_deref() == Some(task) || self.layout.task_focus(task).is_some() {
            self.layout.show_task(task);
            let mut panes = Vec::new();
            self.layout.tab().root.panes(&mut panes);
            self.end_owned(shared, &panes);
            self.layout.close_tab();
        }
        self.layout.split_tasks.retain(|_, t| t != task);
        self.emit_layout();
        self.reviews.remove(task);
    }

    fn remove_bot(&mut self, shared: &SharedState, name: String) {
        if !bots::valid_name(&name) {
            self.broadcast(ServerMsg::Error { message: format!("Remove bot {name}: invalid name") });
            return;
        }
        let bot_machine = match self.bots.iter().find(|b| b.name == name) {
            Some(b) => b.machine.clone(),
            None => self
                .sessions
                .iter()
                .rev()
                .find(|s| s.bot.as_deref() == Some(&name) && !s.archived)
                .and_then(|s| s.machine().map(String::from)),
        };
        let ids: Vec<String> = self
            .sessions
            .iter()
            .filter(|s| {
                s.bot.as_deref() == Some(&name)
                    && !s.archived
                    && s.machine() == bot_machine.as_deref()
            })
            .map(|s| s.id.clone())
            .collect();
        let live: Vec<String> = ids
            .iter()
            .filter_map(|id| self.session_terms.get(id).filter(|t| t.live()).map(|t| t.address.clone()))
            .collect();
        let gone = name.clone();
        let on_bg = bot_machine.clone();
        let shared = shared.clone();
        self.rt.spawn(async move {
            let res = tokio::task::spawn_blocking(move || {
                for address in live { hc::kill(&address).ok(); }
                machine::remove_bot(on_bg.as_deref(), &gone)
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            let mut st = shared.lock().await;
            match res {
                Err(e) => st.broadcast(ServerMsg::Error { message: format!("Remove bot {name}: {e}") }),
                Ok(()) => {
                    if let Some(m) = &bot_machine
                        && let Some(Ok(listing)) = st.listings.get_mut(m)
                    {
                        listing.bots.retain(|b| b.name != name);
                    }
                    let mut archived_sessions = Vec::new();
                    for s in st.sessions.iter_mut().filter(|s| ids.contains(&s.id)) {
                        if !s.archived {
                            s.archived = true;
                            archived_sessions.push(s.clone());
                        }
                    }
                    store::save(&st.sessions);
                    for session in archived_sessions {
                        let sid = session.id.clone();
                        st.sync_remote_session(&session, machine::SessionPatch::SetArchived { id: sid, archived: true });
                    }
                    for (_, pane, content) in st.layout.all() {
                        if matches!(&content, Content::Chat(s) | Content::Subagent { session: s, .. } | Content::Review { session: s, .. } if ids.contains(s)) {
                            st.layout.set(pane, Content::Empty);
                        }
                    }
                    st.emit_sessions();
                    st.emit_bots();
                    st.emit_layout();
                }
            }
        });
    }
}

/// A model, effort or mode as picked; none for blank or "default".
fn chosen(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty() && s != "default")
}

/// Sets where session `id` runs (see `Session::cli`); true when that changed for one that can
/// switch (see `Session::can_switch_mode`).
fn set_cli(sessions: &mut [Session], id: &str, cli: bool) -> bool {
    let Some(s) = sessions.iter_mut().find(|s| s.id == id && s.can_switch_mode() && s.cli != cli) else { return false };
    s.cli = cli;
    true
}

fn spawn_hc_bg(
    shared: &SharedState,
    rt: &tokio::runtime::Handle,
    f: impl FnOnce() -> Result<(), String> + Send + 'static,
) {
    let shared = shared.clone();
    rt.spawn(async move {
        let res = tokio::task::spawn_blocking(f).await.unwrap_or_else(|e| Err(e.to_string()));
        if let Err(e) = res {
            let mut st = shared.lock().await;
            st.broadcast(ServerMsg::Error { message: e });
        }
    });
}

enum RemoteFetch {
    Chunk(crate::server::transcripts::RemoteCursor, crate::server::transcripts::Chunk),
    Lines(crate::server::transcripts::RemoteCursor, Vec<u8>),
}

/// Polls one remote transcript off the state lock via `waddle remote transcript`, falling back to
/// line-offset `hc file read` when the remote binary predates `waddle remote transcript`.
fn spawn_remote_transcript_poll(
    shared: SharedState,
    rt: &tokio::runtime::Handle,
    session: String,
    machine_name: String,
    remote_path: PathBuf,
    cursors: Vec<crate::server::transcripts::RemoteCursor>,
    machine_is_legacy: bool,
) {
    rt.spawn(async move {
        let m_fetch = machine_name.clone();
        let (results, mark_legacy) = tokio::task::spawn_blocking(move || {
            let mut out = Vec::new();
            let mut legacy = machine_is_legacy;
            let mut saw_unsupported = false;
            for cursor in cursors {
                if legacy || cursor.legacy_lines {
                    let bytes = crate::chat::fetch(&m_fetch, &remote_path, cursor.offset);
                    if !bytes.is_empty() {
                        out.push(RemoteFetch::Lines(cursor, bytes));
                    }
                    continue;
                }
                match machine::transcript_read(
                    &m_fetch,
                    &remote_path,
                    cursor.offset,
                    cursor.cut,
                    cursor.carried.clone(),
                ) {
                    Ok(Some(chunk)) => out.push(RemoteFetch::Chunk(cursor, chunk)),
                    Ok(None) => {}
                    Err(machine::RemoteTranscriptError::Unsupported) => {
                        legacy = true;
                        saw_unsupported = true;
                        let bytes = crate::chat::fetch(&m_fetch, &remote_path, cursor.offset);
                        if !bytes.is_empty() {
                            out.push(RemoteFetch::Lines(cursor, bytes));
                        }
                    }
                    Err(machine::RemoteTranscriptError::Failed(_)) => {}
                }
            }
            (out, saw_unsupported)
        })
        .await
        .unwrap_or_default();

        let mut st = shared.lock().await;
        if mark_legacy {
            st.transcripts.mark_legacy_machine(&machine_name);
        }
        for item in results {
            match item {
                RemoteFetch::Chunk(cursor, chunk) => st.transcripts.apply_remote_chunk(&session, &cursor, chunk),
                RemoteFetch::Lines(cursor, bytes) => st.transcripts.apply_remote_lines(&session, &cursor, &bytes),
            }
        }
        st.transcripts.finish_remote_poll(&session);
    });
}

fn spawn_background_loops(
    shared: SharedState,
    dirty: Arc<AtomicBool>,
    mut remote_patch_rx: mpsc::UnboundedReceiver<(String, String, machine::SessionPatch)>,
    mut sudo_pub_rx: mpsc::UnboundedReceiver<Vec<SudoRequest>>,
    rt: tokio::runtime::Handle,
) {
    // 1. hc::watch + control::listen (waddle.sock & relayed remote splits / sudo docs)
    let (ctrl_tx, ctrl_rx) = async_channel::unbounded();
    let (sudo_sync_tx, mut sudo_sync_rx) = mpsc::unbounded_channel::<String>();
    let relayed = ctrl_tx.clone();
    let sudo_watch = sudo_sync_tx.clone();
    let flag = dirty.clone();
    hc::watch(move |event| {
        flag.store(true, Ordering::Relaxed);
        if let Some(m) = control::relayed(event) {
            for split in control::take(&m).unwrap_or_default() {
                relayed.send_blocking(control::Request::Split(split)).ok();
            }
        }
        if let Some(m) = control::relayed_sudo(event) {
            let _ = sudo_watch.send(m);
        }
        true
    });
    if let Err(e) = control::listen(ctrl_tx) {
        eprintln!("waddle serve: control socket: {e}");
    }
    let st_ctrl = shared.clone();
    rt.spawn(async move {
        while let Ok(req) = ctrl_rx.recv().await {
            match req {
                control::Request::Split(split) => {
                    let mut st = st_ctrl.lock().await;
                    st.place_split(split);
                }
                control::Request::Replacing { address, reply } => {
                    st_ctrl.lock().await.replacing.insert(address);
                    let _ = reply.send(());
                }
                control::Request::Todos => st_ctrl.lock().await.reload_todos(),
                control::Request::List { all, reply } => {
                    let st = st_ctrl.lock().await;
                    let _ = reply.send(st.listed_sessions(all));
                }
                control::Request::Panes { session, reply } => {
                    let _ = reply.send(st_ctrl.lock().await.listed_panes(&session));
                }
                control::Request::Session { patch, reply } => {
                    let mut st = st_ctrl.lock().await;
                    st.apply_incoming_session_patch(patch);
                    let _ = reply.send(());
                }
                control::Request::NewTask { task, reply } => {
                    let mut st = st_ctrl.lock().await;
                    let agent = task.agent.unwrap_or(st.settings.agent);
                    let mode = task.mode.or_else(|| st.settings.mode.clone());
                    let (text, model, effort, projects) = (task.prompt, task.model, task.effort, task.projects);
                    st.create_task(&st_ctrl, text, vec![], agent, model, effort, mode, None, projects, None, Some(reply));
                }
                control::Request::NewChat { session, chat, reply } => {
                    let mut st = st_ctrl.lock().await;
                    let _ = reply.send(st.open_chat(&st_ctrl, &session, chat));
                }
                control::Request::RemoveTask { task, session, trash_leftovers, reply } => {
                    let mut st = st_ctrl.lock().await;
                    let task = task.or_else(|| {
                        session.as_deref().and_then(|id| st.session(id)).map(|s| s.folder().to_path_buf())
                    });
                    match task {
                        Some(task) => st.remove_task(&st_ctrl, Remover::Control(reply), task, trash_leftovers),
                        None => {
                            let _ = reply.result.send(Err("this session is not one of Waddle's".into()));
                        }
                    }
                }
                control::Request::TaskMeta { field, session, dir, value, reply } => {
                    let mut st = st_ctrl.lock().await;
                    let res = match st.task_of(session.as_deref(), &dir) {
                        Some(task) => st.set_task_meta(field, &task, value.as_deref()).map(|()| task),
                        None => Err("not in a task; run it from a task's chat or folder".into()),
                    };
                    let _ = reply.send(res);
                }
                control::Request::Show { session, images, reply } => {
                    let _ = reply.send(st_ctrl.lock().await.show_images(session.as_deref(), &images));
                }
                control::Request::SudoAnswer { id, allow, reply } => {
                    st_ctrl.lock().await.answer_sudo(&st_ctrl, &id, allow);
                    let _ = reply.send(());
                }
            }
        }
    });

    // 1a. Publish local `pending_sudo` to `waddle-sudo` hc doc (strictly ordered, coalesced).
    rt.spawn(async move {
        while let Some(mut latest) = sudo_pub_rx.recv().await {
            while let Ok(newer) = sudo_pub_rx.try_recv() {
                latest = newer;
            }
            let _ = tokio::task::spawn_blocking(move || control::publish_sudo(&latest)).await;
        }
    });

    // 1a-2. Pull updated `waddle-sudo` docs from peer machines on hc doc events or reconnect.
    let st_sudo = shared.clone();
    rt.spawn(async move {
        while let Some(machine) = sudo_sync_rx.recv().await {
            let m_bg = machine.clone();
            if let Ok(Ok(reqs)) = tokio::task::spawn_blocking(move || control::read_sudo(&m_bg)).await {
                st_sudo.lock().await.apply_remote_sudo(machine, reqs);
            }
        }
    });

    // 1b. Remote session metadata patches (FIFO per server so creates land before edits)
    let st_patch = shared.clone();
    rt.spawn(async move {
        while let Some((machine, session_id, patch)) = remote_patch_rx.recv().await {
            let was_upsert = matches!(patch, machine::SessionPatch::Upsert { .. });
            let m_bg = machine.clone();
            let res = tokio::task::spawn_blocking(move || machine::patch_session(&m_bg, &patch))
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            let mut st = st_patch.lock().await;
            st.finish_remote_session_op(&session_id, was_upsert, res.is_ok());
            if let Err(e) = res {
                st.broadcast(ServerMsg::Error { message: format!("Sync session on {machine}: {e}") });
            }
        }
    });

    // 2. hc refresh loop (250 ms when dirty, else every 10 s)
    let st_hc = shared.clone();
    rt.spawn(async move {
        let mut ticks = 0u64;
        loop {
            ticks += 1;
            if dirty.swap(false, Ordering::Relaxed) || ticks.is_multiple_of(40) {
                let list = tokio::task::spawn_blocking(hc::list).await.unwrap_or_else(|e| Err(e.to_string()));
                let mut st = st_hc.lock().await;
                let prev_folders = st.folders.clone();
                let prev_links = st.links.clone();
                st.load_folders();
                if st.folders != prev_folders || st.links != prev_links {
                    st.emit_tasks();
                }
                if st.refresh_bots() {
                    let bots = st.bots.clone();
                    st.broadcast(ServerMsg::BotsChanged { bots });
                }
                st.review_new_repos(&st_hc);
                match list {
                    Ok(list) => {
                        st.apply_terminals(list);
                        let terms = st.all_terminals.clone();
                        let listed = st.listed;
                        st.broadcast(ServerMsg::TerminalsChanged { terminals: terms, listed });
                        st.name_chats(&st_hc);
                        st.notify_changes();
                        st.settle_panes();
                    }
                    Err(e) => st.broadcast(ServerMsg::Error { message: format!("hc: {e}") }),
                }
            } else if ticks.is_multiple_of(8) {
                // Titles are picked up every 2 s rather than on each change: a shell sets one per
                // command and an agent CLI can animate its title.
                let mut st = st_hc.lock().await;
                if st.refill_titles() {
                    let (terminals, listed) = (st.all_terminals.clone(), st.listed);
                    st.broadcast(ServerMsg::TerminalsChanged { terminals, listed });
                }
                st.prune_expired_remote_sudo();
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    });

    // 3. Connected machines listing (every 10 s)
    let st_mach = shared.clone();
    let sudo_mach = sudo_sync_tx.clone();
    rt.spawn(async move {
        loop {
            let poll_started = Instant::now();
            let listings: Vec<(String, Result<machine::Listing, String>)> =
                tokio::task::spawn_blocking(|| {
                    hc::machines()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|m| {
                            let l = machine::listing(&m);
                            (m, l)
                        })
                        .collect()
                })
                .await
                .unwrap_or_default();
            {
                let (local_projects, claude_models) =
                    tokio::task::spawn_blocking(|| (projects::scan_projects(), store::claude_models()))
                        .await
                        .unwrap_or_default();
                let mut st = st_mach.lock().await;
                let prev_projects = std::mem::replace(&mut st.projects, local_projects);
                let prev_models = std::mem::replace(&mut st.claude_models, claude_models);
                let had_listings = !st.listings.is_empty();
                let has_listings = !listings.is_empty();
                for (m, listing) in &listings {
                    match (listing, st.listings.get(m)) {
                        (Err(e), Some(Err(before))) if e == before => {}
                        (Err(e), _) => st.broadcast(ServerMsg::Error { message: e.clone() }),
                        (Ok(_), None) => {
                            let m_split = m.clone();
                            spawn_hc_bg(&st_mach, &st.rt, move || control::take(&m_split).map(|_| ()));
                            let _ = sudo_mach.send(m.clone());
                        }
                        _ => {}
                    }
                }
                st.listings = listings.into_iter().collect();
                let connected: HashSet<String> = st
                    .listings
                    .iter()
                    .filter(|(_, res)| res.is_ok())
                    .map(|(m, _)| m.clone())
                    .collect();
                let had_remote_sudo = st.remote_sudo.len();
                st.remote_sudo.retain(|m, _| connected.contains(m));
                if st.remote_sudo.len() != had_remote_sudo {
                    st.emit_sudo_requests();
                }
                st.transcripts.clear_legacy_machines();
                st.load_folders();
                if had_listings || has_listings || st.projects != prev_projects || st.claude_models != prev_models {
                    st.emit_tasks();
                }
                if st.refresh_bots() {
                    let bots = st.bots.clone();
                    st.broadcast(ServerMsg::BotsChanged { bots });
                }
                if st.refresh_remote_sessions(poll_started) {
                    store::save(&st.sessions);
                    st.emit_sessions();
                    if st.listed {
                        let prev = st.all_terminals.clone();
                        st.apply_terminals(prev.clone());
                        if st.all_terminals != prev {
                            let terms = st.all_terminals.clone();
                            let listed = st.listed;
                            st.broadcast(ServerMsg::TerminalsChanged { terminals: terms, listed });
                        }
                        st.notify_changes();
                        st.settle_panes();
                    }
                }
                let fresh: Vec<PathBuf> = st
                    .listings
                    .values()
                    .flatten()
                    .flat_map(|l| l.tasks.iter().map(|t| t.0.clone()))
                    .filter(|t| !st.reviews.contains_key(t) && !st.looking.contains(t))
                    .collect();
                if !fresh.is_empty() {
                    st.looking.extend(fresh.iter().cloned());
                    st.spawn_reviews(&st_mach, fresh);
                }
            }
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    });

    // 4. Forge reviews (at start, then every 2 minutes)
    let st_rev = shared.clone();
    rt.spawn(async move {
        loop {
            let tasks: Vec<PathBuf> = {
                let st = st_rev.lock().await;
                st.tasks_ordered()
                    .into_iter()
                    .filter(|t| {
                        machine::split(t)
                            .0
                            .is_none_or(|m| st.listings.get(m).is_some_and(Result::is_ok))
                    })
                    .collect()
            };
            {
                let st = st_rev.lock().await;
                st.spawn_reviews(&st_rev, tasks);
            }
            tokio::time::sleep(Duration::from_secs(120)).await;
        }
    });

    // 4a. The state of the todos' links (at start, then every 2 minutes), and the todos again so
    // the closed ones drop out after a week
    let st_links = shared.clone();
    rt.spawn(async move {
        loop {
            {
                let mut st = st_links.lock().await;
                if shown_todos().is_ok_and(|t| t != st.todos) { st.reload_todos() }
            }
            let urls: Vec<String> = st_links.lock().await.todos.iter().flat_map(|t| t.links.clone()).collect();
            let states = tokio::task::spawn_blocking(move || links::states(&urls)).await.unwrap_or_default();
            let mut st = st_links.lock().await;
            if st.link_states != states {
                st.link_states = states.clone();
                st.broadcast(ServerMsg::LinkStatesChanged { states });
            }
            drop(st);
            tokio::time::sleep(Duration::from_secs(120)).await;
        }
    });

    // 4d. Linear's team keys and workspace URL key (at start, then hourly). A failed fetch keeps the last list.
    let st_teams = shared.clone();
    rt.spawn(async move {
        loop {
            if let Some((teams, url_key)) = tokio::task::spawn_blocking(links::teams).await.ok().flatten() {
                let mut st = st_teams.lock().await;
                if st.issue_teams != teams || st.linear_url_key != url_key {
                    st.issue_teams = teams.clone();
                    st.linear_url_key = url_key.clone();
                    st.broadcast(ServerMsg::IssueTeamsChanged { teams, url_key });
                }
            }
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
    });

    // 4c. Bots' scheduled prompts, read at start and at the start of every minute
    let st_sched = shared.clone();
    rt.spawn(async move {
        let saved = st_sched.lock().await.schedules_saved.clone();
        // The last error each bot's schedule gave, so it shows once, not every minute.
        let mut errors: HashMap<String, String> = HashMap::new();
        // The last minute checked, counted from the epoch. The minute the server starts in is not,
        // so the first read only fills the Automations modal.
        let mut last = store::now_ms() / 60_000;
        loop {
            // Minutes a slow round of reads held up are checked late; a longer gap (a suspend) is skipped.
            let minute = store::now_ms() / 60_000;
            let secs = (minute * 60) as i64;
            let minutes: Vec<schedules::Minute> = (last + 1..=minute).rev().take(5)
                .map(|m| schedules::Minute::local((m * 60) as i64)).collect();
            last = minute;
            let folders: Vec<(String, PathBuf)> = {
                let st = st_sched.lock().await;
                st.bots.iter().filter_map(|b| Some((b.name.clone(), st.bot_folder(&b.name)?))).collect()
            };
            let read = tokio::task::spawn_blocking(move || {
                folders.into_iter().map(|(name, folder)| {
                    let path = folder.join(schedules::FILE);
                    let schedule = match machine::read(&path) {
                        Ok(text) => schedules::parse(&text).map(Some).map_err(|e| format!("{}: {e}", path.display())),
                        // A remote read can't tell a missing file from a failure; both mean no schedule.
                        Err(_) if machine::split(&path).0.is_some() || !path.exists() => Ok(None),
                        Err(e) => Err(e),
                    };
                    (name, machine::split(&folder).0.is_none(), schedule)
                }).collect::<Vec<_>>()
            }).await.unwrap_or_default();
            let mut st = st_sched.lock().await;
            let mut automations = vec![];
            for (name, local, schedule) in read {
                match schedule {
                    Ok(runs) => {
                        errors.remove(&name);
                        let runs = runs.unwrap_or_default();
                        let due: Vec<String> = minutes.iter().rev().filter_map(|&m| schedules::due(&runs, m)).collect();
                        // One message, so a second prompt doesn't reach a bot the first is still starting.
                        // A bot on another machine gets its runs from its own server.
                        if local && !due.is_empty() {
                            st.run_scheduled(&st_sched, &name, &due.join("\n\n"));
                        }
                        for (index, run) in runs.into_iter().enumerate() {
                            automations.push(Automation {
                                bot: name.clone(),
                                index,
                                cron: run.line.clone(),
                                schedule: schedules::describe(&run.line),
                                next_run: run.cron.next_after(secs),
                                prompt: run.prompt,
                                task: None,
                                runs: vec![],
                            });
                        }
                    }
                    Err(e) if errors.get(&name) != Some(&e) => {
                        errors.insert(name, e.clone());
                        st.broadcast(ServerMsg::Error { message: e });
                    }
                    Err(_) => {}
                }
            }
            automations.sort_by_key(|a| (a.next_run.is_none(), a.next_run, a.bot.clone()));
            if st.automations != automations {
                st.automations = automations;
                st.emit_automations();
            }
            drop(st);
            let now = store::now_ms();
            // A save reads the files again at once; `last` keeps that from running a minute twice.
            let _ = tokio::time::timeout(Duration::from_millis(60_000 - now % 60_000 + 200), saved.notified()).await;
        }
    });

    // 4e. Task automations, at start, at the start of every minute, and right after a save or a run
    let st_auto = shared.clone();
    rt.spawn(async move {
        let wake = st_auto.lock().await.automations_saved.clone();
        // The last error each automation's file gave, so it shows once, not every minute.
        let mut errors: HashMap<String, String> = HashMap::new();
        loop {
            st_auto.lock().await.tick_automations(&st_auto, &mut errors);
            let now = store::now_ms();
            let _ = tokio::time::timeout(Duration::from_millis(60_000 - now % 60_000 + 200), wake.notified()).await;
        }
    });

    // 4b. Fast local git status refresh (every 4 s for the active local task)
    let st_git = shared.clone();
    rt.spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(4)).await;
            let active_task: Option<PathBuf> = {
                let st = st_git.lock().await;
                st.layout
                    .tab()
                    .task
                    .clone()
                    .filter(|t| machine::split(t).0.is_none())
            };
            let Some(task) = active_task else { continue };
            let task_bg = task.clone();
            let fresh = tokio::task::spawn_blocking(move || forge::git_statuses(&task_bg))
                .await
                .unwrap_or_default();
            let mut st = st_git.lock().await;
            let merged = merge_git_statuses(st.reviews.get(&task).map(Vec::as_slice), fresh);
            if st.reviews.get(&task) != Some(&merged) {
                st.reviews.insert(task.clone(), merged.clone());
                st.broadcast(ServerMsg::ReviewsChanged { task, repos: merged });
            }
        }
    });

    // 5. Transcript tail loop (local every 150 ms, remote every ~600 ms)
    let st_tr = shared.clone();
    rt.spawn(async move {
        let mut tick = 0u64;
        loop {
            tick += 1;
            let poll_remote = tick.is_multiple_of(4);
            {
                let mut st = st_tr.lock().await;
                let active: Vec<(String, PathBuf)> = st
                    .transcripts
                    .active()
                    .into_iter()
                    .filter_map(|(id, _)| Some((id.clone(), st.transcript_of(&id)?)))
                    .collect();
                for (id, path) in active {
                    match machine::split(&path) {
                        (None, _) => st.transcripts.poll_one(&id, &path),
                        (Some(m), rp) if poll_remote && st.transcripts.try_begin_remote_poll(&id) => {
                            let cursors = st.transcripts.remote_cursors(&id);
                            let legacy = st.transcripts.is_legacy_machine(m);
                            let rt = st.rt.clone();
                            spawn_remote_transcript_poll(
                                st_tr.clone(),
                                &rt,
                                id,
                                m.to_string(),
                                rp.to_path_buf(),
                                cursors,
                                legacy,
                            );
                        }
                        _ => {}
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    });

    // 6. Sidebar footer and composer probes (Claude usage, Agy usage, heavy builds,
    //    resources)
    let st_u = shared.clone();
    rt.spawn(async move {
        // A failed request keeps the last reading until none has succeeded for this long.
        const STALE: Duration = Duration::from_secs(15 * 60);
        let mut last_ok: Option<Instant> = None;
        loop {
            let r = tokio::task::spawn_blocking(probes::usage).await.unwrap_or(Err(0));
            let wait = match &r { Err(secs) if *secs > 180 => *secs, _ => 180 };
            if r.is_ok() {
                last_ok = Some(Instant::now());
            }
            if r.is_ok() || last_ok.is_none_or(|t| t.elapsed() >= STALE) {
                let u = r.ok();
                let mut st = st_u.lock().await;
                if st.probes.usage != u {
                    st.probes.usage = u;
                    let probes = Box::new(st.probes.clone());
                    st.broadcast(ServerMsg::ProbesChanged { probes });
                }
            }
            tokio::time::sleep(Duration::from_secs(wait)).await;
        }
    });

    let st_au = shared.clone();
    rt.spawn(async move {
        loop {
            let r = tokio::task::spawn_blocking(probes::agy_usage).await.unwrap_or(Err(()));
            if let Ok(u) = r {
                let mut st = st_au.lock().await;
                if st.probes.agy_usage.as_ref() != Some(&u) {
                    st.probes.agy_usage = Some(u);
                    let probes = Box::new(st.probes.clone());
                    st.broadcast(ServerMsg::ProbesChanged { probes });
                }
            }
            tokio::time::sleep(Duration::from_secs(180)).await;
        }
    });

    let st_cu = shared.clone();
    rt.spawn(async move {
        loop {
            let r = tokio::task::spawn_blocking(probes::codex_usage).await.unwrap_or(Err(()));
            if let Ok(u) = r {
                let mut st = st_cu.lock().await;
                if st.probes.codex_usage.as_ref() != Some(&u) {
                    st.probes.codex_usage = Some(u);
                    let probes = Box::new(st.probes.clone());
                    st.broadcast(ServerMsg::ProbesChanged { probes });
                }
            }
            tokio::time::sleep(Duration::from_secs(180)).await;
        }
    });

    let st_tc = shared.clone();
    rt.spawn(async move {
        loop {
            refresh_timer(&st_tc).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });

    let st_h = shared.clone();
    rt.spawn(async move {
        loop {
            let h = tokio::task::spawn_blocking(probes::heavy).await.unwrap_or_default();
            {
                let mut st = st_h.lock().await;
                if st.probes.heavy != h {
                    st.probes.heavy = h;
                    let probes = Box::new(st.probes.clone());
                    st.broadcast(ServerMsg::ProbesChanged { probes });
                }
            }
            tokio::time::sleep(Duration::from_secs(4)).await;
        }
    });

    let st_r = shared.clone();
    rt.spawn(async move {
        let mut cpu = None;
        loop {
            let (r, prev) = tokio::task::spawn_blocking(move || {
                let mut cpu = cpu;
                (probes::resources(&mut cpu), cpu)
            })
            .await
            .unwrap_or_default();
            cpu = prev;
            {
                let mut st = st_r.lock().await;
                if st.probes.resources != r {
                    st.probes.resources = r;
                    let probes = Box::new(st.probes.clone());
                    st.broadcast(ServerMsg::ProbesChanged { probes });
                }
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    });
}

/// Asks MetroGnome for its timer off the state lock and sends a change to every client.
async fn refresh_timer(shared: &SharedState) {
    let tracker = shared.lock().await.tracker.clone();
    // Held until the state is set, so an older reading never replaces a newer one.
    let mut tracker = tracker.lock().await;
    let timer = tracker.refresh().await;
    let mut st = shared.lock().await;
    let pairing = st.timer_pairing;
    st.set_timer(timer, pairing);
}

/// Merges fresh local git status with previously fetched forge `Review` info so 4-second git
/// refreshes keep MR/pipeline badges intact unless a repo switched branches.
fn merge_git_statuses(existing: Option<&[RepoStatus]>, fresh: Vec<RepoStatus>) -> Vec<RepoStatus> {
    let Some(prev) = existing else { return fresh };
    fresh
        .into_iter()
        .map(|mut repo| {
            if let Some(old) = prev.iter().find(|r| r.repo == repo.repo && r.branch == repo.branch) {
                repo.review = old.review.clone();
            }
            repo
        })
        .collect()
}

/// A `{machine: [project, …]}` setting such as `last_projects`.
fn projects_per_machine(value: &Value) -> BTreeMap<String, Vec<String>> {
    let Some(obj) = value.as_object() else { return BTreeMap::new() };
    obj.iter()
        .map(|(k, v)| {
            let raw = v.as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
            (k.clone(), clean_projects(raw))
        })
        .collect()
}

fn clean_projects(projects: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    projects
        .into_iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty() && !p.contains(['\n', '\r']) && seen.insert(p.clone()))
        .collect()
}

fn reconcile_remote_sessions(
    sessions: &mut Vec<Session>,
    mut remote: Vec<(&str, &[Session])>,
    bots: &[BotInfo],
    protected: &HashSet<String>,
) -> bool {
    remote.sort_by_key(|(m, _)| *m);
    let mut changed = false;
    for (_, incoming) in remote {
        for remote_session in incoming {
            if protected.contains(&remote_session.id) {
                continue;
            }
            if let Some(bot_name) = remote_session.bot.as_deref()
                && bots.iter().any(|b| b.name == bot_name && b.machine.as_deref() != remote_session.machine())
            {
                continue;
            }
            if let Some(existing) = sessions.iter_mut().find(|s| s.id == remote_session.id) {
                if existing.machine() == remote_session.machine() && *existing != *remote_session {
                    *existing = remote_session.clone();
                    changed = true;
                }
            } else {
                sessions.push(remote_session.clone());
                changed = true;
            }
        }
    }
    changed
}

fn merge_bots(local: Vec<BotInfo>, mut remote: Vec<(&str, &[BotInfo])>) -> (Vec<BotInfo>, Vec<(String, String)>) {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    let mut conflicts = Vec::new();
    for b in local {
        if seen.insert(b.name.clone()) {
            out.push(b);
        }
    }
    remote.sort_by_key(|(m, _)| *m);
    for (m, bots) in remote {
        for b in bots {
            if seen.insert(b.name.clone()) {
                out.push(b.clone());
            } else {
                conflicts.push((b.name.clone(), m.to_string()));
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    (out, conflicts)
}

/// The strings in a `settings.json` array; none for anything else.
fn strings(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect()
}

/// Sets `split_name` on the terminals `waddle split --name` made: those whose hc name ends in the
/// code of a session's folder (its `WADDLE_TASK`), of its id (`WADDLE_SESSION`) or of their own
/// folder, on their machine.
fn name_splits(list: &mut [TerminalInfo], sessions: &[Session]) {
    let code = |folder: &Path| {
        let (machine, folder) = machine::split(folder);
        (machine.map(String::from), control::scope_code(&folder.to_string_lossy()))
    };
    let codes: HashSet<_> = sessions
        .iter()
        .flat_map(|s| {
            let by_folder = code(s.folder());
            let by_id = (by_folder.0.clone(), control::scope_code(&s.id));
            [by_folder, by_id]
        })
        .collect();
    // A list applied again has its folders rewritten (`through_links`) and its names set.
    for t in list.iter_mut().filter(|t| t.split_name.is_none()) {
        let Some((name, suffix)) = t.name.as_deref().and_then(|n| n.rsplit_once('-')) else { continue };
        let key = (t.machine().map(String::from), suffix.to_string());
        t.split_name = (codes.contains(&key) || code(&t.cwd) == key).then(|| name.to_string());
    }
}

fn session_activity_ms(s: &Session) -> u64 {
    let modified = modified_ms(&store::transcript_path(&s.id));
    if modified > 0 { modified } else { s.created_ms }
}

fn modified_ms(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as u64)
}

/// Whether Waddle titles the chat itself once its first turn ends: only claude keeps a transcript
/// of a CLI chat to title it from, a bot keeps its name, and another machine's chat is titled by
/// that machine's server.
fn auto_titles(s: &Session) -> bool {
    !s.titled
        && (!s.cli || s.agent == Agent::Claude)
        && s.bot.is_none()
        && (s.cli || !s.title.is_empty())
        && s.machine().is_none()
}

/// Whether a turn's end takes the chat's title from claude's transcript when the owner renamed the
/// conversation there (`/rename`): on this machine, whose claude folder is listed (see
/// `bridge::claude_transcripts`).
fn follows_rename(s: &Session) -> bool {
    s.agent == Agent::Claude && s.machine().is_none()
}

fn title_of(line: &str) -> String {
    let text = match serde_json::from_str::<Value>(line) {
        Ok(v) if v.is_object() => v["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .find_map(|b| b["text"].as_str().map(String::from))
            .unwrap_or_default(),
        _ => line.to_string(),
    };
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    // The row truncates the title to its width; a cut here only keeps a pasted wall of text out.
    let first: String = if line.chars().count() > 200 { line.chars().take(199).collect::<String>() + "…" } else { line.to_string() };
    if first.is_empty() { "Image".into() } else { first }
}

/// Open todos and those closed in the last week.
fn shown_todos() -> Result<Vec<Todo>, String> {
    let since = (store::now_ms() / 1000) as i64 - 7 * 24 * 3600;
    Ok(todos::load(&todos::file())?.into_iter()
        .filter(|t| t.status.is_open() || t.closed_at.as_deref().and_then(waddle_protocol::time::parse_utc).is_some_and(|c| c >= since))
        .collect())
}

/// Drops chats whose terminal is live or that waited 30 s for one; `true` when any dropped, so
/// clients get the cleared `SessionView::starting` before they fall back on it once the terminal ends.
fn settle_starting(starting: &mut HashMap<String, Instant>, terms: &HashMap<String, TerminalInfo>) -> bool {
    let before = starting.len();
    starting.retain(|id, at| !terms.get(id).is_some_and(|t| t.live()) && at.elapsed().as_secs() < 30);
    starting.len() != before
}

/// Reconciles `current` with `installed`, preserving existing versions and update states.
fn sync_agent_updates(current: &mut Vec<AgentUpdateInfo>, installed: &[Agent]) -> bool {
    let next: Vec<AgentUpdateInfo> = installed
        .iter()
        .map(|&agent| {
            current
                .iter()
                .find(|u| u.agent == agent)
                .cloned()
                .unwrap_or(AgentUpdateInfo { agent, version: None, state: AgentUpdateState::Idle })
        })
        .collect();
    if *current == next {
        return false;
    }
    *current = next;
    true
}

/// A new session for bot `name`, starting in `default_mode` normalized to `agent`.
fn sudo_notification(host: &str, user: &str, command: &str) -> (String, String) {
    let title = format!("sudo on {host}");
    let mut body = format!("{user}: {command}");
    if body.chars().count() > 160 {
        body = format!("{}…", body.chars().take(160).collect::<String>());
    }
    (title, body)
}

fn merge_sudo_requests(
    local: &[SudoRequest],
    remote: &HashMap<String, Vec<SudoRequest>>,
    now_ms: u64,
) -> Vec<SudoRequest> {
    let mut merged: Vec<SudoRequest> = local.to_vec();
    for req in remote.values().flatten() {
        if req.expires_ms > now_ms && !merged.iter().any(|existing| existing.id == req.id) {
            merged.push(req.clone());
        }
    }
    merged.sort_by(|a, b| a.created_ms.cmp(&b.created_ms).then_with(|| a.id.cmp(&b.id)));
    merged
}

fn new_bot_session(name: &str, cwd: PathBuf, agent: Agent, default_mode: Option<&str>) -> Session {
    Session {
        id: bridge::new_uuid(),
        title: name.into(),
        cwd,
        task: None,
        bot: Some(name.into()),
        agent,
        mode: agent.normalize_mode(default_mode),
        created_ms: store::now_ms(),
        ..Default::default()
    }
}

/// The windows viewing `session`, or all of them when none is.
fn image_windows(clients: &[ClientId], viewing: &HashMap<ClientId, Option<String>>, session: Option<&str>) -> Vec<ClientId> {
    let viewers: Vec<ClientId> = clients
        .iter()
        .copied()
        .filter(|c| session.is_some() && viewing.get(c).is_some_and(|v| v.as_deref() == session))
        .collect();
    if viewers.is_empty() { clients.to_vec() } else { viewers }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_go_to_the_windows_viewing_the_session_else_to_all() {
        let viewing = HashMap::from([(1, Some("s1".to_string())), (2, Some("s2".into())), (3, None)]);
        assert_eq!(image_windows(&[1, 2, 3], &viewing, Some("s1")), vec![1]);
        assert_eq!(image_windows(&[1, 2, 3], &viewing, Some("s9")), vec![1, 2, 3]);
        assert_eq!(image_windows(&[1, 2, 3], &viewing, None), vec![1, 2, 3]);
    }

    #[test]
    fn only_a_local_claude_chat_switches_between_cli_and_chat() {
        let chat = |id: &str| Session { id: id.into(), cwd: "/w".into(), ..Default::default() };
        let mut sessions = vec![
            chat("claude"),
            Session { agent: Agent::Codex, ..chat("codex") },
            Session { bot: Some("skipper".into()), ..chat("bot") },
            Session { cwd: "alpha:/w".into(), ..chat("remote") },
        ];
        assert!(set_cli(&mut sessions, "claude", true));
        assert!(sessions[0].cli);
        assert!(!set_cli(&mut sessions, "claude", true));
        assert!(set_cli(&mut sessions, "claude", false));
        assert!(!sessions[0].cli);
        for id in ["codex", "bot", "remote", "gone"] {
            assert!(!set_cli(&mut sessions, id, true), "{id}");
        }
    }

    #[test]
    fn only_this_machines_chats_get_titled_here() {
        let chat = Session { id: "c".into(), title: "first line".into(), cwd: "/w".into(), ..Default::default() };
        assert!(auto_titles(&chat));
        assert!(!auto_titles(&Session { cwd: "alpha:/w".into(), ..chat }));
    }

    #[test]
    fn merge_bots_keeps_local_over_remote_and_reports_duplicates() {
        let local = vec![BotInfo { name: "helper".into(), agent: Agent::Claude, machine: None, avatar: None, subtitle: None, timer: None }];
        let box_a = vec![
            BotInfo { name: "helper".into(), agent: Agent::Codex, machine: Some("alpha".into()), avatar: None, subtitle: None, timer: None },
            BotInfo { name: "ops".into(), agent: Agent::Antigravity, machine: Some("alpha".into()), avatar: None, subtitle: None, timer: None },
        ];
        let box_b = vec![
            BotInfo { name: "ops".into(), agent: Agent::Claude, machine: Some("beta".into()), avatar: None, subtitle: None, timer: None },
            BotInfo { name: "zeta".into(), agent: Agent::Codex, machine: Some("beta".into()), avatar: None, subtitle: None, timer: None },
        ];
        let (merged, conflicts) = merge_bots(local, vec![("beta", &box_b), ("alpha", &box_a)]);
        assert_eq!(
            merged,
            vec![
                BotInfo { name: "helper".into(), agent: Agent::Claude, machine: None, avatar: None, subtitle: None, timer: None },
                BotInfo { name: "ops".into(), agent: Agent::Antigravity, machine: Some("alpha".into()), avatar: None, subtitle: None, timer: None },
                BotInfo { name: "zeta".into(), agent: Agent::Codex, machine: Some("beta".into()), avatar: None, subtitle: None, timer: None },
            ]
        );
        assert_eq!(
            conflicts,
            vec![("helper".into(), "alpha".into()), ("ops".into(), "beta".into())]
        );
    }

    #[test]
    fn reconcile_remote_sessions_merges_updates_and_preserves_protected_and_legacy() {
        let mk = |id: &str, title: &str, cwd: &str, bot: Option<&str>, archived: bool| Session {
            id: id.into(),
            title: title.into(),
            cwd: PathBuf::from(cwd),
            task: bot.is_none().then(|| PathBuf::from(cwd)),
            bot: bot.map(String::from),
            archived,
            ..Default::default()
        };
        let mut sessions = vec![
            mk("local", "Local", "/home/a/t1", None, false),
            mk("s1", "Old title", "box:/home/b/t1", None, false),
            mk("s2", "Optimistic", "box:/home/b/t2", None, true),
            mk("legacy", "Legacy remote", "box:/home/b/old", None, false),
        ];
        let incoming = vec![
            mk("s1", "New title", "box:/home/b/t1", None, false),
            mk("s2", "Stale remote", "box:/home/b/t2", None, false),
            mk("bot1", "pat", "box:/home/b/.config/waddle/bots/pat", Some("pat"), false),
            mk("bot_dup", "localbot", "box:/home/b/.config/waddle/bots/localbot", Some("localbot"), false),
        ];
        let bots = vec![
            BotInfo { name: "localbot".into(), agent: Agent::Claude, machine: None, avatar: None, subtitle: None, timer: None },
            BotInfo { name: "pat".into(), agent: Agent::Claude, machine: Some("box".into()), avatar: None, subtitle: None, timer: None },
        ];
        let protected: HashSet<String> = ["s2".to_string()].into_iter().collect();

        assert!(reconcile_remote_sessions(&mut sessions, vec![("box", &incoming)], &bots, &protected));
        assert!(!reconcile_remote_sessions(&mut sessions, vec![("box", &incoming)], &bots, &protected));
        assert_eq!(sessions.iter().find(|s| s.id == "s1").unwrap().title, "New title");
        assert_eq!(sessions.iter().find(|s| s.id == "s2").unwrap().title, "Optimistic");
        assert!(sessions.iter().find(|s| s.id == "s2").unwrap().archived);
        assert!(sessions.iter().any(|s| s.id == "legacy"));
        assert_eq!(sessions.iter().find(|s| s.id == "bot1").unwrap().bot.as_deref(), Some("pat"));
        assert!(!sessions.iter().any(|s| s.id == "bot_dup"));
    }

    #[test]
    fn only_a_named_splits_own_task_code_is_left_out_of_its_name() {
        let session = |folder: &str| Session { id: format!("id{folder}"), task: Some(folder.into()), ..Session::default() };
        let sessions = [session("/tasks/a"), session("/tasks/b"), session("mac:/tasks/c")];
        let shown = |address: &str, name: String, cwd: &str| {
            let info = serde_json::json!({"address": address, "name": name, "state": "live", "agent": "cargo", "cwd": cwd});
            let mut list = [serde_json::from_value::<TerminalInfo>(info).unwrap()];
            name_splits(&mut list, &sessions);
            list[0].label().to_string()
        };
        let named = |name: &str, scope: &str| format!("{name}-{}", control::scope_code(scope));
        assert_eq!(shown("t1", named("build", "/tasks/a"), "/repo"), "build");
        assert_eq!(shown("t2", named("build", "/tasks/b"), "/repo"), "build");
        assert_eq!(shown("mac/t1", named("dev-server", "/tasks/c"), "mac:/repo"), "dev-server");
        assert_eq!(shown("t3", named("logs", "/repo"), "/repo"), "logs");
        assert_eq!(shown("t6", named("proto", "id/tasks/a"), "/repo"), "proto");
        assert_eq!(shown("t4", named("build", "/tasks/c"), "/repo"), named("build", "/tasks/c"));
        assert_eq!(shown("t5", "fix-8e40d4".into(), "/repo"), "fix-8e40d4");
    }

    #[test]
    fn settle_starting_reports_a_chat_whose_terminal_went_live() {
        let term = |state: &str| TerminalInfo {
            address: "t1".into(),
            name: None,
            state: state.into(),
            status: None,
            turn: 0,
            agent: String::new(),
            cwd: PathBuf::new(),
            exit_code: None,
            reason: None,
            title: None,
            split_name: None,
        };
        let mut starting: HashMap<String, Instant> = [("a".to_string(), Instant::now())].into();
        let mut terms = HashMap::from([("a".to_string(), term("finished"))]);
        assert!(!settle_starting(&mut starting, &terms));
        terms.insert("a".into(), term("live"));
        assert!(settle_starting(&mut starting, &terms));
        assert!(starting.is_empty());
    }

    #[test]
    fn new_bot_session_uses_normalized_default_mode() {
        let claude = new_bot_session("wally", PathBuf::from("/bots/wally"), Agent::Claude, Some("bypassPermissions"));
        assert_eq!(claude.bot.as_deref(), Some("wally"));
        assert_eq!(claude.mode.as_deref(), Some("bypassPermissions"));

        let agy = new_bot_session("wally", PathBuf::from("/bots/wally"), Agent::Antigravity, Some("bypassPermissions"));
        assert_eq!(agy.mode.as_deref(), Some("bypass-permissions"));

        let codex = new_bot_session("wally", PathBuf::from("/bots/wally"), Agent::Codex, Some("acceptEdits"));
        assert_eq!(codex.mode.as_deref(), Some("auto"));

        let unset = new_bot_session("wally", PathBuf::from("/bots/wally"), Agent::Claude, None);
        assert_eq!(unset.mode, None);
    }

    #[test]
    fn sync_agent_updates_preserves_existing_state_and_tracks_installed_changes() {
        let mut updates = vec![
            AgentUpdateInfo { agent: Agent::Antigravity, version: Some("1.6.7".into()), state: AgentUpdateState::Updating },
            AgentUpdateInfo { agent: Agent::Codex, version: Some("0.180.0".into()), state: AgentUpdateState::Done { message: "Up to date".into() } },
        ];
        assert!(!sync_agent_updates(&mut updates, &[Agent::Antigravity, Agent::Codex]));
        assert!(sync_agent_updates(&mut updates, &[Agent::Claude, Agent::Antigravity]));
        assert_eq!(
            updates,
            vec![
                AgentUpdateInfo { agent: Agent::Claude, version: None, state: AgentUpdateState::Idle },
                AgentUpdateInfo { agent: Agent::Antigravity, version: Some("1.6.7".into()), state: AgentUpdateState::Updating },
            ]
        );
    }

    #[test]
    fn merge_sudo_requests_dedups_filters_expired_and_orders_by_time() {
        let req = |id: &str, created_ms: u64, expires_ms: u64| SudoRequest {
            id: id.into(),
            host: "cachy-desktop".into(),
            user: "lander".into(),
            rhost: None,
            command: "id".into(),
            created_ms,
            expires_ms,
        };
        let local = vec![req("a", 200, 1000)];
        let remote = HashMap::from([(
            "eevee".into(),
            vec![req("a", 200, 1000), req("b", 100, 1000), req("old", 50, 400)],
        )]);
        let merged = merge_sudo_requests(&local, &remote, 500);
        let ids: Vec<&str> = merged.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["b", "a"]);
    }
}
