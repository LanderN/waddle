//! The sidebar: actions on top, pinned bots, task cards with merge requests/chats/terminals,
//! loose terminals, and the footer (see `sidebar_footer`) with the automations, clock and settings row.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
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

use super::commands::{MenuItems, fill_menu, hint, item_row, list_row, lit_row};
use super::{Waddle, Target, names};
use crate::actions::{self, Act};
use crate::{platform, theme};

impl Waddle {
    pub(super) fn sidebar(&self, width: Rems, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.selected();
        let shown = match self.layout.focused().1 {
            Content::Terminal { address, .. } => Some(address),
            _ => None,
        };
        let now_ms = platform::now_ms();
        let style = theme::style();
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
            .child(self.bots_heading(cx));
        let tiles: Vec<AnyElement> = self
            .bots
            .iter()
            .map(|b| self.bot_tile(b, selected.as_deref(), cx))
            .collect();
        if !tiles.is_empty() {
            list = list.child(div().grid().grid_cols(2).gap(theme::ROW_GAP).children(tiles));
        }

        let tasks = self.tasks();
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
            let on = style.card_on.filter(|_| active_task.as_ref() == Some(task));
            let card_bg = on.or(style.card).unwrap_or_else(theme::pane);
            let mut card = div()
                .relative()
                .flex_none()
                .flex()
                .flex_col()
                .mx(theme::LIST_PAD)
                .mt(theme::LIST_PAD)
                .mb(theme::CARD_GAP)
                .bg(card_bg)
                .border_1()
                .border_color(on.and(style.card_on_edge).unwrap_or_else(theme::divider))
                .rounded(theme::card_radius())
                .when_some(style.card_hover.filter(|_| on.is_none()), |d, hover| d.hover(|s| s.bg(hover)))
                .child(self.task_heading(task, &repos, status, on.or(style.card_hover).unwrap_or(card_bg), cx));
            let mut lines = self.review_lines(task, &repos, platform::is_touch(cx), width.0 < theme::SIDEBAR_NARROW.0);
            if let Some(r) = self.running_on(self.task_target(task).as_deref()) {
                let pill = self.timer_pill(format!("timer-{}", task.display()), r, true, cx);
                lines.insert(0, div().flex_none().h(theme::META_LINE).flex().items_center().child(pill).into_any_element());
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
                let badge = (s.agent != Agent::Claude).then(|| s.agent.short());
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
                    cx,
                    move |this, window, cx| this.select(&id, window, cx),
                ));
            }
            for t in terminals {
                rows.push(self.terminal_row(t, Some((task.clone(), &repos)), shown.as_deref(), cx));
            }
            rows.extend(self.archived_rows(task, now_ms, cx));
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
            list = list.child(card.children(theme::highlight(theme::card_radius())));
        }
        list = list.children(self.pending_rows(cx));
        let loose: Vec<&TerminalInfo> = self
            .others
            .iter()
            .filter(|t| owner_task(t).is_none() && !self.bots.iter().any(|b| self.in_bot_folder(t, b)))
            .collect();
        if !loose.is_empty() {
            list = list.child(section("Terminals"));
        }
        for t in loose {
            list = list.child(self.terminal_row(t, None, shown.as_deref(), cx));
        }

        let top = div()
            .flex()
            .flex_col()
            .p(theme::LIST_PAD)
            .gap(theme::ROW_GAP)
            .when(style.glass.is_none(), |d| d.border_b_1().border_color(theme::divider()))
            .when(self.has_any_agent_anywhere(), |d| d.child(self.top_row("new-task", IconName::Plus, Act::NewTask, cx)))
            .child(self.top_row("search", IconName::Search, Act::Palette, cx))
            .child(self.shell_row(cx));
        let touch = platform::is_touch(cx);
        let weak = cx.entity().downgrade();
        let push_hooks = self.hooks.push.clone();
        let (agent_cli, auto_resume) = (self.settings.agent_cli, self.settings.auto_resume);
        let icons = div()
            .flex()
            .items_center()
            .gap(theme::ROW_GAP)
            .px(crate::sidebar_footer::EDGE)
            .child(
                Button::new("automations")
                    .ghost()
                    .when(!touch, |b| b.small())
                    .when(touch, |b| b.size(theme::TOUCH_SM))
                    .icon(IconName::CalendarClock)
                    .tooltip(actions::action(Act::Automations).label)
                    .on_click(cx.listener(|this, _, window, cx| this.run(Act::Automations, Target::Focused, window, cx))),
            )
            .child(div().flex_1())
            .child(div().px(theme::ICON_GAP).text_size(theme::TEXT_NOTE).text_color(theme::faint()).whitespace_nowrap().child(crate::sidebar_footer::clock()))
            .child(
                Button::new("settings")
                    .ghost()
                    .when(!touch, |b| b.small())
                    .when(touch, |b| b.size(theme::TOUCH_SM))
                    .icon(IconName::Settings)
                    .dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, _, _| {
                        let themes: MenuItems = vec![Some((Act::Themes, Target::Focused))];
                        let mut menu = fill_menu(menu, &weak, &themes);
                        if let Some(push) = &push_hooks {
                            let status = if (push.is_subscribed)() { "On" } else { "Off" };
                            menu = menu.item(toggle_item(&weak, Act::TogglePush, status));
                        }
                        menu = menu.item(toggle_item(&weak, Act::ToggleAgentCli, if agent_cli { "On" } else { "Off" }));
                        menu = menu.item(toggle_item(&weak, Act::ToggleAutoResume, if auto_resume { "On" } else { "Off" }));
                        let rest: MenuItems = vec![
                            None,
                            Some((Act::ZoomIn, Target::Focused)),
                            Some((Act::ZoomOut, Target::Focused)),
                            Some((Act::ZoomReset, Target::Focused)),
                        ];
                        fill_menu(menu, &weak, &rest)
                    }),
            );
        let bottom = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(theme::ROW_GAP)
            .px(theme::LIST_PAD)
            .pt(theme::ICON_GAP)
            .pb(theme::LIST_PAD)
            .map(|d| match style.glass {
                None => d.border_t_1().border_color(theme::divider()),
                Some(glass) => d.relative().mx(theme::LIST_PAD).mb(theme::LIST_PAD).rounded(theme::card_radius()).bg(glass)
                    .children(theme::highlight(theme::card_radius())),
            })
            .child(self.sidebar_footer(cx))
            .child(icons);
        let panel = div()
            .flex()
            .flex_col()
            .bg(theme::sidebar())
            .children(self.timer_strip(cx))
            .child(top)
            .child(list)
            .child(bottom);
        let outer = div().w(width).max_w_full().flex_none().flex();
        match style.glass {
            None => outer.child(panel.flex_1().min_w_0().border_r_1().border_color(theme::divider())),
            // Floats inset from the window edges; the pane area's own padding spaces its right side.
            Some(_) => outer.pl(theme::PANE_GAP).py(theme::PANE_GAP).child(
                panel.relative().flex_1().min_w_0().border_1().border_color(style.edge.unwrap_or_else(theme::divider))
                    .rounded(theme::panel_radius()).shadow(theme::panel_shadow())
                    .children(theme::highlight(theme::panel_radius())),
            ),
        }
    }

    fn in_bot_folder(&self, t: &TerminalInfo, bot: &BotInfo) -> bool {
        let bots_dir = match bot.machine.as_deref() {
            None => Some(self.bots_dir.as_path()),
            Some(m) => self.machines.iter().find(|s| s.name == m).and_then(|s| s.bots_dir.as_deref()),
        };
        bots_dir.is_some_and(|d| in_bot_folder(&t.cwd, bot, d))
    }

    fn task_repos(&self, task: &Path) -> Vec<String> {
        self.links
            .iter()
            .filter(|(_, link)| link.parent() == Some(task))
            .map(|(_, link)| time::path_name(link))
            .collect()
    }

    fn shell_row(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.machines.is_empty() {
            return self
                .top_row("shell", IconName::SquareTerminal, Act::ShellTab, cx)
                .into_any_element();
        }
        let touch = platform::is_touch(cx);
        let machines: Vec<Option<String>> = std::iter::once(None)
            .chain(self.machines.iter().map(|m| Some(m.name.clone())))
            .collect();
        let weak = cx.entity().downgrade();
        Button::new("shell")
            .ghost()
            .w_full()
            .h(if touch { theme::TOUCH } else { theme::ROW })
            .when(theme::style().capsules, |b| b.rounded(px(999.)))
            .when_some(theme::style().glass, |b, glass| b.bg(glass))
            .px(theme::ROW_PAD_X)
            .text_sm()
            .text_color(theme::secondary())
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(theme::ICON_GAP)
                    .child(Icon::new(IconName::SquareTerminal).size(theme::ICON))
                    .child(div().flex_1().min_w_0().truncate().child("Shell"))
                    .child(Icon::new(IconName::ChevronDown).size(theme::ICON_XS).text_color(theme::faint())),
            )
            .dropdown_menu(move |mut menu, _, _| {
                for machine in &machines {
                    let label = machine.clone().unwrap_or_else(|| "This machine".into());
                    let machine = machine.clone();
                    let weak = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::element(move |_, cx| {
                            item_row(label.clone(), None, platform::is_touch(cx))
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

    fn top_row(&self, id: &'static str, icon: IconName, act: Act, cx: &mut Context<Self>) -> impl IntoElement {
        let touch = platform::is_touch(cx);
        let a = actions::action(act);
        let label = if act == Act::ShellTab {
            "Shell"
        } else if act == Act::Palette {
            "Search"
        } else {
            a.label
        };
        let style = theme::style();
        lit_row(id, false, style.glass_hover.unwrap_or_else(theme::selected))
            .relative()
            .h(if touch { theme::TOUCH } else { theme::ROW })
            .items_center()
            .text_sm()
            .text_color(theme::secondary())
            .when_some(style.glass, |d, glass| d.bg(glass))
            .children(theme::highlight(theme::capsule(theme::RADIUS)))
            .on_click(cx.listener(move |this, _, window, cx| this.run(act, Target::Focused, window, cx)))
            .child(Icon::new(icon).size(theme::ICON))
            .child(div().flex_1().min_w_0().truncate().child(label))
            .when(!touch, |d| d.when_some(a.key.map(actions::hint), |d, h| d.child(hint(h))))
    }

    /// `under` is the card's colour while the heading is hovered, which its hover actions sit on.
    fn task_heading(&self, task: &Path, repos: &[String], status: Status, under: Hsla, cx: &mut Context<Self>) -> impl IntoElement {
        let touch = platform::is_touch(cx);
        let key = task.to_string_lossy().to_string();
        let slug = task_name(task, &self.home);
        let name = match task_slug(task, &self.home) {
            Some(slug) => names::task_name(&slug, repos),
            None => names::TaskName { key: None, name: slug.clone() },
        };
        let machine = time::split_machine(task).0;
        let mut acts = vec![Act::Open];
        if self.has_any_agent_on(machine) {
            acts.push(Act::AddAgent);
            let default = self.default_agent_on(machine);
            for &a in self.agents_on(machine) {
                if a != default {
                    acts.push(match a {
                        Agent::Claude => Act::AddClaude,
                        Agent::Antigravity => Act::AddAntigravity,
                        Agent::Codex => Act::AddCodex,
                    });
                }
            }
        }
        acts.push(Act::AddTerminal);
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
        if task_slug(task, &self.home).is_some() {
            items.extend([None, Some((Act::RemoveTask, Target::Task(task.to_path_buf())))]);
        }
        let (show, agent, terminal) = (task.to_path_buf(), task.to_path_buf(), task.to_path_buf());
        let group = SharedString::from(format!("task-{key}"));
        let colour = badge_colour(&slug);
        let letter = name.name.chars().next().unwrap_or('?').to_uppercase().to_string();
        let text = match &name.key {
            Some(k) => StyledText::new(format!("{k} {}", name.name)).with_highlights([(
                0..k.len(),
                HighlightStyle { color: Some(theme::faint()), font_weight: Some(FontWeight::MEDIUM), ..Default::default() },
            )]),
            None => StyledText::new(name.name),
        };
        let weak = cx.entity().downgrade();
        let (weak2, items2) = (weak.clone(), items.clone());
        div()
            .id(group.clone())
            .group(group.clone())
            .relative()
            .h(if touch { theme::TOUCH } else { theme::ROW })
            .flex_none()
            .pl(theme::ROW_PAD_X)
            .pr(if touch { theme::TIGHT_GAP } else { theme::ROW_PAD_X })
            .flex()
            .items_center()
            .gap(theme::ICON_GAP)
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| this.run(Act::Open, Target::Task(show.clone()), window, cx)))
            .child(
                div()
                    .size(theme::ICON_LG)
                    .flex_none()
                    .rounded(theme::capsule(theme::RADIUS_SM))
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
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(text),
            )
            .when_some(time::split_machine(task).0, |d, m| d.child(tag(m.to_string())))
            .child(theme::status_dot(status))
            .when(touch && editing, |d| d.child(self.issue_popover(task, "issue", cx)))
            .when(touch, {
                let (weak, items, key) = (weak.clone(), items.clone(), key.clone());
                move |d| d.child(more_button(format!("task-menu-{key}"), theme::TOUCH_SM, menu_of(weak, items)))
            })
            .when(!touch, |d| {
                d.child(
                    div()
                        .absolute()
                        .right(theme::TIGHT_GAP)
                        .h_full()
                        .flex()
                        .items_center()
                        .pl(theme::ICON_GAP)
                        .rounded(theme::capsule(theme::RADIUS))
                        .bg(under)
                        .when(!editing, |d| d.invisible().group_hover(group.clone(), |s| s.visible()))
                        .when(self.timer.is_some(), |d| match target.clone() {
                            Some(t) if !running && !editing => d.child(self.start_button(format!("timer-start-{key}"), t, cx)),
                            Some(_) if editing => d.child(self.issue_popover(task, "issue", cx)),
                            None if local => d.child(self.issue_popover(task, "+ issue", cx)),
                            _ => d,
                        })
                        .when(self.has_any_agent_on(machine), |d| {
                            d.child(link(
                                SharedString::from(format!("add-agent-{key}")),
                                "+ agent",
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.add_agent(agent.clone(), None, window, cx);
                                }),
                            ))
                        })
                        .child(link(
                            SharedString::from(format!("add-terminal-{key}")),
                            "+ terminal",
                            cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.add_terminal(terminal.clone(), window, cx);
                            }),
                        ))
                        .child(more(&group, format!("task-menu-{key}"), menu_of(weak, items), false)),
                )
            })
            .context_menu(move |menu, _, _| fill_menu(menu, &weak2, &items2))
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
                let branch = names::branch(r.branch.as_deref(), r.main && r.on_default, &slug, repo_names)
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
                Button::new("new-bot-button")
                    .ghost()
                    .when(!touch, |b| b.xsmall())
                    .when(touch, |b| b.size(theme::TOUCH_SM))
                    .icon(Icon::new(IconName::Plus).size(if touch { theme::ICON_LG } else { theme::ICON_SM }).text_color(theme::faint()))
                    .tooltip(actions::action(Act::NewBot).label),
            )
            .on_open_change(move |open, window, cx| {
                weak.update(cx, |this, cx| this.adding_bot(*open, window, cx)).ok();
            })
            .content(move |_, _, _| {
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
                        div()
                            .capture_any_mouse_down({
                                let field = field.clone();
                                move |ev, _, cx| {
                                    if ev.button == MouseButton::Left {
                                        crate::platform::apply_web_text_input_config(&field.read(cx).text_input_configuration());
                                    }
                                }
                            })
                            .child(Input::new(&field).when(!touch, |i| i.small())),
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

    fn bot_tile(&self, bot: &BotInfo, selected: Option<&str>, cx: &mut Context<Self>) -> AnyElement {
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
            Some(image) => avatar.child(img(image.clone()).size_full().rounded(theme::capsule(theme::RADIUS_LG)).object_fit(ObjectFit::Cover)),
            None => avatar
                .rounded(theme::capsule(theme::RADIUS_LG))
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
                    theme::status_dot(s)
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
        let menu2 = menu.clone();
        let n = name.clone();
        let subtitle = bot.subtitle.clone().map(|s| {
            div().flex_1().min_w_0().truncate().child(s)
        });
        let machine_tag = machine.map(|m| {
            div()
                .flex_none()
                .max_w_full()
                .truncate()
                .px(theme::TIGHT_GAP)
                .rounded(theme::RADIUS_SM)
                .border_1()
                .border_color(theme::divider())
                .child(m)
        });
        let sub_line = (subtitle.is_some() || machine_tag.is_some()).then(|| {
            div()
                .flex()
                .items_center()
                .gap(theme::TIGHT_GAP)
                .min_w_0()
                .opacity(dim)
                .text_size(BOT_SUBTITLE)
                .text_color(theme::faint())
                .children(subtitle)
                .children(machine_tag)
        });
        let start = bot.timer.clone().filter(|_| self.timer.is_some() && !touch && !on_timer);
        // On touch the tile has no menu button: a long press opens its context menu, which leaves
        // the name and subtitle the room.
        let actions = (!touch).then(|| {
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .right(theme::TIGHT_GAP)
                .flex()
                .items_center()
                .invisible()
                .group_hover(group.clone(), |s| s.visible())
                .rounded(theme::capsule(theme::RADIUS))
                .bg(theme::selected())
                .when_some(start, |d, t| d.child(self.start_button(format!("{group}-timer-start"), t, cx)))
                .child(more(&group, format!("bot-{}-menu", group), menu, false))
        });
        div()
            .id(group.clone())
            .group(group.clone())
            .relative()
            .min_w_0()
            .when(touch, |d| d.min_h(theme::TOUCH))
            .py(theme::CARD_ROW_PAD_Y)
            .px(theme::CARD_ROW_PAD_X)
            .rounded(theme::capsule(theme::RADIUS))
            .flex()
            .items_center()
            .gap(theme::ICON_GAP)
            .cursor_pointer()
            .when(on, |d| d.bg(theme::selected()).children(theme::highlight(theme::capsule(theme::RADIUS))))
            .hover(|s| s.bg(theme::selected()))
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
                            .truncate()
                            .opacity(dim)
                            .text_size(theme::TEXT_NOTE)
                            .text_color(if on { theme::text() } else { theme::secondary() })
                            .child(name),
                    )
                    .children(sub_line)
                    .when_some(running, |d, r| {
                        d.child(div().flex().pt(theme::ROW_GAP).child(self.timer_pill(format!("{group}-timer"), &r, false, cx)))
                    }),
            )
            .children(actions)
            .context_menu(menu2)
            .into_any_element()
    }

    fn archived_rows(&self, task: &Path, now_ms: u64, cx: &mut Context<Self>) -> Vec<AnyElement> {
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
            .child(Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(theme::ICON_XS))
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

    fn terminal_row(&self, t: &TerminalInfo, task: Option<(PathBuf, &[String])>, shown: Option<&str>, cx: &mut Context<Self>) -> AnyElement {
        let name = self.terminal_title(&t.address, cx);
        let badge = task.is_none().then(|| t.machine()).flatten();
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
            place.filter(|p| !p.is_empty()),
            vec![Some((Act::Open, target))],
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
        badge: Option<&str>,
        right: Option<String>,
        note: Option<String>,
        items: MenuItems,
        cx: &mut Context<Self>,
        click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let touch = platform::is_touch(cx);
        let waiting = theme::status_wants_owner(status);
        let group = SharedString::from(id.clone());
        let weak = cx.entity().downgrade();
        let (weak2, items2) = (weak.clone(), items.clone());
        let row = if in_card {
            card_row(group.clone(), on).py(if touch { theme::ROW_PAD_Y } else { theme::CARD_ROW_PAD_Y })
        } else {
            list_row(group.clone(), on).py(theme::ROW_PAD_Y)
        };
        row.group(group.clone())
            .when(touch, |d| d.min_h(theme::TOUCH).items_center().pr(theme::TIGHT_GAP))
            .when(!touch, |d| d.items_start())
            .on_click(cx.listener(move |this, _, window, cx| click(this, window, cx)))
            .child(
                div()
                    .flex_none()
                    .w(theme::ICON_XS)
                    .h(theme::LINE)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(theme::status_dot(status)),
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
                            .when_some(badge, |d, b| d.child(tag(b.into())))
                            .when_some(right, |d, r| d.child(div().flex_none().text_xs().text_color(theme::faint()).child(r))),
                    )
                    .when_some(note, |d, n| d.child(div().truncate().text_xs().text_color(theme::faint()).child(n))),
            )
            .child(more(&group, format!("{id}-menu"), menu_of(weak, items), touch))
            .context_menu(move |menu, _, _| fill_menu(menu, &weak2, &items2))
            .into_any_element()
    }
}

/// A bot card's subtitle size.
const BOT_SUBTITLE: Rems = Rems(11. / theme::REM);

fn card_row(id: impl Into<ElementId>, on: bool) -> Stateful<Div> {
    lit_row(id, on, theme::style().glass_hover.unwrap_or_else(theme::surface)).px(theme::CARD_ROW_PAD_X)
}

fn more(group: &SharedString, id: String, menu: impl MenuBuilder, touch: bool) -> impl IntoElement {
    if touch {
        return more_button(id, theme::TOUCH_SM, menu).into_any_element();
    }
    div()
        .flex_none()
        .invisible()
        .group_hover(group.clone(), |s| s.visible())
        .child(
            Button::new(SharedString::from(id))
                .ghost()
                .xsmall()
                .icon(IconName::Ellipsis)
                .dropdown_menu(menu),
        )
        .into_any_element()
}

fn more_button(id: String, size: Rems, menu: impl MenuBuilder) -> impl IntoElement {
    div().flex_none().child(
        Button::new(SharedString::from(id))
            .ghost()
            .size(size)
            .icon(Icon::new(IconName::Ellipsis).size(theme::ICON).text_color(theme::faint()))
            .dropdown_menu(menu),
    )
}

trait MenuBuilder: Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {}
impl<F: Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static> MenuBuilder for F {}

fn menu_of(app: WeakEntity<Waddle>, items: MenuItems) -> impl MenuBuilder {
    move |menu, _, _| fill_menu(menu, &app, &items)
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
    let button = Button::new(SharedString::from(id)).ghost().h_auto().p_0().rounded_full().child(pill);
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
        item_row(label.clone(), None, platform::is_touch(cx)).when_some(status, |d, s| d.child(theme::status_dot(s)))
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
    div()
        .id(SharedString::from(format!("{line}-pill")))
        .flex_none()
        .h(theme::PILL)
        .px(theme::TIGHT_GAP)
        .flex()
        .items_center()
        .gap(theme::TIGHT_GAP)
        .rounded_full()
        .border_1()
        .border_color(colour)
        .text_color(colour)
        .child(Icon::new(icon).size(theme::ICON_XS))
        .child(number.to_string())
        .tooltip(move |window, cx| Tooltip::new(state.label()).build(window, cx))
}

fn tag(text: String) -> impl IntoElement {
    div()
        .flex_none()
        .px(theme::TIGHT_GAP)
        .rounded(theme::RADIUS_SM)
        .border_1()
        .border_color(theme::divider())
        .text_size(theme::TEXT_TINY)
        .text_color(theme::secondary())
        .child(text)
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

fn link(
    id: impl Into<ElementId>,
    text: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex_none()
        .px(theme::TIGHT_GAP)
        .rounded(theme::RADIUS_SM)
        .cursor_pointer()
        .text_xs()
        .text_color(theme::faint())
        .hover(|s| s.bg(theme::surface()).text_color(theme::text()))
        .on_click(on_click)
        .child(text)
}

/// A gear menu row for an on/off setting: the action's label, its state on the right.
fn toggle_item(weak: &WeakEntity<Waddle>, act: Act, status: &'static str) -> PopupMenuItem {
    let weak = weak.clone();
    PopupMenuItem::element(move |_, cx| {
        let touch = platform::is_touch(cx);
        div()
            .w_full()
            .h(if touch { theme::TOUCH } else { theme::ROW })
            .px(theme::MENU_ROW_PAD_X)
            .flex()
            .items_center()
            .justify_between()
            .gap(theme::HINT_GAP)
            .child(div().min_w_0().truncate().text_color(theme::text()).child(actions::action(act).label))
            .child(hint(status))
    })
    .on_click(move |_, window, cx| {
        weak.update(cx, |this, cx| this.run(act, Target::Focused, window, cx)).ok();
    })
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
        };
        let split = HashMap::from([("t1".to_string(), a.clone()), ("t2".to_string(), PathBuf::from("/gone"))]);
        assert_eq!(owner_task(&term("t1", "/tmp/s/scratchpad"), &tasks, &split), Some(a.clone()));
        assert_eq!(owner_task(&term("t1", "/h/.waddle/tasks/a/b/x"), &tasks, &split), Some(a));
        assert_eq!(owner_task(&term("t2", "/h/.waddle/tasks/a/b/x"), &tasks, &split), Some(b));
        assert_eq!(owner_task(&term("t2", "/tmp/s"), &tasks, &split), None);
        assert_eq!(owner_task(&term("t3", "/tmp/s"), &tasks, &split), None);
    }
}
