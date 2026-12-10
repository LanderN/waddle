//! The plain dark "pro" look: Herdr's catppuccin-mocha theme colours, Inter, 1px borders, small radii.

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, Hsla, rgb};

pub const FONT: &str = "Inter";

pub fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

pub fn canvas() -> Hsla { c(0x181825) }
pub fn background() -> Hsla { c(0x1e1e2e) }
pub fn surface() -> Hsla { c(0x313244) }
pub fn hover() -> Hsla { c(0x45475a) }
pub fn selected() -> Hsla { c(0x585b70) }
pub fn border() -> Hsla { c(0x45475a) }
pub fn ink() -> Hsla { c(0xcdd6f4) }
pub fn muted() -> Hsla { c(0xa6adc8) }
pub fn dim() -> Hsla { c(0x7f849c) }
pub fn accent() -> Hsla { c(0x89b4fa) }
pub fn red() -> Hsla { c(0xf38ba8) }
pub fn green() -> Hsla { c(0xa6e3a1) }
pub fn amber() -> Hsla { c(0xf9e2af) }
pub fn idle() -> Hsla { c(0x6c7086) }

/// A status word's colour: working, blocked (waiting on the owner), error, done.
pub fn status(word: &str) -> Hsla {
    match word {
        "working" => accent(),
        "blocked" | "error" => amber(),
        "done" => green(),
        _ => idle(),
    }
}

/// Switches gpui-component's theme to dark and gives it these colours.
pub fn install(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    let t = Theme::global_mut(cx);
    t.font_family = FONT.into();
    t.font_size = gpui_kit::px(14.);
    t.mono_font_family = "Noto Sans Mono".into();
    t.mono_font_size = gpui_kit::px(12.5);
    t.radius = gpui_kit::px(4.);
    let k = &mut t.colors;
    k.background = background();
    k.foreground = ink();
    k.border = border();
    k.input = border();
    k.muted = surface();
    k.muted_foreground = muted();
    k.accent = surface();
    k.accent_foreground = ink();
    k.primary = accent();
    k.primary_foreground = background();
    k.primary_hover = c(0xb4befe);
    k.secondary = surface();
    k.secondary_foreground = ink();
    k.secondary_hover = hover();
    k.ring = accent();
    k.caret = c(0xf5e0dc);
    k.selection = c(0x45475a);
    k.popover = surface();
    k.popover_foreground = ink();
    k.scrollbar = gpui_kit::transparent_black();
    k.scrollbar_thumb = hover();
    k.link = accent();
    k.link_hover = c(0xb4befe);
}
