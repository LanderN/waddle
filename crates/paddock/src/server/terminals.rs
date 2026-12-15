//! Server-side `ghostty-vt` terminal hub: owns one `ghostty_vt::Terminal` + `hc::Attach` per
//! active terminal pane, handles PTY replies locally, encodes client keys, formats selections, and
//! streams dirty-row `TermFrame`s to subscribed clients.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ghostty_vt::key::{self, Key, Mods};
use ghostty_vt::render::{CellIterator, RowIterator};
use ghostty_vt::selection::{FormatOptions, Selection};
use ghostty_vt::style::{Palette, RgbColor, Underline};
use ghostty_vt::terminal::{Mode, Point as GridPoint, PointCoordinate, ScrollViewport};
use ghostty_vt::{Event, RenderState, Terminal, TerminalOptions};
use paddock_protocol::terminal::{
    FLAG_BOLD, FLAG_FAINT, FLAG_ITALIC, FLAG_UNDERLINE, Rgb, TermFrame, TermKeyEvent, TermSpan,
};
use paddock_protocol::wire::ServerMsg;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;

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
    Copy { client: ClientId, from: (u16, u32), to: (u16, u32) },
    SetTheme(TerminalTheme),
    Shutdown,
}

struct TermHandle {
    cmd: async_channel::Sender<TermCmd>,
    attached: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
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
            spawn_terminal_actor(
                address,
                cols,
                rows,
                self.theme.clone(),
                rx,
                attached.clone(),
                closed.clone(),
                self.on_ended.clone(),
                self.rt.clone(),
            );
            TermHandle { cmd: tx, attached, closed, subscribers: HashMap::new() }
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

    pub fn key(&self, address: &str, client: ClientId, event: TermKeyEvent) {
        if let Some(h) = self.terms.get(address) {
            h.cmd.try_send(TermCmd::Key { client, event }).ok();
        }
    }

    pub fn paste(&self, address: &str, client: ClientId, text: String) {
        if let Some(h) = self.terms.get(address) {
            h.cmd.try_send(TermCmd::Paste { client, text }).ok();
        }
    }

    pub fn resize(&self, address: &str, client: ClientId, cols: u16, rows: u16) {
        if let Some(h) = self.terms.get(address) {
            h.cmd.try_send(TermCmd::Resize { client, cols: cols.max(1), rows: rows.max(1) }).ok();
        }
    }

    pub fn scroll(&self, address: &str, client: ClientId, delta: i32) {
        if let Some(h) = self.terms.get(address) {
            h.cmd.try_send(TermCmd::Scroll { client, delta }).ok();
        }
    }

    pub fn copy(&self, address: &str, client: ClientId, from: (u16, u32), to: (u16, u32)) {
        if let Some(h) = self.terms.get(address) {
            h.cmd.try_send(TermCmd::Copy { client, from, to }).ok();
        }
    }

    /// `(closed, attached)` status for `settle_panes`.
    pub fn status(&self, address: &str) -> Option<(bool, bool)> {
        self.terms.get(address).map(|h| (h.closed.load(Ordering::Relaxed), h.attached.load(Ordering::Relaxed)))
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
    on_ended: Arc<dyn Fn() + Send + Sync>,
    rt: tokio::runtime::Handle,
) {
    std::thread::spawn(move || {
        let Ok(mut term) = Terminal::new(TerminalOptions {
            cols: initial_cols,
            rows: initial_rows,
            max_scrollback: SCROLLBACK,
        }) else {
            closed_flag.store(true, Ordering::Relaxed);
            on_ended();
            return;
        };
        let base_palette = term.default_color_palette().ok();
        let Ok(mut render) = RenderState::new() else { return };
        let Ok(mut rows_it) = RowIterator::new() else { return };
        let Ok(mut cells_it) = CellIterator::new() else { return };
        let Ok(mut encoder) = key::Encoder::new() else { return };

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
                          render: &mut RenderState,
                          rows_it: &mut RowIterator,
                          cells_it: &mut CellIterator,
                          theme: &TerminalTheme,
                          last_rows: &mut Vec<Vec<TermSpan>>,
                          subscribers: &mut HashMap<ClientId, ClientSink>,
                          size: (u16, u16),
                          title: &str,
                          closed: bool,
                          full: bool,
                          only: Option<ClientId>| {
            let (rows, cursor) = snapshot(term, render, rows_it, cells_it, theme);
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
            let frame = TermFrame {
                address: emit_address.clone(),
                cols: size.0,
                rows: size.1,
                title: title.to_string(),
                closed,
                full: is_full,
                cursor,
                rows_patch,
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
                                            Event::TitleChanged(t) => title = t,
                                            _ => {}
                                        }
                                    }
                                }
                                Incoming::Size(cols, rows) => {
                                    let cols = cols.max(1);
                                    let rows = rows.max(1);
                                    if size != (cols, rows) {
                                        size = (cols, rows);
                                        term.resize(cols, rows, 8, 16).ok();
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
                            &mut term, &mut render, &mut rows_it, &mut cells_it, &theme,
                            &mut last_rows, &mut subscribers, size, &title, closed, resized, None,
                        );
                    }
                    Next::Cmd(cmd) => match cmd {
                        TermCmd::Shutdown => break,
                        TermCmd::Subscribe { client, sink, cols, rows } => {
                            subscribers.insert(client, sink);
                            leader = Some(client);
                            let mut resized = false;
                            if size != (cols, rows) && attach.is_some() {
                                size = (cols, rows);
                                term.resize(cols, rows, 8, 16).ok();
                                if let Some(a) = &attach { a.resize(cols, rows) }
                                resized = true;
                            }
                            let closed = closed_flag.load(Ordering::Relaxed);
                            if resized {
                                emit_frame(
                                    &mut term, &mut render, &mut rows_it, &mut cells_it, &theme,
                                    &mut last_rows, &mut subscribers, size, &title, closed, true, None,
                                );
                            } else {
                                emit_frame(
                                    &mut term, &mut render, &mut rows_it, &mut cells_it, &theme,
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
                            }
                        }
                        TermCmd::Resize { client, cols, rows } => {
                            if leader.is_none() { leader = Some(client) }
                            if leader == Some(client) && size != (cols, rows) && attach.is_some() {
                                size = (cols, rows);
                                term.resize(cols, rows, 8, 16).ok();
                                if let Some(a) = &attach { a.resize(cols, rows) }
                                let closed = closed_flag.load(Ordering::Relaxed);
                                emit_frame(
                                    &mut term, &mut render, &mut rows_it, &mut cells_it, &theme,
                                    &mut last_rows, &mut subscribers, size, &title, closed, true, None,
                                );
                            }
                        }
                        TermCmd::Scroll { client, delta } => {
                            leader = Some(client);
                            if delta != 0 {
                                term.scroll_viewport(ScrollViewport::Delta(delta as isize));
                                let closed = closed_flag.load(Ordering::Relaxed);
                                emit_frame(
                                    &mut term, &mut render, &mut rows_it, &mut cells_it, &theme,
                                    &mut last_rows, &mut subscribers, size, &title, closed, true, None,
                                );
                            }
                        }
                        TermCmd::Copy { client, from, to } => {
                            let at = |(x, y)| GridPoint::Viewport(PointCoordinate { x, y });
                            if let (Ok(a), Ok(b)) = (term.grid_ref(at(from)), term.grid_ref(at(to))) {
                                term.set_selection(Some(&Selection::new(a, b, false))).ok();
                                let opts = FormatOptions::new().with_unwrap(true).with_trim(true);
                                if let Ok(Some(bytes)) = term.format_selection_alloc(opts) {
                                    let text = String::from_utf8_lossy(&bytes).into_owned();
                                    if let Some(sink) = subscribers.get(&client) {
                                        let _ = sink.send(ServerMsg::TermClipboard {
                                            address: address.clone(),
                                            text,
                                        });
                                    }
                                }
                                term.set_selection(None).ok();
                            }
                        }
                        TermCmd::SetTheme(next_theme) => {
                            theme = next_theme;
                            apply_theme(&mut term, base_palette, &theme);
                            let closed = closed_flag.load(Ordering::Relaxed);
                            emit_frame(
                                &mut term, &mut render, &mut rows_it, &mut cells_it, &theme,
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

fn snapshot(
    term: &Terminal,
    render: &mut RenderState,
    rows_it: &mut RowIterator,
    cells_it: &mut CellIterator,
    theme: &TerminalTheme,
) -> (Vec<Vec<TermSpan>>, Option<(u16, u16)>) {
    let (mut rows, mut cursor) = (Vec::new(), None);
    let Ok(snap) = render.update(term) else { return (rows, cursor) };
    let colors = snap.colors().ok();
    let default_fg = colors.as_ref().map(|c| to_proto_rgb(c.foreground)).unwrap_or_else(|| to_proto_rgb(to_rgb(theme.text)));
    let default_bg = colors.as_ref().map(|c| to_proto_rgb(c.background)).unwrap_or_else(|| to_proto_rgb(to_rgb(theme.pane)));
    if let Ok(c) = snap.cursor()
        && c.visible && let Some(v) = c.viewport
    {
        cursor = Some((v.x, v.y));
    }
    if let Ok(mut it) = rows_it.update(&snap) {
        while let Some(row) = it.next() {
            let mut spans: Vec<TermSpan> = Vec::new();
            let Ok(mut cells) = cells_it.update(row) else { rows.push(spans); continue };
            let mut col = 0u16;
            while let Some(cell) = cells.next() {
                let mut text = String::new();
                cell.graphemes_utf8(&mut text).ok();
                if text.is_empty() { text.push(' ') }
                let style = if cell.has_styling().unwrap_or(false) { cell.style().ok() } else { None };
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
                    .then(|| hyperlink_uri(term, col, rows.len() as u16))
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
    snap.clean().ok();
    (rows, cursor)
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
