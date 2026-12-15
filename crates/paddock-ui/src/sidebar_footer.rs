//! The sidebar's footer: a status strip (urgent sessions, heavy builds, the MetroGnome timer), a
//! meter grid (Claude plan usage and the server machine's resources) and, below it in
//! `app::sidebar`, the icon row. Probe data arrives from `paddock serve`. Every row keeps its
//! height whatever the data, and each part opens its details in a popover on click.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::component::{Icon, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use paddock_protocol::model::{Heavy, Limit, Power, Resources, Status, Timer, Usage};
use paddock_protocol::time;

use crate::app::Paddock;
use crate::{platform, theme};

const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const BAR_H: Pixels = px(4.);
const MINI_BAR_H: Pixels = px(3.);
/// A clickable part's own inset; the rows' padding is that much short of `ROW_PAD_X`, so every
/// row's text starts at the same edge.
const INSET: Rems = theme::TIGHT_GAP;
/// The footer rows' horizontal padding. See `INSET`.
pub(crate) const EDGE: Rems = Rems(theme::ROW_PAD_X.0 - INSET.0);
/// The gap between the strip's and the grid's two columns, between their clickable parts.
const COLUMN_GAP: Rems = theme::TIGHT_GAP;
/// The gap between the grid's columns inside its one clickable part: `COLUMN_GAP` plus both
/// parts' insets, so its columns line up with the strip's.
const GRID_GAP: Rems = Rems(COLUMN_GAP.0 + 2. * INSET.0);
const CELL_LABEL: Rems = Rems(32. / theme::REM);
const CELL_LABEL_MAX: Rems = Rems(64. / theme::REM);
const CELL_VALUE: Rems = Rems(36. / theme::REM);
/// Usage and RAM from this share used, and a disk below this share free, warn.
const WARN_SHARE: f64 = 0.9;
const LOW_DISK: f64 = 0.1;
const HOT_CPU: f64 = 90.;

/// Starts the 20 s UI tick that refreshes the local clock and timer elapsed minutes.
pub fn start_clock(cx: &mut Context<Paddock>) -> Task<()> {
    cx.spawn(async move |this, cx| loop {
        cx.background_executor().timer(Duration::from_secs(20)).await;
        if this.update(cx, |_, cx| cx.notify()).is_err() { break }
    })
}

/// The clock between the footer's icons: `Tue 16:10`.
pub fn clock() -> String {
    let (wday, hour, min) = platform::local(platform::now_secs());
    format!("{} {hour:02}:{min:02}", DAYS[wday.clamp(0, 6) as usize])
}

impl Paddock {
    /// Highest-priority urgent status across chats/bots/terminals, for the mobile sidebar indicator dot.
    pub(crate) fn urgent_status(&self) -> Option<Status> {
        let (counts, _) = self.counts();
        Status::URGENT.into_iter().zip(counts).find(|(_, n)| *n > 0).map(|(s, _)| s)
    }

    /// The footer's status strip, a divider and the meter grid.
    pub fn sidebar_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let touch = platform::is_touch(cx);
        let p = &self.probes;
        let now = platform::now_secs();
        let cell_h = if touch { theme::LINE } else { theme::META_LINE };
        div().flex().flex_col().gap(theme::ROW_GAP).text_size(theme::TEXT_NOTE).text_color(theme::secondary())
            .child(div().h(if touch { theme::TOUCH_SM } else { theme::CHIP }).px(EDGE).flex().items_center().gap(COLUMN_GAP).whitespace_nowrap()
                .child(div().flex_1().min_w_0().overflow_hidden().flex().child(self.sessions_slot(touch, cx)))
                // No `min_w_0`: the right half keeps room for both slots and takes it from the sessions.
                .child(div().flex_1().flex().items_center().justify_between().gap(theme::ICON_GAP)
                    .child(builds_slot(&p.heavy, touch))
                    .child(timer_slot(&p.timer, now, touch))))
            .child(div().h(px(1.)).mx(theme::ROW_PAD_X).my(theme::TIGHT_GAP).bg(theme::divider()))
            .child(div().px(EDGE).flex().flex_col()
                .child(usage_meters(p.usage.as_ref(), cell_h))
                .child(resource_meters(&p.resources, cell_h)))
    }

    /// The urgent sessions as their status dots and counts, or a dim "No agents"; opens the list
    /// of those chats.
    fn sessions_slot(&self, touch: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let now_ms = platform::now_ms();
        let (counts, _) = self.counts();
        let shown: Vec<(Status, usize)> = Status::URGENT.into_iter().zip(counts).filter(|(_, n)| *n > 0).collect();
        let chats: Vec<Chat> = shown.iter().flat_map(|(status, _)| self.in_status(*status).map(move |sv| (*status, sv))).map(|(status, sv)| Chat {
            id: sv.session.id.clone(),
            bot: sv.session.bot.clone(),
            status,
            title: if sv.session.title.is_empty() { "New chat".into() } else { sv.session.title.clone() },
            ago: time::ago_ms(sv.activity_ms, now_ms),
        }).collect();
        let content = match shown.as_slice() {
            [] => row().child(div().flex_none().size(theme::DOT).rounded_full().border_1().border_color(dim()))
                .child(div().text_color(dim()).child("No agents")),
            [(status, n)] => row().child(theme::status_dot(*status)).child(div().truncate().child(format!("{n} {}", status.label()))),
            // Wrapping onto a clipped second line drops the counts that do not fit, never half of one.
            _ => row().min_w_0().h(theme::META_LINE).flex_wrap().items_start().overflow_hidden().gap(theme::PANEL_PAD).children(shown.iter().map(|(status, n)| row().h(theme::META_LINE).gap(theme::META_GAP)
                .child(theme::status_dot(*status)).child(n.to_string()))),
        };
        let button = slot("sessions-slot", touch, content).min_w_0();
        let weak = cx.entity().downgrade();
        popover("sessions-popover", Anchor::BottomLeft, button, move |_, cx| chat_list(&chats, &weak, touch, cx).into_any_element())
            .trigger_style(StyleRefinement::default().min_w_0())
    }

    fn open_chat(&mut self, chat: &Chat, window: &mut Window, cx: &mut Context<Self>) {
        match &chat.bot {
            Some(name) => self.open_bot(name, window, cx),
            None => self.select(&chat.id, window, cx),
        }
    }
}

/// The colour of a part with nothing to show.
fn dim() -> Hsla {
    theme::faint().opacity(0.6)
}

/// A clickable part of the status strip holding `content`.
fn slot(id: &'static str, touch: bool, content: Div) -> Button {
    Button::new(id).ghost().xsmall().h(if touch { theme::TOUCH_SM } else { theme::CHIP }).px(INSET)
        .text_size(theme::TEXT_NOTE).text_color(theme::secondary()).child(content)
}

/// A slot's content: an icon or dot, then its text.
fn row() -> Div {
    div().flex().items_center().gap(theme::ICON_GAP).whitespace_nowrap()
}

/// A clickable part and its popover: click toggles it, a click outside or Esc closes it, and
/// the part shows selected while it is open.
fn popover(
    id: &'static str,
    anchor: Anchor,
    trigger: Button,
    content: impl Fn(&mut Window, &mut Context<PopoverState>) -> AnyElement + 'static,
) -> Popover {
    Popover::new(id).anchor(anchor).trigger(trigger).content(move |_, window, cx| content(window, cx))
}

/// A thin bar filling its slot: `frac` of it in `colour` on the theme's track.
fn bar(frac: f64, colour: Hsla, h: Pixels) -> Div {
    div().h(h).rounded_full().bg(theme::selected()).flex()
        .child(div().h_full().rounded_full().bg(colour).w(relative(frac.clamp(0., 1.) as f32)))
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
    let row_h = if touch { theme::TOUCH } else { theme::ROW };
    div().w(theme::POPOVER).flex().flex_col().gap(theme::ROW_GAP).text_sm()
        .when(chats.is_empty(), |d| d.child(div().h(row_h).px(theme::ROW_PAD_X).flex().items_center().text_color(theme::faint()).child("No agents running")))
        .children(chats.iter().enumerate().map(|(i, chat)| {
            let (app, chat) = (app.clone(), chat.clone());
            div().id(("count-chat", i)).h(row_h).px(theme::ROW_PAD_X).rounded(theme::RADIUS).flex().items_center().gap(theme::ICON_GAP)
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

/// Running builds of their slots, `+N` waiting; opens the list of builds.
fn builds_slot(h: &Heavy, touch: bool) -> impl IntoElement + use<> {
    let idle = h.builds.is_empty() && h.waiting == 0;
    let button = slot("builds-slot", touch, row()
        .child(Icon::new(IconName::Hammer).size(theme::ICON_SM).text_color(if idle { dim() } else { theme::faint() }))
        .child(div().flex().gap(theme::TIGHT_GAP).text_color(if idle { dim() } else { theme::secondary() })
            .child(format!("{}/{}", h.builds.len(), h.slots))
            .when(h.waiting > 0, |d| d.child(div().text_color(theme::faint()).child(format!("+{}", h.waiting))))));
    let (lines, slots) = (h.lines(), h.slots);
    popover("builds-popover", Anchor::BottomLeft, button, move |_, _| {
        div().w(theme::POPOVER).flex().flex_col().gap(theme::TIGHT_GAP).text_size(theme::TEXT_NOTE).text_color(theme::secondary())
            .when(lines.is_empty(), |d| d.child(div().text_color(theme::faint()).child(format!("No heavy builds · {slots} slots"))))
            .children(lines.iter().map(|l| div().truncate().child(l.clone())))
            .into_any_element()
    })
}

/// The timer's elapsed time, or a dim `–:––` while none runs or the tracker is not known yet;
/// opens the timer's details.
fn timer_slot(timer: &Option<Option<Timer>>, now: i64, touch: bool) -> impl IntoElement + use<> {
    let running = timer.clone().flatten();
    let button = slot("timer-slot", touch, row()
        .child(Icon::new(IconName::Timer).size(theme::ICON_SM).text_color(if running.is_some() { theme::faint() } else { dim() }))
        .child(match &running {
            Some(t) => div().child(time::hm(now - t.since)),
            None => div().text_color(dim()).child("–:––"),
        }));
    popover("timer-popover", Anchor::BottomRight, button, move |_, _| timer_details(running.as_ref(), touch).into_any_element())
}

fn timer_details(t: Option<&Timer>, touch: bool) -> impl IntoElement + use<> {
    let link = |id: &'static str, text: &'static str, url: String| div().id(id).cursor_pointer().text_color(theme::primary())
        .when(touch, |d| d.h(theme::TOUCH_SM).flex().items_center())
        .on_click(move |_, _, cx| cx.open_url(&url)).child(text);
    let issue = t.and_then(|t| t.issue.as_ref());
    let heading = match (t, issue) {
        (Some(t), Some(i)) => format!("{} {}", t.label, i.title),
        (Some(t), None) => t.label.clone(),
        (None, _) => "No timer running".into(),
    };
    let linear = t.map(|t| t.label.clone()).filter(|l| time::is_issue_key(l));
    div().w(theme::POPOVER).flex().flex_col().gap(theme::TIGHT_GAP).text_size(theme::TEXT_ROW)
        .child(div().truncate().font_weight(FontWeight::SEMIBOLD).text_color(theme::text()).child(heading))
        .when_some(issue.and_then(|i| i.project.clone()), |d, p| d.child(div().truncate().text_color(theme::faint()).child(p)))
        .when(issue.is_some_and(|i| !i.labels.is_empty()), |d| d.child(div().flex().flex_wrap().gap(theme::TIGHT_GAP)
            .children(issue.iter().flat_map(|i| &i.labels).map(|l| {
                let colour = l.colour.map_or_else(theme::secondary, theme::c);
                div().px(theme::ICON_GAP).rounded_full().text_size(theme::TEXT_TINY).text_color(colour).bg(colour.opacity(0.15)).child(l.name.clone())
            }))))
        .when_some(t, |d, t| d.child(div().text_color(theme::secondary()).child(time::hm(platform::now_secs() - t.since))))
        .when_some(linear, |d, key| d.child(link("open-linear", "Open in Linear ↗", format!("https://linear.app/basalte/issue/{key}"))))
        .child(link("open-metrognome", "Open MetroGnome ↗", "https://metrognome.basalte.zone".into()))
}

/// A grid cell's reading: share used, short value and the warning colour it shows in.
type Reading = (f64, String, Option<Hsla>);

/// One grid cell: a short label and its reading. Without a reading it shows a dim `—` and an
/// empty bar, so the grid keeps its shape.
fn cell(label: String, reading: Option<Reading>) -> Div {
    let value_colour = reading.as_ref().map_or_else(dim, |(_, _, alert)| alert.unwrap_or_else(theme::secondary));
    let (frac, value, alert) = reading.unwrap_or((0., "—".into(), None));
    div().flex_1().min_w_0().flex().items_center().whitespace_nowrap()
        .child(div().flex_none().min_w(CELL_LABEL).max_w(CELL_LABEL_MAX).mr(theme::META_GAP).truncate().text_color(theme::faint()).child(label))
        .child(bar(frac, alert.unwrap_or_else(theme::faint), MINI_BAR_H).flex_1().min_w_0().mr(theme::TIGHT_GAP))
        .child(div().flex_none().w(CELL_VALUE).flex().justify_end().text_color(value_colour).child(value))
}

/// One clickable part of the grid holding rows of two cells each.
fn meters(id: &'static str, rows: Vec<[Div; 2]>, cell_h: Rems) -> Button {
    let n = rows.len() as f32;
    Button::new(id).ghost().w_full().h(Rems(cell_h.0 * n)).px(INSET).text_size(theme::TEXT_TINY).text_color(theme::secondary())
        .child(div().w_full().flex().flex_col().font_weight(FontWeight::MEDIUM)
            .children(rows.into_iter().map(|[a, b]| div().h(cell_h).flex().items_center().gap(GRID_GAP).child(a).child(b))))
}

/// A usage limit's share and its warning colour from `WARN_SHARE`.
fn limit_reading(l: &Limit) -> Reading {
    let frac = l.percent / 100.;
    (frac, format!("{:.0}%", l.percent), (frac >= WARN_SHARE).then(theme::warning))
}

/// The 5-hour and weekly usage; opens their percent and reset times.
fn usage_meters(u: Option<&Usage>, cell_h: Rems) -> impl IntoElement + use<> {
    let button = meters("usage-meters", vec![[
        cell("5h".into(), u.map(|u| limit_reading(&u.session))),
        cell("wk".into(), u.map(|u| limit_reading(&u.week))),
    ]], cell_h);
    let rows: Vec<Metric> = u.map(|u| {
        let hm = |t: i64| { let (_, h, m) = platform::local(t); format!("{h:02}:{m:02}") };
        let day = |t: i64| format!("{} {}", DAYS[platform::local(t).0.clamp(0, 6) as usize], hm(t));
        let metric = |label: &str, l: &Limit, reset: Option<String>| {
            let (frac, text, alert) = limit_reading(l);
            Metric { label: label.into(), frac, text, tag: reset.map(|r| (format!("resets {r}"), theme::faint())), alert }
        };
        vec![metric("5h", &u.session, u.session.resets_at.map(hm)), metric("Week", &u.week, u.week.resets_at.map(day))]
    }).unwrap_or_default();
    popover("usage-popover", Anchor::BottomLeft, button, move |window, _| card(&rows, "No usage reading", window).into_any_element())
}

/// CPU, power, RAM and the fullest disk; opens the full resource card.
fn resource_meters(r: &Resources, cell_h: Rems) -> impl IntoElement + use<> {
    let fullest = r.disks.iter().max_by(|a, b| share(a.used, a.total).total_cmp(&share(b.used, b.total)));
    let cpu = r.cpu.map(|c| cpu_metric(c, r.temp)).map(|m| (m.frac, m.text, m.alert));
    let power = r.power.as_ref().map(|p| { let m = power_metric("Power", p); (m.frac, format!("{:.0}W", p.watts), m.alert) });
    let ram = r.ram.map(|(u, t)| { let m = ram_metric("RAM", u, t); (m.frac, format!("{:.0}%", m.frac * 100.), m.alert) });
    let disk = fullest.map(|d| { let m = disk_metric(d.mount.clone(), d.used, d.total); (m.frac, short_size(d.total - d.used), m.alert) });
    let button = meters("resource-meters", vec![
        [cell("CPU".into(), cpu), cell("PWR".into(), power)],
        [cell("RAM".into(), ram), cell(fullest.map_or_else(|| "Disk".into(), |d| d.mount.clone()), disk)],
    ], cell_h);
    let rows = metrics(r);
    popover("resources-popover", Anchor::BottomLeft, button, move |window, _| card(&rows, "No resource readings", window).into_any_element())
}

/// One row of a card: its label, share used, value, an optional tag, and the warning colour of
/// its bar and value.
#[derive(Clone)]
struct Metric {
    label: String,
    frac: f64,
    text: String,
    tag: Option<(String, Hsla)>,
    alert: Option<Hsla>,
}

impl Metric {
    fn new(label: impl Into<String>, frac: f64, text: String) -> Metric {
        Metric { label: label.into(), frac, text, tag: None, alert: None }
    }
}

/// A power draw, red with the limits' names while power capped; any other throttle is a plain tag.
fn power_metric(label: &str, p: &Power) -> Metric {
    let mut m = Metric::new(label, p.frac, format!("{:.1} W", p.watts));
    let power: Vec<&str> = p.capped.iter().map(String::as_str).filter(|r| r.starts_with("PL") || r.starts_with("power")).collect();
    if !power.is_empty() {
        m.tag = Some((power.join(" "), theme::error()));
        m.alert = Some(theme::error());
    } else if let Some(first) = p.capped.first() {
        m.tag = Some((first.clone(), theme::faint()));
    }
    m
}

fn cpu_metric(cpu: f64, temp: Option<f64>) -> Metric {
    let hot = temp.is_some_and(|t| t >= HOT_CPU);
    let mut m = Metric::new("CPU", cpu, format!("{:.0}%", cpu * 100.));
    m.tag = temp.map(|t| (format!("{t:.0}°C"), if hot { theme::error() } else { theme::faint() }));
    m.alert = hot.then(theme::error);
    m
}

fn ram_metric(label: &str, used: u64, total: u64) -> Metric {
    let mut m = Metric::new(label, share(used, total), pair(used, total));
    m.alert = (m.frac >= WARN_SHARE).then(theme::warning);
    m
}

fn disk_metric(mount: String, used: u64, total: u64) -> Metric {
    let mut m = Metric::new(mount, share(used, total), format!("{} free", size(total - used)));
    m.alert = (1. - m.frac < LOW_DISK).then(theme::error);
    m
}

fn share(used: u64, total: u64) -> f64 {
    used as f64 / total.max(1) as f64
}

/// The full card's rows: CPU, Power, GPU (while awake), RAM, Swap, then each local disk. Readings
/// a machine lacks (temperature, power and GPU on macOS) are left out.
fn metrics(r: &Resources) -> Vec<Metric> {
    r.cpu.map(|c| cpu_metric(c, r.temp)).into_iter()
        .chain(r.power.as_ref().map(|p| power_metric("Power", p)))
        .chain(r.gpu.as_ref().map(|p| power_metric("GPU", p)))
        .chain(r.ram.map(|(u, t)| ram_metric("RAM", u, t)))
        .chain(r.swap.map(|(u, t)| Metric::new("Swap", share(u, t), pair(u, t))))
        .chain(r.disks.iter().map(|d| disk_metric(d.mount.clone(), d.used, d.total)))
        .collect()
}

/// A card: label, bar, then the value and its tag right-aligned in a column as wide as the
/// widest row's; `empty` when there are no rows.
fn card(rows: &[Metric], empty: &'static str, window: &Window) -> impl IntoElement + use<> {
    let tw = |s: &str| theme::text_width(s, theme::TEXT_NOTE, window);
    let gap = theme::ICON_GAP.0;
    let value_w = rows.iter().map(|m| tw(&m.text) + m.tag.as_ref().map_or(0., |(t, _)| gap + tw(t))).fold(0., f32::max);
    let label_w = rows.iter().map(|m| tw(&m.label)).fold(0., f32::max);
    let body = div().flex().flex_col().gap(px(3.)).text_size(theme::TEXT_NOTE).font_weight(FontWeight::MEDIUM).text_color(theme::secondary());
    if rows.is_empty() { return body.w(theme::POPOVER).child(div().text_color(theme::faint()).child(empty)) }
    body.w(rems(label_w + value_w + 2. * gap + 6.))
        .children(rows.iter().map(|m| div().flex().items_center().gap(theme::ICON_GAP).whitespace_nowrap()
            .child(div().flex_none().w(rems(label_w)).text_color(theme::faint()).child(m.label.clone()))
            .child(bar(m.frac, m.alert.unwrap_or_else(theme::faint), BAR_H).flex_1())
            .child(div().flex_none().w(rems(value_w)).flex().justify_end().gap(theme::ICON_GAP)
                .child(div().text_color(m.alert.unwrap_or_else(theme::secondary)).child(m.text.clone()))
                .when_some(m.tag.clone(), |d, (t, c)| d.child(div().text_color(c).child(t))))))
}

/// Bytes in decimal units, one decimal under 100: `412 GB`, `12.1 GB`.
fn size(bytes: u64) -> String {
    let (v, unit) = scaled(bytes);
    format!("{} {unit}", number(v, 100.))
}

/// Used and total bytes in the total's unit: `14.2 / 33.3 GB`.
fn pair(used: u64, total: u64) -> String {
    let (t, unit) = scaled(total);
    format!("{} / {} {unit}", number(t * share(used, total), 100.), number(t, 100.))
}

/// Bytes as a grid value, one decimal under 10: `12G`, `1.2T`.
fn short_size(bytes: u64) -> String {
    let (v, unit) = scaled(bytes);
    format!("{}{}", number(v, 10.), &unit[..1])
}

fn number(v: f64, whole_from: f64) -> String {
    if v >= whole_from { format!("{v:.0}") } else { format!("{v:.1}") }
}

fn scaled(bytes: u64) -> (f64, &'static str) {
    let mut v = bytes as f64;
    for unit in ["B", "KB", "MB", "GB"] {
        if v < 1000. { return (v, unit) }
        v /= 1000.;
    }
    (v, "TB")
}

#[cfg(test)]
mod tests {
    use super::{pair, short_size, size};

    #[test]
    fn formats_sizes() {
        assert_eq!(size(12_100_000_000), "12.1 GB");
        assert_eq!(size(412_000_000_000), "412 GB");
        assert_eq!(pair(14_200_000_000, 33_300_000_000), "14.2 / 33.3 GB");
        assert_eq!(short_size(12_100_000_000), "12G");
        assert_eq!(short_size(1_200_000_000_000), "1.2T");
    }
}
