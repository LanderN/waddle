//! One session's chat: the transcript as messages, collapsed thinking and tool calls (a
//! subagent's work inside its Agent call), diffs and images, permission requests and questions,
//! and the composer. A subagent's view shows its conversation the same way, read-only.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::input::{IndentInline, Input, InputEvent, InputState, MoveRight, OutdentInline, TextareaState};
use gpui_kit::component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_kit::base::animation::Lerp;
use gpui_kit::base::{SelectableText, TextView, TextViewState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use waddle_protocol::agent::Agent;
use waddle_protocol::chat::{
    Answer, BASH_MODE, Background, ImageBytes, ImageKind, Item, Outgoing, PartialKind, Run, Sender, Shell, Todo, TodoStatus, Tool, Transcript,
    hc_message, is_agent_name, is_file_tool, looks_like_command, parse_todos, todo_summary, tokens,
    tool_summary, tool_target, user_message,
};
use waddle_protocol::model::Status;
use waddle_protocol::review::{self, TurnSummary};
use waddle_protocol::spinner;
use waddle_protocol::time;
use waddle_protocol::timeline::{self, Group, Slot};
use waddle_protocol::wire::ClientMsg;
use serde_json::Value;

use crate::app::Waddle;
use crate::client::Client;
use crate::composer::{self, OptionChoices};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable};

use crate::chat_menu;
use crate::diff_view;
use crate::image_viewer::Spot;
use crate::markdown;
use crate::motion::{self, Arrival};
use crate::platform;
use crate::review_view::omitted_text;
use crate::{theme, ui};
use crate::tool_view::{self, Hunk};

/// Claude Code's own words to Claude when the owner says No to a tool call.
const REJECTED: &str = "The user doesn't want to proceed with this tool use. The tool use was rejected (eg. if it was a file edit, the new_string was NOT written to the file).";
const REJECTED_NOTE: &str = "Note: The user's next message may contain a correction or preference. Pay close attention — if they explain what went wrong or how they'd prefer you to work, consider saving that to memory for future sessions.";

#[derive(Clone)]
pub(crate) struct CachedImage {
    src: Arc<[u8]>,
    pub image: Arc<Image>,
    size: Option<(u32, u32)>,
    pub spot: Arc<Spot>,
}

pub struct ChatView {
    pub session: String,
    /// For a subagent's view: its Agent call's id (see `Transcript::view`).
    agent: Option<String>,
    app: WeakEntity<Waddle>,
    client: Client,
    transcript: Transcript,
    transcript_offset: u64,
    /// Where the loaded transcript starts; the server holds the lines before it (see
    /// `request_history`).
    history_start: u64,
    /// The loaded lines from `history_start`, kept while older history remains so a page can be
    /// parsed in front of them.
    raw: Vec<u8>,
    /// Whether a `LoadTranscriptHistory` is unanswered.
    history_pending: bool,
    scroller: Entity<MessageScrollerState>,
    input: Entity<TextareaState>,
    /// Tool calls, folded runs and thinking blocks the owner opened, by item index.
    open: HashSet<usize>,
    /// Calls inside an open run that the owner opened, by item index.
    open_calls: HashSet<usize>,
    /// Folded runs whose calls are still on their way out, by their first call's index.
    closing: HashSet<usize>,
    /// Rows that came in while the chat was open, by item index, messages on their way to claude,
    /// by uuid, and the text claude is writing.
    arrived: HashMap<usize, Arrival>,
    sent: HashMap<String, Arrival>,
    streamed: Option<Arrival>,
    /// The items that took over from what the partial row showed, by index, with how a message to
    /// claude stood there, and the messages it never takes in; the next frame takes both to fade
    /// that out.
    taken: HashMap<usize, Option<Sending>>,
    dropped: Vec<(String, Option<Rc<Outgoing>>)>,
    /// Counts the times the transcript changed other than by what came in live: what shows then is
    /// just there (see `key`).
    epoch: u32,
    /// The first row to lay out again once what came in has settled (see `settle`).
    unsettled: Option<usize>,
    /// The message the pointer is on, by item index.
    hovered: Option<usize>,
    /// Whether the next chunk brings what was missed while the server was away.
    catching_up: bool,
    /// Which calls fold together, by item index (see `timeline::layout`).
    slots: Vec<Slot>,
    /// Per-turn file change summaries for the main chat (see `waddle_protocol::review::turns`).
    turns: Vec<TurnSummary>,
    /// Turn summary cards whose inline file list is expanded, by turn index.
    open_turn_cards: HashSet<usize>,
    /// Whether pending review comments for this session attach to the next chat message.
    attach_comments: bool,
    /// An open question's picked options, by item and question index.
    picked: HashMap<(usize, usize), Vec<String>>,
    /// An open question's free-text answer, by item and question index.
    other: HashMap<(usize, usize), Entity<InputState>>,
    /// The question an open AskUserQuestion card shows, by item index.
    question_at: HashMap<usize, usize>,
    /// Parsed markdown states cached across virtual-list scrolling, by item index.
    markdown: HashMap<usize, Markdown>,
    /// Decoded GPUI image handles and pixel sizes cached across scroll frames, by source slice ptr.
    images: HashMap<usize, CachedImage>,
    /// Images that markdown names, loaded by the text views (see `markdown::dress`).
    md_images: markdown::Images,
    /// The highlighted entry in the command menu (see `commands`).
    pick: usize,
    /// Images pasted into the composer: mime type and bytes.
    attachments: Vec<(String, Vec<u8>)>,
    /// The content column's width in rems: the pane's, capped by the Chat width setting (see
    /// `theme::width_probe`).
    width: std::rc::Rc<std::cell::Cell<f32>>,
    /// The Chat width the rows were last laid out for (see `SharedSettings::chat_width`).
    chat_width: Option<u32>,
    /// Whether the background commands' panel is open (see `background`).
    background_open: bool,
    /// Whether the live todos panel above the composer is open (see `todos`).
    todos_open: bool,
    /// The last lines of each background command's output, by task id, reread each second
    /// while the panel is open.
    outputs: HashMap<String, String>,
    /// The last auto-title applied from the transcript, to avoid redundant saves.
    applied_title: Option<String>,
    /// Selected repo index in the git status footer/popover for multi-repo tasks.
    selected_repo: Option<usize>,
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
        Agent::Codex => "Message Codex",
    }
}

impl ChatView {
    /// With `agent`, the view of that subagent.
    pub fn new(session: String, agent: Option<String>, initial_agent: Agent, client: Client, app: WeakEntity<Waddle>,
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
        client.send(ClientMsg::SubscribeTranscript { session: session.clone(), from_offset: 0, agent: agent.clone() });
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
        ChatView { session, agent, app, client, transcript, transcript_offset: 0, history_start: 0, raw: Vec::new(), history_pending: false, scroller, input, open: HashSet::new(), open_calls: HashSet::new(), closing: HashSet::new(), arrived: HashMap::new(), sent: HashMap::new(), streamed: None, taken: HashMap::new(), dropped: vec![], epoch: 0, unsettled: None, hovered: None, catching_up: false, slots: Vec::new(), turns: Vec::new(), open_turn_cards: HashSet::new(), attach_comments: true, picked: HashMap::new(), pick: 0,
            other: HashMap::new(), question_at: HashMap::new(), markdown: HashMap::new(), images: HashMap::new(), md_images: Default::default(), attachments: vec![], width: Default::default(), chat_width: None, background_open: false, todos_open: false, outputs: HashMap::new(),
            applied_title: None, selected_repo: None, _tick: tick, _subscription: subscription }
    }

    pub fn reattach(&mut self) {
        self.history_pending = false;
        self.catching_up = true;
        self.client.send(ClientMsg::SubscribeTranscript {
            session: self.session.clone(),
            from_offset: self.transcript_offset,
            agent: self.agent.clone(),
        });
    }

    pub fn apply_transcript_chunk(
        &mut self,
        next_offset: u64,
        reset: bool,
        start: u64,
        data: &str,
        windows: &mut HashMap<String, u64>,
        cx: &mut Context<Self>,
    ) {
        // Only what comes in while the chat is open moves in, not what it opens or catches up with.
        let live = !std::mem::take(&mut self.catching_up) && !reset && self.transcript_offset > 0;
        if !live { self.epoch += 1 }
        if reset {
            self.transcript.reset();
            self.closing.clear();
            self.arrived.clear();
            self.open.clear();
            self.open_calls.clear();
            self.open_turn_cards.clear();
            self.picked.clear();
            self.other.clear();
            self.question_at.clear();
            self.markdown.clear();
            self.images.clear();
            self.todos_open = false;
        }
        if reset || self.transcript_offset == 0 {
            self.history_start = start;
            self.history_pending = false;
            self.raw.clear();
        }
        if self.history_start > 0 { self.raw.extend_from_slice(data.as_bytes()) }
        self.transcript_offset = next_offset;
        let items = self.transcript.view(self.agent.as_deref());
        let before = items.len();
        let running = items.iter().position(|i| matches!(i, Item::Tool(t) if t.result.is_none()));
        let streamed = self.streamed_text().is_some();
        let outbox: Vec<_> = self.transcript.unsent.iter().chain(&self.transcript.outbox).cloned().collect();
        let fed = self.transcript.feed(data.as_bytes());
        self.transcript.share_window(windows);
        if live { self.arrive(before, streamed, outbox) }
        if fed || reset {
            self.relayout();
            let after = self.transcript.view(self.agent.as_deref()).len();
            let touched = if self.agent.is_some() { running } else { self.transcript.touched };
            // A call that joins a folded run changes the run's first row too.
            let from = if reset { 0 } else { timeline::row_start(&self.slots, touched.unwrap_or(before).min(before.saturating_sub(1))) };
            self.scroller.update(cx, |s, cx| {
                if reset {
                    s.reset(after + 1, cx);
                } else {
                    fit_rows(s, after + 1, false, cx);
                    s.remeasure_items(from..after + 1, cx);
                }
            });
            if live { self.settle(from, cx) }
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

    /// The id of what comes and goes in the chat (see `motion::each`): row `ix`'s `name`.
    fn key(&self, name: &'static str, ix: usize) -> ElementId {
        (name, (self.epoch as u64) << 32 | ix as u64).into()
    }

    /// Lays out the rows from `from` on once more when what came in has opened: the list keeps the
    /// height a row had when it left the view.
    fn settle(&mut self, from: usize, cx: &mut Context<Self>) {
        if cx.reduce_motion() { return }
        let waiting = self.unsettled.is_some();
        self.unsettled = Some(self.unsettled.map_or(from, |f| f.min(from)));
        if waiting { return }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(2 * motion::UNFOLD).await;
            this.update(cx, |this, cx| {
                let Some(from) = this.unsettled.take() else { return };
                this.scroller.update(cx, |s, cx| { let rows = s.item_count(); s.remeasure_items(from.min(rows)..rows, cx); });
                cx.notify();
            }).ok();
        }).detach();
    }

    /// Starts the rows that a chunk brought: items from `before` on, and the messages the `outbox`
    /// did not hold. One already on screen, `streamed` or in the outbox, only goes on where it was.
    fn arrive(&mut self, before: usize, mut streamed: bool, outbox: Vec<Outgoing>) {
        self.arrived.retain(|_, a| a.running());
        if self.streamed_text().is_none() { self.streamed = None } else if !streamed { self.streamed = Some(Arrival::now()) }
        let t = &self.transcript;
        let now: HashSet<String> = t.unsent.iter().chain(&t.outbox).map(|o| o.uuid.clone()).collect();
        let (kept, mut left): (Vec<_>, Vec<_>) = outbox.into_iter().partition(|o| now.contains(&o.uuid));
        for (ix, item) in self.transcript.view(self.agent.as_deref()).iter().enumerate().skip(before) {
            let arrival = match item {
                Item::Assistant { .. } if std::mem::take(&mut streamed) => {
                    self.taken.insert(ix, None);
                    None
                }
                Item::User { .. } | Item::Message { .. } if !left.is_empty() => {
                    let o = left.remove(0);
                    self.taken.insert(ix, Some(Sending::of(&o, false, self.transcript.bridge_queue_ops)));
                    self.sent.remove(&o.uuid)
                }
                _ => Some(Arrival::now()),
            };
            if let Some(a) = arrival { self.arrived.insert(ix, a); }
        }
        for id in now {
            if kept.iter().any(|o| o.uuid == id) { continue }
            // Queued messages leave the outbox joined into a new one.
            if left.is_empty() { self.sent.insert(id, Arrival::now()); } else { left.remove(0); }
        }
        self.dropped.extend(left.into_iter().map(|o| (o.uuid.clone(), Some(Rc::new(o)))));
    }

    /// Asks for the page before `history_start`, once the list shows its top row.
    fn request_history(&mut self) {
        if self.history_start == 0 || self.history_pending { return }
        // Nothing of a subagent comes before the call that started it.
        if self.agent.as_deref().and_then(|a| self.transcript.subagent(a)).is_some_and(|t| !t.carried) { return }
        self.history_pending = true;
        self.client.send(ClientMsg::LoadTranscriptHistory { session: self.session.clone(), before: self.history_start, agent: self.agent.clone() });
    }

    /// Parses an older page in front of the loaded lines, keeping the rows on screen in place.
    pub fn apply_transcript_history(
        &mut self,
        start: u64,
        before: u64,
        data: &str,
        windows: &mut HashMap<String, u64>,
        cx: &mut Context<Self>,
    ) {
        if before != self.history_start || start >= before { return }
        let mut raw = data.as_bytes().to_vec();
        raw.append(&mut self.raw);
        let old = self.transcript.view(self.agent.as_deref()).len();
        self.transcript.reset();
        self.transcript.feed(&raw);
        self.transcript.share_window(windows);
        let added = self.transcript.view(self.agent.as_deref()).len().saturating_sub(old);
        self.history_start = start;
        self.history_pending = false;
        self.raw = if start > 0 { raw } else { Vec::new() };
        self.open = self.open.drain().map(|ix| ix + added).collect();
        self.open_calls = self.open_calls.drain().map(|ix| ix + added).collect();
        self.open_turn_cards.clear();
        self.closing.clear();
        self.arrived.clear();
        self.epoch += 1;
        self.relayout();
        self.picked = self.picked.drain().map(|((ix, q), v)| ((ix + added, q), v)).collect();
        self.other = self.other.drain().map(|((ix, q), v)| ((ix + added, q), v)).collect();
        self.question_at = self.question_at.drain().map(|(ix, q)| (ix + added, q)).collect();
        // Kept, as a long text parsed anew draws empty until it is done. A subagent's prompt stays
        // its first row.
        let prompt = self.agent.is_some();
        self.markdown = self.markdown.drain().map(|(ix, m)| (if prompt && ix == 0 { 0 } else { ix + added }, m)).collect();
        self.images.clear();
        let rows = self.transcript.view(self.agent.as_deref()).len() + 1;
        self.scroller.update(cx, |s, cx| {
            fit_rows(s, rows, true, cx);
            s.remeasure(cx);
        });
        cx.notify();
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
    pub(crate) fn agent_running(&self) -> bool {
        self.agent.as_deref().and_then(|a| self.transcript.subagent(a)).is_some_and(|t| t.result.is_none())
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.input.update(cx, |s, cx| s.focus(window, cx));
    }

    /// The keyboard traits the composer asks for.
    pub fn input_config(&self, cx: &App) -> TextInputConfiguration {
        self.input.read(cx).text_input_configuration()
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

    /// Whether the session runs the agent's own CLI (see `Session::cli`). The view then shows the
    /// CLI's live terminal, which takes the input, or once it ran and exited "Session ended"; no
    /// transcript or composer.
    fn cli(&self, cx: &App) -> bool {
        self.agent.is_none() && self.app.upgrade().is_some_and(|a| a.read(cx).session(&self.session).is_some_and(|s| s.cli))
    }

    /// Sends the composer's message. With `queue`, while claude works, the bridge holds it until
    /// the turn ends (see `bridge::release`); a slash command, or a bridge that cannot hold it
    /// (`bridge_queues`), sends it at once. Without `queue` (Ctrl+Enter), the Bash calls claude's
    /// turn waits on also move to the background first, as in Claude Code. Ctrl+Enter with nothing in the
    /// composer sends the queued messages (`send_queued_now`).
    fn submit(&mut self, queue: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_string();
        if text.is_empty() && self.attachments.is_empty() {
            if !queue { self.send_queued_now(None, cx) }
            return;
        }
        // While claude waits on a request, typing answers it, as in Claude Code's own prompts.
        if let Some(ix) = self.pending().filter(|_| !text.is_empty()) {
            self.input.update(cx, |s, cx| s.set_value("", window, cx));
            return self.answer_by_typing(ix, text, window, cx);
        }
        let slash = looks_like_command(&text);
        let steer = !queue && !slash && !text.starts_with('!');
        // Claude Code's bash mode: the bridge runs the command (see `bridge::start_bash`).
        let bash = text.strip_prefix('!').map(str::trim).filter(|c| !c.is_empty() && self.attachments.is_empty())
            .filter(|_| self.session_agent(cx) == Agent::Claude).map(String::from);
        let pending_comments = if self.attach_comments && !slash && bash.is_none() {
            self.app.upgrade().map(|a| a.read(cx).review_comments(&self.session).to_vec()).unwrap_or_default()
        } else {
            vec![]
        };
        let attached = !pending_comments.is_empty();
        let text = if attached {
            let block = review::format_comments(&pending_comments);
            if text.is_empty() { block } else { format!("{text}\n\n{block}") }
        } else {
            text
        };
        let id = self.session.clone();
        if steer { self.background_commands(cx) }
        // A message that could not go stays in the composer; Waddle's error says why.
        if self.app.update(cx, |app, cx| {
            let line = match bash {
                Some(command) => serde_json::json!({"type": "waddle_bash", "command": command}).to_string(),
                None => app.message_line(&id, &self.transcript, &text, &self.attachments, queue && !slash),
            };
            app.send(&id, line, false, cx)
        }).is_ok_and(|sent| sent.is_ok()) {
            if attached {
                self.app.update(cx, |app, cx| app.clear_review_comments(&id, cx)).ok();
            }
            self.attachments.clear();
            self.transcript.suggestion = None;
            self.input.update(cx, |s, cx| s.set_value("", window, cx));
        }
    }

    /// "Send now" on queued message `only`, or with Ctrl+Enter in the empty composer on each in
    /// order, after moving the Bash calls the turn waits on to the background as a steering
    /// message does.
    fn send_queued_now(&mut self, only: Option<&str>, cx: &mut Context<Self>) {
        if self.agent.is_some() { return }
        let mut uuids = sendable_queued(&self.transcript.outbox, self.transcript.bridge_queue_ops);
        uuids.retain(|u| only.is_none_or(|o| o == u));
        if uuids.is_empty() { return }
        self.background_commands(cx);
        let id = self.session.clone();
        for uuid in uuids {
            let line = serde_json::json!({"type": "waddle_queue_now", "uuid": uuid}).to_string();
            self.app.update(cx, |app, cx| app.send(&id, line, true, cx).ok()).ok();
        }
    }

    /// Moves what claude's turn waits on to the background (`background_tasks`): each running Bash
    /// call, like the Background button on its row, and with a running subagent everything, as
    /// Claude Code's ctrl+b does.
    fn background_commands(&self, cx: &mut Context<Self>) {
        if self.agent.is_some() || self.session_agent(cx) != Agent::Claude || self.status(cx) != Status::Working { return }
        let id = self.session.clone();
        let running = || self.transcript.items.iter().filter_map(|i| match i { Item::Tool(t) if t.result.is_none() => Some(t), _ => None });
        if running().any(|t| is_agent_name(&t.name)) {
            self.app.update(cx, |app, cx| app.background(&id, None, cx)).ok();
            return;
        }
        for t in running().filter(|t| t.name == "Bash" && t.id != BASH_MODE) {
            self.app.update(cx, |app, cx| app.background(&id, Some(&t.id), cx)).ok();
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

    /// Adds `text` to the composer at the cursor and focuses it.
    pub fn insert_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| {
            s.insert(text.to_string(), window, cx);
            s.focus(window, cx);
        });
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
        let line = serde_json::json!({"type": "waddle_queue_drop", "uuid": uuid}).to_string();
        let id = self.session.clone();
        self.app.update(cx, |app, cx| app.send(&id, line, true, cx).ok()).ok();
    }

    fn cancel_resume(&mut self, cx: &mut Context<Self>) {
        let line = serde_json::json!({"type": "waddle_resume_cancel"}).to_string();
        let id = self.session.clone();
        self.app.update(cx, |app, cx| app.send(&id, line, true, cx).ok()).ok();
    }

    /// Drops a message claude never took in, also once claude no longer runs (see `Transcript::unsent`).
    fn drop_unsent(&mut self, uuid: &str) {
        self.client.send(ClientMsg::DropUnsent { session: self.session.clone(), uuid: uuid.to_string() });
    }

    fn edit_queued(&mut self, uuid: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(o) = self.transcript.outbox.iter().find(|o| o.queued && o.uuid == uuid) else { return };
        let (text, images) = edit_parts(o);
        self.drop_queued(uuid, cx);
        self.refill_composer(text, images, window, cx);
    }

    fn edit_unsent(&mut self, uuid: &str, window: &mut Window, cx: &mut Context<Self>) {
        let t = &self.transcript;
        let Some(o) = t.unsent.iter().chain(&t.outbox).find(|o| o.uuid == uuid) else { return };
        let (text, images) = edit_parts(o);
        self.drop_unsent(uuid);
        self.refill_composer(text, images, window, cx);
    }

    /// Puts a message's text and images back in the composer, ahead of what it holds.
    fn refill_composer(&mut self, text: String, images: Vec<(String, Vec<u8>)>, window: &mut Window, cx: &mut Context<Self>) {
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
            let queued = serde_json::json!({"type": "waddle_queue", "message": user_message(&note, &[])}).to_string();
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
                    let queued = serde_json::json!({"type": "waddle_queue", "message": user_message(&text, &[])}).to_string();
                    self.app.update(cx, |app, cx| app.send(&id, queued, true, cx).ok()).ok();
                } else {
                    let message = format!("{REJECTED} To tell you how to proceed, the user said:\n{text}\n\n{REJECTED_NOTE}");
                    self.respond(&rid, serde_json::json!({"behavior": "deny", "message": message}), cx);
                }
            }
            Item::Question { request_id, input, .. } => {
                let (rid, input) = (request_id.clone(), input.clone());
                let count = input["questions"].as_array().map_or(0, |q| q.len());
                if let Some(qi) = (0..count).find(|&qi| !self.answered(ix, qi, cx)) {
                    let other = self.other_input(ix, qi, window, cx);
                    other.update(cx, |s, cx| s.set_value(text, window, cx));
                }
                match (0..count).find(|&qi| !self.answered(ix, qi, cx)) {
                    Some(qi) => { self.question_at.insert(ix, qi); }
                    None => self.answer_questions(ix, &rid, &input, cx),
                }
                cx.notify();
            }
            _ => {}
        }
    }

    fn answered(&self, ix: usize, qi: usize, cx: &App) -> bool {
        !self.answer_text(ix, qi, cx).is_empty()
    }

    /// A question's answer as the card shows it: the typed answer, or the picked labels.
    fn answer_text(&self, ix: usize, qi: usize, cx: &App) -> String {
        let typed = self.other.get(&(ix, qi)).map(|i| i.read(cx).value().trim().to_string()).unwrap_or_default();
        if !typed.is_empty() { return typed }
        self.picked.get(&(ix, qi)).map(|p| p.iter().map(|l| option_name(l)).collect::<Vec<_>>().join(", ")).unwrap_or_default()
    }

    fn other_input(&mut self, ix: usize, qi: usize, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        self.other.entry((ix, qi)).or_insert_with(|| cx.new(|cx| InputState::new(window, cx).placeholder("Something else")
            .autocorrect(true).autocapitalize(Autocapitalize::Sentences))).clone()
    }

    /// An open AskUserQuestion card: a tab per question, the shown question's options as a
    /// numbered list with a free-text answer last. Picking an option of a single-choice question
    /// moves to the next question; Send answers needs an answer to every question.
    fn question_card(&mut self, ix: usize, request_id: &str, input: &Value, touch: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity().downgrade();
        let questions = input["questions"].as_array().cloned().unwrap_or_default();
        let count = questions.len();
        let cur = self.question_at.get(&ix).copied().unwrap_or(0).min(count.saturating_sub(1));
        let done = (0..count).filter(|&qi| self.answered(ix, qi, cx)).count();
        let goto = |e: &WeakEntity<Self>, qi: usize| {
            let e = e.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| { e.update(cx, |this, cx| { this.question_at.insert(ix, qi); cx.notify() }).ok(); }
        };

        let tabs = div().flex().flex_wrap().gap_x(theme::TIGHT_GAP).border_b_1().border_color(theme::divider())
            .children(questions.iter().enumerate().map(|(qi, q)| {
                let answer = self.answer_text(ix, qi, cx);
                let on = qi == cur;
                div().id(("question-tab", ix * 100 + qi)).min_w_0().flex().gap(theme::TIGHT_GAP).items_center()
                    .px(theme::ICON_GAP).py(theme::TIGHT_GAP).when(touch, |d| d.min_h(theme::TOUCH_SM))
                    .border_b_2().border_color(if on { theme::warning() } else { transparent_black() })
                    .text_xs().text_color(if on { theme::text() } else { theme::faint() }).cursor_pointer()
                    .hover(|s| s.text_color(theme::text()))
                    .on_click(goto(&entity, qi))
                    .when(!answer.is_empty(), |d| d.child(Icon::new(IconName::Check).size(theme::ICON_XS).text_color(theme::success())))
                    .child(div().flex_none().child(str_of(&q["header"])))
                    .when(!on && !answer.is_empty(), |d| d.child(div().min_w_0().max_w(rems(10.)).truncate().text_color(theme::secondary()).child(answer)))
            }));

        if questions.is_empty() { return div().into_any_element() }
        let steps: Vec<_> = motion::each(self.key("step", ix), [(cur.to_string().into(), cur)], window, cx).into_iter().filter_map(|(qi, fold)| {
            let step = questions.get(qi).map(|q| self.question_step(ix, qi, count, q, touch, window, cx));
            fold.show(|| div().children(step))
        }).collect();
        let (rid, inp) = (request_id.to_string(), input.clone());
        let (e_send, e_skip) = (entity.clone(), entity.clone());
        let (rid2, inp2) = (rid.clone(), inp.clone());
        let send = done == count || cur + 1 == count;
        let foot = div().flex().gap(theme::ICON_GAP).items_center()
            .child(div().flex_1().text_xs().text_color(theme::faint()).child(format!("{done} of {count} answered")))
            .child(button(("skip", ix), "Skip", None, touch, move |w, cx| {
                e_skip.update(cx, |this, cx| this.answer(&rid2, &inp2, false, None, w, cx)).ok();
            }))
            .child(if !send {
                button(("next-question", ix), "Next", Some(theme::primary()), touch, { let e = entity.clone(); move |_, cx| {
                    e.update(cx, |this, cx| { this.question_at.insert(ix, cur + 1); cx.notify() }).ok();
                }})
            } else if done < count {
                button(("send-answers", ix), "Send answers", Some(theme::primary()), touch, |_, _| {}).opacity(0.4).cursor_default()
            } else {
                button(("send-answers", ix), "Send answers", Some(theme::primary()), touch, move |_, cx| {
                    e_send.update(cx, |this, cx| this.answer_questions(ix, &rid, &inp, cx)).ok();
                })
            });

        div().min_w_0().p(theme::PANEL_PAD).pt(theme::TIGHT_GAP).rounded(theme::card_radius()).border_1().border_color(theme::warning())
            .flex().flex_col().gap(theme::ICON_GAP)
            .child(tabs)
            .child(div().flex().flex_col().children(steps))
            .child(foot)
            .into_any_element()
    }

    /// Question `cur` of the card's `count`, and its options.
    #[allow(clippy::too_many_arguments)]
    fn question_step(&mut self, ix: usize, cur: usize, count: usize, q: &Value, touch: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let entity = cx.entity().downgrade();
        let multi = q["multiSelect"] == true;
        let picked = self.picked.get(&(ix, cur)).cloned().unwrap_or_default();
        let opts = q["options"].as_array().cloned().unwrap_or_default();
        let key = |text: String| div().flex_none().w(theme::ICON).text_xs().font_family(theme::font_mono()).text_color(theme::faint()).child(text);
        let rows = opts.iter().enumerate().map(|(oi, o)| {
            let label = str_of(&o["label"]);
            let on = picked.contains(&label);
            let description = str_of(&o["description"]);
            let e = entity.clone();
            let l = label.clone();
            div().id(("option", ix * 1000 + cur * 100 + oi)).min_w_0().flex().gap(theme::ICON_GAP).items_start()
                .px(theme::ICON_GAP).py(if touch { theme::ROW_PAD_Y } else { theme::TIGHT_GAP }).when(touch, |d| d.min_h(theme::TOUCH))
                .rounded(theme::RADIUS_SM).cursor_pointer()
                .child(motion::light(on, true, theme::in_pane(theme::selected()), theme::RADIUS_SM))
                .on_click(move |_, _, cx| { e.update(cx, |this, cx| {
                    let p = this.picked.entry((ix, cur)).or_default();
                    if let Some(at) = p.iter().position(|x| *x == l) { p.remove(at); }
                    else if multi { p.push(l.clone()); }
                    else {
                        *p = vec![l.clone()];
                        if cur + 1 < count { this.question_at.insert(ix, cur + 1); }
                    }
                    cx.notify();
                }).ok(); })
                .child(key(if on { "●".into() } else { (oi + 1).to_string() }).when(on, |d| d.text_color(theme::text())))
                .child(div().min_w_0().flex_1().flex().flex_col()
                    .child(div().flex().gap(theme::ICON_GAP).items_center()
                        .child(div().min_w_0().flex_1().text_sm().text_color(theme::text()).child(option_name(&label).to_string()))
                        .when(is_recommended(&label), |d| d.child(div().flex_none().px(theme::ICON_GAP).rounded_full().border_1()
                            .border_color(theme::success().opacity(0.45)).text_xs().text_color(theme::success()).child("recommended"))))
                    .when(!description.is_empty() && description != label, |d| d.child(
                        div().min_w_0().text_xs().text_color(theme::faint()).child(description))))
        }).collect::<Vec<_>>();
        let other = self.other_input(ix, cur, window, cx);
        let other_row = div().min_w_0().flex().gap(theme::ICON_GAP).items_center().px(theme::ICON_GAP)
            .child(key((opts.len() + 1).to_string()))
            .child(ui::field(Input::new(&other), other.read(cx).text_input_configuration(), theme::CAPSULE).min_w_0().flex_1());

        div().flex().flex_col().gap(theme::ICON_GAP)
            .child(div().min_w_0().pt(theme::TIGHT_GAP).text_sm().text_color(theme::text()).child(str_of(&q["question"]))
                .when(multi, |d| d.child(div().text_xs().text_color(theme::faint()).child("Pick any"))))
            .child(div().min_w_0().flex().flex_col().gap(theme::ROW_GAP).children(rows).child(other_row))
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
        // A failed answer shows as Waddle's error.
        self.app.update(cx, |app, cx| app.send(&id, line, true, cx).ok()).ok();
    }

    pub(crate) fn attach_images(&mut self, images: Vec<(String, Vec<u8>)>, cx: &mut Context<Self>) {
        if images.is_empty() { return }
        self.attachments.extend(images);
        cx.notify();
    }

    /// Opens or closes an item; for the first call of a folded run, the whole run (see
    /// `timeline::layout`).
    fn toggle(&mut self, ix: usize, cx: &mut Context<Self>) {
        let closed = self.open.remove(&ix);
        if !closed { self.open.insert(ix); }
        self.closing.remove(&ix);
        let end = match self.slots.get(ix) { Some(Slot::Head { end, .. }) => *end, _ => ix + 1 };
        if closed && end > ix + 1 && !cx.reduce_motion() { self.closing.insert(ix); }
        self.unfold(ix..end, cx);
    }

    /// Lays out `rows` as they open or close, and once more when they are done: the list keeps the
    /// height a row had when it left the view. The first frame can take its time, so it waits longer
    /// than they do.
    fn unfold(&mut self, rows: std::ops::Range<usize>, cx: &mut Context<Self>) {
        self.scroller.update(cx, |s, cx| { s.remeasure_items(rows.clone(), cx); });
        cx.notify();
        if cx.reduce_motion() { return }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(2 * motion::UNFOLD).await;
            this.update(cx, |this, cx| {
                this.closing.remove(&rows.start);
                this.scroller.update(cx, |s, cx| { s.remeasure_items(rows, cx); });
                cx.notify();
            }).ok();
        }).detach();
    }

    /// Whether the calls of the folded run at `head` still show: it is open or closing.
    fn run_shows(&self, head: usize) -> bool {
        self.open.contains(&head) || self.closing.contains(&head)
    }

    /// Opens or closes one call's input and output inside an open run.
    fn toggle_call(&mut self, ix: usize, cx: &mut Context<Self>) {
        if !self.open_calls.remove(&ix) { self.open_calls.insert(ix); }
        self.unfold(ix..ix + 1, cx);
    }

    /// Recomputes which calls fold together after the transcript changed.
    fn relayout(&mut self) {
        self.slots = timeline::layout(self.transcript.view(self.agent.as_deref()));
        if self.agent.is_none() {
            self.turns = review::turns(&self.transcript);
        }
    }

    /// Returns the finished turn whose change summary card renders directly under row `ix`.
    fn turn_card_at(&self, ix: usize) -> Option<&TurnSummary> {
        if self.agent.is_some() {
            return None;
        }
        self.turns.iter().find(|t| {
            if !t.finished || !t.changed() {
                return false;
            }
            let anchor = match self.slots.get(t.anchor_item) {
                Some(Slot::Member { head }) if !self.run_shows(*head) => *head,
                _ => t.anchor_item,
            };
            anchor == ix
        })
    }

    fn toggle_turn_card(&mut self, turn_index: usize, anchor_ix: usize, cx: &mut Context<Self>) {
        if !self.open_turn_cards.remove(&turn_index) {
            self.open_turn_cards.insert(turn_index);
        }
        self.unfold(anchor_ix..anchor_ix + 1, cx);
    }

    /// Whether the rail runs on from row `ix` to the rows shown above and below it.
    fn links(&self, ix: usize, working: bool) -> Links {
        let items = self.transcript.view(self.agent.as_deref());
        let visible = |i: usize| !timeline::hidden(&items[i])
            && match self.slots.get(i) { Some(Slot::Member { head }) => self.run_shows(*head), _ => true };
        let up = (0..ix.min(items.len())).rev().find(|&i| visible(i)).is_some_and(|i| timeline::on_rail(&items[i]));
        let down = ix < items.len() && match (ix + 1..items.len()).find(|&i| visible(i)) {
            Some(i) => timeline::on_rail(&items[i]),
            None => self.partial_on_rail(working),
        };
        Links { up, down }
    }

    /// Whether the last row starts with a rail row: the working indicator, unless text claude is
    /// writing comes first.
    fn partial_on_rail(&self, working: bool) -> bool {
        self.turn_running(working) && self.streamed_text().is_none() && self.live_row(working).is_none()
    }

    /// The row of the call claude's turn waits on, which then shows the shimmer and the turn's
    /// time in place of the working indicator. None while claude writes a block (it has no row
    /// yet) or waits on a todo update.
    fn live_row(&self, working: bool) -> Option<usize> {
        let p = &self.transcript.partial;
        if !self.turn_running(working) || self.agent.is_none() && !(p.kind == PartialKind::Text && p.text.is_empty()) { return None }
        let items = self.transcript.view(self.agent.as_deref());
        let ix = timeline::running_call(items)?;
        let Item::Tool(t) = &items[ix] else { return None };
        parse_todos(&t.name, &t.input).is_empty().then(|| timeline::row_start(&self.slots, ix))
    }

    /// When the call claude's turn waits on started (see `live_row`).
    fn call_started(&self) -> Option<i64> {
        let items = self.transcript.view(self.agent.as_deref());
        match &items[timeline::running_call(items)?] { Item::Tool(t) => t.started, _ => None }
    }

    /// Whether the working indicator shows: the chat works and, in the main chat, not only for
    /// subagents left running after its turn (the panel above the composer lists those).
    fn turn_running(&self, working: bool) -> bool {
        working && (self.agent.is_some() || !self.transcript.turn_ended)
    }

    /// The text claude is writing in the main chat.
    fn streamed_text(&self) -> Option<&str> {
        let p = &self.transcript.partial;
        (self.agent.is_none() && p.kind == PartialKind::Text && !p.text.is_empty()).then_some(p.text.as_str())
    }

    /// What the working indicator says claude does: the block it is writing, else the latest call
    /// it waits on since its last message, else the turn's spinner verb.
    fn phase(&self) -> String {
        let p = &self.transcript.partial;
        if self.agent.is_none() {
            match &p.kind {
                PartialKind::Thinking => return "Thinking".into(),
                PartialKind::Compacting => return "Compacting".into(),
                PartialKind::Text if !p.text.is_empty() => return "Writing".into(),
                PartialKind::Tool(name) => return tool_phase(name, &p.text),
                PartialKind::Text => {}
            }
        }
        let items = self.transcript.view(self.agent.as_deref());
        match timeline::turn_running_call(items).map(|ix| &items[ix]) {
            Some(Item::Tool(t)) => tool_phase(&t.name, &tool_target(&t.name, &t.input)),
            _ => spinner::verb(&self.transcript.spinner_verbs, self.turn_started().unwrap_or_default()),
        }
    }

    /// When the work the indicator times started: claude's turn, or in a subagent's view its run.
    fn turn_started(&self) -> Option<i64> {
        match &self.agent {
            Some(id) => self.transcript.subagent(id).and_then(|t| t.run.as_ref()?.started),
            None => self.transcript.turn_started,
        }
    }

    /// Whether the pane is too narrow to keep a subagent's description and its time on one line.
    fn narrow(&self) -> bool {
        self.width.get() < 19.
    }

    /// What the text views need to draw markdown images with `room` to spare; `files` as
    /// `markdown::Context::files`.
    fn md(&self, room: Rems, chat: WeakEntity<Self>, files: bool, cx: &App) -> markdown::Context {
        let machine = self.app.upgrade()
            .and_then(|a| a.read(cx).session(&self.session).and_then(|s| s.machine()).map(str::to_string));
        markdown::Context { images: self.md_images.clone(), cwd: self.transcript.cwd.clone(), machine, room, app: self.app.clone(), chat,
            session: self.session.clone(), files }
    }

    /// Where file references in this chat's text resolve, when its files are on this machine and
    /// the window can open them (as the git popover's Open buttons).
    fn roots(&self, cx: &App) -> Option<markdown::Roots> {
        let app = self.app.upgrade()?;
        let app = app.read(cx);
        let session = app.session(&self.session).filter(|s| s.machine().is_none() && app.hooks.open_dir.is_some())?;
        let mut dirs = vec![self.transcript.cwd.clone().unwrap_or_else(|| session.cwd.clone())];
        dirs.extend(app.session_repos(&self.session).into_iter().filter_map(|r| r.path));
        Some(markdown::Roots { dirs, home: app.home().to_path_buf() })
    }

    /// The room an image has in this pane, in rems: `share` of the message column, less `inset`.
    fn image_room(&self, share: f32, inset: f32) -> Rems {
        match self.width.get() {
            0. => rems(f32::MAX),
            w => rems(((w - 2. * theme::CONTENT_PAD.0) * share - inset).max(1.)),
        }
    }

    /// The last row: what claude is writing, the working indicator and the messages on their way to
    /// it.
    #[allow(clippy::too_many_arguments)]
    fn partial_row(&mut self, ix: usize, working: bool, ended: bool, links: Links, rem: Pixels, touch: bool, entity: WeakEntity<Self>, window: &mut Window, cx: &mut App) -> AnyElement {
        let files = self.roots(cx).is_some();
        let room = self.image_room(BUBBLE, 2. * theme::PANEL_PAD.0);
        let md = self.md(room, entity.clone(), files, cx);
        let queue_ops = self.transcript.bridge_queue_ops;
        // A message still on its way when claude ended without saying so (killed) is not sent either.
        let main = self.agent.is_none();
        let t = &self.transcript;
        let unsent = t.unsent.iter().map(|o| (o, Sending::Unsent));
        let outbox = t.outbox.iter().map(|o| (o, Sending::of(o, ended, queue_ops)));
        // Each is there for one frame more, and closes from there.
        let mut dropped = Vec::new();
        self.dropped.retain_mut(|(uuid, o)| {
            if o.is_some() { window.request_animation_frame() }
            let going = motion::maybe(ElementId::from(SharedString::from(format!("dropped-{uuid}"))), o.take(), window, cx);
            going.map(|g| dropped.push(g)).is_some()
        });
        let mut rows: Vec<_> = unsent.chain(outbox).filter(|_| main).collect();
        // Those claude takes in next go before the indicator, where their items come.
        rows.sort_by_key(|(_, state)| *state != Sending::Pending);
        let next = rows.partition_point(|(_, state)| *state == Sending::Pending);
        let peers: Vec<_> = rows.iter().map(|(o, _)| hc_message(&o.text).map(|(from, _)| self.peer(&Sender::Terminal(from.into()), cx))).collect();
        let mut rows: Vec<_> = rows.into_iter().zip(peers)
            .enumerate()
            .map(|(i, ((o, state), peer))| {
                let row = outgoing(o, i, state, peer, &mut self.images, self.app.clone(), entity.clone(), touch, room, rem, &md, window, cx);
                Arrival::show(self.sent.get(&o.uuid), row.into_any_element(), window, cx)
            })
            .collect();
        let gone: Vec<_> = dropped.into_iter().enumerate().filter_map(|(i, (o, fold))| {
            let peer = hc_message(&o.text).map(|(from, _)| self.peer(&Sender::Terminal(from.into()), cx));
            let row = outgoing(&o, usize::MAX - i, Sending::of(&o, ended, queue_ops), peer, &mut self.images, self.app.clone(), entity.clone(), touch, room, rem, &md, window, cx);
            fold.show(|| row)
        }).collect();
        let links = Links { up: links.up && next == 0, ..links };
        let (text, indicator) = self.streaming(ix, working, links, touch, files, entity, window, cx);
        let waiting = rows.split_off(next);
        div().flex().flex_col().pb(theme::PANEL_PAD).children(text).children(rows).children(indicator).children(waiting).children(gone).into_any_element()
    }

    /// The text claude is writing, then while it works the indicator of what it does, unless the
    /// row of the call it waits on shows that (see `live_row`).
    #[allow(clippy::too_many_arguments)]
    fn streaming(&self, ix: usize, working: bool, links: Links, touch: bool, files: bool, entity: WeakEntity<Self>, window: &mut Window, cx: &mut App) -> (Option<AnyElement>, Option<AnyElement>) {
        let md = self.md(self.image_room(1., 0.), entity, files, cx);
        let text = self.streamed_text().map(|t| div().px(theme::CONTENT_PAD).py(theme::ROW_PAD_Y)
            .child(markdown::dress(TextView::markdown(("partial", ix), t.to_string()).selectable(true).motion(motion::streamed()), &md)))
            .map(|t| Arrival::show(self.streamed.as_ref(), t.into_any_element(), window, cx));
        let links = Links { up: links.up && text.is_none(), down: false };
        let phase = (self.turn_running(working) && self.live_row(working).is_none()).then(|| (self.phase(), self.turn_started()));
        let indicator = motion::maybe(self.key("indicator", 0), phase, window, cx).and_then(|((phase, started), fold)| {
            // Its first word changes with what claude does; the rest can change with every token.
            let word = phase.split(' ').next().unwrap_or_default().to_string();
            let label = motion::each(self.key("phase", 0), [(word.into(), phase)], window, cx).into_iter()
                .filter_map(|(phase, fold)| fold.over(|| shimmer(div().min_w_0().truncate(), phase)));
            fold.show(|| rail_row(links, touch, Some(dot_orbit()), false, div().min_h(line_h(touch)).flex().items_center().gap(theme::ICON_GAP).text_sm()
                .child(div().relative().min_w_0().children(label))
                .children(started.map(run_time))))
        });
        (text, indicator)
    }

    /// `item_el` with the transcript's right-click menu (see `chat_menu`) and, at the end of a
    /// finished turn that modified files, its change summary card.
    fn item_row(&mut self, ix: usize, working: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let row = self.item_el(ix, working, window, cx);
        // A group's head row stands for all its calls, so it copies none of them whole.
        let head = matches!(self.slots.get(ix), Some(Slot::Head { .. }));
        let source = self.transcript.view(self.agent.as_deref()).get(ix).filter(|_| !head).and_then(copy_source);
        let view = self.markdown.get(&ix).map(|m| (m.state.clone(), m.shown.clone()));
        let row = Arrival::show(self.arrived.get(&ix), chat_menu::wrap(row, source, view), window, cx);
        let turn = self.turn_card_at(ix).map(|t| t.index);
        let Some((turn, fold)) = motion::maybe(self.key("turn-card", ix), turn, window, cx) else { return row };
        let Some(turn) = self.turns.iter().find(|t| t.index == turn) else { return row };
        let card = self.turn_summary_card(ix, turn, window, cx);
        div().flex().flex_col().child(row).children(fold.show(|| card)).into_any_element()
    }

    /// End-of-turn summary card (`1 file changed +2 -2 >   [Review]`): clicking the left side
    /// toggles the inline list of changed files; clicking Review (or a file) opens the Review pane
    /// filtered to that turn.
    fn turn_summary_card(&self, anchor_ix: usize, turn: &TurnSummary, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let touch = platform::is_touch(cx);
        let (count, added, removed) = turn.totals();
        let label = format!("{count} file{} changed", if count == 1 { "" } else { "s" });
        let expanded = self.open_turn_cards.contains(&turn.index);
        let turn_idx = turn.index;
        let fold = motion::fold(("turn-files", turn_idx), expanded, window, cx);
        let turned = motion::turned(format!("turn-{turn_idx}"), expanded, window, cx);
        let entity = cx.entity().downgrade();
        let app = self.app.clone();
        let session = self.session.clone();
        let turn_id = turn.id.clone();
        let cwd = self.transcript.cwd.as_deref();
        let home = self.home(cx);

        let notices: Vec<String> = omitted_text(turn.omitted).into_iter()
            .chain(turn.unrecorded.then(|| review::UNRECORDED.into())).chain(review::earlier_notice(&turn.repos)).collect();
        let notices = (!notices.is_empty()).then(|| div().flex_1().min_w_0().text_xs().text_color(theme::warning()).children(notices.into_iter().map(|n| div().child(n))));
        let (alone, below) = if turn.files.is_empty() { (notices, None) } else { (None, notices) };

        let header = div()
            .flex()
            .items_center()
            .gap(theme::ICON_GAP)
            .pl(theme::PANEL_PAD)
            // As far from the edge as above and below it, so Review follows the card's corner.
            .pr(if touch { theme::ROW_PAD_Y } else { theme::TIGHT_GAP })
            .py(if touch { theme::ROW_PAD_Y } else { theme::TIGHT_GAP })
            .children(alone)
            .when(!turn.files.is_empty(), |d| d.child(
                div()
                    .id(("turn-summary-toggle", turn_idx))
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .min_h(if touch { theme::TOUCH_SM } else { theme::LINE })
                    .flex()
                    .items_center()
                    .gap(theme::ICON_GAP)
                    .cursor_pointer()
                    .on_click(move |_, _, cx| {
                        entity.update(cx, |this, cx| this.toggle_turn_card(turn_idx, anchor_ix, cx)).ok();
                    })
                    .child(div().min_w_0().truncate().text_sm().text_color(theme::secondary()).child(label))
                    .child(ui::line_counts(added, removed))
                    .child(
                        Icon::new(IconName::ChevronRight)
                            .size(theme::ICON_SM)
                            .rotate(turned)
                            .flex_none()
                            .text_color(theme::faint()),
                    ),
            ))
            .child(
                ui::small_button(("turn-review-btn", turn_idx), IconName::FileDiff, "Review", cx)
                    .when(touch, |b| b.h(theme::TOUCH_SM).px(theme::ROW_PAD_X))
                    .on_click(move |_, window, cx| {
                        app.update(cx, |app, cx| app.open_review(&session, Some(turn_id.clone()), None, window, cx)).ok();
                    }),
            );

        let file_rows = fold.show(|| {
            let row = |i: usize, path: Option<String>| {
                let (app, session, turn_id) = (self.app.clone(), self.session.clone(), turn.id.clone());
                ui::list_row(("turn-file", turn_idx * (TURN_FILES + 1) + i), false)
                    .min_h(if touch { theme::TOUCH_SM } else { theme::LINE })
                    // With the list's own padding, the text lines up with the card's header.
                    .px(Rems(theme::PANEL_PAD.0 - theme::TIGHT_GAP.0))
                    .items_center()
                    .on_click(move |_, window, cx| {
                        app.update(cx, |app, cx| app.open_review(&session, Some(turn_id.clone()), path.clone(), window, cx)).ok();
                    })
            };
            let groups = review::by_repo(&turn.files, &turn.repos);
            // The chat's own repo alone needs no heading.
            let headed = groups.len() > 1 || groups.iter().any(|(repo, _)| repo.is_some_and(|r| !cwd.is_some_and(|c| c.starts_with(r))));
            let mut rows: Vec<AnyElement> = vec![];
            let mut listed = 0;
            for (repo, files) in groups {
                if listed == TURN_FILES { break }
                if headed {
                    let (added, removed) = files.iter().fold((0, 0), |(a, r), f| (a + f.added, r + f.removed));
                    rows.push(div().flex().items_center().gap(theme::ICON_GAP)
                        .min_h(if touch { theme::TOUCH_SM } else { theme::LINE })
                        .px(Rems(theme::PANEL_PAD.0 - theme::TIGHT_GAP.0))
                        .when(listed > 0, |d| d.mt(theme::ICON_GAP))
                        .child(div().flex_1().min_w_0().truncate().text_xs().font_weight(FontWeight::MEDIUM).text_color(theme::secondary())
                            .child(repo.map_or("Other files".into(), |r| time::tilde(Path::new(r), &home))))
                        .child(ui::line_counts(added, removed))
                        .into_any_element());
                }
                for f in files.into_iter().take(TURN_FILES - listed) {
                    let short = tool_view::short_path(&f.path, repo.filter(|_| headed).map(Path::new).or(cwd), &home);
                    rows.push(row(listed, Some(f.path.clone())).child(ui::file_label(&short, f.status, (!f.binary).then_some((f.added, f.removed)), 0)).into_any_element());
                    listed += 1;
                }
            }
            let more = turn.files.len().saturating_sub(TURN_FILES);
            let more = (more > 0).then(|| row(TURN_FILES, None).text_sm().text_color(theme::secondary())
                .child(format!("{more} more file{}", if more == 1 { "" } else { "s" })));
            div()
                .border_t_1()
                .border_color(theme::divider())
                .p(theme::TIGHT_GAP)
                .flex()
                .flex_col()
                .children(rows)
                .children(more)
        });

        div()
            .px(theme::CONTENT_PAD)
            .pt(theme::TIGHT_GAP)
            .pb(theme::ROW_PAD_Y)
            .child(ui::card(
                div().flex().flex_col().overflow_hidden().child(header)
                    .children(below.map(|o| o.px(theme::PANEL_PAD).pb(theme::TIGHT_GAP)))
                    .children(file_rows),
                theme::card_radius(),
            ))
            .into_any_element()
    }

    fn item_el(&mut self, ix: usize, working: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let home = self.home(cx);
        let touch = platform::is_touch(cx);
        let bubble_room = self.image_room(BUBBLE, 2. * theme::PANEL_PAD.0);
        let tool_room = self.image_room(1., RAIL_INSET.0);
        let rem = window.rem_size();
        let entity = cx.entity().downgrade();
        if ix == 0 { self.request_history() }
        let links = self.links(ix, working);
        let live = (self.live_row(working) == Some(ix)).then(|| self.call_started());
        let session_ended = self.status(cx) == Status::Ended;
        let taken = self.taken.remove(&ix);
        let (fresh, taken) = (taken.is_some(), taken.flatten());
        let Some(item) = self.transcript.view(self.agent.as_deref()).get(ix) else {
            let ended = self.ended(cx);
            return self.partial_row(ix, working, ended, links, rem, touch, entity, window, cx);
        };
        let cwd = self.transcript.cwd.as_deref();
        match self.slots.get(ix).copied().unwrap_or(Slot::Single) {
            Slot::Single => {}
            slot => {
                let run = match slot { Slot::Member { head } => head, _ => ix };
                let fold = motion::fold(("run", ix), self.open.contains(&run), window, cx);
                let Item::Tool(tool) = item else { return div().into_any_element() };
                let call = (!fold.shut()).then(|| call_block(tool, ix, self.open_calls.contains(&ix), entity.clone(), cwd, &home, touch, window, cx)
                    .children(tool.images.iter().map(|i| div().pt(theme::TIGHT_GAP).child(image_el(i, &mut self.images, self.app.clone(), tool_room, rem)))));
                let Slot::Head { group, end } = slot else {
                    return div().children(call.and_then(|c| fold.show(|| rail_row(links, touch, None, true, c)))).into_any_element();
                };
                let items = self.transcript.view(self.agent.as_deref());
                let tools: Vec<&Tool> = items[ix..end].iter().filter_map(|i| match i { Item::Tool(t) => Some(t), _ => None }).collect();
                let running = tools.iter().any(|t| t.result.is_none());
                let waiting = tools.iter().find(|t| t.result.is_none()).is_some_and(|t| t.waiting);
                let head = rail_head(("group", ix), entity, ix, touch);
                let (icon, head) = match group {
                    Group::Explore => (IconName::Search, head
                        .child(if waiting { up_next() } else { live_verb(if running { "Exploring" } else { "Explored" }, live.is_some(), theme::text()) })
                        .child(arg_el(timeline::explore_label(tools.iter().copied()), false))),
                    Group::Edit => {
                        let (files, added, removed) = timeline::edit_totals(tools.iter().copied());
                        let count = format!("{files} file{}", if files == 1 { "" } else { "s" });
                        let head = if waiting { head.child(up_next()).child(arg_el(count, false)) }
                            else { head.child(live_verb(format!("{} {count}", if running { "Editing" } else { "Edited" }), live.is_some(), theme::text())) };
                        (IconName::FilePen, head.child(ui::line_counts(added, removed)))
                    }
                };
                let time = motion::maybe(self.key("time", ix), live.flatten(), window, cx).and_then(|(s, fold)| fold.show_across(|| run_time(s)));
                let head = head.when_some(time, |d, t| d.child(div().flex_1()).child(t));
                return rail_row(links, touch, Some(dot_icon(icon, None)), false, div().flex().flex_col().child(head).children(call.and_then(|c| fold.show(|| c))))
                    .into_any_element();
            }
        }
        match item {
            Item::User { text, images } => {
                let (copy, edit) = (text.clone(), text.clone());
                let imgs: Vec<_> = images.iter().map(|i| image_el(i, &mut self.images, self.app.clone(), bubble_room, rem)).collect();
                let roots = self.roots(cx);
                let md = self.md(bubble_room, entity.clone(), roots.is_some(), cx);
                let body = (!text.is_empty()).then(|| markdown::dress(cached_markdown(&mut self.markdown, ix, text, roots, cx), &md));
                let stood = self.stood(ix, taken, window, cx);
                let faint = stood.as_ref().map_or(0., |(_, fold)| fold.level());
                message_row(ix, cx).px(theme::CONTENT_PAD).py(theme::ROW_PAD_Y).flex().flex_col().items_end().child(
                    bubble().opacity(1.0.lerp(&ON_ITS_WAY, faint))
                        .children(imgs)
                        .children(body)
                        .child(theme::highlight(theme::card_radius())))
                    .children(stood.and_then(|(s, fold)| fold.show(|| div().pt(theme::TIGHT_GAP).flex().justify_end().child(s.label()))))
                    .when(!text.is_empty(), |d| d.child(self.message_actions(ix, touch, fresh, window, cx)
                        .child(copy_action(ix, copy, touch, window, cx))
                        .when(self.agent.is_none(), |d| d.child(action(("edit", ix), IconName::Pencil, "Edit", touch, move |window, cx| {
                            entity.update(cx, |this, cx| this.input.update(cx, |s, cx| { s.set_value(edit.clone(), window, cx); s.focus(window, cx) })).ok();
                        })))))
                    .into_any_element()
            }
            Item::Assistant { text, summary } => {
                let copy = text.clone();
                let roots = self.roots(cx);
                let md = self.md(self.image_room(1., 0.), entity.clone(), roots.is_some(), cx);
                let body = markdown::dress(cached_markdown(&mut self.markdown, ix, text, roots, cx), &md);
                // Markdown text takes no colour of its own, so the mark gets its own line.
                message_row(ix, cx).px(theme::CONTENT_PAD).py(theme::ROW_PAD_Y).flex().flex_col()
                    .child(body)
                    .when(*summary, |d| d.child(div().text_sm().text_color(theme::faint()).child("summary")))
                    .child(self.message_actions(ix, touch, fresh, window, cx)
                        .child(copy_action(ix, copy, touch, window, cx)))
                    .into_any_element()
            }
            Item::Thinking { text } => {
                let fold = motion::fold(("thinking", ix), self.open.contains(&ix), window, cx).from(theme::LINE.to_pixels(rem));
                let line = div().id(("thinking", ix)).min_h(line_h(touch)).flex().items_center().cursor_pointer()
                    .text_sm().italic().text_color(theme::faint())
                    .on_click(move |_, _, cx| { entity.update(cx, |this, cx| this.toggle(ix, cx)).ok(); })
                    .child(fold.show(|| div().min_w_0().whitespace_normal().child(text.clone()))
                        .unwrap_or_else(|| div().min_w_0().truncate().child(text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").to_string()).into_any_element()));
                rail_row(links, touch, Some(dot_small()), false, line).into_any_element()
            }
            Item::Tool(tool) if tool_view::is_agent(tool) => {
                let fold = motion::fold(("steps", ix), self.open.contains(&ix), window, cx);
                let now = platform::now_secs();
                let steps = timeline::subagent_steps(tool);
                let secs = tool.duration_ms.map(|ms| (ms / 1000) as i64)
                    .or_else(|| tool.run.as_ref().and_then(|r| r.started).map(|s| now - s));
                let stats: Vec<String> = [(steps > 0).then(|| format!("{steps} step{}", if steps == 1 { "" } else { "s" })), secs.map(elapsed)]
                    .into_iter().flatten().collect();
                let kind = tool.input["subagent_type"].as_str().map(String::from).or_else(|| tool.run.as_ref().map(|r| r.kind.clone()));
                let failed = tool.result.is_some() && tool.is_error;
                let done = || if failed { dot_icon(IconName::Close, Some(theme::error())) } else { dot_icon(IconName::Bot, None) };
                let dot = motion::swap(("dot", ix), tool.result.is_none(), done, dot_orbit, window, cx);
                let below = tool.run.as_ref().and_then(|r| subagent_activity(tool, r))
                    .or_else(|| tool.result.as_deref().and_then(|r| r.lines().map(str::trim).find(|l| !l.is_empty())).map(String::from));
                let below = motion::maybe(self.key("below", ix), below, window, cx);
                let stats = motion::maybe(self.key("stats", ix), (!stats.is_empty()).then(|| stats.join(" · ")), window, cx);
                let head = rail_head(("tool", ix), entity, ix, touch)
                    .when(self.narrow(), |d| d.flex_wrap())
                    .child(div().min_w_0().flex().items_center().gap(theme::ICON_GAP)
                        .child(verb_el(tool_summary(&tool.name, &tool.input, &home), theme::text()).flex_shrink_1().min_w_0().truncate()))
                    .children(kind.map(|k| arg_el(k, false)))
                    .children(stats.and_then(|(s, fold)| fold.show_across(|| right_el(s, theme::faint()))).map(|s| div().ml_auto().child(s)));
                let (app, session, tool_id) = (self.app.clone(), self.session.clone(), tool.id.clone());
                let steps_list = fold.show(|| div().pt(theme::TIGHT_GAP).flex().flex_col()
                    .children(tool.children.iter().filter_map(|c| match c { Item::Tool(t) => Some(t), _ => None }).map(|t| step_line(t, tool_view::background(t, session_ended), cwd, &home)))
                    .when(self.agent.is_none(), |d| d.child(div().pt(theme::TIGHT_GAP).flex().child(ui::ghost_button(Button::new(("open-subagent", ix)))
                        .when(!touch, |b| b.xsmall())
                        .when(touch, |b| b.h(theme::TOUCH_SM).px(theme::ROW_PAD_X))
                        .label("Open")
                        .on_click(move |_, window, cx| { app.update(cx, |app, cx| app.open_subagent(&session, &tool_id, window, cx)).ok(); })))));
                rail_row(links, touch, Some(dot), false, div().flex().flex_col()
                    .child(head)
                    .children(below.and_then(|(b, fold)| fold.show(|| div().min_w_0().truncate().text_xs().text_color(if failed { theme::error() } else { theme::faint() }).child(b))))
                    .children(steps_list))
                    .into_any_element()
            }
            Item::Tool(tool) if !parse_todos(&tool.name, &tool.input).is_empty() => {
                let fold = motion::fold(("todos", ix), self.open.contains(&ix), window, cx);
                let todos = parse_todos(&tool.name, &tool.input);
                let done = todos.iter().filter(|t| t.status == TodoStatus::Done).count();
                let current = todos.iter().find(|t| t.status == TodoStatus::InProgress).map(|t| t.active.clone().unwrap_or_else(|| t.title.clone()))
                    .or_else(|| todos.iter().all(|t| matches!(t.status, TodoStatus::Done | TodoStatus::Skipped)).then(|| "all done".to_string()))
                    .or_else(|| todos.iter().find(|t| t.status == TodoStatus::Pending).map(|t| t.title.clone()))
                    .unwrap_or_default();
                let head = rail_head(("tool", ix), entity, ix, touch)
                    .child(verb_el("Todos", theme::text()))
                    .child(progress(&todos))
                    .child(arg_el(current, false))
                    .child(div().flex_1())
                    .child(right_el(format!("{done}/{}", todos.len()), theme::faint()));
                rail_row(links, touch, Some(dot_icon(IconName::ListTodo, None)), false, div().flex().flex_col().child(head)
                    .children(fold.show(|| card().mt(theme::TIGHT_GAP).child(todo_list(&todos)))))
                    .into_any_element()
            }
            Item::Tool(tool) => {
                let fold = motion::fold(("body", ix), self.open.contains(&ix), window, cx);
                // A Bash call claude waits on can move to the background, as with ctrl+b in Claude Code.
                let foreground = working && self.agent.is_none() && tool.name == "Bash" && tool.id != BASH_MODE && tool.result.is_none()
                    && !tool.waiting && tool.background.is_none() && self.session_agent(cx) == Agent::Claude;
                let (app, session, tool_id) = (self.app.clone(), self.session.clone(), tool.id.clone());
                let look = tool_view::look(&tool.name);
                let command = timeline::is_command(tool);
                let failed = tool.failed();
                let background = tool_view::background(tool, session_ended);
                let in_background = background == Some(Background::Running);
                let done = background.map_or(tool.result.is_some(), |b| b == Background::Completed);
                let still = || if failed { dot_icon(IconName::Close, Some(theme::error())) }
                    else if command && done { dot_icon(IconName::Check, Some(theme::success())) }
                    else { dot_icon(look.icon, None) };
                let dot = motion::swap(("dot", ix), live.is_some() || in_background, still, dot_orbit, window, cx);
                let summary = command.then(|| timeline::command_summary(tool)).flatten();
                let excerpt = (command && failed && background.is_none())
                    .then(|| timeline::error_excerpt(&format!("{}\n{}", tool.result.as_deref().unwrap_or(""), tool.stderr))).flatten();
                let stats = timeline::edit_stats(tool).filter(|_| tool.result.is_some() && !tool.is_error).map(|(_, added, removed)| (added, removed));
                let stats = motion::maybe(self.key("counts", ix), stats, window, cx)
                    .and_then(|((added, removed), fold)| fold.show_across(|| ui::line_counts(added, removed)));
                let summary = motion::maybe(self.key("summary", ix), summary, window, cx)
                    .and_then(|(s, fold)| fold.show_across(|| right_el(s, if failed { theme::error() } else { theme::faint() })));
                let time = motion::maybe(self.key("time", ix), live.flatten().or(tool.started.filter(|_| in_background)), window, cx)
                    .and_then(|(started, fold)| fold.show_across(|| div().pl(theme::ICON_GAP).child(run_time(started))));
                let to_background = motion::maybe(self.key("foreground", ix), foreground.then_some(()), window, cx)
                    .and_then(|(_, fold)| fold.show_across(|| div().pl(theme::ICON_GAP).child(ui::ghost_button(Button::new(("background-tool", ix)))
                        .when(!touch, |b| b.xsmall())
                        .when(touch, |b| b.h(theme::TOUCH_SM).px(theme::ROW_PAD_X))
                        .label("Background")
                        .on_click(move |_, _, cx| { app.update(cx, |app, cx| app.background(&session, Some(&tool_id), cx)).ok(); }))));
                let header = div().flex().items_center()
                    .child(tool_head(tool, background, ix, entity, live.is_some(), cwd, &home, touch).children(stats).child(div().flex_1()).flex_1().min_w_0()
                        .children(summary))
                    .children(time)
                    .children(to_background);
                let line = |text: String, colour: Hsla| div().min_w_0().truncate().text_xs().text_color(colour).child(text);
                let excerpt = motion::maybe(self.key("excerpt", ix), excerpt, window, cx)
                    .and_then(|(e, fold)| fold.show(|| line(e, theme::error()).font_family(theme::font_mono())));
                let activity = motion::maybe(self.key("activity", ix), tool.run.as_ref().and_then(|r| r.activity.clone()), window, cx)
                    .and_then(|(a, fold)| fold.show(|| line(a, theme::faint())));
                let denied = motion::maybe(self.key("denied", ix), tool.denied.clone(), window, cx)
                    .and_then(|(why, fold)| fold.show(|| line(format!("Denied: {why}"), theme::error())));
                let images = motion::maybe(self.key("images", ix), (!tool.images.is_empty()).then_some(()), window, cx)
                    .and_then(|(_, fold)| fold.show(|| div().children(tool.images.iter().map(|i| div().pt(theme::TIGHT_GAP).child(image_el(i, &mut self.images, self.app.clone(), tool_room, rem))))));
                let call = div().flex().flex_col()
                    .child(header).children(excerpt).children(activity).children(denied)
                    .children(fold.show(|| tool_body(tool, ix, cx)))
                    .children(images);
                rail_row(links, touch, Some(dot), false, call).into_any_element()
            }
            Item::Permission { request_id, tool, input, suggestions, options, answer } => {
                let rules = suggestions.as_array().filter(|s| !s.is_empty()).map(|_| suggestions.clone());
                let acp_opts = options.as_array().filter(|o| !o.is_empty()).cloned();
                // A request claude withdrew needs nothing from the owner any more.
                let Some((_, shown)) = motion::maybe(self.key("asks", ix), (*answer != Answer::Withdrawn).then_some(()), window, cx) else { return div().into_any_element() };
                let pending = matches!(answer, Answer::Pending | Answer::Withdrawn);
                let noted = !self.input.read(cx).value().trim().is_empty();
                let agent_name = self.session_agent(cx).label();
                let buttons = |e: &WeakEntity<Self>| {
                    if let Some(opts) = &acp_opts {
                        return div().min_w_0().w_full().flex().flex_wrap().gap(theme::ICON_GAP).items_center()
                            .children(opts.iter().enumerate().map(|(oi, o)| {
                                let opt_id = str_of(&o["optionId"]);
                                let kind = str_of(&o["kind"]);
                                let label = str_of(&o["name"]);
                                let fill = (kind == "allow_once").then(theme::primary);
                                let (e, rid) = (e.clone(), request_id.clone());
                                button(("acp-opt", ix * 16 + oi), label, fill, touch, move |window, cx| {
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
                        .child(button(("allow", ix), if noted { format!("Yes, and tell {agent_name} what to do next") } else { "Yes".into() },
                            Some(theme::primary()), touch, mk(true, false)))
                        .when_some(rules.as_ref(), |d, r| d.child(button(("always", ix), always_label(r, &home), None, touch, mk(true, true))))
                        .child(button(("deny", ix), "No", None, touch, mk(false, false)))
                };
                let card = div().p(theme::PANEL_PAD).rounded(theme::card_radius()).border_1()
                    .border_color(if pending { theme::warning() } else { theme::divider() })
                    .flex().flex_col().gap(theme::ICON_GAP)
                    .child(div().text_sm().text_color(theme::warning()).child(format!("{tool} wants permission")))
                    .child(div().text_xs().text_color(theme::faint()).child(tool_summary(tool, input, &home)))
                    .child(div().p(theme::ICON_GAP).rounded(theme::RADIUS_SM).bg(theme::in_pane(theme::sidebar()))
                        .child(div().max_h(theme::LIST).overflow_y_scrollbar().id(("permission-input", ix))
                            .child(tool_input(("permission-text", ix), tool, input, &tool_view::input_hunks(tool, input), cx))))
                    .child(div().flex().flex_col().children(motion::each(self.key("answer", ix), [(pending.to_string().into(), pending)], window, cx).into_iter()
                        .filter_map(|(open, fold)| fold.show(|| if open {
                            div().child(buttons(&entity)).children(rules.as_ref().map(|r| div().pt(theme::ICON_GAP).text_xs().text_color(theme::faint())
                                .child(format!("Don't ask again: {}", describe_rules(r, &home)))))
                        } else {
                            let (text, colour) = match answer {
                                Answer::Allowed => ("Allowed", theme::success()),
                                Answer::AlwaysAllowed => ("Always allowed", theme::success()),
                                _ => ("Denied", theme::faint()),
                            };
                            div().text_sm().text_color(colour).child(text)
                        }))));
                let row = rail_row(links, touch, Some(dot_icon(IconName::Shield, Some(if pending { theme::warning() } else { theme::faint() }))), false, card);
                shown.show(|| row).unwrap_or_else(|| div().into_any_element())
            }
            Item::Question { request_id, input, answer, answers, .. } => {
                let Some((_, shown)) = motion::maybe(self.key("asks", ix), (*answer != Answer::Withdrawn).then_some(()), window, cx) else { return div().into_any_element() };
                let pending = matches!(answer, Answer::Pending | Answer::Withdrawn);
                let dot = dot_icon(IconName::CircleQuestionMark, pending.then(theme::warning));
                let answered = || {
                    let lines: Vec<String> = answers.as_object().into_iter().flatten().map(|(q, a)| {
                        let a = match a { Value::Array(v) => v.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "),
                            v => v.as_str().unwrap_or("").to_string() };
                        format!("{q}  →  {a}")
                    }).collect();
                    div().p(theme::PANEL_PAD).rounded(theme::card_radius()).border_1().border_color(theme::divider())
                        .flex().flex_col().gap(theme::TIGHT_GAP).text_sm()
                        .child(div().text_color(theme::faint()).child(if *answer == Answer::Denied { "Question skipped" } else { "Answered" }))
                        .children(lines.into_iter().map(|l| div().text_color(theme::secondary()).child(l)))
                        .into_any_element()
                };
                let (rid, inp, answered) = (request_id.clone(), input.clone(), (!pending).then(answered));
                let mut answered = answered;
                let cards: Vec<_> = motion::each(self.key("answer", ix), [(pending.to_string().into(), pending)], window, cx).into_iter()
                    .filter_map(|(open, fold)| {
                        let card = if open { Some(self.question_card(ix, &rid, &inp, touch, window, cx)) } else { answered.take() };
                        fold.show(|| div().children(card))
                    }).collect();
                shown.show(|| rail_row(links, touch, Some(dot), false, div().children(cards))).unwrap_or_else(|| div().into_any_element())
            }
            Item::Restarted => div().px(theme::CONTENT_PAD).py(theme::PANEL_PAD).text_sm().text_color(theme::faint()).flex().justify_center()
                .child("── context restarted with MEMORY.md ──").into_any_element(),
            Item::Info(text) => rail_row(links, touch, Some(dot_icon(IconName::Info, None)), false,
                rail_line(touch).text_color(theme::faint()).child(div().min_w_0().child(text.clone()))).into_any_element(),
            Item::Notice(text) => rail_row(links, touch, Some(dot_icon(IconName::CircleAlert, Some(theme::error()))), false,
                rail_line(touch).text_color(theme::error()).child(div().min_w_0().child(text.clone()))).into_any_element(),
            Item::Limit { resets } => {
                let now = platform::now_secs();
                let resume = self.transcript.resume.filter(|_| self.agent.is_none() && self.transcript.limit == Some(ix));
                let text = match (resume, resets) {
                    (Some(at), _) => format!("Usage limit · resumes at {}", clock_at(at, now)),
                    (None, Some(t)) => format!("Usage limit · resets {}", clock_at(*t, now)),
                    (None, None) => "Usage limit".to_string(),
                };
                let cancel = motion::maybe(self.key("cancel", ix), resume.map(|_| ()), window, cx);
                rail_row(links, touch, Some(dot_icon(IconName::Clock, Some(theme::warning()))), false, rail_line(touch).text_color(theme::warning())
                    .child(text)
                    .children(cancel.and_then(|(_, fold)| fold.show_across(|| ui::ghost_button(Button::new(("limit-cancel", ix)))
                        .when(!touch, |b| b.xsmall())
                        .when(touch, |b| b.h(theme::TOUCH_SM).px(theme::ICON_GAP))
                        .label("Cancel")
                        .text_color(theme::secondary())
                        .on_click(move |_, _, cx| { entity.update(cx, |this, cx| this.cancel_resume(cx)).ok(); })))))
                    .into_any_element()
            }
            Item::Compacted { trigger, pre_tokens } => {
                let mut text = "Context compacted".to_string();
                if let Some(t) = trigger { text += &format!(" · {t}") }
                if let Some(n) = pre_tokens { text += &format!(" · {} tokens before", tokens(*n)) }
                divider(text).into_any_element()
            }
            Item::Cleared => divider("Conversation cleared".into()).into_any_element(),
            Item::Note(text) => rail_row(links, touch, Some(dot_icon(IconName::Info, None)), false,
                rail_line(touch).text_xs().text_color(theme::faint()).child(div().min_w_0().child(text.clone()))).into_any_element(),
            Item::Message { from, text, at } => {
                let peer = self.peer(from, cx);
                let room = self.image_room(BUBBLE, 2. * theme::PANEL_PAD.0 + PEER_AVATAR.0 + theme::ICON_GAP.0);
                let roots = self.roots(cx);
                let md = self.md(room, entity.clone(), roots.is_some(), cx);
                // In a phone-wide pane a long message folds to its first lines; a long subagent
                // report folds at any width.
                let long = text.lines().count() > 4 || text.chars().count() > 400;
                let fold = match from {
                    Sender::Subagent(_) => text.lines().count() > REPORT_LINES,
                    _ => long && (1. ..PHONE_WIDTH).contains(&self.width.get()),
                };
                let preview = || {
                    let preview: String = text.lines().take(3).collect::<Vec<_>>().join("\n");
                    div().flex().flex_col().gap(theme::TIGHT_GAP)
                        .child(markdown::dress(TextView::markdown(("peer-preview", ix), preview).selectable(true), &md))
                        .child(div().id(("show-all", ix)).text_sm().text_color(theme::primary()).cursor_pointer()
                            .on_click(move |_, _, cx| { entity.update(cx, |this, cx| this.toggle(ix, cx)).ok(); })
                            .child("Show all"))
                };
                let body = motion::fold(("show-all", ix), !fold || self.open.contains(&ix), window, cx)
                    .instead_of(preview, || markdown::dress(cached_markdown(&mut self.markdown, ix, text, roots, cx), &md));
                let body = body.unwrap_or_else(|| div().into_any_element());
                let stood = self.stood(ix, taken, window, cx);
                let faint = stood.as_ref().map_or(0., |(_, fold)| fold.level());
                message_row(ix, cx)
                    .child(peer_row(&peer, *at, body).opacity(1.0.lerp(&ON_ITS_WAY, faint)))
                    .children(stood.and_then(|(s, fold)| fold.show(|| div().pl(PEER_TEXT).pb(theme::ROW_PAD_Y).child(s.label()))))
                    .child(self.message_actions(ix, touch, fresh, window, cx).child(copy_action(ix, text.clone(), touch, window, cx)))
                    .into_any_element()
            }
            Item::Folded { label, body } => {
                let fold = motion::fold(("folded", ix), self.open.contains(&ix), window, cx);
                let head = rail_head(("folded", ix), entity, ix, touch)
                    .text_xs().text_color(theme::faint())
                    .child(div().min_w_0().truncate().child(label.clone()));
                rail_row(links, touch, Some(dot_small()), false, div().flex().flex_col().child(head)
                    .children(fold.show(|| card().mt(theme::TIGHT_GAP).child(mono_selectable(("folded-text", ix), clip(body, 60), theme::faint())))))
                    .into_any_element()
            }
        }
    }
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.status(cx);
        if self.cli(cx) {
            let touch = platform::is_touch(cx);
            let compact = touch || self.width.get() < 34.0;
            // A CLI that never started has no transcript yet.
            let (term, ran) = self.app.upgrade().map(|a| {
                let a = a.read(cx);
                (a.cli_terminal_view(&self.session), a.has_transcript(&self.session))
            }).unwrap_or_default();
            return div().size_full().flex().flex_col().min_h_0()
                .child(theme::width_probe(self.width.clone(), cx.entity_id()))
                .child(match term {
                    Some(term) => div().flex_1().min_h_0().p(theme::TIGHT_GAP).child(term),
                    None => div().flex_1().min_h_0().flex().items_center().justify_center()
                        .when(status == Status::Ended && ran, |d| d.child(self.ended_line(cx))),
                })
                .child(div().px(theme::CONTENT_PAD).pb(theme::PANEL_PAD).child(self.footer(self.cwd(cx), compact, touch, cx)))
                .into_any_element();
        }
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
        let chat_width = self.app.upgrade().and_then(|a| a.read(cx).settings.chat_width);
        if chat_width != self.chat_width {
            self.chat_width = chat_width;
            self.scroller.update(cx, |s, cx| s.remeasure(cx));
        }
        let cap = chat_width.map(|w| rems(w as f32 / theme::REM));
        let entity = cx.entity().downgrade();
        let chat = div().relative().size_full().flex().flex_col().min_h_0()
            .child(column(div().relative(), cap).child(theme::width_probe(self.width.clone(), cx.entity_id())));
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
        chat.child(div().relative().flex_1().min_h_0().child(
                MessageScroller::new("messages", self.scroller.clone(), move |ix, _window, cx| {
                    entity.update(cx, |this, cx| this.item_row(ix, working, _window, cx))
                        .unwrap_or_else(|_| div().into_any_element())
                })
                // Each item spaces itself (see `row`), from `theme`'s roles.
                .with_row_style(column(StyleRefinement::default().p_0(), cap))
                .size_full())
                .children(theme::edge_fade(theme::pane())))
            .child(column(div(), cap).flex().flex_col()
                .children(motion::maybe(self.key("ended", 0), ended.then_some(()), window, cx).and_then(|(_, fold)| fold.show(|| self.ended_line(cx))))
                .when(self.agent.is_none(), |d| d
                    .child(self.subagents(window, cx))
                    .children(self.todos(working, window, cx))
                    .children(self.background(window, cx))
                    .children(self.review_comments_bar(window, cx))
                    .child(self.composer(working, window, cx))))
            .into_any_element()
    }
}

/// `e` as the chat's content column: the pane's width, at most `cap`, centred.
fn column<E: Styled>(e: E, cap: Option<Rems>) -> E {
    let e = e.w_full();
    match cap {
        Some(cap) => e.max_w(cap).mx_auto(),
        None => e,
    }
}

impl ChatView {
    /// Model, effort and permission-mode options for the composer (see `composer::card`).
    fn option_choices(&self, cx: &App) -> Option<OptionChoices> {
        let app = self.app.upgrade()?;
        let s = app.read(cx).session(&self.session).cloned()?;
        let active_model = s.model.clone().or_else(|| self.transcript.model.clone());
        let active_effort = s.effort.clone().or_else(|| self.transcript.effort.clone());
        // The last list is for a chat not started yet: a bridge that sends none may run an older claude.
        let models = match self.transcript.models.is_empty() && !self.transcript.bridge_queues {
            true => app.read(cx).last_models(s.agent, s.machine()),
            false => &self.transcript.models,
        };
        let choices = OptionChoices::from_live(
            s.agent,
            active_model,
            active_effort,
            s.mode.clone(),
            models,
            &self.transcript.efforts,
            &self.transcript.modes,
        ).with_defaults(self.transcript.default_effort.as_deref(), self.transcript.default_mode());
        Some(if models.is_empty() { choices.with_reported_model(self.transcript.model.as_deref()) } else { choices })
    }

    /// While subagents run: two lines per subagent. The first has what it does (its Agent call's description, shimmering), a chip with
    /// its type unless it is general-purpose, and its time; the second, faint, its latest call (see
    /// `subagent_activity`) and its tokens. A click opens its view. In a narrow pane the
    /// description wraps onto two lines and the type and second line drop.
    fn subagents(&self, window: &mut Window, cx: &mut App) -> Div {
        let touch = platform::is_touch(cx);
        let narrow = self.narrow();
        let now = platform::now_secs();
        let home = self.home(cx);
        let running = self.transcript.running().into_iter().map(|(tool, run)| {
            let description = SharedString::from(match tool_summary(&tool.name, &tool.input, &home) {
                d if d.is_empty() => run.kind.clone(),
                d => d,
            });
            (tool.id.clone().into(), (description, subagent_activity(tool, run), run.clone(), tool.id.clone()))
        });
        let rows = motion::each(self.key("subagents", 0), running, window, cx).into_iter().enumerate().filter_map(|(i, ((description, activity, run, id), fold))| {
            let (app, session) = (self.app.clone(), self.session.clone());
            let line = div().flex().items_start().gap_x(theme::ICON_GAP).when(narrow, |d| d.flex_wrap())
                .child(div().min_w_0().font_weight(FontWeight::MEDIUM)
                    .when(narrow, |d| d.w_full().line_clamp(2).text_ellipsis()).when(!narrow, |d| d.truncate())
                    .with_animation(("subagent-shimmer", i), Animation::new(Duration::from_secs(3)).repeat().with_easing(ease_in_out),
                        move |d, t| d.child(shimmer_text(&description, t))))
                .when(!narrow && run.kind != "general-purpose", |d| d.child(div().flex_none().h(theme::LINE).flex().items_center()
                    .child(div().px(theme::ICON_GAP).rounded_full().bg(theme::in_pane(theme::selected())).text_xs().text_color(theme::secondary()).child(run.kind.clone()))))
                .when(!narrow, |d| d.child(div().flex_1()))
                .children(run.started.map(|s| div().flex_none().h(theme::LINE).flex().items_center().text_xs().text_color(theme::faint()).child(elapsed(now - s))));
            let below = (!narrow).then(|| div().flex().gap(theme::ICON_GAP).text_xs().text_color(theme::faint())
                .child(div().flex_1().min_w_0().truncate().child(activity.unwrap_or_default()))
                .when(run.tokens > 0, |d| d.child(div().flex_none().child(format!("↓ {}", tokens(run.tokens))))));
            let row = div().id(("subagent", i)).flex().items_start().gap(theme::ICON_GAP).px(theme::TIGHT_GAP).py(theme::TIGHT_GAP).text_sm()
                .when(touch, |d| d.min_h(theme::TOUCH_SM)).cursor_pointer().rounded(theme::RADIUS_SM)
                .child(motion::light(false, true, theme::in_pane(theme::surface()), theme::RADIUS_SM))
                .child(div().flex_none().w(theme::ICON).h(theme::LINE).flex().items_center().justify_center().child(orbit(Rems(14. / theme::REM))))
                .on_click(move |_, window, cx| { app.update(cx, |app, cx| app.open_subagent(&session, &id, window, cx)).ok(); })
                .child(div().flex_1().min_w_0().flex().flex_col().child(line).children(below));
            fold.show(|| div().when(i == 0, |d| d.pt(theme::TIGHT_GAP)).child(row))
        });
        div().px(theme::CONTENT_PAD).flex().flex_col().children(rows)
    }

    /// The agent's current checklist from its latest `TodoWrite`/`update_steps` call, shown above
    /// the composer while active and collapsed to a summary pill until tapped.
    fn todos(&self, working: bool, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let items = &self.transcript.todos;
        let active = items.iter().any(|t| matches!(t.status, TodoStatus::Pending | TodoStatus::InProgress | TodoStatus::Failed));
        let shown = (!items.is_empty() && (working || active)).then(|| items.clone());
        let (items, fold) = motion::maybe(self.key("todos", 0), shown, window, cx)?;
        let items = &items;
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
            .bg(theme::in_pane(theme::surface()))
            .when(touch, |d| d.text_sm()).when(!touch, |d| d.text_xs()).text_color(theme::secondary()).cursor_pointer()
            .child(motion::light(self.todos_open, true, theme::in_pane(theme::selected()), theme::CAPSULE))
            .child(Icon::new(IconName::ListTodo).size(if touch { theme::ICON } else { theme::ICON_SM }).text_color(icon_color))
            .child(div().min_w_0().truncate().child(summary))
            .on_click(cx.listener(|this, _, _, cx| {
                this.todos_open = !this.todos_open;
                cx.notify();
            }));
        let panel = motion::fold(self.key("todos-panel", 0), self.todos_open, window, cx).show(|| {
            div().pt(theme::TIGHT_GAP).child(ui::card(div().p(theme::PANEL_PAD)
                .child(div().max_h(theme::LIST_SM).overflow_y_scrollbar().id("todos-panel")
                    .child(todo_list(items))), theme::card_radius()).w_full())
        });
        fold.show(|| div().px(theme::CONTENT_PAD).pt(theme::TIGHT_GAP).flex().flex_col().items_start().child(pill).children(panel))
    }

    /// While shell commands run in the background, as in Claude Code: a pill counting them, its
    /// tooltip listing what each does. In a narrow pane its text truncates. A click opens a panel
    /// under it with each command: what it does, how long it has run, a Stop button, the command
    /// (whole in a tooltip) and the last lines of its output.
    fn background(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let shells: Vec<Shell> = self.transcript.background().into_iter().cloned().collect();
        let (shells, fold) = motion::maybe(self.key("background", 0), (!shells.is_empty()).then_some(shells), window, cx)?;
        let touch = platform::is_touch(cx);
        let label = match shells.len() { 1 => "1 background task".to_string(), n => format!("{n} background tasks") };
        let lines: Vec<String> = shells.iter().map(|c| c.description.clone()).collect();
        let pill = div().id("background").min_w_0().h(if touch { theme::TOUCH_SM } else { theme::LINE }).px(theme::ROW_PAD_X).flex().items_center()
            .gap(theme::ICON_GAP).rounded_full().border_1().border_color(theme::divider())
            .bg(theme::in_pane(theme::surface()))
            .when(touch, |d| d.text_sm()).when(!touch, |d| d.text_xs()).text_color(theme::secondary()).cursor_pointer()
            .child(motion::light(self.background_open, true, theme::in_pane(theme::selected()), theme::CAPSULE))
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
        let is_claude = self.session_agent(cx) == Agent::Claude;
        let entries = motion::each(self.key("commands", 0), shells.into_iter().map(|c| (c.task.clone().into(), c)), window, cx);
        let entries: Vec<_> = entries.into_iter().enumerate().filter_map(|(i, (c, fold))| {
            let output = (is_claude || c.output.is_some()).then(|| match self.outputs.get(&c.task) {
                Some(text) if !text.is_empty() => (text.clone(), theme::secondary()),
                _ => ("No output yet".to_string(), theme::faint()),
            });
            let command = c.command.clone();
            let task = c.task.clone();
            fold.show(|| div().when(i > 0, |d| d.pt(theme::SECTION_GAP)).flex().flex_col().gap(theme::TIGHT_GAP)
                .child(div().flex().items_center().gap(theme::ICON_GAP)
                    .child(div().flex_1().min_w_0().truncate().text_sm().font_weight(FontWeight::MEDIUM).text_color(theme::text())
                        .child(c.description.clone()))
                    .children(c.started.map(|s| div().flex_none().text_xs().text_color(theme::faint()).child(elapsed(now - s))))
                    .when(is_claude, |d| d.child(ui::ghost_button(Button::new(("stop-background", i)))
                        .when(!touch, |b| b.xsmall())
                        .when(touch, |b| b.h(theme::TOUCH_SM).px(theme::ROW_PAD_X))
                        .label("Stop")
                        .on_click(cx.listener(move |this, _, _, cx| this.stop_background(&task, cx))))))
                .child(div().id(("background-command", i)).min_w_0().truncate().font_family(theme::font_mono()).text_xs().text_color(theme::faint())
                    .child(c.command.lines().next().unwrap_or("").to_string())
                    .tooltip(move |window, cx| Tooltip::new(command.clone()).build(window, cx)))
                .children(output.map(|(text, colour)| div().p(theme::ICON_GAP).rounded(theme::RADIUS_SM).bg(theme::in_pane(theme::sidebar()))
                    .child(div().max_h(theme::LIST_SM).overflow_y_scrollbar().id(("background-output", i))
                        .child(mono(text, colour))))))
        }).collect();
        let panel = motion::fold(self.key("background-panel", 0), self.background_open, window, cx).show(|| div().pt(theme::TIGHT_GAP)
            .child(ui::card(div().p(theme::PANEL_PAD).child(div().max_h(theme::LIST).overflow_y_scrollbar().id("background-panel")
                .flex().flex_col().children(entries)), theme::card_radius()).w_full()));
        fold.show(|| div().px(theme::CONTENT_PAD).pt(theme::TIGHT_GAP).flex().flex_col().items_start().child(pill).children(panel))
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

    /// While draft review comments exist for this session: a compact bar above the composer to
    /// open Review, toggle whether comments attach to the next message, or send them now.
    fn review_comments_bar(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let count = self.app.upgrade().map(|a| a.read(cx).review_comments(&self.session).len()).unwrap_or(0);
        let (count, fold) = motion::maybe(self.key("comments", 0), (count > 0).then_some(count), window, cx)?;
        let touch = platform::is_touch(cx);
        let label = format!("{count} review comment{}", if count == 1 { "" } else { "s" });
        let (app_open, session_open) = (self.app.clone(), self.session.clone());
        let attach = self.attach_comments;

        fold.show(||
            div()
                .px(theme::CONTENT_PAD)
                .pt(theme::TIGHT_GAP)
                .flex()
                .flex_wrap()
                .items_center()
                .gap(theme::ICON_GAP)
                .child(
                    ui::small_button("review-comments-attach", IconName::FileDiff, format!("{label}{}", if attach { " · attached" } else { "" }), cx)
                        .when(touch, |b| b.h(theme::TOUCH_SM).px(theme::ROW_PAD_X))
                        .when(attach, |b| b.text_color(theme::primary()))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.attach_comments = !this.attach_comments;
                            cx.notify();
                        })),
                )
                .child(
                    ui::ghost_button(Button::new("review-comments-open"))
                        .when(!touch, |b| b.xsmall())
                        .when(touch, |b| b.h(theme::TOUCH_SM).px(theme::ROW_PAD_X))
                        .label("Review")
                        .on_click(move |_, window, cx| {
                            app_open.update(cx, |app, cx| app.open_review(&session_open, None, None, window, cx)).ok();
                        }),
                )
                .child(
                    ui::ghost_button(Button::new("review-comments-send"))
                        .when(!touch, |b| b.xsmall())
                        .when(touch, |b| b.h(theme::TOUCH_SM).px(theme::ROW_PAD_X))
                        .label("Send now")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.background_commands(cx);
                            this.app.update(cx, |app, cx| app.send_review_comments(&this.session, &this.transcript, false, cx)).ok();
                        })),
                ),
        )
    }

    /// Under the transcript of an ended chat: "Session ended" and a Resume button.
    fn ended_line(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let touch = platform::is_touch(cx);
        div().px(theme::CONTENT_PAD).pt(theme::TIGHT_GAP).flex().items_center().justify_center().gap(theme::ICON_GAP)
            .text_xs().text_color(theme::faint())
            .child("Session ended")
            .child(ui::ghost_button(Button::new("resume"))
                .when(!touch, |b| b.xsmall())
                .when(touch, |b| b.h(theme::TOUCH_SM).px(theme::ROW_PAD_X))
                .label("Resume").on_click(cx.listener(|this, _, _, cx| {
                let id = this.session.clone();
                this.app.update(cx, |app, cx| app.resume(&id, cx)).ok();
            })))
    }

    /// The folder the footer shows: the transcript's, else the session's.
    fn cwd(&self, cx: &App) -> String {
        let home = self.home(cx);
        self.transcript.cwd.as_deref().map(|p| time::tilde(p, &home)).or_else(|| self.app.upgrade()
            .and_then(|app| app.read(cx).session(&self.session).map(|s| time::tilde(&s.cwd, &home)))).unwrap_or_default()
    }

    /// The git status, or the folder, under the composer (see `status_line::git_footer`).
    fn footer(&self, cwd: String, compact: bool, touch: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let repos = self.app.upgrade().map(|app| app.read(cx).session_repos(&self.session)).unwrap_or_default();
        let selected_repo = self
            .selected_repo
            .filter(|&i| i < repos.len())
            .unwrap_or_else(|| crate::status_line::default_repo_index(&repos));
        let entity = cx.entity().downgrade();
        let weak_app = self.app.clone();
        let folders = self.app.upgrade().and_then(|app| {
            let app = app.read(cx);
            let session = app.session(&self.session)?;
            let open = app.hooks.open_dir.clone().filter(|_| session.machine().is_none())?;
            Some(crate::status_line::Folders {
                open,
                current: app.open_target.clone(),
                task: self.transcript.cwd.clone().unwrap_or_else(|| session.cwd.clone()),
                pick: std::rc::Rc::new(move |id, cx| { weak_app.update(cx, |app, cx| app.set_open_target(id, cx)).ok(); }),
            })
        });
        crate::status_line::git_footer(repos, selected_repo, cwd, self.home(cx), folders, compact, touch, move |i, cx| {
            entity
                .update(cx, |this, cx| {
                    this.selected_repo = Some(i);
                    cx.notify();
                })
                .ok();
        })
    }

    fn composer(&self, working: bool, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let touch = platform::is_touch(cx);
        let cwd = self.cwd(cx);
        let empty = self.input.read(cx).value().trim().is_empty() && self.attachments.is_empty();
        let agent_name = self.session_agent(cx).label();
        let hint = self.pending().map(|ix| match &self.transcript.items[ix] {
            Item::Question { .. } => "Enter sends what you type as your answer".to_string(),
            _ => format!("Enter says No and tells {agent_name} what to do instead; Yes sends it as what to do next"),
        });
        let stop = composer::stop_button("stop", touch, cx.listener(|this, _, _, cx| this.interrupt(cx)));
        let send = composer::send_button("send", !empty, touch, None, cx.listener(|this, _, window, cx| this.submit(true, window, cx)));
        let action = motion::swap("send-stop", working && empty, || send, || stop, window, cx);
        let commands = Some(self.commands(cx)).filter(|c| !c.is_empty());
        let menu = motion::maybe(self.key("commands-menu", 0), commands, window, cx).and_then(|(commands, fold)| {
            let pick = self.pick.min(commands.len().saturating_sub(1));
            fold.show(|| div().pb(theme::TIGHT_GAP).child(div().p(theme::TIGHT_GAP).rounded(theme::RADIUS_XL).border_1().border_color(theme::edge())
            .bg(theme::surface()).flex().flex_col()
            .children(commands.into_iter().enumerate().map(|(i, c)| div().id(("command", i)).px(theme::ROW_PAD_X).py(theme::TIGHT_GAP)
                .when(touch, |d| d.min_h(theme::TOUCH).flex().items_center())
                .rounded(theme::RADIUS_LG).text_sm().font_family(theme::font_mono()).cursor_pointer()
                .text_color(if i == pick { theme::text() } else { theme::secondary() })
                .child(motion::light(i == pick, true, theme::selected(), theme::RADIUS_LG))
                .child(format!("/{c}"))
                .on_click(cx.listener(move |this, _, window, cx| this.complete(&c, window, cx)))))))
        });
        let hint = motion::maybe(self.key("hint", 0), hint, window, cx).and_then(|(h, fold)| fold.show(||
            div().px(theme::TIGHT_GAP).pb(theme::TIGHT_GAP).text_xs().text_color(theme::warning()).child(h)));
        let pane_w = self.width.get();
        let compact = touch || pane_w < 34.0;
        let choices = self.option_choices(cx);
        let session_agent = self.session_agent(cx);
        let active_model = choices.as_ref().and_then(|c| c.model.clone()).or_else(|| self.transcript.model.clone());
        let probes = self.app.upgrade().map(|app| app.read(cx).probes.clone()).unwrap_or_default();
        let ctx_ring = crate::status_line::context_ring(
            &self.transcript,
            session_agent,
            active_model,
            cwd.clone(),
            &probes,
            platform::now_secs(),
            touch,
        );
        let on_images_entity = cx.entity().downgrade();
        let on_remove_entity = cx.entity().downgrade();
        let err_app = self.app.clone();
        let opt_app = self.app.clone();
        let opt_session = self.session.clone();
        let upload = self.app.upgrade().and_then(|app| app.read(cx).hooks.upload.clone()).map(|hook| {
            let session = self.session.clone();
            Rc::new(move |name, bytes| hook(&session, name, bytes)) as platform::Upload
        });
        let composer_box = composer::card(
            "chat",
            &self.input,
            &self.attachments,
            choices,
            window,
            cx,
            pane_w - 2. * theme::CONTENT_PAD.0,
            compact,
            touch,
            Some(ctx_ring),
            action,
            move |images, cx| {
                on_images_entity.update(cx, |this, cx| this.attach_images(images, cx)).ok();
            },
            move |i, cx| {
                on_remove_entity
                    .update(cx, |this, cx| {
                        if i < this.attachments.len() {
                            this.attachments.remove(i);
                            cx.notify();
                        }
                    })
                    .ok();
            },
            move |msg, cx| {
                err_app.update(cx, |app, cx| app.show_error(msg, cx)).ok();
            },
            move |option, value, cx| {
                opt_app.update(cx, |app, cx| app.set_option(&opt_session, option, value, cx)).ok();
            },
            upload,
        );
        let keyboard_open = platform::touch_keyboard_open(window, cx);
        div().px(theme::CONTENT_PAD).pb(if keyboard_open { theme::TIGHT_GAP } else { theme::PANEL_PAD }).pt(theme::TIGHT_GAP).flex().flex_col()
            .children(hint)
            .children(menu)
            .child(composer_box)
            .when(!keyboard_open, |d| d.child(div().pt(theme::TIGHT_GAP).child(self.footer(cwd, compact, touch, cx))))
    }
}

/// Adds or removes rows at the list's front or end until it has `rows`: one per item of the view
/// plus the partial row, which `item_row` draws for every index past the items. A view can shrink:
/// an older page can hold the Agent call that subagent messages from the tail fold into.
fn fit_rows(s: &mut MessageScrollerState, rows: usize, front: bool, cx: &mut Context<MessageScrollerState>) {
    let count = s.item_count();
    match (rows.cmp(&count), front) {
        (std::cmp::Ordering::Greater, true) => { s.prepend(rows - count, cx); }
        (std::cmp::Ordering::Greater, false) => { s.append(rows - count, cx); }
        (std::cmp::Ordering::Less, true) => { s.splice(0..count - rows, 0, cx); }
        (std::cmp::Ordering::Less, false) => { s.splice(rows..count, 0, cx); }
        (std::cmp::Ordering::Equal, _) => {}
    }
}

impl Drop for ChatView {
    fn drop(&mut self) {
        self.client.send(ClientMsg::UnsubscribeTranscript { session: self.session.clone(), agent: self.agent.clone() });
    }
}

/// A message on its way to claude: the owner's bubble, faint, with "Pending" until claude takes it
/// in or "Queued" (with Send now / Edit / Drop when the bridge supports queue operations) until the
/// turn ends.
#[allow(clippy::too_many_arguments)]
/// A message's text and images as the composer takes them.
fn edit_parts(o: &Outgoing) -> (String, Vec<(String, Vec<u8>)>) {
    (o.text.clone(), o.images.iter().map(|i| (i.kind.mime().to_string(), i.bytes.to_vec())).collect())
}

/// How visible a message is until claude takes it in.
const ON_ITS_WAY: f32 = 0.6;

/// Where a message on its way to claude stands, for its row.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Sending {
    Pending,
    /// Held by a bridge that can't send, edit or drop it on request.
    Queued,
    /// Held by a bridge that takes "Send now", Edit and Drop.
    QueuedOps,
    /// Never taken in by a claude that has since exited (see `Transcript::unsent`).
    Unsent,
}

impl Sending {
    fn of(o: &Outgoing, ended: bool, queue_ops: bool) -> Self {
        match () {
            _ if ended => Sending::Unsent,
            _ if o.queued && queue_ops => Sending::QueuedOps,
            _ if o.queued => Sending::Queued,
            _ => Sending::Pending,
        }
    }

    fn label(self) -> Div {
        div().text_xs().text_color(theme::faint()).child(match self {
            Sending::Pending => "Pending",
            Sending::Queued | Sending::QueuedOps => "Queued",
            Sending::Unsent => "Not sent",
        })
    }
}

/// A message on its way to claude; one from another session (`peer`, see `hc_message`) shows as
/// it will once claude takes it in.
#[allow(clippy::too_many_arguments)]
fn outgoing(
    o: &Outgoing,
    i: usize,
    state: Sending,
    peer: Option<Peer>,
    images: &mut HashMap<usize, CachedImage>,
    app: WeakEntity<Waddle>,
    entity: WeakEntity<ChatView>,
    touch: bool,
    room: Rems,
    rem: Pixels,
    md: &markdown::Context,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let imgs: Vec<_> = o.images.iter().map(|img| image_el(img, images, app.clone(), room, rem)).collect();
    let qbtn = |id: (&'static str, usize), icon: IconName, text: &'static str| {
        ui::ghost_button(Button::new(id))
            .when(!touch, |b| b.xsmall())
            .when(touch, |b| b.h(theme::TOUCH_SM).px(theme::ICON_GAP))
            .icon(icon)
            .label(text)
    };
    let buttons = || div().flex().flex_wrap().items_center().gap(theme::TIGHT_GAP);
    let footer = |state: Sending| {
      let (u1, u2, u3) = (o.uuid.clone(), o.uuid.clone(), o.uuid.clone());
      let (e1, e2, e3) = (entity.clone(), entity.clone(), entity.clone());
      match state {
        Sending::QueuedOps => buttons()
            .child(state.label().pr(theme::TIGHT_GAP))
            .child(qbtn(("q-now", i), IconName::ArrowUp, "Send now")
                .text_color(theme::primary())
                .on_click(move |_, _, cx| { e1.update(cx, |this, cx| this.send_queued_now(Some(&u1), cx)).ok(); }))
            .child(qbtn(("q-edit", i), IconName::Pencil, "Edit")
                .text_color(theme::secondary())
                .on_click(move |_, window, cx| { e2.update(cx, |this, cx| this.edit_queued(&u2, window, cx)).ok(); }))
            .child(qbtn(("q-drop", i), IconName::Close, "Drop")
                .text_color(theme::secondary())
                .on_click(move |_, _, cx| { e3.update(cx, |this, cx| this.drop_queued(&u3, cx)).ok(); })),
        Sending::Unsent => buttons()
            .child(state.label().pr(theme::TIGHT_GAP))
            .child(qbtn(("u-edit", i), IconName::Pencil, "Edit")
                .text_color(theme::secondary())
                .on_click(move |_, window, cx| { e2.update(cx, |this, cx| this.edit_unsent(&u2, window, cx)).ok(); }))
            .child(qbtn(("u-drop", i), IconName::Close, "Drop")
                .text_color(theme::secondary())
                .on_click(move |_, _, cx| { e3.update(cx, |this, _| this.drop_unsent(&u3)).ok(); })),
        Sending::Queued | Sending::Pending => state.label(),
      }
    };
    let peered = peer.is_some();
    let footers = motion::each(ElementId::from(SharedString::from(format!("stands-{}", o.uuid))), [(format!("{state:?}").into(), state)], window, cx).into_iter()
        .filter_map(|(state, fold)| fold.show(|| div().flex().when(!peered, |d| d.justify_end()).child(footer(state))));
    let text = |text: &str| markdown::dress(TextView::markdown(("outgoing", i), text.to_string()).selectable(true), md);
    if let Some((peer, (_, body))) = peer.zip(hc_message(&o.text)) {
        return div().flex().flex_col()
            .child(peer_row(&peer, None, text(body)).opacity(ON_ITS_WAY))
            .child(div().pl(PEER_TEXT).pb(theme::ROW_PAD_Y).children(footers));
    }
    div().px(theme::CONTENT_PAD).py(theme::ROW_PAD_Y).flex().flex_col().items_end().gap(theme::TIGHT_GAP)
        .child(bubble().opacity(ON_ITS_WAY)
            .children(imgs)
            .when(!o.text.is_empty(), |d| d.child(text(&o.text)))
            .child(theme::highlight(theme::card_radius())))
        .child(div().w_full().children(footers))
}

/// A message's markdown view as `cached_markdown` keeps it: the message's `text`, and the `shown`
/// text `markdown::linkify` made of it with `roots`.
struct Markdown {
    text: String,
    roots: Option<markdown::Roots>,
    shown: String,
    state: Entity<TextViewState>,
    _changed: Subscription,
}

/// Returns a `TextView` backed by a persistent `TextViewState` cached on `ChatView`, so virtual
/// list scrolling does not re-parse Markdown or re-run syntax highlighting on every re-entry.
fn cached_markdown(
    cache: &mut HashMap<usize, Markdown>,
    ix: usize,
    text: &str,
    roots: Option<markdown::Roots>,
    cx: &mut Context<ChatView>,
) -> TextView {
    if let Some(m) = cache.get_mut(&ix) {
        if m.text != text || m.roots != roots {
            m.shown = markdown::linkify(text, roots.as_ref());
            (m.text, m.roots) = (text.to_string(), roots);
            m.state.update(cx, |s, cx| s.set_text(&m.shown, cx));
        }
        return TextView::new(&m.state).selectable(true);
    }
    let shown = markdown::linkify(text, roots.as_ref());
    let state = cx.new(|cx| TextViewState::markdown(&shown, cx).hit_testable(true));
    let _changed = cx.observe(&state, |_, _, cx| cx.notify());
    let view = TextView::new(&state).selectable(true);
    cache.insert(ix, Markdown { text: text.to_string(), roots, shown, state, _changed });
    view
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
/// A local time as `13:40`, with the weekday when it is a day or more away.
fn clock_at(at: i64, now: i64) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let (wday, hour, min) = platform::local(at);
    if at - now >= 86400 { format!("{} {hour:02}:{min:02}", DAYS[wday.clamp(0, 6) as usize]) } else { format!("{hour:02}:{min:02}") }
}

fn divider(text: String) -> Div {
    div().px(theme::CONTENT_PAD).py(theme::PANEL_PAD).flex().items_center().gap(theme::ICON_GAP)
        .text_xs().text_color(theme::faint())
        .child(div().flex_1().h(px(1.)).bg(theme::divider()))
        .child(div().flex_none().child(text))
        .child(div().flex_1().h(px(1.)).bg(theme::divider()))
}

fn mono(text: String, color: Hsla) -> Div {
    div().font_family(theme::font_mono()).text_size(theme::code_size()).text_color(color).whitespace_normal().child(text)
}

/// `mono` whose text can be selected and copied.
fn mono_selectable(id: (&'static str, usize), text: String, color: Hsla) -> Div {
    div().font_family(theme::font_mono()).text_size(theme::code_size()).text_color(color).whitespace_normal()
        .child(SelectableText::new(id, text))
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

fn tool_input(id: (&'static str, usize), name: &str, input: &Value, hunks: &[Hunk], cx: &App) -> Div {
    let body = div().flex().flex_col().gap(theme::TIGHT_GAP);
    if !hunks.is_empty() {
        let path = waddle_protocol::chat::file_path(input).unwrap_or("");
        let (diff, more) = diff_view::diff(id, path, hunks, review::MAX_FILE_LINES, cx);
        return body.child(diff.when(more > 0, |d| {
            d.child(div().pt(theme::TIGHT_GAP).text_color(theme::faint()).child(format!("… {more} more lines")))
        }));
    }
    let todos = parse_todos(name, input);
    if !todos.is_empty() {
        return body.child(todo_list(&todos));
    }
    body.child(mono_selectable(id, clip(&input_text(name, input), 40), theme::secondary()))
}

/// A call's input as its card shows it: a command or prompt as written, else the JSON.
fn input_text(name: &str, input: &Value) -> String {
    match name {
        "Bash" => str_of(&input["command"]),
        "run_command" => str_of(&input["CommandLine"]),
        "Agent" | "Task" => str_of(&input["prompt"]),
        "invoke_subagent" => str_of(&input["Prompt"]),
        _ => serde_json::to_string_pretty(input).unwrap_or_default(),
    }
}

/// What the menu's last Copy item copies from a transcript row, and its label.
fn copy_source(item: &Item) -> Option<(&'static str, String)> {
    let text = match item {
        Item::User { text, .. } | Item::Assistant { text, .. } | Item::Thinking { text } | Item::Message { text, .. }
        | Item::Info(text) | Item::Notice(text) | Item::Note(text) => text.clone(),
        Item::Folded { body, .. } => body.clone(),
        Item::Tool(tool) => {
            let output = [tool.result.as_deref().unwrap_or(""), &tool.stderr];
            let text = std::iter::once(input_text(&tool.name, &tool.input).as_str()).chain(output)
                .map(str::trim_end).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n\n");
            return (!text.is_empty()).then_some(("Copy call and output", text));
        }
        _ => return None,
    };
    (!text.is_empty()).then_some(("Copy message", text))
}

fn message_row(ix: usize, cx: &mut Context<ChatView>) -> Stateful<Div> {
    div().id(("message", ix)).relative()
        // Not when `on_hover` says so: it also tells of each row that scrolls under a still pointer,
        // which would draw every step twice.
        .on_mouse_move(cx.listener(move |this, _, _, cx| if this.hovered.replace(ix) != Some(ix) { cx.notify() }))
        .on_hover(cx.listener(move |this, on: &bool, _, cx| if !on && this.hovered.take_if(|h| *h == ix).is_some() { cx.notify() }))
}

impl ChatView {
    /// The buttons of message `ix`: on desktop over its bottom right corner while the pointer is on
    /// it (see `message_row`), taking no room of their own; on touch under the message, always
    /// shown, making room for themselves under a `fresh` one. The message's row must be `relative`.
    fn message_actions(&self, ix: usize, touch: bool, fresh: bool, window: &mut Window, cx: &mut App) -> Div {
        if touch {
            if fresh { window.request_animation_frame() }
            let room = motion::lit(self.key("actions", ix), !fresh, window, cx);
            return div().flex().gap(theme::ICON_GAP).opacity(0.75 * room).when(room < 1., |d| d.overflow_hidden().h(Rems(theme::ROW.0 * room)));
        }
        let lit = motion::lit(("actions", ix), self.hovered == Some(ix), window, cx);
        div().absolute().bottom(theme::TIGHT_GAP).right(theme::CONTENT_PAD).flex().gap(theme::TIGHT_GAP).p(px(1.))
            .rounded(theme::RADIUS_SM).border_1().border_color(theme::edge()).bg(theme::pane())
            .opacity(lit).when(lit <= 0., |d| d.invisible())
    }

    /// How message `ix` stood until claude took it in, as that fades out.
    fn stood(&self, ix: usize, taken: Option<Sending>, window: &mut Window, cx: &mut App) -> Option<(Sending, motion::Fold)> {
        if taken.is_some() { window.request_animation_frame() }
        motion::maybe(self.key("stood", ix), taken, window, cx)
    }
}

/// An icon button under a message.
/// A message's Copy button, showing a check for a moment after it copied (see `markdown::copy_text`).
fn copy_action(ix: usize, text: String, touch: bool, window: &mut Window, cx: &mut App) -> Button {
    let copied = markdown::copied_state(("copied", ix), window, cx);
    let done = *copied.read(cx);
    action(("copy", ix), if done { IconName::Check } else { IconName::Copy }, if done { "Copied" } else { "Copy" }, touch,
        move |_, cx| markdown::copy_text(text.clone(), &copied, cx))
}

fn action(id: (&'static str, usize), icon: IconName, tooltip: &'static str, touch: bool, on_click: impl Fn(&mut Window, &mut App) + 'static) -> Button {
    ui::ghost_button(Button::new(id))
        .when(!touch, |b| b.xsmall())
        .when(touch, |b| b.size(theme::ROW))
        .icon(icon).tooltip(tooltip).on_click(move |_, window, cx| on_click(window, cx))
}

/// The activity rail's dot, and the room above and below it in a rail row.
const RAIL_DOT: Rems = Rems(20. / theme::REM);
const RAIL_PAD: Rems = Rems(3. / theme::REM);
/// How far a rail row's body sits right of the chat's edge.
const RAIL_INSET: Rems = Rems(RAIL_DOT.0 + theme::ICON_GAP.0);
/// How many lines of an edit's diff an open run shows before the call is opened.
const DIFF_PREVIEW: usize = 8;

/// The most files a turn's change summary card lists; the Review pane lists them all.
const TURN_FILES: usize = 50;
/// The width of a call's verb in an open run's list.
const CALL_VERB: Rems = Rems(62. / theme::REM);

/// Whether the rail runs on to the rows shown above and below a row (see `ChatView::links`).
#[derive(Clone, Copy)]
struct Links {
    up: bool,
    down: bool,
}

fn rail_colour() -> Hsla {
    theme::edge()
}

/// Height of a rail row's first line, and of the box its dot is centred in: taller on touch,
/// where the line is a tap target.
fn line_h(touch: bool) -> Rems {
    if touch { theme::TOUCH_SM } else { RAIL_DOT }
}

/// A row on the activity rail: `dot` in the rail's column and `body` beside it. Without a dot
/// (a call in an open run) the line runs past; `tight` packs such rows closer.
fn rail_row(links: Links, touch: bool, dot: Option<AnyElement>, tight: bool, body: impl IntoElement) -> Div {
    let pad = if tight { Rems(1. / theme::REM) } else { RAIL_PAD };
    let dot_h = line_h(touch);
    // The dot sits centred in its box; the line runs up and down to the dot's own edges.
    let gap = Rems((dot_h.0 - RAIL_DOT.0) / 2.);
    let line = || div().absolute().left(Rems(theme::CONTENT_PAD.0 + RAIL_DOT.0 / 2.)).w(px(1.)).bg(rail_colour());
    let dotted = dot.is_some();
    div().relative().px(theme::CONTENT_PAD).py(pad).flex().items_start().gap(theme::ICON_GAP)
        .when(dotted && links.up, |d| d.child(line().top_0().h(Rems(pad.0 + gap.0))))
        .when(dotted && links.down, |d| d.child(line().top(Rems(pad.0 + gap.0 + RAIL_DOT.0)).bottom_0()))
        .when(!dotted && links.down, |d| d.child(line().top_0().bottom_0()))
        .child(div().flex_none().w(RAIL_DOT).when(dotted, |d| d.h(dot_h)).flex().items_center().justify_center().children(dot))
        .child(div().flex_1().min_w_0().child(body))
}

/// A rail row's single line of text, centred on its dot.
fn rail_line(touch: bool) -> Div {
    div().min_h(line_h(touch)).flex().flex_wrap().items_center().gap(theme::ICON_GAP).text_sm()
}

/// `label` in `base`, in medium weight with the shimmer's highlight sweeping across it.
fn shimmer(base: Div, label: impl Into<SharedString>) -> impl IntoElement {
    let label = label.into();
    base.font_weight(FontWeight::MEDIUM).with_animation("shimmer",
        Animation::new(Duration::from_secs(3)).repeat().with_easing(ease_in_out),
        move |d, t| d.child(shimmer_text(&label, t)))
}

/// How long the work has run since `started`, counting on.
fn run_time(started: i64) -> impl IntoElement {
    div().flex_none().font_family(theme::font_mono()).text_xs().text_color(theme::faint())
        .with_animation("turn-time", Animation::new(Duration::from_secs(1)).repeat(),
            move |d, _| d.child(elapsed(platform::now_secs() - started)))
}

/// A row's verb: shimmering while it is `live`, else in `colour`.
fn live_verb(text: impl Into<SharedString>, live: bool, colour: Hsla) -> AnyElement {
    if live { shimmer(div().flex_none(), text).into_any_element() } else { verb_el(text, colour).into_any_element() }
}

/// The indicator's silver and its highlight.
fn shimmer_colours() -> (Hsla, Hsla) {
    (theme::secondary(), theme::text())
}

/// `label` at point `t` of the sweep, each letter coloured by where the highlight is. The
/// highlight runs from 1.5 label widths left of the label to 2.5 right of it, fading out over
/// 0.9 widths each side.
fn shimmer_text(label: &SharedString, t: f32) -> StyledText {
    let (base, high) = shimmer_colours();
    let n = label.chars().count().max(1) as f32;
    let centre = -1.5 + 4. * t;
    let runs = label.char_indices().enumerate().map(|(i, (at, c))| {
        let k = (1. - ((i as f32 + 0.5) / n - centre).abs() / 0.9).max(0.);
        (at..at + c.len_utf8(), HighlightStyle { color: Some(mix(base, high, k)), ..Default::default() })
    }).collect::<Vec<_>>();
    StyledText::new(label.clone()).with_highlights(runs)
}

fn mix(a: Hsla, b: Hsla, k: f32) -> Hsla {
    let (a, b) = (a.to_rgb(), b.to_rgb());
    let at = |x: f32, y: f32| x + (y - x) * k;
    Rgba { r: at(a.r, b.r), g: at(a.g, b.g), b: at(a.b, b.b), a: at(a.a, b.a) }.into()
}

/// A call as the working indicator says it: its verb and what it works on, a file by its name.
fn tool_phase(name: &str, target: &str) -> String {
    let look = tool_view::look(name);
    let verb = if look.done == "Called" { format!("{} {}", look.running, tool_view::subject(name)) } else { look.running.to_string() };
    let target = match is_file_tool(name) {
        true => Path::new(target).file_name().map_or(target.into(), |f| f.to_string_lossy().into_owned()),
        false => target.lines().next().unwrap_or("").to_string(),
    };
    if target.is_empty() { verb } else { format!("{verb} {target}") }
}

/// A subagent's latest call as its tool and target ("Edit chat.rs", "Bash: cargo test"), else
/// claude's progress line without its leading "Running ", which would repeat the tool.
fn subagent_activity(tool: &Tool, run: &Run) -> Option<String> {
    let Some(call) = tool.children.iter().rev().find_map(|c| match c { Item::Tool(t) => Some(t), _ => None }) else {
        return run.activity.as_deref().map(|a| a.strip_prefix("Running ").unwrap_or(a).to_string());
    };
    let target = tool_target(&call.name, &call.input);
    let subject = tool_view::subject(&call.name);
    Some(match (timeline::is_command(call), is_file_tool(&call.name)) {
        (true, _) => format!("{subject}: {target}"),
        (_, true) => format!("{subject} {}", Path::new(&target).file_name().map_or(target.clone(), |f| f.to_string_lossy().into_owned())),
        _ if target.is_empty() => subject,
        _ => format!("{subject} {target}"),
    })
}

/// A round dot on the rail with an icon; `colour` rims and tints it, else it is neutral.
fn dot_icon(icon: IconName, colour: Option<Hsla>) -> AnyElement {
    dot_ring(colour).child(Icon::new(icon).size(theme::ICON_XS).text_color(colour.unwrap_or_else(theme::faint))).into_any_element()
}

/// The working indicator on the rail: an orbit inside the rail's ring.
fn dot_orbit() -> AnyElement {
    dot_ring(None).child(orbit(Rems(12. / theme::REM))).into_any_element()
}

/// The working indicator: one dot circling a faint track (`icons/orbit.svg`), `size` across, in
/// the shimmer's highlight.
fn orbit(size: Rems) -> impl IntoElement {
    Icon::empty().path("icons/orbit.svg").size(size).text_color(shimmer_colours().1)
        .with_animation("orbit", Animation::new(Duration::from_millis(1600)).repeat(),
            |icon, t| icon.transform(Transformation::rotate(percentage(t))))
}

fn dot_ring(colour: Option<Hsla>) -> Div {
    div().size(RAIL_DOT).rounded_full().border_1().border_color(colour.unwrap_or_else(rail_colour))
        .bg(theme::glass()).flex().items_center().justify_center()
}

/// A small filled dot, for thinking and folded lines.
fn dot_small() -> AnyElement {
    div().size(Rems(8. / theme::REM)).rounded_full().bg(theme::faint().opacity(0.6)).into_any_element()
}

/// A rail row's clickable first line, which opens item `ix`.
fn rail_head(id: (&'static str, usize), entity: WeakEntity<ChatView>, ix: usize, touch: bool) -> Stateful<Div> {
    div().id(id).min_w_0().min_h(line_h(touch)).flex().items_center().gap(theme::ICON_GAP).text_sm().cursor_pointer()
        .on_click(move |_, _, cx| { entity.update(cx, |this, cx| this.toggle(ix, cx)).ok(); })
}

/// The verb of calls that wait for an earlier one.
fn up_next() -> AnyElement {
    verb_el(tool_view::UP_NEXT, theme::faint()).into_any_element()
}

fn verb_el(text: impl Into<SharedString>, colour: Hsla) -> Div {
    div().flex_none().text_color(colour).font_weight(FontWeight::MEDIUM).child(text.into())
}

fn arg_el(text: String, mono: bool) -> Div {
    div().min_w_0().truncate().text_color(theme::faint()).when(mono, |d| d.font_family(theme::font_mono()).text_xs()).child(text)
}

/// A short result at the right end of a rail row.
fn right_el(text: String, colour: Hsla) -> Div {
    div().flex_none().pl(theme::ICON_GAP).text_xs().text_color(colour).child(text)
}

/// Whether a tool's argument is a path, command or pattern, shown in mono.
fn is_mono(name: &str) -> bool {
    is_file_tool(name) || matches!(name, "Bash" | "run_command" | "Grep" | "Glob" | "grep_search" | "find_by_name" | "list_dir" | "LS")
}

/// A tool call's first line: its verb and argument. `live` makes its verb shimmer, as the call claude's turn waits on.
#[allow(clippy::too_many_arguments)]
fn tool_head(tool: &Tool, background: Option<Background>, ix: usize, entity: WeakEntity<ChatView>, live: bool, cwd: Option<&Path>, home: &Path, touch: bool) -> Stateful<Div> {
    let look = tool_view::look(&tool.name);
    let path = || waddle_protocol::chat::file_path(&tool.input).map(|p| tool_view::short_path(p, cwd, home));
    let (subject, argument) = match tool.name.as_str() {
        _ if is_file_tool(&tool.name) => (None, path()),
        "call_mcp_tool" => {
            let server = tool.input["ServerName"].as_str().unwrap_or("");
            let name = tool.input["ToolName"].as_str().unwrap_or("mcp");
            let subj = if server.is_empty() { name.to_string() } else { format!("{server} · {name}") };
            (Some(subj), None)
        }
        _ if look.done == "Called" => (Some(tool_view::subject(&tool.name)), Some(tool_summary(&tool.name, &tool.input, home))),
        _ => (None, Some(tool_summary(&tool.name, &tool.input, home))),
    };
    let failed = tool.failed();
    rail_head(("tool", ix), entity, ix, touch)
        .child(if tool.waiting { up_next() } else { live_verb(tool_view::verb(tool, background), live, if failed { theme::error() } else { theme::text() }) })
        .when_some(subject, |d, s| d.child(div().flex_none().text_color(theme::secondary()).child(s)))
        .when_some(argument.filter(|a| !a.is_empty()), |d, a| d.child(arg_el(a, is_mono(&tool.name))))
}

/// One call in an open run: its verb and argument, below it the first lines of an edit's diff,
/// and once opened the call's whole input and output (see `ChatView::toggle_call`).
#[allow(clippy::too_many_arguments)]
fn call_block(tool: &Tool, ix: usize, open: bool, entity: WeakEntity<ChatView>, cwd: Option<&Path>, home: &Path, touch: bool, window: &mut Window, cx: &mut App) -> Div {
    let body = motion::fold(("call-body", ix), open, window, cx);
    let preview = motion::fold(("call-preview", ix), !open, window, cx);
    let toggle = |id: (&'static str, usize), entity: WeakEntity<ChatView>| {
        div().id(id).when(touch, |d| d.min_h(theme::TOUCH_SM).flex().items_center()).cursor_pointer()
            .on_click(move |_, _, cx| { entity.update(cx, |this, cx| this.toggle_call(ix, cx)).ok(); })
    };
    let head_entity = entity.clone();
    let line = call_line(tool, tool.background, cwd, home).id(("call", ix)).when(touch, |d| d.min_h(theme::TOUCH_SM)).cursor_pointer()
        .on_click(move |_, _, cx| { head_entity.update(cx, |this, cx| this.toggle_call(ix, cx)).ok(); });
    let hunks = if timeline::group_of(tool) == Some(Group::Edit) { tool_view::hunks(tool) } else { vec![] };
    let path = waddle_protocol::chat::file_path(&tool.input).unwrap_or("");
    let has_more = diff_view::line_count(&hunks) > DIFF_PREVIEW;
    let expand_entity = entity.clone();
    div().flex().flex_col().child(line)
        .children(body.show(|| {
            tool_body(tool, ix, cx).when(!hunks.is_empty() && has_more, |d| {
                d.child(toggle(("diff-less", ix), entity)
                    .pt(theme::TIGHT_GAP).text_xs().text_color(theme::faint())
                    .hover(|s| s.text_color(theme::text()))
                    .child("Show less"))
            })
        }))
        .children((!hunks.is_empty()).then(|| preview.show(|| {
            let (diff, more) = diff_view::diff(("diff-preview", ix), path, &hunks, DIFF_PREVIEW, cx);
            card().mt(theme::TIGHT_GAP).mb(theme::TIGHT_GAP).child(diff.when(more > 0, |d| {
                d.child(toggle(("diff-more", ix), expand_entity)
                    .pt(theme::TIGHT_GAP).text_color(theme::primary())
                    .hover(|s| s.opacity(0.8))
                    .child(format!("… {more} more lines")))
            }))
        })).flatten())
}

/// A call as a line in a list: verb, argument, an edit's line counts, and on the right a
/// command's result.
fn call_line(tool: &Tool, background: Option<Background>, cwd: Option<&Path>, home: &Path) -> Div {
    let target = match waddle_protocol::chat::file_path(&tool.input) {
        Some(p) if is_file_tool(&tool.name) => tool_view::short_path(p, cwd, home),
        _ => tool_summary(&tool.name, &tool.input, home),
    };
    let failed = tool.failed();
    let stats = timeline::edit_stats(tool).filter(|_| tool.result.is_some() && !tool.is_error);
    let summary = timeline::is_command(tool).then(|| timeline::command_summary(tool)).flatten();
    div().min_w_0().min_h(theme::META_LINE).flex().items_center().gap(theme::ICON_GAP).text_xs()
        .child(div().flex_none().min_w(CALL_VERB).text_color(if failed { theme::error() } else { theme::secondary() })
            .child(tool_view::verb(tool, background)))
        .child(div().min_w_0().truncate().text_color(theme::faint()).when(is_mono(&tool.name), |d| d.font_family(theme::font_mono())).child(target))
        .when_some(stats, |d, (_, added, removed)| d.child(ui::line_counts(added, removed)))
        .child(div().flex_1())
        .when_some(summary, |d, s| d.child(right_el(s, if failed { theme::error() } else { theme::faint() })))
}

/// A subagent's call in its row's open list: a small dot, then the call's line.
fn step_line(tool: &Tool, background: Option<Background>, cwd: Option<&Path>, home: &Path) -> Div {
    let running = background.map_or(tool.result.is_none(), |b| b == Background::Running);
    let colour = if running && !tool.waiting { theme::info() } else if tool.failed() { theme::error() } else { theme::faint().opacity(0.6) };
    div().flex().items_center().gap(theme::ICON_GAP)
        .child(div().flex_none().size(Rems(6. / theme::REM)).rounded_full().bg(colour))
        .child(call_line(tool, background, cwd, home).flex_1())
}

/// A todo list's progress: a segment per item, green when done, the accent while in progress.
fn progress(todos: &[Todo]) -> Div {
    div().flex_none().flex().gap(px(2.)).children(todos.iter().map(|t| div().w(px(14.)).h(px(4.)).rounded(px(2.)).bg(match t.status {
        TodoStatus::Done => theme::success(),
        TodoStatus::InProgress => theme::info(),
        TodoStatus::Failed => theme::error(),
        TodoStatus::Pending | TodoStatus::Skipped => rail_colour(),
    })))
}

/// The box an expanded call's input, output or diff sits in.
fn card() -> Div {
    let d = div().p(theme::ICON_GAP).rounded(theme::RADIUS_SM);
    d.bg(black().opacity(0.14)).border_1().border_color(theme::edge())
}

/// An expanded tool call: its input and its output. A subagent's steps show in its row (see
/// `ChatView::item_row`).
fn tool_body(tool: &Tool, ix: usize, cx: &App) -> Div {
    let hunks = tool_view::hunks(tool);
    let input = tool_input(("tool-text", ix), &tool.name, &tool.input, &hunks, cx);
    let input = if hunks.is_empty() {
        div().max_h(theme::LIST_SM).overflow_y_scrollbar().id(("tool-input", ix)).child(input).into_any_element()
    } else {
        input.into_any_element()
    };
    let mut body = card().mt(theme::TIGHT_GAP).flex().flex_col().gap(theme::TIGHT_GAP).child(input);
    let is_todo = !parse_todos(&tool.name, &tool.input).is_empty();
    if let Some(out) = tool.result.as_ref().filter(|o| !o.is_empty() && (!is_todo || tool.is_error)) {
        body = body.child(div().h(px(1.)).bg(rail_colour()))
            .child(mono_selectable(("tool-output", ix), clip(out, 40), if tool.is_error && tool.id != BASH_MODE { theme::error() } else { theme::faint() }));
    }
    if !tool.stderr.is_empty() {
        body = body.child(div().h(px(1.)).bg(rail_colour())).child(mono_selectable(("tool-stderr", ix), clip(&tool.stderr, 40), theme::error()));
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

/// The owner's message bubble, tinted with the accent, rimmed, with a tail at the bottom right; end
/// it with `theme::highlight(theme::card_radius())`.
fn bubble() -> Div {
    let d = div().max_w(relative(BUBBLE)).px(theme::PANEL_PAD).py(theme::ICON_GAP).flex().flex_col().gap(theme::ICON_GAP);
    d.relative().rounded(theme::card_radius()).rounded_br(theme::RADIUS)
        .bg(theme::primary().opacity(0.16)).border_1().border_color(theme::primary().opacity(0.3))
}

/// Who sent a message, as its row shows them.
struct Peer {
    name: String,
    /// What the sender is: "bot", "chat" or "subagent".
    kind: Option<&'static str>,
    avatar: Avatar,
}

enum Avatar {
    Image(Arc<Image>),
    /// The first letter of the name on its colour, as a bot without an avatar shows in the sidebar.
    Letter(String),
    Icon(IconName),
}

impl ChatView {
    /// `bot-<name>` is a bot and `pd-<session id prefix>` another chat, as hc names their
    /// terminals (`hc::terminal_name` in the waddle crate).
    fn peer(&self, from: &Sender, cx: &App) -> Peer {
        let app = self.app.upgrade();
        let app = app.as_ref().map(|a| a.read(cx));
        let other = |name: &str, icon| Peer { name: name.to_string(), kind: None, avatar: Avatar::Icon(icon) };
        match from {
            Sender::Session(name) => other(name, IconName::MessageSquare),
            Sender::Subagent(name) => Peer { name: name.clone(), kind: Some("subagent"), avatar: Avatar::Icon(IconName::Bot) },
            Sender::Terminal(name) => {
                if let Some(bot) = name.strip_prefix("bot-") {
                    let avatar = app.and_then(|a| a.avatar(bot)).map_or_else(|| Avatar::Letter(bot.to_string()), Avatar::Image);
                    Peer { name: bot.to_string(), kind: Some("bot"), avatar }
                } else if let Some(prefix) = name.strip_prefix("pd-") {
                    let title = app.and_then(|a| a.session_by_prefix(prefix)).map(|s| s.title.clone()).filter(|t| !t.is_empty());
                    Peer { name: title.unwrap_or_else(|| name.clone()), kind: Some("chat"), avatar: Avatar::Icon(IconName::MessageSquare) }
                } else {
                    other(name, IconName::SquareTerminal)
                }
            }
        }
    }
}

/// How wide (in rems) a pane is at most for a long message from another session to fold.
const PHONE_WIDTH: f32 = 32.;
/// How many lines a subagent's report shows unfolded.
const REPORT_LINES: usize = 12;
const PEER_AVATAR: Rems = Rems(24. / theme::REM);
/// Where its bubble's side starts.
const PEER_TEXT: Rems = Rems(theme::CONTENT_PAD.0 + PEER_AVATAR.0 + theme::ICON_GAP.0);

/// A message from another session: on the left, the sender's avatar beside a neutral bubble (the
/// owner's mirrored), the sender's name, kind and time above it.
fn peer_row(peer: &Peer, at: Option<i64>, body: impl IntoElement) -> Div {
    let time = at.map(|t| { let (_, h, m) = platform::local(t); format!("· {h:02}:{m:02}") });
    let head = div().pl(PEER_AVATAR + theme::ICON_GAP).flex().items_baseline().gap(theme::TIGHT_GAP).text_xs()
        .child(div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).text_color(theme::text()).child(peer.name.clone()))
        .children(peer.kind.map(|k| div().flex_none().text_color(theme::faint()).child(k)))
        .children(time.map(|t| div().flex_none().text_color(theme::faint()).child(t)));
    let bubble = div().max_w(relative(BUBBLE)).min_w_0().px(theme::PANEL_PAD).py(theme::ICON_GAP).flex().flex_col().gap(theme::ICON_GAP);
    let bubble = bubble.relative().rounded(theme::card_radius()).rounded_bl(theme::RADIUS)
        .bg(white().opacity(0.05)).border_1().border_color(theme::edge());
    div().px(theme::CONTENT_PAD).py(theme::ROW_PAD_Y).flex().flex_col().gap(theme::TIGHT_GAP)
        .child(head)
        .child(div().flex().items_end().gap(theme::ICON_GAP)
            .child(avatar_el(&peer.avatar))
            .child(bubble.child(body).child(theme::highlight(theme::card_radius()))))
}

fn avatar_el(avatar: &Avatar) -> AnyElement {
    let d = div().flex_none().size(PEER_AVATAR).rounded_full().overflow_hidden().flex().items_center().justify_center();
    match avatar {
        Avatar::Image(image) => d.child(img(image.clone()).size_full().rounded_full().object_fit(ObjectFit::Cover)),
        Avatar::Letter(name) => d.bg(theme::name_colour(name)).text_xs().font_weight(FontWeight::BOLD).text_color(white())
            .child(name.chars().next().unwrap_or('?').to_uppercase().to_string()),
        Avatar::Icon(icon) => d.bg(theme::sidebar()).border_1().border_color(theme::edge())
            .child(Icon::new(*icon).size(theme::ICON_XS).text_color(theme::secondary())),
    }.into_any_element()
}

pub(crate) fn to_gpui_image(img_bytes: &ImageBytes) -> Arc<Image> {
    let format = match img_bytes.kind {
        ImageKind::Png => ImageFormat::Png,
        ImageKind::Jpeg => ImageFormat::Jpeg,
        ImageKind::Gif => ImageFormat::Gif,
        ImageKind::Webp => ImageFormat::Webp,
    };
    Arc::new(Image::from_bytes(format, img_bytes.bytes.to_vec()))
}

pub(crate) fn cached_image(cache: &mut HashMap<usize, CachedImage>, img_bytes: &ImageBytes) -> CachedImage {
    let key = Arc::as_ptr(&img_bytes.bytes) as *const () as usize;
    if let Some(hit) = cache.get(&key)
        && Arc::ptr_eq(&hit.src, &img_bytes.bytes)
    {
        return hit.clone();
    }
    let image = to_gpui_image(img_bytes);
    let size = crate::image_viewer::image_dimensions(&image.bytes);
    let new = CachedImage { src: img_bytes.bytes.clone(), image, size, spot: Arc::default() };
    cache.insert(key, new.clone());
    new
}

/// An image at its own size, scaled down to fit `room` and the caps, keeping its aspect ratio
/// (an `img` keeps its own height when only its width is capped); a click opens it large (see
/// `Waddle::show_image`).
pub(crate) fn image_el(
    img_bytes: &ImageBytes,
    cache: &mut HashMap<usize, CachedImage>,
    app: WeakEntity<Waddle>,
    room: Rems,
    rem: Pixels,
) -> Stateful<Div> {
    let CachedImage { image, size, spot, .. } = cached_image(cache, img_bytes);
    let (big, out) = (image.clone(), spot.is_out());
    let mut mark = None;
    let el = match size {
        Some((w, h)) => {
            let (w, h) = (w as f32 / f32::from(rem), h as f32 / f32::from(rem));
            let scale = (room.0 / w).min(theme::IMAGE.0 / w).min(theme::LIST.0 / h).min(1.);
            let (w, h) = (rems(w * scale), rems(h * scale));
            mark = Some(spot.mark().absolute().top_0().left_0().w(w).h(h));
            img(image).w(w).h(h)
        }
        None => img(image).max_w(theme::IMAGE).max_h(theme::LIST),
    };
    div().id(("image", big.id() as usize)).cursor_pointer()
        .on_click(move |_, window, cx| { app.update(cx, |app, cx| app.show_image(big.clone(), spot.clone(), window, cx)).ok(); })
        .child(el.object_fit(ObjectFit::Contain).when(out, |i| i.opacity(0.)))
        .children(mark)
}

/// A `ui::text_button` that runs `on_click`.
fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, tint: Option<Hsla>, touch: bool, on_click: impl Fn(&mut Window, &mut App) + 'static) -> Stateful<Div> {
    ui::text_button(id, label, tint, touch).on_click(move |_, window, cx| on_click(window, cx))
}

/// The " (Recommended)" suffix AskUserQuestion puts on the option it recommends. The answer
/// sends the label as given; the card shows the suffix as a badge.
const RECOMMENDED: &str = " (Recommended)";

fn is_recommended(label: &str) -> bool {
    label.ends_with(RECOMMENDED)
}

fn option_name(label: &str) -> &str {
    label.strip_suffix(RECOMMENDED).unwrap_or(label)
}

/// The uuids of the queued messages "Send now" applies to: not a `!` command, which the bridge
/// runs from its own queue. A bridge without `queue_ops` has no "Send now".
fn sendable_queued(outbox: &[Outgoing], queue_ops: bool) -> Vec<String> {
    if !queue_ops { return vec![] }
    outbox.iter().filter(|o| o.queued && !o.text.starts_with('!')).map(|o| o.uuid.clone()).collect()
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use super::always_label;

    #[test]
    fn ctrl_enter_sends_queued_messages_but_not_bash_commands() {
        use waddle_protocol::chat::Outgoing;
        let o = |uuid: &str, text: &str, queued| Outgoing { uuid: uuid.into(), text: text.into(), images: vec![], queued };
        let outbox = [o("a", "one", true), o("b", "!ls", true), o("c", "pending", false), o("d", "two", true)];
        assert_eq!(super::sendable_queued(&outbox, true), ["a", "d"]);
        assert!(super::sendable_queued(&outbox, false).is_empty());
    }

    #[test]
    fn subagent_activity_names_the_latest_call_without_running() {
        use serde_json::{Value, json};
        use waddle_protocol::chat::{Item, Run, Tool};
        let tool = |name: &str, input: Value, children: Vec<Item>| Tool { id: String::new(), name: name.into(), input, result: None, stderr: String::new(),
            is_error: false, images: vec![], children, run: None, denied: None, patch: Value::Null, duration_ms: None, started: None, background: None, carried: false, waiting: false };
        let run = Run { kind: "general-purpose".into(), activity: Some("Running Check the branch".into()), tokens: 0, started: None };
        assert_eq!(super::subagent_activity(&tool("Agent", json!({}), vec![]), &run).as_deref(), Some("Check the branch"));
        let calls = |c: Tool| tool("Agent", json!({}), vec![Item::Tool(tool("Read", json!({"file_path": "/w/a.rs"}), vec![])), Item::Tool(c)]);
        assert_eq!(super::subagent_activity(&calls(tool("Bash", json!({"command": "cargo test\nmore"}), vec![])), &run).as_deref(), Some("Bash: cargo test"));
        assert_eq!(super::subagent_activity(&calls(tool("Edit", json!({"file_path": "/w/src/chat.rs"}), vec![])), &run).as_deref(), Some("Edit chat.rs"));
        assert_eq!(super::subagent_activity(&calls(tool("Grep", json!({"pattern": "fn main"}), vec![])), &run).as_deref(), Some("Grep fn main"));
    }

    #[test]
    fn recommended_suffix_becomes_a_badge() {
        assert!(super::is_recommended("Todos (Recommended)"));
        assert_eq!(super::option_name("Todos (Recommended)"), "Todos");
        assert_eq!(super::option_name("Work items"), "Work items");
    }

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
