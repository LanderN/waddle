//! How the chat view draws markdown: gpui-kit's `TextView` with code blocks, tables and quotes as
//! cards, a language, Copy and (on shell code) Run capsule on each code block, and paragraphs that hold only images
//! drawn with the chat's own image element (see `chat_view::image_el`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use futures::AsyncReadExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::base::text::CodeBlock;
use gpui_kit::component::Icon;
use gpui_kit::base::{MarkdownNode, MarkdownParseContext, TextView, TextViewStyle, markdown_ast as mdast};
use gpui_kit::http_client::AsyncBody;
use gpui_kit::prelude::*;
use gpui_kit::*;
use waddle_protocol::chat::{ImageBytes, ImageKind};

use crate::app::Waddle;
use crate::chat_view::{CachedImage, ChatView, image_el};
use crate::theme;

/// The largest image a markdown image may be; `waddle show` takes the same.
const MAX_IMAGE: usize = 20 << 20;

/// The custom node a paragraph of only images becomes.
const IMAGES: &str = "waddle-images";

/// Where the server is, for images at a path: read directly when it runs on this machine, else
/// fetched from its `/api/image`.
pub struct Server {
    pub url: String,
    pub local: bool,
}

impl Global for Server {}

/// A markdown image's source.
#[derive(Debug, PartialEq)]
pub enum Source {
    Url(String),
    /// Relative to the chat's folder unless absolute.
    Path(PathBuf),
}

/// The sources Waddle loads itself: http(s) URLs, `file://` URLs and paths. Other schemes
/// (`data:` and the like) stay with `TextView`.
pub fn source(src: &str) -> Option<Source> {
    if src.starts_with("http://") || src.starts_with("https://") {
        return Some(Source::Url(src.to_string()));
    }
    let path = match src.strip_prefix("file://") {
        Some(rest) => rest.strip_prefix("localhost").unwrap_or(rest),
        None if has_scheme(src) => return None,
        None => src,
    };
    if path.is_empty() { return None }
    Some(Source::Path(percent_encoding::percent_decode_str(path).decode_utf8_lossy().into_owned().into()))
}

fn has_scheme(src: &str) -> bool {
    src.split_once(':').is_some_and(|(scheme, _)| {
        !scheme.is_empty() && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    })
}

/// `source` as an absolute path or URL; None for a relative path without a local folder.
pub fn resolve(source: Source, cwd: Option<&Path>) -> Option<Source> {
    match source {
        Source::Path(p) if p.is_relative() => cwd.map(|c| Source::Path(c.join(p))),
        s => Some(s),
    }
}

/// The text views' style: the theme's colours, cards for code, tables and quotes.
pub fn style() -> TextViewStyle {
    let st = theme::style();
    let glass = st.glass.is_some();
    let edge = st.edge.unwrap_or_else(theme::divider);
    let card = st.card.unwrap_or_else(theme::surface);
    let radius = if glass { theme::RADIUS_XL } else { theme::RADIUS };
    // A 1px inset line along the top, as the timeline's glass cards have.
    let lit = |s: StyleRefinement| match st.highlight.filter(|_| glass) {
        Some(c) => s.shadow(vec![BoxShadow { color: c, offset: point(px(0.), px(1.)), blur_radius: px(0.), spread_radius: px(0.), inset: true }]),
        None => s,
    };
    let framed = || lit(StyleRefinement::default().bg(card).border_1().border_color(edge).rounded(radius));

    // Unwrapped lines keep their width in a flex row (a block child is cut to the box), so the
    // block scrolls sideways.
    let mut code = framed().pt(CODE_BAR).px(theme::CONTENT_PAD).max_h(CODE_MAX).flex();
    code.text.white_space = Some(WhiteSpace::Nowrap);
    code.overflow.x = Some(Overflow::Scroll);
    // `max_h` with a vertical scroll keeps the code block's bar pinned while it scrolls sideways.
    code.overflow.y = Some(Overflow::Scroll);
    code.restrict_scroll_to_axis = Some(true);

    let mut table = framed();
    table.overflow.x = Some(Overflow::Scroll);

    TextViewStyle::default()
        .with_foreground(theme::text())
        .with_muted_foreground(theme::secondary())
        .with_link(theme::primary())
        .with_selection(theme::primary().opacity(0.28))
        .with_code_background(card)
        .with_border(edge)
        .with_heading(|level| {
            let s = StyleRefinement::default().font_weight(FontWeight::SEMIBOLD);
            match level {
                1 => s.text_size(rems(1.5)),
                2 => s.text_size(rems(1.2)),
                3 => s.text_size(rems(1.05)),
                _ => s.text_size(rems(0.95)).text_color(theme::secondary()),
            }
        })
        .with_code_block(code)
        .with_table(table)
        .with_table_head(StyleRefinement::default().bg(glass_fill()).text_color(theme::secondary())
            .font_weight(FontWeight::SEMIBOLD).text_size(theme::TEXT_NOTE))
        // Rows keep their rules (the border colour); columns go without.
        .with_table_cell(StyleRefinement::default().border_color(transparent_black()))
        .with_table_row_hover(glass_fill())
        .with_inline_code_style(StyleRefinement::default().bg(glass_hover()).rounded(rems(999.)).px(rems(0.4)))
        // One border colour per box, so the quote card has the bar and no rim.
        .with_blockquote_style(lit(StyleRefinement::default().bg(card).rounded(radius)).border_l_2().border_color(theme::info().opacity(0.6))
            .text_color(theme::text()).py(theme::ICON_GAP).px(theme::PANEL_PAD))
        .with_dark(theme::pane().l < 0.5)
}

/// Room above a code block's first line for its bar.
const CODE_BAR: Rems = Rems(2.2);
/// How tall a code block grows before it scrolls.
const CODE_MAX: Rems = Rems(30.);

fn glass_fill() -> Hsla {
    theme::style().glass.unwrap_or_else(|| theme::text().opacity(0.04))
}

fn glass_hover() -> Hsla {
    theme::style().glass_hover.unwrap_or_else(|| theme::text().opacity(0.08))
}

/// A code block's bar: its language, a Copy button, and on shell code a Run button.
fn code_bar(block: &CodeBlock, session: &str, app: &WeakEntity<Waddle>, window: &mut Window, cx: &mut App) -> Div {
    let code = block.code().to_string();
    let lang = block.lang().filter(|l| !l.is_empty());
    let capsule = || div().h(theme::PILL).px(theme::ICON_GAP).flex().items_center().rounded(rems(999.))
        .text_xs().text_color(theme::secondary());
    let button = |id: &'static str| capsule().id(id).bg(glass_fill()).border_1().border_color(theme::style().edge.unwrap_or_else(theme::divider))
        .cursor_pointer().hover(|s| s.bg(glass_hover()).text_color(theme::text()));
    let run = runs(lang.as_deref()).then(|| {
        let (text, session, app) = (run_text(lang.as_deref(), &code), session.to_string(), app.clone());
        button("run").on_click(move |_, _, cx| { app.update(cx, |a, _| a.run_code(session.clone(), text.clone())).ok(); }).child("Run")
    });
    let copied = copied_state(("copied", hash(&code)), window, cx);
    let done = *copied.read(cx);
    // As wide as "Copied" with its check, so the bar keeps its width.
    let copy = button("copy").min_w(rems(4.4)).justify_center().gap(rems(0.2))
        .on_click(move |_, _, cx| copy_text(code.clone(), &copied, cx))
        .when(done, |d| d.text_color(theme::success()).child(Icon::new(IconName::Check).size(rems(0.75))))
        .child(if done { "Copied" } else { "Copy" });
    div().flex().gap(theme::TIGHT_GAP)
        .children(lang.map(|l| capsule().bg(glass_hover()).child(l)))
        .child(copy)
        .children(run)
}

fn hash(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// How long a Copy button shows "Copied".
const COPIED_FOR: std::time::Duration = std::time::Duration::from_millis(1500);

/// A Copy button's state under `key`: whether it copied in the last `COPIED_FOR`.
pub fn copied_state(key: impl Into<ElementId>, window: &mut Window, cx: &mut App) -> Entity<bool> {
    window.use_keyed_state(key, cx, |_, _| false)
}

/// Puts `text` on the clipboard and sets `copied` for `COPIED_FOR`.
pub fn copy_text(text: String, copied: &Entity<bool>, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(text));
    copied.update(cx, |c, cx| { *c = true; cx.notify() });
    let copied = copied.downgrade();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(COPIED_FOR).await;
        copied.update(cx, |c, cx| { *c = false; cx.notify() }).ok();
    }).detach();
}

/// Whether a code block in `lang` gets a Run button: shell code and blocks without a language.
fn runs(lang: Option<&str>) -> bool {
    lang.is_none_or(|l| ["sh", "bash", "shell", "zsh", "fish", "console"].iter().any(|s| l.eq_ignore_ascii_case(s)))
}

/// What Run types for a block in `lang`: its code; in a `console` block only the lines after a
/// `$ ` prompt, the rest being output.
fn run_text(lang: Option<&str>, code: &str) -> String {
    let code = code.trim_end_matches('\n');
    if !lang.is_some_and(|l| l.eq_ignore_ascii_case("console")) { return code.to_string() }
    code.lines().filter_map(|l| l.strip_prefix("$ ")).collect::<Vec<_>>().join("\n")
}

/// Turns a paragraph that holds only images Waddle can load into an `IMAGES` node.
fn parse_images(node: &mdast::Node, cx: &MarkdownParseContext) -> Option<MarkdownNode> {
    let mdast::Node::Paragraph(p) = node else { return None };
    let mut images = Vec::new();
    for child in &p.children {
        match child {
            mdast::Node::Image(i) if source(&i.url).is_some() => images.push((i.alt.clone(), i.url.clone())),
            mdast::Node::Text(t) if t.value.trim().is_empty() => {}
            mdast::Node::Break(_) => {}
            _ => return None,
        }
    }
    if images.is_empty() { return None }
    let alts = images.iter().map(|(alt, _)| alt.as_str()).collect::<Vec<_>>().join("\n");
    Some(MarkdownNode::new(IMAGES, images).text(alts).markdown(cx.node_source(node).unwrap_or_default().to_string()))
}

enum Load {
    Pending,
    Ready(ImageBytes),
    Failed,
}

/// Markdown images a chat has loaded, by resolved source, and their decoded handles.
#[derive(Clone, Default)]
pub struct Images(Arc<Mutex<ImageCache>>);

#[derive(Default)]
struct ImageCache {
    loads: HashMap<String, Load>,
    decoded: HashMap<usize, CachedImage>,
}

/// What a chat's text views need to draw its images.
pub struct Context {
    pub images: Images,
    /// The chat's folder, for relative paths; None for a chat on another machine.
    pub cwd: Option<PathBuf>,
    pub room: Rems,
    pub app: WeakEntity<Waddle>,
    /// Redrawn when an image arrives.
    pub chat: WeakEntity<ChatView>,
    /// The chat's session, where a code block's Run opens its shell.
    pub session: String,
}

/// `view` with the chat view's look and images.
pub fn dress(view: TextView, ctx: &Context) -> TextView {
    let (images, cwd, room, app, chat) = (ctx.images.clone(), ctx.cwd.clone(), ctx.room, ctx.app.clone(), ctx.chat.clone());
    let (session, bar_app) = (ctx.session.clone(), app.clone());
    view.style(style())
        .code_block_actions(move |block, window, cx| code_bar(block, &session, &bar_app, window, cx))
        .markdown_block_parser(parse_images)
        .markdown_block_renderer(IMAGES, move |node, window, cx| {
            let list = node.data::<Vec<(String, String)>>().cloned().unwrap_or_default();
            div().flex().flex_wrap().gap(theme::ICON_GAP).children(list.into_iter().map(|(alt, src)| {
                let target = source(&src).and_then(|s| resolve(s, cwd.as_deref()));
                image_card(alt, target, &images, room, &app, &chat, window, cx)
            }))
        })
}

#[allow(clippy::too_many_arguments)]
fn image_card(alt: String, target: Option<Source>, images: &Images, room: Rems, app: &WeakEntity<Waddle>,
    chat: &WeakEntity<ChatView>, window: &mut Window, cx: &mut App) -> Div {
    let pad = theme::TIGHT_GAP;
    let card = div().flex_none().max_w_full().p(pad).flex().flex_col().gap(theme::TIGHT_GAP)
        .bg(theme::style().card.unwrap_or_else(theme::surface)).border_1()
        .border_color(theme::style().edge.unwrap_or_else(theme::divider))
        .rounded(if theme::style().glass.is_some() { theme::RADIUS_XL } else { theme::RADIUS });
    let caption = |text: String| div().px(theme::TIGHT_GAP).text_xs().text_color(theme::faint()).child(text);
    let Some(target) = target else { return card.child(caption(format!("Can't load {alt}"))) };
    let key = match &target { Source::Url(u) => u.clone(), Source::Path(p) => p.to_string_lossy().into_owned() };
    let mut cache = images.0.lock().unwrap();
    let ImageCache { loads, decoded } = &mut *cache;
    match loads.get(&key) {
        Some(Load::Ready(bytes)) => {
            let room = rems((room.0 - 2. * pad.0).max(1.));
            card.child(image_el(bytes, decoded, app.clone(), room, window.rem_size()))
                .when(!alt.is_empty(), |d| d.child(caption(alt)))
        }
        Some(Load::Failed) => card.child(caption(format!("Can't load {}", if alt.is_empty() { &key } else { &alt }))),
        Some(Load::Pending) => card.child(caption(alt)),
        None => {
            loads.insert(key.clone(), Load::Pending);
            let (images, chat) = (images.clone(), chat.clone());
            let load = fetch(target, cx);
            cx.spawn(async move |cx| {
                let result = load.await.map_or(Load::Failed, Load::Ready);
                images.0.lock().unwrap().loads.insert(key, result);
                chat.update(cx, |_, cx| cx.notify()).ok();
            }).detach();
            card.child(caption(alt))
        }
    }
}

/// Loads `target` (absolute): a path from the disk when the server runs here, else from the
/// server; a URL with the app's HTTP client.
fn fetch(target: Source, cx: &mut App) -> Task<Option<ImageBytes>> {
    let (url, local) = cx.try_global::<Server>().map_or((String::new(), false), |s| (s.url.clone(), s.local));
    let url = match target {
        Source::Path(path) if local => return cx.background_spawn(async move { std::fs::read(path).ok().and_then(image_bytes) }),
        Source::Path(path) => image_url(&url, &path),
        Source::Url(url) => url,
    };
    let http = cx.http_client();
    cx.spawn(async move |_| {
        let mut res = http.get(&url, AsyncBody::empty(), true).await.ok()?;
        if !res.status().is_success() { return None }
        let mut bytes = Vec::new();
        res.body_mut().take(MAX_IMAGE as u64 + 1).read_to_end(&mut bytes).await.ok()?;
        image_bytes(bytes)
    })
}

fn image_bytes(bytes: Vec<u8>) -> Option<ImageBytes> {
    if bytes.len() > MAX_IMAGE { return None }
    Some(ImageBytes { kind: ImageKind::sniff(&bytes)?, bytes: bytes.into() })
}

/// The server's URL for the image at `path`.
pub fn image_url(server: &str, path: &Path) -> String {
    let path = percent_encoding::utf8_percent_encode(&path.to_string_lossy(), percent_encoding::NON_ALPHANUMERIC).to_string();
    format!("{}/api/image?path={path}", server.trim_end_matches('/'))
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{Source, image_url, resolve, run_text, runs, source};

    #[test]
    fn sources_resolve_against_the_chat_folder() {
        let cwd = Some(Path::new("/work"));
        let path = |s: &str| resolve(source(s).unwrap(), cwd);
        assert_eq!(path("/tmp/a.png"), Some(Source::Path(PathBuf::from("/tmp/a.png"))));
        assert_eq!(path("img/chart.png"), Some(Source::Path(PathBuf::from("/work/img/chart.png"))));
        assert_eq!(path("file:///tmp/a%20b.png"), Some(Source::Path(PathBuf::from("/tmp/a b.png"))));
        assert_eq!(path("file://localhost/tmp/a.png"), Some(Source::Path(PathBuf::from("/tmp/a.png"))));
        assert_eq!(path("https://x.org/a.png"), Some(Source::Url("https://x.org/a.png".into())));
        assert_eq!(resolve(source("img/chart.png").unwrap(), None), None);
        assert_eq!(source("data:image/png;base64,AAAA"), None);
        assert_eq!(source("mailto:a@b.c"), None);
    }

    #[test]
    fn image_url_encodes_the_path() {
        assert_eq!(image_url("http://h:7420/", Path::new("/tmp/a b&c.png")),
            "http://h:7420/api/image?path=%2Ftmp%2Fa%20b%26c%2Epng");
    }

    #[test]
    fn run_goes_on_shell_code_and_runs_only_console_prompts() {
        for lang in [None, Some("sh"), Some("Bash"), Some("shell"), Some("zsh"), Some("fish"), Some("console")] {
            assert!(runs(lang), "{lang:?}");
        }
        assert!(!runs(Some("rust")));
        assert!(!runs(Some("python")));
        assert_eq!(run_text(None, "echo hi\n"), "echo hi");
        assert_eq!(run_text(Some("bash"), "$ echo hi"), "$ echo hi");
        assert_eq!(run_text(Some("console"), "$ cd /tmp\n$ ls\nout\n"), "cd /tmp\nls");
        assert_eq!(run_text(Some("console"), "$ echo hi\nhi\n$ pwd\n/tmp"), "echo hi\npwd");
    }
}
