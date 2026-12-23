//! Waddle's look: its colour roles, font families, and the gpui-component theme made from them.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{LazyLock, OnceLock, RwLock};

use gpui_kit::component::scroll::ScrollbarMode;
use gpui_kit::component::{Theme as ComponentTheme, ThemeMode};
use gpui_kit::prelude::*;
use gpui_kit::{App, BoxShadow, EntityId, Hsla, IntoElement, Pixels, Rems, Rgba, WindowBackgroundAppearance, canvas, point, px, rgb};
use waddle_protocol::model::Status;

use crate::motion::Colours;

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
    ($($role:ident = $hex:literal: $what:literal),* $(,)?) => {
        $(#[doc = $what] pub fn $role() -> Hsla { c($hex) })*
    };
}

roles! {
    sidebar = 0x353538: "The sidebar's background.",
    pane = 0x37373a: "A pane's background.",
    surface = 0x3d3d41: "Raised things: composer, inputs, cards, menus.",
    code = 0x303033: "Code and inline code.",
    folded = 0x323235: "A folded pane's background.",
    selected = 0x4b4b4e: "A selected or hovered row.",
    text = 0xf2f2f4: "Primary text.",
    success = 0x6fe0a8: "Passed, an idle agent.",
    warning = 0xffc47a: "Running pipelines, a working agent.",
    info = 0x8fb4ff: "Running tool calls, a finished turn not yet opened.",
    ok = 0x6fe0a8: "A task badge colour.",
    error = 0xff8fa3: "Failures and errors, an agent waiting on the owner.",
    primary = 0x8fb4ff: "Primary buttons; their text is `pane`.",
    mr_open = 0x6fe0a8: "An open merge request's pill.",
    mr_merged = 0x8fb4ff: "A merged merge request's pill.",
    mr_closed = 0xff8fa3: "A closed merge request's pill.",
    mr_draft = 0xa4a3a8: "A draft merge request's pill.",
    window = 0x2b2b2e: "The window behind the sidebar and panes.",
    card = 0x3f3f42: "A task card's background.",
    card_hover = 0x454548: "A task card under the pointer.",
    card_on = 0x494d59: "The active tab's task card or bot tile.",
}

/// The system blurs what is behind the window.
static BLURRED: OnceLock<()> = OnceLock::new();
/// How strongly the window is tinted where it is blurred, up to 1 for a solid one.
static OPACITY: AtomicU32 = AtomicU32::new(0.9_f32.to_bits());

/// Lets the desktop show through the window and its panes as far as `opacity` says, for a window
/// that the system blurs. Call it before `install`.
pub fn blurred() {
    BLURRED.set(()).ok();
}

pub fn is_blurred() -> bool {
    BLURRED.get().is_some()
}

pub fn opacity() -> f32 {
    f32::from_bits(OPACITY.load(Ordering::Relaxed))
}

/// Sets the opacity, in steps of 5% from 50%, and gives what it became; `reapply` shows it.
pub fn set_opacity(opacity: f32) -> f32 {
    let o = (opacity.clamp(0.5, 1.) * 20.).round() / 20.;
    OPACITY.store(o.to_bits(), Ordering::Relaxed);
    o
}

fn is_see_through() -> bool {
    is_blurred() && opacity() < 1.
}

/// Blur costs GPU time, so a solid window goes without.
pub fn window_background() -> WindowBackgroundAppearance {
    if is_see_through() { WindowBackgroundAppearance::Blurred } else { WindowBackgroundAppearance::Opaque }
}

/// An open pane's fill, as see-through as the sidebar.
pub fn pane_fill() -> Hsla {
    clear(pane(), window())
}

/// The fill of something in a pane (see `clear`).
pub fn in_pane(fill: Hsla) -> Hsla {
    clear(fill, pane())
}

fn solid_or(solid: Hsla, see_through: Hsla) -> Hsla {
    if is_see_through() { see_through } else { solid }
}

/// What the window is filled with. The tint is darker than `window`: over a white desktop that
/// leaves text its contrast at a clearer tint.
pub fn backdrop() -> Hsla {
    solid_or(window(), c(0x111113).opacity(opacity()))
}

/// The fill of something the desktop shows through: `fill`, or in a see-through window the clear
/// colour that makes `fill` over `under`. The roles themselves stay solid, for what has to hide
/// something behind it.
pub fn clear(fill: Hsla, under: Hsla) -> Hsla {
    let (f, u) = (Rgba::from(fill), Rgba::from(under));
    let part = |(f, u): (f32, f32)| if f < u { (u - f) / u } else { (f - u) / (1. - u) };
    let a = [(f.r, u.r), (f.g, u.g), (f.b, u.b)].into_iter().map(part).fold(0.01, f32::max);
    let full = |f: f32, u: f32| (u + (f - u) / a).clamp(0., 1.);
    solid_or(fill, Rgba { r: full(f.r, u.r), g: full(f.g, u.g), b: full(f.b, u.b), a }.into())
}

/// Borders and dividers.
pub fn divider() -> Hsla {
    solid_or(c(0x434346), rgba(0xffffff12))
}

/// Labels and project names.
pub fn secondary() -> Hsla {
    solid_or(c(0xc4c4cc), c(0xdadae2))
}

/// Times and hints.
pub fn faint() -> Hsla {
    solid_or(c(0x8e8e98), c(0xb6b6c0))
}

/// `#rrggbbaa`.
fn rgba(n: u32) -> Hsla {
    gpui_kit::rgba(n).into()
}

/// The 1px rim of panels, cards and glass controls.
pub fn edge() -> Hsla {
    rgba(0xffffff1f)
}

/// The inside top line of panels, cards and glass controls (see `highlight`).
pub fn highlight_colour() -> Hsla {
    rgba(0xffffff24)
}

/// The fill of glass controls.
pub fn glass() -> Hsla {
    rgba(0xffffff0d)
}

/// A glass control under the pointer.
pub fn glass_hover() -> Hsla {
    solid_or(rgba(0xffffff1f), rgba(0xffffff14))
}

/// A glass control held down: it dims.
pub fn glass_active() -> Hsla {
    rgba(0xffffff0a)
}

/// The rim of the active tab's task card or bot tile.
pub fn card_on_edge() -> Hsla {
    rgba(0x8fb4ff59)
}

/// The terminal's colours, as `0xrrggbb`; the server's terminals draw with them too.
#[derive(Clone, Debug, PartialEq)]
pub struct TerminalColors {
    pub background: u32,
    pub foreground: u32,
    pub selection: u32,
    pub cursor: u32,
    pub ansi: [u32; 16],
}

pub const TERMINAL: TerminalColors = TerminalColors {
    background: 0x37373a,
    foreground: 0xdcdce2,
    selection: 0x4a4e65,
    cursor: 0xf2f2f4,
    ansi: [
        0x2b2b2e, 0xff8fa3, 0x6fe0a8, 0xffc47a, 0x8fb4ff, 0xd6a8ff, 0x7fdbe0, 0xc4c4cc,
        0x5a5a62, 0xffa8b8, 0x8ff0bf, 0xffd59e, 0xa9c6ff, 0xe2c0ff, 0x9de8ec, 0xf2f2f4,
    ],
};

/// Fully rounded.
pub const CAPSULE: Rems = Rems(999.);

/// Corner radius of panes, the sidebar, the composer and dialogs.
pub fn panel_radius() -> Rems {
    r(20.)
}

/// Corner radius of task cards and other cards.
pub fn card_radius() -> Rems {
    r(18.)
}

/// The top highlight, as the last child of a `relative()` element with corner radius `r`: a top
/// border that follows the rounded corners and thins out down them, like an inset shadow (GPUI has
/// no inset shadow).
pub fn highlight(r: Rems) -> gpui_kit::Div {
    gpui_kit::div().absolute().inset_0().rounded(r).border_t_1().border_color(highlight_colour())
}

/// The drop shadow of a panel filled with `fill`; a clear one has none, as it would show through.
pub fn panel_shadow(fill: Hsla) -> Vec<BoxShadow> {
    if !fill.is_opaque() { return vec![] }
    vec![BoxShadow { color: gpui_kit::hsla(0., 0., 0., 0.35), offset: point(px(0.), px(12.)), blur_radius: px(40.), spread_radius: px(0.), inset: false }]
}

/// How far, in px, a chat's transcript fades out at its top and bottom edges. Terminals don't
/// fade: their first and last rows (a TUI's header, a prompt, a status line) would stay dimmed.
const EDGE_FADE: f32 = 18.;

/// Gradients over the top and bottom `EDGE_FADE` px of a scrolling area whose background is `bg`,
/// so its content fades out at the edges (GPUI has no mask). See-through panes have no colour to
/// fade to: there the content is cut off.
pub fn edge_fade(bg: Hsla) -> [gpui_kit::Div; 2] {
    use gpui_kit::{linear_color_stop, linear_gradient};
    let bg = if is_see_through() { gpui_kit::transparent_black() } else { bg };
    let fade = |angle| gpui_kit::div().absolute().left_0().right_0().h(px(EDGE_FADE))
        .bg(linear_gradient(angle, linear_color_stop(bg, 0.), linear_color_stop(bg.opacity(0.), 1.)));
    [fade(180.).top_0(), fade(0.).bottom_0()]
}

/// Applies the look and `initial_scale` at window startup.
pub fn install(initial_scale: f32, cx: &mut App) {
    SCALE.store(clamp_scale(initial_scale).to_bits(), Ordering::Relaxed);
    apply(cx);
}

static SCALE: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());

pub fn scale() -> f32 {
    f32::from_bits(SCALE.load(Ordering::Relaxed))
}

fn clamp_scale(scale: f32) -> f32 {
    scale.clamp(0.7, 2.0)
}

/// Applies the look again, after a font change.
pub fn reapply(cx: &mut App) {
    apply(cx);
    cx.refresh_windows();
}

/// Sets the client-local UI scale and re-applies the GPUI component theme.
pub fn set_scale(scale: f32, cx: &mut App) -> f32 {
    let s = (clamp_scale(scale) * 100.).round() / 100.;
    SCALE.store(s.to_bits(), Ordering::Relaxed);
    apply(cx);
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
    dot(dot_colours(s))
}

/// An idle or ended agent's dot is hollow.
pub fn dot_colours(s: Status) -> Colours {
    let rim = status_colour(s);
    Colours { fill: if matches!(s, Status::Idle | Status::Ended) { rim.opacity(0.) } else { rim }, rim }
}

pub fn dot(c: Colours) -> gpui_kit::Div {
    gpui_kit::div().flex_none().size(DOT).rounded_full().bg(c.fill).border_1().border_color(c.rim)
}

fn apply(cx: &mut App) {
    // Switch mode first; `Theme::update` loads the mode's palette if `t.mode` changes inside it.
    ComponentTheme::change(ThemeMode::Dark, None, cx);
    ComponentTheme::update(cx, |t| {
        t.font_family = font_ui().into();
        t.font_size = px(REM * scale());
        t.mono_font_family = font_mono().into();
        t.mono_font_size = px(code_size().0 * REM * scale());
        t.radius = px(7.);
        t.radius_lg = px(9.);
        // Where Waddle draws the window's frame.
        t.window_radius = px(panel_radius().0 * REM * scale());
        // A scrollbar shows while its area scrolls or the pointer is on it, then fades out.
        t.scrollbar_mode = ScrollbarMode::Hover;
        let k = &mut t.colors;
        k.background = pane();
        k.foreground = text();
        k.muted = surface();
        k.muted_foreground = secondary();
        k.border = divider();
        // Solid: nothing of the window lies under the rim.
        k.window_border = window().blend(edge());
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
        k.scrollbar_thumb = text().opacity(0.25);
        k.scrollbar_thumb_hover = text().opacity(0.4);
        k.selection = primary().opacity(0.28);
        k.caret = text();
        k.link = primary();
        k.link_hover = primary();
        k.link_active = primary();
        k.switch = selected();
        k.switch_thumb = text();
        k.danger = error();
        k.danger_foreground = text();
        k.warning = warning();
        k.success = success();
    });
    // The base layer paints it over a table's corners to round them, which shows on a see-through pane.
    gpui_kit::base::Theme::global_mut(cx).tokens.colors.background = solid_or(pane(), gpui_kit::transparent_black());
}

pub fn scrim() -> Hsla {
    gpui_kit::hsla(0., 0., 0., 0.55)
}

pub fn shadow() -> Vec<BoxShadow> {
    vec![BoxShadow { color: scrim(), offset: point(px(0.), px(12.)), blur_radius: px(32.), spread_radius: px(0.), inset: false }]
}

pub fn meter(fraction: f32, colour: Hsla) -> gpui_kit::Div {
    gpui_kit::div().flex_none().w(METER).h(METER_H).rounded_full().bg(clear(selected(), sidebar())).flex()
        .child(gpui_kit::div().h_full().rounded_full().bg(colour).w(gpui_kit::relative(fraction.clamp(0., 1.))))
}

pub fn separator() -> gpui_kit::Div {
    gpui_kit::div().flex_none().w(px(1.)).h(ICON_SM).bg(divider())
}

/// A vertical scrollbar for a scroll area that tracks `handle`, for areas that scroll from code
/// (`scroll_to_item`), which `overflow_y_scrollbar` can't since it owns its handle. Place it as a
/// sibling of the area in a `relative()` parent the area's size.
pub fn scrollbar(handle: &gpui_kit::ScrollHandle) -> gpui_kit::Div {
    use gpui_kit::component::scroll::Scrollbar;
    gpui_kit::div().absolute().inset_0().child(Scrollbar::vertical(handle).viewport_from_layout())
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
/// A folded pane's name down its strip, as `text_sm`.
pub const TEXT_SIDE: Rems = r(14.);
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
/// Horizontal padding inside a labelled composer chip.
pub const CHIP_PAD_X: Rems = SP_3;

pub const LINE: Rems = r(23.);
pub const META_LINE: Rems = r(20.);
pub const PILL: Rems = r(16.);
pub const SMALL_ROW: Rems = r(30.);
pub const CHIP: Rems = r(27.);
/// The strip over the panes where Waddle draws the window's frame, and its round buttons.
pub const STRIP: Rems = r(28.);
/// The width macOS' traffic lights take, from the window's left edge.
pub const LIGHTS: Rems = r(84.);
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
