//! The Waddle UI shell: renders server-synced tasks, sessions, pane layout, chat views,
//! terminal views, and sidebar footer, dispatching mutations over `Client`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use waddle_protocol::agent::Agent;
use waddle_protocol::chat::{ImageBytes, ImageKind, Transcript, image_message, user_message};
use waddle_protocol::layout::{Content, Dir, Layout};
use waddle_protocol::model::{
    AgentUpdateInfo, Automation, BotInfo, Closing, MachineStatus, PendingTask, ProbesSnapshot, ProjectInfo, RepoStatus,
    Session, SessionOption, SessionView, SharedSettings, Status, SudoRequest, TaskInfo, TerminalInfo, TimerState,
};
use waddle_protocol::review::{self, ReviewComment};
use waddle_protocol::terminal::{TermKeyEvent, TermMods};
use waddle_protocol::todo::{LinkState, Todo};
use waddle_protocol::wire::{ClientMsg, LayoutOp, ServerMsg, Snapshot};

use crate::actions::{self, Act};
use crate::chat_view::ChatView;
use crate::client::{Client, TransportEvent};
use crate::motion::Shown;
use crate::platform::HostHooks;
use crate::review_view::{REVIEW_VIEWER, ReviewView};
use crate::terminal_view::TerminalView;
use crate::theme;

mod automations;
mod commands;
mod folds;
mod frame;
mod history;
mod names;
mod new_task;
mod panes;
mod settings;
mod sidebar;
mod timer;
mod todos;

pub use commands::Target;
pub(crate) use commands::terminal_menu;

/// What a modal over the window shows.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Modal {
    Settings,
    Automations,
}

/// The state of the dialog that closed last, which draws it while it fades out.
#[derive(Default)]
struct Leaving {
    new_task: Option<new_task::NewTask>,
    picker: Option<commands::Picker>,
    removing: Option<(PathBuf, Vec<String>)>,
    removing_bot: Option<String>,
    renaming: Option<commands::Renaming>,
    automation_edit: Option<automations::Edit>,
    closing: Option<Closing>,
    shown: Shown,
    /// How many dialogs closed before: it tells a dialog's elements from the next one's.
    nth: usize,
}

/// How far each thing over the panes is shown.
#[derive(Default)]
struct Overlays {
    dialog: Shown,
    modal: Shown,
    /// The open modal, or the one fading out.
    last_modal: Option<Modal>,
    image: Shown,
    prefix: Shown,
    sidebar: Shown,
    alert: Shown,
    /// The key mode and error the alert showed last.
    last_alert: (Option<&'static str>, Option<String>),
    sudo: Shown,
    /// The sudo prompt fading out once answered or expired.
    last_sudo: Option<SudoRequest>,
}

pub struct Waddle {
    pub(crate) client: Client,
    pub(crate) hooks: HostHooks,
    connected: bool,
    home: PathBuf,
    bots_dir: PathBuf,
    listed: bool,
    sessions: Vec<SessionView>,
    /// Authoritative terminal list from the server; indexed into `terminals`/`others`/`finished`.
    all_terminals: Vec<TerminalInfo>,
    /// Each session's terminal, by session id.
    terminals: HashMap<String, TerminalInfo>,
    /// Live terminals that are not sessions.
    others: Vec<TerminalInfo>,
    /// Finished terminals (for agent split exit codes).
    finished: Vec<TerminalInfo>,
    layout: Layout,
    layout_rev: u64,
    chats: HashMap<String, Entity<ChatView>>,
    agents: HashMap<(String, String), Entity<ChatView>>,
    review_views: HashMap<String, Entity<ReviewView>>,
    review_comments: HashMap<String, Vec<ReviewComment>>,
    pending_review_focus: HashMap<String, String>,
    terms: HashMap<String, Entity<TerminalView>>,
    new_task: Option<new_task::NewTask>,
    picker: Option<commands::Picker>,
    reviews: HashMap<PathBuf, Vec<RepoStatus>>,
    tasks: Vec<TaskInfo>,
    links: Vec<(PathBuf, PathBuf)>,
    machines: Vec<MachineStatus>,
    projects: Vec<ProjectInfo>,
    /// See `wire::Snapshot::claude_models`; other machines' are in `machines`.
    claude_models: Vec<(String, String)>,
    bots: Vec<BotInfo>,
    /// Decoded `BotInfo::avatar` by bot name; a bot missing here gets the letter avatar.
    avatars: HashMap<String, Arc<Image>>,
    pending: Vec<PendingTask>,
    pub(crate) settings: SharedSettings,
    pub(crate) available_agents: Vec<Agent>,
    pub(crate) agent_updates: Vec<AgentUpdateInfo>,
    pub(crate) sudo_requests: Vec<SudoRequest>,
    pub(crate) probes: ProbesSnapshot,
    todos: Vec<Todo>,
    link_states: HashMap<String, LinkState>,
    todo_view: todos::TodoView,
    automations: Vec<Automation>,
    /// MetroGnome's timer; none while the server is not paired with it.
    timer: Option<TimerState>,
    timer_pairing: bool,
    /// Linear's team keys, which issue keys in task names and branches must start with (see
    /// `names`); empty when the server doesn't know them.
    issue_teams: Vec<String>,
    /// The Linear workspace's URL key, which issue links need (see `names::issue_url`).
    linear_url_key: Option<String>,
    /// Context window per model, learned from any session's transcript. See `Transcript::share_window`.
    context_windows: HashMap<String, u64>,
    /// The task the remove dialog is for, and what its folder holds besides links (see
    /// `ServerMsg::TaskLeftovers`), empty until the server reports some.
    removing: Option<(PathBuf, Vec<String>)>,
    removing_bot: Option<String>,
    /// Active border drag `(split_path, latest_ratio)` sent to server on mouse-up.
    dragged: Option<(Vec<bool>, f32)>,
    prefix: bool,
    resizing: bool,
    zoomed: Option<u64>,
    /// Whether the active tab's panes show as tabs, one at a time, because a split doesn't fit
    /// (see `Node::fits`).
    tabbed: bool,
    /// The pane tab view shows. Client-local like `zoomed`: while tabbed, `layout`'s focus holds it,
    /// and the server keeps its own focus (`server_focus`), so other clients' focus stays put.
    shown: Option<u64>,
    server_focus: u64,
    /// This client asked, in tab view, for a pane to be opened or split: show the server's next focus.
    follow: bool,
    sidebar: bool,
    sidebar_over: bool,
    /// Preferred sidebar width in rems; clamped against viewport on render.
    sidebar_width: f32,
    /// The id of the program the folder buttons last opened with (see `HostHooks::open_dir`).
    pub(crate) open_target: String,
    /// Sidebar width before an active border drag; saved on mouse-up, restored on Esc.
    sidebar_drag: Option<f32>,
    show_archived: HashSet<PathBuf>,
    closing: Option<Closing>,
    /// What the image viewer shows, one at a time: closing it shows the next.
    images: Vec<Arc<Image>>,
    /// Zoom and pan of `images[0]`.
    image_view: crate::image_viewer::ImageView,
    drop_at: Option<(u64, waddle_protocol::layout::Drop)>,
    folds: folds::Folds,
    leaving: Leaving,
    overlays: Overlays,
    card_order: crate::motion::Order,
    pub(crate) focus: FocusHandle,
    history: history::History,
    bot_name: Entity<InputState>,
    bot_agent: Agent,
    bot_machine: Option<String>,
    bot_open: bool,
    bot_error: Option<String>,
    /// The task whose issue popup is open, and its field.
    issue_task: Option<PathBuf>,
    issue_field: Entity<InputState>,
    /// What the rename dialog is for, and its field.
    renaming: Option<commands::Renaming>,
    rename_field: Entity<InputState>,
    /// The scheduled prompt being edited in the Automations editor.
    automation_edit: Option<automations::Edit>,
    /// The Settings or Automations modal, over the window.
    modal: Option<Modal>,
    settings_form: Option<settings::Form>,
    /// The families last asked of `HostHooks::fonts`.
    fonts_requested: Option<[String; 3]>,
    clicked: async_channel::Sender<String>,
    pending_open_session: Option<String>,
    reported_viewing: Option<Option<String>>,
    last_badge: Option<u32>,
    error: Option<String>,
    #[cfg(target_family = "wasm")]
    accepts_paste_images: std::rc::Rc<std::cell::Cell<bool>>,
    placing: Task<()>,
    /// The button went down on the strip, so the next move drags the window.
    moving_window: bool,
    _tasks: Vec<Task<()>>,
    _subs: Vec<Subscription>,
}

impl Waddle {
    pub fn new(client: Client, hooks: HostHooks, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let initial_scale = (hooks.load_pref)("ui_scale")
            .and_then(|s| s.parse::<f32>().ok())
            .unwrap_or(1.0);
        if let Some(opacity) = (hooks.load_pref)("opacity").and_then(|s| s.parse().ok()) { theme::set_opacity(opacity); }
        theme::install(initial_scale, cx);
        #[cfg(target_family = "wasm")]
        cx.set_reduce_motion(crate::platform::prefers_reduced_motion());
        cx.set_global(crate::markdown::Server { url: hooks.server_url.clone(), local: hooks.local_server });
        let sidebar = (hooks.load_pref)("sidebar")
            .and_then(|s| s.parse::<bool>().ok())
            .unwrap_or(true);
        let open_target = (hooks.load_pref)("open_folder_target").unwrap_or_else(|| "files".into());
        let sidebar_width = panes::parse_sidebar_width((hooks.load_pref)("sidebar_width").as_deref());

        let bot_name = cx.new(|cx| InputState::new(window, cx).placeholder("Bot name"));
        let sub = cx.subscribe_in(&bot_name, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev { this.create_bot(window, cx) }
        });
        let (clicked, clicks) = async_channel::unbounded::<String>();
        let rx = client.rx.clone();

        let issue_field = cx.new(|cx| InputState::new(window, cx).placeholder("Issue"));
        let issue_sub = cx.subscribe_in(&issue_field, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev { this.save_issue(false, window, cx) }
        });

        let rename_field = cx.new(|cx| InputState::new(window, cx).placeholder("Title"));
        let rename_sub = cx.subscribe_in(&rename_field, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev { this.save_rename(window, cx) }
        });

        let mut subs = vec![sub, issue_sub, rename_sub];
        subs.push(cx.observe_window_activation(window, |this, window, cx| {
            let active = window.is_window_active();
            this.mark_seen(active);
            this.sync_viewing(active);
            cx.notify();
        }));
        if let Some(save_bounds) = hooks.save_window_bounds.clone() {
            subs.push(cx.observe_window_bounds(window, move |this, window, cx| {
                let save = save_bounds.clone();
                this.placing = cx.spawn_in(window, async move |this, cx| {
                    cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
                    this.update_in(cx, |this, window, cx| {
                        if let Err(e) = (save)(window) {
                            this.error = Some(format!("settings: {e}"));
                            cx.notify();
                        }
                    }).ok();
                });
            }));
        }

        let mut tasks = vec![crate::sidebar_footer::start_clock(cx)];
        tasks.push(cx.spawn_in(window, async move |this, cx| {
            while let Ok(ev) = rx.recv().await {
                let alive = this.update_in(cx, |this, window, cx| this.on_transport(ev, window, cx));
                if alive.is_err() { break }
            }
        }));
        tasks.push(cx.spawn_in(window, async move |this, cx| {
            while let Ok(id) = clicks.recv().await {
                let shown = this.update_in(cx, |this, window, cx| {
                    window.activate_window();
                    if this.session(&id).is_some() { this.select(&id, window, cx) }
                });
                if shown.is_err() { break }
            }
        }));
        if let Some(open_rx) = hooks.open_session.clone() {
            tasks.push(cx.spawn_in(window, async move |this, cx| {
                while let Ok(id) = open_rx.recv().await {
                    let alive = this.update_in(cx, |this, window, cx| {
                        if this.session(&id).is_some() {
                            this.select(&id, window, cx);
                        } else {
                            this.pending_open_session = Some(id);
                        }
                    });
                    if alive.is_err() { break }
                }
            }));
        }
        if let Some(push) = hooks.push.clone() {
            let push_rx = push.events;
            tasks.push(cx.spawn_in(window, async move |this, cx| {
                while let Ok(ev) = push_rx.recv().await {
                    let alive = this.update(cx, |this, cx| {
                        match ev {
                            Ok(_) => {
                                if this.error.as_deref().is_some_and(|e| {
                                    e.contains("push") || e.contains("Push") || e.contains("Notifications")
                                }) {
                                    this.error = None;
                                }
                            }
                            Err(msg) => this.error = Some(msg),
                        }
                        cx.notify();
                    });
                    if alive.is_err() { break }
                }
            }));
        }

        if let Some(fonts) = hooks.fonts.clone() {
            let loaded = fonts.loaded;
            tasks.push(cx.spawn_in(window, async move |this, cx| {
                while let Ok(f) = loaded.recv().await {
                    let alive = this.update(cx, |_, cx| {
                        if !f.files.is_empty() {
                            let _ = cx.text_system().add_fonts(f.files);
                        }
                        theme::set_fonts(f.ui, f.code, f.term);
                        theme::reapply(cx);
                    });
                    if alive.is_err() { break }
                }
            }));
        }

        #[cfg(target_family = "wasm")]
        let accepts_paste_images = std::rc::Rc::new(std::cell::Cell::new(false));

        tasks.push(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
            let alive = this.update(cx, |this, cx| {
                if !this.sudo_requests.is_empty() {
                    cx.notify();
                }
            });
            if alive.is_err() { break }
        }));
        #[cfg(target_family = "wasm")]
        {
            let (paste_tx, paste_rx) = async_channel::unbounded::<Vec<(String, Vec<u8>)>>();
            crate::platform::listen_web_paste_images(accepts_paste_images.clone(), move |images| {
                let _ = paste_tx.try_send(images);
            });
            tasks.push(cx.spawn_in(window, async move |this, cx| {
                while let Ok(images) = paste_rx.recv().await {
                    let alive = this.update(cx, |this, cx| this.attach_pasted_images(images, cx));
                    if alive.is_err() { break }
                }
            }));
        }

        // A browser file drag becomes GPUI's own (`FileDropEvent`), so drop targets and `drag_over`
        // styles work as on the desktop; the drop's files wait in `platform::take_dropped_files`.
        #[cfg(target_family = "wasm")]
        {
            let (drag_tx, drag_rx) = async_channel::unbounded::<crate::platform::WebDrag>();
            crate::platform::listen_web_file_drag(move |drag| {
                let _ = drag_tx.try_send(drag);
            });
            tasks.push(cx.spawn_in(window, async move |_, cx| {
                while let Ok(drag) = drag_rx.recv().await {
                    let alive = cx.update(|window, cx| {
                        let event = match drag {
                            crate::platform::WebDrag::Over(position) if !cx.has_active_drag() =>
                                FileDropEvent::Entered { position, paths: ExternalPaths::default() },
                            crate::platform::WebDrag::Over(position) => FileDropEvent::Pending { position },
                            crate::platform::WebDrag::Leave => FileDropEvent::Exited,
                            crate::platform::WebDrag::Drop(position) => FileDropEvent::Submit { position },
                        };
                        window.dispatch_event(PlatformInput::FileDrop(event), cx);
                    });
                    if alive.is_err() { break }
                }
            }));
        }

        #[cfg(target_family = "wasm")]
        {
            let (pinch_tx, pinch_rx) = async_channel::unbounded::<(f32, Point<Pixels>, Point<Pixels>)>();
            crate::platform::listen_web_pinch(move |scale, centre, before| {
                let _ = pinch_tx.try_send((scale, centre, before));
            });
            tasks.push(cx.spawn_in(window, async move |this, cx| {
                while let Ok((scale, centre, before)) = pinch_rx.recv().await {
                    let alive = this.update(cx, |this, cx| {
                        if this.images.is_empty() { return }
                        this.image_view.pinch(scale, Some(before), Some(centre));
                        cx.notify();
                    });
                    if alive.is_err() { break }
                }
            }));
        }

        let mut app = Waddle {
            client,
            hooks,
            connected: false,
            home: PathBuf::from("/"),
            bots_dir: PathBuf::from("/"),
            listed: false,
            sessions: vec![],
            all_terminals: vec![],
            terminals: HashMap::new(),
            others: vec![],
            finished: vec![],
            layout: Layout::default(),
            layout_rev: 0,
            chats: HashMap::new(),
            agents: HashMap::new(),
            review_views: HashMap::new(),
            review_comments: HashMap::new(),
            pending_review_focus: HashMap::new(),
            terms: HashMap::new(),
            new_task: None,
            picker: None,
            reviews: HashMap::new(),
            tasks: vec![],
            links: vec![],
            machines: vec![],
            projects: vec![],
            bots: vec![],
            avatars: HashMap::new(),
            pending: vec![],
            settings: SharedSettings::default(),
            available_agents: vec![],
            agent_updates: vec![],
            sudo_requests: vec![],
            probes: ProbesSnapshot::default(),
            context_windows: HashMap::new(),
            removing: None,
            removing_bot: None,
            dragged: None,
            prefix: false,
            resizing: false,
            zoomed: None,
            tabbed: false,
            shown: None,
            server_focus: 0,
            follow: false,
            sidebar,
            sidebar_over: false,
            sidebar_width,
            open_target,
            sidebar_drag: None,
            show_archived: HashSet::new(),
            todos: vec![],
            link_states: HashMap::new(),
            automations: vec![],
            timer: None,
            timer_pairing: false,
            claude_models: vec![],
            issue_teams: Vec::new(),
            linear_url_key: None,
            todo_view: Default::default(),
            closing: None,
            images: vec![],
            image_view: Default::default(),
            drop_at: None,
            folds: Default::default(),
            leaving: Default::default(),
            overlays: Default::default(),
            card_order: Default::default(),
            focus: cx.focus_handle(),
            history: Default::default(),
            bot_name,
            bot_agent: Agent::Claude,
            bot_machine: None,
            bot_open: false,
            bot_error: None,
            issue_task: None,
            issue_field,
            renaming: None,
            automation_edit: None,
            modal: None,
            rename_field,
            settings_form: None,
            fonts_requested: None,
            clicked,
            pending_open_session: None,
            reported_viewing: None,
            last_badge: None,
            error: Some("Connecting to waddle serve…".into()),
            #[cfg(target_family = "wasm")]
            accepts_paste_images,
            placing: Task::ready(()),
            moving_window: false,
            _tasks: tasks,
            _subs: subs,
        };
        app.sync_views(window, cx);
        app
    }

    pub(crate) fn show_error(&mut self, msg: String, cx: &mut Context<Self>) {
        self.error = Some(msg);
        cx.notify();
    }

    #[cfg(target_family = "wasm")]
    pub(super) fn accepts_pasted_images(&self) -> bool {
        if self.new_task.is_some() {
            return true;
        }
        self.picker.is_none()
            && self.removing.is_none()
            && self.removing_bot.is_none()
            && self.closing.is_none()
            && !self.bot_open
            && self.issue_task.is_none()
            && self.renaming.is_none()
            && self.automation_edit.is_none()
            && self.sudo_requests.is_empty()
            && self.images.is_empty()
            && self.selected().is_some()
    }

    #[cfg(target_family = "wasm")]
    fn attach_pasted_images(&mut self, images: Vec<(String, Vec<u8>)>, cx: &mut Context<Self>) {
        if images.is_empty() { return }
        if let Some(form) = &mut self.new_task {
            form.images.extend(images);
            cx.notify();
            return;
        }
        if !self.accepts_pasted_images() { return }
        if let Some(id) = self.selected()
            && let Some(chat) = self.chats.get(&id).cloned()
        {
            chat.update(cx, |c, cx| c.attach_images(images, cx));
        }
    }

    fn on_transport(&mut self, ev: TransportEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            TransportEvent::Connected => {
                self.connected = true;
                if self.error.as_deref().is_some_and(|e| e.starts_with("Connecting") || e.starts_with("Disconnected")) {
                    self.error = None;
                }
                for chat in self.chats.values() { chat.update(cx, |c, _| c.reattach()) }
                for agent in self.agents.values() { agent.update(cx, |c, _| c.reattach()) }
                for rv in self.review_views.values() { rv.update(cx, |r, _| r.reattach()) }
                for term in self.terms.values() { term.read(cx).reattach() }
                cx.notify();
            }
            TransportEvent::Disconnected(why) => {
                self.connected = false;
                self.reported_viewing = None;
                self.error = Some(format!("Disconnected ({why}); reconnecting…"));
                cx.notify();
            }
            TransportEvent::Msg(msg) => self.on_server_msg(*msg, window, cx),
        }
    }

    /// The view of `session`'s main chat, or with `agent` of that subagent: the subscription a
    /// transcript message answers.
    fn chat_view(&self, session: String, agent: Option<String>) -> Option<Entity<ChatView>> {
        match agent {
            None => self.chats.get(&session),
            Some(tool) => self.agents.get(&(session, tool)),
        }.cloned()
    }

    fn on_server_msg(&mut self, msg: ServerMsg, window: &mut Window, cx: &mut Context<Self>) {
        match msg {
            ServerMsg::Snapshot(snap) => self.apply_snapshot(*snap, window, cx),
            ServerMsg::LayoutChanged { rev, layout } => {
                if rev >= self.layout_rev {
                    self.set_layout(layout);
                    self.layout_rev = rev;
                    if let Some(z) = self.zoomed {
                        let mut panes = Vec::new();
                        self.layout.tab().root.panes(&mut panes);
                        if !panes.iter().any(|(id, _)| *id == z) {
                            self.zoomed = None;
                        }
                    }
                    self.sync_views(window, cx);
                }
            }
            ServerMsg::SessionsChanged { sessions } => {
                self.sessions = sessions;
                self.rebuild_terminal_index();
                self.sync_cli_terms_focus(window, cx);
                self.mark_seen(window.is_window_active());
                self.sync_badge();
                self.notify_chats(cx);
                cx.notify();
            }
            ServerMsg::TerminalsChanged { terminals, listed } => {
                self.listed = listed;
                self.set_terminals(terminals);
                self.sync_cli_terms_focus(window, cx);
                self.mark_seen(window.is_window_active());
                self.sync_badge();
                self.notify_chats(cx);
                cx.notify();
            }
            ServerMsg::TasksChanged { tasks, links, machines, projects, claude_models } => {
                self.tasks = tasks;
                self.links = links;
                self.machines = machines;
                self.projects = projects;
                self.claude_models = claude_models;
                self.reconcile_new_task();
                self.reconcile_bot_form();
                cx.notify();
            }
            ServerMsg::ReviewsChanged { task, repos } => {
                self.reviews.insert(task.clone(), repos);
                for (id, chat) in &self.chats {
                    if self.session(id).is_some_and(|s| s.folder() == task) {
                        chat.update(cx, |_, cx| cx.notify());
                    }
                }
                cx.notify();
            }
            ServerMsg::BotsChanged { bots } => {
                self.set_bots(bots);
                cx.notify();
            }
            ServerMsg::PendingTasksChanged { pending } => {
                self.pending = pending;
                cx.notify();
            }
            ServerMsg::ProbesChanged { probes } => {
                self.probes = *probes;
                for chat in self.chats.values() {
                    chat.update(cx, |_, cx| cx.notify());
                }
                cx.notify();
            }
            ServerMsg::SettingsChanged { settings } => {
                self.settings = settings;
                self.apply_fonts(cx);
                self.refresh_settings_form(window, cx);
                cx.notify();
            }
            ServerMsg::TodosChanged { todos } => {
                self.todos = todos;
                cx.notify();
            }
            ServerMsg::LinkStatesChanged { states } => {
                self.link_states = states;
                cx.notify();
            }
            ServerMsg::AutomationsChanged { automations } => {
                self.automations = automations;
                cx.notify();
            }
            ServerMsg::TimerChanged { timer, pairing } => {
                self.timer = timer;
                self.timer_pairing = pairing;
                cx.notify();
            }
            ServerMsg::PairTimerFailed { error } => {
                self.pairing_failed(error);
                cx.notify();
            }
            ServerMsg::AgentUpdatesChanged { agents } => {
                self.agent_updates = agents;
                cx.notify();
            }
            ServerMsg::SudoRequestsChanged { requests } => {
                self.sudo_requests = requests;
                cx.notify();
            }
            ServerMsg::IssueTeamsChanged { teams, url_key } => {
                self.issue_teams = teams;
                self.linear_url_key = url_key;
                cx.notify();
            }
            ServerMsg::Notify { session, title, body } => {
                let looking = window.is_window_active() && self.selected().as_deref() == Some(session.as_str());
                if !looking && self.settings.notifications {
                    let clicked = self.clicked.clone();
                    let sid = session.clone();
                    (self.hooks.notify)(title, body, Box::new(move || { clicked.try_send(sid).ok(); }));
                }
            }
            ServerMsg::Error { message } => {
                self.error = Some(message);
                cx.notify();
            }
            ServerMsg::TaskLeftovers { task, leftovers } => {
                self.removing = Some((task, leftovers));
                window.focus(&self.focus, cx);
                cx.notify();
            }
            ServerMsg::ShowImages { images } => {
                use base64::Engine as _;
                let images = images
                    .iter()
                    .filter_map(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
                    .filter_map(|bytes| Some(ImageBytes { kind: ImageKind::sniff(&bytes)?, bytes: bytes.into() }))
                    .map(|b| crate::chat_view::to_gpui_image(&b))
                    .collect();
                self.show_images(images, Default::default(), window, cx);
            }
            ServerMsg::CronChecked { cron, schedule, next_run, error } => {
                let reading = match error {
                    Some(e) => Err(e),
                    None => Ok((schedule.unwrap_or_default(), next_run)),
                };
                self.cron_checked(automations::Check { cron, reading }, cx);
            }
            ServerMsg::AutomationSaved { error } => self.automation_saved(error, window, cx),
            ServerMsg::BotError { message } => {
                self.bot_open = true;
                self.bot_error = Some(message);
                cx.notify();
            }
            ServerMsg::TranscriptChunk { session, next_offset, reset, data, start, agent } => {
                if agent.as_deref() == Some(REVIEW_VIEWER) {
                    if let Some(rv) = self.review_views.get(&session).cloned() {
                        rv.update(cx, |r, cx| r.apply_transcript_chunk(next_offset, reset, start, &data, cx));
                    }
                } else if let Some(view) = self.chat_view(session, agent) {
                    view.update(cx, |c, cx| c.apply_transcript_chunk(next_offset, reset, start, &data, &mut self.context_windows, cx));
                }
            }
            ServerMsg::TranscriptHistory { session, start, before, data, agent } => {
                if agent.as_deref() == Some(REVIEW_VIEWER) {
                    if let Some(rv) = self.review_views.get(&session).cloned() {
                        rv.update(cx, |r, cx| r.apply_transcript_history(start, before, &data, cx));
                    }
                } else if let Some(view) = self.chat_view(session, agent) {
                    view.update(cx, |c, cx| c.apply_transcript_history(start, before, &data, &mut self.context_windows, cx));
                }
            }
            ServerMsg::BackgroundOutput { session, task_id, text } => {
                if let Some(chat) = self.chats.get(&session).cloned() {
                    chat.update(cx, |c, cx| c.apply_background_output(task_id, text, cx));
                }
            }
            ServerMsg::ReviewDiff { session, request_id, diff } => {
                if let Some(rv) = self.review_views.get(&session).cloned() {
                    rv.update(cx, |r, cx| r.apply_review_diff(request_id, diff, cx));
                }
            }
            ServerMsg::ReviewLines { session, request_id, lines } => {
                if let Some(rv) = self.review_views.get(&session).cloned() {
                    rv.update(cx, |r, cx| r.apply_review_lines(request_id, lines, cx));
                }
            }
            ServerMsg::TermFrame(frame) => {
                if let Some(term) = self.terms.get(&frame.address).cloned() {
                    term.update(cx, |t, cx| t.apply_frame(frame, cx));
                }
            }
            ServerMsg::TermImage { address, id, png } => {
                if let Some(term) = self.terms.get(&address).cloned() {
                    term.update(cx, |t, cx| t.add_image(id, &png, cx));
                }
            }
            ServerMsg::TermClipboard { address, text } => {
                if let Some(term) = self.terms.get(&address).cloned() {
                    term.update(cx, |t, cx| t.handle_clipboard(text, cx));
                }
            }
            ServerMsg::Pong
            | ServerMsg::PeerSplit { .. }
            | ServerMsg::PeerShellOpened { .. }
            | ServerMsg::PeerChatCreated { .. }
            | ServerMsg::PeerTaskCreated { .. }
            | ServerMsg::PeerBotCreated { .. }
            | ServerMsg::PeerReply { .. } => {}
        }
    }

    fn apply_snapshot(&mut self, snap: Snapshot, window: &mut Window, cx: &mut Context<Self>) {
        self.connected = true;
        if self.error.as_deref().is_some_and(|e| e.starts_with("Connecting") || e.starts_with("Disconnected")) {
            self.error = None;
        }
        self.home = snap.home;
        self.bots_dir = snap.bots_dir;
        self.listed = snap.listed;
        self.sessions = snap.sessions;
        self.tasks = snap.tasks;
        self.links = snap.links;
        self.machines = snap.machines;
        self.projects = snap.projects;
        self.claude_models = snap.claude_models;
        self.reviews = snap.reviews;
        self.set_bots(snap.bots);
        self.pending = snap.pending_tasks;
        self.probes = snap.probes;
        self.settings = snap.settings;
        self.available_agents = snap.available_agents;
        self.agent_updates = snap.agent_updates;
        self.sudo_requests = snap.sudo_requests;
        self.todos = snap.todos;
        self.link_states = snap.link_states;
        self.automations = snap.automations;
        self.timer = snap.timer;
        self.timer_pairing = snap.timer_pairing;
        self.issue_teams = snap.issue_teams;
        self.linear_url_key = snap.linear_url_key;
        self.apply_fonts(cx);
        self.reconcile_new_task();
        self.reconcile_bot_form();
        self.set_layout(snap.layout);
        self.layout_rev = snap.layout_rev;
        self.set_terminals(snap.terminals);
        self.sync_views(window, cx);
        self.refresh_settings_form(window, cx);
        self.sync_badge();
        if let Some(id) = self.pending_open_session.take()
            && self.session(&id).is_some()
        {
            self.select(&id, window, cx);
        }
    }

    fn notify_chats(&self, cx: &mut Context<Self>) {
        for chat in self.chats.values() {
            chat.update(cx, |_, cx| cx.notify());
        }
    }

    fn set_terminals(&mut self, list: Vec<TerminalInfo>) {
        self.all_terminals = list;
        self.rebuild_terminal_index();
    }

    fn rebuild_terminal_index(&mut self) {
        self.terminals.clear();
        let names: Vec<(Option<&str>, String)> = self
            .sessions
            .iter()
            .map(|sv| (sv.session.machine(), terminal_name(&sv.session)))
            .collect();
        let is = |t: &TerminalInfo, (m, name): &(Option<&str>, String)| {
            t.machine() == *m && t.name.as_deref() == Some(name.as_str())
        };
        for (sv, name) in self.sessions.iter().zip(&names) {
            let named: Vec<&TerminalInfo> = self.all_terminals.iter().filter(|t| is(t, name)).collect();
            if let Some(t) = named.iter().find(|t| t.live()).or(named.first()) {
                self.terminals.insert(sv.session.id.clone(), (*t).clone());
            }
        }
        self.finished = self.all_terminals.iter().filter(|t| !t.live()).cloned().collect();
        self.others = self
            .all_terminals
            .iter()
            .filter(|t| t.live() && !names.iter().any(|n| is(t, n)))
            .cloned()
            .collect();
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    fn set_bots(&mut self, bots: Vec<BotInfo>) {
        self.avatars = bots
            .iter()
            .filter_map(|b| Some((b.name.clone(), decode_avatar(b.avatar.as_deref()?)?)))
            .collect();
        self.bots = bots;
    }

    pub fn bots_dir(&self) -> &Path {
        &self.bots_dir
    }

    /// What the focused pane shows; none while it is folded, which takes no input and shows
    /// nothing to read.
    fn active(&self) -> Option<Content> {
        let (pane, content) = self.layout.focused();
        (!self.foldable(pane) || !self.layout.tab().folded.contains(&pane)).then_some(content)
    }

    fn selected(&self) -> Option<String> {
        match self.active()? {
            Content::Chat(id) => Some(id),
            _ => None,
        }
    }

    fn overlay(&self) -> bool {
        self.new_task.is_some()
            || self.picker.is_some()
            || self.removing.is_some()
            || self.removing_bot.is_some()
            || self.renaming.is_some()
            || self.automation_edit.is_some()
            || self.modal.is_some()
            || !self.sudo_requests.is_empty()
    }

    pub(super) fn answer_sudo(&mut self, id: String, allow: bool, cx: &mut Context<Self>) {
        self.client.send(ClientMsg::AnswerSudo { id, allow });
        cx.notify();
    }

    /// Fades out the dialog whose state was taken into `gone`. The keyboard leaves it at once.
    fn leave(&mut self, gone: Leaving, window: &mut Window, cx: &mut Context<Self>) {
        self.leaving = Leaving { shown: std::mem::take(&mut self.overlays.dialog), nth: self.leaving.nth + 1, ..gone };
        // The modal behind it takes keys through `command_key`; without one, the pane is focused next.
        if self.modal.is_some() { window.focus(&self.focus, cx) }
        cx.notify();
    }

    /// Puts the leaving dialog's state in place of the open one's, or back.
    fn swap_leaving(&mut self) {
        use std::mem::swap;
        let l = &mut self.leaving;
        swap(&mut self.new_task, &mut l.new_task);
        swap(&mut self.picker, &mut l.picker);
        swap(&mut self.removing, &mut l.removing);
        swap(&mut self.removing_bot, &mut l.removing_bot);
        swap(&mut self.renaming, &mut l.renaming);
        swap(&mut self.automation_edit, &mut l.automation_edit);
        swap(&mut self.closing, &mut l.closing);
    }

    pub(super) fn open_modal(&mut self, modal: Modal, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_over = false;
        // One fading out holds an old form.
        if self.modal.is_none() { self.settings_form = None }
        self.modal = Some(modal);
        self.sync_settings_form(window, cx);
        if modal == Modal::Settings {
            self.client.send(ClientMsg::RefreshAgentVersions);
        }
        // Off the pane behind, so typing never reaches its terminal or composer.
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn close_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.modal = None;
        if self.automation_edit.is_some() {
            let gone = Leaving { automation_edit: self.automation_edit.take(), ..Default::default() };
            self.leave(gone, window, cx);
        }
        self.sync_settings_form(window, cx);
        if !self.overlay() { self.focus_pane(window, cx) }
        cx.notify();
    }

    /// Reconciles GPUI child views (`ChatView`, `TerminalView`) with `self.layout`.
    fn sync_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panes = self.layout.all();
        let weak = cx.entity().downgrade();
        for (_, _, content) in &panes {
            match content {
                Content::Chat(id) if !self.chats.contains_key(id) => {
                    let initial_agent = self
                        .session(id)
                        .map(|s| s.agent)
                        .unwrap_or_else(|| self.default_agent_on(self.tab_machine()));
                    let (id, weak, client) = (id.clone(), weak.clone(), self.client.clone());
                    self.chats.insert(id.clone(), cx.new(|cx| ChatView::new(id, None, initial_agent, client, weak, window, cx)));
                }
                Content::Subagent { session, tool } if !self.agents.contains_key(&(session.clone(), tool.clone())) => {
                    let initial_agent = self
                        .session(session)
                        .map(|s| s.agent)
                        .unwrap_or_else(|| self.default_agent_on(self.tab_machine()));
                    let (key, weak, client) = ((session.clone(), tool.clone()), weak.clone(), self.client.clone());
                    let view = cx.new(|cx| ChatView::new(session.clone(), Some(tool.clone()), initial_agent, client, weak, window, cx));
                    self.agents.insert(key, view);
                }
                Content::Review { session, turn } => {
                    let focus = self.pending_review_focus.remove(session);
                    if let Some(rv) = self.review_views.get(session).cloned() {
                        rv.update(cx, |r, cx| r.set_scope(turn.clone(), focus, cx));
                    } else {
                        let (sid, turn, weak, client) = (session.clone(), turn.clone(), weak.clone(), self.client.clone());
                        let view = cx.new(|cx| ReviewView::new(sid, turn, focus, client, weak, window, cx));
                        self.review_views.insert(session.clone(), view);
                    }
                }
                Content::Terminal { address, .. } if !self.terms.contains_key(address) => {
                    let (client, app) = (self.client.clone(), cx.entity().downgrade());
                    let view = cx.new(|cx| TerminalView::new(address.clone(), client, app, cx));
                    self.terms.insert(address.clone(), view);
                }
                _ => {}
            }
        }
        self.chats.retain(|id, _| panes.iter().any(|p| p.2 == Content::Chat(id.clone())));
        self.agents.retain(|(session, tool), _| {
            panes.iter().any(|p| matches!(&p.2, Content::Subagent { session: s, tool: t } if s == session && t == tool))
        });
        self.review_views.retain(|session, _| {
            panes.iter().any(|p| matches!(&p.2, Content::Review { session: s, .. } if s == session))
        });
        self.sync_cli_terms(cx);
        self.sync_settings_form(window, cx);
        if !self.overlay() { self.focus_pane(window, cx) }
        self.sidebar_over = false;
        let active = window.is_window_active();
        self.mark_seen(active);
        self.sync_viewing(active);
        cx.notify();
    }

    /// The live terminal a CLI chat's pane shows in place of the chat (see `Session::cli`); once
    /// the CLI exits the pane shows "Session ended", with its Resume button.
    pub(super) fn cli_terminal(&self, id: &str) -> Option<String> {
        self.session(id).filter(|s| s.cli)?;
        self.terminals.get(id).filter(|t| t.live()).map(|t| t.address.clone())
    }

    /// The view of `cli_terminal`, which the chat's pane shows above its folder footer.
    pub(crate) fn cli_terminal_view(&self, id: &str) -> Option<Entity<TerminalView>> {
        self.cli_terminal(id).and_then(|a| self.terms.get(&a).cloned())
    }

    /// The terminal the focused pane shows: a terminal pane's, or a live CLI chat's.
    fn focused_terminal(&self) -> Option<String> {
        match self.active()? {
            Content::Terminal { address, .. } => Some(address),
            Content::Chat(id) => self.cli_terminal(&id),
            _ => None,
        }
    }

    /// The pane on the current tab that shows terminal `address`: its terminal pane, or its CLI chat's.
    pub(crate) fn pane_showing(&self, address: &str) -> Option<u64> {
        let mut panes = Vec::new();
        self.layout.tab().root.panes(&mut panes);
        panes.into_iter().find(|(_, c)| match c {
            Content::Terminal { address: a, .. } => a == address,
            Content::Chat(id) => self.cli_terminal(id).as_deref() == Some(address),
            _ => false,
        }).map(|(id, _)| id)
    }

    /// `sync_cli_terms`, then focuses the focused pane again when it swapped between a CLI's
    /// terminal and the chat.
    fn sync_cli_terms_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = |this: &Self| match this.layout.focused().1 {
            Content::Chat(id) => this.cli_terminal(&id),
            _ => None,
        };
        let before = shown(self);
        self.sync_cli_terms(cx);
        if shown(self) != before && !self.overlay() { self.focus_pane(window, cx) }
    }

    /// Keeps a terminal view for each terminal pane and each live CLI chat's terminal.
    fn sync_cli_terms(&mut self, cx: &mut Context<Self>) {
        let panes = self.layout.all();
        let cli: Vec<String> = panes.iter().filter_map(|p| match &p.2 {
            Content::Chat(id) => self.cli_terminal(id),
            _ => None,
        }).collect();
        self.terms.retain(|a, _| {
            cli.contains(a) || panes.iter().any(|p| matches!(&p.2, Content::Terminal { address, .. } if address == a))
        });
        for address in cli {
            if self.terms.contains_key(&address) { continue }
            let (client, app) = (self.client.clone(), cx.entity().downgrade());
            let view = cx.new(|cx| TerminalView::new(address.clone(), client, app, cx));
            self.terms.insert(address, view);
        }
    }

    fn focus_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let terminal = TextInputConfiguration::default();
        let keyboard = match self.active().unwrap_or(Content::Empty) {
            Content::Chat(id) if let Some(t) = self.cli_terminal(&id).and_then(|a| self.terms.get(&a)) => {
                let handle = t.read(cx).focus.clone();
                window.focus(&handle, cx);
                Some(terminal)
            }
            // Its chat view has no composer (see `ChatView::cli`).
            Content::Chat(id) if self.session(&id).is_some_and(|s| s.cli) => { window.focus(&self.focus, cx); None }
            Content::Chat(id) => self.chats.get(&id).cloned().map(|chat| {
                chat.update(cx, |c, cx| c.focus(window, cx));
                chat.read(cx).input_config(cx)
            }),
            Content::Terminal { address, .. } => self.terms.get(&address).map(|t| {
                let handle = t.read(cx).focus.clone();
                window.focus(&handle, cx);
                terminal
            }),
            // Its draft or filter field.
            Content::Review { session, .. } if self.review_views.get(&session).is_some_and(|r| r.read(cx).typing(window, cx)) => None,
            Content::Subagent { .. } | Content::Review { .. } | Content::Empty | Content::Todos => {
                window.focus(&self.focus, cx);
                None
            }
        };
        if let Some(config) = keyboard {
            crate::platform::dismiss_keyboard_for_other_traits(&config, window, cx);
        }
    }

    /// Sends `op`; an op that shows something else (opening a chat, task, bot or pane, a new tab,
    /// stepping tasks) first records where the window was in `history`.
    fn send_layout(&mut self, op: LayoutOp) {
        if matches!(op,
            LayoutOp::Open { .. } | LayoutOp::OpenTask { .. } | LayoutOp::OpenSubagent { .. } | LayoutOp::OpenReview { .. } | LayoutOp::OpenBot { .. }
            | LayoutOp::RunCode { .. } | LayoutOp::AddAgent { .. } | LayoutOp::AddTerminal { .. } | LayoutOp::AddPane { .. }
            | LayoutOp::ShellTab { .. } | LayoutOp::StepTask { .. })
        {
            self.history.leave(self.layout.focused().0);
        }
        if self.tabbed { self.before_tab_view_op(&op) }
        self.client.send(ClientMsg::Layout(op));
    }

    /// Takes the server's layout, keeping this client's area and, in tab view, its shown pane.
    fn set_layout(&mut self, layout: Layout) {
        let area = self.layout.area;
        self.layout = layout;
        self.layout.area = area;
        self.folds.sync(&self.layout);
        self.server_focus = self.layout.tab().focus;
        self.show_tab();
    }

    /// In tab view, puts the shown pane in `layout`'s focus: the server's focus after `follow`,
    /// else the pane shown before while the tab still holds it, else the server's focus.
    fn show_tab(&mut self) {
        if !self.tabbed { return }
        let focus = self.layout.tab().focus;
        if self.follow && self.shown != Some(focus) {
            self.follow = false;
            self.shown = Some(focus);
        }
        match self.shown.filter(|&p| self.layout.tab().root.contains(p)) {
            Some(p) => self.layout.show(p),
            None => self.shown = Some(focus),
        }
    }

    /// Switches tab view on or off; off gives `layout` the server's focus back. Returns whether
    /// the focused pane changed.
    pub(super) fn set_tabbed(&mut self, on: bool) -> bool {
        let before = self.layout.tab().focus;
        self.tabbed = on;
        if on {
            self.show_tab();
        } else if self.layout.tab().root.contains(self.server_focus) {
            self.layout.show(self.server_focus);
        }
        self.layout.tab().focus != before
    }

    /// Shows `pane` in tab view, on this client only.
    pub(super) fn show_tab_pane(&mut self, pane: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.shown = Some(pane);
        self.follow = false;
        self.layout.show(pane);
        self.sync_views(window, cx);
    }

    /// Shows the tab `by` steps along from the shown one in tab view.
    fn step_tab_pane(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        let mut panes = Vec::new();
        self.layout.tab().root.panes(&mut panes);
        let Some(i) = panes.iter().position(|p| p.0 == self.layout.tab().focus) else { return };
        let to = (i as isize + by).clamp(0, panes.len() as isize - 1) as usize;
        self.show_tab_pane(panes[to].0, window, cx);
    }

    /// Before `op` from tab view: an op that acts on the focused pane first moves the server's
    /// focus to the shown pane, and an op that shows a pane sets `follow`.
    fn before_tab_view_op(&mut self, op: &LayoutOp) {
        use LayoutOp::*;
        let shown = self.layout.tab().focus;
        if self.server_focus != shown
            && matches!(op, Split { .. } | Close { .. } | Open { .. } | OpenSubagent { .. } | OpenReview { .. } | AddAgent { .. } | AddTerminal { .. } | AddPane { .. })
        {
            self.server_focus = shown;
            self.client.send(ClientMsg::Layout(Focus { pane: shown }));
        }
        self.follow |= matches!(op, Split { .. } | Open { .. } | OpenTask { .. } | OpenSubagent { .. } | OpenReview { .. } | OpenBot { .. }
            | RunCode { .. } | AddAgent { .. } | AddTerminal { .. } | AddPane { .. } | ShellTab { .. });
    }

    /// The main area to send with an op that may split: none in tab view (see `LayoutOp`).
    fn split_area(&self) -> Option<(f32, f32)> {
        (!self.tabbed).then_some(self.layout.area)
    }

    /// Shows the pane one step back (or forward) in `history`.
    pub(super) fn navigate(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.layout.focused().0;
        let panes = self.layout.all();
        let open = |pane| panes.iter().any(|p| p.1 == pane);
        let to = match back {
            true => self.history.back(current, open),
            false => self.history.forward(current, open),
        };
        let Some(pane) = to else { return };
        self.focus_on(pane, window, cx);
    }

    /// Shows `pane`, on whichever tab holds it, recording where the window was in `history`.
    pub(super) fn show_pane(&mut self, pane: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.history.leave(self.layout.focused().0);
        self.focus_on(pane, window, cx);
    }

    fn focus_on(&mut self, pane: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabbed {
            if self.layout.tab().root.contains(pane) { return self.show_tab_pane(pane, window, cx) }
            self.shown = Some(pane);
        }
        self.layout.focus(pane);
        self.client.send(ClientMsg::Layout(LayoutOp::Focus { pane }));
        self.sync_views(window, cx);
    }

    fn open(&mut self, task: Option<&Path>, content: Content, _window: &mut Window, _cx: &mut Context<Self>) {
        self.send_layout(LayoutOp::Open {
            task: task.map(Path::to_path_buf),
            content,
            area: self.split_area(),
        });
    }

    fn split(&mut self, dir: Dir, _window: &mut Window, _cx: &mut Context<Self>) {
        self.send_layout(LayoutOp::Split { dir, area: self.split_area() });
    }

    fn choose(&mut self, pane: u64, agent: Option<Agent>, _window: &mut Window, _cx: &mut Context<Self>) {
        self.send_layout(LayoutOp::Choose { pane, agent });
    }

    fn shell_tab(&mut self, machine: Option<String>, _window: &mut Window, _cx: &mut Context<Self>) {
        self.send_layout(LayoutOp::ShellTab { machine });
    }

    fn add_terminal(&mut self, task: PathBuf, _window: &mut Window, _cx: &mut Context<Self>) {
        self.send_layout(LayoutOp::AddTerminal { task, area: self.split_area() });
    }

    fn add_pane(&mut self, task: PathBuf, _window: &mut Window, _cx: &mut Context<Self>) {
        self.send_layout(LayoutOp::AddPane { task, area: self.split_area() });
    }

    fn open_task(&mut self, task: PathBuf, _window: &mut Window, _cx: &mut Context<Self>) {
        self.send_layout(LayoutOp::OpenTask { task, area: self.split_area() });
    }

    fn add_agent(&mut self, task: PathBuf, agent: Option<Agent>, _window: &mut Window, _cx: &mut Context<Self>) {
        self.send_layout(LayoutOp::AddAgent { task, agent, area: self.split_area() });
    }

    pub fn open_subagent(&mut self, session: &str, tool: &str, _window: &mut Window, _cx: &mut Context<Self>) {
        self.send_layout(LayoutOp::OpenSubagent {
            session: session.into(),
            tool: tool.into(),
            area: self.split_area(),
        });
    }

    /// Opens (or updates the turn filter of) `session`'s Review pane beside its chat. An open pane
    /// takes the turn from the layout that comes back: one already on its way still has the old one.
    pub fn open_review(
        &mut self,
        session: &str,
        turn: Option<String>,
        focus_file: Option<String>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(rv) = self.review_views.get(session).cloned() {
            rv.update(cx, |r, cx| r.focus_file(focus_file, cx));
        } else if let Some(path) = focus_file {
            self.pending_review_focus.insert(session.to_string(), path);
        }
        self.send_layout(LayoutOp::OpenReview {
            session: session.into(),
            turn,
            area: self.split_area(),
        });
    }

    pub fn review_comments(&self, session: &str) -> &[ReviewComment] {
        self.review_comments.get(session).map_or(&[], Vec::as_slice)
    }

    pub fn add_or_update_review_comment(&mut self, session: &str, comment: ReviewComment, cx: &mut Context<Self>) {
        let list = self.review_comments.entry(session.to_string()).or_default();
        if let Some(existing) = list.iter_mut().find(|c| c.id == comment.id) {
            *existing = comment;
        } else {
            list.push(comment);
        }
        self.notify_review_session(session, cx);
    }

    pub fn delete_review_comment(&mut self, session: &str, id: &str, cx: &mut Context<Self>) {
        if let Some(list) = self.review_comments.get_mut(session) {
            list.retain(|c| c.id != id);
            if list.is_empty() {
                self.review_comments.remove(session);
            }
        }
        self.notify_review_session(session, cx);
    }

    pub fn clear_review_comments(&mut self, session: &str, cx: &mut Context<Self>) {
        self.review_comments.remove(session);
        self.notify_review_session(session, cx);
    }

    /// Sends `session`'s draft comments as a message of their own; `transcript` is the session's
    /// and `queue` as in `message_line`.
    pub fn send_review_comments(&mut self, session: &str, transcript: &Transcript, queue: bool, cx: &mut Context<Self>) {
        let comments = self.review_comments(session);
        if comments.is_empty() { return }
        let line = self.message_line(session, transcript, &review::format_comments(comments), &[], queue);
        if self.send(session, line, false, cx).is_ok() {
            self.review_comments.remove(session);
            self.notify_review_session(session, cx);
        }
    }

    fn notify_review_session(&self, session: &str, cx: &mut Context<Self>) {
        // By id: the view that changed the comments is being updated, so it can't be updated here.
        let views = [self.chats.get(session).map(Entity::entity_id), self.review_views.get(session).map(Entity::entity_id)];
        for id in views.into_iter().flatten() { App::notify(cx, id) }
        cx.notify();
    }

    /// Runs a code block's `code` in a shell split beside `session`'s chat (see `LayoutOp::RunCode`).
    pub fn run_code(&mut self, session: String, code: String) {
        self.send_layout(LayoutOp::RunCode { session, code, area: self.split_area() });
    }

    pub(super) fn close(&mut self, what: Closing, confirmed: bool, window: &mut Window, cx: &mut Context<Self>) {
        let panes = match what {
            Closing::Pane => vec![self.layout.focused()],
            Closing::Tab => {
                let mut p = Vec::new();
                self.layout.tab().root.panes(&mut p);
                p
            }
        };
        let chats: Vec<String> = panes
            .iter()
            .filter_map(|p| match &p.1 { Content::Chat(id) => Some(id.clone()), _ => None })
            .collect();
        if !confirmed && chats.iter().any(|id| self.word(id) == "working") {
            self.closing = Some(what);
            window.focus(&self.focus, cx);
            return cx.notify();
        }
        if self.closing.is_some() {
            let gone = Leaving { closing: self.closing.take(), ..Default::default() };
            self.leave(gone, window, cx);
        }
        if self.tabbed && what == Closing::Pane {
            let mut panes = Vec::new();
            self.layout.tab().root.panes(&mut panes);
            let i = panes.iter().position(|p| p.0 == self.layout.tab().focus).unwrap_or(0);
            self.shown = panes.get(i + 1).or(i.checked_sub(1).and_then(|j| panes.get(j))).map(|p| p.0);
        }
        self.send_layout(LayoutOp::Close { what });
        cx.notify();
    }

    fn command_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        let m = k.modifiers;
        if !self.sudo_requests.is_empty() {
            cx.stop_propagation();
            return;
        }
        if k.key == "escape" && cx.has_active_drag() {
            cx.stop_active_drag(window);
            self.drop_at = None;
            if let Some(prev) = self.sidebar_drag.take() {
                self.sidebar_width = prev;
            }
        } else if self.sidebar_over && k.key == "escape" {
            self.sidebar_over = false;
        } else if self.bot_open && k.key == "escape" {
            self.adding_bot(false, window, cx);
        } else if self.issue_task.is_some() && k.key == "escape" {
            self.editing_issue(None, window, cx);
        } else if self.renaming.is_some() {
            if k.key != "escape" { return }
            self.renaming(None, window, cx);
        } else if self.automation_edit.is_some() {
            if k.key != "escape" { return }
            self.edit_automation(None, window, cx);
        } else if self.modal.is_some() && self.picker.is_none() && k.key == "escape" {
            self.close_modal(window, cx);
        } else if !self.images.is_empty() {
            if k.key == "escape" {
                self.close_image(window, cx)
            } else if !self.image_view.key(&k.key) && let Some(c) = &k.key_char {
                self.image_view.key(c);
            }
        } else if let Some(what) = self.closing {
            match k.key.as_str() {
                "escape" => self.cancel_closing(window, cx),
                "enter" => self.close(what, true, window, cx),
                _ => {}
            }
        } else if let Some((task, leftovers)) = self.removing.clone() {
            match k.key.as_str() {
                "escape" => self.cancel_removing(window, cx),
                "enter" => self.remove_task(task, !leftovers.is_empty(), window, cx),
                _ => {}
            }
        } else if let Some(name) = self.removing_bot.clone() {
            match k.key.as_str() {
                "escape" => self.cancel_removing_bot(window, cx),
                "enter" => self.remove_bot(name, window, cx),
                _ => {}
            }
        } else if self.new_task.is_some() {
            return;
        } else if let Some(act @ (Act::Palette | Act::ZoomIn | Act::ZoomOut | Act::ZoomReset)) = actions::chord(&actions::stroke(k)) {
            self.run(act, Target::Focused, window, cx);
        } else if self.picker.is_some() || self.modal.is_some() {
            return;
        } else if self.resizing {
            match actions::after_prefix(&k.key, false, false) {
                Some(Act::FocusLeft) => self.send_layout(LayoutOp::Resize { dir: Dir::Right, delta: -0.05 }),
                Some(Act::FocusRight) => self.send_layout(LayoutOp::Resize { dir: Dir::Right, delta: 0.05 }),
                Some(Act::FocusUp) => self.send_layout(LayoutOp::Resize { dir: Dir::Down, delta: -0.05 }),
                Some(Act::FocusDown) => self.send_layout(LayoutOp::Resize { dir: Dir::Down, delta: 0.05 }),
                _ => self.resizing = false,
            }
        } else if self.prefix {
            self.prefix = false;
            let act = actions::after_prefix(&k.key, m.shift, m.control);
            if act == Some(Act::Background) && let Some(address) = self.focused_terminal() {
                // As in tmux: the prefix twice sends one ctrl+b to the terminal.
                let event = TermKeyEvent {
                    key: "b".into(),
                    key_char: None,
                    mods: TermMods { ctrl: true, ..Default::default() },
                    is_held: false,
                };
                self.client.send(ClientMsg::TermKey { address, event });
            } else if let Some(act) = act {
                self.run(act, Target::Focused, window, cx);
            } else if !m.shift && k.key.len() == 1 && ("1"..="9").contains(&k.key.as_str()) {
                self.step_task(0, Some(k.key.parse::<usize>().unwrap() - 1), window, cx);
            }
        } else if m.control && !m.shift && !m.alt && k.key == "b" {
            self.prefix = true;
        } else if let Some(Content::Empty) = self.active()
            && self.issue_task.is_none()
            && !self.bot_open
            && let Some(act) = if k.key == "escape" {
                Some(Act::ClosePane)
            } else {
                k.key.parse::<usize>().ok().filter(|_| !m.modified())
                    .and_then(|n| self.chooser_options().get(n.wrapping_sub(1)).copied())
            }
        {
            self.run(act, Target::Focused, window, cx);
        } else {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    pub fn session_view(&self, id: &str) -> Option<&SessionView> {
        self.sessions.iter().find(|s| s.session.id == id)
    }

    pub(crate) fn session_repos(&self, session_id: &str) -> Vec<RepoStatus> {
        let Some(folder) = self.session(session_id).map(|s| s.folder()) else {
            return vec![];
        };
        self.reviews.get(folder).cloned().unwrap_or_default()
    }

    pub fn session(&self, id: &str) -> Option<&Session> {
        self.session_view(id).map(|sv| &sv.session)
    }

    /// The chat whose id starts with `prefix`, as hc names its terminal (see `chat_view::peer`).
    pub(crate) fn session_by_prefix(&self, prefix: &str) -> Option<&Session> {
        self.sessions.iter().map(|sv| &sv.session).find(|s| s.id.starts_with(prefix))
    }

    /// A bot's avatar, when it has one that decodes.
    pub(crate) fn avatar(&self, bot: &str) -> Option<Arc<Image>> {
        self.avatars.get(bot).cloned()
    }

    pub fn status(&self, s: &Session) -> Status {
        let status = Status::of(self.word(&s.id));
        match self.terminals.get(&s.id) {
            Some(t) => unless_seen(
                status,
                t,
                s.seen.as_ref().filter(|(a, _)| *a == t.address).map(|(_, turn)| *turn),
            ),
            None => status,
        }
    }

    pub fn terminal_status(&self, t: &TerminalInfo) -> Status {
        unless_seen(Status::of(t.word()), t, self.layout.seen.get(&t.address).copied())
    }

    fn sync_viewing(&mut self, active: bool) {
        if !self.connected {
            return;
        }
        let next = active.then(|| self.selected()).flatten();
        if self.reported_viewing.as_ref() != Some(&next) {
            self.reported_viewing = Some(next.clone());
            self.client.send(ClientMsg::SetViewing { session: next });
        }
    }

    fn sync_badge(&mut self) {
        let Some(set_badge) = &self.hooks.set_badge else { return };
        let ([blocked, done, _], _) = self.counts();
        let count = (blocked + done) as u32;
        if self.last_badge != Some(count) {
            self.last_badge = Some(count);
            (set_badge)(count);
        }
    }

    fn mark_seen(&mut self, active: bool) {
        if !active { return }
        let Some(focused) = self.active() else { return };
        match &focused {
            Content::Chat(id) => {
                let Some(t) = self.terminals.get(id).filter(|t| t.word() == "done") else { return };
                if self.session(id).and_then(|s| s.seen.as_ref()) != Some(&(t.address.clone(), t.turn)) {
                    self.send_layout(LayoutOp::MarkSeen { content: focused });
                }
            }
            Content::Terminal { address, .. } => {
                let Some(t) = self.others.iter().find(|t| t.address == *address && t.word() == "done") else { return };
                if self.layout.seen.get(address) != Some(&t.turn) {
                    self.send_layout(LayoutOp::MarkSeen { content: focused });
                }
            }
            _ => {}
        }
    }

    pub fn word(&self, id: &str) -> &str {
        match self.terminals.get(id) {
            Some(t) if t.live() => t.word(),
            _ if self.session_view(id).is_some_and(|s| s.starting) => "working",
            _ if self.session(id).is_some_and(|s| s.title.is_empty()) => "new",
            _ => "ended",
        }
    }

    fn live_or_starting(&self, id: &str) -> bool {
        self.session_view(id).is_some_and(|s| s.starting)
            || self.terminals.get(id).is_some_and(|t| t.live())
    }

    pub(crate) fn has_transcript(&self, id: &str) -> bool {
        self.session_view(id).is_some_and(|s| s.has_transcript)
    }

    pub fn in_status(&self, status: Status) -> impl Iterator<Item = &SessionView> {
        self.sessions.iter().filter(move |s| !s.session.archived && self.status(&s.session) == status)
    }

    pub fn counts(&self) -> ([usize; 3], usize) {
        let (mut n, mut all) = ([0; 3], 0);
        for sv in self.sessions.iter().filter(|s| !s.session.archived) {
            all += 1;
            if let Some(i) = Status::URGENT.iter().position(|u| *u == self.status(&sv.session)) {
                n[i] += 1;
            }
        }
        (n, all)
    }

    pub(crate) fn select(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let task = self.session(id).map(|s| s.folder().to_path_buf());
        self.open(task.as_deref(), Content::Chat(id.to_string()), window, cx);
    }

    /// The line that gives `session`'s agent `text` and `images`. With `queue`, while the agent
    /// works, its bridge holds the message until the turn ends (see `bridge::release`), unless
    /// `transcript`, the session's, says that bridge cannot (`bridge_queues`).
    pub fn message_line(&self, session: &str, transcript: &Transcript, text: &str, images: &[(String, Vec<u8>)], queue: bool) -> String {
        if queue && transcript.bridge_queues && Status::of(self.word(session)) == Status::Working {
            serde_json::json!({"type": "waddle_queue", "message": user_message(text, images)}).to_string()
        } else if images.is_empty() {
            text.to_string()
        } else {
            image_message(text, images)
        }
    }

    pub fn send(&mut self, id: &str, line: String, force: bool, cx: &mut Context<Self>) -> Result<(), String> {
        if !self.connected {
            let e = "Not connected to waddle serve; message was not sent".to_string();
            self.error = Some(e.clone());
            cx.notify();
            return Err(e);
        }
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
        self.client.send(ClientMsg::SendMessage { session: id.to_string(), line, force });
        Ok(())
    }

    pub fn set_option(&mut self, id: &str, option: SessionOption, value: Option<String>, _cx: &mut Context<Self>) {
        self.client.send(ClientMsg::SetSessionOption { session: id.to_string(), option, value });
    }

    pub fn cycle_mode(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(s) = self.session(id) else { return };
        let next = s.agent.next_mode(s.mode.as_deref());
        self.set_option(id, SessionOption::Mode, next, cx);
    }

    pub fn interrupt(&mut self, id: &str, _cx: &mut Context<Self>) {
        self.client.send(ClientMsg::Interrupt { session: id.to_string() });
    }

    /// Moves what claude's turn waits on to the background, as Claude Code's ctrl+b does
    /// (`background_tasks`): the command `tool` started, or every running command and subagent.
    pub fn background(&mut self, id: &str, tool: Option<&str>, cx: &mut Context<Self>) {
        let mut request = serde_json::json!({"subtype": "background_tasks"});
        if let Some(tool) = tool { request["tool_use_id"] = tool.into() }
        let line = serde_json::json!({"type": "control_request", "request_id": crate::platform::new_uuid(), "request": request}).to_string();
        self.send(id, line, true, cx).ok();
    }

    pub fn resume(&mut self, id: &str, _cx: &mut Context<Self>) {
        self.client.send(ClientMsg::Resume { session: id.to_string() });
    }

    fn end(&mut self, id: &str, _cx: &mut Context<Self>) {
        self.client.send(ClientMsg::End { session: id.to_string() });
    }

    fn archive(&mut self, id: &str, _cx: &mut Context<Self>) {
        self.client.send(ClientMsg::Archive { session: id.to_string() });
    }

    fn unarchive(&mut self, id: &str, _window: &mut Window, _cx: &mut Context<Self>) {
        self.client.send(ClientMsg::Unarchive { session: id.to_string() });
    }

    pub(crate) fn open_bot(&mut self, name: &str, _window: &mut Window, _cx: &mut Context<Self>) {
        self.send_layout(LayoutOp::OpenBot { name: name.to_string(), area: self.split_area() });
    }

    fn remove_bot(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.client.send(ClientMsg::RemoveBot { name });
        self.cancel_removing_bot(window, cx);
    }

    fn create_bot(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let name = self.bot_name.read(cx).value().trim().to_string();
        self.bot_error = None;
        self.bot_open = false;
        self.history.leave(self.layout.focused().0);
        self.client.send(ClientMsg::CreateBot {
            name,
            agent: self.bot_agent,
            machine: self.bot_machine.clone(),
            area: self.layout.area,
        });
        cx.notify();
    }

    pub(super) fn tab_machine(&self) -> Option<&str> {
        if let Some(task) = self.layout.tab().task.as_deref() {
            return waddle_protocol::time::split_machine(task).0;
        }
        fn collect<'a>(node: &'a waddle_protocol::layout::Node, app: &'a Waddle, found: &mut Option<Option<&'a str>>) -> bool {
            match node {
                waddle_protocol::layout::Node::Split { first, second, .. } => {
                    collect(first, app, found) && collect(second, app, found)
                }
                waddle_protocol::layout::Node::Pane { content, .. } => {
                    let machine = match content {
                        Content::Chat(id) | Content::Subagent { session: id, .. } | Content::Review { session: id, .. } => {
                            app.session(id).map(|s| s.machine())
                        }
                        Content::Terminal { address, .. } => Some(address.split_once('/').map(|(m, _)| m)),
                        Content::Empty | Content::Todos => None,
                    };
                    let Some(m) = machine else { return true };
                    match *found {
                        None => { *found = Some(m); true }
                        Some(prev) => prev == m,
                    }
                }
            }
        }
        let mut found = None;
        if collect(&self.layout.tab().root, self, &mut found) {
            found.flatten()
        } else {
            None
        }
    }

    pub(super) fn machine_home(&self, machine: &str) -> Option<&Path> {
        self.machines
            .iter()
            .find(|m| m.name == machine)
            .and_then(|m| m.home.as_deref())
    }

    pub(super) fn bot_machines(&self) -> Vec<Option<String>> {
        let mut out = Vec::new();
        if self.has_any_agent_on(None) {
            out.push(None);
        }
        for m in &self.machines {
            if m.error.is_none() && m.bots_dir.is_some() && !m.agents.is_empty() {
                out.push(Some(m.name.clone()));
            }
        }
        out
    }

    pub(super) fn can_create_bot(&self) -> bool {
        !self.bot_machines().is_empty()
    }

    fn reconcile_bot_form(&mut self) {
        let choices = self.bot_machines();
        if choices.is_empty() {
            self.bot_open = false;
            self.bot_error = None;
            return;
        }
        if !choices.iter().any(|m| m == &self.bot_machine) {
            self.bot_machine = choices.into_iter().next().flatten();
        }
        if !self.has_agent_on(self.bot_machine.as_deref(), self.bot_agent) {
            self.bot_agent = self.default_agent_on(self.bot_machine.as_deref());
        }
    }

    pub(super) fn agents_on(&self, machine: Option<&str>) -> &[Agent] {
        match machine {
            None => &self.available_agents,
            Some(name) => self
                .machines
                .iter()
                .find(|m| m.name == name && m.error.is_none())
                .map(|m| m.agents.as_slice())
                .unwrap_or(&[]),
        }
    }

    pub(super) fn projects_on(&self, machine: Option<&str>) -> &[ProjectInfo] {
        match machine {
            None => &self.projects,
            Some(name) => self
                .machines
                .iter()
                .find(|m| m.name == name && m.error.is_none())
                .map(|m| m.projects.as_slice())
                .unwrap_or(&[]),
        }
    }

    /// The models `agent` last offered on `machine`, for a picker without a running chat; empty
    /// when unknown, as for Antigravity and Codex.
    pub(crate) fn last_models(&self, agent: Agent, machine: Option<&str>) -> &[(String, String)] {
        match machine {
            _ if agent != Agent::Claude => &[],
            None => &self.claude_models,
            Some(name) => self.machines.iter().find(|m| m.name == name).map_or(&[], |m| &m.claude_models),
        }
    }

    pub(super) fn has_agent_on(&self, machine: Option<&str>, agent: Agent) -> bool {
        self.agents_on(machine).contains(&agent)
    }

    /// Whether the active tab's empty pane may start `agent`: only in a task, so a chat never lands in `~`.
    pub(super) fn can_choose(&self, agent: Agent) -> bool {
        self.layout.tab().task.is_some() && self.has_agent_on(self.tab_machine(), agent)
    }

    pub(super) fn has_any_agent_on(&self, machine: Option<&str>) -> bool {
        !self.agents_on(machine).is_empty()
    }

    pub(super) fn has_any_agent_anywhere(&self) -> bool {
        !self.available_agents.is_empty()
            || self.machines.iter().any(|m| m.error.is_none() && !m.agents.is_empty())
    }

    pub(super) fn default_agent_on(&self, machine: Option<&str>) -> Agent {
        let avail = self.agents_on(machine);
        if avail.contains(&self.settings.agent) {
            self.settings.agent
        } else {
            avail.first().copied().unwrap_or(self.settings.agent)
        }
    }

    pub(super) fn adding_bot(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.bot_open = open;
        self.bot_error = None;
        if open {
            self.bot_machine = self.bot_machines().into_iter().next().flatten();
            self.bot_agent = self.default_agent_on(self.bot_machine.as_deref());
            self.bot_name.update(cx, |s, cx| { s.set_value("", window, cx); s.focus(window, cx) });
        } else {
            self.sync_views(window, cx);
        }
        cx.notify();
    }

    fn is_bot_dir(&self, path: &Path) -> bool {
        if path.starts_with(&self.bots_dir) {
            return true;
        }
        if self
            .machines
            .iter()
            .any(|m| m.bots_dir.as_deref().is_some_and(|d| path.starts_with(d)))
        {
            return true;
        }
        self.sessions
            .iter()
            .any(|sv| sv.session.bot.is_some() && sv.session.folder() == path)
    }

    fn tasks(&self) -> Vec<PathBuf> {
        let mut tasks: Vec<(u64, PathBuf)> = self
            .tasks
            .iter()
            .map(|t| (t.modified_ms, t.path.clone()))
            .collect();
        for sv in self.sessions.iter().filter(|s| !s.session.archived && s.session.bot.is_none()) {
            let at = sv.activity_ms;
            match tasks.iter_mut().find(|t| t.1 == sv.session.folder()) {
                Some(t) => t.0 = t.0.max(at),
                None => tasks.push((at, sv.session.folder().to_path_buf())),
            }
        }
        for task in self.layout.tabs.iter().filter_map(|t| t.task.as_ref()) {
            if !self.is_bot_dir(task) && !tasks.iter().any(|t| &t.1 == task) {
                tasks.push((0, task.clone()));
            }
        }
        tasks.sort_by_key(|t| std::cmp::Reverse(t.0));
        tasks.into_iter().map(|t| t.1).collect()
    }

    pub(crate) fn set_open_target(&mut self, id: &str, cx: &mut Context<Self>) {
        self.open_target = id.to_string();
        (self.hooks.save_pref)("open_folder_target", id).ok();
        cx.notify();
    }

    /// Opens a file with the program the folder buttons last opened with, at `line` in an editor.
    pub(crate) fn open_file(&self, path: &Path, line: Option<crate::platform::Line>) {
        if let Some(open) = &self.hooks.open_dir {
            (open.open)(&self.open_target, path, line);
        }
    }

    fn tab_task(&self) -> Option<PathBuf> {
        self.layout.tab().task.clone().filter(|t| !self.is_bot_dir(t))
    }

    fn step_task(&mut self, by: isize, nth: Option<usize>, _window: &mut Window, _cx: &mut Context<Self>) {
        self.send_layout(LayoutOp::StepTask { by, nth });
    }

    fn remove_task(&mut self, task: PathBuf, trash_leftovers: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.client.send(ClientMsg::RemoveTask { task, trash_leftovers });
        self.cancel_removing(window, cx);
    }

    fn repo_names(&self, task: &Path) -> Option<Vec<String>> {
        self.tasks.iter().find(|t| t.path == task).map(|t| t.repos.clone())
    }

    fn task_worktrees(&self, task: &Path) -> usize {
        self.tasks.iter().find(|t| t.path == task).map_or(0, |t| t.worktrees)
    }

    /// Draws with the settings' fonts: by name from the system's, or, with `HostHooks::fonts`,
    /// fetched again when the families change (the page loaded the first ones before connecting).
    fn apply_fonts(&mut self, cx: &mut Context<Self>) {
        let f = &self.settings.fonts;
        theme::set_font_sizes(f.code_size, f.terminal_size);
        let families = [f.ui.clone(), f.code.clone(), f.terminal.clone()];
        match &self.hooks.fonts {
            None => {
                let [ui, code, term] = families;
                theme::set_fonts(ui, code, term);
            }
            Some(hooks) => {
                if self.fonts_requested.replace(families.clone()).is_some_and(|had| had != families) {
                    (hooks.reload)();
                }
            }
        }
        theme::reapply(cx);
    }
}

fn terminal_name(session: &Session) -> String {
    match &session.bot {
        Some(bot) => format!("bot-{bot}"),
        None => format!("pd-{}", &session.id[..session.id.len().min(8)]),
    }
}

fn unless_seen(status: Status, t: &TerminalInfo, seen: Option<u64>) -> Status {
    if status == Status::Done && seen.is_some_and(|turn| turn >= t.turn) {
        Status::Idle
    } else {
        status
    }
}

/// A bot's base64 avatar as an image, when it is a PNG or JPEG that decodes.
fn decode_avatar(b64: &str) -> Option<Arc<Image>> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    let kind = ImageKind::sniff(&bytes).filter(|k| matches!(k, ImageKind::Png | ImageKind::Jpeg))?;
    image::load_from_memory(&bytes).ok()?;
    Some(crate::chat_view::to_gpui_image(&ImageBytes { kind, bytes: bytes.into() }))
}
