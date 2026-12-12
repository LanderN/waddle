//! Native WebSocket client (`tokio-tungstenite`) with automatic reconnect, adapting `paddock serve`
//! into `paddock_ui::client::Client`.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use paddock_protocol::wire::{ClientMsg, ServerMsg};
use paddock_ui::client::{Client, TransportEvent};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

pub fn connect(ws_url: String) -> Client {
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ClientMsg>();
    let (in_tx, in_rx) = async_channel::unbounded::<TransportEvent>();

    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        rt.block_on(async move {
            loop {
                match tokio_tungstenite::connect_async(&ws_url).await {
                    Ok((stream, _)) => {
                        let _ = in_tx.send(TransportEvent::Connected).await;
                        let (mut ws_tx, mut ws_rx) = stream.split();
                        loop {
                            tokio::select! {
                                Some(msg) = out_rx.recv() => {
                                    if let Ok(text) = serde_json::to_string(&msg)
                                        && ws_tx.send(Message::Text(text.into())).await.is_err()
                                    {
                                        break;
                                    }
                                }
                                frame = ws_rx.next() => match frame {
                                    Some(Ok(Message::Text(text))) => {
                                        if let Ok(msg) = serde_json::from_str::<ServerMsg>(text.as_str())
                                            && in_tx.send(TransportEvent::Msg(Box::new(msg))).await.is_err()
                                        {
                                            return;
                                        }
                                    }
                                    Some(Ok(Message::Ping(p))) => {
                                        let _ = ws_tx.send(Message::Pong(p)).await;
                                    }
                                    Some(Ok(Message::Close(_))) | None => break,
                                    Some(Err(_)) => break,
                                    _ => {}
                                }
                            }
                        }
                        if in_tx.send(TransportEvent::Disconnected("connection closed".into())).await.is_err() {
                            return;
                        }
                    }
                    Err(e) => {
                        if in_tx.send(TransportEvent::Disconnected(e.to_string())).await.is_err() {
                            return;
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(800)).await;
            }
        });
    });

    Client::new(move |msg| { let _ = out_tx.send(msg); }, in_rx)
}
