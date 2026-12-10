//! A terminal pane: a Paseo terminal's stream parsed by libghostty-vt (the `ghostty-vt` crate), its
//! screen drawn cell by cell here, keys encoded by ghostty's key encoder.
//!
//! Mouse drag selects (and copies, as Herdr does); ctrl+shift+c copies, ctrl+shift+v pastes; the
//! wheel scrolls the scrollback.

use std::cell::Cell;
use std::rc::Rc;

use ghostty_vt::key::{self, Key, Mods};
use ghostty_vt::render::{CellIterator, RowIterator};
use ghostty_vt::selection::{FormatOptions, Selection};
use ghostty_vt::style::{RgbColor, Underline};
use ghostty_vt::terminal::{Mode, Point as GridPoint, PointCoordinate, ScrollViewport};
use ghostty_vt::{Event, RenderState, Terminal, TerminalOptions};
use gpui_kit::*;

use crate::paseo::{AttachError, Incoming, TerminalStream};
use crate::theme;

const FONT: &str = "MonaspiceNe Nerd Font Mono";
const FONT_SIZE: f32 = 13.;
const LINE_HEIGHT: f32 = 1.25;
/// Scrollback kept per pane.
const SCROLLBACK: usize = 20 << 20;
/// How long a lost stream waits before it is attached again.
const RETRY: std::time::Duration = std::time::Duration::from_secs(3);

pub struct TerminalView {
    pub title: String,
    pub closed: bool,
    term: Terminal,
    render: RenderState,
    rows: RowIterator,
    cells: CellIterator,
    encoder: key::Encoder,
    stream: Option<TerminalStream>,
    /// The size in cells this pane last asked for.
    size: (u16, u16),
    cell: Size<Pixels>,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Where a mouse drag started, in viewport cells.
    anchor: Option<(u16, u32)>,
    scrolled: f32,
    pub focus: FocusHandle,
    _task: Task<()>,
}

/// One run of cells with the same look, ready to paint.
struct Span {
    col: u16,
    text: String,
    fg: Hsla,
    bg: Option<Hsla>,
    bold: bool,
    italic: bool,
    underline: bool,
}

struct Frame {
    rows: Vec<Vec<Span>>,
    cursor: Option<(u16, u16, bool)>,
    cell: Size<Pixels>,
}

impl TerminalView {
    pub fn new(terminal: String, cx: &mut Context<Self>) -> Self {
        let mut term = Terminal::new(TerminalOptions { cols: 80, rows: 24, max_scrollback: SCROLLBACK })
            .expect("libghostty-vt terminal");
        let rgb = |c: u32| Some(RgbColor { r: (c >> 16) as u8, g: (c >> 8) as u8, b: c as u8 });
        term.set_default_bg_color(rgb(0x1e1e2e)).ok();
        term.set_default_fg_color(rgb(0xcdd6f4)).ok();
        term.set_default_cursor_color(rgb(0xf5e0dc)).ok();
        // Attaches, and attaches again whenever the stream breaks; each attach replays the screen.
        let task = cx.spawn(async move |this, cx| {
            let mut failing = false;
            loop {
                let Ok((cols, rows)) = this.update(cx, |v, _| v.size) else { return };
                let id = terminal.clone();
                let opened = cx.background_executor().spawn(async move { TerminalStream::open(&id, cols, rows) }).await;
                let rx = match opened {
                    Ok((stream, rx)) => {
                        failing = false;
                        if this.update(cx, |v, cx| { v.stream = Some(stream); v.send_size(); cx.notify() }).is_err() { return }
                        rx
                    }
                    Err(AttachError::Gone(e)) => {
                        this.update(cx, |v, cx| { v.title = e; v.closed = true; cx.notify() }).ok();
                        return;
                    }
                    Err(AttachError::Unreachable(e)) => {
                        if !failing && this.update(cx, |v, cx| { v.note(&format!("{e}; retrying")); cx.notify() }).is_err() { return }
                        failing = true;
                        cx.background_executor().timer(RETRY).await;
                        continue;
                    }
                };
                while let Ok(first) = rx.recv().await {
                    // Take whatever else already arrived, so a burst is drawn once.
                    let mut batch = vec![first];
                    while let Ok(more) = rx.try_recv() { batch.push(more) }
                    if this.update(cx, |v, cx| { for m in batch { v.take(m) } cx.notify() }).is_err() { return }
                }
                if this.update(cx, |v, _| v.closed).unwrap_or(true) { return }
                cx.background_executor().timer(RETRY).await;
            }
        });
        TerminalView {
            title: String::new(), closed: false, term,
            render: RenderState::new().expect("render state"), rows: RowIterator::new().expect("rows"),
            cells: CellIterator::new().expect("cells"), encoder: key::Encoder::new().expect("key encoder"),
            stream: None, size: (80, 24), cell: size(px(8.), px(16.)), bounds: Rc::default(), anchor: None,
            scrolled: 0., focus: cx.focus_handle(), _task: task,
        }
    }

    fn take(&mut self, incoming: Incoming) {
        match incoming {
            Incoming::Bytes(bytes) => {
                self.term.vt_write(&bytes);
                for event in self.term.events().collect::<Vec<_>>() {
                    match event {
                        Event::PtyWrite(reply) => if let Some(t) = &self.stream { t.input(&reply) },
                        Event::TitleChanged(title) => self.title = title,
                        _ => {}
                    }
                }
            }
            // Paseo's own client does the same: the replay is drawn at the size it was taken at,
            // then the screen goes back to the pane's size, which this pane claims.
            Incoming::ReplayBegin { cols, rows } => {
                self.term.reset();
                self.resize_screen(cols, rows);
            }
            Incoming::ReplayEnd => {
                self.resize_screen(self.size.0, self.size.1);
                self.send_size();
            }
            Incoming::Exited => self.closed = true,
            Incoming::Lost(why) => {
                self.stream = None;
                self.note(&format!("Paseo stream lost ({why}); reattaching"));
            }
        }
    }

    /// A line of Paddock's own on the screen; the next attach's replay clears it.
    fn note(&mut self, text: &str) {
        self.term.vt_write(format!("\r\n\x1b[2m[{text}]\x1b[0m\r\n").as_bytes());
    }

    fn resize_screen(&mut self, cols: u16, rows: u16) {
        let (w, h) = (f32::from(self.cell.width) as u32, f32::from(self.cell.height) as u32);
        self.term.resize(cols.max(1), rows.max(1), w, h).ok();
    }

    /// Follows the pane's size: the local screen at once, the program through the daemon.
    fn set_size(&mut self, cols: u16, rows: u16) {
        if self.size == (cols, rows) { return }
        self.size = (cols, rows);
        self.resize_screen(cols, rows);
        self.send_size();
    }

    fn send_size(&self) {
        if let Some(t) = &self.stream { t.resize(self.size.0, self.size.1) }
    }

    fn write(&mut self, bytes: &[u8]) {
        if bytes.is_empty() { return }
        // Typing returns to the live screen.
        self.term.scroll_viewport(ScrollViewport::Bottom);
        if let Some(t) = &self.stream { t.input(bytes) }
    }

    fn key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        let m = k.modifiers;
        if m.control && m.shift && k.key == "c" { return self.copy(cx) }
        if m.control && m.shift && k.key == "v" {
            if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) { self.paste(&text) }
            return;
        }
        if m.platform { return }
        let Some(code) = key_code(&k.key) else {
            // A key ghostty has no code for (a layout's own character): its text is the input.
            if let Some(text) = &k.key_char { self.write(text.as_bytes()) }
            return;
        };
        let mut mods = Mods::empty();
        if m.shift { mods |= Mods::SHIFT }
        if m.control { mods |= Mods::CTRL }
        if m.alt { mods |= Mods::ALT }
        let Ok(mut event) = key::Event::new() else { return };
        let text = k.key_char.clone().filter(|t| !t.is_empty() && !m.control);
        event.set_action(if ev.is_held { key::Action::Repeat } else { key::Action::Press })
            .set_key(code).set_mods(mods);
        if text.is_some() && m.shift { event.set_consumed_mods(Mods::SHIFT); }
        if let Some(c) = k.key.chars().next().filter(|_| k.key.chars().count() == 1) {
            event.set_unshifted_codepoint(c);
        }
        event.set_utf8(text);
        self.encoder.set_options_from_terminal(&self.term);
        let mut out = Vec::new();
        if self.encoder.encode_to_vec(&event, &mut out).is_ok() { self.write(&out) }
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    fn paste(&mut self, text: &str) {
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        if self.term.mode(Mode::BRACKETED_PASTE).unwrap_or(false) {
            // A pasted end marker would end the paste early.
            let text = text.replace("\x1b[201~", "");
            self.write(format!("\x1b[200~{text}\x1b[201~").as_bytes());
        } else {
            self.write(text.as_bytes());
        }
    }

    fn copy(&self, cx: &mut Context<Self>) {
        let opts = FormatOptions::new().with_unwrap(true).with_trim(true);
        if let Ok(Some(bytes)) = self.term.format_selection_alloc(opts) {
            let text = String::from_utf8_lossy(&bytes).to_string();
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            cx.write_to_primary(ClipboardItem::new_string(text));
        }
    }

    /// The viewport cell under a window position.
    fn cell_at(&self, pos: Point<Pixels>) -> (u16, u32) {
        let b = self.bounds.get();
        let x = f32::from(pos.x - b.origin.x) / f32::from(self.cell.width);
        let y = f32::from(pos.y - b.origin.y) / f32::from(self.cell.height);
        let x = (x.max(0.) as u16).min(self.size.0.saturating_sub(1));
        let y = (y.max(0.) as u32).min(u32::from(self.size.1.saturating_sub(1)));
        (x, y)
    }

    fn select(&mut self, from: (u16, u32), to: (u16, u32)) {
        let at = |(x, y)| GridPoint::Viewport(PointCoordinate { x, y });
        let (Ok(a), Ok(b)) = (self.term.grid_ref(at(from)), self.term.grid_ref(at(to))) else { return };
        self.term.set_selection(Some(&Selection::new(a, b, false))).ok();
    }

    fn mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self.term.set_selection(None).ok();
        self.anchor = Some(self.cell_at(ev.position));
        cx.notify();
    }

    fn mouse_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(anchor) = self.anchor.filter(|_| ev.pressed_button == Some(MouseButton::Left)) else { return };
        let here = self.cell_at(ev.position);
        if here != anchor { self.select(anchor, here) }
        cx.notify();
    }

    fn mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.anchor.take().is_some() { self.copy(cx) }
    }

    fn scroll(&mut self, ev: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.scrolled += f32::from(ev.delta.pixel_delta(self.cell.height).y) / f32::from(self.cell.height);
        let lines = self.scrolled.trunc();
        if lines != 0. {
            self.scrolled -= lines;
            self.term.scroll_viewport(ScrollViewport::Delta(-(lines as isize)));
            cx.notify();
        }
    }

    /// Reads the screen into spans: one per run of cells that look the same.
    fn frame(&mut self, focused: bool) -> Frame {
        let (mut rows, mut cursor) = (Vec::new(), None);
        let Ok(snap) = self.render.update(&self.term) else { return Frame { rows, cursor, cell: self.cell } };
        let colors = snap.colors().ok();
        let hsla = |c: RgbColor| -> Hsla { rgb(u32::from(c.r) << 16 | u32::from(c.g) << 8 | u32::from(c.b)).into() };
        let default_fg = colors.as_ref().map(|c| hsla(c.foreground)).unwrap_or_else(theme::ink);
        let default_bg = colors.as_ref().map(|c| hsla(c.background)).unwrap_or_else(theme::background);
        if let Ok(c) = snap.cursor()
            && c.visible && let Some(v) = c.viewport {
                cursor = Some((v.x, v.y, focused));
            }
        if let Ok(mut it) = self.rows.update(&snap) {
            while let Some(row) = it.next() {
                let mut spans: Vec<Span> = Vec::new();
                let Ok(mut cells) = self.cells.update(row) else { rows.push(spans); continue };
                let mut col = 0u16;
                while let Some(cell) = cells.next() {
                    let mut text = String::new();
                    cell.graphemes_utf8(&mut text).ok();
                    if text.is_empty() { text.push(' ') }
                    let style = if cell.has_styling().unwrap_or(false) { cell.style().ok() } else { None };
                    let mut fg = cell.fg_color().ok().flatten().map(hsla).unwrap_or(default_fg);
                    let mut bg = cell.bg_color().ok().flatten().map(hsla);
                    let (mut bold, mut italic, mut underline) = (false, false, false);
                    if let Some(s) = &style {
                        bold = s.bold;
                        italic = s.italic;
                        underline = s.underline != Underline::None;
                        if s.faint { fg = fg.opacity(0.6) }
                        if s.inverse {
                            let back = bg.unwrap_or(default_bg);
                            bg = Some(fg);
                            fg = back;
                        }
                        if s.invisible { fg = bg.unwrap_or(default_bg) }
                    }
                    if cell.is_selected().unwrap_or(false) {
                        bg = Some(theme::selected());
                        fg = theme::ink();
                    }
                    match spans.last_mut() {
                        Some(s) if s.fg == fg && s.bg == bg && s.bold == bold && s.italic == italic
                            && s.underline == underline => s.text.push_str(&text),
                        _ => spans.push(Span { col, text, fg, bg, bold, italic, underline }),
                    }
                    col += 1;
                }
                rows.push(spans);
            }
        }
        snap.clean().ok();
        Frame { rows, cursor, cell: self.cell }
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let font = font(FONT);
        let font_size = px(FONT_SIZE);
        let id = window.text_system().resolve_font(&font);
        let width = window.text_system().advance(id, font_size, 'm').map(|s| s.width).unwrap_or(px(8.));
        self.cell = size(width, (font_size * LINE_HEIGHT).round());
        let frame = self.frame(self.focus.is_focused(window));
        let bounds = self.bounds.clone();
        let entity = cx.entity().downgrade();
        let cell = self.cell;
        let current = self.size;
        div().id("terminal").size_full().bg(theme::background()).track_focus(&self.focus).cursor_text()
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
                move |b, _, window, cx| paint(b, frame, font, font_size, window, cx),
            ).size_full())
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn paint(b: Bounds<Pixels>, frame: Frame, base: Font, font_size: Pixels, window: &mut Window, cx: &mut App) {
    let cell = frame.cell;
    for (y, spans) in frame.rows.iter().enumerate() {
        let top = b.origin.y + cell.height * y as f32;
        for s in spans {
            let left = b.origin.x + cell.width * f32::from(s.col);
            let cols = s.text.chars().count() as f32;
            if let Some(bg) = s.bg {
                window.paint_quad(fill(Bounds::new(point(left, top), size(cell.width * cols, cell.height)), bg));
            }
            if s.text.trim().is_empty() { continue }
            let mut font = base.clone();
            if s.bold { font.weight = FontWeight::BOLD }
            if s.italic { font.style = FontStyle::Italic }
            let run = TextRun {
                len: s.text.len(), font, color: s.fg, background_color: None,
                underline: s.underline.then(|| UnderlineStyle { thickness: px(1.), color: Some(s.fg), wavy: false }),
                strikethrough: None,
            };
            let line = window.text_system().shape_line(s.text.clone().into(), font_size, &[run], Some(cell.width));
            line.paint(point(left, top), cell.height, TextAlign::Left, None, window, cx).ok();
        }
    }
    if let Some((x, y, focused)) = frame.cursor {
        let at = Bounds::new(point(b.origin.x + cell.width * f32::from(x), b.origin.y + cell.height * f32::from(y)), cell);
        let color = theme::c(0xf5e0dc);
        if focused {
            window.paint_quad(fill(at, color.opacity(0.7)));
        } else {
            window.paint_quad(outline(at, color, BorderStyle::Solid));
        }
    }
}

/// GPUI's key name to ghostty's physical key code.
fn key_code(name: &str) -> Option<Key> {
    let one = |c: char| -> Option<Key> {
        let k = match c {
            'a'..='z' => 20 + (c as i32 - 'a' as i32),
            '0'..='9' => 6 + (c as i32 - '0' as i32),
            '`' => 1, '\\' => 2, '[' => 3, ']' => 4, ',' => 5, '=' => 16, '-' => 46, '.' => 47,
            '\'' => 48, ';' => 49, '/' => 50,
            _ => return None,
        };
        Key::try_from(k).ok()
    };
    Some(match name {
        "enter" => Key::Enter, "backspace" => Key::Backspace, "tab" => Key::Tab, "escape" => Key::Escape,
        "space" => Key::Space, "delete" => Key::Delete, "insert" => Key::Insert, "home" => Key::Home,
        "end" => Key::End, "pageup" => Key::PageUp, "pagedown" => Key::PageDown, "up" => Key::ArrowUp,
        "down" => Key::ArrowDown, "left" => Key::ArrowLeft, "right" => Key::ArrowRight,
        f if f.len() > 1 && f.starts_with('f') && f[1..].parse::<i32>().is_ok_and(|n| (1..=12).contains(&n)) =>
            Key::try_from(120 + f[1..].parse::<i32>().unwrap()).ok()?,
        _ if name.chars().count() == 1 => one(name.chars().next()?)?,
        _ => return None,
    })
}
