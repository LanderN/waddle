//! The Automations pane: every bot's scheduled prompts, soonest first. Clicking one opens the bot's
//! chat.

use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::prelude::*;
use gpui_kit::*;
use paddock_protocol::model::Automation;

use super::Paddock;
use crate::{platform, theme};

impl Paddock {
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
        let next = automation.next_run.map(|t| next_run(t, now));
        let prompt = automation.prompt.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default().to_string();
        div().id(("automation", i)).flex().flex_col().gap(theme::ROW_GAP)
            .px(theme::CARD_ROW_PAD_X).py(theme::CARD_ROW_PAD_Y).rounded(theme::RADIUS)
            .bg(theme::surface()).border_1().border_color(theme::divider()).cursor_pointer()
            .hover(|s| s.border_color(theme::faint()))
            .child(div().flex().items_baseline().gap(theme::ICON_GAP)
                .child(div().flex_1().min_w_0().truncate().text_sm().text_color(theme::text()).child(automation.bot.clone()))
                .children(next.map(|n| div().flex_none().text_xs().text_color(theme::secondary()).child(n))))
            .child(div().text_xs().text_color(theme::secondary()).child(automation.schedule.clone()))
            .child(div().text_xs().text_color(theme::faint()).line_clamp(2).child(prompt))
            .on_click(cx.listener(move |this, _, window, cx| this.open_bot(&bot, window, cx)))
            .into_any_element()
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
