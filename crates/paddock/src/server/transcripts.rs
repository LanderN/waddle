//! Server-side JSONL transcript tailer: reads local transcript files (byte offset) and remote
//! transcripts via `hc file read` (line offset), streaming complete UTF-8 lines to subscribed
//! WebSocket clients.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use paddock_protocol::wire::ServerMsg;

use crate::machine;
use crate::server::terminals::{ClientId, ClientSink};

struct Subscription {
    sink: ClientSink,
    offset: u64,
}

pub struct TranscriptHub {
    /// `session_id -> (client_id -> Subscription)`.
    subs: HashMap<String, HashMap<ClientId, Subscription>>,
}

impl TranscriptHub {
    pub fn new() -> Self {
        Self { subs: HashMap::new() }
    }

    pub fn subscribe(&mut self, session: String, client: ClientId, sink: ClientSink, from_offset: u64) {
        self.subs.entry(session).or_default().insert(client, Subscription { sink, offset: from_offset });
    }

    pub fn unsubscribe(&mut self, session: &str, client: ClientId) {
        if let Some(map) = self.subs.get_mut(session) {
            map.remove(&client);
            if map.is_empty() { self.subs.remove(session); }
        }
    }

    pub fn disconnect(&mut self, client: ClientId) {
        self.subs.retain(|_, map| {
            map.remove(&client);
            !map.is_empty()
        });
    }

    /// Lists `(session_id, min_offset)` for every session that currently has subscribers.
    pub fn active(&self) -> Vec<(String, u64)> {
        self.subs
            .iter()
            .filter_map(|(id, map)| Some((id.clone(), map.values().map(|s| s.offset).min()?)))
            .collect()
    }

    /// Reads newly appended complete lines for `session` at `path` (local or `<machine>:<path>`)
    /// and pushes chunks to every subscriber whose offset is behind.
    pub fn poll_one(&mut self, session: &str, path: &Path) {
        let Some(map) = self.subs.get_mut(session) else { return };
        match machine::split(path) {
            (None, local) => poll_local(session, local, map),
            (Some(m), remote) => poll_remote(session, m, remote, map),
        }
        if map.is_empty() { self.subs.remove(session); }
    }
}

fn poll_local(session: &str, path: &Path, map: &mut HashMap<ClientId, Subscription>) {
    let Ok(mut file) = std::fs::File::open(path) else { return };
    let Ok(len) = file.metadata().map(|m| m.len()) else { return };
    let mut drop_clients = Vec::new();
    for (&cid, sub) in map.iter_mut() {
        let reset = len < sub.offset;
        if reset { sub.offset = 0 }
        if len <= sub.offset { continue }
        if file.seek(SeekFrom::Start(sub.offset)).is_err() { continue }
        let mut buf = Vec::new();
        if file.read_to_end(&mut buf).is_err() { continue }
        let Some(end) = buf.iter().rposition(|&b| b == b'\n') else { continue };
        let chunk = &buf[..=end];
        sub.offset += chunk.len() as u64;
        let data = String::from_utf8_lossy(chunk).into_owned();
        let msg = ServerMsg::TranscriptChunk {
            session: session.to_string(),
            next_offset: sub.offset,
            reset,
            data,
        };
        if sub.sink.send(msg).is_err() { drop_clients.push(cid) }
    }
    for cid in drop_clients { map.remove(&cid); }
}

fn poll_remote(session: &str, machine_name: &str, path: &Path, map: &mut HashMap<ClientId, Subscription>) {
    let mut drop_clients = Vec::new();
    // Group identical offsets so multiple clients on the same remote transcript share one hc call.
    let mut cache: HashMap<u64, Vec<u8>> = HashMap::new();
    for (&cid, sub) in map.iter_mut() {
        let bytes = cache
            .entry(sub.offset)
            .or_insert_with(|| crate::chat::fetch(machine_name, path, sub.offset));
        if bytes.is_empty() { continue }
        let lines = bytes.iter().filter(|&&b| b == b'\n').count() as u64;
        sub.offset += lines;
        let data = String::from_utf8_lossy(bytes).into_owned();
        let msg = ServerMsg::TranscriptChunk {
            session: session.to_string(),
            next_offset: sub.offset,
            reset: false,
            data,
        };
        if sub.sink.send(msg).is_err() { drop_clients.push(cid) }
    }
    for cid in drop_clients { map.remove(&cid); }
}

/// Reads the tail of a background command's output file (local or remote via `hc file read`).
pub fn read_background_tail(session_machine: Option<&str>, path: &Path, lines: usize) -> Option<String> {
    match session_machine {
        None => crate::chat::output_tail(path, lines),
        Some(m) => {
            let text = crate::hc::read_lines(m, path, 0).ok()?;
            Some(paddock_protocol::chat::last_lines(&text, lines, false))
        }
    }
}

/// Resolves a session's transcript path (local or `<machine>:<path>`).
pub fn transcript_path(state_dir: &Path, session_id: &str) -> PathBuf {
    crate::store::session_file(state_dir, session_id, "jsonl")
}
