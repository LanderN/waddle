//! Shared data model, transcript parser, pane layout, terminal frames, and client-server wire
//! protocol for Waddle. Pure Rust with no GPUI or OS dependencies (builds on native and wasm32).

pub mod agent;
pub mod chat;
pub mod fold;
pub mod layout;
pub mod model;
pub mod review;
pub mod spinner;
pub mod terminal;
pub mod time;
pub mod timeline;
pub mod todo;
pub mod wire;
