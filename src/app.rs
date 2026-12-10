//! The window: Herdr's "pro" layout, its main area a multiplexer of chat and terminal panes.
//!
//! ┌ sidebar card ┐┌ tabs ─────────────────────────────────────────┐
//! │ brand        ││┌ pane ──────┐┌ pane ──────┐┌ details ───┐     │
//! │ tasks        │││ chat       ││ terminal   ││ focused    │     │
//! │ their agents │││            ││            ││ chat's     │     │
//! │ and terminals│││            ││            ││ agent      │     │
//! └──────────────┘└┴────────────┘└────────────┘└────────────┘     │
//! status bar ──────────────────────────────────────────────────────
//!
//! Workspaces, agents and terminals come from the Paseo daemon (`paseo`), kept current by one
//! directory connection. A tab is a workspace (ADR-0001); the ones Paddock creates are tasks. Its
//! panes show the workspace's chats and terminals. The panes are `layout`; keys follow Herdr's defaults
//! behind the ctrl+b prefix.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::chat_view::{ChatView, pill};
use crate::layout::{self, Content, Dir, Layout, Node};
use crate::paseo::{self, Agent, DirectoryFeed, DirectoryUpdate, TerminalInfo, Workspace};
use crate::status_bar::Probes;
use crate::terminal_view::TerminalView;
use crate::{projects, store, theme};

/// The new-task form.
struct NewTask {
    name: Entity<InputState>,
    filter: Entity<InputState>,
    message: Entity<TextareaState>,
    repos: Vec<PathBuf>,
    picked: Vec<PathBuf>,
    kind: &'static str,
    /// Creating: the worktrees, the workspace and the agent are on their way.
    busy: bool,
    _subs: Vec<Subscription>,
}

/// The first message of a new agent in a workspace, in its own pane.
struct NewAgent {
    pane: u64,
    workspace: String,
    message: Entity<TextareaState>,
    /// The agent is on its way.
    busy: bool,
    _sub: Subscription,
}

pub struct Paddock {
    workspaces: Vec<Workspace>,
    agents: Vec<Agent>,
    /// Each workspace's terminals, by workspace id.
    terminals: HashMap<String, Vec<TerminalInfo>>,
    directory: Option<DirectoryFeed>,
    layout: Layout,
    chats: HashMap<String, Entity<ChatView>>,
    terms: HashMap<String, Entity<TerminalView>>,
    new_task: Option<NewTask>,
    new_agent: Option<NewAgent>,
    /// ctrl+b was pressed: the next key is Paddock's.
    prefix: bool,
    /// Resize mode: h/j/k/l move the focused pane's borders until Esc.
    resizing: bool,
    focus: FocusHandle,
    pub probes: Probes,
    error: Option<String>,
    _tasks: Vec<Task<()>>,
}

impl Paddock {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut app = Paddock {
            workspaces: vec![], agents: vec![], terminals: HashMap::new(), directory: None,
            layout: layout::load(), chats: HashMap::new(), terms: HashMap::new(), new_task: None, new_agent: None,
            prefix: false, resizing: false, focus: cx.focus_handle(),
            probes: Probes::default(), error: None, _tasks: vec![],
        };
        app._tasks.push(Self::follow_directory(window, cx));
        app._tasks.extend(crate::status_bar::start(cx));
        app.sync(window, cx);
        app
    }

    /// Keeps the directory connection open, reconnecting (and starting the daemon) when it drops.
    fn follow_directory(window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| loop {
            let opened = cx.background_executor().spawn(async { DirectoryFeed::open() }).await;
            match opened {
                Ok((feed, rx)) => {
                    if this.update(cx, |this, _| { this.directory = Some(feed); this.error = None }).is_err() { return }
                    while let Ok(first) = rx.recv().await {
                        let mut batch = vec![first];
                        while let Ok(more) = rx.try_recv() { batch.push(more) }
                        let alive = this.update_in(cx, |this, window, cx| {
                            let mut closed_tabs = false;
                            for event in batch {
                                match event {
                                    paseo::Event::Message(m) => if let Some(u) = paseo::parse_directory(&m) {
                                        closed_tabs |= this.apply(u);
                                    },
                                    paseo::Event::Closed(why) => this.error = Some(format!("Paseo: {why}")),
                                    paseo::Event::Binary(_) => {}
                                }
                            }
                            if closed_tabs { this.sync(window, cx) }
                            cx.notify();
                        });
                        if alive.is_err() { return }
                    }
                }
                Err(e) => if this.update(cx, |this, cx| { this.error = Some(e); cx.notify() }).is_err() { return },
            }
            cx.background_executor().timer(Duration::from_secs(3)).await;
        })
    }

    /// Applies a directory update; true when it closed tabs.
    fn apply(&mut self, update: DirectoryUpdate) -> bool {
        match update {
            DirectoryUpdate::Workspaces(list) => {
                for w in &list { self.watch_terminals(&w.id) }
                self.workspaces = list;
            }
            DirectoryUpdate::Workspace(w) => match self.workspaces.iter_mut().find(|x| x.id == w.id) {
                Some(x) => *x = w,
                None => { self.watch_terminals(&w.id); self.workspaces.push(w) }
            },
            DirectoryUpdate::WorkspaceGone(id) => {
                self.workspaces.retain(|w| w.id != id);
                self.terminals.remove(&id);
                self.layout.drop_workspace(&id);
                return true;
            }
            DirectoryUpdate::Agents(list) => self.agents = list,
            DirectoryUpdate::Agent(a) => match self.agents.iter_mut().find(|x| x.id == a.id) {
                Some(x) => *x = *a,
                None => self.agents.push(*a),
            },
            DirectoryUpdate::AgentGone(id) => self.agents.retain(|a| a.id != id),
            DirectoryUpdate::Terminals { workspace, terminals } => { self.terminals.insert(workspace, terminals); }
        }
        false
    }

    fn watch_terminals(&self, workspace: &str) {
        if let Some(d) = &self.directory { d.watch_terminals(workspace) }
    }

    fn agent(&self, id: &str) -> Option<&Agent> {
        self.agents.iter().find(|a| a.id == id)
    }

    fn workspace(&self, id: &str) -> Option<&Workspace> {
        self.workspaces.iter().find(|w| w.id == id)
    }

    fn terminal(&self, id: &str) -> Option<(&str, &TerminalInfo)> {
        self.terminals.iter().find_map(|(w, list)| list.iter().find(|t| t.id == id).map(|t| (w.as_str(), t)))
    }

    /// The agent of the focused chat pane.
    fn selected(&self) -> Option<String> {
        match self.layout.focused().1 {
            Content::Chat(id) => Some(id),
            _ => None,
        }
    }

    /// The agent the details column shows: the focused chat's, else the tab's first chat's, so
    /// the column stays put while focus moves between panes.
    fn details_agent(&self) -> Option<String> {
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
        for (_, _, content) in &panes {
            match content {
                Content::Chat(id) if !self.chats.contains_key(id) => {
                    let id = id.clone();
                    self.chats.insert(id.clone(), cx.new(|cx| ChatView::new(id, window, cx)));
                }
                Content::Terminal { id, .. } if !self.terms.contains_key(id) => {
                    let id = id.clone();
                    self.terms.insert(id.clone(), cx.new(|cx| TerminalView::new(id, cx)));
                }
                _ => {}
            }
        }
        self.chats.retain(|id, _| panes.iter().any(|p| p.2 == Content::Chat(id.clone())));
        self.terms.retain(|t, _| panes.iter().any(|p| matches!(&p.2, Content::Terminal { id, .. } if id == t)));
        if !panes.iter().any(|p| p.2 == Content::NewTask) { self.new_task = None }
        if !self.new_agent.as_ref().is_some_and(|f| panes.iter().any(|p| p.1 == f.pane && p.2 == Content::NewAgent)) {
            self.new_agent = None
        }
        match self.layout.focused().1 {
            Content::Chat(id) => if let Some(chat) = self.chats.get(&id).cloned() {
                chat.update(cx, |c, cx| c.focus(window, cx))
            },
            Content::Terminal { id, .. } => if let Some(t) = self.terms.get(&id) {
                let handle = t.read(cx).focus.clone();
                window.focus(&handle, cx)
            },
            Content::NewTask => if let Some(form) = &self.new_task { form.name.update(cx, |s, cx| s.focus(window, cx)) },
            Content::NewAgent => if let Some(form) = &self.new_agent { form.message.update(cx, |s, cx| s.focus(window, cx)) },
            Content::Empty => window.focus(&self.focus, cx),
        }
        layout::save(&self.layout);
        cx.notify();
    }

    /// Shows a workspace's tab.
    fn open_workspace(&mut self, workspace: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.layout.show_workspace(workspace);
        self.sync(window, cx);
    }

    /// Shows `content` in its workspace's tab: focuses a pane that already shows it, else puts it
    /// in the focused pane, or beside it when that pane is a terminal.
    fn open(&mut self, workspace: Option<&str>, content: Content, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, pane, _)) = self.layout.all().into_iter().find(|p| p.2 == content) {
            self.layout.focus(pane);
        } else {
            if let Some(w) = workspace { self.layout.show_workspace(w) }
            match self.layout.focused() {
                (_, Content::Terminal { .. }) => { self.layout.split(Dir::Right, content); }
                (pane, _) => self.layout.set(pane, content),
            }
        }
        self.sync(window, cx);
    }

    /// The folder of the focused pane's chat or terminal.
    fn focused_folder(&self) -> Option<String> {
        match self.layout.focused().1 {
            Content::Chat(id) => self.agent(&id).map(|a| a.cwd.clone()),
            Content::Terminal { id, .. } => self.terminal(&id).and_then(|(_, t)| t.cwd.clone()),
            Content::NewTask | Content::NewAgent | Content::Empty => None,
        }
    }

    fn folder(&self, workspace: &str) -> Option<String> {
        self.workspace(workspace).and_then(|w| w.workspace_directory.clone())
    }

    /// Splits the focused pane with a new shell in the tab's workspace: in the focused chat's or
    /// terminal's folder, else the workspace's. Every Paseo terminal belongs to a workspace.
    fn split_shell(&mut self, dir: Dir, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.layout.tab().workspace.clone();
        let Some(cwd) = self.focused_folder().or(self.folder(&workspace)).filter(|_| !workspace.is_empty()) else {
            self.error = Some("A shell needs a workspace: open one from the sidebar".into());
            return cx.notify();
        };
        let pane = self.layout.split(dir, Content::Empty);
        self.sync(window, cx);
        self.start_shell(pane, workspace, cwd, window, cx);
    }

    /// A pane in the workspace's tab for something new: the focused one when it shows nothing,
    /// else a new one beside it.
    fn fresh_pane(&mut self, workspace: &str, content: Content) -> u64 {
        self.layout.show_workspace(workspace);
        match self.layout.focused() {
            (pane, Content::Empty) => { self.layout.set(pane, content); pane }
            _ => self.layout.split(Dir::Right, content),
        }
    }

    /// A shell in the workspace's folder, in its tab.
    fn add_terminal(&mut self, workspace: String, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.folder(&workspace).unwrap_or_else(|| store::home().to_string_lossy().into_owned());
        let pane = self.fresh_pane(&workspace, Content::Empty);
        self.sync(window, cx);
        self.start_shell(pane, workspace, cwd, window, cx);
    }

    /// A composer for a new agent's first message, in the workspace's tab.
    fn add_agent(&mut self, workspace: String, message: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(old) = self.new_agent.take() { self.layout.set(old.pane, Content::Empty) }
        let pane = self.fresh_pane(&workspace, Content::NewAgent);
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(4, 16)
            .placeholder("First message to Claude Code  (Enter starts the agent)").submit_on_enter(true));
        input.update(cx, |s, cx| s.set_value(message, window, cx));
        let sub = cx.subscribe_in(&input, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { shift: false, .. } = ev { this.start_agent(window, cx) }
        });
        self.new_agent = Some(NewAgent { pane, workspace, message: input, busy: false, _sub: sub });
        self.sync(window, cx);
    }

    /// Starts the composer's agent; its chat takes the composer's pane. On failure the message
    /// stays for another try.
    fn start_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.new_agent else { return };
        let text = form.message.read(cx).value().trim().to_string();
        if form.busy || text.is_empty() { return }
        let (pane, workspace) = (form.pane, form.workspace.clone());
        let Some(cwd) = self.folder(&workspace) else {
            self.error = Some("The workspace has no folder".into());
            return cx.notify();
        };
        if let Some(form) = &mut self.new_agent { form.busy = true }
        cx.notify();
        let task = cx.background_executor().spawn(async move { paseo::create_agent(&workspace, &cwd, &text) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(agent) => {
                    this.layout.set(pane, Content::Chat(agent));
                    this.sync(window, cx);
                }
                Err(e) => {
                    this.error = Some(format!("agent: {e}"));
                    if let Some(form) = &mut this.new_agent { form.busy = false }
                    cx.notify();
                }
            }).ok();
        }).detach();
    }

    /// Starts a Paseo terminal in `workspace` at `cwd` and shows it in `pane`, which owns it.
    fn start_shell(&mut self, pane: u64, workspace: String, cwd: String, window: &mut Window, cx: &mut Context<Self>) {
        let task = cx.background_executor().spawn(async move { paseo::create_terminal(&workspace, &cwd) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(id) => {
                    this.layout.set(pane, Content::Terminal { id, owned: true });
                    this.sync(window, cx);
                }
                Err(e) => { this.error = Some(e); cx.notify() }
            }).ok();
        }).detach();
    }

    /// Ends the shells the given panes started, unless another pane still shows them.
    fn end_owned(&mut self, closing: &[(u64, Content)], cx: &mut Context<Self>) {
        let panes: Vec<u64> = closing.iter().map(|p| p.0).collect();
        let rest = self.layout.all();
        for (_, content) in closing {
            if let Content::Terminal { id, owned: true } = content
                && !rest.iter().any(|p| !panes.contains(&p.1) && matches!(&p.2, Content::Terminal { id: t, .. } if t == id)) {
                    let id = id.clone();
                    self.run_bg(move || paseo::kill_terminal(&id), cx);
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

    fn new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, pane, _)) = self.layout.all().into_iter().find(|p| p.2 == Content::NewTask) {
            self.layout.focus(pane);
            return self.sync(window, cx);
        }
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Task name, e.g. Mark a Core Super boot good"));
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter repos"));
        let message = cx.new(|cx| TextareaState::new(window, cx).auto_grow(4, 16)
            .placeholder("First message to Claude Code  (optional; Enter creates the task)").submit_on_enter(true));
        let subs = vec![
            cx.subscribe_in(&name, window, |_, _, ev: &InputEvent, _, cx| {
                if let InputEvent::Change = ev { cx.notify() }
            }),
            cx.subscribe_in(&filter, window, |_, _, ev: &InputEvent, _, cx| {
                if let InputEvent::Change = ev { cx.notify() }
            }),
            cx.subscribe_in(&message, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { shift: false, .. } = ev { this.start_task(window, cx) }
            }),
        ];
        self.new_task = Some(NewTask { name, filter, message, repos: projects::list(), picked: vec![],
            kind: projects::KINDS[0], busy: false, _subs: subs });
        // A tab with no workspace and nothing in it takes the form.
        let tab = self.layout.tab();
        if !(tab.workspace.is_empty() && matches!(tab.root, Node::Pane { content: Content::Empty, .. })) {
            self.layout.new_tab();
        }
        let pane = self.layout.tab().focus;
        self.layout.set(pane, Content::NewTask);
        self.sync(window, cx);
    }

    /// Creates the task: its worktrees, its workspace and, with a first message, its agent. The
    /// form's tab becomes the task's. When the workspace fails the worktrees are removed again, so
    /// the form can be sent again; when only the agent fails, the task's tab offers its first
    /// message in an agent composer.
    fn start_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.new_task else { return };
        if form.busy { return }
        let name = form.name.read(cx).value().trim().to_string();
        let message = form.message.read(cx).value().trim().to_string();
        let (repos, kind) = (form.picked.clone(), form.kind);
        form.busy = true;
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            let dir = projects::create_task(&name, &repos, kind)?;
            let path = dir.to_string_lossy().into_owned();
            let workspace = paseo::create_workspace(&name, &path).inspect_err(|_| projects::remove_task(&name, &repos, kind))?;
            let agent = if message.is_empty() { Ok(None) } else {
                paseo::create_agent(&workspace, &path, &message).map(Some).map_err(|e| (e, message))
            };
            Ok::<_, String>((workspace, agent))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                let pane = this.layout.all().into_iter().find(|p| p.2 == Content::NewTask).map(|p| p.1);
                match (result, pane) {
                    (Ok((workspace, agent)), Some(pane)) => {
                        this.layout.focus(pane);
                        this.layout.set_workspace(&workspace);
                        match agent {
                            Ok(agent) => {
                                this.layout.set(pane, agent.map(Content::Chat).unwrap_or(Content::Empty));
                                this.sync(window, cx);
                            }
                            Err((e, message)) => {
                                this.error = Some(format!("agent: {e}"));
                                this.layout.set(pane, Content::Empty);
                                this.add_agent(workspace, message, window, cx);
                            }
                        }
                    }
                    (Ok(_), None) => {}
                    (Err(e), _) => {
                        this.error = Some(e);
                        if let Some(form) = &mut this.new_task { form.busy = false }
                        cx.notify();
                    }
                }
            }).ok();
        }).detach();
    }

    /// The Bots plugin's bots: each bot's latest agent that is not archived.
    fn bots(&self) -> Vec<&Agent> {
        let mut bots: Vec<&Agent> = vec![];
        for a in self.agents.iter().filter(|a| a.archived_at.is_none()) {
            let Some(bot) = a.bot() else { continue };
            match bots.iter_mut().find(|b| b.bot() == Some(bot)) {
                Some(b) => if a.updated_at > b.updated_at { *b = a },
                None => bots.push(a),
            }
        }
        bots.sort_by_key(|a| a.title.clone().unwrap_or_default().to_lowercase());
        bots
    }

    /// Agents waiting on the owner and agents working, for the status bar: those the sidebar
    /// lists (the bots, and the agents of the listed workspaces).
    pub fn counts(&self) -> (usize, usize) {
        let bots: Vec<&str> = self.bots().iter().map(|a| a.id.as_str()).collect();
        let listed = |a: &&Agent| a.archived_at.is_none()
            && (bots.contains(&a.id.as_str()) || a.workspace_id.as_deref().is_some_and(|w| self.workspace(w).is_some()));
        self.agents.iter().filter(listed).fold((0, 0), |(w, r), a| match word(a) {
            "blocked" => (w + 1, r),
            "working" => (w, r + 1),
            _ => (w, r),
        })
    }

    /// Runs a blocking daemon call off the UI thread and shows its error, if any.
    fn run_bg(&mut self, f: impl FnOnce() -> Result<(), String> + Send + 'static, cx: &mut Context<Self>) {
        let task = cx.background_executor().spawn(async move { f() });
        cx.spawn(async move |this, cx| {
            if let Err(e) = task.await {
                this.update(cx, |this, cx| { this.error = Some(e); cx.notify() }).ok();
            }
        }).detach();
    }
}

/// An agent's state as a status word (see `theme::status`).
fn word(a: &Agent) -> &'static str {
    match a.status.as_str() {
        _ if a.waiting() => "blocked",
        "running" | "initializing" => "working",
        "error" => "error",
        "idle" => "done",
        _ => "idle",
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
                        .when(self.details_agent().is_some(), |d| d.child(self.details(cx))))))
            .child(self.status_bar(cx))
    }
}

impl Paddock {
    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let chat = self.selected().unwrap_or_default();
        let shown = match self.layout.focused().1 { Content::Terminal { id, .. } => Some(id), _ => None };
        let mut list = div().id("sidebar").flex_1().min_h_0().overflow_y_scroll().flex().flex_col().pb_2();
        let bots = self.bots();
        if !bots.is_empty() { list = list.child(section("Bots")) }
        for a in bots {
            let (workspace, content) = (a.workspace_id.clone(), Content::Chat(a.id.clone()));
            let sub = if a.waiting() { "waiting on me".to_string() } else { format!("bot · {}", a.status) };
            list = list.child(row(SharedString::from(format!("bot-{}", a.id)), chat == a.id, word(a), a.waiting(),
                a.title.as_deref().unwrap_or("bot"), &sub,
                cx.listener(move |this, _, window, cx| this.open(workspace.as_deref(), content.clone(), window, cx))));
        }
        list = list.child(section("Workspaces"));
        let tab = self.layout.tab().workspace.clone();
        for w in &self.workspaces {
            let (id, for_agent, for_terminal) = (w.id.clone(), w.id.clone(), w.id.clone());
            list = list.child(div().mx_1().mt_2().flex().items_center()
                .child(div().id(SharedString::from(format!("workspace-{}", w.id))).flex_1().min_w_0().px_2().py(px(3.))
                    .rounded(px(3.)).cursor_pointer().truncate().text_xs().font_weight(FontWeight::SEMIBOLD)
                    .text_color(if tab == w.id { theme::ink() } else { theme::muted() })
                    .hover(|s| s.bg(theme::surface()))
                    .child(w.name.clone().unwrap_or_else(|| w.id.clone()))
                    .on_click(cx.listener(move |this, _, window, cx| this.open_workspace(&id, window, cx))))
                .child(link(SharedString::from(format!("add-agent-{}", w.id)), "+ agent",
                    cx.listener(move |this, _, window, cx| this.add_agent(for_agent.clone(), String::new(), window, cx))))
                .child(link(SharedString::from(format!("add-terminal-{}", w.id)), "+ terminal",
                    cx.listener(move |this, _, window, cx| this.add_terminal(for_terminal.clone(), window, cx)))));
            for a in self.agents.iter().filter(|a| a.workspace_id.as_deref() == Some(w.id.as_str()) && a.archived_at.is_none()) {
                let (workspace, content) = (w.id.clone(), Content::Chat(a.id.clone()));
                let sub = if a.waiting() { "waiting on me".to_string() } else { format!("agent · {}", a.status) };
                list = list.child(row(SharedString::from(format!("agent-{}", a.id)), chat == a.id, word(a), a.waiting(),
                    a.title.as_deref().unwrap_or("untitled agent"), &sub,
                    cx.listener(move |this, _, window, cx| this.open(Some(&workspace), content.clone(), window, cx))));
            }
            for t in self.terminals.get(&w.id).into_iter().flatten() {
                let (workspace, content) = (w.id.clone(), Content::Terminal { id: t.id.clone(), owned: false });
                list = list.child(row(SharedString::from(format!("term-{}", t.id)), shown.as_deref() == Some(t.id.as_str()),
                    "idle", false, t.title.as_deref().unwrap_or(&t.name), &format!("terminal · {}", t.name),
                    cx.listener(move |this, _, window, cx| this.open(Some(&workspace), content.clone(), window, cx))));
            }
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
                        .child(pill("new-task", "New task", theme::surface(), {
                            let e = cx.entity().downgrade();
                            move |window, cx| { e.update(cx, |this, cx| this.new_task(window, cx)).ok(); }
                        }))))
                .child(list))
    }

    fn tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut bar = div().h(px(40.)).flex_none().px_2().pt_2().flex().items_center().gap_2();
        for (i, tab) in self.layout.tabs.iter().enumerate() {
            let mut panes = Vec::new();
            tab.root.panes(&mut panes);
            let focused = panes.iter().find(|p| p.0 == tab.focus).map(|p| p.1.clone()).unwrap_or(Content::Empty);
            let name = match self.workspace(&tab.workspace).and_then(|w| w.name.clone()) {
                Some(name) => name,
                None => self.title(&focused, cx),
            };
            let on = i == self.layout.active;
            bar = bar.child(div().id(("tab", i)).h(px(28.)).px_3().flex().items_center().gap_2().rounded(px(3.))
                .cursor_pointer().max_w(px(320.)).border_1()
                .when(on, |d| d.bg(theme::background()).border_color(theme::border()))
                .when(!on, |d| d.border_color(theme::canvas()).hover(|s| s.bg(theme::surface())))
                .on_click(cx.listener(move |this, _, window, cx| { this.layout.goto_tab(i); this.sync(window, cx) }))
                .child(div().text_xs().text_color(theme::dim()).child((i + 1).to_string()))
                .child(div().truncate().text_sm().font_weight(FontWeight::MEDIUM)
                    .text_color(if on { theme::ink() } else { theme::muted() })
                    .child(name)));
        }
        let mode = if self.resizing { Some("RESIZE  h/j/k/l, Esc") } else if self.prefix { Some("ctrl+b") } else { None };
        bar.when_some(mode, |d, m| d.child(div().px_2().rounded_sm().bg(theme::amber()).text_xs()
                .text_color(theme::background()).font_weight(FontWeight::SEMIBOLD).child(m)))
            .when_some(self.error.clone(), |d, e| d.child(div().id("error").flex_1().min_w_0().truncate()
                .text_sm().text_color(theme::red()).cursor_pointer().child(e)
                .on_click(cx.listener(|this, _, _, cx| { this.error = None; cx.notify() }))))
    }

    /// A pane's name: the chat's title, or the terminal's title or name.
    fn title(&self, content: &Content, cx: &App) -> String {
        match content {
            Content::Chat(id) => self.agent(id).and_then(|a| a.title.clone()).unwrap_or_default(),
            Content::Terminal { id, .. } => {
                let title = self.terms.get(id).map(|t| t.read(cx).title.clone()).unwrap_or_default();
                if !title.is_empty() { return title }
                self.terminal(id).map(|(_, t)| t.name.clone()).unwrap_or_else(|| id.clone())
            }
            Content::NewTask => "New task".into(),
            Content::NewAgent => "New agent".into(),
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

    fn pane(&self, id: u64, content: &Content, focused: bool, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = match content {
            Content::Chat(agent) => self.agent(agent).map(|a| store::tilde(Path::new(&a.cwd))),
            Content::Terminal { id: t, .. } => {
                let ended = self.terms.get(t).is_some_and(|v| v.read(cx).closed);
                let cwd = self.terminal(t).and_then(|(_, info)| info.cwd.clone()).map(|c| store::tilde(Path::new(&c)));
                Some(format!("{}  ·  {}{}", self.title(content, cx), cwd.unwrap_or_default(),
                    if ended { "  ·  ended (ctrl+b x closes)" } else { "" }))
            }
            Content::NewTask | Content::NewAgent | Content::Empty => None,
        };
        let body: AnyElement = match content {
            Content::Chat(agent) => match self.chats.get(agent) {
                Some(chat) => chat.clone().into_any_element(),
                None => div().into_any_element(),
            },
            Content::Terminal { id: t, .. } => match self.terms.get(t) {
                Some(v) => div().size_full().p_1().child(v.clone()).into_any_element(),
                None => div().into_any_element(),
            },
            Content::NewTask => self.new_task_form(cx).into_any_element(),
            Content::NewAgent => self.new_agent_form(cx).into_any_element(),
            Content::Empty => div().size_full().flex().flex_col().gap_1().items_center().justify_center()
                .text_sm().text_color(theme::dim())
                .child("Pick a task, chat or terminal in the sidebar, or start a New task")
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

    fn new_task_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(form) = &self.new_task else { return div() };
        let filter = form.filter.read(cx).value().to_lowercase();
        let mut list = div().id("repos").h(px(200.)).overflow_y_scroll().flex().flex_col()
            .rounded_sm().border_1().border_color(theme::border());
        for p in form.repos.iter().filter(|p| projects::name(p).to_lowercase().contains(&filter)) {
            let on = form.picked.contains(p);
            let path = p.clone();
            list = list.child(div().id(SharedString::from(p.to_string_lossy().to_string())).px_3().py_1().text_sm()
                .flex().gap_2().cursor_pointer().when(on, |d| d.bg(theme::selected())).hover(|s| s.bg(theme::hover()))
                .child(div().w(px(12.)).text_color(theme::accent()).child(if on { "✓" } else { "" }))
                .child(projects::name(p))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(form) = &mut this.new_task {
                        match form.picked.iter().position(|x| *x == path) {
                            Some(i) => { form.picked.remove(i); }
                            None => form.picked.push(path.clone()),
                        }
                    }
                    cx.notify();
                })));
        }
        let mut kinds = div().flex().gap_2();
        for kind in projects::KINDS {
            let on = form.kind == kind;
            kinds = kinds.child(div().id(kind).px_3().py_1().rounded_sm().text_sm().cursor_pointer().border_1()
                .border_color(if on { theme::accent() } else { theme::border() })
                .bg(if on { theme::selected() } else { theme::canvas() })
                .child(kind)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(form) = &mut this.new_task { form.kind = kind }
                    cx.notify();
                })));
        }
        let slug = projects::slug(&form.name.read(cx).value());
        let picked = form.picked.iter().map(|p| projects::name(p)).collect::<Vec<_>>().join(", ");
        let summary = if slug.is_empty() { String::new() } else {
            format!("{}/{slug} in ~/.worktrees/{slug}/: {}", form.kind, if picked.is_empty() { "no repos yet" } else { &picked })
        };
        div().size_full().p_4().flex().flex_col().gap_3().max_w(px(760.))
            .child(label("Task"))
            .child(Input::new(&form.name))
            .child(label("Repos"))
            .child(Input::new(&form.filter))
            .child(list)
            .child(label("Branch type"))
            .child(kinds)
            .child(div().text_xs().text_color(theme::dim()).child(summary))
            .child(label("First message"))
            .child(Textarea::new(&form.message))
            .child(div().flex().gap_3().items_center()
                .child(pill("create-task", "Create task", theme::accent(), {
                    let e = cx.entity().downgrade();
                    move |window, cx| { e.update(cx, |this, cx| this.start_task(window, cx)).ok(); }
                }))
                .when(form.busy, |d| d.child(div().text_sm().text_color(theme::dim()).child("Creating…"))))
    }

    fn new_agent_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(form) = &self.new_agent else { return div() };
        let name = self.workspace(&form.workspace).and_then(|w| w.name.clone()).unwrap_or_default();
        div().size_full().p_4().flex().flex_col().gap_3().max_w(px(760.))
            .child(label("New agent"))
            .child(div().text_xs().text_color(theme::dim()).child(name))
            .child(Textarea::new(&form.message))
            .child(div().flex().gap_3().items_center()
                .child(pill("start-agent", "Start agent", theme::accent(), {
                    let e = cx.entity().downgrade();
                    move |window, cx| { e.update(cx, |this, cx| this.start_agent(window, cx)).ok(); }
                }))
                .when(form.busy, |d| d.child(div().text_sm().text_color(theme::dim()).child("Starting…"))))
    }

    fn details(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let card = div().w(px(340.)).flex_none().flex().flex_col().gap_2();
        let Some(id) = self.details_agent() else { return card };
        let mut facts = div().p_3().flex().flex_col().gap_2().rounded(px(4.)).bg(theme::background())
            .border_1().border_color(theme::border())
            .child(label("Agent"));
        if let Some(a) = self.agent(&id) {
            let w = a.workspace_id.as_deref().and_then(|w| self.workspaces.iter().find(|x| x.id == w));
            facts = facts.child(fact("Title", a.title.clone().unwrap_or_default()))
                .child(fact("Workspace", w.and_then(|w| w.name.clone()).unwrap_or_default()))
                .child(fact("Folder", store::tilde(Path::new(&a.cwd))))
                .child(div().flex().gap_2().items_center().text_sm()
                    .child(div().size(px(7.)).rounded_full().bg(theme::status(word(a))))
                    .child(div().text_color(theme::muted()).child(if a.waiting() { "waiting on me".into() } else { a.status.clone() })));
        }
        if let Some((used, window)) = self.chats.get(&id).and_then(|c| c.read(cx).context()) {
            facts = facts.child(fact("Context", format!("{}k of {}k ({:.0}%)", used / 1000, window / 1000,
                used as f64 * 100.0 / window as f64)));
        }
        card.child(facts)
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

/// A small action beside a sidebar heading.
fn link(id: impl Into<ElementId>, text: &'static str, on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> impl IntoElement {
    div().id(id).flex_none().px_1().rounded(px(3.)).cursor_pointer().text_xs().text_color(theme::dim())
        .hover(|s| s.bg(theme::surface()).text_color(theme::accent()))
        .on_click(on_click)
        .child(text)
}

/// A sidebar row: status dot, title, and a dim second line (amber while it waits on the owner).
fn row(id: impl Into<ElementId>, on: bool, word: &str, waiting: bool, title: &str, sub: &str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> impl IntoElement {
    let dot = if word == "idle" {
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
            .child(div().truncate().text_xs().text_color(if waiting { theme::amber() } else { theme::dim() })
                .child(sub.to_string())))
}
