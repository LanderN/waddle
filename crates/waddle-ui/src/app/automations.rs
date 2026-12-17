//! The Automations pane: every bot's scheduled prompts, soonest first. Clicking one opens its
//! editor; its chat button opens the bot's chat.

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::prelude::*;
use gpui_kit::*;
use waddle_protocol::model::Automation;
use waddle_protocol::wire::ClientMsg;

use super::Waddle;
use super::commands::dialog;
use super::todos::detail_button;
use crate::{platform, theme};

/// The open editor of one scheduled prompt.
pub(super) struct Edit {
    automation: Automation,
    cron: Entity<InputState>,
    prompt: Entity<TextareaState>,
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
        let heading = div().flex_none().px(theme::TIGHT_GAP).text_xs().text_color(theme::faint())
            .child(format!("Scheduled prompts · {}", self.automations.len()));
        let list = div().flex().flex_col().gap(theme::CARD_GAP).p(theme::TIGHT_GAP).rounded(theme::RADIUS_LG).bg(theme::sidebar())
            .child(heading)
            .children(self.automations.iter().enumerate().map(|(i, a)| self.automation_card(i, a, now, cx)));
        div().id(("automations", pane as usize)).size_full().overflow_y_scrollbar().p(theme::PANEL_PAD)
            .child(list)
            .into_any_element()
    }

    fn automation_card(&self, i: usize, automation: &Automation, now: i64, cx: &mut Context<Self>) -> AnyElement {
        let bot = automation.bot.clone();
        let edit = automation.clone();
        let next = automation.next_run.map(|t| next_run(t, now));
        let prompt = automation.prompt.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default().to_string();
        let chat = detail_button(("automation-chat", i), IconName::MessageSquare, "Open chat", cx)
            .when(platform::is_touch(cx), |b| b.h(theme::TOUCH_SM))
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.open_bot(&bot, window, cx)
            }));
        div().id(("automation", i)).flex().flex_col().gap(theme::ROW_GAP)
            .px(theme::CARD_ROW_PAD_X).py(theme::CARD_ROW_PAD_Y).rounded(theme::RADIUS)
            .bg(theme::surface()).border_1().border_color(theme::divider()).cursor_pointer()
            .hover(|s| s.border_color(theme::faint()))
            .child(div().flex().items_center().gap(theme::ICON_GAP)
                .child(div().flex_1().min_w_0().truncate().text_sm().text_color(theme::text()).child(automation.bot.clone()))
                .children(next.map(|n| div().flex_none().text_xs().text_color(theme::secondary()).child(n)))
                .child(chat))
            .child(div().text_xs().text_color(theme::secondary()).child(automation.schedule.clone()))
            .child(div().text_xs().text_color(theme::faint()).line_clamp(2).child(prompt))
            .on_click(cx.listener(move |this, _, window, cx| this.edit_automation(Some(edit.clone()), window, cx)))
            .into_any_element()
    }

    /// Opens the editor on `automation`, or closes it.
    pub(super) fn edit_automation(&mut self, automation: Option<Automation>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(automation) = automation else {
            self.automation_edit = None;
            self.sync_views(window, cx);
            cx.notify();
            return;
        };
        let cron = cx.new(|cx| InputState::new(window, cx).placeholder("minute hour day month weekday"));
        let prompt = cx.new(|cx| TextareaState::new(window, cx).auto_grow(4, 12).placeholder("Prompt")
            .autocorrect(true).autocapitalize(Autocapitalize::Sentences));
        cron.update(cx, |f, cx| { f.set_value(automation.cron.clone(), window, cx); f.focus(window, cx) });
        prompt.update(cx, |f, cx| f.set_value(automation.prompt.clone(), window, cx));
        let subs = vec![cx.subscribe_in(&cron, window, |this: &mut Self, field, ev: &InputEvent, _, cx| {
            if let InputEvent::Change = ev {
                let cron = field.read(cx).value().to_string();
                this.client.send(ClientMsg::CheckCron { cron });
            }
        })];
        self.client.send(ClientMsg::CheckCron { cron: automation.cron.clone() });
        self.automation_edit = Some(Edit { automation, cron, prompt, check: None, error: None, _subs: subs });
        cx.notify();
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
        let a = &edit.automation;
        edit.error = None;
        self.client.send(ClientMsg::SaveAutomation {
            bot: a.bot.clone(),
            index: a.index,
            old_cron: a.cron.clone(),
            old_prompt: a.prompt.clone(),
            cron: edit.cron.read(cx).value().to_string(),
            prompt: edit.prompt.read(cx).value().to_string(),
        });
        cx.notify();
    }

    pub(super) fn automation_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let edit = self.automation_edit.as_ref()?;
        let touch = platform::is_touch(cx);
        let reading = match edit.check.as_ref().map(|c| &c.reading) {
            None => div().child("…"),
            Some(Ok((words, next))) => {
                let next = next.map(|t| next_run(t, platform::now_secs())).unwrap_or_else(|| "no run soon".into());
                div().text_color(theme::secondary()).child(format!("{words} · next {next}"))
            }
            Some(Err(e)) => div().text_color(theme::error()).child(e.clone()),
        };
        let field = |config: TextInputConfiguration, el: AnyElement| div()
            .capture_any_mouse_down(move |ev, _, _| {
                if ev.button == MouseButton::Left { platform::apply_web_text_input_config(&config) }
            })
            .child(el);
        let label = |text: &'static str| div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(theme::faint()).child(text);
        let body = div().flex().flex_col().gap(theme::ROW_GAP)
            .child(label("SCHEDULE"))
            .child(field(edit.cron.read(cx).text_input_configuration(), Input::new(&edit.cron).into_any_element()))
            .child(reading.text_xs())
            .child(div().pt(theme::ICON_GAP).child(label("PROMPT")))
            .child(field(edit.prompt.read(cx).text_input_configuration(), Textarea::new(&edit.prompt).into_any_element()))
            .children(edit.error.clone().map(|e| div().text_xs().text_color(theme::error()).child(e)));
        Some(dialog(
            format!("Scheduled prompt · {}", edit.automation.bot),
            Some(body.into_any_element()),
            ("Save", theme::primary()),
            "Cancel",
            touch,
            cx.listener(|this, _, _, cx| this.save_automation(cx)),
            cx.listener(|this, _: &(), window, cx| this.edit_automation(None, window, cx)),
        ))
    }
}

/// `Wed 08:30` within the coming week, otherwise `in 12d`.
fn next_run(at: i64, now: i64) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    if at - now >= 6 * 86400 {
        return format!("in {}d", (at - now) / 86400);
    }
    let (wday, hour, min) = platform::local(at);
    format!("{} {hour:02}:{min:02}", DAYS[wday.clamp(0, 6) as usize])
}
