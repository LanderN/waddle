//! Server-rendered terminal cell frames and client-to-server terminal input events.

use serde::{Deserialize, Serialize};

/// Bitflags for `TermSpan::flags`.
pub const FLAG_BOLD: u8 = 1 << 0;
pub const FLAG_ITALIC: u8 = 1 << 1;
pub const FLAG_UNDERLINE: u8 = 1 << 2;
pub const FLAG_FAINT: u8 = 1 << 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// One run of adjacent cells with identical styling.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermSpan {
    pub col: u16,
    pub text: String,
    pub fg: Rgb,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<Rgb>,
    #[serde(default)]
    pub flags: u8,
    /// Target of the OSC 8 hyperlink these cells belong to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

/// A full or incremental viewport update produced by server-side `ghostty-vt`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermFrame {
    pub address: String,
    pub cols: u16,
    pub rows: u16,
    pub title: String,
    pub closed: bool,
    /// True when `rows_patch` replaces the entire viewport (attach, resize, scroll, theme change).
    pub full: bool,
    /// `(col, row)` when the cursor is visible in the viewport.
    pub cursor: Option<(u16, u16)>,
    /// Viewport row index and its runs of styled text.
    pub rows_patch: Vec<(u16, Vec<TermSpan>)>,
}

/// Modifier bits for `TermKeyEvent`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermMods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

/// A keyboard event sent from `TerminalView` to the server for encoding with `ghostty-vt`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermKeyEvent {
    pub key: String,
    pub key_char: Option<String>,
    pub mods: TermMods,
    pub is_held: bool,
}
