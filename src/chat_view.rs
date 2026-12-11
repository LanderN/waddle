//! One session's chat: the transcript as messages, collapsed thinking and tool calls (a
//! subagent's work inside its Agent call), diffs and images, permission requests and questions,
//! and the composer. A subagent's view shows its conversation the same way, read-only.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::input::{IndentInline, Input, InputEvent, InputState, MoveRight, OutdentInline, Textarea, TextareaState};
use gpui_kit::component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_kit::component::text::TextView;
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::Value;

use crate::app::{EFFORTS, MODELS, MODES, Paddock, SessionOption};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Icon, Sizable};

use crate::chat::{Answer, Item, PartialKind, Tool, Transcript, image_message, model_label, tool_summary};
use crate::theme;
use crate::tool_view::{self, Layout};

/// Claude Code's own words to Claude when the owner says No to a tool call.
const REJECTED: &str = "The user doesn't want to proceed with this tool use. The tool use was rejected (eg. if it was a file edit, the new_string was NOT written to the file).";
const REJECTED_NOTE: &str = "Note: The user's next message may contain a correction or preference. Pay close attention — if they explain what went wrong or how they'd prefer you to work, consider saving that to memory for future sessions.";

pub struct ChatView {
    pub session: String,
    /// For a subagent's view: its Agent call's id (see `Transcript::view`).
    agent: Option<String>,
    app: WeakEntity<Paddock>,
    transcript: Transcript,
    scroller: Entity<MessageScrollerState>,
    input: Entity<TextareaState>,
    /// Tool calls and thinking blocks the owner opened, by item index.
    open: HashSet<usize>,
    /// Which items fold into runs (see `Layout`).
    layout: Layout,
    /// Runs the owner opened, by first item.
    open_runs: HashSet<usize>,
    /// The run shown open while claude works in it (see `Layout::live`).
    live: Option<usize>,
    /// An open question's picked options, by item and question index.
    picked: HashMap<(usize, usize), Vec<String>>,
    /// An open question's free-text answer, by item and question index.
    other: HashMap<(usize, usize), Entity<InputState>>,
    /// The highlighted entry in the command menu (see `commands`).
    pick: usize,
    /// Images pasted into the composer: mime type and bytes.
    attachments: Vec<(String, Vec<u8>)>,
    /// The pane's width in rems (see `theme::width_probe`).
    width: std::rc::Rc<std::cell::Cell<f32>>,
    _poll: Task<()>,
    _subscription: Subscription,
}

/// The composer's placeholder when claude suggests nothing.
const PLACEHOLDER: &str = "Message Claude";

impl ChatView {
    /// `transcript` is where its bridge writes (see `Paddock::transcript_of`); none until known.
    /// With `agent`, the view of that subagent.
    pub fn new(session: String, agent: Option<String>, transcript: Option<std::path::PathBuf>, app: WeakEntity<Paddock>,
        window: &mut Window, cx: &mut Context<Self>) -> Self {
        let transcript = Transcript::open(transcript);
        let rows = transcript.view(agent.as_deref()).len() + 1;
        let scroller = cx.new(|cx| MessageScrollerState::new(rows, cx));
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 12)
            .placeholder(PLACEHOLDER)
            .submit_on_enter(true));
        let subscription = cx.subscribe_in(&input, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
            match ev {
                InputEvent::PressEnter { shift: false, .. } => this.submit(window, cx),
                // The send button, and an open permission card's Allow button, follow the text.
                InputEvent::Change => { this.pick = 0; cx.notify() }
                _ => {}
            }
        });
        // The bridge appends to the transcript; read what is new a few times a second, through hc
        // twice a second on another machine.
        let mut second = 0;
        let poll = cx.spawn(async move |this, cx| loop {
            let Ok(remote) = this.update(cx, |this, cx| {
                if !this.transcript.has_path()
                    && let Some(path) = this.app.upgrade().and_then(|app| app.read(cx).transcript_of(&this.session)) {
                        this.transcript.set_path(path);
                    }
                this.transcript.remote()
            }) else { break };
            let fetched = match remote {
                Some((machine, path, from)) => {
                    cx.background_executor().timer(Duration::from_millis(500)).await;
                    Some(cx.background_executor().spawn(async move { crate::chat::fetch(&machine, &path, from) }).await)
                }
                None => {
                    cx.background_executor().timer(Duration::from_millis(150)).await;
                    None
                }
            };
            let alive = this.update(cx, |this, cx| {
                let items = this.transcript.view(this.agent.as_deref());
                let before = items.len();
                // In a subagent's view only its running calls change in place.
                let running = items.iter().position(|i| matches!(i, Item::Tool(t) if t.result.is_none()));
                let changed = match &fetched {
                    Some(lines) => this.transcript.add_lines(lines),
                    None => this.transcript.poll(),
                };
                if changed {
                    let after = this.transcript.view(this.agent.as_deref()).len();
                    let touched = if this.agent.is_some() { running } else { this.transcript.touched };
                    // The last row holds the streaming text and the working marker.
                    let mut from = touched.unwrap_or(before).min(before.saturating_sub(1));
                    let was_live = this.live;
                    this.relayout();
                    // A run that formed, grew or closed redraws from its first item.
                    for start in [this.layout.run_of.get(from).copied().flatten(), was_live].into_iter().flatten() {
                        from = from.min(start);
                    }
                    this.scroller.update(cx, |s, cx| {
                        if after > before { s.append(after - before, cx); }
                        s.remeasure_items(from..after + 1, cx);
                    });
                    cx.notify();
                }
                // The subagents panel counts their time in seconds.
                let now = crate::store::now_ms() / 1000;
                if now != second && this.agent.is_none() && !this.transcript.running().is_empty() {
                    second = now;
                    cx.notify();
                }
            });
            if alive.is_err() { break }
        });
        input.update(cx, |s, cx| s.focus(window, cx));
        let mut view = ChatView { session, agent, app, transcript, scroller, input, open: HashSet::new(), layout: Layout::default(),
            open_runs: HashSet::new(), live: None, picked: HashMap::new(), pick: 0,
            other: HashMap::new(), attachments: vec![], width: Default::default(),
            _poll: poll, _subscription: subscription };
        view.relayout();
        view
    }

    fn relayout(&mut self) {
        let items = self.transcript.view(self.agent.as_deref());
        self.layout = Layout::of(items);
        self.live = self.layout.live(items);
    }

    /// A subagent view's title: its Agent call's description.
    pub fn title(&self) -> Option<String> {
        let tool = self.transcript.subagent(self.agent.as_deref()?)?;
        Some(tool_summary(&tool.name, &tool.input))
    }

    /// Whether the subagent this view shows is running.
    fn agent_running(&self) -> bool {
        self.agent.as_deref().and_then(|a| self.transcript.subagent(a)).is_some_and(|t| t.result.is_none())
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.input.update(cx, |s, cx| s.focus(window, cx));
    }

    pub fn context(&self) -> Option<(u64, u64)> {
        self.transcript.context
    }

    /// The request claude waits on, if any, by item index.
    fn pending(&self) -> Option<usize> {
        self.transcript.items.iter().rposition(|i| matches!(i,
            Item::Permission { answer: Answer::Pending, .. } | Item::Question { answer: Answer::Pending, .. }))
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_string();
        if text.is_empty() && self.attachments.is_empty() { return }
        // While claude waits on a request, typing answers it, as in Claude Code's own prompts.
        if let Some(ix) = self.pending().filter(|_| !text.is_empty()) {
            self.input.update(cx, |s, cx| s.set_value("", window, cx));
            return self.answer_by_typing(ix, text, window, cx);
        }
        let line = if self.attachments.is_empty() { text } else { image_message(&text, &self.attachments) };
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
                self.submit(window, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// Tab, or right arrow, in the empty composer takes claude's suggestion (its placeholder).
    fn accept_suggestion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(suggestion) = self.transcript.suggestion.clone() else { return };
        if !self.input.read(cx).value().is_empty() { return }
        self.input.update(cx, |s, cx| s.insert(suggestion, window, cx));
        cx.stop_propagation();
    }

    fn interrupt(&mut self, cx: &mut Context<Self>) {
        let id = self.session.clone();
        self.app.update(cx, |app, cx| app.interrupt(&id, cx)).ok();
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

    /// Typed text for a pending request. A permission is denied with the text as what to do
    /// instead, worded as Claude Code's "No, and tell Claude what to do differently". For a
    /// question it is the typed answer ("Type something else") of the first question still
    /// unanswered; the answers go once every question has one.
    fn answer_by_typing(&mut self, ix: usize, text: String, window: &mut Window, cx: &mut Context<Self>) {
        match &self.transcript.items[ix] {
            Item::Permission { request_id, .. } => {
                let rid = request_id.clone();
                let message = format!("{REJECTED} To tell you how to proceed, the user said:\n{text}\n\n{REJECTED_NOTE}");
                self.respond(&rid, serde_json::json!({"behavior": "deny", "message": message}), cx);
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
                        .or_insert_with(|| cx.new(|cx| InputState::new(window, cx).placeholder("Other answer"))).clone();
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

    /// Attaches images picked in a file dialog.
    fn pick_images(&mut self, cx: &mut Context<Self>) {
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
                    if let Ok(bytes) = std::fs::read(&path) { this.attachments.push((mime.into(), bytes)) }
                }
                cx.notify();
            }).ok();
        }).detach();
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

    fn toggle_run(&mut self, start: usize, cx: &mut Context<Self>) {
        if !self.open_runs.remove(&start) { self.open_runs.insert(start); }
        let end = self.layout.run_end[&start];
        self.scroller.update(cx, |s, cx| { s.remeasure_items(start..end + 1, cx); });
        cx.notify();
    }

    /// A row: an item, or for a run its line (first item) and, once open, its items under it.
    fn row(&mut self, ix: usize, working: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(start) = self.layout.run_of.get(ix).copied().flatten() else { return self.item_row(ix, working, window, cx) };
        let open = self.live == Some(start) || self.open_runs.contains(&start);
        let item = open.then(|| div().pl(theme::NEST).child(self.item_row(ix, working, window, cx)));
        if ix != start { return item.map_or_else(|| div().into_any_element(), |i| i.into_any_element()) }
        let end = self.layout.run_end[&start];
        let tools = self.transcript.view(self.agent.as_deref())[start..=end].iter().filter_map(|i| if let Item::Tool(t) = i { Some(t) } else { None });
        let running = tools.clone().any(|t| t.result.is_none());
        let label = tool_view::run_label(tools);
        let has_label = !label.is_empty();
        let line = div().min_w_0().flex().gap(theme::TIGHT_GAP).overflow_hidden().whitespace_nowrap()
            .children(label.into_iter().enumerate().map(|(i, seg)| div().flex_none().flex().gap(theme::TIGHT_GAP)
                .child(format!("{}{}", if i > 0 { "· " } else { "" }, seg.text))
                .when_some(seg.lines, |d, (added, removed)| d.child(line_counts(added, removed)))));
        let entity = cx.entity().downgrade();
        div().flex().flex_col()
            .child(div().px(theme::CONTENT_PAD).py(theme::ROW_GAP).child(
                div().id(("run", ix)).flex().gap(theme::ICON_GAP).items_center().text_sm().text_color(theme::faint())
                    .cursor_pointer().rounded(theme::RADIUS_SM).px(theme::TIGHT_GAP).hover(|s| s.bg(theme::surface()))
                    .on_click(move |_, _, cx| { entity.update(cx, |this, cx| this.toggle_run(start, cx)).ok(); })
                    .child(Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(theme::ICON_XS))
                    .child(if has_label { line.into_any_element() } else { div().child("Thought").into_any_element() })
                    .when(running, |d| d.child(Spinner::new().color(theme::info())))))
            .children(item)
            .into_any_element()
    }

    /// The last row: the block claude is writing, or a marker while it works. A tool call being
    /// written shows as its verb, inside the live run when there is one.
    fn partial_row(&self, ix: usize, working: bool) -> AnyElement {
        let p = &self.transcript.partial;
        let row = div().px(theme::CONTENT_PAD).pb(theme::PANEL_PAD);
        // What claude writes is the chat's own, not a subagent's.
        if self.agent.is_some() || p.text.is_empty() && !matches!(p.kind, PartialKind::Tool(_)) {
            return row.when(working, |d| d.child(div().px(theme::TIGHT_GAP).flex().gap(theme::ICON_GAP).items_center().text_sm()
                    .text_color(theme::Status::Working.colour())
                    .child(div().flex_none().w(theme::ICON).flex().justify_center().child(Spinner::new().color(theme::Status::Working.colour())))
                    .child(div().font_weight(FontWeight::MEDIUM).child("Working").with_animation("working",
                        Animation::new(Duration::from_secs(2)).repeat().with_easing(pulsating_between(0.4, 1.)), |d, t| d.opacity(t)))))
                .into_any_element();
        }
        match &p.kind {
            PartialKind::Text => row.child(TextView::markdown(("partial", ix), p.text.clone()).selectable(true)),
            PartialKind::Tool(name) => {
                let look = tool_view::look(name);
                let verb = if look.done == "Called" { format!("{} {}", look.running, tool_view::subject(name)) } else { look.running.to_string() };
                let row = row.child(div().px(theme::TIGHT_GAP).flex().gap(theme::ICON_GAP).items_center().text_sm()
                    .child(div().flex_none().w(theme::ICON).flex().justify_center().child(Spinner::new().color(theme::info())))
                    .child(div().text_color(theme::secondary()).font_weight(FontWeight::MEDIUM).child(verb)));
                div().when(self.live.is_some(), |d| d.pl(theme::NEST)).child(row)
            }
        }.into_any_element()
    }

    fn item_row(&mut self, ix: usize, working: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(item) = self.transcript.view(self.agent.as_deref()).get(ix) else { return self.partial_row(ix, working) };
        let entity = cx.entity().downgrade();
        match item {
            Item::User { text, images } => {
                let (copy, edit) = (text.clone(), text.clone());
                div().group("message").px(theme::CONTENT_PAD).py(theme::ROW_PAD_Y).flex().flex_col().items_end().child(
                    div().max_w(relative(0.85)).px(theme::PANEL_PAD).py(theme::ICON_GAP).rounded(theme::RADIUS).bg(theme::bubble()).flex().flex_col().gap(theme::ICON_GAP)
                        .children(images.iter().map(|i| image_el(i.clone())))
                        .when(!text.is_empty(), |d| d.child(TextView::markdown(("user", ix), text.clone()).selectable(true))))
                    .when(!text.is_empty(), |d| d.child(message_actions()
                        .child(action(("copy", ix), IconName::Copy, "Copy", move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))))
                        .when(self.agent.is_none(), |d| d.child(action(("edit", ix), IconName::Pencil, "Edit", move |window, cx| {
                            entity.update(cx, |this, cx| this.input.update(cx, |s, cx| { s.set_value(edit.clone(), window, cx); s.focus(window, cx) })).ok();
                        })))))
                    .into_any_element()
            }
            Item::Assistant { text } => {
                let copy = text.clone();
                div().group("message").px(theme::CONTENT_PAD).py(theme::ROW_PAD_Y).flex().flex_col()
                    .child(TextView::markdown(("assistant", ix), text.clone()).selectable(true))
                    .child(message_actions()
                        .child(action(("copy", ix), IconName::Copy, "Copy", move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone())))))
                    .into_any_element()
            }
            Item::Thinking { text } => {
                let open = self.open.contains(&ix);
                div().px(theme::CONTENT_PAD).py(theme::ROW_GAP).flex().flex_col()
                    .child(header_row(("thinking", ix), entity, ix, Icon::new(IconName::Brain).size(theme::ICON_XS).text_color(theme::faint()).into_any_element(),
                        "Thought".into(), None, Some(text.lines().next().unwrap_or("").to_string()), false))
                    .when(open, |d| d.child(div().ml(theme::NEST).my(theme::TIGHT_GAP).text_sm().italic().text_color(theme::faint())
                        .child(text.clone())))
                    .into_any_element()
            }
            Item::Tool(tool) => {
                let open = self.open.contains(&ix);
                div().px(theme::CONTENT_PAD).py(theme::ROW_GAP).flex().flex_col()
                    .child(tool_header(tool, ix, entity, self.transcript.cwd.as_deref()))
                    .when_some(tool.run.as_ref().and_then(|r| r.activity.clone()), |d, p| d.child(div().ml(theme::NEST).text_xs().text_color(theme::faint()).truncate().child(p)))
                    .when_some(tool.denied.clone(), |d, why| d.child(div().ml(theme::NEST).text_xs().text_color(theme::error()).truncate().child(format!("Denied: {why}"))))
                    .when(open, |d| d.child(tool_body(tool)))
                    .children(tool.images.iter().map(|i| div().pl(theme::NEST).pt(theme::TIGHT_GAP).child(image_el(i.clone()))))
                    .into_any_element()
            }
            // A request claude withdrew needs nothing from the owner any more.
            Item::Permission { answer: Answer::Withdrawn, .. } | Item::Question { answer: Answer::Withdrawn, .. } =>
                div().into_any_element(),
            Item::Permission { request_id, tool, input, suggestions, answer } => {
                let rules = suggestions.as_array().filter(|s| !s.is_empty()).map(|_| suggestions.clone());
                let pending = *answer == Answer::Pending;
                let noted = !self.input.read(cx).value().trim().is_empty();
                let buttons = |e: &WeakEntity<Self>| {
                    let mk = |allow: bool, always: bool| {
                        let (e, rid, inp, rules) = (e.clone(), request_id.clone(), input.clone(), rules.clone());
                        move |window: &mut Window, cx: &mut App| {
                            let always = if always { rules.as_ref() } else { None };
                            e.update(cx, |this, cx| this.answer(&rid, &inp, allow, always, window, cx)).ok();
                        }
                    };
                    div().flex().flex_wrap().gap(theme::ICON_GAP).items_center()
                        .child(button(("allow", ix), if noted { "Yes, and tell Claude what to do next".into() } else { "Yes".into() },
                            theme::primary(), mk(true, false)))
                        .when_some(rules.as_ref(), |d, r| d.child(button(("always", ix), always_label(r), theme::surface(), mk(true, true))))
                        .child(button(("deny", ix), "No".into(), theme::surface(), mk(false, false)))
                };
                div().px(theme::CONTENT_PAD).py(theme::ROW_PAD_Y).child(div().p(theme::PANEL_PAD).rounded(theme::RADIUS).border_1()
                    .border_color(if pending { theme::warning() } else { theme::divider() })
                    .flex().flex_col().gap(theme::ICON_GAP)
                    .child(div().text_sm().text_color(theme::warning()).child(format!("{tool} wants permission")))
                    .child(div().text_xs().text_color(theme::faint()).child(tool_summary(tool, input)))
                    .child(div().p(theme::ICON_GAP).rounded(theme::RADIUS_SM).bg(theme::sidebar()).max_h(theme::LIST).overflow_hidden()
                        .child(tool_input(tool, input)))
                    .child(match answer {
                        Answer::Pending => buttons(&entity),
                        Answer::Allowed => div().text_sm().text_color(theme::success()).child("Allowed"),
                        Answer::AlwaysAllowed => div().text_sm().text_color(theme::success()).child("Always allowed"),
                        _ => div().text_sm().text_color(theme::faint()).child("Denied"),
                    })
                    .when_some(rules.as_ref().filter(|_| pending), |d, r| d.child(div().text_xs().text_color(theme::faint())
                        .child(format!("Don't ask again: {}", describe_rules(r))))))
                    .into_any_element()
            }
            Item::Question { request_id, input, answer, answers } => {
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
                let mut card = div().p(theme::PANEL_PAD).rounded(theme::RADIUS).border_1().border_color(theme::warning()).flex().flex_col().gap(theme::PANEL_PAD);
                for (qi, q) in input["questions"].as_array().into_iter().flatten().enumerate() {
                    let multi = q["multiSelect"] == true;
                    let picked = self.picked.get(&(ix, qi)).cloned().unwrap_or_default();
                    let other = self.other.entry((ix, qi)).or_insert_with(|| {
                        cx.new(|cx| InputState::new(window, cx).placeholder("Other answer"))
                    }).clone();
                    let mut options = div().flex().flex_wrap().gap(theme::ICON_GAP);
                    for (oi, o) in q["options"].as_array().into_iter().flatten().enumerate() {
                        let label = str_of(&o["label"]);
                        let on = picked.contains(&label);
                        let e = entity.clone();
                        let l = label.clone();
                        options = options.child(div().id(("option", ix * 1000 + qi * 100 + oi)).px(theme::ROW_PAD_X).py(theme::TIGHT_GAP).rounded(theme::RADIUS_SM)
                            .flex().flex_col().cursor_pointer().border_1()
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
                            .child(div().text_sm().text_color(theme::text()).child(label.clone()))
                            .when(o["description"].as_str().is_some_and(|d| d != label), |d| d.child(
                                div().text_xs().text_color(theme::faint()).child(str_of(&o["description"])))));
                    }
                    card = card.child(div().flex().flex_col().gap(theme::ICON_GAP)
                        .child(div().flex().gap(theme::ICON_GAP).items_center()
                            .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(theme::warning())
                                .child(str_of(&q["header"]).to_uppercase()))
                            .when(multi, |d| d.child(div().text_xs().text_color(theme::faint()).child("pick any"))))
                        .child(div().text_sm().text_color(theme::text()).child(str_of(&q["question"])))
                        .child(options)
                        .child(div().max_w(theme::FIELD_MAX).child(Input::new(&other))));
                }
                let (e1, e2) = (entity.clone(), entity);
                let (rid2, inp2) = (rid.clone(), inp.clone());
                card = card.child(div().flex().gap(theme::ICON_GAP)
                    .child(pill(("send-answers", ix), "Send answers", theme::primary(), move |_, cx| {
                        e1.update(cx, |this, cx| this.answer_questions(ix, &rid, &inp, cx)).ok();
                    }))
                    .child(pill(("skip", ix), "Skip", theme::surface(), move |w, cx| {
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
                if let Some(n) = pre_tokens { text += &format!(" · {} tokens before", crate::chat::tokens(*n)) }
                divider(text).into_any_element()
            }
            Item::Cleared => divider("Conversation cleared".into()).into_any_element(),
            Item::Turn => div().into_any_element(),
            Item::Note(text) => div().px(theme::CONTENT_PAD).py(theme::ROW_GAP).text_xs().text_color(theme::faint())
                .child(text.clone()).into_any_element(),
            Item::Folded { label, body } => {
                let open = self.open.contains(&ix);
                div().px(theme::CONTENT_PAD).py(theme::ROW_GAP).flex().flex_col()
                    .child(div().id(("folded", ix)).flex().gap(theme::ICON_GAP).items_center().text_xs().text_color(theme::faint())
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
        let status = theme::Status::of(self.app.upgrade().map_or("", |a| a.read(cx).word(&self.session)));
        let working = match self.agent {
            Some(_) => self.agent_running(),
            None => status == theme::Status::Working,
        };
        let placeholder = self.transcript.suggestion.as_deref().unwrap_or(PLACEHOLDER);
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
                    entity.update(cx, |this, cx| this.row(ix, working, _window, cx))
                        .unwrap_or_else(|_| div().into_any_element())
                })
                // Each item spaces itself (see `row`), from the theme's roles.
                .with_row_style(StyleRefinement::default().p_0())
                .size_full()))
            .when(self.agent.is_none(), |d| d.children(self.subagents(status)).child(self.composer(working, cx)))
    }
}

impl ChatView {
    /// The composer, after Paseo's: one card with the images, the text, and a toolbar to attach
    /// images, see the model, and send or stop.
    /// The model, effort and permission-mode dropdowns: what the session runs with, changed on
    /// the running claude (see `Paddock::set_option`). They shrink with the pane: their labels
    /// truncate, then below `theme::COMPOSER_LABELS` only the icons show, the label in a tooltip.
    fn options(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let icons_only = self.width.get() < theme::COMPOSER_LABELS.0;
        let Some(app) = self.app.upgrade() else { return vec![] };
        let Some(s) = app.read(cx).session(&self.session).cloned() else { return vec![] };
        let label = |list: &[(Option<&str>, &'static str)], value: &Option<String>| {
            list.iter().find(|(v, _)| *v == value.as_deref()).map_or("", |(_, l)| *l).to_string()
        };
        // The model claude reports wins over the default's name.
        let model = match (&s.model, &self.transcript.model) {
            (None, Some(running)) => model_label(running),
            (chosen, _) => label(&MODELS, chosen),
        };
        [(SessionOption::Model, "model", IconName::Sparkles, model, &MODELS[..], s.model.clone()),
         (SessionOption::Effort, "effort", IconName::Brain, label(&EFFORTS, &s.effort), &EFFORTS[..], s.effort.clone()),
         (SessionOption::Mode, "mode", IconName::ShieldCheck, label(&MODES, &s.mode), &MODES[..], s.mode.clone())]
            .into_iter().map(|(option, id, icon, text, list, current)| {
                let list: Vec<(Option<String>, &'static str)> = list.iter().map(|(v, l)| (v.map(String::from), *l)).collect();
                let (app, session) = (self.app.clone(), self.session.clone());
                let button = Button::new(id).ghost().small().icon(icon);
                let button = if icons_only { button.tooltip(text) } else { button.label(text).dropdown_caret(true) };
                // A Button never shrinks; capped at a box that does, its label truncates.
                let button = button.max_w(relative(1.))
                    .dropdown_menu(move |mut menu, _, _| {
                        for (value, text) in &list {
                            let (app, session, value) = (app.clone(), session.clone(), value.clone());
                            menu = menu.item(PopupMenuItem::new(*text).checked(value == current).on_click(move |_, _, cx| {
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
    /// its view.
    fn subagents(&self, status: theme::Status) -> Option<Div> {
        let running = self.transcript.running();
        if running.is_empty() { return None }
        let now = (crate::store::now_ms() / 1000) as i64;
        let row = |glyph: AnyElement| div().flex().items_center().gap(theme::ICON_GAP).px(theme::TIGHT_GAP).text_sm()
            .child(div().flex_none().w(theme::ICON).flex().justify_center().child(glyph));
        let main = row(status.dot().into_any_element())
            .child(div().font_weight(FontWeight::MEDIUM).text_color(status.colour()).child("main"));
        let rows = running.into_iter().enumerate().map(|(i, (tool, run))| {
            let mut stats = run.started.map(|s| elapsed(now - s)).into_iter().collect::<Vec<_>>();
            if run.tokens > 0 { stats.push(format!("↓ {} tokens", crate::chat::tokens(run.tokens))) }
            let activity = run.activity.clone().unwrap_or_else(|| tool_summary(&tool.name, &tool.input));
            let (app, session, id) = (self.app.clone(), self.session.clone(), tool.id.clone());
            row(Spinner::new().color(theme::Status::Working.colour()).into_any_element())
                .id(("subagent", i)).cursor_pointer().rounded(theme::RADIUS_SM).hover(|s| s.bg(theme::surface()))
                .on_click(move |_, window, cx| { app.update(cx, |app, cx| app.open_subagent(&session, &id, window, cx)).ok(); })
                .child(div().flex_none().font_weight(FontWeight::MEDIUM).text_color(theme::secondary()).child(run.kind.clone()))
                .child(div().flex_1().min_w_0().truncate().text_color(theme::faint()).child(activity))
                .child(div().flex_none().text_xs().text_color(theme::faint()).child(stats.join(" · ")))
        });
        Some(div().px(theme::CONTENT_PAD).pt(theme::TIGHT_GAP).flex().flex_col().gap(theme::TIGHT_GAP).child(main).children(rows))
    }

    fn composer(&self, working: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let paste_entity = cx.entity().downgrade();
        let empty = self.input.read(cx).value().trim().is_empty() && self.attachments.is_empty();
        let hint = self.pending().map(|ix| match &self.transcript.items[ix] {
            Item::Question { .. } => "Enter sends what you type as your answer",
            _ => "Enter says No and tells Claude what to do instead; Yes sends it as what to do next",
        });
        let thumbs = self.attachments.iter().enumerate().map(|(i, (mime, bytes))| {
            thumbnail(mime, bytes, i, cx.listener(move |this, _, _, cx| { this.attachments.remove(i); cx.notify() }))
        });
        let (send, glyph) = if working { ("stop", IconName::Square) } else { ("send", IconName::ArrowUp) };
        let action = div().id(send).size(theme::BAR).flex_none().rounded_full().flex().items_center().justify_center()
            .cursor_pointer().bg(if working || !empty { theme::primary() } else { theme::selected() })
            .hover(|s| s.opacity(0.9))
            .on_click(cx.listener(move |this, _, window, cx| if working { this.interrupt(cx) } else { this.submit(window, cx) }))
            .child(Icon::new(glyph).size(theme::ICON).text_color(if working || !empty { theme::pane() } else { theme::faint() }));
        let commands = self.commands(cx);
        let pick = self.pick.min(commands.len().saturating_sub(1));
        let menu = (!commands.is_empty()).then(|| div().p(theme::TIGHT_GAP).rounded(theme::RADIUS).border_1().border_color(theme::divider())
            .bg(theme::surface()).flex().flex_col()
            .children(commands.into_iter().enumerate().map(|(i, c)| div().id(("command", i)).px(theme::ROW_PAD_X).py(theme::TIGHT_GAP)
                .rounded(theme::RADIUS_SM).text_sm().font_family(theme::MONO).cursor_pointer()
                .text_color(if i == pick { theme::text() } else { theme::secondary() })
                .when(i == pick, |d| d.bg(theme::selected())).hover(|s| s.bg(theme::selected()))
                .child(format!("/{c}"))
                .on_click(cx.listener(move |this, _, window, cx| this.complete(&c, window, cx))))));
        div().px(theme::CONTENT_PAD).pb(theme::PANEL_PAD).pt(theme::TIGHT_GAP).flex().flex_col().gap(theme::TIGHT_GAP)
            .when_some(hint, |d, h| d.child(div().px(theme::TIGHT_GAP).text_xs().text_color(theme::warning()).child(h)))
            .children(menu)
            .child(div().flex().flex_col().gap(theme::ICON_GAP).px(theme::PANEL_PAD).pt(theme::PANEL_PAD).pb(theme::ICON_GAP).rounded(theme::RADIUS_XL).border_1()
                .border_color(theme::divider()).bg(theme::surface())
                .when(!self.attachments.is_empty(), |d| d.child(div().flex().gap(theme::ICON_GAP).children(thumbs)))
                .child(Textarea::new(&self.input).appearance(false).on_paste(move |item, _, cx| {
                    paste_entity.update(cx, |this, cx| { let took = this.paste(item); cx.notify(); took }).unwrap_or(false)
                }))
                .child(div().h(theme::BAR).min_w_0().overflow_hidden().flex().items_center().gap(theme::TIGHT_GAP)
                    .child(div().id("attach").flex_none().size(theme::CHIP).rounded(theme::RADIUS).flex().items_center().justify_center()
                        .cursor_pointer().hover(|s| s.bg(theme::selected()))
                        .on_click(cx.listener(|this, _, _, cx| this.pick_images(cx)))
                        .child(Icon::new(IconName::Plus).size(theme::ICON).text_color(theme::secondary())))
                    .children(self.options(cx))
                    .child(div().flex_1().min_w(theme::TIGHT_GAP))
                    .child(action)))
    }
}

/// The pasteable images on the clipboard, as (mime type, bytes).
pub fn clipboard_images(item: &ClipboardItem) -> Vec<(String, Vec<u8>)> {
    item.entries().iter().filter_map(|entry| {
        let ClipboardEntry::Image(image) = entry else { return None };
        let mime = match image.format {
            ImageFormat::Png => "image/png",
            ImageFormat::Jpeg => "image/jpeg",
            ImageFormat::Gif => "image/gif",
            ImageFormat::Webp => "image/webp",
            _ => return None,
        };
        Some((mime.into(), image.bytes.clone()))
    }).collect()
}

/// An attached image's thumbnail with a button that runs `remove`.
pub fn thumbnail(mime: &str, bytes: &[u8], i: usize, remove: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Div {
    let format = match mime {
        "image/png" => ImageFormat::Png,
        "image/gif" => ImageFormat::Gif,
        "image/webp" => ImageFormat::Webp,
        _ => ImageFormat::Jpeg,
    };
    div().relative().size(theme::THUMB).rounded(theme::RADIUS).overflow_hidden().border_1().border_color(theme::divider())
        .child(img(Arc::new(Image::from_bytes(format, bytes.to_vec()))).size_full().object_fit(ObjectFit::Cover))
        .child(div().id(("remove-image", i)).absolute().top(theme::TIGHT_GAP).right(theme::TIGHT_GAP).size(theme::ICON_LG).rounded_full()
            .bg(theme::scrim()).flex().items_center().justify_center().cursor_pointer()
            .on_click(remove)
            .child(Icon::new(IconName::Close).size(theme::ICON_XS).text_color(theme::text())))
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
    div().font_family(theme::MONO).text_xs().text_color(color).whitespace_normal().child(text)
}

/// A tool call's input: an edit as removed and added lines, a command as itself, else its JSON.
fn tool_input(name: &str, input: &Value) -> Div {
    let edits: Vec<(String, String)> = match name {
        "Edit" => vec![(str_of(&input["old_string"]), str_of(&input["new_string"]))],
        "MultiEdit" => input["edits"].as_array().into_iter().flatten()
            .map(|e| (str_of(&e["old_string"]), str_of(&e["new_string"]))).collect(),
        "Write" => vec![(String::new(), str_of(&input["content"]))],
        _ => vec![],
    };
    let mut body = div().flex().flex_col().gap(theme::TIGHT_GAP);
    if edits.is_empty() {
        let text = match name {
            "Bash" => str_of(&input["command"]),
            "Agent" | "Task" => str_of(&input["prompt"]),
            _ => serde_json::to_string_pretty(input).unwrap_or_default(),
        };
        return body.child(mono(clip(&text, 40), theme::secondary()));
    }
    for (old, new) in edits {
        body = body.children(old.lines().take(60).map(|l| mono(format!("- {l}"), theme::error())))
            .children(new.lines().take(60).map(|l| mono(format!("+ {l}"), theme::success())));
    }
    body
}

/// The buttons under a message, shown while the pointer is over it.
fn message_actions() -> Div {
    div().flex().gap(theme::TIGHT_GAP).opacity(0.).group_hover("message", |s| s.opacity(1.))
}

/// An icon button under a message.
fn action(id: (&'static str, usize), icon: IconName, tooltip: &'static str, on_click: impl Fn(&mut Window, &mut App) + 'static) -> Button {
    Button::new(id).ghost().xsmall().icon(icon).tooltip(tooltip).on_click(move |_, window, cx| on_click(window, cx))
}

/// A clickable row that opens an item: its glyph, a verb, a name, and an argument in mono or plain.
#[allow(clippy::too_many_arguments)]
fn header_row(id: (&'static str, usize), entity: WeakEntity<ChatView>, ix: usize, glyph: AnyElement, verb: SharedString,
    subject: Option<String>, argument: Option<String>, mono: bool) -> Stateful<Div> {
    div().id(id).flex().gap(theme::ICON_GAP).items_center().text_sm().cursor_pointer()
        .rounded(theme::RADIUS_SM).px(theme::TIGHT_GAP).hover(|s| s.bg(theme::surface()))
        .on_click(move |_, window, cx| { entity.update(cx, |this, cx| this.toggle(ix, window, cx)).ok(); })
        .child(div().flex_none().w(theme::ICON).flex().justify_center().child(glyph))
        .child(div().flex_none().text_color(theme::secondary()).font_weight(FontWeight::MEDIUM).child(verb))
        .when_some(subject, |d, s| d.child(div().flex_none().text_color(theme::secondary()).child(s)))
        .when_some(argument.filter(|a| !a.is_empty()), |d, a| d.child(div().min_w_0().truncate().text_color(theme::faint())
            .when(mono, |d| d.font_family(theme::MONO).text_xs()).child(a)))
}

/// A tool call's row in tcode's words: "Ran cargo test", "Edited src/chat.rs +3 −1", "Called hc · read"; a
/// spinner while it runs. A subagent's call keeps its name and counts its steps.
fn tool_header(tool: &Tool, ix: usize, entity: WeakEntity<ChatView>, cwd: Option<&std::path::Path>) -> Stateful<Div> {
    let look = tool_view::look(&tool.name);
    let glyph = if tool.result.is_none() {
        Spinner::new().color(theme::info()).into_any_element()
    } else {
        Icon::new(if tool_view::is_agent(tool) { IconName::Bot } else { look.icon }).size(theme::ICON_XS).text_color(mark(tool)).into_any_element()
    };
    let path = || tool.input["file_path"].as_str().or(tool.input["notebook_path"].as_str()).map(|p| tool_view::short_path(p, cwd));
    let (verb, subject, argument, mono): (SharedString, _, _, _) = match tool.name.as_str() {
        _ if tool_view::is_agent(tool) => (tool.name.clone().into(), None, Some(tool_summary(&tool.name, &tool.input)), false),
        "Bash" => (look.done.into(), None, Some(tool_summary("Bash", &tool.input)), true),
        "Read" | "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => (look.done.into(), None, path(), true),
        "Grep" | "Glob" => (look.done.into(), None, Some(tool_summary(&tool.name, &tool.input)), true),
        _ if look.done == "Called" => (look.done.into(), Some(tool_view::subject(&tool.name)), Some(tool_summary(&tool.name, &tool.input)), false),
        _ => (look.done.into(), None, Some(tool_summary(&tool.name, &tool.input)), false),
    };
    let verb = if tool.result.is_none() && !tool_view::is_agent(tool) { look.running.into() } else { verb };
    let steps = tool.children.iter().filter(|c| matches!(c, Item::Tool(_))).count();
    let stats = tool_view::edit_stats(tool).filter(|_| tool.result.is_some() && !tool.is_error);
    header_row(("tool", ix), entity, ix, glyph, verb, subject, argument, mono)
        .when_some(stats, |d, (_, added, removed)| d.child(line_counts(added, removed)))
        .when(steps > 0, |d| d.child(div().flex_none().text_xs().text_color(theme::faint())
            .child(format!("· {steps} tool call{}", if steps == 1 { "" } else { "s" }))))
}

/// Lines added and removed: "+3 −1".
fn line_counts(added: usize, removed: usize) -> Div {
    div().flex_none().flex().gap(theme::TIGHT_GAP).font_family(theme::MONO).text_xs()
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
fn tool_body(tool: &Tool) -> impl IntoElement {
    let mut body = div().ml(theme::NEST).my(theme::TIGHT_GAP).p(theme::ICON_GAP).rounded(theme::RADIUS_SM).bg(theme::sidebar()).flex().flex_col().gap(theme::TIGHT_GAP)
        .child(div().max_h(theme::LIST_SM).overflow_hidden().child(tool_input(&tool.name, &tool.input)));
    if let Some(out) = tool.result.as_ref().filter(|o| !o.is_empty()) {
        body = body.child(div().h(px(1.)).bg(theme::divider()))
            .child(mono(clip(out, 40), if tool.is_error { theme::error() } else { theme::faint() }));
    }
    body
}

/// The "don't ask again" choice in Claude Code's words, built from a request's permission
/// suggestions (all of which it applies): "Yes, and don't ask again for: npm --version".
fn always_label(rules: &Value) -> SharedString {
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
                        format!("allow {verb} {}", crate::store::tilde(std::path::Path::new(&path)))
                    }
                    ("Bash", Some(c)) => format!("don't ask again for: {c}"),
                    (_, Some(c)) => format!("don't ask again for: {tool}({c})"),
                    (_, None) => format!("don't ask again for {tool}"),
                }
            }).collect(),
            Some("addDirectories") => r["directories"].as_array().into_iter().flatten().filter_map(|d| d.as_str())
                .map(|d| format!("always allow access to {}", crate::store::tilde(std::path::Path::new(d)))).collect(),
            Some("setMode") if r["mode"] == "acceptEdits" => vec!["switch to accept edits".into()],
            Some("setMode") => vec![format!("switch to {} mode", str_of(&r["mode"]))],
            _ => vec![],
        }
    }).collect();
    format!("Yes, and {}", parts.join(", and ")).into()
}

/// Permission suggestions in words: the rules or folders, and where each is kept.
fn describe_rules(rules: &Value) -> String {
    rules.as_array().into_iter().flatten().map(|r| {
        let what = match r["type"].as_str() {
            Some("addRules") => r["rules"].as_array().into_iter().flatten().map(|x| match x["ruleContent"].as_str() {
                Some(c) => format!("{}({c})", str_of(&x["toolName"])),
                None => str_of(&x["toolName"]),
            }).collect::<Vec<_>>().join(", "),
            Some("addDirectories") => format!("access to {}", r["directories"].as_array().into_iter().flatten()
                .filter_map(|d| d.as_str()).map(|d| crate::store::tilde(std::path::Path::new(d))).collect::<Vec<_>>().join(", ")),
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

fn image_el(image: Arc<Image>) -> impl IntoElement {
    img(image).max_w(theme::IMAGE).max_h(theme::LIST).object_fit(ObjectFit::Contain)
}

/// A text button whose label may wrap.
fn button(id: impl Into<ElementId>, label: SharedString, bg: Hsla, on_click: impl Fn(&mut Window, &mut App) + 'static) -> Stateful<Div> {
    let fg = if bg == theme::primary() { theme::pane() } else { theme::text() };
    div().id(id).min_h(theme::CHIP).px(theme::ROW_PAD_X).py(theme::TIGHT_GAP).flex().items_center().rounded(theme::RADIUS_SM)
        .bg(bg).text_color(fg).text_sm().font_weight(FontWeight::MEDIUM).cursor_pointer()
        .hover(|s| s.opacity(0.85))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(label)
}

/// A small text button.
pub fn pill(id: impl Into<ElementId>, label: &'static str, bg: Hsla, on_click: impl Fn(&mut Window, &mut App) + 'static) -> Stateful<Div> {
    let fg = if bg == theme::primary() { theme::pane() } else { theme::text() };
    div().id(id).flex_none().h(theme::CHIP).px(theme::ROW_PAD_X).flex().items_center().justify_center().rounded(theme::RADIUS_SM)
        .bg(bg).text_color(fg).text_sm().font_weight(FontWeight::MEDIUM).cursor_pointer()
        .hover(|s| s.opacity(0.85))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(label)
}

#[cfg(test)]
mod tests {
    use super::always_label;

    #[test]
    fn always_label_uses_claude_code_wording() {
        let rules = serde_json::json!([
            {"type": "addRules", "behavior": "allow", "destination": "localSettings",
             "rules": [{"toolName": "Bash", "ruleContent": "npm *"}, {"toolName": "WebFetch", "ruleContent": "domain:example.com"}]},
            {"type": "addDirectories", "directories": ["/srv/data"], "destination": "session"},
            {"type": "setMode", "mode": "acceptEdits", "destination": "session"},
        ]);
        assert_eq!(always_label(&rules).as_ref(),
            "Yes, and don't ask again for: npm *, and don't ask again for example.com, \
             and always allow access to /srv/data, and switch to accept edits");
    }
}
