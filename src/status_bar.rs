//! The 28px status bar: how many sessions need the owner, are done or work on the left; heavy builds, the MetroGnome timer
//! and Claude plan usage on the right, with the date and time.

use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::Sizable;
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::app::Paddock;
use crate::probes::{self, Heavy, Timer, Usage};
use crate::theme;

const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

#[derive(Default)]
pub struct Probes {
    usage: Option<Usage>,
    /// None: not known yet; Some(None): no timer running.
    timer: Option<Option<Timer>>,
    heavy: Heavy,
}

/// Starts the polls: usage every 3 minutes (longer when rate-limited), the timer every 30 s,
/// heavy builds every 4 s.
pub fn start(cx: &mut Context<Paddock>) -> Vec<Task<()>> {
    vec![
        cx.spawn(async move |this, cx| loop {
            let r = cx.background_executor().spawn(async { probes::usage() }).await;
            let wait = match &r { Err(secs) if *secs > 180 => *secs, _ => 180 };
            if this.update(cx, |this, cx| { if let Ok(u) = r { this.probes.usage = Some(u) } cx.notify() }).is_err() { break }
            cx.background_executor().timer(Duration::from_secs(wait)).await;
        }),
        cx.spawn(async move |this, cx| {
            // The title of the last issue key seen, looked up once per key.
            let mut titles: Option<(String, Option<String>)> = None;
            loop {
            let mut r = cx.background_executor().spawn(async { probes::timer() }).await;
            if let Ok(Some(t)) = &mut r && probes::is_issue_key(&t.label) {
                if titles.as_ref().is_none_or(|(k, _)| *k != t.label) {
                    let key = t.label.clone();
                    let title = cx.background_executor().spawn({ let key = key.clone(); async move { probes::issue_title(&key) } }).await;
                    titles = Some((key, title));
                }
                t.title = titles.as_ref().and_then(|(_, title)| title.clone());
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
    /// `alerts`: Paddock's own mode and error, after the counts.
    pub fn status_bar(&self, alerts: impl IntoElement) -> impl IntoElement {
        let now = probes::now();
        let (counts, all) = self.counts();
        let sep = || div().flex_none().w(px(1.)).h(theme::ICON_SM).bg(theme::divider());
        let p = &self.probes;
        let (wday, hour, min) = probes::local(now);
        div().h(theme::BAR).flex_none().px(theme::PANEL_PAD).flex().items_center().gap(theme::ICON_GAP).overflow_hidden().bg(theme::sidebar())
            .border_t_1().border_color(theme::divider()).text_size(theme::TEXT_ROW).text_color(theme::secondary())
            .child(div().flex_1().min_w_0().flex().items_center().gap(theme::ICON_GAP)
                .children(status_counts(counts, all > 0))
                .child(alerts))
            .when_some(heavy_chip(&p.heavy), |d, c| d.child(c))
            .when_some(timer_chip(&p.timer, now), |d, c| d.child(c))
            .when_some(p.usage.as_ref(), |d, u| {
                let (_, sh, sm) = probes::local(u.session.resets_at);
                let (wd, _, _) = probes::local(u.week.resets_at);
                d.child(sep())
                    .child(meter("5H", u.session.percent, format!("{sh:02}:{sm:02}")))
                    .child(meter("WK", u.week.percent, DAYS[wd as usize].to_uppercase()))
            })
            .child(sep())
            .child(div().flex_none().text_color(theme::secondary())
                .child(format!("{} {hour:02}:{min:02}", DAYS[wday as usize])))
    }
}

/// The sessions in each urgent status, most urgent first and coloured, after herdr's: "1 need you ·
/// 2 working"; "All idle" when none is, "No agents" without sessions.
fn status_counts(counts: [usize; 3], any: bool) -> Vec<AnyElement> {
    let shown: Vec<(theme::Status, usize)> = theme::Status::URGENT.into_iter().zip(counts).filter(|(_, n)| *n > 0).collect();
    if shown.is_empty() {
        let line = if any { "All idle" } else { "No agents" };
        return vec![div().flex_none().text_color(theme::faint()).child(line).into_any_element()];
    }
    let mut out = vec![];
    for (i, (status, n)) in shown.into_iter().enumerate() {
        if i > 0 { out.push(div().flex_none().text_color(theme::faint()).child("·").into_any_element()) }
        out.push(div().flex_none().flex().items_center().gap(theme::TIGHT_GAP)
            .text_color(if i == 0 { status.colour() } else { theme::secondary() })
            .child(status.dot())
            .child(format!("{n} {}", status.label()))
            .into_any_element());
    }
    out
}

fn heavy_chip(h: &Heavy) -> Option<impl IntoElement + use<>> {
    if h.builds.is_empty() && h.waiting == 0 { return None }
    let total: u64 = h.builds.iter().map(|b| b.1).sum();
    let full = h.builds.len() >= h.slots;
    let lines = probes::heavy_lines(h);
    Some(div().id("heavy-chip").flex_none().h(theme::CHIP).px(theme::ICON_GAP).flex().items_center().gap(theme::TIGHT_GAP).rounded(theme::RADIUS_SM)
        .child(div().text_color(if full { theme::error() } else { theme::warning() }).child("⚒"))
        .child(div().text_color(theme::text()).child(format!("{}/{}", h.builds.len(), h.slots)))
        .when(!h.builds.is_empty(), |d| d.child(div().text_color(theme::faint()).child(probes::gb(total))))
        .when(h.waiting > 0, |d| d.child(div().text_color(theme::warning()).child(format!("+{}", h.waiting))))
        .tooltip(move |window, cx| {
            let lines = lines.clone();
            Tooltip::element(move |_, _| div().flex().flex_col().children(lines.iter().cloned())).build(window, cx)
        }))
}

fn timer_chip(timer: &Option<Option<Timer>>, now: i64) -> Option<impl IntoElement + use<>> {
    let timer = timer.as_ref()?;
    let chip = Button::new("timer-chip").ghost().xsmall().h(theme::CHIP).px(theme::ICON_GAP)
        .text_size(theme::TEXT_ROW).text_color(theme::secondary());
    Some(match timer {
        None => div().child(chip.child(div().text_color(theme::error()).child("No timer"))).into_any_element(),
        Some(t) => {
            let trigger = chip.child(div().min_w_0().truncate().text_color(theme::text()).child(t.label.clone()))
                .child(div().flex_none().child(probes::hm(now - t.since)));
            let t = t.clone();
            Popover::new("timer-popover").trigger(trigger).content(move |_, _, _| timer_details(&t)).into_any_element()
        }
    })
}

fn timer_details(t: &Timer) -> impl IntoElement + use<> {
    let link = |id: &'static str, text: &'static str, url: String| div().id(id).cursor_pointer().text_color(theme::primary())
        .on_click(move |_, _, cx| cx.open_url(&url)).child(text);
    div().w(theme::POPOVER).flex().flex_col().gap(theme::TIGHT_GAP).text_size(theme::TEXT_ROW)
        .child(div().text_color(theme::text()).child(t.title.clone().unwrap_or_else(|| t.label.clone())))
        .child(div().text_color(theme::faint()).child(format!("{} · {}", t.label, probes::hm(probes::now() - t.since))))
        .when(probes::is_issue_key(&t.label), |d| d.child(link("open-linear", "Open in Linear ↗", format!("https://linear.app/basalte/issue/{}", t.label))))
        .child(link("open-metrognome", "Open MetroGnome ↗", "https://metrognome.basalte.zone".into()))
}

fn meter(label: &'static str, percent: f64, reset: String) -> impl IntoElement {
    let used = (percent / 100.0).clamp(0.0, 1.0) as f32;
    let color = if used >= 0.9 { theme::error() } else if used >= 0.75 { theme::warning() } else { theme::secondary() };
    div().flex_none().flex().items_center().gap(theme::TIGHT_GAP).text_color(theme::faint())
        .child(label)
        .child(div().w(theme::METER).h(theme::METER_H).rounded_full().bg(theme::selected()).flex()
            .child(div().h_full().rounded_full().bg(color).w(relative(used))))
        .child(div().text_color(theme::secondary()).child(format!("{percent:.0}%")))
        .child(reset)
}
