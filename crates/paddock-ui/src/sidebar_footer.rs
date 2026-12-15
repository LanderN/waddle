//! The sidebar's footer: Claude plan usage, urgent session counts, heavy builds, the MetroGnome
//! timer and the server machine's resources. Probe data arrives from `paddock serve`.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::hover_card::HoverCard;
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::component::tooltip::Tooltip;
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

    /// The footer's rows above its icon row; a row with nothing to show is left out.
    pub fn sidebar_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let touch = platform::is_touch(cx);
        let p = &self.probes;
        let counts = self.status_counts(touch, cx);
        div().flex().flex_col().gap(theme::ROW_GAP).text_size(theme::TEXT_NOTE).text_color(theme::secondary())
            .children(p.usage.as_ref().map(usage_row))
            .when(!counts.is_empty(), |d| d.child(row(touch).px(theme::TIGHT_GAP).gap(theme::TIGHT_GAP).overflow_hidden().children(counts)))
            .children(heavy_row(&p.heavy, touch))
            .children(timer_row(&p.timer, platform::now_secs(), touch))
            .children(resources_row(&p.resources))
    }

    fn status_counts(&self, touch: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let now_ms = platform::now_ms();
        let (counts, _) = self.counts();
        let shown = Status::URGENT.into_iter().zip(counts).filter(|(_, n)| *n > 0);
        shown.enumerate().map(|(i, (status, n))| {
            let chats: Vec<Chat> = self.in_status(status).map(|sv| Chat {
                id: sv.session.id.clone(),
                bot: sv.session.bot.clone(),
                status,
                title: if sv.session.title.is_empty() { "New chat".into() } else { sv.session.title.clone() },
                ago: time::ago_ms(sv.activity_ms, now_ms),
            }).collect();
            let button = Button::new(("count", i)).ghost().xsmall().h(if touch { theme::TOUCH_SM } else { theme::CHIP }).px(theme::ICON_GAP)
                .text_size(theme::TEXT_NOTE)
                .text_color(if i == 0 { theme::status_colour(status) } else { theme::secondary() })
                .child(theme::status_dot(status))
                .child(div().text_size(theme::TEXT_NOTE).child(format!("{n} {}", status.label())));
            let weak = cx.entity().downgrade();
            match <[Chat; 1]>::try_from(chats) {
                Ok([chat]) => button.on_click(move |_, window, cx| { weak.update(cx, |this, cx| this.open_chat(&chat, window, cx)).ok(); })
                    .into_any_element(),
                Err(chats) => Popover::new(("count-popover", i)).anchor(Anchor::BottomLeft).trigger(button)
                    .content(move |_, _, cx| chat_list(&chats, &weak, touch, cx)).into_any_element(),
            }
        }).collect()
    }

    fn open_chat(&mut self, chat: &Chat, window: &mut Window, cx: &mut Context<Self>) {
        match &chat.bot {
            Some(name) => self.open_bot(name, window, cx),
            None => self.select(&chat.id, window, cx),
        }
    }
}

/// A footer row: an icon or dot, a label, and a value on the right.
fn row(touch: bool) -> Div {
    div().h(if touch { theme::TOUCH_SM } else { theme::CHIP }).px(theme::ROW_PAD_X).flex().items_center().gap(theme::ICON_GAP).whitespace_nowrap()
}

/// A thin bar filling its slot: `frac` of it in `colour` on the theme's track.
fn bar(frac: f64, colour: Hsla, h: Pixels) -> Div {
    div().h(h).rounded_full().bg(theme::selected()).flex()
        .child(div().h_full().rounded_full().bg(colour).w(relative(frac.clamp(0., 1.) as f32)))
}

/// A bar's colour by the share left: the theme's normal colour while over half is left, amber
/// while over a fifth is left, else red.
fn level(frac: f64) -> Hsla {
    let left = 1. - frac.clamp(0., 1.);
    if left > 0.5 { theme::secondary() } else if left > 0.2 { theme::warning() } else { theme::error() }
}

fn usage_row(u: &Usage) -> impl IntoElement + use<> {
    let meter = |id: &'static str, unit: &'static str, l: &Limit, reset: String| {
        let frac = l.percent / 100.;
        div().id(id).flex_1().min_w_0().flex().items_center().gap(theme::ICON_GAP)
            .child(div().flex_none().flex()
                .child(div().text_color(theme::text()).child(format!("{:.0}%", l.percent)))
                .child(div().ml(px(3.)).text_color(theme::faint()).child(unit)))
            .child(bar(frac, level(frac), BAR_H).flex_1().min_w(px(24.)))
            .when(!reset.is_empty(), |d| d.tooltip(move |window, cx| Tooltip::new(format!("Resets {reset}")).build(window, cx)))
    };
    let hm = |t: i64| { let (_, h, m) = platform::local(t); format!("{h:02}:{m:02}") };
    let day = |t: i64| format!("{} {}", DAYS[platform::local(t).0.clamp(0, 6) as usize], hm(t));
    div().px(theme::ROW_PAD_X).py(theme::TIGHT_GAP).flex().gap(theme::PANEL_PAD)
        .child(meter("usage-5h", "5h", &u.session, u.session.resets_at.map(hm).unwrap_or_default()))
        .child(meter("usage-wk", "wk", &u.week, u.week.resets_at.map(day).unwrap_or_default()))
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

fn heavy_row(h: &Heavy, touch: bool) -> Option<impl IntoElement + use<>> {
    if h.builds.is_empty() && h.waiting == 0 { return None }
    let total: u64 = h.builds.iter().map(|b| b.1).sum();
    let full = h.builds.len() >= h.slots;
    let lines = h.lines();
    let mut value = format!("{}/{}", h.builds.len(), h.slots);
    if !h.builds.is_empty() { value += &format!(" · {}", time::gb(total)) }
    Some(row(touch).id("heavy-row")
        .child(Icon::new(IconName::Hammer).size(theme::ICON_SM).text_color(if full { theme::error() } else { theme::warning() }))
        .child(div().flex_1().min_w_0().truncate().child("Heavy builds"))
        .child(div().flex_none().text_color(theme::faint()).child(value))
        .when(h.waiting > 0, |d| d.child(div().flex_none().text_color(theme::warning()).child(format!("+{}", h.waiting))))
        .tooltip(move |window, cx| {
            let lines = lines.clone();
            Tooltip::element(move |_, _| div().flex().flex_col().children(lines.iter().cloned())).build(window, cx)
        }))
}

fn timer_row(timer: &Option<Option<Timer>>, now: i64, touch: bool) -> Option<AnyElement> {
    let timer = timer.as_ref()?;
    let icon = Icon::new(IconName::Timer).size(theme::ICON_SM).text_color(theme::faint());
    Some(match timer {
        None => row(touch).child(icon).child(div().text_color(theme::error()).child("No timer")).into_any_element(),
        Some(t) => {
            let trigger = Button::new("timer-row").ghost().xsmall().w_full().h(if touch { theme::TOUCH_SM } else { theme::CHIP }).px(theme::ROW_PAD_X)
                .gap(theme::ICON_GAP).text_size(theme::TEXT_NOTE).text_color(theme::secondary())
                .child(icon)
                .child(div().flex_1().min_w_0().truncate().text_color(theme::text()).child(t.label.clone()))
                .child(div().flex_none().text_color(theme::faint()).child(time::hm(now - t.since)));
            let t = t.clone();
            Popover::new("timer-popover").anchor(Anchor::BottomLeft).trigger(trigger).content(move |_, _, _| timer_details(&t, touch)).into_any_element()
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

/// One resource: its label, share used, value, an optional tag, and its own colour overriding
/// the one its share gives its bar.
#[derive(Clone)]
struct Metric {
    label: String,
    frac: f64,
    text: String,
    tag: Option<(String, Hsla)>,
    colour: Option<Hsla>,
}

impl Metric {
    fn new(label: impl Into<String>, frac: f64, text: String) -> Metric {
        Metric { label: label.into(), frac, text, tag: None, colour: None }
    }

    fn bar_colour(&self) -> Hsla {
        self.colour.unwrap_or_else(|| level(self.frac))
    }
}

/// A power draw, red with the limits' names while power capped, else amber with its first
/// other throttle.
fn power_metric(label: &str, p: &Power) -> Metric {
    let mut m = Metric::new(label, p.frac, format!("{:.1} W", p.watts));
    let power: Vec<&str> = p.capped.iter().map(String::as_str).filter(|r| r.starts_with("PL") || r.starts_with("power")).collect();
    if !power.is_empty() {
        m.tag = Some((power.join(" "), theme::error()));
        m.colour = Some(theme::error());
    } else if let Some(first) = p.capped.first() {
        m.tag = Some((first.clone(), theme::warning()));
    }
    m
}

fn cpu_metric(cpu: f64, temp: Option<f64>) -> Metric {
    let mut m = Metric::new("CPU", cpu, format!("{:.0}%", cpu * 100.));
    m.tag = temp.map(|t| (format!("{t:.0}°C"), if t >= 90. { theme::error() } else if t >= 80. { theme::warning() } else { theme::faint() }));
    m
}

fn share(used: u64, total: u64) -> f64 {
    used as f64 / total.max(1) as f64
}

/// The full card's rows: CPU, Power, GPU (while awake), RAM, Swap, then each local disk.
fn metrics(r: &Resources) -> Vec<Metric> {
    r.cpu.map(|c| cpu_metric(c, r.temp)).into_iter()
        .chain(r.power.as_ref().map(|p| power_metric("Power", p)))
        .chain(r.gpu.as_ref().map(|p| power_metric("GPU", p)))
        .chain(r.ram.map(|(u, t)| Metric::new("RAM", share(u, t), pair(u, t))))
        .chain(r.swap.map(|(u, t)| Metric::new("Swap", share(u, t), pair(u, t))))
        .chain(r.disks.iter().map(|d| Metric::new(d.mount.clone(), share(d.used, d.total), format!("{} free", size(d.total - d.used)))))
        .collect()
}

/// The colour a mini-bar's value shows: its tag's level, else its bar's.
fn value_colour(m: &Metric) -> Hsla {
    m.tag.as_ref().map(|(_, c)| *c).filter(|c| *c != theme::faint()).unwrap_or_else(|| m.bar_colour())
}

/// One line of mini-bars, CPU %, power W, RAM % and the fullest disk's free space; hovering it
/// shows the full card.
fn resources_row(r: &Resources) -> Option<impl IntoElement + use<>> {
    let all = metrics(r);
    if all.is_empty() { return None }
    let fullest = r.disks.iter().max_by(|a, b| share(a.used, a.total).total_cmp(&share(b.used, b.total)));
    let cells: Vec<(String, String, Metric)> = r.cpu.map(|c| { let m = cpu_metric(c, r.temp); ("CPU".into(), m.text.clone(), m) }).into_iter()
        .chain(r.power.as_ref().map(|p| ("PWR".into(), format!("{:.0}W", p.watts), power_metric("Power", p))))
        .chain(r.ram.map(|(u, t)| ("RAM".into(), format!("{:.0}%", share(u, t) * 100.), Metric::new("RAM", share(u, t), String::new()))))
        .chain(fullest.map(|d| (d.mount.clone(), short_size(d.total - d.used), Metric::new("", share(d.used, d.total), String::new()))))
        .collect();
    let line = div().id("resources").mx(theme::TIGHT_GAP).px(theme::ICON_GAP).py(theme::TIGHT_GAP).rounded(theme::RADIUS_SM).flex().gap(theme::PANEL_PAD)
        .hover(|s| s.bg(theme::selected())).text_size(theme::TEXT_TINY).font_weight(FontWeight::MEDIUM)
        .children(cells.into_iter().map(|(label, value, m)| div().flex_1().min_w_0().flex().flex_col().gap(px(3.))
            .child(div().flex().justify_between().gap(theme::TIGHT_GAP).whitespace_nowrap()
                .child(div().min_w_0().truncate().text_color(theme::faint()).child(label))
                .child(div().flex_none().text_color(value_colour(&m)).child(value)))
            .child(bar(m.frac, m.bar_colour(), MINI_BAR_H))));
    Some(HoverCard::new("resources-card").anchor(Anchor::BottomLeft).trigger(line).content(move |_, window, _| card(&all, window)))
}

/// The full card: label, bar, then the value and its tag right-aligned in a column as wide as
/// the widest row's.
fn card(rows: &[Metric], window: &Window) -> impl IntoElement + use<> {
    let tw = |s: &str| theme::text_width(s, theme::TEXT_NOTE, window);
    let gap = theme::ICON_GAP.0;
    let value_w = rows.iter().map(|m| tw(&m.text) + m.tag.as_ref().map_or(0., |(t, _)| gap + tw(t))).fold(0., f32::max);
    let label_w = rows.iter().map(|m| tw(&m.label)).fold(0., f32::max);
    div().w(rems(label_w + value_w + 2. * gap + 6.)).flex().flex_col().gap(px(3.)).text_size(theme::TEXT_NOTE).font_weight(FontWeight::MEDIUM)
        .text_color(theme::secondary())
        .children(rows.iter().map(|m| div().flex().items_center().gap(theme::ICON_GAP).whitespace_nowrap()
            .child(div().flex_none().w(rems(label_w)).text_color(theme::faint()).child(m.label.clone()))
            .child(bar(m.frac, m.bar_colour(), BAR_H).flex_1())
            .child(div().flex_none().w(rems(value_w)).flex().justify_end().gap(theme::ICON_GAP)
                .child(m.text.clone())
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

/// Bytes as a mini-bar value, one decimal under 10: `12G`, `1.2T`.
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
