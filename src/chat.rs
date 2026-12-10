//! A session's transcript (the JSONL its bridge writes) read into chat items.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;

use base64::Engine;
use gpui_kit::{Image, ImageFormat};
use serde_json::Value;

use crate::paseo;

pub enum Item {
    User { text: String, images: Vec<Arc<Image>> },
    Assistant { text: String },
    Thinking { text: String },
    Tool(Tool),
    /// A permission request; an AskUserQuestion request is a `Question` instead.
    Permission { request_id: String, tool: String, input: Value, suggestions: Value, answer: Answer },
    /// AskUserQuestion's questions; `answers` is what the owner sent, by question text.
    Question { request_id: String, input: Value, answer: Answer, answers: Value },
    /// A bot's claude restarted with a fresh context.
    Restarted,
    /// A turn that ended in an error or was interrupted.
    Notice(String),
    /// A message Paddock itself sent, such as a bot's request to save its memory.
    Info(String),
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
    pub name: String,
    pub input: Value,
    pub result: Option<String>,
    pub is_error: bool,
    pub images: Vec<Arc<Image>>,
    /// A subagent's own messages, for an Agent/Task call.
    pub children: Vec<Item>,
}

/// The block claude is still writing.
#[derive(Default)]
pub struct Partial {
    pub kind: PartialKind,
    pub text: String,
}

#[derive(Default, PartialEq)]
pub enum PartialKind {
    #[default]
    Text,
    Thinking,
    /// A tool call; `text` is its input JSON so far.
    Tool(String),
}

#[derive(Default)]
pub struct Transcript {
    path: PathBuf,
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
    /// The first earlier item the last `poll` changed (answered, withdrawn, given a result).
    pub touched: Option<usize>,
    /// A Paseo agent's turn is running (an hc session's state comes from its terminal instead).
    pub running: bool,
    /// The last Paseo timeline row applied; `None` until the history page arrived.
    paseo_seq: Option<u64>,
}

impl Transcript {
    pub fn open(id: &str) -> Transcript {
        let mut t = Transcript { path: crate::store::transcript_path(id), ..Default::default() };
        t.poll();
        t
    }

    /// Reads what the bridge appended since the last call; true when anything changed.
    pub fn poll(&mut self) -> bool {
        self.touched = None;
        let Ok(mut file) = std::fs::File::open(&self.path) else { return false };
        let Ok(len) = file.metadata().map(|m| m.len()) else { return false };
        if len <= self.offset { return false }
        let mut buf = Vec::new();
        if file.seek(SeekFrom::Start(self.offset)).is_err() || file.read_to_end(&mut buf).is_err() { return false }
        self.offset += buf.len() as u64;
        self.rest.extend_from_slice(&buf);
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
        match v["type"].as_str() {
            Some("delta") => self.add_delta(v),
            Some("user") => self.add_user(v),
            Some("assistant") => self.add_assistant(v),
            Some("control_request") if v["request"]["subtype"] == "can_use_tool" => {
                let r = &v["request"];
                let request_id = v["request_id"].as_str().unwrap_or("").to_string();
                self.permissions.insert(request_id.clone(), self.items.len());
                self.items.push(if r["tool_name"] == "AskUserQuestion" {
                    Item::Question { request_id, input: r["input"].clone(), answer: Answer::Pending, answers: Value::Null }
                } else {
                    Item::Permission {
                        request_id,
                        tool: r["tool_name"].as_str().unwrap_or("?").into(),
                        input: r["input"].clone(),
                        suggestions: r["permission_suggestions"].clone(),
                        answer: Answer::Pending,
                    }
                });
            }
            Some("control_response") => {
                let r = &v["response"];
                let Some(&i) = r["request_id"].as_str().and_then(|id| self.permissions.get(id)) else { return };
                self.touch(i);
                let decided = match &r["response"] {
                    d if d["behavior"] != "allow" => Answer::Denied,
                    d if d["updatedPermissions"].as_array().is_some_and(|u| !u.is_empty()) => Answer::AlwaysAllowed,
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
            Some("system") if v["subtype"] == "task_started" => {
                if let (Some(task), Some(tool)) = (v["task_id"].as_str(), v["tool_use_id"].as_str()) {
                    self.tasks.insert(task.into(), tool.into());
                }
            }
            Some("result") => {
                self.partial = Partial::default();
                // A turn that ends leaves no request open.
                for i in 0..self.items.len() {
                    if let Item::Permission { answer, .. } | Item::Question { answer, .. } = &mut self.items[i]
                        && *answer == Answer::Pending
                    {
                        *answer = Answer::Withdrawn;
                        self.touch(i);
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
            Some("paddock") if v["event"] == "restarted" => {
                self.context = None;
                self.items.push(Item::Restarted);
            }
            _ => {}
        }
    }

    fn add_delta(&mut self, v: &Value) {
        let (kind, piece) = if let Some(t) = v["text"].as_str() {
            (PartialKind::Text, t)
        } else if let Some(t) = v["thinking"].as_str() {
            (PartialKind::Thinking, t)
        } else if let Some(name) = v["tool"].as_str() {
            (PartialKind::Tool(name.into()), "")
        } else if let Some(t) = v["json"].as_str() {
            if !matches!(self.partial.kind, PartialKind::Tool(_)) { return }
            self.partial.text.push_str(t);
            return;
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
            if let Some(u) = v["message"].get("usage") {
                self.last_used = ["input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"]
                    .iter().map(|k| u[k].as_u64().unwrap_or(0)).sum();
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
                Some("tool_use") => Item::Tool(Tool {
                    name: block["name"].as_str().unwrap_or("?").into(),
                    input: block["input"].clone(),
                    result: None, is_error: false, images: vec![], children: vec![],
                }),
                _ => continue,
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
        if v["isSynthetic"] == true || v["isMeta"] == true { return }
        let in_subagent = !v["parent_tool_use_id"].is_null();
        let content = &v["message"]["content"];
        if let Some(text) = content.as_str() {
            if !in_subagent { self.items.push(Item::User { text: text.into(), images: vec![] }) }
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
                    tool.result = Some(out);
                }
                _ => {}
            }
        }
        // The subagent's prompt is already in its Agent call's input.
        if in_subagent { return }
        if text.starts_with("[Request interrupted") {
            self.items.push(Item::Notice("Interrupted".into()));
        } else if let Some(info) = text.strip_prefix("[paddock] ") {
            self.items.push(Item::Info(info.to_string()));
        } else if !text.is_empty() || !images.is_empty() {
            self.items.push(Item::User { text, images });
        }
    }
}

/// A Paseo agent's timeline read into the same chat items. Paseo keeps permission requests out of
/// the timeline: they come from the agent's state and from stream events, so a request answered
/// before the chat opened shows only as its tool call.
impl Transcript {
    /// Applies an update from the agent's connection; returns the Agent calls whose subagent rows
    /// to fetch.
    pub fn apply_paseo(&mut self, update: paseo::Update) -> Vec<String> {
        self.touched = None;
        let mut subagents = vec![];
        match update {
            // Live rows that arrived before the page are in it.
            paseo::Update::Page { agent, entries, end_seq } => {
                if self.paseo_seq.is_some() { return subagents }
                for item in entries { self.paseo_item(item, false, &mut subagents) }
                self.paseo_seq = Some(end_seq);
                if let Some(agent) = agent {
                    self.running = agent.status == "running";
                    self.paseo_usage(agent.last_usage.as_ref());
                    for r in agent.pending_permissions { self.paseo_request(r) }
                }
            }
            paseo::Update::Stream { seq, event } => {
                let Some(applied) = self.paseo_seq else { return subagents };
                match event {
                    paseo::StreamEvent::Timeline { item } => {
                        if seq.is_some_and(|s| s <= applied) { return subagents }
                        self.paseo_seq = seq.or(self.paseo_seq);
                        self.paseo_item(item, true, &mut subagents);
                    }
                    paseo::StreamEvent::TurnStarted {} => self.running = true,
                    paseo::StreamEvent::TurnCompleted { usage } => {
                        self.paseo_usage(usage.as_ref());
                        self.paseo_turn_ended(None);
                    }
                    paseo::StreamEvent::TurnFailed { error } => self.paseo_turn_ended(Some(error)),
                    paseo::StreamEvent::TurnCanceled {} => self.paseo_turn_ended(Some("Interrupted".into())),
                    paseo::StreamEvent::UsageUpdated { usage } => self.paseo_usage(Some(&usage)),
                    paseo::StreamEvent::PermissionRequested { request } => self.paseo_request(request),
                    paseo::StreamEvent::PermissionResolved { request_id, resolution } => {
                        let Some(&i) = self.permissions.get(&request_id) else { return subagents };
                        self.touch(i);
                        let decided = match &resolution {
                            r if r["behavior"] != "allow" => Answer::Denied,
                            r if r["updatedPermissions"].as_array().is_some_and(|u| !u.is_empty()) => Answer::AlwaysAllowed,
                            _ => Answer::Allowed,
                        };
                        match &mut self.items[i] {
                            Item::Permission { answer, .. } => *answer = decided,
                            Item::Question { answer, answers, .. } => {
                                *answer = decided;
                                *answers = resolution["updatedInput"]["answers"].clone();
                            }
                            _ => {}
                        }
                    }
                    paseo::StreamEvent::Other => {}
                }
            }
            paseo::Update::Subagent { call_id, entries } => {
                let children: Vec<Item> = entries.into_iter().filter_map(|item| match item {
                    paseo::TimelineItem::AssistantMessage { text } => Some(Item::Assistant { text }),
                    paseo::TimelineItem::Reasoning { text } => Some(Item::Thinking { text }),
                    paseo::TimelineItem::ToolCall(call) => Some(Item::Tool(paseo_tool(*call))),
                    _ => None,
                }).collect();
                if let Some(tool) = self.tool_mut(&call_id) { tool.children = children }
            }
            paseo::Update::Error(e) => self.items.push(Item::Notice(e)),
        }
        subagents
    }

    fn paseo_usage(&mut self, usage: Option<&paseo::Usage>) {
        if let Some(u) = usage
            && let (Some(used), Some(window)) = (u.context_window_used_tokens, u.context_window_max_tokens) {
                self.context = Some((used, window));
            }
    }

    /// A turn that ends leaves no request open.
    fn paseo_turn_ended(&mut self, notice: Option<String>) {
        self.running = false;
        for i in 0..self.items.len() {
            if let Item::Permission { answer, .. } | Item::Question { answer, .. } = &mut self.items[i]
                && *answer == Answer::Pending
            {
                *answer = Answer::Withdrawn;
                self.touch(i);
            }
        }
        if let Some(n) = notice { self.items.push(Item::Notice(n)) }
    }

    fn paseo_request(&mut self, r: paseo::PermissionRequest) {
        if self.permissions.contains_key(&r.id) { return }
        self.permissions.insert(r.id.clone(), self.items.len());
        self.items.push(if r.kind == "question" {
            Item::Question { request_id: r.id, input: r.input, answer: Answer::Pending, answers: Value::Null }
        } else {
            Item::Permission { request_id: r.id, tool: r.name, input: r.input, suggestions: r.suggestions, answer: Answer::Pending }
        });
    }

    /// One timeline row. Live text and thinking arrive in pieces, each appended to the block
    /// before it; a tool call arrives again whenever its input, output or status changes.
    fn paseo_item(&mut self, item: paseo::TimelineItem, live: bool, subagents: &mut Vec<String>) {
        use paseo::TimelineItem as T;
        let last = self.items.len().saturating_sub(1);
        match item {
            T::UserMessage { text, images } => {
                let images = images.iter().filter_map(|i| file_image(&i.path, &i.mime_type)).collect();
                self.items.push(Item::User { text, images });
            }
            T::AssistantMessage { text } => match self.items.last_mut() {
                Some(Item::Assistant { text: t }) if live => { t.push_str(&text); self.touch(last) }
                _ => self.items.push(Item::Assistant { text }),
            },
            T::Reasoning { text } => match self.items.last_mut() {
                Some(Item::Thinking { text: t }) if live => { t.push_str(&text); self.touch(last) }
                _ => self.items.push(Item::Thinking { text: text.trim().to_string() }),
            },
            T::ToolCall(call) => {
                let id = call.call_id.clone();
                let done = call.status != "running";
                // Live, a finished Agent call's detail is `unknown`; only in the projected history
                // is it `sub_agent`.
                let is_agent = matches!(call.detail, paseo::ToolDetail::SubAgent { .. })
                    || matches!(call.name.as_str(), "Agent" | "Task");
                let new = paseo_tool(*call);
                if let Some(t) = self.tool_mut(&id) {
                    // Each update carries the detail as Paseo now knows it; keep what it leaves out.
                    match (t.input.as_object_mut(), new.input) {
                        (Some(old), Value::Object(fields)) =>
                            old.extend(fields.into_iter().filter(|(_, v)| !v.is_null())),
                        (_, Value::Null) => {}
                        (_, input) => t.input = input,
                    }
                    if new.result.is_some() { t.result = new.result }
                    t.name = new.name;
                    t.is_error = new.is_error;
                } else {
                    self.tools.insert(id.clone(), (self.items.len(), None));
                    self.items.push(Item::Tool(new));
                }
                if is_agent && done { subagents.push(id) }
            }
            T::Error { message } => self.items.push(Item::Notice(message)),
            T::Notification { message } => self.items.push(Item::Info(message)),
            T::Other => {}
        }
    }
}

/// A Paseo tool call as Paddock's: Paseo sends a provider-neutral detail, put back here into the
/// input fields Claude Code's tools use, which the chat view shows.
fn paseo_tool(call: paseo::ToolCall) -> Tool {
    use paseo::ToolDetail as D;
    use serde_json::json;
    let (input, result) = match call.detail {
        D::Shell { command, output } => (json!({"command": command}), output),
        D::Read { file_path, content } => (json!({"file_path": file_path}), content),
        D::Edit { file_path, old_string, new_string } =>
            (json!({"file_path": file_path, "old_string": old_string, "new_string": new_string}), None),
        D::Write { file_path, content } => (json!({"file_path": file_path, "content": content}), None),
        D::Search { query, content } => (json!({"pattern": query}), content),
        D::Fetch { url, result } => (json!({"url": url}), result),
        D::SubAgent { sub_agent_type, description } =>
            (json!({"description": description, "subagent_type": sub_agent_type}), None),
        D::PlainText { label, text } => (json!({"description": label}), text),
        D::Plan { text } => (json!({"plan": text}), None),
        D::Unknown { input, output } => {
            let out = match output {
                Value::Null => None,
                Value::String(s) => Some(s),
                o => Some(o["output"].as_str().map(String::from).unwrap_or_else(|| o.to_string())),
            };
            (input, out)
        }
        D::Other => (Value::Null, None),
    };
    let failed = call.status == "failed";
    let error = call.error["message"].as_str().or(call.error["content"].as_str()).map(String::from);
    let result = match call.status.as_str() {
        "running" => result,
        _ => result.or(error).or(Some(String::new())),
    };
    Tool { name: call.name, input, result, is_error: failed, images: vec![], children: vec![] }
}

fn file_image(path: &str, mime: &str) -> Option<Arc<Image>> {
    let format = match mime {
        "image/png" => ImageFormat::Png,
        "image/jpeg" => ImageFormat::Jpeg,
        "image/gif" => ImageFormat::Gif,
        "image/webp" => ImageFormat::Webp,
        _ => return None,
    };
    Some(Arc::new(Image::from_bytes(format, std::fs::read(path).ok()?)))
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
    let mut content: Vec<Value> = images.iter().map(|(mime, bytes)| serde_json::json!({
        "type": "image",
        "source": {"type": "base64", "media_type": mime,
            "data": base64::engine::general_purpose::STANDARD.encode(bytes)},
    })).collect();
    if !text.is_empty() { content.push(serde_json::json!({"type": "text", "text": text})) }
    serde_json::json!({"type": "user", "message": {"role": "user", "content": content}}).to_string()
}

/// The one-line gist of a tool call: its command, file or pattern.
pub fn tool_summary(name: &str, input: &Value) -> String {
    let field = |k: &str| input[k].as_str().map(String::from);
    let s = match name {
        "Bash" => field("command"),
        "Read" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit" =>
            field("file_path").map(|p| crate::store::tilde(std::path::Path::new(&p))),
        "Grep" | "Glob" => field("pattern"),
        "WebFetch" => field("url"),
        "WebSearch" => field("query"),
        "Task" | "Agent" => field("description"),
        "Skill" => field("skill"),
        _ => input.as_object().and_then(|o| o.values().find_map(|v| v.as_str().map(String::from))),
    }.unwrap_or_default();
    let line = s.lines().next().unwrap_or("").to_string();
    if line.chars().count() > 120 { line.chars().take(119).collect::<String>() + "…" } else { line }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Line shapes as claude 2.1 emits them in stream-json mode.
    #[test]
    fn groups_subagents_and_tracks_requests() {
        let mut t = Transcript::default();
        let lines = [
            json!({"type": "assistant", "parent_tool_use_id": null, "message": {"content": [
                {"type": "thinking", "thinking": "Plan it."},
                {"type": "tool_use", "id": "agent1", "name": "Agent", "input": {"description": "count"}}]}}),
            json!({"type": "system", "subtype": "task_started", "task_id": "task1", "tool_use_id": "agent1"}),
            json!({"type": "assistant", "parent_tool_use_id": "agent1", "message": {"content": [
                {"type": "tool_use", "id": "bash1", "name": "Bash", "input": {"command": "ls"}}]}}),
            json!({"type": "user", "parent_tool_use_id": "agent1", "message": {"content": [
                {"type": "tool_result", "tool_use_id": "bash1", "content": "a\nb"}]}}),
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
        assert!(matches!(&agent.children[0], Item::Tool(b) if b.result.as_deref() == Some("a\nb")));
        assert!(matches!(&agent.children[1], Item::Assistant { text } if text == "2 entries"));
        assert!(matches!(&t.items[2], Item::Question { answer: Answer::Allowed, answers, .. } if answers["Colour?"] == "Blue"));
        assert!(matches!(&t.items[3], Item::Permission { answer: Answer::Withdrawn, .. }));
        assert_eq!(t.items.len(), 4);
    }

    /// Message shapes as Paseo 0.20.2 sends them for a Claude agent.
    #[test]
    fn reads_a_paseo_timeline() {
        let mut t = Transcript::default();
        let mut apply = |m: serde_json::Value| t.apply_paseo(paseo::parse(&m).unwrap());
        let stream = |seq: Option<u64>, event: serde_json::Value| json!({"type": "agent_stream",
            "payload": {"agentId": "a", "seq": seq, "event": event}});
        apply(json!({"type": "fetch_agent_timeline_response", "payload": {
            "endCursor": {"epoch": "e", "seq": 2},
            "agent": {"id": "a", "status": "running", "pendingPermissions": [],
                "lastUsage": {"contextWindowMaxTokens": 1000, "contextWindowUsedTokens": 100}},
            "entries": [
                {"seqEnd": 1, "item": {"type": "user_message", "text": "hi"}},
                {"seqEnd": 2, "item": {"type": "assistant_message", "text": "Hel"}}]}}));
        // A row the page already holds, then the rest of the reply.
        apply(stream(Some(2), json!({"type": "timeline", "item": {"type": "assistant_message", "text": "Hel"}})));
        apply(stream(Some(3), json!({"type": "timeline", "item": {"type": "assistant_message", "text": "lo"}})));
        apply(stream(Some(4), json!({"type": "timeline", "item": {"type": "tool_call", "callId": "e1", "name": "Edit",
            "status": "running", "error": null,
            "detail": {"type": "edit", "filePath": "/f", "oldString": "a", "newString": "b"}}})));
        apply(stream(None, json!({"type": "permission_requested", "request": {"id": "p1", "name": "Edit",
            "kind": "tool", "input": {"file_path": "/f"},
            "suggestions": [{"type": "setMode", "mode": "acceptEdits", "destination": "session"}]}})));
        apply(stream(None, json!({"type": "permission_resolved", "requestId": "p1",
            "resolution": {"behavior": "allow", "updatedPermissions": [{"type": "setMode"}]}})));
        apply(stream(Some(5), json!({"type": "timeline", "item": {"type": "tool_call", "callId": "e1", "name": "Edit",
            "status": "completed", "error": null, "detail": {"type": "edit", "filePath": "/f"}}})));
        let subagents = apply(stream(Some(6), json!({"type": "timeline", "item": {"type": "tool_call",
            "callId": "s1", "name": "Agent", "status": "completed", "error": null,
            "detail": {"type": "unknown", "input": {"description": "count"}, "output": {"output": "2"}}}})));
        assert_eq!(subagents, vec!["s1".to_string()]);
        apply(json!({"type": "agent.provider_subagents.timeline.get.response", "payload": {"subagentId": "s1",
            "rows": [{"item": {"type": "assistant_message", "text": "2"}}]}}));
        apply(stream(None, json!({"type": "turn_completed",
            "usage": {"contextWindowMaxTokens": 1000, "contextWindowUsedTokens": 200}})));

        assert!(matches!(&t.items[1], Item::Assistant { text } if text == "Hello"));
        let Item::Tool(edit) = &t.items[2] else { panic!("Edit call") };
        assert_eq!(edit.input["old_string"], "a");
        assert_eq!(edit.result.as_deref(), Some(""));
        assert!(matches!(&t.items[3], Item::Permission { answer: Answer::AlwaysAllowed, .. }));
        let Item::Tool(agent) = &t.items[4] else { panic!("Agent call") };
        assert!(matches!(&agent.children[..], [Item::Assistant { text }] if text == "2"));
        assert_eq!(t.items.len(), 5);
        assert!(!t.running);
        assert_eq!(t.context, Some((200, 1000)));
    }
}
