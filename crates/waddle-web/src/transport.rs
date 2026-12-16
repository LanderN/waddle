//! Browser WebSocket transport (`web_sys::WebSocket`) with automatic reconnect, application-level
//! keepalive, and page-visibility recovery so mobile Safari never gets stuck on a half-open socket.

use std::cell::RefCell;
use std::rc::Rc;

use waddle_protocol::wire::{ClientMsg, ServerMsg};
use waddle_ui::client::{Client, TransportEvent};
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use wasm_bindgen_futures::spawn_local;
use web_sys::{CloseEvent, Event, MessageEvent, WebSocket};

const PING_INTERVAL_MS: i32 = 15_000;
const STALE_TIMEOUT_MS: f64 = 22_000.0;
const PROBE_TIMEOUT_MS: i32 = 3_000;
const CONNECT_TIMEOUT_MS: i32 = 10_000;
const PING_JSON: &str = r#"{"type":"ping"}"#;

struct Inner {
    url: String,
    generation: u64,
    socket: Option<WebSocket>,
    last_rx_ms: f64,
    reconnect_pending: bool,
    pending: Vec<String>,
    tx: async_channel::Sender<TransportEvent>,
}

pub fn connect(url: String) -> Client {
    let (tx, rx) = async_channel::unbounded();
    let (out_tx, out_rx) = async_channel::unbounded::<String>();
    let inner = Rc::new(RefCell::new(Inner {
        url,
        generation: 0,
        socket: None,
        last_rx_ms: js_sys::Date::now(),
        reconnect_pending: false,
        pending: Vec::new(),
        tx,
    }));
    open(inner.clone());
    install_keepalive(inner.clone());
    install_lifecycle_listeners(inner.clone());

    spawn_local(async move {
        while let Ok(text) = out_rx.recv().await {
            let failed = {
                let mut st = inner.borrow_mut();
                if let Some(ws) = &st.socket
                    && ws.ready_state() == WebSocket::OPEN
                {
                    if ws.send_with_str(&text).is_err() {
                        st.pending.push(text);
                        true
                    } else {
                        false
                    }
                } else {
                    st.pending.push(text);
                    false
                }
            };
            if failed {
                force_reconnect(&inner, "send failed".into());
            }
        }
    });

    Client::new(
        move |msg: ClientMsg| {
            if let Ok(text) = serde_json::to_string(&msg) {
                let _ = out_tx.try_send(text);
            }
        },
        rx,
    )
}

fn open(inner: Rc<RefCell<Inner>>) {
    let (url, my_gen) = {
        let mut st = inner.borrow_mut();
        st.reconnect_pending = false;
        if let Some(old) = st.socket.take() {
            let _ = old.close();
        }
        st.generation += 1;
        st.last_rx_ms = js_sys::Date::now();
        (st.url.clone(), st.generation)
    };
    let Ok(ws) = WebSocket::new(&url) else {
        schedule_reconnect(inner, "cannot open WebSocket".into());
        return;
    };

    let on_open_inner = inner.clone();
    let ws_open = ws.clone();
    let onopen = Closure::<dyn FnMut()>::new(move || {
        let mut st = on_open_inner.borrow_mut();
        if st.generation != my_gen { return }
        st.last_rx_ms = js_sys::Date::now();
        let queued = std::mem::take(&mut st.pending);
        for text in queued {
            if ws_open.send_with_str(&text).is_err() {
                st.pending.push(text);
            }
        }
        let _ = st.tx.try_send(TransportEvent::Connected);
    });
    ws.set_onopen(Some(onopen.as_ref().unchecked_ref()));
    onopen.forget();

    let on_msg_inner = inner.clone();
    let onmessage = Closure::<dyn FnMut(MessageEvent)>::new(move |ev: MessageEvent| {
        let tx = {
            let mut st = on_msg_inner.borrow_mut();
            if st.generation != my_gen { return }
            st.last_rx_ms = js_sys::Date::now();
            st.tx.clone()
        };
        let Some(text) = ev.data().as_string() else { return };
        match serde_json::from_str::<ServerMsg>(&text) {
            Ok(msg) => {
                let _ = tx.try_send(TransportEvent::Msg(Box::new(msg)));
            }
            Err(e) if msg_type(&text).as_deref() == Some("snapshot") => reload_for_server(&tx, &e),
            Err(_) => {}
        }
    });
    ws.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));
    onmessage.forget();

    // No `onerror`: `close` always follows `error`, which is a plain `Event` with no message.
    let on_close_inner = inner.clone();
    let onclose = Closure::<dyn FnMut(CloseEvent)>::new(move |ev: CloseEvent| {
        {
            let mut st = on_close_inner.borrow_mut();
            if st.generation != my_gen { return }
            st.socket = None;
        }
        let reason = if ev.reason().is_empty() {
            format!("closed ({})", ev.code())
        } else {
            ev.reason()
        };
        schedule_reconnect(on_close_inner.clone(), reason);
    });
    ws.set_onclose(Some(onclose.as_ref().unchecked_ref()));
    onclose.forget();

    inner.borrow_mut().socket = Some(ws);

    // A browser can leave a connect hanging for minutes (Chrome keeps one CONNECTING past two),
    // and the keepalive and the resume probe both leave a CONNECTING socket alone.
    let Some(window) = web_sys::window() else { return };
    let cb = Closure::once(move || {
        let hung = {
            let st = inner.borrow();
            st.generation == my_gen
                && st.socket.as_ref().is_some_and(|ws| ws.ready_state() == WebSocket::CONNECTING)
        };
        if hung {
            force_reconnect(&inner, "connect timed out".into());
        }
    });
    let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
        cb.as_ref().unchecked_ref(),
        CONNECT_TIMEOUT_MS,
    );
    cb.forget();
}

fn msg_type(text: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    Some(value.get("type")?.as_str()?.to_string())
}

/// A snapshot this page cannot read comes from a server deployed after the page loaded (a resumed
/// PWA keeps its old bundle): reload to fetch the server's bundle, at most once a minute so a
/// bundle that still cannot read it does not reload forever.
fn reload_for_server(tx: &async_channel::Sender<TransportEvent>, err: &serde_json::Error) {
    const KEY: &str = "waddle:reloaded-for-server";
    let Some(window) = web_sys::window() else { return };
    let now = js_sys::Date::now();
    let storage = window.session_storage().ok().flatten();
    let last = storage
        .as_ref()
        .and_then(|s| s.get_item(KEY).ok().flatten())
        .and_then(|v| v.parse::<f64>().ok());
    if last.is_none_or(|t| now - t > 60_000.0)
        && let Some(s) = &storage
        && s.set_item(KEY, &now.to_string()).is_ok()
    {
        let _ = window.location().reload();
        return;
    }
    let _ = tx.try_send(TransportEvent::Disconnected(format!(
        "this page cannot read the server's state ({err}); reload it"
    )));
}

fn force_reconnect(inner: &Rc<RefCell<Inner>>, reason: String) {
    {
        let mut st = inner.borrow_mut();
        st.generation += 1;
        if let Some(ws) = st.socket.take() {
            let _ = ws.close();
        }
    }
    schedule_reconnect(inner.clone(), reason);
}

fn schedule_reconnect(inner: Rc<RefCell<Inner>>, reason: String) {
    {
        let mut st = inner.borrow_mut();
        let _ = st.tx.try_send(TransportEvent::Disconnected(reason));
        if st.reconnect_pending {
            return;
        }
        st.reconnect_pending = true;
    }
    let Some(window) = web_sys::window() else { return };
    let cb = Closure::once(move || open(inner));
    let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(cb.as_ref().unchecked_ref(), 1000);
    cb.forget();
}

fn install_keepalive(inner: Rc<RefCell<Inner>>) {
    let Some(window) = web_sys::window() else { return };
    let cb = Closure::<dyn FnMut()>::new(move || {
        let now = js_sys::Date::now();
        let action = {
            let st = inner.borrow();
            match &st.socket {
                Some(ws) if ws.ready_state() == WebSocket::OPEN => {
                    if now - st.last_rx_ms > STALE_TIMEOUT_MS {
                        Some(Err("connection timed out"))
                    } else if ws.send_with_str(PING_JSON).is_err() {
                        Some(Err("ping failed"))
                    } else {
                        None
                    }
                }
                Some(ws) if ws.ready_state() == WebSocket::CONNECTING => None,
                _ if !st.reconnect_pending => Some(Ok(())),
                _ => None,
            }
        };
        match action {
            Some(Err(why)) => force_reconnect(&inner, why.into()),
            Some(Ok(())) => open(inner.clone()),
            None => {}
        }
    });
    let _ = window.set_interval_with_callback_and_timeout_and_arguments_0(
        cb.as_ref().unchecked_ref(),
        PING_INTERVAL_MS,
    );
    cb.forget();
}

fn probe_or_reconnect(inner: &Rc<RefCell<Inner>>) {
    let probe = {
        let st = inner.borrow();
        match &st.socket {
            Some(ws) if ws.ready_state() == WebSocket::OPEN => {
                if ws.send_with_str(PING_JSON).is_ok() {
                    Some((st.generation, st.last_rx_ms))
                } else {
                    None
                }
            }
            Some(ws) if ws.ready_state() == WebSocket::CONNECTING => return,
            _ => {
                drop(st);
                open(inner.clone());
                return;
            }
        }
    };
    let Some((expected_gen, before_rx)) = probe else {
        force_reconnect(inner, "socket closed".into());
        return;
    };
    let Some(window) = web_sys::window() else { return };
    let inner_c = inner.clone();
    let cb = Closure::once(move || {
        let stale = {
            let st = inner_c.borrow();
            st.generation == expected_gen && st.last_rx_ms == before_rx
        };
        if stale {
            force_reconnect(&inner_c, "reconnecting after suspend".into());
        }
    });
    let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
        cb.as_ref().unchecked_ref(),
        PROBE_TIMEOUT_MS,
    );
    cb.forget();
}

fn install_lifecycle_listeners(inner: Rc<RefCell<Inner>>) {
    let Some(window) = web_sys::window() else { return };
    if let Some(doc) = window.document() {
        let inner_vis = inner.clone();
        let doc_vis = doc.clone();
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            if !doc_vis.hidden() {
                probe_or_reconnect(&inner_vis);
            }
        });
        let _ = doc.add_event_listener_with_callback("visibilitychange", cb.as_ref().unchecked_ref());
        cb.forget();
    }
    for name in ["pageshow", "online"] {
        let inner_ev = inner.clone();
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| probe_or_reconnect(&inner_ev));
        let _ = window.add_event_listener_with_callback(name, cb.as_ref().unchecked_ref());
        cb.forget();
    }
}
