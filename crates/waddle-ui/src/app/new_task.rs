//! New task modal and pending task sidebar rows, sending `CreateTask` / `DismissPending` to
//! `waddle serve`.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState, OutdentInline, TextareaState};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::*;
use gpui_kit::*;
use waddle_protocol::agent::Agent;
use waddle_protocol::model::{ProjectInfo, SessionOption};
use waddle_protocol::wire::ClientMsg;

use super::Waddle;
use super::commands::list_row;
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
    projects: Vec<String>,
    picker_open: bool,
    project_query: Entity<InputState>,
    picker_index: usize,
    picker_scroll: ScrollHandle,
    width: std::rc::Rc<std::cell::Cell<f32>>,
    error: Option<String>,
    _subs: Vec<Subscription>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProjectEntry {
    path: String,
    name: String,
    parent: String,
    display: String,
    repo: bool,
    selected: bool,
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

impl Waddle {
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

    fn last_projects_for(&self, machine: Option<&str>) -> Vec<String> {
        self.settings
            .last_projects
            .get(machine.unwrap_or(""))
            .cloned()
            .unwrap_or_default()
    }

    fn recent_projects_for(&self, machine: Option<&str>) -> &[String] {
        self.settings.recent_projects.get(machine.unwrap_or("")).map(Vec::as_slice).unwrap_or_default()
    }

    /// The project picker's rows for the form's machine and query.
    fn picker_rows(&self, form: &NewTask, cx: &App) -> PickerRows {
        let query = form.project_query.read(cx).value().to_string();
        let home = form.machine.is_none().then_some(self.home.as_path());
        let machine = form.machine.as_deref();
        filter_projects(self.projects_on(machine), &form.projects, self.recent_projects_for(machine), &query, home)
    }

    pub(super) fn reconcile_new_task(&mut self) {
        let Some(form) = &self.new_task else { return };
        let machine = form.machine.clone();
        let agent = form.agent;
        if !self.has_any_agent_on(machine.as_deref()) {
            if let Some(next_machine) = self.task_machines().into_iter().next() {
                let next_agent = self.default_agent_on(next_machine.as_deref());
                let next_projects = self.last_projects_for(next_machine.as_deref());
                if let Some(form) = &mut self.new_task {
                    form.machine = next_machine;
                    form.projects = next_projects;
                    form.picker_open = false;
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
        let projects = self.last_projects_for(machine.as_deref());
        self.open_new_task(String::new(), vec![], agent, None, None, mode, machine, projects, None, window, cx);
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
        projects: Vec<String>,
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
        let project_query = cx.new(|cx| InputState::new(window, cx).placeholder("Filter projects or type ~/path…"));
        field.update(cx, |s, cx| { s.set_value(text, window, cx); s.focus(window, cx) });
        let subs = vec![
            cx.subscribe_in(&field, window, |this: &mut Self, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { secondary: true, .. } => this.create_task(window, cx),
                InputEvent::Change => {
                    if let Some(form) = &mut this.new_task && form.error.as_deref() == Some("Describe the task") {
                        form.error = None;
                    }
                    cx.notify();
                }
                _ => {}
            }),
            cx.subscribe_in(&project_query, window, |this: &mut Self, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    if let Some(form) = &mut this.new_task {
                        form.picker_index = 0;
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.activate_focused_project(window, cx),
                _ => {}
            }),
        ];
        let initial_width = (window.viewport_size().width / window.rem_size()).min(theme::MODAL.0);
        self.new_task = Some(NewTask {
            text: field,
            images,
            agent,
            model,
            effort,
            mode,
            machine,
            projects,
            picker_open: false,
            project_query,
            picker_index: 0,
            picker_scroll: ScrollHandle::new(),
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
        let projects = std::mem::take(&mut form.projects);
        let images = std::mem::take(&mut form.images);
        self.new_task = None;
        self.history.leave(self.layout.focused().0);
        self.client.send(ClientMsg::CreateTask {
            text,
            images,
            agent,
            model,
            effort,
            mode,
            machine,
            projects,
            area: self.layout.area,
        });
        self.sync_views(window, cx);
    }

    fn reopen_task(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.pending.iter().find(|p| p.id == id && p.error.is_some()).cloned() else { return };
        self.client.send(ClientMsg::DismissPending { id });
        self.open_new_task(p.text, p.images, p.agent, p.model, p.effort, p.mode, p.machine, p.projects, p.error, window, cx);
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
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if this.new_task.as_ref().is_some_and(|form| form.machine == m) {
                                return;
                            }
                            let next_agent = this.new_task.as_ref().and_then(|form| {
                                (!this.has_agent_on(m.as_deref(), form.agent))
                                    .then(|| this.default_agent_on(m.as_deref()))
                            });
                            let next_projects = this.last_projects_for(m.as_deref());
                            let query = this.new_task.as_ref().map(|form| form.project_query.clone());
                            if let Some(form) = &mut this.new_task {
                                form.machine = m.clone();
                                form.projects = next_projects;
                                form.picker_open = false;
                                form.picker_index = 0;
                                if let Some(a) = next_agent {
                                    form.set_agent(a);
                                }
                            }
                            if let Some(q) = query {
                                q.update(cx, |s, cx| s.set_value("", window, cx));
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
            form.width.get() < theme::COMPOSER_NARROW.0,
            touch,
            touch,
            None,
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
        let project_row = self.project_choice(form, touch, cx);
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
                if ev.keystroke.key == "escape" {
                    if this.new_task.as_ref().is_some_and(|f| f.picker_open) {
                        this.set_project_picker_open(false, window, cx);
                    } else {
                        this.close_new_task(window, cx);
                    }
                }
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
                    .overflow_y_scrollbar()
                    .flex()
                    .flex_col()
                    .gap(theme::SECTION_GAP)
                    .when_some(selectors, |d, row| d.child(row))
                    .child(project_row)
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

    fn set_project_picker_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.new_task else { return };
        if form.picker_open == open {
            return;
        }
        form.picker_open = open;
        form.picker_index = 0;
        let query = form.project_query.clone();
        let text = form.text.clone();
        if open {
            query.update(cx, |s, cx| {
                s.set_value("", window, cx);
                s.focus(window, cx);
            });
        } else {
            text.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    fn toggle_project(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let machine = self.new_task.as_ref().and_then(|f| f.machine.clone());
        let home = machine.is_none().then_some(self.home.as_path());
        let target_key = project_key(&path, home);
        let scanned_display = self
            .projects_on(machine.as_deref())
            .iter()
            .find(|p| project_key(&p.path.to_string_lossy(), home) == target_key || project_key(&p.display, home) == target_key)
            .map(|p| project_key(&p.display, home));
        let refocus = {
            let Some(form) = &mut self.new_task else { return };
            let before = form.projects.len();
            form.projects.retain(|p| {
                let k = project_key(p, home);
                k != target_key && scanned_display.as_deref() != Some(k.as_str())
            });
            if form.projects.len() == before {
                form.projects.push(normalize_custom_path(&path));
            }
            form.picker_open.then(|| form.project_query.clone())
        };
        if let Some(query) = refocus {
            query.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    fn add_custom_project(&mut self, raw: String, window: &mut Window, cx: &mut Context<Self>) {
        let cleaned = normalize_custom_path(&raw);
        if cleaned.is_empty() {
            return;
        }
        let machine = self.new_task.as_ref().and_then(|f| f.machine.clone());
        let home = machine.is_none().then_some(self.home.as_path());
        let key = project_key(&cleaned, home);
        let canonical = self
            .projects_on(machine.as_deref())
            .iter()
            .find(|p| project_key(&p.path.to_string_lossy(), home) == key || project_key(&p.display, home) == key)
            .map(|p| p.path.to_string_lossy().into_owned())
            .unwrap_or(cleaned);
        let canonical_key = project_key(&canonical, home);
        let query = {
            let Some(form) = &mut self.new_task else { return };
            if !form.projects.iter().any(|p| project_key(p, home) == canonical_key) {
                form.projects.push(canonical);
            }
            form.picker_index = 0;
            form.project_query.clone()
        };
        query.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    fn activate_focused_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.new_task else { return };
        let rows = self.picker_rows(form, cx);
        let total = rows.len();
        if total == 0 {
            return;
        }
        let idx = form.picker_index.min(total - 1);
        if let Some(entry) = rows.entries.get(idx) {
            self.toggle_project(entry.path.clone(), window, cx);
        } else if idx == rows.entries.len()
            && let Some(path) = rows.custom
        {
            self.add_custom_project(path, window, cx);
        }
    }

    fn project_picker_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let rows = {
            let Some(form) = &self.new_task else { return };
            self.picker_rows(form, cx)
        };
        let count = rows.len();
        match ev.keystroke.key.as_str() {
            "escape" => self.set_project_picker_open(false, window, cx),
            "down" => {
                if let Some(form) = &mut self.new_task {
                    form.picker_index = (form.picker_index + 1).min(count.saturating_sub(1));
                    form.picker_scroll.scroll_to_item(rows.child_index(form.picker_index));
                }
                cx.notify();
            }
            "up" => {
                if let Some(form) = &mut self.new_task {
                    let clamped = form.picker_index.min(count.saturating_sub(1));
                    form.picker_index = clamped.saturating_sub(1);
                    form.picker_scroll.scroll_to_item(rows.child_index(form.picker_index));
                }
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn project_choice(&self, form: &NewTask, touch: bool, cx: &mut Context<Self>) -> AnyElement {
        let scanned = self.projects_on(form.machine.as_deref());
        let home = form.machine.is_none().then_some(self.home.as_path());
        let selected_count = form.projects.len();
        let weak = cx.entity().downgrade();
        let weak_open = weak.clone();
        let weak_content = weak.clone();
        let query_entity = form.project_query.clone();
        let query_focus = query_entity.focus_handle(cx);
        let picker_scroll = form.picker_scroll.clone();

        let (query_text, rows, focused) = if form.picker_open {
            let q = form.project_query.read(cx).value().to_string();
            let rows = self.picker_rows(form, cx);
            let total = rows.len();
            let focused = if total == 0 { 0 } else { form.picker_index.min(total - 1) };
            (q, rows, focused)
        } else {
            (String::new(), PickerRows { entries: vec![], recent_count: 0, custom: None }, 0)
        };
        let PickerRows { entries, recent_count, custom } = rows;

        let chips = form.projects.iter().enumerate().map(|(i, raw)| {
            let info = resolve_project_display(raw, scanned, home);
            let remove_path = raw.clone();
            let tip = info.display.clone();
            div()
                .id(("project-chip", i))
                .h(if touch { theme::TOUCH_SM } else { theme::LINE })
                .pl(if touch { theme::PANEL_PAD } else { theme::ROW_PAD_X })
                .pr(theme::TIGHT_GAP)
                .rounded(theme::RADIUS_LG)
                .border_1()
                .border_color(theme::divider())
                .bg(theme::selected())
                .flex()
                .items_center()
                .gap(theme::TIGHT_GAP)
                .when(touch, |d| d.text_sm())
                .when(!touch, |d| d.text_xs())
                .text_color(theme::text())
                .when(!touch, |d| {
                    d.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                })
                .child(
                    Icon::new(if info.repo { IconName::GitBranch } else { IconName::Folder })
                        .size(if touch { theme::ICON_SM } else { theme::ICON_XS })
                        .text_color(theme::secondary()),
                )
                .child(div().max_w(rems(14.)).truncate().child(info.name))
                .child(
                    div()
                        .id(("project-remove", i))
                        .p(rems(0.15))
                        .rounded(theme::RADIUS_SM)
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::surface()))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.toggle_project(remove_path.clone(), window, cx);
                            cx.stop_propagation();
                        }))
                        .child(
                            Icon::new(IconName::Close)
                                .size(if touch { theme::ICON_SM } else { theme::ICON_XS })
                                .text_color(theme::secondary()),
                        ),
                )
        });

        let trigger = Button::new("project-picker-trigger")
            .ghost()
            .h(if touch { theme::TOUCH_SM } else { theme::LINE })
            .px(if touch { theme::CONTENT_PAD } else { theme::ROW_PAD_X })
            .rounded(px(theme::RADIUS_LG.0 * theme::REM))
            .border_1()
            .border_color(theme::divider())
            .when(touch, |b| b.text_sm())
            .when(!touch, |b| b.text_xs())
            .text_color(theme::secondary())
            .child(
                Icon::new(if selected_count == 0 { IconName::Folder } else { IconName::Plus })
                    .size(if touch { theme::ICON_SM } else { theme::ICON_XS })
                    .text_color(theme::secondary()),
            )
            .child(if selected_count == 0 { "Project" } else { "Add" });

        let picker_width = if touch { rems(19.) } else { rems(21.) };
        let popover = Popover::new("project-picker")
            .open(form.picker_open)
            .track_focus(&query_focus)
            .trigger(trigger)
            .on_open_change(move |open, window, cx| {
                weak_open.update(cx, |this, cx| this.set_project_picker_open(*open, window, cx)).ok();
            })
            .content(move |_, _, _| {
                let w_key = weak_content.clone();
                let w_clear = weak_content.clone();
                let w_done = weak_content.clone();
                let mut list = div()
                    .id("project-picker-list")
                    .max_h(rems(15.))
                    .overflow_y_scroll()
                    .track_scroll(&picker_scroll)
                    .flex()
                    .flex_col()
                    .gap(theme::ROW_GAP);

                if entries.is_empty() && custom.is_none() {
                    let msg = if query_text.trim().is_empty() {
                        "Type ~/path or /path"
                    } else {
                        "No matching folders"
                    };
                    list = list.child(
                        div()
                            .px(theme::ROW_PAD_X)
                            .py(theme::CONTENT_PAD)
                            .text_xs()
                            .text_color(theme::faint())
                            .child(msg),
                    );
                } else {
                    let heading = |text: &'static str| {
                        div()
                            .px(theme::ROW_PAD_X)
                            .pt(theme::ROW_GAP)
                            .text_size(theme::TEXT_TINY)
                            .text_color(theme::faint())
                            .child(text)
                    };
                    for (idx, entry) in entries.iter().enumerate() {
                        if recent_count > 0 && idx == 0 {
                            list = list.child(heading("Recently used"));
                        }
                        if recent_count > 0 && idx == recent_count {
                            list = list.child(heading("All projects"));
                        }
                        let w_row = weak_content.clone();
                        let path = entry.path.clone();
                        let on = idx == focused;
                        let checked = entry.selected;
                        list = list.child(
                            list_row(("project-pick", idx), on)
                                .h(if touch { theme::TOUCH } else { theme::SMALL_ROW })
                                .items_center()
                                .text_sm()
                                .on_click(move |_, window, cx| {
                                    w_row.update(cx, |this, cx| this.toggle_project(path.clone(), window, cx)).ok();
                                })
                                .child(
                                    div()
                                        .flex_none()
                                        .size(rems(0.95))
                                        .rounded(theme::RADIUS_XS)
                                        .border_1()
                                        .border_color(if checked { theme::primary() } else { theme::faint() })
                                        .when(checked, |d| d.bg(theme::primary()))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .when(checked, |d| {
                                            d.child(Icon::new(IconName::Check).size(theme::ICON_XS).text_color(theme::pane()))
                                        }),
                                )
                                .child(
                                    Icon::new(if entry.repo { IconName::GitBranch } else { IconName::Folder })
                                        .size(theme::ICON_SM)
                                        .text_color(theme::secondary()),
                                )
                                .child(div().flex_1().min_w_0().truncate().text_color(theme::text()).child(entry.name.clone()))
                                .when(!entry.parent.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .flex_shrink(1.)
                                            .max_w(rems(8.5))
                                            .truncate()
                                            .text_size(theme::TEXT_TINY)
                                            .text_color(theme::faint())
                                            .child(entry.parent.clone()),
                                    )
                                }),
                        );
                    }
                    if let Some(custom_path) = &custom {
                        let idx = entries.len();
                        let on = idx == focused;
                        let w_custom = weak_content.clone();
                        let add_path = custom_path.clone();
                        list = list.child(
                            list_row("project-pick-custom", on)
                                .h(if touch { theme::TOUCH } else { theme::SMALL_ROW })
                                .items_center()
                                .text_sm()
                                .on_click(move |_, window, cx| {
                                    w_custom.update(cx, |this, cx| this.add_custom_project(add_path.clone(), window, cx)).ok();
                                })
                                .child(
                                    div()
                                        .flex_none()
                                        .size(rems(0.95))
                                        .rounded(theme::RADIUS_XS)
                                        .border_1()
                                        .border_color(theme::info())
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(Icon::new(IconName::Plus).size(theme::ICON_XS).text_color(theme::info())),
                                )
                                .child(Icon::new(IconName::Folder).size(theme::ICON_SM).text_color(theme::info()))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(theme::text())
                                        .child(format!("Add \"{custom_path}\"")),
                                ),
                        );
                    }
                }

                let status = if selected_count == 0 {
                    "No projects".to_string()
                } else {
                    format!("{selected_count} selected")
                };

                div()
                    .w(picker_width)
                    .flex()
                    .flex_col()
                    .gap(theme::ICON_GAP)
                    .capture_key_down(move |ev, window, cx| {
                        w_key.update(cx, |this, cx| this.project_picker_key(ev, window, cx)).ok();
                    })
                    .child(
                        div()
                            .pb(theme::ICON_GAP)
                            .border_b_1()
                            .border_color(theme::divider())
                            .capture_any_mouse_down({
                                let query = query_entity.clone();
                                move |ev, _, cx| {
                                    if ev.button == MouseButton::Left {
                                        crate::platform::apply_web_text_input_config(&query.read(cx).text_input_configuration());
                                    }
                                }
                            })
                            .child(
                                Input::new(&query_entity)
                                    .appearance(false)
                                    .prefix(Icon::new(IconName::Search).size(theme::ICON_SM).text_color(theme::faint())),
                            ),
                    )
                    .child(div().relative().flex().flex_col().child(list).vertical_scrollbar(&picker_scroll))
                    .child(
                        div()
                            .pt(theme::ICON_GAP)
                            .border_t_1()
                            .border_color(theme::divider())
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_size(theme::TEXT_TINY).text_color(theme::faint()).child(status))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(theme::TIGHT_GAP)
                                    .when(selected_count > 0, |d| {
                                        d.child(
                                            div()
                                                .id("project-picker-clear")
                                                .px(theme::ICON_GAP)
                                                .py(theme::ROW_GAP)
                                                .rounded(theme::RADIUS_SM)
                                                .text_xs()
                                                .text_color(theme::secondary())
                                                .cursor_pointer()
                                                .hover(|s| s.bg(theme::selected()).text_color(theme::text()))
                                                .on_click(move |_, window, cx| {
                                                    w_clear
                                                        .update(cx, |this, cx| {
                                                            let query = this.new_task.as_mut().map(|form| {
                                                                form.projects.clear();
                                                                form.picker_index = 0;
                                                                form.project_query.clone()
                                                            });
                                                            if let Some(q) = query {
                                                                q.update(cx, |s, cx| s.focus(window, cx));
                                                            }
                                                            cx.notify();
                                                        })
                                                        .ok();
                                                })
                                                .child("Clear"),
                                        )
                                    })
                                    .child(
                                        div()
                                            .id("project-picker-done")
                                            .px(theme::ICON_GAP)
                                            .py(theme::ROW_GAP)
                                            .rounded(theme::RADIUS_SM)
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme::text())
                                            .cursor_pointer()
                                            .hover(|s| s.bg(theme::selected()))
                                            .on_click(move |_, window, cx| {
                                                w_done
                                                    .update(cx, |this, cx| this.set_project_picker_open(false, window, cx))
                                                    .ok();
                                            })
                                            .child("Done"),
                                    ),
                            ),
                    )
            });

        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(if touch { theme::ICON_GAP } else { theme::TIGHT_GAP })
            .child(popover)
            .children(chips)
            .into_any_element()
    }
}

fn normalize_custom_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed == "/" || trimmed == "~" {
        return trimmed.to_string();
    }
    trimmed.trim_end_matches('/').to_string()
}

fn shorten_display(raw: &str, home: Option<&std::path::Path>) -> String {
    let clean = normalize_custom_path(raw);
    if let Some(home) = home {
        let p = std::path::Path::new(&clean);
        if let Ok(rest) = p.strip_prefix(home) {
            return if rest.as_os_str().is_empty() {
                "~".into()
            } else {
                format!("~/{}", rest.display())
            };
        }
    }
    clean
}

/// Canonical comparison key: trimmed, trailing slash stripped, and local home shortened to `~`.
fn project_key(raw: &str, home: Option<&std::path::Path>) -> String {
    let clean = normalize_custom_path(raw);
    if let Some(rest) = clean.strip_prefix("~/") {
        let rest = rest.trim_start_matches('/');
        return if rest.is_empty() { "~".into() } else { format!("~/{rest}") };
    }
    shorten_display(&clean, home)
}

fn split_display(display: &str) -> (String, String) {
    let clean = normalize_custom_path(display);
    match clean.rsplit_once('/') {
        Some(("", name)) if !name.is_empty() => (name.to_string(), "/".to_string()),
        Some((parent, name)) if !name.is_empty() => (name.to_string(), parent.to_string()),
        _ => (clean, String::new()),
    }
}

fn resolve_project_display(raw: &str, scanned: &[ProjectInfo], home: Option<&std::path::Path>) -> ProjectEntry {
    let key = project_key(raw, home);
    if let Some(info) = scanned.iter().find(|p| {
        project_key(&p.path.to_string_lossy(), home) == key || project_key(&p.display, home) == key
    }) {
        let (name, parent) = split_display(&info.display);
        return ProjectEntry {
            path: info.path.to_string_lossy().into_owned(),
            name,
            parent,
            display: info.display.clone(),
            repo: info.repo,
            selected: true,
        };
    }
    let display = shorten_display(raw, home);
    let (name, parent) = split_display(&display);
    ProjectEntry {
        path: normalize_custom_path(raw),
        name,
        parent,
        display,
        repo: false,
        selected: true,
    }
}

/// The picker's rows for `query`: the `recent` ones first (as many as `recent_count`), in their
/// order, then the rest by name; plus a typed path not among them to offer as a new entry.
struct PickerRows {
    entries: Vec<ProjectEntry>,
    recent_count: usize,
    custom: Option<String>,
}

impl PickerRows {
    fn len(&self) -> usize {
        self.entries.len() + usize::from(self.custom.is_some())
    }

    /// Row `idx`'s child index in the list, which has a heading above the recent rows and one
    /// above the rest when both are there (scrolling to row 0 shows the first heading).
    fn child_index(&self, idx: usize) -> usize {
        let rest_heading = usize::from(self.entries.len() > self.recent_count);
        match self.recent_count {
            0 => idx,
            _ if idx == 0 => 0,
            n if idx < n => idx + 1,
            _ => idx + 1 + rest_heading,
        }
    }
}

fn filter_projects(
    scanned: &[ProjectInfo],
    selected: &[String],
    recent: &[String],
    query: &str,
    home: Option<&std::path::Path>,
) -> PickerRows {
    let selected_keys: Vec<String> = selected.iter().map(|s| project_key(s, home)).collect();
    let mut all: Vec<ProjectEntry> = scanned
        .iter()
        .map(|info| {
            let path = info.path.to_string_lossy().into_owned();
            let path_key = project_key(&path, home);
            let display_key = project_key(&info.display, home);
            let (name, parent) = split_display(&info.display);
            let is_selected = selected_keys.iter().any(|k| *k == path_key || *k == display_key);
            ProjectEntry {
                path,
                name,
                parent,
                display: info.display.clone(),
                repo: info.repo,
                selected: is_selected,
            }
        })
        .collect();

    for raw in selected {
        let key = project_key(raw, home);
        if !all.iter().any(|e| project_key(&e.path, home) == key || project_key(&e.display, home) == key) {
            all.push(resolve_project_display(raw, scanned, home));
        }
    }

    all.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.display.to_lowercase().cmp(&b.display.to_lowercase()))
    });

    let mut recent_entries: Vec<ProjectEntry> = Vec::new();
    for raw in recent {
        let key = project_key(raw, home);
        let is_key = |e: &ProjectEntry| project_key(&e.path, home) == key || project_key(&e.display, home) == key;
        if recent_entries.iter().any(is_key) {
            continue;
        }
        let entry = match all.iter().position(is_key) {
            Some(i) => all.remove(i),
            None => ProjectEntry { selected: selected_keys.contains(&key), ..resolve_project_display(raw, scanned, home) },
        };
        recent_entries.push(entry);
    }

    let q_trimmed = query.trim();
    let q_lower = q_trimmed.to_lowercase();
    let matching = |e: &&ProjectEntry| {
        q_lower.is_empty()
            || e.name.to_lowercase().contains(&q_lower)
            || e.display.to_lowercase().contains(&q_lower)
            || e.path.to_lowercase().contains(&q_lower)
    };
    let mut entries: Vec<ProjectEntry> = recent_entries.iter().filter(matching).cloned().collect();
    let recent_count = entries.len();
    entries.extend(all.iter().filter(matching).cloned());

    let candidate = normalize_custom_path(q_trimmed);
    let candidate_key = project_key(&candidate, home);
    let looks_like_path = candidate.starts_with('/') || candidate.starts_with("~/");
    let custom = (looks_like_path
        && candidate.len() > 1
        && !recent_entries.iter().chain(&all).any(|e| {
            project_key(&e.path, home) == candidate_key || project_key(&e.display, home) == candidate_key
        }))
    .then_some(candidate);

    PickerRows { entries, recent_count, custom }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use waddle_protocol::model::ProjectInfo;

    use super::{filter_projects, split_display};

    #[test]
    fn splits_display_paths_into_name_and_parent() {
        assert_eq!(split_display("~/dev/waddle"), ("waddle".into(), "~/dev".into()));
        assert_eq!(split_display("/workspaces/miel/"), ("miel".into(), "/workspaces".into()));
        assert_eq!(split_display("/opt"), ("opt".into(), "/".into()));
        assert_eq!(split_display("~/Obsidian"), ("Obsidian".into(), "~".into()));
    }

    #[test]
    fn filters_deduplicates_paths_and_detects_custom_paths() {
        let scanned = vec![
            ProjectInfo { path: PathBuf::from("/workspaces/miel"), display: "/workspaces/miel".into(), repo: true },
            ProjectInfo { path: PathBuf::from("/home/u/dev/waddle"), display: "~/dev/waddle".into(), repo: true },
        ];
        // Trailing slash on saved scanned path matches without duplicating; local ~/notes deduplicates against /home/u/notes.
        let selected = vec!["/home/u/dev/waddle/".into(), "~/notes".into()];

        let super::PickerRows { entries, custom, .. } = filter_projects(&scanned, &selected, &[], "", Some(Path::new("/home/u")));
        assert_eq!(entries.len(), 3);
        assert_eq!(entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), vec!["miel", "notes", "waddle"]);
        assert!(!entries[0].selected && entries[1].selected && entries[2].selected);
        assert!(custom.is_none());

        let super::PickerRows { entries, custom, .. } = filter_projects(&scanned, &selected, &[], "~/custom/dir/", Some(Path::new("/home/u")));
        assert!(entries.is_empty());
        assert_eq!(custom.as_deref(), Some("~/custom/dir"));

        // Local absolute equivalent of ~/notes does not offer a duplicate custom entry.
        let custom = filter_projects(&scanned, &selected, &[], "/home/u/notes", Some(Path::new("/home/u"))).custom;
        assert!(custom.is_none());

        // Typing an already-known display path does not offer a duplicate custom entry,
        // while a distinct-case path on Linux does.
        let super::PickerRows { entries, custom, .. } = filter_projects(&scanned, &selected, &[], "~/dev/waddle", Some(Path::new("/home/u")));
        assert_eq!(entries.len(), 1);
        assert!(custom.is_none());
        let custom = filter_projects(&scanned, &selected, &[], "~/dev/Waddle", Some(Path::new("/home/u"))).custom;
        assert_eq!(custom.as_deref(), Some("~/dev/Waddle"));
    }

    #[test]
    fn lists_recent_projects_first_in_their_order_without_repeating_them() {
        let scanned = vec![
            ProjectInfo { path: PathBuf::from("/home/u/dev/alpha"), display: "~/dev/alpha".into(), repo: true },
            ProjectInfo { path: PathBuf::from("/home/u/dev/beta"), display: "~/dev/beta".into(), repo: true },
            ProjectInfo { path: PathBuf::from("/home/u/dev/gamma"), display: "~/dev/gamma".into(), repo: true },
        ];
        let recent = vec!["/home/u/dev/gamma".into(), "~/notes".into(), "/home/u/dev/alpha".into()];
        let home = Some(Path::new("/home/u"));
        let names = |rows: &super::PickerRows| rows.entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>();

        let rows = filter_projects(&scanned, &["~/notes".into()], &recent, "", home);
        assert_eq!(names(&rows), ["gamma", "notes", "alpha", "beta"]);
        assert_eq!(rows.recent_count, 3);
        assert!(rows.entries[1].selected && !rows.entries[0].selected);
        assert_eq!((rows.child_index(0), rows.child_index(2), rows.child_index(3)), (0, 3, 5));

        let rows = filter_projects(&scanned, &[], &recent, "a", home);
        assert_eq!(names(&rows), ["gamma", "alpha", "beta"]);
        assert_eq!(rows.recent_count, 2);
    }
}
