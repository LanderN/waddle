//! An agent's chat: its Paseo timeline (`paseo::Update`) read into chat items.

use std::collections::HashMap;
use std::sync::Arc;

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
    /// A turn that ended in an error or was interrupted.
    Notice(String),
    /// A notification from the agent's provider.
    Info(String),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Answer {
    Pending,
    Allowed,
    /// Allowed, with the request's permission suggestions applied.
    AlwaysAllowed,
    Denied,
    /// The turn ended before an answer, e.g. after an interrupt.
    Withdrawn,
}

pub struct Tool {
    pub name: String,
    pub input: Value,
    pub result: Option<String>,
    pub is_error: bool,
    /// A subagent's own messages, for an Agent/Task call.
    pub children: Vec<Item>,
}

/// Paseo keeps permission requests out of the timeline: they come from the agent's state and
/// from stream events, so a request answered before the chat opened shows only as its tool call.
#[derive(Default)]
pub struct Transcript {
    pub items: Vec<Item>,
    /// Where each tool call is, by call id: its item.
    tools: HashMap<String, usize>,
    permissions: HashMap<String, usize>,
    /// Tokens in the context after the last reply, and the window.
    pub context: Option<(u64, u64)>,
    /// The first earlier item the last update changed (answered, withdrawn, given a result).
    pub touched: Option<usize>,
    /// The agent's turn is running.
    pub running: bool,
    /// The last timeline row applied; `None` until the history page arrived.
    seq: Option<u64>,
}

impl Transcript {
    fn touch(&mut self, i: usize) {
        self.touched = Some(self.touched.map_or(i, |t| t.min(i)));
    }

    fn tool_mut(&mut self, id: &str) -> Option<&mut Tool> {
        let &i = self.tools.get(id)?;
        self.touch(i);
        match &mut self.items[i] { Item::Tool(t) => Some(t), _ => None }
    }

    /// Applies an update from the agent's connection; returns the Agent calls whose subagent rows
    /// to fetch.
    pub fn apply(&mut self, update: paseo::Update) -> Vec<String> {
        self.touched = None;
        let mut subagents = vec![];
        match update {
            // Live rows that arrived before the page are in it.
            paseo::Update::Page { agent, entries, end_seq } => {
                if self.seq.is_some() { return subagents }
                for item in entries { self.item(item, false, &mut subagents) }
                self.seq = Some(end_seq);
                if let Some(agent) = agent {
                    self.running = agent.status == "running";
                    self.usage(agent.last_usage.as_ref());
                    for r in agent.pending_permissions { self.request(r) }
                }
            }
            paseo::Update::Stream { seq, event } => {
                let Some(applied) = self.seq else { return subagents };
                match event {
                    paseo::StreamEvent::Timeline { item } => {
                        if seq.is_some_and(|s| s <= applied) { return subagents }
                        self.seq = seq.or(self.seq);
                        self.item(item, true, &mut subagents);
                    }
                    paseo::StreamEvent::TurnStarted {} => self.running = true,
                    paseo::StreamEvent::TurnCompleted { usage } => {
                        self.usage(usage.as_ref());
                        self.turn_ended(None);
                    }
                    paseo::StreamEvent::TurnFailed { error } => self.turn_ended(Some(error)),
                    paseo::StreamEvent::TurnCanceled {} => self.turn_ended(Some("Interrupted".into())),
                    paseo::StreamEvent::UsageUpdated { usage } => self.usage(Some(&usage)),
                    paseo::StreamEvent::PermissionRequested { request } => self.request(request),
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
                    paseo::TimelineItem::ToolCall(call) => Some(Item::Tool(tool_from(*call))),
                    _ => None,
                }).collect();
                if let Some(tool) = self.tool_mut(&call_id) { tool.children = children }
            }
            paseo::Update::Error(e) => self.items.push(Item::Notice(e)),
        }
        subagents
    }

    fn usage(&mut self, usage: Option<&paseo::Usage>) {
        if let Some(u) = usage
            && let (Some(used), Some(window)) = (u.context_window_used_tokens, u.context_window_max_tokens) {
                self.context = Some((used, window));
            }
    }

    /// A turn that ends leaves no request open.
    fn turn_ended(&mut self, notice: Option<String>) {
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

    fn request(&mut self, r: paseo::PermissionRequest) {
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
    fn item(&mut self, item: paseo::TimelineItem, live: bool, subagents: &mut Vec<String>) {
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
                let new = tool_from(*call);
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
                    self.tools.insert(id.clone(), self.items.len());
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
fn tool_from(call: paseo::ToolCall) -> Tool {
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
    Tool { name: call.name, input, result, is_error: failed, children: vec![] }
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

    /// Message shapes as Paseo 0.20.2 sends them for a Claude agent.
    #[test]
    fn reads_a_paseo_timeline() {
        let mut t = Transcript::default();
        let mut apply = |m: serde_json::Value| t.apply(paseo::parse(&m).unwrap());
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
