//! Paddock's look: the active theme's colour roles, which every view reads through the functions
//! below, and the gpui-component theme made from them. Inter, thin dividers, small radii.
//!
//! A theme is a JSON object of colour roles (`"#rrggbb"`) and, optionally, a `terminal` palette in
//! herdr-app's theme shape (`background`, `foreground`, `selection`, `cursor`, 16 `ansi`). Two are
//! shipped (`themes/`); the owner's are `$XDG_CONFIG_HOME/paddock/themes/<name>.json`, where a
//! role left out comes from the default theme. Without a terminal palette, terminals keep their
//! own colours on the pane background. The choice is `theme` in `paddock/settings.json`.
//!
//! Sizes live here too, in rems: gpui-component makes the window's rem the theme's font size,
//! which is `REM` times `ui_scale` (`settings.json`, 1.0 by default). So these sizes, gpui's own
//! scale (`text_sm`, `p_2`, …) and gpui-component's controls all follow the scale.

use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, RwLock};

use gpui_kit::component::{Theme as ComponentTheme, ThemeMode};
use gpui_kit::prelude::*;
use gpui_kit::{App, BoxShadow, EntityId, Hsla, IntoElement, Pixels, Rems, canvas, point, px, rgb};
use serde_json::Value;

pub const FONT: &str = "Inter";
pub const MONO: &str = "Noto Sans Mono";
const SHIPPED: [&str; 2] = [include_str!("../themes/paseo-dark.json"), include_str!("../themes/catppuccin-mocha.json")];

macro_rules! roles {
    ($($role:ident: $what:literal),* $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct Colors { $(pub $role: Hsla),* }

        impl Colors {
            fn blank() -> Colors { Colors { $($role: Hsla::default()),* } }

            /// The roles `v` sets, the rest from `base`.
            fn read(v: &Value, base: &Colors) -> Colors {
                Colors { $($role: v.get(stringify!($role)).and_then(hex).map(c).unwrap_or(base.$role)),* }
            }
        }

        $(#[doc = $what] pub fn $role() -> Hsla { ACTIVE.read().unwrap().colors.$role })*
    };
}

roles! {
    sidebar: "The sidebar's and status bar's background.",
    pane: "A pane's background.",
    surface: "Raised things: composer, inputs, cards, menus.",
    code: "Code and inline code.",
    selected: "A selected or hovered row.",
    bubble: "The owner's messages.",
    divider: "Borders and dividers.",
    text: "Primary text.",
    secondary: "Labels, project names, an MR's state.",
    faint: "Times and hints.",
    success: "Passed, an idle agent.",
    warning: "Running pipelines, a working agent.",
    info: "Running tool calls, a finished turn not yet opened.",
    ok: "A task badge colour.",
    error: "Failures and errors, an agent waiting on the owner.",
    primary: "Primary buttons; their text is `pane`.",
}

/// A terminal palette, as 0xrrggbb.
#[derive(Clone, Debug, PartialEq)]
pub struct TerminalColors {
    pub background: u32,
    pub foreground: u32,
    pub selection: u32,
    pub cursor: u32,
    pub ansi: [u32; 16],
}

#[derive(Clone, Debug)]
pub struct Theme {
    pub name: String,
    pub colors: Colors,
    pub terminal: Option<TerminalColors>,
}

/// The default theme, Paseo Dark: every other theme's fallback.
static DEFAULT: LazyLock<Theme> = LazyLock::new(|| {
    let v: Value = serde_json::from_str(SHIPPED[0]).expect("shipped theme");
    read("Paseo Dark", &v, &Theme { name: String::new(), colors: Colors::blank(), terminal: None })
});
static ACTIVE: LazyLock<RwLock<Arc<Theme>>> = LazyLock::new(|| RwLock::new(Arc::new(DEFAULT.clone())));
/// Bumped on every switch, so views that cache colours (terminals) know to reapply them.
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn hex(v: &Value) -> Option<u32> {
    let s = v.as_str()?.strip_prefix('#')?;
    (s.len() == 6).then(|| u32::from_str_radix(s, 16).ok()).flatten()
}

fn read(name: &str, v: &Value, base: &Theme) -> Theme {
    let t = &v["terminal"];
    let ansi: Vec<u32> = t["ansi"].as_array().into_iter().flatten().filter_map(hex).collect();
    let terminal = (|| Some(TerminalColors {
        background: hex(&t["background"])?, foreground: hex(&t["foreground"])?,
        selection: hex(&t["selection"])?, cursor: hex(&t["cursor"])?, ansi: ansi.try_into().ok()?,
    }))();
    Theme { name: name.to_string(), colors: Colors::read(v, &base.colors), terminal }
}

pub fn active() -> Arc<Theme> {
    ACTIVE.read().unwrap().clone()
}

pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

fn user_dir() -> std::path::PathBuf {
    crate::store::config_dir().join("themes")
}

/// A theme file of the owner's; its name is the file's.
fn load_file(path: &Path) -> Result<Theme, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(read(&name, &v, &DEFAULT))
}

/// Every theme's name, once: the shipped ones, then the owner's.
pub fn names() -> Vec<String> {
    let mut names: Vec<String> = SHIPPED.iter()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok()?["name"].as_str().map(String::from)).collect();
    let mut own: Vec<String> = std::fs::read_dir(user_dir()).into_iter().flatten().flatten()
        .map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned())).collect();
    own.sort();
    own.retain(|n| !names.contains(n));
    names.extend(own);
    names
}

/// A theme by name; the owner's file wins over a shipped theme of the same name.
fn load(name: &str) -> Result<Theme, String> {
    let file = user_dir().join(format!("{name}.json"));
    if file.exists() { return load_file(&file) }
    for s in SHIPPED {
        let v: Value = serde_json::from_str(s).map_err(|e| e.to_string())?;
        if v["name"] == name { return Ok(read(name, &v, &DEFAULT)) }
    }
    Err(format!("no theme {name}"))
}

/// Makes the saved theme and scale active and gives gpui-component its colours and sizes. A saved
/// theme that is gone or broken leaves the default, with the reason.
pub fn install(cx: &mut App) -> Option<String> {
    let settings = crate::store::settings();
    if let Some(s) = settings["ui_scale"].as_f64() { SCALE.store(clamp(s as f32).to_bits(), Ordering::Relaxed) }
    let saved = settings["theme"].as_str().map(String::from);
    let error = saved.and_then(|name| match load(&name) {
        Ok(t) => { *ACTIVE.write().unwrap() = Arc::new(t); None }
        Err(e) => Some(format!("theme: {e}")),
    });
    apply(cx);
    error
}

/// Switches to the theme now and saves the choice.
pub fn choose(name: &str, cx: &mut App) -> Result<(), String> {
    let theme = load(name)?;
    *ACTIVE.write().unwrap() = Arc::new(theme);
    GENERATION.fetch_add(1, Ordering::Relaxed);
    apply(cx);
    cx.refresh_windows();
    crate::store::save_setting("theme", name.into())
}

/// `ui_scale` as f32 bits.
static SCALE: AtomicU32 = AtomicU32::new(0x3f80_0000);

pub fn scale() -> f32 {
    f32::from_bits(SCALE.load(Ordering::Relaxed))
}

/// Two decimals, so steps of 0.1 come back to 1.0, and within reach of a readable window.
fn clamp(scale: f32) -> f32 {
    ((scale * 100.).round() / 100.).clamp(0.5, 3.)
}

/// Sets the scale now and saves it.
pub fn set_scale(scale: f32, cx: &mut App) -> Result<(), String> {
    let scale = clamp(scale);
    SCALE.store(scale.to_bits(), Ordering::Relaxed);
    apply(cx);
    cx.refresh_windows();
    crate::store::save_setting("ui_scale", ((f64::from(scale) * 100.).round() / 100.).into())
}

/// A chat's or terminal's state as its indicator shows it, after herdr's default view: a filled
/// dot while it works, needs the owner or has a finished turn not yet opened, a ring when idle,
/// and a faint ring when its claude isn't running (ended, or new and not started). Least urgent
/// last; Ended is never counted or notified, like Idle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status { Blocked, Done, Working, Idle, Ended }

impl Status {
    /// Most urgent first: the status bar's order.
    pub const URGENT: [Status; 3] = [Status::Blocked, Status::Done, Status::Working];

    /// From an hc status word (`hc::Terminal::word`), or Paddock's "ended" and "new". An error
    /// needs the owner like a permission request; a finished turn counts as done until opened.
    pub fn of(word: &str) -> Status {
        match word {
            "working" => Status::Working,
            "blocked" | "error" => Status::Blocked,
            "done" => Status::Done,
            "ended" | "new" => Status::Ended,
            _ => Status::Idle,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Status::Blocked => "need you",
            Status::Done => "done",
            Status::Working => "working",
            Status::Idle => "idle",
            Status::Ended => "ended",
        }
    }

    pub fn colour(self) -> Hsla {
        match self {
            Status::Blocked => error(),
            Status::Done => info(),
            Status::Working => warning(),
            Status::Idle => success(),
            Status::Ended => faint(),
        }
    }

    /// The most urgent of several by `URGENT`, idle when none is: a task's state from its chats'
    /// and terminals', as herdr shows a workspace's most urgent agent state.
    pub fn most_urgent(all: impl IntoIterator<Item = Status>) -> Status {
        let all: Vec<Status> = all.into_iter().collect();
        Status::URGENT.into_iter().find(|u| all.contains(u)).unwrap_or(Status::Idle)
    }

    /// Whether the owner has something to look at.
    pub fn wants_owner(self) -> bool { matches!(self, Status::Blocked | Status::Done) }

    pub fn dot(self) -> gpui_kit::Div {
        let dot = gpui_kit::div().flex_none().size(DOT).rounded_full();
        match self {
            Status::Idle | Status::Ended => dot.border_1().border_color(self.colour()),
            _ => dot.bg(self.colour()),
        }
    }
}

/// gpui-component's theme, dark, from the active roles.
fn apply(cx: &mut App) {
    ComponentTheme::change(ThemeMode::Dark, None, cx);
    let t = ComponentTheme::global_mut(cx);
    t.font_family = FONT.into();
    t.font_size = px(REM * scale());
    t.mono_font_family = MONO.into();
    t.mono_font_size = px(14. * scale());
    t.radius = px(7. * scale());
    let k = &mut t.colors;
    k.background = pane();
    k.foreground = text();
    k.border = divider();
    k.input = divider();
    k.muted = code();
    k.muted_foreground = secondary();
    k.accent = selected();
    k.accent_foreground = text();
    k.primary = primary();
    k.primary_foreground = pane();
    k.primary_hover = primary().opacity(0.9);
    k.secondary = surface();
    k.secondary_foreground = text();
    k.secondary_hover = selected();
    k.ring = faint();
    k.caret = text();
    k.selection = info().opacity(0.3);
    k.popover = surface();
    k.popover_foreground = text();
    k.list_active = selected();
    k.list_hover = selected();
    k.scrollbar = gpui_kit::transparent_black();
    k.scrollbar_thumb = selected();
    k.link = info();
    k.link_hover = info();
}

/// A modal card's drop shadow.
pub fn shadow() -> Vec<BoxShadow> {
    vec![BoxShadow { color: scrim(), offset: point(px(0.), px(24.)), blur_radius: px(72.), spread_radius: px(0.), inset: false }]
}

/// The shade behind a modal or overlay.
pub fn scrim() -> Hsla {
    gpui_kit::hsla(0., 0., 0., 0.55)
}

/// 0xrrggbb as a colour.
pub fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

/// A meter's track and fill, `fraction` full in `colour`.
pub fn meter(fraction: f32, colour: Hsla) -> gpui_kit::Div {
    gpui_kit::div().flex_none().w(METER).h(METER_H).rounded_full().bg(selected()).flex()
        .child(gpui_kit::div().h_full().rounded_full().bg(colour).w(gpui_kit::relative(fraction.clamp(0., 1.))))
}

/// The thin rule between a bar's items: the status bar, a chat's status line.
pub fn separator() -> gpui_kit::Div {
    gpui_kit::div().flex_none().w(px(1.)).h(ICON_SM).bg(divider())
}

/// The width of one line of `text` in Inter at `size`, in rems, rounded up to the whole pixel
/// layout gives it: for a layout that decides what fits before it is laid out.
pub fn text_width(text: &str, size: Rems, window: &gpui_kit::Window) -> f32 {
    let run = gpui_kit::TextRun { len: text.len(), font: gpui_kit::font(FONT), color: Hsla::default(), background_color: None, underline: None, strikethrough: None };
    let width = window.text_system().shape_line(text.to_string().into(), size.to_pixels(window.rem_size()), &[run], None).width;
    px(f32::from(width).ceil()) / window.rem_size()
}

/// An invisible layer over its parent (which must be `relative`) that keeps the parent's width,
/// in rems, in `width`, and re-renders `view` when it changes: for a layout that changes with the
/// room it has, such as the composer's toolbar.
pub fn width_probe(width: std::rc::Rc<std::cell::Cell<f32>>, view: EntityId) -> impl IntoElement {
    canvas(move |bounds, window, cx| {
        let w = bounds.size.width / window.rem_size();
        if (width.get() - w).abs() > 0.1 {
            width.set(w);
            cx.notify(view);
        }
    }, |_, _, _, _| {}).absolute().size_full()
}

/// The window's rem at scale 1.0; the sizes below are written in pixels at that scale.
const REM: f32 = 16.;

const fn r(px: f32) -> Rems {
    Rems(px / REM)
}

/// The terminal's font size, which follows the scale like everything else.
pub fn terminal_font_size() -> Pixels {
    px(14.5 * scale())
}

/// Body text.
pub const TEXT: Rems = r(16.);
/// Row titles, the status bar.
pub const TEXT_ROW: Rems = r(15.);
/// The second line under a title, a branch.
pub const TEXT_NOTE: Rems = r(12.5);
/// Key caps and badge letters.
pub const TEXT_TINY: Rems = r(11.5);

/// The spacing scale. Every padding, gap and margin in the views is one of the roles below, each
/// a step of this scale.
const SP_HALF: Rems = r(2.);
const SP_1: Rems = r(4.);
const SP_1H: Rems = r(6.);
const SP_2: Rems = r(8.);
const SP_3: Rems = r(12.);
const SP_4: Rems = r(16.);
const SP_6: Rems = r(24.);

/// A list row's vertical padding, when it has a subline.
pub const ROW_PAD_Y: Rems = SP_2;
/// A list row's horizontal padding.
pub const ROW_PAD_X: Rems = SP_3;
/// A menu row's own horizontal padding: gpui-kit's menu items add 8 px, which makes `ROW_PAD_X`.
pub const MENU_ROW_PAD_X: Rems = SP_1;
/// A row's padding in a sidebar task card.
pub const CARD_ROW_PAD_Y: Rems = SP_1H;
pub const CARD_ROW_PAD_X: Rems = SP_2;
/// Below a sidebar task card: with `LIST_PAD` above the next and `ROW_GAP`, the space between two.
pub const CARD_GAP: Rems = SP_1H;
/// Between the items of a task card's repo line.
pub const META_GAP: Rems = SP_1H;
/// Between list rows (gpui-kit's menus use the same).
pub const ROW_GAP: Rems = SP_HALF;
/// Between a row's title and its subline.
pub const SUBLINE_GAP: Rems = SP_1;
/// Inside a list: the sidebar, a menu (gpui-kit's), the palette.
pub const LIST_PAD: Rems = SP_1;
/// Inside panels, bars and overlays: pane headers, the status bar, the composer, a field.
pub const PANEL_PAD: Rems = SP_3;
/// A chat's sides: its messages and composer.
pub const CONTENT_PAD: Rems = SP_4;
/// Where an opened thinking block or tool call shows its body: under its name.
pub const NEST: Rems = SP_6;
/// Inside dialogs and modal cards.
pub const CARD_PAD: Rems = SP_6;
/// Between sections: the sidebar's Bots, Tasks and Terminals; a card's blocks.
pub const SECTION_GAP: Rems = SP_4;
/// Around and between panes; a border's drag area.
pub const PANE_GAP: Rems = SP_2;
/// At least between a row's label and its key hint.
pub const HINT_GAP: Rems = SP_6;
/// Between an icon and its text, and between the items of a toolbar.
pub const ICON_GAP: Rems = SP_2;
/// Between closely related small things: a chip's icon and label, key caps, inline items.
pub const TIGHT_GAP: Rems = SP_1;

/// One line of a row: a chat's title line.
pub const LINE: Rems = r(23.);
/// A task card's repo line.
pub const META_LINE: Rems = r(20.);
/// A row of small text: a task's "Archived (n)".
pub const SMALL_ROW: Rems = r(30.);
/// Small buttons and chips.
pub const CHIP: Rems = r(27.);
/// The status bar, a task's heading, the composer's toolbar.
pub const BAR: Rems = r(32.);
/// Sidebar and picker rows, pane headers, buttons.
pub const ROW: Rems = r(36.);
/// The sidebar's foot.
pub const FOOT: Rems = r(46.);

pub const ICON_XS: Rems = r(11.5);
pub const ICON_SM: Rems = r(14.);
pub const ICON: Rems = r(16.);
pub const ICON_LG: Rems = r(18.);
/// A status dot.
pub const DOT: Rems = r(8.);

pub const RADIUS_SM: Rems = r(4.5);
pub const RADIUS: Rems = r(7.);
pub const RADIUS_LG: Rems = r(9.);
pub const RADIUS_XL: Rems = r(12.);

pub const SIDEBAR: Rems = r(310.);
/// The narrowest main area a chat reads well in: a window narrower than this and `SIDEBAR`
/// shows the sidebar over the panes, only when opened.
pub const MAIN_MIN: Rems = r(480.);
/// The narrowest and the shortest pane a new split leaves: a split that would leave a smaller
/// one goes the other way (see `layout::fit`).
pub const PANE_MIN: Rems = r(280.);
pub const PANE_MIN_HEIGHT: Rems = r(200.);
/// Where a repo line starts, under the task's name: `ROW_PAD_X`, the badge (`ICON_LG`) and
/// `ICON_GAP`.
pub const INDENT: Rems = r(12. + 18. + 8.);
/// A confirmation card.
pub const DIALOG: Rems = r(500.);
/// The New task card and the pickers.
pub const MODAL: Rems = r(590.);
/// A picker's distance from the top.
pub const MODAL_TOP: Rems = r(110.);
/// A list in a card, an image or tool output in a chat, before it scrolls or is cut.
pub const LIST: Rems = r(410.);
pub const LIST_SM: Rems = r(275.);
pub const IMAGE: Rems = r(550.);
pub const THUMB: Rems = r(64.);
/// A bot's tile in the sidebar, and its avatar.
pub const BOT_TILE: Rems = r(64.);
pub const AVATAR: Rems = r(28.);
/// A bot tile's avatar and name while the bot's claude isn't running.
pub const ENDED_OPACITY: f32 = 0.45;
/// The New bot popover.
pub const POPOVER: Rems = r(240.);
/// An empty pane's chooser.
pub const CHOOSER: Rems = r(320.);

/// A colour for a name, the same for the same name: a bot's avatar.
pub fn name_colour(name: &str) -> Hsla {
    const HUES: [f32; 8] = [0.58, 0.47, 0.33, 0.12, 0.03, 0.92, 0.78, 0.68];
    let h = HUES[name.bytes().map(usize::from).sum::<usize>() % HUES.len()];
    gpui_kit::hsla(h, 0.45, 0.42, 1.)
}

/// A pane's drag grip.
pub const GRIP_W: Rems = r(32.);
pub const GRIP_H: Rems = r(4.);
/// Below this width a pane header's buttons fold into its "⋯" menu.
pub const HEADER_BUTTONS: Rems = r(260.);
/// Below this width the composer's dropdowns show only their icons.
pub const COMPOSER_LABELS: Rems = r(480.);
/// A text field that would otherwise stretch.
pub const FIELD_MAX: Rems = r(480.);
/// A meter: the status bar's plan usage, a chat's context (see `meter`).
pub const METER: Rems = r(46.);
pub const METER_H: Rems = r(4.5);

#[cfg(test)]
mod tests {
    #[test]
    fn a_partial_theme_takes_the_rest_from_the_default() {
        let dir = std::env::temp_dir().join(format!("paddock-theme-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Mine.json");
        std::fs::write(&path, r##"{"pane": "#102030"}"##).unwrap();
        let t = super::load_file(&path).unwrap();
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(t.name, "Mine");
        assert_eq!(t.colors.pane, super::c(0x102030));
        assert_eq!(t.colors.text, super::DEFAULT.colors.text);
        assert_eq!(t.colors.text, super::c(0xeeeeed));
        assert!(t.terminal.is_none());
    }

    #[test]
    fn a_task_shows_its_most_urgent_state() {
        use super::Status::*;
        assert_eq!(super::Status::most_urgent([Idle, Working, Done]), Done);
        assert_eq!(super::Status::most_urgent([Working, Blocked, Done]), Blocked);
        assert_eq!(super::Status::most_urgent([Idle, Working]), Working);
        assert_eq!(super::Status::most_urgent([]), Idle);
        assert_eq!(super::Status::most_urgent([Ended, Working]), Working);
        assert_eq!(super::Status::most_urgent([Ended]), Idle);
    }
}
