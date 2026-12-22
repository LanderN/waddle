//! `waddle bridge --agent codex`: runs `codex app-server --stdio` over JSON-RPC and translates
//! its events into the same JSONL transcript format `chat.rs` reads.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;

use waddle_protocol::chat::parse_unified_diff;
use serde_json::{Value, json};

use crate::agent::Agent;
use crate::bridge::{
    Args, BOT_CONTEXT_LIMIT, RawMode, SAVE_MEMORY, chat_view_note, drop_queued, extra_dirs, fail, last_session_id,
    new_uuid, path_with_own_exe, release, sent_line, spawn_input, stamp, status, summary,
    system_note_with_bot, take_queued, to_input_line,
};
use crate::store;

const BUILTIN_COMMANDS: [&str; 3] = ["clear", "new", "compact"];

enum Event {
    Server(String),
    Exited,
    Submit(String),
    Interrupt,
}

#[derive(Clone)]
struct ModelInfo {
    id: String,
    name: String,
    efforts: Vec<(String, String)>,
    default_effort: Option<String>,
    is_default: bool,
}

enum PendingRequest {
    CommandApproval {
        server_id: Value,
        amendment: Option<Value>,
    },
    FileChangeApproval {
        server_id: Value,
    },
    PermissionsApproval {
        server_id: Value,
        permissions: Value,
    },
    UserInput {
        server_id: Value,
        /// `(question_text, question_id)` pairs in prompt order.
        questions: Vec<(String, String)>,
    },
}

impl PendingRequest {
    fn server_id(&self) -> &Value {
        match self {
            Self::CommandApproval { server_id, .. }
            | Self::FileChangeApproval { server_id }
            | Self::PermissionsApproval { server_id, .. }
            | Self::UserInput { server_id, .. } => server_id,
        }
    }
}

struct CodexServer {
    child: Child,
    stdin: ChildStdin,
    next_id: u64,
}

impl CodexServer {
    fn start(args: &Args, tx: mpsc::Sender<Event>) -> CodexServer {
        let mut cmd = Command::new("codex");
        cmd.args(["app-server", "--stdio"]);
        cmd.env("WADDLE_SESSION", &args.session);
        if let Some(joined) = path_with_own_exe() {
            cmd.env("PATH", joined);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap_or_else(|e| fail(&format!("cannot start codex app-server: {e}")));
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(Event::Server(line)).is_err() {
                    return;
                }
            }
            tx.send(Event::Exited).ok();
        });
        CodexServer { child, stdin, next_id: 0 }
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

struct State {
    args: Args,
    cwd: String,
    log: std::fs::File,
    server: CodexServer,
    init_req: u64,
    config_req: Option<u64>,
    models_req: Option<u64>,
    skills_req: Option<u64>,
    thread_req: Option<(u64, bool)>,
    turn_req: Option<u64>,
    compact_req: Option<u64>,
    thread_id: Option<String>,
    active_turn_id: Option<String>,
    interrupt_pending: bool,
    clearing: bool,
    restarting: bool,
    saving_memory: bool,
    turn_running: bool,
    model: Option<String>,
    active_model: Option<String>,
    default_model: Option<String>,
    effort: Option<String>,
    active_effort: Option<String>,
    default_effort: Option<String>,
    mode: Option<String>,
    default_approval_policy: Option<Value>,
    default_sandbox: Option<Value>,
    models: Vec<ModelInfo>,
    commands: Vec<String>,
    /// Skill name -> SKILL.md path from `skills/list`, used to emit `UserInput::Skill`.
    skills: HashMap<String, String>,
    context_used: u64,
    context_window: u64,
    queue: Vec<Value>,
    urgent: Vec<Value>,
    pending_controls: Vec<Value>,
    /// `turn/steer` requests in flight; logged as `user` on success, or moved to `urgent` on race error.
    pending_steers: HashMap<u64, Value>,
    pending_requests: HashMap<String, PendingRequest>,
    /// Tool ids already emitted as `assistant/tool_use`.
    seen_tools: HashSet<String>,
    /// Cached file changes per `fileChange` item id (for approval cards and completion).
    file_changes: HashMap<String, Vec<Value>>,
    /// Tool ids emitted on `item/started` for each `fileChange` item id, so completion never orphans any.
    started_file_tools: HashMap<String, Vec<(String, String)>>,
    /// Reasoning text accumulated from deltas, keyed by item id.
    reasoning_bufs: HashMap<String, String>,
    /// Prevents `contextCompaction` + `thread/compacted` from emitting two dividers for one compaction.
    compacted_in_turn: bool,
    turn_text: String,
    snapshots: crate::snapshot::TurnTracker,
}

impl State {
    fn write_log(&mut self, v: &Value) {
        writeln!(self.log, "{v}").ok();
    }

    fn open_thread(&mut self, resume_id: Option<&str>) {
        let note = chat_view_note(system_note_with_bot(&self.args));
        let mut params = json!({
            "cwd": self.cwd,
            "developerInstructions": note,
        });
        if let Some(m) = &self.model {
            params["model"] = m.clone().into();
        }
        apply_thread_mode(&mut params, self.mode.as_deref());
        let (req, is_resume) = match resume_id {
            Some(id) => {
                params["threadId"] = id.into();
                params["excludeTurns"] = true.into();
                (self.server.request("thread/resume", params), true)
            }
            None => (self.server.request("thread/start", params), false),
        };
        self.thread_req = Some((req, is_resume));
    }

    fn current_model_id(&self) -> Option<&str> {
        self.model.as_deref().or(self.active_model.as_deref()).or(self.default_model.as_deref())
    }

    fn default_effort_for_current_model(&self) -> Option<&str> {
        let model_default = self
            .current_model_id()
            .and_then(|id| self.models.iter().find(|m| m.id == id))
            .and_then(|m| m.default_effort.as_deref());
        self.default_effort.as_deref().or(model_default).or(self.active_effort.as_deref())
    }

    fn current_effort_id(&self) -> Option<&str> {
        self.effort.as_deref().or_else(|| self.default_effort_for_current_model())
    }

    fn emit_config_options(&mut self) {
        if self.models.is_empty() {
            return;
        }
        let opts = build_config_options(&self.models, self.current_model_id(), self.current_effort_id(), self.mode.as_deref());
        self.write_log(&json!({
            "type": "system",
            "subtype": "config_options",
            "config_options": opts,
            "model": self.current_model_id(),
        }));
    }

    fn handle_control_request(&mut self, v: &Value) {
        let req = &v["request"];
        match req["subtype"].as_str() {
            Some("set_model") => {
                self.model = req["model"].as_str().filter(|m| !m.is_empty() && *m != "default").map(String::from);
                // Reset effort when the newly picked model does not support the current override.
                if let Some(cur_effort) = self.effort.as_deref()
                    && let Some(model_id) = self.current_model_id()
                    && let Some(info) = self.models.iter().find(|m| m.id == model_id)
                    && !info.efforts.is_empty()
                    && !info.efforts.iter().any(|(e, _)| e == cur_effort)
                {
                    self.effort = None;
                }
                self.emit_config_options();
            }
            Some("apply_flag_settings") => {
                self.effort = req["settings"]["effortLevel"].as_str().filter(|e| !e.is_empty()).map(String::from);
                self.emit_config_options();
            }
            Some("set_permission_mode") => {
                self.mode = Agent::Codex.normalize_mode(req["mode"].as_str());
                if Agent::is_bypass_mode(self.mode.as_deref()) {
                    self.approve_pending_requests();
                }
                self.emit_config_options();
            }
            _ => {}
        }
    }

    fn approve_pending_requests(&mut self) {
        let ids: Vec<String> = self
            .pending_requests
            .iter()
            .filter(|(_, req)| !matches!(req, PendingRequest::UserInput { .. }))
            .map(|(id, _)| id.clone())
            .collect();
        if ids.is_empty() {
            return;
        }
        for rid in ids {
            let Some(pending) = self.pending_requests.remove(&rid) else { continue };
            match pending {
                PendingRequest::CommandApproval { server_id, .. }
                | PendingRequest::FileChangeApproval { server_id } => {
                    self.server.reply(server_id, json!({"decision": "accept"}));
                }
                PendingRequest::PermissionsApproval { server_id, permissions } => {
                    self.server.reply(server_id, json!({"permissions": permissions, "scope": "turn"}));
                }
                PendingRequest::UserInput { .. } => unreachable!(),
            }
            self.write_log(&json!({
                "type": "control_response",
                "response": {"subtype": "success", "request_id": rid, "response": {"behavior": "allow"}},
            }));
        }
        if self.pending_requests.is_empty() && self.turn_running {
            status("working");
        }
    }

    fn handle_control_response(&mut self, v: &Value) {
        let r = &v["response"];
        let Some(rid) = r["request_id"].as_str() else { return };
        let Some(pending) = self.pending_requests.remove(rid) else { return };
        let resp = &r["response"];
        match pending {
            PendingRequest::CommandApproval { server_id, amendment } => {
                let decision = command_approval_decision(resp, amendment.as_ref());
                self.server.reply(server_id, json!({"decision": decision}));
            }
            PendingRequest::FileChangeApproval { server_id } => {
                let decision = file_change_approval_decision(resp);
                self.server.reply(server_id, json!({"decision": decision}));
            }
            PendingRequest::PermissionsApproval { server_id, permissions } => {
                let reply = permissions_approval_response(resp, &permissions);
                self.server.reply(server_id, reply);
            }
            PendingRequest::UserInput { server_id, questions } => {
                let reply = format_user_input_response(resp, &questions);
                self.server.reply(server_id, reply);
            }
        }
        self.write_log(v);
        if self.pending_requests.is_empty() && self.turn_running {
            status("working");
        }
    }

    /// Ends the turn's snapshot, if one is open.
    fn log_snapshot(&mut self) {
        if let Some(snap) = self.snapshots.finish() { self.write_log(&snap) }
    }

    fn send_user_message(&mut self, message: &Value, joined: &[String], skip_log: bool) {
        let Some(tid) = self.thread_id.clone() else { return };
        let input = to_codex_input(&message["message"]["content"], &self.skills);
        if input.is_empty() {
            return;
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
        self.reasoning_bufs.clear();
        self.seen_tools.clear();
        self.file_changes.clear();
        self.started_file_tools.clear();
        self.compacted_in_turn = false;
        self.interrupt_pending = false;
        let mut params = json!({
            "threadId": tid,
            "input": input,
        });
        if let Some(m) = self.model.as_deref().or(self.default_model.as_deref()) {
            params["model"] = m.into();
        }
        if let Some(e) = self.effort.as_deref().or_else(|| self.default_effort_for_current_model()) {
            params["effort"] = e.into();
        }
        let extra_roots = extra_dirs(self.args.task.as_deref());
        apply_turn_mode(
            &mut params,
            self.mode.as_deref(),
            &extra_roots,
            self.default_approval_policy.as_ref(),
            self.default_sandbox.as_ref(),
        );
        self.snapshots.begin();
        let req_id = self.server.request("turn/start", params);
        self.turn_req = Some(req_id);
        self.turn_running = true;
        status("working");
    }

    fn steer_or_send(&mut self, message: Value, joined: &[String]) {
        if self.thread_id.is_none() {
            self.urgent.push(message);
            return;
        }
        if !self.turn_running {
            self.send_user_message(&message, joined, false);
            return;
        }
        let Some(tid) = self.thread_id.clone() else { return };
        let Some(turn_id) = self.active_turn_id.clone() else {
            self.urgent.push(message);
            return;
        };
        let input = to_codex_input(&message["message"]["content"], &self.skills);
        if input.is_empty() {
            return;
        }
        // Show as Pending until `turn/steer` succeeds; if it races with turn completion we fall
        // back to `urgent` / `send_user_message` without duplicating the `user` transcript entry.
        self.write_log(&sent_line(&message, joined));
        let req_id = self.server.request(
            "turn/steer",
            json!({"threadId": tid, "expectedTurnId": turn_id, "input": input}),
        );
        self.pending_steers.insert(req_id, message);
    }

    fn handle_submit(&mut self, text: String) {
        let line = to_input_line(&text);
        let mut v = serde_json::from_str::<Value>(&line).unwrap_or(Value::Null);
        if v["type"] == "control_request" {
            if self.thread_id.is_some() {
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
                self.steer_or_send(message, &[uuid.to_string()]);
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
            self.start_fresh_thread(true);
            return;
        }
        if !queued_explicit && command == "/compact" {
            self.write_log(&json!({"type": "waddle", "event": "command", "text": command}));
            print!("\r\n> {command}\r\n");
            std::io::stdout().flush().ok();
            self.compacted_in_turn = false;
            if let Some(tid) = self.thread_id.clone() {
                self.compact_req = Some(self.server.request("thread/compact/start", json!({"threadId": tid})));
            }
            return;
        }
        if v["type"] == "user" {
            if queued_explicit && (self.thread_id.is_none() || self.turn_running) {
                let uuid = stamp(&mut v);
                self.write_log(&json!({"type": "waddle", "event": "queued", "uuid": uuid, "message": v["message"]}));
                print!("{}", summary(&v).replacen("> ", "(queued) > ", 1));
                std::io::stdout().flush().ok();
                self.queue.push(v);
                return;
            }
            if self.thread_id.is_none() {
                let uuid = stamp(&mut v);
                self.write_log(&json!({"type": "waddle", "event": "queued", "uuid": uuid, "message": v["message"]}));
                print!("{}", summary(&v).replacen("> ", "(queued) > ", 1));
                std::io::stdout().flush().ok();
                self.queue.push(v);
                return;
            }
            if self.turn_running {
                stamp(&mut v);
                self.steer_or_send(v, &[]);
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

    fn start_fresh_thread(&mut self, is_clear: bool) {
        if let Some(old_tid) = self.thread_id.take() {
            if let Some(turn_id) = self.active_turn_id.take() {
                self.server.request("turn/interrupt", json!({"threadId": old_tid, "turnId": turn_id}));
            }
            self.turn_running = false;
            self.turn_req = None;
            self.server.request("thread/unsubscribe", json!({"threadId": old_tid}));
        }
        self.cancel_all_pending();
        self.pending_steers.clear();
        self.clearing = is_clear;
        self.restarting = !is_clear;
        self.interrupt_pending = false;
        self.compacted_in_turn = false;
        self.turn_text.clear();
        self.context_used = 0;
        self.seen_tools.clear();
        self.file_changes.clear();
        self.started_file_tools.clear();
        self.reasoning_bufs.clear();
        self.open_thread(None);
    }

    fn cancel_all_pending(&mut self) {
        let cancelled: Vec<(String, PendingRequest)> = self.pending_requests.drain().collect();
        for (rid, req) in cancelled {
            match req {
                PendingRequest::CommandApproval { server_id, .. }
                | PendingRequest::FileChangeApproval { server_id } => {
                    self.server.reply(server_id, json!({"decision": "cancel"}));
                }
                PendingRequest::PermissionsApproval { server_id, .. } => {
                    self.server.reply(server_id, json!({"permissions": {}, "scope": "turn"}));
                }
                PendingRequest::UserInput { server_id, .. } => {
                    self.server.reply(server_id, json!({"answers": {}}));
                }
            }
            self.write_log(&json!({"type": "control_cancel_request", "request_id": rid}));
        }
    }

    fn handle_interrupt(&mut self) {
        if let (Some(tid), Some(turn_id)) = (self.thread_id.clone(), self.active_turn_id.clone()) {
            self.interrupt_pending = false;
            self.server.request("turn/interrupt", json!({"threadId": tid, "turnId": turn_id}));
        } else if self.turn_running {
            // Turn id not received yet; send `turn/interrupt` as soon as it arrives.
            self.interrupt_pending = true;
        }
        self.cancel_all_pending();
    }

    fn flush_deferred_interrupt(&mut self) {
        if self.interrupt_pending
            && let (Some(tid), Some(turn_id)) = (self.thread_id.clone(), self.active_turn_id.clone())
        {
            self.interrupt_pending = false;
            self.server.request("turn/interrupt", json!({"threadId": tid, "turnId": turn_id}));
        }
    }

    fn handle_server_line(&mut self, line: &str) {
        let Ok(msg) = serde_json::from_str::<Value>(line) else { return };
        if let Some(method) = msg["method"].as_str() {
            if msg.get("id").is_some() {
                self.handle_server_request(method, &msg);
            } else {
                self.handle_notification(method, &msg["params"]);
            }
            return;
        }
        let Some(id) = msg["id"].as_u64() else { return };
        if id == self.init_req {
            if let Some(err) = msg.get("error") {
                let text = err["message"].as_str().unwrap_or("initialize failed");
                self.write_log(&json!({"type": "result", "subtype": "error", "is_error": true, "result": text}));
                status("error");
                return;
            }
            self.server.notify("initialized", json!({}));
            let transcript = store::transcript_path(&self.args.session);
            let resume_id = if self.args.resume { last_session_id(&transcript) } else { None };
            self.open_thread(resume_id.as_deref());
            return;
        }
        if self.config_req == Some(id) {
            self.config_req = None;
            let cfg = &msg["result"]["config"];
            if cfg.is_object() {
                if self.default_model.is_none() {
                    self.default_model = cfg["model"].as_str().map(String::from);
                }
                if self.default_effort.is_none() {
                    self.default_effort = cfg["model_reasoning_effort"].as_str().map(String::from);
                }
                if self.default_approval_policy.is_none() && !cfg["approval_policy"].is_null() {
                    self.default_approval_policy = Some(cfg["approval_policy"].clone());
                }
                if self.default_sandbox.is_none()
                    && let Some(mode) = cfg["sandbox_mode"].as_str()
                {
                    self.default_sandbox = sandbox_mode_to_policy(mode);
                }
            }
            return;
        }
        if self.models_req == Some(id) {
            self.models_req = None;
            if let Some(data) = msg["result"]["data"].as_array() {
                self.models = parse_models(data);
                if self.default_model.is_none() {
                    self.default_model = self
                        .models
                        .iter()
                        .find(|m| m.is_default)
                        .or_else(|| self.models.first())
                        .map(|m| m.id.clone());
                }
                self.emit_config_options();
            }
            return;
        }
        if self.skills_req == Some(id) {
            self.skills_req = None;
            if let Some(data) = msg["result"]["data"].as_array() {
                let (commands, skills) = parse_skill_commands(data);
                self.commands = commands;
                self.skills = skills;
                self.write_log(&json!({"type": "system", "subtype": "commands", "slash_commands": self.commands}));
            }
            return;
        }
        if self.compact_req == Some(id) {
            self.compact_req = None;
            if let Some(err) = msg.get("error") {
                let text = err["message"].as_str().unwrap_or("Codex compaction failed");
                self.write_log(&json!({"type": "control_response", "response": {"subtype": "error", "error": text}}));
            }
            return;
        }
        if let Some((req_id, was_resume)) = self.thread_req
            && id == req_id
        {
            self.thread_req = None;
            if let Some(err) = msg.get("error") {
                if was_resume {
                    self.open_thread(None);
                    return;
                }
                let text = err["message"].as_str().unwrap_or("failed to start Codex thread");
                self.write_log(&json!({"type": "result", "subtype": "error", "is_error": true, "result": text}));
                status("error");
                return;
            }
            let res = &msg["result"];
            let tid = res["thread"]["id"].as_str().unwrap_or("").to_string();
            self.thread_id = Some(tid.clone());
            self.active_model = res["model"].as_str().map(String::from);
            self.active_effort = res["reasoningEffort"].as_str().map(String::from);
            if self.model.is_none() && self.default_model.is_none() {
                self.default_model = self.active_model.clone();
            }
            if self.effort.is_none() && self.default_effort.is_none() {
                self.default_effort = self.active_effort.clone();
            }
            if self.mode.is_none() {
                if self.default_approval_policy.is_none() && !res["approvalPolicy"].is_null() {
                    self.default_approval_policy = Some(res["approvalPolicy"].clone());
                }
                if self.default_sandbox.is_none() && !res["sandbox"].is_null() {
                    self.default_sandbox = Some(res["sandbox"].clone());
                }
            }
            if self.clearing {
                self.clearing = false;
                self.write_log(&json!({"type": "conversation_reset"}));
            } else if self.restarting {
                self.restarting = false;
                self.write_log(&json!({
                    "type": "waddle",
                    "event": "restarted",
                    "session_id": tid,
                    "written_at": crate::probes::format_utc(crate::probes::now()),
                }));
                println!("\r\n── context restarted with MEMORY.md ──\r");
            }
            let config_options = if self.models.is_empty() {
                Value::Null
            } else {
                build_config_options(&self.models, self.current_model_id(), self.current_effort_id(), self.mode.as_deref())
            };
            self.write_log(&json!({
                "type": "system",
                "subtype": "init",
                "agent": "codex",
                "session_id": tid,
                "model": self.current_model_id(),
                "cwd": self.cwd,
                "slash_commands": self.commands,
                "config_options": config_options,
            }));
            if (self.default_approval_policy.is_none() || self.default_sandbox.is_none()) && self.config_req.is_none() {
                self.config_req = Some(self.server.request("config/read", json!({"includeLayers": false})));
            }
            if self.models.is_empty() && self.models_req.is_none() {
                self.models_req = Some(self.server.request("model/list", json!({"limit": 50})));
            }
            if self.skills_req.is_none() {
                self.skills_req = Some(self.server.request("skills/list", json!({"cwds": [self.cwd]})));
            }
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
        if self.turn_req == Some(id) {
            self.turn_req = None;
            if let Some(err) = msg.get("error") {
                self.turn_running = false;
                self.active_turn_id = None;
                self.interrupt_pending = false;
                self.saving_memory = false;
                let why = err["message"].as_str().unwrap_or("Codex failed to start turn");
                self.write_log(&json!({
                    "type": "result",
                    "subtype": "error",
                    "is_error": true,
                    "result": why,
                    "written_at": crate::probes::format_utc(crate::probes::now()),
                }));
                self.log_snapshot();
                status("error");
            } else if let Some(turn_id) = msg["result"]["turn"]["id"].as_str() {
                self.active_turn_id = Some(turn_id.to_string());
                self.flush_deferred_interrupt();
            }
            return;
        }
        if let Some(steered) = self.pending_steers.remove(&id) {
            if msg.get("error").is_some() {
                // Turn finished just before steer arrived: send it as the next turn.
                if self.turn_running {
                    self.urgent.push(steered);
                } else {
                    self.send_user_message(&steered, &[], false);
                }
            } else {
                self.write_log(&steered);
                print!("{}", summary(&steered));
                std::io::stdout().flush().ok();
            }
        }
    }

    fn reject_stale_server_request(&mut self, method: &str, server_id: Value) {
        match method {
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                self.server.reply(server_id, json!({"decision": "cancel"}));
            }
            "item/permissions/requestApproval" => {
                self.server.reply(server_id, json!({"permissions": {}, "scope": "turn"}));
            }
            "item/tool/requestUserInput" => {
                self.server.reply(server_id, json!({"answers": {}}));
            }
            _ => {
                self.server.send_json(&json!({
                    "jsonrpc": "2.0",
                    "id": server_id,
                    "error": {"code": -32601, "message": format!("stale server request: {method}")},
                }));
            }
        }
    }

    fn handle_server_request(&mut self, method: &str, msg: &Value) {
        let server_id = msg["id"].clone();
        let params = &msg["params"];
        if let Some(tid) = params["threadId"].as_str()
            && self.thread_id.as_deref() != Some(tid)
        {
            self.reject_stale_server_request(method, server_id);
            return;
        }
        if Agent::is_bypass_mode(self.mode.as_deref()) {
            match method {
                "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                    self.server.reply(server_id, json!({"decision": "accept"}));
                    return;
                }
                "item/permissions/requestApproval" => {
                    self.server.reply(server_id, json!({"permissions": params["permissions"], "scope": "turn"}));
                    return;
                }
                _ => {}
            }
        }
        match method {
            "item/commandExecution/requestApproval" => {
                let raw_cmd = params["command"].as_str().unwrap_or("");
                let cmd = clean_command(raw_cmd);
                let mut input = json!({"command": cmd});
                if let Some(cwd) = params["cwd"].as_str() {
                    input["cwd"] = cwd.into();
                }
                if let Some(reason) = params["reason"].as_str() {
                    input["reason"] = reason.into();
                }
                let amendment = params.get("proposedExecpolicyAmendment").filter(|v| !v.is_null()).cloned();
                let mut options = vec![json!({"optionId": "accept", "kind": "allow_once", "name": "Yes"})];
                if amendment.is_some() {
                    options.push(json!({"optionId": "amend", "kind": "allow_always", "name": "Yes, always allow similar"}));
                } else {
                    options.push(json!({"optionId": "acceptForSession", "kind": "allow_always", "name": "Yes, for this session"}));
                }
                options.push(json!({"optionId": "decline", "kind": "reject_once", "name": "No"}));
                let request_id = new_uuid();
                self.pending_requests.insert(
                    request_id.clone(),
                    PendingRequest::CommandApproval { server_id, amendment },
                );
                self.write_log(&json!({
                    "type": "control_request",
                    "request_id": request_id,
                    "request": {
                        "subtype": "can_use_tool",
                        "tool_name": "Bash",
                        "input": input,
                        "acp_options": options,
                    }
                }));
                print!("? permission: Bash {cmd}\r\n");
                std::io::stdout().flush().ok();
                status("blocked:kind=permission");
            }
            "item/fileChange/requestApproval" => {
                let item_id = params["itemId"].as_str().unwrap_or("");
                let mut input = json!({});
                if let Some(changes) = self.file_changes.get(item_id) {
                    if let Some(first) = changes.first()
                        && let Some(path) = first["path"].as_str()
                    {
                        input["file_path"] = path.into();
                    }
                    if changes.len() > 1 {
                        let paths: Vec<&str> = changes.iter().filter_map(|c| c["path"].as_str()).collect();
                        input["files"] = paths.into();
                    }
                    let combined_diff: String = changes
                        .iter()
                        .filter_map(|c| c["diff"].as_str())
                        .filter(|d| !d.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n");
                    if !combined_diff.is_empty() {
                        input["diff"] = combined_diff.into();
                    }
                }
                if let Some(reason) = params["reason"].as_str() {
                    input["reason"] = reason.into();
                }
                if let Some(root) = params["grantRoot"].as_str() {
                    input["grant_root"] = root.into();
                }
                let options = vec![
                    json!({"optionId": "accept", "kind": "allow_once", "name": "Yes"}),
                    json!({"optionId": "acceptForSession", "kind": "allow_always", "name": "Yes, for this session"}),
                    json!({"optionId": "decline", "kind": "reject_once", "name": "No"}),
                ];
                let request_id = new_uuid();
                self.pending_requests.insert(
                    request_id.clone(),
                    PendingRequest::FileChangeApproval { server_id },
                );
                self.write_log(&json!({
                    "type": "control_request",
                    "request_id": request_id,
                    "request": {
                        "subtype": "can_use_tool",
                        "tool_name": "apply_patch",
                        "input": input,
                        "acp_options": options,
                    }
                }));
                print!("? permission: apply_patch\r\n");
                std::io::stdout().flush().ok();
                status("blocked:kind=permission");
            }
            "item/permissions/requestApproval" => {
                let permissions = params["permissions"].clone();
                let mut input = json!({"permissions": permissions});
                if let Some(reason) = params["reason"].as_str() {
                    input["reason"] = reason.into();
                }
                if let Some(cwd) = params["cwd"].as_str() {
                    input["cwd"] = cwd.into();
                }
                let options = vec![
                    json!({"optionId": "turn", "kind": "allow_once", "name": "Allow for turn"}),
                    json!({"optionId": "session", "kind": "allow_always", "name": "Allow for session"}),
                    json!({"optionId": "deny", "kind": "reject_once", "name": "Deny"}),
                ];
                let request_id = new_uuid();
                self.pending_requests.insert(
                    request_id.clone(),
                    PendingRequest::PermissionsApproval { server_id, permissions },
                );
                self.write_log(&json!({
                    "type": "control_request",
                    "request_id": request_id,
                    "request": {
                        "subtype": "can_use_tool",
                        "tool_name": "Permissions",
                        "input": input,
                        "acp_options": options,
                    }
                }));
                print!("? permission: Permissions\r\n");
                std::io::stdout().flush().ok();
                status("blocked:kind=permission");
            }
            "item/tool/requestUserInput" => {
                let (converted, questions) = convert_user_input_questions(&params["questions"]);
                let request_id = new_uuid();
                self.pending_requests.insert(
                    request_id.clone(),
                    PendingRequest::UserInput { server_id, questions },
                );
                self.write_log(&json!({
                    "type": "control_request",
                    "request_id": request_id,
                    "request": {
                        "subtype": "can_use_tool",
                        "tool_name": "AskUserQuestion",
                        "input": converted,
                        "acp_prompt": false,
                    }
                }));
                print!("? question\r\n");
                std::io::stdout().flush().ok();
                status("blocked:kind=question");
            }
            _ => {
                self.server.send_json(&json!({
                    "jsonrpc": "2.0",
                    "id": server_id,
                    "error": {"code": -32601, "message": format!("unsupported server request: {method}")},
                }));
            }
        }
    }

    fn handle_notification(&mut self, method: &str, params: &Value) {
        if let Some(tid) = params["threadId"].as_str()
            && self.thread_id.as_deref() != Some(tid)
        {
            return;
        }
        match method {
            "turn/started" => {
                if let Some(id) = params["turn"]["id"].as_str() {
                    self.active_turn_id = Some(id.to_string());
                }
                self.snapshots.begin();
                self.compacted_in_turn = false;
                self.turn_running = true;
                status("working");
                self.flush_deferred_interrupt();
            }
            "turn/completed" => self.finish_turn(&params["turn"]),
            "item/agentMessage/delta" => {
                if let Some(delta) = params["delta"].as_str()
                    && !delta.is_empty()
                {
                    self.turn_text.push_str(delta);
                    self.write_log(&json!({"type": "delta", "text": delta}));
                }
            }
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                if let (Some(item_id), Some(delta)) = (params["itemId"].as_str(), params["delta"].as_str()) {
                    self.reasoning_bufs.entry(item_id.to_string()).or_default().push_str(delta);
                }
            }
            "item/fileChange/patchUpdated" => {
                if let (Some(item_id), Some(changes)) = (params["itemId"].as_str(), params["changes"].as_array()) {
                    self.file_changes.insert(item_id.to_string(), changes.clone());
                }
            }
            "item/started" => self.handle_item_started(&params["item"]),
            "item/completed" => self.handle_item_completed(&params["item"]),
            "turn/plan/updated" => {
                let steps: Vec<Value> = params["plan"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|s| {
                        let title = s["step"].as_str()?.trim();
                        if title.is_empty() { return None }
                        let status = match s["status"].as_str() {
                            Some("completed") => "done",
                            Some("inProgress") => "in_progress",
                            _ => "pending",
                        };
                        Some(json!({"title": title, "status": status}))
                    })
                    .collect();
                if !steps.is_empty() {
                    self.write_log(&json!({"type": "system", "subtype": "todos", "steps": steps}));
                }
            }
            "thread/tokenUsage/updated" => {
                let tu = &params["tokenUsage"];
                let used = tu["last"]["inputTokens"]
                    .as_u64()
                    .filter(|&n| n > 0)
                    .or_else(|| tu["last"]["totalTokens"].as_u64())
                    .unwrap_or(0);
                let window = tu["modelContextWindow"].as_u64().unwrap_or(0);
                if used > 0 {
                    self.context_used = used;
                }
                if window > 0 {
                    self.context_window = window;
                }
                if self.context_window > 0 {
                    self.write_log(&json!({
                        "type": "system",
                        "subtype": "usage",
                        "used": self.context_used,
                        "window": self.context_window,
                        "written_at": crate::probes::format_utc(crate::probes::now()),
                    }));
                }
            }
            "thread/name/updated" => {
                if let Some(name) = params["threadName"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    self.write_log(&json!({"type": "waddle", "event": "title", "title": name}));
                }
            }
            "thread/compacted" if !self.compacted_in_turn => {
                self.compacted_in_turn = true;
                self.write_log(&json!({
                    "type": "system",
                    "subtype": "compact_boundary",
                    "compact_metadata": {"trigger": "auto"},
                }));
            }
            "serverRequest/resolved" => {
                let resolved_id = &params["requestId"];
                let matched: Vec<String> = self
                    .pending_requests
                    .iter()
                    .filter(|(_, req)| req.server_id() == resolved_id)
                    .map(|(rid, _)| rid.clone())
                    .collect();
                for rid in matched {
                    self.pending_requests.remove(&rid);
                    self.write_log(&json!({"type": "control_cancel_request", "request_id": rid}));
                }
                if self.pending_requests.is_empty() && self.turn_running {
                    status("working");
                }
            }
            "error" => {
                if params["willRetry"] == true {
                    self.write_log(&json!({"type": "system", "subtype": "api_retry"}));
                } else if !self.turn_running {
                    let msg = params["error"]["message"].as_str().unwrap_or("Codex error");
                    self.write_log(&json!({
                        "type": "result",
                        "subtype": "error",
                        "is_error": true,
                        "result": msg,
                        "written_at": crate::probes::format_utc(crate::probes::now()),
                    }));
                }
            }
            _ => {}
        }
    }

    fn emit_tool_use(&mut self, id: &str, name: &str, input: Value) {
        if !self.seen_tools.insert(id.to_string()) {
            return;
        }
        self.write_log(&json!({
            "type": "assistant",
            "message": {"content": [{"type": "tool_use", "id": id, "name": name, "input": input}]}
        }));
        print!("· {name} {}\r\n", crate::chat::tool_summary(name, &input));
        std::io::stdout().flush().ok();
    }

    fn emit_tool_result(&mut self, id: &str, content: String, is_error: bool, patch: Value) {
        let mut line = json!({
            "type": "user",
            "message": {"content": [{"type": "tool_result", "tool_use_id": id, "is_error": is_error, "content": content}]}
        });
        if !patch.is_null() {
            line["tool_use_result"] = json!({"structuredPatch": patch});
        }
        self.write_log(&line);
    }

    fn handle_item_started(&mut self, item: &Value) {
        let Some(id) = item["id"].as_str().filter(|s| !s.is_empty()) else { return };
        match item["type"].as_str() {
            Some("commandExecution") => {
                let cmd = clean_command(item["command"].as_str().unwrap_or(""));
                self.emit_tool_use(id, "Bash", json!({"command": cmd}));
            }
            Some("fileChange") => {
                if let Some(changes) = item["changes"].as_array().filter(|a| !a.is_empty()) {
                    self.file_changes.insert(id.to_string(), changes.clone());
                    let mut started = Vec::with_capacity(changes.len());
                    for (idx, change) in changes.iter().enumerate() {
                        let tool_id = format!("{id}:{idx}");
                        let path = change["path"].as_str().unwrap_or("").to_string();
                        self.emit_tool_use(&tool_id, "apply_patch", json!({"file_path": path}));
                        started.push((tool_id, path));
                    }
                    self.started_file_tools.insert(id.to_string(), started);
                }
            }
            Some("mcpToolCall") => {
                let server = item["server"].as_str().unwrap_or("mcp");
                let tool = item["tool"].as_str().unwrap_or("tool");
                let name = format!("mcp__{server}__{tool}");
                self.emit_tool_use(id, &name, item["arguments"].clone());
            }
            Some("webSearch") => {
                let query = item["query"].as_str().unwrap_or("");
                self.emit_tool_use(id, "WebSearch", json!({"query": query}));
            }
            Some("imageView") => {
                let path = item["path"].as_str().unwrap_or("");
                self.emit_tool_use(id, "Read", json!({"file_path": path}));
            }
            Some("collabAgentToolCall") => {
                let tool = item["tool"].as_str().unwrap_or("agent");
                let prompt = item["prompt"].as_str().unwrap_or("");
                self.emit_tool_use(id, "invoke_subagent", json!({"Role": tool, "Prompt": prompt}));
            }
            Some("dynamicToolCall") => {
                let tool = item["tool"].as_str().unwrap_or("tool");
                self.emit_tool_use(id, tool, item["arguments"].clone());
            }
            _ => {}
        }
    }

    fn handle_item_completed(&mut self, item: &Value) {
        let Some(id) = item["id"].as_str().filter(|s| !s.is_empty()) else { return };
        match item["type"].as_str() {
            Some("agentMessage") => {
                let text = item["text"].as_str().unwrap_or("");
                if !text.trim().is_empty() {
                    if self.turn_text.is_empty() {
                        self.turn_text = text.to_string();
                    }
                    self.write_log(&json!({
                        "type": "assistant",
                        "message": {"content": [{"type": "text", "text": text}]}
                    }));
                    print!("\r\n{}\r\n", text.replace('\n', "\r\n"));
                    std::io::stdout().flush().ok();
                }
            }
            Some("plan") => {
                let text = item["text"].as_str().unwrap_or("");
                if !text.trim().is_empty() {
                    self.write_log(&json!({
                        "type": "assistant",
                        "message": {"content": [{"type": "text", "text": text}]}
                    }));
                    print!("\r\n{}\r\n", text.replace('\n', "\r\n"));
                    std::io::stdout().flush().ok();
                }
            }
            Some("reasoning") => {
                let buffered = self.reasoning_bufs.remove(id).unwrap_or_default();
                let join = |arr: Option<&Vec<Value>>| -> String {
                    arr.into_iter()
                        .flatten()
                        .filter_map(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n\n")
                };
                let text = {
                    let s = join(item["summary"].as_array());
                    if !s.is_empty() {
                        s
                    } else {
                        let c = join(item["content"].as_array());
                        if !c.is_empty() { c } else { buffered.trim().to_string() }
                    }
                };
                if !text.is_empty() {
                    self.write_log(&json!({
                        "type": "assistant",
                        "message": {"content": [{"type": "thinking", "thinking": text}]}
                    }));
                }
            }
            Some("commandExecution") => {
                let cmd = clean_command(item["command"].as_str().unwrap_or(""));
                self.emit_tool_use(id, "Bash", json!({"command": cmd}));
                let st = item["status"].as_str().unwrap_or("");
                let exit_code = item["exitCode"].as_i64();
                let is_error = matches!(st, "failed" | "declined") || exit_code.is_some_and(|c| c != 0);
                let mut out = item["aggregatedOutput"].as_str().unwrap_or("").to_string();
                if out.is_empty()
                    && let Some(code) = exit_code
                    && code != 0
                {
                    out = format!("exit code {code}");
                }
                self.emit_tool_result(id, out, is_error, Value::Null);
            }
            Some("fileChange") => {
                let changes = item["changes"]
                    .as_array()
                    .filter(|a| !a.is_empty())
                    .cloned()
                    .or_else(|| self.file_changes.remove(id))
                    .unwrap_or_default();
                self.file_changes.remove(id);
                let started = self.started_file_tools.remove(id).unwrap_or_default();
                let is_error = matches!(item["status"].as_str(), Some("failed" | "declined"));
                let mut completed_ids = HashSet::new();
                for (idx, change) in changes.iter().enumerate() {
                    let tool_id = format!("{id}:{idx}");
                    let path = change["path"].as_str().unwrap_or("");
                    self.emit_tool_use(&tool_id, "apply_patch", json!({"file_path": path}));
                    let diff = change["diff"].as_str().unwrap_or("");
                    let hunks = parse_unified_diff(diff);
                    let patch = if hunks.is_empty() { Value::Null } else { Value::Array(hunks) };
                    let out = if is_error {
                        format!("Patch failed for {path}")
                    } else if patch.is_null() {
                        diff.to_string()
                    } else {
                        String::new()
                    };
                    self.emit_tool_result(&tool_id, out, is_error, patch);
                    completed_ids.insert(tool_id);
                }
                // Close any started file tool ids absent from the completion payload.
                for (tool_id, path) in started {
                    if !completed_ids.contains(&tool_id) {
                        let out = if is_error { format!("Patch failed for {path}") } else { String::new() };
                        self.emit_tool_result(&tool_id, out, is_error, Value::Null);
                    }
                }
            }
            Some("mcpToolCall") => {
                let server = item["server"].as_str().unwrap_or("mcp");
                let tool = item["tool"].as_str().unwrap_or("tool");
                let name = format!("mcp__{server}__{tool}");
                self.emit_tool_use(id, &name, item["arguments"].clone());
                let is_error = item["status"] == "failed" || !item["error"].is_null();
                let out = extract_mcp_output(item);
                self.emit_tool_result(id, out, is_error, Value::Null);
            }
            Some("webSearch") => {
                let query = item["query"].as_str().unwrap_or("");
                self.emit_tool_use(id, "WebSearch", json!({"query": query}));
                let out = item["results"]
                    .as_array()
                    .map(|arr| serde_json::to_string_pretty(arr).unwrap_or_default())
                    .unwrap_or_default();
                self.emit_tool_result(id, out, false, Value::Null);
            }
            Some("imageView") => {
                let path = item["path"].as_str().unwrap_or("");
                self.emit_tool_use(id, "Read", json!({"file_path": path}));
                self.emit_tool_result(id, String::new(), false, Value::Null);
            }
            Some("collabAgentToolCall") => {
                let tool = item["tool"].as_str().unwrap_or("agent");
                let prompt = item["prompt"].as_str().unwrap_or("");
                self.emit_tool_use(id, "invoke_subagent", json!({"Role": tool, "Prompt": prompt}));
                let is_error = item["status"] == "failed";
                let out = item["agentsStates"]
                    .as_object()
                    .map(|m| {
                        m.iter()
                            .map(|(k, v)| {
                                let st = v["status"].as_str().unwrap_or("unknown");
                                match v["message"].as_str() {
                                    Some(msg) if !msg.is_empty() => format!("{k} ({st}): {msg}"),
                                    _ => format!("{k}: {st}"),
                                }
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();
                self.emit_tool_result(id, out, is_error, Value::Null);
            }
            Some("dynamicToolCall") => {
                let tool = item["tool"].as_str().unwrap_or("tool");
                self.emit_tool_use(id, tool, item["arguments"].clone());
                let is_error = item["status"] == "failed" || item["success"] == false;
                let out = item["contentItems"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                self.emit_tool_result(id, out, is_error, Value::Null);
            }
            Some("contextCompaction") if !self.compacted_in_turn => {
                self.compacted_in_turn = true;
                self.write_log(&json!({
                    "type": "system",
                    "subtype": "compact_boundary",
                    "compact_metadata": {"trigger": "auto"},
                }));
            }
            _ => {}
        }
    }

    fn finish_turn(&mut self, turn: &Value) {
        self.turn_running = false;
        self.active_turn_id = None;
        self.turn_req = None;
        self.interrupt_pending = false;
        // Any approval or question requests still open after a turn ends are withdrawn.
        let stale: Vec<String> = self.pending_requests.drain().map(|(rid, _)| rid).collect();
        for rid in stale {
            self.write_log(&json!({"type": "control_cancel_request", "request_id": rid}));
        }
        let now_utc = crate::probes::format_utc(crate::probes::now());
        match turn["status"].as_str() {
            Some("failed") => {
                let why = turn["error"]["message"].as_str().unwrap_or("Codex turn failed");
                self.write_log(&json!({
                    "type": "result",
                    "subtype": "error",
                    "is_error": true,
                    "result": why,
                    "written_at": now_utc,
                }));
            }
            Some("interrupted") => {
                self.write_log(&json!({
                    "type": "user",
                    "message": {"role": "user", "content": [{"type": "text", "text": "[Request interrupted by user]"}]}
                }));
                let mut res = json!({
                    "type": "result",
                    "subtype": "success",
                    "is_error": false,
                    "result": self.turn_text.trim(),
                    "written_at": now_utc,
                });
                if self.context_window > 0 {
                    res["modelUsage"] = json!({"codex": {"contextWindow": self.context_window}});
                }
                self.write_log(&res);
            }
            _ => {
                let mut res = json!({
                    "type": "result",
                    "subtype": "success",
                    "is_error": false,
                    "result": self.turn_text.trim(),
                    "written_at": now_utc,
                });
                if self.context_window > 0 {
                    res["modelUsage"] = json!({"codex": {"contextWindow": self.context_window}});
                }
                self.write_log(&res);
            }
        }
        self.log_snapshot();

        if self.saving_memory {
            self.saving_memory = false;
            self.start_fresh_thread(false);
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

    let mut server = CodexServer::start(&args, tx.clone());
    let init_req = server.request(
        "initialize",
        json!({
            "clientInfo": {"name": "waddle", "version": env!("CARGO_PKG_VERSION")},
            "capabilities": {"experimentalApi": true},
        }),
    );

    writeln!(
        log,
        "{}",
        json!({
            "type": "waddle",
            "event": "started",
            "agent": "codex",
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
    let mode = Agent::Codex.normalize_mode(args.mode.as_deref());
    let snapshots = crate::snapshot::TurnTracker::new(args.task.clone(), std::path::PathBuf::from(&cwd), crate::snapshot::store_dir(&args.session));
    let mut state = State {
        args,
        cwd,
        log,
        server,
        init_req,
        config_req: None,
        models_req: None,
        skills_req: None,
        thread_req: None,
        turn_req: None,
        compact_req: None,
        thread_id: None,
        active_turn_id: None,
        interrupt_pending: false,
        clearing: false,
        restarting: false,
        saving_memory: false,
        turn_running: false,
        model,
        active_model: None,
        default_model: None,
        effort,
        active_effort: None,
        default_effort: None,
        mode,
        default_approval_policy: None,
        default_sandbox: None,
        models: vec![],
        commands: BUILTIN_COMMANDS.iter().map(|s| (*s).to_string()).collect(),
        skills: HashMap::new(),
        context_used: 0,
        context_window: 0,
        queue: vec![],
        urgent: vec![],
        pending_controls: vec![],
        pending_steers: HashMap::new(),
        pending_requests: HashMap::new(),
        seen_tools: HashSet::new(),
        file_changes: HashMap::new(),
        started_file_tools: HashMap::new(),
        reasoning_bufs: HashMap::new(),
        compacted_in_turn: false,
        turn_text: String::new(),
        snapshots,
    };

    for event in rx {
        match event {
            Event::Submit(text) => state.handle_submit(text),
            Event::Interrupt => state.handle_interrupt(),
            Event::Server(line) => state.handle_server_line(&line),
            Event::Exited => {
                state.log_snapshot();
                state.write_log(&json!({"type": "waddle", "event": "exited"}));
                status("idle");
                print!("\x1b[?2004l");
                drop(_raw);
                println!("\r\ncodex app-server exited\r");
                std::process::exit(state.server.wait());
            }
        }
    }
    std::process::exit(0)
}

fn sandbox_mode_to_policy(mode: &str) -> Option<Value> {
    match mode {
        "read-only" => Some(json!({"type": "readOnly", "networkAccess": false})),
        "workspace-write" => Some(json!({
            "type": "workspaceWrite",
            "writableRoots": [],
            "networkAccess": false,
            "excludeTmpdirEnvVar": false,
            "excludeSlashTmp": false,
        })),
        "danger-full-access" => Some(json!({"type": "dangerFullAccess"})),
        _ => None,
    }
}

/// Applies Waddle's permission mode to `thread/start` or `thread/resume` params.
/// `None` leaves both fields unset so Codex inherits `~/.codex/config.toml`.
fn apply_thread_mode(params: &mut Value, mode: Option<&str>) {
    match mode {
        Some("on-request") => {
            params["approvalPolicy"] = "on-request".into();
            params["sandbox"] = "workspace-write".into();
        }
        Some("auto") => {
            params["approvalPolicy"] = "never".into();
            params["sandbox"] = "workspace-write".into();
        }
        Some("read-only") => {
            params["approvalPolicy"] = "on-request".into();
            params["sandbox"] = "read-only".into();
        }
        Some("full-access") => {
            params["approvalPolicy"] = "never".into();
            params["sandbox"] = "danger-full-access".into();
        }
        _ => {}
    }
}

/// Merges `extra_roots` into a `workspaceWrite` sandbox policy's `writableRoots`.
fn with_writable_roots(mut policy: Value, extra_roots: &[PathBuf]) -> Value {
    if policy["type"] == "workspaceWrite"
        && !extra_roots.is_empty()
        && let Some(arr) = policy["writableRoots"].as_array_mut()
    {
        for root in extra_roots {
            let s = root.to_string_lossy().into_owned();
            if !arr.iter().any(|v| v.as_str() == Some(&s)) {
                arr.push(s.into());
            }
        }
    }
    policy
}

/// Applies Waddle's permission mode to `turn/start` params (`sandboxPolicy` object shape).
/// In `Default` mode (`None`), restores the captured config/thread defaults and still attaches
/// task worktree `writableRoots` when the default sandbox is `workspaceWrite`.
fn apply_turn_mode(
    params: &mut Value,
    mode: Option<&str>,
    writable_roots: &[PathBuf],
    default_approval: Option<&Value>,
    default_sandbox: Option<&Value>,
) {
    let roots: Vec<String> = writable_roots.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    match mode {
        Some("on-request") => {
            params["approvalPolicy"] = "on-request".into();
            params["sandboxPolicy"] = json!({
                "type": "workspaceWrite",
                "writableRoots": roots,
                "networkAccess": false,
                "excludeTmpdirEnvVar": false,
                "excludeSlashTmp": false,
            });
        }
        Some("auto") => {
            params["approvalPolicy"] = "never".into();
            params["sandboxPolicy"] = json!({
                "type": "workspaceWrite",
                "writableRoots": roots,
                "networkAccess": false,
                "excludeTmpdirEnvVar": false,
                "excludeSlashTmp": false,
            });
        }
        Some("read-only") => {
            params["approvalPolicy"] = "on-request".into();
            params["sandboxPolicy"] = json!({"type": "readOnly", "networkAccess": false});
        }
        Some("full-access") => {
            params["approvalPolicy"] = "never".into();
            params["sandboxPolicy"] = json!({"type": "dangerFullAccess"});
        }
        _ => {
            if let Some(p) = default_approval {
                params["approvalPolicy"] = p.clone();
            }
            if let Some(s) = default_sandbox {
                params["sandboxPolicy"] = with_writable_roots(s.clone(), writable_roots);
            }
        }
    }
}

/// Expands a leading `/<skill>` command into a Codex `UserInput::Skill` plus any remaining text.
fn expand_skill_text(text: &str, skills: &HashMap<String, String>) -> Vec<Value> {
    let trimmed = text.trim();
    if let Some(rest) = trimmed.strip_prefix('/') {
        let (name, tail) = rest
            .split_once(char::is_whitespace)
            .map(|(n, t)| (n, t.trim()))
            .unwrap_or((rest, ""));
        if let Some(path) = skills.get(name) {
            let mut out = vec![json!({"type": "skill", "name": name, "path": path})];
            if !tail.is_empty() {
                out.push(json!({"type": "text", "text": tail, "text_elements": []}));
            }
            return out;
        }
    }
    if text.is_empty() {
        vec![]
    } else {
        vec![json!({"type": "text", "text": text, "text_elements": []})]
    }
}

/// Converts Waddle's user message `content` (string or text/image blocks) into Codex `UserInput` items.
fn to_codex_input(content: &Value, skills: &HashMap<String, String>) -> Vec<Value> {
    if let Some(text) = content.as_str() {
        return expand_skill_text(text, skills);
    }
    let mut out = Vec::new();
    for b in content.as_array().into_iter().flatten() {
        match b["type"].as_str() {
            Some("text") => {
                if let Some(t) = b["text"].as_str() {
                    out.extend(expand_skill_text(t, skills));
                }
            }
            Some("image") => {
                let src = &b["source"];
                if let (Some(mime), Some(data)) = (src["media_type"].as_str(), src["data"].as_str()) {
                    out.push(json!({"type": "image", "url": format!("data:{mime};base64,{data}")}));
                }
            }
            _ => {}
        }
    }
    out
}

/// Strips Codex's `/usr/bin/bash -lc '...'` wrapper when it wraps a plain single-quoted command.
fn clean_command(cmd: &str) -> String {
    let trimmed = cmd.trim();
    for prefix in [
        "/usr/bin/bash -lc ",
        "/bin/bash -lc ",
        "bash -lc ",
        "/usr/bin/zsh -lc ",
        "/bin/zsh -lc ",
        "/bin/sh -lc ",
        "/bin/sh -c ",
    ] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            if let Some(inner) = rest.strip_prefix('\'').and_then(|s| s.strip_suffix('\''))
                && !inner.contains('\'')
            {
                return inner.to_string();
            }
            return rest.to_string();
        }
    }
    trimmed.to_string()
}

fn effort_label(effort: &str) -> String {
    match effort {
        "none" => "None".into(),
        "minimal" => "Minimal".into(),
        "low" => "Low".into(),
        "medium" => "Medium".into(),
        "high" => "High".into(),
        "xhigh" => "Extra high".into(),
        "max" => "Max".into(),
        other => other.chars().take(1).flat_map(char::to_uppercase).chain(other.chars().skip(1)).collect(),
    }
}

fn parse_models(data: &[Value]) -> Vec<ModelInfo> {
    data.iter()
        .filter(|m| m["hidden"] != true)
        .filter_map(|m| {
            let id = m["model"].as_str().or(m["id"].as_str())?.to_string();
            let name = m["displayName"].as_str().filter(|s| !s.is_empty()).unwrap_or(&id).to_string();
            let efforts = m["supportedReasoningEfforts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|e| {
                    let val = e["reasoningEffort"].as_str()?;
                    Some((val.to_string(), effort_label(val)))
                })
                .collect();
            let default_effort = m["defaultReasoningEffort"].as_str().map(String::from);
            let is_default = m["isDefault"] == true;
            Some(ModelInfo { id, name, efforts, default_effort, is_default })
        })
        .collect()
}

fn parse_skill_commands(data: &[Value]) -> (Vec<String>, HashMap<String, String>) {
    let mut commands: Vec<String> = BUILTIN_COMMANDS.iter().map(|s| (*s).to_string()).collect();
    let mut skills = HashMap::new();
    for entry in data {
        for skill in entry["skills"].as_array().into_iter().flatten() {
            if skill["enabled"] == false {
                continue;
            }
            if let Some(name) = skill["name"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                if !commands.iter().any(|existing| existing == name) {
                    commands.push(name.to_string());
                }
                if let Some(path) = skill["path"].as_str().filter(|p| !p.is_empty()) {
                    skills.entry(name.to_string()).or_insert_with(|| path.to_string());
                }
            }
        }
    }
    (commands, skills)
}

fn build_config_options(models: &[ModelInfo], current_model: Option<&str>, current_effort: Option<&str>, current_mode: Option<&str>) -> Value {
    let model_opts: Vec<Value> = models
        .iter()
        .map(|m| json!({"value": m.id, "name": m.name}))
        .collect();
    let active_model_info = current_model
        .and_then(|id| models.iter().find(|m| m.id == id))
        .or_else(|| models.first());
    let effort_opts: Vec<Value> = active_model_info
        .map(|m| m.efforts.iter().map(|(v, n)| json!({"value": v, "name": n})).collect())
        .unwrap_or_default();
    let effective_effort = current_effort.or_else(|| active_model_info.and_then(|m| m.default_effort.as_deref()));
    let mode_opts: Vec<Value> = Agent::Codex
        .modes()
        .iter()
        .map(|(v, l)| json!({"value": v.unwrap_or("default"), "name": l}))
        .collect();
    let mut list = vec![json!({
        "id": "model",
        "currentValue": current_model.unwrap_or(""),
        "options": model_opts,
    })];
    if !effort_opts.is_empty() {
        list.push(json!({
            "id": "thought_level",
            "currentValue": effective_effort.unwrap_or(""),
            "options": effort_opts,
        }));
    }
    list.push(json!({
        "id": "mode",
        "currentValue": current_mode.unwrap_or("default"),
        "options": mode_opts,
    }));
    Value::Array(list)
}

fn command_approval_decision(resp: &Value, amendment: Option<&Value>) -> Value {
    match resp["optionId"].as_str() {
        Some("accept") => json!("accept"),
        Some("acceptForSession") => json!("acceptForSession"),
        Some("amend") => match amendment {
            Some(a) => json!({"acceptWithExecpolicyAmendment": {"execpolicy_amendment": a}}),
            None => json!("acceptForSession"),
        },
        Some("decline") => json!("decline"),
        _ => {
            if resp["behavior"] == "allow" {
                let always = resp["updatedPermissions"].as_array().is_some_and(|u| !u.is_empty());
                if always {
                    match amendment {
                        Some(a) => json!({"acceptWithExecpolicyAmendment": {"execpolicy_amendment": a}}),
                        None => json!("acceptForSession"),
                    }
                } else {
                    json!("accept")
                }
            } else {
                json!("decline")
            }
        }
    }
}

fn file_change_approval_decision(resp: &Value) -> Value {
    match resp["optionId"].as_str() {
        Some("accept") => json!("accept"),
        Some("acceptForSession") => json!("acceptForSession"),
        Some("decline") => json!("decline"),
        _ => {
            if resp["behavior"] == "allow" {
                let always = resp["updatedPermissions"].as_array().is_some_and(|u| !u.is_empty());
                if always { json!("acceptForSession") } else { json!("accept") }
            } else {
                json!("decline")
            }
        }
    }
}

fn permissions_approval_response(resp: &Value, requested: &Value) -> Value {
    match resp["optionId"].as_str() {
        Some("session") => json!({"permissions": requested, "scope": "session"}),
        Some("turn") => json!({"permissions": requested, "scope": "turn"}),
        Some("deny") => json!({"permissions": {}, "scope": "turn"}),
        _ if resp["behavior"] == "allow" => json!({"permissions": requested, "scope": "turn"}),
        _ => json!({"permissions": {}, "scope": "turn"}),
    }
}

/// Converts Codex's `item/tool/requestUserInput` questions into Waddle's `AskUserQuestion` format,
/// returning `(converted_input, [(question_text, question_id)])`.
fn convert_user_input_questions(raw: &Value) -> (Value, Vec<(String, String)>) {
    let mut mapping = Vec::new();
    let questions: Vec<Value> = raw
        .as_array()
        .into_iter()
        .flatten()
        .map(|q| {
            let id = q["id"].as_str().unwrap_or("").to_string();
            let question = q["question"].as_str().unwrap_or("").to_string();
            mapping.push((question.clone(), id));
            let options: Vec<Value> = q["options"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|o| {
                    let label = o["label"].as_str()?;
                    let desc = o["description"].as_str().unwrap_or(label);
                    Some(json!({"label": label, "description": desc}))
                })
                .collect();
            json!({
                "header": q["header"].as_str().unwrap_or(""),
                "question": question,
                "multiSelect": false,
                "options": options,
            })
        })
        .collect();
    (json!({"questions": questions}), mapping)
}

/// Maps Waddle's Question card response back to Codex's `ToolRequestUserInputResponse`.
fn format_user_input_response(resp: &Value, questions: &[(String, String)]) -> Value {
    let mut out = serde_json::Map::new();
    if resp["behavior"] == "allow"
        && let Some(answers) = resp["updatedInput"]["answers"].as_object()
    {
        for (q_text, q_id) in questions {
            let Some(val) = answers.get(q_text) else { continue };
            let list: Vec<String> = match val {
                Value::Array(arr) => arr.iter().filter_map(|v| v.as_str().map(String::from)).collect(),
                Value::String(s) => vec![s.clone()],
                other => vec![other.to_string()],
            };
            out.insert(q_id.clone(), json!({"answers": list}));
        }
    }
    json!({"answers": out})
}

fn extract_mcp_output(item: &Value) -> String {
    if let Some(msg) = item["error"]["message"].as_str() {
        return msg.to_string();
    }
    let parts: Vec<String> = item["result"]["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["text"].as_str().map(String::from))
        .collect();
    if !parts.is_empty() {
        return parts.join("\n");
    }
    if !item["result"]["structuredContent"].is_null() {
        return serde_json::to_string_pretty(&item["result"]["structuredContent"]).unwrap_or_default();
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_user_content_images_and_skills_to_codex_input() {
        let mut skills = HashMap::new();
        skills.insert("review".into(), "/skills/review/SKILL.md".into());
        let content = json!([
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AA=="}},
            {"type": "text", "text": "describe"},
        ]);
        assert_eq!(
            to_codex_input(&content, &skills),
            vec![
                json!({"type": "image", "url": "data:image/png;base64,AA=="}),
                json!({"type": "text", "text": "describe", "text_elements": []}),
            ]
        );
        assert_eq!(
            to_codex_input(&json!("hello"), &skills),
            vec![json!({"type": "text", "text": "hello", "text_elements": []})]
        );
        assert_eq!(
            to_codex_input(&json!("/review check auth.rs"), &skills),
            vec![
                json!({"type": "skill", "name": "review", "path": "/skills/review/SKILL.md"}),
                json!({"type": "text", "text": "check auth.rs", "text_elements": []}),
            ]
        );
        assert_eq!(
            to_codex_input(&json!("/review"), &skills),
            vec![json!({"type": "skill", "name": "review", "path": "/skills/review/SKILL.md"})]
        );
    }

    #[test]
    fn parses_unified_diff_into_structured_hunks() {
        let diff = "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -3,3 +3,4 @@ fn foo()\n line3\n-old\n+new1\n+new2\n line5\n@@ -20,2 +21,2 @@\n-a\n+b\n";
        let hunks = parse_unified_diff(diff);
        assert_eq!(hunks.len(), 2);
        assert_eq!(hunks[0]["oldStart"], 3);
        assert_eq!(hunks[0]["newStart"], 3);
        assert_eq!(hunks[0]["lines"], json!([" line3", "-old", "+new1", "+new2", " line5"]));
        assert_eq!(hunks[1]["oldStart"], 20);
        assert_eq!(hunks[1]["newStart"], 21);
        assert_eq!(hunks[1]["lines"], json!(["-a", "+b"]));
    }

    #[test]
    fn strips_bash_lc_wrapper_from_commands() {
        assert_eq!(clean_command("/usr/bin/bash -lc 'cargo test'"), "cargo test");
        assert_eq!(clean_command("/bin/bash -lc 'echo hi'"), "echo hi");
        assert_eq!(clean_command("cargo build"), "cargo build");
    }

    #[test]
    fn maps_questions_and_answers_for_request_user_input() {
        let raw = json!([{
            "id": "q1",
            "header": "Database",
            "question": "Which DB?",
            "isOther": true,
            "isSecret": false,
            "options": [{"label": "Postgres", "description": "Primary SQL"}]
        }]);
        let (converted, map) = convert_user_input_questions(&raw);
        assert_eq!(converted["questions"][0]["header"], "Database");
        assert_eq!(converted["questions"][0]["options"][0]["description"], "Primary SQL");
        let resp = format_user_input_response(
            &json!({"behavior": "allow", "updatedInput": {"answers": {"Which DB?": "Postgres"}}}),
            &map,
        );
        assert_eq!(resp, json!({"answers": {"q1": {"answers": ["Postgres"]}}}));
    }

    #[test]
    fn maps_approval_decisions_and_modes_including_default_reset() {
        let amendment = json!(["cargo", "test"]);
        assert_eq!(command_approval_decision(&json!({"optionId": "accept"}), Some(&amendment)), json!("accept"));
        assert_eq!(
            command_approval_decision(&json!({"optionId": "amend"}), Some(&amendment)),
            json!({"acceptWithExecpolicyAmendment": {"execpolicy_amendment": ["cargo", "test"]}})
        );
        assert_eq!(command_approval_decision(&json!({"behavior": "deny"}), None), json!("decline"));
        assert_eq!(file_change_approval_decision(&json!({"optionId": "acceptForSession"})), json!("acceptForSession"));

        let mut thread_p = json!({});
        apply_thread_mode(&mut thread_p, Some("auto"));
        assert_eq!(thread_p["approvalPolicy"], "never");
        assert_eq!(thread_p["sandbox"], "workspace-write");

        let mut turn_p = json!({});
        apply_turn_mode(&mut turn_p, Some("read-only"), &[], None, None);
        assert_eq!(turn_p["approvalPolicy"], "on-request");
        assert_eq!(turn_p["sandboxPolicy"]["type"], "readOnly");

        let mut auto_p = json!({});
        apply_turn_mode(&mut auto_p, Some("auto"), &[PathBuf::from("/tmp/wt")], None, None);
        assert_eq!(auto_p["sandboxPolicy"]["writableRoots"], json!(["/tmp/wt"]));

        let mut full_thread = json!({});
        apply_thread_mode(&mut full_thread, Some("full-access"));
        assert_eq!(full_thread["approvalPolicy"], "never");
        assert_eq!(full_thread["sandbox"], "danger-full-access");
        let mut full_turn = json!({});
        apply_turn_mode(&mut full_turn, Some("full-access"), &[], None, None);
        assert_eq!(full_turn["approvalPolicy"], "never");
        assert_eq!(full_turn["sandboxPolicy"]["type"], "dangerFullAccess");

        // Switching back to Default restores captured defaults and merges task writableRoots.
        let default_approval = json!("on-request");
        let default_sandbox = sandbox_mode_to_policy("workspace-write").unwrap();
        let mut def_p = json!({});
        apply_turn_mode(
            &mut def_p,
            None,
            &[PathBuf::from("/tmp/wt")],
            Some(&default_approval),
            Some(&default_sandbox),
        );
        assert_eq!(def_p["approvalPolicy"], "on-request");
        assert_eq!(def_p["sandboxPolicy"]["type"], "workspaceWrite");
        assert_eq!(def_p["sandboxPolicy"]["writableRoots"], json!(["/tmp/wt"]));
    }

    #[test]
    fn builds_config_options_from_model_list() {
        let raw = vec![json!({
            "id": "gpt-6-luna",
            "model": "gpt-6-luna",
            "displayName": "GPT-6-Luna",
            "hidden": false,
            "isDefault": true,
            "defaultReasoningEffort": "medium",
            "supportedReasoningEfforts": [
                {"reasoningEffort": "low", "description": "Fast"},
                {"reasoningEffort": "high", "description": "Deep"}
            ]
        })];
        let models = parse_models(&raw);
        let opts = build_config_options(&models, Some("gpt-6-luna"), None, Some("auto"));
        assert_eq!(opts[0]["id"], "model");
        assert_eq!(opts[0]["options"][0]["name"], "GPT-6-Luna");
        assert_eq!(opts[1]["id"], "thought_level");
        assert_eq!(opts[1]["currentValue"], "medium");
        assert_eq!(opts[2]["id"], "mode");
        assert_eq!(opts[2]["currentValue"], "auto");
    }
}
