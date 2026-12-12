//! Small platform shims (time, UUIDs, client preferences, notifications, bot memory, image
//! picking) so `paddock-ui` compiles cleanly for both native desktop and `wasm32-unknown-unknown`.

use std::path::Path;
use std::sync::Arc;

use gpui_kit::{App, OperatingSystem, Window};

pub type NotifyHook = Arc<dyn Fn(String, String, Box<dyn FnOnce() + Send>) + Send + Sync>;
pub type OpenMemoryHook = Arc<dyn Fn(&str, &Path) + Send + Sync>;
pub type LoadPrefHook = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
pub type SavePrefHook = Arc<dyn Fn(&str, &str) -> Result<(), String> + Send + Sync>;
pub type SaveBoundsHook = Arc<dyn Fn(&Window) -> Result<(), String> + Send + Sync>;

#[derive(Clone)]
pub struct HostHooks {
    pub notify: NotifyHook,
    pub open_memory: OpenMemoryHook,
    pub load_pref: LoadPrefHook,
    pub save_pref: SavePrefHook,
    pub save_window_bounds: Option<SaveBoundsHook>,
}

impl Default for HostHooks {
    fn default() -> Self {
        Self {
            notify: Arc::new(|_, _, _| {}),
            open_memory: Arc::new(|_, _| {}),
            load_pref: Arc::new(|_| None),
            save_pref: Arc::new(|_, _| Ok(())),
            save_window_bounds: None,
        }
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

/// Opens a browser `<input type="file" accept="image/*" multiple>` picker on wasm and delivers
/// `(mime, bytes)` pairs via `on_done`.
#[cfg(target_family = "wasm")]
pub fn pick_images_web(on_done: impl FnOnce(Vec<(String, Vec<u8>)>) + 'static) {
    use std::cell::RefCell;
    use std::rc::Rc;
    use wasm_bindgen::JsCast;
    use wasm_bindgen::closure::Closure;

    let Some(window) = web_sys::window() else { return };
    let Some(doc) = window.document() else { return };
    let Ok(el) = doc.create_element("input") else { return };
    let Ok(input) = el.dyn_into::<web_sys::HtmlInputElement>() else { return };
    input.set_type("file");
    input.set_accept("image/png,image/jpeg,image/gif,image/webp");
    input.set_multiple(true);

    let on_done = Rc::new(RefCell::new(Some(on_done)));
    let input_ref = input.clone();
    let onchange = Closure::once(move |_ev: web_sys::Event| {
        let Some(files) = input_ref.files() else { return };
        let count = files.length();
        if count == 0 { return }
        type ImageList = Rc<RefCell<Vec<(String, Vec<u8>)>>>;
        let out: ImageList = Rc::new(RefCell::new(Vec::new()));
        let remaining = Rc::new(RefCell::new(count));
        for i in 0..count {
            let Some(file) = files.get(i) else { continue };
            let mime = file.type_();
            let mime = if mime.is_empty() { "image/png".to_string() } else { mime };
            let Ok(reader) = web_sys::FileReader::new() else { continue };
            let reader_ref = reader.clone();
            let out_c = out.clone();
            let rem_c = remaining.clone();
            let cb_c = on_done.clone();
            let onload = Closure::once(move |_ev: web_sys::Event| {
                if let Ok(val) = reader_ref.result()
                    && let Ok(ab) = val.dyn_into::<js_sys::ArrayBuffer>()
                {
                    let bytes = js_sys::Uint8Array::new(&ab).to_vec();
                    out_c.borrow_mut().push((mime, bytes));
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
    });
    input.set_onchange(Some(onchange.as_ref().unchecked_ref()));
    onchange.forget();
    input.click();
}
