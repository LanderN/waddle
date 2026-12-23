//! Browser entry point (`wasm32-unknown-unknown`) for Waddle: fetches host fonts from
//! `waddle serve`, connects over WebSocket, wires browser `HostHooks`, and runs `waddle-ui` on
//! GPUI's single-threaded web canvas.

mod push;
mod transport;

use std::borrow::Cow;
use std::sync::Arc;

use gpui_kit::*;
use waddle_ui::AppAssets;
use waddle_ui::app::Waddle;
use waddle_ui::platform::{FontHooks, HostHooks, LoadedFonts, PushHooks};
use serde::Deserialize;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};

#[derive(Deserialize)]
struct FontEntry {
    url: String,
}

#[derive(Deserialize)]
struct FontManifest {
    ui_family: String,
    mono_family: String,
    term_family: String,
    files: Vec<FontEntry>,
}

#[wasm_bindgen(start)]
pub fn start() {
    gpui_kit::platform::web_init();
    spawn_local(async {
        let base = current_base_url();
        let initial_session = push::take_initial_session();
        let (open_tx, open_rx) = async_channel::unbounded::<String>();
        if let Some(sid) = initial_session {
            let _ = open_tx.try_send(sid);
        }
        let (push_tx, push_rx) = async_channel::unbounded::<Result<bool, String>>();

        set_loading_status("Loading fonts…");
        let (fonts, manifest) = load_fonts(&base).await;
        if let Some(m) = manifest {
            waddle_ui::theme::set_fonts(m.ui_family, m.mono_family, m.term_family);
        }
        push::init(
            &base,
            {
                let tx = push_tx.clone();
                move |on| { let _ = tx.try_send(Ok(on)); }
            },
            {
                let tx = push_tx.clone();
                move |err| { let _ = tx.try_send(Err(err)); }
            },
            {
                let tx = open_tx.clone();
                move |sid| { let _ = tx.try_send(sid); }
            },
        )
        .await;

        set_loading_status("Initializing renderer…");
        let ws_url = current_ws_url(&base);
        let client = transport::connect(ws_url);
        let hooks = web_hooks(base.clone(), push_rx, open_rx);

        gpui_kit::platform::single_threaded_web()
            .with_assets(AppAssets::new(base).with_svg_font(fonts.first().cloned()))
            .run(move |cx| {
                if !fonts.is_empty() {
                    let _ = cx.text_system().add_fonts(fonts);
                }
                gpui_kit::init(cx);
                cx.set_http_client(Arc::new(gpui_kit::web::FetchHttpClient::new(cx.foreground_executor().to_send())));
                let (client, hooks) = (client.clone(), hooks.clone());
                gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                    remove_loading();
                    cx.new(|cx| Waddle::new(client, hooks, window, cx))
                })
                .detach();
            });
    });
}

fn set_loading_status(msg: &str) {
    if let Some(el) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_element_by_id("loading"))
    {
        el.set_text_content(Some(msg));
    }
}

fn remove_loading() {
    if let Some(el) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_element_by_id("loading"))
    {
        el.remove();
    }
}

/// Base HTTP URL without trailing slash (e.g. `http://100.98.128.86:7420` or
/// `https://host.ts.net/waddle`), so API, asset, and WebSocket paths work both at root and under
/// a reverse-proxy subpath.
fn current_base_url() -> String {
    let Some(window) = web_sys::window() else {
        return "http://127.0.0.1:7420".into();
    };
    let loc = window.location();
    let origin = loc
        .origin()
        .ok()
        .filter(|o| !o.is_empty() && o != "null")
        .unwrap_or_else(|| "http://127.0.0.1:7420".into());
    let pathname = loc.pathname().unwrap_or_default();
    let dir = match pathname.rsplit_once('/') {
        Some((prefix, _)) => prefix,
        None => "",
    };
    format!("{}{}", origin.trim_end_matches('/'), dir.trim_end_matches('/'))
}

fn current_ws_url(base: &str) -> String {
    if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}/ws")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}/ws")
    } else {
        format!("ws://{base}/ws")
    }
}

fn join_base(base: &str, path: &str) -> String {
    let rel = path.trim_start_matches('/');
    format!("{}/{rel}", base.trim_end_matches('/'))
}

async fn load_fonts(base: &str) -> (Vec<Cow<'static, [u8]>>, Option<FontManifest>) {
    let Some(window) = web_sys::window() else { return (vec![], None) };
    let Ok(resp_val) = JsFuture::from(window.fetch_with_str(&join_base(base, "api/fonts"))).await else {
        return (vec![], None);
    };
    let Ok(resp) = resp_val.dyn_into::<web_sys::Response>() else { return (vec![], None) };
    if !resp.ok() { return (vec![], None) }
    let Ok(text_promise) = resp.text() else { return (vec![], None) };
    let Ok(text_val) = JsFuture::from(text_promise).await else { return (vec![], None) };
    let Some(text) = text_val.as_string() else { return (vec![], None) };
    let Ok(manifest) = serde_json::from_str::<FontManifest>(&text) else { return (vec![], None) };

    // Kick off all font downloads in parallel, then await their responses.
    let fetches: Vec<_> = manifest
        .files
        .iter()
        .map(|entry| JsFuture::from(window.fetch_with_str(&join_base(base, &entry.url))))
        .collect();
    let mut bytes_list = Vec::with_capacity(fetches.len());
    for fut in fetches {
        if let Ok(r_val) = fut.await
            && let Ok(r) = r_val.dyn_into::<web_sys::Response>()
            && r.ok()
            && let Ok(ab_promise) = r.array_buffer()
            && let Ok(ab_val) = JsFuture::from(ab_promise).await
        {
            let bytes = js_sys::Uint8Array::new(&ab_val).to_vec();
            if !bytes.is_empty() {
                bytes_list.push(Cow::Owned(bytes));
            }
        }
    }
    (bytes_list, Some(manifest))
}

/// Posts a file dropped on a chat's composer to the server (`/api/sessions/<id>/upload`) and gives
/// back the path it was saved at.
async fn upload(base: String, session: String, name: String, bytes: Vec<u8>) -> Result<String, String> {
    let window = web_sys::window().ok_or("no window")?;
    let url = join_base(
        &base,
        &format!("api/sessions/{}/upload?name={}", js_sys::encode_uri_component(&session), js_sys::encode_uri_component(&name)),
    );
    let init = web_sys::RequestInit::new();
    init.set_method("POST");
    init.set_body(&js_sys::Uint8Array::from(bytes.as_slice()));
    let resp = JsFuture::from(window.fetch_with_str_and_init(&url, &init)).await.map_err(|_| "server not reachable".to_string())?;
    let resp: web_sys::Response = resp.dyn_into().map_err(|_| "no response".to_string())?;
    let text = match resp.text() {
        Ok(promise) => JsFuture::from(promise).await.ok().and_then(|t| t.as_string()).unwrap_or_default(),
        Err(_) => String::new(),
    };
    if !resp.ok() {
        return Err(if text.is_empty() { format!("HTTP {}", resp.status()) } else { text });
    }
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| v["path"].as_str().map(String::from))
        .ok_or_else(|| "unexpected reply".to_string())
}

fn web_hooks(
    base: String,
    push_events: async_channel::Receiver<Result<bool, String>>,
    open_session: async_channel::Receiver<String>,
) -> HostHooks {
    let fonts = Some(font_hooks(base.clone()));
    let upload_base = base.clone();
    let server_url = base.clone();
    HostHooks {
        notify: Arc::new(|title, body, _clicked| {
            // Skip foreground Notification API when Web Push is active so desktop browsers do not
            // double-notify and iOS never invokes unsupported page-context `new Notification()`.
            if push::is_push_subscribed() {
                return;
            }
            let has_notif = web_sys::window()
                .and_then(|w| js_sys::Reflect::has(w.as_ref(), &JsValue::from_str("Notification")).ok())
                .unwrap_or(false);
            if has_notif && web_sys::Notification::permission() == web_sys::NotificationPermission::Granted {
                let opts = web_sys::NotificationOptions::new();
                opts.set_body(&body);
                let _ = web_sys::Notification::new_with_options(&title, &opts);
            }
        }),
        open_memory: Arc::new(move |bot, _path| {
            if let Some(window) = web_sys::window() {
                let url = join_base(&base, &format!("api/bots/{bot}/memory"));
                let _ = window.open_with_url_and_target(&url, "_blank");
            }
        }),
        load_pref: Arc::new(|key| {
            let storage = web_sys::window()?.local_storage().ok()??;
            storage.get_item(&format!("waddle:{key}")).ok()?
        }),
        save_pref: Arc::new(|key, value| {
            if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok()).flatten() {
                storage
                    .set_item(&format!("waddle:{key}"), value)
                    .map_err(|_| "localStorage write failed".to_string())?;
            }
            Ok(())
        }),
        save_window_bounds: None,
        set_badge: Some(Arc::new(push::set_app_badge)),
        push: Some(PushHooks {
            is_subscribed: Arc::new(push::is_push_subscribed),
            toggle: Arc::new(push::toggle_push),
            events: push_events,
        }),
        open_session: Some(open_session),
        local_server: false,
        open_dir: None,
        server_url,
        fonts,
        own_frame: false,
        upload: Some(Arc::new(move |session, name, bytes| Box::pin(upload(upload_base.clone(), session.to_string(), name, bytes)))),
    }
}

/// Fetches the fonts the settings name from the server again when they change.
fn font_hooks(base: String) -> FontHooks {
    let (tx, loaded) = async_channel::unbounded::<LoadedFonts>();
    FontHooks {
        reload: Arc::new(move || {
            let (base, tx) = (base.clone(), tx.clone());
            spawn_local(async move {
                if let (files, Some(m)) = load_fonts(&base).await {
                    let _ = tx.try_send(LoadedFonts { files, ui: m.ui_family, code: m.mono_family, term: m.term_family });
                }
            });
        }),
        loaded,
    }
}
