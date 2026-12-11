//! The faint row under a chat's composer, after the owner's Claude Code status line: the folder,
//! the context used, the prompt cache's time left and how long claude has run.

use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::chat::Transcript;
use crate::{probes, theme};

/// The context bar's cells.
const BAR: u64 = 8;

/// The row for `transcript` in `cwd` at `now` (seconds since the epoch), `room` rems wide. When
/// narrow it drops "up", then the cache, then the context bar (its percentage stays), before the
/// folder truncates.
pub fn row(transcript: &Transcript, cwd: String, now: i64, room: f32, window: &Window) -> Div {
    let context = transcript.context.filter(|(_, w)| *w > 0).map(|(used, window)| (used * 100 + window / 2) / window);
    let cache = cache_left(transcript.cache_expires(), now);
    let cache_text = cache.map_or("cache cold".to_string(), |left| format!("cache {}", clock(left)));
    let up = transcript.started.map(|started| format!("up {}", probes::hm(now - started)));
    let (show_bar, show_cache, show_up) = {
        let size = rems(0.75).to_pixels(window.rem_size());
        let w = |text: &str| {
            let run = TextRun { len: text.len(), font: font(theme::FONT), color: Hsla::default(), background_color: None, underline: None, strikethrough: None };
            window.text_system().shape_line(text.to_string().into(), size, &[run], None).width / window.rem_size()
        };
        let ctx = context.map(|p| { let (filled, empty) = bar(p); (w(&format!("ctx {filled}{empty} {p}%")), w(&format!("ctx {p}%"))) });
        fit(room, w(&cwd), w(SEP), ctx, w(&cache_text), up.as_deref().map(w))
    };
    let sep = || div().flex_none().child(SEP);
    let mut row = div().px(theme::TIGHT_GAP).flex().items_center().overflow_hidden().whitespace_nowrap()
        .text_xs().text_color(theme::faint())
        .child(div().min_w_0().truncate().font_weight(FontWeight::MEDIUM).text_color(theme::info()).child(cwd));
    if let Some(percent) = context {
        let (filled, empty) = bar(percent);
        let level = if percent >= 80 { theme::error() } else if percent >= 50 { theme::warning() } else { theme::success() };
        row = row.child(sep()).child(div().flex_none().flex()
            .child("ctx ")
            .when(show_bar, |d| d.child(div().text_color(level).child(filled)).child(format!("{empty} ")))
            .child(div().text_color(level).child(format!("{percent}%"))));
    }
    if show_cache {
        row = row.child(sep()).child(div().flex_none().child(cache_text)
            .when_some(cache, |d, left| d.text_color(if left < 60 { theme::warning() } else { theme::secondary() })));
    }
    row.when_some(up.filter(|_| show_up), |d, up| d.child(sep()).child(div().flex_none().child(up)))
}

const SEP: &str = " · ";

/// Whether the context bar, the cache and "up" show in `room`, given the widths of the folder,
/// a separator, the context with and without its bar, the cache and "up": the most that fits,
/// dropping "up", then the cache, then the bar.
fn fit(room: f32, folder: f32, sep: f32, ctx: Option<(f32, f32)>, cache: f32, up: Option<f32>) -> (bool, bool, bool) {
    let width = |(bar, cache_too, up_too): (bool, bool, bool)| {
        folder
            + ctx.map_or(0., |(full, short)| sep + if bar { full } else { short })
            + if cache_too { sep + cache } else { 0. }
            + if up_too { up.map_or(0., |u| sep + u) } else { 0. }
    };
    [(true, true, true), (true, true, false), (true, false, false)].into_iter()
        .find(|&shown| width(shown) <= room).unwrap_or((false, false, false))
}

/// Whether the row changes at `now`: each second of a cache countdown, each minute of claude's
/// time.
pub fn ticks(transcript: &Transcript, now: i64) -> bool {
    cache_left(transcript.cache_expires(), now).is_some() || transcript.started.is_some_and(|s| (now - s) % 60 == 0)
}

/// The filled and empty cells of the context bar for `percent`.
fn bar(percent: u64) -> (String, String) {
    let filled = (percent.min(100) * BAR + 50) / 100;
    ("█".repeat(filled as usize), "░".repeat((BAR - filled) as usize))
}

/// Seconds the prompt cache stays warm, None once it has expired or there is none.
fn cache_left(expires: Option<i64>, now: i64) -> Option<i64> {
    expires.map(|e| e - now).filter(|left| *left > 0)
}

/// A countdown: `4:12`, `1h 05m`.
fn clock(secs: i64) -> String {
    let secs = secs.max(0);
    if secs >= 3600 { format!("{}h {:02}m", secs / 3600, secs / 60 % 60) } else { format!("{}:{:02}", secs / 60, secs % 60) }
}

#[cfg(test)]
mod tests {
    use super::{bar, cache_left, clock, fit};

    #[test]
    fn formats_context_bar_and_cache_countdown() {
        assert_eq!(bar(6), (String::new(), "░".repeat(8)));
        assert_eq!(bar(50), ("█".repeat(4), "░".repeat(4)));
        assert_eq!((clock(252), clock(3900)), ("4:12".to_string(), "1h 05m".to_string()));
        assert_eq!((cache_left(Some(100), 40), cache_left(Some(100), 100), cache_left(None, 0)), (Some(60), None, None));
    }

    #[test]
    fn drops_up_then_cache_then_the_bar_before_the_folder_truncates() {
        // Folder 10, separators 1, context 8 with its bar and 4 without, cache 5, up 3: 29 in all.
        let fits = |room| fit(room, 10., 1., Some((8., 4.)), 5., Some(3.));
        assert_eq!(fits(29.), (true, true, true));
        assert_eq!(fits(28.), (true, true, false));
        assert_eq!(fits(24.), (true, false, false));
        assert_eq!(fits(18.), (false, false, false));
        assert_eq!(fit(15., 10., 1., None, 5., None), (true, false, false));
    }
}
