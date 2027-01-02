//! A session's transcript (the JSONL its bridge writes) read into chat items.
//! Pure state machine with no filesystem or GPUI dependencies.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine;
use serde_json::Value;

use crate::agent::Agent;
use crate::review::{RepoSnapshot, SnapshotFile, TurnSnapshot};
use crate::{time, timeline};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageKind {
    Png,
    Jpeg,
    Gif,
    Webp,
}

impl ImageKind {
    /// Detects the image format from magic header bytes.
    pub fn sniff(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some(Self::Png)
        } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
            Some(Self::Jpeg)
        } else if bytes.starts_with(b"GIF89a") || bytes.starts_with(b"GIF87a") {
            Some(Self::Gif)
        } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
            Some(Self::Webp)
        } else {
            None
        }
    }

    pub fn from_mime(mime: &str) -> Option<Self> {
        match mime.trim().to_ascii_lowercase().as_str() {
            "image/png" => Some(Self::Png),
            "image/jpeg" | "image/jpg" => Some(Self::Jpeg),
            "image/gif" => Some(Self::Gif),
            "image/webp" => Some(Self::Webp),
            _ => None,
        }
    }

    pub fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
        }
    }
}

/// Returns the MIME type matching `bytes`'s header when recognized, falling back to `fallback`.
/// Browsers, clipboards, and filenames can mislabel an image's format (e.g. `image/jpeg` for PNG
/// bytes), which agent APIs reject if `media_type` disagrees with the payload header.
pub fn sniff_image_mime<'a>(bytes: &[u8], fallback: &'a str) -> &'a str {
    ImageKind::sniff(bytes).map(ImageKind::mime).unwrap_or(fallback)
}

#[derive(Clone, Debug)]
pub struct ImageBytes {
    pub kind: ImageKind,
    pub bytes: Arc<[u8]>,
}

pub enum Item {
    User { text: String, images: Vec<ImageBytes> },
    /// claude's prose; `summary` for a thinking block the server tagged as narration (its summary
    /// of the prose between tool calls, see `narration`), which shows as prose marked "summary".
    Assistant { text: String, summary: bool },
    Thinking { text: String },
    Tool(Tool),
    /// A permission request; an AskUserQuestion request is a `Question` instead.
    Permission { request_id: String, tool: String, input: Value, suggestions: Value, options: Value, answer: Answer },
    /// AskUserQuestion's questions; `answers` is what the owner sent, by question text.
    /// `acp_prompt`: Antigravity ends the turn when asking and expects the answer in the next prompt.
    Question { request_id: String, input: Value, answer: Answer, answers: Value, acp_prompt: bool },
    /// A bot's claude restarted with a fresh context.
    Restarted,
    /// A turn that ended in an error or was interrupted.
    Notice(String),
    /// claude stopped on the plan's usage limit, which lifts at `resets` (seconds since the
    /// epoch). Every limit message until the next reply or user message folds into one.
    Limit { resets: Option<i64> },
    /// A message Waddle itself sent, such as a bot's request to save its memory.
    Info(String),
    /// A `/clear`: claude goes on in a new, empty conversation.
    Cleared,
    /// claude compacted the context: what started it (`manual`, `auto`) and the tokens before.
    Compacted { trigger: Option<String>, pre_tokens: Option<u64> },
    /// One of claude's own events in a line: a system event.
    Note(String),
    /// A message from another session: one a terminal sent with `hc send` (see `hc_message`),
    /// one another Claude session sent (Claude Code's SendMessage between sessions), or a
    /// subagent's hand-back report (its Agent call keeps a copy too). `at`: when it arrived.
    Message { from: Sender, text: String, at: Option<i64> },
    /// Something shown collapsed under a label, opening to `body`: a content block or line type
    /// Waddle doesn't render, a hidden message, a note's details.
    Folded { label: String, body: String },
}

/// Who sent a `Message`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Sender {
    /// A terminal, by its hc name: `bot-<bot>` for a bot, `pd-<first 8 of its session id>` for a
    /// chat, anything else for a terminal Waddle didn't start.
    Terminal(String),
    /// A Claude session or subagent, by the name claude gives it.
    Session(String),
    /// A subagent of this chat handing back its report, by its Agent call's description.
    Subagent(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Answer {
    Pending,
    Allowed,
    /// Allowed, with the request's permission suggestions applied.
    AlwaysAllowed,
    Denied,
    /// claude withdrew the request (control_cancel_request), e.g. after an interrupt.
    Withdrawn,
}

pub struct Tool {
    /// claude's `tool_use` id.
    pub id: String,
    pub name: String,
    pub input: Value,
    pub result: Option<String>,
    /// A `!` command's stderr (see `Transcript::add_bash_mode`); claude's own calls give theirs in `result`.
    pub stderr: String,
    pub is_error: bool,
    pub images: Vec<ImageBytes>,
    /// A subagent's own messages, for an Agent/Task call: its prompt, then what it wrote and ran.
    pub children: Vec<Item>,
    /// A subagent's task while it runs, for an Agent/Task call; none once it finished.
    pub run: Option<Run>,
    /// Why claude's permission check refused the call, from its `permission_denied`.
    pub denied: Option<String>,
    /// A file edit's hunks as claude reports them with its result (`structuredPatch`).
    pub patch: Value,
    /// How long a subagent's call took, from its result or its task's last usage.
    pub duration_ms: Option<u64>,
    /// When claude made the call: its message's `timestamp`, else the line's `written_at`. For a
    /// call that waited, when the one before it finished.
    pub started: Option<i64>,
    /// For a Bash call whose command runs, or ran, in the background: `result` is then claude's
    /// answer that it does, given while the command still runs.
    pub background: Option<Background>,
    /// Whether this is the server's stand-in for a call before the loaded lines.
    pub carried: bool,
    /// Whether claude has yet to start this unanswered call (see `timeline::mark_waiting`).
    pub waiting: bool,
}

/// How a command in the background is doing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Background {
    Running,
    Completed,
    Failed,
    /// Stopped or killed, or still running when claude exited or restarted.
    Stopped,
}

impl Tool {
    pub fn failed(&self) -> bool {
        match self.background {
            Some(b) => b == Background::Failed,
            None => self.result.is_some() && self.is_error,
        }
    }
}

/// One item in an agent's checklist (`TodoWrite` or `update_steps`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TodoStatus {
    Pending,
    InProgress,
    Done,
    Skipped,
    Failed,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Todo {
    pub title: String,
    pub active: Option<String>,
    pub status: TodoStatus,
}

/// A message on its way to claude, from the bridge's `sent` and `queued` lines.
#[derive(Clone)]
pub struct Outgoing {
    pub uuid: String,
    pub text: String,
    pub images: Vec<ImageBytes>,
    pub queued: bool,
}

/// A running subagent, from its `task_started` until its `task_notification` or a `task_updated`
/// with a final status.
#[derive(Clone)]
pub struct Run {
    pub kind: String,
    pub activity: Option<String>,
    pub tokens: u64,
    pub started: Option<i64>,
}

/// The block claude is still writing.
#[derive(Default)]
pub struct Partial {
    pub kind: PartialKind,
    pub text: String,
}

#[derive(Default, PartialEq, Eq)]
pub enum PartialKind {
    #[default]
    Text,
    /// A thinking block: only its start is streamed, so `text` stays empty.
    Thinking,
    Tool(String),
    /// claude compacts the context: from a `compacting` status until another status, the
    /// `compact_boundary`, the turn's end or claude's exit.
    Compacting,
}

#[derive(Default)]
pub struct Transcript {
    rest: Vec<u8>,
    pub items: Vec<Item>,
    pub partial: Partial,
    tools: HashMap<String, (usize, Option<usize>)>,
    tasks: HashMap<String, String>,
    /// The tasks of the subagents running, their own subagents included.
    agents: HashSet<String>,
    permissions: HashMap<String, usize>,
    pub context: Option<(u64, u64)>,
    last_used: u64,
    /// The model's context window: from a finished turn, or from another session on the same model.
    window: Option<u64>,
    cache_at: Option<i64>,
    cache_ttl: Option<i64>,
    pub started: Option<i64>,
    /// When claude's latest turn started, from its `init`.
    pub turn_started: Option<i64>,
    /// The latest finished turn's errors: claude repeats a session's errors with every turn.
    told_errors: Vec<String>,
    /// Whether claude's latest turn has its `result`; subagents left running in the background
    /// don't continue it.
    pub turn_ended: bool,
    awaiting_start: bool,
    pub bridge_queues: bool,
    pub bridge_queue_ops: bool,
    pub agent: Agent,
    pub title: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// The models the agent offers, value and name; claude's from the bridge's `models` line.
    pub models: Vec<(String, String)>,
    pub efforts: Vec<(String, String)>,
    pub modes: Vec<(String, String)>,
    /// What claude runs at when the chat picked no effort, from the bridge's `defaults` line.
    pub default_effort: Option<String>,
    /// The permission mode claude reported in its latest `init` since it started, or Waddle last
    /// switched it to.
    init_mode: Option<String>,
    /// `permissions.defaultMode` of claude's merged settings, from the `defaults` line.
    settings_mode: Option<String>,
    /// claude's `spinnerVerbs` setting, from the `defaults` line (see `spinner::verb`).
    pub spinner_verbs: Value,
    pub cwd: Option<PathBuf>,
    pub commands: Vec<String>,
    pub touched: Option<usize>,
    command: Option<String>,
    /// The prompt of the scheduled task that just fired: claude's copy of it that follows is hidden.
    scheduled: Option<String>,
    pub suggestion: Option<String>,
    pub outbox: Vec<Outgoing>,
    /// Messages the owner sent that claude never took in: what the outbox held when the bridge
    /// exited, started again or restarted claude (a queued one stays queued across a restart, as
    /// the bridge still holds it). They stay until a `dropped` line names them.
    pub unsent: Vec<Outgoing>,
    pub todos: Vec<Todo>,
    shells: Vec<Shell>,
    /// The main chat's background commands that ended, by task, with their line for the turn claude
    /// starts for them. The next tool result takes them into the running turn instead.
    ended: Vec<(String, String)>,
    /// The tasks whose line shows: claude's own copy of the notification is hidden.
    woke: HashSet<String>,
    /// The `Limit` row that further limit messages fold into.
    pub limit: Option<usize>,
    /// When the bridge sends "continue" after the usage limit, from its `auto_resume` line.
    pub resume: Option<i64>,
    /// Git turn snapshots recorded by the bridge at the end of turns that changed files.
    pub snapshots: Vec<TurnSnapshot>,
    /// The messages that started a turn, by item, with their uuids. A turn lasts from its message
    /// until claude's `result` with no subagent left running, as the bridge's snapshots of it do;
    /// a message that arrives before that belongs to it.
    pub turn_starts: Vec<(usize, Option<String>)>,
    pub turn_open: bool,
    /// The last main-chat item when a subagent made a call, by the call's id.
    pub(crate) child_at: HashMap<String, usize>,
}

/// A shell command claude runs as a task (`local_bash`).
#[derive(Clone)]
pub struct Shell {
    pub task: String,
    pub description: String,
    pub command: String,
    pub started: Option<i64>,
    pub output: Option<PathBuf>,
    background: bool,
}

impl Transcript {
    pub fn new() -> Transcript {
        Transcript { awaiting_start: true, ..Default::default() }
    }

    pub fn reset(&mut self) {
        *self = Transcript::new();
    }

    /// Records this model's context window in `windows`, or takes it from there when no turn has
    /// finished yet, so the context shows from the first reply rather than after the first turn.
    pub fn share_window(&mut self, windows: &mut HashMap<String, u64>) {
        let Some(model) = self.model.clone() else { return };
        match self.window {
            Some(w) => { windows.insert(model, w); }
            None => self.window = windows.get(&model).copied(),
        }
    }

    /// Feeds raw JSONL bytes (possibly partial at the end); true when at least one complete line
    /// was processed.
    pub fn feed(&mut self, buf: &[u8]) -> bool {
        self.touched = None;
        self.rest.extend_from_slice(buf);
        let Some(end) = self.rest.iter().rposition(|&b| b == b'\n') else { return false };
        let complete: Vec<u8> = self.rest.drain(..=end).collect();
        for line in complete.split(|&b| b == b'\n') {
            if let Ok(v) = serde_json::from_slice::<Value>(line) {
                self.add(&v);
                if self.agent == Agent::Claude && matches!(v["type"].as_str(), Some("assistant" | "user")) { self.mark_waiting(line_time(&v)) }
            }
        }
        true
    }

    fn mark_waiting(&mut self, at: Option<i64>) {
        let subagents: Vec<usize> = self.tasks.values().filter_map(|id| self.tools.get(id)).map(|&(i, _)| i).collect();
        for i in subagents {
            if let Item::Tool(t) = &mut self.items[i] && timeline::mark_waiting(&mut t.children, at).is_some() { self.touch(i) }
        }
        if let Some(i) = timeline::mark_waiting(&mut self.items, at) { self.touch(i) }
    }

    pub fn add(&mut self, v: &Value) {
        let at = v["written_at"].as_str().and_then(time::parse_utc);
        if v["type"] == "waddle" {
            if let Some(a) = v["agent"].as_str().and_then(Agent::parse) {
                self.agent = a;
            }
            match v["event"].as_str() {
                Some("started" | "restarted") => {
                    self.end_compacting();
                    self.told_errors.clear();
                    self.started = None;
                    self.awaiting_start = true;
                    self.resume = None;
                    self.init_mode = None;
                }
                Some("mode") => self.init_mode = v["mode"].as_str().map(String::from),
                Some("defaults") => {
                    self.default_effort = v["effort"].as_str().map(String::from);
                    self.settings_mode = v["mode"].as_str().map(String::from);
                    self.spinner_verbs = v["spinner_verbs"].clone();
                }
                Some("models") => self.models = serde_json::from_value(v["models"].clone()).unwrap_or_default(),
                Some("exited") => { self.started = None; self.awaiting_start = false; self.resume = None; self.end_compacting() }
                Some("auto_resume") => {
                    self.resume = v["at"].as_i64();
                    if let Some(i) = self.limit { self.touch(i) }
                }
                _ => {}
            }
            // `capabilities`: the server's stand-in for a `started` line before a transcript's tail.
            if matches!(v["event"].as_str(), Some("started" | "capabilities")) {
                self.bridge_queues = v["queue"] == true;
                self.bridge_queue_ops = v["queue_ops"] == true;
            }
        }
        if self.awaiting_start && at.is_some() { self.started = at; self.awaiting_start = false }
        if (v["type"] == "system" && v["subtype"] == "status" && v["status"] == "requesting" || v["type"] == "result")
            && let Some(at) = at {
            self.cache_at = Some(at);
        }
        // The server's stand-in for an Agent call (and its result) before a transcript's tail: it
        // tells nothing about the turn running now.
        let carried = v["carried"] == true;
        if matches!(v["type"].as_str(), Some("delta" | "user" | "assistant")) && !carried
            || v["type"] == "waddle" && matches!(v["event"].as_str(), Some("started" | "exited" | "restarted")) {
            self.suggestion = None
        }
        let main = v["parent_tool_use_id"].is_null() && !carried;
        match v["type"].as_str() {
            Some("result") => { self.turn_ended = true; self.end_compacting(); self.close_turn() }
            Some("delta" | "user" | "assistant") if main => self.turn_ended = false,
            Some("system") if v["subtype"] == "init" => self.turn_ended = false,
            // `/compact` between turns: claude compacts before the turn's `init`.
            Some("system") if v["status"] == "compacting" && self.turn_ended => { self.turn_ended = false; self.turn_started = at }
            _ => {}
        }
        match v["type"].as_str() {
            Some("prompt_suggestion") => self.suggestion = v["suggestion"].as_str().map(String::from),
            Some("delta") => self.add_delta(v),
            Some("user") => self.add_user(v),
            Some("assistant") => self.add_assistant(v),
            Some("control_request") if v["request"]["subtype"] != "can_use_tool" => self.fold("control_request", v),
            Some("control_request") => {
                let r = &v["request"];
                let request_id = v["request_id"].as_str().unwrap_or("").to_string();
                self.permissions.insert(request_id.clone(), self.items.len());
                self.items.push(if r["tool_name"] == "AskUserQuestion" {
                    Item::Question {
                        request_id,
                        input: r["input"].clone(),
                        answer: Answer::Pending,
                        answers: Value::Null,
                        acp_prompt: r["acp_prompt"] == true,
                    }
                } else {
                    Item::Permission {
                        request_id,
                        tool: r["tool_name"].as_str().unwrap_or("?").into(),
                        input: r["input"].clone(),
                        suggestions: r["permission_suggestions"].clone(),
                        options: r["acp_options"].clone(),
                        answer: Answer::Pending,
                    }
                });
            }
            Some("control_response") => {
                let r = &v["response"];
                let ours = r["request_id"].as_str().is_some_and(|id| self.permissions.contains_key(id));
                // claude's acknowledgement of a control request Waddle sent (interrupt, set_model, …).
                if r["subtype"] != "error" && !ours { return }
                if r["subtype"] == "error" && !r["request_id"].as_str().is_some_and(|id| self.permissions.contains_key(id)) {
                    self.items.push(Item::Notice(r["error"].as_str().unwrap_or("claude refused the change").to_string()));
                    return;
                }
                let Some(&i) = r["request_id"].as_str().and_then(|id| self.permissions.get(id)) else { return };
                self.touch(i);
                let decided = match &r["response"] {
                    d if d["behavior"] != "allow" => Answer::Denied,
                    d if d["kind"] == "allow_always" || d["updatedPermissions"].as_array().is_some_and(|u| !u.is_empty()) => Answer::AlwaysAllowed,
                    _ => Answer::Allowed,
                };
                match &mut self.items[i] {
                    Item::Permission { answer, .. } => *answer = decided,
                    Item::Question { answer, answers, .. } => {
                        *answer = decided;
                        *answers = r["response"]["updatedInput"]["answers"].clone();
                    }
                    _ => {}
                }
            }
            Some("control_cancel_request") => {
                if let Some(&i) = v["request_id"].as_str().and_then(|id| self.permissions.get(id))
                    && let Item::Permission { answer, .. } | Item::Question { answer, .. } = &mut self.items[i]
                    && *answer == Answer::Pending
                {
                    *answer = Answer::Withdrawn;
                    self.touch(i);
                }
            }
            Some("system") if v["subtype"] == "status" && v["status"] == "compacting" => {
                self.partial = Partial { kind: PartialKind::Compacting, text: String::new() };
            }
            Some("system") if v["subtype"] == "status" => self.end_compacting(),
            Some("system") if v["subtype"] == "compact_boundary" => {
                self.end_compacting();
                let m = &v["compact_metadata"];
                self.context = None;
                self.items.push(Item::Compacted { trigger: m["trigger"].as_str().map(String::from), pre_tokens: m["pre_tokens"].as_u64() });
            }
            Some("system") if matches!(v["subtype"].as_str(), Some("thinking_tokens" | "background_tasks_changed"
                | "permission_check_status" | "hook_started" | "commands_changed" | "vcs_state_changed")) => {}
            Some("system") if v["subtype"] == "hook_response" => {
                if v["outcome"] == "success" && v["exit_code"].as_i64().unwrap_or(0) == 0 { return }
                let why = [&v["stderr"], &v["output"], &v["stdout"], &v["outcome"]].into_iter()
                    .filter_map(|x| x.as_str()).map(str::trim).find(|x| !x.is_empty()).unwrap_or("error");
                let why: String = why.lines().next().unwrap_or("").chars().take(120).collect();
                let hook = v["hook_event"].as_str().or(v["hook_name"].as_str()).unwrap_or("A");
                self.items.push(Item::Note(format!("{hook} hook failed: {why}")));
            }
            Some("system") if v["subtype"] == "permission_denied" => {
                let why = v["decision_reason"].as_str().or(v["decision_reason_type"].as_str()).unwrap_or("denied").to_string();
                match v["tool_use_id"].as_str().and_then(|id| self.tool_mut(id)) {
                    Some(t) => t.denied = Some(why),
                    None => {
                        let tool = v["tool_name"].as_str().unwrap_or("a tool");
                        self.items.push(Item::Notice(format!("Permission denied: {tool} ({why})")));
                    }
                }
            }
            Some("system") if v["subtype"] == "model_refusal_fallback" => self.add_refusal_fallback(v),
            Some("system") if v["subtype"] == "api_retry" => {
                let text = match (v["attempt"].as_u64(), v["max_retries"].as_u64()) {
                    (Some(n), Some(m)) => format!("{RETRYING} (attempt {n}/{m})…"),
                    (Some(n), None) => format!("{RETRYING} (attempt {n})…"),
                    _ => format!("{RETRYING}…"),
                };
                match self.items.last_mut() {
                    Some(Item::Note(last)) if last.starts_with(RETRYING) => *last = text,
                    _ => self.items.push(Item::Note(text)),
                }
            }
            Some("system") => {
                match v["subtype"].as_str() {
                    Some("init") => {
                        self.turn_started = at;
                        let ended = std::mem::take(&mut self.ended);
                        // Unless the turn starts for a message.
                        if self.outbox.iter().all(|o| o.queued) {
                            for (task, line) in ended {
                                self.woke.insert(task);
                                self.items.push(Item::Info(line));
                            }
                        }
                        if let Some(a) = v["agent"].as_str().and_then(Agent::parse) {
                            self.agent = a;
                        }
                        self.model = v["model"].as_str().map(String::from);
                        self.init_mode = v["permissionMode"].as_str().map(String::from);
                        self.cwd = v["cwd"].as_str().map(PathBuf::from);
                        let cmds: Vec<String> = v["slash_commands"].as_array().into_iter().flatten()
                            .filter_map(|c| c.as_str().map(String::from)).collect();
                        if !cmds.is_empty() || self.agent == Agent::Claude {
                            self.commands = cmds;
                        }
                        self.apply_config_options(&v["config_options"]);
                        return;
                    }
                    Some("commands") => {
                        self.commands = v["slash_commands"].as_array().into_iter().flatten()
                            .filter_map(|c| c.as_str().map(String::from)).collect();
                        return;
                    }
                    Some("config_options") => {
                        self.apply_config_options(&v["config_options"]);
                        if let Some(m) = v["model"].as_str() { self.model = Some(m.into()) }
                        return;
                    }
                    Some("usage") => {
                        if let (Some(used), Some(window)) = (v["used"].as_u64(), v["window"].as_u64())
                            && window > 0
                        {
                            self.last_used = used;
                            self.window = Some(window);
                            self.context = Some((used, window));
                        }
                        return;
                    }
                    Some("scheduled_task_fire") => {
                        let content = v["content"].as_str().unwrap_or("Running scheduled task");
                        // claude's "Running scheduled task (Dec 17 9:13am)", time already local.
                        let label = match content.split_once(" (") {
                            Some((what, when)) => format!("{what} · {}", when.trim_end_matches(')')),
                            None => content.to_string(),
                        };
                        let prompt = v["prompt"].as_str().unwrap_or("").trim().to_string();
                        self.items.push(Item::Folded { label, body: prompt.clone() });
                        self.scheduled = Some(prompt);
                        return;
                    }
                    Some("todos") => {
                        let parsed = parse_todos("update_steps", v);
                        if !parsed.is_empty() {
                            self.todos = parsed;
                        }
                        return;
                    }
                    Some(subtype) if subtype.starts_with("task_") => {
                        let known = v["task_id"].as_str().and_then(|t| self.tasks.get(t)).cloned();
                        let tool = known.unwrap_or_else(|| v["tool_use_id"].as_str().unwrap_or("").into());
                        let tool = tool.as_str();
                        match subtype {
                            "task_started" => {
                                if v["task_type"] == "local_agent" && let Some(task) = v["task_id"].as_str() { self.agents.insert(task.into()); }
                                // The server carries a running task's start in front of a tail: once the page
                                // holding it loaded, it arrives twice.
                                if v["task_type"] == "local_bash" && let Some(task) = v["task_id"].as_str()
                                    && !self.shells.iter().any(|c| c.task == task) {
                                    let command = self.tool_mut(tool)
                                        .and_then(|t| t.input["command"].as_str().or(t.input["CommandLine"].as_str()).map(String::from))
                                        .or_else(|| v["command"].as_str().map(String::from));
                                    self.shells.push(Shell {
                                        task: task.into(),
                                        description: v["description"].as_str().unwrap_or("").lines().next().unwrap_or("").into(),
                                        command: command.unwrap_or_default(),
                                        started: v["written_at"].as_str().and_then(time::parse_utc),
                                        output: None,
                                        background: v["is_backgrounded"] == true,
                                    });
                                    if v["is_backgrounded"] == true { self.set_background(tool, Background::Running) }
                                }
                                let (Some(task), false) = (v["task_id"].as_str(), tool.is_empty()) else { return };
                                self.tasks.insert(task.into(), tool.into());
                                if v["task_type"] == "local_agent" && let Some(t) = self.tool_mut(tool) && t.run.is_none() {
                                    t.run = Some(Run {
                                        kind: v["subagent_type"].as_str().unwrap_or("agent").into(),
                                        activity: None,
                                        tokens: 0,
                                        started: v["written_at"].as_str().and_then(time::parse_utc),
                                    });
                                }
                            }
                            "task_progress" => if let Some(run) = self.tool_mut(tool).and_then(|t| t.run.as_mut()) {
                                run.activity = v["description"].as_str().map(String::from);
                                run.tokens = v["usage"]["total_tokens"].as_u64().unwrap_or(run.tokens);
                            },
                            "task_notification" => {
                                self.end_agent(v);
                                self.end_command(v, tool, &v["status"]);
                                if let Some(t) = self.tool_mut(tool) {
                                    t.run = None;
                                    if let Some(ms) = v["usage"]["duration_ms"].as_u64() { t.duration_ms = Some(ms) }
                                }
                            }
                            "task_updated" if !matches!(v["patch"]["status"].as_str(), None | Some("pending" | "running")) => {
                                self.end_agent(v);
                                self.end_command(v, tool, &v["patch"]["status"]);
                                if let Some(t) = self.tool_mut(tool) { t.run = None }
                            }
                            "task_updated" if v["patch"]["is_backgrounded"] == true => {
                                if let Some(c) = self.shells.iter_mut().find(|c| v["task_id"] == c.task.as_str()) {
                                    c.background = true;
                                    self.set_background(tool, Background::Running);
                                }
                            }
                            _ => {}
                        }
                        return;
                    }
                    _ => {}
                }
                let subtype = v["subtype"].as_str().unwrap_or("system");
                let text = note(subtype, v);
                if text.chars().count() > 160 { self.fold(subtype, v) } else { self.items.push(Item::Note(text)) }
            }
            Some("rate_limit_event" | "tool_progress" | "command_lifecycle") => {}
            Some("result") => {
                self.partial = Partial::default();
                self.withdraw_pending(false);
                let window = v["modelUsage"].as_object()
                    .and_then(|m| m.values().filter_map(|u| u["contextWindow"].as_u64()).max());
                if let Some(window) = window {
                    self.window = Some(window);
                    self.context = Some((self.last_used, window));
                }
                let noticed = matches!(self.items.last(), Some(Item::Notice(_))) || self.limit.is_some() && v["is_error"] == true;
                if (v["is_error"] == true || v["subtype"] != "success") && !noticed {
                    // A turn that ran to its end has its reply as `result`, shown already; what went
                    // wrong is in `errors`, each ending in a `[code]`.
                    let errors: Vec<&str> = v["errors"].as_array().into_iter().flatten().filter_map(|e| e.as_str())
                        .map(|e| e.rsplit_once(" [").map_or(e, |(text, _)| text)).collect();
                    if v["terminal_reason"] == "completed" && !errors.is_empty() {
                        let new: Vec<&str> = errors.iter().filter(|e| !self.told_errors.iter().any(|t| t == *e)).copied().collect();
                        if !new.is_empty() { self.items.push(Item::Notice(new.join("\n"))) }
                        self.told_errors = errors.into_iter().map(String::from).collect();
                    } else {
                        self.items.push(Item::Notice(v["result"].as_str().or(v["subtype"].as_str()).unwrap_or("error").to_string()));
                    }
                }
            }
            Some("waddle") if v["event"] == "sent" || v["event"] == "queued" => {
                let joined: Vec<&str> = v["queued"].as_array().into_iter().flatten().filter_map(|u| u.as_str()).collect();
                self.outbox.retain(|o| !joined.contains(&o.uuid.as_str()));
                let (text, images) = text_and_images(&v["message"]["content"]);
                if text.starts_with("[waddle] ") { return }
                let uuid = v["uuid"].as_str().unwrap_or("").to_string();
                let queued = v["event"] == "queued";
                self.outbox.retain(|o| o.uuid != uuid);
                let at = if queued { self.outbox.len() } else { self.outbox.iter().position(|o| o.queued).unwrap_or(self.outbox.len()) };
                self.outbox.insert(at, Outgoing { uuid, text, images, queued });
            }
            Some("waddle") if v["event"] == "dropped" => {
                if let Some(uuid) = v["uuid"].as_str() { self.forget(uuid) }
            }
            // The server's stand-in for a message left unsent before a transcript's tail.
            Some("waddle") if v["event"] == "unsent" => {
                let uuid = v["uuid"].as_str().unwrap_or("").to_string();
                if self.unsent.iter().any(|o| o.uuid == uuid) { return }
                let (text, images) = text_and_images(&v["message"]["content"]);
                self.unsent.push(Outgoing { uuid, text, images, queued: false });
            }
            Some("waddle") if matches!(v["event"].as_str(), Some("auto_resume" | "capabilities" | "defaults" | "mode" | "models")) => {}
            Some("waddle") if v["event"] == "turn_snapshot" => {
                let repos: Vec<RepoSnapshot> = serde_json::from_value(v["repos"].clone()).unwrap_or_default();
                let files: Vec<SnapshotFile> = serde_json::from_value(v["files"].clone()).unwrap_or_default();
                let omitted = v["omitted"].as_u64().unwrap_or(0) as usize;
                let links = serde_json::from_value(v["links"].clone()).unwrap_or_default();
                let unrecorded = v["unrecorded"] == true;
                if !repos.is_empty() || !files.is_empty() || omitted > 0 || unrecorded {
                    self.snapshots.push(TurnSnapshot { at_item: self.items.len(), repos, files, omitted, unrecorded, links });
                    if !self.items.is_empty() { self.touch(self.items.len() - 1) }
                }
            }
            Some("waddle") if v["event"] == "title" => {
                if let Some(title) = v["title"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
                    self.title = Some(title.to_string());
                }
            }
            Some("waddle") if v["event"] == "command" => {
                let text = v["text"].as_str().unwrap_or("").to_string();
                self.command = Some(text.clone());
                // One typed in claude's own CLI has no uuid (see `add_user` on those).
                let uuid = v["uuid"].as_str();
                self.start_turn(uuid, uuid.is_some());
                self.items.push(Item::User { text, images: vec![] });
            }
            Some("conversation_reset") => {
                self.context = None;
                self.cache_at = None;
                self.todos.clear();
                self.turn_open = false;
                self.items.push(Item::Cleared);
            }
            Some("waddle") if v["event"] == "restarted" => {
                self.context = None;
                self.cache_at = None;
                self.end_runs();
                let (queued, lost) = std::mem::take(&mut self.outbox).into_iter().partition(|o| o.queued);
                self.outbox = queued;
                self.keep_unsent(lost);
                self.todos.clear();
                self.items.push(Item::Restarted);
            }
            Some("waddle") if v["event"] == "started" || v["event"] == "exited" => {
                self.end_runs();
                let lost = std::mem::take(&mut self.outbox);
                self.keep_unsent(lost);
            }
            Some(kind) => self.fold(kind, v),
            None => self.fold("line", v),
        }
    }

    /// The permission mode claude runs in when the chat picked none: its latest `init`'s, else its
    /// settings' default.
    pub fn default_mode(&self) -> Option<&str> {
        self.init_mode.as_deref().or(self.settings_mode.as_deref())
    }

    fn apply_config_options(&mut self, options: &Value) {
        let Some(arr) = options.as_array() else { return };
        let pairs = |item: &Value| -> Vec<(String, String)> {
            item["options"].as_array().into_iter().flatten()
                .filter_map(|o| Some((o["value"].as_str()?.into(), o["name"].as_str()?.into())))
                .collect()
        };
        for item in arr {
            let list = pairs(item);
            if list.is_empty() { continue }
            match item["id"].as_str().or(item["category"].as_str()) {
                Some("model") => self.models = list,
                Some("thought_level") => {
                    self.efforts = list;
                    if let Some(cur) = item["currentValue"].as_str().filter(|s| !s.is_empty()) {
                        self.effort = Some(cur.into());
                    }
                }
                Some("mode") => self.modes = list,
                _ => {}
            }
        }
    }

    /// claude retried a message on another model after the first one's safeguards flagged it.
    fn add_refusal_fallback(&mut self, v: &Value) {
        let content = v["content"].as_str().unwrap_or("").trim();
        let label = match v["fallback_model"].as_str() {
            Some(model) if v["direction"] == "retry" => {
                let why = v["api_refusal_category"].as_str().map(|c| format!(" ({c})")).unwrap_or_default();
                format!("Switched to {} after a safeguard flag{why}", model_label(model))
            }
            _ if !content.is_empty() => content.lines().next().unwrap_or("").to_string(),
            _ => return self.fold("model_refusal_fallback", v),
        };
        let body = [v["api_refusal_explanation"].as_str().map(String::from), Some(content.to_string()),
            v["request_id"].as_str().map(|id| format!("Request {id}"))]
            .into_iter().flatten().filter(|s| !s.is_empty() && *s != label).collect::<Vec<_>>().join("\n\n");
        if body.is_empty() { self.items.push(Item::Note(label)) } else { self.items.push(Item::Folded { label, body }) }
    }

    fn end_compacting(&mut self) {
        if self.partial.kind == PartialKind::Compacting { self.partial = Partial::default() }
    }

    fn fold(&mut self, label: &str, v: &Value) {
        let body = serde_json::to_string_pretty(v).unwrap_or_default();
        self.items.push(Item::Folded { label: label.into(), body });
    }

    fn add_delta(&mut self, v: &Value) {
        if let Some(target) = v["target"].as_str() {
            if matches!(self.partial.kind, PartialKind::Tool(_)) { self.partial.text = target.into() }
            return;
        }
        let (kind, piece) = if let Some(t) = v["text"].as_str() {
            (PartialKind::Text, t)
        } else if let Some(name) = v["tool"].as_str() {
            (PartialKind::Tool(name.into()), "")
        } else if v["thinking"] == true {
            (PartialKind::Thinking, "")
        } else {
            return;
        };
        if self.partial.kind != kind || matches!(kind, PartialKind::Tool(_)) {
            self.partial = Partial { kind, text: String::new() };
        }
        self.partial.text.push_str(piece);
    }

    fn add_assistant(&mut self, v: &Value) {
        let parent = v["parent_tool_use_id"].as_str().and_then(|p| self.tools.get(p).copied());
        if let Some(resets) = usage_limit(v) {
            match (parent, v["parent_tool_use_id"].as_str()) {
                (Some((_, None)), Some(p)) => self.push_child(p, Item::Limit { resets }),
                (Some(_), _) => {}
                (None, _) => self.push_limit(resets),
            }
            return;
        }
        if parent.is_none() && v["carried"] != true {
            self.turn_open = true;
            self.limit = None;
            self.partial = Partial::default();
            // claude labels the messages it makes up itself (errors, command output) `<synthetic>`.
            if let Some(model) = v["message"]["model"].as_str().filter(|m| *m != "<synthetic>") { self.model = Some(model.into()) }
            if let Some(u) = v["message"].get("usage") {
                self.last_used = ["input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"]
                    .iter().map(|k| u[k].as_u64().unwrap_or(0)).sum();
                if let Some(window) = self.window { self.context = Some((self.last_used, window)) }
                let written = |k: &str| u["cache_creation"][k].as_u64().is_some_and(|n| n > 0);
                if written("ephemeral_1h_input_tokens") { self.cache_ttl = Some(3600) }
                else if written("ephemeral_5m_input_tokens") { self.cache_ttl = Some(300) }
            }
        }
        for (i, block) in v["message"]["content"].as_array().into_iter().flatten().enumerate() {
            let item = match block["type"].as_str() {
                Some("text") => {
                    let text = block["text"].as_str().unwrap_or("").to_string();
                    if text.trim().is_empty() { continue }
                    Item::Assistant { text, summary: false }
                }
                Some("thinking") => {
                    let text = block["thinking"].as_str().unwrap_or("").trim().to_string();
                    if text.is_empty() { continue }
                    if narration(v, i, block) { Item::Assistant { text, summary: true } } else { Item::Thinking { text } }
                }
                Some("tool_use") if parent.is_some() && block["name"] == "SubagentHandback" => continue,
                // A call the server carried in front of a tail, and the page holding it loaded since.
                Some("tool_use") if block["id"].as_str().is_some_and(|id| self.tools.contains_key(id)) => continue,
                Some("tool_use") => {
                    let mut t = Tool {
                        id: block["id"].as_str().unwrap_or("").into(),
                        name: block["name"].as_str().unwrap_or("?").into(),
                        input: block["input"].clone(),
                        result: None, stderr: String::new(), is_error: false, images: vec![], children: vec![], run: None, denied: None,
                        patch: Value::Null, duration_ms: None, background: None, carried: v["carried"] == true, waiting: false,
                        started: line_time(v),
                    };
                    if is_agent_name(&t.name) && let Some(prompt) = t.input["prompt"].as_str() {
                        t.children.push(Item::User { text: prompt.into(), images: vec![] });
                    }
                    if parent.is_none() && matches!(t.name.as_str(), "TodoWrite" | "update_steps") {
                        let parsed = parse_todos(&t.name, &t.input);
                        if !parsed.is_empty() {
                            self.todos = parsed;
                        }
                    }
                    Item::Tool(t)
                }
                kind => Item::Folded {
                    label: kind.unwrap_or("block").into(),
                    body: serde_json::to_string_pretty(block).unwrap_or_default(),
                },
            };
            let id = block["id"].as_str().unwrap_or("").to_string();
            let is_tool = matches!(item, Item::Tool(_));
            let place = match parent {
                Some((p, None)) => match &mut self.items[p] {
                    Item::Tool(t) => {
                        t.children.push(item);
                        let c = t.children.len() - 1;
                        if is_tool { self.child_at.insert(id.clone(), self.items.len() - 1); }
                        self.touch(p);
                        (p, Some(c))
                    }
                    _ => continue,
                },
                _ => { self.items.push(item); (self.items.len() - 1, None) }
            };
            if is_tool { self.tools.insert(id, place); }
        }
    }

    pub fn cache_expires(&self) -> Option<i64> {
        Some(self.cache_at? + self.cache_ttl.unwrap_or(300))
    }

    pub fn view(&self, agent: Option<&str>) -> &[Item] {
        match agent {
            None => &self.items,
            Some(id) => self.subagent(id).map_or(&[], |t| &t.children),
        }
    }

    pub fn subagent(&self, id: &str) -> Option<&Tool> {
        let &(i, None) = self.tools.get(id)? else { return None };
        match &self.items[i] { Item::Tool(t) => Some(t), _ => None }
    }

    pub fn running(&self) -> Vec<(&Tool, &Run)> {
        let mut running: Vec<_> = self.tasks.values().filter_map(|id| self.subagent(id))
            .filter_map(|t| Some((t, t.run.as_ref()?))).collect();
        running.sort_by_key(|(t, r)| (r.started, t.id.clone()));
        running
    }

    pub fn background(&self) -> Vec<&Shell> {
        self.shells.iter().filter(|c| c.background).collect()
    }

    /// Called when the agent process ends: nothing is left to answer its pending requests.
    fn end_runs(&mut self) {
        self.withdraw_pending(true);
        self.agents.clear();
        self.turn_open = false;
        self.shells.clear();
        self.ended.clear();
        let tools: Vec<String> = self.tasks.values().cloned().collect();
        for id in tools {
            if let Some(t) = self.tool_mut(&id) {
                t.run = None;
                if t.background == Some(Background::Running) { t.background = Some(Background::Stopped) }
            }
        }
    }

    /// Only for shell commands: claude runs a Monitor as a `local_bash` task too.
    fn set_background(&mut self, tool: &str, state: Background) {
        if let Some(t) = self.tool_mut(tool) && matches!(t.name.as_str(), "Bash" | "run_command") {
            t.background = Some(state);
        }
    }

    /// The task of line `v` ended with `status`; a command that ran in the foreground shows its
    /// result instead.
    fn end_command(&mut self, v: &Value, tool: &str, status: &Value) {
        let (state, word) = match status.as_str() {
            Some("completed") => (Background::Completed, "finished"),
            Some("failed") => (Background::Failed, "failed"),
            _ => (Background::Stopped, "stopped"),
        };
        if let Some(i) = self.shells.iter().position(|c| v["task_id"] == c.task.as_str()) {
            let shell = self.shells.remove(i);
            // A subagent's command wakes the subagent.
            if shell.background && !matches!(self.tools.get(tool), Some((_, Some(_)))) {
                let what = if shell.description.is_empty() { shell.command.lines().next().unwrap_or("") } else { &shell.description };
                self.ended.push((shell.task, format!("Background command {word}: {what}")));
            }
        }
        if let Some(t) = self.tool_mut(tool) && t.background.is_some() { t.background = Some(state) }
    }

    /// Notes that the message about to be pushed starts a turn, unless `joins` and one is open.
    fn start_turn(&mut self, uuid: Option<&str>, joins: bool) {
        if !(joins && self.turn_open) { self.turn_starts.push((self.items.len(), uuid.map(String::from))) }
        self.turn_open = true;
    }

    fn close_turn(&mut self) {
        if !self.turn_ended || !self.agents.is_empty() { return }
        self.turn_open = false;
        // The turn's change summary shows under its last item.
        if !self.items.is_empty() { self.touch(self.items.len() - 1) }
    }

    /// A subagent's task ended, by its `task_notification` or `task_updated`.
    fn end_agent(&mut self, v: &Value) {
        if v["task_id"].as_str().is_some_and(|task| self.agents.remove(task)) { self.close_turn() }
    }

    /// Marks pending permissions and questions withdrawn; ACP prompts only when `acp` is set,
    /// since a turn's result leaves them open to be answered by the next user message.
    fn withdraw_pending(&mut self, acp: bool) {
        for i in 0..self.items.len() {
            match &mut self.items[i] {
                Item::Permission { answer, .. } | Item::Question { answer, acp_prompt: false, .. }
                    if *answer == Answer::Pending => *answer = Answer::Withdrawn,
                Item::Question { answer, acp_prompt: true, .. } if acp && *answer == Answer::Pending => *answer = Answer::Withdrawn,
                _ => continue,
            }
            self.touch(i);
        }
    }

    fn touch(&mut self, i: usize) {
        self.touched = Some(self.touched.map_or(i, |t| t.min(i)));
    }

    fn tool_mut(&mut self, id: &str) -> Option<&mut Tool> {
        let &(i, child) = self.tools.get(id)?;
        self.touch(i);
        let Item::Tool(t) = &mut self.items[i] else { return None };
        match child {
            None => Some(t),
            Some(c) => match t.children.get_mut(c) { Some(Item::Tool(t)) => Some(t), _ => None },
        }
    }

    fn add_user(&mut self, v: &Value) {
        if let Some(uuid) = v["uuid"].as_str() { self.forget(uuid) }
        if let Some(prompt) = self.scheduled.take()
            && text_and_images(&v["message"]["content"]).0.trim() == prompt
        {
            return;
        }
        if v["isSynthetic"] == true && v["origin"]["kind"] == "peer" {
            let origin = &v["origin"];
            let body = origin["body"].as_str().or(v["message"]["content"].as_str()).unwrap_or("");
            let text = match body.split_once("The report follows:\n") {
                Some((_, report)) => report.lines().map(|l| l.strip_prefix("  ").unwrap_or(l)).collect::<Vec<_>>().join("\n"),
                None => body.to_string(),
            };
            let tool = origin["from"].as_str().and_then(|t| self.tasks.get(t)).cloned();
            match tool.and_then(|t| self.tool_mut(&t)) {
                Some(tool) => {
                    tool.children.push(Item::Assistant { text: text.clone(), summary: false });
                    let name = tool.input["description"].as_str().filter(|d| !d.is_empty()).unwrap_or(&tool.name).to_string();
                    self.items.push(Item::Message { from: Sender::Subagent(name), text, at: line_time(v) });
                }
                None => {
                    let name = origin["name"].as_str().or(origin["from"].as_str()).unwrap_or("another session");
                    let from = if origin["handback"] == true { format!("{name} subagent") } else { name.to_string() };
                    self.items.push(Item::Message { from: Sender::Session(from), text, at: line_time(v) });
                }
            }
            return;
        }
        if v["isSynthetic"] == true || v["isMeta"] == true {
            let kind = if v["isMeta"] == true { "meta" } else { v["origin"]["kind"].as_str().unwrap_or("synthetic") };
            let content = &v["message"]["content"];
            let body = content.as_str().map(String::from).unwrap_or_else(|| content.as_array().into_iter().flatten()
                .map(|b| b["text"].as_str().map(String::from).unwrap_or_else(|| b.to_string())).collect::<Vec<_>>().join("\n"));
            let folded = Item::Folded { label: format!("Hidden message · {kind}"), body };
            match v["parent_tool_use_id"].as_str() {
                Some(p) => self.push_child(p, folded),
                None => self.items.push(folded),
            }
            return;
        }
        let subagent = v["parent_tool_use_id"].as_str();
        let in_subagent = subagent.is_some();
        let content = &v["message"]["content"];
        if let Some(text) = content.as_str() {
            match subagent {
                Some(p) => self.push_child(p, Item::User { text: text.into(), images: vec![] }),
                None => self.push_user(text.into(), vec![], v),
            }
            return;
        }
        let (mut text, mut images) = (String::new(), vec![]);
        let mut skip = if v["isReplay"] == true && !in_subagent { self.shown_alone(content) } else { 0 };
        for block in content.as_array().into_iter().flatten() {
            match block["type"].as_str() {
                Some("text") if skip > 0 => skip -= 1,
                Some("text") => {
                    if !text.is_empty() { text.push('\n') }
                    text += block["text"].as_str().unwrap_or("");
                }
                Some("image") => images.extend(image(block)),
                Some("tool_result") => {
                    if !in_subagent && v["carried"] != true { self.ended.clear() }
                    let Some(tool) = block["tool_use_id"].as_str().and_then(|id| self.tool_mut(id)) else { continue };
                    tool.is_error = block["is_error"] == true;
                    let mut out = String::new();
                    match &block["content"] {
                        Value::String(s) => out = s.clone(),
                        Value::Array(parts) => for p in parts {
                            match p["type"].as_str() {
                                Some("text") => out += p["text"].as_str().unwrap_or(""),
                                Some("image") => tool.images.extend(image(p)),
                                _ => {}
                            }
                        },
                        _ => {}
                    }
                    if tool.is_error && is_agent_name(&tool.name) { tool.children.push(Item::Notice(out.clone())) }
                    tool.result = Some(out);
                    tool.patch = v["tool_use_result"]["structuredPatch"].clone();
                    let agent_call = is_agent_name(&tool.name).then(|| tool.id.clone());
                    let details = &v["tool_use_result"];
                    if let Some(ms) = details["totalDurationMs"].as_u64() { tool.duration_ms = Some(ms) }
                    if let (Some(task), Some(path)) = (details["backgroundTaskId"].as_str(), details["backgroundOutputPath"].as_str())
                        && let Some(shell) = self.shells.iter_mut().find(|c| c.task == task) {
                            shell.output = Some(PathBuf::from(path));
                        }
                    // A resumed subagent's `task_started` names the SendMessage call that resumed it.
                    if let (Some(call), Some(task)) = (agent_call, details["agentId"].as_str()) { self.tasks.insert(task.into(), call); }
                }
                Some(kind) if !in_subagent =>
                    self.items.push(Item::Folded { label: kind.into(), body: serde_json::to_string_pretty(block).unwrap_or_default() }),
                _ => {}
            }
        }
        if let Some(p) = subagent {
            if !text.is_empty() || !images.is_empty() { self.push_child(p, Item::User { text, images }) }
            return;
        }
        if text.starts_with("[Request interrupted") {
            self.items.push(Item::Notice("Interrupted".into()));
        } else if let Some(info) = text.strip_prefix("[waddle] ") {
            self.items.push(Item::Info(info.to_string()));
        } else if !text.is_empty() || !images.is_empty() {
            self.push_user(text, images, v);
        }
    }

    /// Removes a message from the outbox and the unsent ones: claude took it in, or the owner
    /// dropped it.
    fn forget(&mut self, uuid: &str) {
        self.outbox.retain(|o| o.uuid != uuid);
        self.unsent.retain(|o| o.uuid != uuid);
    }

    fn keep_unsent(&mut self, lost: Vec<Outgoing>) {
        for o in lost {
            if !self.unsent.iter().any(|u| u.uuid == o.uuid) { self.unsent.push(o) }
        }
    }

    /// claude starts a turn with several queued messages by replaying each but the last alone,
    /// then the last with every message's text as its own block: how many of a replay's leading
    /// text blocks are the lone replays that end the items, so each text shows once.
    fn shown_alone(&self, content: &Value) -> usize {
        let blocks: Vec<&str> = content.as_array().into_iter().flatten()
            .filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).map(str::trim).collect();
        (1..blocks.len()).rev().find(|&n| self.items.len() >= n
            && self.items[self.items.len() - n..].iter().zip(&blocks[..n])
                .all(|(item, block)| match item {
                    Item::User { text, .. } => text == block,
                    Item::Message { from: Sender::Terminal(_), text, .. } => hc_message(block).is_some_and(|(_, body)| body == text),
                    _ => false,
                }))
            .unwrap_or(0)
    }

    fn push_limit(&mut self, resets: Option<i64>) {
        if let Some(i) = self.limit
            && let Some(Item::Limit { resets: r }) = self.items.get_mut(i)
        {
            if resets.is_some() { *r = resets }
            self.touch(i);
            return;
        }
        self.limit = Some(self.items.len());
        self.items.push(Item::Limit { resets });
    }

    fn push_child(&mut self, parent: &str, item: Item) {
        let Some(t) = self.tool_mut(parent) else { return };
        let prompt = match (&item, t.children.as_slice()) {
            (Item::User { text, .. }, [Item::User { text: first, .. }]) => text == first,
            _ => false,
        };
        if !prompt { t.children.push(item) }
    }

    /// Pushes the main chat's user message of line `v`.
    fn push_user(&mut self, mut text: String, images: Vec<ImageBytes>, v: &Value) {
        while let Some((before, rest)) = text.split_once("<task-notification>") {
            let Some((block, after)) = rest.split_once("</task-notification>") else { break };
            let task = tag(block, "task-id").unwrap_or("");
            self.ended.retain(|(t, _)| t != task);
            if !self.woke.remove(task) {
                if let Some(stopped) = self.limit_stopped(block) {
                    self.items.push(Item::Note(format!("↻ {stopped} stopped: usage limit")));
                } else if let Some(summary) = tag(block, "summary") {
                    self.items.push(Item::Note(format!("↻ {}", summary.trim())));
                }
            }
            text = format!("{before}{after}");
        }
        let text = text.trim().to_string();
        if text.is_empty() && images.is_empty() { return }
        if text.starts_with("<bash-") { return self.add_bash_mode(&text) }
        if let Some(out) = tag(&text, "local-command-stdout") {
            if !out.trim().is_empty() { self.items.push(Item::Note(out.trim().into())) }
            return;
        }
        let text = match (tag(&text, "command-name"), tag(&text, "command-args")) {
            (Some(name), Some(args)) if !args.trim().is_empty() => format!("{name} {}", args.trim()),
            (Some(name), _) => name.to_string(),
            _ => text,
        };
        if self.command.as_deref() == Some(text.as_str()) {
            self.command = None;
            return;
        }
        self.limit = None;
        for i in 0..self.items.len() {
            if let Item::Question { answer, acp_prompt: true, .. } = &mut self.items[i]
                && *answer == Answer::Pending
            {
                *answer = Answer::Withdrawn;
                self.touch(i);
            }
        }
        // The turns the owner ran in claude's own CLI have no `result`, and their messages, unlike
        // those claude replays to the bridge, no `isReplay`.
        self.start_turn(v["uuid"].as_str(), v["isReplay"] == true || self.agent != Agent::Claude);
        match hc_message(&text) {
            Some((from, body)) if images.is_empty() =>
                self.items.push(Item::Message { from: Sender::Terminal(from.into()), text: body.into(), at: line_time(v) }),
            _ => self.items.push(Item::User { text, images }),
        }
    }
}

const RETRYING: &str = "Retrying API call";

/// The id of a `!` command's row, which has no tool call behind it.
pub const BASH_MODE: &str = "bash-mode";

impl Transcript {
    /// A command the owner ran with `!` in claude's CLI (or the chat's composer): its
    /// `<bash-input>` message becomes a Bash row, and the `<bash-stdout>`/`<bash-stderr>` message
    /// after it (one message in claude's own API request) gives the row its output.
    fn add_bash_mode(&mut self, text: &str) {
        if let Some(command) = tag(text, "bash-input") {
            self.items.push(Item::Tool(Tool {
                id: BASH_MODE.into(), name: "Bash".into(), input: serde_json::json!({"command": unescape(command.trim())}),
                result: None, stderr: String::new(), is_error: false, images: vec![], children: vec![], run: None, denied: None,
                patch: Value::Null, duration_ms: None, started: None, background: None, carried: false, waiting: false,
            }));
        }
        if !text.contains("<bash-stdout>") && !text.contains("<bash-stderr>") { return }
        let out = |name| unescape(tag(text, name).unwrap_or("").trim_end());
        let (stdout, stderr) = (out("bash-stdout"), out("bash-stderr"));
        let failed = tag(text, "bash-exit-code").is_some_and(|c| c.trim() != "0") || stdout.is_empty() && !stderr.is_empty();
        let open = self.items.iter().rposition(|i| matches!(i, Item::Tool(t) if t.id == BASH_MODE && t.result.is_none()));
        let i = open.unwrap_or_else(|| {
            self.add_bash_mode("<bash-input></bash-input>");
            self.items.len() - 1
        });
        if let Item::Tool(t) = &mut self.items[i] {
            (t.result, t.stderr, t.is_error) = (Some(stdout), stderr, failed);
        }
        self.touch(i);
    }


    /// The description of the subagent a failed `<task-notification>` block reports, when the
    /// subagent's last message was a usage limit.
    fn limit_stopped(&self, block: &str) -> Option<String> {
        if tag(block, "status")?.trim() != "failed" { return None }
        let id = match tag(block, "tool-use-id") {
            Some(id) => id.trim().to_string(),
            None => self.tasks.get(tag(block, "task-id")?.trim())?.clone(),
        };
        let agent = self.subagent(&id)?;
        if !matches!(agent.children.last(), Some(Item::Limit { .. })) { return None }
        Some(agent.input["description"].as_str().unwrap_or("Agent").to_string())
    }
}

/// claude's own message that the plan's usage limit is reached (model `<synthetic>`, `error`
/// `rate_limit`): `Some` with the reset time when `v` is one.
pub fn usage_limit(v: &Value) -> Option<Option<i64>> {
    (v["api_error"] == "usage_limit_reached" || v["error"] == "rate_limit")
        .then(|| v["api_error_params"]["rate_limit_info"]["resetsAt"].as_i64())
}

/// Whether thinking block `i` of assistant line `v` is narration: the server's summary of the
/// prose between tool calls rather than claude's reasoning. stream-json lists those blocks in
/// `narration_block_indexes`; claude's own transcript (a chat resumed from the CLI) has no such
/// field, so there the block's `signature` says it: base64 of a protobuf whose field 2.1.8 is
/// the block's kind. A signature that doesn't read counts as thinking.
fn narration(v: &Value, i: usize, block: &Value) -> bool {
    if let Some(listed) = v["narration_block_indexes"].as_array() {
        return listed.iter().any(|n| n.as_u64() == Some(i as u64));
    }
    let Some(bytes) = block["signature"].as_str().and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok()) else { return false };
    [2, 1, 8].into_iter().try_fold(&bytes[..], proto_field) == Some(b"narration".as_slice())
}

/// The first length-delimited field `n` of protobuf message `msg`.
fn proto_field(mut msg: &[u8], n: u64) -> Option<&[u8]> {
    while !msg.is_empty() {
        let key = varint(&mut msg)?;
        let len = match key & 7 {
            0 => { varint(&mut msg)?; continue }
            1 => 8,
            2 => usize::try_from(varint(&mut msg)?).ok()?,
            5 => 4,
            _ => return None,
        };
        let (value, rest) = msg.split_at_checked(len)?;
        if key & 7 == 2 && key >> 3 == n { return Some(value) }
        msg = rest;
    }
    None
}

fn varint(msg: &mut &[u8]) -> Option<u64> {
    let mut v = 0;
    for shift in (0..64).step_by(7) {
        let (&b, rest) = msg.split_first()?;
        *msg = rest;
        v |= u64::from(b & 0x7f) << shift;
        if b < 0x80 { return Some(v) }
    }
    None
}

/// A message `hc send` wrapped as `<hc from="<terminal id> <terminal name>">…</hc>` because it ran
/// in an hc terminal: the sender's terminal name (its id when it has none) and the message.
pub fn hc_message(text: &str) -> Option<(&str, &str)> {
    let (from, body) = text.trim().strip_prefix("<hc from=\"")?.split_once("\">")?;
    let body = body.strip_suffix("</hc>")?.trim();
    Some((from.split_once(' ').map_or(from, |(_, name)| name), body))
}

/// When a transcript line happened: claude's `timestamp`, else the bridge's `written_at`.
fn line_time(v: &Value) -> Option<i64> {
    v["timestamp"].as_str().or(v["written_at"].as_str()).and_then(time::parse_utc)
}

fn tag<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let (_, rest) = text.split_once(&format!("<{name}>"))?;
    rest.split_once(&format!("</{name}>")).map(|(inside, _)| inside)
}

/// Text claude escaped for its tags (`&amp;`, `&lt;`, `&gt;`) as it was.
fn unescape(text: &str) -> String {
    text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&")
}

fn note(subtype: &str, v: &Value) -> String {
    let main = ["message", "status", "content", "text", "error"].iter().find_map(|k| match &v[*k] {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Null => None,
        other => Some(other.to_string()),
    });
    let rest = || v.as_object().into_iter().flatten()
        .filter(|(k, _)| !matches!(k.as_str(), "type" | "subtype" | "session_id" | "uuid"))
        .filter_map(|(k, x)| match x {
            Value::String(s) if s.len() <= 80 => Some(format!("{k}: {s}")),
            Value::Number(n) => Some(format!("{k}: {n}")),
            Value::Bool(b) => Some(format!("{k}: {b}")),
            _ => None,
        }).collect::<Vec<_>>().join(" · ");
    let text = main.unwrap_or_else(rest);
    if text.is_empty() { subtype.to_string() } else { format!("{subtype} · {text}") }
}

pub fn tokens(n: u64) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..1_000_000 => format!("{:.1}k", n as f64 / 1000.),
        _ => format!("{:.1}M", n as f64 / 1_000_000.),
    }
}

fn text_and_images(content: &Value) -> (String, Vec<ImageBytes>) {
    if let Some(text) = content.as_str() { return (text.to_string(), vec![]) }
    let blocks = content.as_array().into_iter().flatten();
    let text = blocks.clone().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n");
    (text, blocks.filter(|b| b["type"] == "image").filter_map(image).collect())
}

fn image(block: &Value) -> Option<ImageBytes> {
    let src = &block["source"];
    let bytes = base64::engine::general_purpose::STANDARD.decode(src["data"].as_str()?).ok()?;
    let kind = ImageKind::sniff(&bytes).or_else(|| ImageKind::from_mime(src["media_type"].as_str()?))?;
    Some(ImageBytes { kind, bytes: bytes.into() })
}

/// Whether a line typed in the chat view is one of the agent's slash commands rather than text to
/// send. True only when the first whitespace-delimited token is `/name` — `/`, then a letter, then
/// letters, digits, `:`, `_` or `-` — so `/clear` and `/model opus` are commands while a filesystem
/// path like `/home/lander/x.docx` or `/tmp/a b.log` (a second `/` in the token) and a bare `/` are
/// not, and go to claude as a user message. A single bare token `/word` (e.g. `/etc`) reads as a
/// command: real paths carry more structure.
pub fn looks_like_command(text: &str) -> bool {
    let Some(name) = text.split_whitespace().next().and_then(|t| t.strip_prefix('/')) else { return false };
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '-'))
}

pub fn image_message(text: &str, images: &[(String, Vec<u8>)]) -> String {
    user_message(text, images).to_string()
}

pub fn user_message(text: &str, images: &[(String, Vec<u8>)]) -> Value {
    let mut content: Vec<Value> = images.iter().map(|(mime, bytes)| serde_json::json!({
        "type": "image",
        "source": {"type": "base64", "media_type": sniff_image_mime(bytes, mime),
            "data": base64::engine::general_purpose::STANDARD.encode(bytes)},
    })).collect();
    if !text.is_empty() { content.push(serde_json::json!({"type": "text", "text": text})) }
    serde_json::json!({"type": "user", "message": {"role": "user", "content": content}})
}

pub fn model_label(id: &str) -> String {
    let id = id.split('[').next().unwrap_or(id);
    if let Some(rest) = id.strip_prefix("claude-") {
        let mut parts = rest.split('-');
        let family = parts.next().unwrap_or("");
        let version: Vec<&str> = parts.filter(|p| p.len() <= 2 && p.bytes().all(|b| b.is_ascii_digit())).collect();
        let mut name: String = family.chars().take(1).flat_map(char::to_uppercase).chain(family.chars().skip(1)).collect();
        if !version.is_empty() { name = format!("{name} {}", version.join(".")) }
        return name;
    }
    if let Some(rest) = id.strip_prefix("gemini-pro-orchestrator") {
        let tier = rest.strip_prefix('-').unwrap_or("carbon");
        let tier: String = tier.chars().take(1).flat_map(char::to_uppercase).chain(tier.chars().skip(1)).collect();
        return format!("Orchestrator ({tier})");
    }
    let parts: Vec<&str> = id.split('-').filter(|p| !matches!(*p, "low" | "medium" | "high" | "xhigh" | "max")).collect();
    parts.into_iter().map(|p| {
        if p.eq_ignore_ascii_case("gpt") {
            "GPT".to_string()
        } else {
            p.chars().take(1).flat_map(char::to_uppercase).chain(p.chars().skip(1)).collect::<String>()
        }
    }).collect::<Vec<_>>().join(" ")
}

pub fn is_agent_name(name: &str) -> bool {
    matches!(name, "Agent" | "Task")
}

pub fn file_path(input: &Value) -> Option<&str> {
    input["file_path"].as_str().or(input["notebook_path"].as_str()).or(input["Path"].as_str())
}

pub fn tool_summary(name: &str, input: &Value, home: &Path) -> String {
    let target = tool_target(name, input);
    if is_file_tool(name) { time::tilde(Path::new(&target), home) } else { target }
}

pub fn parse_todos(name: &str, input: &Value) -> Vec<Todo> {
    let key = match name {
        "TodoWrite" => "todos",
        "update_steps" => "steps",
        _ => return vec![],
    };
    input[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let title = item["title"]
                .as_str()
                .or(item["content"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())?
                .to_string();
            let active = item["activeForm"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let status = match item["status"].as_str().unwrap_or("pending") {
                "done" | "completed" => TodoStatus::Done,
                "in_progress" => TodoStatus::InProgress,
                "skipped" => TodoStatus::Skipped,
                "failed" => TodoStatus::Failed,
                _ => TodoStatus::Pending,
            };
            Some(Todo { title, active, status })
        })
        .collect()
}

pub fn todo_summary(todos: &[Todo]) -> String {
    if todos.is_empty() {
        return String::new();
    }
    let done = todos.iter().filter(|t| t.status == TodoStatus::Done).count();
    let total = todos.len();
    match todos.iter().find(|t| t.status == TodoStatus::InProgress) {
        Some(active) => format!("{done}/{total} · {}", active.active.as_deref().unwrap_or(&active.title)),
        None => format!("{done}/{total}"),
    }
}

pub fn tool_target(name: &str, input: &Value) -> String {
    if matches!(name, "TodoWrite" | "update_steps") {
        let s = todo_summary(&parse_todos(name, input));
        return if s.chars().count() > 120 { s.chars().take(119).collect::<String>() + "…" } else { s };
    }
    let field = |k: &str| input[k].as_str();
    let s = match name {
        "Bash" => field("command"),
        "run_command" => field("CommandLine"),
        _ if is_file_tool(name) => file_path(input),
        "Grep" | "Glob" => field("pattern"),
        "grep_search" => field("Query").or(field("Pattern")),
        "find_by_name" => field("Pattern").or(field("SearchDirectory")),
        "list_dir" => field("DirectoryPath").or(field("Path")),
        "WebFetch" => field("url"),
        "read_url_content" => field("Url").or(field("url")),
        "WebSearch" | "search_web" => field("query"),
        "Task" | "Agent" => field("description"),
        "invoke_subagent" => field("Role").or(field("TypeName")).or(field("Prompt")),
        "send_message" => field("Message").or(field("Recipient")),
        "call_mcp_tool" => field("ToolName").or(field("ServerName")),
        "manage_task" => field("Action"),
        "schedule" => field("Prompt"),
        "Skill" => field("skill"),
        _ => input.as_object().and_then(|o| o.values().find_map(|v| v.as_str())),
    }.unwrap_or_default();
    let line = s.lines().next().unwrap_or("");
    let n = line.chars().count();
    if n <= 120 { return line.to_string() }
    // A long path keeps its end: the file name is what the row shows.
    if is_file_tool(name) { "…".to_string() + &line.chars().skip(n - 119).collect::<String>() }
    else { line.chars().take(119).collect::<String>() + "…" }
}

pub fn is_file_tool(name: &str) -> bool {
    matches!(name, "Read" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit"
        | "read_file" | "edit_file" | "write_file" | "write_to_file" | "apply_patch")
}

/// Parses a unified diff string into `structuredPatch` hunks (`[{oldStart, newStart, lines}]`).
pub fn parse_unified_diff(diff: &str) -> Vec<Value> {
    let mut hunks = Vec::new();
    let mut cur_start: Option<(usize, usize)> = None;
    let mut cur_lines: Vec<String> = Vec::new();

    let flush = |start: &mut Option<(usize, usize)>, lines: &mut Vec<String>, out: &mut Vec<Value>| {
        if let Some((old_start, new_start)) = start.take()
            && !lines.is_empty()
        {
            out.push(serde_json::json!({
                "oldStart": old_start,
                "newStart": new_start,
                "lines": std::mem::take(lines),
            }));
        }
        lines.clear();
    };

    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("@@ ")
            && let Some(header) = rest.split(" @@").next()
            && let Some((old_start, new_start)) = parse_hunk_header(header)
        {
            flush(&mut cur_start, &mut cur_lines, &mut hunks);
            cur_start = Some((old_start, new_start));
            continue;
        }
        if cur_start.is_some() {
            if line.starts_with(' ') || line.starts_with('+') || line.starts_with('-') {
                cur_lines.push(line.to_string());
            } else if line.starts_with('\\') {
                continue;
            }
        }
    }
    flush(&mut cur_start, &mut cur_lines, &mut hunks);

    if hunks.is_empty() {
        let raw: Vec<String> = diff
            .lines()
            .filter(|l| !l.starts_with("--- ") && !l.starts_with("+++ "))
            .filter(|l| l.starts_with(' ') || l.starts_with('+') || l.starts_with('-'))
            .map(String::from)
            .collect();
        if !raw.is_empty() {
            hunks.push(serde_json::json!({"oldStart": 1, "newStart": 1, "lines": raw}));
        }
    }
    hunks
}

fn parse_hunk_header(header: &str) -> Option<(usize, usize)> {
    let mut parts = header.split_whitespace();
    let old = parts.next()?.strip_prefix('-')?;
    let new = parts.next()?.strip_prefix('+')?;
    let old_start = old.split(',').next()?.parse().ok()?;
    let new_start = new.split(',').next()?.parse().ok()?;
    Some((old_start, new_start))
}

/// The last `n` lines of `text`, each as a terminal leaves it after `\r` rewrites.
pub fn last_lines(text: &str, n: usize, cut: bool) -> String {
    let lines: Vec<&str> = text.lines().skip(usize::from(cut))
        .map(|l| l.rsplit('\r').find(|s| !s.is_empty()).unwrap_or("")).collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn output_tail_keeps_the_last_lines_as_a_terminal_shows_them() {
        assert_eq!(last_lines("a\nb\nc\n", 2, false), "b\nc");
        assert_eq!(last_lines("tail of a\nb\n10%\r50%\r100%\r\n", 5, true), "b\n100%");
        assert_eq!(last_lines("", 10, false), "");
    }

    #[test]
    fn listed_thinking_blocks_show_as_summaries() {
        let mut t = Transcript::default();
        t.add(&json!({"type": "assistant", "narration_block_indexes": [0, 1, 3], "message": {"content": [
            {"type": "thinking", "thinking": "Checked the shadow."},
            {"type": "thinking", "thinking": ""},
            {"type": "thinking", "thinking": "Weigh the options."},
            {"type": "text", "text": "Done."}]}}));
        assert!(matches!(&t.items[..], [
            Item::Assistant { text: a, summary: true },
            Item::Thinking { text: b },
            Item::Assistant { text: c, summary: false },
        ] if a == "Checked the shadow." && b == "Weigh the options." && c == "Done."));
    }

    /// claude's own transcript has no `narration_block_indexes`; the signature names the kind.
    #[test]
    fn signatures_name_summaries() {
        let sign = |kind: &str| {
            let inner = [&[0x08, 0x24, 0x42, kind.len() as u8][..], kind.as_bytes()].concat();
            let mid = [&[0x0a, inner.len() as u8][..], &inner].concat();
            base64::engine::general_purpose::STANDARD.encode([&[0x08, 0x04, 0x12, mid.len() as u8][..], &mid].concat())
        };
        let mut t = Transcript::default();
        for sig in [sign("narration"), sign("thinking"), "not base64!".into(), sign("narration")[..12].into()] {
            t.add(&json!({"type": "assistant", "message": {"content": [{"type": "thinking", "thinking": "x", "signature": sig}]}}));
        }
        let summary: Vec<_> = t.items.iter().map(|i| matches!(i, Item::Assistant { summary: true, .. })).collect();
        assert_eq!(summary, [true, false, false, false]);
    }

    #[test]
    fn groups_subagents_and_tracks_requests() {
        let mut t = Transcript::default();
        let lines = [
            json!({"type": "assistant", "parent_tool_use_id": null, "message": {"content": [
                {"type": "thinking", "thinking": "Plan it."},
                {"type": "tool_use", "id": "agent1", "name": "Agent", "input": {"description": "count", "prompt": "Count the files."}}]}}),
            json!({"type": "system", "subtype": "task_started", "task_id": "task1", "tool_use_id": "agent1",
                "task_type": "local_agent", "subagent_type": "Explore", "written_at": "2026-12-11T08:08:47.000Z"}),
            json!({"type": "user", "parent_tool_use_id": "agent1", "message": {"content": [
                {"type": "text", "text": "Count the files."}]}}),
            json!({"type": "system", "subtype": "task_progress", "task_id": "task1", "tool_use_id": "agent1",
                "description": "Running ls", "last_tool_name": "Bash", "usage": {"total_tokens": 61100, "duration_ms": 2811}}),
            json!({"type": "system", "subtype": "task_progress", "task_id": "other", "tool_use_id": "unknown",
                "description": "Running date"}),
            json!({"type": "assistant", "parent_tool_use_id": "agent1", "timestamp": "2026-12-11T08:08:49.500Z", "message": {"content": [
                {"type": "tool_use", "id": "bash1", "name": "Bash", "input": {"command": "ls"}}]}}),
            json!({"type": "system", "subtype": "task_started", "task_id": "bg1", "tool_use_id": "bash1", "task_type": "local_bash",
                "description": "List files\nmore", "is_backgrounded": false, "written_at": "2026-12-11T08:08:50.000Z"}),
            json!({"type": "system", "subtype": "task_started", "task_id": "bg2", "tool_use_id": "bash2", "task_type": "local_bash",
                "description": "Run tests", "is_backgrounded": true}),
            json!({"type": "user", "parent_tool_use_id": "agent1", "message": {"content": [
                {"type": "tool_result", "tool_use_id": "bash1", "content": "a\nb"}]},
                "tool_use_result": {"backgroundTaskId": "bg1", "backgroundOutputPath": "/tmp/tasks/bg1.output"}}),
            json!({"type": "system", "subtype": "permission_check_status", "tool_use_id": "bash1", "agent_id": "a1", "status": "checking"}),
            json!({"type": "system", "subtype": "vcs_state_changed", "kind": "push", "cwd": "/repo", "uuid": "u1", "session_id": "s1"}),
            json!({"type": "system", "subtype": "permission_denied", "tool_name": "Bash", "tool_use_id": "bash1", "agent_id": "a1",
                "decision_reason_type": "classifier", "decision_reason": "[Destructive]", "message": "Permission for this action was denied."}),
            json!({"type": "user", "isSynthetic": true, "origin": {"kind": "peer", "from": "task1",
                "body": "[Subagent hand-back] Preamble. The report follows:\n  2 entries"}}),
            json!({"type": "control_request", "request_id": "q1", "request": {"subtype": "can_use_tool",
                "tool_name": "AskUserQuestion", "input": {"questions": []}}}),
            json!({"type": "control_response", "response": {"subtype": "success", "request_id": "q1",
                "response": {"behavior": "allow", "updatedInput": {"answers": {"Colour?": "Blue"}}}}}),
            json!({"type": "control_request", "request_id": "p1", "request": {"subtype": "can_use_tool",
                "tool_name": "Bash", "input": {"command": "date"}, "permission_suggestions": []}}),
            json!({"type": "control_cancel_request", "request_id": "p1"}),
        ];
        for l in &lines { t.add(l) }
        assert!(matches!(&t.items[0], Item::Thinking { text } if text == "Plan it."));
        let Item::Tool(agent) = &t.items[1] else { panic!("Agent call") };
        assert!(matches!(&agent.children[0], Item::User { text, .. } if text == "Count the files."));
        assert!(matches!(&agent.children[1], Item::Tool(b) if b.result.as_deref() == Some("a\nb") && b.denied.as_deref() == Some("[Destructive]")
            && b.started == Some(1796976529)));
        assert!(matches!(&agent.children[2], Item::Assistant { text, .. } if text == "2 entries"));
        assert!(matches!(&t.items[2], Item::Message { from: Sender::Subagent(from), text, .. } if from == "count" && text == "2 entries"));
        assert_eq!(t.view(Some("agent1")).len(), 3);
        assert!(t.view(Some("bash1")).is_empty());
        let [(running, run)] = t.running()[..] else { panic!("one running subagent") };
        assert_eq!((running.id.as_str(), run.kind.as_str(), run.activity.as_deref()), ("agent1", "Explore", Some("Running ls")));
        assert_eq!((run.tokens, run.started), (61100, Some(1796976527)));
        let described = |t: &Transcript| t.background().iter().map(|c| c.description.clone()).collect::<Vec<_>>();
        assert_eq!(described(&t), ["Run tests"]);
        let row = |t: &Transcript, call: usize| match &t.items[1] {
            Item::Tool(a) => match &a.children[call] { Item::Tool(b) => (b.background, b.failed()), _ => panic!("Bash call") },
            _ => panic!("Agent call"),
        };
        assert_eq!(row(&t, 1), (None, false));
        t.add(&json!({"type": "system", "subtype": "task_updated", "task_id": "bg1", "patch": {"is_backgrounded": true}}));
        assert_eq!(row(&t, 1), (Some(Background::Running), false));
        assert_eq!(described(&t), ["List files", "Run tests"]);
        let moved = t.background()[0];
        assert_eq!((moved.command.as_str(), moved.started), ("ls", Some(1796976530)));
        assert_eq!(moved.output.as_deref(), Some(Path::new("/tmp/tasks/bg1.output")));
        t.add(&json!({"type": "system", "subtype": "task_notification", "task_id": "bg2", "tool_use_id": "bash2", "status": "completed"}));
        t.add(&json!({"type": "system", "subtype": "task_updated", "task_id": "bg1", "patch": {"status": "killed"}}));
        assert!(t.background().is_empty());
        assert_eq!(row(&t, 1), (Some(Background::Stopped), false));
        assert!(matches!(&t.items[3], Item::Question { answer: Answer::Allowed, answers, .. } if answers["Colour?"] == "Blue"));
        assert!(matches!(&t.items[4], Item::Permission { answer: Answer::Withdrawn, .. }));
        assert_eq!(t.items.len(), 5);
        t.add(&json!({"type": "system", "subtype": "task_notification", "task_id": "task1", "tool_use_id": "agent1", "status": "completed",
            "usage": {"duration_ms": 38000}}));
        assert!(t.running().is_empty());
        let ends = [json!({"type": "system", "subtype": "task_notification", "task_id": "bg", "status": "completed"}),
            json!({"type": "system", "subtype": "task_notification", "task_id": "bg", "status": "failed"}),
            json!({"type": "waddle", "event": "exited"})];
        for (i, (end, state)) in ends.iter().zip([Background::Completed, Background::Failed, Background::Stopped]).enumerate() {
            let (id, task) = (format!("run{i}"), format!("bg-run{i}"));
            t.add(&json!({"type": "assistant", "parent_tool_use_id": "agent1", "message": {"content": [
                {"type": "tool_use", "id": id, "name": "Bash", "input": {"command": "make", "run_in_background": true}}]}}));
            t.add(&json!({"type": "system", "subtype": "task_started", "task_id": task, "tool_use_id": id, "task_type": "local_bash",
                "is_backgrounded": true}));
            assert_eq!(row(&t, 3 + i), (Some(Background::Running), false));
            let mut end = end.clone();
            if end["task_id"] == "bg" { end["task_id"] = task.into() }
            t.add(&end);
            assert_eq!(row(&t, 3 + i), (Some(state), state == Background::Failed));
        }
        assert!(matches!(&t.items[1], Item::Tool(a) if a.duration_ms == Some(38000)));
        assert_eq!(t.items.len(), 5);
        t.add(&json!({"type": "user", "isReplay": true, "isSynthetic": true, "parent_tool_use_id": null,
            "message": {"role": "user", "content": "<cross-session-message from=\"uds:/run/user/1000/cc-socks/439810.sock\" from-name=\"Testing session\" from-mode=\"prompting\">\nPlease apply the patch.\n</cross-session-message>"},
            "origin": {"kind": "peer", "from": "uds:/run/user/1000/cc-socks/439810.sock", "name": "Testing session",
                "fromMode": "prompting", "body": "Please apply the patch."}}));
        t.add(&json!({"type": "user", "isReplay": true, "isSynthetic": true, "parent_tool_use_id": null,
            "message": {"role": "user", "content": "Another Claude session sent a message:\n<agent-message from=\"gone\">\n[Subagent hand-back] Preamble. The report follows:\n  Done.\n</agent-message>"},
            "origin": {"kind": "peer", "from": "gone", "senderTaskId": "gone", "handback": true, "name": "general-purpose",
                "body": "[Subagent hand-back] Preamble. The report follows:\n  Done.\n  \n  Tests pass."}}));
        assert!(matches!(&t.items[5], Item::Message { from: Sender::Session(from), text, .. } if from == "Testing session" && text == "Please apply the patch."));
        assert!(matches!(&t.items[6], Item::Message { from: Sender::Session(from), text, .. } if from == "general-purpose subagent" && text == "Done.\n\nTests pass."));
        assert_eq!(model_label("claude-opus-5-5[1m]"), "Opus 5.5");
        t.add(&json!({"type": "control_response", "response": {"subtype": "success", "request_id": "interrupt1", "response": {}}}));
        t.add(&json!({"type": "control_response", "response": {"subtype": "error", "request_id": "model1", "error": "Unknown model"}}));
        t.add(&json!({"type": "system", "subtype": "model_refusal_fallback", "trigger": "refusal", "direction": "retry",
            "original_model": "claude-fable-5-2", "fallback_model": "claude-opus-4-8", "request_id": "req_1",
            "api_refusal_category": "cyber", "api_refusal_explanation": "Flagged as cyber.",
            "content": "Fable 5.2's safeguards flagged this message. Switched to Opus 4.8."}));
        t.add(&json!({"type": "system", "subtype": "model_refusal_fallback", "direction": "stay", "content": "Kept Fable 5.2."}));
        assert!(matches!(&t.items[7], Item::Notice(text) if text == "Unknown model"));
        assert!(matches!(&t.items[8], Item::Folded { label, body } if label == "Switched to Opus 4.8 after a safeguard flag (cyber)"
            && body == "Flagged as cyber.\n\nFable 5.2's safeguards flagged this message. Switched to Opus 4.8.\n\nRequest req_1"));
        assert!(matches!(&t.items[9], Item::Note(text) if text == "Kept Fable 5.2."));
        t.add(&json!({"type": "user", "isMeta": true, "parent_tool_use_id": "agent1",
            "message": {"role": "user", "content": [{"type": "text", "text": "[Image: original 1500x2800]"}]}}));
        assert!(matches!(&t.items[1], Item::Tool(a) if matches!(a.children.last(), Some(Item::Folded { label, .. }) if label == "Hidden message · meta")));
        assert_eq!(t.items.len(), 10);
    }

    #[test]
    fn keeps_the_model_over_claudes_own_messages() {
        let mut t = Transcript::default();
        t.add(&json!({"type": "assistant", "parent_tool_use_id": null, "message": {"model": "claude-opus-5-5", "content": []}}));
        t.add(&json!({"type": "assistant", "parent_tool_use_id": null, "error": null,
            "message": {"model": "<synthetic>", "content": [{"type": "text", "text": "/design-login isn't available in this environment."}]}}));
        assert_eq!(t.model.as_deref(), Some("claude-opus-5-5"));
    }

    #[test]
    fn a_finished_turns_errors_show_once_and_not_its_reply_again() {
        let mut t = Transcript::default();
        for calls in [3, 3, 4, 4] {
            t.add(&json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "All done."}]}}));
            t.add(&json!({"type": "result", "subtype": "success", "is_error": true, "terminal_reason": "completed", "result": "All done.",
                "errors": [format!("Did not run: Bash ({calls} calls). [auto_mode_unchecked]")]}));
        }
        let notices: Vec<_> = t.items.iter().filter_map(|i| match i { Item::Notice(n) => Some(n.as_str()), _ => None }).collect();
        assert_eq!(notices, ["Did not run: Bash (3 calls).", "Did not run: Bash (4 calls)."]);
    }

    #[test]
    fn folds_usage_limit_messages_into_one_row_per_hit() {
        let limit = |parent: Value| json!({"type": "assistant", "parent_tool_use_id": parent,
            "message": {"model": "<synthetic>", "role": "assistant", "content": [
                {"type": "text", "text": "You've hit your 5-hour limit · resets 1:40pm (Europe/Brussels) · out of usage credits"}]},
            "error": "rate_limit", "is_api_error_message": true, "api_error": "usage_limit_reached",
            "api_error_params": {"rate_limit_info": {"status": "rejected", "resetsAt": 1797338400, "rateLimitType": "five_hour"}},
            "api_error_type": "rate_limit_error"});
        let result = json!({"type": "result", "subtype": "success", "is_error": true, "terminal_reason": "api_error",
            "result": "You've hit your 5-hour limit · resets 1:40pm (Europe/Brussels) · out of usage credits"});
        let mut t = Transcript::default();
        t.add(&json!({"type": "assistant", "parent_tool_use_id": null, "message": {"model": "claude-opus-5-5", "content": [
            {"type": "tool_use", "id": "toolu_a", "name": "Agent", "input": {"description": "Bot terminal count badge", "prompt": "Go."}}]}}));
        t.add(&json!({"type": "system", "subtype": "task_started", "task_id": "adbd", "tool_use_id": "toolu_a", "task_type": "local_agent"}));
        t.add(&json!({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected", "resetsAt": 1797338400, "rateLimitType": "five_hour"}}));
        t.add(&limit(json!("toolu_a")));
        t.add(&json!({"type": "system", "subtype": "task_notification", "task_id": "adbd", "tool_use_id": "toolu_a", "status": "failed",
            "summary": "Agent terminated early due to an API error: You've hit your 5-hour limit · resets 1:40pm (Europe/Brussels) · out of usage credits (error type rate_limit, HTTP 429, request id req_1, model sent to the API: claude-opus-5-5)"}));
        t.add(&json!({"type": "user", "parent_tool_use_id": null, "isReplay": true, "origin": {"kind": "task-notification"},
            "message": {"role": "user", "content": "<task-notification>\n<task-id>adbd</task-id>\n<status>failed</status>\n<summary>Agent \"Bot terminal count badge\" failed: Agent terminated early due to an API error: You've hit your 5-hour limit (error type rate_limit, HTTP 429)</summary>\n</task-notification>"}}));
        t.add(&limit(Value::Null));
        t.add(&result);
        t.add(&limit(Value::Null));
        t.add(&result);
        assert!(matches!(t.view(Some("toolu_a")).last(), Some(Item::Limit { resets: Some(1797338400) })));
        assert!(matches!(&t.items[1], Item::Note(n) if n == "↻ Bot terminal count badge stopped: usage limit"));
        assert!(matches!(&t.items[2], Item::Limit { resets: Some(1797338400) }));
        assert_eq!(t.items.len(), 3);
        t.add(&json!({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": "add an auto-resume function"}]}}));
        t.add(&limit(Value::Null));
        t.add(&result);
        assert!(matches!(&t.items[4], Item::Limit { .. }));
        assert_eq!(t.items.len(), 5);
        t.add(&json!({"type": "waddle", "event": "auto_resume", "at": 1797338430}));
        assert_eq!((t.limit, t.resume), (Some(4), Some(1797338430)));
        t.add(&json!({"type": "waddle", "event": "exited"}));
        assert_eq!(t.resume, None);
        assert_eq!(t.items.len(), 5);
    }

    /// The partial block follows what claude starts writing or a compaction, and the whole message
    /// or the compaction's end replaces it.
    #[test]
    fn follows_the_block_claude_is_writing() {
        let mut t = Transcript::new();
        t.add(&json!({"type": "delta", "thinking": true}));
        assert!(t.partial.kind == PartialKind::Thinking && t.partial.text.is_empty());
        t.add(&json!({"type": "delta", "text": "Let me"}));
        t.add(&json!({"type": "delta", "text": " look."}));
        assert!(t.partial.kind == PartialKind::Text && t.partial.text == "Let me look.");
        t.add(&json!({"type": "delta", "tool": "Read"}));
        t.add(&json!({"type": "delta", "target": "/w/a.rs"}));
        assert!(t.partial.kind == PartialKind::Tool("Read".into()) && t.partial.text == "/w/a.rs");
        t.add(&json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "Let me look."}]}}));
        assert!(t.partial.kind == PartialKind::Text && t.partial.text.is_empty());
        let compacting = |chars| json!({"type": "system", "subtype": "status", "status": "compacting", "compact_output_chars": chars});
        t.add(&compacting(0));
        t.add(&compacting(7003));
        assert!(t.partial.kind == PartialKind::Compacting);
        t.add(&json!({"type": "system", "subtype": "status", "status": null, "compact_result": "success"}));
        assert!(t.partial.kind == PartialKind::Text);
        t.add(&compacting(0));
        t.add(&json!({"type": "system", "subtype": "compact_boundary", "compact_metadata": {"trigger": "auto"}}));
        assert!(t.partial.kind == PartialKind::Text);
        t.add(&compacting(0));
        t.add(&json!({"type": "result", "subtype": "success"}));
        assert!(t.partial.kind == PartialKind::Text);
        t.add(&compacting(0));
        t.add(&json!({"type": "waddle", "event": "exited"}));
        assert!(t.partial.kind == PartialKind::Text);
    }

    #[test]
    fn tracks_prompt_cache_and_claude_start() {
        let mut t = Transcript::new();
        t.add(&json!({"type": "waddle", "event": "started"}));
        assert!(!t.bridge_queues);
        t.add(&json!({"type": "waddle", "event": "started", "queue": true}));
        assert!(t.bridge_queues);
        t.add(&json!({"type": "waddle", "event": "restarted"}));
        assert!(t.bridge_queues);
        t.add(&json!({"type": "control_request", "request_id": "q1", "request": {
            "subtype": "can_use_tool", "tool_name": "AskUserQuestion", "input": {"questions": []}}}));
        t.add(&json!({"type": "waddle", "event": "started"}));
        assert!(!t.bridge_queues);
        assert!(matches!(&t.items[1], Item::Question { answer: Answer::Withdrawn, .. }));
        t.add(&json!({"type": "system", "subtype": "status", "status": "requesting", "written_at": "1970-01-01T00:01:40Z"}));
        assert_eq!((t.started, t.cache_expires()), (Some(100), Some(400)));
        t.add(&json!({"type": "system", "subtype": "init", "written_at": "1970-01-01T00:01:50.500Z"}));
        assert_eq!((t.started, t.turn_started), (Some(100), Some(110)));
        t.add(&json!({"type": "assistant", "message": {"content": [], "usage": {"cache_creation": {"ephemeral_1h_input_tokens": 9}}}}));
        assert!(!t.turn_ended);
        t.add(&json!({"type": "result", "subtype": "success", "written_at": "1970-01-01T00:02:00Z"}));
        t.add(&json!({"type": "assistant", "parent_tool_use_id": "agent1", "message": {"content": []}}));
        assert!(t.turn_ended);
        assert_eq!((t.started, t.cache_expires()), (Some(100), Some(3720)));
        // `/compact` between turns compacts before its `init`.
        t.add(&json!({"type": "system", "subtype": "status", "status": "compacting", "written_at": "1970-01-01T00:03:00Z"}));
        assert_eq!((t.turn_ended, t.turn_started), (false, Some(180)));
        t.add(&json!({"type": "waddle", "event": "exited"}));
        t.add(&json!({"type": "conversation_reset"}));
        assert_eq!((t.started, t.cache_expires()), (None, None));
    }

    #[test]
    fn context_follows_each_reply_once_the_window_is_known() {
        let reply = |n: u64| json!({"type": "assistant", "message": {"model": "m", "content": [], "usage": {"input_tokens": n}}});
        let mut windows = HashMap::new();
        let mut first = Transcript::default();
        first.add(&reply(10));
        assert_eq!(first.context, None);
        first.add(&json!({"type": "result", "subtype": "success", "modelUsage": {"m": {"contextWindow": 1000}}}));
        first.add(&reply(20));
        assert_eq!(first.context, Some((20, 1000)));
        first.share_window(&mut windows);
        let mut second = Transcript::default();
        second.add(&reply(5));
        second.share_window(&mut windows);
        second.add(&reply(7));
        assert_eq!(second.context, Some((7, 1000)));
    }

    #[test]
    fn default_mode_prefers_the_latest_init_over_settings() {
        let mut t = Transcript::default();
        assert_eq!(t.default_mode(), None);
        t.add(&json!({"type": "waddle", "event": "started", "queue": true}));
        t.add(&json!({"type": "waddle", "event": "defaults", "effort": "medium", "mode": "acceptEdits"}));
        assert_eq!(t.default_effort.as_deref(), Some("medium"));
        assert_eq!(t.default_mode(), Some("acceptEdits"));
        t.add(&json!({"type": "system", "subtype": "init", "permissionMode": "auto"}));
        assert_eq!(t.default_mode(), Some("auto"));
        t.add(&json!({"type": "waddle", "event": "defaults", "effort": "high", "mode": "acceptEdits"}));
        assert_eq!(t.default_mode(), Some("auto"));
        assert_eq!(t.default_effort.as_deref(), Some("high"));
        t.add(&json!({"type": "waddle", "event": "models", "models": [["opus", "Opus 5.6"]]}));
        assert_eq!(t.models, [("opus".to_string(), "Opus 5.6".to_string())]);
        t.add(&json!({"type": "waddle", "event": "restarted"}));
        assert_eq!(t.default_mode(), Some("acceptEdits"));
        assert!(t.items.iter().all(|i| !matches!(i, Item::Folded { .. })));
    }

    #[test]
    fn reads_antigravity_transcript_events_and_acp_questions() {
        let mut t = Transcript::default();
        t.add(&json!({"type": "waddle", "event": "started", "agent": "antigravity", "queue": true}));
        assert_eq!(t.agent, Agent::Antigravity);
        t.add(&json!({"type": "system", "subtype": "init", "agent": "antigravity", "model": "gemini-4-neon", "cwd": "/w",
            "config_options": [
                {"id": "model", "options": [{"value": "gemini-4-neon", "name": "Gemini 4 Neon"}]},
                {"id": "thought_level", "currentValue": "high", "options": [{"value": "high", "name": "High"}]},
                {"id": "mode", "options": [{"value": "default", "name": "Default"}, {"value": "auto", "name": "Auto"}]}
            ]}));
        assert_eq!(t.models, vec![("gemini-4-neon".into(), "Gemini 4 Neon".into())]);
        assert_eq!(t.efforts, vec![("high".into(), "High".into())]);
        assert_eq!(t.effort.as_deref(), Some("high"));
        assert_eq!(t.modes.len(), 2);
        t.add(&json!({"type": "system", "subtype": "commands", "slash_commands": ["plan", "compact"]}));
        assert_eq!(t.commands, vec!["plan", "compact"]);
        t.add(&json!({"type": "system", "subtype": "usage", "used": 14000, "window": 1048576}));
        assert_eq!(t.context, Some((14000, 1048576)));
        t.add(&json!({"type": "waddle", "event": "title", "title": "Fix login timeout"}));
        assert_eq!(t.title.as_deref(), Some("Fix login timeout"));
        t.add(&json!({"type": "control_request", "request_id": "aq1", "request": {
            "subtype": "can_use_tool", "tool_name": "AskUserQuestion", "acp_prompt": true,
            "input": {"questions": [{"question": "Color?", "options": [{"label": "Blue", "description": "Blue"}]}]}
        }}));
        t.add(&json!({"type": "result", "subtype": "success", "is_error": false, "result": ""}));
        assert!(matches!(&t.items[0], Item::Question { answer: Answer::Pending, acp_prompt: true, .. }));
        t.add(&json!({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": "Blue"}]}}));
        assert!(matches!(&t.items[0], Item::Question { answer: Answer::Withdrawn, .. }));
        assert_eq!(model_label("gemini-4-neon-high"), "Gemini 4 Neon");
        assert_eq!(model_label("gemini-pro-orchestrator-neon"), "Orchestrator (Neon)");
        assert_eq!(tool_target("run_command", &json!({"CommandLine": "cargo test"})), "cargo test");
        assert_eq!(tool_target("read_file", &json!({"Path": "/w/src/a.rs"})), "/w/src/a.rs");
        let deep = format!("/w/{}/recipe.bb", "d/".repeat(60));
        assert!(tool_target("Write", &json!({"file_path": deep})).ends_with("/recipe.bb"));

        // Backgrounded `run_command` shows in `background()` with its `CommandLine` and updates `Tool.background`.
        t.add(&json!({"type": "assistant", "written_at": "2027-01-02T10:00:00Z", "message": {"content": [
            {"type": "tool_use", "id": "rc1", "name": "run_command", "input": {"CommandLine": "sleep 60", "toolSummary": "Wait"}}
        ]}}));
        t.add(&json!({"type": "system", "subtype": "task_started", "task_id": "rc1", "tool_use_id": "rc1",
            "task_type": "local_bash", "description": "Wait", "command": "sleep 60", "is_backgrounded": true,
            "written_at": "2027-01-02T10:00:01Z"}));
        let [bg] = t.background()[..] else { panic!("one background command") };
        assert_eq!((bg.description.as_str(), bg.command.as_str()), ("Wait", "sleep 60"));
        assert!(matches!(t.items.last(), Some(Item::Tool(call)) if call.background == Some(Background::Running)));
        t.add(&json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "rc1", "content": "ok"}]}}));
        t.add(&json!({"type": "system", "subtype": "task_notification", "task_id": "rc1", "tool_use_id": "rc1", "status": "completed"}));
        assert!(t.background().is_empty());
        assert!(matches!(t.items.last(), Some(Item::Tool(call)) if call.background == Some(Background::Completed)));
    }

    #[test]
    fn sniffs_image_format_over_mismatched_mime() {
        let png = b"\x89PNG\r\n\x1a\nrest".to_vec();
        let jpeg = b"\xff\xd8\xff\xe0rest".to_vec();
        let gif = b"GIF89arest".to_vec();
        let webp = b"RIFF\x12\x00\x00\x00WEBPrest".to_vec();

        assert_eq!(sniff_image_mime(&png, "image/jpeg"), "image/png");
        assert_eq!(sniff_image_mime(&jpeg, "image/png"), "image/jpeg");
        assert_eq!(sniff_image_mime(&gif, "image/png"), "image/gif");
        assert_eq!(sniff_image_mime(&webp, "image/png"), "image/webp");
        assert_eq!(sniff_image_mime(b"unknown", "image/png"), "image/png");

        let msg = user_message("shot", &[("image/jpeg".into(), png.clone())]);
        assert_eq!(msg["message"]["content"][0]["source"]["media_type"], "image/png");

        let mut t = Transcript::new();
        t.add(&json!({
            "type": "user",
            "message": {"role": "user", "content": [{
                "type": "image",
                "source": {
                    "type": "base64",
                    "media_type": "image/jpeg",
                    "data": base64::engine::general_purpose::STANDARD.encode(&png),
                }
            }]}
        }));
        assert!(matches!(&t.items[0], Item::User { images, .. } if images.len() == 1 && images[0].kind == ImageKind::Png));
    }

    #[test]
    fn a_scheduled_task_fires_as_one_folded_line_and_hides_its_prompt() {
        let mut t = Transcript::new();
        t.add(&json!({"type": "system", "subtype": "scheduled_task_fire", "content": "Running scheduled task (Dec 17 9:13am)",
            "taskId": "91469ce5", "cron": "13 9 17 12 *", "prompt": "Check the console log"}));
        t.add(&json!({"type": "user", "isMeta": true, "message": {"role": "user", "content": "Check the console log"}}));
        t.add(&json!({"type": "user", "message": {"role": "user", "content": "Check the console log"}}));
        let [Item::Folded { label, body }, Item::User { text, .. }] = t.items.as_slice() else { panic!("{} items", t.items.len()) };
        assert_eq!((label.as_str(), body.as_str(), text.as_str()),
            ("Running scheduled task · Dec 17 9:13am", "Check the console log", "Check the console log"));
    }

    #[test]
    fn a_background_command_that_wakes_claude_shows_as_one_line() {
        let mut t = Transcript::new();
        let command = |t: &mut Transcript, task: &str, description: &str, end: Value| {
            t.add(&json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": task, "name": "Bash", "input": {"command": "make\nmore"}}]}}));
            t.add(&json!({"type": "system", "subtype": "task_started", "task_id": task, "tool_use_id": task, "task_type": "local_bash",
                "description": description, "is_backgrounded": true}));
            t.add(&json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": task, "content": "Running in background"}]}}));
            t.add(&json!({"type": "system", "subtype": "task_updated", "task_id": task, "patch": {"status": end}}));
            t.add(&json!({"type": "system", "subtype": "task_notification", "task_id": task, "tool_use_id": task, "status": end}));
        };
        let init = json!({"type": "system", "subtype": "init"});
        let echo = |task: &str| json!({"type": "user", "isReplay": true, "message": {"role": "user", "content":
            format!("<task-notification>\n<task-id>{task}</task-id>\n<summary>Background command ended</summary>\n</task-notification>")}});
        let lines = |t: &Transcript| t.items.iter().filter_map(|i| match i { Item::Info(s) | Item::Note(s) => Some(s.clone()), _ => None }).collect::<Vec<_>>();
        command(&mut t, "a", "Watch the MR", json!("completed"));
        assert!(lines(&t).is_empty(), "no turn started yet");
        t.add(&init);
        t.add(&echo("a"));
        command(&mut t, "b", "", json!("failed"));
        t.add(&init);
        assert_eq!(lines(&t), ["Background command finished: Watch the MR", "Background command failed: make"]);
        // Taken into the running turn, or a turn that starts for a message.
        command(&mut t, "c", "In a turn", json!("completed"));
        t.add(&json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "b", "content": ""}]}}));
        t.add(&init);
        command(&mut t, "d", "Before a message", json!("killed"));
        t.add(&json!({"type": "waddle", "event": "sent", "uuid": "m", "message": {"role": "user", "content": "Hi"}}));
        t.add(&init);
        assert_eq!(lines(&t).len(), 2);
        // claude's copy came first.
        command(&mut t, "e", "Echoed", json!("completed"));
        t.add(&echo("e"));
        t.add(&init);
        assert_eq!(lines(&t)[2..], ["↻ Background command ended"]);
    }

    #[test]
    fn bash_mode_messages_become_ran_rows() {
        let mut t = Transcript::new();
        let user = |content: Value| json!({"type": "user", "message": {"role": "user", "content": content}});
        // As claude's CLI stores a `!` command: its input, then its output.
        t.add(&user(json!("<bash-input> aws sso login</bash-input>")));
        t.add(&user(json!("<bash-stdout>Logged in &amp; ready</bash-stdout><bash-stderr>warning: slow</bash-stderr>")));
        // As one message with an exit code, claude escaping the command too.
        t.add(&user(json!([{"type": "text", "text": "<bash-input>false &amp;&amp; echo &lt;x&gt;</bash-input>"},
            {"type": "text", "text": "<bash-stdout></bash-stdout><bash-stderr></bash-stderr><bash-exit-code>1</bash-exit-code>"}])));
        t.add(&user(json!("<bash-input>ls nope</bash-input>")));
        t.add(&user(json!("<bash-stdout></bash-stdout><bash-stderr>ls: nope: No such file</bash-stderr>")));
        let rows: Vec<_> = t.items.iter().map(|i| match i {
            Item::Tool(t) => (t.name.as_str(), t.input["command"].as_str().unwrap(), t.result.as_deref(), t.stderr.as_str(), t.is_error),
            _ => panic!("not a tool row"),
        }).collect();
        assert_eq!(rows, [
            ("Bash", "aws sso login", Some("Logged in & ready"), "warning: slow", false),
            ("Bash", "false && echo <x>", Some(""), "", true),
            ("Bash", "ls nope", Some(""), "ls: nope: No such file", true),
        ]);
    }

    #[test]
    fn tells_slash_commands_from_paths() {
        for cmd in ["/clear", "/cost", "/compact", "/rename", "/model opus", "/config set x", "/mcp:foo-bar"] {
            assert!(looks_like_command(cmd), "{cmd} should be a command");
        }
        for path in ["/home/lander/Quick Use Manual 2026 (1).docx", "/home/lander/x.docx", "/tmp/a b.log", "/", "read it"] {
            assert!(!looks_like_command(path), "{path} should not be a command");
        }
    }

    /// Two messages claude still holds when a turn ends: it replays the first alone, then the
    /// second's uuid with both texts (claude 2.1.351). Each shows once, and neither stays pending.
    #[test]
    fn merged_replay_shows_each_message_once() {
        let mut t = Transcript::new();
        let text = |s: &str| json!([{"type": "text", "text": s}]);
        // The first comes from a bot through `hc send`: a message from it, not the owner's.
        let apple = "<hc from=\"t1cp bot-private\">Say: apple</hc>";
        for (uuid, s) in [("a", apple), ("b", "Say: banana")] {
            t.add(&json!({"type": "waddle", "event": "sent", "uuid": uuid, "message": {"role": "user", "content": text(s)}}));
        }
        t.add(&json!({"type": "user", "message": {"role": "user", "content": text(apple)},
            "parent_tool_use_id": null, "uuid": "a", "isReplay": true, "timestamp": "1970-01-01T00:01:40Z"}));
        t.add(&json!({"type": "system", "subtype": "init"}));
        t.add(&json!({"type": "user", "message": {"role": "user", "content": [
            {"type": "text", "text": format!("{apple}\n")}, {"type": "text", "text": "Say: banana"}]},
            "parent_tool_use_id": null, "uuid": "b", "isReplay": true}));
        let [Item::Message { from: Sender::Terminal(from), text, at }, Item::User { text: banana, .. }] = t.items.as_slice()
            else { panic!("{} items", t.items.len()) };
        assert_eq!((from.as_str(), text.as_str(), *at, banana.as_str()), ("bot-private", "Say: apple", Some(100), "Say: banana"));
        assert!(t.outbox.is_empty());
    }

    /// What claude never took in stays as unsent once it exits, restarts or a bridge starts after
    /// one that was killed, until dropped or taken in after all.
    #[test]
    fn keeps_messages_claude_never_took_in() {
        let mut t = Transcript::new();
        let msg = |event: &str, uuid: &str| json!({"type": "waddle", "event": event, "uuid": uuid,
            "message": {"role": "user", "content": [{"type": "text", "text": uuid}]}});
        let echo = |uuid: &str| json!({"type": "user", "uuid": uuid, "isReplay": true,
            "message": {"role": "user", "content": [{"type": "text", "text": uuid}]}});
        let unsent = |t: &Transcript| t.unsent.iter().map(|o| o.uuid.clone()).collect::<Vec<_>>();
        t.add(&json!({"type": "waddle", "event": "started", "queue": true}));
        for (event, uuid) in [("sent", "taken"), ("sent", "steered"), ("queued", "held"), ("queued", "!ls")] {
            t.add(&msg(event, uuid));
        }
        t.add(&echo("taken"));
        t.add(&json!({"type": "waddle", "event": "exited"}));
        assert!(t.outbox.is_empty());
        assert_eq!(unsent(&t), ["steered", "held", "!ls"]);
        t.add(&json!({"type": "waddle", "event": "dropped", "uuid": "!ls"}));
        // claude's CLI took it in after all: its turns come back with the message's uuid.
        t.add(&echo("held"));
        assert_eq!(unsent(&t), ["steered"]);

        // A restart keeps what the bridge holds; a bridge that starts after one that was killed
        // finds nothing on its way.
        t.add(&json!({"type": "waddle", "event": "started", "queue": true}));
        t.add(&msg("sent", "into-save-turn"));
        t.add(&msg("queued", "after-save"));
        t.add(&json!({"type": "waddle", "event": "restarted"}));
        assert_eq!(unsent(&t), ["steered", "into-save-turn"]);
        assert_eq!(t.outbox.iter().map(|o| (o.uuid.as_str(), o.queued)).collect::<Vec<_>>(), [("after-save", true)]);
        t.add(&json!({"type": "waddle", "event": "started", "queue": true}));
        assert_eq!(unsent(&t), ["steered", "into-save-turn", "after-save"]);
        // The server's stand-in for one before a tail cut adds nothing already there.
        t.add(&msg("unsent", "steered"));
        assert_eq!(t.unsent.len(), 3);
    }

    #[test]
    fn parses_todos_and_drops_queued_messages() {
        let mut t = Transcript::new();
        t.add(&json!({"type": "waddle", "event": "started", "queue": true, "queue_ops": true}));
        assert!(t.bridge_queues && t.bridge_queue_ops);

        t.add(&json!({"type": "waddle", "event": "queued", "uuid": "q1",
            "message": {"role": "user", "content": [{"type": "text", "text": "first"}]}}));
        t.add(&json!({"type": "waddle", "event": "queued", "uuid": "q2",
            "message": {"role": "user", "content": [{"type": "text", "text": "second"}]}}));
        t.add(&json!({"type": "waddle", "event": "dropped", "uuid": "q1"}));
        assert_eq!(t.outbox.len(), 1);
        assert_eq!(t.outbox[0].uuid, "q2");

        let steps = json!({"steps": [
            {"title": "Branch", "status": "done"},
            {"title": "Edit UI", "status": "in_progress"},
            {"title": "Test", "status": "pending"},
        ]});
        assert_eq!(tool_target("update_steps", &steps), "1/3 · Edit UI");
        t.add(&json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "u1", "name": "update_steps", "input": steps}
        ]}}));
        assert_eq!(t.todos.len(), 3);
        assert_eq!(t.todos[0].status, TodoStatus::Done);
        assert_eq!(t.todos[1].status, TodoStatus::InProgress);

        let claude_todos = json!({"todos": [
            {"content": "Write tests", "activeForm": "Writing tests", "status": "in_progress"},
            {"content": "Run clippy", "status": "completed"},
        ]});
        assert_eq!(tool_target("TodoWrite", &claude_todos), "1/2 · Writing tests");
        t.add(&json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "u2", "name": "TodoWrite", "input": claude_todos}
        ]}}));
        assert_eq!(t.todos.len(), 2);
        assert_eq!(t.todos[0].active.as_deref(), Some("Writing tests"));

        t.add(&json!({"type": "conversation_reset"}));
        assert!(t.todos.is_empty());
    }
}
