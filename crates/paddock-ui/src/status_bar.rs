//! The 28px status bar: urgent session counts on the left; heavy builds, MetroGnome timer, agent
//! quota usage, and local clock on the right. Probe data arrives from `paddock serve`.

use std::time::Duration;

use gpui_kit::component::Sizable;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::*;
use gpui_kit::*;
use paddock_protocol::agent::Agent;
use paddock_protocol::model::{CodexLimit, CodexUsage, Heavy, Status, Timer, Usage};
use paddock_protocol::time;

use crate::app::Paddock;
use crate::{platform, theme};

const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// Starts the 20 s UI tick that refreshes the local clock and timer elapsed minutes.
pub fn start_clock(cx: &mut Context<Paddock>) -> Task<()> {
    cx.spawn(async move |this, cx| loop {
        cx.background_executor().timer(Duration::from_secs(20)).await;
        if this.update(cx, |_, cx| cx.notify()).is_err() { break }
    })
}

impl Paddock {
    pub fn status_bar(&self, alerts: impl IntoElement, width: f32, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let touch = platform::is_touch(cx);
        let now = platform::now_secs();
        let (counts, all) = self.counts();
        let p = &self.probes;
        let (wday, hour, min) = platform::local(now);
        let w = |text: &str| theme::text_width(text, theme::TEXT_ROW, window);
        let clock = format!("{} {hour:02}:{min:02}", DAYS[wday.clamp(0, 6) as usize]);
        let heavy = heavy_chip(&p.heavy, touch, &w);
        let timer = timer_chip(&p.timer, now, touch, &w);
        let fmt_hm = |t: Option<i64>| t.map(|t| { let (_, sh, sm) = platform::local(t); format!("{sh:02}:{sm:02}") }).unwrap_or_default();
        let fmt_day = |t: Option<i64>| t.map(|t| { let (wd, _, _) = platform::local(t); DAYS[wd.clamp(0, 6) as usize].to_uppercase() }).unwrap_or_default();
        let from_usage = |u: &Usage| (
            ("5H".to_string(), u.session.percent, fmt_hm(u.session.resets_at)),
            Some(("WK".to_string(), u.week.percent, fmt_day(u.week.resets_at))),
        );
        let fmt_codex_limit = |c: &CodexLimit| (
            c.label.clone(),
            c.limit.percent,
            if c.multi_day { fmt_day(c.limit.resets_at) } else { fmt_hm(c.limit.resets_at) },
        );
        let from_codex = |u: &CodexUsage| match (&u.primary, &u.secondary) {
            (Some(p), s) => Some((fmt_codex_limit(p), s.as_ref().map(fmt_codex_limit))),
            (None, Some(s)) => Some((fmt_codex_limit(s), None)),
            (None, None) => None,
        };
        let agy_default = || p.agy_usage.as_ref().and_then(|u| u.gemini.as_ref()).map(from_usage);
        let claude_default = || p.usage.as_ref().map(from_usage);
        let codex_default = || p.codex_usage.as_ref().and_then(from_codex);
        let usage = match self.focused_agent(cx) {
            Some((Agent::Claude, _)) => claude_default(),
            Some((Agent::Antigravity, model)) => p.agy_usage.as_ref().and_then(|u| {
                let is_3p = model.as_deref().is_some_and(|m| m.starts_with("claude-") || m.starts_with("gpt-"));
                if is_3p { u.third_party.as_ref().or(u.gemini.as_ref()) } else { u.gemini.as_ref().or(u.third_party.as_ref()) }
            }).map(from_usage),
            Some((Agent::Codex, _)) => codex_default(),
            None => match self.settings.agent {
                Agent::Claude => claude_default().or_else(agy_default).or_else(codex_default),
                Agent::Antigravity => agy_default().or_else(claude_default).or_else(codex_default),
                Agent::Codex => codex_default().or_else(claude_default).or_else(agy_default),
            },
        };
        let gap = theme::ICON_GAP.0;
        let divider = px(1.) / window.rem_size() + gap;
        let meter_w = |(label, percent, reset): &(String, f64, String)| {
            let reset_w = if reset.is_empty() { 0. } else { theme::TIGHT_GAP.0 + w(reset) };
            gap + w(label) + w(&format!("{percent:.0}%")) + reset_w + theme::METER.0 + 2. * theme::TIGHT_GAP.0
        };
        let mut wanted = vec![gap + divider + w(&clock)];
        wanted.extend(timer.as_ref().map(|(_, t)| gap + t));
        wanted.extend(heavy.as_ref().map(|(_, h)| gap + h));
        if let Some((session, week)) = &usage {
            wanted.push(divider + meter_w(session));
            if let Some(week) = week {
                wanted.push(meter_w(week));
            }
        }
        let shown = fit(width - 2. * theme::PANEL_PAD.0 - counts_width(counts, &w), &wanted);
        let mut rank = 1..;
        let mut next = || rank.next().is_some_and(|i| i < shown);
        let timer = timer.filter(|_| next()).map(|(t, _)| t);
        let heavy = heavy.filter(|_| next()).map(|(h, _)| h);
        let (session, week) = match usage {
            Some((s, wk)) => (next().then_some(s), wk.filter(|_| next())),
            None => (None, None),
        };
        div().h(if touch { theme::TOUCH } else { theme::BAR }).flex_none().px(theme::PANEL_PAD).flex().items_center().gap(theme::ICON_GAP).overflow_hidden().bg(theme::sidebar())
            .border_t_1().border_color(theme::divider()).text_size(theme::TEXT_ROW).text_color(theme::secondary())
            .child(div().flex_1().min_w_0().overflow_hidden().flex().items_center().gap(theme::ICON_GAP)
                .children(self.status_counts(counts, all > 0, touch, cx))
                .child(alerts))
            .children(heavy)
            .children(timer)
            .when_some(session, |d, (label, percent, reset)| d.child(theme::separator()).child(meter(label, percent, reset)))
            .when_some(week, |d, (label, percent, reset)| d.child(meter(label, percent, reset)))
            .when(shown > 0, |d| d.child(theme::separator()).child(div().flex_none().text_color(theme::secondary()).child(clock)))
    }
}

fn fit(room: f32, wanted: &[f32]) -> usize {
    let mut used = 0.;
    wanted.iter().take_while(|w| { used += *w; used <= room }).count()
}

fn counts_width(counts: [usize; 3], w: &dyn Fn(&str) -> f32) -> f32 {
    let shown: Vec<(Status, usize)> = Status::URGENT.into_iter().zip(counts).filter(|(_, n)| *n > 0).collect();
    if shown.is_empty() { return w("No agents") }
    let between = shown.len().saturating_sub(1) as f32 * (2. * theme::ICON_GAP.0 + w("·"));
    between + shown.iter().map(|(status, n)| theme::DOT.0 + theme::TIGHT_GAP.0 + 2. * theme::ICON_GAP.0 + w(&format!("{n} {}", status.label()))).sum::<f32>()
}

impl Paddock {
    fn status_counts(&self, counts: [usize; 3], any: bool, touch: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let shown: Vec<(Status, usize)> = Status::URGENT.into_iter().zip(counts).filter(|(_, n)| *n > 0).collect();
        if shown.is_empty() {
            let line = if any { "All idle" } else { "No agents" };
            return vec![div().flex_none().text_color(theme::faint()).child(line).into_any_element()];
        }
        let now_ms = platform::now_ms();
        let mut out = vec![];
        for (i, (status, n)) in shown.into_iter().enumerate() {
            if i > 0 { out.push(div().flex_none().text_color(theme::faint()).child("·").into_any_element()) }
            let chats: Vec<Chat> = self.in_status(status).map(|sv| Chat {
                id: sv.session.id.clone(),
                bot: sv.session.bot.clone(),
                status,
                title: if sv.session.title.is_empty() { "New chat".into() } else { sv.session.title.clone() },
                ago: time::ago_ms(sv.activity_ms, now_ms),
            }).collect();
            let button = Button::new(("count", i)).ghost().xsmall().h(if touch { theme::TOUCH_SM } else { theme::CHIP }).px(theme::ICON_GAP).text_size(theme::TEXT_ROW)
                .text_color(if i == 0 { theme::status_colour(status) } else { theme::secondary() })
                .child(theme::status_dot(status))
                .child(div().text_size(theme::TEXT_ROW).child(format!("{n} {}", status.label())));
            let weak = cx.entity().downgrade();
            out.push(match <[Chat; 1]>::try_from(chats) {
                Ok([chat]) => button.on_click(move |_, window, cx| { weak.update(cx, |this, cx| this.open_chat(&chat, window, cx)).ok(); })
                    .into_any_element(),
                Err(chats) => Popover::new(("count-popover", i)).trigger(button)
                    .content(move |_, _, cx| chat_list(&chats, &weak, touch, cx)).into_any_element(),
            });
        }
        out
    }

    fn open_chat(&mut self, chat: &Chat, window: &mut Window, cx: &mut Context<Self>) {
        match &chat.bot {
            Some(name) => self.open_bot(name, window, cx),
            None => self.select(&chat.id, window, cx),
        }
    }
}

#[derive(Clone)]
struct Chat {
    id: String,
    bot: Option<String>,
    status: Status,
    title: String,
    ago: Option<String>,
}

fn chat_list(chats: &[Chat], app: &WeakEntity<Paddock>, touch: bool, cx: &mut Context<PopoverState>) -> impl IntoElement + use<> {
    div().w(theme::POPOVER).flex().flex_col().gap(theme::ROW_GAP).text_sm().children(chats.iter().enumerate().map(|(i, chat)| {
        let (app, chat) = (app.clone(), chat.clone());
        div().id(("count-chat", i)).h(if touch { theme::TOUCH } else { theme::ROW }).px(theme::ROW_PAD_X).rounded(theme::RADIUS).flex().items_center().gap(theme::ICON_GAP)
            .cursor_pointer().hover(|s| s.bg(theme::selected()))
            .child(theme::status_dot(chat.status))
            .child(div().flex_1().min_w_0().truncate().text_color(theme::text()).child(chat.title.clone()))
            .when_some(chat.ago.clone(), |d, a| d.child(div().flex_none().text_xs().text_color(theme::faint()).child(a)))
            .on_click(cx.listener(move |popover, _, window, cx| {
                popover.dismiss(window, cx);
                app.update(cx, |this, cx| this.open_chat(&chat, window, cx)).ok();
            }))
    }))
}

fn heavy_chip(h: &Heavy, touch: bool, w: &dyn Fn(&str) -> f32) -> Option<(impl IntoElement + use<>, f32)> {
    if h.builds.is_empty() && h.waiting == 0 { return None }
    let total: u64 = h.builds.iter().map(|b| b.1).sum();
    let full = h.builds.len() >= h.slots;
    let lines = h.lines();
    let texts = ["⚒".to_string(), format!("{}/{}", h.builds.len(), h.slots)].into_iter()
        .chain((!h.builds.is_empty()).then(|| time::gb(total)))
        .chain((h.waiting > 0).then(|| format!("+{}", h.waiting)));
    let width = texts.map(|t| w(&t) + theme::TIGHT_GAP.0).sum::<f32>() - theme::TIGHT_GAP.0 + 2. * theme::ICON_GAP.0;
    let chip = div().id("heavy-chip").flex_none().h(if touch { theme::TOUCH_SM } else { theme::CHIP }).px(theme::ICON_GAP).flex().items_center().gap(theme::TIGHT_GAP).rounded(theme::RADIUS_SM)
        .child(div().text_color(if full { theme::error() } else { theme::warning() }).child("⚒"))
        .child(div().text_color(theme::text()).child(format!("{}/{}", h.builds.len(), h.slots)))
        .when(!h.builds.is_empty(), |d| d.child(div().text_color(theme::faint()).child(time::gb(total))))
        .when(h.waiting > 0, |d| d.child(div().text_color(theme::warning()).child(format!("+{}", h.waiting))))
        .tooltip(move |window, cx| {
            let lines = lines.clone();
            Tooltip::element(move |_, _| div().flex().flex_col().children(lines.iter().cloned())).build(window, cx)
        });
    Some((chip, width))
}

fn timer_chip(timer: &Option<Option<Timer>>, now: i64, touch: bool, w: &dyn Fn(&str) -> f32) -> Option<(AnyElement, f32)> {
    let timer = timer.as_ref()?;
    let pad = 2. * theme::ICON_GAP.0;
    let chip = Button::new("timer-chip").ghost().xsmall().h(if touch { theme::TOUCH_SM } else { theme::CHIP }).px(theme::ICON_GAP)
        .text_size(theme::TEXT_ROW).text_color(theme::secondary());
    Some(match timer {
        None => (div().child(chip.child(div().text_color(theme::error()).child("No timer"))).into_any_element(), pad + w("No timer")),
        Some(t) => {
            let width = pad + w(&t.label) + theme::TIGHT_GAP.0 + w(&time::hm(now - t.since));
            let trigger = chip.child(div().min_w_0().truncate().text_color(theme::text()).child(t.label.clone()))
                .child(div().flex_none().child(time::hm(now - t.since)));
            let t = t.clone();
            (Popover::new("timer-popover").trigger(trigger).content(move |_, _, _| timer_details(&t, touch)).into_any_element(), width)
        }
    })
}

fn timer_details(t: &Timer, touch: bool) -> impl IntoElement + use<> {
    let link = |id: &'static str, text: &'static str, url: String| div().id(id).cursor_pointer().text_color(theme::primary())
        .when(touch, |d| d.h(theme::TOUCH_SM).flex().items_center())
        .on_click(move |_, _, cx| cx.open_url(&url)).child(text);
    let heading = match &t.issue { Some(i) => format!("{} {}", t.label, i.title), None => t.label.clone() };
    div().w(theme::POPOVER).flex().flex_col().gap(theme::TIGHT_GAP).text_size(theme::TEXT_ROW)
        .child(div().truncate().font_weight(FontWeight::SEMIBOLD).text_color(theme::text()).child(heading))
        .when_some(t.issue.as_ref().and_then(|i| i.project.clone()), |d, p| d.child(div().truncate().text_color(theme::faint()).child(p)))
        .when(t.issue.as_ref().is_some_and(|i| !i.labels.is_empty()), |d| d.child(div().flex().flex_wrap().gap(theme::TIGHT_GAP)
            .children(t.issue.iter().flat_map(|i| &i.labels).map(|l| {
                let colour = l.colour.map_or_else(theme::secondary, theme::c);
                div().px(theme::ICON_GAP).rounded_full().text_size(theme::TEXT_TINY).text_color(colour).bg(colour.opacity(0.15)).child(l.name.clone())
            }))))
        .child(div().text_color(theme::secondary()).child(time::hm(platform::now_secs() - t.since)))
        .when(time::is_issue_key(&t.label), |d| d.child(link("open-linear", "Open in Linear ↗", format!("https://linear.app/basalte/issue/{}", t.label))))
        .child(link("open-metrognome", "Open MetroGnome ↗", "https://metrognome.basalte.zone".into()))
}

fn meter(label: String, percent: f64, reset: String) -> impl IntoElement {
    let used = (percent / 100.0).clamp(0.0, 1.0) as f32;
    let color = if used >= 0.9 { theme::error() } else if used >= 0.75 { theme::warning() } else { theme::secondary() };
    div().flex_none().flex().items_center().gap(theme::TIGHT_GAP).text_color(theme::faint())
        .child(label)
        .child(theme::meter(used, color))
        .child(div().text_color(theme::secondary()).child(format!("{percent:.0}%")))
        .when(!reset.is_empty(), |d| d.child(reset))
}
