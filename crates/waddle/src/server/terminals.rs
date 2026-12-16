//! Server-side `ghostty-vt` terminal hub: owns one `ghostty_vt::Terminal` + `hc::Attach` per
//! active terminal pane, handles PTY replies locally, encodes client keys and mouse reports, keeps
//! the mouse selection, and streams dirty-row `TermFrame`s to subscribed clients.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ghostty_vt::key::{self, Key, Mods};
use ghostty_vt::mouse;
use ghostty_vt::render::{CellIterator, ImageIterator, RowIterator};
use ghostty_vt::screen::Screen;
use ghostty_vt::selection::gesture::{
    Autoscroll, AutoscrollTickEvent, DragEvent, Geometry, Gesture, PressEvent, ReleaseEvent,
};
use ghostty_vt::selection::{FormatOptions, Selection};
use ghostty_vt::style::{Palette, RgbColor, Underline};
use ghostty_vt::terminal::{Mode, Point as GridPoint, PointCoordinate, ScrollViewport};
use ghostty_vt::{Event, RenderState, Terminal, TerminalOptions};
use waddle_protocol::terminal::{
    FLAG_BOLD, FLAG_FAINT, FLAG_ITALIC, FLAG_UNDERLINE, Rgb, TermFrame, TermKeyEvent, TermMods,
    TermMouseAction, TermMouseButton, TermPointer, TermSelect, TermSpan,
};
use waddle_protocol::wire::ServerMsg;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;

use super::term_images::{self, CELL, ClientImages, Placed};
use crate::attach::{Attach, Incoming};

const SCROLLBACK: usize = 20 << 20;

pub type ClientId = u64;
pub type ClientSink = UnboundedSender<ServerMsg>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalPalette {
    pub background: u32,
    pub foreground: u32,
    pub selection: u32,
    pub cursor: u32,
    pub ansi: [u32; 16],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalTheme {
    pub pane: u32,
    pub text: u32,
    pub palette: Option<TerminalPalette>,
}

impl TerminalTheme {
    pub fn from_theme_json(v: &Value, default_pane: u32, default_text: u32) -> Self {
        let hex = |x: &Value| -> Option<u32> {
            let s = x.as_str()?.strip_prefix('#')?;
            (s.len() == 6).then(|| u32::from_str_radix(s, 16).ok()).flatten()
        };
        let pane = v.get("pane").and_then(hex).unwrap_or(default_pane);
        let text = v.get("text").and_then(hex).unwrap_or(default_text);
        let t = &v["terminal"];
        let ansi: Vec<u32> = t["ansi"].as_array().into_iter().flatten().filter_map(hex).collect();
        let palette = (|| Some(TerminalPalette {
            background: hex(&t["background"])?,
            foreground: hex(&t["foreground"])?,
            selection: hex(&t["selection"])?,
            cursor: hex(&t["cursor"])?,
            ansi: ansi.try_into().ok()?,
        }))();
        Self { pane, text, palette }
    }
}

enum TermCmd {
    Subscribe { client: ClientId, sink: ClientSink, cols: u16, rows: u16 },
    Unsubscribe { client: ClientId },
    Key { client: ClientId, event: TermKeyEvent },
    Paste { client: ClientId, text: String },
    Resize { client: ClientId, cols: u16, rows: u16 },
    Scroll { client: ClientId, delta: i32 },
    Copy { client: ClientId, range: Option<((u16, u32), (u16, u32))> },
    Select { client: ClientId, step: TermSelect, pointer: TermPointer },
    SelectAll,
    Mouse { client: ClientId, action: TermMouseAction, button: Option<TermMouseButton>, mods: TermMods, pointer: TermPointer },
    SetTheme(TerminalTheme),
    Shutdown,
}

struct TermHandle {
    cmd: async_channel::Sender<TermCmd>,
    attached: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    /// The title the program last set (OSC 0/2), empty until it sets one.
    title: Arc<Mutex<String>>,
    subscribers: HashMap<ClientId, ()>,
}

pub struct TerminalHub {
    terms: HashMap<String, TermHandle>,
    theme: TerminalTheme,
    on_ended: Arc<dyn Fn() + Send + Sync>,
    rt: tokio::runtime::Handle,
}

impl TerminalHub {
    pub fn new(theme: TerminalTheme, on_ended: Arc<dyn Fn() + Send + Sync>, rt: tokio::runtime::Handle) -> Self {
        Self { terms: HashMap::new(), theme, on_ended, rt }
    }

    pub fn set_theme(&mut self, theme: TerminalTheme) {
        if self.theme == theme { return }
        self.theme = theme.clone();
        for h in self.terms.values() {
            h.cmd.try_send(TermCmd::SetTheme(theme.clone())).ok();
        }
    }

    pub fn attach(&mut self, address: String, client: ClientId, sink: ClientSink, cols: u16, rows: u16) {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let handle = self.terms.entry(address.clone()).or_insert_with(|| {
            let (tx, rx) = async_channel::unbounded();
            let attached = Arc::new(AtomicBool::new(false));
            let closed = Arc::new(AtomicBool::new(false));
            let title = Arc::new(Mutex::new(String::new()));
            spawn_terminal_actor(
                address,
                cols,
                rows,
                self.theme.clone(),
                rx,
                attached.clone(),
                closed.clone(),
                title.clone(),
                self.on_ended.clone(),
                self.rt.clone(),
            );
            TermHandle { cmd: tx, attached, closed, title, subscribers: HashMap::new() }
        });
        handle.subscribers.insert(client, ());
        handle.cmd.try_send(TermCmd::Subscribe { client, sink, cols, rows }).ok();
    }

    pub fn detach(&mut self, address: &str, client: ClientId) {
        if let Some(h) = self.terms.get_mut(address) {
            h.subscribers.remove(&client);
            h.cmd.try_send(TermCmd::Unsubscribe { client }).ok();
        }
    }

    pub fn disconnect(&mut self, client: ClientId) {
        for h in self.terms.values_mut() {
            if h.subscribers.remove(&client).is_some() {
                h.cmd.try_send(TermCmd::Unsubscribe { client }).ok();
            }
        }
    }

    fn send(&self, address: &str, cmd: TermCmd) {
        if let Some(h) = self.terms.get(address) {
            h.cmd.try_send(cmd).ok();
        }
    }

    pub fn key(&self, address: &str, client: ClientId, event: TermKeyEvent) {
        self.send(address, TermCmd::Key { client, event });
    }

    pub fn paste(&self, address: &str, client: ClientId, text: String) {
        self.send(address, TermCmd::Paste { client, text });
    }

    pub fn resize(&self, address: &str, client: ClientId, cols: u16, rows: u16) {
        self.send(address, TermCmd::Resize { client, cols: cols.max(1), rows: rows.max(1) });
    }

    pub fn scroll(&self, address: &str, client: ClientId, delta: i32) {
        self.send(address, TermCmd::Scroll { client, delta });
    }

    pub fn copy(&self, address: &str, client: ClientId, range: Option<((u16, u32), (u16, u32))>) {
        self.send(address, TermCmd::Copy { client, range });
    }

    pub fn select(&self, address: &str, client: ClientId, step: TermSelect, pointer: TermPointer) {
        self.send(address, TermCmd::Select { client, step, pointer });
    }

    pub fn select_all(&self, address: &str) {
        self.send(address, TermCmd::SelectAll);
    }

    pub fn mouse(
        &self,
        address: &str,
        client: ClientId,
        action: TermMouseAction,
        button: Option<TermMouseButton>,
        mods: TermMods,
        pointer: TermPointer,
    ) {
        self.send(address, TermCmd::Mouse { client, action, button, mods, pointer });
    }

    /// `(closed, attached)` status for `settle_panes`.
    pub fn status(&self, address: &str) -> Option<(bool, bool)> {
        self.terms.get(address).map(|h| (h.closed.load(Ordering::Relaxed), h.attached.load(Ordering::Relaxed)))
    }

    /// The title the program in `address` last set, for terminals a pane shows or a client has open.
    pub fn title(&self, address: &str) -> Option<String> {
        let title = self.terms.get(address)?.title.lock().ok()?.clone();
        (!title.is_empty()).then_some(title)
    }

    /// Shuts down terminal actors that are neither shown in `keep_addresses` nor subscribed to.
    pub fn retain(&mut self, keep_addresses: &[String]) {
        self.terms.retain(|addr, h| {
            let keep = !h.subscribers.is_empty() || keep_addresses.iter().any(|a| a == addr);
            if !keep { h.cmd.try_send(TermCmd::Shutdown).ok(); }
            keep
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_terminal_actor(
    address: String,
    initial_cols: u16,
    initial_rows: u16,
    mut theme: TerminalTheme,
    cmd_rx: async_channel::Receiver<TermCmd>,
    attached_flag: Arc<AtomicBool>,
    closed_flag: Arc<AtomicBool>,
    shared_title: Arc<Mutex<String>>,
    on_ended: Arc<dyn Fn() + Send + Sync>,
    rt: tokio::runtime::Handle,
) {
    std::thread::spawn(move || {
        term_images::install_png_decoder();
        let Ok(mut term) = Terminal::new(TerminalOptions {
            cols: initial_cols,
            rows: initial_rows,
            max_scrollback: SCROLLBACK,
        }) else {
            closed_flag.store(true, Ordering::Relaxed);
            on_ended();
            return;
        };
        term.resize(initial_cols, initial_rows, CELL.0, CELL.1).ok();
        term.set_kitty_image_storage_limit(term_images::STORAGE_LIMIT).ok();
        let base_palette = term.default_color_palette().ok();
        let Ok(mut viewer) = Viewer::new() else { return };
        let Ok(mut encoder) = key::Encoder::new() else { return };
        let Ok(mut mouse_encoder) = mouse::Encoder::new() else { return };
        let Ok(mut selector) = Selector::new() else { return };
        // Buttons pressed in the program, for its drag reports.
        let mut pressed: Vec<TermMouseButton> = Vec::new();

        apply_theme(&mut term, base_palette, &theme);

        let mut title = String::new();
        let mut size = (initial_cols, initial_rows);
        let mut subscribers: HashMap<ClientId, ClientSink> = HashMap::new();
        let mut leader: Option<ClientId> = None;
        let mut last_rows: Vec<Vec<TermSpan>> = Vec::new();

        let (mut attach, incoming_rx) = match Attach::open(&address, initial_cols, initial_rows) {
            Ok((a, rx)) => {
                attached_flag.store(true, Ordering::Relaxed);
                (Some(a), Some(rx))
            }
            Err(e) => {
                title = e;
                closed_flag.store(true, Ordering::Relaxed);
                on_ended();
                (None, None)
            }
        };

        let emit_address = address.clone();
        let emit_frame = move |term: &mut Terminal,
                          viewer: &mut Viewer,
                          theme: &TerminalTheme,
                          last_rows: &mut Vec<Vec<TermSpan>>,
                          subscribers: &mut HashMap<ClientId, ClientSink>,
                          size: (u16, u16),
                          title: &str,
                          closed: bool,
                          full: bool,
                          only: Option<ClientId>| {
            let Snap { rows, cursor, wrapped, selection, images } = snapshot(term, viewer, theme);
            let rows_patch: Vec<(u16, Vec<TermSpan>)> = if full || rows.len() != last_rows.len() {
                rows.iter().enumerate().map(|(i, r)| (i as u16, r.clone())).collect()
            } else {
                rows.iter()
                    .enumerate()
                    .filter(|(i, r)| last_rows.get(*i) != Some(*r))
                    .map(|(i, r)| (i as u16, r.clone()))
                    .collect()
            };
            let is_full = full || rows.len() != last_rows.len();
            if only.is_none() {
                *last_rows = rows;
            }
            let (images, forget_images) = viewer.images.frame(term, &emit_address, images, subscribers, only, is_full);
            let frame = TermFrame {
                address: emit_address.clone(),
                cols: size.0,
                rows: size.1,
                title: title.to_string(),
                closed,
                full: is_full,
                cursor,
                rows_patch,
                wrapped,
                selection,
                mouse_tracking: term.is_mouse_tracking().unwrap_or(false),
                images,
                forget_images,
            };
            if let Some(cid) = only {
                if let Some(sink) = subscribers.get(&cid) {
                    let _ = sink.send(ServerMsg::TermFrame(frame));
                }
            } else {
                subscribers.retain(|_, sink| sink.send(ServerMsg::TermFrame(frame.clone())).is_ok());
            }
        };

        rt.block_on(async move {
            let mut incoming_rx = incoming_rx;
            loop {
                enum Next {
                    Cmd(TermCmd),
                    Inc(Incoming),
                    Done,
                }
                let next = match &incoming_rx {
                    Some(rx) => tokio::select! {
                        c = cmd_rx.recv() => match c { Ok(c) => Next::Cmd(c), Err(_) => Next::Done },
                        m = rx.recv() => match m { Ok(m) => Next::Inc(m), Err(_) => Next::Inc(Incoming::Closed) },
                    },
                    None => match cmd_rx.recv().await {
                        Ok(c) => Next::Cmd(c),
                        Err(_) => Next::Done,
                    },
                };
                match next {
                    Next::Done => break,
                    Next::Inc(first) => {
                        let mut batch = vec![first];
                        if let Some(rx) = &incoming_rx {
                            while let Ok(more) = rx.try_recv() { batch.push(more) }
                        }
                        let mut resized = false;
                        for msg in batch {
                            match msg {
                                Incoming::Bytes(bytes) => {
                                    term.vt_write(&bytes);
                                    for ev in term.events().collect::<Vec<_>>() {
                                        match ev {
                                            Event::PtyWrite(reply) => {
                                                if let Some(a) = &attach { a.reply(&reply) }
                                            }
                                            Event::TitleChanged(t) => {
                                                if let Ok(mut shared) = shared_title.lock() {
                                                    shared.clone_from(&t);
                                                }
                                                title = t;
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                                Incoming::Size(cols, rows) => {
                                    let cols = cols.max(1);
                                    let rows = rows.max(1);
                                    if size != (cols, rows) {
                                        size = (cols, rows);
                                        term.resize(cols, rows, CELL.0, CELL.1).ok();
                                        resized = true;
                                    }
                                }
                                Incoming::Closed => {
                                    incoming_rx = None;
                                    attach = None;
                                    if !closed_flag.swap(true, Ordering::Relaxed) {
                                        on_ended();
                                    }
                                }
                            }
                        }
                        let closed = closed_flag.load(Ordering::Relaxed);
                        emit_frame(
                            &mut term, &mut viewer, &theme,
                            &mut last_rows, &mut subscribers, size, &title, closed, resized, None,
                        );
                    }
                    Next::Cmd(cmd) => match cmd {
                        TermCmd::Shutdown => break,
                        TermCmd::Subscribe { client, sink, cols, rows } => {
                            subscribers.insert(client, sink);
                            viewer.images.reset(client);
                            leader = Some(client);
                            let mut resized = false;
                            if size != (cols, rows) && attach.is_some() {
                                size = (cols, rows);
                                term.resize(cols, rows, CELL.0, CELL.1).ok();
                                if let Some(a) = &attach { a.resize(cols, rows) }
                                resized = true;
                            }
                            let closed = closed_flag.load(Ordering::Relaxed);
                            if resized {
                                emit_frame(
                                    &mut term, &mut viewer, &theme,
                                    &mut last_rows, &mut subscribers, size, &title, closed, true, None,
                                );
                            } else {
                                emit_frame(
                                    &mut term, &mut viewer, &theme,
                                    &mut last_rows, &mut subscribers, size, &title, closed, true, Some(client),
                                );
                            }
                        }
                        TermCmd::Unsubscribe { client } => {
                            subscribers.remove(&client);
                            if leader == Some(client) {
                                leader = subscribers.keys().next().copied();
                            }
                        }
                        TermCmd::Key { client, event } => {
                            leader = Some(client);
                            let bytes = encode_key(&mut encoder, &term, &event);
                            if !bytes.is_empty() {
                                term.scroll_viewport(ScrollViewport::Bottom);
                                if let Some(a) = &attach { a.input(&bytes) }
                                if clear_selection(&term) {
                                    let closed = closed_flag.load(Ordering::Relaxed);
                                    emit_frame(
                                        &mut term, &mut viewer, &theme,
                                        &mut last_rows, &mut subscribers, size, &title, closed, false, None,
                                    );
                                }
                            }
                        }
                        TermCmd::Paste { client, text } => {
                            leader = Some(client);
                            let text = text.replace("\r\n", "\r").replace('\n', "\r");
                            let out = if term.mode(Mode::BRACKETED_PASTE).unwrap_or(false) {
                                let text = text.replace("\x1b[201~", "");
                                format!("\x1b[200~{text}\x1b[201~").into_bytes()
                            } else {
                                text.into_bytes()
                            };
                            if !out.is_empty() {
                                term.scroll_viewport(ScrollViewport::Bottom);
                                if let Some(a) = &attach { a.input(&out) }
                                if clear_selection(&term) {
                                    let closed = closed_flag.load(Ordering::Relaxed);
                                    emit_frame(
                                        &mut term, &mut viewer, &theme,
                                        &mut last_rows, &mut subscribers, size, &title, closed, false, None,
                                    );
                                }
                            }
                        }
                        TermCmd::Resize { client, cols, rows } => {
                            if leader.is_none() { leader = Some(client) }
                            if leader == Some(client) && size != (cols, rows) && attach.is_some() {
                                size = (cols, rows);
                                term.resize(cols, rows, CELL.0, CELL.1).ok();
                                if let Some(a) = &attach { a.resize(cols, rows) }
                                let closed = closed_flag.load(Ordering::Relaxed);
                                emit_frame(
                                    &mut term, &mut viewer, &theme,
                                    &mut last_rows, &mut subscribers, size, &title, closed, true, None,
                                );
                            }
                        }
                        TermCmd::Scroll { client, delta } => {
                            leader = Some(client);
                            if delta != 0 && term.active_screen().ok() == Some(Screen::Alternate) {
                                // The alternate screen has no scrollback: the wheel moves through
                                // the program instead, as arrow keys.
                                let key = if delta < 0 { "up" } else { "down" };
                                let event = TermKeyEvent { key: key.into(), key_char: None, mods: TermMods::default(), is_held: false };
                                let bytes = encode_key(&mut encoder, &term, &event).repeat(delta.unsigned_abs() as usize);
                                if let Some(a) = &attach { a.input(&bytes) }
                            } else if delta != 0 {
                                term.scroll_viewport(ScrollViewport::Delta(delta as isize));
                                let closed = closed_flag.load(Ordering::Relaxed);
                                emit_frame(
                                    &mut term, &mut viewer, &theme,
                                    &mut last_rows, &mut subscribers, size, &title, closed, true, None,
                                );
                            }
                        }
                        TermCmd::Copy { client, range } => {
                            let at = |(x, y)| GridPoint::Viewport(PointCoordinate { x, y });
                            let text = match range {
                                Some((from, to)) => {
                                    let (Ok(a), Ok(b)) = (term.grid_ref(at(from)), term.grid_ref(at(to))) else { continue };
                                    term.set_selection(Some(&Selection::new(a, b, false))).ok();
                                    let text = selection_text(&term);
                                    term.set_selection(None).ok();
                                    text
                                }
                                None => selection_text(&term),
                            };
                            if let (Some(text), Some(sink)) = (text, subscribers.get(&client)) {
                                let _ = sink.send(ServerMsg::TermClipboard { address: address.clone(), text });
                            }
                        }
                        TermCmd::Select { client, step, pointer } => {
                            leader = Some(client);
                            selector.step(&term, step, pointer, size);
                            if step == TermSelect::Release
                                && let (Some(text), Some(sink)) = (selection_text(&term), subscribers.get(&client))
                            {
                                let _ = sink.send(ServerMsg::TermClipboard { address: address.clone(), text });
                            }
                            let closed = closed_flag.load(Ordering::Relaxed);
                            emit_frame(
                                &mut term, &mut viewer, &theme,
                                &mut last_rows, &mut subscribers, size, &title, closed, false, None,
                            );
                        }
                        TermCmd::SelectAll => {
                            if let Ok(Some(all)) = term.select_all() {
                                term.set_selection(Some(&all)).ok();
                            }
                            let closed = closed_flag.load(Ordering::Relaxed);
                            emit_frame(
                                &mut term, &mut viewer, &theme,
                                &mut last_rows, &mut subscribers, size, &title, closed, false, None,
                            );
                        }
                        TermCmd::Mouse { client, action, button, mods, pointer } => {
                            leader = Some(client);
                            let wheel = matches!(button, Some(TermMouseButton::WheelUp | TermMouseButton::WheelDown | TermMouseButton::WheelLeft | TermMouseButton::WheelRight));
                            match (action, button) {
                                (TermMouseAction::Press, Some(b)) if !wheel => pressed.push(b),
                                (TermMouseAction::Release, Some(b)) => pressed.retain(|p| *p != b),
                                _ => {}
                            }
                            let bytes = encode_mouse(&mut mouse_encoder, &term, action, button, mods, pointer, size, !pressed.is_empty());
                            if !bytes.is_empty() && let Some(a) = &attach { a.input(&bytes) }
                            // The program took the click: an old selection ends, so a copy can't repeat it.
                            if action == TermMouseAction::Press && !wheel && clear_selection(&term) {
                                let closed = closed_flag.load(Ordering::Relaxed);
                                emit_frame(
                                    &mut term, &mut viewer, &theme,
                                    &mut last_rows, &mut subscribers, size, &title, closed, false, None,
                                );
                            }
                        }
                        TermCmd::SetTheme(next_theme) => {
                            theme = next_theme;
                            apply_theme(&mut term, base_palette, &theme);
                            let closed = closed_flag.load(Ordering::Relaxed);
                            emit_frame(
                                &mut term, &mut viewer, &theme,
                                &mut last_rows, &mut subscribers, size, &title, closed, true, None,
                            );
                        }
                    },
                }
            }
        });
    });
}

fn to_rgb(c: u32) -> RgbColor {
    RgbColor { r: (c >> 16) as u8, g: (c >> 8) as u8, b: c as u8 }
}

fn to_proto_rgb(c: RgbColor) -> Rgb {
    Rgb { r: c.r, g: c.g, b: c.b }
}

fn apply_theme(term: &mut Terminal, base_palette: Option<Palette>, theme: &TerminalTheme) {
    let pane = to_rgb(theme.pane);
    let palette = base_palette.map(|mut p| {
        if let Some(tc) = &theme.palette {
            for (i, c) in tc.ansi.iter().enumerate() { p.0[i] = to_rgb(*c) }
        }
        p
    });
    term.set_default_bg_color(Some(theme.palette.as_ref().map_or(pane, |tc| to_rgb(tc.background)))).ok();
    term.set_default_fg_color(theme.palette.as_ref().map(|tc| to_rgb(tc.foreground))).ok();
    term.set_default_cursor_color(theme.palette.as_ref().map(|tc| to_rgb(tc.cursor))).ok();
    term.set_default_color_palette(palette).ok();
}

/// The viewport as `TermFrame` carries it.
#[derive(Default)]
struct Snap {
    rows: Vec<Vec<TermSpan>>,
    cursor: Option<(u16, u16)>,
    wrapped: Vec<u16>,
    selection: Vec<(u16, u16, u16)>,
    images: Vec<Placed>,
}

/// What `snapshot` reads the terminal with, and the images clients have been sent.
struct Viewer {
    render: RenderState,
    rows_it: RowIterator,
    cells_it: CellIterator,
    images_it: ImageIterator,
    images: ClientImages,
}

impl Viewer {
    fn new() -> ghostty_vt::error::Result<Self> {
        Ok(Self {
            render: RenderState::new()?,
            rows_it: RowIterator::new()?,
            cells_it: CellIterator::new()?,
            images_it: ImageIterator::new()?,
            images: ClientImages::default(),
        })
    }
}

/// A kitty graphics Unicode placeholder: the cell shows part of an image instead of text.
const IMAGE_PLACEHOLDER: char = '\u{10EEEE}';

fn snapshot(term: &Terminal, viewer: &mut Viewer, theme: &TerminalTheme) -> Snap {
    let mut out = Snap::default();
    let Snap { rows, cursor, wrapped, selection, images } = &mut out;
    let Viewer { render, rows_it, cells_it, images_it, .. } = viewer;
    let Ok(snap) = render.update(term) else { return out };
    let colors = snap.colors().ok();
    let default_fg = colors.as_ref().map(|c| to_proto_rgb(c.foreground)).unwrap_or_else(|| to_proto_rgb(to_rgb(theme.text)));
    let default_bg = colors.as_ref().map(|c| to_proto_rgb(c.background)).unwrap_or_else(|| to_proto_rgb(to_rgb(theme.pane)));
    if let Ok(c) = snap.cursor()
        && c.visible && let Some(v) = c.viewport
    {
        *cursor = Some((v.x, v.y));
    }
    if let Ok(mut it) = rows_it.update(&snap) {
        while let Some(row) = it.next() {
            let y = rows.len() as u16;
            if row.raw_row().and_then(|r| r.is_wrapped()).unwrap_or(false) {
                wrapped.push(y);
            }
            if let Ok(Some(sel)) = row.selection() {
                selection.push((y, sel.start_x, sel.end_x));
            }
            let mut spans: Vec<TermSpan> = Vec::new();
            let Ok(mut cells) = cells_it.update(row) else { rows.push(spans); continue };
            let mut col = 0u16;
            while let Some(cell) = cells.next() {
                let mut text = String::new();
                cell.graphemes_utf8(&mut text).ok();
                if text.is_empty() { text.push(' ') }
                // The placeholder's colors and diacritics encode the image; the image is drawn instead.
                let placeholder = text.starts_with(IMAGE_PLACEHOLDER);
                if placeholder { text = " ".into() }
                let style = if cell.has_styling().unwrap_or(false) && !placeholder { cell.style().ok() } else { None };
                let mut fg = cell.fg_color().ok().flatten().map(to_proto_rgb).unwrap_or(default_fg);
                let mut bg = cell.bg_color().ok().flatten().map(to_proto_rgb);
                let mut flags = 0u8;
                if let Some(s) = &style {
                    if s.bold { flags |= FLAG_BOLD }
                    if s.italic { flags |= FLAG_ITALIC }
                    if s.underline != Underline::None { flags |= FLAG_UNDERLINE }
                    if s.faint { flags |= FLAG_FAINT }
                    if s.inverse {
                        let back = bg.unwrap_or(default_bg);
                        bg = Some(fg);
                        fg = back;
                    }
                    if s.invisible { fg = bg.unwrap_or(default_bg) }
                }
                let link = cell.raw_cell().and_then(|c| c.has_hyperlink()).unwrap_or(false)
                    .then(|| hyperlink_uri(term, col, y))
                    .flatten();
                match spans.last_mut() {
                    Some(s) if s.fg == fg && s.bg == bg && s.flags == flags && s.link == link => s.text.push_str(&text),
                    _ => spans.push(TermSpan { col, text, fg, bg, flags, link }),
                }
                col += 1;
            }
            rows.push(spans);
        }
    }
    *images = term_images::placements(images_it, &snap);
    snap.clean().ok();
    out
}

fn hyperlink_uri(term: &Terminal, x: u16, y: u16) -> Option<String> {
    let cell = term.grid_ref(GridPoint::Viewport(PointCoordinate { x, y: u32::from(y) })).ok()?;
    let mut buf = vec![0u8; 512];
    let len = match cell.hyperlink_uri(&mut buf) {
        Err(ghostty_vt::Error::OutOfSpace { required }) => {
            buf.resize(required, 0);
            cell.hyperlink_uri(&mut buf).ok()?
        }
        r => r.ok()?,
    };
    (len > 0).then(|| String::from_utf8_lossy(&buf[..len]).into_owned())
}

fn selection_text(term: &Terminal) -> Option<String> {
    let opts = FormatOptions::new().with_unwrap(true).with_trim(true);
    let bytes = term.format_selection_alloc(opts).ok()??;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    (!text.is_empty()).then_some(text)
}

/// Clears the selection; returns whether there was one.
fn clear_selection(term: &Terminal) -> bool {
    let had = term.selection().ok().flatten().is_some();
    if had {
        term.set_selection(None).ok();
    }
    had
}

/// Ghostty takes the cell width as a whole number: at fractional cell sizes "the middle of a cell"
/// lands in the wrong place, so positions and geometry go in 1/64 px (as in herdr-app).
const SUBPIXEL: f32 = 64.;

/// The viewport cell under `p`, clamped to the grid.
fn pointer_cell(p: TermPointer, (cols, rows): (u16, u16)) -> (u16, u16) {
    let col = (p.x / p.cell_width.max(1.)).floor().max(0.) as u16;
    let row = (p.y / p.cell_height.max(1.)).floor().max(0.) as u16;
    (col.min(cols.saturating_sub(1)), row.min(rows.saturating_sub(1)))
}

/// Mouse selection through Ghostty's gesture state machine: click counting (word, line),
/// granular drags, and autoscroll past the viewport's top and bottom.
struct Selector {
    gesture: Gesture,
    press: PressEvent,
    drag: DragEvent,
    release: ReleaseEvent,
    tick: AutoscrollTickEvent,
    /// The client counts clicks with the platform's double-click rules, so presses get a stand-in
    /// clock: repeats 1 ms apart, new clicks an hour apart.
    clock: Duration,
    /// This drag began with Shift+click on a selection: it moves that selection's end.
    extending: bool,
}

impl Selector {
    fn new() -> ghostty_vt::error::Result<Self> {
        let mut press = PressEvent::new()?;
        press.set_repeat_interval(Duration::from_millis(500))?.set_repeat_distance(f64::MAX)?;
        Ok(Self {
            gesture: Gesture::new()?,
            press,
            drag: DragEvent::new()?,
            release: ReleaseEvent::new()?,
            tick: AutoscrollTickEvent::new()?,
            clock: Duration::ZERO,
            extending: false,
        })
    }

    /// Applies one gesture step to the terminal's selection.
    fn step(&mut self, term: &Terminal, step: TermSelect, p: TermPointer, size: (u16, u16)) {
        let (col, row) = pointer_cell(p, size);
        let viewport = PointCoordinate { x: col, y: u32::from(row) };
        let Ok(cell) = term.grid_ref(GridPoint::Viewport(viewport)) else { return };
        let (x, y) = (f64::from(p.x * SUBPIXEL), f64::from(p.y * SUBPIXEL));
        let geometry = Geometry {
            columns: u32::from(size.0.max(1)),
            cell_width: ((p.cell_width * SUBPIXEL).round() as u32).max(1),
            padding_left: 0,
            screen_height: ((p.cell_height * f32::from(size.1) * SUBPIXEL).round() as u32).max(1),
        };
        match step {
            TermSelect::Press { clicks, extend } => {
                self.extending = extend && term.selection().ok().flatten().is_some();
                if self.extending {
                    self.gesture.reset(term);
                    extend_selection(term, cell);
                    return;
                }
                self.clock += if clicks > 1 { Duration::from_millis(1) } else { Duration::from_secs(3600) };
                let Ok(press) = self.press.set_position(x, y).and_then(|e| e.set_time(self.clock)) else { return };
                let selection = press.apply(&mut self.gesture, term, cell).ok().flatten();
                term.set_selection(selection.as_ref()).ok();
            }
            TermSelect::Drag if self.extending => extend_selection(term, cell),
            TermSelect::Drag => {
                let Ok(drag) = self.drag.set_position(x, y) else { return };
                if let Ok(Some(selection)) = drag.apply(&mut self.gesture, term, cell, geometry) {
                    term.set_selection(Some(&selection)).ok();
                }
                // One row per drag event past the edge; the client repeats drags while it's held there.
                if self.gesture.autoscroll(term).is_ok_and(|a| a != Autoscroll::None)
                    && let Ok(tick) = self.tick.set_position(x, y)
                    && let Ok(Some(selection)) = tick.apply(&mut self.gesture, term, viewport, geometry)
                {
                    term.set_selection(Some(&selection)).ok();
                }
            }
            TermSelect::Release => {
                self.extending = false;
                self.release.apply(&mut self.gesture, term, Some(cell)).ok();
            }
        }
    }
}

/// Moves the selection's end to `end`, keeping its start (Shift+click).
fn extend_selection<'t>(term: &'t Terminal, end: ghostty_vt::screen::GridRef<'t>) {
    if let Ok(Some(selection)) = term.selection() {
        term.set_selection(Some(&Selection::new(selection.start(), end, false))).ok();
    }
}

#[allow(clippy::too_many_arguments)]
fn encode_mouse(
    encoder: &mut mouse::Encoder,
    term: &Terminal,
    action: TermMouseAction,
    button: Option<TermMouseButton>,
    mods: TermMods,
    p: TermPointer,
    (cols, rows): (u16, u16),
    any_pressed: bool,
) -> Vec<u8> {
    let Ok(mut event) = mouse::Event::new() else { return vec![] };
    // The encoder takes whole-pixel cells: the position is scaled to rounded cells, so at a
    // fractional cell width it stays in the cell it's over.
    let (cw, ch) = (p.cell_width.round().max(1.), p.cell_height.round().max(1.));
    let mut m = Mods::empty();
    if mods.shift { m |= Mods::SHIFT }
    if mods.ctrl { m |= Mods::CTRL }
    if mods.alt { m |= Mods::ALT }
    event
        .set_action(match action {
            TermMouseAction::Press => mouse::Action::Press,
            TermMouseAction::Release => mouse::Action::Release,
            TermMouseAction::Motion => mouse::Action::Motion,
        })
        .set_button(button.map(|b| match b {
            TermMouseButton::Left => mouse::Button::Left,
            TermMouseButton::Middle => mouse::Button::Middle,
            TermMouseButton::Right => mouse::Button::Right,
            TermMouseButton::WheelUp => mouse::Button::Four,
            TermMouseButton::WheelDown => mouse::Button::Five,
            TermMouseButton::WheelLeft => mouse::Button::Six,
            TermMouseButton::WheelRight => mouse::Button::Seven,
        }))
        .set_mods(m)
        .set_position(mouse::Position { x: p.x.max(0.) * cw / p.cell_width.max(1.), y: p.y.max(0.) * ch / p.cell_height.max(1.) });
    let (cw, ch) = (cw as u32, ch as u32);
    encoder
        .set_options_from_terminal(term)
        .set_size(mouse::EncoderSize {
            screen_width: cw * u32::from(cols),
            screen_height: ch * u32::from(rows),
            cell_width: cw,
            cell_height: ch,
            padding_top: 0,
            padding_bottom: 0,
            padding_right: 0,
            padding_left: 0,
        })
        .set_any_button_pressed(any_pressed);
    let mut out = Vec::new();
    let _ = encoder.encode_to_vec(&event, &mut out);
    out
}

fn encode_key(encoder: &mut key::Encoder, term: &Terminal, ev: &TermKeyEvent) -> Vec<u8> {
    let Some(code) = key_code(&ev.key) else {
        return ev.key_char.as_deref().map(|s| s.as_bytes().to_vec()).unwrap_or_default();
    };
    let mut mods = Mods::empty();
    if ev.mods.shift { mods |= Mods::SHIFT }
    if ev.mods.ctrl { mods |= Mods::CTRL }
    if ev.mods.alt { mods |= Mods::ALT }
    let Ok(mut event) = key::Event::new() else { return vec![] };
    let text = ev.key_char.clone().filter(|t| !t.is_empty() && !ev.mods.ctrl);
    event
        .set_action(if ev.is_held { key::Action::Repeat } else { key::Action::Press })
        .set_key(code)
        .set_mods(mods);
    if text.is_some() && ev.mods.shift { event.set_consumed_mods(Mods::SHIFT); }
    if let Some(c) = ev.key.chars().next().filter(|_| ev.key.chars().count() == 1) {
        event.set_unshifted_codepoint(c);
    }
    event.set_utf8(text);
    encoder.set_options_from_terminal(term);
    let mut out = Vec::new();
    let _ = encoder.encode_to_vec(&event, &mut out);
    out
}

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

#[cfg(test)]
mod tests {
    use ghostty_vt::{Terminal, TerminalOptions};
    use waddle_protocol::terminal::{TermMods, TermMouseAction, TermMouseButton, TermPointer, TermSelect};

    use super::{Selector, encode_mouse, selection_text};

    const SIZE: (u16, u16) = (20, 3);

    fn term(text: &str) -> Terminal {
        let mut t = Terminal::new(TerminalOptions { cols: SIZE.0, rows: SIZE.1, max_scrollback: 0 }).unwrap();
        t.vt_write(text.as_bytes());
        t
    }

    /// The middle of viewport cell `(col, row)` in 10×20 px cells.
    fn at(col: u16, row: u16) -> TermPointer {
        TermPointer { x: f32::from(col) * 10. + 5., y: f32::from(row) * 20. + 10., cell_width: 10., cell_height: 20. }
    }

    fn click(s: &mut Selector, t: &Terminal, clicks: u8, extend: bool, p: TermPointer) {
        s.step(t, TermSelect::Press { clicks, extend }, p, SIZE);
        s.step(t, TermSelect::Release, p, SIZE);
    }

    #[test]
    fn repeated_clicks_select_word_then_line() {
        let t = term("hello world foo\r\nnext");
        let mut s = Selector::new().unwrap();
        click(&mut s, &t, 1, false, at(7, 0));
        assert_eq!(selection_text(&t), None, "a single click selects nothing");
        click(&mut s, &t, 2, false, at(7, 0));
        assert_eq!(selection_text(&t).as_deref(), Some("world"));
        click(&mut s, &t, 3, false, at(7, 0));
        assert_eq!(selection_text(&t).as_deref(), Some("hello world foo"));
    }

    #[test]
    fn drag_selects_cells_and_shift_click_moves_its_end() {
        let t = term("hello world foo");
        let mut s = Selector::new().unwrap();
        s.step(&t, TermSelect::Press { clicks: 1, extend: false }, at(0, 0), SIZE);
        // Ghostty takes a cell once the pointer passes its middle.
        let end = TermPointer { x: 48., ..at(4, 0) };
        s.step(&t, TermSelect::Drag, end, SIZE);
        s.step(&t, TermSelect::Release, end, SIZE);
        assert_eq!(selection_text(&t).as_deref(), Some("hello"));
        click(&mut s, &t, 1, true, at(10, 0));
        assert_eq!(selection_text(&t).as_deref(), Some("hello world"));
    }

    #[test]
    fn dragging_above_the_viewport_scrolls_into_history() {
        let mut t = Terminal::new(TerminalOptions { cols: SIZE.0, rows: SIZE.1, max_scrollback: 1 << 20 }).unwrap();
        t.vt_write(b"one\r\ntwo\r\nthree\r\nfour\r\nfive");
        let mut s = Selector::new().unwrap();
        s.step(&t, TermSelect::Press { clicks: 1, extend: false }, at(4, 2), SIZE);
        let above = TermPointer { y: -10., ..at(0, 0) };
        for _ in 0..2 {
            s.step(&t, TermSelect::Drag, above, SIZE);
        }
        assert_eq!(selection_text(&t).as_deref(), Some("one\ntwo\nthree\nfour\nfive"));
    }

    #[test]
    fn placeholder_cells_become_an_image_sent_once() {
        use base64::Engine as _;
        use waddle_protocol::wire::ServerMsg;

        use super::super::term_images::{self, CELL};
        use super::{HashMap, TerminalTheme, Viewer, snapshot};

        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        let mut png = Vec::new();
        let mut enc = png::Encoder::new(&mut png, 4, 4);
        enc.set_color(png::ColorType::Rgba);
        enc.write_header().unwrap().write_image_data(&[200; 64]).unwrap();

        term_images::install_png_decoder();
        let mut t = Terminal::new(TerminalOptions { cols: SIZE.0, rows: SIZE.1, max_scrollback: 0 }).unwrap();
        t.resize(SIZE.0, SIZE.1, CELL.0, CELL.1).unwrap();
        // A 2×2-cell virtual placement of image 7, then its placeholder cells (row, column diacritics).
        t.vt_write(format!("\x1b_Ga=T,U=1,q=2,f=100,i=7,c=2,r=2;{}\x1b\\", b64(&png)).as_bytes());
        t.vt_write("\x1b[38;5;7m\u{10EEEE}\u{305}\u{305}\u{10EEEE}\u{305}\u{30D}\r\n\u{10EEEE}\u{30D}\u{305}\u{10EEEE}\u{30D}\u{30D}".as_bytes());

        let theme = TerminalTheme { pane: 0, text: 0xffffff, palette: None };
        let mut v = Viewer::new().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let subscribers = HashMap::from([(1, tx)]);
        let snap = snapshot(&t, &mut v, &theme);
        assert!(snap.rows.iter().flatten().all(|s| s.text.trim().is_empty()), "placeholders draw no glyphs");
        let (placements, _) = v.images.frame(&t, "t", snap.images, &subscribers, None, true);
        let placements = placements.unwrap();
        assert_eq!(placements.len(), 2, "one run per row");
        // The square image fits the 16×32 px grid centered: the lower half of row 0, the upper of row 1.
        assert_eq!((placements[0].y, placements[0].height), (0.5, 0.5));
        assert_eq!((placements[1].y, placements[1].width, placements[1].height), (1., 2., 0.5));
        let Ok(ServerMsg::TermImage { id, png, .. }) = rx.try_recv() else { panic!("image not sent") };
        assert_eq!(id, placements[0].image);
        let decoded = png::Decoder::new(std::io::Cursor::new(base64::engine::general_purpose::STANDARD.decode(png).unwrap()));
        let info = decoded.read_info().unwrap();
        assert_eq!((info.info().width, info.info().height), (4, 4));

        let snap = snapshot(&t, &mut v, &theme);
        let (placements, _) = v.images.frame(&t, "t", snap.images, &subscribers, None, false);
        assert_eq!(placements, None, "unchanged placements are not resent");
        assert!(rx.try_recv().is_err(), "the image is sent once");
    }

    #[test]
    fn mouse_reports_follow_the_programs_mode() {
        let t = term("");
        let mut enc = ghostty_vt::mouse::Encoder::new().unwrap();
        let press = |enc: &mut ghostty_vt::mouse::Encoder, t: &Terminal| {
            encode_mouse(enc, t, TermMouseAction::Press, Some(TermMouseButton::Left), TermMods::default(), at(2, 1), SIZE, true)
        };
        assert!(press(&mut enc, &t).is_empty(), "no reports before the program asks");
        let t = term("\x1b[?1000h\x1b[?1006h");
        assert_eq!(press(&mut enc, &t), b"\x1b[<0;3;2M");
    }

    #[test]
    fn mouse_reports_land_in_the_cell_under_a_fractional_width_pointer() {
        let t = term("\x1b[?1000h\x1b[?1006h");
        let mut enc = ghostty_vt::mouse::Encoder::new().unwrap();
        for col in [0u16, 9, 19] {
            let p = TermPointer { x: (f32::from(col) + 0.5) * 8.99, y: 30., cell_width: 8.99, cell_height: 20. };
            let out = encode_mouse(&mut enc, &t, TermMouseAction::Press, Some(TermMouseButton::Left), TermMods::default(), p, SIZE, true);
            assert_eq!(out, format!("\x1b[<0;{};2M", col + 1).into_bytes(), "column {col}");
        }
    }
}
