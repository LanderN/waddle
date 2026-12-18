//! The Automations pane: bots' scheduled prompts and task automations, soonest first. Clicking one
//! opens its editor, New a blank one; a bot's card opens the bot's chat, a task automation's card
//! its runs.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::switch::Switch;
use gpui_kit::prelude::*;
use gpui_kit::*;
use waddle_protocol::agent::Agent;
use waddle_protocol::model::{Automation, AutomationRun, RunOutcome, TaskAutomation};
use waddle_protocol::wire::ClientMsg;

use super::commands::dialog_with;
use super::settings::{CONTROL, field_button, segmented, stepper};
use super::todos::detail_button;
use super::{Target, Waddle};
use crate::actions::Act;
use crate::{platform, theme};

/// How many runs a card shows as dots.
const CARD_RUNS: usize = 5;
/// A new task automation's `cleanup_days`, as the server defaults it.
const CLEANUP_DAYS: u32 = 7;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Tab {
    Settings,
    Runs,
}

/// The open editor of one automation, or of a new one.
pub(super) struct Edit {
    /// The automation as listed; none for a new one.
    automation: Option<Automation>,
    /// Whether each run makes a new task, else continues a bot's chat.
    task: bool,
    tab: Tab,
    name: Entity<InputState>,
    cron: Entity<InputState>,
    prompt: Entity<TextareaState>,
    bot: Option<String>,
    project: Option<String>,
    /// None for the default agent.
    agent: Option<Agent>,
    model: Option<String>,
    effort: Option<String>,
    cleanup_days: u32,
    notes: bool,
    /// The server's reading of the cron field (`ServerMsg::CronChecked`) while it still holds that line.
    check: Option<Check>,
    /// Why the last save wrote nothing.
    error: Option<String>,
    _subs: Vec<Subscription>,
}

pub(super) struct Check {
    pub cron: String,
    pub reading: Result<(String, Option<i64>), String>,
}

impl Waddle {
    pub(super) fn automations_pane(&self, pane: u64, cx: &mut Context<Self>) -> AnyElement {
        let now = platform::now_secs();
        let new = detail_button("automation-new", IconName::Plus, "New", cx)
            .on_click(cx.listener(|this, _, window, cx| this.open_automation(None, Tab::Settings, window, cx)));
        let heading = div().flex_none().flex().items_center().px(theme::TIGHT_GAP).text_xs().text_color(theme::faint())
            .child(div().flex_1().child(format!("Automations · {}", self.automations.len())))
            .child(new);
        let list = div().flex().flex_col().gap(theme::CARD_GAP).p(theme::TIGHT_GAP).rounded(theme::RADIUS_LG).bg(theme::sidebar())
            .child(heading)
            .children(self.automations.iter().enumerate().map(|(i, a)| self.automation_card(i, a, now, cx)));
        div().id(("automations", pane as usize)).size_full().overflow_y_scrollbar().p(theme::PANEL_PAD)
            .child(list)
            .into_any_element()
    }

    fn automation_card(&self, i: usize, automation: &Automation, now: i64, cx: &mut Context<Self>) -> AnyElement {
        let edit = automation.clone();
        let next = automation.next_run.map(|t| next_run(t, now));
        let prompt = automation.prompt.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default().to_string();
        let touch = platform::is_touch(cx);
        let (name, button, kind) = match &automation.task {
            Some(task) => {
                let runs = automation.clone();
                let button = detail_button(("automation-runs", i), IconName::Inbox, "Runs", cx)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.open_automation(Some(runs.clone()), Tab::Runs, window, cx)
                    }));
                (task.name.clone(), button, kind_chip(IconName::Folder, format!("New task · {}", project_name(&task.project)), true))
            }
            None => {
                let bot = automation.bot.clone();
                let button = detail_button(("automation-chat", i), IconName::MessageSquare, "Open chat", cx)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.open_bot(&bot, window, cx)
                    }));
                (automation.bot.clone(), button, kind_chip(IconName::MessageSquare, format!("{}'s chat", automation.bot), false))
            }
        };
        let last = automation.runs.first().map(|r| div().flex_none().flex().items_center().gap(theme::ICON_GAP).text_xs().text_color(theme::faint())
            .child(div().flex().items_center().gap(theme::ROW_GAP)
                .children(automation.runs.iter().take(CARD_RUNS).rev().map(|r| run_dot(r.outcome))))
            .child("last")
            .child(div().text_color(outcome_colour(r.outcome)).child(r.outcome.label())));
        div().id(("automation", i)).flex().flex_col().gap(theme::ROW_GAP)
            .px(theme::CARD_ROW_PAD_X).py(theme::CARD_ROW_PAD_Y).rounded(theme::RADIUS)
            .bg(theme::surface()).border_1().border_color(theme::divider()).cursor_pointer()
            .hover(|s| s.border_color(theme::faint()))
            .child(div().flex().items_center().gap(theme::ICON_GAP)
                .child(div().flex_1().min_w_0().truncate().text_sm().text_color(theme::text()).child(name))
                .children(next.map(|n| div().flex_none().text_xs().text_color(theme::secondary()).child(n)))
                .child(button.when(touch, |b| b.h(theme::TOUCH_SM))))
            .child(div().text_xs().text_color(theme::secondary()).child(automation.schedule.clone()))
            .child(div().text_xs().text_color(theme::faint()).line_clamp(2).child(prompt))
            .child(div().pt(theme::ROW_GAP).flex().items_center().gap(theme::ICON_GAP)
                .child(kind)
                .child(div().flex_1())
                .children(last))
            .on_click(cx.listener(move |this, _, window, cx| this.open_automation(Some(edit.clone()), Tab::Settings, window, cx)))
            .into_any_element()
    }

    /// Opens the editor on `automation`, or closes it.
    pub(super) fn edit_automation(&mut self, automation: Option<Automation>, window: &mut Window, cx: &mut Context<Self>) {
        match automation {
            Some(a) => self.open_automation(Some(a), Tab::Settings, window, cx),
            None => {
                self.automation_edit = None;
                self.sync_views(window, cx);
                cx.notify();
            }
        }
    }

    /// Opens the editor on `automation` at `tab`, or on a new task automation with no `automation`.
    fn open_automation(&mut self, automation: Option<Automation>, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        let task = match &automation {
            None => Some(TaskAutomation { cleanup_days: CLEANUP_DAYS, ..TaskAutomation::default() }),
            Some(a) => a.task.clone(),
        };
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Name"));
        let cron = cx.new(|cx| InputState::new(window, cx).placeholder("minute hour day month weekday"));
        let prompt = cx.new(|cx| TextareaState::new(window, cx).auto_grow(4, 12).placeholder("Prompt")
            .autocorrect(true).autocapitalize(Autocapitalize::Sentences));
        let (cron_line, text) = automation.as_ref().map(|a| (a.cron.clone(), a.prompt.clone())).unwrap_or_default();
        name.update(cx, |f, cx| f.set_value(task.as_ref().map(|t| t.name.clone()).unwrap_or_default(), window, cx));
        cron.update(cx, |f, cx| f.set_value(cron_line.clone(), window, cx));
        prompt.update(cx, |f, cx| f.set_value(text, window, cx));
        let first = if automation.is_none() { &name } else { &cron };
        first.update(cx, |f, cx| f.focus(window, cx));
        let subs = vec![cx.subscribe_in(&cron, window, |this: &mut Self, field, ev: &InputEvent, _, cx| {
            if let InputEvent::Change = ev {
                let cron = field.read(cx).value().to_string();
                this.client.send(ClientMsg::CheckCron { cron });
            }
        })];
        if !cron_line.is_empty() {
            self.client.send(ClientMsg::CheckCron { cron: cron_line });
        }
        let bot = automation.as_ref().map(|a| a.bot.clone()).filter(|b| !b.is_empty())
            .or_else(|| self.bots.first().map(|b| b.name.clone()));
        let project = task.as_ref().map(|t| t.project.clone()).filter(|p| !p.is_empty())
            .or_else(|| self.repo_projects().into_iter().next());
        self.automation_edit = Some(Edit {
            task: task.is_some(),
            tab,
            name,
            cron,
            prompt,
            bot,
            project,
            agent: task.as_ref().and_then(|t| t.agent),
            model: task.as_ref().and_then(|t| t.model.clone()),
            effort: task.as_ref().and_then(|t| t.effort.clone()),
            cleanup_days: task.as_ref().map_or(CLEANUP_DAYS, |t| t.cleanup_days),
            notes: task.as_ref().is_some_and(|t| t.notes),
            automation,
            check: None,
            error: None,
            _subs: subs,
        });
        cx.notify();
    }

    /// This machine's repos for a task automation's project, recently used ones first.
    fn repo_projects(&self) -> Vec<String> {
        let repos: Vec<&str> = self.projects.iter().filter(|p| p.repo).map(|p| p.display.as_str()).collect();
        let recent = self.settings.recent_projects.get("").map(Vec::as_slice).unwrap_or_default();
        let mut out: Vec<String> = recent.iter().filter(|r| repos.contains(&r.as_str())).cloned().collect();
        out.extend(repos.into_iter().filter(|r| !recent.iter().any(|x| x == r)).map(String::from));
        out
    }

    /// Takes the server's reading of a cron line, if the editor's field still holds it.
    pub(super) fn cron_checked(&mut self, check: Check, cx: &mut Context<Self>) {
        let Some(edit) = &mut self.automation_edit else { return };
        if edit.cron.read(cx).value() == check.cron {
            edit.check = Some(check);
            cx.notify();
        }
    }

    /// Closes the editor once its save is written, or shows why it wasn't.
    pub(super) fn automation_saved(&mut self, error: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &mut self.automation_edit else { return };
        match error {
            Some(e) => { edit.error = Some(e); cx.notify() }
            None => self.edit_automation(None, window, cx),
        }
    }

    fn save_automation(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = &mut self.automation_edit else { return };
        edit.error = None;
        let cron = edit.cron.read(cx).value().to_string();
        let prompt = edit.prompt.read(cx).value().to_string();
        let msg = match (&edit.automation, edit.task) {
            (_, true) => ClientMsg::SaveTaskAutomation {
                old: edit.automation.as_ref().and_then(|a| a.task.clone()),
                automation: TaskAutomation {
                    name: edit.name.read(cx).value().trim().to_string(),
                    cron,
                    prompt,
                    project: edit.project.clone().unwrap_or_default(),
                    agent: edit.agent,
                    model: edit.model.clone(),
                    effort: edit.effort.clone(),
                    cleanup_days: edit.cleanup_days,
                    notes: edit.notes,
                },
            },
            (Some(a), false) => ClientMsg::SaveAutomation {
                bot: a.bot.clone(),
                index: a.index,
                old_cron: a.cron.clone(),
                old_prompt: a.prompt.clone(),
                cron,
                prompt,
            },
            (None, false) => match &edit.bot {
                Some(bot) => ClientMsg::AddBotAutomation { bot: bot.clone(), cron, prompt },
                None => {
                    edit.error = Some("There is no bot to send it to".into());
                    cx.notify();
                    return;
                }
            },
        };
        self.client.send(msg);
        cx.notify();
    }

    pub(super) fn automation_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let edit = self.automation_edit.as_ref()?;
        let touch = platform::is_touch(cx);
        let title = match &edit.automation {
            None => "New automation".to_string(),
            Some(a) => format!("Automation · {}", a.task.as_ref().map_or(a.bot.as_str(), |t| t.name.as_str())),
        };
        // The runs as the list has them now: a run started while the editor is open shows.
        let runs = edit.automation.as_ref().and_then(|a| {
            let name = &a.task.as_ref()?.name;
            self.automations.iter().find(|x| x.task.as_ref().is_some_and(|t| t.name == *name)).or(Some(a))
        }).map(|a| a.runs.as_slice()).unwrap_or_default();
        let has_runs = edit.automation.as_ref().is_some_and(|a| a.task.is_some());
        let tab = |which: Tab| cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| {
            if let Some(e) = &mut this.automation_edit { e.tab = which }
            cx.notify();
        });
        let tabs = has_runs.then(|| div().flex().child(segmented("automation-tab", vec![
            ("Settings".to_string(), edit.tab == Tab::Settings, tab(Tab::Settings)),
            (format!("Runs · {}", runs.len()), edit.tab == Tab::Runs, tab(Tab::Runs)),
        ])));
        let body = match edit.tab {
            Tab::Runs if has_runs => self.runs_tab(runs, cx),
            _ => self.settings_tab(edit, cx),
        };
        let body = div().flex().flex_col().gap(theme::PANEL_PAD).children(tabs).child(body)
            .children(edit.error.clone().map(|e| div().text_xs().text_color(theme::error()).child(e)));
        let left = edit.automation.as_ref().map(|a| match &a.task {
            Some(task) => {
                let name = task.name.clone();
                detail_button("automation-run-now", IconName::Play, "Run now", cx)
                    .on_click(cx.listener(move |this, _, _, _| this.client.send(ClientMsg::RunAutomation { name: name.clone() })))
                    .into_any_element()
            }
            None => {
                let bot = a.bot.clone();
                detail_button("automation-open-chat", IconName::MessageSquare, "Open chat", cx)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.edit_automation(None, window, cx);
                        this.open_bot(&bot, window, cx)
                    }))
                    .into_any_element()
            }
        });
        Some(dialog_with(
            title,
            Some(body.into_any_element()),
            left,
            ("Save", theme::primary()),
            "Cancel",
            touch,
            cx.listener(|this, _, _, cx| this.save_automation(cx)),
            cx.listener(|this, _: &(), window, cx| this.edit_automation(None, window, cx)),
        ))
    }

    fn settings_tab(&self, edit: &Edit, cx: &mut Context<Self>) -> Div {
        let existing = edit.automation.is_some();
        let reading = match edit.check.as_ref().map(|c| &c.reading) {
            None if edit.cron.read(cx).value().is_empty() => div(),
            None => div().child("…"),
            Some(Ok((words, next))) => {
                let next = next.map(|t| next_run(t, platform::now_secs())).unwrap_or_else(|| "no run soon".into());
                div().text_color(theme::secondary()).child(format!("{words} · next {next}"))
            }
            Some(Err(e)) => div().text_color(theme::error()).child(e.clone()),
        };
        // An automation keeps the kind it was made with: the two kinds live in different files.
        let kind = |task: bool| cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| {
            if let Some(e) = &mut this.automation_edit && e.automation.is_none() { e.task = task }
            cx.notify();
        });
        let kinds = segmented("automation-kind", vec![
            ("Continue a bot's chat", !edit.task, kind(false)),
            ("New task", edit.task, kind(true)),
        ]);
        let mut body = div().flex().flex_col().gap(theme::PANEL_PAD);
        if edit.task {
            // The name is the file's: an automation keeps it.
            let name = match &edit.automation {
                Some(a) => div().px(theme::ROW_PAD_X).text_sm().text_color(theme::text())
                    .child(a.task.as_ref().map(|t| t.name.clone()).unwrap_or_default()),
                None => field(&edit.name, cx),
            };
            body = body.child(column("NAME", name));
        }
        body = body.child(column("SCHEDULE", field(&edit.cron, cx)).child(reading.px(theme::ROW_PAD_X).text_xs()))
            .child(column("EACH RUN", div().flex().child(kinds.when(existing, |d| d.opacity(0.6))))
                .when(edit.task, |d| d.child(div().px(theme::ROW_PAD_X).text_xs().text_color(theme::faint())
                    .child("Each run makes a task with a worktree of the project and one chat that starts with the prompt."))));
        body = if edit.task {
            body.child(div().flex().gap(theme::ICON_GAP)
                .child(column("PROJECT", self.project_menu(edit, cx)))
                .child(column("AGENT", self.agent_menu(edit, cx)))
                .child(column("MODEL · EFFORT", self.model_menu(edit, cx))))
        } else {
            body.child(column("BOT", self.bot_menu(edit, cx)))
        };
        body = body.child(column("PROMPT", textarea(&edit.prompt, cx)));
        if edit.task {
            body = body.child(div().flex().items_center().gap(theme::ICON_GAP).text_sm().text_color(theme::secondary())
                .child(Switch::new("automation-notes").checked(edit.notes).on_click(cx.listener(|this, on: &bool, _, cx| {
                    if let Some(e) = &mut this.automation_edit { e.notes = *on }
                    cx.notify();
                })))
                .child(div().flex_1().child("Notes file"))
                .child("Remove finished after")
                .child(stepper("automation-cleanup", format!("{}d", edit.cleanup_days),
                    cx.listener(|this, _, _, cx| {
                        if let Some(e) = &mut this.automation_edit { e.cleanup_days = e.cleanup_days.saturating_sub(1).max(1) }
                        cx.notify();
                    }),
                    cx.listener(|this, _, _, cx| {
                        if let Some(e) = &mut this.automation_edit { e.cleanup_days = (e.cleanup_days + 1).min(365) }
                        cx.notify();
                    }))));
        }
        body
    }

    fn runs_tab(&self, runs: &[AutomationRun], cx: &mut Context<Self>) -> Div {
        let now = platform::now_secs();
        let style = theme::style();
        let hover = style.glass_hover.unwrap_or_else(theme::selected);
        let rows = runs.iter().enumerate().map(|(i, r)| {
            let task = r.task.clone().filter(|t| self.tasks.iter().any(|x| x.path == *t));
            let note = r.note.clone().or_else(|| (r.cleaned && task.is_none()).then(|| "removed".into()));
            div().id(("automation-run", i)).flex().items_center().gap(theme::ICON_GAP).px(theme::ROW_PAD_X).py(theme::ROW_GAP)
                .rounded(theme::capsule(theme::RADIUS_SM)).text_sm()
                .child(run_dot(r.outcome))
                .child(div().w(theme::DIALOG / 6.).flex_none().text_color(outcome_colour(r.outcome)).child(r.outcome.label()))
                .child(div().flex_none().text_color(theme::text()).child(when(r.at, now)))
                .child(div().flex_1().min_w_0().truncate().text_xs().text_color(theme::faint()).children(note))
                .when_some(task, |d, task| d.cursor_pointer().hover(move |s| s.bg(hover))
                    .child(Icon::new(IconName::Folder).size(theme::ICON_SM).text_color(theme::faint()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.edit_automation(None, window, cx);
                        this.run(Act::Open, Target::Task(task.clone()), window, cx);
                    })))
        });
        let list = div().id("automation-runs").max_h(theme::DIALOG / 1.25).overflow_y_scrollbar().flex().flex_col()
            .border_1().p(theme::ROW_GAP)
            .map(|d| match style.glass {
                Some(glass) => d.rounded(theme::card_radius()).bg(glass).border_color(style.edge.unwrap_or_else(theme::divider)).p(theme::TIGHT_GAP),
                None => d.rounded(theme::RADIUS).bg(theme::pane()).border_color(theme::divider()),
            })
            .children(rows)
            .when(runs.is_empty(), |d| d.child(div().p(theme::ROW_PAD_X).text_sm().text_color(theme::faint()).child("No runs yet")));
        div().flex().flex_col().gap(theme::ROW_GAP).child(list)
            .child(div().text_xs().text_color(theme::faint()).child("Click a run to open its task."))
    }

    fn project_menu(&self, edit: &Edit, cx: &mut Context<Self>) -> AnyElement {
        let picked = edit.project.clone();
        let choices = self.repo_projects();
        let weak = cx.entity().downgrade();
        let shown = picked.as_deref().map(project_name).unwrap_or_else(|| "Pick a repo".into());
        field_button("automation-project", &shown, cx).min_w(px(0.)).w_full()
            .dropdown_menu(move |mut menu, _, _| {
                menu = menu.scrollable(true).max_h(px(320.));
                for p in &choices {
                    let (weak, path) = (weak.clone(), p.clone());
                    menu = menu.item(PopupMenuItem::new(p.clone()).checked(picked.as_deref() == Some(p)).on_click(move |_, _, cx| {
                        let path = path.clone();
                        weak.update(cx, |this, cx| {
                            if let Some(e) = &mut this.automation_edit { e.project = Some(path) }
                            cx.notify();
                        }).ok();
                    }));
                }
                menu
            }).into_any_element()
    }

    fn agent_menu(&self, edit: &Edit, cx: &mut Context<Self>) -> AnyElement {
        let picked = edit.agent;
        let agents = self.agents_on(None).to_vec();
        let weak = cx.entity().downgrade();
        field_button("automation-agent", picked.map_or("Default", |a| a.label()), cx).min_w(px(0.)).w_full()
            .dropdown_menu(move |mut menu, _, _| {
                for choice in std::iter::once(None).chain(agents.iter().copied().map(Some)) {
                    let weak = weak.clone();
                    menu = menu.item(PopupMenuItem::new(choice.map_or("Default", |a| a.label())).checked(choice == picked).on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| {
                            if let Some(e) = &mut this.automation_edit && e.agent != choice {
                                (e.agent, e.model, e.effort) = (choice, None, None);
                            }
                            cx.notify();
                        }).ok();
                    }));
                }
                menu
            }).into_any_element()
    }

    /// The agent's models and efforts in one menu; the default agent's when none is picked.
    fn model_menu(&self, edit: &Edit, cx: &mut Context<Self>) -> AnyElement {
        let agent = edit.agent.unwrap_or(self.settings.agent);
        let (model, effort) = (edit.model.clone(), edit.effort.clone());
        let name = |list: &[(Option<&str>, &str)], v: &Option<String>| {
            list.iter().find(|(x, _)| x.is_some() && x.map(String::from) == *v).map_or("default", |(_, l)| l).to_lowercase()
        };
        let shown = match (&model, &effort) {
            (None, None) => "Default".to_string(),
            _ => format!("{} · {}", name(agent.models(), &model), name(agent.efforts(), &effort)),
        };
        let weak = cx.entity().downgrade();
        field_button("automation-model", &shown, cx).min_w(px(0.)).w_full()
            .dropdown_menu(move |mut menu, _, _| {
                for (choices, is_model) in [(agent.models(), true), (agent.efforts(), false)] {
                    menu = menu.label(if is_model { "Model" } else { "Effort" });
                    for (value, label) in choices {
                        let (weak, value) = (weak.clone(), value.map(String::from));
                        let checked = if is_model { value == model } else { value == effort };
                        menu = menu.item(PopupMenuItem::new(*label).checked(checked).on_click(move |_, _, cx| {
                            let value = value.clone();
                            weak.update(cx, |this, cx| {
                                if let Some(e) = &mut this.automation_edit {
                                    if is_model { e.model = value } else { e.effort = value }
                                }
                                cx.notify();
                            }).ok();
                        }));
                    }
                }
                menu
            }).into_any_element()
    }

    fn bot_menu(&self, edit: &Edit, cx: &mut Context<Self>) -> AnyElement {
        let picked = edit.bot.clone();
        let button = field_button("automation-bot", picked.as_deref().unwrap_or("No bots"), cx);
        if edit.automation.is_some() {
            return button.opacity(0.6).into_any_element();
        }
        let bots: Vec<String> = self.bots.iter().map(|b| b.name.clone()).collect();
        let weak = cx.entity().downgrade();
        button.dropdown_menu(move |mut menu, _, _| {
            for b in &bots {
                let (weak, name) = (weak.clone(), b.clone());
                menu = menu.item(PopupMenuItem::new(b.clone()).checked(picked.as_deref() == Some(b)).on_click(move |_, _, cx| {
                    let name = name.clone();
                    weak.update(cx, |this, cx| {
                        if let Some(e) = &mut this.automation_edit { e.bot = Some(name) }
                        cx.notify();
                    }).ok();
                }));
            }
            menu
        }).into_any_element()
    }
}

/// A field under its label.
fn column(title: &'static str, el: impl IntoElement) -> Div {
    let label = div().px(theme::ROW_PAD_X).text_size(theme::TEXT_TINY).font_weight(FontWeight::SEMIBOLD).text_color(theme::faint()).child(title);
    div().flex_1().min_w_0().flex().flex_col().gap(theme::TIGHT_GAP).child(label).child(el)
}

/// A text field that sets the web client's text input traits when clicked.
fn field(state: &Entity<InputState>, cx: &App) -> Div {
    let config = state.read(cx).text_input_configuration();
    div().capture_any_mouse_down(move |ev, _, _| {
        if ev.button == MouseButton::Left { platform::apply_web_text_input_config(&config) }
    }).child(glass_field(Input::new(state).h(CONTROL), Rems(999.)))
}

fn textarea(state: &Entity<TextareaState>, cx: &App) -> Div {
    let config = state.read(cx).text_input_configuration();
    div().capture_any_mouse_down(move |ev, _, _| {
        if ev.button == MouseButton::Left { platform::apply_web_text_input_config(&config) }
    }).child(glass_field(Textarea::new(state), theme::card_radius()))
}

/// A text field as the theme's other controls in a glass theme: glass inside the theme's rim,
/// rounded by `radius`, focus ring kept.
fn glass_field(field: impl Styled + IntoElement, radius: Rems) -> Div {
    let style = theme::style();
    let Some(glass) = style.glass else { return div().child(field) };
    div().relative()
        .child(field.rounded(radius).bg(glass).border_color(style.edge.unwrap_or_else(theme::divider)))
        .children(theme::highlight(radius))
}

/// What each run does, in a capsule: makes a task, or continues a bot's chat.
fn kind_chip(icon: IconName, text: String, task: bool) -> Div {
    div().min_w_0().flex().items_center().gap(theme::ROW_GAP).h(theme::META_LINE).px(theme::ROW_PAD_X)
        .rounded(theme::capsule(theme::RADIUS_SM)).border_1().border_color(theme::divider())
        .text_xs().text_color(if task { theme::text() } else { theme::secondary() })
        .child(Icon::new(icon).size(theme::ICON_XS))
        .child(div().truncate().child(text))
}

fn outcome_colour(outcome: RunOutcome) -> Hsla {
    match outcome {
        RunOutcome::Started => theme::info(),
        RunOutcome::NeedsYou => theme::warning(),
        RunOutcome::Done => theme::success(),
        RunOutcome::Failed => theme::error(),
        RunOutcome::Skipped => theme::faint(),
    }
}

/// A run's outcome as a dot, hollow while it runs or when it was skipped.
fn run_dot(outcome: RunOutcome) -> Div {
    let dot = div().flex_none().size(theme::DOT * 0.75).rounded_full();
    match outcome {
        RunOutcome::Started | RunOutcome::Skipped => dot.border_1().border_color(outcome_colour(outcome)),
        _ => dot.bg(outcome_colour(outcome)),
    }
}

/// A project as its folder's name.
fn project_name(project: &str) -> String {
    project.trim_end_matches('/').rsplit('/').next().unwrap_or(project).to_string()
}

const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// `Wed 08:30` within the coming week, otherwise `in 12d`.
fn next_run(at: i64, now: i64) -> String {
    if at - now >= 6 * 86400 {
        return format!("in {}d", (at - now) / 86400);
    }
    let (wday, hour, min) = platform::local(at);
    format!("{} {hour:02}:{min:02}", DAYS[wday.clamp(0, 6) as usize])
}

/// `Wed 08:30` within the past week, otherwise `12d ago`.
fn when(at: i64, now: i64) -> String {
    if now - at >= 6 * 86400 {
        return format!("{}d ago", (now - at) / 86400);
    }
    let (wday, hour, min) = platform::local(at);
    format!("{} {hour:02}:{min:02}", DAYS[wday.clamp(0, 6) as usize])
}
