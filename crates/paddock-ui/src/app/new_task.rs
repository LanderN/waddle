//! New task modal and pending task sidebar rows, sending `CreateTask` / `DismissPending` to
//! `paddock serve`.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use paddock_protocol::agent::Agent;
use paddock_protocol::wire::ClientMsg;

use super::Paddock;
use crate::chat_view::{clipboard_images, thumbnail};
use crate::theme;

pub(super) struct NewTask {
    text: Entity<TextareaState>,
    pub(super) images: Vec<(String, Vec<u8>)>,
    agent: Agent,
    mode: Option<String>,
    machine: Option<String>,
    error: Option<String>,
    _subs: Vec<Subscription>,
}

impl Paddock {
    pub(super) fn new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let agent = self.default_agent();
        let mode = agent.normalize_mode(self.settings.mode.as_deref());
        self.open_new_task(String::new(), vec![], agent, mode, None, None, window, cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn open_new_task(
        &mut self,
        text: String,
        images: Vec<(String, Vec<u8>)>,
        agent: Agent,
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
            InputEvent::Change => cx.notify(),
            _ => {}
        })];
        self.new_task = Some(NewTask { text: field, images, agent, mode, machine, error, _subs: subs });
        cx.notify();
    }

    fn close_new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_task = None;
        self.sync_views(window, cx);
    }

    fn create_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.new_task else { return };
        let text = form.text.read(cx).value().trim().to_string();
        if text.is_empty() {
            form.error = Some("Describe the task".into());
            return cx.notify();
        }
        let agent = form.agent;
        let mode = form.mode.take();
        let machine = form.machine.take();
        let images = std::mem::take(&mut form.images);
        self.new_task = None;
        self.client.send(ClientMsg::CreateTask {
            text,
            images,
            agent,
            mode,
            machine,
            area: self.layout.area,
        });
        self.sync_views(window, cx);
    }

    fn reopen_task(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.pending.iter().find(|p| p.id == id && p.error.is_some()).cloned() else { return };
        self.client.send(ClientMsg::DismissPending { id });
        self.open_new_task(p.text, p.images, p.agent, p.mode, p.machine, p.error, window, cx);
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

    fn agent_choice(&self, picked: Agent, touch: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.available_agents.len() <= 1 {
            return None;
        }
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(if touch { theme::ICON_GAP } else { theme::TIGHT_GAP })
                .children(self.available_agents.iter().copied().enumerate().map(|(i, a)| {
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
                                form.agent = a;
                                form.mode = a.normalize_mode(form.mode.as_deref());
                            }
                            cx.notify();
                        }))
                        .child(crate::agent_icon(a).size(if touch { theme::ICON } else { theme::ICON_SM }))
                        .child(a.label())
                }))
                .into_any_element(),
        )
    }

    fn mode_choice(&self, agent: Agent, picked: Option<&str>, touch: bool, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(if touch { theme::ICON_GAP } else { theme::TIGHT_GAP })
            .children(agent.modes().iter().copied().enumerate().map(|(i, (val, label))| {
                let on = val == picked;
                div()
                    .id(("mode-choice", i))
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
                        if let Some(form) = &mut this.new_task {
                            form.mode = val.map(String::from);
                        }
                        cx.notify();
                    }))
                    .child(label)
            }))
            .into_any_element()
    }

    fn machine_choice(&self, picked: Option<&str>, touch: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let mut others: Vec<&String> = self
            .machines
            .iter()
            .filter(|m| m.error.is_none())
            .map(|m| &m.name)
            .collect();
        if others.is_empty() { return None }
        others.sort();
        let choices = std::iter::once(None).chain(others.into_iter().map(|m| Some(m.clone())));
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(if touch { theme::ICON_GAP } else { theme::TIGHT_GAP })
                .children(choices.enumerate().map(|(i, m)| {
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
                            if let Some(form) = &mut this.new_task { form.machine = m.clone() }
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
        let paste_entity = cx.entity().downgrade();
        let thumbs = form.images.iter().enumerate().map(|(i, (mime, bytes))| {
            thumbnail(mime, bytes, i, touch, cx.listener(move |this, _, _, cx| {
                if let Some(form) = &mut this.new_task { form.images.remove(i); }
                cx.notify();
            }))
        });
        let prompt_box = div()
            .px(theme::PANEL_PAD)
            .py(theme::ICON_GAP)
            .rounded(theme::RADIUS_LG)
            .border_1()
            .border_color(theme::divider())
            .text_size(theme::TEXT_ROW)
            .child(Textarea::new(&form.text).appearance(false).on_paste(move |item, _, cx| {
                paste_entity
                    .update(cx, |this, cx| {
                        let images = clipboard_images(item);
                        let took = !images.is_empty();
                        if let Some(form) = &mut this.new_task { form.images.extend(images) }
                        cx.notify();
                        took
                    })
                    .unwrap_or(false)
            }));
        #[cfg(target_family = "wasm")]
        let prompt_box = {
            let input = form.text.clone();
            let entity = cx.entity().downgrade();
            prompt_box.capture_action(move |_: &gpui_kit::component::input::Paste, window, cx| {
                let entity = entity.clone();
                let err_entity = entity.clone();
                crate::platform::paste_textarea_web(
                    input.clone(),
                    window,
                    cx,
                    move |images, _, cx| {
                        entity
                            .update(cx, |this, cx| {
                                if let Some(form) = &mut this.new_task {
                                    form.images.extend(images);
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
                );
            })
        };
        let card = div()
            .id("new-task")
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
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" { this.close_new_task(window, cx) }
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
                    .child(prompt_box)
                    .when(!form.images.is_empty(), |d| d.child(div().flex().flex_wrap().gap(theme::ICON_GAP).children(thumbs)))
                    .when_some(self.agent_choice(form.agent, touch, cx), |d, row| d.child(row))
                    .child(self.mode_choice(form.agent, form.mode.as_deref(), touch, cx))
                    .when_some(self.machine_choice(form.machine.as_deref(), touch, cx), |d, row| d.child(row))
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
            )
            .child(
                div().flex().justify_end().child(
                    div()
                        .id("create-task")
                        .h(if touch { theme::TOUCH } else { theme::ROW })
                        .px(if touch { theme::CONTENT_PAD } else { theme::ROW_PAD_X })
                        .rounded(theme::RADIUS_LG)
                        .flex()
                        .items_center()
                        .gap(theme::TIGHT_GAP)
                        .bg(theme::primary())
                        .text_color(theme::pane())
                        .when(touch, |d| d.text_sm())
                        .when(!touch, |d| d.text_xs())
                        .font_weight(FontWeight::MEDIUM)
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.9))
                        .on_click(cx.listener(|this, _, window, cx| this.create_task(window, cx)))
                        .child("Create task")
                        .when(!touch, |d| {
                            d.child(
                                div()
                                    .ml(theme::TIGHT_GAP)
                                    .px(theme::TIGHT_GAP)
                                    .rounded(theme::RADIUS_SM)
                                    .border_1()
                                    .border_color(theme::pane().opacity(0.25))
                                    .text_size(theme::TEXT_TINY)
                                    .child("Ctrl ↵"),
                            )
                        }),
                ),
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
