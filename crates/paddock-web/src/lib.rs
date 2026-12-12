//! Browser entry point (`wasm32-unknown-unknown`) for Paddock: fetches host fonts from
//! `paddock serve`, connects over WebSocket, wires browser `HostHooks`, and runs `paddock-ui` on
//! GPUI's single-threaded web canvas.

mod transport;

use std::borrow::Cow;
use std::sync::Arc;

use gpui_kit::*;
use paddock_ui::AppAssets;
use paddock_ui::app::Paddock;
use paddock_ui::platform::HostHooks;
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
        let (fonts, manifest) = load_fonts().await;
        if let Some(m) = manifest {
            paddock_ui::theme::set_fonts(m.ui_family, m.mono_family, m.term_family);
        }
        let origin = current_origin();
        let ws_url = current_ws_url();
        let client = transport::connect(ws_url);
        let hooks = web_hooks();

        gpui_kit::platform::single_threaded_web()
            .with_assets(AppAssets::new(origin))
            .run(move |cx| {
                if !fonts.is_empty() {
                    let _ = cx.text_system().add_fonts(fonts);
                }
                gpui_kit::init(cx);
                let (client, hooks) = (client.clone(), hooks.clone());
                gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                    cx.new(|cx| Paddock::new(client, hooks, window, cx))
                })
                .detach();
            });
    });
}

fn current_origin() -> String {
    web_sys::window()
        .and_then(|w| w.location().origin().ok())
        .filter(|o| !o.is_empty() && o != "null")
        .unwrap_or_else(|| "http://127.0.0.1:7420".into())
}

fn current_ws_url() -> String {
    let Some(window) = web_sys::window() else {
        return "ws://127.0.0.1:7420/ws".into();
    };
    let loc = window.location();
    let proto = loc.protocol().unwrap_or_else(|_| "http:".into());
    let host = loc.host().unwrap_or_else(|_| "127.0.0.1:7420".into());
    let scheme = if proto == "https:" { "wss" } else { "ws" };
    format!("{scheme}://{host}/ws")
}

async fn load_fonts() -> (Vec<Cow<'static, [u8]>>, Option<FontManifest>) {
    let Some(window) = web_sys::window() else { return (vec![], None) };
    let Ok(resp_val) = JsFuture::from(window.fetch_with_str("/api/fonts")).await else {
        return (vec![], None);
    };
    let Ok(resp) = resp_val.dyn_into::<web_sys::Response>() else { return (vec![], None) };
    if !resp.ok() { return (vec![], None) }
    let Ok(text_promise) = resp.text() else { return (vec![], None) };
    let Ok(text_val) = JsFuture::from(text_promise).await else { return (vec![], None) };
    let Some(text) = text_val.as_string() else { return (vec![], None) };
    let Ok(manifest) = serde_json::from_str::<FontManifest>(&text) else { return (vec![], None) };

    let mut bytes_list = Vec::new();
    for entry in &manifest.files {
        if let Ok(r_val) = JsFuture::from(window.fetch_with_str(&entry.url)).await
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

fn web_hooks() -> HostHooks {
    HostHooks {
        notify: Arc::new(|title, body, _clicked| {
            if web_sys::Notification::permission() == web_sys::NotificationPermission::Granted {
                let opts = web_sys::NotificationOptions::new();
                opts.set_body(&body);
                let _ = web_sys::Notification::new_with_options(&title, &opts);
            }
        }),
        open_memory: Arc::new(|bot, _path| {
            if let Some(window) = web_sys::window() {
                let _ = window.open_with_url_and_target(&format!("/api/bots/{bot}/memory"), "_blank");
            }
        }),
        load_pref: Arc::new(|key| {
            let storage = web_sys::window()?.local_storage().ok()??;
            storage.get_item(&format!("paddock:{key}")).ok()?
        }),
        save_pref: Arc::new(|key, value| {
            if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok()).flatten() {
                storage
                    .set_item(&format!("paddock:{key}"), value)
                    .map_err(|_| "localStorage write failed".to_string())?;
            }
            Ok(())
        }),
        save_window_bounds: None,
    }
}
