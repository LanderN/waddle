//! The time tracker in the sidebar (see `timer` in the server): the strip on top, the pill on a
//! task card or bot tile, the hover button that starts a bot's timer, and the popup that sets a
//! task's issue by hand.

use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::Input;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Icon, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use waddle_protocol::model::RunningTimer;
use waddle_protocol::time;
use waddle_protocol::wire::ClientMsg;

use super::{Waddle, names, sidebar};
use crate::{platform, theme, ui};

/// The running timer's colour and its tint behind the strip and pills.
fn run() -> Hsla {
    theme::success()
}

fn run_bg(strength: f32) -> Hsla {
    run().opacity(strength)
}

fn elapsed(r: &RunningTimer) -> String {
    time::hm(platform::now_secs() - r.since)
}

impl Waddle {
    /// The task's timer target (see `names::timer_target`).
    pub(super) fn task_target(&self, task: &Path) -> Option<String> {
        let issue = self.tasks.iter().find(|t| t.path == task).and_then(|t| t.issue.as_deref());
        let branches = self.reviews.get(task).into_iter().flatten().filter_map(|r| r.branch.as_deref());
        names::timer_target(issue, branches, &sidebar::task_slug(task, &self.home).unwrap_or_default(), &self.issue_teams)
    }

    /// The running timer when its target is `target`.
    pub(super) fn running_on(&self, target: Option<&str>) -> Option<&RunningTimer> {
        self.timer.as_ref()?.running_on(target?)
    }

    pub(super) fn start_timer(&self, target: String) {
        self.client.send(ClientMsg::StartTimer { target });
    }

    pub(super) fn stop_timer(&self) {
        self.client.send(ClientMsg::StopTimer);
    }

    /// Opens the issue popup for `task`, its field holding the issue set by hand; `None` closes it.
    pub(super) fn editing_issue(&mut self, task: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(t) = &task {
            let issue = self.tasks.iter().find(|i| &i.path == t).and_then(|i| i.issue.clone()).unwrap_or_default();
            self.issue_field.update(cx, |s, cx| {
                s.set_value(issue, window, cx);
                s.focus(window, cx);
            });
        }
        self.issue_task = task;
        cx.notify();
    }

    /// Sends the popup's field as its task's issue (an empty one clears it) and closes the popup.
    pub(super) fn save_issue(&mut self, clear: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = self.issue_task.take() else { return };
        let value = self.issue_field.read(cx).value().trim().to_string();
        let issue = (!clear && !value.is_empty()).then_some(value);
        self.client.send(ClientMsg::SetTaskIssue { task, issue });
        self.sync_views(window, cx);
        cx.notify();
    }

    /// The strip pinned on top of the sidebar: the running target and title, its elapsed time and
    /// a stop button, or "Not tracking". A click on the target opens `timer_details`. None without
    /// a `timer_command`.
    pub(super) fn timer_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let timer = self.timer.as_ref()?;
        let touch = platform::is_touch(cx);
        let running = timer.running.is_some();
        let h = if touch { theme::TOUCH } else { theme::ROW };
        let strip = div()
            .flex_none()
            .h(h)
            .pr(theme::TIGHT_GAP)
            .flex()
            .items_center()
            .gap(theme::ICON_GAP)
            // A capsule inset from the sidebar's edges; a running timer tints it.
            .mx(theme::LIST_PAD).mt(theme::LIST_PAD)
            .text_size(theme::TEXT_NOTE)
            .font_weight(FontWeight::MEDIUM)
            .whitespace_nowrap();
        let strip = ui::surface(strip, theme::CAPSULE, if running { transparent_black() } else { theme::glass() })
            .when(running, |d| d.border_color(run().opacity(0.25)));
        let Some(r) = &timer.running else {
            let dim = theme::faint().opacity(0.6);
            return Some(
                strip
                    .pl(theme::ROW_PAD_X)
                    .child(Icon::new(IconName::Timer).size(theme::ICON_SM).text_color(dim))
                    .child(div().text_color(theme::faint()).child("Not tracking"))
                    .into_any_element(),
            );
        };
        let key = time::is_issue_key(&r.target);
        let size = if touch { theme::TOUCH_SM } else { theme::LINE };
        // Its hover fills the strip, a capsule too.
        let trigger = ui::ghost_button(Button::new("timer-details-trigger"))
            .w_full()
            .h(h)
            .pl(theme::ROW_PAD_X)
            .pr(theme::TIGHT_GAP)
            .text_size(theme::TEXT_NOTE)
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(theme::ICON_GAP)
                    .overflow_hidden()
                    .child(Icon::new(IconName::Timer).size(theme::ICON_SM).text_color(run()))
                    .child(div().flex_none().text_color(if key { run() } else { theme::text() }).child(r.target.clone()))
                    .children(r.details.title.clone().map(|t| {
                        div().flex_1().min_w_0().truncate().text_color(theme::secondary()).child(format!("· {t}"))
                    }))
                    .child(div().flex_none().ml_auto().text_color(theme::text()).child(elapsed(r))),
            );
        let details = r.clone();
        Some(
            strip
                .bg(run_bg(0.14))
                .child(
                    Popover::new("timer-details")
                        .anchor(Anchor::TopLeft)
                        .trigger(trigger)
                        .trigger_style(StyleRefinement::default().flex_1().min_w_0())
                        .content(move |_, _, _| timer_details(&details, touch)),
                )
                .child(
                    div()
                        .id("timer-stop")
                        .flex_none()
                        .size(size)
                        .rounded(theme::CAPSULE)
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::text().opacity(0.07)))
                        .on_click(cx.listener(|this, _, _, _| this.stop_timer()))
                        .child(div().size(px(9.)).rounded(theme::RADIUS_XS).bg(theme::secondary())),
                )
                .into_any_element(),
        )
    }

    /// The base of a timer pill: an outline pill in `colour` that stops the click from reaching
    /// the row.
    fn pill_base(id: SharedString, colour: Hsla, on_click: impl Fn(&mut Waddle) + 'static, cx: &mut Context<Self>) -> Stateful<Div> {
        ui::outline_pill(colour)
            .id(id.clone())
            .group(id)
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                on_click(this);
            }))
    }

    /// The green pill of a running timer: its target when `label`, and its elapsed time. A click
    /// stops it.
    pub(super) fn timer_pill(&self, id: String, r: &RunningTimer, label: bool, cx: &mut Context<Self>) -> AnyElement {
        let group = SharedString::from(id);
        Self::pill_base(group.clone(), run(), |this| this.stop_timer(), cx)
            .bg(run_bg(0.14))
            .hover(|s| s.bg(run_bg(0.22)))
            // Swaps the icons with visibility, not display: gpui sees a group hover only while
            // painting, so a child that `group_hover` turns from hidden to shown is painted
            // without having been prepainted, and gpui panics.
            .child(
                div()
                    .relative()
                    .flex()
                    .child(div().flex().group_hover(group.clone(), |s| s.invisible()).child(Icon::new(IconName::Timer).size(theme::ICON_XS)))
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .invisible()
                            .group_hover(group, |s| s.visible())
                            .child(Icon::new(IconName::Square).size(theme::ICON_XS)),
                    ),
            )
            .when(label, |d| d.child(r.target.clone()))
            .child(div().text_color(theme::text()).child(elapsed(r)))
            .into_any_element()
    }

    /// The quiet pill of a task's timer target while its timer isn't running. A click starts it.
    pub(super) fn idle_pill(&self, id: String, target: String, cx: &mut Context<Self>) -> AnyElement {
        let start = target.clone();
        // `divider` would vanish on a card as light as it.
        Self::pill_base(SharedString::from(id), theme::faint().opacity(0.4), move |this| this.start_timer(start.clone()), cx)
            .text_color(theme::faint())
            .hover(|s| s.border_color(theme::faint()).text_color(theme::secondary()))
            .child(Icon::new(IconName::Timer).size(theme::ICON_XS))
            .child(target)
            .into_any_element()
    }

    /// The hover button that starts the timer on `target`.
    pub(super) fn start_button(&self, id: String, target: String, cx: &mut Context<Self>) -> impl IntoElement {
        ui::ghost_button(Button::new(SharedString::from(id)))
            .xsmall()
            .icon(Icon::new(IconName::Timer).size(theme::ICON_SM).text_color(theme::faint()))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.start_timer(target.clone());
            }))
    }

    /// The issue popup for `task`, opening from a `label` link: a field that sets the issue on
    /// Enter (an empty one clears it), and Clear while one is set by hand.
    pub(super) fn issue_popover(&self, task: &Path, label: &'static str, cx: &mut Context<Self>) -> impl IntoElement {
        let touch = platform::is_touch(cx);
        let key = task.display().to_string();
        let field = self.issue_field.clone();
        let set = self.tasks.iter().any(|t| t.path == task && t.issue.is_some());
        let (weak, weak2, task) = (cx.entity().downgrade(), cx.entity().downgrade(), task.to_path_buf());
        Popover::new(SharedString::from(format!("issue-{key}")))
            .open(self.issue_task.as_ref() == Some(&task))
            .trigger(
                ui::ghost_button(Button::new(SharedString::from(format!("issue-link-{key}"))))
                    .when(!touch, |b| b.xsmall())
                    .when(touch, |b| b.small())
                    .text_xs()
                    .text_color(theme::faint())
                    .label(label),
            )
            .on_open_change(move |open, window, cx| {
                let task = open.then(|| task.clone());
                weak.update(cx, |this, cx| this.editing_issue(task, window, cx)).ok();
            })
            .content(move |_, _, cx| {
                let weak = weak2.clone();
                div()
                    .w(theme::POPOVER)
                    .flex()
                    .flex_col()
                    .gap(theme::TIGHT_GAP)
                    .child(
                        ui::field(Input::new(&field).when(!touch, |i| i.small()), field.read(cx).text_input_configuration(), theme::CAPSULE),
                    )
                    .when(set, |d| {
                        d.child(
                            ui::ghost_button(Button::new("issue-clear"))
                                .when(!touch, |b| b.xsmall())
                                .when(touch, |b| b.small())
                                .label("Clear")
                                .on_click(move |_, window, cx| {
                                    weak.update(cx, |this, cx| this.save_issue(true, window, cx)).ok();
                                }),
                        )
                    })
            })
    }
}

/// The strip's popover: the running timer's title, project, labels, elapsed time and start, and
/// the tracker's links.
fn timer_details(r: &RunningTimer, touch: bool) -> impl IntoElement + use<> {
    let d = &r.details;
    let heading = match &d.title {
        Some(t) if t != &r.target => format!("{} {t}", r.target),
        _ => r.target.clone(),
    };
    let (_, hour, min) = platform::local(r.since);
    div()
        .w(theme::POPOVER)
        .flex()
        .flex_col()
        .gap(theme::TIGHT_GAP)
        .text_size(theme::TEXT_ROW)
        // The popover inherits the strip's nowrap; a long title wraps.
        .whitespace_normal()
        .child(div().font_weight(FontWeight::SEMIBOLD).text_color(theme::text()).child(heading))
        .children(d.project.clone().map(|p| div().truncate().text_color(theme::faint()).child(p)))
        .when(!d.labels.is_empty(), |el| {
            el.child(div().flex().flex_wrap().gap(theme::TIGHT_GAP).children(d.labels.iter().map(|l| {
                let colour = u32::from_str_radix(l.color.trim_start_matches('#'), 16).map_or_else(|_| theme::secondary(), theme::c);
                div()
                    .px(theme::ICON_GAP)
                    .rounded_full()
                    .text_size(theme::TEXT_TINY)
                    .text_color(colour)
                    .bg(colour.opacity(0.15))
                    .child(l.name.clone())
            })))
        })
        .child(div().text_color(theme::secondary()).child(format!("{} · since {hour:02}:{min:02}", elapsed(r))))
        .children(d.links.iter().enumerate().map(|(i, l)| {
            let url = l.url.clone();
            div()
                .id(("timer-link", i))
                .cursor_pointer()
                .text_color(theme::primary())
                .hover(|s| s.underline())
                .when(touch, |el| el.h(theme::TOUCH_SM).flex().items_center())
                .on_click(move |_, _, cx| cx.open_url(&url))
                .child(format!("{} ↗", l.text))
        }))
}
