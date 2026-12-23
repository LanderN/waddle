//! Small platform shims (time, UUIDs, client preferences, notifications, bot memory, image
//! picking) so `waddle-ui` compiles cleanly for both native desktop and `wasm32-unknown-unknown`.

use std::path::Path;
use std::sync::Arc;

use gpui_kit::{App, OperatingSystem, Pixels, Size, Window, px, size};

pub type NotifyHook = Arc<dyn Fn(String, String, Box<dyn FnOnce() + Send>) + Send + Sync>;
/// A program that opens a folder: the file browser (id `files`, always first), `vscode` or `zed`.
#[derive(Clone)]
pub struct OpenTarget {
    pub id: &'static str,
    /// The app's name.
    pub label: String,
}

/// A line in a file, and optionally a column in it.
pub type Line = (u32, Option<u32>);

/// Runs a target (id) on a folder or file; an editor puts the cursor at the line when given one.
pub type OpenFn = Arc<dyn Fn(&str, &Path, Option<Line>) + Send + Sync>;

/// The programs on this machine that open a folder, and how to run one (target id, folder).
#[derive(Clone)]
pub struct OpenDir {
    pub targets: Vec<OpenTarget>,
    pub open: OpenFn,
}
pub type OpenMemoryHook = Arc<dyn Fn(&str, &Path) + Send + Sync>;
pub type LoadPrefHook = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
pub type SavePrefHook = Arc<dyn Fn(&str, &str) -> Result<(), String> + Send + Sync>;
pub type SaveBoundsHook = Arc<dyn Fn(&Window) -> Result<(), String> + Send + Sync>;
pub type SetBadgeHook = Arc<dyn Fn(u32) + Send + Sync>;
/// What an upload gives back: the saved file's path on the chat's machine, or why it failed.
pub type UploadResult = std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>>>>;
/// Saves a file (session id, file name, bytes) on the server for that chat.
pub type UploadHook = Arc<dyn Fn(&str, String, Vec<u8>) -> UploadResult + Send + Sync>;
/// `UploadHook` for one chat (file name, bytes).
pub type Upload = std::rc::Rc<dyn Fn(String, Vec<u8>) -> UploadResult>;

#[derive(Clone)]
pub struct PushHooks {
    pub is_subscribed: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Toggles Web Push subscription synchronously inside the user gesture; completion arrives on
    /// `events` (`Ok(subscribed)` or `Err(message)`).
    pub toggle: Arc<dyn Fn() + Send + Sync>,
    pub events: async_channel::Receiver<Result<bool, String>>,
}

/// For a client without the server's fonts installed (the browser): fetches them from the server.
#[derive(Clone)]
pub struct FontHooks {
    /// Fetches the files for the fonts the settings name now; they arrive on `loaded`.
    pub reload: Arc<dyn Fn() + Send + Sync>,
    pub loaded: async_channel::Receiver<LoadedFonts>,
}

/// Font files to add to the text system, and the families the server resolved them to.
pub struct LoadedFonts {
    pub files: Vec<std::borrow::Cow<'static, [u8]>>,
    pub ui: String,
    pub code: String,
    pub term: String,
}

#[derive(Clone)]
pub struct HostHooks {
    pub notify: NotifyHook,
    pub open_memory: OpenMemoryHook,
    pub load_pref: LoadPrefHook,
    pub save_pref: SavePrefHook,
    pub save_window_bounds: Option<SaveBoundsHook>,
    pub set_badge: Option<SetBadgeHook>,
    pub push: Option<PushHooks>,
    /// External session deep links (e.g. `?session=<id>` or Service Worker notification click).
    pub open_session: Option<async_channel::Receiver<String>>,
    /// The server runs on this machine, so a path picked here means the same there.
    pub local_server: bool,
    /// Opens a folder in the file browser or an editor; none where those are not on the server's
    /// machine (the web, a window connected to another machine's server).
    pub open_dir: Option<OpenDir>,
    /// The server's base URL, without a trailing slash.
    pub server_url: String,
    /// None where the fonts are drawn by name from the system's own.
    pub fonts: Option<FontHooks>,
    /// Waddle draws the window's frame itself (see `app::frame`).
    pub own_frame: bool,
    /// Where a dropped file has no path the server can read (the browser): sends it to the server.
    pub upload: Option<UploadHook>,
}

impl Default for HostHooks {
    fn default() -> Self {
        Self {
            notify: Arc::new(|_, _, _| {}),
            open_memory: Arc::new(|_, _| {}),
            load_pref: Arc::new(|_| None),
            save_pref: Arc::new(|_, _| Ok(())),
            save_window_bounds: None,
            set_badge: None,
            push: None,
            open_session: None,
            local_server: false,
            open_dir: None,
            server_url: String::new(),
            fonts: None,
            own_frame: false,
            upload: None,
        }
    }
}

/// The size of the part of the window the app fills: without the shadow and the rim of a frame that
/// Waddle draws.
pub fn viewport(window: &Window) -> Size<Pixels> {
    let (all, shadow) = (window.viewport_size(), gpui_kit::component::window_paddings(window));
    let rim = |side: Pixels| if side > px(0.) { side + px(1.) } else { side };
    size(all.width - rim(shadow.left) - rim(shadow.right), all.height - rim(shadow.top) - rim(shadow.bottom))
}

/// GPUI keeps keyboard input mode through a file drag, and in it no hitbox counts as hovered, so a
/// drop after typing would land nowhere. Replaying the drag's move as a real one switches to mouse
/// mode. Call it from a window-wide `MouseMoveEvent` handler.
pub fn hover_while_dragging(ev: &gpui_kit::MouseMoveEvent, window: &mut Window, cx: &mut App) {
    if cx.has_active_drag() && window.last_input_was_keyboard() {
        let ev = ev.clone();
        window.defer(cx, move |window, cx| { window.dispatch_event(gpui_kit::PlatformInput::MouseMove(ev), cx); });
    }
}

/// Whether the current host is a touch-first device (iOS/Android, or a browser with a coarse
/// primary pointer such as iPadOS Safari in desktop mode).
pub fn is_touch(cx: &App) -> bool {
    let mobile_os = matches!(cx.platform_info().os, OperatingSystem::Ios | OperatingSystem::Android);
    #[cfg(target_family = "wasm")]
    {
        mobile_os
            || web_sys::window()
                .and_then(|w| w.match_media("(pointer: coarse)").ok().flatten())
                .is_some_and(|m| m.matches())
    }
    #[cfg(not(target_family = "wasm"))]
    {
        mobile_os
    }
}

/// Whether the browser asks for reduced motion; gpui-kit reads the desktops' own setting.
#[cfg(target_family = "wasm")]
pub fn prefers_reduced_motion() -> bool {
    web_sys::window()
        .and_then(|w| w.match_media("(prefers-reduced-motion: reduce)").ok().flatten())
        .is_some_and(|m| m.matches())
}

/// Whether a touch device's on-screen keyboard is currently open.
pub fn touch_keyboard_open(window: &Window, cx: &App) -> bool {
    let bottom_obscured = window.viewport_size().height - window.fully_visible_bounds().bottom();
    is_touch(cx) && (bottom_obscured - window.insets().safe_area.bottom) > gpui_kit::px(80.)
}

/// True CSS `env(safe-area-inset-bottom)` on wasm, or GPUI's `safe_area.bottom` on native.
///
/// On iOS standalone PWAs with `height: 100vh`, WebKit reports `documentElement.clientHeight`
/// shorter than `100vh` by `safe-area-inset-top`, which causes `gpui_platform_web` to add that
/// shortfall onto `window.insets().safe_area.bottom`.
pub fn safe_area_bottom(window: &Window) -> gpui_kit::Pixels {
    #[cfg(target_family = "wasm")]
    {
        if let Some(el) = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.get_element_by_id("safe-bottom-probe"))
        {
            return gpui_kit::px(el.get_bounding_client_rect().height().max(0.) as f32);
        }
    }
    window.insets().safe_area.bottom.max(gpui_kit::px(0.))
}

/// Synchronously mirrors a [`gpui_kit::TextInputConfiguration`] onto `gpui_platform_web`'s hidden IME
/// `<textarea>` before `window.request_virtual_keyboard()` focuses it.
///
/// `InputBaseState::on_mouse_down` calls `request_virtual_keyboard()` before GPUI paints the focus
/// change and runs `apply_text_input_configuration()`, so iOS WebKit otherwise snapshots the
/// previous input's (or default `autocorrect="off"`) traits when starting the keyboard session.
pub fn apply_web_text_input_config(#[allow(unused)] config: &gpui_kit::TextInputConfiguration) {
    #[cfg(target_family = "wasm")]
    {
        use wasm_bindgen::JsCast;

        let Some(el) = ime_textarea() else { return };
        if let Ok(html) = el.clone().dyn_into::<web_sys::HtmlElement>() {
            html.set_spellcheck(config.suggestions);
        }
        for (name, value) in web_text_input_attributes(config) {
            let _ = match value {
                Some(value) => el.set_attribute(name, value),
                None => el.remove_attribute(name),
            };
        }
    }
}

/// Dismisses the touch keyboard when focus moves without a tap (a task switch, a palette pick) to
/// an input that wants other keyboard traits than the open keyboard has. iOS WebKit reads the traits
/// only when a keyboard session starts and keeps them while the keyboard stays open, so the composer
/// would otherwise get the palette's or a terminal's keyboard, without autocorrect. The tap that
/// then focuses the input starts a new session with its own traits.
pub fn dismiss_keyboard_for_other_traits(
    #[allow(unused)] config: &gpui_kit::TextInputConfiguration,
    #[allow(unused)] window: &Window,
    #[allow(unused)] cx: &App,
) {
    #[cfg(target_family = "wasm")]
    {
        let Some(el) = ime_textarea() else { return };
        let focused = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.active_element())
            .is_some_and(|active| active == el);
        let keyboard_armed = el.get_attribute("inputmode").as_deref() != Some("none");
        let other_traits = web_text_input_attributes(config)
            .into_iter()
            .any(|(name, value)| el.get_attribute(name).as_deref() != value);
        if is_touch(cx) && focused && keyboard_armed && other_traits {
            window.dismiss_virtual_keyboard();
        }
    }
}

/// `gpui_platform_web`'s hidden IME `<textarea>`.
#[cfg(target_family = "wasm")]
fn ime_textarea() -> Option<web_sys::Element> {
    web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.query_selector("body > textarea").ok().flatten())
}

/// The keyboard-trait attributes `gpui_platform_web` gives its IME `<textarea>` for `config`; `None`
/// removes the attribute.
#[cfg(target_family = "wasm")]
fn web_text_input_attributes(config: &gpui_kit::TextInputConfiguration) -> [(&'static str, Option<&'static str>); 4] {
    use gpui_kit::{Autocapitalize, TextInputAction};

    let on_off = |enabled: bool| if enabled { "on" } else { "off" };
    let autocapitalize = match config.autocapitalize {
        Autocapitalize::None => "off",
        Autocapitalize::Words => "words",
        Autocapitalize::Sentences => "sentences",
        Autocapitalize::Characters => "characters",
    };
    let enter_key_hint = match config.input_action {
        TextInputAction::Unspecified => None,
        TextInputAction::Enter => Some("enter"),
        TextInputAction::Done => Some("done"),
        TextInputAction::Go => Some("go"),
        TextInputAction::Next => Some("next"),
        TextInputAction::Previous => Some("previous"),
        TextInputAction::Search => Some("search"),
        TextInputAction::Send => Some("send"),
    };
    [
        ("autocomplete", Some(on_off(config.suggestions))),
        ("autocorrect", Some(on_off(config.autocorrect))),
        ("autocapitalize", Some(autocapitalize)),
        ("enterkeyhint", enter_key_hint),
    ]
}

pub fn new_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub fn now_ms() -> u64 {
    #[cfg(not(target_family = "wasm"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64
    }
    #[cfg(target_family = "wasm")]
    {
        js_sys::Date::now() as u64
    }
}

pub fn now_secs() -> i64 {
    (now_ms() / 1000) as i64
}

/// Local `(weekday 0 = Sunday, hour, minute)` for a Unix timestamp in seconds.
pub fn local(t: i64) -> (i32, i32, i32) {
    #[cfg(not(target_family = "wasm"))]
    {
        unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            libc::localtime_r(&(t as libc::time_t), &mut tm);
            (tm.tm_wday, tm.tm_hour, tm.tm_min)
        }
    }
    #[cfg(target_family = "wasm")]
    {
        let d = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64((t as f64) * 1000.0));
        (d.get_day() as i32, d.get_hours() as i32, d.get_minutes() as i32)
    }
}

/// Normalizes a browser MIME type or filename extension to a supported image MIME type.
pub fn image_mime(mime: &str, name: &str) -> Option<&'static str> {
    if let Some(kind) = waddle_protocol::chat::ImageKind::from_mime(mime) {
        return Some(kind.mime());
    }
    match mime.trim().to_ascii_lowercase().as_str() {
        "" | "application/octet-stream" => match name.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase()).as_deref() {
            Some("png") => Some("image/png"),
            Some("jpg" | "jpeg") => Some("image/jpeg"),
            Some("gif") => Some("image/gif"),
            Some("webp") => Some("image/webp"),
            _ => None,
        },
        _ => None,
    }
}

/// Reads browser `File` objects, each with a tag, and passes the `(tag, bytes)` pairs of those
/// that read to `on_done` once every reader finishes.
#[cfg(target_family = "wasm")]
pub fn read_files<T: 'static>(files: Vec<(T, web_sys::File)>, on_done: impl FnOnce(Vec<(T, Vec<u8>)>) + 'static) {
    use std::cell::RefCell;
    use std::rc::Rc;
    use wasm_bindgen::JsCast;
    use wasm_bindgen::closure::Closure;

    let mut started = Vec::with_capacity(files.len());
    for (tag, file) in files {
        if let Ok(reader) = web_sys::FileReader::new() {
            started.push((tag, file, reader));
        }
    }
    if started.is_empty() { return }
    type Read<T> = Rc<RefCell<Vec<(T, Vec<u8>)>>>;
    let out: Read<T> = Rc::new(RefCell::new(Vec::with_capacity(started.len())));
    let remaining = Rc::new(RefCell::new(started.len()));
    let on_done = Rc::new(RefCell::new(Some(on_done)));

    for (tag, file, reader) in started {
        let reader_ref = reader.clone();
        let out_c = out.clone();
        let rem_c = remaining.clone();
        let cb_c = on_done.clone();
        let onload = Closure::once(move |_ev: web_sys::Event| {
            if let Ok(val) = reader_ref.result()
                && let Ok(ab) = val.dyn_into::<js_sys::ArrayBuffer>()
            {
                out_c.borrow_mut().push((tag, js_sys::Uint8Array::new(&ab).to_vec()));
            }
            let mut rem = rem_c.borrow_mut();
            *rem = rem.saturating_sub(1);
            if *rem == 0
                && let Some(cb) = cb_c.borrow_mut().take()
            {
                let items = std::mem::take(&mut *out_c.borrow_mut());
                cb(items);
            }
        });
        reader.set_onloadend(Some(onload.as_ref().unchecked_ref()));
        onload.forget();
        let _ = reader.read_as_array_buffer(&file);
    }
}

/// Reads browser image `File` objects (with their MIME type) into `(mime, bytes)` pairs, sniffing
/// the type from the bytes.
#[cfg(target_family = "wasm")]
pub fn read_image_files(
    files: Vec<(String, web_sys::File)>,
    on_done: impl FnOnce(Vec<(String, Vec<u8>)>) + 'static,
) {
    read_files(files, move |read| {
        on_done(
            read.into_iter()
                .filter(|(_, bytes)| !bytes.is_empty())
                .map(|(mime, bytes)| (waddle_protocol::chat::sniff_image_mime(&bytes, &mime).to_string(), bytes))
                .collect(),
        )
    });
}

/// A browser file drag over the page, at a position in the window.
#[cfg(target_family = "wasm")]
pub enum WebDrag {
    Over(gpui_kit::Point<gpui_kit::Pixels>),
    Leave,
    Drop(gpui_kit::Point<gpui_kit::Pixels>),
}

#[cfg(target_family = "wasm")]
thread_local! {
    static DROPPED: std::cell::RefCell<Vec<web_sys::File>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The files of the last browser drop, once: an `ExternalPaths` drop in the browser carries no
/// paths, so its handler takes the files from here.
#[cfg(target_family = "wasm")]
pub fn take_dropped_files() -> Vec<web_sys::File> {
    DROPPED.with(|d| std::mem::take(&mut *d.borrow_mut()))
}

/// Listens for the browser dragging files over the page and dropping them (see `WebDrag`), keeping
/// the dropped files for `take_dropped_files`. `gpui_platform_web` only stops the browser from opening a
/// dropped file.
#[cfg(target_family = "wasm")]
pub fn listen_web_file_drag(on_drag: impl Fn(WebDrag) + 'static) {
    use std::rc::Rc;
    use wasm_bindgen::JsCast;
    use wasm_bindgen::closure::Closure;

    let Some(window) = web_sys::window() else { return };
    let on_drag = Rc::new(on_drag);
    // Positions relative to GPUI's canvas, as `gpui_platform_web` reports pointer events.
    let position = |ev: &web_sys::DragEvent| {
        let rect = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.query_selector("canvas").ok().flatten())
            .map(|c| c.get_bounding_client_rect());
        let (left, top) = rect.map(|r| (r.left(), r.top())).unwrap_or_default();
        gpui_kit::point(gpui_kit::px((ev.client_x() as f64 - left) as f32), gpui_kit::px((ev.client_y() as f64 - top) as f32))
    };
    let has_files = |ev: &web_sys::DragEvent| {
        ev.data_transfer().is_some_and(|dt| dt.types().iter().any(|t| t.as_string().as_deref() == Some("Files")))
    };
    for name in ["dragover", "dragleave", "drop"] {
        let on_drag = on_drag.clone();
        let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
            let Ok(ev) = ev.dyn_into::<web_sys::DragEvent>() else { return };
            if !has_files(&ev) { return }
            match name {
                "dragover" => {
                    ev.prevent_default();
                    on_drag(WebDrag::Over(position(&ev)));
                }
                // Fires on every element the drag crosses; only one without a next target leaves the page.
                "dragleave" => {
                    if ev.related_target().is_none() {
                        on_drag(WebDrag::Leave);
                    }
                }
                _ => {
                    ev.prevent_default();
                    let mut files = Vec::new();
                    if let Some(list) = ev.data_transfer().and_then(|dt| dt.files()) {
                        for i in 0..list.length() {
                            files.extend(list.get(i));
                        }
                    }
                    DROPPED.with(|d| *d.borrow_mut() = files);
                    on_drag(WebDrag::Drop(position(&ev)));
                }
            }
        });
        let _ = window.add_event_listener_with_callback_and_bool(name, cb.as_ref().unchecked_ref(), true);
        cb.forget();
    }
}

/// Opens a browser `<input type="file" accept="image/*" multiple>` picker on wasm and delivers
/// `(mime, bytes)` pairs via `on_done`.
#[cfg(target_family = "wasm")]
pub fn pick_images_web(on_done: impl FnOnce(Vec<(String, Vec<u8>)>) + 'static) {
    use wasm_bindgen::JsCast;
    use wasm_bindgen::closure::Closure;

    let Some(window) = web_sys::window() else { return };
    let Some(doc) = window.document() else { return };
    let Ok(el) = doc.create_element("input") else { return };
    let Ok(input) = el.dyn_into::<web_sys::HtmlInputElement>() else { return };
    input.set_type("file");
    input.set_accept("image/png,image/jpeg,image/gif,image/webp");
    input.set_multiple(true);

    let input_ref = input.clone();
    let onchange = Closure::once(move |_ev: web_sys::Event| {
        let Some(list) = input_ref.files() else { return };
        let mut files = Vec::new();
        for i in 0..list.length() {
            let Some(file) = list.get(i) else { continue };
            let mime = image_mime(&file.type_(), &file.name()).unwrap_or("image/png").to_string();
            files.push((mime, file));
        }
        read_image_files(files, on_done);
    });
    input.set_onchange(Some(onchange.as_ref().unchecked_ref()));
    onchange.forget();
    input.click();
}

/// Listens for browser DOM `paste` events containing image files (e.g. keyboard paste, Safari
/// Edit -> Paste, iOS pinch-out) and delivers `(mime, bytes)` pairs while `accepts_images` is true.
///
/// `gpui-base`'s `InputBaseState` does not override `EntityInputHandler::paste`, so images pasted
/// through `gpui_platform_web`'s DOM paste handler are otherwise dropped.
#[cfg(target_family = "wasm")]
pub fn listen_web_paste_images(
    accepts_images: std::rc::Rc<std::cell::Cell<bool>>,
    on_images: impl Fn(Vec<(String, Vec<u8>)>) + 'static,
) {
    use std::rc::Rc;
    use wasm_bindgen::JsCast;
    use wasm_bindgen::closure::Closure;

    let Some(window) = web_sys::window() else { return };
    let on_images = Rc::new(on_images);
    let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
        if !accepts_images.get() { return }
        let Ok(paste) = ev.dyn_into::<web_sys::ClipboardEvent>() else { return };
        let Some(data) = paste.clipboard_data() else { return };

        // Collect File handles synchronously before the browser clears clipboardData.
        let mut files = Vec::new();
        let items = data.items();
        for i in 0..items.length() {
            let Some(item) = items.get(i) else { continue };
            if item.kind() != "file" { continue }
            let Ok(Some(file)) = item.get_as_file() else { continue };
            let Some(mime) = image_mime(&item.type_(), &file.name())
                .or_else(|| image_mime(&file.type_(), &file.name()))
            else { continue };
            files.push((mime.to_string(), file));
        }
        // WebKit can expose pasted images on `clipboardData.files` when `items` omits them.
        if files.is_empty()
            && let Some(list) = data.files()
        {
            for i in 0..list.length() {
                let Some(file) = list.get(i) else { continue };
                let Some(mime) = image_mime(&file.type_(), &file.name()) else { continue };
                files.push((mime.to_string(), file));
            }
        }
        if files.is_empty() { return }

        paste.prevent_default();
        paste.stop_propagation();
        let on_images = on_images.clone();
        read_image_files(files, move |images| {
            if !images.is_empty() {
                on_images(images);
            }
        });
    });
    let _ = window.add_event_listener_with_callback_and_bool("paste", cb.as_ref().unchecked_ref(), true);
    cb.forget();
}

#[cfg(target_family = "wasm")]
thread_local! {
    static TOUCH_PINCHING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the current or last touch on a touchscreen put two fingers down (`listen_web_pinch`):
/// GPUI still reports the first finger's pan, and its momentum after the fingers lift. Always
/// false on native.
pub fn touch_pinching() -> bool {
    #[cfg(target_family = "wasm")]
    { TOUCH_PINCHING.with(|p| p.get()) }
    #[cfg(not(target_family = "wasm"))]
    { false }
}

/// Reports two-finger pinches on the page as `(scale factor, centre, previous centre)` in
/// window coordinates: GPUI's touch recognizer has no pinch on the web.
#[cfg(target_family = "wasm")]
pub fn listen_web_pinch(on_pinch: impl Fn(f32, gpui_kit::Point<gpui_kit::Pixels>, gpui_kit::Point<gpui_kit::Pixels>) + 'static) {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::rc::Rc;
    use gpui_kit::{point, px};
    use wasm_bindgen::JsCast;
    use wasm_bindgen::closure::Closure;

    let Some(window) = web_sys::window() else { return };
    let touches: Rc<RefCell<BTreeMap<i32, (f32, f32)>>> = Rc::default();
    let pair = |t: &BTreeMap<i32, (f32, f32)>| {
        let mut it = t.values();
        let (a, b) = (it.next()?, it.next()?);
        let centre = point(px((a.0 + b.0) / 2.), px((a.1 + b.1) / 2.));
        Some((centre, ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()))
    };
    let cb = Closure::<dyn FnMut(web_sys::PointerEvent)>::new(move |ev: web_sys::PointerEvent| {
        if ev.pointer_type() != "touch" { return }
        let mut t = touches.borrow_mut();
        let at = (ev.offset_x() as f32, ev.offset_y() as f32);
        match ev.type_().as_str() {
            "pointerdown" => {
                if t.is_empty() { TOUCH_PINCHING.with(|p| p.set(false)) }
                t.insert(ev.pointer_id(), at);
            }
            "pointermove" if t.contains_key(&ev.pointer_id()) => {
                let before = pair(&t);
                t.insert(ev.pointer_id(), at);
                if let (Some((c0, d0)), Some((c1, d1))) = (before, pair(&t))
                    && d0 > 0.
                {
                    on_pinch(d1 / d0, c1, c0);
                }
            }
            _ => { t.remove(&ev.pointer_id()); }
        }
        if t.len() >= 2 { TOUCH_PINCHING.with(|p| p.set(true)) }
    });
    for name in ["pointerdown", "pointermove", "pointerup", "pointercancel"] {
        let _ = window.add_event_listener_with_callback_and_bool(name, cb.as_ref().unchecked_ref(), true);
    }
    cb.forget();
}

/// Handles GPUI's `Paste` action on wasm (e.g. iOS Safari's touch edit menu "Paste" button or
/// `Cmd+V`/`Ctrl+V`), where synchronous `read_from_clipboard()` is always `None`.
///
/// Starts `read_from_clipboard_async()` synchronously inside the user activation that dispatched
/// `Paste`, attaches any clipboard images via `on_images`, and falls back to inserting clipboard
/// text into `input` when no images are present.
#[cfg(target_family = "wasm")]
pub fn paste_textarea_web(
    input: gpui_kit::Entity<gpui_kit::component::input::TextareaState>,
    window: &mut Window,
    cx: &mut App,
    on_images: impl FnOnce(Vec<(String, Vec<u8>)>, &mut Window, &mut App) + 'static,
    on_unavailable: impl FnOnce(&mut App) + 'static,
) {
    use gpui_kit::Focusable as _;

    cx.stop_propagation();
    input.update(cx, |s, cx| s.close_edit_menu(cx));
    let read = cx.read_from_clipboard_async();
    let before = input.read(cx).value();
    window
        .spawn(cx, async move |cx| match read.await {
            Ok(Some(clipboard)) => {
                let images = crate::composer::clipboard_images(&clipboard);
                cx.update(|window, cx| {
                    if !images.is_empty() {
                        on_images(images, window, cx);
                    } else if let Some(text) = clipboard.text().filter(|t| !t.is_empty())
                        && input.read(cx).focus_handle(cx).is_focused(window)
                        && input.read(cx).value() == before
                    {
                        input.update(cx, |s, cx| s.replace(text, window, cx));
                    }
                })
                .ok();
            }
            Ok(None) => {}
            Err(gpui_kit::ClipboardReadError::Unavailable) => {
                cx.update(|_, cx| on_unavailable(cx)).ok();
            }
            Err(_) => {}
        })
        .detach();
}

#[cfg(test)]
mod tests {
    use super::image_mime;

    #[test]
    fn resolves_image_mime_and_extension_fallback() {
        assert_eq!(image_mime("image/png", ""), Some("image/png"));
        assert_eq!(image_mime("IMAGE/JPG", ""), Some("image/jpeg"));
        assert_eq!(image_mime("image/jpeg", ""), Some("image/jpeg"));
        assert_eq!(image_mime("image/gif", ""), Some("image/gif"));
        assert_eq!(image_mime("image/webp", ""), Some("image/webp"));
        assert_eq!(image_mime("", "photo.JPEG"), Some("image/jpeg"));
        assert_eq!(image_mime("application/octet-stream", "shot.png"), Some("image/png"));
        assert_eq!(image_mime("text/plain", "shot.png"), None);
        assert_eq!(image_mime("", "notes.txt"), None);
    }
}
