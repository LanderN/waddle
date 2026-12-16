//! Waddle's look: the active theme's colour roles, font families, and the gpui-component theme
//! made from them. Themes are delivered by `waddle serve` as `ThemeDef` JSON values.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, RwLock};

use gpui_kit::component::scroll::ScrollbarMode;
use gpui_kit::component::{Theme as ComponentTheme, ThemeMode};
use gpui_kit::prelude::*;
use gpui_kit::{App, BoxShadow, EntityId, Hsla, IntoElement, Pixels, Rems, canvas, point, px, rgb};
use waddle_protocol::model::{Status, ThemeDef};
use serde_json::Value;

const SHIPPED_DEFAULT: &str = include_str!("../../../themes/paseo-dark.json");

static UI_FONT: LazyLock<RwLock<String>> = LazyLock::new(|| RwLock::new("Inter".into()));
static MONO_FONT: LazyLock<RwLock<String>> = LazyLock::new(|| RwLock::new("MonaspiceNe Nerd Font Mono".into()));
static TERM_FONT: LazyLock<RwLock<String>> =
    LazyLock::new(|| RwLock::new("MonaspiceNe Nerd Font Mono".into()));
static CODE_SIZE: AtomicU32 = AtomicU32::new(13.0_f32.to_bits());
static TERM_SIZE: AtomicU32 = AtomicU32::new(14.0_f32.to_bits());

/// The families to draw with; `reapply` shows them.
pub fn set_fonts(ui: String, mono: String, term: String) {
    *UI_FONT.write().unwrap() = ui;
    *MONO_FONT.write().unwrap() = mono;
    *TERM_FONT.write().unwrap() = term;
}

/// The code and terminal font sizes in px at 100% zoom; `reapply` shows them.
pub fn set_font_sizes(code: f32, term: f32) {
    CODE_SIZE.store(code.to_bits(), Ordering::Relaxed);
    TERM_SIZE.store(term.to_bits(), Ordering::Relaxed);
}

pub fn font_ui() -> String {
    UI_FONT.read().unwrap().clone()
}

pub fn font_mono() -> String {
    MONO_FONT.read().unwrap().clone()
}

pub fn font_term() -> String {
    TERM_FONT.read().unwrap().clone()
}

/// The code font's size: code in chats and diffs.
pub fn code_size() -> Rems {
    Rems(f32::from_bits(CODE_SIZE.load(Ordering::Relaxed)) / REM)
}

macro_rules! roles {
    ($($role:ident: $what:literal),* $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct Colors { $(pub $role: Hsla),* }

        impl Colors {
            fn blank() -> Colors { Colors { $($role: Hsla::default()),* } }

            fn read(v: &Value, base: &Colors) -> Colors {
                Colors { $($role: v.get(stringify!($role)).and_then(hex).map(c).unwrap_or(base.$role)),* }
            }
        }

        $(#[doc = $what] pub fn $role() -> Hsla { ACTIVE.read().unwrap().colors.$role })*
    };
}

roles! {
    sidebar: "The sidebar's background.",
    pane: "A pane's background.",
    surface: "Raised things: composer, inputs, cards, menus.",
    code: "Code and inline code.",
    selected: "A selected or hovered row.",
    bubble: "The owner's messages.",
    divider: "Borders and dividers.",
    text: "Primary text.",
    secondary: "Labels and project names.",
    faint: "Times and hints.",
    success: "Passed, an idle agent.",
    warning: "Running pipelines, a working agent.",
    info: "Running tool calls, a finished turn not yet opened.",
    ok: "A task badge colour.",
    error: "Failures and errors, an agent waiting on the owner.",
    primary: "Primary buttons; their text is `pane`.",
    mr_open: "An open merge request's pill.",
    mr_merged: "A merged merge request's pill.",
    mr_closed: "A closed merge request's pill.",
    mr_draft: "A draft merge request's pill.",
}

#[derive(Clone, Debug, PartialEq)]
pub struct TerminalColors {
    pub background: u32,
    pub foreground: u32,
    pub selection: u32,
    pub cursor: u32,
    pub ansi: [u32; 16],
}

/// A theme's optional `style` block: shapes and effects on top of the colour roles. Every
/// field's default is the look themes had before they could set it, so a theme without a block
/// keeps that look. Colours here take `#rrggbbaa` too.
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    /// The window behind the sidebar and panes; the sidebar colour when unset.
    pub window: Option<Hsla>,
    /// Corner radius of panes, and of the sidebar when it floats (see `glass`), in px.
    pub panel_radius: f32,
    /// Corner radius of task cards, in px.
    pub card_radius: f32,
    /// Rows, bot tiles, avatars, task badges and the chooser's buttons are fully rounded.
    pub capsules: bool,
    /// The 1px rim of panes and the floating sidebar; panes use `divider` (`faint` when focused)
    /// when unset.
    pub edge: Option<Hsla>,
    /// A 1px line along the inside top of panels, cards and glass controls, standing in for an
    /// inset highlight (GPUI has no inset shadow).
    pub highlight: Option<Hsla>,
    /// Panes and the floating sidebar cast a soft drop shadow.
    pub shadow: bool,
    /// The fill of glass controls. Setting it also floats the sidebar as a panel inset from the
    /// window edges, drops the dividers between its sections, sets the timer strip and footer
    /// in their own inset panels, groups each pane header's buttons in one capsule with no
    /// line under the header, and gives a chat an accent-tinted bubble, tool calls in frosted
    /// cards, informational lines on capsules and a frosted composer with capsule controls.
    pub glass: Option<Hsla>,
    /// A glass control under the pointer.
    pub glass_hover: Option<Hsla>,
    /// A task card's background; `pane` when unset.
    pub card: Option<Hsla>,
    /// A task card under the pointer; no change when unset.
    pub card_hover: Option<Hsla>,
    /// The card of the active tab's task, and its rim; not marked when unset.
    pub card_on: Option<Hsla>,
    pub card_on_edge: Option<Hsla>,
    /// How far, in px, a chat's transcript fades out at its top and bottom edges. Terminals don't
    /// fade: their first and last rows (a TUI's header, a prompt, a status line) would stay dimmed.
    pub edge_fade: f32,
}

impl Default for Style {
    fn default() -> Style {
        Style {
            window: None,
            panel_radius: RADIUS.0 * REM,
            card_radius: RADIUS_LG.0 * REM,
            capsules: false,
            edge: None,
            highlight: None,
            shadow: false,
            glass: None,
            glass_hover: None,
            card: None,
            card_hover: None,
            card_on: None,
            card_on_edge: None,
            edge_fade: 0.,
        }
    }
}

impl Style {
    fn read(v: &Value) -> Style {
        let d = Style::default();
        let colour = |k: &str| v.get(k).and_then(colour);
        let num = |k: &str, or: f32| v.get(k).and_then(Value::as_f64).map_or(or, |n| n as f32);
        Style {
            window: colour("window"),
            panel_radius: num("panel_radius", d.panel_radius),
            card_radius: num("card_radius", d.card_radius),
            capsules: v.get("capsules").and_then(Value::as_bool).unwrap_or(d.capsules),
            edge: colour("edge"),
            highlight: colour("highlight"),
            shadow: v.get("shadow").and_then(Value::as_bool).unwrap_or(d.shadow),
            glass: colour("glass"),
            glass_hover: colour("glass_hover"),
            card: colour("card"),
            card_hover: colour("card_hover"),
            card_on: colour("card_on"),
            card_on_edge: colour("card_on_edge"),
            edge_fade: num("edge_fade", d.edge_fade),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Theme {
    pub name: String,
    pub colors: Colors,
    pub terminal: Option<TerminalColors>,
    pub style: Style,
}

static DEFAULT: LazyLock<Theme> = LazyLock::new(|| {
    let v: Value = serde_json::from_str(SHIPPED_DEFAULT).expect("shipped theme");
    read("Paseo Dark", &v, &Theme { name: String::new(), colors: Colors::blank(), terminal: None, style: Style::default() })
});
static ACTIVE: LazyLock<RwLock<Arc<Theme>>> = LazyLock::new(|| RwLock::new(Arc::new(DEFAULT.clone())));
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn hex(v: &Value) -> Option<u32> {
    let s = v.as_str()?.strip_prefix('#')?;
    (s.len() == 6).then(|| u32::from_str_radix(s, 16).ok()).flatten()
}

/// `#rrggbb` or `#rrggbbaa`.
fn colour(v: &Value) -> Option<Hsla> {
    let s = v.as_str()?.strip_prefix('#')?;
    let n = u32::from_str_radix(s, 16).ok()?;
    match s.len() {
        6 => Some(c(n)),
        8 => Some(gpui_kit::rgba(n).into()),
        _ => None,
    }
}

fn read(name: &str, v: &Value, base: &Theme) -> Theme {
    let t = &v["terminal"];
    let ansi: Vec<u32> = t["ansi"].as_array().into_iter().flatten().filter_map(hex).collect();
    let terminal = (|| Some(TerminalColors {
        background: hex(&t["background"])?,
        foreground: hex(&t["foreground"])?,
        selection: hex(&t["selection"])?,
        cursor: hex(&t["cursor"])?,
        ansi: ansi.try_into().ok()?,
    }))();
    Theme { name: name.to_string(), colors: Colors::read(v, &base.colors), terminal, style: Style::read(&v["style"]) }
}

/// `def` read as `apply_server_theme` would, without applying it: for a theme's preview.
pub fn preview(def: &ThemeDef) -> Theme {
    read(&def.name, &def.json, &DEFAULT)
}

pub fn active() -> Arc<Theme> {
    ACTIVE.read().unwrap().clone()
}

pub fn style() -> Style {
    ACTIVE.read().unwrap().style.clone()
}

/// The window behind the sidebar and panes.
pub fn window() -> Hsla {
    style().window.unwrap_or_else(sidebar)
}

/// `r`, or fully rounded when the theme draws capsules.
pub fn capsule(r: Rems) -> Rems {
    if style().capsules { Rems(999.) } else { r }
}

pub fn panel_radius() -> Rems {
    Rems(style().panel_radius / REM)
}

pub fn card_radius() -> Rems {
    Rems(style().card_radius / REM)
}

/// The theme's top highlight, as the last child of a `relative()` element with corner radius `r`:
/// a top border that follows the rounded corners and thins out down them, like an inset shadow.
/// None without a highlight.
pub fn highlight(r: Rems) -> Option<gpui_kit::Div> {
    let colour = style().highlight?;
    Some(gpui_kit::div().absolute().inset_0().rounded(r).border_t_1().border_color(colour))
}

/// A panel's drop shadow when the theme has one.
pub fn panel_shadow() -> Vec<BoxShadow> {
    if !style().shadow { return vec![] }
    vec![BoxShadow { color: gpui_kit::hsla(0., 0., 0., 0.35), offset: point(px(0.), px(12.)), blur_radius: px(40.), spread_radius: px(0.), inset: false }]
}

/// Gradients over the top and bottom `edge_fade` px of a scrolling area whose background is
/// `bg`, so its content fades out at the edges (GPUI has no mask). None when the theme doesn't fade.
pub fn edge_fade(bg: Hsla) -> Option<[gpui_kit::Div; 2]> {
    let h = style().edge_fade;
    if h <= 0. { return None }
    use gpui_kit::{linear_color_stop, linear_gradient};
    let fade = |angle| gpui_kit::div().absolute().left_0().right_0().h(px(h))
        .bg(linear_gradient(angle, linear_color_stop(bg, 0.), linear_color_stop(bg.opacity(0.), 1.)));
    Some([fade(180.).top_0(), fade(0.).bottom_0()])
}

pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

/// Applies the default theme and `initial_scale` at window startup before the server snapshot arrives.
pub fn install_default(initial_scale: f32, cx: &mut App) {
    SCALE.store(clamp_scale(initial_scale).to_bits(), Ordering::Relaxed);
    apply(DEFAULT.clone(), cx);
}

/// Applies the active theme from server-supplied `ThemeDef`s.
pub fn apply_server_theme(active_name: &str, defs: &[ThemeDef], cx: &mut App) {
    let theme = defs
        .iter()
        .find(|d| d.name == active_name)
        .map(|d| read(&d.name, &d.json, &DEFAULT))
        .unwrap_or_else(|| DEFAULT.clone());
    apply(theme, cx);
}

static SCALE: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());

pub fn scale() -> f32 {
    f32::from_bits(SCALE.load(Ordering::Relaxed))
}

fn clamp_scale(scale: f32) -> f32 {
    scale.clamp(0.7, 2.0)
}

/// Applies the active theme again, after a font change.
pub fn reapply(cx: &mut App) {
    apply((*active()).clone(), cx);
    cx.refresh_windows();
}

/// Sets the client-local UI scale and re-applies the GPUI component theme.
pub fn set_scale(scale: f32, cx: &mut App) -> f32 {
    let s = (clamp_scale(scale) * 100.).round() / 100.;
    SCALE.store(s.to_bits(), Ordering::Relaxed);
    apply((*active()).clone(), cx);
    s
}

pub fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

pub fn status_colour(s: Status) -> Hsla {
    match s {
        Status::Blocked => error(),
        Status::Done => info(),
        Status::Working => warning(),
        Status::Idle => success(),
        Status::Ended => faint(),
    }
}

pub fn status_wants_owner(s: Status) -> bool {
    matches!(s, Status::Blocked | Status::Done)
}

pub fn status_most_urgent(statuses: impl IntoIterator<Item = Status>) -> Status {
    statuses.into_iter().min_by_key(|s| s.rank()).unwrap_or(Status::Idle)
}

pub fn status_dot(s: Status) -> gpui_kit::Div {
    let dot = gpui_kit::div().flex_none().size(DOT).rounded_full();
    match s {
        Status::Idle | Status::Ended => dot.border_1().border_color(status_colour(s)),
        _ => dot.bg(status_colour(s)),
    }
}

fn apply(theme: Theme, cx: &mut App) {
    *ACTIVE.write().unwrap() = Arc::new(theme);
    GENERATION.fetch_add(1, Ordering::Relaxed);
    #[cfg(target_family = "wasm")]
    sync_web_chrome(sidebar());
    let mode = if pane().l < 0.5 { ThemeMode::Dark } else { ThemeMode::Light };
    // Switch mode first; `Theme::update` loads the mode's palette if `t.mode` changes inside it.
    ComponentTheme::change(mode, None, cx);
    ComponentTheme::update(cx, |t| {
        t.font_family = font_ui().into();
        t.font_size = px(REM * scale());
        t.mono_font_family = font_mono().into();
        t.mono_font_size = px(code_size().0 * REM * scale());
        t.radius = px(7.);
        t.radius_lg = px(9.);
        // Every scrollbar shows while its content overflows, and draws nothing when it fits.
        t.scrollbar_mode = ScrollbarMode::Always;
        let k = &mut t.colors;
        k.background = pane();
        k.foreground = text();
        k.muted = surface();
        k.muted_foreground = secondary();
        k.border = divider();
        k.input = divider();
        k.ring = primary();
        k.primary = primary();
        k.primary_hover = primary().opacity(0.9);
        k.primary_active = primary().opacity(0.8);
        k.primary_foreground = pane();
        k.secondary = surface();
        k.secondary_hover = selected();
        k.secondary_active = selected();
        k.secondary_foreground = text();
        k.accent = selected();
        k.accent_foreground = text();
        k.popover = surface();
        k.popover_foreground = text();
        k.list = sidebar();
        k.list_active = selected();
        k.list_active_border = primary();
        k.list_hover = selected();
        k.scrollbar = gpui_kit::transparent_black();
        // Text at low alpha reads on light and dark themes alike.
        k.scrollbar_thumb = text().opacity(0.25);
        k.scrollbar_thumb_hover = text().opacity(0.4);
        k.selection = primary().opacity(0.28);
        k.caret = text();
        k.link = primary();
        k.link_hover = primary();
        k.link_active = primary();
        k.danger = error();
        k.danger_foreground = text();
        k.warning = warning();
        k.success = success();
    });
}

#[cfg(target_family = "wasm")]
fn sync_web_chrome(color: Hsla) {
    use wasm_bindgen::JsCast;
    let rgba = color.to_rgb();
    let hex = format!(
        "#{:02x}{:02x}{:02x}",
        (rgba.r.clamp(0., 1.) * 255.).round() as u8,
        (rgba.g.clamp(0., 1.) * 255.).round() as u8,
        (rgba.b.clamp(0., 1.) * 255.).round() as u8,
    );
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else { return };
    if let Some(root) = doc.document_element().and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) {
        let _ = root.style().set_property("--waddle-chrome", &hex);
    }
    if let Ok(Some(meta)) = doc.query_selector("meta[name='theme-color']") {
        let _ = meta.set_attribute("content", &hex);
    }
}

pub fn scrim() -> Hsla {
    gpui_kit::hsla(0., 0., 0., 0.55)
}

pub fn shadow() -> Vec<BoxShadow> {
    vec![BoxShadow { color: scrim(), offset: point(px(0.), px(12.)), blur_radius: px(32.), spread_radius: px(0.), inset: false }]
}

pub fn meter(fraction: f32, colour: Hsla) -> gpui_kit::Div {
    gpui_kit::div().flex_none().w(METER).h(METER_H).rounded_full().bg(selected()).flex()
        .child(gpui_kit::div().h_full().rounded_full().bg(colour).w(gpui_kit::relative(fraction.clamp(0., 1.))))
}

pub fn separator() -> gpui_kit::Div {
    gpui_kit::div().flex_none().w(px(1.)).h(ICON_SM).bg(divider())
}

/// A vertical scrollbar for a scroll area that tracks `handle`, for areas that scroll from code
/// (`scroll_to_item`), which `overflow_y_scrollbar` can't since it owns its handle. Place it as a
/// sibling of the area in a `relative()` parent the area's size. It shows whenever the content
/// overflows, and not at all when it fits.
pub fn scrollbar(handle: &gpui_kit::ScrollHandle) -> gpui_kit::Div {
    use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
    gpui_kit::div().absolute().inset_0().child(Scrollbar::vertical(handle).mode(ScrollbarMode::Always).viewport_from_layout())
}

pub fn text_width(text: &str, size: Rems, window: &gpui_kit::Window) -> f32 {
    let run = gpui_kit::TextRun {
        len: text.len(),
        font: gpui_kit::font(font_ui()),
        color: Hsla::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window.text_system().shape_line(text.to_string().into(), size.to_pixels(window.rem_size()), &[run], None).width / window.rem_size()
}

pub fn width_probe(width: std::rc::Rc<std::cell::Cell<f32>>, view: EntityId) -> impl IntoElement {
    canvas(move |bounds, window, cx| {
        let w = bounds.size.width / window.rem_size();
        if (width.get() - w).abs() > 0.1 {
            width.set(w);
            cx.notify(view);
        }
    }, |_, _, _, _| {}).absolute().size_full()
}

pub const REM: f32 = 16.;

const fn r(px: f32) -> Rems {
    Rems(px / REM)
}

pub fn terminal_font_size() -> Pixels {
    px(f32::from_bits(TERM_SIZE.load(Ordering::Relaxed)) * scale())
}

pub const TEXT: Rems = r(16.);
pub const TEXT_ROW: Rems = r(15.);
pub const TEXT_NOTE: Rems = r(12.5);
pub const TEXT_TINY: Rems = r(11.5);

const SP_HALF: Rems = r(2.);
const SP_1: Rems = r(4.);
const SP_1H: Rems = r(6.);
const SP_2: Rems = r(8.);
const SP_3: Rems = r(12.);
const SP_4: Rems = r(16.);
const SP_6: Rems = r(24.);

pub const ROW_PAD_Y: Rems = SP_2;
pub const ROW_PAD_X: Rems = SP_3;
pub const MENU_ROW_PAD_X: Rems = SP_1;
pub const CARD_ROW_PAD_Y: Rems = SP_1H;
pub const CARD_ROW_PAD_X: Rems = SP_2;
pub const CARD_GAP: Rems = SP_1H;
pub const META_GAP: Rems = SP_1H;
pub const ROW_GAP: Rems = SP_HALF;
pub const SUBLINE_GAP: Rems = SP_1;
pub const LIST_PAD: Rems = SP_1;
pub const PANEL_PAD: Rems = SP_3;
pub const CONTENT_PAD: Rems = SP_4;
pub const NEST: Rems = SP_6;
pub const CARD_PAD: Rems = SP_6;
pub const SECTION_GAP: Rems = SP_4;
pub const PANE_GAP: Rems = SP_2;
pub const HINT_GAP: Rems = SP_6;
pub const ICON_GAP: Rems = SP_2;
pub const TIGHT_GAP: Rems = SP_1;

pub const LINE: Rems = r(23.);
pub const META_LINE: Rems = r(20.);
pub const PILL: Rems = r(16.);
pub const SMALL_ROW: Rems = r(30.);
pub const CHIP: Rems = r(27.);
pub const BAR: Rems = r(32.);
pub const ROW: Rems = r(36.);
pub const TOUCH_SM: Rems = r(38.);
pub const TOUCH: Rems = r(44.);
pub const FOOT: Rems = r(46.);

pub const ICON_XS: Rems = r(11.5);
pub const ICON_SM: Rems = r(14.);
pub const ICON: Rems = r(16.);
pub const ICON_LG: Rems = r(18.);
pub const DOT: Rems = r(8.);

pub const RADIUS_XS: Rems = r(2.5);
pub const RADIUS_SM: Rems = r(4.5);
pub const RADIUS: Rems = r(7.);
pub const RADIUS_LG: Rems = r(9.);
pub const RADIUS_XL: Rems = r(12.);

pub const SIDEBAR: Rems = r(310.);
pub const SIDEBAR_MIN: Rems = r(200.);
pub const SIDEBAR_MAX: Rems = r(600.);
pub const MAIN_MIN: Rems = r(480.);
pub const SIDEBAR_NARROW: Rems = r(250.);
pub const DIALOG: Rems = r(500.);
pub const MODAL: Rems = r(590.);
pub const MODAL_TOP: Rems = r(110.);
pub const LIST: Rems = r(410.);
pub const LIST_SM: Rems = r(275.);
pub const IMAGE: Rems = r(550.);
pub const THUMB: Rems = r(64.);
pub const BOT_TILE: Rems = r(64.);
pub const AVATAR: Rems = r(28.);
pub const BOT_AVATAR: Rems = r(36.);
/// A bot avatar's status dot.
pub const BOT_DOT: Rems = r(10.);
pub const ENDED_OPACITY: f32 = 0.45;
pub const POPOVER: Rems = r(240.);
pub const CHOOSER: Rems = r(320.);
pub const HEADER_BUTTONS: Rems = r(260.);
pub const COMPOSER_LABELS: Rems = r(300.);
/// Below this pane width the composer drops the effort and mode dropdowns and the context ring so the action button stays visible.
pub const COMPOSER_NARROW: Rems = r(230.);
pub const FIELD_MAX: Rems = r(480.);
pub const GRIP_W: Rems = r(32.);
pub const GRIP_H: Rems = r(4.);
pub const METER: Rems = r(46.);
pub const METER_H: Rems = r(5.);

pub fn name_colour(name: &str) -> Hsla {
    const HUES: [f32; 8] = [0.58, 0.47, 0.33, 0.12, 0.03, 0.92, 0.78, 0.68];
    let h = HUES[name.bytes().map(usize::from).sum::<usize>() % HUES.len()];
    gpui_kit::hsla(h, 0.45, 0.42, 1.)
}
