//! Server-side JSONL transcript tailer: reads local transcript files (byte offset) and remote
//! transcripts via `hc file read` (line offset), streaming complete UTF-8 lines to subscribed
//! WebSocket clients.

use std::collections::HashMap;
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use waddle_protocol::wire::ServerMsg;

use crate::machine;
use crate::server::terminals::{ClientId, ClientSink};

struct Subscription {
    sink: ClientSink,
    offset: u64,
}

/// A client's view of a session: the main chat (`None`) or a subagent's.
type Viewer = (ClientId, Option<String>);

pub struct TranscriptHub {
    /// `session_id -> (viewer -> Subscription)`.
    subs: HashMap<String, HashMap<Viewer, Subscription>>,
}

impl TranscriptHub {
    pub fn new() -> Self {
        Self { subs: HashMap::new() }
    }

    pub fn subscribe(&mut self, session: String, viewer: Viewer, sink: ClientSink, from_offset: u64) {
        self.subs.entry(session).or_default().insert(viewer, Subscription { sink, offset: from_offset });
    }

    pub fn unsubscribe(&mut self, session: &str, viewer: &Viewer) {
        if let Some(map) = self.subs.get_mut(session) {
            map.remove(viewer);
            if map.is_empty() { self.subs.remove(session); }
        }
    }

    pub fn disconnect(&mut self, client: ClientId) {
        self.subs.retain(|_, map| {
            map.retain(|(c, _), _| *c != client);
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

/// How much of a local transcript a subscription from offset 0 gets; the client pages in the
/// rest (see `history`). Rounded to whole lines.
const TAIL_BYTES: u64 = 2 << 20;

fn poll_local(session: &str, path: &Path, map: &mut HashMap<Viewer, Subscription>) {
    let Ok(mut file) = std::fs::File::open(path) else { return };
    let Ok(len) = file.metadata().map(|m| m.len()) else { return };
    let mut drop_clients = Vec::new();
    for (viewer, sub) in map.iter_mut() {
        let mut reset = len < sub.offset;
        if reset { sub.offset = 0 }
        let mut head = String::new();
        if sub.offset == 0 && len > TAIL_BYTES {
            let Ok(start) = line_start(&mut file, len - TAIL_BYTES) else { continue };
            sub.offset = start;
            reset |= start > 0;
            head = capabilities_before(&mut file, start).unwrap_or_default()
                + &unsent_before(&mut file, start).unwrap_or_default();
        }
        if len <= sub.offset { continue }
        let start = sub.offset;
        if file.seek(SeekFrom::Start(sub.offset)).is_err() { continue }
        let mut buf = Vec::new();
        if file.read_to_end(&mut buf).is_err() { continue }
        let Some(end) = buf.iter().rposition(|&b| b == b'\n') else { continue };
        let chunk = &buf[..=end];
        sub.offset += chunk.len() as u64;
        let data = head + &String::from_utf8_lossy(chunk);
        let msg = ServerMsg::TranscriptChunk {
            session: session.to_string(),
            next_offset: sub.offset,
            reset,
            data,
            start,
            agent: viewer.1.clone(),
        };
        if sub.sink.send(msg).is_err() { drop_clients.push(viewer.clone()) }
    }
    for cid in drop_clients { map.remove(&cid); }
}

fn poll_remote(session: &str, machine_name: &str, path: &Path, map: &mut HashMap<Viewer, Subscription>) {
    let mut drop_clients = Vec::new();
    // Group identical offsets so multiple clients on the same remote transcript share one hc call.
    let mut cache: HashMap<u64, Vec<u8>> = HashMap::new();
    for (viewer, sub) in map.iter_mut() {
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
            start: 0,
            agent: viewer.1.clone(),
        };
        if sub.sink.send(msg).is_err() { drop_clients.push(viewer.clone()) }
    }
    for cid in drop_clients { map.remove(&cid); }
}

/// What a tail cut at `before` misses from the bridge's last `started` line: whether it queues
/// messages and its agent, as a `capabilities` line (see `Transcript::add`).
fn capabilities_before(file: &mut std::fs::File, before: u64) -> Option<String> {
    const BLOCK: u64 = 1 << 20;
    const NEEDLE: &[u8] = br#""event":"started""#;
    let finder = memchr::memmem::FinderRev::new(NEEDLE);
    let mut end = before;
    let mut buf = Vec::new();
    loop {
        let from = end.saturating_sub(BLOCK);
        file.seek(SeekFrom::Start(from)).ok()?;
        buf.clear();
        file.by_ref().take(end - from).read_to_end(&mut buf).ok()?;
        if let Some(i) = finder.rfind(&buf) {
            let at = line_start(file, from + i as u64).ok()?;
            file.seek(SeekFrom::Start(at)).ok()?;
            let mut line = Vec::new();
            std::io::BufReader::new(file.by_ref()).read_until(b'\n', &mut line).ok()?;
            let v: serde_json::Value = serde_json::from_slice(&line).ok()?;
            let caps = serde_json::json!({"type": "waddle", "event": "capabilities",
                "queue": v["queue"], "queue_ops": v["queue_ops"], "agent": v["agent"]});
            return Some(format!("{caps}\n"));
        }
        if from == 0 { return None }
        // Overlap the next block by a needle's length less one, so no match is split.
        end = from + NEEDLE.len() as u64 - 1;
    }
}

/// How far before a tail cut `unsent_before` looks for messages on their way to claude.
const UNSENT_LOOKBACK: u64 = 16 << 20;

/// What a tail cut at `before` misses of the messages still on their way to claude and those
/// left unsent (see `Transcript::unsent`), from the `UNSENT_LOOKBACK` bytes before it: as the
/// `sent` and `queued` lines that put them in the outbox, and as `unsent` lines.
fn unsent_before(file: &mut std::fs::File, before: u64) -> Option<String> {
    use waddle_protocol::chat::{Outgoing, Transcript, user_message};
    let from = line_start(file, before.saturating_sub(UNSENT_LOOKBACK)).ok()?;
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut buf = Vec::new();
    file.by_ref().take(before - from).read_to_end(&mut buf).ok()?;
    // Only the bridge's own lines and user messages move messages in and out of the outbox.
    let (waddle, user) = (memchr::memmem::Finder::new(br#""type":"waddle""#), memchr::memmem::Finder::new(br#""type":"user""#));
    let mut t = Transcript::new();
    for line in buf.split(|&b| b == b'\n') {
        let start = &line[..line.len().min(32)];
        if (waddle.find(start).is_some() || user.find(start).is_some())
            && let Ok(v) = serde_json::from_slice(line) {
                t.add(&v);
            }
    }
    let line = |event: &str, o: &Outgoing| {
        let images: Vec<_> = o.images.iter().map(|i| (i.kind.mime().to_string(), i.bytes.to_vec())).collect();
        let message = &user_message(&o.text, &images)["message"];
        format!("{}\n", serde_json::json!({"type": "waddle", "event": event, "uuid": o.uuid, "message": message}))
    };
    let unsent = t.unsent.iter().map(|o| line("unsent", o));
    Some(unsent.chain(t.outbox.iter().map(|o| line(if o.queued { "queued" } else { "sent" }, o))).collect())
}

/// The start of the line holding byte `at`: `at` itself when a line ends just before it.
fn line_start(file: &mut std::fs::File, at: u64) -> std::io::Result<u64> {
    const BLOCK: u64 = 64 << 10;
    let mut end = at;
    let mut buf = Vec::new();
    while end > 0 {
        let from = end.saturating_sub(BLOCK);
        file.seek(SeekFrom::Start(from))?;
        buf.clear();
        file.by_ref().take(end - from).read_to_end(&mut buf)?;
        if let Some(i) = buf.iter().rposition(|&b| b == b'\n') {
            return Ok(from + i as u64 + 1);
        }
        end = from;
    }
    Ok(0)
}

/// The page of a local transcript before offset `before`: about `TAIL_BYTES` of whole lines, and
/// the offset it starts at.
pub fn history(path: &Path, before: u64) -> Option<(u64, String)> {
    let mut file = std::fs::File::open(path).ok()?;
    let before = before.min(file.metadata().ok()?.len());
    let start = line_start(&mut file, before.saturating_sub(TAIL_BYTES)).ok()?;
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    file.take(before - start).read_to_end(&mut buf).ok()?;
    Some((start, String::from_utf8_lossy(&buf).into_owned()))
}

/// Reads the tail of a background command's output file (local or remote via `hc file read`).
pub fn read_background_tail(session_machine: Option<&str>, path: &Path, lines: usize) -> Option<String> {
    match session_machine {
        None => crate::chat::output_tail(path, lines),
        Some(m) => {
            let text = crate::hc::read_lines(m, path, 0).ok()?;
            Some(waddle_protocol::chat::last_lines(&text, lines, false))
        }
    }
}

/// Resolves a session's transcript path (local or `<machine>:<path>`).
pub fn transcript_path(state_dir: &Path, session_id: &str) -> PathBuf {
    crate::store::session_file(state_dir, session_id, "jsonl")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_subagent_view_subscribes_without_resending_to_the_main_view() {
        let dir = std::env::temp_dir().join(format!("waddle-transcript-viewers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");
        std::fs::write(&path, "{\"a\":1}\n{\"b\":2}\n").unwrap();
        let mut hub = TranscriptHub::new();
        let (sink, mut rx) = tokio::sync::mpsc::unbounded_channel();
        hub.subscribe("s".into(), (1, None), sink.clone(), 0);
        hub.poll_one("s", &path);
        assert!(matches!(rx.try_recv(), Ok(ServerMsg::TranscriptChunk { start: 0, agent: None, .. })));

        hub.subscribe("s".into(), (1, Some("agent1".into())), sink, 0);
        hub.poll_one("s", &path);
        let Ok(ServerMsg::TranscriptChunk { start: 0, agent, .. }) = rx.try_recv() else { panic!("no chunk for the subagent view") };
        assert_eq!(agent.as_deref(), Some("agent1"));
        assert!(rx.try_recv().is_err(), "the main view got the transcript again");

        hub.unsubscribe("s", &(1, Some("agent1".into())));
        assert_eq!(hub.active(), vec![("s".to_string(), 16)]);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A tail cut after the bridge's `started` line still tells the chat that the bridge queues,
    /// and still holds the messages on their way to claude before the cut.
    #[test]
    fn a_cut_tail_carries_the_bridges_capabilities() {
        let dir = std::env::temp_dir().join(format!("waddle-transcript-caps-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");
        let started = r#"{"type":"waddle","event":"started","queue":true,"queue_ops":true,"written_at":"2026-12-16T15:26:41Z"}"#;
        let filler = format!("{{\"type\":\"system\",\"subtype\":\"x\",\"pad\":\"{}\"}}\n", "x".repeat(999));
        let msg = |event: &str, uuid: &str| format!(r#"{{"type":"waddle","event":"{event}","uuid":"{uuid}","message":{{"role":"user","content":[{{"type":"text","text":"{uuid}"}}]}}}}"#);
        let echo = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"taken"}]},"uuid":"taken","isReplay":true}"#;
        let before = [started.to_string(), msg("sent", "taken"), echo.into(), msg("queued", "held")].join("\n");
        let exited = r#"{"type":"waddle","event":"exited"}"#;
        std::fs::write(&path, format!("{before}\n{}{exited}\n", filler.repeat(3 * TAIL_BYTES as usize / filler.len()))).unwrap();
        let mut hub = TranscriptHub::new();
        let (sink, mut rx) = tokio::sync::mpsc::unbounded_channel();
        hub.subscribe("s".into(), (1, None), sink, 0);
        hub.poll_one("s", &path);
        let Ok(ServerMsg::TranscriptChunk { start, data, .. }) = rx.try_recv() else { panic!("no chunk") };
        assert!(start > 0);
        let mut t = waddle_protocol::chat::Transcript::new();
        t.feed(data.as_bytes());
        assert!(t.bridge_queues && t.bridge_queue_ops);
        assert_eq!(t.unsent.iter().map(|o| o.text.as_str()).collect::<Vec<_>>(), ["held"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn history_pages_whole_lines_back_to_the_start() {
        let dir = std::env::temp_dir().join(format!("waddle-transcript-history-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");
        let line = format!("{}\n", "x".repeat(999));
        let lines = (3 * TAIL_BYTES as usize) / line.len();
        std::fs::write(&path, line.repeat(lines)).unwrap();
        let len = (lines * line.len()) as u64;

        let mut file = std::fs::File::open(&path).unwrap();
        let tail = line_start(&mut file, len - TAIL_BYTES).unwrap();
        assert_eq!(tail % line.len() as u64, 0);
        assert!(len - tail >= TAIL_BYTES);

        let mut before = tail;
        let mut pages = 0;
        while before > 0 {
            let (start, data) = history(&path, before).unwrap();
            assert_eq!(start % line.len() as u64, 0);
            assert_eq!(data.len() as u64, before - start);
            assert!(data.ends_with('\n'));
            before = start;
            pages += 1;
        }
        assert_eq!(pages, 2);
        std::fs::remove_dir_all(&dir).ok();
    }
}
