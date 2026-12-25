//! A terminal pane backed by server-side `ghostty-vt`: paints `TermFrame` cell spans in GPUI and
//! sends key, paste, resize, scroll, selection, mouse, and copy requests over `Client`.

use std::cell::Cell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::menu::ContextMenuExt;
use gpui_kit::prelude::*;
use gpui_kit::*;
use waddle_protocol::terminal::{
    FLAG_BOLD, FLAG_FAINT, FLAG_ITALIC, FLAG_UNDERLINE, Rgb, TermFrame, TermImageLayer,
    TermImagePlacement, TermKeyEvent, TermMods, TermMouseAction, TermMouseButton, TermPointer,
    TermSelect, TermSpan,
};
use waddle_protocol::wire::ClientMsg;

use crate::app::{Waddle, terminal_menu};
use crate::client::Client;
use crate::terminal_links::{self, Link};
use crate::theme;

const LINE_HEIGHT: f32 = 1.25;
const KEY_CONTEXT: &str = "Terminal";

struct TerminalKeysBound;
impl Global for TerminalKeysBound {}

/// Unbinds `gpui-base`'s `Root` keybindings (`tab`/`shift-tab` focus traversal and `ctrl-c` copy)
/// inside focused terminals so those keys reach `TerminalView::key_down`.
fn terminal_key_bindings() -> [KeyBinding; 3] {
    [
        KeyBinding::new("tab", NoAction, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-tab", NoAction, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-c", NoAction, Some(KEY_CONTEXT)),
    ]
}

fn ensure_key_bindings(cx: &mut App) {
    if !cx.has_global::<TerminalKeysBound>() {
        cx.set_global(TerminalKeysBound);
        cx.bind_keys(terminal_key_bindings());
    }
}

pub struct TerminalView {
    pub address: String,
    pub title: String,
    pub closed: bool,
    /// It has output since it was last drawn.
    pub unread: bool,
    client: Client,
    /// For the right-click menu and its setting (see `commands::terminal_menu`).
    app: WeakEntity<Waddle>,
    rows: Vec<Vec<TermSpan>>,
    /// Kitty graphics images by `TermImage` id, and where the viewport shows them.
    images: HashMap<u64, Arc<RenderImage>>,
    placements: Vec<TermImagePlacement>,
    cursor: Option<(u16, u16)>,
    /// The focused cursor is in the visible half of its blink.
    blink_on: bool,
    /// The pane had focus in the active window at the last render.
    focused: bool,
    /// Runs only while `focused`.
    _blink: Task<()>,
    /// Last size sent to the server; zero until the first draw, which keeps the terminal's own.
    size: (u16, u16),
    /// Current screen size reported by the server.
    grid: (u16, u16),
    cell: Size<Pixels>,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Selected cells from the server: `(row, first col, last col)`.
    selection: Vec<(u16, u16, u16)>,
    /// Rows the terminal wrapped onto the next one.
    wrapped: Vec<u16>,
    /// The program asked for mouse reports.
    mouse_tracking: bool,
    /// A left-button selection drag is in progress.
    selecting: bool,
    /// Where the selection drag's pointer is, for autoscroll.
    drag_at: Point<Pixels>,
    _autoscroll: Option<Task<()>>,
    /// Where the pointer is over the pane.
    hover: Option<Point<Pixels>>,
    /// The link under the pointer while the link modifier is held.
    link: Option<Link>,
    /// Buttons whose press went to the program: their drags and releases follow it.
    reported: Vec<MouseButton>,
    /// The cell of the last motion report, so moving within a cell sends nothing.
    reported_cell: Option<(u16, u32)>,
    scrolled: f32,
    sticky_ctrl: bool,
    sticky_alt: bool,
    pub focus: FocusHandle,
}

impl TerminalView {
    pub fn new(address: String, client: Client, app: WeakEntity<Waddle>, cx: &mut Context<Self>) -> Self {
        ensure_key_bindings(cx);
        client.send(ClientMsg::TermAttach { address: address.clone(), cols: 0, rows: 0 });
        TerminalView {
            address,
            title: String::new(),
            closed: false,
            unread: false,
            client,
            app,
            rows: Vec::new(),
            images: HashMap::new(),
            placements: Vec::new(),
            cursor: None,
            blink_on: true,
            focused: false,
            _blink: Task::ready(()),
            size: (0, 0),
            grid: (80, 24),
            cell: size(px(8.), px(16.)),
            bounds: Rc::default(),
            selection: Vec::new(),
            wrapped: Vec::new(),
            mouse_tracking: false,
            selecting: false,
            drag_at: Point::default(),
            _autoscroll: None,
            hover: None,
            link: None,
            reported: Vec::new(),
            reported_cell: None,
            scrolled: 0.,
            sticky_ctrl: false,
            sticky_alt: false,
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
        if self.cursor != frame.cursor {
            self.restart_blink(cx);
        }
        self.cursor = frame.cursor;
        self.selection = frame.selection;
        self.wrapped = frame.wrapped;
        self.mouse_tracking = frame.mouse_tracking;
        if let Some(placements) = frame.images {
            self.placements = placements;
        }
        for id in frame.forget_images {
            self.images.remove(&id);
        }
        self.unread |= !frame.full && !frame.rows_patch.is_empty();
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
        if self.link.is_some() {
            self.link = self.hover.and_then(|pos| self.link_under(pos));
        }
        cx.notify();
    }

    /// The last line on screen that isn't blank.
    pub fn last_line(&self) -> String {
        self.rows.iter().rev()
            .map(|spans| spans.iter().map(|s| s.text.as_str()).collect::<String>())
            .find(|line| !line.trim().is_empty())
            .map_or(String::new(), |line| line.trim().to_string())
    }

    pub fn add_image(&mut self, id: u64, png: &str, cx: &mut Context<Self>) {
        if let Some(image) = decode_image(png) {
            self.images.insert(id, image);
            cx.notify();
        }
    }

    /// Shows the cursor and starts a new blink period, so it stays visible while it moves.
    fn restart_blink(&mut self, cx: &mut Context<Self>) {
        self.blink_on = true;
        if self.focused { self._blink = blink(cx) }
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
        self.restart_blink(cx);
        let k = &ev.keystroke;
        let m = k.modifiers;
        let key = |name: &str, ctrl: bool, shift: bool| k.key == name && m.control == ctrl && m.shift == shift && !m.alt;
        if key("c", true, true) || key("insert", true, false) || (m.platform && k.key == "c") {
            self.client.send(ClientMsg::TermCopy { address: self.address.clone(), from: None, to: None });
            return;
        }
        if key("v", true, true) || key("insert", false, true) || (m.platform && k.key == "v") {
            if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                self.client.send(ClientMsg::TermPaste { address: self.address.clone(), text });
            }
            return;
        }
        if m.platform && k.key == "a" {
            self.client.send(ClientMsg::TermSelectAll { address: self.address.clone() });
            return;
        }
        if m.platform { return }
        let ctrl = m.control || std::mem::take(&mut self.sticky_ctrl);
        let alt = m.alt || std::mem::take(&mut self.sticky_alt);
        let key = if ctrl || alt { k.key.to_ascii_lowercase() } else { k.key.clone() };
        self.client.send(ClientMsg::TermKey {
            address: self.address.clone(),
            event: TermKeyEvent {
                key,
                key_char: if ctrl { None } else { k.key_char.clone() },
                mods: TermMods { shift: m.shift, ctrl, alt },
                is_held: ev.is_held,
            },
        });
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    fn cell_at(&self, pos: Point<Pixels>) -> (u16, u32) {
        let b = self.bounds.get();
        let x = f32::from(pos.x - b.origin.x) / f32::from(self.cell.width);
        let y = f32::from(pos.y - b.origin.y) / f32::from(self.cell.height);
        let x = (x.max(0.) as u16).min(self.grid.0.saturating_sub(1));
        let y = (y.max(0.) as u32).min(u32::from(self.grid.1.saturating_sub(1)));
        (x, y)
    }

    fn pointer(&self, pos: Point<Pixels>) -> TermPointer {
        let b = self.bounds.get();
        TermPointer {
            x: f32::from(pos.x - b.origin.x),
            y: f32::from(pos.y - b.origin.y),
            cell_width: f32::from(self.cell.width),
            cell_height: f32::from(self.cell.height),
        }
    }

    fn link_under(&self, pos: Point<Pixels>) -> Option<Link> {
        if !self.bounds.get().contains(&pos) { return None }
        let (col, row) = self.cell_at(pos);
        terminal_links::link_at(&self.rows, &self.wrapped, col, row as u16)
    }

    /// Underlines the link under the pointer while the link modifier is held.
    fn update_link(&mut self, mods: &Modifiers, cx: &mut Context<Self>) {
        let link = self.hover.filter(|_| link_mods(mods)).and_then(|pos| self.link_under(pos));
        if link != self.link {
            self.link = link;
            cx.notify();
        }
    }

    fn select(&self, step: TermSelect, pos: Point<Pixels>) {
        self.client.send(ClientMsg::TermSelect { address: self.address.clone(), step, pointer: self.pointer(pos) });
    }

    /// Sends a mouse event to the program when it asked for mouse reports and Shift, which keeps
    /// the mouse for selecting, isn't held; a drag or release follows its press. Returns whether
    /// the program got it.
    fn report(&mut self, action: TermMouseAction, button: Option<MouseButton>, pos: Point<Pixels>, mods: Modifiers) -> bool {
        let takes = self.mouse_tracking && !mods.shift;
        match (action, button) {
            (TermMouseAction::Press, Some(b)) if takes => self.reported.push(b),
            (TermMouseAction::Release, Some(b)) if self.reported.contains(&b) => self.reported.retain(|r| *r != b),
            (TermMouseAction::Motion, Some(b)) if self.reported.contains(&b) => {}
            (TermMouseAction::Motion, None) if takes => {}
            _ => return false,
        }
        if action == TermMouseAction::Motion {
            let cell = self.cell_at(pos);
            if self.reported_cell.replace(cell) == Some(cell) { return true }
        }
        let button = button.and_then(|b| match b {
            MouseButton::Left => Some(TermMouseButton::Left),
            MouseButton::Middle => Some(TermMouseButton::Middle),
            MouseButton::Right => Some(TermMouseButton::Right),
            _ => None,
        });
        self.send_mouse(action, button, pos, mods);
        true
    }

    fn send_mouse(&self, action: TermMouseAction, button: Option<TermMouseButton>, pos: Point<Pixels>, mods: Modifiers) {
        self.client.send(ClientMsg::TermMouse {
            address: self.address.clone(),
            action,
            button,
            mods: TermMods { shift: mods.shift, ctrl: mods.control, alt: mods.alt },
            pointer: self.pointer(pos),
        });
    }

    fn mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        crate::platform::apply_web_text_input_config(&TextInputConfiguration::default());
        window.request_virtual_keyboard();
        if link_mods(&ev.modifiers) && let Some(link) = self.link_under(ev.position) {
            cx.open_url(&link.target);
            return;
        }
        if self.report(TermMouseAction::Press, Some(ev.button), ev.position, ev.modifiers) { return }
        self.selecting = true;
        self.drag_at = ev.position;
        let clicks = ev.click_count.min(usize::from(u8::MAX)) as u8;
        self.select(TermSelect::Press { clicks, extend: ev.modifiers.shift && clicks <= 1 }, ev.position);
        // While the pointer is held above or below the grid, the selection keeps scrolling.
        self._autoscroll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(50)).await;
                let held = this.update(cx, |this, _| {
                    let b = this.bounds.get();
                    let (y, top) = (this.drag_at.y, b.origin.y);
                    if this.selecting && (y < top || y >= top + b.size.height) {
                        this.select(TermSelect::Drag, this.drag_at);
                    }
                    this.selecting
                });
                if !held.unwrap_or(false) { break }
            }
        }));
    }

    fn finish_selection(&mut self, pos: Point<Pixels>) {
        self.selecting = false;
        self._autoscroll = None;
        self.select(TermSelect::Release, pos);
    }

    /// Pointer moves anywhere in the window, so drags continue outside the pane.
    fn window_mouse_move(&mut self, ev: &MouseMoveEvent) {
        if self.selecting {
            self.drag_at = ev.position;
            if ev.pressed_button == Some(MouseButton::Left) {
                self.select(TermSelect::Drag, ev.position);
            } else {
                // The release happened where this view didn't see it.
                self.finish_selection(ev.position);
            }
        } else if ev.pressed_button.is_some() {
            self.report(TermMouseAction::Motion, ev.pressed_button, ev.position, ev.modifiers);
        }
    }

    fn window_mouse_up(&mut self, ev: &MouseUpEvent) {
        if self.selecting && ev.button == MouseButton::Left {
            self.finish_selection(ev.position);
        } else {
            self.report(TermMouseAction::Release, Some(ev.button), ev.position, ev.modifiers);
        }
    }

    fn hover_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.hover = Some(ev.position);
        self.update_link(&ev.modifiers, cx);
        if ev.pressed_button.is_none() {
            self.report(TermMouseAction::Motion, None, ev.position, ev.modifiers);
        }
    }

    /// With `terminal_right_click_to_pane` on, a right-click without Shift goes to the program
    /// and never opens the menu; otherwise it bubbles up to the menu and the program never sees it.
    fn right_down(&mut self, ev: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let to_pane = self.app.upgrade().is_some_and(|a| a.read(cx).settings.terminal_right_click_to_pane);
        if to_pane && !ev.modifiers.shift {
            self.report(TermMouseAction::Press, Some(ev.button), ev.position, ev.modifiers);
            cx.stop_propagation();
        }
    }

    fn middle_down(&mut self, ev: &MouseDownEvent, _: &mut Window, _cx: &mut Context<Self>) {
        let _taken = self.report(TermMouseAction::Press, Some(ev.button), ev.position, ev.modifiers);
        // Pastes the primary selection, which only Linux has.
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        if !_taken && let Some(text) = _cx.read_from_primary().and_then(|item| item.text()).filter(|t| !t.is_empty()) {
            self.send_paste(text);
        }
    }

    fn send_paste(&self, text: String) {
        self.client.send(ClientMsg::TermPaste { address: self.address.clone(), text });
    }

    /// Reads text from the clipboard and pastes it into the terminal. On the web, must be called
    /// synchronously inside a user activation so `navigator.clipboard.read()` is permitted.
    pub(crate) fn paste_from_clipboard(&mut self, cx: &mut Context<Self>) {
        #[cfg(not(target_family = "wasm"))]
        {
            if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()).filter(|t| !t.is_empty()) {
                self.send_paste(text);
                self.restart_blink(cx);
                cx.notify();
            }
        }
        #[cfg(target_family = "wasm")]
        {
            let read = cx.read_from_clipboard_async();
            let app = self.app.clone();
            cx.spawn(async move |this, cx| match read.await {
                Ok(Some(clipboard)) => {
                    if let Some(text) = clipboard.text().filter(|t| !t.is_empty()) {
                        this.update(cx, |this, cx| {
                            this.send_paste(text);
                            this.restart_blink(cx);
                            cx.notify();
                        })
                        .ok();
                    }
                }
                Ok(None) => {}
                Err(ClipboardReadError::Unavailable) => {
                    app.update(cx, |a, cx| a.show_error(crate::composer::HTTPS_PASTE.into(), cx)).ok();
                }
                Err(_) => {}
            })
            .detach();
        }
    }

    /// Types the dropped paths like ghostty does: quoted, space-separated, with a trailing space
    /// and no Enter. Sent as a paste so the claude CLI attaches image paths.
    fn drop_paths(&mut self, paths: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        if paths.paths().is_empty() { return }
        window.focus(&self.focus, cx);
        self.send_paste(quote_paths(paths.paths()));
        cx.notify();
    }

    fn scroll(&mut self, ev: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.scrolled += f32::from(ev.delta.pixel_delta(self.cell.height).y) / f32::from(self.cell.height);
        let lines = self.scrolled.trunc();
        if lines != 0. {
            self.scrolled -= lines;
            if self.mouse_tracking {
                let button = if lines > 0. { TermMouseButton::WheelUp } else { TermMouseButton::WheelDown };
                for _ in 0..lines.abs() as u32 {
                    self.send_mouse(TermMouseAction::Press, Some(button), ev.position, ev.modifiers);
                }
            } else {
                self.client.send(ClientMsg::TermScroll {
                    address: self.address.clone(),
                    delta: -(lines as i32),
                });
            }
            cx.notify();
        }
    }
    fn take_sticky_mods(&mut self) -> TermMods {
        TermMods {
            shift: false,
            ctrl: std::mem::take(&mut self.sticky_ctrl),
            alt: std::mem::take(&mut self.sticky_alt),
        }
    }

    fn send_named_key(&mut self, key: &str, key_char: Option<&str>, cx: &mut Context<Self>) {
        let mods = self.take_sticky_mods();
        let key = if mods.ctrl || mods.alt { key.to_ascii_lowercase() } else { key.to_string() };
        self.client.send(ClientMsg::TermKey {
            address: self.address.clone(),
            event: TermKeyEvent {
                key,
                key_char: if mods.ctrl { None } else { key_char.map(String::from) },
                mods,
                is_held: false,
            },
        });
        cx.notify();
    }

    fn send_text_input(&mut self, text: &str) {
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            let mods = self.take_sticky_mods();
            let event = char_to_key_event(ch, &mut chars, mods);
            self.client.send(ClientMsg::TermKey { address: self.address.clone(), event });
        }
    }
}

/// The touch key bar: one per window, docked above the on-screen keyboard and acting on `term`,
/// the focused terminal. Ctrl and Alt stick until the next key; the right buttons paste from the
/// clipboard and open or close the keyboard.
pub(crate) fn key_bar(term: Entity<TerminalView>, keyboard_open: bool, cx: &App) -> impl IntoElement {
    let key_h = theme::TOUCH_SM;
    let key_min_w = rems(2.35);
    let key_px = rems(0.6);
    let key_gap = rems(0.3);
    let (sticky_ctrl, sticky_alt) = { let t = term.read(cx); (t.sticky_ctrl, t.sticky_alt) };
    let key_btn = |id: &'static str, label: &'static str, key: &'static str, ch: Option<&'static str>| {
        let term = term.clone();
        div()
            .id(id)
            .h(key_h)
            .min_w(key_min_w)
            .px(key_px)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::RADIUS)
            .border_1()
            .border_color(theme::divider())
            .bg(theme::surface())
            .text_sm()
            .font_family(theme::font_mono())
            .text_color(theme::text())
            .cursor_pointer()
            .active(|s| s.bg(theme::selected()))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                term.update(cx, |this, cx| {
                    window.focus(&this.focus, cx);
                    this.send_named_key(key, ch, cx);
                });
                window.prevent_default();
                cx.stop_propagation();
            })
            .child(label)
    };
    let mod_btn = |id: &'static str, label: &'static str, on: bool, is_ctrl: bool| {
        let term = term.clone();
        div()
            .id(id)
            .h(key_h)
            .min_w(key_min_w)
            .px(key_px)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::RADIUS)
            .border_1()
            .border_color(if on { theme::info() } else { theme::divider() })
            .bg(if on { theme::selected() } else { theme::surface() })
            .text_sm()
            .font_family(theme::font_mono())
            .text_color(if on { theme::info() } else { theme::text() })
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                term.update(cx, |this, cx| {
                    window.focus(&this.focus, cx);
                    if is_ctrl { this.sticky_ctrl = !this.sticky_ctrl } else { this.sticky_alt = !this.sticky_alt }
                    cx.notify();
                });
                window.prevent_default();
                cx.stop_propagation();
            })
            .child(label)
    };
    let paste_term = term.clone();
    let paste_btn = div()
        .id("term-paste")
        .h(key_h)
        .w(key_h)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::RADIUS)
        .border_1()
        .border_color(theme::divider())
        .bg(theme::surface())
        .text_color(theme::secondary())
        .cursor_pointer()
        .active(|s| s.bg(theme::selected()))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            paste_term.update(cx, |this, cx| {
                window.focus(&this.focus, cx);
                this.paste_from_clipboard(cx);
            });
            window.prevent_default();
            cx.stop_propagation();
        })
        .child(Icon::new(IconName::ClipboardPaste).size(theme::ICON));
    let kbd_term = term.clone();
    let kbd_btn = div()
        .id("term-kbd-toggle")
        .h(key_h)
        .w(key_h)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::RADIUS)
        .border_1()
        .border_color(theme::divider())
        .bg(theme::surface())
        .text_color(theme::secondary())
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            if keyboard_open {
                window.dismiss_virtual_keyboard();
            } else {
                let focus = kbd_term.read(cx).focus.clone();
                window.focus(&focus, cx);
                crate::platform::apply_web_text_input_config(&TextInputConfiguration::default());
                window.request_virtual_keyboard();
            }
            window.prevent_default();
            cx.stop_propagation();
        })
        .child(Icon::new(if keyboard_open { IconName::ChevronDown } else { IconName::ChevronUp }).size(theme::ICON));

    div()
        .id("term-key-bar")
        .flex_none()
        .w_full()
        .py(key_gap)
        .px(key_gap)
        .border_t_1()
        .border_color(theme::divider())
        .bg(theme::sidebar())
        .flex()
        .items_center()
        .gap(key_gap)
        .child(
            div()
                .id("term-keys-scroll")
                .flex_1()
                .min_w_0()
                .overflow_x_scroll()
                .flex()
                .items_center()
                .gap(key_gap)
                .child(key_btn("tk-esc", "Esc", "escape", None))
                .child(key_btn("tk-tab", "Tab", "tab", None))
                .child(mod_btn("tk-ctrl", "Ctrl", sticky_ctrl, true))
                .child(mod_btn("tk-alt", "Alt", sticky_alt, false))
                .child(key_btn("tk-left", "←", "left", None))
                .child(key_btn("tk-down", "↓", "down", None))
                .child(key_btn("tk-up", "↑", "up", None))
                .child(key_btn("tk-right", "→", "right", None))
                .child(key_btn("tk-pipe", "|", "|", Some("|")))
                .child(key_btn("tk-slash", "/", "/", Some("/")))
                .child(key_btn("tk-dash", "-", "-", Some("-")))
                .child(key_btn("tk-tilde", "~", "~", Some("~")))
                .child(key_btn("tk-home", "Home", "home", None))
                .child(key_btn("tk-end", "End", "end", None))
                .child(key_btn("tk-pgup", "PgUp", "pageup", None))
                .child(key_btn("tk-pgdn", "PgDn", "pagedown", None)),
        )
        .child(paste_btn)
        .child(kbd_btn)
}

fn is_multiline_paste(text: &str) -> bool {
    text.contains(['\n', '\r']) && !matches!(text, "\n" | "\r" | "\r\n")
}

fn char_to_key_event(ch: char, chars: &mut std::iter::Peekable<std::str::Chars<'_>>, mods: TermMods) -> TermKeyEvent {
    match ch {
        '\r' => {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            TermKeyEvent { key: "enter".into(), key_char: None, mods, is_held: false }
        }
        '\n' => TermKeyEvent { key: "enter".into(), key_char: None, mods, is_held: false },
        '\t' => TermKeyEvent { key: "tab".into(), key_char: None, mods, is_held: false },
        '\x08' | '\x7f' => TermKeyEvent { key: "backspace".into(), key_char: None, mods, is_held: false },
        c => {
            let key = if mods.ctrl || mods.alt { c.to_ascii_lowercase().to_string() } else { c.to_string() };
            let key_char = if mods.ctrl { None } else { Some(c.to_string()) };
            TermKeyEvent { key, key_char, mods, is_held: false }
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
            self.send_paste(text);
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
                let mods = self.take_sticky_mods();
                self.client.send(ClientMsg::TermKey {
                    address: self.address.clone(),
                    event: TermKeyEvent {
                        key: "backspace".into(),
                        key_char: None,
                        mods,
                        is_held: false,
                    },
                });
            }
        } else if !self.sticky_ctrl && !self.sticky_alt && is_multiline_paste(text) {
            self.send_paste(text.to_string());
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
        self.unread = false;
        let font = font(theme::font_term());
        let font_size = theme::terminal_font_size();
        let id = window.text_system().resolve_font(&font);
        let width = window.text_system().advance(id, font_size, 'm').map(|s| s.width).unwrap_or(px(8.));
        self.cell = size(width, (font_size * LINE_HEIGHT).round());

        let rows = self.rows.clone();
        let images: Vec<(TermImagePlacement, Arc<RenderImage>)> = self.placements.iter()
            .filter_map(|p| Some((p.clone(), self.images.get(&p.image)?.clone())))
            .collect();
        // Focus stays on the pane while another window is active, so check the window too.
        // GPUI redraws the window when its activation changes, which brings this here.
        let focused = self.focus.is_focused(window) && window.is_window_active();
        if focused != self.focused {
            self.focused = focused;
            if focused { self.restart_blink(cx) } else { self._blink = Task::ready(()) }
        }
        let cursor = self.cursor.filter(|_| !focused || self.blink_on).map(|(x, y)| (x, y, focused));
        let selection = self.selection.clone();
        let link = self.link.as_ref().map(|l| l.cells.clone()).unwrap_or_default();
        let on_link = self.link.is_some();
        let cell = self.cell;
        let bounds = self.bounds.clone();
        let entity = cx.entity().downgrade();
        let pointer_view = entity.clone();
        let input_entity = cx.entity();
        let focus = self.focus.clone();
        let current = self.size;
        let (menu_app, menu_address) = (self.app.clone(), self.address.clone());

        div().id("terminal").key_context(KEY_CONTEXT).relative().size_full().flex().flex_col().track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_drop(cx.listener(Self::drop_paths))
            .on_modifiers_changed(cx.listener(|this, ev: &ModifiersChangedEvent, _, cx| this.update_link(&ev.modifiers, cx)))
            .child(
                div().id("terminal-grid").flex_1().min_h_0().w_full()
                    .map(|d| if on_link { d.cursor_pointer() } else { d.cursor_text() })
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
                    .on_mouse_down(MouseButton::Middle, cx.listener(Self::middle_down))
                    .on_mouse_down(MouseButton::Right, cx.listener(Self::right_down))
                    .on_mouse_move(cx.listener(Self::hover_move))
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        if !hovered {
                            this.hover = None;
                            this.link = None;
                            cx.notify();
                        }
                    }))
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
                            paint(b, &rows, &images, cursor, &selection, &link, cell, font, font_size, window, cx);
                            // Captured window-wide, so a drag keeps going outside the pane. While
                            // something is being dragged (a file, a pane), the pointer is not the program's.
                            let view = pointer_view.clone();
                            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                                if phase != DispatchPhase::Capture { return }
                                if !cx.has_active_drag() {
                                    view.update(cx, |this, _| this.window_mouse_move(ev)).ok();
                                } else {
                                    crate::platform::hover_while_dragging(ev, window, cx);
                                }
                            });
                            let view = pointer_view.clone();
                            window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                                if phase == DispatchPhase::Capture && !cx.has_active_drag() {
                                    view.update(cx, |this, _| this.window_mouse_up(ev)).ok();
                                }
                            });
                        },
                    ).size_full())
                    .context_menu(move |menu, _, cx| terminal_menu(menu, &menu_app, &menu_address, cx)),
            )
            // Browsers never deliver `ExternalPaths`, so this stays hidden in the web client.
            .child(
                div().absolute().inset_0().invisible().bg(theme::primary().opacity(0.08)).border_1().border_color(theme::primary())
                    .drag_over::<ExternalPaths>(|s, _, _, _| s.visible()),
            )
    }
}

/// Toggles the cursor every half period. The unfocused outline does not blink, so the
/// task is dropped while the pane or its window lacks focus.
fn blink(cx: &mut Context<TerminalView>) -> Task<()> {
    cx.spawn(async move |this, cx| loop {
        cx.background_executor().timer(Duration::from_millis(530)).await;
        let alive = this.update(cx, |this, cx| {
            this.blink_on = !this.blink_on;
            cx.notify();
        });
        if alive.is_err() { break }
    })
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// The modifier that makes links clickable: Cmd on macOS, Ctrl elsewhere (as in herdr-app).
fn link_mods(m: &Modifiers) -> bool {
    let key = if cfg!(target_os = "macos") { m.platform && !m.control } else { m.control && !m.platform };
    key && !m.alt && !m.shift
}

/// A base64 PNG as the BGRA image GPUI paints.
fn decode_image(png: &str) -> Option<Arc<RenderImage>> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(png).ok()?;
    let mut rgba = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png).ok()?.into_rgba8();
    for px in rgba.pixels_mut() {
        px.0.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])))
}

/// Paints the `layer` images of `images`: each placement shows its `source` part of the image
/// scaled to its cells, by placing the whole image accordingly and clipping it to them.
fn paint_images(
    b: Bounds<Pixels>,
    images: &[(TermImagePlacement, Arc<RenderImage>)],
    layer: TermImageLayer,
    cell: Size<Pixels>,
    window: &mut Window,
) {
    for (p, image) in images.iter().filter(|(p, _)| p.layer == layer) {
        let [sx, sy, sw, sh] = p.source.map(|v| v as f32);
        let full = image.size(0);
        if sw <= 0. || sh <= 0. { continue }
        let dest = Bounds::new(
            point(b.origin.x + cell.width * p.x, b.origin.y + cell.height * p.y),
            size(cell.width * p.width, cell.height * p.height),
        );
        let (kx, ky) = (dest.size.width / sw, dest.size.height / sh);
        let whole = Bounds::new(
            point(dest.origin.x - kx * sx, dest.origin.y - ky * sy),
            size(kx * full.width.0 as f32, ky * full.height.0 as f32),
        );
        window.paint_image(dest.intersect(&b), whole, Corners::default(), image.clone(), 0, false).ok();
    }
}

fn hsla_of(c: Rgb) -> Hsla {
    rgb(u32::from(c.r) << 16 | u32::from(c.g) << 8 | u32::from(c.b)).into()
}

#[allow(clippy::too_many_arguments)]
fn paint(
    b: Bounds<Pixels>,
    rows: &[Vec<TermSpan>],
    images: &[(TermImagePlacement, Arc<RenderImage>)],
    cursor: Option<(u16, u16, bool)>,
    selection: &[(u16, u16, u16)],
    link: &[(u16, u16, u16)],
    cell: Size<Pixels>,
    base: Font,
    font_size: Pixels,
    window: &mut Window,
    cx: &mut App,
) {
    let sel_bg = theme::c(theme::TERMINAL.selection);

    paint_images(b, images, TermImageLayer::BelowBackground, cell, window);
    for (y, spans) in rows.iter().enumerate() {
        let top = b.origin.y + cell.height * y as f32;
        for s in spans {
            if let Some(bg) = s.bg {
                let left = b.origin.x + cell.width * f32::from(s.col);
                let cols = s.text.chars().count() as f32;
                window.paint_quad(fill(Bounds::new(point(left, top), size(cell.width * cols, cell.height)), hsla_of(bg)));
            }
        }
    }
    paint_images(b, images, TermImageLayer::BelowText, cell, window);
    for (y, spans) in rows.iter().enumerate() {
        let top = b.origin.y + cell.height * y as f32;
        for s in spans {
            let left = b.origin.x + cell.width * f32::from(s.col);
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
    }
    paint_images(b, images, TermImageLayer::AboveText, cell, window);
    let cells = |&(y, c0, c1): &(u16, u16, u16)| {
        Bounds::new(
            point(b.origin.x + cell.width * f32::from(c0), b.origin.y + cell.height * f32::from(y)),
            size(cell.width * f32::from(c1.saturating_sub(c0) + 1), cell.height),
        )
    };
    // Selected cells get a translucent tint on top.
    for range in selection {
        window.paint_quad(fill(cells(range), sel_bg.opacity(0.45)));
    }
    let link_color = theme::c(theme::TERMINAL.foreground);
    for range in link {
        let at = cells(range);
        window.paint_quad(fill(Bounds::new(point(at.origin.x, at.bottom() - px(1.)), size(at.size.width, px(1.))), link_color));
    }
    if let Some((x, y, focused)) = cursor {
        let at = Bounds::new(point(b.origin.x + cell.width * f32::from(x), b.origin.y + cell.height * f32::from(y)), cell);
        let color = theme::c(theme::TERMINAL.cursor);
        if focused {
            window.paint_quad(fill(at, color.opacity(0.7)));
        } else {
            window.paint_quad(outline(at, color, BorderStyle::Solid));
        }
    }
}

/// Shell-quotes each path (ghostty's backslash escapes), joined by spaces, with a trailing space.
/// A path holding a control character such as a newline is single-quoted instead, since a
/// backslash before a newline would join the lines.
pub(crate) fn quote_paths(paths: &[std::path::PathBuf]) -> String {
    let mut out = String::new();
    for path in paths {
        let path = path.to_string_lossy();
        if path.chars().any(char::is_control) {
            out.push('\'');
            out.push_str(&path.replace('\'', "'\\''"));
            out.push('\'');
        } else {
            for ch in path.chars() {
                if matches!(ch, '\\' | '"' | '\'' | '$' | '`' | '*' | '?' | ' ' | '|' | '(' | ')') {
                    out.push('\\');
                }
                out.push(ch);
            }
        }
        out.push(' ');
    }
    out
}

#[cfg(test)]
mod tests {
    use gpui_kit::{KeyBinding, KeyContext, Keymap, Keystroke};
    use waddle_protocol::terminal::TermMods;

    use super::{KEY_CONTEXT, char_to_key_event, is_multiline_paste, quote_paths, terminal_key_bindings};

    #[test]
    fn multiline_ime_inserts_use_paste_while_single_enter_stays_a_key() {
        assert!(!is_multiline_paste("hello"));
        assert!(!is_multiline_paste("\n"));
        assert!(!is_multiline_paste("\r"));
        assert!(!is_multiline_paste("\r\n"));
        assert!(is_multiline_paste("echo a\necho b"));
        assert!(is_multiline_paste("echo a\r\n"));
    }

    #[test]
    fn dropped_paths_are_shell_quoted() {
        let quote = |paths: &[&str]| quote_paths(&paths.iter().map(std::path::PathBuf::from).collect::<Vec<_>>());
        assert_eq!(quote(&["/tmp/a.png"]), "/tmp/a.png ");
        assert_eq!(quote(&["/tmp/my file.png", "/b"]), "/tmp/my\\ file.png /b ");
        assert_eq!(quote(&[r#"/it's "x".txt"#]), r#"/it\'s\ \"x\".txt "#);
        assert_eq!(quote(&["/$HOME/`a`/*?|()\\"]), r"/\$HOME/\`a\`/\*\?\|\(\)\\ ");
        assert_eq!(quote(&["/tmp/héllo 日本.png"]), "/tmp/héllo\\ 日本.png ");
        assert_eq!(quote(&["/a\nb's"]), "'/a\nb'\\''s' ");
    }

    #[test]
    fn sticky_ctrl_lowercases_key_and_drops_key_char() {
        let mut it = "C".chars().peekable();
        let ch = it.next().unwrap();
        let ev = char_to_key_event(ch, &mut it, TermMods { shift: false, ctrl: true, alt: false });
        assert_eq!(ev.key, "c");
        assert_eq!(ev.key_char, None);
        assert!(ev.mods.ctrl);

        let mut crlf = "\r\n".chars().peekable();
        let ch = crlf.next().unwrap();
        let enter = char_to_key_event(ch, &mut crlf, TermMods::default());
        assert_eq!(enter.key, "enter");
        assert!(crlf.next().is_none());
    }

    #[test]
    fn terminal_context_suppresses_root_tab_and_ctrl_c_bindings() {
        gpui_kit::actions!(terminal_view_test, [RootTab, RootTabPrev, RootCopy]);
        let mut keymap = Keymap::default();
        keymap.add_bindings([
            KeyBinding::new("tab", RootTab, Some("Root")),
            KeyBinding::new("shift-tab", RootTabPrev, Some("Root")),
            KeyBinding::new("ctrl-c", RootCopy, Some("Root")),
        ]);
        keymap.add_bindings(terminal_key_bindings());

        let root_only = [KeyContext::parse("Root").unwrap()];
        let in_terminal = [
            KeyContext::parse("Root").unwrap(),
            KeyContext::parse(KEY_CONTEXT).unwrap(),
        ];

        for stroke in ["tab", "shift-tab", "ctrl-c"] {
            let ks = [Keystroke::parse(stroke).unwrap()];
            assert!(
                !keymap.bindings_for_input(&ks, &root_only).0.is_empty(),
                "{stroke} should stay bound outside Terminal"
            );
            assert!(
                keymap.bindings_for_input(&ks, &in_terminal).0.is_empty(),
                "{stroke} must not bind inside Terminal"
            );
        }
    }
}
