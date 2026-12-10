//! The window: Herdr's "pro" layout, its main area a multiplexer of chat and terminal panes.
//!
//! ┌ sidebar card ┐┌ tabs ─────────────────────────────────────────┐
//! │ brand        ││┌ pane ──────┐┌ pane ──────┐┌ details ───┐     │
//! │ bots         │││ chat       ││ terminal   ││ focused    │     │
//! │ inbox        ││├ pane ──────┤│            ││ chat's     │     │
//! │ terminals    │││ …          ││            ││ session    │     │
//! └──────────────┘└┴────────────┘└────────────┘└────────────┘     │
//! status bar ──────────────────────────────────────────────────────
//!
//! The sessions come from `store`, their live state from hc terminals (`hc`), refreshed on
//! `hc events`. The panes are `layout`; keys follow Herdr's defaults behind the ctrl+b prefix.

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
use crate::layout::{self, Content, Dir, Layout, Node};
use crate::terminal_view::TerminalView;
use crate::status_bar::Probes;
use crate::store::{self, Session};
use crate::{bots, paseo, projects, theme};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Bucket {
    Waiting,
    Running,
    Done,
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
    /// Each session's terminal, by session id.
    terminals: HashMap<String, Terminal>,
    /// Live terminals that are not sessions: shells and other programs.
    others: Vec<Terminal>,
    /// Sessions whose bridge was just started and has no live terminal in `terminals` yet.
    starting: HashMap<String, Instant>,
    /// The focused chat's status word at the last refresh.
    selected_word: Option<String>,
    layout: Layout,
    chats: HashMap<String, Entity<ChatView>>,
    terms: HashMap<String, Entity<TerminalView>>,
    new_chat: Option<NewChat>,
    /// ctrl+b was pressed: the next key is Paddock's.
    prefix: bool,
    /// Resize mode: h/j/k/l move the focused pane's borders until Esc.
    resizing: bool,
    focus: FocusHandle,
    bot_name: Entity<InputState>,
    pub probes: Probes,
    /// The Paseo daemon's workspaces, agents and terminals, as last listed.
    paseo: paseo::Directory,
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
            sessions: store::load(), terminals: HashMap::new(), others: vec![], starting: HashMap::new(),
            selected_word: None, layout: layout::load(), chats: HashMap::new(), terms: HashMap::new(), new_chat: None,
            prefix: false, resizing: false, focus: cx.focus_handle(),
            bot_name, probes: Probes::default(), paseo: paseo::Directory::default(), error: None,
            _tasks: vec![refresh], _subs: vec![sub],
        };
        app.load_paseo(cx);
        app._tasks.extend(crate::status_bar::start(cx));
        app.sync(window, cx);
        app
    }

    /// The session of the focused chat pane.
    fn selected(&self) -> Option<String> {
        match self.layout.focused().1 {
            Content::Chat(id) => Some(id),
            _ => None,
        }
    }

    /// The session the details column shows: the focused chat's, else the tab's first chat's, so
    /// the column stays put while focus moves between panes.
    fn details_session(&self) -> Option<String> {
        self.selected().or_else(|| {
            let mut panes = Vec::new();
            self.layout.tab().root.panes(&mut panes);
            panes.into_iter().find_map(|(_, c)| match c { Content::Chat(id) => Some(id), _ => None })
        })
    }

    /// After the layout changed: makes the views its panes show (and drops the rest), focuses the
    /// focused pane, and saves the layout.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panes = self.layout.all();
        let weak = cx.entity().downgrade();
        for (_, _, content) in &panes {
            match content {
                Content::Chat(id) if !self.chats.contains_key(id) => {
                    let (id, weak) = (id.clone(), weak.clone());
                    self.chats.insert(id.clone(), cx.new(|cx| ChatView::new(id, weak, window, cx)));
                }
                Content::Terminal { address, .. } if !self.terms.contains_key(address) => {
                    let address = address.clone();
                    self.terms.insert(address.clone(), cx.new(|cx| TerminalView::new(address, cx)));
                }
                _ => {}
            }
        }
        self.chats.retain(|id, _| panes.iter().any(|p| p.2 == Content::Chat(id.clone())));
        self.terms.retain(|a, _| panes.iter().any(|p| matches!(&p.2, Content::Terminal { address, .. } if address == a)));
        if !panes.iter().any(|p| p.2 == Content::NewChat) { self.new_chat = None }
        match self.layout.focused().1 {
            Content::Chat(id) => if let Some(chat) = self.chats.get(&id).cloned() {
                chat.update(cx, |c, cx| c.focus(window, cx))
            },
            Content::Terminal { address, .. } => if let Some(t) = self.terms.get(&address) {
                let handle = t.read(cx).focus.clone();
                window.focus(&handle, cx)
            },
            Content::NewChat => if let Some(form) = &self.new_chat { form.filter.update(cx, |s, cx| s.focus(window, cx)) },
            Content::Empty => window.focus(&self.focus, cx),
        }
        self.selected_word = self.selected().and_then(|id| self.terminals.get(&id)).map(|t| t.word().to_string());
        self.mark_seen();
        layout::save(&self.layout);
        cx.notify();
    }

    /// Shows `content`: focuses a pane that already shows it, else puts it in the focused pane,
    /// or beside it when that pane is a terminal.
    fn open(&mut self, content: Content, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, pane, _)) = self.layout.all().into_iter().find(|p| p.2 == content) {
            self.layout.focus(pane);
        } else {
            match self.layout.focused() {
                (_, Content::Terminal { .. }) => { self.layout.split(Dir::Right, content); }
                (pane, _) => self.layout.set(pane, content),
            }
        }
        self.sync(window, cx);
    }

    /// Lists the Paseo daemon's workspaces, agents and terminals again.
    fn load_paseo(&mut self, cx: &mut Context<Self>) {
        let task = cx.background_executor().spawn(async { paseo::directory() });
        cx.spawn(async move |this, cx| {
            let listed = task.await;
            this.update(cx, |this, cx| {
                match listed {
                    Ok(d) => this.paseo = d,
                    Err(e) => this.error = Some(format!("paseo: {e}")),
                }
                cx.notify();
            }).ok();
        }).detach();
    }

    /// Starts a shell in a Paseo workspace and shows it.
    fn new_paseo_terminal(&mut self, workspace: paseo::Workspace, window: &mut Window, cx: &mut Context<Self>) {
        let task = cx.background_executor().spawn(async move { paseo::create_terminal(&workspace) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(id) => {
                    this.open(Content::Terminal { address: format!("paseo:{id}"), owned: false }, window, cx);
                    this.load_paseo(cx);
                }
                Err(e) => { this.error = Some(e); cx.notify() }
            }).ok();
        }).detach();
    }

    fn paseo_agent(&self, id: &str) -> Option<&paseo::Agent> {
        let id = id.strip_prefix("paseo:")?;
        self.paseo.workspaces.iter().flat_map(|w| &w.1).find(|a| a.id == id)
    }

    /// Splits the focused pane with a new shell, in the focused chat's or terminal's folder.
    fn split_shell(&mut self, dir: Dir, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = match self.layout.focused().1 {
            Content::Chat(id) => self.session(&id).map(|s| s.cwd.clone()),
            Content::Terminal { address, .. } => self.others.iter().find(|t| t.address == address).map(|t| t.cwd.clone()),
            _ => None,
        }.unwrap_or_else(store::home);
        let pane = self.layout.split(dir, Content::Empty);
        self.sync(window, cx);
        let task = cx.background_executor().spawn(async move { hc::shell(&cwd) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(address) => {
                    this.layout.set(pane, Content::Terminal { address, owned: true });
                    this.sync(window, cx);
                }
                Err(e) => { this.error = Some(e); cx.notify() }
            }).ok();
        }).detach();
    }

    /// Ends the shells the given panes started, unless another pane still shows them.
    fn end_owned(&mut self, closing: &[(u64, Content)], cx: &mut Context<Self>) {
        let ids: Vec<u64> = closing.iter().map(|p| p.0).collect();
        let rest = self.layout.all();
        for (_, content) in closing {
            if let Content::Terminal { address, owned: true } = content
                && !rest.iter().any(|p| !ids.contains(&p.1) && matches!(&p.2, Content::Terminal { address: a, .. } if a == address)) {
                    let address = address.clone();
                    self.run_bg(move || hc::kill(&address), cx);
                }
        }
    }

    fn close_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.layout.focused();
        self.end_owned(&[focused], cx);
        self.layout.close();
        self.sync(window, cx);
    }

    fn close_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut panes = Vec::new();
        self.layout.tab().root.panes(&mut panes);
        self.end_owned(&panes, cx);
        self.layout.close_tab();
        self.sync(window, cx);
    }

    /// Herdr's keys: ctrl+b, then a key. Resize mode takes h/j/k/l until Esc.
    fn command_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        let m = k.modifiers;
        let step = |key: &str| match key {
            "h" | "left" => Some((-1., 0.)),
            "l" | "right" => Some((1., 0.)),
            "k" | "up" => Some((0., -1.)),
            "j" | "down" => Some((0., 1.)),
            _ => None,
        };
        if self.resizing {
            match step(&k.key) {
                Some((dx, 0.)) => self.layout.resize(Dir::Right, dx * 0.05),
                Some((_, dy)) => self.layout.resize(Dir::Down, dy * 0.05),
                None => self.resizing = false,
            }
            layout::save(&self.layout);
        } else if self.prefix {
            self.prefix = false;
            match (k.key.as_str(), m.shift) {
                ("c", false) => { self.layout.new_tab(); self.sync(window, cx) }
                ("v", false) => self.split_shell(Dir::Right, window, cx),
                ("-", false) => self.split_shell(Dir::Down, window, cx),
                ("x", false) => self.close_pane(window, cx),
                ("x", true) => self.close_tab(window, cx),
                ("n", false) => { self.layout.step_tab(1); self.sync(window, cx) }
                ("p", false) => { self.layout.step_tab(-1); self.sync(window, cx) }
                ("r", false) => self.resizing = true,
                (d, false) if d.len() == 1 && ("1"..="9").contains(&d) => {
                    self.layout.goto_tab(d.parse::<usize>().unwrap() - 1);
                    self.sync(window, cx);
                }
                (key, false) => if let Some((dx, dy)) = step(key) {
                    self.layout.focus_toward(dx, dy);
                    self.sync(window, cx);
                },
                _ => {}
            }
        } else if m.control && !m.shift && !m.alt && k.key == "b" {
            self.prefix = true;
        } else {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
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
        let names: Vec<String> = self.sessions.iter().map(hc::terminal_name).collect();
        self.others = list.into_iter().filter(|t| t.live() && !t.name.as_ref().is_some_and(|n| names.contains(n))).collect();
        // A turn that ends while its chat is open is read at once.
        if let Some(id) = self.selected() {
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
        let Some(id) = self.selected() else { return };
        let Some(t) = self.terminals.get(&id).filter(|t| t.word() == "done") else { return };
        let seen = Some((t.address.clone(), t.turn));
        if let Some(s) = self.sessions.iter_mut().find(|s| s.id == id)
            && s.seen != seen {
                s.seen = seen;
                store::save(&self.sessions);
            }
    }

    fn select(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open(Content::Chat(id.to_string()), window, cx);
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
        self.new_chat = Some(NewChat { filter, branch, message, project: None, projects: projects::list(), _subs: subs });
        self.open(Content::NewChat, window, cx);
    }

    fn start_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.new_chat else { return };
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
        if let Some((_, pane, _)) = self.layout.all().into_iter().find(|p| p.2 == Content::NewChat) {
            self.layout.set(pane, Content::Chat(id));
            self.layout.focus(pane);
        }
        self.sync(window, cx);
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

    fn archive(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.end(id, cx);
        if let Some(s) = self.sessions.iter_mut().find(|s| s.id == id) { s.archived = true }
        store::save(&self.sessions);
        for (_, pane, content) in self.layout.all() {
            if content == Content::Chat(id.to_string()) { self.layout.set(pane, Content::Empty) }
        }
        self.sync(window, cx);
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
        let root = self.layout.tab().root.clone();
        let focused = self.layout.tab().focus;
        div().size_full().flex().flex_col().bg(theme::canvas()).text_color(theme::ink())
            .font_family(theme::FONT).text_size(px(14.))
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::command_key))
            .child(div().flex_1().min_h_0().flex()
                .child(self.sidebar(cx))
                .child(div().flex_1().min_w_0().flex().flex_col()
                    .child(self.tabs(cx))
                    .child(div().flex_1().min_h_0().flex().p_2().gap_2()
                        .child(div().flex_1().min_w_0().flex().child(self.node(&root, focused, window, cx)))
                        .when(self.details_session().is_some(), |d| d.child(self.details(cx))))))
            .child(self.status_bar(cx))
    }
}

impl Paddock {
    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut inbox: Vec<&Session> = self.sessions.iter().filter(|s| !s.archived && s.bot.is_none()).collect();
        // The latest activity is the transcript's last write.
        let last = |s: &Session| std::fs::metadata(store::transcript_path(&s.id)).and_then(|m| m.modified()).ok();
        inbox.sort_by_key(|s| (self.bucket(s), std::cmp::Reverse(last(s))));
        let selected = self.selected();
        let mut list = div().id("inbox").flex_1().min_h_0().overflow_y_scroll().flex().flex_col().pb_2()
            .child(section("Bots"));
        for name in bots::list() {
            let session = self.sessions.iter().rev().find(|s| s.bot.as_deref() == Some(&name) && !s.archived);
            let word = session.map(|s| self.word(&s.id).to_string()).unwrap_or_else(|| "ended".into());
            let waiting = session.is_some_and(|s| self.bucket(s) == Bucket::Waiting);
            let on = session.is_some_and(|s| selected.as_deref() == Some(&s.id));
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
            list = list.child(row(SharedString::from(format!("chat-{}", s.id)), selected.as_deref() == Some(&s.id),
                self.word(&s.id), bucket == Bucket::Waiting, &s.title, &sub,
                cx.listener(move |this, _, window, cx| this.select(&id, window, cx))));
        }
        let shown = match self.layout.focused().1 { Content::Terminal { address, .. } => Some(address), _ => None };
        if !self.others.is_empty() { list = list.child(section("Terminals")) }
        for t in &self.others {
            let title = t.name.clone().unwrap_or_else(|| t.agent.clone());
            let sub = format!("{} · {}", t.address, store::tilde(&t.cwd));
            let address = t.address.clone();
            list = list.child(row(SharedString::from(format!("term-{}", t.address)), shown.as_ref() == Some(&t.address),
                t.word(), false, &title, &sub,
                cx.listener(move |this, _, window, cx| {
                    this.open(Content::Terminal { address: address.clone(), owned: false }, window, cx)
                })));
        }
        list = list.child(div().px_3().pt_3().pb_1().flex().justify_between().items_center()
            .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(theme::dim()).child("PASEO"))
            .child(div().id("paseo-refresh").text_xs().text_color(theme::dim()).cursor_pointer().child("refresh")
                .on_click(cx.listener(|this, _, _, cx| this.load_paseo(cx)))));
        let chat = selected.clone().unwrap_or_default();
        for (w, agents, terminals) in &self.paseo.workspaces {
            list = list.child(div().px_3().pt_2().truncate().text_xs().text_color(theme::muted())
                .child(w.name.clone().unwrap_or_else(|| w.id.clone())));
            for a in agents {
                let word = match a.status.as_str() {
                    _ if !a.pending_permissions.is_empty() => "blocked",
                    "running" | "initializing" => "working",
                    "idle" => "done",
                    other => other,
                };
                let content = Content::Chat(format!("paseo:{}", a.id));
                let on = chat == format!("paseo:{}", a.id);
                list = list.child(row(SharedString::from(format!("paseo-{}", a.id)), on, word, word == "blocked",
                    a.title.as_deref().unwrap_or("untitled agent"), &format!("agent · {}", a.status),
                    cx.listener(move |this, _, window, cx| this.open(content.clone(), window, cx))));
            }
            for t in terminals {
                let address = format!("paseo:{}", t.id);
                let on = shown.as_deref() == Some(address.as_str());
                list = list.child(row(SharedString::from(format!("paseo-{}", t.id)), on, "idle", false,
                    t.title.as_deref().unwrap_or(&t.name), &format!("terminal · {}", t.name),
                    cx.listener(move |this, _, window, cx| {
                        this.open(Content::Terminal { address: address.clone(), owned: false }, window, cx)
                    })));
            }
            let workspace = w.clone();
            list = list.child(div().id(SharedString::from(format!("paseo-new-{}", w.id))).mx_1().px_2().py(px(3.))
                .rounded(px(3.)).cursor_pointer().text_xs().text_color(theme::dim()).hover(|s| s.bg(theme::surface()))
                .child("+ terminal")
                .on_click(cx.listener(move |this, _, window, cx| this.new_paseo_terminal(workspace.clone(), window, cx))));
        }
        div().w(px(268.)).flex_none().py_2().flex()
            .child(div().w(px(8.)).flex_none())
            .child(div().flex_1().min_w_0().flex().flex_col().rounded(px(4.)).bg(theme::background())
                .border_1().border_color(theme::border())
                .child(div().h(px(42.)).flex_none().px_3().flex().items_center().justify_between()
                    .child(div().font_weight(FontWeight::SEMIBOLD).text_color(theme::accent()).child("Paddock"))
                    .child(div().flex().gap_1()
                        .child(pill("new-shell", "Shell", theme::surface(), {
                            let e = cx.entity().downgrade();
                            move |window, cx| { e.update(cx, |this, cx| this.split_shell(Dir::Right, window, cx)).ok(); }
                        }))
                        .child(pill("new-chat", "New chat", theme::surface(), {
                            let e = cx.entity().downgrade();
                            move |window, cx| { e.update(cx, |this, cx| this.new_chat(window, cx)).ok(); }
                        }))))
                .child(list))
    }

    fn tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut bar = div().h(px(40.)).flex_none().px_2().pt_2().flex().items_center().gap_2();
        for (i, tab) in self.layout.tabs.iter().enumerate() {
            let mut panes = Vec::new();
            tab.root.panes(&mut panes);
            let focused = panes.iter().find(|p| p.0 == tab.focus).map(|p| p.1.clone()).unwrap_or(Content::Empty);
            let on = i == self.layout.active;
            bar = bar.child(div().id(("tab", i)).h(px(28.)).px_3().flex().items_center().gap_2().rounded(px(3.))
                .cursor_pointer().max_w(px(320.)).border_1()
                .when(on, |d| d.bg(theme::background()).border_color(theme::border()))
                .when(!on, |d| d.border_color(theme::canvas()).hover(|s| s.bg(theme::surface())))
                .on_click(cx.listener(move |this, _, window, cx| { this.layout.goto_tab(i); this.sync(window, cx) }))
                .child(div().text_xs().text_color(theme::dim()).child((i + 1).to_string()))
                .child(div().truncate().text_sm().font_weight(FontWeight::MEDIUM)
                    .text_color(if on { theme::ink() } else { theme::muted() })
                    .child(self.title(&focused, cx))));
        }
        let mode = if self.resizing { Some("RESIZE  h/j/k/l, Esc") } else if self.prefix { Some("ctrl+b") } else { None };
        bar.when_some(mode, |d, m| d.child(div().px_2().rounded_sm().bg(theme::amber()).text_xs()
                .text_color(theme::background()).font_weight(FontWeight::SEMIBOLD).child(m)))
            .when_some(self.error.clone(), |d, e| d.child(div().id("error").flex_1().min_w_0().truncate()
                .text_sm().text_color(theme::red()).cursor_pointer().child(e)
                .on_click(cx.listener(|this, _, _, cx| { this.error = None; cx.notify() }))))
    }

    /// A pane's name: the chat's title, or the terminal's title or command.
    fn title(&self, content: &Content, cx: &App) -> String {
        match content {
            Content::Chat(id) => match self.paseo_agent(id) {
                Some(a) => a.title.clone().unwrap_or_default(),
                None => self.session(id).map(|s| s.title.clone()).unwrap_or_default(),
            },
            Content::Terminal { address, .. } => {
                let title = self.terms.get(address).map(|t| t.read(cx).title.clone()).unwrap_or_default();
                if !title.is_empty() { return title }
                self.others.iter().find(|t| &t.address == address)
                    .map(|t| t.name.clone().unwrap_or_else(|| t.agent.clone())).unwrap_or_else(|| address.clone())
            }
            Content::NewChat => "New chat".into(),
            Content::Empty => "Empty".into(),
        }
    }

    fn node(&self, node: &Node, focused: u64, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match node {
            Node::Pane { id, content } => self.pane(*id, content, *id == focused, window, cx).into_any_element(),
            Node::Split { dir, ratio, first, second } => {
                let (a, b) = (self.node(first, focused, window, cx), self.node(second, focused, window, cx));
                match dir {
                    Dir::Right => div().size_full().flex().flex_row()
                        .child(div().h_full().w(relative(*ratio)).flex_none().pr(px(3.)).child(a))
                        .child(div().h_full().flex_1().min_w_0().pl(px(3.)).child(b)),
                    Dir::Down => div().size_full().flex().flex_col()
                        .child(div().w_full().h(relative(*ratio)).flex_none().pb(px(3.)).child(a))
                        .child(div().w_full().flex_1().min_h_0().pt(px(3.)).child(b)),
                }.into_any_element()
            }
        }
    }

    fn pane(&self, id: u64, content: &Content, focused: bool, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = match content {
            Content::Chat(sid) => self.session(sid).map(|s| format!("{}  ·  {}", s.project, store::tilde(&s.cwd))),
            Content::Terminal { address, .. } => {
                let ended = self.terms.get(address).is_some_and(|t| t.read(cx).closed);
                Some(format!("{}  ·  {address}{}", self.title(content, cx), if ended { "  ·  ended (ctrl+b x closes)" } else { "" }))
            }
            _ => None,
        };
        let body: AnyElement = match content {
            Content::Chat(sid) => match self.chats.get(sid) {
                Some(chat) => chat.clone().into_any_element(),
                None => div().into_any_element(),
            },
            Content::Terminal { address, .. } => match self.terms.get(address) {
                Some(t) => div().size_full().p_1().child(t.clone()).into_any_element(),
                None => div().into_any_element(),
            },
            Content::NewChat => self.new_chat_form(window, cx).into_any_element(),
            Content::Empty => div().size_full().flex().flex_col().gap_1().items_center().justify_center()
                .text_sm().text_color(theme::dim())
                .child("Pick a chat or terminal in the sidebar, or start a New chat")
                .child("ctrl+b v / ctrl+b -  split with a shell · h/j/k/l focus · x close · c new tab · r resize")
                .into_any_element(),
        };
        div().id(("pane", id as usize)).size_full().flex().flex_col().rounded(px(4.)).bg(theme::background())
            .border_1().border_color(if focused { theme::accent() } else { theme::border() }).overflow_hidden()
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| {
                if this.layout.tab().focus != id {
                    this.layout.focus(id);
                    this.sync(window, cx);
                }
            }))
            .when_some(header, |d, h| d.child(div().h(px(30.)).flex_none().px_3().flex().items_center()
                .border_b_1().border_color(theme::border()).text_xs().text_color(theme::dim())
                .child(div().truncate().child(h))))
            .child(div().flex_1().min_h_0().child(body))
    }

    fn new_chat_form(&self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(form) = &self.new_chat else { return div() };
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
                    if let Some(form) = &mut this.new_chat { form.project = Some(path.clone()) }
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
        if let Some(id) = self.details_session().filter(|id| id.starts_with("paseo:")) {
            let mut facts = div().p_3().flex().flex_col().gap_2().rounded(px(4.)).bg(theme::background())
                .border_1().border_color(theme::border())
                .child(label("Paseo agent"))
                .child(fact("Agent", id.trim_start_matches("paseo:").chars().take(8).collect()));
            if let Some(a) = self.paseo_agent(&id) {
                facts = facts.child(fact("Title", a.title.clone().unwrap_or_default()));
            }
            if let Some((used, window)) = self.chats.get(&id).and_then(|c| c.read(cx).context()) {
                facts = facts.child(fact("Context", format!("{}k of {}k ({:.0}%)", used / 1000, window / 1000,
                    used as f64 * 100.0 / window as f64)));
            }
            return card.child(facts);
        }
        let Some(s) = self.details_session().and_then(|id| self.session(&id)) else { return card };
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
        if let Some(chat) = self.chats.get(&s.id)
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
            actions = actions
                .child(pill("end", "End", theme::surface(), move |_, cx| { e.update(cx, |this, cx| this.end(&id, cx)).ok(); }));
        } else {
            actions = actions.child(pill("resume", "Resume", theme::accent(), move |_, cx| {
                e.update(cx, |this, cx| this.resume(&id, cx)).ok();
            }));
        }
        if s.bot.is_none() {
            actions = actions.child(pill("archive", "Archive", theme::surface(), move |window, cx| {
                e2.update(cx, |this, cx| this.archive(&id2, window, cx)).ok();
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
