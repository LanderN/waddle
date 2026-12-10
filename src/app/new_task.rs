//! New task, laid out after Orca's new-workspace composer: a centred modal with the repos, the
//! task's name and, under Advanced, the branch type. Creating closes it at once; a pending row
//! in the sidebar shows the progress, and the task's tab opens with a new chat (see `add_agent`).

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::Paddock;
use crate::{projects, store, theme};

/// The modal's fields.
pub(super) struct NewTask {
    name: Entity<InputState>,
    filter: Entity<InputState>,
    repos: Vec<PathBuf>,
    picked: Vec<PathBuf>,
    kind: &'static str,
    /// The repo list is open.
    picking: bool,
    advanced: bool,
    /// Why the last try failed.
    error: Option<String>,
    _subs: Vec<Subscription>,
}

/// What a task is made from, kept to reopen the modal after a failure.
#[derive(Clone)]
struct Draft {
    name: String,
    repos: Vec<PathBuf>,
    kind: &'static str,
}

/// A task on its way: a sidebar row until its worktrees are made, or with why they were not.
pub(super) struct Pending {
    id: u64,
    draft: Draft,
    error: Option<String>,
}

impl Paddock {
    pub(super) fn new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_new_task(None, None, window, cx);
    }

    fn open_new_task(&mut self, draft: Option<Draft>, error: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Task name, e.g. Mark a Core Super boot good"));
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter repos"));
        if let Some(d) = &draft { name.update(cx, |s, cx| s.set_value(d.name.clone(), window, cx)) }
        let subs = vec![
            cx.subscribe_in(&name, window, |this: &mut Self, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { .. } => this.create_task(window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            }),
            cx.subscribe_in(&filter, window, |_, _, ev: &InputEvent, _, cx| {
                if let InputEvent::Change = ev { cx.notify() }
            }),
        ];
        name.update(cx, |s, cx| s.focus(window, cx));
        let (picked, kind) = draft.map(|d| (d.repos, d.kind)).unwrap_or((vec![], projects::KINDS[0]));
        self.new_task = Some(NewTask { name, filter, repos: projects::list(), picked, kind, picking: false,
            advanced: false, error, _subs: subs });
        cx.notify();
    }

    fn close_new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_task = None;
        self.sync(window, cx);
    }

    /// Closes the modal and makes the task's worktrees; its tab then opens with a new chat. A
    /// task that cannot be made keeps the modal open with the reason; a failed worktree undoes the
    /// others and leaves a row in the sidebar, which reopens the modal.
    fn create_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.new_task else { return };
        let draft = Draft { name: form.name.read(cx).value().trim().to_string(), repos: form.picked.clone(), kind: form.kind };
        if let Err(e) = projects::check(&draft.name, &draft.repos) {
            form.error = Some(e);
            return cx.notify();
        }
        self.new_task = None;
        self.next_pending += 1;
        let id = self.next_pending;
        self.pending.push(Pending { id, draft: draft.clone(), error: None });
        self.sync(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let made = cx.background_executor().spawn(async move { projects::create_task(&draft.name, &draft.repos, draft.kind) }).await;
            this.update_in(cx, |this, window, cx| match made {
                Ok(dir) => {
                    this.pending.retain(|p| p.id != id);
                    this.refresh_reviews(vec![dir.clone()], cx).detach();
                    this.add_agent(dir, window, cx);
                }
                Err(e) => this.task_failed(id, e, cx),
            }).ok();
        }).detach();
    }

    fn task_failed(&mut self, id: u64, error: String, cx: &mut Context<Self>) {
        if let Some(p) = self.pending.iter_mut().find(|p| p.id == id) { p.error = Some(error) }
        cx.notify();
    }

    /// A failed row reopens the modal with what it was made from.
    fn reopen_task(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.pending.iter().position(|p| p.id == id && p.error.is_some()) else { return };
        let p = self.pending.remove(i);
        self.open_new_task(Some(p.draft), p.error, window, cx);
    }

    /// The pending rows, under the listed tasks.
    pub(super) fn pending_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        self.pending.iter().map(|p| {
            let id = p.id;
            let failed = p.error.is_some();
            let icon = if failed {
                Icon::new(IconName::TriangleAlert).size(theme::ICON_LG).text_color(theme::error()).into_any_element()
            } else {
                Icon::new(IconName::LoaderCircle).size(theme::ICON_LG).text_color(theme::secondary())
                    .with_animation(("spin", id as usize), Animation::new(std::time::Duration::from_secs(1)).repeat(),
                        |icon, t| icon.rotate(percentage(t)))
                    .into_any_element()
            };
            div().id(("pending", id as usize)).mx_1().mt_1().px_2().py_2().rounded(theme::RADIUS_LG).flex().gap_2()
                .items_center().border_1().border_color(theme::divider()).bg(theme::surface())
                .when(failed, |d| d.cursor_pointer().hover(|s| s.bg(theme::selected())))
                .on_click(cx.listener(move |this, _, window, cx| this.reopen_task(id, window, cx)))
                .child(div().flex_none().child(icon))
                .child(div().flex_1().min_w_0().flex().flex_col()
                    .child(div().truncate().text_size(theme::TEXT_ROW).font_weight(FontWeight::MEDIUM).text_color(theme::text())
                        .child(p.draft.name.clone()))
                    .child(div().truncate().text_size(theme::TEXT_NOTE)
                        .text_color(if failed { theme::error() } else { theme::secondary() })
                        .child(p.error.clone().unwrap_or_else(|| "Creating worktrees…".into()))))
                .when(failed, |d| d.child(div().id(("dismiss", id as usize)).flex_none().p_1().rounded(theme::RADIUS_SM)
                    .hover(|s| s.bg(theme::selected()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.pending.retain(|p| p.id != id);
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .child(Icon::new(IconName::Close).size(theme::ICON_SM).text_color(theme::secondary()))))
                .into_any_element()
        }).collect()
    }

    /// The modal over the window, while it is open.
    pub(super) fn new_task_modal(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let form = self.new_task.as_ref()?;
        let slug = projects::slug(&form.name.read(cx).value());
        let card = div().id("new-task").w(theme::MODAL).max_h(relative(0.85)).flex().flex_col().gap_4().p_6()
            .rounded(theme::RADIUS_XL).border_1().border_color(theme::divider()).bg(theme::pane())
            .shadow(theme::shadow())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let k = &ev.keystroke;
                if k.key == "escape" { this.close_new_task(window, cx) }
                if k.key == "enter" && k.modifiers.control { this.create_task(window, cx) }
            }))
            .child(div().flex().items_center().justify_between()
                .child(div().text_base().font_weight(FontWeight::SEMIBOLD).text_color(theme::text()).child("Create task"))
                .child(div().id("close-new-task").p_1().rounded(theme::RADIUS_SM).opacity(0.7).cursor_pointer()
                    .hover(|s| s.opacity(1.).bg(theme::surface()))
                    .on_click(cx.listener(|this, _, window, cx| this.close_new_task(window, cx)))
                    .child(Icon::new(IconName::Close).size(theme::ICON_LG).text_color(theme::secondary()))))
            .child(div().id("new-task-body").flex_1().min_h_0().overflow_y_scroll().flex().flex_col().gap_4().pt_3()
                .child(self.repos_field(form, cx))
                .child(div().flex().flex_col().gap_1()
                    .child(field_label("Task").child(branch_chip(form.kind, &slug)))
                    .child(Input::new(&form.name).h(theme::FIELD)))
                .child(self.advanced_field(form, &slug, cx))
                .when_some(form.error.clone(), |d, e| d.child(div().px_3().py_2().rounded(theme::RADIUS_LG).border_1()
                    .border_color(theme::error().opacity(0.3)).bg(theme::error().opacity(0.1))
                    .text_xs().text_color(theme::error()).child(e))))
            .child(div().pt_2p5().flex().justify_end()
                .child(div().id("create-task").h(theme::ROW).px_3().rounded(theme::RADIUS_LG).flex().items_center().gap_1()
                    .bg(theme::primary()).text_color(theme::pane()).text_xs().font_weight(FontWeight::MEDIUM)
                    .cursor_pointer().hover(|s| s.opacity(0.9))
                    .on_click(cx.listener(|this, _, window, cx| this.create_task(window, cx)))
                    .child("Create task")
                    .child(div().ml_1().px_1p5().py_px().rounded(theme::RADIUS_SM).border_1()
                        .border_color(theme::pane().opacity(0.25)).text_size(theme::TEXT_TINY).child("Ctrl ↵"))));
        Some(div().id("new-task-scrim").absolute().inset_0().occlude().flex().items_center().justify_center()
            .bg(theme::scrim())
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.close_new_task(window, cx)))
            .child(card)
            .into_any_element())
    }

    /// The repos: a closed field naming the picked ones, or the list to pick from.
    fn repos_field(&self, form: &NewTask, cx: &mut Context<Self>) -> impl IntoElement {
        let names = form.picked.iter().map(|p| projects::name(p)).collect::<Vec<_>>().join(", ");
        let shell = div().id("repos-field").h(theme::FIELD).px_3().rounded(theme::RADIUS_LG).border_1()
            .border_color(if form.picking { theme::secondary() } else { theme::divider() })
            .flex().items_center().gap_2().cursor_pointer().text_sm()
            .on_click(cx.listener(|this, _, window, cx| {
                if let Some(form) = &mut this.new_task {
                    form.picking = !form.picking;
                    if form.picking { form.filter.update(cx, |s, cx| s.focus(window, cx)) }
                }
                cx.notify();
            }))
            .child(div().flex_1().min_w_0().truncate()
                .text_color(if names.is_empty() { theme::faint() } else { theme::text() })
                .child(if names.is_empty() { "Pick one or more repos".to_string() } else { names }))
            .child(Icon::new(IconName::ChevronsUpDown).size(theme::ICON).text_color(theme::faint()));
        let mut field = div().flex().flex_col().gap_1().child(field_label("Repos")).child(shell);
        if form.picking {
            let filter = form.filter.read(cx).value().to_lowercase();
            let mut list = div().id("repo-list").max_h(theme::LIST_SM).overflow_y_scroll().flex().flex_col().p_1();
            for p in form.repos.iter().filter(|p| projects::name(p).to_lowercase().contains(&filter)) {
                let on = form.picked.contains(p);
                let path = p.clone();
                list = list.child(div().id(SharedString::from(p.to_string_lossy().to_string())).h(theme::FIELD).px_3()
                    .rounded(theme::RADIUS).flex().items_center().gap_2().text_size(theme::TEXT_ROW).cursor_pointer()
                    .hover(|s| s.bg(theme::surface()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(form) = &mut this.new_task {
                            match form.picked.iter().position(|x| *x == path) {
                                Some(i) => { form.picked.remove(i); }
                                None => form.picked.push(path.clone()),
                            }
                        }
                        cx.notify();
                    }))
                    .child(div().w(theme::ICON).flex_none().when(on, |d| d
                        .child(Icon::new(IconName::Check).size(theme::ICON).text_color(theme::primary()))))
                    .child(div().flex_none().text_color(theme::text()).child(projects::name(p)))
                    .child(div().flex_1().min_w_0().truncate().text_size(theme::TEXT_NOTE).text_color(theme::faint())
                        .child(store::tilde(p))));
            }
            field = field.child(div().rounded(theme::RADIUS_LG).border_1().border_color(theme::divider()).bg(theme::sidebar())
                .flex().flex_col()
                .child(div().p_1().border_b_1().border_color(theme::divider())
                    .child(Input::new(&form.filter).appearance(false)
                        .prefix(Icon::new(IconName::Search).size(theme::ICON).text_color(theme::faint()))))
                .child(list));
        }
        field
    }

    /// Advanced: the branch type, and where the task's folder goes.
    fn advanced_field(&self, form: &NewTask, slug: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let toggle = div().id("advanced").flex().items_center().gap_1().text_xs().text_color(theme::secondary())
            .cursor_pointer().hover(|s| s.text_color(theme::text()))
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(form) = &mut this.new_task { form.advanced = !form.advanced }
                cx.notify();
            }))
            .child("Advanced")
            .child(Icon::new(if form.advanced { IconName::ChevronDown } else { IconName::ChevronRight })
                .size(theme::ICON_SM));
        let mut kinds = div().flex().flex_wrap().gap_1();
        for kind in projects::KINDS {
            let on = form.kind == kind;
            kinds = kinds.child(div().id(kind).h(theme::CHIP).px_2().rounded(theme::RADIUS).flex().items_center()
                .text_size(theme::TEXT_SMALL).cursor_pointer().border_1()
                .border_color(if on { theme::secondary() } else { theme::divider() })
                .text_color(if on { theme::text() } else { theme::secondary() })
                .hover(|s| s.bg(theme::surface()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(form) = &mut this.new_task { form.kind = kind }
                    cx.notify();
                }))
                .child(kind));
        }
        let folder = if slug.is_empty() { String::new() } else { format!("~/.worktrees/{slug}/") };
        div().flex().flex_col().child(toggle).when(form.advanced, |d| d.child(div().mt_2().flex().flex_col()
            .child(advanced_row("Branch type", kinds))
            .child(advanced_row("Folder", div().text_size(theme::TEXT_SMALL).text_color(theme::faint()).child(folder)))))
    }
}

/// A field's label row: one line, small, muted, with room on the right.
fn field_label(text: &'static str) -> Div {
    div().h(theme::LINE).flex().items_center().justify_between()
        .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(theme::secondary()).child(text))
}

/// The branch the task gets, beside the name's label.
fn branch_chip(kind: &str, slug: &str) -> impl IntoElement {
    let branch = if slug.is_empty() { format!("{kind}/…") } else { format!("{kind}/{slug}") };
    div().h(theme::LINE).max_w(theme::CHIP_MAX).px_1p5().rounded(theme::RADIUS_LG).border_1().border_color(theme::divider())
        .bg(theme::surface().opacity(0.3)).flex().items_center()
        .font_family(theme::MONO).text_size(theme::TEXT_NOTE).text_color(theme::secondary())
        .child(div().truncate().child(branch))
}

fn advanced_row(key: &'static str, value: impl IntoElement) -> impl IntoElement {
    div().min_h(theme::FOOT).py_1().flex().items_center().border_b_1().border_color(theme::divider())
        .child(div().w(theme::LABEL).flex_none().text_xs().text_color(theme::secondary()).child(key))
        .child(div().flex_1().min_w_0().child(value))
}
