//! New task modal and pending task sidebar rows, sending `CreateTask` / `DismissPending` to
//! `paddock serve`.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::input::{InputEvent, OutdentInline, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use paddock_protocol::agent::Agent;
use paddock_protocol::model::SessionOption;
use paddock_protocol::wire::ClientMsg;

use super::Paddock;
use crate::composer::{self, OptionChoices};
use crate::theme;

pub(super) struct NewTask {
    text: Entity<TextareaState>,
    pub(super) images: Vec<(String, Vec<u8>)>,
    agent: Agent,
    model: Option<String>,
    effort: Option<String>,
    mode: Option<String>,
    machine: Option<String>,
    width: std::rc::Rc<std::cell::Cell<f32>>,
    error: Option<String>,
    _subs: Vec<Subscription>,
}

impl NewTask {
    fn set_agent(&mut self, a: Agent) {
        if self.agent == a {
            return;
        }
        self.agent = a;
        if !self.model.as_deref().is_some_and(|m| a.models().iter().any(|(v, _)| *v == Some(m))) {
            self.model = None;
        }
        if !self.effort.as_deref().is_some_and(|e| a.efforts().iter().any(|(v, _)| *v == Some(e))) {
            self.effort = None;
        }
        self.mode = a.normalize_mode(self.mode.as_deref());
    }
}

impl Paddock {
    fn task_machines(&self) -> Vec<Option<String>> {
        let mut out = Vec::new();
        if self.has_any_agent_on(None) {
            out.push(None);
        }
        let mut others: Vec<&String> = self
            .machines
            .iter()
            .filter(|m| m.error.is_none() && !m.agents.is_empty())
            .map(|m| &m.name)
            .collect();
        others.sort();
        out.extend(others.into_iter().map(|m| Some(m.clone())));
        out
    }

    pub(super) fn reconcile_new_task(&mut self) {
        let Some(form) = &self.new_task else { return };
        let machine = form.machine.clone();
        let agent = form.agent;
        if !self.has_any_agent_on(machine.as_deref()) {
            if let Some(next_machine) = self.task_machines().into_iter().next() {
                let next_agent = self.default_agent_on(next_machine.as_deref());
                if let Some(form) = &mut self.new_task {
                    form.machine = next_machine;
                    form.set_agent(next_agent);
                }
            }
        } else if !self.has_agent_on(machine.as_deref(), agent) {
            let next_agent = self.default_agent_on(machine.as_deref());
            if let Some(form) = &mut self.new_task {
                form.set_agent(next_agent);
            }
        }
    }

    pub(super) fn new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let machine = self.task_machines().into_iter().next().flatten();
        let agent = self.default_agent_on(machine.as_deref());
        let mode = agent.normalize_mode(self.settings.mode.as_deref());
        self.open_new_task(String::new(), vec![], agent, None, None, mode, machine, None, window, cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn open_new_task(
        &mut self,
        text: String,
        images: Vec<(String, Vec<u8>)>,
        agent: Agent,
        model: Option<String>,
        effort: Option<String>,
        mode: Option<String>,
        machine: Option<String>,
        error: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let field = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(5, 14)
                .placeholder("Describe the task")
                .autocorrect(true)
                .autocapitalize(Autocapitalize::Sentences)
        });
        field.update(cx, |s, cx| { s.set_value(text, window, cx); s.focus(window, cx) });
        let subs = vec![cx.subscribe_in(&field, window, |this: &mut Self, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { secondary: true, .. } => this.create_task(window, cx),
            InputEvent::Change => {
                if let Some(form) = &mut this.new_task && form.error.as_deref() == Some("Describe the task") {
                    form.error = None;
                }
                cx.notify();
            }
            _ => {}
        })];
        let initial_width = (window.viewport_size().width / window.rem_size()).min(theme::MODAL.0);
        self.new_task = Some(NewTask {
            text: field,
            images,
            agent,
            model,
            effort,
            mode,
            machine,
            width: std::rc::Rc::new(std::cell::Cell::new(initial_width)),
            error,
            _subs: subs,
        });
        cx.notify();
    }

    fn close_new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_task = None;
        self.sync_views(window, cx);
    }

    fn create_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.new_task else { return };
        let text = form.text.read(cx).value().trim().to_string();
        if text.is_empty() {
            if let Some(form) = &mut self.new_task {
                form.error = Some("Describe the task".into());
            }
            return cx.notify();
        }
        if !self.has_agent_on(form.machine.as_deref(), form.agent) {
            if let Some(form) = &mut self.new_task {
                form.error = Some("Selected agent is not available on this machine".into());
            }
            return cx.notify();
        }
        let Some(form) = &mut self.new_task else { return };
        let agent = form.agent;
        let model = form.model.take();
        let effort = form.effort.take();
        let mode = form.mode.take();
        let machine = form.machine.take();
        let images = std::mem::take(&mut form.images);
        self.new_task = None;
        self.client.send(ClientMsg::CreateTask {
            text,
            images,
            agent,
            model,
            effort,
            mode,
            machine,
            area: self.layout.area,
        });
        self.sync_views(window, cx);
    }

    fn reopen_task(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.pending.iter().find(|p| p.id == id && p.error.is_some()).cloned() else { return };
        self.client.send(ClientMsg::DismissPending { id });
        self.open_new_task(p.text, p.images, p.agent, p.model, p.effort, p.mode, p.machine, p.error, window, cx);
    }

    pub(super) fn pending_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let touch = crate::platform::is_touch(cx);
        self.pending
            .iter()
            .map(|p| {
                let id = p.id;
                let failed = p.error.is_some();
                let icon = if failed {
                    Icon::new(IconName::TriangleAlert).size(theme::ICON_LG).text_color(theme::error()).into_any_element()
                } else {
                    Icon::new(IconName::LoaderCircle)
                        .size(theme::ICON_LG)
                        .text_color(theme::secondary())
                        .with_animation(("spin", id as usize), Animation::new(std::time::Duration::from_secs(1)).repeat(), |icon, t| {
                            icon.rotate(percentage(t))
                        })
                        .into_any_element()
                };
                div()
                    .id(("pending", id as usize))
                    .px(theme::ROW_PAD_X)
                    .py(theme::ROW_PAD_Y)
                    .rounded(theme::RADIUS_LG)
                    .flex()
                    .gap(theme::ICON_GAP)
                    .items_center()
                    .border_1()
                    .border_color(theme::divider())
                    .bg(theme::surface())
                    .when(failed, |d| d.cursor_pointer().hover(|s| s.bg(theme::selected())))
                    .on_click(cx.listener(move |this, _, window, cx| this.reopen_task(id, window, cx)))
                    .child(div().flex_none().child(icon))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(theme::SUBLINE_GAP)
                            .child(
                                div()
                                    .truncate()
                                    .text_size(theme::TEXT_ROW)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::text())
                                    .child(p.title.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(theme::TEXT_NOTE)
                                    .text_color(if failed { theme::error() } else { theme::secondary() })
                                    .child(p.error.clone().unwrap_or_else(|| "Naming…".into())),
                            ),
                    )
                    .when(failed, |d| {
                        d.child(
                            div()
                                .id(("dismiss", id as usize))
                                .flex_none()
                                .when(touch, |d| d.size(theme::TOUCH_SM).flex().items_center().justify_center())
                                .when(!touch, |d| d.p(theme::TIGHT_GAP))
                                .rounded(theme::RADIUS_SM)
                                .hover(|s| s.bg(theme::selected()))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.client.send(ClientMsg::DismissPending { id });
                                    cx.stop_propagation();
                                    cx.notify();
                                }))
                                .child(Icon::new(IconName::Close).size(if touch { theme::ICON } else { theme::ICON_SM }).text_color(theme::secondary())),
                        )
                    })
                    .into_any_element()
            })
            .collect()
    }

    fn agent_choice(
        &self,
        machine: Option<&str>,
        picked: Agent,
        show_single: bool,
        touch: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let agents = self.agents_on(machine);
        if agents.is_empty() || (agents.len() == 1 && !show_single) {
            return None;
        }
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(if touch { theme::ICON_GAP } else { theme::TIGHT_GAP })
                .children(agents.iter().copied().enumerate().map(|(i, a)| {
                    let on = a == picked;
                    div()
                        .id(("agent-choice", i))
                        .h(if touch { theme::TOUCH_SM } else { theme::LINE })
                        .px(if touch { theme::CONTENT_PAD } else { theme::ROW_PAD_X })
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
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(form) = &mut this.new_task {
                                form.set_agent(a);
                            }
                            cx.notify();
                        }))
                        .child(crate::agent_icon(a).size(if touch { theme::ICON } else { theme::ICON_SM }))
                        .child(a.label())
                }))
                .into_any_element(),
        )
    }

    fn machine_choice(&self, picked: Option<&str>, touch: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let choices = self.task_machines();
        if choices.is_empty() || (choices.len() == 1 && choices[0].is_none()) {
            return None;
        }
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(if touch { theme::ICON_GAP } else { theme::TIGHT_GAP })
                .children(choices.into_iter().enumerate().map(|(i, m)| {
                    let on = m.as_deref() == picked;
                    let label = m.clone().unwrap_or_else(|| "This machine".into());
                    div()
                        .id(("machine", i))
                        .h(if touch { theme::TOUCH_SM } else { theme::LINE })
                        .px(if touch { theme::CONTENT_PAD } else { theme::ROW_PAD_X })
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
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let next_agent = this.new_task.as_ref().and_then(|form| {
                                (!this.has_agent_on(m.as_deref(), form.agent))
                                    .then(|| this.default_agent_on(m.as_deref()))
                            });
                            if let Some(form) = &mut this.new_task {
                                form.machine = m.clone();
                                if let Some(a) = next_agent {
                                    form.set_agent(a);
                                }
                            }
                            cx.notify();
                        }))
                        .child(label)
                }))
                .into_any_element(),
        )
    }

    pub(super) fn new_task_modal(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let form = self.new_task.as_ref()?;
        let touch = crate::platform::is_touch(cx);
        let empty = form.text.read(cx).value().trim().is_empty();
        let icons_only = form.width.get() < theme::COMPOSER_LABELS.0;
        let choices = OptionChoices::from_agent(
            form.agent,
            form.model.clone(),
            form.effort.clone(),
            form.mode.clone(),
        );
        let action = composer::send_button(
            "new-task-send",
            !empty,
            touch,
            Some("Create task  Ctrl ↵"),
            cx.listener(|this, _, window, cx| this.create_task(window, cx)),
        );
        let img_entity = cx.entity().downgrade();
        let rem_entity = cx.entity().downgrade();
        let err_entity = cx.entity().downgrade();
        let opt_entity = cx.entity().downgrade();
        let composer_box = composer::card(
            "new-task",
            &form.text,
            &form.images,
            Some(choices),
            icons_only,
            touch,
            action,
            move |images, cx| {
                img_entity
                    .update(cx, |this, cx| {
                        if let Some(form) = &mut this.new_task {
                            form.images.extend(images);
                            cx.notify();
                        }
                    })
                    .ok();
            },
            move |i, cx| {
                rem_entity
                    .update(cx, |this, cx| {
                        if let Some(form) = &mut this.new_task && i < form.images.len() {
                            form.images.remove(i);
                            cx.notify();
                        }
                    })
                    .ok();
            },
            move |cx| {
                err_entity
                    .update(cx, |this, cx| {
                        if let Some(form) = &mut this.new_task {
                            form.error = Some("Clipboard paste requires HTTPS".into());
                            cx.notify();
                        }
                    })
                    .ok();
            },
            move |option, value, cx| {
                opt_entity
                    .update(cx, |this, cx| {
                        if let Some(form) = &mut this.new_task {
                            match option {
                                SessionOption::Model => form.model = value,
                                SessionOption::Effort => form.effort = value,
                                SessionOption::Mode => form.mode = form.agent.normalize_mode(value.as_deref()),
                            }
                            cx.notify();
                        }
                    })
                    .ok();
            },
        );
        let machine_row = self.machine_choice(form.machine.as_deref(), touch, cx);
        let agent_row = self.agent_choice(form.machine.as_deref(), form.agent, machine_row.is_some(), touch, cx);
        let selectors = match (agent_row, machine_row) {
            (Some(a), Some(m)) => Some(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(theme::ICON_GAP)
                    .child(a)
                    .child(m)
                    .into_any_element(),
            ),
            (Some(row), None) | (None, Some(row)) => Some(row),
            (None, None) => None,
        };
        let card = div()
            .id("new-task")
            .relative()
            .w_full()
            .max_w(theme::MODAL)
            .max_h(relative(if touch { 0.92 } else { 0.85 }))
            .flex()
            .flex_col()
            .gap(theme::SECTION_GAP)
            .p(if touch { theme::CONTENT_PAD } else { theme::CARD_PAD })
            .rounded(theme::RADIUS_XL)
            .border_1()
            .border_color(theme::divider())
            .bg(theme::pane())
            .shadow(theme::shadow())
            .child(theme::width_probe(form.width.clone(), cx.entity_id()))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" { this.close_new_task(window, cx) }
            }))
            .capture_action(cx.listener(|this, _: &OutdentInline, _, cx| {
                if let Some(form) = &mut this.new_task {
                    form.mode = form.agent.next_mode(form.mode.as_deref());
                    cx.notify();
                }
                cx.stop_propagation();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_base().font_weight(FontWeight::SEMIBOLD).text_color(theme::text()).child("Create task"))
                    .child(
                        div()
                            .id("close-new-task")
                            .when(touch, |d| d.size(theme::TOUCH_SM).flex().items_center().justify_center())
                            .when(!touch, |d| d.p(theme::TIGHT_GAP))
                            .rounded(theme::RADIUS_SM)
                            .opacity(0.7)
                            .cursor_pointer()
                            .hover(|s| s.opacity(1.).bg(theme::surface()))
                            .on_click(cx.listener(|this, _, window, cx| this.close_new_task(window, cx)))
                            .child(Icon::new(IconName::Close).size(theme::ICON_LG).text_color(theme::secondary())),
                    ),
            )
            .child(
                div()
                    .id("new-task-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(theme::SECTION_GAP)
                    .when_some(selectors, |d, row| d.child(row))
                    .child(composer_box)
                    .when_some(form.error.clone(), |d, e| {
                        d.child(
                            div()
                                .px(theme::PANEL_PAD)
                                .py(theme::ICON_GAP)
                                .rounded(theme::RADIUS_LG)
                                .border_1()
                                .border_color(theme::error().opacity(0.3))
                                .bg(theme::error().opacity(0.1))
                                .text_xs()
                                .text_color(theme::error())
                                .child(e),
                        )
                    }),
            );
        Some(
            div()
                .id("new-task-scrim")
                .absolute()
                .inset_0()
                .occlude()
                .p(if touch { theme::PANEL_PAD } else { theme::CONTENT_PAD })
                .flex()
                .items_center()
                .justify_center()
                .bg(theme::scrim())
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.close_new_task(window, cx)))
                .child(card)
                .into_any_element(),
        )
    }
}
