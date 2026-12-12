//! Browser WebSocket transport (`web_sys::WebSocket`) with automatic reconnect, adapting
//! `paddock serve`'s `/ws` endpoint into `paddock_ui::client::Client`.

use std::cell::RefCell;
use std::rc::Rc;

use paddock_protocol::wire::{ClientMsg, ServerMsg};
use paddock_ui::client::{Client, TransportEvent};
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use wasm_bindgen_futures::spawn_local;
use web_sys::{CloseEvent, ErrorEvent, MessageEvent, WebSocket};

struct Inner {
    url: String,
    socket: Option<WebSocket>,
    pending: Vec<String>,
    tx: async_channel::Sender<TransportEvent>,
}

pub fn connect(url: String) -> Client {
    let (tx, rx) = async_channel::unbounded();
    let (out_tx, out_rx) = async_channel::unbounded::<String>();
    let inner = Rc::new(RefCell::new(Inner {
        url,
        socket: None,
        pending: Vec::new(),
        tx,
    }));
    open(inner.clone());

    spawn_local(async move {
        while let Ok(text) = out_rx.recv().await {
            let mut st = inner.borrow_mut();
            if let Some(ws) = &st.socket
                && ws.ready_state() == WebSocket::OPEN
            {
                let _ = ws.send_with_str(&text);
            } else {
                st.pending.push(text);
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
    let url = inner.borrow().url.clone();
    let Ok(ws) = WebSocket::new(&url) else {
        schedule_reconnect(inner, "cannot open WebSocket".into());
        return;
    };

    let on_open_inner = inner.clone();
    let ws_open = ws.clone();
    let onopen = Closure::<dyn FnMut()>::new(move || {
        let mut st = on_open_inner.borrow_mut();
        let queued = std::mem::take(&mut st.pending);
        for text in queued {
            let _ = ws_open.send_with_str(&text);
        }
        let _ = st.tx.try_send(TransportEvent::Connected);
    });
    ws.set_onopen(Some(onopen.as_ref().unchecked_ref()));
    onopen.forget();

    let on_msg_inner = inner.clone();
    let onmessage = Closure::<dyn FnMut(MessageEvent)>::new(move |ev: MessageEvent| {
        if let Some(text) = ev.data().as_string()
            && let Ok(msg) = serde_json::from_str::<ServerMsg>(&text)
        {
            let _ = on_msg_inner.borrow().tx.try_send(TransportEvent::Msg(Box::new(msg)));
        }
    });
    ws.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));
    onmessage.forget();

    let on_err_inner = inner.clone();
    let onerror = Closure::<dyn FnMut(ErrorEvent)>::new(move |ev: ErrorEvent| {
        let _ = on_err_inner
            .borrow()
            .tx
            .try_send(TransportEvent::Disconnected(ev.message()));
    });
    ws.set_onerror(Some(onerror.as_ref().unchecked_ref()));
    onerror.forget();

    let on_close_inner = inner.clone();
    let onclose = Closure::<dyn FnMut(CloseEvent)>::new(move |ev: CloseEvent| {
        on_close_inner.borrow_mut().socket = None;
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
}

fn schedule_reconnect(inner: Rc<RefCell<Inner>>, reason: String) {
    let _ = inner.borrow().tx.try_send(TransportEvent::Disconnected(reason));
    let Some(window) = web_sys::window() else { return };
    let cb = Closure::once(move || open(inner));
    let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(cb.as_ref().unchecked_ref(), 1000);
    cb.forget();
}
