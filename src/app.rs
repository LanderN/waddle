//! The window: Herdr's "pro" layout, its main area a multiplexer of chat and terminal panes.
//!
//! ┌ sidebar ─────┐┌ pane ──────┐┌ pane ──────┐
//! │ actions      ││ chat       ││ terminal   │
//! │ bots         ││            ││            │
//! │ tasks: MRs,  ││            ││            │
//! │ chats and    ││            ││            │
//! │ terminals    ││            ││            │
//! │ ⚙            ││            ││            │
//! └──────────────┘└────────────┘└────────────┘
//! status bar ─────────────────────────────────
//!
//! The main area shows the active tab, the one view of a task (ADR-0002); the sidebar highlights
//! its task, and `ctrl+b` `n`/`p`/`1`–`9` switch tabs. A task is its folder (`Session::task`, the
//! tab's `task`); an hc terminal belongs to the task whose folder holds its working directory. A
//! task on another machine is keyed `<machine>:<folder>` (see `machine`).
//!
//! The sessions come from `store`, their live state from hc terminals (`hc`), refreshed on
//! `hc events`. The panes are `layout`; keys follow Herdr's defaults behind the ctrl+b prefix.
//! Every action is in `actions`, reachable from the keys, the menus and the command palette.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::actions::{self, Act};
use crate::agent::Agent;
use crate::chat_view::ChatView;
use crate::forge::RepoStatus;
use crate::hc::{self, Terminal};
use crate::layout::{self, Content, Dir, Layout};
use crate::terminal_view::{Ended, TerminalView};
use crate::status_bar::Probes;
use crate::store::{self, Session};
use crate::{bots, forge, machine, theme};

mod commands;
mod names;
mod new_task;
mod panes;
mod sidebar;

pub use commands::Target;

pub struct Paddock {
    sessions: Vec<Session>,
    /// Each session's terminal, by session id.
    terminals: HashMap<String, Terminal>,
    /// Live terminals that are not sessions: shells and other programs.
    others: Vec<Terminal>,
    /// hc's finished terminals, for the exit codes of agents' splits.
    finished: Vec<Terminal>,
    /// Set when hc or a terminal pane has news; the refresh loop then lists hc's terminals.
    dirty: Arc<AtomicBool>,
    /// Sessions whose bridge was just started and has no live terminal in `terminals` yet.
    starting: HashMap<String, Instant>,
    /// hc has listed its terminals at least once. Until then `terminals` says nothing about which
    /// are live, and starting a bridge could clash with its live terminal's name.
    listed: bool,
    /// Each session's status at the last listing, to notify on its changes (see `notify`).
    last: HashMap<String, theme::Status>,
    /// Sessions whose notification the owner clicked.
    clicked: async_channel::Sender<String>,
    layout: Layout,
    chats: HashMap<String, Entity<ChatView>>,
    /// Subagent views, by session and Agent call id.
    agents: HashMap<(String, String), Entity<ChatView>>,
    terms: HashMap<String, Entity<TerminalView>>,
    new_task: Option<new_task::NewTask>,
    /// The command palette or theme picker, while open.
    picker: Option<commands::Picker>,
    /// Each task's repos and their merge requests, by task folder.
    reviews: HashMap<PathBuf, Vec<RepoStatus>>,
    /// Tasks whose merge requests are looked up because their repos changed.
    looking: HashSet<PathBuf>,
    /// Each connected machine's tasks (see `machine::Listing`), or why they could not be listed.
    listings: HashMap<String, Result<machine::Listing, String>>,
    /// The folders under `~/.paddock/tasks`, here and on the connected machines: each is a task.
    folders: Vec<PathBuf>,
    /// The main checkouts the task folders link to (see `projects::links`).
    links: Vec<(PathBuf, PathBuf)>,
    /// A task waiting for the owner to confirm its removal.
    removing: Option<PathBuf>,
    /// A bot waiting for the owner to confirm its removal.
    removing_bot: Option<String>,
    /// A border drag moved the layout, which is saved when the mouse comes up.
    dragged: bool,
    /// Tasks being made, shown in the sidebar.
    pending: Vec<new_task::Pending>,
    next_pending: u64,
    /// ctrl+b was pressed: the next key is Paddock's.
    prefix: bool,
    /// Resize mode: h/j/k/l move the focused pane's borders until Esc.
    resizing: bool,
    /// The pane that fills its tab, while it is the tab's focused pane; not saved.
    zoomed: Option<u64>,
    /// Whether the sidebar shows beside the panes in a window with room for both (see
    /// `theme::MAIN_MIN`); kept as `sidebar` in `settings.json`.
    sidebar: bool,
    /// In a window without that room: the sidebar shows over the panes; not saved.
    sidebar_over: bool,
    /// The tasks whose "Archived (n)" row is open in the sidebar; not saved.
    show_archived: HashSet<PathBuf>,
    /// A close waiting for the owner to confirm stopping a working chat (see `close`).
    closing: Option<Closing>,
    /// The image shown large over the window (see `show_image`); not saved.
    image: Option<Arc<Image>>,
    /// Where a dragged pane would land: the pane under the mouse and the zone.
    drop_at: Option<(u64, layout::Drop)>,
    /// The folder each split's new pane was split from, for what its chooser starts (see
    /// `choose`); not saved.
    split_from: HashMap<u64, PathBuf>,
    /// Each pane's width in rems (see `theme::width_probe`).
    widths: std::cell::RefCell<HashMap<u64, std::rc::Rc<std::cell::Cell<f32>>>>,
    focus: FocusHandle,
    /// The New bot popover's name field, chosen agent, whether it is open, and why the last name failed.
    bot_name: Entity<InputState>,
    bot_agent: Agent,
    bot_open: bool,
    bot_error: Option<String>,
    pub probes: Probes,
    error: Option<String>,
    _tasks: Vec<Task<()>>,
    /// Saves the window's place once a move or resize rests.
    placing: Task<()>,
    _subs: Vec<Subscription>,
}

impl Paddock {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let dirty = Arc::new(AtomicBool::new(true));
        let flag = dirty.clone();
        let news = dirty.clone();
        // Agents' `paddock split`s: over the socket here, through an hc document on another machine.
        let (splits, rx) = async_channel::unbounded();
        let relayed = splits.clone();
        hc::watch(move |event| {
            flag.store(true, Ordering::Relaxed);
            if let Some(m) = crate::control::relayed(event) {
                for split in crate::control::take(&m).unwrap_or_default() { relayed.send_blocking(split).ok(); }
            }
            true
        });
        // Refresh on hc events, and every 10 s in case one was missed.
        let refresh = cx.spawn_in(window, async move |this, cx| {
            let mut ticks = 0;
            loop {
                ticks += 1;
                if dirty.swap(false, Ordering::Relaxed) || ticks % 40 == 0 {
                    let list = cx.background_executor().spawn(async { hc::list() }).await;
                    let ok = this.update_in(cx, |this, window, cx| {
                        this.load_folders();
                        this.review_new_repos(cx);
                        match list {
                            Ok(list) => {
                                let active = window.is_window_active();
                                this.set_terminals(list, active);
                                this.name_chats(cx);
                                this.notify_changes(active);
                                this.settle_panes(window, cx)
                            }
                            Err(e) => this.error = Some(format!("hc: {e}")),
                        }
                        cx.notify();
                    });
                    if ok.is_err() { break }
                }
                cx.background_executor().timer(Duration::from_millis(250)).await;
            }
        });
        let bot_name = cx.new(|cx| InputState::new(window, cx).placeholder("Bot name"));
        let sub = cx.subscribe_in(&bot_name, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev { this.create_bot(window, cx) }
        });
        let theme_error = theme::install(cx);
        let (clicked, clicks) = async_channel::unbounded::<String>();
        let mut app = Paddock {
            sessions: store::load(), terminals: HashMap::new(), others: vec![], starting: HashMap::new(), listed: false, last: HashMap::new(), clicked,
            layout: layout::load(), chats: HashMap::new(), agents: HashMap::new(), terms: HashMap::new(),
            new_task: None, picker: None, reviews: HashMap::new(), looking: HashSet::new(), listings: HashMap::new(), folders: vec![], links: vec![],
            removing: None, removing_bot: None, dragged: false, pending: vec![], next_pending: 0,
            prefix: false, resizing: false, zoomed: None,
            sidebar: store::settings()["sidebar"].as_bool().unwrap_or(true), sidebar_over: false, show_archived: HashSet::new(), closing: None, image: None, drop_at: None, split_from: HashMap::new(), widths: Default::default(), focus: cx.focus_handle(),
            bot_name, bot_agent: Agent::preferred(), bot_open: false, bot_error: None, probes: Probes::default(), error: theme_error, placing: Task::ready(()), finished: vec![], dirty: news, _tasks: vec![refresh], _subs: vec![sub],
        };
        app.load_folders();
        // Listed before the window takes input, so a message or a resume finds the terminals that
        // outlived the last window. `hc ls` takes a few milliseconds.
        match hc::list() {
            Ok(list) => app.set_terminals(list, window.is_window_active()),
            Err(e) => app.error = Some(format!("hc: {e}")),
        }
        app._tasks.extend(crate::status_bar::start(cx));
        app._subs.push(cx.observe_window_bounds(window, |this, window, cx| {
            this.placing = cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(500)).await;
                this.update_in(cx, |this, window, cx| {
                    if let Err(e) = crate::placement::save(window) { this.error = Some(format!("settings: {e}")); cx.notify() }
                }).ok();
            });
        }));
        app._subs.push(cx.observe_window_activation(window, |this, window, cx| {
            this.mark_seen(window.is_window_active());
            cx.notify();
        }));
        if let Err(e) = crate::control::listen(splits) { app.error = Some(e) }
        app._tasks.push(cx.spawn_in(window, async move |this, cx| {
            while let Ok(split) = rx.recv().await {
                if this.update_in(cx, |this, window, cx| this.place_split(split, window, cx)).is_err() { break }
            }
        }));
        app._tasks.push(cx.spawn_in(window, async move |this, cx| {
            while let Ok(id) = clicks.recv().await {
                let shown = this.update_in(cx, |this, window, cx| {
                    window.activate_window();
                    if this.session(&id).is_some() { this.select(&id, window, cx) }
                });
                if shown.is_err() { break }
            }
        }));
        // Merge requests: at start, then every 2 minutes (and for a task once it is made).
        app._tasks.push(cx.spawn(async move |this, cx| loop {
            let Ok(tasks) = this.update(cx, |this, _| this.tasks()) else { break };
            let Ok(refresh) = this.update(cx, |this, cx| this.refresh_reviews(tasks, cx)) else { break };
            refresh.await;
            cx.background_executor().timer(Duration::from_secs(120)).await;
        }));
        // The connected machines' tasks: at start, then every 10 s.
        app._tasks.push(cx.spawn(async move |this, cx| loop {
            let listings = cx.background_executor().spawn(async {
                hc::machines().unwrap_or_default().into_iter().map(|m| { let l = machine::listing(&m); (m, l) }).collect()
            }).await;
            if this.update(cx, |this, cx| this.set_listings(listings, cx)).is_err() { break }
            cx.background_executor().timer(Duration::from_secs(10)).await;
        }));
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

    /// An overlay (New task, the palette or theme picker, a confirmation) holds the keyboard.
    fn overlay(&self) -> bool {
        self.new_task.is_some() || self.picker.is_some() || self.removing.is_some() || self.removing_bot.is_some()
    }

    /// After the layout changed: makes the views its panes show (and drops the rest), forgets
    /// chats closed before their first message, focuses the focused pane unless an overlay is
    /// open, marks its finished turn read, closes the sidebar shown over the panes, and saves the
    /// layout.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panes = self.layout.all();
        let weak = cx.entity().downgrade();
        for (_, _, content) in &panes {
            match content {
                Content::Chat(id) if !self.chats.contains_key(id) => {
                    let (id, weak) = (id.clone(), weak.clone());
                    let transcript = self.transcript_of(&id);
                    self.chats.insert(id.clone(), cx.new(|cx| ChatView::new(id, None, transcript, weak, window, cx)));
                }
                Content::Subagent { session, tool } if !self.agents.contains_key(&(session.clone(), tool.clone())) => {
                    let (key, weak) = ((session.clone(), tool.clone()), weak.clone());
                    let transcript = self.transcript_of(session);
                    let view = cx.new(|cx| ChatView::new(session.clone(), Some(tool.clone()), transcript, weak, window, cx));
                    self.agents.insert(key, view);
                }
                Content::Terminal { address, .. } if !self.terms.contains_key(address) => {
                    let view = cx.new(|cx| TerminalView::new(address.clone(), cx));
                    let dirty = self.dirty.clone();
                    cx.subscribe(&view, move |_, _, _: &Ended, _| dirty.store(true, Ordering::Relaxed)).detach();
                    self.terms.insert(address.clone(), view);
                }
                _ => {}
            }
        }
        self.chats.retain(|id, _| panes.iter().any(|p| p.2 == Content::Chat(id.clone())));
        self.agents.retain(|(session, tool), _| panes.iter()
            .any(|p| matches!(&p.2, Content::Subagent { session: s, tool: t } if s == session && t == tool)));
        self.terms.retain(|a, _| panes.iter().any(|p| matches!(&p.2, Content::Terminal { address, .. } if address == a)));
        self.split_from.retain(|pane, _| panes.iter().any(|p| p.1 == *pane && p.2 == Content::Empty));
        let before = self.sessions.len();
        let chats = &self.chats;
        self.sessions.retain(|s| !s.title.is_empty() || chats.contains_key(&s.id));
        if self.sessions.len() != before { store::save(&self.sessions) }
        if !self.overlay() { self.focus_pane(window, cx) }
        self.sidebar_over = false;
        self.mark_seen(window.is_window_active());
        layout::save(&self.layout);
        cx.notify();
    }

    /// Gives the keyboard to the focused pane.
    fn focus_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.layout.focused().1 {
            Content::Chat(id) => if let Some(chat) = self.chats.get(&id).cloned() {
                chat.update(cx, |c, cx| c.focus(window, cx))
            },
            Content::Terminal { address, .. } => if let Some(t) = self.terms.get(&address) {
                let handle = t.read(cx).focus.clone();
                window.focus(&handle, cx)
            },
            // A subagent's view takes no keys of its own.
            Content::Subagent { .. } | Content::Empty => window.focus(&self.focus, cx),
        }
    }

    /// Shows `content`: focuses a pane that already shows it, else places it in `task`'s tab (the
    /// active tab without one; see `Layout::place`).
    fn open(&mut self, task: Option<&Path>, content: Content, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pane) = self.layout.showing(&content) {
            self.layout.focus(pane);
        } else {
            if let Some(task) = task { self.layout.show_task(task) }
            self.layout.place(content);
        }
        self.sync(window, cx);
    }

    /// A pane in the task's tab for something new (see `Layout::place`).
    fn fresh_pane(&mut self, task: &Path, content: Content) -> u64 {
        self.layout.show_task(task);
        self.layout.place(content)
    }

    /// The folder of the focused pane's chat or terminal.
    fn focused_folder(&self) -> Option<PathBuf> {
        match self.layout.focused().1 {
            Content::Chat(id) | Content::Subagent { session: id, .. } => self.session(&id).map(|s| s.cwd.clone()),
            Content::Terminal { address, .. } => self.others.iter().chain(self.terminals.values())
                .find(|t| t.address == address).map(|t| t.cwd.clone()),
            Content::Empty => None,
        }
    }

    /// Where something new in the task runs: the focused pane's folder when the task's tab is
    /// shown and that folder is in the task (one of its repos), else the task folder.
    fn cwd_in(&self, task: &Path) -> PathBuf {
        self.focused_folder()
            .filter(|f| self.layout.tab().task.as_deref() == Some(task) && f.starts_with(task))
            .unwrap_or_else(|| task.to_path_buf())
    }

    /// Splits the focused pane with an empty one, which takes the focus and shows the chooser
    /// (see `choose`).
    fn split(&mut self, dir: Dir, window: &mut Window, cx: &mut Context<Self>) {
        let from = self.focused_folder().or(self.layout.tab().task.clone()).unwrap_or_else(store::home);
        let pane = self.layout.split(dir, Content::Empty);
        self.split_from.insert(pane, from);
        self.sync(window, cx);
    }

    /// Fills an empty pane of the active tab from its chooser with a new chat (`Some(agent)`) or
    /// a shell (`None`), in the folder the pane was split from, else the tab's task folder, else
    /// `~`. The chat belongs to the tab's task.
    fn choose(&mut self, pane: u64, agent: Option<Agent>, window: &mut Window, cx: &mut Context<Self>) {
        let task = self.layout.tab().task.clone();
        let cwd = self.split_from.remove(&pane).or(task.clone()).unwrap_or_else(store::home);
        let Some(agent) = agent else { return self.start_shell(pane, cwd, window, cx) };
        Agent::set_preferred(agent).ok();
        let id = self.new_chat(cwd, task, agent);
        self.layout.set(pane, Content::Chat(id));
        self.layout.focus(pane);
        self.sync(window, cx);
    }

    /// A new tab of its own, with no task, holding a shell in `~`.
    fn shell_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.layout.new_tab();
        let pane = self.layout.tab().focus;
        self.sync(window, cx);
        self.start_shell(pane, store::home(), window, cx);
    }

    /// A shell in the task, in its tab.
    fn add_terminal(&mut self, task: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.cwd_in(&task);
        let pane = self.fresh_pane(&task, Content::Empty);
        self.sync(window, cx);
        self.start_shell(pane, cwd, window, cx);
    }

    /// Brings up the task's tab as it was. A task without one gets a tab with its most recently
    /// active chat, or with a new chat when it has none.
    fn open_task(&mut self, task: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.layout.task_focus(&task).is_some() {
            self.layout.show_task(&task);
            return self.sync(window, cx);
        }
        let latest = self.sessions.iter().filter(|s| !s.archived && s.bot.is_none() && s.folder() == task)
            .max_by_key(|s| activity(s)).map(|s| s.id.clone());
        match latest {
            Some(id) => self.open(Some(&task), Content::Chat(id), window, cx),
            None => { self.add_agent(task, None, window, cx); }
        }
    }

    /// A new chat with an empty composer; its bridge starts with the first message (see `send`).
    /// Returns its session id.
    fn new_chat(&mut self, cwd: PathBuf, task: Option<PathBuf>, agent: Agent) -> String {
        let session = Session {
            id: crate::bridge::new_uuid(), title: String::new(), cwd, task, bot: None, agent, created_ms: store::now_ms(), ..Default::default()
        };
        let id = session.id.clone();
        self.sessions.push(session);
        store::save(&self.sessions);
        id
    }

    /// A new chat in the task, in its tab (see `new_chat`). `None` uses the last-picked agent;
    /// `Some(agent)` uses and remembers that agent.
    fn add_agent(&mut self, task: PathBuf, agent: Option<Agent>, window: &mut Window, cx: &mut Context<Self>) -> String {
        let agent = match agent {
            Some(a) => { Agent::set_preferred(a).ok(); a }
            None => Agent::preferred(),
        };
        let id = self.new_chat(self.cwd_in(&task), Some(task.clone()), agent);
        self.fresh_pane(&task, Content::Chat(id.clone()));
        self.sync(window, cx);
        id
    }

    /// Shows an agent's split right of or under the calling chat's pane (see `Layout::split_beside`), without moving the
    /// focus. When no pane shows that chat, its task's tab comes up and the split goes beside its
    /// focused pane; from a shell that is no chat's, beside the focused pane.
    fn place_split(&mut self, split: crate::control::Split, window: &mut Window, cx: &mut Context<Self>) {
        let session = split.session.as_deref().and_then(|id| self.session(id)).cloned();
        let shown = session.as_ref()
            .and_then(|s| self.layout.all().into_iter().find(|p| p.2 == Content::Chat(s.id.clone())).map(|p| p.1));
        let pane = match (shown, &session) {
            (Some(pane), _) => pane,
            (None, Some(s)) => { self.layout.show_task(s.folder()); self.layout.tab().focus }
            (None, None) => self.layout.tab().focus,
        };
        let dir = if split.down { Dir::Down } else { Dir::Right };
        self.layout.split_beside(pane, dir, Content::Terminal { address: split.address, owned: true, split: true });
        self.sync(window, cx);
    }

    /// Shows a subagent's conversation right of its chat's pane (else of the focused pane; see
    /// `Layout::split_beside`) and
    /// focuses it; a pane already showing it gets the focus instead.
    pub fn open_subagent(&mut self, session: &str, tool: &str, window: &mut Window, cx: &mut Context<Self>) {
        let content = Content::Subagent { session: session.into(), tool: tool.into() };
        let pane = self.layout.showing(&content).unwrap_or_else(|| {
            let chat = self.layout.showing(&Content::Chat(session.into())).unwrap_or(self.layout.tab().focus);
            self.layout.split_beside(chat, Dir::Right, content)
        });
        self.layout.focus(pane);
        self.sync(window, cx);
    }

    /// Starts a shell at `cwd` and shows it in `pane`, which owns it.
    fn start_shell(&mut self, pane: u64, cwd: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let task = cx.background_executor().spawn(async move { hc::shell(&cwd) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(address) => {
                    this.layout.set(pane, Content::Terminal { address, owned: true, split: false });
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
            if let Content::Terminal { address, owned: true, .. } = content
                && !rest.iter().any(|p| !ids.contains(&p.1) && matches!(&p.2, Content::Terminal { address: a, .. } if a == address)) {
                    let address = address.clone();
                    self.run_bg(move || hc::kill(&address), cx);
                }
        }
    }

    /// Closes the focused pane, or with `Closing::Tab` the task's view: ends the shells the panes
    /// started and retires the chats they show (see `retire`). When a chat is mid-turn it asks
    /// first, once for all of them (see `closing_overlay`); `confirmed` is the answer.
    pub(super) fn close(&mut self, what: Closing, confirmed: bool, window: &mut Window, cx: &mut Context<Self>) {
        let panes = match what {
            Closing::Pane => vec![self.layout.focused()],
            Closing::Tab => { let mut p = Vec::new(); self.layout.tab().root.panes(&mut p); p }
        };
        let chats: Vec<String> = panes.iter().filter_map(|p| match &p.1 { Content::Chat(id) => Some(id.clone()), _ => None }).collect();
        if !confirmed && chats.iter().any(|id| self.word(id) == "working") {
            self.closing = Some(what);
            window.focus(&self.focus, cx);
            return cx.notify();
        }
        self.closing = None;
        self.end_owned(&panes, cx);
        for id in chats { self.retire(&id, cx) }
        match what {
            Closing::Pane => self.layout.close(),
            Closing::Tab => self.layout.close_tab(),
        }
        self.sync(window, cx);
    }

    /// The keys: `ctrl+shift+p` anywhere, else Herdr's ctrl+b, then a key (see `actions`). Resize
    /// mode takes h/j/k/l until any other key. An open modal or picker takes the rest.
    fn command_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        let m = k.modifiers;
        if k.key == "escape" && cx.has_active_drag() {
            // Cancels a pane drag (see `panes`).
            cx.stop_active_drag(window);
            self.drop_at = None;
        } else if self.sidebar_over && k.key == "escape" {
            self.sidebar_over = false;
        } else if self.bot_open && k.key == "escape" {
            self.adding_bot(false, window, cx);
        } else if self.image.is_some() {
            if k.key == "escape" { self.image = None; self.sync(window, cx) }
        } else if let Some(what) = self.closing {
            match k.key.as_str() {
                "escape" => { self.closing = None; self.sync(window, cx) }
                "enter" => self.close(what, true, window, cx),
                _ => {}
            }
        } else if let Some(task) = self.removing.clone() {
            match k.key.as_str() {
                "escape" => { self.removing = None; self.sync(window, cx) }
                "enter" => self.remove_task(task, window, cx),
                _ => {}
            }
        } else if let Some(name) = self.removing_bot.clone() {
            match k.key.as_str() {
                "escape" => { self.removing_bot = None; self.sync(window, cx) }
                "enter" => self.remove_bot(name, window, cx),
                _ => {}
            }
        } else if self.new_task.is_some() {
            return;
        } else if let Some(act @ (Act::Palette | Act::ZoomIn | Act::ZoomOut | Act::ZoomReset)) = actions::chord(&actions::stroke(k)) {
            self.run(act, Target::Focused, window, cx);
        } else if self.picker.is_some() {
            return;
        } else if self.resizing {
            match actions::after_prefix(&k.key, false) {
                Some(Act::FocusLeft) => self.layout.resize(Dir::Right, -0.05),
                Some(Act::FocusRight) => self.layout.resize(Dir::Right, 0.05),
                Some(Act::FocusUp) => self.layout.resize(Dir::Down, -0.05),
                Some(Act::FocusDown) => self.layout.resize(Dir::Down, 0.05),
                _ => self.resizing = false,
            }
            layout::save(&self.layout);
        } else if self.prefix {
            self.prefix = false;
            if let Some(act) = actions::after_prefix(&k.key, m.shift) {
                self.run(act, Target::Focused, window, cx);
            } else if !m.shift && k.key.len() == 1 && ("1"..="9").contains(&k.key.as_str()) {
                self.step_task(0, Some(k.key.parse::<usize>().unwrap() - 1), window, cx);
            }
        } else if m.control && !m.shift && !m.alt && k.key == "b" {
            self.prefix = true;
        } else if let (pane, Content::Empty) = self.layout.focused()
            && (k.key == "escape" || matches!(actions::chord(&actions::stroke(k)), Some(Act::ChooseChat | Act::ChooseAntigravity | Act::ChooseTerminal))) {
            // An empty pane's chooser takes its keys, and Esc closes the pane.
            match actions::chord(&actions::stroke(k)) {
                Some(Act::ChooseChat) => self.choose(pane, Some(Agent::Claude), window, cx),
                Some(Act::ChooseAntigravity) => self.choose(pane, Some(Agent::Antigravity), window, cx),
                Some(Act::ChooseTerminal) => self.choose(pane, None, window, cx),
                _ => self.close(Closing::Pane, false, window, cx),
            }
        } else {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    /// Looks up the merge requests of the tasks' repos off the UI thread, showing each task's as
    /// it arrives: a full round over every task takes minutes.
    fn refresh_reviews(&mut self, tasks: Vec<PathBuf>, cx: &mut Context<Self>) -> Task<()> {
        let (tx, rx) = async_channel::unbounded();
        let tasks: Vec<(PathBuf, Vec<String>)> = tasks.into_iter().map(|t| { let names = self.repo_names(&t).unwrap_or_default(); (t, names) }).collect();
        cx.background_executor().spawn(async move {
            for (t, names) in tasks {
                let repos = machine::reviews(&t, &names);
                if tx.send((t, repos)).await.is_err() { break }
            }
        }).detach();
        cx.spawn(async move |this, cx| {
            while let Ok((task, repos)) = rx.recv().await {
                let done = this.update(cx, |this, cx| {
                    this.looking.remove(&task);
                    this.reviews.insert(task, repos);
                    cx.notify()
                });
                if done.is_err() { break }
            }
        })
    }

    /// Looks up the merge requests of the tasks whose folder gained or lost a repo (the chat
    /// working on it makes them), rather than at the next round. Tasks no round has reached yet
    /// wait for it.
    fn review_new_repos(&mut self, cx: &mut Context<Self>) {
        let changed: Vec<PathBuf> = self.reviews.iter().filter(|(t, _)| !self.looking.contains(*t)).filter(|(t, known)| {
            self.repo_names(t).is_some_and(|names| names != known.iter().map(|r| r.repo.clone()).collect::<Vec<_>>())
        }).map(|(t, _)| t.clone()).collect();
        if changed.is_empty() { return }
        self.looking.extend(changed.iter().cloned());
        self.refresh_reviews(changed, cx).detach();
    }

    /// The names of a task's repos: from its folder here, from its machine's last listing there;
    /// none while that machine is not listed.
    fn repo_names(&self, task: &Path) -> Option<Vec<String>> {
        let Some(m) = machine::split(task).0 else {
            return Some(forge::repo_names(task));
        };
        let listing = self.listings.get(m)?.as_ref().ok()?;
        Some(listing.tasks.iter().find(|t| t.0 == task).map(|t| t.1.clone()).unwrap_or_default())
    }

    fn load_folders(&mut self) {
        self.folders = crate::projects::task_folders();
        self.links = crate::projects::links(&self.folders);
        for listing in self.listings.values().flatten() {
            self.folders.extend(listing.tasks.iter().map(|t| t.0.clone()));
            self.links.extend(listing.links.iter().cloned());
        }
    }

    /// Takes the machines' new listings and looks up the merge requests of the tasks new in them. A
    /// machine that failed shows why once, until the reason changes. A machine that just connected drops the splits its agents made while Paddock could
    /// not hear them, as the socket here does while Paddock is closed.
    fn set_listings(&mut self, listings: Vec<(String, Result<machine::Listing, String>)>, cx: &mut Context<Self>) {
        for (m, listing) in &listings {
            match (listing, self.listings.get(m)) {
                (Err(e), Some(Err(before))) if e == before => {}
                (Err(e), _) => self.error = Some(e.clone()),
                (Ok(_), None) => {
                    let m = m.clone();
                    self.run_bg(move || crate::control::take(&m).map(|_| ()), cx);
                }
                _ => {}
            }
        }
        self.listings = listings.into_iter().collect();
        self.load_folders();
        // Their merge requests at once rather than at the next round.
        let fresh: Vec<PathBuf> = self.listings.values().flatten().flat_map(|l| l.tasks.iter().map(|t| t.0.clone()))
            .filter(|t| !self.reviews.contains_key(t) && !self.looking.contains(t)).collect();
        if !fresh.is_empty() {
            self.looking.extend(fresh.iter().cloned());
            self.refresh_reviews(fresh, cx).detach();
        }
        cx.notify();
    }

    /// The state folder of the machine a session runs on (see `store::session_file`), or why that
    /// machine is not listed.
    fn state_of(&self, s: &Session) -> Result<PathBuf, String> {
        match s.machine() {
            None => Ok(store::state_dir()),
            Some(m) => match self.listings.get(m) {
                Some(listing) => listing.as_ref().map(|l| l.state.clone()).map_err(Clone::clone),
                None => Err(format!("{m} is not connected")),
            },
        }
    }

    /// Where a session's bridge writes its transcript, on its machine.
    pub fn transcript_of(&self, id: &str) -> Option<PathBuf> {
        let s = self.session(id)?;
        Some(store::session_file(&self.state_of(s).ok()?, id, "jsonl"))
    }

    /// Whether the session has a transcript to resume from. On another machine the bridge finds
    /// out itself (see `bridge::run`).
    fn has_transcript(&self, s: &Session) -> bool {
        s.machine().is_some() || store::transcript_path(&s.id).exists()
    }

    /// Matches hc's terminals to sessions by name; a live terminal wins over a finished one. A cwd
    /// in a linked main checkout becomes the same place through the link, so the terminal belongs
    /// to the task that holds the checkout.
    fn set_terminals(&mut self, mut list: Vec<Terminal>, active: bool) {
        for t in &mut list { t.cwd = crate::projects::through_links(&t.cwd, &self.links) }
        self.terminals.clear();
        self.listed = true;
        let names: Vec<(Option<&str>, String)> = self.sessions.iter().map(|s| (s.machine(), hc::terminal_name(s))).collect();
        let is = |t: &Terminal, (m, name): &(Option<&str>, String)| t.machine() == *m && t.name.as_deref() == Some(name.as_str());
        for (s, name) in self.sessions.iter().zip(&names) {
            let named: Vec<&Terminal> = list.iter().filter(|t| is(t, name)).collect();
            if let Some(t) = named.iter().find(|t| t.live()).or(named.first()) {
                self.terminals.insert(s.id.clone(), (*t).clone());
            }
        }
        self.finished = list.iter().filter(|t| !t.live()).cloned().collect();
        let others = list.into_iter().filter(|t| t.live() && !names.iter().any(|n| is(t, n))).collect();
        self.others = others;
        let others = &self.others;
        self.layout.seen.retain(|a, _| others.iter().any(|t| t.address == *a));
        let terminals = &self.terminals;
        self.starting.retain(|id, at| !terminals.get(id).is_some_and(|t| t.live()) && at.elapsed().as_secs() < 30);
        // A turn that ends while its chat is open is read at once.
        self.mark_seen(active);
    }

    /// Notifies on each listed session's status change while the owner is not looking at it (see
    /// `notify::event`). A session's first listing only records its status.
    fn notify_changes(&mut self, active: bool) {
        let on = crate::notify::enabled();
        let selected = self.selected();
        for s in self.sessions.iter().filter(|s| !s.archived) {
            let new = theme::Status::of(self.word(&s.id));
            let Some(old) = self.last.insert(s.id.clone(), new) else { continue };
            let looking = active && selected.as_deref() == Some(s.id.as_str());
            if let Some(body) = crate::notify::event(old, new, looking).filter(|_| on) {
                let (clicked, id) = (self.clicked.clone(), s.id.clone());
                crate::notify::send(s.title.clone(), body, move || { clicked.send_blocking(id).ok(); });
            }
        }
    }

    /// Asks claude, off the UI thread, for the title of each chat whose turn just ended and that
    /// has none from it yet (see `titles`); once per chat, as `titled` keeps. Bots keep their
    /// name. A failure leaves the first message's line. Runs before `notify_changes` records the
    /// new statuses.
    fn name_chats(&mut self, cx: &mut Context<Self>) {
        let ended: Vec<String> = self.sessions.iter()
            .filter(|s| !s.titled && s.bot.is_none() && !s.title.is_empty())
            .filter(|s| self.last.get(&s.id).is_some_and(|old| *old != theme::Status::Done)
                && theme::Status::of(self.word(&s.id)) == theme::Status::Done)
            .map(|s| s.id.clone()).collect();
        for id in ended {
            let Some(path) = self.transcript_of(&id) else { continue };
            let s = self.sessions.iter_mut().find(|s| s.id == id).expect("listed above");
            s.titled = true;
            let in_task = s.task.is_some();
            let agent = s.agent;
            store::save(&self.sessions);
            let title = cx.background_executor().spawn(async move {
                let transcript = match machine::split(&path) {
                    (Some(m), path) => crate::chat::fetch(m, path, 0),
                    (None, path) => std::fs::read(path).unwrap_or_default(),
                };
                crate::titles::generate(agent, &transcript, in_task)
            });
            cx.spawn(async move |this, cx| {
                let Ok(title) = title.await else { return };
                this.update(cx, |this, cx| {
                    let Some(s) = this.sessions.iter_mut().find(|s| s.id == id) else { return };
                    s.title = title;
                    store::save(&this.sessions);
                    cx.notify();
                }).ok();
            }).detach();
        }
    }

    /// Closes the panes whose terminal's program ended, once its stream ended and hc no longer
    /// lists it live. An agent's split this run attached to stays when its command exited on its
    /// own; killed, removed, or found finished at start, it closes too (see
    /// `Layout::close_terminal`).
    fn settle_panes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut closed = false;
        for (_, _, content) in self.layout.all() {
            let Content::Terminal { address, .. } = content else { continue };
            let Some((true, attached)) = self.terms.get(&address).map(|v| (v.read(cx).closed, v.read(cx).attached)) else { continue };
            if self.others.iter().chain(self.terminals.values()).any(|t| t.address == address && t.live()) { continue }
            // A machine that dropped takes its terminals out of hc's list; they run on there.
            if address.split_once('/').is_some_and(|(m, _)| !self.listings.contains_key(m)) { continue }
            let exited = self.finished.iter().any(|t| t.address == address && t.reason.as_deref() == Some("exited"));
            closed |= self.layout.close_terminal(&address, attached && exited);
        }
        if closed { self.sync(window, cx) }
    }

    /// The session's indicator: its status word, with a finished turn the owner has opened
    /// since counting as idle.
    pub fn status(&self, s: &Session) -> theme::Status {
        let status = theme::Status::of(self.word(&s.id));
        match self.terminals.get(&s.id) {
            Some(t) => unless_seen(status, t, s.seen.as_ref().filter(|(a, _)| *a == t.address).map(|(_, turn)| *turn)),
            None => status,
        }
    }

    /// A terminal's indicator (one that is not a session's), as `status`.
    pub fn terminal_status(&self, t: &Terminal) -> theme::Status {
        unless_seen(theme::Status::of(t.word()), t, self.layout.seen.get(&t.address).copied())
    }

    /// The focused chat's or terminal's finished turn counts as read, while the window is active.
    /// A session keeps it in `sessions.json`, another terminal in `layout.json`.
    fn mark_seen(&mut self, active: bool) {
        if !active { return }
        match self.layout.focused().1 {
            Content::Chat(id) => {
                let Some(t) = self.terminals.get(&id).filter(|t| t.word() == "done") else { return };
                let seen = Some((t.address.clone(), t.turn));
                if let Some(s) = self.sessions.iter_mut().find(|s| s.id == id)
                    && s.seen != seen {
                        s.seen = seen;
                        store::save(&self.sessions);
                    }
            }
            Content::Terminal { address, .. } => {
                let Some(t) = self.others.iter().find(|t| t.address == address && t.word() == "done") else { return };
                if self.layout.seen.insert(address, t.turn) != Some(t.turn) { layout::save(&self.layout) }
            }
            _ => {}
        }
    }

    /// The session's status word (see `theme::Status::of`); "new" before its first message.
    pub fn word(&self, id: &str) -> &str {
        match self.terminals.get(id) {
            Some(t) if t.live() => t.word(),
            _ if self.starting.contains_key(id) => "working",
            _ if self.session(id).is_some_and(|s| s.title.is_empty()) => "new",
            _ => "ended",
        }
    }

    /// The chats, not archived, in `status`.
    pub fn in_status(&self, status: theme::Status) -> impl Iterator<Item = &Session> {
        self.sessions.iter().filter(move |s| !s.archived && self.status(s) == status)
    }

    /// How many sessions the sidebar lists are in each of `theme::Status::URGENT`, and in all.
    pub fn counts(&self) -> ([usize; 3], usize) {
        let (mut n, mut all) = ([0; 3], 0);
        for s in self.sessions.iter().filter(|s| !s.archived) {
            all += 1;
            if let Some(i) = theme::Status::URGENT.iter().position(|u| *u == self.status(s)) { n[i] += 1 }
        }
        (n, all)
    }

    pub(crate) fn select(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let task = self.session(id).map(|s| s.folder().to_path_buf());
        self.open(task.as_deref(), Content::Chat(id.to_string()), window, cx);
    }

    /// Saves a new session and starts its bridge.
    fn launch(&mut self, session: Session, cx: &mut Context<Self>) {
        self.sessions.push(session.clone());
        store::save(&self.sessions);
        self.start(&session.id, None, false, cx).ok();
    }

    /// Starts a session's bridge; `first` is its first message. Fails, with the error shown, when
    /// its machine is not listed.
    fn start(&mut self, id: &str, first: Option<String>, resume: bool, cx: &mut Context<Self>) -> Result<(), String> {
        let Some(session) = self.session(id).cloned() else { return Ok(()) };
        let state = self.state_of(&session).inspect_err(|e| { self.error = Some(e.clone()); cx.notify() })?;
        let first = first.map(|text| (store::session_file(&state, id, "first"), text));
        self.starting.insert(id.to_string(), Instant::now());
        self.run_bg(move || {
            if let Some((path, text)) = first { machine::write(&path, text.as_bytes())? }
            hc::start(&session, resume).map(|_| ())
        }, cx);
        Ok(())
    }

    fn live_or_starting(&self, id: &str) -> bool {
        self.starting.contains_key(id) || self.terminals.get(id).is_some_and(|t| t.live())
    }

    /// Sends a line to a session: through hc when its terminal is live (or still starting), else by
    /// starting or resuming it with the line as its first message. The first message names it.
    /// An error is also shown in the status bar; the caller keeps the text.
    pub fn send(&mut self, id: &str, line: String, force: bool, cx: &mut Context<Self>) -> Result<(), String> {
        if self.session(id).is_none() {
            let e = "This chat is gone; its message was not sent".to_string();
            self.error = Some(e.clone());
            cx.notify();
            return Err(e);
        }
        if !self.listed {
            let e = "hc has not listed its terminals yet; the message was not sent".to_string();
            self.error = Some(e.clone());
            cx.notify();
            return Err(e);
        }
        let session = self.sessions.iter_mut().find(|s| s.id == id).expect("found above");
        if session.title.is_empty() {
            session.title = title_of(&line);
            store::save(&self.sessions);
        }
        let session = self.session(id).expect("found above");
        if self.live_or_starting(id) {
            let name = hc::session_address(session);
            // An argument over 128 KB fails to exec (a pasted image easily is): pass a file instead.
            let line = if line.len() > 64 * 1024 {
                let written = self.state_of(session).map(|state| store::spool_path(&state, id))
                    .and_then(|path| machine::write(&path, line.as_bytes()).map(|_| path));
                match written {
                    Ok(path) => serde_json::json!({"type": "paddock_file", "path": machine::split(&path).1}).to_string(),
                    Err(e) => {
                        self.error = Some(format!("message not sent: {e}"));
                        cx.notify();
                        return Err(e);
                    }
                }
            } else { line };
            self.run_bg(move || hc::send(&name, &line, force), cx);
            Ok(())
        } else {
            let resume = self.has_transcript(session);
            self.start(id, Some(line), resume, cx)
        }
    }

    /// Sets a session's model, effort or permission mode (`None`: claude's default) and applies
    /// it to its running claude at once, through Claude Code's control requests.
    pub fn set_option(&mut self, id: &str, option: SessionOption, value: Option<String>, cx: &mut Context<Self>) {
        let Some(s) = self.sessions.iter_mut().find(|s| s.id == id) else { return };
        let request = match option {
            SessionOption::Model => {
                s.model = value.clone();
                serde_json::json!({"subtype": "set_model", "model": value.as_deref().unwrap_or("default")})
            }
            SessionOption::Effort => {
                s.effort = value.clone();
                serde_json::json!({"subtype": "apply_flag_settings", "settings": {"effortLevel": value}})
            }
            SessionOption::Mode => {
                s.mode = value.clone();
                serde_json::json!({"subtype": "set_permission_mode", "mode": value.as_deref().unwrap_or("default")})
            }
        };
        store::save(&self.sessions);
        if self.live_or_starting(id) {
            let line = serde_json::json!({"type": "control_request", "request_id": crate::bridge::new_uuid(), "request": request});
            self.send(id, line.to_string(), true, cx).ok();
        }
        cx.notify();
    }

    /// Applies an agent-reported title (such as Antigravity's `session_info_update`) to a chat.
    pub fn set_auto_title(&mut self, id: &str, title: String, cx: &mut Context<Self>) {
        let Some(s) = self.sessions.iter_mut().find(|s| s.id == id && s.bot.is_none()) else { return };
        if s.titled && s.title == title { return }
        s.title = title;
        s.titled = true;
        store::save(&self.sessions);
        cx.notify();
    }

    /// Shift+Tab: the next permission mode for the session's agent.
    pub fn cycle_mode(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(s) = self.session(id) else { return };
        let modes = s.agent.modes();
        let i = modes.iter().position(|(m, _)| *m == s.mode.as_deref()).unwrap_or(0);
        let next = modes[(i + 1) % modes.len()].0.map(String::from);
        self.set_option(id, SessionOption::Mode, next, cx);
    }

    pub fn interrupt(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(t) = self.terminals.get(id).filter(|t| t.live()) {
            let address = t.address.clone();
            self.run_bg(move || hc::interrupt(&address), cx);
        }
    }

    pub fn resume(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.listed || self.live_or_starting(id) { return }
        let Some(resume) = self.session(id).map(|s| self.has_transcript(s)) else { return };
        self.start(id, None, resume, cx).ok();
    }

    fn end(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(t) = self.terminals.get(id).filter(|t| t.live()) {
            let address = t.address.clone();
            self.run_bg(move || hc::kill(&address), cx);
        }
    }

    /// Ends a chat's claude and archives the chat; a bot's chat is only ended, so opening the bot
    /// resumes it.
    fn retire(&mut self, id: &str, cx: &mut Context<Self>) {
        self.end(id, cx);
        if let Some(s) = self.sessions.iter_mut().find(|s| s.id == id && s.bot.is_none()) { s.archived = true }
        store::save(&self.sessions);
    }

    /// Brings an archived chat back: unarchives it, resumes its claude and shows it.
    fn unarchive(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(s) = self.sessions.iter_mut().find(|s| s.id == id) { s.archived = false }
        store::save(&self.sessions);
        self.resume(id, cx);
        self.select(id, window, cx);
    }

    /// Retires a chat (see `retire`) and empties the panes that show it or its subagents.
    fn archive(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.retire(id, cx);
        for (_, pane, content) in self.layout.all() {
            if matches!(&content, Content::Chat(s) | Content::Subagent { session: s, .. } if s == id) {
                self.layout.set(pane, Content::Empty)
            }
        }
        self.sync(window, cx);
    }

    /// Opens a bot's chat, starting its session the first time and resuming it after it ended.
    pub(crate) fn open_bot(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let existing = self.sessions.iter().rev().find(|s| s.bot.as_deref() == Some(name) && !s.archived).cloned();
        let id = match existing {
            Some(s) => {
                self.resume(&s.id, cx);
                s.id
            }
            None => {
                let session = Session {
                    id: crate::bridge::new_uuid(), title: name.into(), cwd: bots::dir().join(name), task: None,
                    bot: Some(name.into()), agent: bots::agent(name), created_ms: store::now_ms(), ..Default::default()
                };
                let id = session.id.clone();
                self.launch(session, cx);
                id
            }
        };
        self.select(&id, window, cx);
    }

    /// Removes a bot once the owner confirmed: ends its claude, moves its folder to the trash (see
    /// `bots::remove`), then archives its chats and empties the panes that show them. A failure
    /// leaves the folder and the chats.
    fn remove_bot(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.removing_bot = None;
        let ids: Vec<String> = self.sessions.iter().filter(|s| s.bot.as_deref() == Some(&name) && !s.archived).map(|s| s.id.clone()).collect();
        let live: Vec<String> = ids.iter().filter_map(|id| self.terminals.get(id).filter(|t| t.live()).map(|t| t.address.clone())).collect();
        let gone = name.clone();
        let removed = cx.background_executor().spawn(async move {
            for address in live { hc::kill(&address).ok(); }
            bots::remove(&gone)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = removed.await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Err(e) => this.error = Some(format!("Remove bot {name}: {e}")),
                    Ok(()) => {
                        for s in this.sessions.iter_mut().filter(|s| ids.contains(&s.id)) { s.archived = true }
                        store::save(&this.sessions);
                        for (_, pane, content) in this.layout.all() {
                            if matches!(&content, Content::Chat(s) | Content::Subagent { session: s, .. } if ids.contains(s)) {
                                this.layout.set(pane, Content::Empty)
                            }
                        }
                    }
                }
                this.sync(window, cx);
                cx.notify();
            }).ok();
        }).detach();
        self.sync(window, cx);
    }

    fn create_bot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.bot_name.read(cx).value().trim().to_string();
        match bots::create(&name, self.bot_agent) {
            Ok(_) => {
                Agent::set_preferred(self.bot_agent).ok();
                self.bot_open = false;
                self.open_bot(&name, window, cx);
            }
            Err(e) => { self.bot_error = Some(e); cx.notify() }
        }
    }

    /// Opens or closes the New bot popover; opening focuses its field.
    pub(super) fn adding_bot(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.bot_open = open;
        self.bot_error = None;
        if open {
            self.bot_agent = Agent::preferred();
            self.bot_name.update(cx, |s, cx| { s.set_value("", window, cx); s.focus(window, cx) });
        } else {
            self.sync(window, cx);
        }
        cx.notify();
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

    pub fn session(&self, id: &str) -> Option<&Session> {
        self.sessions.iter().find(|s| s.id == id)
    }

    /// The focused chat's agent and active model, if a chat pane has the focus.
    pub fn focused_agent(&self, cx: &App) -> Option<(Agent, Option<String>)> {
        let id = self.selected()?;
        let s = self.session(&id)?;
        let model = s.model.clone().or_else(|| self.chats.get(&id).and_then(|c| c.read(cx).running_model().map(String::from)));
        Some((s.agent, model))
    }

    /// The task folders the sidebar lists, latest activity first: every folder under
    /// `~/.paddock/tasks`, and the folders of the sessions that are not archived and of the open tabs
    /// (sessions from before tasks).
    fn tasks(&self) -> Vec<PathBuf> {
        let mut tasks: Vec<(u64, PathBuf)> = self.folders.iter().map(|f| (modified_ms(f), f.clone())).collect();
        for s in self.sessions.iter().filter(|s| !s.archived && s.bot.is_none()) {
            let at = activity(s);
            match tasks.iter_mut().find(|t| t.1 == s.folder()) {
                Some(t) => t.0 = t.0.max(at),
                None => tasks.push((at, s.folder().to_path_buf())),
            }
        }
        for task in self.layout.tabs.iter().filter_map(|t| t.task.as_ref()) {
            if !task.starts_with(bots::dir()) && !tasks.iter().any(|t| &t.1 == task) { tasks.push((0, task.clone())) }
        }
        tasks.sort_by_key(|t| std::cmp::Reverse(t.0));
        tasks.into_iter().map(|t| t.1).collect()
    }

    /// The active tab's task, for New chat and New terminal: none in a bot's tab.
    fn tab_task(&self) -> Option<PathBuf> {
        self.layout.tab().task.clone().filter(|t| !t.starts_with(bots::dir()))
    }

    /// Shows the task `by` places from the active one in the sidebar's order (wrapping), or the
    /// `n`th task with `nth`.
    fn step_task(&mut self, by: isize, nth: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let tasks = self.tasks();
        if tasks.is_empty() { return }
        let at = self.layout.tab().task.as_ref().and_then(|t| tasks.iter().position(|x| x == t));
        let i = match (nth, at) {
            (Some(n), _) if n < tasks.len() => n,
            (Some(_), _) => return,
            (None, Some(i)) => (i as isize + by).rem_euclid(tasks.len() as isize) as usize,
            (None, None) => 0,
        };
        self.layout.show_task(&tasks[i]);
        self.sync(window, cx);
    }

    /// Removes a task once the owner confirmed: archives its chats, closes its tab, then removes its
    /// worktrees and folder (see `projects::remove_task`).
    fn remove_task(&mut self, task: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.removing = None;
        let ids: Vec<String> = self.sessions.iter().filter(|s| !s.archived && s.folder() == task).map(|s| s.id.clone()).collect();
        for id in ids { self.archive(&id, window, cx) }
        if self.layout.tab().task.as_deref() == Some(&task) || self.layout.task_focus(&task).is_some() {
            self.layout.show_task(&task);
            self.close(Closing::Tab, true, window, cx);
        }
        self.reviews.remove(&task);
        let gone = task.clone();
        let removed = cx.background_executor().spawn(async move { machine::remove_task(&gone) });
        cx.spawn(async move |this, cx| {
            let result = removed.await;
            this.update(cx, |this, cx| {
                match result {
                    Err(e) => this.error = Some(format!("Remove task: {e}")),
                    // Gone from the sidebar now rather than at the machine's next listing.
                    Ok(()) => for listing in this.listings.values_mut().flatten() { listing.tasks.retain(|t| t.0 != task) },
                }
                this.load_folders();
                cx.notify();
            }).ok();
        }).detach();
        self.sync(window, cx);
    }
}

/// What `Paddock::close` closes: the focused pane, or the task's whole view.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Closing { Pane, Tab }

/// What the composer's dropdowns set (see `Paddock::set_option`).
#[derive(Clone, Copy, PartialEq)]
pub enum SessionOption { Model, Effort, Mode }

/// A finished turn counts as idle once the owner has looked at that turn (`seen`) or a later one.
fn unless_seen(status: theme::Status, t: &Terminal, seen: Option<u64>) -> theme::Status {
    if status == theme::Status::Done && seen.is_some_and(|turn| turn >= t.turn) { theme::Status::Idle } else { status }
}

/// When a session last did something: its transcript's last write, else its start.
pub fn activity(s: &Session) -> u64 {
    let modified = modified_ms(&store::transcript_path(&s.id));
    if modified > 0 { modified } else { s.created_ms }
}

fn modified_ms(path: &Path) -> u64 {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64)
}

/// A chat's title from its first message: the first line, or "Image" for an image alone.
fn title_of(line: &str) -> String {
    let text = match serde_json::from_str::<serde_json::Value>(line) {
        Ok(v) if v.is_object() => v["message"]["content"].as_array().into_iter().flatten()
            .find_map(|b| b["text"].as_str().map(String::from)).unwrap_or_default(),
        _ => line.to_string(),
    };
    let first: String = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().chars().take(60).collect();
    if first.is_empty() { "Image".into() } else { first }
}

