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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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
    /// Viewport rows the terminal wrapped onto the next row.
    #[serde(default)]
    pub wrapped: Vec<u16>,
    /// Selected cells as `(row, first col, last col)`, inclusive, for each viewport row with any.
    #[serde(default)]
    pub selection: Vec<(u16, u16, u16)>,
    /// The program asked for mouse reports.
    #[serde(default)]
    pub mouse_tracking: bool,
    /// Kitty graphics placements in the viewport, in drawing order; `None` when unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<Vec<TermImagePlacement>>,
    /// `TermImage` ids the terminal no longer has, which the client can drop.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forget_images: Vec<u64>,
}

/// Where a kitty graphics image is drawn. Positions and sizes are in cells of the viewport
/// (fractional: an image can start inside a cell); `source` is the part of the image shown, in
/// image pixels `[x, y, width, height]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TermImagePlacement {
    /// The `TermImage` id.
    pub image: u64,
    pub layer: TermImageLayer,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub source: [u32; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TermImageLayer {
    BelowBackground,
    BelowText,
    AboveText,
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

/// A pointer position in pixels from the grid's top-left (outside the grid while a drag leaves
/// it), with the cell size the client measured it in.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TermPointer {
    pub x: f32,
    pub y: f32,
    pub cell_width: f32,
    pub cell_height: f32,
}

/// One step of a left-button selection gesture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TermSelect {
    /// `clicks` is the click count (2 selects a word, 3 a line); `extend` moves the end of the
    /// selection there is instead (Shift+click).
    Press { clicks: u8, extend: bool },
    Drag,
    /// Ends the gesture and copies the selection to the client that made it.
    Release,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TermMouseAction {
    Press,
    Release,
    Motion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TermMouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
    WheelLeft,
    WheelRight,
}
