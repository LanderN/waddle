//! Carrying out actions on targets, menus, command palette, and confirmation overlays.

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, Side};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::prelude::*;
use gpui_kit::*;
use waddle_protocol::agent::Agent;
use waddle_protocol::layout::{Content, Dir};
use waddle_protocol::model::Closing;
use waddle_protocol::time;
use waddle_protocol::wire::{ClientMsg, LayoutOp};

use super::{Leaving, Modal, Shown, Waddle};
use crate::actions::{self, Act};
use crate::image_viewer::Spot;
use crate::motion;
use crate::theme;
use crate::ui::{self, hint, item_row, list_row};

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Focused,
    Pane(u64),
    Session(String),
    Bot(String),
    Task(PathBuf),
    Terminal(String, Option<PathBuf>),
}

pub type MenuItems = Vec<Option<(Act, Target)>>;

pub fn fill_menu(mut menu: PopupMenu, app: &WeakEntity<Waddle>, items: &MenuItems) -> PopupMenu {
    for item in items {
        let Some((act, target)) = item else { menu = menu.separator(); continue };
        let (act, target, app, menu_app) = (*act, target.clone(), app.clone(), app.clone());
        let action = actions::action(act);
        let hint = action.key.map(actions::hint);
        menu = menu.item(
            PopupMenuItem::element(move |_, cx| {
                let touch = crate::platform::is_touch(cx);
                // Open folder shows the program it opens with.
                let icon = (act == Act::OpenFolder)
                    .then(|| menu_app.upgrade().and_then(|a| a.read(cx).hooks.open_dir.as_ref().map(|d| crate::status_line::target_icon(&d.targets[0]))))
                    .flatten()
                    .unwrap_or_else(|| Icon::new(action.icon));
                item_row(icon, action.label, (!touch).then(|| hint.clone()).flatten(), touch)
            })
                .on_click(move |_, window, cx| {
                    app.update(cx, |this, cx| this.run(act, target.clone(), window, cx)).ok();
                }),
        );
    }
    menu
}

/// A terminal's right-click menu, for the pane on the current tab that shows it.
pub(crate) fn terminal_menu(mut menu: PopupMenu, app: &WeakEntity<Waddle>, address: &str, cx: &App) -> PopupMenu {
    let Some((pane, on)) = app.upgrade().and_then(|a| {
        let a = a.read(cx);
        Some((a.pane_showing(address)?, a.settings.terminal_right_click_to_pane))
    }) else { return menu };
    let (paste_app, paste_address) = (app.clone(), address.to_string());
    let paste_key = if cfg!(target_os = "macos") { "⌘V" } else { "⌃⇧V" };
    menu = menu
        .item(
            PopupMenuItem::element(move |_, cx| {
                let touch = crate::platform::is_touch(cx);
                item_row(Icon::new(IconName::ClipboardPaste), "Paste", (!touch).then(|| paste_key.to_string()), touch)
            })
            .on_click(move |_, window, cx| {
                paste_app
                    .update(cx, |this, cx| {
                        if let Some(term) = this.terms.get(&paste_address).cloned() {
                            term.update(cx, |t, cx| {
                                window.focus(&t.focus, cx);
                                t.paste_from_clipboard(cx);
                            });
                        }
                    })
                    .ok();
            }),
        )
        .separator();
    let t = Target::Pane(pane);
    let item = |act| Some((act, t.clone()));
    let mut items = vec![item(Act::SplitRight), item(Act::SplitDown), item(Act::ZoomPane)];
    if let Some(a) = app.upgrade() { items.extend(a.read(cx).fold_acts(pane).into_iter().map(item)) }
    menu = fill_menu(menu, app, &items);
    let (toggle, app2) = (Act::ToggleTerminalRightClick, app.clone());
    let action = actions::action(toggle);
    // A left check would take the place of the toggle's icon.
    menu = menu.check_side(Side::Right).item(
        PopupMenuItem::element(move |_, cx| item_row(Icon::new(action.icon), action.label, None, crate::platform::is_touch(cx)))
            .checked(on)
            .on_click(move |_, window, cx| {
                app2.update(cx, |this, cx| this.run(toggle, Target::Focused, window, cx)).ok();
            }),
    );
    fill_menu(menu.separator(), app, &vec![item(Act::ClosePane)])
}

pub struct Picker {
    query: Entity<InputState>,
    selected: usize,
    scroll: ScrollHandle,
    _sub: Subscription,
}

impl Picker {
    /// Selects row `i` and scrolls the list to keep it in view: every child of the list is a row.
    fn select(&mut self, i: usize) {
        self.selected = i;
        self.scroll.scroll_to_item(i);
    }
}

#[derive(Clone)]
struct Pick {
    label: String,
    hint: Option<String>,
    /// What a task or pane is ("Task", "Terminal"…), shown on the right on touch too.
    kind: Option<&'static str>,
    /// More text the query matches besides `label`, lowercased (a task's repos, branches, issue).
    keys: String,
    run: PickRun,
}

impl Pick {
    fn new(label: String, hint: Option<String>, run: PickRun) -> Self {
        Pick { label, hint, kind: None, keys: String::new(), run }
    }

    fn matches(&self, query: &str) -> bool {
        self.label.to_lowercase().contains(query) || self.keys.contains(query)
    }
}

/// What the rename dialog renames.
pub(super) enum Renaming {
    /// A chat, by session id.
    Chat(String),
    Task(PathBuf),
}

#[derive(Clone)]
enum PickRun {
    Act(Act),
    ShellTab(Option<String>),
    Task(PathBuf),
    Pane(u64),
}

impl Waddle {
    pub(super) fn session_acts(&self, id: &str) -> Vec<Act> {
        let Some(s) = self.session(id) else { return vec![] };
        let mut acts = vec![];
        if self.word(id) == "working" { acts.push(Act::Interrupt) }
        if self.live_or_starting(id) { acts.push(Act::End) }
        else if self.has_transcript(id) { acts.push(Act::Resume) }
        if s.can_switch_mode() { acts.push(if s.cli { Act::SwitchToChat } else { Act::SwitchToCli }) }
        // A bot's transcript, which the pane reads whole, only ever grows.
        if !s.cli && s.bot.is_none() { acts.push(Act::Review) }
        acts.push(Act::Rename);
        if s.bot.is_some() {
            acts.push(Act::OpenMemory);
        } else {
            acts.push(Act::Archive);
        }
        acts
    }

    pub fn run(&mut self, act: Act, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        // Before the focus moves to the pane, which would open it.
        if matches!(act, Act::FoldPane | Act::OpenPane) {
            let pane = if let Target::Pane(id) = target { id } else { self.layout.tab().focus };
            return self.toggle_fold(pane, window, cx);
        }
        if let Target::Pane(id) = target
            && self.layout.tab().focus != id
        {
            if self.tabbed {
                self.show_tab_pane(id, window, cx);
            } else {
                self.layout.focus(id);
                self.send_layout(LayoutOp::Focus { pane: id });
                self.sync_views(window, cx);
            }
        }
        let session = match &target {
            Target::Session(id) => Some(id.clone()),
            Target::Bot(name) => {
                let bot = self.bots.iter().find(|b| b.name == *name);
                self.sessions
                    .iter()
                    .rev()
                    .find(|sv| {
                        sv.session.bot.as_deref() == Some(name)
                            && !sv.session.archived
                            && bot.is_none_or(|b| sv.session.machine() == b.machine.as_deref())
                    })
                    .map(|sv| sv.session.id.clone())
            }
            Target::Focused | Target::Pane(_) => self.selected(),
            _ => None,
        };
        let task = match &target {
            Target::Task(t) => Some(t.clone()),
            _ => self.tab_task(),
        };
        match act {
            Act::NewTask => { self.sidebar_over = false; self.new_task(window, cx) }
            Act::NewBot => self.adding_bot(true, window, cx),
            Act::Palette => { self.sidebar_over = false; self.toggle_picker(window, cx) }
            Act::TogglePush => {
                self.sidebar_over = false;
                if let Some(push) = &self.hooks.push {
                    (push.toggle)();
                }
            }
            Act::ToggleAgentCli => {
                self.sidebar_over = false;
                self.client.send(ClientMsg::SetAgentCli { on: !self.settings.agent_cli });
            }
            Act::ToggleAutoResume => {
                self.sidebar_over = false;
                self.client.send(ClientMsg::SetAutoResume { on: !self.settings.auto_resume });
            }
            Act::ToggleTerminalRightClick => {
                self.client.send(ClientMsg::SetTerminalRightClick { on: !self.settings.terminal_right_click_to_pane });
            }
            Act::ZoomIn | Act::ZoomOut | Act::ZoomReset => {
                self.sidebar_over = false;
                let next = match act {
                    Act::ZoomIn => theme::scale() + 0.1,
                    Act::ZoomOut => theme::scale() - 0.1,
                    _ => 1.,
                };
                let applied = theme::set_scale(next, cx);
                if let Err(e) = (self.hooks.save_pref)("ui_scale", &format!("{applied:.2}")) {
                    self.error = Some(format!("settings: {e}"));
                }
            }
            Act::SplitRight => self.split(Dir::Right, window, cx),
            Act::ShellTab => self.shell_tab(None, window, cx),
            // The tab's own folder, a bot's included, so the pane opens beside its chat.
            Act::Todos => self.open(self.layout.tab().task.clone().as_deref(), Content::Todos, window, cx),
            Act::Review => if let Some(id) = session { self.open_review(&id, None, None, window, cx) },
            Act::Automations => self.open_modal(Modal::Automations, window, cx),
            Act::Settings => self.open_modal(Modal::Settings, window, cx),
            Act::UpdateAgents => {
                self.client.send(ClientMsg::UpdateAgent { agent: None });
                self.open_modal(Modal::Settings, window, cx);
            }
            Act::SplitDown => self.split(Dir::Down, window, cx),
            Act::ChooseChat | Act::ChooseAntigravity | Act::ChooseCodex | Act::ChooseTerminal => {
                if let (pane, Content::Empty) = self.layout.focused() {
                    let agent = match act {
                        Act::ChooseChat => Some(Agent::Claude),
                        Act::ChooseAntigravity => Some(Agent::Antigravity),
                        Act::ChooseCodex => Some(Agent::Codex),
                        _ => None,
                    };
                    if agent.is_none_or(|a| self.can_choose(a)) {
                        self.choose(pane, agent, window, cx);
                    }
                }
            }
            Act::ClosePane => self.close(Closing::Pane, false, window, cx),
            Act::FoldPane | Act::OpenPane => {}
            Act::KeepOpen | Act::LetFold => self.send_layout(LayoutOp::Pin { pane: self.layout.tab().focus, on: act == Act::KeepOpen }),
            Act::ZoomPane => {
                let focus = self.layout.tab().focus;
                if self.active().is_none() { self.focus_on(focus, window, cx) }
                self.zoomed = if self.zoomed == Some(focus) { None } else { Some(focus) };
            }
            Act::ToggleSidebar => self.toggle_sidebar(window, cx),
            // Tab view has no directions: left and up show the tab before, right and down the next.
            Act::FocusLeft | Act::FocusUp if self.tabbed => self.step_tab_pane(-1, window, cx),
            Act::FocusRight | Act::FocusDown if self.tabbed => self.step_tab_pane(1, window, cx),
            Act::FocusLeft => self.send_layout(LayoutOp::FocusToward { dx: -1., dy: 0. }),
            Act::FocusRight => self.send_layout(LayoutOp::FocusToward { dx: 1., dy: 0. }),
            Act::FocusUp => self.send_layout(LayoutOp::FocusToward { dx: 0., dy: -1. }),
            Act::FocusDown => self.send_layout(LayoutOp::FocusToward { dx: 0., dy: 1. }),
            Act::ResizeMode => self.resizing = true,
            Act::NextTab => self.step_task(1, None, window, cx),
            Act::PrevTab => self.step_task(-1, None, window, cx),
            Act::Back => self.navigate(true, window, cx),
            Act::Forward => self.navigate(false, window, cx),
            Act::CloseTab => self.close(Closing::Tab, false, window, cx),
            Act::NewPane => if let Some(t) = task { self.add_pane(t, window, cx) },
            Act::OpenFolder => if let (Some(t), Some(open)) = (task, self.hooks.open_dir.clone())
                && waddle_protocol::time::split_machine(&t).0.is_none()
            {
                (open.open)("files", &t, None);
            },
            Act::AddAgent => if let Some(t) = task
                && self.has_any_agent_on(waddle_protocol::time::split_machine(&t).0)
            {
                self.add_agent(t, None, window, cx);
            },
            Act::AddClaude => if let Some(t) = task
                && self.has_agent_on(waddle_protocol::time::split_machine(&t).0, Agent::Claude)
            {
                self.add_agent(t, Some(Agent::Claude), window, cx);
            },
            Act::AddAntigravity => if let Some(t) = task
                && self.has_agent_on(waddle_protocol::time::split_machine(&t).0, Agent::Antigravity)
            {
                self.add_agent(t, Some(Agent::Antigravity), window, cx);
            },
            Act::AddCodex => if let Some(t) = task
                && self.has_agent_on(waddle_protocol::time::split_machine(&t).0, Agent::Codex)
            {
                self.add_agent(t, Some(Agent::Codex), window, cx);
            },
            Act::AddTerminal => if let Some(t) = task { self.add_terminal(t, window, cx) },
            Act::RemoveTask => if let Some(t) = task {
                self.removing = Some((t, Vec::new()));
                window.focus(&self.focus, cx);
            },
            Act::StartTimer => {
                let target = match &target {
                    Target::Bot(name) => self.bots.iter().find(|b| b.name == *name).and_then(|b| b.timer.clone()),
                    _ => task.as_deref().and_then(|t| self.task_target(t)),
                };
                if let Some(t) = target { self.start_timer(t) }
            }
            Act::StopTimer => self.stop_timer(),
            Act::SetIssue => if let Some(t) = task { self.editing_issue(Some(t), window, cx) },
            Act::RemoveBot => if let Target::Bot(name) = target {
                self.removing_bot = Some(name);
                window.focus(&self.focus, cx);
            },
            Act::OpenMemory => if let Some(s) = session.as_deref().and_then(|id| self.session(id))
                && let Some(bot) = &s.bot
            {
                (self.hooks.open_memory)(bot, &s.cwd.join("MEMORY.md"));
            },
            Act::Open => match target {
                Target::Session(id) => self.select(&id, window, cx),
                Target::Bot(name) => self.open_bot(&name, window, cx),
                Target::Task(t) => self.open_task(t, window, cx),
                Target::Terminal(address, task) => self.open(
                    task.as_deref(),
                    Content::Terminal { address, owned: false, split: false },
                    window,
                    cx,
                ),
                Target::Focused | Target::Pane(_) => {}
            },
            Act::Interrupt => if let Some(id) = session { self.interrupt(&id, cx) },
            Act::Background => if let Some(id) = session.filter(|id| self.word(id) == "working"
                && self.session(id).is_some_and(|s| s.agent == Agent::Claude && !s.cli)) { self.background(&id, None, cx) },
            Act::End => if let Some(id) = session { self.end(&id, cx) },
            Act::Resume => if let Some(id) = session { self.resume(&id, cx) },
            Act::SwitchToCli | Act::SwitchToChat => if let Some(id) = session {
                self.client.send(ClientMsg::SwitchMode { session: id, cli: act == Act::SwitchToCli });
            },
            Act::Rename => match target {
                Target::Task(t) => self.renaming(Some(Renaming::Task(t)), window, cx),
                _ => if let Some(id) = session { self.renaming(Some(Renaming::Chat(id)), window, cx) },
            },
            Act::Archive => if let Some(id) = session { self.archive(&id, cx) },
        }
        cx.notify();
    }

    fn toggle_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.is_some() { return self.close_picker(window, cx) }
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Search actions, tasks and panes"));
        let sub = cx.subscribe_in(&query, window, |this: &mut Self, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => {
                if let Some(p) = &mut this.picker { p.select(0) }
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.pick(None, window, cx),
            _ => {}
        });
        query.update(cx, |s, cx| s.focus(window, cx));
        self.picker = Some(Picker { query, selected: 0, scroll: ScrollHandle::new(), _sub: sub });
        cx.notify();
    }

    fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gone = Leaving { picker: self.picker.take(), ..Default::default() };
        self.leave(gone, window, cx);
        self.sync_views(window, cx);
    }

    pub(super) fn cancel_removing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gone = Leaving { removing: self.removing.take(), ..Default::default() };
        self.leave(gone, window, cx);
        self.sync_views(window, cx);
    }

    pub(super) fn cancel_removing_bot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gone = Leaving { removing_bot: self.removing_bot.take(), ..Default::default() };
        self.leave(gone, window, cx);
        self.sync_views(window, cx);
    }

    pub(super) fn cancel_closing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gone = Leaving { closing: self.closing.take(), ..Default::default() };
        self.leave(gone, window, cx);
        self.sync_views(window, cx);
    }

    fn palette_items(&self) -> Vec<Pick> {
        let mut acts = vec![];
        if self.has_any_agent_anywhere() {
            acts.push(Act::NewTask);
        }
        if self.can_create_bot() {
            acts.push(Act::NewBot);
        }
        if self.hooks.push.is_some() {
            acts.push(Act::TogglePush);
        }
        acts.extend([Act::ToggleAgentCli, Act::ToggleAutoResume]);
        if !self.available_agents.is_empty() {
            acts.push(Act::UpdateAgents);
        }
        acts.extend([
            Act::Settings, Act::Todos, Act::Automations, Act::ZoomIn, Act::ZoomOut, Act::ZoomReset,
            Act::ShellTab, Act::SplitRight, Act::SplitDown, Act::ClosePane, Act::ZoomPane,
            Act::FocusLeft, Act::FocusRight, Act::FocusUp, Act::FocusDown, Act::ResizeMode,
            Act::NextTab, Act::PrevTab, Act::Back, Act::Forward, Act::CloseTab,
        ]);
        acts.extend(self.fold_acts(self.layout.tab().focus));
        if let Some(task) = self.tab_task() {
            let machine = waddle_protocol::time::split_machine(&task).0;
            acts.push(Act::NewPane);
            if self.hooks.open_dir.is_some() && machine.is_none() {
                acts.push(Act::OpenFolder);
            }
            if self.has_any_agent_on(machine) {
                acts.push(Act::AddAgent);
            }
            if self.has_agent_on(machine, Agent::Claude) {
                acts.push(Act::AddClaude);
            }
            if self.has_agent_on(machine, Agent::Antigravity) {
                acts.push(Act::AddAntigravity);
            }
            if self.has_agent_on(machine, Agent::Codex) {
                acts.push(Act::AddCodex);
            }
            acts.extend([Act::AddTerminal, Act::RemoveTask]);
        }
        if let Some(id) = self.selected() {
            acts.extend(self.session_acts(&id));
        }
        let mut picks: Vec<Pick> = acts
            .into_iter()
            .map(|act| {
                let a = actions::action(act);
                let hint = if act == Act::TogglePush {
                    self.hooks.push.as_ref().map(|p| if (p.is_subscribed)() { "On" } else { "Off" }.to_string())
                } else if act == Act::ToggleAgentCli {
                    Some(if self.settings.agent_cli { "On" } else { "Off" }.to_string())
                } else if act == Act::ToggleAutoResume {
                    Some(if self.settings.auto_resume { "On" } else { "Off" }.to_string())
                } else {
                    a.key.map(actions::hint)
                };
                Pick::new(a.label.into(), hint, PickRun::Act(act))
            })
            .collect();
        for m in &self.machines {
            picks.push(Pick::new(format!("New shell tab · {}", m.name), None, PickRun::ShellTab(Some(m.name.clone()))));
        }
        picks
    }

    /// Every task, then every pane on any tab, for the palette to find by name.
    fn search_items(&self, cx: &App) -> Vec<Pick> {
        let mut picks: Vec<Pick> = self
            .tasks()
            .into_iter()
            .map(|task| {
                let repos = self.task_repos(&task);
                let name = self.heading_name(&task, &repos);
                let label = match &name.key {
                    Some(k) => format!("{k} {}", name.name),
                    None => name.name,
                };
                let mut keys: Vec<String> = repos;
                keys.extend(self.reviews.get(&task).into_iter().flatten().filter_map(|r| r.branch.clone()));
                keys.extend(self.task_target(&task));
                keys.extend(super::sidebar::task_slug(&task, &self.home));
                keys.extend(time::split_machine(&task).0.map(String::from));
                let keys = keys.join(" ").to_lowercase();
                Pick { label, hint: None, kind: Some("Task"), keys, run: PickRun::Task(task) }
            })
            .collect();
        for (_, pane, content) in self.layout.all() {
            let kind = match &content {
                Content::Empty => continue,
                Content::Chat(_) => "Chat",
                Content::Terminal { .. } => "Terminal",
                Content::Subagent { .. } => "Subagent",
                Content::Review { .. } => "Review",
                Content::Todos => "Pane",
            };
            picks.push(Pick { kind: Some(kind), ..Pick::new(self.header_text(&content, cx), None, PickRun::Pane(pane)) });
        }
        picks
    }

    fn picks(&self, cx: &App) -> Vec<Pick> {
        let Some(p) = &self.picker else { return vec![] };
        let query = p.query.read(cx).value().to_lowercase();
        let mut all = self.palette_items();
        // Tasks and panes show only once something is typed, below the actions.
        if !query.is_empty() {
            all.extend(self.search_items(cx));
        }
        all.into_iter().filter(|i| i.matches(&query)).collect()
    }

    fn pick(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let picks = self.picks(cx);
        let Some(p) = &self.picker else { return };
        let pick = picks.get(index.unwrap_or(p.selected)).cloned();
        self.close_picker(window, cx);
        let Some(pick) = pick else { return };
        match pick.run {
            PickRun::Act(act) => self.run(act, Target::Focused, window, cx),
            PickRun::ShellTab(machine) => self.shell_tab(machine, window, cx),
            PickRun::Task(task) => self.run(Act::Open, Target::Task(task), window, cx),
            PickRun::Pane(pane) => self.show_pane(pane, window, cx),
        }
        cx.notify();
    }

    fn picker_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.picks(cx).len();
        let Some(p) = &mut self.picker else { return };
        match ev.keystroke.key.as_str() {
            "escape" => self.close_picker(window, cx),
            "down" => p.select((p.selected + 1).min(count.saturating_sub(1))),
            "up" => p.select(p.selected.saturating_sub(1)),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn removing_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (task, leftovers) = self.removing.clone()?;
        let name = super::sidebar::task_name(&task, &self.home);
        let cancel = cx.listener(|this, _: &(), window, cx| this.cancel_removing(window, cx));
        if !leftovers.is_empty() {
            return Some(dialog(
                format!("{name} still holds {}", leftovers.join(", ")),
                None,
                ("Move to trash", theme::error()),
                "Keep",
                crate::platform::is_touch(cx),
                cx.listener(move |this, _, window, cx| this.remove_task(task.clone(), true, window, cx)),
                cancel,
            ));
        }
        let chats = self
            .sessions
            .iter()
            .filter(|sv| !sv.session.archived && sv.session.folder() == task)
            .count();
        let links = self.repo_names(&task).map_or(0, |names| names.len());
        let worktrees = self.task_worktrees(&task);
        let plural = |n: usize| if n == 1 { "" } else { "s" };
        let mut parts = vec![];
        if worktrees > 0 {
            parts.push(format!("the {worktrees} worktree{} in ~/.worktrees/{}", plural(worktrees), time::path_name(&task)));
        }
        if links > 0 {
            parts.push(format!("the {links} link{}", plural(links)));
        }
        parts.push(match time::split_machine(&task) {
            (Some(m), path) => format!("the folder {} on {m}", path.display()),
            (None, _) => format!("the folder {}", time::tilde(&task, &self.home)),
        });
        let what = format!(
            "Removes {} and archives its {chats} chat{}. Branches and main checkouts stay.{}",
            parts.join(", "),
            plural(chats),
            if worktrees == 0 { "" } else { " A worktree with uncommitted changes stops it." }
        );
        let confirm = task.clone();
        Some(dialog(
            format!("Remove task {name}?"),
            Some(note(what)),
            ("Remove task", theme::error()),
            "Cancel",
            crate::platform::is_touch(cx),
            cx.listener(move |this, _, window, cx| this.remove_task(confirm.clone(), false, window, cx)),
            cancel,
        ))
    }

    pub(super) fn removing_bot_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let name = self.removing_bot.clone()?;
        let on = self
            .bots
            .iter()
            .find(|b| b.name == name)
            .and_then(|b| b.machine.as_deref())
            .map(|m| format!(" on {m}"))
            .unwrap_or_default();
        let confirm = name.clone();
        Some(dialog(
            format!("Remove bot {name}?"),
            Some(note(format!("Its folder{on} with SOUL.md and MEMORY.md moves to the trash and its chat ends."))),
            ("Remove", theme::error()),
            "Cancel",
            crate::platform::is_touch(cx),
            cx.listener(move |this, _, window, cx| this.remove_bot(confirm.clone(), window, cx)),
            cx.listener(|this, _: &(), window, cx| this.cancel_removing_bot(window, cx)),
        ))
    }

    /// Opens the rename dialog for a chat or task with its title (a task's shown name) in the
    /// field, or closes it.
    pub(super) fn renaming(&mut self, what: Option<Renaming>, window: &mut Window, cx: &mut Context<Self>) {
        let title = match &what {
            Some(Renaming::Chat(id)) => self.session(id).map(|s| s.title.clone()),
            Some(Renaming::Task(task)) => Some(self.heading_name(task, &self.task_repos(task)).name),
            None => None,
        };
        if let Some(title) = title {
            self.rename_field.update(cx, |f, cx| { f.set_value(title, window, cx); f.focus(window, cx) });
        }
        if what.is_none() {
            let gone = Leaving { renaming: self.renaming.take(), ..Default::default() };
            self.leave(gone, window, cx);
            self.sync_views(window, cx);
        }
        self.renaming = what;
        cx.notify();
    }

    /// Sends the dialog's field as its chat's title, unless empty, or as its task's title, which
    /// an empty field clears; closes the dialog.
    pub(super) fn save_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(what) = &self.renaming else { return };
        let title = self.rename_field.read(cx).value().trim().to_string();
        match what {
            Renaming::Chat(session) => if !title.is_empty() { self.client.send(ClientMsg::Rename { session: session.clone(), title }) },
            Renaming::Task(task) => if title != self.heading_name(task, &self.task_repos(task)).name {
                self.client.send(ClientMsg::SetTaskTitle { task: task.clone(), title: (!title.is_empty()).then_some(title) });
            },
        }
        self.renaming(None, window, cx);
    }

    pub(super) fn renaming_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let heading = match self.renaming.as_ref()? {
            Renaming::Chat(_) => "Rename chat",
            Renaming::Task(_) => "Rename task",
        };
        let touch = crate::platform::is_touch(cx);
        let config = self.rename_field.read(cx).text_input_configuration();
        let input = ui::field(Input::new(&self.rename_field), config, theme::CAPSULE).into_any_element();
        Some(dialog(
            heading.into(),
            Some(input),
            ("Rename", theme::primary()),
            "Cancel",
            touch,
            cx.listener(|this, _, window, cx| this.save_rename(window, cx)),
            cx.listener(|this, _: &(), window, cx| this.renaming(None, window, cx)),
        ))
    }

    pub(super) fn closing_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let what = self.closing?;
        Some(dialog(
            "An agent is still working. Close and stop it?".into(),
            None,
            ("Close", theme::error()),
            "Cancel",
            crate::platform::is_touch(cx),
            cx.listener(move |this, _, window, cx| this.close(what, true, window, cx)),
            cx.listener(|this, _: &(), window, cx| this.cancel_closing(window, cx)),
        ))
    }

    /// Opens `image` large, growing from its `spot` in a chat.
    pub fn show_image(&mut self, image: Arc<Image>, spot: Arc<Spot>, window: &mut Window, cx: &mut Context<Self>) {
        self.show_images(vec![image], spot, window, cx);
    }

    /// Opens the first of `images`, which stands at `spot`; closing it shows the next.
    pub(super) fn show_images(&mut self, images: Vec<Arc<Image>>, spot: Arc<Spot>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(first) = images.first() {
            if self.images.is_empty() && self.image_view.image() != Some(first) { self.overlays.image = Shown::default() }
            self.image_view.show(first.clone(), spot);
        }
        self.images = images;
        self.sync_views(window, cx);
    }

    pub(super) fn close_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.images.remove(0);
        self.image_view.end_drag();
        if let Some(next) = self.images.first() { self.image_view.show(next.clone(), Arc::default()) }
        self.sync_views(window, cx);
    }

    /// The image viewer, or the last image on its way back.
    pub(super) fn image_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let open = !self.images.is_empty();
        let shown = self.overlays.image.sample(open, motion::PLACE, motion::PLACE, window, cx);
        if !open && shown <= 0. {
            self.image_view.clear();
            return None;
        }
        let touch = crate::platform::is_touch(cx);
        let close = cx.listener(|this, _, window, cx| this.close_image(window, cx));
        let view = &self.image_view;
        let picture = view.picture(shown)?;
        let label = view.scale().map(|s| format!("{:.0}%", s * 100.));
        // The strip with the window buttons stays clear.
        let strip = self.frame(window) != super::frame::Frame::System;
        let overlay =
            super::frame::round_corners(div(), super::frame::corners(window, cx))
                .id("image-scrim")
                .absolute()
                .inset_0()
                .occlude()
                .p(if touch { theme::PANEL_PAD } else { theme::CARD_PAD })
                .when(strip, |d| d.pt(theme::STRIP + theme::PANE_GAP * 2.))
                .bg(theme::scrim().opacity(shown))
                .on_click(cx.listener(|this, _, window, cx| this.close_image(window, cx)))
                .child(
                    div()
                        .id("image-view")
                        .relative()
                        .size_full()
                        .when(view.pannable(), |d| d.cursor(if view.dragging() { CursorStyle::ClosedHand } else { CursorStyle::OpenHand }))
                        .child(picture)
                        .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                            // A click beside the image is the scrim's, which closes it.
                            if !this.image_view.is_over_image(ev.position) { return }
                            cx.stop_propagation();
                            if ev.click_count >= 2 {
                                this.image_view.reset();
                            } else {
                                this.image_view.start_drag(ev.position);
                            }
                            cx.notify();
                        }))
                        .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                            if ev.pressed_button != Some(MouseButton::Left) {
                                if this.image_view.dragging() {
                                    this.image_view.end_drag();
                                    cx.notify();
                                }
                            } else if this.image_view.drag_to(ev.position) {
                                cx.notify();
                            }
                        }))
                        .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| {
                            this.image_view.end_drag();
                            cx.notify();
                        }))
                        .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                            match ev.source {
                                // A one-finger drag on a touchscreen pans; a pinch zooms instead (`listen_web_pinch`).
                                ScrollSource::Touch if crate::platform::touch_pinching() => return,
                                ScrollSource::Touch => this.image_view.pan_by(ev.delta.pixel_delta(px(0.))),
                                ScrollSource::Pointer => {
                                    this.image_view.zoom_by(crate::image_viewer::scroll_factor(&ev.delta), Some(ev.position))
                                }
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }))
                        .on_pinch(cx.listener(|this, ev: &PinchEvent, _, cx| {
                            this.image_view.zoom_by(1. + ev.delta, Some(ev.position));
                            cx.notify();
                        })),
                )
                .children(label.map(|l| {
                    div()
                        .absolute()
                        .bottom(theme::PANEL_PAD)
                        .right(theme::PANEL_PAD)
                        .px(theme::TIGHT_GAP)
                        .rounded(theme::RADIUS_SM)
                        .bg(theme::selected())
                        .text_size(theme::TEXT_TINY)
                        .text_color(theme::faint())
                        .opacity(shown)
                        .child(l)
                }))
                .child(
                    div()
                        .id("image-close")
                        .absolute()
                        .top(if strip { theme::STRIP + theme::PANE_GAP * 2. } else { theme::PANEL_PAD })
                        .right(theme::PANEL_PAD)
                        .when(touch, |d| d.size(theme::TOUCH).flex().items_center().justify_center())
                        .when(!touch, |d| d.p(theme::ICON_GAP))
                        .rounded(theme::RADIUS)
                        .cursor_pointer()
                        .bg(theme::selected())
                        .opacity(shown)
                        .hover(|s| s.opacity(0.9))
                        // Else the scrim's click closes the next image too.
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(close)
                        .child(Icon::new(IconName::Close).size(if touch { theme::ICON_LG } else { theme::ICON }).text_color(theme::text())),
                );
        Some(if open { overlay.into_any_element() } else { motion::inert(overlay).into_any_element() })
    }

    pub(super) fn picker_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = self.picker.as_ref()?;
        let touch = crate::platform::is_touch(cx);
        let mut list = div()
            .id("picks")
            .min_h_0()
            .max_h(theme::LIST)
            .overflow_y_scroll()
            .track_scroll(&p.scroll)
            .flex()
            .flex_col()
            .gap(theme::ROW_GAP)
            .p(theme::LIST_PAD);
        for (i, pick) in self.picks(cx).into_iter().enumerate() {
            let on = i == p.selected;
            list = list.child(
                list_row(("pick", i), on)
                    .h(if touch { theme::TOUCH } else { theme::ROW })
                    .items_center()
                    .text_sm()
                    .on_click(cx.listener(move |this, _, window, cx| this.pick(Some(i), window, cx)))
                    .child(div().flex_1().min_w_0().truncate().text_color(theme::text()).child(pick.label))
                    .when(!touch, |d| d.when_some(pick.hint, |d, h| d.child(hint(h))))
                    .when_some(pick.kind, |d, k| d.child(hint(k))),
            );
        }
        let card = div()
            .id("picker")
            .w_full()
            .max_w(theme::MODAL)
            .max_h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .capture_key_down(cx.listener(Self::picker_key))
            .child(
                div()
                    .px(theme::PANEL_PAD)
                    .py(theme::ICON_GAP)
                    .border_b_1()
                    .border_color(theme::divider())
                    .capture_any_mouse_down({
                        let query = p.query.clone();
                        move |ev, _, cx| {
                            if ev.button == MouseButton::Left {
                                crate::platform::apply_web_text_input_config(&query.read(cx).text_input_configuration());
                            }
                        }
                    })
                    .child(
                        Input::new(&p.query)
                            .appearance(false)
                            .prefix(Icon::new(IconName::Search).size(theme::ICON).text_color(theme::faint())),
                    ),
            )
            .child(div().relative().min_h_0().flex().flex_col().child(list).child(theme::scrollbar(&p.scroll)));
        let card = ui::panel(card, theme::surface());
        Some(
            div()
                .id("picker-scrim")
                .absolute()
                .inset_0()
                .occlude()
                .pt(if touch { theme::PANEL_PAD } else { theme::MODAL_TOP })
                .px(if touch { theme::PANEL_PAD } else { theme::CONTENT_PAD })
                .pb(if touch { theme::PANEL_PAD } else { theme::CONTENT_PAD })
                .flex()
                .flex_col()
                .items_center()
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.close_picker(window, cx)))
                .child(card)
                .into_any_element(),
        )
    }
}

/// A dialog's line of text under its title.
fn note(text: String) -> AnyElement {
    div().text_sm().text_color(theme::secondary()).child(text).into_any_element()
}

/// A modal card: `title`, then `body`, then Cancel and the confirm button in its colour.
pub(super) fn dialog(
    title: String,
    body: Option<AnyElement>,
    confirm: (&'static str, Hsla),
    cancel_label: &'static str,
    touch: bool,
    on_confirm: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_cancel: impl Fn(&(), &mut Window, &mut App) + 'static,
) -> AnyElement {
    dialog_with(title, body, None, confirm, cancel_label, touch, on_confirm, on_cancel)
}

/// A `dialog` with `left` at the start of its button row.
#[allow(clippy::too_many_arguments)]
pub(super) fn dialog_with(
    title: String,
    body: Option<AnyElement>,
    left: Option<AnyElement>,
    (confirm, confirm_tint): (&'static str, Hsla),
    cancel_label: &'static str,
    touch: bool,
    on_confirm: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_cancel: impl Fn(&(), &mut Window, &mut App) + 'static,
) -> AnyElement {
    let cancel = std::rc::Rc::new(on_cancel);
    let cancel2 = cancel.clone();
    let card = div()
        .id("dialog")
        .w_full()
        .max_w(theme::DIALOG)
        .p(if touch { theme::CONTENT_PAD } else { theme::CARD_PAD })
        .flex()
        .flex_col()
        .gap(theme::SECTION_GAP)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(div().text_base().font_weight(FontWeight::SEMIBOLD).text_color(theme::text()).child(title))
        .children(body)
        .child(
            div()
                .pt(theme::ICON_GAP)
                .flex()
                .items_center()
                .justify_end()
                .gap(theme::ICON_GAP)
                .when_some(left, |d, left| d.child(left).child(div().flex_1()))
                .child(ui::text_button("dialog-cancel", cancel_label, None, touch)
                    .on_click(move |_, window, cx| cancel2(&(), window, cx)))
                .child(ui::text_button("dialog-confirm", confirm, Some(confirm_tint), touch).on_click(on_confirm)),
        );
    let card = ui::panel(card, theme::surface());
    div()
        .id("dialog-scrim")
        .absolute()
        .inset_0()
        .occlude()
        .p(if touch { theme::PANEL_PAD } else { theme::CONTENT_PAD })
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| cancel(&(), window, cx))
        .child(card)
        .into_any_element()
}
