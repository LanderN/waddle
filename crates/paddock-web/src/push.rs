//! Rust bindings to `push.js` for Web Push subscription management, app icon badging, and
//! notification deep-link session opening.

use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

#[wasm_bindgen(module = "/src/push.js")]
extern "C" {
    fn init_push(
        base_url: &str,
        on_state: &js_sys::Function,
        on_error: &js_sys::Function,
        on_open_session: &js_sys::Function,
    ) -> js_sys::Promise;
    pub fn is_push_subscribed() -> bool;
    pub fn toggle_push();
    pub fn set_app_badge(count: u32);
    pub fn take_initial_session() -> Option<String>;
}

pub async fn init(
    base_url: &str,
    on_state: impl Fn(bool) + 'static,
    on_error: impl Fn(String) + 'static,
    on_open_session: impl Fn(String) + 'static,
) {
    let state_cb = Closure::<dyn Fn(bool)>::new(on_state);
    let err_cb = Closure::<dyn Fn(String)>::new(on_error);
    let open_cb = Closure::<dyn Fn(String)>::new(on_open_session);
    let promise = init_push(
        base_url,
        state_cb.as_ref().unchecked_ref(),
        err_cb.as_ref().unchecked_ref(),
        open_cb.as_ref().unchecked_ref(),
    );
    let _ = JsFuture::from(promise).await;
    // Retained by `push.js` for the page lifetime (toggle results and SW click messages).
    state_cb.forget();
    err_cb.forget();
    open_cb.forget();
}
