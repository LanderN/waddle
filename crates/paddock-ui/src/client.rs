//! WebSocket client transport abstraction used by `paddock-ui` on both native desktop and wasm32.

use std::sync::Arc;

use paddock_protocol::wire::{ClientMsg, ServerMsg};

#[derive(Debug)]
pub enum TransportEvent {
    Connected,
    Disconnected(String),
    Msg(Box<ServerMsg>),
}

#[derive(Clone)]
pub struct Client {
    sender: Arc<dyn Fn(ClientMsg) + Send + Sync>,
    pub rx: async_channel::Receiver<TransportEvent>,
}

impl Client {
    pub fn new(
        sender: impl Fn(ClientMsg) + Send + Sync + 'static,
        rx: async_channel::Receiver<TransportEvent>,
    ) -> Self {
        Self { sender: Arc::new(sender), rx }
    }

    pub fn send(&self, msg: ClientMsg) {
        (self.sender)(msg);
    }
}
