//! Links in terminal text: OSC 8 hyperlinks a program marked, and URLs in the text, followed
//! across rows the terminal wrapped.

use std::ops::Range;
use std::sync::LazyLock;

use fancy_regex::Regex;
use paddock_protocol::terminal::TermSpan;

/// Ghostty's URL pattern (`src/config/url.zig`, as herdr-app `src/links.rs` spells it) without
/// its file path alternatives: a path names a file on the terminal's machine, which a client on
/// another machine can't open.
static URL: LazyLock<Regex> = LazyLock::new(|| {
    let schemes = r"https?://|mailto:|ftp://|file:|ssh:|git://|ssh://|tel:|magnet:|ipfs://|ipns://|gemini://|gopher://|news:|cursor://|vscode://";
    let ipv6 = r"(?:\[[:0-9a-fA-F]+(?:[:0-9a-fA-F]*)+\](?::[0-9]+)?)";
    let scheme_chars = r"[\w\-.~:/?#@!$&*+,;=%]";
    let bracketed = r"(?:[\(\[]\w*[\)\]])?";
    let no_trailing_punctuation = r"(?<![,.])";
    Regex::new(&format!("(?:{schemes})(?:{ipv6}|{scheme_chars}+{bracketed})+{no_trailing_punctuation}"))
        .expect("url pattern")
});

/// The URL in `text` that covers byte `at`.
pub fn find_url(text: &str, at: usize) -> Option<Range<usize>> {
    for m in URL.find_iter(text) {
        let m = m.ok()?;
        if m.start() > at {
            return None;
        }
        if at < m.end() {
            return Some(m.range());
        }
    }
    None
}

/// A link in the viewport: the cells it shows in, `(row, first col, last col)` per row, and what
/// it opens.
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub cells: Vec<(u16, u16, u16)>,
    pub target: String,
}

/// The link at viewport cell `(col, row)`: the OSC 8 hyperlink there, else a URL in the text of
/// the rows the terminal wrapped into one line with it.
pub fn link_at(rows: &[Vec<TermSpan>], wrapped: &[u16], col: u16, row: u16) -> Option<Link> {
    let mut first = row;
    while first > 0 && wrapped.contains(&(first - 1)) {
        first -= 1;
    }
    let mut last = row;
    while wrapped.contains(&last) && usize::from(last) + 1 < rows.len() {
        last += 1;
    }
    // Each char sits in one cell, as `TerminalView` paints them.
    struct Spot<'a> {
        row: u16,
        col: u16,
        byte: usize,
        uri: Option<&'a str>,
    }
    let mut text = String::new();
    let mut spots = Vec::new();
    for y in first..=last {
        for span in rows.get(usize::from(y))? {
            for (i, ch) in span.text.chars().enumerate() {
                spots.push(Spot { row: y, col: span.col + i as u16, byte: text.len(), uri: span.link.as_deref() });
                text.push(ch);
            }
        }
    }
    let at = spots.iter().position(|s| s.row == row && s.col == col)?;
    let (target, chosen) = match spots[at].uri {
        Some(uri) => {
            let start = spots[..at].iter().rposition(|s| s.uri != Some(uri)).map_or(0, |i| i + 1);
            let end = spots[at..].iter().position(|s| s.uri != Some(uri)).map_or(spots.len(), |i| at + i);
            (uri.to_owned(), &spots[start..end])
        }
        None => {
            let range = find_url(&text, spots[at].byte)?;
            let start = spots.iter().position(|s| s.byte >= range.start)?;
            let end = spots.iter().position(|s| s.byte >= range.end).unwrap_or(spots.len());
            (text[range].to_owned(), &spots[start..end])
        }
    };
    let mut cells: Vec<(u16, u16, u16)> = Vec::new();
    for s in chosen {
        match cells.last_mut() {
            Some((y, _, end)) if *y == s.row => *end = s.col,
            _ => cells.push((s.row, s.col, s.col)),
        }
    }
    Some(Link { cells, target })
}

#[cfg(test)]
mod tests {
    use paddock_protocol::terminal::{Rgb, TermSpan};

    use super::{Link, find_url, link_at};

    fn span(col: u16, text: &str, link: Option<&str>) -> TermSpan {
        TermSpan { col, text: text.into(), fg: Rgb { r: 0, g: 0, b: 0 }, bg: None, flags: 0, link: link.map(Into::into) }
    }

    #[test]
    fn url_drops_trailing_punctuation_and_keeps_bracketed_suffix() {
        let text = "see https://example.com/a_(b), then.";
        let r = find_url(text, 10).unwrap();
        assert_eq!(&text[r], "https://example.com/a_(b)");
        let text = "at https://example.com/x.";
        assert_eq!(&text[find_url(text, 5).unwrap()], "https://example.com/x");
        assert_eq!(find_url(text, 1), None);
    }

    #[test]
    fn url_follows_wrapped_rows() {
        let rows = vec![vec![span(0, "go https://exa", None)], vec![span(0, "mple.com/p ok", None)]];
        let link = link_at(&rows, &[0], 2, 1).unwrap();
        assert_eq!(link, Link { cells: vec![(0, 3, 13), (1, 0, 9)], target: "https://example.com/p".into() });
        assert_eq!(link_at(&rows, &[], 2, 1), None, "an unwrapped row is a line of its own");
    }

    #[test]
    fn osc8_link_spans_its_marked_cells() {
        let rows = vec![vec![span(0, "open ", None), span(5, "the docs", Some("https://docs.example")), span(13, " now", None)]];
        let link = link_at(&rows, &[], 7, 0).unwrap();
        assert_eq!(link, Link { cells: vec![(0, 5, 12)], target: "https://docs.example".into() });
        assert_eq!(link_at(&rows, &[], 2, 0), None);
    }
}
