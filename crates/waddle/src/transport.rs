//! Native WebSocket client (`tokio-tungstenite`) with automatic reconnect, adapting `waddle serve`
//! into `waddle_ui::client::Client`.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use waddle_protocol::wire::{ClientMsg, ServerMsg};
use waddle_ui::client::{Client, TransportEvent};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

pub fn connect(ws_url: String) -> Client {
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ClientMsg>();
    let (in_tx, in_rx) = async_channel::unbounded::<TransportEvent>();

    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        rt.block_on(async move {
            loop {
                if in_tx.is_closed() {
                    return;
                }
                // A transcript replay arrives as one message that can outgrow tungstenite's 16 MiB
                // frame limit; browsers have no limit, so neither does this client.
                let config = WebSocketConfig::default().max_message_size(None).max_frame_size(None);
                match tokio_tungstenite::connect_async_with_config(&ws_url, Some(config), false).await {
                    Ok((stream, _)) => {
                        if in_tx.send(TransportEvent::Connected).await.is_err() {
                            return;
                        }
                        let (mut ws_tx, mut ws_rx) = stream.split();
                        let why = loop {
                            tokio::select! {
                                msg = out_rx.recv() => match msg {
                                    Some(msg) => {
                                        if let Ok(text) = serde_json::to_string(&msg)
                                            && let Err(e) = ws_tx.send(Message::Text(text.into())).await
                                        {
                                            break e.to_string();
                                        }
                                    }
                                    None => {
                                        let _ = ws_tx.send(Message::Close(None)).await;
                                        return;
                                    }
                                },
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
                                    Some(Ok(Message::Close(_))) | None => break "connection closed".to_string(),
                                    Some(Err(e)) => break e.to_string(),
                                    _ => {}
                                }
                            }
                        };
                        if in_tx.send(TransportEvent::Disconnected(why)).await.is_err() {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_client_closes_the_websocket() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
                matches!(ws.next().await, Some(Ok(Message::Close(_))) | None)
            });

            let client = connect(format!("ws://{addr}"));
            let ev = tokio::time::timeout(Duration::from_secs(2), client.rx.recv()).await.unwrap().unwrap();
            assert!(matches!(ev, TransportEvent::Connected));

            drop(client);
            let closed = tokio::time::timeout(Duration::from_secs(2), server).await.unwrap().unwrap();
            assert!(closed, "server should observe WebSocket close once Client is dropped");
        });
    }
}
