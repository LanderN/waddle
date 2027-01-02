//! Shared domain models serialized between `waddle serve` and Waddle UI clients.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::Agent;
use crate::time;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Session {
    /// Waddle's id; also claude's session id when it started.
    pub id: String,
    /// The first message's first line; empty until one is sent. Once the first turn ends, claude's
    /// title for the chat.
    pub title: String,
    /// Whether claude was asked for its title, which it is once.
    #[serde(default)]
    pub titled: bool,
    /// Where its agent runs; `<machine>:<path>` on another machine.
    pub cwd: PathBuf,
    /// The task folder (`~/.waddle/tasks/<task-slug>/`) it belongs to; the task's key.
    #[serde(default)]
    pub task: Option<PathBuf>,
    /// The bot this session runs, if any.
    #[serde(default)]
    pub bot: Option<String>,
    /// Which coding agent runs this session (Claude Code by default).
    #[serde(default)]
    pub agent: Agent,
    pub created_ms: u64,
    /// The terminal address and turn the owner last looked at; a later finished turn is unread.
    #[serde(default)]
    pub seen: Option<(String, u64)>,
    /// The model, effort and permission mode the owner picked in the composer.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    /// Archived sessions leave the sidebar.
    #[serde(default)]
    pub archived: bool,
    /// Runs the agent's own CLI in its terminal, which its pane shows in place of the chat.
    #[serde(default)]
    pub cli: bool,
}

impl Session {
    /// The folder the sidebar lists it under and whose tab shows it.
    pub fn folder(&self) -> &Path {
        self.task.as_deref().unwrap_or(&self.cwd)
    }

    /// The machine it runs on; none for the server's own machine.
    pub fn machine(&self) -> Option<&str> {
        time::split_machine(&self.cwd).0
    }

    /// Whether it can move between claude's CLI and Waddle's chat: a Claude chat on this machine
    /// (claude's transcripts are read here), not a bot (a bot follows `agent_cli`).
    pub fn can_switch_mode(&self) -> bool {
        self.agent == Agent::Claude && self.bot.is_none() && self.machine().is_none()
    }
}

/// A `Session` enriched with server-side metadata so clients never stat the filesystem.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SessionView {
    #[serde(flatten)]
    pub session: Session,
    /// Last transcript modification time in Unix ms, or `created_ms`.
    #[serde(default)]
    pub activity_ms: u64,
    /// Whether the session has a transcript on disk to resume from.
    #[serde(default)]
    pub has_transcript: bool,
    /// Whether the server just started this session's bridge and is waiting for hc to list it.
    #[serde(default)]
    pub starting: bool,
}

/// What the composer's dropdowns set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionOption {
    Model,
    Effort,
    Mode,
}

/// What `Close` closes: the focused pane, or the task's whole view.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Closing {
    Pane,
    Tab,
}

/// An hc terminal snapshot.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TerminalInfo {
    pub address: String,
    #[serde(default)]
    pub name: Option<String>,
    /// "live" or "finished".
    pub state: String,
    /// idle, working, done, blocked or error; `hc ls` gives the word, `hc get` an object with it.
    #[serde(default)]
    pub status: Option<Value>,
    /// Turns the program has started; the last one ended when the status is done.
    #[serde(default)]
    pub turn: u64,
    #[serde(default)]
    pub agent: String,
    #[serde(default)]
    pub cwd: PathBuf,
    /// A finished program's exit code; none when a signal ended it.
    #[serde(default)]
    pub exit_code: Option<i64>,
    /// Why it finished: "exited" on its own, "killed" by `hc kill`.
    #[serde(default)]
    pub reason: Option<String>,
    /// The title its program set (OSC 0/2), known while `waddle serve` emulates the terminal:
    /// while a pane shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The `<name>` of a `waddle split --name`, whose hc name also carries its task's code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_name: Option<String>,
}

impl TerminalInfo {
    pub fn live(&self) -> bool {
        self.state == "live"
    }

    pub fn machine(&self) -> Option<&str> {
        self.address.split_once('/').map(|(m, _)| m)
    }

    /// What to call it: its title, else its split's name, else its hc name, else its command.
    pub fn label(&self) -> &str {
        self.title.as_deref().or(self.split_name.as_deref()).or(self.name.as_deref()).unwrap_or(&self.agent)
    }

    pub fn word(&self) -> &str {
        match &self.status {
            Some(Value::String(word)) => word,
            Some(v) => v["state"].as_str().unwrap_or("idle"),
            None => "idle",
        }
    }
}

/// One task folder (local or on another connected machine).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TaskInfo {
    /// Task folder path (`<machine>:<path>` on another machine).
    pub path: PathBuf,
    pub repos: Vec<String>,
    /// Number of worktrees under `~/.worktrees/<slug>/` (0 for remote machines).
    #[serde(default)]
    pub worktrees: usize,
    #[serde(default)]
    pub modified_ms: u64,
    /// The timer target set by hand (`waddle task issue`, the card's popup), which wins over the
    /// one the task's branches and name give.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
    /// The title set by hand (`waddle task title`, the card's *Rename…*), shown in place of the
    /// name the task's slug gives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The task automation whose run made the task, and the run's time (`AutomationRun::at`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<(String, i64)>,
}

/// What the MetroGnome desktop app says about the owner's timer (see `timer` in the server).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimerState {
    AppNotRunning,
    NotSignedIn,
    /// No timer runs.
    Idle,
    Running(RunningTimer),
}

/// The timer MetroGnome runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningTimer {
    /// The issue's key (`COR-1631`), or the name of a project or fixed task (`Support`).
    pub target: String,
    /// Seconds since the epoch.
    pub since: i64,
    /// The issue's title.
    pub title: Option<String>,
    /// The issue or project in Linear.
    pub url: Option<String>,
}

impl TimerState {
    /// The running timer when its target is `target`, ignoring case.
    pub fn running_on(&self, target: &str) -> Option<&RunningTimer> {
        match self {
            TimerState::Running(r) if r.target.eq_ignore_ascii_case(target) => Some(r),
            _ => None,
        }
    }
}

/// A scanned folder or git repo available as task context on a machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInfo {
    /// Absolute path on its machine.
    pub path: PathBuf,
    /// Display path with `~` for that machine's home folder.
    pub display: String,
    /// Whether the folder contains `.git`.
    #[serde(default)]
    pub repo: bool,
}

/// A connected remote machine's listing status.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MachineStatus {
    pub name: String,
    pub error: Option<String>,
    #[serde(default)]
    pub agents: Vec<Agent>,
    #[serde(default)]
    pub home: Option<PathBuf>,
    #[serde(default)]
    pub bots_dir: Option<PathBuf>,
    #[serde(default)]
    pub projects: Vec<ProjectInfo>,
    /// See `wire::Snapshot::claude_models`.
    #[serde(default)]
    pub claude_models: Vec<(String, String)>,
}

/// A bot folder on this or a connected machine.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BotInfo {
    pub name: String,
    pub agent: Agent,
    #[serde(default)]
    pub machine: Option<String>,
    /// The bot's picture, PNG or JPEG bytes in base64 (see `bots::avatar` in the server).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    /// The first line of the bot's `subtitle` file (see `bots::subtitle` in the server).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    /// The bot's fixed timer target: the first line of its `timer` file (see `bots::timer` in the
    /// server).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timer: Option<String>,
}

/// A bot's scheduled prompt (`schedule.toml` in its folder) or a task automation
/// (`automations/<name>.toml` in the config folder), as the Automations modal shows it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Automation {
    /// The bot whose chat a scheduled prompt continues; empty for a task automation.
    pub bot: String,
    /// The run's place among its file's runs, and its cron line as written; `SaveAutomation`
    /// names the run by them.
    #[serde(default)]
    pub index: usize,
    #[serde(default)]
    pub cron: String,
    /// The cron line in plain words where it is simple, otherwise the line itself.
    pub schedule: String,
    /// The next run in seconds since the epoch; none when the line matches no date soon.
    pub next_run: Option<i64>,
    pub prompt: String,
    /// A task automation's settings: each run makes a new task. None for a bot's scheduled prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<TaskAutomation>,
    /// A task automation's runs, newest first; the last `AUTOMATION_RUNS` of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<AutomationRun>,
}

/// How many of a task automation's runs the Automations modal gets.
pub const AUTOMATION_RUNS: usize = 30;

/// A task automation's file: each run makes a task with a worktree of `project` and one chat whose
/// first message is `prompt`. `SaveTaskAutomation` writes it.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct TaskAutomation {
    /// The file's name without `.toml`.
    pub name: String,
    pub cron: String,
    pub prompt: String,
    /// A local repo's main checkout.
    pub project: String,
    /// None for the default agent.
    #[serde(default)]
    pub agent: Option<Agent>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    /// Finished runs' tasks older than this are removed.
    pub cleanup_days: u32,
    /// Whether the run reads `notes.md` in the automation's folder first.
    #[serde(default)]
    pub notes: bool,
}

/// One run of a task automation (`runs.jsonl` in its state folder).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AutomationRun {
    /// The scheduled minute it ran for, or when "Run now" started it; seconds since the epoch.
    pub at: i64,
    /// The task folder it made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<PathBuf>,
    pub outcome: RunOutcome,
    /// Why it failed, or why cleanup left its task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Cleanup removed its task, or tried once and left it (`note` says why).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cleaned: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum RunOutcome {
    /// Its chat is working (or being made).
    Started,
    /// The previous run was still working or waiting on the owner.
    Skipped,
    Done,
    /// Making the task failed, or its chat ended mid-turn.
    Failed,
    NeedsYou,
}

impl RunOutcome {
    pub fn label(self) -> &'static str {
        match self {
            RunOutcome::Started => "Running",
            RunOutcome::Skipped => "Skipped",
            RunOutcome::Done => "Done",
            RunOutcome::Failed => "Failed",
            RunOutcome::NeedsYou => "Needs you",
        }
    }
}

/// A task currently being named/created by `planner`, or one whose naming failed.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PendingTask {
    pub id: u64,
    pub text: String,
    pub images: Vec<(String, Vec<u8>)>,
    pub title: String,
    pub agent: Agent,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    pub machine: Option<String>,
    #[serde(default)]
    pub projects: Vec<String>,
    pub error: Option<String>,
}

/// One changed file in a repo's working tree or index.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitFile {
    /// Single-character status code: `M`, `A`, `D`, `R`, `C`, `T`.
    pub code: String,
    pub path: String,
    #[serde(default)]
    pub added: u32,
    #[serde(default)]
    pub deleted: u32,
}

/// Fast local git working-tree and upstream status for one repo.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitStatus {
    /// Short commit SHA when HEAD is detached (`RepoStatus.branch` is `None`).
    #[serde(default)]
    pub head_sha: Option<String>,
    #[serde(default)]
    pub ahead: u32,
    #[serde(default)]
    pub behind: u32,
    #[serde(default)]
    pub staged: Vec<GitFile>,
    #[serde(default)]
    pub unstaged: Vec<GitFile>,
    #[serde(default)]
    pub untracked: Vec<String>,
    #[serde(default)]
    pub conflicts: Vec<String>,
}

impl GitStatus {
    pub fn has_conflicts(&self) -> bool {
        !self.conflicts.is_empty()
    }

    pub fn is_clean(&self) -> bool {
        self.staged.is_empty()
            && self.unstaged.is_empty()
            && self.untracked.is_empty()
            && self.conflicts.is_empty()
    }

    pub fn total_added(&self) -> u32 {
        self.staged.iter().chain(&self.unstaged).map(|f| f.added).sum()
    }

    pub fn total_deleted(&self) -> u32 {
        self.staged.iter().chain(&self.unstaged).map(|f| f.deleted).sum()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RepoStatus {
    pub repo: String,
    /// The repo's own folder (its worktree or main checkout, not the task's link to it) on the
    /// machine that reported it.
    #[serde(default)]
    pub path: Option<std::path::PathBuf>,
    /// The checked-out branch; none on a detached HEAD.
    pub branch: Option<String>,
    pub review: Review,
    /// A link to the repo's main checkout rather than a worktree.
    pub main: bool,
    /// The branch is the remote's default (`origin/HEAD`).
    #[serde(default)]
    pub on_default: bool,
    /// Local working-tree status (`git status --porcelain=v2 --branch` + diff stats).
    #[serde(default)]
    pub git: Option<GitStatus>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Review {
    NoRemote,
    Unknown,
    None,
    Mr { number: u64, state: ReviewState, pipeline: Option<Pipeline>, url: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReviewState {
    Draft,
    Open,
    Merged,
    Closed,
}

impl ReviewState {
    pub fn label(self) -> &'static str {
        match self {
            ReviewState::Draft => "Draft",
            ReviewState::Open => "Open",
            ReviewState::Merged => "Merged",
            ReviewState::Closed => "Closed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Pipeline {
    Running,
    Passed,
    Failed,
    Canceled,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Limit {
    pub percent: f64,
    /// Seconds since the epoch; none when untouched (0% used).
    pub resets_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub session: Limit,
    pub week: Limit,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AgyUsage {
    pub gemini: Option<Usage>,
    pub third_party: Option<Usage>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CodexLimit {
    pub label: String,
    pub limit: Limit,
    /// True when the reset timestamp should show as a weekday rather than HH:MM.
    #[serde(default)]
    pub multi_day: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CodexUsage {
    pub primary: Option<CodexLimit>,
    pub secondary: Option<CodexLimit>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Heavy {
    pub slots: usize,
    pub waiting: usize,
    /// Each running build's command and RAM in bytes.
    pub builds: Vec<(String, u64)>,
}

impl Heavy {
    /// One line per running build, then how many wait.
    pub fn lines(&self) -> Vec<String> {
        self.builds
            .iter()
            .map(|(cmd, bytes)| format!("{cmd} · {}", time::gb(*bytes)))
            .chain((self.waiting > 0).then(|| format!("{} waiting for a slot", self.waiting)))
            .collect()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProbesSnapshot {
    pub usage: Option<Usage>,
    pub agy_usage: Option<AgyUsage>,
    #[serde(default)]
    pub codex_usage: Option<CodexUsage>,
    pub heavy: Heavy,
    #[serde(default)]
    pub resources: Resources,
}

/// The server machine's load, sampled every 3 s (Linux and macOS).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Resources {
    /// Share of CPU time busy since the previous sample.
    pub cpu: Option<f64>,
    /// The coretemp package temperature in °C.
    pub temp: Option<f64>,
    pub power: Option<Power>,
    /// Only while the dGPU is awake.
    pub gpu: Option<Power>,
    /// Used and total bytes.
    pub ram: Option<(u64, u64)>,
    /// Used and total bytes; none without swap.
    pub swap: Option<(u64, u64)>,
    pub disks: Vec<Disk>,
}

/// A power draw: watts, the share of its limit, and the limits that cap it (`PL1`, `power cap`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Power {
    pub watts: f64,
    pub frac: f64,
    pub capped: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Disk {
    pub mount: String,
    pub used: u64,
    pub total: u64,
}

/// Shared settings synced across clients.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SharedSettings {
    #[serde(default)]
    pub agent: Agent,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default = "default_true")]
    pub notifications: bool,
    /// Last picked context projects per machine (`""` for the server's own machine).
    #[serde(default)]
    pub last_projects: BTreeMap<String, Vec<String>>,
    /// Context projects picked for new tasks per machine, most recent first (see `last_projects`).
    #[serde(default)]
    pub recent_projects: BTreeMap<String, Vec<String>>,
    /// New chats, and bots when they start, run the agent's own CLI (`agent_cli` in `settings.json`).
    #[serde(default)]
    pub agent_cli: bool,
    /// A chat that stopped on the plan's usage limit gets "continue" when it resets
    /// (`auto_resume` in `settings.json`, see `bridge`).
    #[serde(default = "default_true")]
    pub auto_resume: bool,
    /// A right-click in a terminal pane goes to the program in it, and Shift+right-click opens the
    /// pane's menu (`terminal_right_click_to_pane` in `settings.json`).
    #[serde(default)]
    pub terminal_right_click_to_pane: bool,
    /// The folders whose subfolders New task lists as projects (`project_roots` in `settings.json`).
    #[serde(default)]
    pub project_roots: Vec<String>,
    /// Peer `waddle serve` instances to federate with (`peers` in `settings.json`: name -> URL).
    #[serde(default)]
    pub peers: BTreeMap<String, String>,
    #[serde(default)]
    pub fonts: Fonts,
    /// The widest a chat view's content gets, in px at 100% zoom, centred in a wider pane; none
    /// for the whole pane (`chat_width` in `settings.json`, `"full"` for none).
    #[serde(default = "default_chat_width")]
    pub chat_width: Option<u32>,
}

/// The font families clients draw with, and the code and terminal sizes in whole px at 100% zoom
/// (`ui_font`, `code_font`, `code_font_size`, `terminal_font`, `terminal_font_size` in
/// `settings.json`). A family a client lacks falls back to its default font.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fonts {
    pub ui: String,
    /// Code in chats and diffs, and the other monospaced labels.
    pub code: String,
    pub code_size: f32,
    pub terminal: String,
    pub terminal_size: f32,
}

impl Default for Fonts {
    fn default() -> Self {
        Self {
            ui: "Inter".into(),
            code: "MonaspiceNe Nerd Font Mono".into(),
            code_size: 13.,
            terminal: "MonaspiceNe Nerd Font Mono".into(),
            terminal_size: 14.,
        }
    }
}

impl Fonts {
    pub const SIZES: std::ops::RangeInclusive<f32> = 8.0..=32.0;

    /// Blank families back to their defaults and sizes to the nearest whole px (a half rounds down)
    /// within `SIZES`.
    pub fn clean(self) -> Fonts {
        let d = Fonts::default();
        let family = |f: String, or: String| if f.trim().is_empty() { or } else { f.trim().to_string() };
        let size = |s: f32, or: f32| if s.is_finite() { (s - 0.5).ceil().clamp(*Self::SIZES.start(), *Self::SIZES.end()) } else { or };
        Fonts {
            ui: family(self.ui, d.ui),
            code: family(self.code, d.code),
            code_size: size(self.code_size, d.code_size),
            terminal: family(self.terminal, d.terminal),
            terminal_size: size(self.terminal_size, d.terminal_size),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_chat_width() -> Option<u32> {
    Some(960)
}

impl Default for SharedSettings {
    fn default() -> Self {
        Self { agent: Agent::Claude, mode: None, notifications: true, last_projects: BTreeMap::new(),
            recent_projects: BTreeMap::new(), agent_cli: false, auto_resume: true,
            terminal_right_click_to_pane: false, project_roots: vec![], peers: BTreeMap::new(),
            fonts: Fonts::default(), chat_width: default_chat_width() }
    }
}

/// Where an agent's `waddle split` goes, beside the caller's chat pane.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Split {
    pub address: String,
    pub session: Option<String>,
    pub down: bool,
    /// The terminal of the same `waddle split --name` that this one takes over from: its pane
    /// shows this one instead, in the same place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
}

/// Status of a chat, bot or terminal in the sidebar and its footer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    Blocked,
    Done,
    Working,
    Idle,
    Ended,
}

impl Status {
    /// Statuses worth counting in the sidebar footer, most urgent first.
    pub const URGENT: [Status; 3] = [Status::Blocked, Status::Done, Status::Working];

    pub fn of(word: &str) -> Status {
        match word {
            "working" => Status::Working,
            "blocked" | "error" => Status::Blocked,
            "done" => Status::Done,
            "idle" => Status::Idle,
            _ => Status::Ended,
        }
    }

    /// Priority for a task card's heading dot: lower is more urgent.
    pub fn rank(self) -> u8 {
        match self {
            Status::Blocked => 0,
            Status::Done => 1,
            Status::Working => 2,
            Status::Idle => 3,
            Status::Ended => 4,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Status::Blocked => "need you",
            Status::Done => "done",
            Status::Working => "working",
            Status::Idle => "idle",
            Status::Ended => "ended",
        }
    }
}

/// Notification transition wording, matching Herdr's rules.
pub fn notify_event(old: Status, new: Status, looking: bool) -> Option<&'static str> {
    if looking || old == new { return None }
    match (old, new) {
        (_, Status::Blocked) => Some("needs attention"),
        (Status::Working | Status::Blocked, Status::Done) => Some("finished"),
        _ => None,
    }
}

/// An installed local agent harness, its CLI version, and the status of its latest update run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentUpdateInfo {
    pub agent: Agent,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub state: AgentUpdateState,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentUpdateState {
    #[default]
    Idle,
    Updating,
    Done { message: String },
    Failed { error: String },
}

/// A pending remote `sudo` approval request waiting on the owner.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SudoRequest {
    pub id: String,
    pub host: String,
    pub user: String,
    #[serde(default)]
    pub rhost: Option<String>,
    pub command: String,
    pub created_ms: u64,
    pub expires_ms: u64,
}

#[cfg(test)]
mod tests {
    use super::{Fonts, TerminalInfo};

    #[test]
    fn font_sizes_clean_to_whole_px_within_range() {
        let clean = |terminal_size: f32, code_size: f32| {
            let f = Fonts { terminal_size, code_size, ..Fonts::default() }.clean();
            (f.terminal_size, f.code_size)
        };
        assert_eq!(clean(14.5, 13.6), (14., 14.));
        assert_eq!(clean(4., 40.), (8., 32.));
        assert_eq!(clean(f32::NAN, 13.), (14., 13.));
    }

    #[test]
    fn a_terminal_is_called_by_its_title_else_its_name_else_its_command() {
        let mut t: TerminalInfo = serde_json::from_str(r#"{"address":"t1","state":"live","agent":"bash"}"#).unwrap();
        assert_eq!(t.label(), "bash");
        t.name = Some("dev-8e40d4".into());
        assert_eq!(t.label(), "dev-8e40d4");
        t.split_name = Some("dev".into());
        assert_eq!(t.label(), "dev");
        t.title = Some("htop".into());
        assert_eq!(t.label(), "htop");
    }
}
