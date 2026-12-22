//! The sidebar: actions on top, pinned bots, task cards with merge requests/chats/terminals,
//! loose terminals, and the footer (see `sidebar_footer`) with the automations, clock and settings row.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::{ContextMenuExt, DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use waddle_protocol::agent::Agent;
use waddle_protocol::layout::Content;
use waddle_protocol::model::{BotInfo, Pipeline, Review, ReviewState as State, SessionView, Status, TerminalInfo};
use waddle_protocol::time;

use super::commands::{MenuItems, fill_menu};
use crate::ui::{self, hint, item_row, list_row, lit_row};
use super::{Waddle, Target, names};
use crate::actions::{self, Act};
use crate::{motion, platform, theme};

/// What moves in the sidebar: the highlights of the active tab's task card or bot tile and of the row
/// shown, and the order of the task cards.
#[derive(Default)]
pub(super) struct SideMotion {
    card: Highlight,
    row: Highlight,
    order: motion::Order,
}

/// What comes after the task cards and moves along with them, among their keys.
const REST: &str = "rest";

#[derive(Default)]
struct Highlight {
    glide: Rc<RefCell<motion::Glide>>,
    mark: motion::Mark,
    /// The gliding highlight stands in for the item's own.
    moving: bool,
}

impl Highlight {
    fn to(&mut self, on: Option<String>, still: bool) -> bool {
        self.moving = self.glide.borrow_mut().to(on.map(|k| SharedString::from(k).into()), still);
        self.moving
    }

    /// The highlight on its way, over the list's items; it goes after them. Its colours are the
    /// clear equals of the item's own, which it can't be drawn under.
    fn over(&self, fill: Hsla, rim: Option<Hsla>) -> impl IntoElement + use<> {
        let (glide, mark, moving) = (self.glide.clone(), self.mark.clone(), self.moving);
        canvas(|_, _, _| {}, move |bounds, _, window, _| {
            let at = glide.borrow_mut().draw(mark.take(), bounds.origin, window.content_mask().bounds);
            let Some(at) = at.filter(|_| moving) else { return };
            // The mark lies inside the item's rim.
            let bounds = if rim.is_some() { at.bounds.dilate(px(1.)) } else { at.bounds };
            window.paint_quad(quad(bounds, at.radius, fill, px(1.), rim.unwrap_or_default(), BorderStyle::default()));
        }).absolute().inset_0()
    }
}

impl Waddle {
    pub(super) fn sidebar(&mut self, width: Rems, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let selected = self.selected();
        let shown = match self.layout.focused().1 {
            Content::Terminal { address, .. } => Some(address),
            _ => None,
        };
        let tasks = self.tasks();
        let on = |key: &Path| key.to_string_lossy().to_string();
        // A bot's chat has its tile; any other has a row, in its task's card.
        let bot = selected.clone().filter(|id| self.sessions.iter().any(|sv| &sv.session.id == id && sv.session.bot.is_some()));
        let row = selected.clone().filter(|_| bot.is_none()).or(shown.clone());
        let card = bot.or(self.layout.tab().task.as_deref().map(on));
        let (motion, still) = (&mut self.side_motion, cx.reduce_motion());
        let moving = [
            motion.card.to(card, still),
            motion.row.to(row, still),
            motion.order.set(tasks.iter().map(|t| on(t).into()).chain((!tasks.is_empty()).then(|| REST.into())).collect(), still),
        ];
        if moving.contains(&true) { window.request_animation_frame() }
        let this = &*self;
        this.sidebar_panel(width, tasks, selected, shown, window, cx)
    }

    fn sidebar_panel(&self, width: Rems, tasks: Vec<PathBuf>, selected: Option<String>, shown: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let motion = &self.side_motion;
        let now_ms = platform::now_ms();
        let active_task = self.layout.tab().task.clone();
        let mut list = div()
            .id("sidebar-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .flex()
            .flex_col()
            .gap(theme::ROW_GAP)
            .p(theme::LIST_PAD)
            .child(motion.order.start(theme::card(), theme::card_radius()))
            .child(self.bots_heading(cx));
        let tiles: Vec<AnyElement> = self
            .bots
            .iter()
            .map(|b| self.bot_tile(b, selected.as_deref(), window, cx))
            .collect();
        if !tiles.is_empty() {
            list = list.child(div().grid().grid_cols(2).gap(theme::ROW_GAP).children(tiles));
        }

        let owner_task = |t: &TerminalInfo| owner_task(t, &tasks, &self.layout.split_tasks);
        if !tasks.is_empty() || !self.pending.is_empty() {
            list = list.child(section("Tasks"));
        }
        for task in &tasks {
            let mut chats: Vec<&SessionView> = self
                .sessions
                .iter()
                .filter(|sv| !sv.session.archived && sv.session.bot.is_none() && sv.session.folder() == task)
                .collect();
            chats.sort_by_key(|sv| std::cmp::Reverse(sv.activity_ms));
            let terminals: Vec<&TerminalInfo> = self
                .others
                .iter()
                .filter(|t| owner_task(t).as_ref() == Some(task))
                .collect();
            let status = theme::status_most_urgent(
                chats
                    .iter()
                    .map(|sv| self.status(&sv.session))
                    .chain(terminals.iter().map(|t| self.terminal_status(t))),
            );
            let repos = self.task_repos(task);
            let on = active_task.as_ref() == Some(task);
            // While the highlight is on its way, the card waits for it unlit.
            let lit = on && !motion.card.moving;
            let card_bg = if lit { theme::card_on() } else { theme::card() };
            let mut card = div()
                .flex_none()
                .flex()
                .flex_col()
                .mx(theme::LIST_PAD)
                .mt(theme::LIST_PAD)
                .mb(theme::CARD_GAP)
                .when(!on, |d| d.hover(|s| s.bg(theme::card_hover())))
                .child(self.task_heading(task, &repos, status, if on { card_bg } else { theme::card_hover() }, window, cx));
            let mut lines = self.review_lines(task, &repos, platform::is_touch(cx), width.0 < theme::SIDEBAR_NARROW.0);
            if let Some(target) = self.task_target(task).filter(|_| self.timer.is_some()) {
                let id = format!("timer-{}", task.display());
                let pill = match self.running_on(Some(&target)) {
                    Some(r) => self.timer_pill(id, r, true, cx),
                    None => self.idle_pill(id, target, cx),
                };
                lines.insert(0, div().flex_none().h(theme::META_LINE).flex().items_center().child(pill).into_any_element());
            }
            if let Some((name, at)) = self.tasks.iter().find(|t| &t.path == task).and_then(|t| t.automation.as_ref()) {
                lines.insert(0, origin_line(name, *at).into_any_element());
            }
            if !lines.is_empty() {
                card = card.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(theme::ROW_GAP)
                        .px(theme::ROW_PAD_X)
                        .pb(theme::ICON_GAP)
                        .children(lines),
                );
            }
            let mut rows = vec![];
            for sv in chats {
                let s = &sv.session;
                let status = self.status(s);
                let title = if s.title.is_empty() {
                    title(None, "New chat".into())
                } else {
                    let (repo, rest) = names::chat_title(&s.title, &repos);
                    title(repo, rest)
                };
                let place = names::place(
                    s.cwd
                        .strip_prefix(task)
                        .ok()
                        .map(|p| p.to_string_lossy().to_string())
                        .filter(|p| !p.is_empty()),
                    &repos,
                );
                let mut items: MenuItems = vec![Some((Act::Open, Target::Session(s.id.clone())))];
                items.extend(
                    self.session_acts(&s.id)
                        .into_iter()
                        .map(|a| Some((a, Target::Session(s.id.clone())))),
                );
                let id = s.id.clone();
                let badge = (s.agent != Agent::Claude).then(|| crate::agent_icon(s.agent).size(theme::ICON_SM).text_color(theme::faint()).into_any_element());
                rows.push(self.row(
                    format!("chat-{}", s.id),
                    selected.as_deref() == Some(&s.id),
                    true,
                    status,
                    title,
                    badge,
                    time::ago_ms(sv.activity_ms, now_ms),
                    place,
                    items,
                    window,
                    cx,
                    move |this, window, cx| this.select(&id, window, cx),
                ));
            }
            for t in terminals {
                rows.push(self.terminal_row(t, Some((task.clone(), &repos)), shown.as_deref(), window, cx));
            }
            rows.extend(self.archived_rows(task, now_ms, window, cx));
            if !rows.is_empty() {
                card = card.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(theme::ROW_GAP)
                        .p(theme::LIST_PAD)
                        .border_t_1()
                        .border_color(theme::divider())
                        .children(rows),
                );
            }
            let card = ui::surface(card, theme::card_radius(), card_bg)
                .when(lit, |d| d.border_color(theme::card_on_edge()))
                .when(on, |d| d.child(motion::mark(&motion.card.mark, theme::card_radius())));
            let key = SharedString::from(task.to_string_lossy().to_string());
            list = list.child(motion.order.item(key.clone(), card.opacity(motion.order.opacity(&key))));
        }
        let mut rest = self.pending_rows(cx);
        let loose: Vec<&TerminalInfo> = self
            .others
            .iter()
            .filter(|t| owner_task(t).is_none() && !self.bots.iter().any(|b| self.in_bot_folder(t, b)))
            .collect();
        if !loose.is_empty() {
            rest.push(section("Terminals").into_any_element());
        }
        for t in loose {
            rest.push(self.terminal_row(t, None, shown.as_deref(), window, cx));
        }
        if !rest.is_empty() {
            list = list.child(motion.order.item(REST.into(), div().flex_none().flex().flex_col().gap(theme::ROW_GAP).children(rest)));
        }
        list = list.child(motion.card.over(theme::card_on_tint(), Some(theme::card_on_edge())))
            .child(motion.row.over(theme::glass_hover(), None));

        let top = div()
            .flex()
            .items_center()
            .p(theme::LIST_PAD)
            .gap(theme::ICON_GAP)
            .child(self.search_row(width.0 < theme::SIDEBAR_NARROW.0, cx))
            .when(self.has_any_agent_anywhere(), |d| {
                d.child(
                    top_button("new-task", IconName::Plus, "New task", cx)
                        .on_click(cx.listener(|this, _, window, cx| this.run(Act::NewTask, Target::Focused, window, cx))),
                )
            })
            .child(self.shell_button(cx));
        let touch = platform::is_touch(cx);
        let icons = div()
            .flex()
            .items_center()
            .gap(theme::ROW_GAP)
            .px(crate::sidebar_footer::EDGE)
            .child(
                ui::ghost_button(Button::new("automations"))
                    .when(!touch, |b| b.small())
                    .when(touch, |b| b.size(theme::TOUCH_SM))
                    .icon(IconName::CalendarClock)
                    .tooltip(actions::action(Act::Automations).label)
                    .on_click(cx.listener(|this, _, window, cx| this.run(Act::Automations, Target::Focused, window, cx))),
            )
            .child(div().flex_1())
            .child(div().px(theme::ICON_GAP).text_size(theme::TEXT_NOTE).text_color(theme::faint()).whitespace_nowrap().child(crate::sidebar_footer::clock()))
            .child(
                ui::ghost_button(Button::new("settings"))
                    .when(!touch, |b| b.small())
                    .when(touch, |b| b.size(theme::TOUCH_SM))
                    .icon(IconName::Settings)
                    .tooltip(actions::action(Act::Settings).label)
                    .on_click(cx.listener(|this, _, window, cx| this.run(Act::Settings, Target::Focused, window, cx))),
            );
        let bottom = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(theme::ROW_GAP)
            .px(theme::LIST_PAD)
            .pt(theme::ICON_GAP)
            .pb(theme::LIST_PAD)
            .mx(theme::LIST_PAD)
            .mb(theme::LIST_PAD)
            .child(self.sidebar_footer(cx))
            .child(icons);
        let panel = div()
            .flex()
            .flex_col()
            .children(self.timer_strip(cx))
            .child(top)
            .child(list)
            .child(ui::glass(bottom, theme::card_radius()));
        let outer = div().w(width).max_w_full().flex_none().flex();
        // Floats inset from the window edges; the pane area's own padding spaces its right side.
        outer.pl(theme::PANE_GAP).py(theme::PANE_GAP).child(
            ui::panel(panel.flex_1().min_w_0(), theme::sidebar()),
        )
    }

    fn in_bot_folder(&self, t: &TerminalInfo, bot: &BotInfo) -> bool {
        let bots_dir = match bot.machine.as_deref() {
            None => Some(self.bots_dir.as_path()),
            Some(m) => self.machines.iter().find(|s| s.name == m).and_then(|s| s.bots_dir.as_deref()),
        };
        bots_dir.is_some_and(|d| in_bot_folder(&t.cwd, bot, d))
    }

    pub(super) fn task_repos(&self, task: &Path) -> Vec<String> {
        self.links
            .iter()
            .filter(|(_, link)| link.parent() == Some(task))
            .map(|(_, link)| time::path_name(link))
            .collect()
    }

    fn shell_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let button = top_button("shell", IconName::SquareTerminal, "Shell", cx);
        if self.machines.is_empty() {
            return button
                .on_click(cx.listener(|this, _, window, cx| this.run(Act::ShellTab, Target::Focused, window, cx)))
                .into_any_element();
        }
        let machines: Vec<Option<String>> = std::iter::once(None)
            .chain(self.machines.iter().map(|m| Some(m.name.clone())))
            .collect();
        let weak = cx.entity().downgrade();
        button
            .dropdown_menu(move |mut menu, _, _| {
                for machine in &machines {
                    let label = machine.clone().unwrap_or_else(|| "This machine".into());
                    let icon = if machine.is_some() { IconName::Server } else { IconName::Monitor };
                    let machine = machine.clone();
                    let weak = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::element(move |_, cx| {
                            item_row(Icon::new(icon), label.clone(), None, platform::is_touch(cx))
                        })
                        .on_click(move |_, window, cx| {
                            weak.update(cx, |this, cx| this.shell_tab(machine.clone(), window, cx)).ok();
                        }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    /// The Search button, which looks like a field and opens the palette; a narrow sidebar drops
    /// its key hint first.
    fn search_row(&self, narrow: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let touch = platform::is_touch(cx);
        let row = lit_row("search", false, theme::glass_hover())
            .flex_1()
            .min_w_0()
            .h(if touch { theme::TOUCH } else { theme::ROW })
            .items_center()
            .text_sm()
            .text_color(theme::secondary())
            .on_click(cx.listener(|this, _, window, cx| this.run(Act::Palette, Target::Focused, window, cx)))
            .child(Icon::new(IconName::Search).size(theme::ICON))
            .child(div().flex_1().min_w_0().truncate().child("Search"))
            .when(!touch && !narrow, |d| {
                d.when_some(actions::action(Act::Palette).key.map(actions::hint), |d, h| d.child(hint(h)))
            });
        ui::glass(row, theme::CAPSULE)
    }

    /// The name a task's heading shows; `repos` are the task's (see `task_repos`).
    pub(super) fn heading_name(&self, task: &Path, repos: &[String]) -> names::TaskName {
        let title = self.tasks.iter().find(|t| t.path == task).and_then(|t| t.title.as_deref());
        match task_slug(task, &self.home) {
            Some(slug) => names::task_name(&slug, repos, &self.issue_teams, title),
            None => names::TaskName { key: None, name: task_name(task, &self.home) },
        }
    }

    /// `under` is the card's colour while the heading is hovered, which its hover actions sit on.
    fn task_heading(&self, task: &Path, repos: &[String], status: Status, under: Hsla, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let touch = platform::is_touch(cx);
        let key = task.to_string_lossy().to_string();
        let slug = task_name(task, &self.home);
        let name = self.heading_name(task, repos);
        let machine = time::split_machine(task).0;
        let mut acts = vec![Act::Open, Act::NewPane];
        let target = self.task_target(task);
        let running = self.running_on(target.as_deref()).is_some();
        let local = machine.is_none() && task_slug(task, &self.home).is_some();
        let editing = self.issue_task.as_deref() == Some(task);
        if self.timer.is_some() {
            acts.extend(match (&target, running) {
                (_, true) => Some(Act::StopTimer),
                (Some(_), false) => Some(Act::StartTimer),
                (None, false) => None,
            });
            if local { acts.push(Act::SetIssue) }
        }
        let mut items: MenuItems = acts
            .into_iter()
            .map(|a| Some((a, Target::Task(task.to_path_buf()))))
            .collect();
        if local {
            items.push(Some((Act::Rename, Target::Task(task.to_path_buf()))));
        }
        if machine.is_none() && self.hooks.open_dir.is_some() {
            items.extend([None, Some((Act::OpenFolder, Target::Task(task.to_path_buf())))]);
        }
        if task_slug(task, &self.home).is_some() {
            items.extend([None, Some((Act::RemoveTask, Target::Task(task.to_path_buf())))]);
        }
        let show = task.to_path_buf();
        // Opens the issue popup while the task's issue is edited; "Set issue…" in the menu starts it.
        let issue = match (&target, self.timer.is_some()) {
            (Some(_), true) if editing => Some("issue"),
            _ => None,
        };
        let group = SharedString::from(format!("task-{key}"));
        let colour = badge_colour(&slug);
        let letter = name.name.chars().next().unwrap_or('?').to_uppercase().to_string();
        let issue_key = name.key.map(|k| {
            let url = names::issue_url(&k, &self.issue_teams, self.linear_url_key.as_deref());
            div()
                .id(SharedString::from(format!("{key}-issue")))
                .flex_none()
                .text_color(theme::faint())
                .font_weight(FontWeight::MEDIUM)
                .child(k)
                .when_some(url, |d, url| {
                    d.cursor_pointer().hover(|s| s.underline()).on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        cx.open_url(&url);
                    })
                })
        });
        let weak = cx.entity().downgrade();
        div()
            .id(group.clone())
            .group(group.clone())
            .relative()
            .h(if touch { theme::TOUCH } else { theme::ROW })
            .flex_none()
            .pl(theme::ROW_PAD_X)
            .pr(theme::ROW_PAD_X)
            .flex()
            .items_center()
            .gap(theme::ICON_GAP)
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| this.run(Act::Open, Target::Task(show.clone()), window, cx)))
            .child(
                div()
                    .size(theme::ICON_LG)
                    .flex_none()
                    .rounded(theme::CAPSULE)
                    .bg(colour.opacity(0.22))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(theme::TEXT_TINY)
                    .font_weight(FontWeight::BOLD)
                    .text_color(colour)
                    .child(letter),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .gap(theme::TIGHT_GAP)
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .children(issue_key)
                    .child(div().min_w_0().truncate().child(name.name)),
            )
            .when_some(time::split_machine(task).0, |d, m| d.child(machine_mark(format!("{key}-machine"), m.to_string())))
            .child(motion::status_dot(format!("{key}-dot"), status, window, cx))
            .when(touch && editing, |d| d.child(self.issue_popover(task, "issue", cx)))
            .when_some(issue.filter(|_| !touch), |d, label| {
                d.child(
                    div()
                        .absolute()
                        .right(theme::TIGHT_GAP)
                        .h_full()
                        .flex()
                        .items_center()
                        .pl(theme::ICON_GAP)
                        .rounded(theme::CAPSULE)
                        .bg(under)
                        .when(!editing, |d| d.invisible().group_hover(group.clone(), |s| s.visible()))
                        .child(self.issue_popover(task, label, cx)),
                )
            })
            .context_menu(move |menu, _, _| fill_menu(menu, &weak, &items))
    }

    /// One line per repo: its name, the merge request's pill (or why there is none), the pipeline,
    /// then the branch and "main" tag, which a narrow sidebar drops instead of cutting them short.
    fn review_lines(&self, task: &Path, repo_names: &[String], touch: bool, narrow: bool) -> Vec<AnyElement> {
        let Some(repos) = self.reviews.get(task) else { return vec![] };
        let slug = task_slug(task, &self.home).unwrap_or_default();
        repos
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let repo = div()
                    .flex_none()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(r.repo.clone());
                let branch = names::branch(r.branch.as_deref(), r.main && r.on_default, &slug, repo_names, &self.issue_teams)
                    .filter(|_| !narrow)
                    .map(|b| div().min_w_0().truncate().text_color(theme::faint()).child(b));
                let id = SharedString::from(format!("mr-{}-{i}", task.display()));
                let mut line = div()
                    .id(id.clone())
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(theme::META_GAP)
                    .overflow_hidden()
                    .text_xs()
                    .text_color(theme::faint())
                    .child(repo);
                line = match &r.review {
                    Review::NoRemote => line.h(theme::META_LINE).child(div().flex_none().child("no remote")).children(branch),
                    Review::Unknown => line.h(theme::META_LINE).child(div().flex_none().child("?")).children(branch),
                    Review::None => line.h(theme::META_LINE).child(div().flex_none().child("no MR")).children(branch),
                    Review::Mr { number, state, pipeline, url } => {
                        let url = url.clone();
                        line.h(if touch { theme::TOUCH_SM } else { theme::META_LINE })
                            .cursor_pointer()
                            .hover(|s| s.text_color(theme::secondary()))
                            .on_click(move |_, _, cx| cx.open_url(&url))
                            .child(mr_pill(id, *number, *state))
                            .when_some(*pipeline, |d, p| {
                                let (icon, colour) = match p {
                                    Pipeline::Passed => (IconName::CircleCheck, theme::success()),
                                    Pipeline::Running => (IconName::LoaderCircle, theme::warning()),
                                    Pipeline::Failed => (IconName::CircleX, theme::error()),
                                    Pipeline::Canceled => (IconName::CircleSlash, theme::faint()),
                                };
                                d.child(Icon::new(icon).size(theme::ICON_SM).text_color(colour).flex_none())
                            })
                            .children(branch)
                    }
                };
                line.when(r.main && !narrow, |d| d.child(tag("main".into()))).into_any_element()
            })
            .collect()
    }

    fn bots_heading(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let touch = platform::is_touch(cx);
        let machines = self.bot_machines();
        let agents = self.agents_on(self.bot_machine.as_deref()).to_vec();
        let (field, error, picked_agent, picked_machine, weak) = (
            self.bot_name.clone(),
            self.bot_error.clone(),
            self.bot_agent,
            self.bot_machine.clone(),
            cx.entity().downgrade(),
        );
        let weak2 = weak.clone();
        let weak3 = weak.clone();
        let popover = Popover::new("new-bot")
            .open(self.bot_open)
            .trigger(
                ui::ghost_button(Button::new("new-bot-button"))
                    .when(!touch, |b| b.xsmall())
                    .when(touch, |b| b.size(theme::TOUCH_SM))
                    .icon(Icon::new(IconName::Plus).size(if touch { theme::ICON_LG } else { theme::ICON_SM }).text_color(theme::faint()))
                    .tooltip(actions::action(Act::NewBot).label),
            )
            .on_open_change(move |open, window, cx| {
                weak.update(cx, |this, cx| this.adding_bot(*open, window, cx)).ok();
            })
            .content(move |_, _, cx| {
                let show_machines = machines.len() > 1 || (machines.len() == 1 && machines[0].is_some());
                let machine_pills = show_machines.then(|| {
                    div().flex().flex_wrap().gap(theme::TIGHT_GAP).children(machines.iter().enumerate().map(|(i, m)| {
                        let on = m == &picked_machine;
                        let label = m.clone().unwrap_or_else(|| "This machine".into());
                        let m = m.clone();
                        let w = weak3.clone();
                        div()
                            .id(("bot-machine", i))
                            .h(if touch { theme::TOUCH_SM } else { theme::LINE })
                            .px(theme::ROW_PAD_X)
                            .rounded(theme::RADIUS_LG)
                            .flex()
                            .items_center()
                            .border_1()
                            .border_color(theme::divider())
                            .when(touch, |d| d.text_sm())
                            .when(!touch, |d| d.text_xs())
                            .cursor_pointer()
                            .when(on, |d| d.bg(theme::selected()).text_color(theme::text()))
                            .when(!on, |d| d.text_color(theme::secondary()).hover(|s| s.bg(theme::surface())))
                            .on_click(move |_, _, cx| {
                                w.update(cx, |this, cx| {
                                    this.bot_machine = m.clone();
                                    if !this.has_agent_on(m.as_deref(), this.bot_agent) {
                                        this.bot_agent = this.default_agent_on(m.as_deref());
                                    }
                                    cx.notify();
                                }).ok();
                            })
                            .child(label)
                    }))
                });
                let pills = (agents.len() > 1 || (show_machines && !agents.is_empty())).then(|| {
                    div().flex().flex_wrap().gap(theme::TIGHT_GAP).children(agents.iter().copied().enumerate().map(|(i, a)| {
                        let on = a == picked_agent;
                        let w = weak2.clone();
                        div()
                            .id(("bot-agent", i))
                            .h(if touch { theme::TOUCH_SM } else { theme::LINE })
                            .px(theme::ROW_PAD_X)
                            .rounded(theme::RADIUS_LG)
                            .flex()
                            .items_center()
                            .gap(theme::TIGHT_GAP)
                            .border_1()
                            .border_color(theme::divider())
                            .when(touch, |d| d.text_sm())
                            .when(!touch, |d| d.text_xs())
                            .cursor_pointer()
                            .when(on, |d| d.bg(theme::selected()).text_color(theme::text()))
                            .when(!on, |d| d.text_color(theme::secondary()).hover(|s| s.bg(theme::surface())))
                            .on_click(move |_, _, cx| {
                                w.update(cx, |this, cx| { this.bot_agent = a; cx.notify() }).ok();
                            })
                            .child(crate::agent_icon(a).size(theme::ICON_SM))
                            .child(a.label())
                    }))
                });
                div()
                    .w(theme::POPOVER)
                    .flex()
                    .flex_col()
                    .gap(if touch { theme::ICON_GAP } else { theme::TIGHT_GAP })
                    .children(machine_pills)
                    .children(pills)
                    .child(
                        ui::field(Input::new(&field).when(!touch, |i| i.small()), field.read(cx).text_input_configuration(), theme::CAPSULE),
                    )
                    .when_some(error.clone(), |d, e| d.child(div().text_xs().text_color(theme::error()).child(e)))
            });
        div()
            .flex()
            .items_center()
            .justify_between()
            .pr(theme::TIGHT_GAP)
            .child(section("Bots"))
            .when(self.can_create_bot(), |d| d.child(div().pt(theme::SECTION_GAP).child(popover)))
    }

    fn bot_tile(&self, bot: &BotInfo, selected: Option<&str>, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let name = bot.name.clone();
        let machine = bot.machine.clone();
        let session = self
            .sessions
            .iter()
            .rev()
            .find(|sv| {
                sv.session.bot.as_deref() == Some(&name)
                    && !sv.session.archived
                    && sv.session.machine() == machine.as_deref()
            })
            .map(|sv| &sv.session);
        let on = session.is_some_and(|s| selected == Some(s.id.as_str()));
        let highlight = &self.side_motion.card;
        let lit = on && !highlight.moving;
        let mut items: MenuItems = vec![Some((Act::Open, Target::Bot(name.clone())))];
        if let Some(s) = session {
            items.extend(self.session_acts(&s.id).into_iter().map(|a| Some((a, Target::Bot(name.clone())))));
        }
        let running = self.running_on(bot.timer.as_deref()).cloned();
        let on_timer = running.is_some();
        if self.timer.is_some() && bot.timer.is_some() {
            items.push(Some((if running.is_some() { Act::StopTimer } else { Act::StartTimer }, Target::Bot(name.clone()))));
        }
        let remove: MenuItems = vec![None, Some((Act::RemoveBot, Target::Bot(name.clone())))];
        let terminals: Vec<(String, String, Status)> = self
            .others
            .iter()
            .filter(|t| self.in_bot_folder(t, bot))
            .map(|t| (t.address.clone(), self.terminal_title(&t.address, cx), self.terminal_status(t)))
            .collect();
        let dot = session
            .map(|s| self.status(s))
            .filter(|s| !matches!(s, Status::Idle | Status::Ended));
        let dim = if session.is_some_and(|s| self.live_or_starting(&s.id)) { 1. } else { theme::ENDED_OPACITY };
        let colour = theme::name_colour(&name);
        let avatar = div().relative().size(theme::BOT_AVATAR);
        let avatar = match self.avatars.get(&name) {
            Some(image) => avatar.child(img(image.clone()).size_full().rounded(theme::CAPSULE).object_fit(ObjectFit::Cover)),
            None => avatar
                .rounded(theme::CAPSULE)
                .bg(colour)
                .flex()
                .items_center()
                .justify_center()
                .text_size(theme::TEXT)
                .font_weight(FontWeight::BOLD)
                .text_color(gpui_kit::white())
                .child(name.chars().next().unwrap_or('?').to_uppercase().to_string()),
        };
        let avatar = avatar
            .when_some(dot, |d, s| {
                d.child(
                    motion::status_dot(format!("bot-{name}-dot"), s, window, cx)
                        .size(theme::BOT_DOT)
                        .absolute()
                        .top(-theme::ROW_GAP)
                        .right(-theme::ROW_GAP)
                        .border_1()
                        .border_color(theme::sidebar()),
                )
            });
        let touch = platform::is_touch(cx);
        let group = SharedString::from(format!("bot-{name}"));
        let weak = cx.entity().downgrade();
        let avatar = div().relative().child(avatar.opacity(dim)).when(!terminals.is_empty(), |d| {
            d.child(div().absolute().bottom(-theme::TIGHT_GAP).right(-theme::TIGHT_GAP).child(terminals_badge(
                format!("{group}-terminals"),
                weak.clone(),
                &terminals,
            )))
        });
        let menu = {
            let (weak, terminals) = (weak.clone(), terminals.clone());
            move |menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
                let mut menu = fill_menu(menu, &weak, &items);
                for (address, title, _) in &terminals {
                    menu = menu.item(open_terminal_item(&weak, address, format!("Open {title}"), None));
                }
                fill_menu(menu, &weak, &remove)
            }
        };
        let n = name.clone();
        let subtitle = bot.subtitle.clone().map(|s| {
            div().flex_1().min_w_0().truncate().child(s)
        });
        let machine_mark = machine.map(|m| machine_mark(format!("bot-{n}-machine"), m));
        let sub_line = subtitle.map(|subtitle| {
            div()
                .flex()
                .items_center()
                .min_w_0()
                .opacity(dim)
                .text_size(BOT_SUBTITLE)
                .text_color(theme::faint())
                .child(subtitle)
        });
        let start = bot.timer.clone().filter(|_| self.timer.is_some() && !touch && !on_timer);
        let actions = start.map(|t| {
            // Inset by the tile's padding: a backdrop reaching the tile's edges pokes out past a
            // capsule tile's rounded end.
            div()
                .absolute()
                .top(theme::CARD_ROW_PAD_Y)
                .bottom(theme::CARD_ROW_PAD_Y)
                .right(theme::CARD_ROW_PAD_X)
                .flex()
                .items_center()
                .invisible()
                .group_hover(group.clone(), |s| s.visible())
                .rounded(theme::CAPSULE)
                .bg(if on { theme::card_on() } else { theme::selected() })
                .child(self.start_button(format!("{group}-timer-start"), t, cx))
        });
        div()
            .id(group.clone())
            .group(group.clone())
            .relative()
            .min_w_0()
            .when(touch, |d| d.min_h(theme::TOUCH))
            .py(theme::CARD_ROW_PAD_Y)
            .px(theme::CARD_ROW_PAD_X)
            .rounded(theme::CAPSULE)
            .flex()
            .items_center()
            .gap(theme::ICON_GAP)
            .cursor_pointer()
            // Lit like the active tab's task card. While the highlight is on its way, the tile waits
            // for it on a card's fill, which it is tinted over.
            .border_1()
            .border_color(if lit { theme::card_on_edge() } else { transparent_black() })
            .when(on, |d| d.child(motion::mark(&highlight.mark, theme::CAPSULE)))
            .when(on && !lit, |d| d.bg(theme::card()))
            .when(lit, |d| d.bg(theme::card_on()).child(theme::highlight(theme::CAPSULE)))
            .when(!on, |d| d.hover(|s| s.bg(theme::selected())))
            .on_click(cx.listener(move |this, _, window, cx| this.open_bot(&n, window, cx)))
            .child(avatar.flex_none())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(theme::TIGHT_GAP)
                            .min_w_0()
                            .opacity(dim)
                            .child(
                                div()
                                    .truncate()
                                    .text_size(theme::TEXT_NOTE)
                                    .text_color(if on { theme::text() } else { theme::secondary() })
                                    .child(name),
                            )
                            .children(machine_mark),
                    )
                    .children(sub_line)
                    .when_some(running, |d, r| {
                        d.child(div().flex().pt(theme::ROW_GAP).child(self.timer_pill(format!("{group}-timer"), &r, false, cx)))
                    }),
            )
            .children(actions)
            .context_menu(menu)
            .into_any_element()
    }

    fn archived_rows(&self, task: &Path, now_ms: u64, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let touch = platform::is_touch(cx);
        let mut chats: Vec<&SessionView> = self
            .sessions
            .iter()
            .filter(|sv| sv.session.archived && sv.session.bot.is_none() && sv.session.folder() == task)
            .collect();
        if chats.is_empty() { return vec![] }
        chats.sort_by_key(|sv| std::cmp::Reverse(sv.activity_ms));
        let open = self.show_archived.contains(task);
        let key = task.to_path_buf();
        let toggle = card_row(SharedString::from(format!("archived-{}", task.display())), false)
            .h(if touch { theme::TOUCH_SM } else { theme::SMALL_ROW })
            .items_center()
            .text_xs()
            .text_color(theme::faint())
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.show_archived.remove(&key) { this.show_archived.insert(key.clone()); }
                cx.notify();
            }))
            .child(Icon::new(IconName::ChevronRight).size(theme::ICON_XS).rotate(motion::turned(format!("archived-{}", task.display()), open, window, cx)))
            .child(format!("Archived ({})", chats.len()));
        let mut rows = vec![toggle.into_any_element()];
        if open {
            rows.extend(chats.into_iter().map(|sv| {
                let s = &sv.session;
                let id = s.id.clone();
                let title = if s.title.is_empty() { "New chat".to_string() } else { s.title.clone() };
                card_row(SharedString::from(format!("archived-chat-{}", s.id)), false)
                    .h(if touch { theme::TOUCH } else { theme::ROW })
                    .items_center()
                    .text_sm()
                    .text_color(theme::faint())
                    .on_click(cx.listener(move |this, _, window, cx| this.unarchive(&id, window, cx)))
                    .child(div().w(theme::ICON_XS).flex_none())
                    .child(div().flex_1().min_w_0().truncate().child(title))
                    .when_some(time::ago_ms(sv.activity_ms, now_ms), |d, a| {
                        d.child(div().flex_none().text_xs().child(a))
                    })
                    .into_any_element()
            }));
        }
        rows
    }

    fn terminal_row(&self, t: &TerminalInfo, task: Option<(PathBuf, &[String])>, shown: Option<&str>, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let name = self.terminal_title(&t.address, cx);
        let badge = task.is_none().then(|| t.machine()).flatten().map(|m| {
            machine_mark(format!("term-{}-machine", t.address), m.into()).into_any_element()
        });
        let place = match &task {
            Some((task, repos)) => names::place(t.cwd.strip_prefix(task).ok().map(|p| p.to_string_lossy().to_string()), repos),
            None => Some(match time::split_machine(&t.cwd) {
                (Some(m), path) => match self.machine_home(m) {
                    Some(home) => time::tilde(path, home),
                    None => path.display().to_string(),
                },
                (None, _) => time::tilde(&t.cwd, &self.home),
            }),
        };
        // A shell's title often ends with its directory already ("~", "user@host:~").
        let place = place.filter(|p| !p.is_empty() && !name.ends_with(p.as_str()));
        let in_card = task.is_some();
        let target = Target::Terminal(t.address.clone(), task.map(|t| t.0));
        let open = target.clone();
        self.row(
            format!("term-{}", t.address),
            shown == Some(t.address.as_str()),
            in_card,
            self.terminal_status(t),
            title(None, name),
            badge,
            None,
            place,
            vec![Some((Act::Open, target))],
            window,
            cx,
            move |this, window, cx| this.run(Act::Open, open.clone(), window, cx),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn row(
        &self,
        id: String,
        on: bool,
        in_card: bool,
        status: Status,
        title: StyledText,
        badge: Option<AnyElement>,
        right: Option<String>,
        note: Option<String>,
        items: MenuItems,
        window: &mut Window,
        cx: &mut Context<Self>,
        click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let touch = platform::is_touch(cx);
        let waiting = theme::status_wants_owner(status);
        let id = SharedString::from(id);
        let weak = cx.entity().downgrade();
        let dot = motion::status_dot(format!("{id}-dot"), status, window, cx);
        // While the highlight is on its way, the row waits for it unlit, under the pointer too.
        let highlight = &self.side_motion.row;
        let row = match (on && highlight.moving, in_card) {
            (true, _) => lit_row(id, false, transparent_black()),
            (_, true) => card_row(id, on),
            (_, false) => list_row(id, on),
        };
        let (pad_x, pad_y) = match in_card {
            true => (theme::CARD_ROW_PAD_X, if touch { theme::ROW_PAD_Y } else { theme::CARD_ROW_PAD_Y }),
            false => (theme::ROW_PAD_X, theme::ROW_PAD_Y),
        };
        row.px(pad_x).py(pad_y).relative().items_center()
            .when(on, |d| d.child(motion::mark(&highlight.mark, theme::CAPSULE)))
            .when(touch, |d| d.min_h(theme::TOUCH))
            .on_click(cx.listener(move |this, _, window, cx| click(this, window, cx)))
            .child(
                div()
                    .flex_none()
                    .w(theme::ICON_XS)
                    .h(theme::LINE)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(dot),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(theme::SUBLINE_GAP)
                    .child(
                        div()
                            .h(theme::LINE)
                            .flex()
                            .items_center()
                            .gap(theme::ICON_GAP)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .when(waiting, |d| d.font_weight(FontWeight::SEMIBOLD))
                                    .text_color(if on || waiting { theme::text() } else { theme::secondary() })
                                    .child(title),
                            )
                            .children(badge)
                            .when_some(right, |d, r| d.child(div().flex_none().text_xs().text_color(theme::faint()).child(r))),
                    )
                    .when_some(note, |d, n| d.child(div().truncate().text_xs().text_color(theme::faint()).child(n))),
            )
            .context_menu(move |menu, _, _| fill_menu(menu, &weak, &items))
            .into_any_element()
    }
}

/// The automation whose run made a task, and when: `Dependency bumps · Thu 07:00`.
fn origin_line(name: &str, at: i64) -> impl IntoElement {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let (wday, hour, min) = platform::local(at);
    div().flex_none().h(theme::META_LINE).flex().items_center().gap(theme::ROW_GAP).min_w_0()
        .text_xs().text_color(theme::faint())
        .child(Icon::new(IconName::CalendarClock).size(theme::ICON_XS))
        .child(div().truncate().child(format!("{name} · {} {hour:02}:{min:02}", DAYS[wday.clamp(0, 6) as usize])))
}

/// A bot card's subtitle size.
const BOT_SUBTITLE: Rems = Rems(11. / theme::REM);

fn card_row(id: impl Into<ElementId>, on: bool) -> Stateful<Div> {
    lit_row(id, on, theme::glass_hover()).px(theme::CARD_ROW_PAD_X)
}

/// The count of a bot's extra terminals on its avatar: a click opens the only one, or lists them.
fn terminals_badge(id: String, app: WeakEntity<Waddle>, terminals: &[(String, String, Status)]) -> impl IntoElement {
    let pill = div()
        .h(theme::ICON_SM)
        .min_w(theme::ICON_SM)
        .px(theme::TIGHT_GAP)
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(theme::surface())
        .border_1()
        .border_color(theme::sidebar())
        .text_size(theme::TEXT_TINY)
        .font_weight(FontWeight::NORMAL)
        .text_color(theme::secondary())
        .child(terminals.len().to_string());
    let button = ui::ghost_button(Button::new(SharedString::from(id))).h_auto().p_0().rounded_full().child(pill);
    if let [(address, _, _)] = terminals {
        let target = Target::Terminal(address.clone(), None);
        return button
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                app.update(cx, |this, cx| this.run(Act::Open, target.clone(), window, cx)).ok();
            })
            .into_any_element();
    }
    let terminals = terminals.to_vec();
    button
        .on_click(|_, _, cx| cx.stop_propagation())
        .dropdown_menu(move |mut menu, _, _| {
            for (address, title, status) in &terminals {
                menu = menu.item(open_terminal_item(&app, address, title.clone(), Some(*status)));
            }
            menu
        })
        .into_any_element()
}

/// A menu row that opens a terminal, with its status dot on the right when given.
fn open_terminal_item(app: &WeakEntity<Waddle>, address: &str, label: String, status: Option<Status>) -> PopupMenuItem {
    let (app, target) = (app.clone(), Target::Terminal(address.to_string(), None));
    PopupMenuItem::element(move |_, cx| {
        item_row(Icon::new(IconName::SquareTerminal), label.clone(), None, platform::is_touch(cx)).when_some(status, |d, s| d.child(theme::status_dot(s)))
    })
    .on_click(move |_, window, cx| {
        app.update(cx, |this, cx| this.run(Act::Open, target.clone(), window, cx)).ok();
    })
}

/// Whether a terminal's working directory `cwd` is in `bot`'s folder; `bots_dir` is the bots
/// folder on the bot's machine.
/// The task a terminal belongs to: the one whose chat split it open, else the deepest task folder
/// holding its working directory.
fn owner_task(t: &TerminalInfo, tasks: &[PathBuf], split_tasks: &HashMap<String, PathBuf>) -> Option<PathBuf> {
    split_tasks
        .get(&t.address)
        .filter(|task| tasks.contains(task))
        .or_else(|| tasks.iter().filter(|f| t.cwd.starts_with(f)).max_by_key(|f| f.components().count()))
        .cloned()
}

fn in_bot_folder(cwd: &Path, bot: &BotInfo, bots_dir: &Path) -> bool {
    let (machine, path) = time::split_machine(cwd);
    machine == bot.machine.as_deref() && path.starts_with(bots_dir.join(&bot.name))
}

fn badge_colour(name: &str) -> Hsla {
    let colours = [theme::info(), theme::success(), theme::warning(), theme::error(), theme::ok()];
    colours[name.bytes().map(usize::from).sum::<usize>() % colours.len()]
}

/// An outlined merge request pill in its state's colour: the state's icon and the number, the
/// state's name as its tooltip.
fn mr_pill(line: SharedString, number: u64, state: State) -> impl IntoElement {
    let (icon, colour) = match state {
        State::Draft => (IconName::GitPullRequestDraft, theme::mr_draft()),
        State::Open => (IconName::GitPullRequest, theme::mr_open()),
        State::Merged => (IconName::GitMerge, theme::mr_merged()),
        State::Closed => (IconName::GitPullRequestClosed, theme::mr_closed()),
    };
    ui::outline_pill(colour)
        .id(SharedString::from(format!("{line}-pill")))
        .child(Icon::new(icon).size(theme::ICON_XS))
        .child(number.to_string())
        .tooltip(move |window, cx| Tooltip::new(state.label()).build(window, cx))
}

/// The mark of a task, bot or terminal on another machine: a server icon, the machine's name as its
/// tooltip.
fn machine_mark(id: String, machine: String) -> impl IntoElement {
    div()
        .id(SharedString::from(id))
        .flex_none()
        .flex()
        .items_center()
        .text_color(theme::faint())
        .child(Icon::new(IconName::Server).size(theme::ICON_XS))
        .tooltip(move |window, cx| Tooltip::new(machine.clone()).build(window, cx))
}

fn tag(text: String) -> impl IntoElement {
    ui::outline_pill(theme::divider()).px(theme::TIGHT_GAP).text_color(theme::secondary()).child(text)
}

pub(super) fn task_name(task: &Path, home: &Path) -> String {
    task_slug(task, home).unwrap_or_else(|| match time::split_machine(task) {
        (None, _) => time::tilde(task, home),
        (Some(_), _) => task.display().to_string(),
    })
}

pub(super) fn task_slug(task: &Path, home: &Path) -> Option<String> {
    let tasks_dir = home.join(".waddle/tasks");
    let folder = match time::split_machine(task) {
        (None, _) => task.parent() == Some(tasks_dir.as_path()),
        (Some(_), path) => path.parent().is_some_and(|p| p.ends_with(".waddle/tasks")),
    };
    folder.then(|| time::path_name(task))
}

fn title(repo: Option<&str>, rest: String) -> StyledText {
    match repo {
        Some(repo) => {
            let faint = repo.len() + " ·".len();
            StyledText::new(format!("{repo} · {rest}")).with_highlights([(
                0..faint,
                HighlightStyle { color: Some(theme::faint()), ..Default::default() },
            )])
        }
        None => StyledText::new(rest),
    }
}

/// A round icon button in the sidebar's top row. It hovers like the Search field next to it.
fn top_button(id: &'static str, icon: IconName, tooltip: &'static str, cx: &App) -> Button {
    ui::glass_button(Button::new(id), cx)
        .flex_none()
        .icon(Icon::new(icon).size(theme::ICON))
        .size(if platform::is_touch(cx) { theme::TOUCH } else { theme::ROW })
        .tooltip(tooltip)
}

fn section(title: &'static str) -> impl IntoElement {
    div()
        .px(theme::ROW_PAD_X)
        .pt(theme::SECTION_GAP)
        .pb(theme::TIGHT_GAP)
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::faint())
        .child(title)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    use waddle_protocol::agent::Agent;
    use waddle_protocol::model::{BotInfo, TerminalInfo};

    use super::{in_bot_folder, owner_task};

    fn bot(name: &str, machine: Option<&str>) -> BotInfo {
        BotInfo { name: name.into(), agent: Agent::Claude, machine: machine.map(Into::into), avatar: None, subtitle: None, timer: None }
    }

    #[test]
    fn terminal_in_bot_folder() {
        let dir = Path::new("/h/.config/waddle/bots");
        let support = bot("support", None);
        assert!(in_bot_folder(Path::new("/h/.config/waddle/bots/support"), &support, dir));
        assert!(in_bot_folder(Path::new("/h/.config/waddle/bots/support/sub"), &support, dir));
        assert!(!in_bot_folder(Path::new("/h/.config/waddle/bots/supporter"), &support, dir));
        assert!(!in_bot_folder(Path::new("/h/.config/waddle/bots"), &support, dir));
        assert!(!in_bot_folder(Path::new("box:/h/.config/waddle/bots/support"), &support, dir));
        let remote = bot("support", Some("box"));
        assert!(in_bot_folder(Path::new("box:/h/.config/waddle/bots/support"), &remote, dir));
        assert!(!in_bot_folder(Path::new("/h/.config/waddle/bots/support"), &remote, dir));
        assert!(!in_bot_folder(Path::new("other:/h/.config/waddle/bots/support"), &remote, dir));
    }

    #[test]
    fn terminal_belongs_to_its_split_task_else_its_folder() {
        let (a, b) = (PathBuf::from("/h/.waddle/tasks/a"), PathBuf::from("/h/.waddle/tasks/a/b"));
        let tasks = vec![a.clone(), b.clone()];
        let term = |address: &str, cwd: &str| TerminalInfo {
            address: address.into(),
            name: None,
            state: "live".into(),
            status: None,
            turn: 0,
            agent: "bash".into(),
            cwd: cwd.into(),
            exit_code: None,
            reason: None,
            title: None,
            split_name: None,
        };
        let split = HashMap::from([("t1".to_string(), a.clone()), ("t2".to_string(), PathBuf::from("/gone"))]);
        assert_eq!(owner_task(&term("t1", "/tmp/s/scratchpad"), &tasks, &split), Some(a.clone()));
        assert_eq!(owner_task(&term("t1", "/h/.waddle/tasks/a/b/x"), &tasks, &split), Some(a));
        assert_eq!(owner_task(&term("t2", "/h/.waddle/tasks/a/b/x"), &tasks, &split), Some(b));
        assert_eq!(owner_task(&term("t2", "/tmp/s"), &tasks, &split), None);
        assert_eq!(owner_task(&term("t3", "/tmp/s"), &tasks, &split), None);
    }
}
