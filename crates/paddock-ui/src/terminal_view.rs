//! A terminal pane backed by server-side `ghostty-vt`: paints `TermFrame` cell spans in GPUI and
//! sends key, paste, resize, scroll, and copy requests over `Client`.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::*;
use paddock_protocol::terminal::{
    FLAG_BOLD, FLAG_FAINT, FLAG_ITALIC, FLAG_UNDERLINE, Rgb, TermFrame, TermKeyEvent, TermMods,
    TermSpan,
};
use paddock_protocol::wire::ClientMsg;

use crate::client::Client;
use crate::theme;

const LINE_HEIGHT: f32 = 1.25;

pub struct TerminalView {
    pub address: String,
    pub title: String,
    pub closed: bool,
    client: Client,
    rows: Vec<Vec<TermSpan>>,
    cursor: Option<(u16, u16)>,
    /// Last size sent to the server.
    size: (u16, u16),
    /// Current screen size reported by the server.
    grid: (u16, u16),
    cell: Size<Pixels>,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Active drag selection `(anchor, current)` in viewport cells for instant local highlight.
    selection: Option<((u16, u32), (u16, u32))>,
    dragging: bool,
    scrolled: f32,
    pub focus: FocusHandle,
}

impl TerminalView {
    pub fn new(address: String, client: Client, cx: &mut Context<Self>) -> Self {
        client.send(ClientMsg::TermAttach { address: address.clone(), cols: 80, rows: 24 });
        TerminalView {
            address,
            title: String::new(),
            closed: false,
            client,
            rows: Vec::new(),
            cursor: None,
            size: (80, 24),
            grid: (80, 24),
            cell: size(px(8.), px(16.)),
            bounds: Rc::default(),
            selection: None,
            dragging: false,
            scrolled: 0.,
            focus: cx.focus_handle(),
        }
    }

    pub fn reattach(&self) {
        self.client.send(ClientMsg::TermAttach {
            address: self.address.clone(),
            cols: self.size.0,
            rows: self.size.1,
        });
    }

    pub fn apply_frame(&mut self, frame: TermFrame, cx: &mut Context<Self>) {
        self.grid = (frame.cols, frame.rows);
        self.title = frame.title;
        self.closed = frame.closed;
        self.cursor = frame.cursor;
        if frame.full {
            self.rows = vec![Vec::new(); frame.rows as usize];
        }
        for (row_idx, spans) in frame.rows_patch {
            let i = row_idx as usize;
            if i >= self.rows.len() {
                self.rows.resize_with(i + 1, Vec::new);
            }
            self.rows[i] = spans;
        }
        cx.notify();
    }

    pub fn handle_clipboard(&self, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        cx.write_to_primary(ClipboardItem::new_string(text));
    }

    fn set_size(&mut self, cols: u16, rows: u16) {
        if self.size == (cols, rows) { return }
        self.size = (cols, rows);
        self.client.send(ClientMsg::TermResize { address: self.address.clone(), cols, rows });
    }

    fn key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        let m = k.modifiers;
        if m.control && m.shift && k.key == "c" {
            self.request_copy();
            return;
        }
        if m.control && m.shift && k.key == "v" {
            if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                self.client.send(ClientMsg::TermPaste { address: self.address.clone(), text });
            }
            return;
        }
        if m.platform { return }
        self.selection = None;
        self.client.send(ClientMsg::TermKey {
            address: self.address.clone(),
            event: TermKeyEvent {
                key: k.key.clone(),
                key_char: k.key_char.clone(),
                mods: TermMods { shift: m.shift, ctrl: m.control, alt: m.alt },
                is_held: ev.is_held,
            },
        });
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    fn request_copy(&self) {
        if let Some((from, to)) = self.selection {
            self.client.send(ClientMsg::TermCopy { address: self.address.clone(), from, to });
        }
    }

    fn cell_at(&self, pos: Point<Pixels>) -> (u16, u32) {
        let b = self.bounds.get();
        let x = f32::from(pos.x - b.origin.x) / f32::from(self.cell.width);
        let y = f32::from(pos.y - b.origin.y) / f32::from(self.cell.height);
        let x = (x.max(0.) as u16).min(self.grid.0.saturating_sub(1));
        let y = (y.max(0.) as u32).min(u32::from(self.grid.1.saturating_sub(1)));
        (x, y)
    }

    fn mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        window.request_virtual_keyboard();
        let cell = self.cell_at(ev.position);
        self.selection = Some((cell, cell));
        self.dragging = true;
        cx.notify();
    }

    fn mouse_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.dragging || ev.pressed_button != Some(MouseButton::Left) { return }
        let here = self.cell_at(ev.position);
        if let Some((anchor, _)) = self.selection {
            self.selection = Some((anchor, here));
            cx.notify();
        }
    }

    fn mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.dragging) {
            if let Some((a, b)) = self.selection {
                if a == b {
                    self.selection = None;
                } else {
                    self.request_copy();
                }
            }
            cx.notify();
        }
    }

    fn scroll(&mut self, ev: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.scrolled += f32::from(ev.delta.pixel_delta(self.cell.height).y) / f32::from(self.cell.height);
        let lines = self.scrolled.trunc();
        if lines != 0. {
            self.scrolled -= lines;
            self.client.send(ClientMsg::TermScroll {
                address: self.address.clone(),
                delta: -(lines as i32),
            });
            cx.notify();
        }
    }
    fn send_text_input(&mut self, text: &str) {
        self.selection = None;
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            let event = match ch {
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    TermKeyEvent {
                        key: "enter".into(),
                        key_char: None,
                        mods: TermMods::default(),
                        is_held: false,
                    }
                }
                '\n' => TermKeyEvent {
                    key: "enter".into(),
                    key_char: None,
                    mods: TermMods::default(),
                    is_held: false,
                },
                '\t' => TermKeyEvent {
                    key: "tab".into(),
                    key_char: None,
                    mods: TermMods::default(),
                    is_held: false,
                },
                '\x08' | '\x7f' => TermKeyEvent {
                    key: "backspace".into(),
                    key_char: None,
                    mods: TermMods::default(),
                    is_held: false,
                },
                c => {
                    let s = c.to_string();
                    TermKeyEvent {
                        key: s.clone(),
                        key_char: Some(s),
                        mods: TermMods::default(),
                        is_held: false,
                    }
                }
            };
            self.client.send(ClientMsg::TermKey { address: self.address.clone(), event });
        }
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        // A 1-space sentinel at offset 0 with the caret at 1..1 lets mobile software keyboards
        // report Backspace as deleting `0..1` instead of being ignored on an empty `<textarea>`.
        let start = range.start.min(1);
        let end = range.end.clamp(start, 1);
        *adjusted_range = Some(start..end);
        Some(" "[start..end].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: 1..1, reversed: false })
    }

    fn marked_text_range(&self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<Range<usize>> {
        None
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}

    fn paste(&mut self, item: ClipboardItem, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = item.text() {
            self.selection = None;
            self.client.send(ClientMsg::TermPaste { address: self.address.clone(), text });
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if text.is_empty() {
            let removed = range.map(|r| 1usize.saturating_sub(r.start)).unwrap_or(0);
            for _ in 0..removed {
                self.selection = None;
                self.client.send(ClientMsg::TermKey {
                    address: self.address.clone(),
                    event: TermKeyEvent {
                        key: "backspace".into(),
                        key_char: None,
                        mods: TermMods::default(),
                        is_held: false,
                    },
                });
            }
        } else {
            self.send_text_input(text);
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !new_text.is_empty() {
            self.replace_text_in_range(range, new_text, window, cx);
        }
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (x, y) = self.cursor.unwrap_or((0, 0));
        Some(Bounds::new(
            point(
                element_bounds.origin.x + self.cell.width * f32::from(x),
                element_bounds.origin.y + self.cell.height * f32::from(y),
            ),
            self.cell,
        ))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(1)
    }

    fn text_length_utf16(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<usize> {
        Some(1)
    }
}

impl Drop for TerminalView {
    fn drop(&mut self) {
        self.client.send(ClientMsg::TermDetach { address: self.address.clone() });
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let font = font(theme::font_term());
        let font_size = theme::terminal_font_size();
        let id = window.text_system().resolve_font(&font);
        let width = window.text_system().advance(id, font_size, 'm').map(|s| s.width).unwrap_or(px(8.));
        self.cell = size(width, (font_size * LINE_HEIGHT).round());

        let rows = self.rows.clone();
        let cursor = self.cursor.map(|(x, y)| (x, y, self.focus.is_focused(window)));
        let selection = self.selection.filter(|(a, b)| a != b);
        let grid_cols = self.grid.0;
        let cell = self.cell;
        let bounds = self.bounds.clone();
        let entity = cx.entity().downgrade();
        let input_entity = cx.entity();
        let focus = self.focus.clone();
        let current = self.size;

        div().id("terminal").size_full().bg(theme::pane()).track_focus(&self.focus).cursor_text()
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_scroll(cx.listener(Self::scroll))
            .child(canvas(
                move |b, _, cx| {
                    bounds.set(b);
                    let cols = (f32::from(b.size.width) / f32::from(cell.width)).floor().max(1.) as u16;
                    let rows = (f32::from(b.size.height) / f32::from(cell.height)).floor().max(1.) as u16;
                    if (cols, rows) != current {
                        cx.defer(move |cx| { entity.update(cx, |v, cx| { v.set_size(cols, rows); cx.notify() }).ok(); });
                    }
                },
                move |b, _, window, cx| {
                    window.handle_input(&focus, ElementInputHandler::new(b, input_entity.clone()), cx);
                    paint(b, &rows, cursor, selection, grid_cols, cell, font, font_size, window, cx);
                },
            ).size_full())
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn hsla_of(c: Rgb) -> Hsla {
    rgb(u32::from(c.r) << 16 | u32::from(c.g) << 8 | u32::from(c.b)).into()
}

#[allow(clippy::too_many_arguments)]
fn paint(
    b: Bounds<Pixels>,
    rows: &[Vec<TermSpan>],
    cursor: Option<(u16, u16, bool)>,
    selection: Option<((u16, u32), (u16, u32))>,
    grid_cols: u16,
    cell: Size<Pixels>,
    base: Font,
    font_size: Pixels,
    window: &mut Window,
    cx: &mut App,
) {
    let sel_range = selection.map(|(a, b)| if (a.1, a.0) <= (b.1, b.0) { (a, b) } else { (b, a) });
    let sel_bg = theme::active().terminal.as_ref().map_or_else(theme::selected, |t| theme::c(t.selection));

    for (y, spans) in rows.iter().enumerate() {
        let top = b.origin.y + cell.height * y as f32;
        for s in spans {
            let left = b.origin.x + cell.width * f32::from(s.col);
            let cols = s.text.chars().count() as f32;
            if let Some(bg) = s.bg {
                window.paint_quad(fill(Bounds::new(point(left, top), size(cell.width * cols, cell.height)), hsla_of(bg)));
            }
            if s.text.trim().is_empty() { continue }
            let mut fg = hsla_of(s.fg);
            if s.flags & FLAG_FAINT != 0 { fg = fg.opacity(0.6) }
            let mut font = base.clone();
            if s.flags & FLAG_BOLD != 0 { font.weight = FontWeight::BOLD }
            if s.flags & FLAG_ITALIC != 0 { font.style = FontStyle::Italic }
            let run = TextRun {
                len: s.text.len(),
                font,
                color: fg,
                background_color: None,
                underline: (s.flags & FLAG_UNDERLINE != 0)
                    .then(|| UnderlineStyle { thickness: px(1.), color: Some(fg), wavy: false }),
                strikethrough: None,
            };
            let line = window.text_system().shape_line(s.text.clone().into(), font_size, &[run], Some(cell.width));
            line.paint(point(left, top), cell.height, TextAlign::Left, None, window, cx).ok();
        }
        // Highlight selected cells on top with translucent selection tint.
        if let Some(((sx, sy), (ex, ey))) = sel_range {
            let y32 = y as u32;
            if y32 >= sy && y32 <= ey {
                let c0 = if y32 == sy { sx } else { 0 };
                let c1 = if y32 == ey { ex.saturating_add(1) } else { grid_cols };
                if c1 > c0 {
                    let rect = Bounds::new(
                        point(b.origin.x + cell.width * f32::from(c0), top),
                        size(cell.width * f32::from(c1 - c0), cell.height),
                    );
                    window.paint_quad(fill(rect, sel_bg.opacity(0.45)));
                }
            }
        }
    }
    if let Some((x, y, focused)) = cursor {
        let at = Bounds::new(point(b.origin.x + cell.width * f32::from(x), b.origin.y + cell.height * f32::from(y)), cell);
        let color = theme::active().terminal.as_ref().map_or_else(theme::text, |t| theme::c(t.cursor));
        if focused {
            window.paint_quad(fill(at, color.opacity(0.7)));
        } else {
            window.paint_quad(outline(at, color, BorderStyle::Solid));
        }
    }
}
