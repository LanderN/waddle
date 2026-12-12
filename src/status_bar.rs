//! The 28px status bar: how many sessions need the owner, are done or work on the left; heavy builds, the MetroGnome timer
//! and Claude plan usage on the right, with the date and time.

use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::Sizable;
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::agent::Agent;
use crate::app::Paddock;
use crate::probes::{self, AgyUsage, Heavy, Timer, Usage};
use crate::{store, theme};

const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

#[derive(Default)]
pub struct Probes {
    usage: Option<Usage>,
    agy_usage: Option<AgyUsage>,
    /// None: not known yet; Some(None): no timer running.
    timer: Option<Option<Timer>>,
    heavy: Heavy,
}

/// Starts the polls: Claude and Antigravity usage every 3 minutes (longer when rate-limited),
/// the timer every 30 s, heavy builds every 4 s.
pub fn start(cx: &mut Context<Paddock>) -> Vec<Task<()>> {
    vec![
        cx.spawn(async move |this, cx| loop {
            let r = cx.background_executor().spawn(async { probes::usage() }).await;
            let wait = match &r { Err(secs) if *secs > 180 => *secs, _ => 180 };
            if this.update(cx, |this, cx| { if let Ok(u) = r { this.probes.usage = Some(u) } cx.notify() }).is_err() { break }
            cx.background_executor().timer(Duration::from_secs(wait)).await;
        }),
        cx.spawn(async move |this, cx| loop {
            let r = cx.background_executor().spawn(async { probes::agy_usage() }).await;
            if this.update(cx, |this, cx| { if let Ok(u) = r { this.probes.agy_usage = Some(u) } cx.notify() }).is_err() { break }
            cx.background_executor().timer(Duration::from_secs(180)).await;
        }),
        cx.spawn(async move |this, cx| {
            // The issue of the last issue key seen, looked up once per key.
            let mut issues: Option<(String, Option<probes::Issue>)> = None;
            loop {
            let mut r = cx.background_executor().spawn(async { probes::timer() }).await;
            if let Ok(Some(t)) = &mut r && probes::is_issue_key(&t.label) {
                if issues.as_ref().is_none_or(|(k, _)| *k != t.label) {
                    let key = t.label.clone();
                    let issue = cx.background_executor().spawn({ let key = key.clone(); async move { probes::issue(&key) } }).await;
                    issues = Some((key, issue));
                }
                t.issue = issues.as_ref().and_then(|(_, issue)| issue.clone());
            }
            if this.update(cx, |this, cx| { this.probes.timer = r.ok(); cx.notify() }).is_err() { break }
            cx.background_executor().timer(Duration::from_secs(30)).await;
            }
        }),
        cx.spawn(async move |this, cx| loop {
            let h = cx.background_executor().spawn(async { probes::heavy() }).await;
            let ok = this.update(cx, |this, cx| {
                if this.probes.heavy != h { this.probes.heavy = h; cx.notify() }
            });
            if ok.is_err() { break }
            cx.background_executor().timer(Duration::from_secs(4)).await;
        }),
        // The clock and the timer's minutes.
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(20)).await;
            if this.update(cx, |_, cx| cx.notify()).is_err() { break }
        }),
    ]
}

impl Paddock {
    /// `alerts`: Paddock's own mode and error, after the counts. In a window `width` rems wide the
    /// right side keeps what fits after the counts, dropping the least important first: weekly
    /// usage, 5-hour usage, heavy builds, the timer, the clock. The counts stay; the error
    /// truncates.
    pub fn status_bar(&self, alerts: impl IntoElement, width: f32, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = probes::now();
        let (counts, all) = self.counts();
        let p = &self.probes;
        let (wday, hour, min) = probes::local(now);
        let w = |text: &str| theme::text_width(text, theme::TEXT_ROW, window);
        let clock = format!("{} {hour:02}:{min:02}", DAYS[wday as usize]);
        let heavy = heavy_chip(&p.heavy, &w);
        let timer = timer_chip(&p.timer, now, &w);
        let active_usage = match self.focused_agent(cx) {
            Some((Agent::Claude, _)) => p.usage.as_ref(),
            Some((Agent::Antigravity, model)) => p.agy_usage.as_ref().and_then(|u| {
                let is_3p = model.as_deref().is_some_and(|m| m.starts_with("claude-") || m.starts_with("gpt-"));
                if is_3p { u.third_party.as_ref().or(u.gemini.as_ref()) } else { u.gemini.as_ref().or(u.third_party.as_ref()) }
            }),
            None => match Agent::preferred() {
                Agent::Claude => p.usage.as_ref().or_else(|| p.agy_usage.as_ref().and_then(|u| u.gemini.as_ref())),
                Agent::Antigravity => p.agy_usage.as_ref().and_then(|u| u.gemini.as_ref()).or(p.usage.as_ref()),
            },
        };
        let usage = active_usage.map(|u| {
            let s_reset = u.session.resets_at.map(|t| { let (_, sh, sm) = probes::local(t); format!("{sh:02}:{sm:02}") }).unwrap_or_default();
            let w_reset = u.week.resets_at.map(|t| { let (wd, _, _) = probes::local(t); DAYS[wd as usize].to_uppercase() }).unwrap_or_default();
            (("5H", u.session.percent, s_reset), ("WK", u.week.percent, w_reset))
        });
        // Each item's width with the gap before it, most important first; the 5-hour meter
        // carries the divider in front of the usage.
        let gap = theme::ICON_GAP.0;
        let divider = px(1.) / window.rem_size() + gap;
        let meter_w = |(label, percent, reset): &(&str, f64, String)| {
            let reset_w = if reset.is_empty() { 0. } else { theme::TIGHT_GAP.0 + w(reset) };
            gap + w(label) + w(&format!("{percent:.0}%")) + reset_w + theme::METER.0 + 2. * theme::TIGHT_GAP.0
        };
        let mut wanted = vec![gap + divider + w(&clock)];
        wanted.extend(timer.as_ref().map(|(_, t)| gap + t));
        wanted.extend(heavy.as_ref().map(|(_, h)| gap + h));
        if let Some((session, week)) = &usage { wanted.extend([divider + meter_w(session), meter_w(week)]) }
        let shown = fit(width - 2. * theme::PANEL_PAD.0 - counts_width(counts, &w), &wanted);
        let mut rank = 1..;
        let mut next = || rank.next().is_some_and(|i| i < shown);
        let timer = timer.filter(|_| next()).map(|(t, _)| t);
        let heavy = heavy.filter(|_| next()).map(|(h, _)| h);
        let (session, week) = match usage { Some((s, wk)) => (next().then_some(s), next().then_some(wk)), None => (None, None) };
        div().h(theme::BAR).flex_none().px(theme::PANEL_PAD).flex().items_center().gap(theme::ICON_GAP).overflow_hidden().bg(theme::sidebar())
            .border_t_1().border_color(theme::divider()).text_size(theme::TEXT_ROW).text_color(theme::secondary())
            .child(div().flex_1().min_w_0().overflow_hidden().flex().items_center().gap(theme::ICON_GAP)
                .children(self.status_counts(counts, all > 0, cx))
                .child(alerts))
            .children(heavy)
            .children(timer)
            .when_some(session, |d, (label, percent, reset)| d.child(theme::separator()).child(meter(label, percent, reset)))
            .when_some(week, |d, (label, percent, reset)| d.child(meter(label, percent, reset)))
            .when(shown > 0, |d| d.child(theme::separator()).child(div().flex_none().text_color(theme::secondary()).child(clock)))
    }
}

/// How many of the items `wanted` (widths, most important first) show in `room`: the most that
/// fit, dropping from the end.
fn fit(room: f32, wanted: &[f32]) -> usize {
    let mut used = 0.;
    wanted.iter().take_while(|w| { used += *w; used <= room }).count()
}

/// The width `status_counts` takes, with `w` measuring a text.
fn counts_width(counts: [usize; 3], w: &dyn Fn(&str) -> f32) -> f32 {
    let shown: Vec<(theme::Status, usize)> = theme::Status::URGENT.into_iter().zip(counts).filter(|(_, n)| *n > 0).collect();
    if shown.is_empty() { return w("No agents") }
    let between = shown.len().saturating_sub(1) as f32 * (2. * theme::ICON_GAP.0 + w("·"));
    between + shown.iter().map(|(status, n)| theme::DOT.0 + theme::TIGHT_GAP.0 + 2. * theme::ICON_GAP.0 + w(&format!("{n} {}", status.label()))).sum::<f32>()
}

impl Paddock {
    /// The sessions in each urgent status, most urgent first and coloured, after herdr's: "1 need
    /// you · 2 working"; "All idle" when none is, "No agents" without sessions. A count opens its
    /// chat, or with several lists them to pick one.
    fn status_counts(&self, counts: [usize; 3], any: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let shown: Vec<(theme::Status, usize)> = theme::Status::URGENT.into_iter().zip(counts).filter(|(_, n)| *n > 0).collect();
        if shown.is_empty() {
            let line = if any { "All idle" } else { "No agents" };
            return vec![div().flex_none().text_color(theme::faint()).child(line).into_any_element()];
        }
        let mut out = vec![];
        for (i, (status, n)) in shown.into_iter().enumerate() {
            if i > 0 { out.push(div().flex_none().text_color(theme::faint()).child("·").into_any_element()) }
            let chats: Vec<Chat> = self.in_status(status).map(|s| Chat {
                id: s.id.clone(), bot: s.bot.clone(), status,
                title: if s.title.is_empty() { "New chat".into() } else { s.title.clone() },
                ago: store::ago(&store::transcript_path(&s.id)),
            }).collect();
            let button = Button::new(("count", i)).ghost().xsmall().h(theme::CHIP).px(theme::ICON_GAP).text_size(theme::TEXT_ROW)
                .text_color(if i == 0 { status.colour() } else { theme::secondary() })
                .child(status.dot())
                .child(div().text_size(theme::TEXT_ROW).child(format!("{n} {}", status.label())));
            let weak = cx.entity().downgrade();
            out.push(match <[Chat; 1]>::try_from(chats) {
                Ok([chat]) => button.on_click(move |_, window, cx| { weak.update(cx, |this, cx| this.open_chat(&chat, window, cx)).ok(); })
                    .into_any_element(),
                Err(chats) => Popover::new(("count-popover", i)).trigger(button)
                    .content(move |_, _, cx| chat_list(&chats, &weak, cx)).into_any_element(),
            });
        }
        out
    }

    /// A chat as the sidebar opens it: a bot's through its tile's path.
    fn open_chat(&mut self, chat: &Chat, window: &mut Window, cx: &mut Context<Self>) {
        match &chat.bot {
            Some(name) => self.open_bot(name, window, cx),
            None => self.select(&chat.id, window, cx),
        }
    }
}

/// A chat behind a status count.
#[derive(Clone)]
struct Chat {
    id: String,
    bot: Option<String>,
    status: theme::Status,
    title: String,
    ago: Option<String>,
}

/// A count's chats as sidebar rows: dot, title and age; a click opens one.
fn chat_list(chats: &[Chat], app: &WeakEntity<Paddock>, cx: &mut Context<PopoverState>) -> impl IntoElement + use<> {
    div().w(theme::POPOVER).flex().flex_col().gap(theme::ROW_GAP).text_sm().children(chats.iter().enumerate().map(|(i, chat)| {
        let (app, chat) = (app.clone(), chat.clone());
        div().id(("count-chat", i)).h(theme::ROW).px(theme::ROW_PAD_X).rounded(theme::RADIUS).flex().items_center().gap(theme::ICON_GAP)
            .cursor_pointer().hover(|s| s.bg(theme::selected()))
            .child(chat.status.dot())
            .child(div().flex_1().min_w_0().truncate().text_color(theme::text()).child(chat.title.clone()))
            .when_some(chat.ago.clone(), |d, a| d.child(div().flex_none().text_xs().text_color(theme::faint()).child(a)))
            .on_click(cx.listener(move |popover, _, window, cx| {
                popover.dismiss(window, cx);
                app.update(cx, |this, cx| this.open_chat(&chat, window, cx)).ok();
            }))
    }))
}

/// The heavy builds chip and its width, with `w` measuring a text.
fn heavy_chip(h: &Heavy, w: &dyn Fn(&str) -> f32) -> Option<(impl IntoElement + use<>, f32)> {
    if h.builds.is_empty() && h.waiting == 0 { return None }
    let total: u64 = h.builds.iter().map(|b| b.1).sum();
    let full = h.builds.len() >= h.slots;
    let lines = probes::heavy_lines(h);
    let texts = ["⚒".to_string(), format!("{}/{}", h.builds.len(), h.slots)].into_iter()
        .chain((!h.builds.is_empty()).then(|| probes::gb(total)))
        .chain((h.waiting > 0).then(|| format!("+{}", h.waiting)));
    let width = texts.map(|t| w(&t) + theme::TIGHT_GAP.0).sum::<f32>() - theme::TIGHT_GAP.0 + 2. * theme::ICON_GAP.0;
    let chip = div().id("heavy-chip").flex_none().h(theme::CHIP).px(theme::ICON_GAP).flex().items_center().gap(theme::TIGHT_GAP).rounded(theme::RADIUS_SM)
        .child(div().text_color(if full { theme::error() } else { theme::warning() }).child("⚒"))
        .child(div().text_color(theme::text()).child(format!("{}/{}", h.builds.len(), h.slots)))
        .when(!h.builds.is_empty(), |d| d.child(div().text_color(theme::faint()).child(probes::gb(total))))
        .when(h.waiting > 0, |d| d.child(div().text_color(theme::warning()).child(format!("+{}", h.waiting))))
        .tooltip(move |window, cx| {
            let lines = lines.clone();
            Tooltip::element(move |_, _| div().flex().flex_col().children(lines.iter().cloned())).build(window, cx)
        });
    Some((chip, width))
}

/// The MetroGnome timer chip and its width, with `w` measuring a text.
fn timer_chip(timer: &Option<Option<Timer>>, now: i64, w: &dyn Fn(&str) -> f32) -> Option<(AnyElement, f32)> {
    let timer = timer.as_ref()?;
    let pad = 2. * theme::ICON_GAP.0;
    let chip = Button::new("timer-chip").ghost().xsmall().h(theme::CHIP).px(theme::ICON_GAP)
        .text_size(theme::TEXT_ROW).text_color(theme::secondary());
    Some(match timer {
        None => (div().child(chip.child(div().text_color(theme::error()).child("No timer"))).into_any_element(), pad + w("No timer")),
        Some(t) => {
            let width = pad + w(&t.label) + theme::TIGHT_GAP.0 + w(&probes::hm(now - t.since));
            let trigger = chip.child(div().min_w_0().truncate().text_color(theme::text()).child(t.label.clone()))
                .child(div().flex_none().child(probes::hm(now - t.since)));
            let t = t.clone();
            (Popover::new("timer-popover").trigger(trigger).content(move |_, _, _| timer_details(&t)).into_any_element(), width)
        }
    })
}

fn timer_details(t: &Timer) -> impl IntoElement + use<> {
    let link = |id: &'static str, text: &'static str, url: String| div().id(id).cursor_pointer().text_color(theme::primary())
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
        .child(div().text_color(theme::secondary()).child(probes::hm(probes::now() - t.since)))
        .when(probes::is_issue_key(&t.label), |d| d.child(link("open-linear", "Open in Linear ↗", format!("https://linear.app/basalte/issue/{}", t.label))))
        .child(link("open-metrognome", "Open MetroGnome ↗", "https://metrognome.basalte.zone".into()))
}

fn meter(label: &'static str, percent: f64, reset: String) -> impl IntoElement {
    let used = (percent / 100.0).clamp(0.0, 1.0) as f32;
    let color = if used >= 0.9 { theme::error() } else if used >= 0.75 { theme::warning() } else { theme::secondary() };
    div().flex_none().flex().items_center().gap(theme::TIGHT_GAP).text_color(theme::faint())
        .child(label)
        .child(theme::meter(used, color))
        .child(div().text_color(theme::secondary()).child(format!("{percent:.0}%")))
        .when(!reset.is_empty(), |d| d.child(reset))
}

#[cfg(test)]
mod tests {
    use super::fit;

    #[test]
    fn keeps_the_most_important_items_that_fit() {
        assert_eq!(fit(10., &[4., 3., 2.]), 3);
        assert_eq!(fit(8., &[4., 3., 2.]), 2);
        assert_eq!(fit(3., &[4., 1.]), 0);
    }
}
