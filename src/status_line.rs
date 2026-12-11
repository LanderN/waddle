//! The faint row under a chat's composer, after the owner's Claude Code status line: the folder,
//! the context used, the prompt cache's time left and how long claude has run.

use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::chat::Transcript;
use crate::{probes, theme};

/// The context bar's cells.
const BAR: u64 = 8;

/// The row for `transcript` in `cwd` at `now` (seconds since the epoch).
pub fn row(transcript: &Transcript, cwd: String, now: i64) -> Div {
    let sep = || div().flex_none().child(" · ");
    let mut row = div().px(theme::TIGHT_GAP).flex().items_center().overflow_hidden().whitespace_nowrap()
        .text_xs().text_color(theme::faint())
        .child(div().min_w_0().truncate().font_weight(FontWeight::MEDIUM).text_color(theme::info()).child(cwd));
    if let Some((used, window)) = transcript.context.filter(|(_, w)| *w > 0) {
        let percent = (used * 100 + window / 2) / window;
        let (filled, empty) = bar(percent);
        let level = if percent >= 80 { theme::error() } else if percent >= 50 { theme::warning() } else { theme::success() };
        row = row.child(sep()).child(div().flex_none().flex()
            .child("ctx ")
            .child(div().text_color(level).child(filled))
            .child(format!("{empty} "))
            .child(div().text_color(level).child(format!("{percent}%"))));
    }
    row = row.child(sep()).child(match cache_left(transcript.cache_expires(), now) {
        Some(left) => div().flex_none().text_color(if left < 60 { theme::warning() } else { theme::secondary() })
            .child(format!("cache {}", clock(left))),
        None => div().flex_none().child("cache cold"),
    });
    row.when_some(transcript.started, |d, started| d.child(sep()).child(div().flex_none().child(format!("up {}", probes::hm(now - started)))))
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
    use super::{bar, cache_left, clock};

    #[test]
    fn formats_context_bar_and_cache_countdown() {
        assert_eq!(bar(6), (String::new(), "░".repeat(8)));
        assert_eq!(bar(50), ("█".repeat(4), "░".repeat(4)));
        assert_eq!((clock(252), clock(3900)), ("4:12".to_string(), "1h 05m".to_string()));
        assert_eq!((cache_left(Some(100), 40), cache_left(Some(100), 100), cache_left(None, 0)), (Some(60), None, None));
    }
}
