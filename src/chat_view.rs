//! One agent's chat: its timeline as messages, collapsed thinking and tool calls (a
//! subagent's work inside its Agent call), diffs and images, permission requests and questions,
//! and the composer.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_kit::component::text::TextView;
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::Value;

use crate::chat::{Answer, Item, Tool, Transcript, tool_summary};
use crate::{paseo, theme};

/// Claude Code's own words to Claude when the owner says No to a tool call.
const REJECTED: &str = "The user doesn't want to proceed with this tool use. The tool use was rejected (eg. if it was a file edit, the new_string was NOT written to the file).";
const REJECTED_NOTE: &str = "Note: The user's next message may contain a correction or preference. Pay close attention — if they explain what went wrong or how they'd prefer you to work, consider saving that to memory for future sessions.";
/// How long a lost connection waits before it is tried again.
const RETRY: std::time::Duration = std::time::Duration::from_secs(3);

/// Images for a message: mime type and bytes.
type Images = Vec<(String, Vec<u8>)>;

pub struct ChatView {
    transcript: Transcript,
    scroller: Entity<MessageScrollerState>,
    input: Entity<TextareaState>,
    /// Tool calls and thinking blocks the owner opened, by item index.
    open: HashSet<usize>,
    /// An open question's picked options, by item and question index.
    picked: HashMap<(usize, usize), Vec<String>>,
    /// An open question's free-text answer, by item and question index.
    other: HashMap<(usize, usize), Entity<InputState>>,
    /// Images pasted into the composer.
    attachments: Images,
    /// The agent's connection while it is open.
    paseo: Option<paseo::AgentFeed>,
    /// Messages sent but not yet accepted: request id, text and images. A refused or lost one
    /// goes back into the composer.
    unsent: Vec<(String, String, Images)>,
    _poll: Task<()>,
    _subscription: Subscription,
}

impl ChatView {
    pub fn new(agent: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // The last row holds the working marker.
        let scroller = cx.new(|cx| MessageScrollerState::new(1, cx));
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 12)
            .placeholder("Message  (Enter sends, Shift+Enter for a new line, Esc interrupts)")
            .submit_on_enter(true));
        let subscription = cx.subscribe_in(&input, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
            match ev {
                InputEvent::PressEnter { shift: false, .. } => this.submit(window, cx),
                // An open permission card's Allow button says whether it carries the typed text.
                InputEvent::Change if this.pending().is_some() => cx.notify(),
                _ => {}
            }
        });
        let poll = Self::follow(agent, window, cx);
        input.update(cx, |s, cx| s.focus(window, cx));
        ChatView { transcript: Transcript::default(), scroller, input, open: HashSet::new(), picked: HashMap::new(),
            other: HashMap::new(), attachments: vec![], paseo: None, unsent: vec![],
            _poll: poll, _subscription: subscription }
    }

    /// Opens the agent's connection and applies what it delivers. A lost connection, or a daemon
    /// not yet listening, is tried again every few seconds; each connection loads the history
    /// afresh.
    fn follow(agent: String, window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            let mut failing = false;
            loop {
                let id = agent.clone();
                let opened = cx.background_executor().spawn(async move { paseo::AgentFeed::open(&id) }).await;
                let rx = match opened {
                    Ok((feed, rx)) => {
                        failing = false;
                        let alive = this.update(cx, |this, cx| {
                            this.transcript = Transcript::default();
                            this.open.clear();
                            this.picked.clear();
                            this.other.clear();
                            this.scroller.update(cx, |s, cx| s.reset(1, cx));
                            this.paseo = Some(feed);
                            cx.notify();
                        });
                        if alive.is_err() { return }
                        rx
                    }
                    Err(e) => {
                        // One notice per outage, not one per attempt.
                        if !failing && this.update(cx, |this, cx| this.notice(format!("{e}; retrying"), cx)).is_err() { return }
                        failing = true;
                        cx.background_executor().timer(RETRY).await;
                        continue;
                    }
                };
                while let Ok(first) = rx.recv().await {
                    // Take whatever else already arrived, so a burst is drawn once.
                    let mut batch = vec![first];
                    while let Ok(more) = rx.try_recv() { batch.push(more) }
                    let alive = this.update_in(cx, |this, window, cx| this.take(batch, window, cx));
                    if alive.is_err() { return }
                }
                cx.background_executor().timer(RETRY).await;
            }
        })
    }

    /// Applies a batch of what the agent's connection delivered.
    fn take(&mut self, batch: Vec<paseo::Event>, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.transcript.items.len();
        let mut touched: Option<usize> = None;
        for event in batch {
            let update = match event {
                paseo::Event::Message(m) => paseo::parse(&m),
                paseo::Event::Closed(why) => {
                    self.paseo = None;
                    self.give_back(&self.unsent.iter().map(|u| u.0.clone()).collect::<Vec<_>>(), window, cx);
                    Some(paseo::Update::Error(format!("Paseo connection lost ({why}); reconnecting")))
                }
                paseo::Event::Binary(_) => None,
            };
            let update = match update {
                Some(paseo::Update::Reply { request_id, error }) if self.unsent.iter().any(|u| u.0 == request_id) => {
                    match error {
                        Some(e) => {
                            self.give_back(&[request_id], window, cx);
                            paseo::Update::Error(format!("Not sent: {e}"))
                        }
                        None => { self.unsent.retain(|u| u.0 != request_id); continue }
                    }
                }
                Some(update) => update,
                None => continue,
            };
            for call in self.transcript.apply(update) {
                if let Some(feed) = &self.paseo { feed.fetch_subagent(&call) }
            }
            if let Some(t) = self.transcript.touched { touched = Some(touched.map_or(t, |x| x.min(t))) }
        }
        self.transcript.touched = touched;
        self.rows_changed(before, cx);
    }

    /// Puts messages that did not go out back into the composer, ahead of what is typed there.
    fn give_back(&mut self, request_ids: &[String], window: &mut Window, cx: &mut Context<Self>) {
        let mut texts = vec![];
        for (id, text, images) in std::mem::take(&mut self.unsent) {
            if request_ids.contains(&id) {
                texts.push(text);
                self.attachments.extend(images);
            } else {
                self.unsent.push((id, text, images));
            }
        }
        if texts.is_empty() { return }
        let typed = self.input.read(cx).value().to_string();
        if !typed.trim().is_empty() { texts.push(typed) }
        self.input.update(cx, |s, cx| s.set_value(texts.join("\n\n"), window, cx));
    }

    fn notice(&mut self, text: String, cx: &mut Context<Self>) {
        let before = self.transcript.items.len();
        self.transcript.items.push(Item::Notice(text));
        self.rows_changed(before, cx);
    }

    /// Sends a message, or says why it cannot; returns whether it went out.
    fn send(&mut self, text: String, images: Images, cx: &mut Context<Self>) -> bool {
        let Some(feed) = &self.paseo else {
            self.notice("Not connected to Paseo; the message was not sent".into(), cx);
            return false;
        };
        let id = feed.send(&text, &images);
        self.unsent.push((id, text, images));
        true
    }

    /// After the transcript changed: new rows appended, changed ones measured again.
    fn rows_changed(&mut self, before: usize, cx: &mut Context<Self>) {
        let after = self.transcript.items.len();
        self.scroller.update(cx, |s, cx| {
            if after > before { s.append(after - before, cx); }
            // The last row holds the streaming text and the working marker.
            let from = self.transcript.touched.unwrap_or(before).min(before.saturating_sub(1));
            s.remeasure_items(from..after + 1, cx);
        });
        cx.notify();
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
        if self.paseo.is_none() { return self.notice("Not connected to Paseo; the message was not sent".into(), cx) }
        // While claude waits on a request, typing answers it, as in Claude Code's own prompts.
        if let Some(ix) = self.pending().filter(|_| !text.is_empty()) {
            self.input.update(cx, |s, cx| s.set_value("", window, cx));
            return self.answer_by_typing(ix, text, window, cx);
        }
        if self.send(text, self.attachments.clone(), cx) {
            self.attachments.clear();
            self.input.update(cx, |s, cx| s.set_value("", window, cx));
        }
    }

    fn interrupt(&mut self, cx: &mut Context<Self>) {
        match &self.paseo {
            Some(feed) => feed.interrupt(),
            None => self.notice("Not connected to Paseo".into(), cx),
        }
    }

    /// Answers a permission request. `always` also applies its permission suggestions, the
    /// rules Claude Code would save for "don't ask again" (each says where: this session, the
    /// project's local settings, …).
    /// Answers a permission request as Claude Code's own prompt does. Deny is its plain "No":
    /// the turn stops and Claude waits for the owner. Allow with text in the composer is its
    /// "Yes, and tell Claude what to do next": the text follows as a message, which claude takes
    /// in the same turn.
    fn answer(&mut self, request_id: &str, input: &Value, allow: bool, always: Option<&Value>, window: &mut Window, cx: &mut Context<Self>) {
        if self.paseo.is_none() { return self.notice("Not connected to Paseo; the answer was not sent".into(), cx) }
        let response = match (allow, always) {
            (true, Some(rules)) => serde_json::json!({"behavior": "allow", "updatedInput": input, "updatedPermissions": rules}),
            (true, None) => serde_json::json!({"behavior": "allow", "updatedInput": input}),
            (false, _) => serde_json::json!({"behavior": "deny", "interrupt": true,
                "message": format!("{REJECTED} STOP what you are doing and wait for the user to tell you how to proceed.\n\n{REJECTED_NOTE}")}),
        };
        self.respond(request_id, response, cx);
        let note = self.input.read(cx).value().trim().to_string();
        if allow && !note.is_empty() && self.send(note, vec![], cx) {
            self.input.update(cx, |s, cx| s.set_value("", window, cx));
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
        match &self.paseo {
            Some(feed) => feed.respond(request_id, response),
            None => self.notice("Not connected to Paseo; the answer was not sent".into(), cx),
        }
    }

    fn paste(&mut self, item: &ClipboardItem) -> bool {
        let mut took = false;
        for entry in item.entries() {
            if let ClipboardEntry::Image(image) = entry {
                let mime = match image.format {
                    ImageFormat::Png => "image/png",
                    ImageFormat::Jpeg => "image/jpeg",
                    ImageFormat::Gif => "image/gif",
                    ImageFormat::Webp => "image/webp",
                    _ => continue,
                };
                self.attachments.push((mime.into(), image.bytes.clone()));
                took = true;
            }
        }
        took
    }

    fn toggle(&mut self, ix: usize, cx: &mut Context<Self>) {
        if !self.open.remove(&ix) { self.open.insert(ix); }
        self.scroller.update(cx, |s, cx| { s.remeasure_items(ix..ix + 1, cx); });
        cx.notify();
    }

    /// The last row: a marker while the agent works.
    fn working_row(working: bool) -> AnyElement {
        div().px_4().pb_3()
            .when(working, |d| d.child(div().text_color(theme::accent()).text_sm().child("working…")))
            .into_any_element()
    }

    fn row(&mut self, ix: usize, working: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(item) = self.transcript.items.get(ix) else { return Self::working_row(working) };
        let entity = cx.entity().downgrade();
        match item {
            Item::User { text, images } => div().px_4().py_2().flex().justify_end().child(
                div().max_w(relative(0.85)).px_3().py_2().rounded_md().bg(theme::surface()).flex().flex_col().gap_2()
                    .children(images.iter().map(|i| image_el(i.clone())))
                    .when(!text.is_empty(), |d| d.child(TextView::markdown(("user", ix), text.clone()).selectable(true))))
                .into_any_element(),
            Item::Assistant { text } => div().px_4().py_2()
                .child(TextView::markdown(("assistant", ix), text.clone()).selectable(true))
                .into_any_element(),
            Item::Thinking { text } => {
                let open = self.open.contains(&ix);
                div().px_4().py(px(2.)).flex().flex_col()
                    .child(div().id(("thinking", ix)).flex().gap_2().items_center().text_sm().cursor_pointer()
                        .rounded_sm().px_1().hover(|s| s.bg(theme::surface()))
                        .on_click(move |_, _, cx| { entity.update(cx, |this, cx| this.toggle(ix, cx)).ok(); })
                        .child(div().text_color(theme::dim()).child(if open { "▾" } else { "▸" }))
                        .child(div().flex_none().text_color(theme::muted()).child("Thinking"))
                        .when(!open, |d| d.child(div().min_w_0().truncate().italic().text_color(theme::dim())
                            .child(text.lines().next().unwrap_or("").to_string()))))
                    .when(open, |d| d.child(div().ml_5().my_1().text_sm().italic().text_color(theme::dim())
                        .child(text.clone())))
                    .into_any_element()
            }
            Item::Tool(tool) => {
                let open = self.open.contains(&ix);
                let steps = tool.children.iter().filter(|c| matches!(c, Item::Tool(_))).count();
                div().px_4().py(px(2.)).flex().flex_col()
                    .child(div().id(("tool", ix)).flex().gap_2().items_center().text_sm().cursor_pointer()
                        .rounded_sm().px_1().hover(|s| s.bg(theme::surface()))
                        .on_click(move |_, _, cx| { entity.update(cx, |this, cx| this.toggle(ix, cx)).ok(); })
                        .child(div().text_color(mark(tool)).child(if open { "▾" } else { "▸" }))
                        .child(div().flex_none().text_color(theme::muted()).font_weight(FontWeight::MEDIUM).child(tool.name.clone()))
                        .child(div().min_w_0().truncate().text_color(theme::dim()).child(tool_summary(&tool.name, &tool.input)))
                        .when(steps > 0, |d| d.child(div().flex_none().text_xs().text_color(theme::dim())
                            .child(format!("· {steps} tool call{}", if steps == 1 { "" } else { "s" })))))
                    .when(open, |d| d.child(tool_body(tool, ix)))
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
                    div().flex().flex_wrap().gap_2().items_center()
                        .child(button(("allow", ix), if noted { "Yes, and tell Claude what to do next".into() } else { "Yes".into() },
                            theme::accent(), mk(true, false)))
                        .when_some(rules.as_ref(), |d, r| d.child(button(("always", ix), always_label(r), theme::surface(), mk(true, true))))
                        .child(button(("deny", ix), "No".into(), theme::surface(), mk(false, false)))
                };
                div().px_4().py_2().child(div().p_3().rounded_md().border_1()
                    .border_color(if pending { theme::amber() } else { theme::border() })
                    .flex().flex_col().gap_2()
                    .child(div().text_sm().text_color(theme::amber()).child(format!("{tool} wants permission")))
                    .child(div().text_xs().text_color(theme::dim()).child(tool_summary(tool, input)))
                    .child(div().p_2().rounded_sm().bg(theme::canvas()).max_h(px(320.)).overflow_hidden()
                        .child(tool_input(tool, input)))
                    .child(match answer {
                        Answer::Pending => buttons(&entity),
                        Answer::Allowed => div().text_sm().text_color(theme::green()).child("Allowed"),
                        Answer::AlwaysAllowed => div().text_sm().text_color(theme::green()).child("Always allowed"),
                        _ => div().text_sm().text_color(theme::dim()).child("Denied"),
                    })
                    .when_some(rules.as_ref().filter(|_| pending), |d, r| d.child(div().text_xs().text_color(theme::dim())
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
                    return div().px_4().py_2().child(div().p_3().rounded_md().border_1().border_color(theme::border())
                        .flex().flex_col().gap_1().text_sm()
                        .child(div().text_color(theme::dim()).child(if *answer == Answer::Denied { "Question skipped" } else { "Answered" }))
                        .children(lines.into_iter().map(|l| div().text_color(theme::muted()).child(l))))
                        .into_any_element();
                }
                let (rid, inp) = (request_id.clone(), input.clone());
                let mut card = div().p_3().rounded_md().border_1().border_color(theme::amber()).flex().flex_col().gap_3();
                for (qi, q) in input["questions"].as_array().into_iter().flatten().enumerate() {
                    let multi = q["multiSelect"] == true;
                    let picked = self.picked.get(&(ix, qi)).cloned().unwrap_or_default();
                    let other = self.other.entry((ix, qi)).or_insert_with(|| {
                        cx.new(|cx| InputState::new(window, cx).placeholder("Other answer"))
                    }).clone();
                    let mut options = div().flex().flex_wrap().gap_2();
                    for (oi, o) in q["options"].as_array().into_iter().flatten().enumerate() {
                        let label = str_of(&o["label"]);
                        let on = picked.contains(&label);
                        let e = entity.clone();
                        let l = label.clone();
                        options = options.child(div().id(("option", ix * 1000 + qi * 100 + oi)).px_3().py_1().rounded_sm()
                            .flex().flex_col().cursor_pointer().border_1()
                            .border_color(if on { theme::accent() } else { theme::border() })
                            .bg(if on { theme::selected() } else { theme::canvas() })
                            .hover(|s| s.bg(theme::hover()))
                            .on_click(move |_, _, cx| { e.update(cx, |this, cx| {
                                let p = this.picked.entry((ix, qi)).or_default();
                                if let Some(at) = p.iter().position(|x| *x == l) { p.remove(at); }
                                else if multi { p.push(l.clone()); }
                                else { *p = vec![l.clone()]; }
                                cx.notify();
                            }).ok(); })
                            .child(div().text_sm().text_color(theme::ink()).child(label.clone()))
                            .when(o["description"].as_str().is_some_and(|d| d != label), |d| d.child(
                                div().text_xs().text_color(theme::dim()).child(str_of(&o["description"])))));
                    }
                    card = card.child(div().flex().flex_col().gap_2()
                        .child(div().flex().gap_2().items_center()
                            .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(theme::amber())
                                .child(str_of(&q["header"]).to_uppercase()))
                            .when(multi, |d| d.child(div().text_xs().text_color(theme::dim()).child("pick any"))))
                        .child(div().text_sm().text_color(theme::ink()).child(str_of(&q["question"])))
                        .child(options)
                        .child(div().max_w(px(420.)).child(Input::new(&other))));
                }
                let (e1, e2) = (entity.clone(), entity);
                let (rid2, inp2) = (rid.clone(), inp.clone());
                card = card.child(div().flex().gap_2()
                    .child(pill(("send-answers", ix), "Send answers", theme::accent(), move |_, cx| {
                        e1.update(cx, |this, cx| this.answer_questions(ix, &rid, &inp, cx)).ok();
                    }))
                    .child(pill(("skip", ix), "Skip", theme::surface(), move |w, cx| {
                        e2.update(cx, |this, cx| this.answer(&rid2, &inp2, false, None, w, cx)).ok();
                    })));
                div().px_4().py_2().child(card).into_any_element()
            }
            Item::Info(text) => div().px_4().py_2().text_sm().text_color(theme::dim()).child(text.clone()).into_any_element(),
            Item::Notice(text) => div().px_4().py_1().text_sm().text_color(theme::red()).child(text.clone()).into_any_element(),
        }
    }
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let working = self.transcript.running;
        let entity = cx.entity().downgrade();
        let paste_entity = entity.clone();
        let _ = window;
        div().size_full().flex().flex_col().min_h_0()
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" { this.interrupt(cx); }
            }))
            .child(div().flex_1().min_h_0().child(
                MessageScroller::new("messages", self.scroller.clone(), move |ix, _window, cx| {
                    entity.update(cx, |this, cx| this.row(ix, working, _window, cx))
                        .unwrap_or_else(|_| div().into_any_element())
                }).size_full()))
            .child(div().p_3().border_t_1().border_color(theme::border()).flex().flex_col().gap_2()
                .when_some(self.pending().map(|ix| match &self.transcript.items[ix] {
                    Item::Question { .. } => "Enter sends what you type as your answer",
                    _ => "Enter says No and tells Claude what to do instead; Yes sends it as what to do next",
                }), |d, hint| d.child(div().text_xs().text_color(theme::amber()).child(hint)))
                .when(!self.attachments.is_empty(), |d| d.child(div().flex().gap_2().items_center()
                    .children(self.attachments.iter().map(|(mime, bytes)| {
                        let format = if mime == "image/png" { ImageFormat::Png } else { ImageFormat::Jpeg };
                        div().size(px(48.)).rounded_sm().overflow_hidden()
                            .child(img(Arc::new(Image::from_bytes(format, bytes.clone()))).size_full().object_fit(ObjectFit::Cover))
                    }))
                    .child(div().id("clear-attachments").text_sm().text_color(theme::dim()).cursor_pointer()
                        .child("remove images")
                        .on_click(cx.listener(|this, _, _, cx| { this.attachments.clear(); cx.notify(); })))))
                .child(div().flex().gap_2().items_end()
                    .child(div().flex_1().child(Textarea::new(&self.input).on_paste(move |item, _, cx| {
                        paste_entity.update(cx, |this, cx| { let took = this.paste(item); cx.notify(); took }).unwrap_or(false)
                    })))
                    .when(working, |d| d.child(pill("stop", "Stop", theme::surface(), {
                        let e = cx.entity().downgrade();
                        move |_, cx| { e.update(cx, |this, cx| this.interrupt(cx)).ok(); }
                    })))))
    }
}

fn mono(text: String, color: Hsla) -> Div {
    div().font_family("Noto Sans Mono").text_xs().text_color(color).whitespace_normal().child(text)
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
    let mut body = div().flex().flex_col().gap_1();
    if edits.is_empty() {
        let text = match name {
            "Bash" => str_of(&input["command"]),
            "Agent" | "Task" => str_of(&input["prompt"]),
            _ => serde_json::to_string_pretty(input).unwrap_or_default(),
        };
        return body.child(mono(clip(&text, 40), theme::muted()));
    }
    for (old, new) in edits {
        body = body.children(old.lines().take(60).map(|l| mono(format!("- {l}"), theme::red())))
            .children(new.lines().take(60).map(|l| mono(format!("+ {l}"), theme::green())));
    }
    body
}

/// A tool call's state: running, failed or done.
fn mark(tool: &Tool) -> Hsla {
    match (&tool.result, tool.is_error) {
        (None, _) => theme::accent(),
        (Some(_), true) => theme::red(),
        (Some(_), false) => theme::dim(),
    }
}

/// An expanded tool call: its input, a subagent's work, and its output.
fn tool_body(tool: &Tool, ix: usize) -> impl IntoElement {
    let mut body = div().ml_5().my_1().p_2().rounded_sm().bg(theme::canvas()).flex().flex_col().gap_1()
        .child(div().max_h(px(240.)).overflow_hidden().child(tool_input(&tool.name, &tool.input)));
    if !tool.children.is_empty() {
        let mut steps = div().my_1().pl_3().border_l_1().border_color(theme::border()).flex().flex_col().gap_1();
        for (ci, child) in tool.children.iter().enumerate() {
            steps = steps.child(match child {
                Item::Tool(t) => div().flex().gap_2().items_center().text_sm()
                    .child(div().size(px(6.)).rounded_full().bg(mark(t)))
                    .child(div().flex_none().text_color(theme::muted()).child(t.name.clone()))
                    .child(div().min_w_0().truncate().text_color(theme::dim()).child(tool_summary(&t.name, &t.input))),
                Item::Thinking { text } => div().text_sm().italic().text_color(theme::dim()).child(text.clone()),
                Item::Assistant { text } => div().text_sm()
                    .child(TextView::markdown(("sub", ix * 1000 + ci), text.clone()).selectable(true)),
                _ => div(),
            });
        }
        body = body.child(steps);
    }
    // A subagent's report is already its last step.
    if let Some(out) = &tool.result
        && !out.is_empty() && tool.children.is_empty() {
            body = body.child(div().h(px(1.)).bg(theme::border()))
                .child(mono(clip(out, 40), if tool.is_error { theme::red() } else { theme::dim() }));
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
    img(image).max_w(px(480.)).max_h(px(360.)).object_fit(ObjectFit::Contain)
}

/// A text button whose label may wrap.
fn button(id: impl Into<ElementId>, label: SharedString, bg: Hsla, on_click: impl Fn(&mut Window, &mut App) + 'static) -> Stateful<Div> {
    let fg = if bg == theme::accent() { theme::background() } else { theme::ink() };
    div().id(id).min_h(px(26.)).px_3().py_1().flex().items_center().rounded_sm()
        .bg(bg).text_color(fg).text_sm().font_weight(FontWeight::MEDIUM).cursor_pointer()
        .hover(|s| s.opacity(0.85))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(label)
}

/// A small text button.
pub fn pill(id: impl Into<ElementId>, label: &'static str, bg: Hsla, on_click: impl Fn(&mut Window, &mut App) + 'static) -> Stateful<Div> {
    let fg = if bg == theme::accent() { theme::background() } else { theme::ink() };
    div().id(id).flex_none().h(px(26.)).px_3().flex().items_center().justify_center().rounded_sm()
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
