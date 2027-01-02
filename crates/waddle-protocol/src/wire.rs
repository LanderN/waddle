//! WebSocket wire protocol between `waddle serve` and Waddle UI clients (native + wasm32).

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::agent::Agent;
use crate::layout::{Content, Dir, Drop, Layout};
use crate::model::{
    AgentUpdateInfo, Automation, BotInfo, Closing, Fonts, TaskAutomation, MachineStatus, PendingTask, ProbesSnapshot, ProjectInfo, RepoStatus,
    SessionOption, SessionView, SharedSettings, Split, SudoRequest, TaskInfo, TerminalInfo, TimerState,
};
use crate::review::{RepoSnapshot, ReviewDiff};
use crate::terminal::{
    TermFrame, TermKeyEvent, TermMods, TermMouseAction, TermMouseButton, TermPointer, TermSelect,
};
use crate::todo::{LinkState, Todo, TodoStatus};

/// Full initial state pushed immediately upon WebSocket connect.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub server_version: String,
    pub home: PathBuf,
    pub bots_dir: PathBuf,
    pub layout: Layout,
    pub layout_rev: u64,
    pub sessions: Vec<SessionView>,
    pub terminals: Vec<TerminalInfo>,
    pub tasks: Vec<TaskInfo>,
    pub links: Vec<(PathBuf, PathBuf)>,
    pub machines: Vec<MachineStatus>,
    #[serde(default)]
    pub projects: Vec<ProjectInfo>,
    /// The models claude on the server's machine last offered, value and name; empty until a chat
    /// there got them.
    #[serde(default)]
    pub claude_models: Vec<(String, String)>,
    pub reviews: HashMap<PathBuf, Vec<RepoStatus>>,
    pub bots: Vec<BotInfo>,
    pub pending_tasks: Vec<PendingTask>,
    pub probes: ProbesSnapshot,
    pub settings: SharedSettings,
    #[serde(default)]
    pub available_agents: Vec<Agent>,
    /// Installed local agent versions and latest update status.
    #[serde(default)]
    pub agent_updates: Vec<AgentUpdateInfo>,
    /// Pending remote `sudo` approval requests.
    #[serde(default)]
    pub sudo_requests: Vec<SudoRequest>,
    pub listed: bool,
    /// Open todos and those closed in the last week.
    #[serde(default)]
    pub todos: Vec<Todo>,
    /// The state of the merge requests and issues the todos link, by URL.
    #[serde(default)]
    pub link_states: HashMap<String, LinkState>,
    /// Every bot's scheduled prompts, soonest first.
    #[serde(default)]
    pub automations: Vec<Automation>,
    /// MetroGnome's timer; none while Waddle is not paired with it.
    #[serde(default)]
    pub timer: Option<TimerState>,
    /// MetroGnome is asking the owner whether Waddle may use it.
    #[serde(default)]
    pub timer_pairing: bool,
    /// Linear's team keys (see `time::known_team`); empty when unknown.
    #[serde(default)]
    pub issue_teams: Vec<String>,
    /// The Linear workspace's URL key (`linear.app/<key>/…`); none when unknown.
    #[serde(default)]
    pub linear_url_key: Option<String>,
}

/// Server-to-client WebSocket messages.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    Snapshot(Box<Snapshot>),
    LayoutChanged {
        rev: u64,
        layout: Layout,
    },
    SessionsChanged {
        sessions: Vec<SessionView>,
    },
    TerminalsChanged {
        terminals: Vec<TerminalInfo>,
        listed: bool,
    },
    TasksChanged {
        tasks: Vec<TaskInfo>,
        links: Vec<(PathBuf, PathBuf)>,
        machines: Vec<MachineStatus>,
        #[serde(default)]
        projects: Vec<ProjectInfo>,
        #[serde(default)]
        claude_models: Vec<(String, String)>,
    },
    ReviewsChanged {
        task: PathBuf,
        repos: Vec<RepoStatus>,
    },
    BotsChanged {
        bots: Vec<BotInfo>,
    },
    PendingTasksChanged {
        pending: Vec<PendingTask>,
    },
    ProbesChanged {
        probes: Box<ProbesSnapshot>,
    },
    SettingsChanged {
        settings: SharedSettings,
    },
    TodosChanged {
        todos: Vec<Todo>,
    },
    LinkStatesChanged {
        states: HashMap<String, LinkState>,
    },
    AutomationsChanged {
        automations: Vec<Automation>,
    },
    TimerChanged {
        timer: Option<TimerState>,
        pairing: bool,
    },
    /// Why this client's `PairTimer` failed.
    PairTimerFailed {
        error: String,
    },
    AgentUpdatesChanged {
        agents: Vec<AgentUpdateInfo>,
    },
    SudoRequestsChanged {
        requests: Vec<SudoRequest>,
    },
    IssueTeamsChanged {
        teams: Vec<String>,
        #[serde(default)]
        url_key: Option<String>,
    },
    /// Status transition worth notifying if the client isn't actively viewing `session`.
    Notify {
        session: String,
        title: String,
        body: String,
    },
    Error {
        message: String,
    },
    /// Raw UTF-8 JSONL lines appended to a session's transcript. A subscription from offset 0
    /// starts at the transcript's tail, led by a `capabilities` line from the bridge's last
    /// `started` line when the tail leaves it out; older lines come through `LoadTranscriptHistory`.
    TranscriptChunk {
        session: String,
        next_offset: u64,
        /// When true, client resets its `Transcript` before feeding `data`.
        reset: bool,
        data: String,
        /// The offset `data` starts at; after a reset, everything before it is unsent history.
        #[serde(default)]
        start: u64,
        /// The `agent` of the subscription this answers.
        #[serde(default)]
        agent: Option<String>,
    },
    /// Reply to `LoadTranscriptHistory`: the complete lines from `start` up to `before`,
    /// or none, with `start` at `before`, when they could not be read.
    TranscriptHistory {
        session: String,
        start: u64,
        before: u64,
        data: String,
        /// The `agent` of the request this answers.
        #[serde(default)]
        agent: Option<String>,
    },
    BackgroundOutput {
        session: String,
        task_id: String,
        text: Option<String>,
    },
    /// Reply to `LoadReviewDiff`: unified diffs for the requested git snapshot ranges, none when
    /// they could not be loaded.
    ReviewDiff {
        session: String,
        request_id: u64,
        diff: Option<ReviewDiff>,
    },
    /// Reply to `ReadReviewLines`: 1-based slice of unchanged context lines for expansion.
    ReviewLines {
        session: String,
        request_id: u64,
        lines: Vec<String>,
    },
    TermFrame(TermFrame),
    TermClipboard {
        address: String,
        text: String,
    },
    /// Reply to `RemoveTask` without `trash_leftovers` when the task folder holds more than its
    /// links: nothing was removed, and `leftovers` names what it holds.
    TaskLeftovers {
        task: PathBuf,
        leftovers: Vec<String>,
    },
    /// A kitty graphics image's pixels, sent to a client once before the first frame that places
    /// it. `id` changes whenever the pixels do.
    TermImage {
        address: String,
        id: u64,
        /// PNG, base64.
        png: String,
    },
    /// Images to open in the image viewer (`waddle show`): PNG, JPEG, GIF or WebP bytes, base64.
    ShowImages {
        images: Vec<String>,
    },
    /// Reply to `CreateBot` when validation fails so the popover shows the error inline.
    BotError {
        message: String,
    },
    /// Reply to `CheckCron`: the line in plain words and its next run (seconds since the epoch;
    /// none when it matches no date soon), or why it doesn't parse.
    CronChecked {
        cron: String,
        #[serde(default)]
        schedule: Option<String>,
        #[serde(default)]
        next_run: Option<i64>,
        #[serde(default)]
        error: Option<String>,
    },
    /// Reply to `SaveAutomation`: why nothing was written, or none once it was.
    AutomationSaved {
        #[serde(default)]
        error: Option<String>,
    },
    /// A local `waddle split` on a peer server, forwarded to `/ws?peer=1` subscribers so they can
    /// place it beside that chat in their own layout.
    PeerSplit {
        split: Split,
    },
    /// Reply to `ClientMsg::PeerOpenShell`.
    PeerShellOpened {
        request_id: u64,
        result: Result<String, String>,
    },
    /// Reply to `ClientMsg::PeerCreateChat`.
    PeerChatCreated {
        request_id: u64,
        result: Result<String, String>,
    },
    /// Reply to `ClientMsg::PeerCreateTask`.
    PeerTaskCreated {
        request_id: u64,
        result: Result<(PathBuf, String), String>,
    },
    /// Reply to `ClientMsg::PeerCreateBot`.
    PeerBotCreated {
        request_id: u64,
        result: Result<String, String>,
    },
    /// Wraps a direct reply or stream message for downstream client `stream` on a `/ws?peer=1` link.
    PeerReply {
        stream: u64,
        msg: Box<ServerMsg>,
    },
    /// Application-level keepalive reply to `ClientMsg::Ping`.
    Pong,
}

/// High-level synced layout operations sent by clients and executed atomically on the server.
/// `area` is the sending client's main area in rems, which new splits fit in (`Layout::area`); a
/// client showing the tab's panes as tabs sends none, so the server keeps the last one it got.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum LayoutOp {
    Split { dir: Dir, #[serde(default)] area: Option<(f32, f32)> },
    Choose { pane: u64, agent: Option<Agent> },
    Open { task: Option<PathBuf>, content: Content, #[serde(default)] area: Option<(f32, f32)> },
    OpenTask { task: PathBuf, #[serde(default)] area: Option<(f32, f32)> },
    OpenSubagent { session: String, tool: String, #[serde(default)] area: Option<(f32, f32)> },
    OpenReview { session: String, #[serde(default)] turn: Option<String>, #[serde(default)] area: Option<(f32, f32)> },
    OpenBot { name: String, #[serde(default)] area: Option<(f32, f32)> },
    /// A code block's Run: a shell split beside `session`'s chat, in its folder, with `code` typed
    /// into it.
    RunCode { session: String, code: String, #[serde(default)] area: Option<(f32, f32)> },
    AddAgent { task: PathBuf, agent: Option<Agent>, #[serde(default)] area: Option<(f32, f32)> },
    AddTerminal { task: PathBuf, #[serde(default)] area: Option<(f32, f32)> },
    /// An empty pane in the task, placed as `AddTerminal` places its shell.
    AddPane { task: PathBuf, #[serde(default)] area: Option<(f32, f32)> },
    ShellTab {
        #[serde(default)]
        machine: Option<String>,
    },
    Focus { pane: u64 },
    FocusToward { dx: f32, dy: f32 },
    Resize { dir: Dir, delta: f32 },
    SetRatio { path: Vec<bool>, ratio: f32 },
    MovePane { pane: u64, target: u64, drop: Drop },
    StepTask { by: isize, nth: Option<usize> },
    Close { what: Closing },
    /// Folds a pane by hand; `focus` takes the focus when the folded pane had it. Focusing a folded
    /// pane opens it.
    Fold { pane: u64, focus: Option<u64> },
    /// Marks a pane "Keep open", or takes the mark off.
    Pin { pane: u64, on: bool },
    MarkSeen { content: Content },
}

/// Client-to-server WebSocket messages.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    Layout(LayoutOp),
    SendMessage {
        session: String,
        line: String,
        force: bool,
    },
    SetSessionOption {
        session: String,
        option: SessionOption,
        value: Option<String>,
    },
    SetAutoTitle {
        session: String,
        title: String,
    },
    /// The owner's own title for a chat, a bot's included; auto-titling stops for it.
    Rename {
        session: String,
        title: String,
    },
    Interrupt {
        session: String,
    },
    /// Drops a message claude never took in: a queued one, or one left unsent when claude
    /// exited (see `chat::Transcript::unsent`).
    DropUnsent {
        session: String,
        uuid: String,
    },
    Resume {
        session: String,
    },
    End {
        session: String,
    },
    /// Ends the session if it runs and resumes it in claude's CLI (`cli`) or in Waddle's chat.
    SwitchMode {
        session: String,
        cli: bool,
    },
    Archive {
        session: String,
    },
    Unarchive {
        session: String,
    },
    CreateTask {
        text: String,
        images: Vec<(String, Vec<u8>)>,
        agent: Agent,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
        #[serde(default)]
        mode: Option<String>,
        machine: Option<String>,
        #[serde(default)]
        projects: Vec<String>,
        area: (f32, f32),
    },
    DismissPending {
        id: u64,
    },
    RemoveTask {
        task: PathBuf,
        /// Moves what else the task folder holds to the trash (see `ServerMsg::TaskLeftovers`).
        #[serde(default)]
        trash_leftovers: bool,
    },
    /// Sets a task's timer target by hand, or clears it with no `issue`.
    SetTaskIssue {
        task: PathBuf,
        issue: Option<String>,
    },
    /// Sets a task's title, or clears it back to the name its slug gives with no `title`.
    SetTaskTitle {
        task: PathBuf,
        title: Option<String>,
    },
    CreateBot {
        name: String,
        agent: Agent,
        #[serde(default)]
        machine: Option<String>,
        area: (f32, f32),
    },
    RemoveBot {
        name: String,
    },
    /// Reads a cron line for the Automations editor; answered with `CronChecked`.
    CheckCron {
        cron: String,
    },
    /// Sets bot `bot`'s run `index` (`Automation::index`) to `cron` and `prompt`, unless the run in
    /// its `schedule.toml` no longer has `old_cron` and `old_prompt`. Answered with `AutomationSaved`.
    SaveAutomation {
        bot: String,
        index: usize,
        old_cron: String,
        old_prompt: String,
        cron: String,
        prompt: String,
    },
    /// Adds a run with `cron` and `prompt` at the end of bot `bot`'s `schedule.toml`. Answered
    /// with `AutomationSaved`.
    AddBotAutomation {
        bot: String,
        cron: String,
        prompt: String,
    },
    /// Writes task automation `automation`: a new file with no `old`, else over the file, unless
    /// it no longer holds `old`. Answered with `AutomationSaved`.
    SaveTaskAutomation {
        #[serde(default)]
        old: Option<TaskAutomation>,
        automation: TaskAutomation,
    },
    /// Starts a run of task automation `name` now.
    RunAutomation {
        name: String,
    },
    /// Picks whether new chats run in Waddle's chat or the agent's own CLI.
    SetAgentCli {
        on: bool,
    },
    /// Turns auto-resume after the usage limit on or off.
    SetAutoResume {
        on: bool,
    },
    /// Picks whether a right-click in a terminal pane goes to its program or opens the menu.
    SetTerminalRightClick {
        on: bool,
    },
    /// Picks the agent New task and new chats start with.
    SetAgent {
        agent: Agent,
    },
    /// Picks the permission mode new chats start in; none for the agent's default.
    SetMode {
        mode: Option<String>,
    },
    /// Queries installed local agent versions.
    RefreshAgentVersions,
    /// Runs the CLI's own `update` command for `agent`, or every installed local agent when none.
    UpdateAgent {
        #[serde(default)]
        agent: Option<Agent>,
    },
    /// Approves or denies a pending remote `sudo` request.
    AnswerSudo {
        id: String,
        allow: bool,
    },
    /// Sets `SharedSettings::project_roots`.
    SetProjectRoots {
        roots: Vec<String>,
    },
    /// Sets `SharedSettings::peers` (peer machine name -> `waddle serve` base URL).
    SetPeers {
        peers: BTreeMap<String, String>,
    },
    /// Has MetroGnome ask the owner whether Waddle may use it.
    PairTimer,
    /// Forgets MetroGnome's token, which turns time tracking off.
    UnpairTimer,
    /// Sets `SharedSettings::fonts`.
    SetFonts {
        fonts: Fonts,
    },
    /// Sets `SharedSettings::chat_width`.
    SetChatWidth {
        width: Option<u32>,
    },
    /// Starts MetroGnome's timer on `target`, an issue key or a fixed task's name.
    StartTimer {
        target: String,
    },
    /// Stops MetroGnome's timer.
    StopTimer,
    /// Moves a todo to another column, or closes it as done.
    SetTodoStatus {
        id: String,
        status: TodoStatus,
    },
    SubscribeTranscript {
        session: String,
        from_offset: u64,
        /// The subagent whose view sent the request; each view of a session keeps its own
        /// subscription and offset.
        #[serde(default)]
        agent: Option<String>,
    },
    UnsubscribeTranscript {
        session: String,
        #[serde(default)]
        agent: Option<String>,
    },
    /// Asks for the page of a transcript that ends at `before` (see `TranscriptHistory`).
    LoadTranscriptHistory {
        session: String,
        before: u64,
        #[serde(default)]
        agent: Option<String>,
    },
    ReadBackgroundOutput {
        session: String,
        task_id: String,
        path: PathBuf,
        lines: usize,
    },
    /// Asks the server for unified diffs of git turn/session snapshot ranges on `session`'s machine.
    LoadReviewDiff {
        session: String,
        request_id: u64,
        repos: Vec<RepoSnapshot>,
    },
    /// Asks the server for 1-based lines `[start_line, end_line]` of a file (from a git snapshot
    /// tree when `repo`/`after_tree`/`repo_rel` are set, else from `path` on disk) to expand
    /// collapsed context in the Review pane.
    ReadReviewLines {
        session: String,
        request_id: u64,
        path: String,
        #[serde(default)]
        repo: Option<String>,
        #[serde(default)]
        after_tree: Option<String>,
        #[serde(default)]
        repo_rel: Option<String>,
        start_line: usize,
        end_line: usize,
    },
    TermAttach {
        address: String,
        cols: u16,
        rows: u16,
    },
    TermDetach {
        address: String,
    },
    TermKey {
        address: String,
        event: TermKeyEvent,
    },
    TermPaste {
        address: String,
        text: String,
    },
    TermResize {
        address: String,
        cols: u16,
        rows: u16,
    },
    TermScroll {
        address: String,
        delta: i32,
    },
    /// Copies the terminal's selection, or, from clients that select locally, the viewport cells
    /// `from`..=`to`.
    TermCopy {
        address: String,
        #[serde(default)]
        from: Option<(u16, u32)>,
        #[serde(default)]
        to: Option<(u16, u32)>,
    },
    TermSelect {
        address: String,
        step: TermSelect,
        pointer: TermPointer,
    },
    TermSelectAll {
        address: String,
    },
    /// A mouse event for a program that asked for mouse reports.
    TermMouse {
        address: String,
        action: TermMouseAction,
        button: Option<TermMouseButton>,
        mods: TermMods,
        pointer: TermPointer,
    },
    /// Reports which session this client window is actively looking at (none when unfocused or
    /// showing something else), so `waddle serve` can suppress Web Push for already-seen chats.
    SetViewing {
        session: Option<String>,
    },
    /// Wraps a client-scoped message on a `/ws?peer=1` link with downstream client id `stream`.
    PeerWrap {
        stream: u64,
        msg: Box<ClientMsg>,
    },
    /// Notifies a peer server that downstream client `stream` disconnected, dropping its
    /// transcript and terminal subscriptions.
    PeerClientDisconnected {
        stream: u64,
    },
    /// Spawns a shell on a peer server (optionally in `cwd` and running `code`), answered with
    /// `ServerMsg::PeerShellOpened`.
    PeerOpenShell {
        request_id: u64,
        cwd: Option<PathBuf>,
        #[serde(default)]
        code: Option<String>,
    },
    /// Creates a new chat session in `task` on a peer server, answered with `ServerMsg::PeerChatCreated`.
    PeerCreateChat {
        request_id: u64,
        task: PathBuf,
        agent: Agent,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
        #[serde(default)]
        mode: Option<String>,
        #[serde(default)]
        prompt: Option<String>,
    },
    /// Creates a task and its first chat on a peer server, answered with `ServerMsg::PeerTaskCreated`.
    PeerCreateTask {
        request_id: u64,
        text: String,
        images: Vec<(String, Vec<u8>)>,
        agent: Agent,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
        #[serde(default)]
        mode: Option<String>,
        #[serde(default)]
        projects: Vec<String>,
    },
    /// Creates (or opens, when `open_only`) a bot and its session on a peer server, answered with
    /// `ServerMsg::PeerBotCreated`.
    PeerCreateBot {
        request_id: u64,
        name: String,
        agent: Agent,
        #[serde(default)]
        open_only: bool,
    },
    /// Kills an owned terminal on a peer server when its pane closes.
    PeerKillTerminal {
        address: String,
    },
    /// Application-level keepalive probe so browser clients detect half-open sockets.
    Ping,
}

#[cfg(test)]
mod tests {
    use super::ClientMsg;

    #[test]
    fn term_copy_from_clients_that_select_locally_keeps_its_range() {
        let json = r#"{"type":"term_copy","address":"a","from":[0,1],"to":[3,1]}"#;
        let msg: ClientMsg = serde_json::from_str(json).unwrap();
        assert!(matches!(msg, ClientMsg::TermCopy { from: Some((0, 1)), to: Some((3, 1)), .. }));
    }
}
