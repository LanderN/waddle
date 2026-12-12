//! New task, laid out after Orca's new-workspace composer: a centred modal where the person
//! describes the task. Creating closes it at once; a pending row in the sidebar shows the
//! progress while `planner` names it, and the task's tab then opens on its empty folder with a chat
//! whose first message is the description and any pasted images. With machines connected, the modal also picks the
//! machine the task's folder is made on (see `machine`).

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::Paddock;
use crate::agent::Agent;
use crate::chat::image_message;
use crate::chat_view::{clipboard_images, thumbnail};
use crate::{machine, planner, projects, theme};

/// The modal's field.
pub(super) struct NewTask {
    text: Entity<TextareaState>,
    /// Pasted images, as (mime type, bytes).
    images: Vec<(String, Vec<u8>)>,
    /// Which coding agent runs the task's initial chat.
    agent: Agent,
    /// The machine to make it on; none for this one.
    machine: Option<String>,
    /// Why the last try failed.
    error: Option<String>,
    _subs: Vec<Subscription>,
}

/// A task on its way: a sidebar row while it is named, or with why that failed.
pub(super) struct Pending {
    id: u64,
    /// The description, kept to reopen the modal after a failure.
    text: String,
    /// The pasted images, kept with the description.
    images: Vec<(String, Vec<u8>)>,
    /// The description's first line.
    title: String,
    /// The agent chosen for the task, kept with the description.
    agent: Agent,
    /// The machine it is made on, kept with the description.
    machine: Option<String>,
    error: Option<String>,
}

impl Paddock {
    pub(super) fn new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_new_task(String::new(), vec![], Agent::preferred(), None, None, window, cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn open_new_task(&mut self, text: String, images: Vec<(String, Vec<u8>)>, agent: Agent, machine: Option<String>, error: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let field = cx.new(|cx| TextareaState::new(window, cx).auto_grow(5, 14).placeholder("Describe the task"));
        field.update(cx, |s, cx| { s.set_value(text, window, cx); s.focus(window, cx) });
        let subs = vec![cx.subscribe_in(&field, window, |this: &mut Self, _, ev: &InputEvent, window, cx| match ev {
            // Enter makes a new line; Ctrl+Enter creates.
            InputEvent::PressEnter { secondary: true, .. } => this.create_task(window, cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        })];
        self.new_task = Some(NewTask { text: field, images, agent, machine, error, _subs: subs });
        cx.notify();
    }

    fn close_new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_task = None;
        self.sync(window, cx);
    }

    /// Closes the modal, names the task (see `planner`) and makes its folder; its tab then opens
    /// with a chat that starts on the description. A failure leaves a row in the sidebar, which
    /// reopens the modal with the description.
    fn create_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.new_task else { return };
        let text = form.text.read(cx).value().trim().to_string();
        if text.is_empty() {
            form.error = Some("Describe the task".into());
            return cx.notify();
        }
        let agent = form.agent;
        let on = form.machine.take();
        let images = std::mem::take(&mut form.images);
        Agent::set_preferred(agent).ok();
        // The task folders on that machine, for the planner to name the new one apart.
        let taken: Vec<String> = on.as_ref().and_then(|m| self.listings.get(m)?.as_ref().ok())
            .map(|l| l.tasks.iter().map(|t| projects::name(&t.0)).collect()).unwrap_or_default();
        self.new_task = None;
        self.next_pending += 1;
        let id = self.next_pending;
        let title = text.lines().next().unwrap_or_default().to_string();
        self.pending.push(Pending { id, text: text.clone(), images: images.clone(), title, agent, machine: on.clone(), error: None });
        self.sync(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let asked = text.clone();
            let made = cx.background_executor().spawn(async move { match &on {
                None => planner::plan(agent, &asked, projects::taken).and_then(|slug| projects::create_task(&slug)),
                Some(m) => planner::plan(agent, &asked, |slug| taken.iter().any(|t| t == slug)).and_then(|slug| machine::create_task(m, &slug)),
            }}).await;
            this.update_in(cx, |this, window, cx| match made {
                Ok(dir) => {
                    this.pending.retain(|p| p.id != id);
                    // Listed now rather than at the machine's next listing.
                    if let (Some(m), _) = machine::split(&dir)
                        && let Some(Ok(listing)) = this.listings.get_mut(m) { listing.tasks.push((dir.clone(), vec![])) }
                    this.load_folders();
                    this.reviews.insert(dir.clone(), vec![]);
                    let chat = this.add_agent(dir, Some(agent), window, cx);
                    let line = if images.is_empty() { text } else { image_message(&text, &images) };
                    this.send(&chat, line, false, cx).ok();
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
        self.open_new_task(p.text, p.images, p.agent, p.machine, p.error, window, cx);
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
            div().id(("pending", id as usize)).px(theme::ROW_PAD_X).py(theme::ROW_PAD_Y).rounded(theme::RADIUS_LG).flex().gap(theme::ICON_GAP)
                .items_center().border_1().border_color(theme::divider()).bg(theme::surface())
                .when(failed, |d| d.cursor_pointer().hover(|s| s.bg(theme::selected())))
                .on_click(cx.listener(move |this, _, window, cx| this.reopen_task(id, window, cx)))
                .child(div().flex_none().child(icon))
                .child(div().flex_1().min_w_0().flex().flex_col().gap(theme::SUBLINE_GAP)
                    .child(div().truncate().text_size(theme::TEXT_ROW).font_weight(FontWeight::MEDIUM).text_color(theme::text())
                        .child(p.title.clone()))
                    .child(div().truncate().text_size(theme::TEXT_NOTE)
                        .text_color(if failed { theme::error() } else { theme::secondary() })
                        .child(p.error.clone().unwrap_or_else(|| "Naming…".into()))))
                .when(failed, |d| d.child(div().id(("dismiss", id as usize)).flex_none().p(theme::TIGHT_GAP).rounded(theme::RADIUS_SM)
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

    /// The agent picker pills (Claude / Antigravity).
    fn agent_choice(&self, picked: Agent, cx: &mut Context<Self>) -> AnyElement {
        div().flex().flex_wrap().items_center().gap(theme::TIGHT_GAP).children(Agent::ALL.into_iter().enumerate().map(|(i, a)| {
            let on = a == picked;
            div().id(("agent-choice", i)).h(theme::LINE).px(theme::ROW_PAD_X).rounded(theme::RADIUS_LG).flex().items_center()
                .border_1().border_color(theme::divider()).text_xs().cursor_pointer()
                .when(on, |d| d.bg(theme::selected()).text_color(theme::text()))
                .when(!on, |d| d.text_color(theme::secondary()).hover(|s| s.bg(theme::surface())))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(form) = &mut this.new_task { form.agent = a }
                    cx.notify();
                }))
                .child(a.label())
        })).into_any_element()
    }

    /// The machines a task can be made on, this one first, while another is connected.
    fn machine_choice(&self, picked: Option<&str>, cx: &mut Context<Self>) -> Option<AnyElement> {
        let mut others: Vec<&String> = self.listings.iter().filter(|(_, l)| l.is_ok()).map(|(m, _)| m).collect();
        if others.is_empty() { return None }
        others.sort();
        let choices = std::iter::once(None).chain(others.into_iter().map(|m| Some(m.clone())));
        Some(div().flex().flex_wrap().items_center().gap(theme::TIGHT_GAP).children(choices.enumerate().map(|(i, m)| {
            let on = m.as_deref() == picked;
            let label = m.clone().unwrap_or_else(|| "This machine".into());
            div().id(("machine", i)).h(theme::LINE).px(theme::ROW_PAD_X).rounded(theme::RADIUS_LG).flex().items_center()
                .border_1().border_color(theme::divider()).text_xs().cursor_pointer()
                .when(on, |d| d.bg(theme::selected()).text_color(theme::text()))
                .when(!on, |d| d.text_color(theme::secondary()).hover(|s| s.bg(theme::surface())))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(form) = &mut this.new_task { form.machine = m.clone() }
                    cx.notify();
                }))
                .child(label)
        })).into_any_element())
    }

    /// The modal over the window, while it is open.
    pub(super) fn new_task_modal(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let form = self.new_task.as_ref()?;
        let paste_entity = cx.entity().downgrade();
        let thumbs = form.images.iter().enumerate().map(|(i, (mime, bytes))| {
            thumbnail(mime, bytes, i, cx.listener(move |this, _, _, cx| {
                if let Some(form) = &mut this.new_task { form.images.remove(i); }
                cx.notify();
            }))
        });
        let card = div().id("new-task").w(theme::MODAL).max_h(relative(0.85)).flex().flex_col().gap(theme::SECTION_GAP).p(theme::CARD_PAD)
            .rounded(theme::RADIUS_XL).border_1().border_color(theme::divider()).bg(theme::pane())
            .shadow(theme::shadow())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" { this.close_new_task(window, cx) }
            }))
            .child(div().flex().items_center().justify_between()
                .child(div().text_base().font_weight(FontWeight::SEMIBOLD).text_color(theme::text()).child("Create task"))
                .child(div().id("close-new-task").p(theme::TIGHT_GAP).rounded(theme::RADIUS_SM).opacity(0.7).cursor_pointer()
                    .hover(|s| s.opacity(1.).bg(theme::surface()))
                    .on_click(cx.listener(|this, _, window, cx| this.close_new_task(window, cx)))
                    .child(Icon::new(IconName::Close).size(theme::ICON_LG).text_color(theme::secondary()))))
            .child(div().id("new-task-body").flex_1().min_h_0().overflow_y_scroll().flex().flex_col().gap(theme::SECTION_GAP)
                .child(div().px(theme::PANEL_PAD).py(theme::ICON_GAP).rounded(theme::RADIUS_LG).border_1().border_color(theme::divider())
                    .text_size(theme::TEXT_ROW)
                    .child(Textarea::new(&form.text).appearance(false).on_paste(move |item, _, cx| {
                        paste_entity.update(cx, |this, cx| {
                            let images = clipboard_images(item);
                            let took = !images.is_empty();
                            if let Some(form) = &mut this.new_task { form.images.extend(images) }
                            cx.notify();
                            took
                        }).unwrap_or(false)
                    })))
                .when(!form.images.is_empty(), |d| d.child(div().flex().flex_wrap().gap(theme::ICON_GAP).children(thumbs)))
                .child(self.agent_choice(form.agent, cx))
                .when_some(self.machine_choice(form.machine.as_deref(), cx), |d, row| d.child(row))
                .when_some(form.error.clone(), |d, e| d.child(div().px(theme::PANEL_PAD).py(theme::ICON_GAP).rounded(theme::RADIUS_LG).border_1()
                    .border_color(theme::error().opacity(0.3)).bg(theme::error().opacity(0.1))
                    .text_xs().text_color(theme::error()).child(e))))
            .child(div().flex().justify_end()
                .child(div().id("create-task").h(theme::ROW).px(theme::ROW_PAD_X).rounded(theme::RADIUS_LG).flex().items_center().gap(theme::TIGHT_GAP)
                    .bg(theme::primary()).text_color(theme::pane()).text_xs().font_weight(FontWeight::MEDIUM)
                    .cursor_pointer().hover(|s| s.opacity(0.9))
                    .on_click(cx.listener(|this, _, window, cx| this.create_task(window, cx)))
                    .child("Create task")
                    .child(div().ml(theme::TIGHT_GAP).px(theme::TIGHT_GAP).rounded(theme::RADIUS_SM).border_1()
                        .border_color(theme::pane().opacity(0.25)).text_size(theme::TEXT_TINY).child("Ctrl ↵"))));
        Some(div().id("new-task-scrim").absolute().inset_0().occlude().flex().items_center().justify_center()
            .bg(theme::scrim())
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.close_new_task(window, cx)))
            .child(card)
            .into_any_element())
    }
}
