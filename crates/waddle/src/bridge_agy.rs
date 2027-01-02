//! `waddle bridge --agent antigravity`: runs `agy acp` over stdio JSON-RPC and translates its
//! events into the same JSONL transcript format `chat.rs` reads.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

use crate::bridge::{
    Args, BOT_CONTEXT_LIMIT, RawMode, SAVE_MEMORY, chat_view_note, drop_queued, extra_dirs, fail, last_session_id,
    new_uuid, path_with_own_exe, release, sent_line, spawn_input, stamp, status, summary,
    system_note_with_bot, take_queued, to_input_line,
};
use crate::store;

enum Event {
    Acp(String),
    Exited,
    Submit(String),
    Interrupt,
}

/// Delay after a `usage_update` with only backgrounded `run_command`s open before marking the
/// session idle (`done`). Long enough that an immediate follow-up `tool_call` cancels it cleanly.
const BG_IDLE_DEBOUNCE: Duration = Duration::from_millis(150);

struct OpenCommand {
    description: String,
    command: String,
    backgrounded: bool,
}

impl OpenCommand {
    fn from_input(input: &Value) -> Self {
        let command = input["CommandLine"].as_str().or(input["command"].as_str()).unwrap_or("").to_string();
        let summary = input["toolSummary"].as_str().map(str::trim).filter(|s| !s.is_empty());
        let description = summary.unwrap_or_else(|| command.lines().next().unwrap_or("")).to_string();
        Self { description, command, backgrounded: false }
    }
}

#[derive(Serialize)]
struct TaskStarted<'a> {
    r#type: &'static str,
    subtype: &'static str,
    task_id: &'a str,
    tool_use_id: &'a str,
    task_type: &'static str,
    description: &'a str,
    command: &'a str,
    is_backgrounded: bool,
    written_at: &'a str,
}

#[derive(Serialize)]
struct TaskNotification<'a> {
    r#type: &'static str,
    subtype: &'static str,
    task_id: &'a str,
    tool_use_id: &'a str,
    status: &'a str,
    written_at: &'a str,
}

/// Serializes a synthetic `task_started` line with `"type":"system"` first (so `carry.rs` picks it up).
fn task_started_json(id: &str, description: &str, command: &str, written_at: &str) -> String {
    serde_json::to_string(&TaskStarted {
        r#type: "system",
        subtype: "task_started",
        task_id: id,
        tool_use_id: id,
        task_type: "local_bash",
        description,
        command,
        is_backgrounded: true,
        written_at,
    })
    .unwrap()
}

/// Serializes a synthetic `task_notification` line with `"type":"system"` first (so `carry.rs` picks it up).
fn task_notification_json(id: &str, status: &str, written_at: &str) -> String {
    serde_json::to_string(&TaskNotification {
        r#type: "system",
        subtype: "task_notification",
        task_id: id,
        tool_use_id: id,
        status,
        written_at,
    })
    .unwrap()
}

struct PendingPerm {
    acp_id: Value,
    options: Vec<Value>,
}

struct Acp {
    child: Child,
    stdin: ChildStdin,
    next_id: u64,
}

impl Acp {
    fn start(args: &Args, tx: mpsc::Sender<Event>) -> Acp {
        let mut cmd = Command::new("agy");
        cmd.arg("acp");
        for dir in extra_dirs(args.task.as_deref()) {
            cmd.arg("--add-dir").arg(dir);
        }
        cmd.env("WADDLE_SESSION", &args.session);
        if let Some(joined) = path_with_own_exe() {
            cmd.env("PATH", joined);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap_or_else(|e| fail(&format!("cannot start agy acp: {e}")));
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(Event::Acp(line)).is_err() {
                    return;
                }
            }
            tx.send(Event::Exited).ok();
        });
        Acp { child, stdin, next_id: 0 }
    }

    fn request(&mut self, method: &str, params: Value) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.send_json(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        id
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send_json(&json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    fn reply(&mut self, id: Value, result: Value) {
        self.send_json(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }

    fn send_json(&mut self, v: &Value) {
        writeln!(self.stdin, "{v}").ok();
        self.stdin.flush().ok();
    }

    fn wait(&mut self) -> i32 {
        self.child.wait().ok().and_then(|s| s.code()).unwrap_or(1)
    }
}

/// Builds a `session/new` or `session/resume` params object.
fn session_params(cwd: &str, note: &str, resume_id: Option<&str>) -> Value {
    let mut params = json!({
        "cwd": cwd,
        "mcpServers": [],
        "_meta": {"antigravity": {"systemPrompt": {"append": note}}},
    });
    if let Some(id) = resume_id {
        params["sessionId"] = id.into();
    }
    params
}

/// Starts a fresh or resumed ACP session on the running server.
fn open_session(acp: &mut Acp, cwd: &str, args: &Args, resume_id: Option<&str>) -> (u64, bool) {
    let note = chat_view_note(system_note_with_bot(args));
    match resume_id {
        Some(id) => (acp.request("session/resume", session_params(cwd, &note, Some(id))), true),
        None => (acp.request("session/new", session_params(cwd, &note, None)), false),
    }
}

struct State {
    args: Args,
    cwd: String,
    log: std::fs::File,
    acp: Acp,
    init_req: u64,
    session_req: Option<(u64, bool)>,
    session_id: Option<String>,
    /// True while switching sessions for `/clear` or a bot context restart.
    restarting: bool,
    clearing: bool,
    saving_memory: bool,
    turn_running: bool,
    active_prompt: Option<u64>,
    /// Earlier `session/prompt` request ids superseded by a concurrent prompt; their `end_turn`
    /// responses are ignored so they do not end the new turn.
    superseded_prompts: HashSet<u64>,
    /// True when `session/prompt` is still open only to wait on backgrounded `run_command`s.
    waiting_bg: bool,
    /// Pending transition to `waiting_bg` after a `usage_update` (cancelled by any new ACP step).
    bg_idle_deadline: Option<Instant>,
    /// Open `run_command` calls (promoted to background once the model moves on to another step).
    open_commands: Vec<(String, OpenCommand)>,
    /// Open non-command tool calls (foreground tools/subagents that keep the session working).
    open_other_tools: HashSet<String>,
    /// Current model, effort and mode from `args` (applied on each new/resumed session).
    model: Option<String>,
    effort: Option<String>,
    mode: Option<String>,
    context_used: u64,
    context_window: u64,
    queue: Vec<Value>,
    /// Queued messages promoted with `waddle_queue_now`, sent as soon as the cancelled turn finishes.
    urgent: Vec<Value>,
    pending_controls: Vec<Value>,
    pending_perms: HashMap<String, PendingPerm>,
    /// Tool call ids already emitted as `assistant/tool_use`.
    seen_tools: HashSet<String>,
    /// Active `ask_question` tool call ids (rendered as Question cards, not Tool cards).
    question_tools: HashSet<String>,
    /// An `ask_question` waiting for the owner's reply at turn end.
    awaiting_question: Option<String>,
    /// Suppresses the duplicate plain-text question chunk `agy acp` emits right after `ask_question`.
    suppress_question_text: bool,
    thought_buf: String,
    text_buf: String,
    turn_text: String,
    snapshots: crate::snapshot::TurnTracker,
}

impl State {
    fn write_log(&mut self, v: &Value) {
        writeln!(self.log, "{v}").ok();
    }

    fn can_prompt_now(&self) -> bool {
        self.session_id.is_some() && (!self.turn_running || self.waiting_bg)
    }

    fn wake_from_bg(&mut self) {
        self.bg_idle_deadline = None;
        if self.waiting_bg {
            self.waiting_bg = false;
            if self.turn_running && self.pending_perms.is_empty() && self.awaiting_question.is_none() {
                status("working");
            }
        }
    }

    fn promote_background_commands(&mut self) {
        let now_utc = crate::probes::format_utc(crate::probes::now());
        for (id, cmd) in &mut self.open_commands {
            if !cmd.backgrounded {
                cmd.backgrounded = true;
                writeln!(self.log, "{}", task_started_json(id, &cmd.description, &cmd.command, &now_utc)).ok();
            }
        }
    }

    fn stop_background_commands(&mut self) {
        let now_utc = crate::probes::format_utc(crate::probes::now());
        for (id, cmd) in self.open_commands.drain(..) {
            if cmd.backgrounded {
                writeln!(self.log, "{}", task_notification_json(&id, "stopped", &now_utc)).ok();
            }
        }
        self.open_other_tools.clear();
        self.waiting_bg = false;
        self.bg_idle_deadline = None;
    }

    fn set_waiting_bg(&mut self) {
        self.bg_idle_deadline = None;
        if !self.turn_running
            || !self.pending_perms.is_empty()
            || self.awaiting_question.is_some()
            || self.open_commands.is_empty()
            || !self.open_other_tools.is_empty()
        {
            return;
        }
        if let Some((message, ids)) = release(&mut self.urgent).or_else(|| release(&mut self.queue)) {
            self.send_user_message(&message, &ids, false);
            return;
        }
        self.waiting_bg = true;
        status("done");
    }

    fn flush_thought(&mut self) {
        let text = std::mem::take(&mut self.thought_buf);
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            self.write_log(&json!({
                "type": "assistant",
                "message": {"content": [{"type": "thinking", "thinking": trimmed}]}
            }));
        }
    }

    fn flush_text(&mut self) {
        let text = std::mem::take(&mut self.text_buf);
        if !text.trim().is_empty() {
            self.write_log(&json!({
                "type": "assistant",
                "message": {"content": [{"type": "text", "text": text}]}
            }));
            print!("\r\n{}\r\n", text.replace('\n', "\r\n"));
            std::io::stdout().flush().ok();
        }
    }

    fn flush_buffers(&mut self) {
        self.flush_thought();
        self.flush_text();
    }

    fn apply_config(&mut self, config_id: &str, value: &str) {
        let Some(sid) = self.session_id.clone() else { return };
        self.acp.request(
            "session/set_config_option",
            json!({"sessionId": sid, "configId": config_id, "value": value}),
        );
    }

    fn apply_saved_options(&mut self) {
        if let Some(m) = self.model.clone() {
            self.apply_config("model", &m);
        }
        if let Some(e) = self.effort.clone() {
            self.apply_config("thought_level", &e);
        }
        if let Some(mode) = self.mode.as_deref() {
            self.apply_config("mode", acp_mode(Some(mode)));
        }
    }

    fn handle_control_request(&mut self, v: &Value) {
        let req = &v["request"];
        match req["subtype"].as_str() {
            Some("set_model") => {
                let model = req["model"].as_str().filter(|m| !m.is_empty() && *m != "default").map(String::from);
                self.model = model.clone();
                if let Some(m) = model {
                    self.apply_config("model", &m);
                }
            }
            Some("apply_flag_settings") => {
                let effort = req["settings"]["effortLevel"].as_str().filter(|e| !e.is_empty()).map(String::from);
                self.effort = effort.clone();
                if let Some(e) = effort {
                    self.apply_config("thought_level", &e);
                }
            }
            Some("set_permission_mode") => {
                self.mode = crate::agent::Agent::Antigravity.normalize_mode(req["mode"].as_str());
                self.apply_config("mode", acp_mode(self.mode.as_deref()));
                if crate::agent::Agent::is_bypass_mode(self.mode.as_deref()) && !self.pending_perms.is_empty() {
                    let pending: Vec<(String, PendingPerm)> = self.pending_perms.drain().collect();
                    for (rid, perm) in pending {
                        let outcome = resolve_permission_outcome(&json!({"behavior": "allow"}), &perm.options);
                        self.acp.reply(perm.acp_id, json!({"outcome": outcome}));
                        self.write_log(&json!({
                            "type": "control_response",
                            "response": {"subtype": "success", "request_id": rid, "response": {"behavior": "allow"}},
                        }));
                    }
                    if self.turn_running {
                        status("working");
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_control_response(&mut self, v: &Value) {
        let r = &v["response"];
        let Some(rid) = r["request_id"].as_str() else { return };
        // Question card answer for Antigravity's `ask_question`: mark answered and send as prompt.
        if self.question_tools.contains(rid) {
            self.write_log(v);
            let was_awaiting = self.awaiting_question.as_deref() == Some(rid);
            if was_awaiting {
                self.awaiting_question = None;
            }
            let text = format_question_answer(&r["response"]);
            let mut msg = json!({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": text}]}});
            stamp(&mut msg);
            if !self.can_prompt_now() && !(self.session_id.is_some() && was_awaiting) {
                self.queue.push(msg);
            } else {
                self.send_user_message(&msg, &[], true);
            }
            return;
        }
        let Some(perm) = self.pending_perms.remove(rid) else { return };
        let resp = &r["response"];
        let outcome = resolve_permission_outcome(resp, &perm.options);
        self.acp.reply(perm.acp_id, json!({"outcome": outcome}));
        self.write_log(v);
        status("working");
    }

    /// Ends the turn's snapshot, if one is open.
    fn log_snapshot(&mut self) {
        if let Some(snap) = self.snapshots.finish() { self.write_log(&snap) }
    }

    fn send_user_message(&mut self, message: &Value, joined: &[String], skip_log: bool) {
        let Some(sid) = self.session_id.clone() else { return };
        let prompt = to_acp_prompt(&message["message"]["content"]);
        if prompt.is_empty() {
            return;
        }
        self.flush_buffers();
        self.awaiting_question = None;
        self.suppress_question_text = false;
        self.waiting_bg = false;
        self.bg_idle_deadline = None;
        if let Some(prev) = self.active_prompt.take() {
            self.superseded_prompts.insert(prev);
        }
        if !joined.is_empty() {
            self.write_log(&sent_line(message, joined));
        }
        if !skip_log {
            self.write_log(message);
            print!("{}", summary(message));
            std::io::stdout().flush().ok();
        }
        self.turn_text.clear();
        self.snapshots.begin();
        let req_id = self.acp.request("session/prompt", json!({"sessionId": sid, "prompt": prompt}));
        self.active_prompt = Some(req_id);
        self.turn_running = true;
        status("working");
    }

    fn handle_submit(&mut self, text: String) {
        let line = to_input_line(&text);
        let mut v = serde_json::from_str::<Value>(&line).unwrap_or(Value::Null);
        if v["type"] == "control_request" {
            if self.session_id.is_some() {
                self.handle_control_request(&v);
            } else {
                self.pending_controls.push(v);
            }
            return;
        }
        if v["type"] == "control_response" {
            self.handle_control_response(&v);
            return;
        }
        if v["type"] == "waddle_queue_drop" {
            // Also drops a message an earlier run never took in (see `Transcript::unsent`).
            if let Some(uuid) = v["uuid"].as_str() {
                drop_queued(&mut self.queue, uuid);
                drop_queued(&mut self.urgent, uuid);
                self.write_log(&json!({"type": "waddle", "event": "dropped", "uuid": uuid}));
            }
            return;
        }
        if v["type"] == "waddle_queue_now" {
            if let Some(uuid) = v["uuid"].as_str()
                && let Some(message) = take_queued(&mut self.queue, uuid)
            {
                if self.session_id.is_none() {
                    self.urgent.push(message);
                } else if !self.pending_perms.is_empty() {
                    self.urgent.push(message);
                    self.handle_interrupt();
                } else {
                    self.send_user_message(&message, &[uuid.to_string()], false);
                }
            }
            return;
        }
        let mut queued_explicit = false;
        if v["type"] == "waddle_queue" {
            v = v["message"].take();
            queued_explicit = true;
        }
        let command = text.trim();
        if !queued_explicit && (command == "/clear" || command == "/new") {
            self.log_snapshot();
            self.write_log(&json!({"type": "waddle", "event": "command", "text": command}));
            print!("\r\n> {command}\r\n");
            std::io::stdout().flush().ok();
            self.start_fresh_session(true);
            return;
        }
        if v["type"] == "user" {
            if !self.can_prompt_now() {
                let uuid = stamp(&mut v);
                self.write_log(&json!({"type": "waddle", "event": "queued", "uuid": uuid, "message": v["message"]}));
                print!("{}", summary(&v).replacen("> ", "(queued) > ", 1));
                std::io::stdout().flush().ok();
                self.queue.push(v);
                return;
            }
            let is_cmd = !queued_explicit && command.starts_with('/');
            if is_cmd {
                self.write_log(&json!({"type": "waddle", "event": "command", "text": command}));
                print!("\r\n> {command}\r\n");
                std::io::stdout().flush().ok();
            } else {
                stamp(&mut v);
            }
            self.send_user_message(&v, &[], is_cmd);
        }
    }

    fn start_fresh_session(&mut self, is_clear: bool) {
        if let Some(old_sid) = self.session_id.take() {
            if self.turn_running {
                self.acp.notify("session/cancel", json!({"sessionId": old_sid}));
                self.turn_running = false;
                self.active_prompt = None;
            }
            self.acp.notify("session/close", json!({"sessionId": old_sid}));
        }
        self.stop_background_commands();
        self.superseded_prompts.clear();
        self.clearing = is_clear;
        self.restarting = !is_clear;
        self.context_used = 0;
        self.seen_tools.clear();
        self.question_tools.clear();
        self.awaiting_question = None;
        self.suppress_question_text = false;
        self.session_req = Some(open_session(&mut self.acp, &self.cwd, &self.args, None));
    }

    fn handle_interrupt(&mut self) {
        if let Some(sid) = self.session_id.clone() {
            self.acp.notify("session/cancel", json!({"sessionId": sid}));
        }
        let cancelled: Vec<(String, PendingPerm)> = self.pending_perms.drain().collect();
        for (rid, perm) in cancelled {
            self.acp.reply(perm.acp_id, json!({"outcome": {"outcome": "cancelled"}}));
            self.write_log(&json!({"type": "control_cancel_request", "request_id": rid}));
        }
    }

    fn handle_acp_line(&mut self, line: &str) {
        let Ok(msg) = serde_json::from_str::<Value>(line) else { return };
        // Server-initiated request: `session/request_permission`.
        if let Some(method) = msg["method"].as_str() {
            if method == "session/request_permission" {
                self.handle_permission_request(&msg);
            } else if method == "session/update" {
                self.handle_session_update(&msg["params"]["update"]);
            }
            return;
        }
        // JSON-RPC response to one of our requests.
        let Some(id) = msg["id"].as_u64() else { return };
        if id == self.init_req {
            if let Some(err) = msg.get("error") {
                let text = err["message"].as_str().unwrap_or("initialize failed");
                self.write_log(&json!({"type": "result", "subtype": "error", "is_error": true, "result": text}));
                return;
            }
            let transcript = store::transcript_path(&self.args.session);
            let resume_id = if self.args.resume { last_session_id(&transcript) } else { None };
            self.session_req = Some(open_session(&mut self.acp, &self.cwd, &self.args, resume_id.as_deref()));
            return;
        }
        if let Some((req_id, was_resume)) = self.session_req
            && id == req_id
        {
            self.session_req = None;
            if let Some(err) = msg.get("error") {
                if was_resume {
                    // Resumed conversation may have been pruned; start a fresh one.
                    self.session_req = Some(open_session(&mut self.acp, &self.cwd, &self.args, None));
                    return;
                }
                let text = err["message"].as_str().unwrap_or("failed to start Antigravity session");
                self.write_log(&json!({"type": "result", "subtype": "error", "is_error": true, "result": text}));
                status("error");
                return;
            }
            let res = &msg["result"];
            let sid = res["sessionId"].as_str().unwrap_or("").to_string();
            self.session_id = Some(sid.clone());
            let config_options = res["configOptions"].clone();
            let current_model = extract_current_model(&config_options, &res["models"]);
            if self.clearing {
                self.clearing = false;
                self.write_log(&json!({"type": "conversation_reset"}));
            } else if self.restarting {
                self.restarting = false;
                self.write_log(&json!({
                    "type": "waddle",
                    "event": "restarted",
                    "session_id": sid,
                    "written_at": crate::probes::format_utc(crate::probes::now()),
                }));
                println!("\r\n── context restarted with MEMORY.md ──\r");
            }
            self.write_log(&json!({
                "type": "system",
                "subtype": "init",
                "agent": "antigravity",
                "session_id": sid,
                "model": current_model,
                "cwd": self.cwd,
                "slash_commands": [],
                "config_options": config_options,
            }));
            self.apply_saved_options();
            let controls = std::mem::take(&mut self.pending_controls);
            for c in controls {
                self.handle_control_request(&c);
            }
            if let Some((message, ids)) = release(&mut self.urgent).or_else(|| release(&mut self.queue)) {
                self.send_user_message(&message, &ids, false);
            } else {
                status("idle");
            }
            return;
        }
        if self.superseded_prompts.remove(&id) {
            return;
        }
        if self.active_prompt == Some(id) {
            self.active_prompt = None;
            self.finish_turn(&msg);
            return;
        }
        // `session/set_config_option` returns either an error or updated `configOptions`.
        if let Some(err) = msg.get("error") {
            let text = err["message"].as_str().unwrap_or("Antigravity refused the change");
            self.write_log(&json!({"type": "control_response", "response": {"subtype": "error", "error": text}}));
            return;
        }
        if let Some(opts) = msg["result"]["configOptions"].as_array()
            && !opts.is_empty()
        {
            let current_model = extract_current_model(&msg["result"]["configOptions"], &Value::Null);
            self.write_log(&json!({
                "type": "system",
                "subtype": "config_options",
                "config_options": msg["result"]["configOptions"],
                "model": current_model,
            }));
        }
    }

    fn handle_permission_request(&mut self, msg: &Value) {
        let params = &msg["params"];
        let acp_id = msg["id"].clone();
        let options = params["options"].as_array().cloned().unwrap_or_default();
        if crate::agent::Agent::is_bypass_mode(self.mode.as_deref()) {
            let outcome = resolve_permission_outcome(&json!({"behavior": "allow"}), &options);
            self.acp.reply(acp_id, json!({"outcome": outcome}));
            return;
        }
        self.bg_idle_deadline = None;
        self.waiting_bg = false;
        self.flush_buffers();
        let tc = &params["toolCall"];
        let name = tc["name"].as_str().or(tc["title"].as_str()).unwrap_or("tool").to_string();
        let input = if !tc["rawInput"].is_null() { tc["rawInput"].clone() } else { tc["args"].clone() };
        let request_id = new_uuid();
        self.pending_perms.insert(request_id.clone(), PendingPerm { acp_id, options: options.clone() });
        self.write_log(&json!({
            "type": "control_request",
            "request_id": request_id,
            "request": {
                "subtype": "can_use_tool",
                "tool_name": name,
                "input": input,
                "acp_options": options,
            }
        }));
        print!("? permission: {name}\r\n");
        std::io::stdout().flush().ok();
        status("blocked:kind=permission");
    }

    fn handle_session_update(&mut self, u: &Value) {
        match u["sessionUpdate"].as_str() {
            Some("agent_thought_chunk") => {
                self.wake_from_bg();
                self.flush_text();
                if let Some(t) = u["content"]["text"].as_str() {
                    self.thought_buf.push_str(t);
                }
            }
            Some("agent_message_chunk") => {
                if self.suppress_question_text {
                    return;
                }
                self.wake_from_bg();
                self.flush_thought();
                if let Some(t) = u["content"]["text"].as_str() {
                    self.text_buf.push_str(t);
                    self.turn_text.push_str(t);
                    self.write_log(&json!({"type": "delta", "text": t}));
                }
            }
            Some("tool_call") | Some("tool_call_update") => self.handle_tool_update(u),
            Some("available_commands_update") => {
                let cmds: Vec<String> = u["availableCommands"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c["name"].as_str().map(String::from))
                    .collect();
                self.write_log(&json!({"type": "system", "subtype": "commands", "slash_commands": cmds}));
            }
            Some("config_option_update") => {
                let opts = &u["configOptions"];
                let current_model = extract_current_model(opts, &Value::Null);
                self.write_log(&json!({
                    "type": "system",
                    "subtype": "config_options",
                    "config_options": opts,
                    "model": current_model,
                }));
            }
            Some("session_info_update") => {
                if let Some(title) = u["title"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
                    self.write_log(&json!({"type": "waddle", "event": "title", "title": title}));
                }
            }
            Some("usage_update") => {
                self.flush_buffers();
                let used = u["used"].as_u64().unwrap_or(0);
                let size = u["size"].as_u64().unwrap_or(0);
                if used > 0 {
                    self.context_used = used;
                }
                if size > 0 {
                    self.context_window = size;
                }
                if size > 0 {
                    self.write_log(&json!({
                        "type": "system",
                        "subtype": "usage",
                        "used": used,
                        "window": size,
                        "written_at": crate::probes::format_utc(crate::probes::now()),
                    }));
                }
                if used > 0 && !self.open_commands.is_empty() {
                    self.promote_background_commands();
                    if self.turn_running
                        && self.pending_perms.is_empty()
                        && self.awaiting_question.is_none()
                        && self.open_other_tools.is_empty()
                    {
                        self.bg_idle_deadline = Some(Instant::now() + BG_IDLE_DEBOUNCE);
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_tool_update(&mut self, u: &Value) {
        let Some(tool_id) = u["toolCallId"].as_str().filter(|s| !s.is_empty()) else { return };
        let name = u["name"].as_str().or(u["title"].as_str()).unwrap_or("tool");
        let input = if !u["rawInput"].is_null() { u["rawInput"].clone() } else { u["args"].clone() };
        let st = u["status"].as_str().unwrap_or("");

        // `ask_question` renders as an interactive Question card instead of a raw tool call.
        if name == "ask_question" {
            self.bg_idle_deadline = None;
            self.waiting_bg = false;
            if st == "pending" && self.question_tools.insert(tool_id.to_string()) {
                self.flush_buffers();
                let converted = convert_ask_question(&input);
                self.write_log(&json!({
                    "type": "control_request",
                    "request_id": tool_id,
                    "request": {
                        "subtype": "can_use_tool",
                        "tool_name": "AskUserQuestion",
                        "input": converted,
                        "acp_prompt": true,
                    }
                }));
                self.awaiting_question = Some(tool_id.to_string());
                self.suppress_question_text = true;
                status("blocked:kind=question");
            }
            return;
        }

        self.wake_from_bg();

        if self.seen_tools.insert(tool_id.to_string()) {
            self.flush_buffers();
            self.write_log(&json!({
                "type": "assistant",
                "written_at": crate::probes::format_utc(crate::probes::now()),
                "message": {"content": [{"type": "tool_use", "id": tool_id, "name": name, "input": input}]}
            }));
            if name == "run_command" {
                self.open_commands.push((tool_id.to_string(), OpenCommand::from_input(&input)));
            } else {
                self.open_other_tools.insert(tool_id.to_string());
            }
            print!("· {name} {}\r\n", crate::chat::tool_summary(name, &input));
            std::io::stdout().flush().ok();
        }

        if matches!(st, "completed" | "failed") {
            self.flush_buffers();
            let is_error = st == "failed";
            let (out, patch) = extract_tool_output(u);
            let mut line = json!({
                "type": "user",
                "message": {"content": [{"type": "tool_result", "tool_use_id": tool_id, "is_error": is_error, "content": out}]}
            });
            if !patch.is_null() {
                line["tool_use_result"] = json!({"structuredPatch": patch});
            }
            self.write_log(&line);
            self.open_other_tools.remove(tool_id);
            if let Some(pos) = self.open_commands.iter().position(|(id, _)| id == tool_id) {
                let (_, cmd) = self.open_commands.remove(pos);
                if cmd.backgrounded {
                    let now_utc = crate::probes::format_utc(crate::probes::now());
                    writeln!(self.log, "{}", task_notification_json(tool_id, st, &now_utc)).ok();
                }
            }
        }
    }

    fn finish_turn(&mut self, msg: &Value) {
        self.flush_buffers();
        self.stop_background_commands();
        self.turn_running = false;
        self.suppress_question_text = false;
        // Any permission requests still open after a turn ends are withdrawn.
        let cancelled: Vec<String> = self.pending_perms.drain().map(|(rid, _)| rid).collect();
        for rid in cancelled {
            self.write_log(&json!({"type": "control_cancel_request", "request_id": rid}));
        }
        let now_utc = crate::probes::format_utc(crate::probes::now());
        if let Some(err) = msg.get("error") {
            let why = err["message"].as_str().unwrap_or("Antigravity error");
            self.write_log(&json!({"type": "result", "subtype": "error", "is_error": true, "result": why, "written_at": now_utc}));
        } else {
            let stop = msg["result"]["stopReason"].as_str().unwrap_or("end_turn");
            if stop == "cancelled" {
                self.write_log(&json!({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": "[Request interrupted by user]"}]}}));
            }
            let mut res = json!({
                "type": "result",
                "subtype": "success",
                "is_error": false,
                "result": self.turn_text.trim(),
                "written_at": now_utc,
            });
            if self.context_window > 0 {
                res["modelUsage"] = json!({"antigravity": {"contextWindow": self.context_window}});
            }
            self.write_log(&res);
        }
        self.log_snapshot();

        if self.saving_memory {
            self.saving_memory = false;
            self.start_fresh_session(false);
            status("done");
            return;
        }
        if self.args.bot
            && self.context_window > 0
            && self.context_used as f64 > self.context_window as f64 * BOT_CONTEXT_LIMIT
        {
            self.saving_memory = true;
            let mut m = json!({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": SAVE_MEMORY}]}});
            stamp(&mut m);
            self.send_user_message(&m, &[], false);
            return;
        }
        if let Some((message, ids)) = release(&mut self.urgent) {
            self.send_user_message(&message, &ids, false);
            return;
        }
        if self.awaiting_question.is_some() {
            status("blocked:kind=question");
            return;
        }
        status("done");
        if let Some((message, ids)) = release(&mut self.queue) {
            self.send_user_message(&message, &ids, false);
        }
    }
}

pub fn run(args: Args) -> ! {
    let transcript = store::transcript_path(&args.session);
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&transcript)
        .unwrap_or_else(|e| fail(&format!("cannot open {}: {e}", transcript.display())));
    let first = store::first_message_path(&args.session);
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")).to_string_lossy().into_owned();

    let (tx, rx) = mpsc::channel();
    let _raw = RawMode::enable();
    print!("\x1b[?2004h");
    spawn_input(tx.clone(), Event::Submit, || Event::Interrupt);

    let mut acp = Acp::start(&args, tx.clone());
    let init_req = acp.request(
        "initialize",
        json!({
            "protocolVersion": 1,
            "clientCapabilities": {},
            "clientInfo": {"name": "waddle", "version": env!("CARGO_PKG_VERSION")},
        }),
    );

    writeln!(
        log,
        "{}",
        json!({
            "type": "waddle",
            "event": "started",
            "agent": "antigravity",
            "queue": true,
            "queue_ops": true,
            "written_at": crate::probes::format_utc(crate::probes::now()),
        })
    )
    .ok();
    status("idle");

    if let Ok(text) = std::fs::read_to_string(&first) {
        let _ = std::fs::remove_file(&first);
        tx.send(Event::Submit(text)).ok();
    }

    let model = args.model.clone();
    let effort = args.effort.clone();
    let mode = crate::agent::Agent::Antigravity.normalize_mode(args.mode.as_deref());
    let snapshots = crate::snapshot::TurnTracker::new(args.task.clone(), std::path::PathBuf::from(&cwd), crate::snapshot::store_dir(&args.session));
    let mut state = State {
        args,
        cwd,
        log,
        acp,
        init_req,
        session_req: None,
        session_id: None,
        restarting: false,
        clearing: false,
        saving_memory: false,
        turn_running: false,
        active_prompt: None,
        superseded_prompts: HashSet::new(),
        waiting_bg: false,
        bg_idle_deadline: None,
        open_commands: vec![],
        open_other_tools: HashSet::new(),
        model,
        effort,
        mode,
        context_used: 0,
        context_window: 0,
        queue: vec![],
        urgent: vec![],
        pending_controls: vec![],
        pending_perms: HashMap::new(),
        seen_tools: HashSet::new(),
        question_tools: HashSet::new(),
        awaiting_question: None,
        suppress_question_text: false,
        thought_buf: String::new(),
        text_buf: String::new(),
        turn_text: String::new(),
        snapshots,
    };

    loop {
        let event = match state.bg_idle_deadline {
            Some(at) => match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                Ok(ev) => ev,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    state.set_waiting_bg();
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            },
            None => match rx.recv() {
                Ok(ev) => ev,
                Err(_) => break,
            },
        };
        match event {
            Event::Submit(text) => state.handle_submit(text),
            Event::Interrupt => state.handle_interrupt(),
            Event::Acp(line) => state.handle_acp_line(&line),
            Event::Exited => {
                state.log_snapshot();
                state.write_log(&json!({"type": "waddle", "event": "exited"}));
                status("idle");
                print!("\x1b[?2004l");
                drop(_raw);
                println!("\r\nagy acp exited\r");
                std::process::exit(state.acp.wait());
            }
        }
    }
    std::process::exit(0)
}

/// Maps a Waddle permission mode to an ACP `mode` config value. Bypass mode runs `agy acp` in
/// `auto` and auto-approves `session/request_permission` in the bridge so it toggles at runtime.
fn acp_mode(mode: Option<&str>) -> &'static str {
    match mode {
        Some("acceptEdits" | "accept-edits") => "accept-edits",
        Some("auto") => "auto",
        Some("plan") => "plan",
        m if crate::agent::Agent::is_bypass_mode(m) => "auto",
        _ => "default",
    }
}

/// Extracts the active model slug from ACP `configOptions` or `models.currentModelId`.
fn extract_current_model(config_options: &Value, models: &Value) -> Option<String> {
    config_options
        .as_array()
        .and_then(|arr| arr.iter().find(|c| c["id"] == "model" || c["category"] == "model"))
        .and_then(|c| c["currentValue"].as_str())
        .or_else(|| models["currentModelId"].as_str())
        .map(String::from)
}

/// Converts Waddle's user message `content` (string or text/image blocks) into ACP prompt blocks.
fn to_acp_prompt(content: &Value) -> Vec<Value> {
    if let Some(text) = content.as_str() {
        return if text.is_empty() { vec![] } else { vec![json!({"type": "text", "text": text})] };
    }
    content
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| match b["type"].as_str()? {
            "text" => {
                let t = b["text"].as_str()?;
                (!t.is_empty()).then(|| json!({"type": "text", "text": t}))
            }
            "image" => {
                let src = &b["source"];
                Some(json!({
                    "type": "image",
                    "mimeType": src["media_type"].as_str()?,
                    "data": src["data"].as_str()?,
                }))
            }
            _ => None,
        })
        .collect()
}

/// Maps a Waddle permission response to an ACP `RequestPermissionOutcome`.
fn resolve_permission_outcome(resp: &Value, options: &[Value]) -> Value {
    if let Some(opt_id) = resp["optionId"].as_str() {
        return json!({"outcome": "selected", "optionId": opt_id});
    }
    let find_kind = |kinds: &[&str]| {
        kinds
            .iter()
            .find_map(|k| options.iter().find(|o| o["kind"] == *k))
            .and_then(|o| o["optionId"].as_str())
    };
    let chosen = if resp["behavior"] == "allow" {
        let always = resp["updatedPermissions"].as_array().is_some_and(|u| !u.is_empty());
        if always { find_kind(&["allow_always", "allow_once"]) } else { find_kind(&["allow_once", "allow_always"]) }
    } else {
        find_kind(&["reject_once", "reject_always"])
    };
    match chosen {
        Some(id) => json!({"outcome": "selected", "optionId": id}),
        None => json!({"outcome": "cancelled"}),
    }
}

/// Converts Antigravity's `ask_question` input (`{questions: [{question, options: [str], is_multi_select}]}`)
/// into Waddle's `Question` format.
fn convert_ask_question(input: &Value) -> Value {
    let questions: Vec<Value> = input["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|q| {
            let options: Vec<Value> = q["options"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|o| {
                    let label = o.as_str().or(o["label"].as_str())?;
                    Some(json!({"label": label, "description": label}))
                })
                .collect();
            json!({
                "header": "",
                "question": q["question"].as_str().unwrap_or(""),
                "multiSelect": q["is_multi_select"] == true,
                "options": options,
            })
        })
        .collect();
    json!({"questions": questions})
}

/// Formats answers from a Waddle Question card into a user message for Antigravity.
fn format_question_answer(resp: &Value) -> String {
    if resp["behavior"] != "allow" {
        return "Skip these questions and proceed with your best judgment.".into();
    }
    let Some(answers) = resp["updatedInput"]["answers"].as_object() else {
        return "Proceed.".into();
    };
    if answers.len() == 1
        && let Some((_, val)) = answers.iter().next()
    {
        return match val {
            Value::Array(a) => a.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>().join(", "),
            Value::String(s) => s.clone(),
            v => v.to_string(),
        };
    }
    answers
        .iter()
        .map(|(q, a)| {
            let val = match a {
                Value::Array(arr) => arr.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>().join(", "),
                Value::String(s) => s.clone(),
                v => v.to_string(),
            };
            format!("{q}: {val}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Extracts a tool update's text output and any `diff` block converted into `structuredPatch` hunks.
fn extract_tool_output(u: &Value) -> (String, Value) {
    let mut parts = Vec::new();
    let mut hunks = Vec::new();
    for item in u["content"].as_array().into_iter().flatten() {
        match item["type"].as_str() {
            Some("content") => {
                if let Some(t) = item["content"]["text"].as_str() {
                    parts.push(t.to_string());
                }
            }
            Some("diff") => {
                let old = item["oldText"].as_str().unwrap_or("");
                let new = item["newText"].as_str().unwrap_or("");
                hunks.extend(unified_hunks(old, new, 3));
            }
            _ => {}
        }
    }
    let out = if !parts.is_empty() {
        parts.join("\n")
    } else {
        match &u["rawOutput"] {
            Value::String(s) => s.clone(),
            Value::Object(map) => map
                .get("output")
                .or_else(|| map.get("error"))
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or_else(|| {
                    if map.is_empty() { String::new() } else { serde_json::to_string_pretty(map).unwrap_or_default() }
                }),
            Value::Null => String::new(),
            other => other.to_string(),
        }
    };
    let patch = if hunks.is_empty() { Value::Null } else { Value::Array(hunks) };
    (out, patch)
}

/// Computes unified diff hunks (`[{oldStart, newStart, lines}]`) between `old` and `new` with
/// `context` unchanged lines around each change.
fn unified_hunks(old: &str, new: &str, context: usize) -> Vec<Value> {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    if a == b {
        return vec![];
    }
    // Strip common prefix and suffix to keep the LCS table small.
    let mut pre = 0;
    while pre < a.len() && pre < b.len() && a[pre] == b[pre] {
        pre += 1;
    }
    let mut suf = 0;
    while suf < a.len() - pre && suf < b.len() - pre && a[a.len() - 1 - suf] == b[b.len() - 1 - suf] {
        suf += 1;
    }
    let ma = &a[pre..a.len() - suf];
    let mb = &b[pre..b.len() - suf];

    // Edit ops across the whole file: (tag: ' ' | '-' | '+', line, old_line_1based, new_line_1based).
    let mut ops: Vec<(char, &str, usize, usize)> = Vec::with_capacity(a.len() + b.len());
    for (i, &line) in a.iter().enumerate().take(pre) {
        ops.push((' ', line, i + 1, i + 1));
    }
    if let Some(mid_ops) = myers_diff(ma, mb, pre) {
        ops.extend(mid_ops);
    } else {
        // Fallback when edit distance exceeds Myers' cap.
        for (i, &l) in ma.iter().enumerate() {
            ops.push(('-', l, pre + i + 1, pre + 1));
        }
        for (j, &l) in mb.iter().enumerate() {
            ops.push(('+', l, pre + ma.len() + 1, pre + j + 1));
        }
    }
    for k in 0..suf {
        ops.push((' ', a[a.len() - suf + k], a.len() - suf + k + 1, b.len() - suf + k + 1));
    }

    // Group changed ops with `context` surrounding lines into hunks.
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for (idx, op) in ops.iter().enumerate() {
        if op.0 == ' ' {
            continue;
        }
        let start = idx.saturating_sub(context);
        let end = (idx + context + 1).min(ops.len());
        match ranges.last_mut() {
            Some((_, prev_end)) if start <= *prev_end => *prev_end = (*prev_end).max(end),
            _ => ranges.push((start, end)),
        }
    }
    ranges
        .into_iter()
        .map(|(start, end)| {
            let slice = &ops[start..end];
            let old_start = slice[0].2;
            let new_start = slice[0].3;
            let lines: Vec<String> = slice.iter().map(|(tag, l, _, _)| format!("{tag}{l}")).collect();
            json!({"oldStart": old_start, "newStart": new_start, "lines": lines})
        })
        .collect()
}

/// Myers' O((m+n)·d) diff between `ma` and `mb` (offset by `pre` common prefix lines).
/// Returns `None` if edit distance exceeds the cap.
fn myers_diff<'a>(ma: &[&'a str], mb: &[&'a str], pre: usize) -> Option<Vec<(char, &'a str, usize, usize)>> {
    const MAX_D: usize = 2048;
    let (m, n) = (ma.len(), mb.len());
    let limit = (m + n).min(MAX_D);
    let offset = limit as isize + 1;
    let mut v = vec![0u32; 2 * limit + 3];
    // Each trace entry stores only the active `k` slice `[-(d-1)..=(d-1)]` from before step `d`.
    let mut trace: Vec<Vec<u32>> = Vec::new();

    let mut found_d = None;
    for d in 0..=limit {
        let di = d as isize;
        let lo = (offset - di) as usize;
        let hi = (offset + di) as usize;
        trace.push(v[lo..=hi].to_vec());

        let mut k = -di;
        while k <= di {
            let idx = (k + offset) as usize;
            let down = k == -di || (k != di && v[idx - 1] < v[idx + 1]);
            let mut x = if down { v[idx + 1] as usize } else { v[idx - 1] as usize + 1 };
            let mut y = (x as isize - k) as usize;
            while x < m && y < n && ma[x] == mb[y] {
                x += 1;
                y += 1;
            }
            v[idx] = x as u32;
            if x >= m && y >= n {
                found_d = Some(d);
                break;
            }
            k += 2;
        }
        if found_d.is_some() {
            break;
        }
    }

    let final_d = found_d?;
    let mut rev: Vec<(char, &'a str, usize, usize)> = Vec::with_capacity(m + n);
    let (mut x, mut y) = (m, n);
    for d in (1..=final_d).rev() {
        let prev = &trace[d];
        let di = d as isize;
        let get = |k: isize| prev[(k + di) as usize] as usize;
        let k = x as isize - y as isize;
        let down = k == -di || (k != di && get(k - 1) < get(k + 1));
        let prev_k = if down { k + 1 } else { k - 1 };
        let prev_x = get(prev_k);
        let prev_y = (prev_x as isize - prev_k) as usize;

        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            rev.push((' ', ma[x], pre + x + 1, pre + y + 1));
        }
        if down {
            y -= 1;
            rev.push(('+', mb[y], pre + x + 1, pre + y + 1));
        } else {
            x -= 1;
            rev.push(('-', ma[x], pre + x + 1, pre + y + 1));
        }
    }
    while x > 0 && y > 0 {
        x -= 1;
        y -= 1;
        rev.push((' ', ma[x], pre + x + 1, pre + y + 1));
    }
    rev.reverse();
    Some(rev)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_unified_diff_hunks_with_context() {
        let old = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n";
        let new = "1\n2\n3\nFOUR\n5\n6\n7\n8\n9\nTEN\n";
        let hunks = unified_hunks(old, new, 1);
        assert_eq!(hunks.len(), 2);
        assert_eq!(hunks[0]["oldStart"], 3);
        assert_eq!(hunks[0]["newStart"], 3);
        assert_eq!(hunks[0]["lines"], json!([" 3", "-4", "+FOUR", " 5"]));
        assert_eq!(hunks[1]["oldStart"], 9);
        assert_eq!(hunks[1]["lines"], json!([" 9", "-10", "+TEN"]));

        // Large file with two small far-apart edits must produce 2 small hunks, not a full replace.
        let old_big: Vec<String> = (1..=1500).map(|i| format!("line {i}")).collect();
        let mut new_big = old_big.clone();
        new_big[10] = "line 11 edited".into();
        new_big[1480] = "line 1481 edited".into();
        let big_hunks = unified_hunks(&old_big.join("\n"), &new_big.join("\n"), 2);
        assert_eq!(big_hunks.len(), 2);
        assert_eq!(big_hunks[0]["oldStart"], 9);
        assert_eq!(big_hunks[1]["oldStart"], 1479);
    }

    #[test]
    fn converts_acp_prompt_and_ask_question() {
        let content = json!([
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AA=="}},
            {"type": "text", "text": "describe"},
        ]);
        assert_eq!(
            to_acp_prompt(&content),
            vec![
                json!({"type": "image", "mimeType": "image/png", "data": "AA=="}),
                json!({"type": "text", "text": "describe"}),
            ]
        );
        let q = convert_ask_question(&json!({"questions": [{"question": "Color?", "options": ["Blue", "Red"], "is_multi_select": false}]}));
        assert_eq!(q["questions"][0]["question"], "Color?");
        assert_eq!(q["questions"][0]["multiSelect"], false);
        assert_eq!(q["questions"][0]["options"][0]["label"], "Blue");
        assert_eq!(format_question_answer(&json!({"behavior": "allow", "updatedInput": {"answers": {"Color?": "Blue"}}})), "Blue");
    }

    #[test]
    fn maps_permission_outcomes_from_acp_options() {
        let opts = vec![
            json!({"optionId": "allow", "kind": "allow_once", "name": "Allow"}),
            json!({"optionId": "always", "kind": "allow_always", "name": "Always"}),
            json!({"optionId": "deny", "kind": "reject_once", "name": "Deny"}),
        ];
        assert_eq!(resolve_permission_outcome(&json!({"behavior": "allow"}), &opts), json!({"outcome": "selected", "optionId": "allow"}));
        assert_eq!(resolve_permission_outcome(&json!({"behavior": "allow", "updatedPermissions": [1]}), &opts), json!({"outcome": "selected", "optionId": "always"}));
        assert_eq!(resolve_permission_outcome(&json!({"behavior": "deny"}), &opts), json!({"outcome": "selected", "optionId": "deny"}));
        assert_eq!(resolve_permission_outcome(&json!({"optionId": "always"}), &opts), json!({"outcome": "selected", "optionId": "always"}));
        assert_eq!(acp_mode(None), "default");
        assert_eq!(acp_mode(Some("accept-edits")), "accept-edits");
        assert_eq!(acp_mode(Some("plan")), "plan");
        assert_eq!(acp_mode(Some("bypass-permissions")), "auto");
        assert_eq!(acp_mode(Some("yolo")), "auto");
    }

    #[test]
    fn serializes_background_task_events_for_carry_and_transcript() {
        let cmd = OpenCommand::from_input(&json!({
            "CommandLine": "ssh box 'sleep 60'\necho done",
            "toolSummary": "Remote backup",
        }));
        assert_eq!(cmd.description, "Remote backup");
        assert_eq!(cmd.command, "ssh box 'sleep 60'\necho done");

        let fallback = OpenCommand::from_input(&json!({"CommandLine": "sleep 10\necho hi"}));
        assert_eq!(fallback.description, "sleep 10");

        let started = task_started_json("call_1", &cmd.description, &cmd.command, "2027-01-02T10:00:00Z");
        assert!(started[..32].contains(r#""type":"system""#), "carry.rs scans the first 32 bytes for type:system");
        let ended = task_notification_json("call_1", "completed", "2027-01-02T10:01:00Z");
        assert!(ended[..32].contains(r#""type":"system""#));
    }
}
