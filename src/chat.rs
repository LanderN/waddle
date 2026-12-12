//! A session's transcript (the JSONL its bridge writes) read into chat items.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;

use base64::Engine;
use gpui_kit::{Image, ImageFormat};
use serde_json::Value;

pub enum Item {
    User { text: String, images: Vec<Arc<Image>> },
    Assistant { text: String },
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
    /// A message Paddock itself sent, such as a bot's request to save its memory.
    Info(String),
    /// A `/clear`: claude goes on in a new, empty conversation.
    Cleared,
    /// claude compacted the context: what started it (`manual`, `auto`) and the tokens before.
    Compacted { trigger: Option<String>, pre_tokens: Option<u64> },
    /// One of claude's own events in a line: a system event.
    Note(String),
    /// Something shown collapsed under a label, opening to `body`: a content block or line type
    /// Paddock doesn't render, a hidden message.
    Folded { label: String, body: String },
}

#[derive(Clone, Copy, PartialEq)]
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
    pub is_error: bool,
    pub images: Vec<Arc<Image>>,
    /// A subagent's own messages, for an Agent/Task call: its prompt, then what it wrote and ran.
    pub children: Vec<Item>,
    /// A subagent's task while it runs, for an Agent/Task call; none once it finished.
    pub run: Option<Run>,
    /// Why claude's permission check refused the call, from its `permission_denied`.
    pub denied: Option<String>,
    /// A file edit's hunks as claude reports them with its result (`structuredPatch`): each has
    /// `oldStart`, `newStart` and `lines` prefixed with ` `, `-` or `+`. Null when absent.
    pub patch: Value,
}

/// A message on its way to claude, from the bridge's `sent` and `queued` lines: sent until claude
/// takes it in and replays it, or queued in the bridge until the running turn ends.
pub struct Outgoing {
    pub uuid: String,
    pub text: String,
    pub images: Vec<Arc<Image>>,
    pub queued: bool,
}

/// A running subagent, from its `task_started` until its `task_notification` or a `task_updated`
/// with a final status.
pub struct Run {
    /// Its subagent type: `general-purpose`, `Explore`, ….
    pub kind: String,
    /// What it is doing, from its latest `task_progress`.
    pub activity: Option<String>,
    /// Tokens it has used so far.
    pub tokens: u64,
    /// When it started, in seconds since the epoch.
    pub started: Option<i64>,
}

/// The block claude is still writing.
#[derive(Default)]
pub struct Partial {
    pub kind: PartialKind,
    /// The text so far; for a tool call, its target once claude has written it (see `tool_target`).
    pub text: String,
}

#[derive(Default, PartialEq)]
pub enum PartialKind {
    #[default]
    Text,
    /// A tool call, by name.
    Tool(String),
}

#[derive(Default)]
pub struct Transcript {
    /// The file its bridge writes; `<machine>:<path>` on another machine (see `machine`), read
    /// through hc; none until Paddock knows where that machine keeps it.
    path: Option<PathBuf>,
    /// Bytes read from a file here; whole lines read from one on another machine.
    offset: u64,
    rest: Vec<u8>,
    pub items: Vec<Item>,
    pub partial: Partial,
    /// Where each tool call is: its item, and its index among that item's children for a
    /// subagent's call.
    tools: HashMap<String, (usize, Option<usize>)>,
    /// Subagent task ids to their Agent call's tool id.
    tasks: HashMap<String, String>,
    permissions: HashMap<String, usize>,
    /// Tokens in the context after the last reply, and the window.
    pub context: Option<(u64, u64)>,
    last_used: u64,
    /// When the main chat last called the API; None once the conversation starts afresh.
    cache_at: Option<i64>,
    /// How long the prompt cache lives, from the cache claude last wrote (see `cache_expires`).
    cache_ttl: Option<i64>,
    /// When claude started: the first `written_at` since the bridge said it started (the
    /// bridge's own line carries one); None after it exits.
    pub started: Option<i64>,
    awaiting_start: bool,
    /// Whether the running bridge holds `paddock_queue` messages: its latest `started` line says
    /// `queue`. An older bridge passes the line to claude, which drops it.
    pub bridge_queues: bool,
    /// The agent backend this transcript comes from (Claude by default).
    pub agent: crate::agent::Agent,
    /// Auto-generated title reported by the agent (e.g. Antigravity's `session_info_update`).
    pub title: Option<String>,
    /// The model the agent last started with.
    pub model: Option<String>,
    /// Live model, effort and mode choices reported by ACP `configOptions`; empty for Claude.
    pub models: Vec<(String, String)>,
    pub efforts: Vec<(String, String)>,
    pub modes: Vec<(String, String)>,
    /// The folder the agent last started in.
    pub cwd: Option<PathBuf>,
    /// The slash commands claude last listed: its own and the skills'.
    pub commands: Vec<String>,
    /// The first earlier item the last `poll` changed (answered, withdrawn, given a result).
    pub touched: Option<usize>,
    /// The slash command the bridge logged last, until claude replays it (see `push_user`).
    command: Option<String>,
    /// claude's prediction of the owner's next message, from its `prompt_suggestion` after a
    /// turn; gone once the next turn starts or claude starts, exits or restarts.
    pub suggestion: Option<String>,
    /// Messages sent or queued and not taken in yet, shown after the items.
    pub outbox: Vec<Outgoing>,
    /// claude's running shell commands, oldest first (see `Shell`).
    shells: Vec<Shell>,
}

/// A shell command claude runs as a task (`local_bash`), from its `task_started` until its
/// `task_notification` or a `task_updated` with a final status. claude makes one for every Bash
/// call; it runs in the background once started so or moved there (`is_backgrounded`).
pub struct Shell {
    /// claude's task id, as `stop_task` names it.
    pub task: String,
    /// The Bash call's description, or its command when it has none.
    pub description: String,
    /// The Bash call's command.
    pub command: String,
    /// When it started, in Unix seconds.
    pub started: Option<i64>,
    /// The file claude writes its output to, from the Bash call's result once it runs in the
    /// background (`backgroundOutputPath`); on the transcript's machine.
    pub output: Option<PathBuf>,
    background: bool,
}

impl Transcript {
    pub fn open(path: Option<PathBuf>) -> Transcript {
        let mut t = Transcript { path, awaiting_start: true, ..Default::default() };
        t.poll();
        t
    }

    pub fn has_path(&self) -> bool {
        self.path.is_some()
    }

    pub fn set_path(&mut self, path: PathBuf) {
        self.path = Some(path);
    }

    /// For a transcript on another machine: the machine, the file there and the first line not
    /// read yet, for `fetch`.
    pub fn remote(&self) -> Option<(String, PathBuf, u64)> {
        let (Some(machine), path) = crate::machine::split(self.path.as_deref()?) else { return None };
        Some((machine.to_string(), path.to_path_buf(), self.offset))
    }

    /// Reads what the bridge appended here since the last call; true when anything changed.
    pub fn poll(&mut self) -> bool {
        self.touched = None;
        let Some(path) = self.path.as_ref().filter(|p| crate::machine::split(p).0.is_none()) else { return false };
        let Ok(mut file) = std::fs::File::open(path) else { return false };
        let Ok(len) = file.metadata().map(|m| m.len()) else { return false };
        if len <= self.offset { return false }
        let mut buf = Vec::new();
        if file.seek(SeekFrom::Start(self.offset)).is_err() || file.read_to_end(&mut buf).is_err() { return false }
        self.offset += buf.len() as u64;
        self.feed(&buf)
    }

    /// Adds whole lines `fetch` read on another machine; true when anything changed.
    pub fn add_lines(&mut self, lines: &[u8]) -> bool {
        self.touched = None;
        self.offset += lines.iter().filter(|&&b| b == b'\n').count() as u64;
        self.feed(lines)
    }

    fn feed(&mut self, buf: &[u8]) -> bool {
        self.rest.extend_from_slice(buf);
        let Some(end) = self.rest.iter().rposition(|&b| b == b'\n') else { return false };
        let complete: Vec<u8> = self.rest.drain(..=end).collect();
        for line in complete.split(|&b| b == b'\n') {
            if let Ok(v) = serde_json::from_slice::<Value>(line) {
                self.add(&v);
            }
        }
        true
    }

    fn add(&mut self, v: &Value) {
        let at = v["written_at"].as_str().and_then(crate::probes::parse_utc);
        if v["type"] == "paddock" {
            if let Some(a) = v["agent"].as_str().and_then(crate::agent::Agent::parse) {
                self.agent = a;
            }
            match v["event"].as_str() {
                Some("started" | "restarted") => { self.started = None; self.awaiting_start = true }
                Some("exited") => { self.started = None; self.awaiting_start = false }
                _ => {}
            }
            if v["event"] == "started" { self.bridge_queues = v["queue"] == true }
        }
        if self.awaiting_start && at.is_some() { self.started = at; self.awaiting_start = false }
        // claude notes each API request with a `requesting` status; a turn ends with its result.
        if (v["type"] == "system" && v["subtype"] == "status" && v["status"] == "requesting" || v["type"] == "result")
            && let Some(at) = at {
            self.cache_at = Some(at);
        }
        if matches!(v["type"].as_str(), Some("delta" | "user" | "assistant"))
            || v["type"] == "paddock" && matches!(v["event"].as_str(), Some("started" | "exited" | "restarted")) {
            self.suggestion = None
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
                // A model, effort or mode switch claude accepted.
                if r["subtype"] != "error" && !ours { return self.fold("control_response", v) }
                // A model, effort or mode switch claude refused.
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
            Some("system") if v["subtype"] == "compact_boundary" => {
                let m = &v["compact_metadata"];
                self.context = None;
                self.items.push(Item::Compacted { trigger: m["trigger"].as_str().map(String::from), pre_tokens: m["pre_tokens"].as_u64() });
            }
            // State claude keeps for its own UI, not shown: a running estimate during extended
            // thinking, a note at each API request, the background task list, the permission
            // check's progress, hooks that ran fine and the slash command list changing.
            Some("system") if matches!(v["subtype"].as_str(), Some("thinking_tokens" | "status" | "background_tasks_changed"
                | "permission_check_status" | "hook_started" | "commands_changed")) => {}
            Some("system") if v["subtype"] == "hook_response" => {
                if v["outcome"] == "success" && v["exit_code"].as_i64().unwrap_or(0) == 0 { return }
                let why = [&v["stderr"], &v["output"], &v["stdout"], &v["outcome"]].into_iter()
                    .filter_map(|x| x.as_str()).map(str::trim).find(|x| !x.is_empty()).unwrap_or("error");
                let why: String = why.lines().next().unwrap_or("").chars().take(120).collect();
                let hook = v["hook_event"].as_str().or(v["hook_name"].as_str()).unwrap_or("A");
                self.items.push(Item::Note(format!("{hook} hook failed: {why}")));
            }
            // Shown on its call, as Claude Code does; a call not in the chat gets a notice.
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
            // One line for the latest of a run of retries.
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
                        if let Some(a) = v["agent"].as_str().and_then(crate::agent::Agent::parse) {
                            self.agent = a;
                        }
                        self.model = v["model"].as_str().map(String::from);
                        self.cwd = v["cwd"].as_str().map(PathBuf::from);
                        let cmds: Vec<String> = v["slash_commands"].as_array().into_iter().flatten()
                            .filter_map(|c| c.as_str().map(String::from)).collect();
                        if !cmds.is_empty() || self.agent == crate::agent::Agent::Claude {
                            self.commands = cmds;
                        }
                        self.apply_config_options(&v["config_options"]);
                        // Agent setup, again after each command: read, not shown.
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
                            self.context = Some((used, window));
                        }
                        return;
                    }
                    // A subagent's (or background command's) life: shown on its call, not as notes.
                    Some(subtype) if subtype.starts_with("task_") => {
                        // A SendMessage that resumes a subagent starts its task again under the
                        // SendMessage call's id, but the subagent keeps writing under its Agent call.
                        let known = v["task_id"].as_str().and_then(|t| self.tasks.get(t)).cloned();
                        let tool = known.unwrap_or_else(|| v["tool_use_id"].as_str().unwrap_or("").into());
                        let tool = tool.as_str();
                        match subtype {
                            // Ties a task's id to its call, for a subagent's hand-back report and
                            // for `task_updated`, which names only the task.
                            "task_started" => {
                                if v["task_type"] == "local_bash" && let Some(task) = v["task_id"].as_str() {
                                    let command = self.tool_mut(tool).and_then(|t| t.input["command"].as_str().map(String::from));
                                    self.shells.push(Shell {
                                        task: task.into(),
                                        description: v["description"].as_str().unwrap_or("").lines().next().unwrap_or("").into(),
                                        command: command.unwrap_or_default(),
                                        started: v["written_at"].as_str().and_then(crate::probes::parse_utc),
                                        output: None,
                                        background: v["is_backgrounded"] == true,
                                    });
                                }
                                let (Some(task), false) = (v["task_id"].as_str(), tool.is_empty()) else { return };
                                self.tasks.insert(task.into(), tool.into());
                                if v["task_type"] == "local_agent" && let Some(t) = self.tool_mut(tool) {
                                    t.run = Some(Run {
                                        kind: v["subagent_type"].as_str().unwrap_or("agent").into(),
                                        activity: None,
                                        tokens: 0,
                                        started: v["written_at"].as_str().and_then(crate::probes::parse_utc),
                                    });
                                }
                            },
                            "task_progress" => if let Some(run) = self.tool_mut(tool).and_then(|t| t.run.as_mut()) {
                                run.activity = v["description"].as_str().map(String::from);
                                run.tokens = v["usage"]["total_tokens"].as_u64().unwrap_or(run.tokens);
                            },
                            "task_notification" => {
                                self.shells.retain(|c| v["task_id"] != c.task.as_str());
                                if let Some(t) = self.tool_mut(tool) { t.run = None }
                            }
                            "task_updated" if !matches!(v["patch"]["status"].as_str(), None | Some("pending" | "running")) => {
                                self.shells.retain(|c| v["task_id"] != c.task.as_str());
                                let tool = v["task_id"].as_str().and_then(|t| self.tasks.get(t)).cloned();
                                if let Some(t) = tool.and_then(|t| self.tool_mut(&t)) { t.run = None }
                            }
                            "task_updated" if v["patch"]["is_backgrounded"] == true => {
                                if let Some(c) = self.shells.iter_mut().find(|c| v["task_id"] == c.task.as_str()) { c.background = true }
                            }
                            _ => {}
                        }
                        return;
                    }
                    _ => {}
                }
                let subtype = v["subtype"].as_str().unwrap_or("system");
                let text = note(subtype, v);
                // Too much for one line: folded.
                if text.chars().count() > 160 { self.fold(subtype, v) } else { self.items.push(Item::Note(text)) }
            }
            // Quota status, a running tool's heartbeat and each command's queued/started/completed
            // states, not shown.
            Some("rate_limit_event" | "tool_progress" | "command_lifecycle") => {}
            Some("result") => {
                self.partial = Partial::default();
                // A turn that ends leaves no request open (except Antigravity's `ask_question`,
                // which ends the turn and waits for the answer in the next prompt).
                for i in 0..self.items.len() {
                    match &mut self.items[i] {
                        Item::Permission { answer, .. } | Item::Question { answer, acp_prompt: false, .. }
                            if *answer == Answer::Pending =>
                        {
                            *answer = Answer::Withdrawn;
                            self.touch(i);
                        }
                        _ => {}
                    }
                }
                let window = v["modelUsage"].as_object()
                    .and_then(|m| m.values().filter_map(|u| u["contextWindow"].as_u64()).max());
                if let Some(window) = window { self.context = Some((self.last_used, window)) }
                // An interrupt already shows as its own notice.
                let noticed = matches!(self.items.last(), Some(Item::Notice(_)));
                if (v["is_error"] == true || v["subtype"] != "success") && !noticed {
                    let why = v["result"].as_str().or(v["subtype"].as_str()).unwrap_or("error");
                    self.items.push(Item::Notice(why.to_string()));
                }
            }
            Some("paddock") if v["event"] == "sent" || v["event"] == "queued" => {
                let joined: Vec<&str> = v["queued"].as_array().into_iter().flatten().filter_map(|u| u.as_str()).collect();
                self.outbox.retain(|o| !joined.contains(&o.uuid.as_str()));
                let (text, images) = text_and_images(&v["message"]["content"]);
                // Paddock's own notes show once claude takes them in.
                if text.starts_with("[paddock] ") { return }
                let uuid = v["uuid"].as_str().unwrap_or("").to_string();
                let queued = v["event"] == "queued";
                // A sent message goes to claude before the queued ones.
                let at = if queued { self.outbox.len() } else { self.outbox.iter().position(|o| o.queued).unwrap_or(self.outbox.len()) };
                self.outbox.insert(at, Outgoing { uuid, text, images, queued });
            }
            Some("paddock") if v["event"] == "title" => {
                if let Some(title) = v["title"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
                    self.title = Some(title.to_string());
                }
            }
            Some("paddock") if v["event"] == "command" => {
                let text = v["text"].as_str().unwrap_or("").to_string();
                self.command = Some(text.clone());
                self.items.push(Item::User { text, images: vec![] });
            }
            Some("conversation_reset") => {
                self.context = None;
                self.cache_at = None;
                self.items.push(Item::Cleared);
            }
            Some("paddock") if v["event"] == "restarted" => {
                self.context = None;
                self.cache_at = None;
                self.end_runs();
                // The bridge keeps its queue for the new claude.
                self.outbox.retain(|o| o.queued);
                self.items.push(Item::Restarted);
            }
            // The bridge started or lost claude: no subagent or shell command of an earlier claude
            // runs any more, and nothing sent to it or queued for it will come.
            Some("paddock") if v["event"] == "started" || v["event"] == "exited" => {
                self.end_runs();
                self.outbox.clear();
            }
            Some(kind) => self.fold(kind, v),
            None => self.fold("line", v),
        }
    }

    /// Reads ACP `configOptions` into `models`, `efforts`, and `modes`.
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
                Some("thought_level") => self.efforts = list,
                Some("mode") => self.modes = list,
                _ => {}
            }
        }
    }

    /// A line shown collapsed under `label`, opening to its JSON.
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
        if parent.is_none() {
            self.partial = Partial::default();
            if let Some(model) = v["message"]["model"].as_str() { self.model = Some(model.into()) }
            if let Some(u) = v["message"].get("usage") {
                self.last_used = ["input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"]
                    .iter().map(|k| u[k].as_u64().unwrap_or(0)).sum();
                let written = |k: &str| u["cache_creation"][k].as_u64().is_some_and(|n| n > 0);
                if written("ephemeral_1h_input_tokens") { self.cache_ttl = Some(3600) }
                else if written("ephemeral_5m_input_tokens") { self.cache_ttl = Some(300) }
            }
        }
        for block in v["message"]["content"].as_array().into_iter().flatten() {
            let item = match block["type"].as_str() {
                Some("text") => {
                    let text = block["text"].as_str().unwrap_or("").to_string();
                    if text.trim().is_empty() { continue }
                    Item::Assistant { text }
                }
                // Empty unless claude runs with showThinkingSummaries.
                Some("thinking") => {
                    let text = block["thinking"].as_str().unwrap_or("").trim().to_string();
                    if text.is_empty() { continue }
                    Item::Thinking { text }
                }
                // A subagent's report arrives on its own (see add_user).
                Some("tool_use") if parent.is_some() && block["name"] == "SubagentHandback" => continue,
                Some("tool_use") => {
                    let mut t = Tool {
                        id: block["id"].as_str().unwrap_or("").into(),
                        name: block["name"].as_str().unwrap_or("?").into(),
                        input: block["input"].clone(),
                        result: None, is_error: false, images: vec![], children: vec![], run: None, denied: None, patch: Value::Null,
                    };
                    // A subagent's conversation opens with its prompt.
                    if crate::tool_view::is_agent(&t) && let Some(prompt) = t.input["prompt"].as_str() {
                        t.children.push(Item::User { text: prompt.into(), images: vec![] });
                    }
                    Item::Tool(t)
                }
                // redacted_thinking, server tool blocks, anything new.
                kind => Item::Folded {
                    label: kind.unwrap_or("block").into(),
                    body: serde_json::to_string_pretty(block).unwrap_or_default(),
                },
            };
            let id = block["id"].as_str().unwrap_or("").to_string();
            let is_tool = matches!(item, Item::Tool(_));
            let place = match parent {
                // A subagent's message goes under its Agent call (one level deep).
                Some((p, None)) => match &mut self.items[p] {
                    Item::Tool(t) => {
                        t.children.push(item);
                        let c = t.children.len() - 1;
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

    /// When the main chat's prompt cache expires: its last API call plus the cache's lifetime,
    /// 5 minutes until claude writes a cache whose usage says which.
    pub fn cache_expires(&self) -> Option<i64> {
        Some(self.cache_at? + self.cache_ttl.unwrap_or(300))
    }

    /// The items a view shows: the chat's, or with `agent` (an Agent call's id) that subagent's.
    pub fn view(&self, agent: Option<&str>) -> &[Item] {
        match agent {
            None => &self.items,
            Some(id) => self.subagent(id).map_or(&[], |t| &t.children),
        }
    }

    /// The chat's Agent call with this id (not one inside a subagent).
    pub fn subagent(&self, id: &str) -> Option<&Tool> {
        let &(i, None) = self.tools.get(id)? else { return None };
        match &self.items[i] { Item::Tool(t) => Some(t), _ => None }
    }

    /// The chat's subagents that are running, oldest first.
    pub fn running(&self) -> Vec<(&Tool, &Run)> {
        let mut running: Vec<_> = self.tasks.values().filter_map(|id| self.subagent(id))
            .filter_map(|t| Some((t, t.run.as_ref()?))).collect();
        running.sort_by_key(|(t, r)| (r.started, t.id.clone()));
        running
    }

    /// The shell commands running in the background, oldest first.
    pub fn background(&self) -> Vec<&Shell> {
        self.shells.iter().filter(|c| c.background).collect()
    }

    /// Marks every subagent and shell command finished, for a claude that ended without saying so.
    fn end_runs(&mut self) {
        self.shells.clear();
        let tools: Vec<String> = self.tasks.values().cloned().collect();
        for id in tools {
            if let Some(t) = self.tool_mut(&id) { t.run = None }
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
        // claude took a sent message in: it shows where claude replays it.
        if let Some(uuid) = v["uuid"].as_str() { self.outbox.retain(|o| o.uuid != uuid) }
        // A subagent's report arrives as a synthetic message from its task: show it under its call.
        if v["isSynthetic"] == true && v["origin"]["kind"] == "peer" {
            let tool = v["origin"]["from"].as_str().and_then(|t| self.tasks.get(t)).cloned();
            if let Some(tool) = tool.and_then(|t| self.tool_mut(&t)) {
                let body = v["origin"]["body"].as_str().unwrap_or("");
                let report = body.split_once("The report follows:\n").map_or(body, |(_, r)| r);
                let text = report.lines().map(|l| l.strip_prefix("  ").unwrap_or(l)).collect::<Vec<_>>().join("\n");
                tool.children.push(Item::Assistant { text });
            }
            return;
        }
        if v["isSynthetic"] == true || v["isMeta"] == true {
            let kind = if v["isMeta"] == true { "meta" } else { v["origin"]["kind"].as_str().unwrap_or("synthetic") };
            let content = &v["message"]["content"];
            let body = content.as_str().map(String::from).unwrap_or_else(|| content.as_array().into_iter().flatten()
                .map(|b| b["text"].as_str().map(String::from).unwrap_or_else(|| b.to_string())).collect::<Vec<_>>().join("\n"));
            self.items.push(Item::Folded { label: format!("Hidden message · {kind}"), body });
            return;
        }
        let subagent = v["parent_tool_use_id"].as_str();
        let in_subagent = subagent.is_some();
        let content = &v["message"]["content"];
        if let Some(text) = content.as_str() {
            match subagent {
                Some(p) => self.push_child(p, Item::User { text: text.into(), images: vec![] }),
                None => self.push_user(text.into(), vec![]),
            }
            return;
        }
        let (mut text, mut images) = (String::new(), vec![]);
        for block in content.as_array().into_iter().flatten() {
            match block["type"].as_str() {
                Some("text") => {
                    if !text.is_empty() { text.push('\n') }
                    text += block["text"].as_str().unwrap_or("");
                }
                Some("image") => images.extend(image(block)),
                Some("tool_result") => {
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
                    // A subagent that failed ends its conversation with why.
                    if tool.is_error && crate::tool_view::is_agent(tool) { tool.children.push(Item::Notice(out.clone())) }
                    tool.result = Some(out);
                    // claude puts one tool result in a line, its details beside the message.
                    tool.patch = v["tool_use_result"]["structuredPatch"].clone();
                    let details = &v["tool_use_result"];
                    if let (Some(task), Some(path)) = (details["backgroundTaskId"].as_str(), details["backgroundOutputPath"].as_str())
                        && let Some(shell) = self.shells.iter_mut().find(|c| c.task == task) {
                            shell.output = Some(PathBuf::from(path));
                        }
                }
                Some(kind) if !in_subagent =>
                    self.items.push(Item::Folded { label: kind.into(), body: serde_json::to_string_pretty(block).unwrap_or_default() }),
                _ => {}
            }
        }
        // A subagent's prompt, or a message sent to it.
        if let Some(p) = subagent {
            if !text.is_empty() || !images.is_empty() { self.push_child(p, Item::User { text, images }) }
            return;
        }
        if text.starts_with("[Request interrupted") {
            self.items.push(Item::Notice("Interrupted".into()));
        } else if let Some(info) = text.strip_prefix("[paddock] ") {
            self.items.push(Item::Info(info.to_string()));
        } else if !text.is_empty() || !images.is_empty() {
            self.push_user(text, images);
        }
    }

    /// An item under the subagent call `parent`. claude forwards some subagents' prompts, which
    /// their call's input already gave.
    fn push_child(&mut self, parent: &str, item: Item) {
        let Some(t) = self.tool_mut(parent) else { return };
        let prompt = match (&item, t.children.as_slice()) {
            (Item::User { text, .. }, [Item::User { text: first, .. }]) => text == first,
            _ => false,
        };
        if !prompt { t.children.push(item) }
    }

    /// The owner's message. A command shows as typed: a skill's replay (`<command-name>`) as
    /// `/name args`, and a replay of the command the bridge logged is skipped. A local command's
    /// output (`<local-command-stdout>`) is a note. A `<task-notification>` is one note, `↻` and its
    /// summary, which shows why claude's turn started; text around it stays a message.
    fn push_user(&mut self, mut text: String, images: Vec<Arc<Image>>) {
        while let Some((before, rest)) = text.split_once("<task-notification>") {
            let Some((block, after)) = rest.split_once("</task-notification>") else { break };
            if let Some(summary) = tag(block, "summary") {
                self.items.push(Item::Note(format!("↻ {}", summary.trim())));
            }
            text = format!("{before}{after}");
        }
        let text = text.trim().to_string();
        if text.is_empty() && images.is_empty() { return }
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
        // A new user message sent directly supersedes any open ACP `ask_question` card.
        for i in 0..self.items.len() {
            if let Item::Question { answer, acp_prompt: true, .. } = &mut self.items[i]
                && *answer == Answer::Pending
            {
                *answer = Answer::Withdrawn;
                self.touch(i);
            }
        }
        self.items.push(Item::User { text, images });
    }
}

/// How an `api_retry` line starts.
const RETRYING: &str = "Retrying API call";

/// The text inside `<name>…</name>` in a message.
fn tag<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let (_, rest) = text.split_once(&format!("<{name}>"))?;
    rest.split_once(&format!("</{name}>")).map(|(inside, _)| inside)
}

/// A system line in a few words: its subtype and its main text, else its other short fields.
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

/// A token count, short: `850`, `14.3k`, `1.2M`.
pub fn tokens(n: u64) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..1_000_000 => format!("{:.1}k", n as f64 / 1000.),
        _ => format!("{:.1}M", n as f64 / 1_000_000.),
    }
}

/// A user message's text blocks, one per line, and its images.
fn text_and_images(content: &Value) -> (String, Vec<Arc<Image>>) {
    if let Some(text) = content.as_str() { return (text.to_string(), vec![]) }
    let blocks = content.as_array().into_iter().flatten();
    let text = blocks.clone().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n");
    (text, blocks.filter(|b| b["type"] == "image").filter_map(image).collect())
}

fn image(block: &Value) -> Option<Arc<Image>> {
    let src = &block["source"];
    let format = match src["media_type"].as_str()? {
        "image/png" => ImageFormat::Png,
        "image/jpeg" => ImageFormat::Jpeg,
        "image/gif" => ImageFormat::Gif,
        "image/webp" => ImageFormat::Webp,
        _ => return None,
    };
    let bytes = base64::engine::general_purpose::STANDARD.decode(src["data"].as_str()?).ok()?;
    Some(Arc::new(Image::from_bytes(format, bytes)))
}

/// A user message with images, as the stream-json line the bridge passes to claude.
pub fn image_message(text: &str, images: &[(String, Vec<u8>)]) -> String {
    user_message(text, images).to_string()
}

/// `image_message` as a JSON value.
pub fn user_message(text: &str, images: &[(String, Vec<u8>)]) -> Value {
    let mut content: Vec<Value> = images.iter().map(|(mime, bytes)| serde_json::json!({
        "type": "image",
        "source": {"type": "base64", "media_type": mime,
            "data": base64::engine::general_purpose::STANDARD.encode(bytes)},
    })).collect();
    if !text.is_empty() { content.push(serde_json::json!({"type": "text", "text": text})) }
    serde_json::json!({"type": "user", "message": {"role": "user", "content": content}})
}

/// A model id as the composer shows it: `claude-opus-5-5[1m]` → `Opus 5.5`,
/// `gemini-4-neon-high` → `Gemini 4 Neon`.
pub fn model_label(id: &str) -> String {
    let id = id.split('[').next().unwrap_or(id);
    if let Some(rest) = id.strip_prefix("claude-") {
        let mut parts = rest.split('-');
        let family = parts.next().unwrap_or("");
        // A trailing date or effort suffix is not part of the version.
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
    parts.into_iter().map(|p| p.chars().take(1).flat_map(char::to_uppercase).chain(p.chars().skip(1)).collect::<String>())
        .collect::<Vec<_>>().join(" ")
}

/// The one-line gist of a tool call: its command, file or pattern.
pub fn tool_summary(name: &str, input: &Value) -> String {
    let target = tool_target(name, input);
    if is_file_tool(name) { crate::store::tilde(std::path::Path::new(&target)) } else { target }
}

/// What a tool call works on: the first line of its command, file path or pattern, cut at 120
/// characters.
pub fn tool_target(name: &str, input: &Value) -> String {
    let field = |k: &str| input[k].as_str();
    let s = match name {
        "Bash" => field("command"),
        "run_command" => field("CommandLine"),
        _ if is_file_tool(name) => crate::tool_view::file_path(input),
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
    if line.chars().count() > 120 { line.chars().take(119).collect::<String>() + "…" } else { line.to_string() }
}

pub fn is_file_tool(name: &str) -> bool {
    matches!(name, "Read" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit"
        | "read_file" | "edit_file" | "write_file" | "write_to_file")
}

/// The whole lines of `path` on `machine` from line `from` (counted from 0), through hc; none
/// when it cannot be read yet.
pub fn fetch(machine: &str, path: &std::path::Path, from: u64) -> Vec<u8> {
    let text = crate::hc::read_lines(machine, path, from).unwrap_or_default().into_bytes();
    // The bridge may be writing the last line.
    let end = text.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    text[..end].to_vec()
}

/// How much of a background command's output file `output_tail` reads, from its end.
const TAIL_BYTES: u64 = 16 * 1024;

/// The last `lines` lines of a background command's output file (see `Shell::output`).
pub fn output_tail(path: &std::path::Path, lines: usize) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let from = file.metadata().ok()?.len().saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    Some(last_lines(&String::from_utf8_lossy(&buf), lines, from > 0))
}

/// The last `n` lines of `text`, each as a terminal leaves it after the `\r`s that rewrite it
/// (progress bars); with `cut`, the text starts mid-line and its first line is dropped.
fn last_lines(text: &str, n: usize, cut: bool) -> String {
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

    /// Line shapes as claude 2.1 emits them in stream-json mode.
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
            json!({"type": "assistant", "parent_tool_use_id": "agent1", "message": {"content": [
                {"type": "tool_use", "id": "bash1", "name": "Bash", "input": {"command": "ls"}}]}}),
            json!({"type": "system", "subtype": "task_started", "task_id": "bg1", "tool_use_id": "bash1", "task_type": "local_bash",
                "description": "List files\nmore", "is_backgrounded": false, "written_at": "2026-12-11T08:08:50.000Z"}),
            json!({"type": "system", "subtype": "task_started", "task_id": "bg2", "tool_use_id": "bash2", "task_type": "local_bash",
                "description": "Run tests", "is_backgrounded": true}),
            json!({"type": "user", "parent_tool_use_id": "agent1", "message": {"content": [
                {"type": "tool_result", "tool_use_id": "bash1", "content": "a\nb"}]},
                "tool_use_result": {"backgroundTaskId": "bg1", "backgroundOutputPath": "/tmp/tasks/bg1.output"}}),
            json!({"type": "system", "subtype": "permission_check_status", "tool_use_id": "bash1", "agent_id": "a1", "status": "checking"}),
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
        assert!(matches!(&agent.children[1], Item::Tool(b) if b.result.as_deref() == Some("a\nb") && b.denied.as_deref() == Some("[Destructive]")));
        assert!(matches!(&agent.children[2], Item::Assistant { text } if text == "2 entries"));
        assert_eq!(t.view(Some("agent1")).len(), 3);
        assert!(t.view(Some("bash1")).is_empty());
        let [(running, run)] = t.running()[..] else { panic!("one running subagent") };
        assert_eq!((running.id.as_str(), run.kind.as_str(), run.activity.as_deref()), ("agent1", "Explore", Some("Running ls")));
        assert_eq!((run.tokens, run.started), (61100, Some(1796976527)));
        // A shell command counts as background once started so or moved there, until it ends.
        let described = |t: &Transcript| t.background().iter().map(|c| c.description.clone()).collect::<Vec<_>>();
        assert_eq!(described(&t), ["Run tests"]);
        t.add(&json!({"type": "system", "subtype": "task_updated", "task_id": "bg1", "patch": {"is_backgrounded": true}}));
        assert_eq!(described(&t), ["List files", "Run tests"]);
        // Its command comes from its Bash call, its output file from the call's result.
        let moved = t.background()[0];
        assert_eq!((moved.command.as_str(), moved.started), ("ls", Some(1796976530)));
        assert_eq!(moved.output.as_deref(), Some(std::path::Path::new("/tmp/tasks/bg1.output")));
        t.add(&json!({"type": "system", "subtype": "task_notification", "task_id": "bg2", "tool_use_id": "bash2", "status": "completed"}));
        t.add(&json!({"type": "system", "subtype": "task_updated", "task_id": "bg1", "patch": {"status": "killed"}}));
        assert!(t.background().is_empty());
        assert!(matches!(&t.items[2], Item::Question { answer: Answer::Allowed, answers, .. } if answers["Colour?"] == "Blue"));
        assert!(matches!(&t.items[3], Item::Permission { answer: Answer::Withdrawn, .. }));
        assert_eq!(t.items.len(), 4);
        t.add(&json!({"type": "system", "subtype": "task_notification", "task_id": "task1", "tool_use_id": "agent1", "status": "completed"}));
        assert!(t.running().is_empty());
        assert_eq!(t.items.len(), 4);
        // A SendMessage that resumes it runs it again on its Agent call.
        t.add(&json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "send1", "name": "SendMessage", "input": {"to": "task1", "message": "More."}}]}}));
        t.add(&json!({"type": "system", "subtype": "task_started", "task_id": "task1", "tool_use_id": "send1", "task_type": "local_agent"}));
        t.add(&json!({"type": "system", "subtype": "task_progress", "task_id": "task1", "tool_use_id": "send1", "description": "Running wc"}));
        let [(running, run)] = t.running()[..] else { panic!("one running subagent") };
        assert_eq!((running.id.as_str(), run.activity.as_deref()), ("agent1", Some("Running wc")));
        t.add(&json!({"type": "system", "subtype": "task_notification", "task_id": "task1", "tool_use_id": "send1", "status": "completed"}));
        assert!(t.running().is_empty());
        t.add(&json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "agent2", "name": "Agent", "input": {"prompt": "Go."}}]}}));
        t.add(&json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "agent2", "is_error": true, "content": "No such agent type"}]}}));
        assert!(matches!(t.view(Some("agent2")), [Item::User { .. }, Item::Notice(n)] if n == "No such agent type"));
        t.add(&json!({"type": "system", "subtype": "task_started", "task_id": "task2", "tool_use_id": "agent2", "task_type": "local_agent"}));
        t.add(&json!({"type": "system", "subtype": "task_updated", "task_id": "task2", "patch": {"is_backgrounded": true}}));
        assert_eq!(t.running().len(), 1);
        t.add(&json!({"type": "system", "subtype": "task_updated", "task_id": "task2", "patch": {"status": "killed"}}));
        assert!(t.running().is_empty());
        // A restart, or claude's end or start, ends every subagent the earlier claude left running.
        let start = |task: &str, tool: &str| json!({"type": "system", "subtype": "task_started", "task_id": task, "tool_use_id": tool, "task_type": "local_agent"});
        for (event, shown) in [("restarted", 1), ("started", 0), ("exited", 0)] {
            t.add(&start("task1", "agent1"));
            t.add(&start("task2", "agent2"));
            t.add(&json!({"type": "system", "subtype": "task_started", "task_id": "bg3", "task_type": "local_bash", "is_backgrounded": true}));
            t.add(&json!({"type": "prompt_suggestion", "suggestion": "go on"}));
            assert_eq!((t.running().len(), t.background().len()), (2, 1));
            let before = t.items.len();
            t.add(&json!({"type": "paddock", "event": event}));
            assert!(t.running().is_empty() && t.background().is_empty());
            assert!(t.suggestion.is_none());
            assert_eq!(t.items.len(), before + shown);
        }
        assert_eq!(model_label("claude-opus-5-5[1m]"), "Opus 5.5");
    }

    #[test]
    fn tracks_prompt_cache_and_claude_start() {
        let mut t = Transcript::open(None);
        t.add(&json!({"type": "paddock", "event": "started"}));
        assert!(!t.bridge_queues);
        t.add(&json!({"type": "paddock", "event": "started", "queue": true}));
        assert!(t.bridge_queues);
        t.add(&json!({"type": "paddock", "event": "restarted"}));
        assert!(t.bridge_queues);
        t.add(&json!({"type": "paddock", "event": "started"}));
        assert!(!t.bridge_queues);
        t.add(&json!({"type": "system", "subtype": "status", "status": "requesting", "written_at": "1970-01-01T00:01:40Z"}));
        assert_eq!((t.started, t.cache_expires()), (Some(100), Some(400)));
        t.add(&json!({"type": "assistant", "message": {"content": [], "usage": {"cache_creation": {"ephemeral_1h_input_tokens": 9}}}}));
        t.add(&json!({"type": "result", "subtype": "success", "written_at": "1970-01-01T00:02:00Z"}));
        assert_eq!((t.started, t.cache_expires()), (Some(100), Some(3720)));
        t.add(&json!({"type": "paddock", "event": "exited"}));
        t.add(&json!({"type": "conversation_reset"}));
        assert_eq!((t.started, t.cache_expires()), (None, None));
    }

    /// A slash command shows once, as typed, whether or not claude replays it.
    #[test]
    fn commands_show_as_typed() {
        let mut t = Transcript::default();
        let user = |text: &str| json!({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": text}]}});
        let lines = [
            json!({"type": "paddock", "event": "command", "text": "/clear"}),
            json!({"type": "conversation_reset"}),
            json!({"type": "paddock", "event": "command", "text": "/grilling my plan"}),
            user("<command-message>grilling</command-message>\n<command-name>/grilling</command-name>\n<command-args>my plan</command-args>"),
            json!({"type": "paddock", "event": "command", "text": "/compact"}),
            user("<local-command-stdout>Compacted </local-command-stdout>"),
            json!({"type": "assistant", "message": {"id": "m2", "content": [{"type": "tool_use", "id": "toolu_1", "name": "Agent", "input": {}}]}}),
            user("<task-notification>\n<tool-use-id>toolu_1</tool-use-id>\n<summary>Agent \"A\" finished</summary>\n<note>boiler</note>\n</task-notification>"),
            user("<task-notification>\n<tool-use-id>toolu_x</tool-use-id>\n<summary>Agent \"B\" is waiting on its own background work</summary>\n<note>boiler</note>\n</task-notification>\nand then this"),
        ];
        for l in &lines { t.add(l) }
        assert!(matches!(&t.items[0], Item::User { text, .. } if text == "/clear"));
        assert!(matches!(&t.items[1], Item::Cleared));
        assert!(matches!(&t.items[2], Item::User { text, .. } if text == "/grilling my plan"));
        assert!(matches!(&t.items[3], Item::User { text, .. } if text == "/compact"));
        assert!(matches!(&t.items[4], Item::Note(n) if n == "Compacted"));
        assert!(matches!(&t.items[5], Item::Tool(_)));
        assert!(matches!(&t.items[6], Item::Note(n) if n == "↻ Agent \"A\" finished"));
        assert!(matches!(&t.items[7], Item::Note(n) if n == "↻ Agent \"B\" is waiting on its own background work"));
        assert!(matches!(&t.items[8], Item::User { text, .. } if text == "and then this"));
        assert_eq!(t.items.len(), 9);
    }

    /// A sent message shows at once until claude replays it; a queued one until the bridge sends
    /// it, joined with the others.
    #[test]
    fn outgoing_messages_wait_after_the_items() {
        let mut t = Transcript::default();
        let msg = |text: &str| json!({"role": "user", "content": [{"type": "text", "text": text}]});
        let replay = |uuid: &str, text: &str| json!({"type": "user", "uuid": uuid, "isReplay": true, "message": msg(text)});
        t.add(&json!({"type": "paddock", "event": "queued", "uuid": "q1", "message": msg("later")}));
        t.add(&json!({"type": "paddock", "event": "sent", "uuid": "s1", "message": msg("steer")}));
        t.add(&json!({"type": "paddock", "event": "queued", "uuid": "q2", "message": {"role": "user", "content": [
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AA=="}}, {"type": "text", "text": "and this"}]}}));
        t.add(&json!({"type": "paddock", "event": "sent", "uuid": "n", "message": msg("[paddock] save")}));
        assert!(t.items.is_empty());
        assert!(matches!(&t.outbox[..], [Outgoing { text: a, queued: false, .. }, Outgoing { text: b, queued: true, .. },
            Outgoing { text: c, queued: true, images, .. }] if a == "steer" && b == "later" && c == "and this" && images.len() == 1));
        t.add(&replay("s1", "steer"));
        assert!(matches!(&t.items[..], [Item::User { text, .. }] if text == "steer"));
        assert_eq!(t.outbox.len(), 2);
        t.add(&json!({"type": "paddock", "event": "sent", "uuid": "j", "queued": ["q1", "q2"], "message": msg("later\n\nand this")}));
        assert!(matches!(&t.outbox[..], [Outgoing { uuid, queued: false, .. }] if uuid == "j"));
        t.add(&replay("j", "later\n\nand this"));
        assert!(t.outbox.is_empty());
        assert_eq!(t.items.len(), 2);
        // A restart keeps what the bridge holds; claude's end drops the rest.
        t.add(&json!({"type": "paddock", "event": "sent", "uuid": "s2", "message": msg("lost")}));
        t.add(&json!({"type": "paddock", "event": "queued", "uuid": "q3", "message": msg("kept")}));
        t.add(&json!({"type": "paddock", "event": "restarted"}));
        assert!(matches!(&t.outbox[..], [Outgoing { uuid, .. }] if uuid == "q3"));
        t.add(&json!({"type": "paddock", "event": "exited"}));
        assert!(t.outbox.is_empty());
    }

    /// Every kind of line becomes an item, except the bookkeeping claude's own UI doesn't show.
    #[test]
    fn every_line_kind_yields_an_item() {
        let mut t = Transcript::default();
        let lines = [
            json!({"type": "system", "subtype": "compact_boundary", "compact_metadata": {"trigger": "manual", "pre_tokens": 52000}}),
            json!({"type": "system", "subtype": "api_retry", "attempt": 1, "max_retries": 10, "error": "overloaded"}),
            json!({"type": "system", "subtype": "api_retry", "attempt": 2, "max_retries": 10, "error": "overloaded"}),
            json!({"type": "system", "subtype": "background_tasks_changed", "tasks": []}),
            json!({"type": "system", "subtype": "commands_changed", "written_at": "2026-12-11T10:00:00Z"}),
            json!({"type": "system", "subtype": "hook_started", "hook_event": "SessionStart"}),
            json!({"type": "system", "subtype": "hook_response", "hook_event": "SessionStart", "stderr": "", "exit_code": 0, "outcome": "success"}),
            json!({"type": "system", "subtype": "hook_response", "hook_event": "SessionStart", "stderr": "no such file\nmore", "exit_code": 1, "outcome": "error"}),
            json!({"type": "system", "subtype": "permission_denied", "tool_name": "Bash", "tool_use_id": "gone", "decision_reason": "[Destructive]"}),
            json!({"type": "tool_progress", "tool_use_id": "t-heartbeat-0", "elapsed_time_seconds": 30, "heartbeat": true}),
            json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed_warning", "resetsAt": 1796916410}}),
            json!({"type": "command_lifecycle", "command_uuid": "c1", "state": "started", "uuid": "u0"}),
            json!({"type": "assistant", "message": {"id": "m1", "usage": {"input_tokens": 3, "output_tokens": 1200},
                "content": [{"type": "redacted_thinking", "data": "x"}]}}),
            json!({"type": "assistant", "message": {"id": "m1", "usage": {"input_tokens": 3, "output_tokens": 1400},
                "content": [{"type": "text", "text": "Done."}]}}),
            json!({"type": "user", "isMeta": true, "message": {"content": "<command-name>/compact</command-name>"}}),
            json!({"type": "result", "subtype": "success", "duration_ms": 4200, "duration_api_ms": 3900, "num_turns": 2,
                "total_cost_usd": 0.0123, "modelUsage": {"a": {"inputTokens": 5, "outputTokens": 7, "cacheReadInputTokens": 11,
                "cacheCreationInputTokens": 13}, "b": {"inputTokens": 1, "outputTokens": 1}}}),
            json!({"type": "prompt_suggestion", "suggestion": "run it", "uuid": "u1", "session_id": "s1"}),
            json!({"type": "something_new", "x": 1}),
            json!({"type": "system", "subtype": "thinking_tokens", "estimated_tokens": 49, "estimated_tokens_delta": 4}),
            json!({"type": "system", "subtype": "status", "status": "requesting"}),
            json!({"type": "system", "subtype": "init", "model": "claude-opus-5-5", "cwd": "/w", "slash_commands": ["clear"]}),
        ];
        for l in &lines { t.add(l) }
        assert!(matches!(&t.items[0], Item::Compacted { trigger: Some(tr), pre_tokens: Some(52000) } if tr == "manual"));
        assert!(matches!(&t.items[1], Item::Note(n) if n == "Retrying API call (attempt 2/10)…"));
        assert!(matches!(&t.items[2], Item::Note(n) if n == "SessionStart hook failed: no such file"));
        assert!(matches!(&t.items[3], Item::Notice(n) if n == "Permission denied: Bash ([Destructive])"));
        assert!(matches!(&t.items[4], Item::Folded { label, .. } if label == "redacted_thinking"));
        assert!(matches!(&t.items[5], Item::Assistant { text } if text == "Done."));
        assert!(matches!(&t.items[6], Item::Folded { label, body } if label == "Hidden message · meta" && body.contains("/compact")));
        assert!(matches!(&t.items[7], Item::Folded { label, .. } if label == "something_new"));
        assert_eq!(t.items.len(), 8);
        assert_eq!(t.suggestion.as_deref(), Some("run it"));
        t.add(&json!({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": "run it"}]}}));
        assert!(t.suggestion.is_none());
        assert_eq!((t.model.as_deref(), t.commands.as_slice()), (Some("claude-opus-5-5"), ["clear".to_string()].as_slice()));
        assert_eq!(model_label("claude-sonnet-4-5-20250929"), "Sonnet 4.5");
        // A tool call being written takes the target the bridge found, until the call arrives.
        t.add(&json!({"type": "delta", "tool": "Edit"}));
        t.add(&json!({"type": "delta", "target": "/w/src/chat.rs"}));
        assert!(t.partial.kind == PartialKind::Tool("Edit".into()) && t.partial.text == "/w/src/chat.rs");
        t.add(&json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "e1", "name": "Edit", "input": {"file_path": "/w/src/chat.rs"}}]}}));
        assert!(t.partial.kind == PartialKind::Text && t.partial.text.is_empty());
    }

    #[test]
    fn reads_antigravity_transcript_events_and_acp_questions() {
        let mut t = Transcript::default();
        t.add(&json!({"type": "paddock", "event": "started", "agent": "antigravity", "queue": true}));
        assert_eq!(t.agent, crate::agent::Agent::Antigravity);
        t.add(&json!({"type": "system", "subtype": "init", "agent": "antigravity", "model": "gemini-4-neon", "cwd": "/w",
            "config_options": [
                {"id": "model", "options": [{"value": "gemini-4-neon", "name": "Gemini 4 Neon"}]},
                {"id": "thought_level", "options": [{"value": "high", "name": "High"}]},
                {"id": "mode", "options": [{"value": "default", "name": "Default"}, {"value": "auto", "name": "Auto"}]}
            ]}));
        assert_eq!(t.models, vec![("gemini-4-neon".into(), "Gemini 4 Neon".into())]);
        assert_eq!(t.efforts, vec![("high".into(), "High".into())]);
        assert_eq!(t.modes.len(), 2);
        t.add(&json!({"type": "system", "subtype": "commands", "slash_commands": ["plan", "compact"]}));
        assert_eq!(t.commands, vec!["plan", "compact"]);
        t.add(&json!({"type": "system", "subtype": "usage", "used": 14000, "window": 1048576}));
        assert_eq!(t.context, Some((14000, 1048576)));
        t.add(&json!({"type": "paddock", "event": "title", "title": "Fix login timeout"}));
        assert_eq!(t.title.as_deref(), Some("Fix login timeout"));
        // ACP `ask_question` stays pending across `result`, and withdraws if a plain user message arrives.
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
    }
}
