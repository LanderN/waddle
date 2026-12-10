//! New task, laid out after Orca's new-workspace composer: a centred modal where the person
//! describes the task. Creating closes it at once; a pending row in the sidebar shows the
//! progress while `planner` picks the repos, branch type and name and the worktrees are made, and
//! the task's tab then opens with a chat whose first message is the description.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::Paddock;
use crate::{planner, projects, theme};

/// The modal's field.
pub(super) struct NewTask {
    text: Entity<TextareaState>,
    /// Why the last try failed.
    error: Option<String>,
    _subs: Vec<Subscription>,
}

/// A task on its way: a sidebar row while it is planned and its worktrees are made, or with why
/// that failed.
pub(super) struct Pending {
    id: u64,
    /// The description, kept to reopen the modal after a failure.
    text: String,
    /// The description's first line, then the task's name once planned.
    title: String,
    stage: &'static str,
    error: Option<String>,
}

impl Paddock {
    pub(super) fn new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_new_task(String::new(), None, window, cx);
    }

    fn open_new_task(&mut self, text: String, error: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let field = cx.new(|cx| TextareaState::new(window, cx).auto_grow(5, 14).placeholder("Describe the task"));
        field.update(cx, |s, cx| { s.set_value(text, window, cx); s.focus(window, cx) });
        let subs = vec![cx.subscribe_in(&field, window, |this: &mut Self, _, ev: &InputEvent, window, cx| match ev {
            // Enter makes a new line; Ctrl+Enter creates.
            InputEvent::PressEnter { secondary: true, .. } => this.create_task(window, cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        })];
        self.new_task = Some(NewTask { text: field, error, _subs: subs });
        cx.notify();
    }

    fn close_new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_task = None;
        self.sync(window, cx);
    }

    /// Closes the modal, plans the task (see `planner`) and makes its worktrees; its tab then opens
    /// with a chat that starts on the description. A failure leaves a row in the sidebar, which
    /// reopens the modal with the description.
    fn create_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.new_task else { return };
        let text = form.text.read(cx).value().trim().to_string();
        if text.is_empty() {
            form.error = Some("Describe the task".into());
            return cx.notify();
        }
        self.new_task = None;
        self.next_pending += 1;
        let id = self.next_pending;
        let title = text.lines().next().unwrap_or_default().to_string();
        self.pending.push(Pending { id, text: text.clone(), title, stage: "Planning…", error: None });
        self.sync(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let asked = text.clone();
            let plan = match cx.background_executor().spawn(async move { planner::plan(&asked) }).await {
                Ok(plan) => plan,
                Err(e) => { this.update(cx, |this, cx| this.task_failed(id, e, cx)).ok(); return }
            };
            this.update(cx, |this, cx| {
                if let Some(p) = this.pending.iter_mut().find(|p| p.id == id) {
                    p.title = plan.slug.clone();
                    p.stage = "Creating worktrees…";
                }
                cx.notify();
            }).ok();
            let made = cx.background_executor().spawn(async move { projects::create_task(&plan.slug, &plan.repos, plan.kind) }).await;
            this.update_in(cx, |this, window, cx| match made {
                Ok(dir) => {
                    this.pending.retain(|p| p.id != id);
                    this.refresh_reviews(vec![dir.clone()], cx).detach();
                    let chat = this.add_agent(dir, window, cx);
                    this.send(&chat, text, false, cx).ok();
                }
                Err(e) => this.task_failed(id, e, cx),
            }).ok();
        }).detach();
    }

    fn task_failed(&mut self, id: u64, error: String, cx: &mut Context<Self>) {
        if let Some(p) = self.pending.iter_mut().find(|p| p.id == id) { p.error = Some(error) }
        cx.notify();
    }

    /// A failed row reopens the modal with the description.
    fn reopen_task(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.pending.iter().position(|p| p.id == id && p.error.is_some()) else { return };
        let p = self.pending.remove(i);
        self.open_new_task(p.text, p.error, window, cx);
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
                        .child(p.title.clone()))
                    .child(div().truncate().text_size(theme::TEXT_NOTE)
                        .text_color(if failed { theme::error() } else { theme::secondary() })
                        .child(p.error.clone().unwrap_or_else(|| p.stage.into()))))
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
        let card = div().id("new-task").w(theme::MODAL).max_h(relative(0.85)).flex().flex_col().gap_4().p_6()
            .rounded(theme::RADIUS_XL).border_1().border_color(theme::divider()).bg(theme::pane())
            .shadow(theme::shadow())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" { this.close_new_task(window, cx) }
            }))
            .child(div().flex().items_center().justify_between()
                .child(div().text_base().font_weight(FontWeight::SEMIBOLD).text_color(theme::text()).child("Create task"))
                .child(div().id("close-new-task").p_1().rounded(theme::RADIUS_SM).opacity(0.7).cursor_pointer()
                    .hover(|s| s.opacity(1.).bg(theme::surface()))
                    .on_click(cx.listener(|this, _, window, cx| this.close_new_task(window, cx)))
                    .child(Icon::new(IconName::Close).size(theme::ICON_LG).text_color(theme::secondary()))))
            .child(div().id("new-task-body").flex_1().min_h_0().overflow_y_scroll().flex().flex_col().gap_4().pt_3()
                .child(div().px_3().py_2().rounded(theme::RADIUS_LG).border_1().border_color(theme::divider())
                    .text_size(theme::TEXT_ROW)
                    .child(Textarea::new(&form.text).appearance(false)))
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
}
