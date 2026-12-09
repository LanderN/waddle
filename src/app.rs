//! The window: Herdr's "pro" layout with the chat where the terminal pane was.
//!
//! ┌ sidebar card ┐┌ tabs ──────────────────────────────┐
//! │ brand        ││┌ chat pane ─────────┐┌ details ───┐ │
//! │ bots         │││ header             ││ session    │ │
//! │ inbox        │││ messages, composer ││ facts      │ │
//! └──────────────┘└┴────────────────────┘└────────────┘ │
//! status bar ─────────────────────────────────────────────
//!
//! The sessions come from `store`, their live state from hc terminals (`hc`), refreshed on
//! `hc events`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::Sizable;
use gpui_kit::component::text::TextView;
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::chat_view::{ChatView, pill};
use crate::hc::{self, Terminal};
use crate::status_bar::Probes;
use crate::store::{self, Session};
use crate::{bots, projects, theme};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Bucket {
    Waiting,
    Running,
    Done,
}

enum Main {
    Empty,
    Chat(Entity<ChatView>),
    New(NewChat),
}

/// The new-chat form.
struct NewChat {
    filter: Entity<InputState>,
    branch: Entity<InputState>,
    message: Entity<TextareaState>,
    project: Option<PathBuf>,
    projects: Vec<PathBuf>,
    _subs: Vec<Subscription>,
}

pub struct Paddock {
    sessions: Vec<Session>,
    terminals: HashMap<String, Terminal>,
    /// Sessions whose bridge was just started and has no live terminal in `terminals` yet.
    starting: HashMap<String, Instant>,
    selected: Option<String>,
    /// The open chat's status word at the last refresh.
    selected_word: Option<String>,
    main: Main,
    bot_name: Entity<InputState>,
    pub probes: Probes,
    error: Option<String>,
    _tasks: Vec<Task<()>>,
    _subs: Vec<Subscription>,
}

impl Paddock {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let dirty = Arc::new(AtomicBool::new(true));
        let flag = dirty.clone();
        hc::watch(move || { flag.store(true, Ordering::Relaxed); true });
        // Refresh on hc events, and every 10 s in case one was missed.
        let refresh = cx.spawn(async move |this, cx| {
            let mut ticks = 0;
            loop {
                ticks += 1;
                if dirty.swap(false, Ordering::Relaxed) || ticks % 40 == 0 {
                    let list = cx.background_executor().spawn(async { hc::list() }).await;
                    let ok = this.update(cx, |this, cx| {
                        match list {
                            Ok(list) => this.set_terminals(list),
                            Err(e) => this.error = Some(format!("hc: {e}")),
                        }
                        cx.notify();
                    });
                    if ok.is_err() { break }
                }
                cx.background_executor().timer(Duration::from_millis(250)).await;
            }
        });
        let bot_name = cx.new(|cx| InputState::new(window, cx).placeholder("new bot name"));
        let sub = cx.subscribe_in(&bot_name, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev { this.create_bot(window, cx) }
        });
        let mut app = Paddock {
            sessions: store::load(), terminals: HashMap::new(), starting: HashMap::new(), selected: None, selected_word: None, main: Main::Empty,
            bot_name, probes: Probes::default(), error: None, _tasks: vec![refresh], _subs: vec![sub],
        };
        app._tasks.extend(crate::status_bar::start(cx));
        app
    }

    /// Matches hc's terminals to sessions by name; a live terminal wins over a finished one.
    fn set_terminals(&mut self, list: Vec<Terminal>) {
        self.terminals.clear();
        for s in &self.sessions {
            let name = hc::terminal_name(s);
            let named: Vec<&Terminal> = list.iter().filter(|t| t.name.as_deref() == Some(name.as_str())).collect();
            if let Some(t) = named.iter().find(|t| t.live()).or(named.first()) {
                self.terminals.insert(s.id.clone(), (*t).clone());
            }
        }
        // A turn that ends while its chat is open is read at once.
        if let Some(id) = self.selected.clone() {
            let word = self.terminals.get(&id).map(|t| t.word().to_string());
            if word.as_deref() == Some("done") && self.selected_word.as_deref() != Some("done") {
                self.mark_seen();
            }
            self.selected_word = word;
        }
        let terminals = &self.terminals;
        self.starting.retain(|id, at| !terminals.get(id).is_some_and(|t| t.live()) && at.elapsed().as_secs() < 30);
    }

    pub fn word(&self, id: &str) -> &str {
        match self.terminals.get(id) {
            Some(t) if t.live() => t.word(),
            _ => "ended",
        }
    }

    pub fn bucket(&self, s: &Session) -> Bucket {
        let Some(t) = self.terminals.get(&s.id).filter(|t| t.live()) else { return Bucket::Done };
        match t.word() {
            "blocked" | "error" => Bucket::Waiting,
            "working" => Bucket::Running,
            "done" if s.seen.as_ref().is_none_or(|(a, turn)| *a != t.address || *turn < t.turn) => Bucket::Waiting,
            _ => Bucket::Done,
        }
    }

    /// Counts of sessions waiting on the owner and running, for the status bar.
    pub fn counts(&self) -> (usize, usize) {
        let live = self.sessions.iter().filter(|s| !s.archived);
        live.fold((0, 0), |(w, r), s| match self.bucket(s) {
            Bucket::Waiting => (w + 1, r),
            Bucket::Running => (w, r + 1),
            Bucket::Done => (w, r),
        })
    }

    /// The open chat's finished turn counts as read.
    fn mark_seen(&mut self) {
        let Some(id) = &self.selected else { return };
        let Some(t) = self.terminals.get(id).filter(|t| t.word() == "done") else { return };
        let seen = Some((t.address.clone(), t.turn));
        if let Some(s) = self.sessions.iter_mut().find(|s| &s.id == id)
            && s.seen != seen {
                s.seen = seen;
                store::save(&self.sessions);
            }
    }

    fn select(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = Some(id.to_string());
        self.selected_word = self.terminals.get(id).map(|t| t.word().to_string());
        let weak = cx.entity().downgrade();
        let id = id.to_string();
        self.main = Main::Chat(cx.new(|cx| ChatView::new(id, weak, window, cx)));
        self.mark_seen();
        cx.notify();
    }

    fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter projects"));
        let branch = cx.new(|cx| InputState::new(window, cx).placeholder("feature/cor-123-thing  (empty: work in the project folder)"));
        let message = cx.new(|cx| TextareaState::new(window, cx).auto_grow(4, 16)
            .placeholder("First message  (Enter starts the chat)").submit_on_enter(true));
        let subs = vec![
            cx.subscribe_in(&filter, window, |_, _, ev: &InputEvent, _, cx| {
                if let InputEvent::Change = ev { cx.notify() }
            }),
            cx.subscribe_in(&message, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { shift: false, .. } = ev { this.start_chat(window, cx) }
            }),
        ];
        filter.update(cx, |s, cx| s.focus(window, cx));
        self.selected = None;
        self.main = Main::New(NewChat { filter, branch, message, project: None, projects: projects::list(), _subs: subs });
        cx.notify();
    }

    fn start_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Main::New(form) = &self.main else { return };
        let Some(project) = form.project.clone() else {
            self.error = Some("Pick a project first".into());
            return cx.notify();
        };
        let text = form.message.read(cx).value().trim().to_string();
        if text.is_empty() { return }
        let branch = form.branch.read(cx).value().trim().to_string();
        let cwd = if branch.is_empty() { project.clone() } else {
            match projects::add_worktree(&project, &branch) {
                Ok(dir) => dir,
                Err(e) => { self.error = Some(format!("git worktree: {e}")); return cx.notify() }
            }
        };
        let title: String = text.lines().next().unwrap_or("").chars().take(60).collect();
        let session = Session {
            id: crate::bridge::new_uuid(), title, project: projects::name(&project), cwd,
            bot: None, branch: (!branch.is_empty()).then_some(branch),
            created_ms: store::now_ms(), seen: None, archived: false,
        };
        self.launch(session, Some(text), cx);
        let id = self.sessions.last().unwrap().id.clone();
        self.select(&id, window, cx);
    }

    /// Saves a new session and starts its bridge with an optional first message.
    fn launch(&mut self, session: Session, first: Option<String>, cx: &mut Context<Self>) {
        self.sessions.push(session.clone());
        store::save(&self.sessions);
        self.start(&session.id, first, false, cx);
    }

    /// Starts a session's bridge; `first` is its first message.
    fn start(&mut self, id: &str, first: Option<String>, resume: bool, cx: &mut Context<Self>) {
        let Some(session) = self.session(id).cloned() else { return };
        if let Some(text) = first {
            std::fs::write(store::first_message_path(id), text).ok();
        }
        self.starting.insert(id.to_string(), Instant::now());
        self.run_bg(move || hc::start(&session, resume).map(|_| ()), cx);
    }

    fn live_or_starting(&self, id: &str) -> bool {
        self.starting.contains_key(id) || self.terminals.get(id).is_some_and(|t| t.live())
    }

    /// Sends a line to a session: through hc when its terminal is live (or still starting), else by
    /// resuming it with the line as its first message.
    pub fn send(&mut self, id: &str, line: String, force: bool, cx: &mut Context<Self>) {
        let Some(session) = self.session(id) else { return };
        if self.live_or_starting(id) {
            let name = hc::terminal_name(session);
            // An argument over 128 KB fails to exec (a pasted image easily is): pass a file instead.
            let line = if line.len() > 64 * 1024 {
                let path = store::spool_path(id);
                if let Err(e) = std::fs::write(&path, &line) { self.error = Some(e.to_string()); return }
                serde_json::json!({"type": "paddock_file", "path": path}).to_string()
            } else { line };
            self.run_bg(move || hc::send(&name, &line, force), cx);
        } else {
            let resume = store::transcript_path(id).exists();
            self.start(id, Some(line), resume, cx);
        }
    }

    pub fn interrupt(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(t) = self.terminals.get(id).filter(|t| t.live()) {
            let address = t.address.clone();
            self.run_bg(move || hc::interrupt(&address), cx);
        }
    }

    fn resume(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.live_or_starting(id) { return }
        let resume = store::transcript_path(id).exists();
        self.start(id, None, resume, cx);
    }

    fn end(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(t) = self.terminals.get(id).filter(|t| t.live()) {
            let address = t.address.clone();
            self.run_bg(move || hc::kill(&address), cx);
        }
    }

    fn archive(&mut self, id: &str, cx: &mut Context<Self>) {
        self.end(id, cx);
        if let Some(s) = self.sessions.iter_mut().find(|s| s.id == id) { s.archived = true }
        store::save(&self.sessions);
        self.selected = None;
        self.main = Main::Empty;
        cx.notify();
    }

    /// Opens a bot's chat, starting its session the first time and resuming it after it ended.
    fn open_bot(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let existing = self.sessions.iter().rev().find(|s| s.bot.as_deref() == Some(name) && !s.archived).cloned();
        let id = match existing {
            Some(s) => {
                self.resume(&s.id, cx);
                s.id
            }
            None => {
                let session = Session {
                    id: crate::bridge::new_uuid(), title: name.into(), project: name.into(),
                    cwd: bots::dir().join(name), bot: Some(name.into()), branch: None,
                    created_ms: store::now_ms(), seen: None, archived: false,
                };
                let id = session.id.clone();
                self.launch(session, None, cx);
                id
            }
        };
        self.select(&id, window, cx);
    }

    fn create_bot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.bot_name.read(cx).value().trim().to_string();
        match bots::create(&name) {
            Ok(_) => {
                self.bot_name.update(cx, |s, cx| s.set_value("", window, cx));
                self.open_bot(&name, window, cx);
            }
            Err(e) => { self.error = Some(e); cx.notify() }
        }
    }

    /// Runs a blocking hc call off the UI thread and shows its error, if any.
    fn run_bg(&mut self, f: impl FnOnce() -> Result<(), String> + Send + 'static, cx: &mut Context<Self>) {
        let task = cx.background_executor().spawn(async move { f() });
        cx.spawn(async move |this, cx| {
            if let Err(e) = task.await {
                this.update(cx, |this, cx| { this.error = Some(e); cx.notify() }).ok();
            }
        }).detach();
    }

    fn session(&self, id: &str) -> Option<&Session> {
        self.sessions.iter().find(|s| s.id == id)
    }
}

impl Render for Paddock {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().flex().flex_col().bg(theme::canvas()).text_color(theme::ink())
            .font_family(theme::FONT).text_size(px(14.))
            .child(div().flex_1().min_h_0().flex()
                .child(self.sidebar(cx))
                .child(div().flex_1().min_w_0().flex().flex_col()
                    .child(self.tabs(cx))
                    .child(div().flex_1().min_h_0().flex().p_2().gap_2()
                        .child(self.main_pane(window, cx))
                        .child(self.details(cx)))))
            .child(self.status_bar(cx))
    }
}

impl Paddock {
    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut inbox: Vec<&Session> = self.sessions.iter().filter(|s| !s.archived && s.bot.is_none()).collect();
        // The latest activity is the transcript's last write.
        let last = |s: &Session| std::fs::metadata(store::transcript_path(&s.id)).and_then(|m| m.modified()).ok();
        inbox.sort_by_key(|s| (self.bucket(s), std::cmp::Reverse(last(s))));
        let mut list = div().id("inbox").flex_1().min_h_0().overflow_y_scroll().flex().flex_col().pb_2()
            .child(section("Bots"));
        for name in bots::list() {
            let session = self.sessions.iter().rev().find(|s| s.bot.as_deref() == Some(&name) && !s.archived);
            let word = session.map(|s| self.word(&s.id).to_string()).unwrap_or_else(|| "ended".into());
            let waiting = session.is_some_and(|s| self.bucket(s) == Bucket::Waiting);
            let on = session.is_some_and(|s| self.selected.as_deref() == Some(&s.id));
            let n = name.clone();
            list = list.child(row(SharedString::from(format!("bot-{name}")), on, &word, waiting, &name, "pinned bot",
                cx.listener(move |this, _, window, cx| this.open_bot(&n, window, cx))));
        }
        list = list.child(div().px_2().py_1().child(Input::new(&self.bot_name).small()));
        let mut current = None;
        for s in inbox {
            let bucket = self.bucket(s);
            if current != Some(bucket) {
                current = Some(bucket);
                list = list.child(section(match bucket {
                    Bucket::Waiting => "Waiting on me",
                    Bucket::Running => "Running",
                    Bucket::Done => "Done",
                }));
            }
            let sub = match &s.branch { Some(b) => format!("{} · {b}", s.project), None => s.project.clone() };
            let id = s.id.clone();
            list = list.child(row(SharedString::from(format!("chat-{}", s.id)), self.selected.as_deref() == Some(&s.id),
                self.word(&s.id), bucket == Bucket::Waiting, &s.title, &sub,
                cx.listener(move |this, _, window, cx| this.select(&id, window, cx))));
        }
        div().w(px(268.)).flex_none().py_2().flex()
            .child(div().w(px(8.)).flex_none())
            .child(div().flex_1().min_w_0().flex().flex_col().rounded(px(4.)).bg(theme::background())
                .border_1().border_color(theme::border())
                .child(div().h(px(42.)).flex_none().px_3().flex().items_center().justify_between()
                    .child(div().font_weight(FontWeight::SEMIBOLD).text_color(theme::accent()).child("Paddock"))
                    .child(pill("new-chat", "New chat", theme::surface(), {
                        let e = cx.entity().downgrade();
                        move |window, cx| { e.update(cx, |this, cx| this.new_chat(window, cx)).ok(); }
                    })))
                .child(list))
    }

    fn tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let title = match &self.main {
            Main::Chat(_) => self.selected.as_deref().and_then(|id| self.session(id)).map(|s| s.title.clone()),
            Main::New(_) => Some("New chat".into()),
            Main::Empty => None,
        };
        div().h(px(40.)).flex_none().px_2().pt_2().flex().items_center().gap_2()
            .when_some(title, |d, t| d.child(div().h(px(28.)).px_3().flex().items_center().rounded(px(3.))
                .bg(theme::background()).border_1().border_color(theme::border()).max_w(px(520.))
                .child(div().truncate().text_sm().font_weight(FontWeight::MEDIUM).child(t))))
            .when_some(self.error.clone(), |d, e| d.child(div().id("error").flex_1().min_w_0().truncate()
                .text_sm().text_color(theme::red()).cursor_pointer().child(e)
                .on_click(cx.listener(|this, _, _, cx| { this.error = None; cx.notify() }))))
    }

    fn main_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = match &self.main {
            Main::Chat(_) => self.selected.as_deref().and_then(|id| self.session(id)).map(|s| {
                format!("{}  ·  {}", s.project, store::tilde(&s.cwd))
            }),
            _ => None,
        };
        let body: AnyElement = match &self.main {
            Main::Chat(chat) => chat.clone().into_any_element(),
            Main::New(_) => self.new_chat_form(window, cx).into_any_element(),
            Main::Empty => div().size_full().flex().items_center().justify_center().text_color(theme::dim())
                .child("Pick a chat, or start one with New chat").into_any_element(),
        };
        div().flex_1().min_w_0().flex().flex_col().rounded(px(4.)).bg(theme::background())
            .border_1().border_color(theme::border()).overflow_hidden()
            .when_some(header, |d, h| d.child(div().h(px(30.)).flex_none().px_3().flex().items_center()
                .border_b_1().border_color(theme::border()).text_xs().text_color(theme::dim())
                .child(div().truncate().child(h))))
            .child(div().flex_1().min_h_0().child(body))
    }

    fn new_chat_form(&self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Main::New(form) = &self.main else { return div() };
        let filter = form.filter.read(cx).value().to_lowercase();
        let matches: Vec<&PathBuf> = form.projects.iter()
            .filter(|p| projects::name(p).to_lowercase().contains(&filter)).take(200).collect();
        let mut list = div().id("projects").h(px(220.)).overflow_y_scroll().flex().flex_col()
            .rounded_sm().border_1().border_color(theme::border());
        for p in matches {
            let on = form.project.as_ref() == Some(p);
            let path = p.clone();
            list = list.child(div().id(SharedString::from(p.to_string_lossy().to_string())).px_3().py_1().text_sm()
                .cursor_pointer().when(on, |d| d.bg(theme::selected())).hover(|s| s.bg(theme::hover()))
                .child(projects::name(p))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Main::New(form) = &mut this.main { form.project = Some(path.clone()) }
                    cx.notify();
                })));
        }
        div().size_full().p_4().flex().flex_col().gap_3().max_w(px(760.))
            .child(label("Project"))
            .child(Input::new(&form.filter))
            .child(list)
            .child(label("New worktree branch"))
            .child(Input::new(&form.branch))
            .child(label("Message"))
            .child(Textarea::new(&form.message))
            .child(div().flex().child(pill("start", "Start chat", theme::accent(), {
                let e = cx.entity().downgrade();
                move |window, cx| { e.update(cx, |this, cx| this.start_chat(window, cx)).ok(); }
            })))
    }

    fn details(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let card = div().w(px(340.)).flex_none().flex().flex_col().gap_2();
        let Some(s) = self.selected.as_deref().and_then(|id| self.session(id)) else { return card };
        let t = self.terminals.get(&s.id).filter(|t| t.live());
        let word = self.word(&s.id).to_string();
        let mut facts = div().p_3().flex().flex_col().gap_2().rounded(px(4.)).bg(theme::background())
            .border_1().border_color(theme::border())
            .child(label("Session"))
            .child(fact("Project", s.project.clone()))
            .child(fact("Folder", store::tilde(&s.cwd)))
            .child(fact("Terminal", match t {
                Some(t) => format!("{}  ({})", t.name.clone().unwrap_or_else(|| t.address.clone()), t.address),
                None => "ended".into(),
            }))
            .child(div().flex().gap_2().items_center().text_sm()
                .child(div().size(px(7.)).rounded_full().bg(theme::status(&word)))
                .child(div().text_color(theme::muted()).child(word)));
        if let Some(branch) = s.branch.clone().or_else(|| projects::branch(&s.cwd)) {
            facts = facts.child(fact("Branch", branch));
        }
        if let Main::Chat(chat) = &self.main
            && let Some((used, window)) = chat.read(cx).context() {
                facts = facts.child(fact("Context", format!("{}k of {}k ({:.0}%)", used / 1000, window / 1000,
                    used as f64 * 100.0 / window as f64)));
            }
        let id = s.id.clone();
        let id2 = s.id.clone();
        let e = cx.entity().downgrade();
        let e2 = e.clone();
        let mut actions = div().flex().gap_2().flex_wrap();
        if t.is_some() {
            let name = hc::terminal_name(s);
            actions = actions
                .child(pill("attach", "Open terminal", theme::surface(), move |_, _| {
                    std::process::Command::new("ghostty").arg("-e").arg("hc").arg("attach").arg(&name).spawn().ok();
                }))
                .child(pill("end", "End", theme::surface(), move |_, cx| { e.update(cx, |this, cx| this.end(&id, cx)).ok(); }));
        } else {
            actions = actions.child(pill("resume", "Resume", theme::accent(), move |_, cx| {
                e.update(cx, |this, cx| this.resume(&id, cx)).ok();
            }));
        }
        if s.bot.is_none() {
            actions = actions.child(pill("archive", "Archive", theme::surface(), move |_, cx| {
                e2.update(cx, |this, cx| this.archive(&id2, cx)).ok();
            }));
        }
        let mut card = card.child(facts.child(actions));
        if s.bot.is_some() {
            let memory = std::fs::read_to_string(s.cwd.join("MEMORY.md")).unwrap_or_default();
            card = card.child(div().id("memory").flex_1().min_h_0().overflow_y_scroll().p_3().rounded(px(4.))
                .bg(theme::background()).border_1().border_color(theme::border()).flex().flex_col().gap_2()
                .child(label("MEMORY.md"))
                .child(div().text_sm().child(TextView::markdown("memory-md", memory))));
        }
        card
    }
}

fn section(title: &'static str) -> impl IntoElement {
    div().px_3().pt_3().pb_1().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(theme::dim())
        .child(title.to_uppercase())
}

fn label(title: &'static str) -> impl IntoElement {
    div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(theme::dim()).child(title.to_uppercase())
}

fn fact(name: &'static str, value: String) -> impl IntoElement {
    div().flex().gap_2().text_sm()
        .child(div().w(px(70.)).flex_none().text_color(theme::dim()).child(name))
        .child(div().min_w_0().truncate().text_color(theme::ink()).child(value))
}

/// A sidebar row: status dot, title, and a dim second line.
fn row(id: impl Into<ElementId>, on: bool, word: &str, waiting: bool, title: &str, sub: &str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> impl IntoElement {
    let dot = if word == "ended" || word == "idle" {
        div().size(px(7.)).rounded_full().border_1().border_color(theme::idle())
    } else {
        div().size(px(7.)).rounded_full().bg(theme::status(word))
    };
    div().id(id).mx_1().px_2().py(px(5.)).rounded(px(3.)).flex().gap_2().items_center().cursor_pointer()
        .when(on, |d| d.bg(theme::selected())).when(!on, |d| d.hover(|s| s.bg(theme::surface())))
        .on_click(on_click)
        .child(div().flex_none().w(px(10.)).flex().justify_center().child(dot))
        .child(div().flex_1().min_w_0().flex().flex_col()
            .child(div().truncate().text_sm().when(waiting, |d| d.font_weight(FontWeight::SEMIBOLD))
                .text_color(if on || waiting { theme::ink() } else { theme::muted() }).child(title.to_string()))
            .child(div().truncate().text_xs().text_color(theme::dim()).child(sub.to_string())))
}
