//! One session's chat: the transcript as messages, collapsed thinking and tool calls (a
//! subagent's work inside its Agent call), diffs and images, permission requests and questions,
//! and the composer. A subagent's view shows its conversation the same way, read-only.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::input::{IndentInline, Input, InputEvent, InputState, MoveRight, OutdentInline, Textarea, TextareaState};
use gpui_kit::component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_kit::component::text::{TextView, TextViewState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use paddock_protocol::agent::Agent;
use paddock_protocol::chat::{
    Answer, ImageBytes, ImageKind, Item, Outgoing, PartialKind, Todo, TodoStatus, Tool, Transcript,
    image_message, is_file_tool, model_label, parse_todos, sniff_image_mime, todo_summary, tokens,
    tool_summary, user_message,
};
use paddock_protocol::model::{SessionOption, Status};
use paddock_protocol::time;
use paddock_protocol::wire::ClientMsg;
use serde_json::Value;

use crate::app::Paddock;
use crate::client::Client;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable};

use crate::diff_view;
use crate::platform;
use crate::theme;
use crate::tool_view::{self, Hunk};

/// Claude Code's own words to Claude when the owner says No to a tool call.
const REJECTED: &str = "The user doesn't want to proceed with this tool use. The tool use was rejected (eg. if it was a file edit, the new_string was NOT written to the file).";
const REJECTED_NOTE: &str = "Note: The user's next message may contain a correction or preference. Pay close attention — if they explain what went wrong or how they'd prefer you to work, consider saving that to memory for future sessions.";

struct CachedImage {
    src: Arc<[u8]>,
    image: Arc<Image>,
    size: Option<(u32, u32)>,
}

pub struct ChatView {
    pub session: String,
    /// For a subagent's view: its Agent call's id (see `Transcript::view`).
    agent: Option<String>,
    app: WeakEntity<Paddock>,
    client: Client,
    transcript: Transcript,
    transcript_offset: u64,
    scroller: Entity<MessageScrollerState>,
    input: Entity<TextareaState>,
    /// Tool calls and thinking blocks the owner opened, by item index.
    open: HashSet<usize>,
    /// An open question's picked options, by item and question index.
    picked: HashMap<(usize, usize), Vec<String>>,
    /// An open question's free-text answer, by item and question index.
    other: HashMap<(usize, usize), Entity<InputState>>,
    /// Parsed markdown states cached across virtual-list scrolling, by item index.
    markdown: HashMap<usize, (String, Entity<TextViewState>, Subscription)>,
    /// Decoded GPUI image handles and pixel sizes cached across scroll frames, by source slice ptr.
    images: HashMap<usize, CachedImage>,
    /// The highlighted entry in the command menu (see `commands`).
    pick: usize,
    /// Images pasted into the composer: mime type and bytes.
    attachments: Vec<(String, Vec<u8>)>,
    /// The pane's width in rems (see `theme::width_probe`).
    width: std::rc::Rc<std::cell::Cell<f32>>,
    /// Whether the background commands' panel is open (see `background`).
    background_open: bool,
    /// Whether the live todos panel above the composer is open (see `todos`).
    todos_open: bool,
    /// The last lines of each background command's output, by task id, reread each second
    /// while the panel is open.
    outputs: HashMap<String, String>,
    /// The last auto-title applied from the transcript, to avoid redundant saves.
    applied_title: Option<String>,
    _tick: Task<()>,
    _subscription: Subscription,
}

/// How many lines of a background command's output its panel shows.
const OUTPUT_LINES: usize = 10;

/// The composer's placeholder while the chat is ended (see `ChatView::ended`).
const RESUME_PLACEHOLDER: &str = "Send to resume";

fn default_placeholder(agent: Agent) -> &'static str {
    match agent {
        Agent::Claude => "Message Claude",
        Agent::Antigravity => "Message Antigravity",
    }
}

impl ChatView {
    /// With `agent`, the view of that subagent.
    pub fn new(session: String, agent: Option<String>, initial_agent: Agent, client: Client, app: WeakEntity<Paddock>,
        window: &mut Window, cx: &mut Context<Self>) -> Self {
        let transcript = Transcript::new();
        let rows = transcript.view(agent.as_deref()).len() + 1;
        let scroller = cx.new(|cx| MessageScrollerState::new(rows, cx));
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 12)
            .placeholder(default_placeholder(initial_agent))
            .submit_on_enter(true)
            .autocorrect(true)
            .autocapitalize(Autocapitalize::Sentences));
        let subscription = cx.subscribe_in(&input, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
            match ev {
                InputEvent::PressEnter { shift: false, secondary } => this.submit(!secondary, window, cx),
                InputEvent::Change => { this.pick = 0; cx.notify() }
                _ => {}
            }
        });
        client.send(ClientMsg::SubscribeTranscript { session: session.clone(), from_offset: 0 });
        let mut second = 0;
        let tick = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            let alive = this.update(cx, |this, cx| {
                if this.transcript.background().is_empty() { this.background_open = false }
                let now = platform::now_secs();
                if now != second && this.agent.is_none()
                    && (!this.transcript.running().is_empty() || this.background_open || crate::status_line::ticks(&this.transcript, now)) {
                    second = now;
                    if this.background_open { this.read_outputs() }
                    cx.notify();
                }
            });
            if alive.is_err() { break }
        });
        input.update(cx, |s, cx| s.focus(window, cx));
        ChatView { session, agent, app, client, transcript, transcript_offset: 0, scroller, input, open: HashSet::new(), picked: HashMap::new(), pick: 0,
            other: HashMap::new(), markdown: HashMap::new(), images: HashMap::new(), attachments: vec![], width: Default::default(), background_open: false, todos_open: false, outputs: HashMap::new(),
            applied_title: None, _tick: tick, _subscription: subscription }
    }

    pub fn reattach(&self) {
        self.client.send(ClientMsg::SubscribeTranscript {
            session: self.session.clone(),
            from_offset: self.transcript_offset,
        });
    }

    pub fn apply_transcript_chunk(&mut self, next_offset: u64, reset: bool, data: &str, cx: &mut Context<Self>) {
        if reset {
            self.transcript.reset();
            self.open.clear();
            self.picked.clear();
            self.other.clear();
            self.markdown.clear();
            self.images.clear();
            self.todos_open = false;
        }
        self.transcript_offset = next_offset;
        let items = self.transcript.view(self.agent.as_deref());
        let before = items.len();
        let running = items.iter().position(|i| matches!(i, Item::Tool(t) if t.result.is_none()));
        if self.transcript.feed(data.as_bytes()) || reset {
            let after = self.transcript.view(self.agent.as_deref()).len();
            let touched = if self.agent.is_some() { running } else { self.transcript.touched };
            let from = if reset { 0 } else { touched.unwrap_or(before).min(before.saturating_sub(1)) };
            self.scroller.update(cx, |s, cx| {
                if reset {
                    s.reset(after + 1, cx);
                } else {
                    if after > before { s.append(after - before, cx); }
                    s.remeasure_items(from..after + 1, cx);
                }
            });
            if self.agent.is_none()
                && let Some(title) = self.transcript.title.clone()
                && self.applied_title.as_deref() != Some(title.as_str())
            {
                self.applied_title = Some(title.clone());
                self.client.send(ClientMsg::SetAutoTitle { session: self.session.clone(), title });
            }
            cx.notify();
        }
    }

    pub fn apply_background_output(&mut self, task_id: String, text: Option<String>, cx: &mut Context<Self>) {
        if let Some(t) = text {
            self.outputs.insert(task_id, t);
        } else {
            self.outputs.remove(&task_id);
        }
        cx.notify();
    }

    fn home(&self, cx: &App) -> PathBuf {
        self.app.upgrade().map(|a| a.read(cx).home().to_path_buf()).unwrap_or_else(|| PathBuf::from("/"))
    }

    /// The model reported by the running agent, if any.
    pub fn running_model(&self) -> Option<&str> {
        self.transcript.model.as_deref()
    }

    /// A subagent view's title: its Agent call's description.
    pub fn title(&self, home: &Path) -> Option<String> {
        let tool = self.transcript.subagent(self.agent.as_deref()?)?;
        Some(tool_summary(&tool.name, &tool.input, home))
    }

    /// Whether the subagent this view shows is running.
    fn agent_running(&self) -> bool {
        self.agent.as_deref().and_then(|a| self.transcript.subagent(a)).is_some_and(|t| t.result.is_none())
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.input.update(cx, |s, cx| s.focus(window, cx));
    }

    /// The request claude waits on, if any, by item index.
    fn pending(&self) -> Option<usize> {
        self.transcript.items.iter().rposition(|i| matches!(i,
            Item::Permission { answer: Answer::Pending, .. } | Item::Question { answer: Answer::Pending, .. }))
    }

    /// Which agent backend this chat uses.
    fn session_agent(&self, cx: &App) -> Agent {
        self.app.upgrade().and_then(|a| a.read(cx).session(&self.session).map(|s| s.agent)).unwrap_or(self.transcript.agent)
    }

    /// The chat's status, as its sidebar dot shows it.
    fn status(&self, cx: &App) -> Status {
        Status::of(self.app.upgrade().map_or("", |a| a.read(cx).word(&self.session)))
    }

    /// Whether the chat has a conversation and its claude isn't running: it shows "Session ended"
    /// and sending resumes it. Never in a subagent's view.
    fn ended(&self, cx: &App) -> bool {
        self.agent.is_none() && !self.transcript.items.is_empty() && self.status(cx) == Status::Ended
    }

    /// Sends the composer's message. With `queue`, while claude works, the bridge holds it until
    /// the turn ends (see `bridge::release`); a slash command, or a bridge that cannot hold it
    /// (`bridge_queues`), sends it at once.
    fn submit(&mut self, queue: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_string();
        if text.is_empty() && self.attachments.is_empty() { return }
        // While claude waits on a request, typing answers it, as in Claude Code's own prompts.
        if let Some(ix) = self.pending().filter(|_| !text.is_empty()) {
            self.input.update(cx, |s, cx| s.set_value("", window, cx));
            return self.answer_by_typing(ix, text, window, cx);
        }
        let line = if queue && self.transcript.bridge_queues && !text.starts_with('/') && self.status(cx) == Status::Working {
            serde_json::json!({"type": "paddock_queue", "message": user_message(&text, &self.attachments)}).to_string()
        } else if self.attachments.is_empty() { text } else { image_message(&text, &self.attachments) };
        let id = self.session.clone();
        // A message that could not go stays in the composer; the status bar says why.
        if self.app.update(cx, |app, cx| app.send(&id, line, false, cx)).is_ok_and(|sent| sent.is_ok()) {
            self.attachments.clear();
            self.transcript.suggestion = None;
            self.input.update(cx, |s, cx| s.set_value("", window, cx));
        }
    }

    /// The command menu while the composer holds a bare `/word`: claude's commands that start
    /// with the word, then those that contain it.
    fn commands(&self, cx: &App) -> Vec<String> {
        let text = self.input.read(cx).value();
        let Some(word) = text.strip_prefix('/').filter(|w| !w.contains(char::is_whitespace)) else { return vec![] };
        let all = &self.transcript.commands;
        let starts = all.iter().filter(|c| c.starts_with(word));
        let contains = all.iter().filter(|c| !c.starts_with(word) && c.contains(word));
        starts.chain(contains).take(8).cloned().collect()
    }

    /// Puts `/command ` in the composer.
    fn complete(&mut self, command: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| s.set_value(format!("/{command} "), window, cx));
    }

    /// The command menu's keys: up and down move, Tab completes, Enter runs the command.
    fn menu_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let commands = self.commands(cx);
        if commands.is_empty() { return }
        let pick = self.pick.min(commands.len() - 1);
        match ev.keystroke.key.as_str() {
            "up" => self.pick = pick.checked_sub(1).unwrap_or(commands.len() - 1),
            "down" => self.pick = (pick + 1) % commands.len(),
            "tab" => self.complete(&commands[pick], window, cx),
            "enter" if !ev.keystroke.modifiers.shift => {
                self.input.update(cx, |s, cx| s.set_value(format!("/{}", commands[pick]), window, cx));
                self.submit(true, window, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// Tab, or right arrow, in the empty composer takes claude's suggestion (its placeholder).
    fn accept_suggestion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(suggestion) = self.transcript.suggestion.clone() else { return };
        if !self.input.read(cx).value().is_empty() || self.ended(cx) { return }
        self.input.update(cx, |s, cx| s.insert(suggestion, window, cx));
        cx.stop_propagation();
    }

    fn interrupt(&mut self, cx: &mut Context<Self>) {
        let id = self.session.clone();
        self.app.update(cx, |app, cx| app.interrupt(&id, cx)).ok();
    }

    fn drop_queued(&mut self, uuid: &str, cx: &mut Context<Self>) {
        let line = serde_json::json!({"type": "paddock_queue_drop", "uuid": uuid}).to_string();
        let id = self.session.clone();
        self.app.update(cx, |app, cx| app.send(&id, line, true, cx).ok()).ok();
    }

    fn send_queued_now(&mut self, uuid: &str, cx: &mut Context<Self>) {
        let line = serde_json::json!({"type": "paddock_queue_now", "uuid": uuid}).to_string();
        let id = self.session.clone();
        self.app.update(cx, |app, cx| app.send(&id, line, true, cx).ok()).ok();
    }

    fn edit_queued(&mut self, uuid: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(o) = self.transcript.outbox.iter().find(|o| o.queued && o.uuid == uuid) else { return };
        let text = o.text.clone();
        let images: Vec<(String, Vec<u8>)> = o.images.iter()
            .map(|i| (i.kind.mime().to_string(), i.bytes.to_vec()))
            .collect();
        self.drop_queued(uuid, cx);
        if !images.is_empty() {
            self.attachments.extend(images);
        }
        self.input.update(cx, |s, cx| {
            let cur = s.value().trim().to_string();
            let merged = if cur.is_empty() {
                text
            } else if text.is_empty() {
                cur
            } else {
                format!("{text}\n\n{cur}")
            };
            s.set_value(merged, window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    /// Answers a permission request. `always` also applies its permission suggestions, the
    /// rules Claude Code would save for "don't ask again" (each says where: this session, the
    /// project's local settings, …).
    /// Answers a permission request as Claude Code's own prompt does. Deny is its plain "No":
    /// the turn stops and Claude waits for the owner. Allow with text in the composer is its
    /// "Yes, and tell Claude what to do next": the text follows as a message, which claude takes
    /// in the same turn.
    fn answer(&mut self, request_id: &str, input: &Value, allow: bool, always: Option<&Value>, window: &mut Window, cx: &mut Context<Self>) {
        let response = match (allow, always) {
            (true, Some(rules)) => serde_json::json!({"behavior": "allow", "updatedInput": input, "updatedPermissions": rules}),
            (true, None) => serde_json::json!({"behavior": "allow", "updatedInput": input}),
            (false, _) => serde_json::json!({"behavior": "deny", "interrupt": true,
                "message": format!("{REJECTED} STOP what you are doing and wait for the user to tell you how to proceed.\n\n{REJECTED_NOTE}")}),
        };
        self.respond(request_id, response, cx);
        let note = self.input.read(cx).value().trim().to_string();
        if allow && !note.is_empty() {
            let id = self.session.clone();
            if self.app.update(cx, |app, cx| app.send(&id, note, true, cx)).is_ok_and(|sent| sent.is_ok()) {
                self.input.update(cx, |s, cx| s.set_value("", window, cx));
            }
        }
    }

    /// Answers an ACP permission request by selecting one of its native options.
    fn answer_acp(&mut self, request_id: &str, option_id: &str, kind: &str, window: &mut Window, cx: &mut Context<Self>) {
        let allow = matches!(kind, "allow_once" | "allow_always");
        let response = serde_json::json!({
            "behavior": if allow { "allow" } else { "deny" },
            "optionId": option_id,
            "kind": kind,
        });
        self.respond(request_id, response, cx);
        let note = self.input.read(cx).value().trim().to_string();
        if allow && !note.is_empty() {
            let id = self.session.clone();
            let queued = serde_json::json!({"type": "paddock_queue", "message": user_message(&note, &[])}).to_string();
            if self.app.update(cx, |app, cx| app.send(&id, queued, true, cx)).is_ok_and(|sent| sent.is_ok()) {
                self.input.update(cx, |s, cx| s.set_value("", window, cx));
            }
        }
    }

    /// Typed text for a pending request. A permission is denied with the text as what to do
    /// instead, worded as Claude Code's "No, and tell Claude what to do differently". For a
    /// question it is the typed answer ("Type something else") of the first question still
    /// unanswered; the answers go once every question has one.
    fn answer_by_typing(&mut self, ix: usize, text: String, window: &mut Window, cx: &mut Context<Self>) {
        match &self.transcript.items[ix] {
            Item::Permission { request_id, options, .. } => {
                let rid = request_id.clone();
                if options.as_array().is_some_and(|o| !o.is_empty()) {
                    self.respond(&rid, serde_json::json!({"behavior": "deny"}), cx);
                    let id = self.session.clone();
                    let queued = serde_json::json!({"type": "paddock_queue", "message": user_message(&text, &[])}).to_string();
                    self.app.update(cx, |app, cx| app.send(&id, queued, true, cx).ok()).ok();
                } else {
                    let message = format!("{REJECTED} To tell you how to proceed, the user said:\n{text}\n\n{REJECTED_NOTE}");
                    self.respond(&rid, serde_json::json!({"behavior": "deny", "message": message}), cx);
                }
            }
            Item::Question { request_id, input, .. } => {
                let (rid, input) = (request_id.clone(), input.clone());
                let count = input["questions"].as_array().map_or(0, |q| q.len());
                let answered = |this: &Self, qi: usize, cx: &App| {
                    this.picked.get(&(ix, qi)).is_some_and(|p| !p.is_empty())
                        || this.other.get(&(ix, qi)).is_some_and(|i| !i.read(cx).value().trim().is_empty())
                };
                if let Some(qi) = (0..count).find(|&qi| !answered(self, qi, cx)) {
                    let other = self.other.entry((ix, qi))
                        .or_insert_with(|| cx.new(|cx| InputState::new(window, cx).placeholder("Other answer")
                            .autocorrect(true).autocapitalize(Autocapitalize::Sentences))).clone();
                    other.update(cx, |s, cx| s.set_value(text, window, cx));
                }
                if (0..count).all(|qi| answered(self, qi, cx)) {
                    self.answer_questions(ix, &rid, &input, cx);
                }
                cx.notify();
            }
            _ => {}
        }
    }

    /// Sends AskUserQuestion's answers: each question's text maps to the picked label, the picked
    /// labels for a multi-select question, or the typed answer.
    fn answer_questions(&mut self, ix: usize, request_id: &str, input: &Value, cx: &mut Context<Self>) {
        let mut answers = serde_json::Map::new();
        for (qi, q) in input["questions"].as_array().into_iter().flatten().enumerate() {
            let mut picked = self.picked.get(&(ix, qi)).cloned().unwrap_or_default();
            let typed = self.other.get(&(ix, qi)).map(|i| i.read(cx).value().trim().to_string()).unwrap_or_default();
            if !typed.is_empty() {
                if q["multiSelect"] == true { picked.push(typed) } else { picked = vec![typed] }
            }
            let Some(key) = q["question"].as_str() else { continue };
            match picked.len() {
                0 => {}
                1 if q["multiSelect"] != true => { answers.insert(key.into(), picked[0].clone().into()); }
                _ => { answers.insert(key.into(), picked.into()); }
            }
        }
        let response = serde_json::json!({"behavior": "allow",
            "updatedInput": {"questions": input["questions"], "answers": answers}});
        self.respond(request_id, response, cx);
    }

    fn respond(&mut self, request_id: &str, response: Value, cx: &mut Context<Self>) {
        let line = serde_json::json!({"type": "control_response",
            "response": {"subtype": "success", "request_id": request_id, "response": response}}).to_string();
        let id = self.session.clone();
        // A failed answer shows in the status bar.
        self.app.update(cx, |app, cx| app.send(&id, line, true, cx).ok()).ok();
    }

    fn paste(&mut self, item: &ClipboardItem) -> bool {
        let images = clipboard_images(item);
        let took = !images.is_empty();
        self.attachments.extend(images);
        took
    }

    #[cfg(target_family = "wasm")]
    pub(crate) fn attach_images(&mut self, images: Vec<(String, Vec<u8>)>, cx: &mut Context<Self>) {
        if images.is_empty() { return }
        self.attachments.extend(images);
        cx.notify();
    }

    /// Attaches any images currently on the clipboard.
    fn paste_images(&mut self, cx: &mut Context<Self>) {
        #[cfg(not(target_family = "wasm"))]
        {
            if let Some(item) = cx.read_from_clipboard()
                && self.paste(&item)
            {
                cx.notify();
            }
        }
        #[cfg(target_family = "wasm")]
        {
            let read = cx.read_from_clipboard_async();
            cx.spawn(async move |this, cx| match read.await {
                Ok(Some(clipboard)) => {
                    let images = clipboard_images(&clipboard);
                    this.update(cx, |this, cx| this.attach_images(images, cx)).ok();
                }
                Ok(None) => {}
                Err(ClipboardReadError::Unavailable) => {
                    this.update(cx, |this, cx| {
                        this.app.update(cx, |app, cx| app.show_error("Clipboard paste requires HTTPS".into(), cx)).ok();
                    }).ok();
                }
                Err(_) => {}
            }).detach();
        }
    }

    /// Attaches images picked in a file dialog.
    fn pick_images(&mut self, cx: &mut Context<Self>) {
        #[cfg(not(target_family = "wasm"))]
        {
            let picked = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: true,
                prompt: Some("Attach images".into()) });
            cx.spawn(async move |this, cx| {
                let Ok(Ok(Some(paths))) = picked.await else { return };
                this.update(cx, |this, cx| {
                    for path in paths {
                        let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
                        let mime = match ext.as_str() {
                            "png" => "image/png",
                            "jpg" | "jpeg" => "image/jpeg",
                            "gif" => "image/gif",
                            "webp" => "image/webp",
                            _ => continue,
                        };
                        if let Ok(bytes) = std::fs::read(&path) {
                            let mime = sniff_image_mime(&bytes, mime);
                            this.attachments.push((mime.into(), bytes));
                        }
                    }
                    cx.notify();
                }).ok();
            }).detach();
        }
        #[cfg(target_family = "wasm")]
        {
            let (tx, rx) = async_channel::bounded::<Vec<(String, Vec<u8>)>>(1);
            platform::pick_images_web(move |items| { let _ = tx.try_send(items); });
            cx.spawn(async move |this, cx| {
                if let Ok(items) = rx.recv().await {
                    this.update(cx, |this, cx| {
                        this.attachments.extend(items);
                        cx.notify();
                    }).ok();
                }
            }).detach();
        }
    }

    /// Opens or closes an item. A subagent's call in the chat opens its view instead (see
    /// `Paddock::open_subagent`).
    fn toggle(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent.is_none()
            && let Some(Item::Tool(t)) = self.transcript.items.get(ix)
            && tool_view::is_agent(t) {
                let (app, session, tool) = (self.app.clone(), self.session.clone(), t.id.clone());
                // Opening it updates every view, this one included.
                window.defer(cx, move |window, cx| { app.update(cx, |app, cx| app.open_subagent(&session, &tool, window, cx)).ok(); });
                return;
            }
        if !self.open.remove(&ix) { self.open.insert(ix); }
        self.scroller.update(cx, |s, cx| { s.remeasure_items(ix..ix + 1, cx); });
        cx.notify();
    }

    /// The last row: what claude is writing, then the messages on their way to it. A tool call
    /// being written shows as its verb.
    /// The room an image has in this pane, in rems: `share` of the message column, less `inset`.
    fn image_room(&self, share: f32, inset: f32) -> Rems {
        match self.width.get() {
            0. => rems(f32::MAX),
            w => rems(((w - 2. * theme::CONTENT_PAD.0) * share - inset).max(1.)),
        }
    }

    fn partial_row(&mut self, ix: usize, working: bool, rem: Pixels, home: &Path, touch: bool, entity: WeakEntity<Self>) -> AnyElement {
        let streaming = self.streaming(ix, working, home);
        let room = self.image_room(BUBBLE, 2. * theme::PANEL_PAD.0);
        let queue_ops = self.transcript.bridge_queue_ops;
        let outbox = self.agent.is_none().then_some(&self.transcript.outbox).into_iter().flatten();
        let rows: Vec<_> = outbox
            .enumerate()
            .map(|(i, o)| outgoing(o, i, &mut self.images, self.app.clone(), entity.clone(), queue_ops, touch, room, rem))
            .collect();
        div().flex().flex_col().child(streaming).children(rows).into_any_element()
    }

    fn streaming(&self, ix: usize, working: bool, home: &Path) -> AnyElement {
        let p = &self.transcript.partial;
        let row = div().px(theme::CONTENT_PAD).pb(theme::PANEL_PAD);
        if self.agent.is_some() || p.text.is_empty() && !matches!(p.kind, PartialKind::Tool(_)) {
            return row.when(working, |d| d.child(div().px(theme::TIGHT_GAP).flex().gap(theme::ICON_GAP).items_center().text_sm()
                    .text_color(theme::status_colour(Status::Working))
                    .child(div().flex_none().w(theme::ICON).flex().justify_center().child(Spinner::new().color(theme::status_colour(Status::Working))))
                    .child(div().font_weight(FontWeight::MEDIUM).child("Working").with_animation("working",
                        Animation::new(Duration::from_secs(2)).repeat().with_easing(pulsating_between(0.4, 1.)), |d, t| d.opacity(t)))))
                .into_any_element();
        }
        match &p.kind {
            PartialKind::Text => row.child(TextView::markdown(("partial", ix), p.text.clone()).selectable(true)),
            PartialKind::Tool(name) => {
                let look = tool_view::look(name);
                let verb = if look.done == "Called" { format!("{} {}", look.running, tool_view::subject(name)) } else { look.running.to_string() };
                let target = if is_file_tool(name) { tool_view::short_path(&p.text, self.transcript.cwd.as_deref(), home) } else { p.text.clone() };
                let mono = is_file_tool(name) || matches!(name.as_str(), "Bash" | "run_command" | "Grep" | "Glob" | "grep_search" | "find_by_name" | "list_dir");
                row.child(div().px(theme::TIGHT_GAP).flex().gap(theme::ICON_GAP).items_center().text_sm()
                    .child(div().flex_none().w(theme::ICON).flex().justify_center().child(Spinner::new().color(theme::info())))
                    .child(div().flex_none().text_color(theme::secondary()).font_weight(FontWeight::MEDIUM).child(verb))
                    .when(!target.is_empty(), |d| d.child(div().min_w_0().truncate().text_color(theme::faint())
                        .when(mono, |d| d.font_family(theme::font_mono()).text_xs()).child(target))))
            }
        }.into_any_element()
    }

    fn item_row(&mut self, ix: usize, working: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let home = self.home(cx);
        let touch = platform::is_touch(cx);
        let bubble_room = self.image_room(BUBBLE, 2. * theme::PANEL_PAD.0);
        let tool_room = self.image_room(1., theme::NEST.0);
        let rem = window.rem_size();
        let entity = cx.entity().downgrade();
        let Some(item) = self.transcript.view(self.agent.as_deref()).get(ix) else {
            return self.partial_row(ix, working, rem, &home, touch, entity);
        };
        match item {
            Item::User { text, images } => {
                let (copy, edit) = (text.clone(), text.clone());
                let imgs: Vec<_> = images.iter().map(|i| image_el(i, &mut self.images, self.app.clone(), bubble_room, rem)).collect();
                let body = (!text.is_empty()).then(|| cached_markdown(&mut self.markdown, ix, text, cx));
                div().group("message").px(theme::CONTENT_PAD).py(theme::ROW_PAD_Y).flex().flex_col().items_end().child(
                    div().max_w(relative(BUBBLE)).px(theme::PANEL_PAD).py(theme::ICON_GAP).rounded(theme::RADIUS).bg(theme::bubble()).flex().flex_col().gap(theme::ICON_GAP)
                        .children(imgs)
                        .children(body))
                    .when(!text.is_empty(), |d| d.child(message_actions(touch)
                        .child(action(("copy", ix), IconName::Copy, "Copy", touch, move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))))
                        .when(self.agent.is_none(), |d| d.child(action(("edit", ix), IconName::Pencil, "Edit", touch, move |window, cx| {
                            entity.update(cx, |this, cx| this.input.update(cx, |s, cx| { s.set_value(edit.clone(), window, cx); s.focus(window, cx) })).ok();
                        })))))
                    .into_any_element()
            }
            Item::Assistant { text } => {
                let copy = text.clone();
                let body = cached_markdown(&mut self.markdown, ix, text, cx);
                div().group("message").px(theme::CONTENT_PAD).py(theme::ROW_PAD_Y).flex().flex_col()
                    .child(body)
                    .child(message_actions(touch)
                        .child(action(("copy", ix), IconName::Copy, "Copy", touch, move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone())))))
                    .into_any_element()
            }
            Item::Thinking { text } => {
                let open = self.open.contains(&ix);
                div().px(theme::CONTENT_PAD).py(theme::ROW_GAP).flex().flex_col()
                    .child(header_row(("thinking", ix), entity, ix, Icon::new(IconName::Brain).size(theme::ICON_XS).text_color(theme::faint()).into_any_element(),
                        "Thought".into(), None, Some(text.lines().next().unwrap_or("").to_string()), false, touch))
                    .when(open, |d| d.child(div().ml(theme::NEST).my(theme::TIGHT_GAP).text_sm().italic().text_color(theme::faint())
                        .child(text.clone())))
                    .into_any_element()
            }
            Item::Tool(tool) => {
                let open = self.open.contains(&ix);
                div().px(theme::CONTENT_PAD).py(theme::ROW_GAP).flex().flex_col()
                    .child(tool_header(tool, ix, entity, self.transcript.cwd.as_deref(), &home, touch))
                    .when_some(tool.run.as_ref().and_then(|r| r.activity.clone()), |d, p| d.child(div().ml(theme::NEST).text_xs().text_color(theme::faint()).truncate().child(p)))
                    .when_some(tool.denied.clone(), |d, why| d.child(div().ml(theme::NEST).text_xs().text_color(theme::error()).truncate().child(format!("Denied: {why}"))))
                    .when(open, |d| d.child(tool_body(tool, ix, cx)))
                    .children(tool.images.iter().map(|i| div().pl(theme::NEST).pt(theme::TIGHT_GAP).child(image_el(i, &mut self.images, self.app.clone(), tool_room, rem))))
                    .into_any_element()
            }
            // A request claude withdrew needs nothing from the owner any more.
            Item::Permission { answer: Answer::Withdrawn, .. } | Item::Question { answer: Answer::Withdrawn, .. } =>
                div().into_any_element(),
            Item::Permission { request_id, tool, input, suggestions, options, answer } => {
                let rules = suggestions.as_array().filter(|s| !s.is_empty()).map(|_| suggestions.clone());
                let acp_opts = options.as_array().filter(|o| !o.is_empty()).cloned();
                let pending = *answer == Answer::Pending;
                let noted = !self.input.read(cx).value().trim().is_empty();
                let agent_name = self.session_agent(cx).label();
                let buttons = |e: &WeakEntity<Self>| {
                    if let Some(opts) = &acp_opts {
                        return div().min_w_0().w_full().flex().flex_wrap().gap(theme::ICON_GAP).items_center()
                            .children(opts.iter().enumerate().map(|(oi, o)| {
                                let opt_id = str_of(&o["optionId"]);
                                let kind = str_of(&o["kind"]);
                                let label = str_of(&o["name"]);
                                let bg = if kind == "allow_once" { theme::primary() } else { theme::surface() };
                                let (e, rid) = (e.clone(), request_id.clone());
                                button(("acp-opt", ix * 16 + oi), label.into(), bg, touch, move |window, cx| {
                                    e.update(cx, |this, cx| this.answer_acp(&rid, &opt_id, &kind, window, cx)).ok();
                                })
                            }));
                    }
                    let mk = |allow: bool, always: bool| {
                        let (e, rid, inp, rules) = (e.clone(), request_id.clone(), input.clone(), rules.clone());
                        move |window: &mut Window, cx: &mut App| {
                            let always = if always { rules.as_ref() } else { None };
                            e.update(cx, |this, cx| this.answer(&rid, &inp, allow, always, window, cx)).ok();
                        }
                    };
                    div().min_w_0().w_full().flex().flex_wrap().gap(theme::ICON_GAP).items_center()
                        .child(button(("allow", ix), if noted { format!("Yes, and tell {agent_name} what to do next").into() } else { "Yes".into() },
                            theme::primary(), touch, mk(true, false)))
                        .when_some(rules.as_ref(), |d, r| d.child(button(("always", ix), always_label(r, &home), theme::surface(), touch, mk(true, true))))
                        .child(button(("deny", ix), "No".into(), theme::surface(), touch, mk(false, false)))
                };
                div().px(theme::CONTENT_PAD).py(theme::ROW_PAD_Y).child(div().p(theme::PANEL_PAD).rounded(theme::RADIUS).border_1()
                    .border_color(if pending { theme::warning() } else { theme::divider() })
                    .flex().flex_col().gap(theme::ICON_GAP)
                    .child(div().text_sm().text_color(theme::warning()).child(format!("{tool} wants permission")))
                    .child(div().text_xs().text_color(theme::faint()).child(tool_summary(tool, input, &home)))
                    .child(div().p(theme::ICON_GAP).rounded(theme::RADIUS_SM).bg(theme::sidebar())
                        .child(div().max_h(theme::LIST).overflow_y_scrollbar().id(("permission-input", ix))
                            .child(tool_input(tool, input, &tool_view::input_hunks(tool, input), cx))))
                    .child(match answer {
                        Answer::Pending => buttons(&entity),
                        Answer::Allowed => div().text_sm().text_color(theme::success()).child("Allowed"),
                        Answer::AlwaysAllowed => div().text_sm().text_color(theme::success()).child("Always allowed"),
                        _ => div().text_sm().text_color(theme::faint()).child("Denied"),
                    })
                    .when_some(rules.as_ref().filter(|_| pending), |d, r| d.child(div().text_xs().text_color(theme::faint())
                        .child(format!("Don't ask again: {}", describe_rules(r, &home))))))
                    .into_any_element()
            }
            Item::Question { request_id, input, answer, answers, .. } => {
                if *answer != Answer::Pending {
                    let lines: Vec<String> = answers.as_object().into_iter().flatten().map(|(q, a)| {
                        let a = match a { Value::Array(v) => v.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "),
                            v => v.as_str().unwrap_or("").to_string() };
                        format!("{q}  →  {a}")
                    }).collect();
                    return div().px(theme::CONTENT_PAD).py(theme::ROW_PAD_Y).child(div().p(theme::PANEL_PAD).rounded(theme::RADIUS).border_1().border_color(theme::divider())
                        .flex().flex_col().gap(theme::TIGHT_GAP).text_sm()
                        .child(div().text_color(theme::faint()).child(if *answer == Answer::Denied { "Question skipped" } else { "Answered" }))
                        .children(lines.into_iter().map(|l| div().text_color(theme::secondary()).child(l))))
                        .into_any_element();
                }
                let (rid, inp) = (request_id.clone(), input.clone());
                let mut card = div().min_w_0().p(theme::PANEL_PAD).rounded(theme::RADIUS).border_1().border_color(theme::warning()).flex().flex_col().gap(theme::PANEL_PAD);
                for (qi, q) in input["questions"].as_array().into_iter().flatten().enumerate() {
                    let multi = q["multiSelect"] == true;
                    let picked = self.picked.get(&(ix, qi)).cloned().unwrap_or_default();
                    let other = self.other.entry((ix, qi)).or_insert_with(|| {
                        cx.new(|cx| InputState::new(window, cx).placeholder("Other answer")
                            .autocorrect(true).autocapitalize(Autocapitalize::Sentences))
                    }).clone();
                    let mut options = div().min_w_0().w_full().flex().flex_wrap().gap(theme::ICON_GAP);
                    for (oi, o) in q["options"].as_array().into_iter().flatten().enumerate() {
                        let label = str_of(&o["label"]);
                        let on = picked.contains(&label);
                        let e = entity.clone();
                        let l = label.clone();
                        options = options.child(div().id(("option", ix * 1000 + qi * 100 + oi)).min_w_0().max_w_full()
                            .when(touch, |d| d.min_h(theme::TOUCH).px(theme::CONTENT_PAD).py(theme::ROW_PAD_Y))
                            .when(!touch, |d| d.px(theme::ROW_PAD_X).py(theme::TIGHT_GAP))
                            .rounded(theme::RADIUS_SM)
                            .flex().flex_col().justify_center().cursor_pointer().border_1()
                            .border_color(if on { theme::secondary() } else { theme::divider() })
                            .bg(if on { theme::selected() } else { theme::sidebar() })
                            .hover(|s| s.bg(theme::selected()))
                            .on_click(move |_, _, cx| { e.update(cx, |this, cx| {
                                let p = this.picked.entry((ix, qi)).or_default();
                                if let Some(at) = p.iter().position(|x| *x == l) { p.remove(at); }
                                else if multi { p.push(l.clone()); }
                                else { *p = vec![l.clone()]; }
                                cx.notify();
                            }).ok(); })
                            .child(div().min_w_0().text_sm().text_color(theme::text()).child(label.clone()))
                            .when(o["description"].as_str().is_some_and(|d| d != label), |d| d.child(
                                div().min_w_0().text_xs().text_color(theme::faint()).child(str_of(&o["description"])))));
                    }
                    card = card.child(div().min_w_0().flex().flex_col().gap(theme::ICON_GAP)
                        .child(div().flex().gap(theme::ICON_GAP).items_center()
                            .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(theme::warning())
                                .child(str_of(&q["header"]).to_uppercase()))
                            .when(multi, |d| d.child(div().text_xs().text_color(theme::faint()).child("pick any"))))
                        .child(div().min_w_0().text_sm().text_color(theme::text()).child(str_of(&q["question"])))
                        .child(options)
                        .child(div().max_w(theme::FIELD_MAX).child(Input::new(&other))));
                }
                let (e1, e2) = (entity.clone(), entity);
                let (rid2, inp2) = (rid.clone(), inp.clone());
                card = card.child(div().flex().gap(theme::ICON_GAP)
                    .child(pill(("send-answers", ix), "Send answers", theme::primary(), touch, move |_, cx| {
                        e1.update(cx, |this, cx| this.answer_questions(ix, &rid, &inp, cx)).ok();
                    }))
                    .child(pill(("skip", ix), "Skip", theme::surface(), touch, move |w, cx| {
                        e2.update(cx, |this, cx| this.answer(&rid2, &inp2, false, None, w, cx)).ok();
                    })));
                div().px(theme::CONTENT_PAD).py(theme::ROW_PAD_Y).child(card).into_any_element()
            }
            Item::Restarted => div().px(theme::CONTENT_PAD).py(theme::PANEL_PAD).text_sm().text_color(theme::faint()).flex().justify_center()
                .child("── context restarted with MEMORY.md ──").into_any_element(),
            Item::Info(text) => div().px(theme::CONTENT_PAD).py(theme::ROW_PAD_Y).text_sm().text_color(theme::faint()).child(text.clone()).into_any_element(),
            Item::Notice(text) => div().px(theme::CONTENT_PAD).py(theme::TIGHT_GAP).text_sm().text_color(theme::error()).child(text.clone()).into_any_element(),
            Item::Compacted { trigger, pre_tokens } => {
                let mut text = "Context compacted".to_string();
                if let Some(t) = trigger { text += &format!(" · {t}") }
                if let Some(n) = pre_tokens { text += &format!(" · {} tokens before", tokens(*n)) }
                divider(text).into_any_element()
            }
            Item::Cleared => divider("Conversation cleared".into()).into_any_element(),
            Item::Note(text) => div().px(theme::CONTENT_PAD).py(theme::ROW_GAP).text_xs().text_color(theme::faint())
                .child(text.clone()).into_any_element(),
            Item::Folded { label, body } => {
                let open = self.open.contains(&ix);
                div().px(theme::CONTENT_PAD).py(theme::ROW_GAP).flex().flex_col()
                    .child(div().id(("folded", ix)).flex().gap(theme::ICON_GAP).items_center().text_xs().text_color(theme::faint())
                        .when(touch, |d| d.min_h(theme::TOUCH_SM).py(theme::TIGHT_GAP))
                        .cursor_pointer().rounded(theme::RADIUS_SM).px(theme::TIGHT_GAP).hover(|s| s.bg(theme::surface()))
                        .on_click(move |_, window, cx| { entity.update(cx, |this, cx| this.toggle(ix, window, cx)).ok(); })
                        .child(div().child(if open { "▾" } else { "▸" }))
                        .child(div().min_w_0().truncate().child(label.clone())))
                    .when(open, |d| d.child(div().ml(theme::NEST).my(theme::TIGHT_GAP).p(theme::ICON_GAP).rounded(theme::RADIUS_SM)
                        .bg(theme::sidebar()).child(mono(clip(body, 60), theme::faint()))))
                    .into_any_element()
            }
        }
    }
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.status(cx);
        let working = match self.agent {
            Some(_) => self.agent_running(),
            None => status == Status::Working,
        };
        let ended = self.ended(cx);
        let fallback = default_placeholder(self.session_agent(cx));
        let placeholder = if ended { RESUME_PLACEHOLDER } else { self.transcript.suggestion.as_deref().unwrap_or(fallback) };
        if self.agent.is_none() && self.input.read(cx).presentation().placeholder().as_ref() != placeholder {
            let placeholder = placeholder.to_string();
            self.input.update(cx, |s, cx| s.set_placeholder(placeholder, window, cx));
        }
        let entity = cx.entity().downgrade();
        let chat = div().relative().size_full().flex().flex_col().min_h_0()
            .child(theme::width_probe(self.width.clone(), cx.entity_id()));
        // A subagent's view is read-only: no composer and none of its keys.
        let chat = if self.agent.is_some() { chat } else {
            chat.on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if crate::actions::chord(&crate::actions::stroke(&ev.keystroke)) == Some(crate::actions::Act::Interrupt) {
                    this.interrupt(cx);
                }
            }))
            .capture_key_down(cx.listener(Self::menu_key))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| this.accept_suggestion(window, cx)))
            .capture_action(cx.listener(|this, _: &MoveRight, window, cx| this.accept_suggestion(window, cx)))
            // The text field binds shift-tab to outdent; take it before the field does.
            .capture_action(cx.listener(|this, _: &OutdentInline, _, cx| {
                let id = this.session.clone();
                this.app.update(cx, |app, cx| app.cycle_mode(&id, cx)).ok();
                cx.stop_propagation();
            }))
        };
        chat.child(div().flex_1().min_h_0().child(
                MessageScroller::new("messages", self.scroller.clone(), move |ix, _window, cx| {
                    entity.update(cx, |this, cx| this.item_row(ix, working, _window, cx))
                        .unwrap_or_else(|_| div().into_any_element())
                })
                // Each item spaces itself (see `row`), from the theme's roles.
                .with_row_style(StyleRefinement::default().p_0())
                .size_full()))
            .when(ended, |d| d.child(self.ended_line(cx)))
            .when(self.agent.is_none(), |d| d.children(self.subagents(status, cx)).children(self.todos(working, cx)).children(self.background(cx)).child(self.composer(working, window, cx)))
    }
}

impl ChatView {
    /// The composer, after Paseo's: one card with the images, the text, and a toolbar to attach
    /// images, see the model, and send or stop.
    /// The model, effort and permission-mode dropdowns: what the session runs with, changed on
    /// the running claude (see `Paddock::set_option`). They shrink with the pane: their labels
    /// truncate, then below `theme::COMPOSER_LABELS` only the icons show, the label in a tooltip.
    fn options(&self, touch: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let icons_only = self.width.get() < theme::COMPOSER_LABELS.0;
        let Some(app) = self.app.upgrade() else { return vec![] };
        let Some(s) = app.read(cx).session(&self.session).cloned() else { return vec![] };
        let from_static = |list: &[(Option<&str>, &str)]| -> Vec<(Option<String>, String)> {
            list.iter().map(|(v, l)| (v.map(String::from), (*l).to_string())).collect()
        };
        let active_model = s.model.clone().or_else(|| self.transcript.model.clone());
        let active_effort = s.effort.clone().or_else(|| self.transcript.effort.clone());
        let models = if self.transcript.models.is_empty() {
            from_static(s.agent.models())
        } else {
            let live = self.transcript.models.iter().map(|(v, l)| (Some(v.clone()), l.clone()));
            if active_model.is_some() {
                live.collect()
            } else {
                std::iter::once((None, "Default model".to_string())).chain(live).collect()
            }
        };
        let efforts = if self.transcript.efforts.is_empty() {
            from_static(s.agent.efforts())
        } else {
            let live = self.transcript.efforts.iter().map(|(v, l)| (Some(v.clone()), l.clone()));
            if active_effort.is_some() {
                live.collect()
            } else {
                std::iter::once((None, "Default effort".to_string())).chain(live).collect()
            }
        };
        let modes = if self.transcript.modes.is_empty() {
            from_static(s.agent.modes())
        } else {
            self.transcript.modes.iter()
                .map(|(v, l)| ((v != "default").then(|| v.clone()), l.clone()))
                .collect()
        };
        let label = |list: &[(Option<String>, String)], value: &Option<String>| -> String {
            list.iter().find(|(v, _)| v == value).map(|(_, l)| l.clone())
                .or_else(|| value.as_deref().map(model_label))
                .unwrap_or_default()
        };
        let model = label(&models, &active_model);
        let effort = label(&efforts, &active_effort);
        let mode = label(&modes, &s.mode);
        let items = [
            (SessionOption::Model, "model", Some(crate::agent_icon(s.agent)), model, models, active_model, false),
            (SessionOption::Effort, "effort", icons_only.then(|| Icon::new(IconName::Brain)), effort, efforts, active_effort, true),
            (SessionOption::Mode, "mode", Some(Icon::new(IconName::ShieldCheck)), mode, modes, s.mode.clone(), true),
        ];
        items.into_iter().map(|(option, id, icon, text, list, current, muted)| {
            let (app, session) = (self.app.clone(), self.session.clone());
            let mut button = Button::new(id).ghost().xsmall()
                .when(touch && icons_only, |b| b.size(theme::TOUCH_SM))
                .when(touch && !icons_only, |b| b.h(theme::TOUCH_SM).px(theme::TIGHT_GAP));
            if let Some(icon) = icon { button = button.icon(icon); }
            let button = if icons_only { button.tooltip(text) } else { button.label(text) };
            // A Button never shrinks; capped at a box that does, its label truncates.
            let button = button.max_w(relative(1.))
                .when(muted && !icons_only, |b| b.text_color(theme::secondary()))
                .dropdown_menu(move |mut menu, _, _| {
                    for (value, text) in &list {
                        let (app, session, value) = (app.clone(), session.clone(), value.clone());
                        menu = menu.item(menu_item(text.clone(), touch).checked(value == current).on_click(move |_, _, cx| {
                            app.update(cx, |app, cx| app.set_option(&session, option, value.clone(), cx)).ok();
                        }));
                    }
                    menu
                });
            div().min_w_0().flex_shrink(1.).child(button).into_any_element()
        }).collect()
    }

    /// While subagents run, as in Claude Code: a row for the chat itself in its state's colour,
    /// then one per subagent with its type, what it does, its time and its tokens. A click opens
    /// its view. In a narrow pane what it does truncates, then its time and tokens wrap onto a
    /// line the row hides, then its type truncates.
    fn subagents(&self, status: Status, cx: &App) -> Option<Div> {
        let running = self.transcript.running();
        if running.is_empty() { return None }
        let touch = platform::is_touch(cx);
        let now = platform::now_secs();
        let home = self.home(cx);
        let row = |glyph: AnyElement| div().flex().items_center().gap(theme::ICON_GAP).px(theme::TIGHT_GAP).text_sm()
            .child(div().flex_none().w(theme::ICON).flex().justify_center().child(glyph));
        let main = row(theme::status_dot(status).into_any_element())
            .child(div().font_weight(FontWeight::MEDIUM).text_color(theme::status_colour(status)).child("main"));
        let rows = running.into_iter().enumerate().map(|(i, (tool, run))| {
            let mut stats = run.started.map(|s| elapsed(now - s)).into_iter().collect::<Vec<_>>();
            if run.tokens > 0 { stats.push(format!("↓ {} tokens", tokens(run.tokens))) }
            let activity = run.activity.clone().unwrap_or_else(|| tool_summary(&tool.name, &tool.input, &home));
            let (app, session, id) = (self.app.clone(), self.session.clone(), tool.id.clone());
            row(Spinner::new().color(theme::status_colour(Status::Working)).into_any_element())
                .id(("subagent", i)).when(touch, |d| d.min_h(theme::TOUCH_SM).py(theme::TIGHT_GAP))
                .cursor_pointer().rounded(theme::RADIUS_SM).hover(|s| s.bg(theme::surface()))
                .on_click(move |_, window, cx| { app.update(cx, |app, cx| app.open_subagent(&session, &id, window, cx)).ok(); })
                .child(div().flex_1().min_w_0().h(theme::LINE).line_height(theme::LINE).overflow_hidden().flex().flex_wrap().gap_x(theme::ICON_GAP)
                    .child(div().min_w_0().truncate().font_weight(FontWeight::MEDIUM).text_color(theme::secondary()).child(run.kind.clone()))
                    .child(div().flex_1().min_w_0().truncate().text_color(theme::faint()).child(activity))
                    .child(div().flex_none().text_xs().text_color(theme::faint()).child(stats.join(" · "))))
        });
        Some(div().px(theme::CONTENT_PAD).pt(theme::TIGHT_GAP).flex().flex_col().gap(theme::TIGHT_GAP).child(main).children(rows))
    }

    /// The agent's current checklist from its latest `TodoWrite`/`update_steps` call, shown above
    /// the composer while active and collapsed to a summary pill until tapped.
    fn todos(&self, working: bool, cx: &mut Context<Self>) -> Option<Div> {
        let items = &self.transcript.todos;
        let active = items.iter().any(|t| matches!(t.status, TodoStatus::Pending | TodoStatus::InProgress | TodoStatus::Failed));
        if items.is_empty() || (!working && !active) {
            return None;
        }
        let touch = platform::is_touch(cx);
        let icon_color = if items.iter().any(|t| t.status == TodoStatus::Failed) {
            theme::error()
        } else if items.iter().any(|t| t.status == TodoStatus::InProgress) {
            theme::warning()
        } else if items.iter().all(|t| matches!(t.status, TodoStatus::Done | TodoStatus::Skipped)) {
            theme::success()
        } else {
            theme::secondary()
        };
        let summary = todo_summary(items);
        let pill = div().id("todos-pill").min_w_0().max_w_full()
            .h(if touch { theme::TOUCH_SM } else { theme::LINE }).px(theme::ROW_PAD_X)
            .flex().items_center().gap(theme::ICON_GAP).rounded_full().border_1().border_color(theme::divider())
            .bg(if self.todos_open { theme::selected() } else { theme::surface() })
            .when(touch, |d| d.text_sm()).when(!touch, |d| d.text_xs()).text_color(theme::secondary())
            .cursor_pointer().hover(|s| s.bg(theme::selected()))
            .child(Icon::new(IconName::ListTodo).size(if touch { theme::ICON } else { theme::ICON_SM }).text_color(icon_color))
            .child(div().min_w_0().truncate().child(summary))
            .child(Icon::new(if self.todos_open { IconName::ChevronDown } else { IconName::ChevronUp }).size(theme::ICON_XS).text_color(theme::faint()))
            .on_click(cx.listener(|this, _, _, cx| {
                this.todos_open = !this.todos_open;
                cx.notify();
            }));
        let panel = self.todos_open.then(|| {
            div().p(theme::PANEL_PAD).rounded(theme::RADIUS).border_1().border_color(theme::divider()).bg(theme::surface())
                .child(div().max_h(theme::LIST_SM).overflow_y_scrollbar().id("todos-panel")
                    .child(todo_list(items)))
        });
        Some(div().px(theme::CONTENT_PAD).pt(theme::TIGHT_GAP).flex().flex_col().items_start().gap(theme::TIGHT_GAP)
            .child(pill).children(panel.map(|p| p.w_full())))
    }

    /// While shell commands run in the background, as in Claude Code: a pill counting them, its
    /// tooltip listing what each does. In a narrow pane its text truncates. A click opens a panel
    /// under it with each command: what it does, how long it has run, a Stop button, the command
    /// (whole in a tooltip) and the last lines of its output.
    fn background(&self, cx: &mut Context<Self>) -> Option<Div> {
        let shells = self.transcript.background();
        if shells.is_empty() { return None }
        let touch = platform::is_touch(cx);
        let label = match shells.len() { 1 => "1 background task".to_string(), n => format!("{n} background tasks") };
        let lines: Vec<String> = shells.iter().map(|c| c.description.clone()).collect();
        let pill = div().id("background").min_w_0().h(if touch { theme::TOUCH_SM } else { theme::LINE }).px(theme::ROW_PAD_X).flex().items_center()
            .gap(theme::ICON_GAP).rounded_full().border_1().border_color(theme::divider())
            .bg(if self.background_open { theme::selected() } else { theme::surface() })
            .when(touch, |d| d.text_sm()).when(!touch, |d| d.text_xs()).text_color(theme::secondary()).cursor_pointer().hover(|s| s.bg(theme::selected()))
            .child(div().flex_none().size(theme::DOT).rounded_full().bg(theme::info()))
            .child(div().min_w_0().truncate().child(label))
            .on_click(cx.listener(|this, _, _, cx| {
                this.background_open = !this.background_open;
                if this.background_open { this.read_outputs() }
                cx.notify();
            }))
            .when(!self.background_open, |d| d.tooltip(move |window, cx| {
                let lines = lines.clone();
                Tooltip::element(move |_, _| div().flex().flex_col().children(lines.iter().cloned())).build(window, cx)
            }));
        let now = platform::now_secs();
        let entries = shells.iter().enumerate().map(|(i, c)| {
            let output = match self.outputs.get(&c.task) {
                Some(text) if !text.is_empty() => (text.clone(), theme::secondary()),
                _ => ("No output yet".to_string(), theme::faint()),
            };
            let command = c.command.clone();
            let task = c.task.clone();
            div().flex().flex_col().gap(theme::TIGHT_GAP)
                .child(div().flex().items_center().gap(theme::ICON_GAP)
                    .child(div().flex_1().min_w_0().truncate().text_sm().font_weight(FontWeight::MEDIUM).text_color(theme::text())
                        .child(c.description.clone()))
                    .children(c.started.map(|s| div().flex_none().text_xs().text_color(theme::faint()).child(elapsed(now - s))))
                    .child(Button::new(("stop-background", i)).ghost()
                        .when(!touch, |b| b.xsmall())
                        .when(touch, |b| b.h(theme::TOUCH_SM).px(theme::ROW_PAD_X))
                        .label("Stop")
                        .on_click(cx.listener(move |this, _, _, cx| this.stop_background(&task, cx)))))
                .child(div().id(("background-command", i)).min_w_0().truncate().font_family(theme::font_mono()).text_xs().text_color(theme::faint())
                    .child(c.command.lines().next().unwrap_or("").to_string())
                    .tooltip(move |window, cx| Tooltip::new(command.clone()).build(window, cx)))
                .child(div().p(theme::ICON_GAP).rounded(theme::RADIUS_SM).bg(theme::sidebar())
                    .child(div().max_h(theme::LIST_SM).overflow_y_scrollbar().id(("background-output", i))
                        .child(mono(output.0, output.1))))
        });
        let panel = self.background_open.then(|| div().p(theme::PANEL_PAD).rounded(theme::RADIUS).border_1().border_color(theme::divider()).bg(theme::surface())
            .child(div().max_h(theme::LIST).overflow_y_scrollbar().id("background-panel")
                .flex().flex_col().gap(theme::SECTION_GAP).children(entries)));
        Some(div().px(theme::CONTENT_PAD).pt(theme::TIGHT_GAP).flex().flex_col().items_start().gap(theme::TIGHT_GAP)
            .child(pill).children(panel.map(|p| p.w_full())))
    }

    fn read_outputs(&mut self) {
        for c in self.transcript.background() {
            if let Some(path) = &c.output {
                self.client.send(ClientMsg::ReadBackgroundOutput {
                    session: self.session.clone(),
                    task_id: c.task.clone(),
                    path: path.clone(),
                    lines: OUTPUT_LINES,
                });
            }
        }
    }

    /// Asks claude to stop a background command (`stop_task`); it ends as any task does.
    fn stop_background(&mut self, task: &str, cx: &mut Context<Self>) {
        let line = serde_json::json!({"type": "control_request", "request_id": platform::new_uuid(),
            "request": {"subtype": "stop_task", "task_id": task}}).to_string();
        let id = self.session.clone();
        self.app.update(cx, |app, cx| app.send(&id, line, true, cx).ok()).ok();
    }

    /// Under the transcript of an ended chat: "Session ended" and a Resume button.
    fn ended_line(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let touch = platform::is_touch(cx);
        div().px(theme::CONTENT_PAD).pt(theme::TIGHT_GAP).flex().items_center().justify_center().gap(theme::ICON_GAP)
            .text_xs().text_color(theme::faint())
            .child("Session ended")
            .child(Button::new("resume").ghost()
                .when(!touch, |b| b.xsmall())
                .when(touch, |b| b.h(theme::TOUCH_SM).px(theme::ROW_PAD_X))
                .label("Resume").on_click(cx.listener(|this, _, _, cx| {
                let id = this.session.clone();
                this.app.update(cx, |app, cx| app.resume(&id, cx)).ok();
            })))
    }

    fn composer(&self, working: bool, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let touch = platform::is_touch(cx);
        let paste_entity = cx.entity().downgrade();
        let home = self.home(cx);
        let cwd = self.transcript.cwd.as_deref().map(|p| time::tilde(p, &home)).or_else(|| self.app.upgrade()
            .and_then(|app| app.read(cx).session(&self.session).map(|s| time::tilde(&s.cwd, &home)))).unwrap_or_default();
        let empty = self.input.read(cx).value().trim().is_empty() && self.attachments.is_empty();
        let agent_name = self.session_agent(cx).label();
        let hint = self.pending().map(|ix| match &self.transcript.items[ix] {
            Item::Question { .. } => "Enter sends what you type as your answer".to_string(),
            _ => format!("Enter says No and tells {agent_name} what to do instead; Yes sends it as what to do next"),
        });
        let thumbs = self.attachments.iter().enumerate().map(|(i, (mime, bytes))| {
            thumbnail(mime, bytes, i, touch, cx.listener(move |this, _, _, cx| { this.attachments.remove(i); cx.notify() }))
        });
        let action_size = if touch { theme::TOUCH_SM } else { theme::BAR };
        let action = if working && empty {
            div().id("stop").size(action_size).flex_none().rounded_full().flex().items_center().justify_center()
                .cursor_pointer().bg(theme::error()).hover(|s| s.opacity(0.9))
                .on_click(cx.listener(|this, _, _, cx| this.interrupt(cx)))
                .child(div().size(theme::ICON_SM).rounded(theme::RADIUS_XS).bg(gpui_kit::white()))
        } else {
            div().id("send").size(action_size).flex_none().rounded_full().flex().items_center().justify_center()
                .cursor_pointer().bg(if !empty { theme::primary() } else { theme::selected() })
                .hover(|s| s.opacity(0.9))
                .on_click(cx.listener(|this, _, window, cx| this.submit(true, window, cx)))
                .child(Icon::new(IconName::ArrowUp).size(if touch { theme::ICON_LG } else { theme::ICON }).text_color(if !empty { theme::pane() } else { theme::faint() }))
        };
        let commands = self.commands(cx);
        let pick = self.pick.min(commands.len().saturating_sub(1));
        let menu = (!commands.is_empty()).then(|| div().p(theme::TIGHT_GAP).rounded(theme::RADIUS).border_1().border_color(theme::divider())
            .bg(theme::surface()).flex().flex_col()
            .children(commands.into_iter().enumerate().map(|(i, c)| div().id(("command", i)).px(theme::ROW_PAD_X).py(theme::TIGHT_GAP)
                .when(touch, |d| d.min_h(theme::TOUCH).flex().items_center())
                .rounded(theme::RADIUS_SM).text_sm().font_family(theme::font_mono()).cursor_pointer()
                .text_color(if i == pick { theme::text() } else { theme::secondary() })
                .when(i == pick, |d| d.bg(theme::selected())).hover(|s| s.bg(theme::selected()))
                .child(format!("/{c}"))
                .on_click(cx.listener(move |this, _, window, cx| this.complete(&c, window, cx))))));
        let attach = {
            let pick_entity = cx.entity().downgrade();
            let paste_btn_entity = cx.entity().downgrade();
            Button::new("attach")
                .ghost()
                .when(!touch, |b| b.xsmall())
                .when(touch, |b| b.size(theme::TOUCH_SM))
                .icon(Icon::new(IconName::Plus).size(if touch { theme::ICON_LG } else { theme::ICON }).text_color(theme::secondary()))
                .dropdown_menu(move |menu, _, _| {
                    let pick_entity = pick_entity.clone();
                    let paste_btn_entity = paste_btn_entity.clone();
                    menu.item(menu_item("Add image", touch).icon(IconName::ImagePlus).on_click(move |_, _, cx| {
                        pick_entity.update(cx, |this, cx| this.pick_images(cx)).ok();
                    }))
                    .item(menu_item("Paste image", touch).icon(IconName::ClipboardPaste).on_click(move |_, _, cx| {
                        paste_btn_entity.update(cx, |this, cx| this.paste_images(cx)).ok();
                    }))
                })
        };
        let composer_box = div().flex().flex_col().gap(theme::TIGHT_GAP).px(theme::PANEL_PAD).py(theme::ICON_GAP).rounded(theme::RADIUS_XL).border_1()
            .border_color(theme::divider()).bg(theme::surface())
            .when(!self.attachments.is_empty(), |d| d.child(div().flex().gap(theme::ICON_GAP).children(thumbs)))
            .child(Textarea::new(&self.input).appearance(false).on_paste(move |item, _, cx| {
                paste_entity.update(cx, |this, cx| { let took = this.paste(item); cx.notify(); took }).unwrap_or(false)
            }))
            .child(div().h(if touch { theme::TOUCH } else { theme::BAR }).min_w_0().overflow_hidden().flex().items_center().gap(theme::TIGHT_GAP)
                .child(div().flex_none().child(attach))
                .children(self.options(touch, cx))
                .child(div().flex_1().min_w(theme::TIGHT_GAP))
                .child(action));
        #[cfg(target_family = "wasm")]
        let composer_box = {
            let input = self.input.clone();
            let entity = cx.entity().downgrade();
            let app = self.app.clone();
            composer_box.capture_action(move |_: &gpui_kit::component::input::Paste, window, cx| {
                let entity = entity.clone();
                let app = app.clone();
                platform::paste_textarea_web(
                    input.clone(),
                    window,
                    cx,
                    move |images, _, cx| { entity.update(cx, |this, cx| this.attach_images(images, cx)).ok(); },
                    move |cx| { app.update(cx, |app, cx| app.show_error("Clipboard paste requires HTTPS".into(), cx)).ok(); },
                );
            })
        };
        let keyboard_open = platform::touch_keyboard_open(window, cx);
        div().px(theme::CONTENT_PAD).pb(if keyboard_open { theme::TIGHT_GAP } else { theme::PANEL_PAD }).pt(theme::TIGHT_GAP).flex().flex_col().gap(theme::TIGHT_GAP)
            .when_some(hint, |d, h| d.child(div().px(theme::TIGHT_GAP).text_xs().text_color(theme::warning()).child(h)))
            .children(menu)
            .child(composer_box)
            .when(!keyboard_open, |d| d.child(crate::status_line::row(&self.transcript, cwd, platform::now_secs(),
                self.width.get() - 2. * (theme::CONTENT_PAD.0 + theme::TIGHT_GAP.0), window)))
    }
}

impl Drop for ChatView {
    fn drop(&mut self) {
        if self.agent.is_none() {
            self.client.send(ClientMsg::UnsubscribeTranscript { session: self.session.clone() });
        }
    }
}

/// A message on its way to claude: the owner's bubble, faint, with "Pending" until claude takes it
/// in or "Queued" (with Send now / Edit / Drop when the bridge supports queue operations) until the
/// turn ends.
#[allow(clippy::too_many_arguments)]
fn outgoing(
    o: &Outgoing,
    i: usize,
    images: &mut HashMap<usize, CachedImage>,
    app: WeakEntity<Paddock>,
    entity: WeakEntity<ChatView>,
    queue_ops: bool,
    touch: bool,
    room: Rems,
    rem: Pixels,
) -> Div {
    let imgs: Vec<_> = o.images.iter().map(|img| image_el(img, images, app.clone(), room, rem)).collect();
    let footer = if o.queued && queue_ops {
        let (u1, u2, u3) = (o.uuid.clone(), o.uuid.clone(), o.uuid.clone());
        let (e1, e2, e3) = (entity.clone(), entity.clone(), entity);
        let qbtn = |id: (&'static str, usize), icon: IconName, label: &'static str| {
            Button::new(id).ghost()
                .when(!touch, |b| b.xsmall())
                .when(touch, |b| b.h(theme::TOUCH_SM).px(theme::ICON_GAP))
                .icon(icon)
                .label(label)
        };
        div().flex().flex_wrap().items_center().justify_end().gap(theme::TIGHT_GAP)
            .child(div().text_xs().text_color(theme::faint()).pr(theme::TIGHT_GAP).child("Queued"))
            .child(qbtn(("q-now", i), IconName::ArrowUp, "Send now")
                .text_color(theme::primary())
                .on_click(move |_, _, cx| { e1.update(cx, |this, cx| this.send_queued_now(&u1, cx)).ok(); }))
            .child(qbtn(("q-edit", i), IconName::Pencil, "Edit")
                .text_color(theme::secondary())
                .on_click(move |_, window, cx| { e2.update(cx, |this, cx| this.edit_queued(&u2, window, cx)).ok(); }))
            .child(qbtn(("q-drop", i), IconName::Close, "Drop")
                .text_color(theme::secondary())
                .on_click(move |_, _, cx| { e3.update(cx, |this, cx| this.drop_queued(&u3, cx)).ok(); }))
    } else {
        div().text_xs().text_color(theme::faint()).child(if o.queued { "Queued" } else { "Pending" })
    };
    div().px(theme::CONTENT_PAD).py(theme::ROW_PAD_Y).flex().flex_col().items_end().gap(theme::TIGHT_GAP)
        .child(div().max_w(relative(BUBBLE)).px(theme::PANEL_PAD).py(theme::ICON_GAP).rounded(theme::RADIUS).bg(theme::bubble()).opacity(0.6)
            .flex().flex_col().gap(theme::ICON_GAP)
            .children(imgs)
            .when(!o.text.is_empty(), |d| d.child(TextView::markdown(("outgoing", i), o.text.clone()).selectable(true))))
        .child(footer)
}

/// Returns a `TextView` backed by a persistent `TextViewState` cached on `ChatView`, so virtual
/// list scrolling does not re-parse Markdown or re-run syntax highlighting on every re-entry.
fn cached_markdown(
    cache: &mut HashMap<usize, (String, Entity<TextViewState>, Subscription)>,
    ix: usize,
    text: &str,
    cx: &mut Context<ChatView>,
) -> TextView {
    if let Some((cached, state, _)) = cache.get_mut(&ix) {
        if cached != text {
            cached.clear();
            cached.push_str(text);
            state.update(cx, |s, cx| s.set_text(text, cx));
        }
        return TextView::new(state).selectable(true);
    }
    let state = cx.new(|cx| TextViewState::markdown(text, cx));
    let sub = cx.observe(&state, |_, _, cx| cx.notify());
    let view = TextView::new(&state).selectable(true);
    cache.insert(ix, (text.to_string(), state, sub));
    view
}

/// The pasteable images on the clipboard, as (mime type, bytes).
pub fn clipboard_images(item: &ClipboardItem) -> Vec<(String, Vec<u8>)> {
    item.entries().iter().filter_map(|entry| {
        let ClipboardEntry::Image(image) = entry else { return None };
        let fallback = match image.format {
            ImageFormat::Png => "image/png",
            ImageFormat::Jpeg => "image/jpeg",
            ImageFormat::Gif => "image/gif",
            ImageFormat::Webp => "image/webp",
            _ => return None,
        };
        let mime = sniff_image_mime(&image.bytes, fallback);
        Some((mime.into(), image.bytes.clone()))
    }).collect()
}

/// An attached image's thumbnail with a button that runs `remove`.
pub fn thumbnail(mime: &str, bytes: &[u8], i: usize, touch: bool, remove: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Div {
    let format = match sniff_image_mime(bytes, mime) {
        "image/png" => ImageFormat::Png,
        "image/gif" => ImageFormat::Gif,
        "image/webp" => ImageFormat::Webp,
        _ => ImageFormat::Jpeg,
    };
    div().relative().size(if touch { rems(4.75) } else { theme::THUMB }).rounded(theme::RADIUS).overflow_hidden().border_1().border_color(theme::divider())
        .child(img(Arc::new(Image::from_bytes(format, bytes.to_vec()))).size_full().object_fit(ObjectFit::Cover))
        .child(div().id(("remove-image", i)).absolute().top(theme::TIGHT_GAP).right(theme::TIGHT_GAP)
            .size(if touch { theme::AVATAR } else { theme::ICON_LG }).rounded_full()
            .bg(theme::scrim()).flex().items_center().justify_center().cursor_pointer()
            .on_click(remove)
            .child(Icon::new(IconName::Close).size(if touch { theme::ICON_SM } else { theme::ICON_XS }).text_color(theme::text())))
}

/// A subagent's time as Claude Code shows it: `45s`, `3m 5s`, `1h 2m`.
fn elapsed(secs: i64) -> String {
    let secs = secs.max(0);
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {}s", secs / 60, secs % 60),
        _ => format!("{}h {}m", secs / 3600, secs / 60 % 60),
    }
}

/// A line across the chat with `text` in the middle.
fn divider(text: String) -> Div {
    div().px(theme::CONTENT_PAD).py(theme::PANEL_PAD).flex().items_center().gap(theme::ICON_GAP)
        .text_xs().text_color(theme::faint())
        .child(div().flex_1().h(px(1.)).bg(theme::divider()))
        .child(div().flex_none().child(text))
        .child(div().flex_1().h(px(1.)).bg(theme::divider()))
}

fn mono(text: String, color: Hsla) -> Div {
    div().font_family(theme::font_mono()).text_xs().text_color(color).whitespace_normal().child(text)
}

fn todo_list(todos: &[Todo]) -> Div {
    div().flex().flex_col().gap(theme::TIGHT_GAP).children(todos.iter().map(|t| {
        let glyph: AnyElement = match t.status {
            TodoStatus::Done => Icon::new(IconName::CircleCheck).size(theme::ICON_SM).text_color(theme::success()).into_any_element(),
            TodoStatus::InProgress => Icon::new(IconName::LoaderCircle).size(theme::ICON_SM).text_color(theme::warning()).into_any_element(),
            TodoStatus::Failed => Icon::new(IconName::CircleX).size(theme::ICON_SM).text_color(theme::error()).into_any_element(),
            TodoStatus::Skipped => Icon::new(IconName::CircleSlash).size(theme::ICON_SM).text_color(theme::faint()).into_any_element(),
            TodoStatus::Pending => div().size(theme::ICON_XS).rounded_full().border_1().border_color(theme::faint()).into_any_element(),
        };
        let color = match t.status {
            TodoStatus::InProgress => theme::text(),
            TodoStatus::Pending => theme::secondary(),
            TodoStatus::Done | TodoStatus::Skipped => theme::faint(),
            TodoStatus::Failed => theme::error(),
        };
        div().flex().items_start().gap(theme::ICON_GAP).text_sm().text_color(color)
            .child(div().flex_none().w(theme::ICON).h(theme::LINE).flex().items_center().justify_center().child(glyph))
            .child(div().flex_1().min_w_0().when(t.status == TodoStatus::InProgress, |d| d.font_weight(FontWeight::MEDIUM))
                .child(t.title.clone()))
    }))
}

fn tool_input(name: &str, input: &Value, hunks: &[Hunk], cx: &App) -> Div {
    let body = div().flex().flex_col().gap(theme::TIGHT_GAP);
    if !hunks.is_empty() {
        let path = paddock_protocol::chat::file_path(input).unwrap_or("");
        return body.child(diff_view::diff(path, hunks, 1000, cx));
    }
    let todos = parse_todos(name, input);
    if !todos.is_empty() {
        return body.child(todo_list(&todos));
    }
    let text = match name {
        "Bash" => str_of(&input["command"]),
        "run_command" => str_of(&input["CommandLine"]),
        "Agent" | "Task" => str_of(&input["prompt"]),
        "invoke_subagent" => str_of(&input["Prompt"]),
        _ => serde_json::to_string_pretty(input).unwrap_or_default(),
    };
    body.child(mono(clip(&text, 40), theme::secondary()))
}

/// The buttons under a message, shown on hover on desktop and always visible on touch.
fn message_actions(touch: bool) -> Div {
    if touch {
        div().flex().gap(theme::ICON_GAP).opacity(0.75)
    } else {
        div().flex().gap(theme::TIGHT_GAP).opacity(0.).group_hover("message", |s| s.opacity(1.))
    }
}

/// An icon button under a message.
fn action(id: (&'static str, usize), icon: IconName, tooltip: &'static str, touch: bool, on_click: impl Fn(&mut Window, &mut App) + 'static) -> Button {
    Button::new(id).ghost()
        .when(!touch, |b| b.xsmall())
        .when(touch, |b| b.size(theme::ROW))
        .icon(icon).tooltip(tooltip).on_click(move |_, window, cx| on_click(window, cx))
}

fn menu_item(label: impl Into<SharedString>, touch: bool) -> PopupMenuItem {
    let label: SharedString = label.into();
    if touch {
        PopupMenuItem::element(move |_, _| {
            div().h(theme::TOUCH).flex().items_center().text_color(theme::text()).child(label.clone())
        })
    } else {
        PopupMenuItem::new(label)
    }
}

/// A clickable row that opens an item: its glyph, a verb, a name, and an argument in mono or plain.
#[allow(clippy::too_many_arguments)]
fn header_row(id: (&'static str, usize), entity: WeakEntity<ChatView>, ix: usize, glyph: AnyElement, verb: SharedString,
    subject: Option<String>, argument: Option<String>, mono: bool, touch: bool) -> Stateful<Div> {
    div().id(id).flex().gap(theme::ICON_GAP).items_center().text_sm().cursor_pointer()
        .when(touch, |d| d.min_h(theme::TOUCH_SM).py(theme::TIGHT_GAP))
        .rounded(theme::RADIUS_SM).px(theme::TIGHT_GAP).hover(|s| s.bg(theme::surface()))
        .on_click(move |_, window, cx| { entity.update(cx, |this, cx| this.toggle(ix, window, cx)).ok(); })
        .child(div().flex_none().w(theme::ICON).flex().justify_center().child(glyph))
        .child(div().flex_none().text_color(theme::secondary()).font_weight(FontWeight::MEDIUM).child(verb))
        .when_some(subject, |d, s| d.child(div().flex_none().text_color(theme::secondary()).child(s)))
        .when_some(argument.filter(|a| !a.is_empty()), |d, a| d.child(div().min_w_0().truncate().text_color(theme::faint())
            .when(mono, |d| d.font_family(theme::font_mono()).text_xs()).child(a)))
}

fn tool_header(tool: &Tool, ix: usize, entity: WeakEntity<ChatView>, cwd: Option<&Path>, home: &Path, touch: bool) -> Stateful<Div> {
    let look = tool_view::look(&tool.name);
    let glyph = if tool.result.is_none() {
        Spinner::new().color(theme::info()).into_any_element()
    } else {
        Icon::new(if tool_view::is_agent(tool) { IconName::Bot } else { look.icon }).size(theme::ICON_XS).text_color(mark(tool)).into_any_element()
    };
    let path = || paddock_protocol::chat::file_path(&tool.input).map(|p| tool_view::short_path(p, cwd, home));
    let (verb, subject, argument, mono): (SharedString, _, _, _) = match tool.name.as_str() {
        _ if tool_view::is_agent(tool) => (tool.name.clone().into(), None, Some(tool_summary(&tool.name, &tool.input, home)), false),
        "Bash" | "run_command" => (look.done.into(), None, Some(tool_summary(&tool.name, &tool.input, home)), true),
        "Read" | "Edit" | "MultiEdit" | "Write" | "NotebookEdit" | "read_file" | "edit_file" | "write_file" | "write_to_file" =>
            (look.done.into(), None, path(), true),
        "Grep" | "Glob" | "grep_search" | "find_by_name" | "list_dir" => (look.done.into(), None, Some(tool_summary(&tool.name, &tool.input, home)), true),
        "call_mcp_tool" => {
            let server = tool.input["ServerName"].as_str().unwrap_or("");
            let name = tool.input["ToolName"].as_str().unwrap_or("mcp");
            let subj = if server.is_empty() { name.to_string() } else { format!("{server} · {name}") };
            (look.done.into(), Some(subj), None, false)
        }
        _ if look.done == "Called" => (look.done.into(), Some(tool_view::subject(&tool.name)), Some(tool_summary(&tool.name, &tool.input, home)), false),
        _ => (look.done.into(), None, Some(tool_summary(&tool.name, &tool.input, home)), false),
    };
    let verb = if tool.result.is_none() && !tool_view::is_agent(tool) { look.running.into() } else { verb };
    let steps = tool.children.iter().filter(|c| matches!(c, Item::Tool(_))).count();
    let stats = tool_view::edit_stats(tool).filter(|_| tool.result.is_some() && !tool.is_error);
    header_row(("tool", ix), entity, ix, glyph, verb, subject, argument, mono, touch)
        .when_some(stats, |d, (_, added, removed)| d.child(line_counts(added, removed)))
        .when(steps > 0, |d| d.child(div().flex_none().text_xs().text_color(theme::faint())
            .child(format!("· {steps} tool call{}", if steps == 1 { "" } else { "s" }))))
}

/// Lines added and removed: "+3 −1".
fn line_counts(added: usize, removed: usize) -> Div {
    div().flex_none().flex().gap(theme::TIGHT_GAP).font_family(theme::font_mono()).text_xs()
        .child(div().text_color(theme::success()).child(format!("+{added}")))
        .child(div().text_color(theme::error()).child(format!("−{removed}")))
}

/// A tool call's state: running, failed or done.
fn mark(tool: &Tool) -> Hsla {
    match (&tool.result, tool.is_error) {
        (None, _) => theme::info(),
        (Some(_), true) => theme::error(),
        (Some(_), false) => theme::faint(),
    }
}

/// An expanded tool call: its input and its output. A subagent's work shows in its own view
/// (see `ChatView::toggle`).
fn tool_body(tool: &Tool, ix: usize, cx: &App) -> impl IntoElement {
    let mut body = div().ml(theme::NEST).my(theme::TIGHT_GAP).p(theme::ICON_GAP).rounded(theme::RADIUS_SM).bg(theme::sidebar()).flex().flex_col().gap(theme::TIGHT_GAP)
        .child(div().max_h(theme::LIST_SM).overflow_y_scrollbar().id(("tool-input", ix))
            .child(tool_input(&tool.name, &tool.input, &tool_view::hunks(tool), cx)));
    let is_todo = !parse_todos(&tool.name, &tool.input).is_empty();
    if let Some(out) = tool.result.as_ref().filter(|o| !o.is_empty() && (!is_todo || tool.is_error)) {
        body = body.child(div().h(px(1.)).bg(theme::divider()))
            .child(mono(clip(out, 40), if tool.is_error { theme::error() } else { theme::faint() }));
    }
    body
}

/// The "don't ask again" choice in Claude Code's words, built from a request's permission
/// suggestions (all of which it applies): "Yes, and don't ask again for: npm --version".
fn always_label(rules: &Value, home: &Path) -> SharedString {
    let parts: Vec<String> = rules.as_array().into_iter().flatten().flat_map(|r| -> Vec<String> {
        match r["type"].as_str() {
            Some("addRules") => r["rules"].as_array().into_iter().flatten().map(|x| {
                let tool = str_of(&x["toolName"]);
                match (tool.as_str(), x["ruleContent"].as_str()) {
                    ("WebFetch", Some(c)) => format!("don't ask again for {}", c.trim_start_matches("domain:")),
                    ("Read" | "Edit" | "Write", Some(c)) => {
                        let path = c.trim_start_matches('/').trim_end_matches("/**");
                        let path = format!("/{}", path.trim_start_matches('/'));
                        let verb = if tool == "Read" { "reading from" } else { "editing in" };
                        format!("allow {verb} {}", time::tilde(Path::new(&path), home))
                    }
                    ("Bash", Some(c)) => format!("don't ask again for: {c}"),
                    (_, Some(c)) => format!("don't ask again for: {tool}({c})"),
                    (_, None) => format!("don't ask again for {tool}"),
                }
            }).collect(),
            Some("addDirectories") => r["directories"].as_array().into_iter().flatten().filter_map(|d| d.as_str())
                .map(|d| format!("always allow access to {}", time::tilde(Path::new(d), home))).collect(),
            Some("setMode") if r["mode"] == "acceptEdits" => vec!["switch to accept edits".into()],
            Some("setMode") => vec![format!("switch to {} mode", str_of(&r["mode"]))],
            _ => vec![],
        }
    }).collect();
    format!("Yes, and {}", parts.join(", and ")).into()
}

fn describe_rules(rules: &Value, home: &Path) -> String {
    rules.as_array().into_iter().flatten().map(|r| {
        let what = match r["type"].as_str() {
            Some("addRules") => r["rules"].as_array().into_iter().flatten().map(|x| match x["ruleContent"].as_str() {
                Some(c) => format!("{}({c})", str_of(&x["toolName"])),
                None => str_of(&x["toolName"]),
            }).collect::<Vec<_>>().join(", "),
            Some("addDirectories") => format!("access to {}", r["directories"].as_array().into_iter().flatten()
                .filter_map(|d| d.as_str()).map(|d| time::tilde(Path::new(d), home)).collect::<Vec<_>>().join(", ")),
            Some("setMode") => format!("{} mode", str_of(&r["mode"])),
            Some(other) => other.to_string(),
            None => String::new(),
        };
        let where_ = match r["destination"].as_str() {
            Some("localSettings") => "saved in .claude/settings.local.json",
            Some("projectSettings") => "saved in .claude/settings.json",
            Some("userSettings") => "saved in ~/.claude/settings.json",
            _ => "this session",
        };
        format!("{what} ({where_})")
    }).collect::<Vec<_>>().join("; ")
}

fn str_of(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

/// The first `lines` lines of a text, with a count of the rest.
fn clip(text: &str, lines: usize) -> String {
    let total = text.lines().count();
    let mut out: String = text.lines().take(lines).collect::<Vec<_>>().join("\n");
    if total > lines { out += &format!("\n… {} more lines", total - lines) }
    out
}

/// A user bubble's share of the message column (see `item_row`).
const BUBBLE: f32 = 0.85;

/// An image at its own size, scaled down to fit `room` and the caps, keeping its aspect ratio
/// (an `img` keeps its own height when only its width is capped); a click opens it large (see
/// `Paddock::show_image`).
fn to_gpui_image(img_bytes: &ImageBytes) -> Arc<Image> {
    let format = match img_bytes.kind {
        ImageKind::Png => ImageFormat::Png,
        ImageKind::Jpeg => ImageFormat::Jpeg,
        ImageKind::Gif => ImageFormat::Gif,
        ImageKind::Webp => ImageFormat::Webp,
    };
    Arc::new(Image::from_bytes(format, img_bytes.bytes.to_vec()))
}

fn cached_image(cache: &mut HashMap<usize, CachedImage>, img_bytes: &ImageBytes) -> (Arc<Image>, Option<(u32, u32)>) {
    let key = Arc::as_ptr(&img_bytes.bytes) as *const () as usize;
    if let Some(hit) = cache.get(&key)
        && Arc::ptr_eq(&hit.src, &img_bytes.bytes)
    {
        return (hit.image.clone(), hit.size);
    }
    let image = to_gpui_image(img_bytes);
    let size = image::ImageReader::new(std::io::Cursor::new(&image.bytes)).with_guessed_format().ok()
        .and_then(|r| r.into_dimensions().ok()).filter(|&(w, h)| w > 0 && h > 0);
    cache.insert(key, CachedImage { src: img_bytes.bytes.clone(), image: image.clone(), size });
    (image, size)
}

fn image_el(
    img_bytes: &ImageBytes,
    cache: &mut HashMap<usize, CachedImage>,
    app: WeakEntity<Paddock>,
    room: Rems,
    rem: Pixels,
) -> Stateful<Div> {
    let (image, size) = cached_image(cache, img_bytes);
    let big = image.clone();
    let el = match size {
        Some((w, h)) => {
            let (w, h) = (w as f32 / f32::from(rem), h as f32 / f32::from(rem));
            let scale = (room.0 / w).min(theme::IMAGE.0 / w).min(theme::LIST.0 / h).min(1.);
            img(image).w(rems(w * scale)).h(rems(h * scale))
        }
        None => img(image).max_w(theme::IMAGE).max_h(theme::LIST),
    };
    div().id(("image", big.id() as usize)).cursor_pointer()
        .on_click(move |_, window, cx| { app.update(cx, |app, cx| app.show_image(big.clone(), window, cx)).ok(); })
        .child(el.object_fit(ObjectFit::Contain))
}

/// A text button whose label may wrap.
fn button(id: impl Into<ElementId>, label: SharedString, bg: Hsla, touch: bool, on_click: impl Fn(&mut Window, &mut App) + 'static) -> Stateful<Div> {
    let fg = if bg == theme::primary() { theme::pane() } else { theme::text() };
    div().id(id).min_w_0().max_w_full()
        .min_h(if touch { theme::TOUCH } else { theme::CHIP })
        .px(if touch { theme::CONTENT_PAD } else { theme::ROW_PAD_X })
        .py(if touch { theme::ROW_PAD_Y } else { theme::TIGHT_GAP })
        .flex().flex_col().justify_center().rounded(theme::RADIUS_SM)
        .bg(bg).text_color(fg).text_sm().font_weight(FontWeight::MEDIUM).cursor_pointer()
        .hover(|s| s.opacity(0.85))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(div().min_w_0().child(label))
}

/// A small text button.
pub fn pill(id: impl Into<ElementId>, label: &'static str, bg: Hsla, touch: bool, on_click: impl Fn(&mut Window, &mut App) + 'static) -> Stateful<Div> {
    let fg = if bg == theme::primary() { theme::pane() } else { theme::text() };
    div().id(id).flex_none()
        .h(if touch { theme::TOUCH } else { theme::CHIP })
        .px(if touch { theme::CONTENT_PAD } else { theme::ROW_PAD_X })
        .flex().items_center().justify_center().rounded(theme::RADIUS_SM)
        .bg(bg).text_color(fg).text_sm().font_weight(FontWeight::MEDIUM).cursor_pointer()
        .hover(|s| s.opacity(0.85))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(label)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use super::always_label;

    #[test]
    fn always_label_uses_claude_code_wording() {
        let rules = serde_json::json!([
            {"type": "addRules", "behavior": "allow", "destination": "localSettings",
             "rules": [{"toolName": "Bash", "ruleContent": "npm *"}, {"toolName": "WebFetch", "ruleContent": "domain:example.com"}]},
            {"type": "addDirectories", "directories": ["/srv/data"], "destination": "session"},
            {"type": "setMode", "mode": "acceptEdits", "destination": "session"},
        ]);
        assert_eq!(always_label(&rules, Path::new("/home/u")).as_ref(),
            "Yes, and don't ask again for: npm *, and don't ask again for example.com, \
             and always allow access to /srv/data, and switch to accept edits");
    }
}
