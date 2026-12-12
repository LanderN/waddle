//! The faint row under a chat's composer: folder, context used, prompt cache countdown, and uptime.

use gpui_kit::prelude::*;
use gpui_kit::*;
use paddock_protocol::agent::Agent;
use paddock_protocol::chat::Transcript;
use paddock_protocol::time;

use crate::theme;

pub fn row(transcript: &Transcript, cwd: String, now: i64, room: f32, window: &Window) -> Div {
    let context = transcript.context.filter(|(_, w)| *w > 0).map(|(used, window)| (used * 100 + window / 2) / window);
    let has_cache = transcript.agent == Agent::Claude;
    let cache = has_cache.then(|| cache_left(transcript.cache_expires(), now)).flatten();
    let up = transcript.started.map(|started| time::hm(now - started));
    let (show_meter, show_cache, show_up) = {
        let w = |text: &str| theme::text_width(text, theme::TEXT_NOTE, window);
        let tight = theme::TIGHT_GAP.0;
        let sep = px(1.) / window.rem_size() + 2. * theme::ICON_GAP.0;
        let ctx = context.map(|p| { let short = w("ctx") + tight + w(&format!("{p}%")); (short + theme::METER.0 + tight, short) });
        let cache_w = has_cache.then(|| cache.map_or(w("cache cold"), |left| w("cache") + tight + w(&clock(left))));
        fit(room, w(&cwd), sep, ctx, cache_w, up.as_deref().map(|u| w("up") + tight + w(u)))
    };
    let pair = |label: &'static str, value: Div| div().flex_none().flex().items_center().gap(theme::TIGHT_GAP).child(label).child(value);
    let mut row = div().px(theme::TIGHT_GAP).flex().items_center().gap(theme::ICON_GAP).overflow_hidden().whitespace_nowrap()
        .text_size(theme::TEXT_NOTE).text_color(theme::faint())
        .child(div().min_w_0().truncate().text_color(theme::secondary()).child(cwd));
    if let Some(percent) = context {
        let level = if percent >= 80 { theme::error() } else if percent >= 50 { theme::warning() } else { theme::success() };
        row = row.child(theme::separator()).child(pair("ctx", div().flex().items_center().gap(theme::TIGHT_GAP)
            .when(show_meter, |d| d.child(theme::meter(percent as f32 / 100., level)))
            .child(div().text_color(level).child(format!("{percent}%")))));
    }
    if has_cache && show_cache {
        row = row.child(theme::separator()).child(match cache {
            Some(left) => pair("cache", div().text_color(if left < 60 { theme::warning() } else { theme::secondary() }).child(clock(left))),
            None => div().flex_none().child("cache cold"),
        });
    }
    row.when_some(up.filter(|_| show_up), |d, up| d.child(theme::separator()).child(pair("up", div().text_color(theme::secondary()).child(up))))
}

fn fit(room: f32, folder: f32, sep: f32, ctx: Option<(f32, f32)>, cache: Option<f32>, up: Option<f32>) -> (bool, bool, bool) {
    let width = |(meter, cache_too, up_too): (bool, bool, bool)| {
        folder
            + ctx.map_or(0., |(full, short)| sep + if meter { full } else { short })
            + if cache_too { cache.map_or(0., |c| sep + c) } else { 0. }
            + if up_too { up.map_or(0., |u| sep + u) } else { 0. }
    };
    [(true, true, true), (true, true, false), (true, false, false)].into_iter()
        .find(|&shown| width(shown) <= room).unwrap_or((false, false, false))
}

pub fn ticks(transcript: &Transcript, now: i64) -> bool {
    cache_left(transcript.cache_expires(), now).is_some() || transcript.started.is_some_and(|s| (now - s) % 60 == 0)
}

fn cache_left(expires: Option<i64>, now: i64) -> Option<i64> {
    expires.map(|e| e - now).filter(|left| *left > 0)
}

fn clock(secs: i64) -> String {
    let secs = secs.max(0);
    if secs >= 3600 { format!("{}h {:02}m", secs / 3600, secs / 60 % 60) } else { format!("{}:{:02}", secs / 60, secs % 60) }
}
