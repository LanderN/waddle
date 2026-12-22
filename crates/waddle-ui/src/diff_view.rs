//! A file edit's hunks as a diff, highlighted with gpui-component's highlighter (tree-sitter on
//! native, syntect/plain on wasm32).

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;

#[cfg(not(target_family = "wasm"))]
use gpui_kit::component::highlighter::{HighlightTheme, LanguageRegistry, SyntaxHighlighter};
#[cfg(target_family = "wasm")]
use gpui_kit::component::highlighter::HighlightTheme;
#[cfg(not(target_family = "wasm"))]
use gpui_kit::component::{ActiveTheme, Rope};
#[cfg(target_family = "wasm")]
use gpui_kit::component::ActiveTheme;
use gpui_kit::prelude::*;
use gpui_kit::base::SelectableText;
use gpui_kit::{App, Div, HighlightStyle, Hsla, div};

use crate::theme;
use crate::tool_view::Hunk;

type Styles = Rc<Vec<(Range<usize>, HighlightStyle)>>;

thread_local! {
    #[cfg(not(target_family = "wasm"))]
    static HIGHLIGHTERS: RefCell<HashMap<String, SyntaxHighlighter>> = RefCell::default();
    static STYLES: RefCell<HashMap<u64, Styles>> = RefCell::default();
}

pub fn diff(id: (&'static str, usize), path: &str, hunks: &[Hunk], max_lines: usize, cx: &App) -> Div {
    let language = language(path);
    let highlight = cx.theme().highlight_theme.clone();
    let lines: Vec<Line> = hunks.iter().enumerate().flat_map(|(i, h)| {
        let sep = (i > 0).then_some(Line { kind: Kind::Gap, numbers: None, text: "⋯".into(), styles: vec![] });
        sep.into_iter().chain(hunk_lines(h, language.as_deref(), &highlight))
    }).collect();
    let width = lines.iter().filter_map(|l| l.numbers).map(|(o, n)| o.max(n)).max().map(|m| m.to_string().len());
    let more = lines.len().saturating_sub(max_lines);
    div().flex().flex_col().font_family(theme::font_mono()).text_size(theme::code_size())
        .children(lines.into_iter().take(max_lines).enumerate().map(|(i, l)| line((id.0, id.1 * 4096 + i), l, width)))
        .when(more > 0, |d| d.child(div().pt(theme::TIGHT_GAP).text_color(theme::faint()).child(format!("… {more} more lines"))))
}

#[derive(Clone, Copy, PartialEq)]
enum Kind { Context, Removed, Added, Gap }

struct Line {
    kind: Kind,
    numbers: Option<(usize, usize)>,
    text: String,
    styles: Vec<(Range<usize>, HighlightStyle)>,
}

fn hunk_lines(hunk: &Hunk, language: Option<&str>, highlight: &HighlightTheme) -> Vec<Line> {
    let (mut old, mut new) = (String::new(), String::new());
    let mut lines = vec![];
    let (mut o, mut n) = hunk.start.unwrap_or((0, 0));
    for raw in &hunk.lines {
        let (sign, text) = raw.split_at(raw.chars().next().map_or(0, char::len_utf8));
        let text = text.replace('\t', "    ");
        let kind = match sign { " " => Kind::Context, "-" => Kind::Removed, "+" => Kind::Added, _ => Kind::Gap };
        let numbers = hunk.start.filter(|_| kind != Kind::Gap).map(|_| match kind {
            Kind::Removed => (o, 0),
            Kind::Added => (0, n),
            _ => (o, n),
        });
        if kind == Kind::Gap {
            lines.push((Line { kind, numbers, text: raw.clone(), styles: vec![] }, None));
            continue;
        }
        let side = if kind == Kind::Added { &mut new } else { &mut old };
        let at = side.len()..side.len() + text.len();
        side.push_str(&text);
        side.push('\n');
        if kind == Kind::Context { new.push_str(&text); new.push('\n'); }
        if kind != Kind::Added { o += 1 }
        if kind != Kind::Removed { n += 1 }
        lines.push((Line { kind, numbers, text, styles: vec![] }, Some((kind == Kind::Added, at))));
    }
    let Some(language) = language else { return lines.into_iter().map(|(l, _)| l).collect() };
    let (old, new) = (styles(language, &old, highlight), styles(language, &new, highlight));
    lines.into_iter().map(|(mut l, at)| {
        if let Some((added, at)) = at {
            let side = if added { &new } else { &old };
            l.styles = side.iter().filter_map(|(r, s)| {
                let (start, end) = (r.start.max(at.start), r.end.min(at.end));
                (start < end).then(|| (start - at.start..end - at.start, *s))
            }).collect();
        }
        l
    }).collect()
}

fn line(id: (&'static str, usize), l: Line, width: Option<usize>) -> Div {
    let (bg, sign): (Option<Hsla>, &str) = match l.kind {
        Kind::Removed => (Some(theme::error().opacity(0.12)), "-"),
        Kind::Added => (Some(theme::success().opacity(0.12)), "+"),
        _ => (None, " "),
    };
    let number = |n: usize, w: usize| if n == 0 { " ".repeat(w) } else { format!("{n:>w$}") };
    let gutter = width.map(|w| match l.numbers {
        Some((o, n)) => format!("{} {}", number(o, w), number(n, w)),
        None => " ".repeat(2 * w + 1),
    });
    let text = if l.text.is_empty() { " ".to_string() } else { l.text };
    let color = if l.kind == Kind::Gap { theme::faint() } else { theme::text() };
    div().flex().when_some(bg, |d, c| d.bg(c))
        .when_some(gutter, |d, g| d.child(div().flex_none().pr(theme::ICON_GAP).text_color(theme::faint()).child(g)))
        .child(div().flex_none().pr(theme::TIGHT_GAP).text_color(theme::faint()).child(sign))
        .child(div().flex_1().min_w_0().text_color(color).child(SelectableText::new(id, text).highlights(l.styles)))
}

pub(crate) fn language(path: &str) -> Option<String> {
    let p = Path::new(path);
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    let name = match (p.file_name().and_then(|n| n.to_str()), ext.as_str()) {
        (Some("CMakeLists.txt"), _) => "cmake",
        (Some("Makefile"), _) => "make",
        (_, "h" | "hh" | "hpp" | "hxx" | "cc" | "cxx" | "ipp") => "cpp",
        (_, "mjs" | "cjs" | "jsx") => "javascript",
        (_, "mts" | "cts") => "typescript",
        (_, "zsh") => "bash",
        (_, "htm") => "html",
        (_, e) => e,
    };
    if name.is_empty() {
        return None;
    }
    #[cfg(not(target_family = "wasm"))]
    {
        LanguageRegistry::singleton().language(name).is_some().then(|| name.to_string())
    }
    #[cfg(target_family = "wasm")]
    {
        wasm_syntect::find_syntax(name).is_some().then(|| name.to_string())
    }
}

pub(crate) fn styles(language: &str, text: &str, highlight: &HighlightTheme) -> Styles {
    let mut h = DefaultHasher::new();
    (language, text, highlight as *const HighlightTheme as usize).hash(&mut h);
    let key = h.finish();
    if let Some(s) = STYLES.with_borrow(|c| c.get(&key).cloned()) { return s }
    #[cfg(not(target_family = "wasm"))]
    let styles = Rc::new(HIGHLIGHTERS.with_borrow_mut(|hs| {
        let h = hs.entry(language.to_string()).or_insert_with(|| SyntaxHighlighter::new(language));
        h.update(None, &Rope::from_str(text), None);
        h.styles(&(0..text.len()), highlight)
    }));
    #[cfg(target_family = "wasm")]
    let styles = Rc::new(wasm_syntect::highlight(language, text, highlight));
    STYLES.with_borrow_mut(|c| {
        if c.len() > 256 { c.clear() }
        c.insert(key, styles.clone());
    });
    styles
}

/// On wasm32, `gpui-component`'s `SyntaxHighlighter::styles()` and `LanguageRegistry` are no-op
/// stubs (its `syntect` backend is `pub(crate)`), so highlight directly with `syntect` + `two-face`
/// mapped onto `HighlightTheme` colors.
#[cfg(target_family = "wasm")]
mod wasm_syntect {
    use std::collections::HashMap;
    use std::ops::Range;
    use std::sync::LazyLock;

    use gpui_kit::HighlightStyle;
    use gpui_kit::component::highlighter::HighlightTheme;
    use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};
    use syntect::util::LinesWithEndings;

    static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);

    pub(super) fn find_syntax(language: &str) -> Option<&'static SyntaxReference> {
        let syntaxes = &*SYNTAXES;
        let alias = match language {
            "make" => "Makefile",
            "rs" => "rust",
            "ts" => "ts",
            "js" => "js",
            "py" => "py",
            "md" => "md",
            "yml" => "yaml",
            other => other,
        };
        [language, alias]
            .into_iter()
            .find_map(|tok| syntaxes.find_syntax_by_token(tok))
            .filter(|s| s.name != "Plain Text")
    }

    pub(super) fn highlight(language: &str, text: &str, theme: &HighlightTheme) -> Vec<(Range<usize>, HighlightStyle)> {
        let Some(syntax) = find_syntax(language) else { return vec![] };
        let syntaxes = &*SYNTAXES;
        let mut parser = ParseState::new(syntax);
        let mut scopes = ScopeStack::new();
        let mut names = HashMap::<Scope, Option<&'static str>>::new();
        let mut out: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
        let mut offset = 0;

        let mut push = |range: Range<usize>, scopes: &ScopeStack, out: &mut Vec<(Range<usize>, HighlightStyle)>| {
            if range.is_empty() {
                return;
            }
            let mut found = scopes
                .scopes
                .iter()
                .rev()
                .filter_map(|scope| *names.entry(*scope).or_insert_with(|| semantic_name(*scope)));
            let name = match found.next() {
                None => return,
                Some("string") if found.any(|n| n == "property") => "property",
                Some("type") if DECLARATIONS.contains(&text[range.clone()].trim()) => "keyword",
                Some(name) => name,
            };
            let Some(style) = theme.style.syntax.style(name) else { return };
            match out.last_mut() {
                Some((last, last_style)) if last.end == range.start && *last_style == style => {
                    last.end = range.end;
                }
                _ => out.push((range, style)),
            }
        };

        for line in LinesWithEndings::from(text) {
            if let Ok(ops) = parser.parse_line(line, syntaxes) {
                let mut cursor = 0;
                for (index, op) in ops {
                    push(offset + cursor..offset + index, &scopes, &mut out);
                    let _ = scopes.apply(&op);
                    cursor = index;
                }
                push(offset + cursor..offset + line.len(), &scopes, &mut out);
            }
            offset += line.len();
        }
        out
    }

    /// Words that declare something, which some syntaxes scope as they do a type (`storage.type.rust`
    /// is both `let` and `i32`).
    const DECLARATIONS: [&str; 18] = ["class", "const", "enum", "function", "impl", "interface", "keyword", "let", "module",
        "namespace", "struct", "template", "trait", "type", "typename", "union", "using", "var"];

    /// The theme's name for `scope`, `None` when it has no colour of its own.
    fn semantic_name(scope: Scope) -> Option<&'static str> {
        let scope = scope.build_string();
        let is = |prefix: &str| {
            scope == prefix || scope.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('.'))
        };
        if is("punctuation.definition.string")
            || is("punctuation.definition.comment")
            || is("invalid")
            || is("source")
            || is("text")
        {
            return None;
        }
        let name = if is("comment.block.documentation") || is("comment.line.documentation") {
            "comment.doc"
        } else if is("comment") {
            "comment"
        } else if is("constant.character.escape") {
            "string.escape"
        } else if is("string.regexp") {
            "string.regex"
        } else if is("string") {
            "string"
        } else if is("constant.numeric") {
            "number"
        } else if is("constant.language.boolean") {
            "boolean"
        } else if is("constant") || is("support.constant") || is("entity.name.constant") {
            "constant"
        } else if is("keyword.operator") {
            "operator"
        } else if is("keyword.control.import") || is("meta.preprocessor") {
            "preproc"
        } else if is("keyword") || is("storage.modifier") {
            "keyword"
        } else if is("storage.type") {
            if scope.split('.').skip(2).any(|part| DECLARATIONS.contains(&part)) { "keyword" } else { "type" }
        } else if is("entity.name.function")
            || is("support.function")
            || is("variable.function")
        {
            "function"
        } else if is("entity.name.type")
            || is("entity.name.class")
            || is("entity.name.struct")
            || is("entity.name.enum")
            || is("entity.name.trait")
            || is("entity.name.interface")
            || is("entity.other.inherited-class")
            || is("support.type")
            || is("support.class")
        {
            "type"
        } else if is("entity.name.tag") {
            "tag"
        } else if is("entity.other.attribute-name") {
            "attribute"
        } else if is("entity.name.label") {
            "label"
        } else if is("entity.name.section") || is("markup.heading") {
            "title"
        } else if is("variable.language") {
            "variable.special"
        } else if is("variable.other.member")
            || is("variable.other.property")
            || is("support.variable.property")
            || is("meta.mapping.key")
        {
            "property"
        } else if is("variable") {
            "variable"
        } else if is("markup.bold") {
            "emphasis.strong"
        } else if is("markup.italic") {
            "emphasis"
        } else if is("markup.underline.link") {
            "link_uri"
        } else if is("markup.raw") {
            "text.literal"
        } else if is("markup.list") {
            "punctuation.list_marker"
        } else if is("punctuation.section") || is("punctuation.definition.block") {
            "punctuation.bracket"
        } else if is("punctuation.separator") || is("punctuation.terminator") {
            "punctuation.delimiter"
        } else if is("punctuation") {
            "punctuation"
        } else {
            return None;
        };
        Some(name)
    }
}

/// Overlays a background highlight (`bg`) onto `span` without losing existing syntax foreground
/// styles in `base`. Produces sorted, non-overlapping highlight intervals.
pub(crate) fn overlay_background(
    base: Vec<(Range<usize>, HighlightStyle)>,
    span: Range<usize>,
    bg: Hsla,
) -> Vec<(Range<usize>, HighlightStyle)> {
    if span.is_empty() {
        return base;
    }
    let mut out = Vec::with_capacity(base.len() + 3);
    let mut cursor = span.start;
    let bg_style = HighlightStyle { background_color: Some(bg), ..Default::default() };

    for (r, s) in base {
        if r.end <= span.start || r.start >= span.end {
            if r.start >= span.end && cursor < span.end {
                out.push((cursor..span.end, bg_style));
                cursor = span.end;
            }
            out.push((r, s));
            continue;
        }
        // Part strictly before `span`.
        if r.start < span.start {
            out.push((r.start..span.start, s));
        }
        let ov_start = r.start.max(span.start);
        let ov_end = r.end.min(span.end);
        // Unstyled gap inside `span` before this token.
        if cursor < ov_start {
            out.push((cursor..ov_start, bg_style));
        }
        let mut merged = s;
        merged.background_color = Some(bg);
        out.push((ov_start..ov_end, merged));
        cursor = ov_end;
        // Part strictly after `span`.
        if r.end > span.end {
            out.push((span.end..r.end, s));
        }
    }
    if cursor < span.end {
        out.push((cursor..span.end, bg_style));
    }
    out
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[test]
    fn highlights_rust_and_json_with_colors() {
        let theme = HighlightTheme::default_dark();
        let rs_lang = language("/repo/src/review.rs").expect("rust language detected");
        let rs_styles = styles(&rs_lang, "pub fn foo() -> usize { 42 }\n", &theme);
        assert!(rs_styles.iter().any(|(_, s)| s.color.is_some()), "rust should have colored spans");

        let json_lang = language("/repo/config.json").expect("json language detected");
        let json_styles = styles(&json_lang, "{\"allowTearing\": true}\n", &theme);
        assert!(json_styles.iter().any(|(_, s)| s.color.is_some()), "json should have colored spans");
    }
}
