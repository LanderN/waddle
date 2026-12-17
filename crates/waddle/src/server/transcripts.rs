//! Server-side JSONL transcript tailer: reads local transcript files (byte offset) and remote
//! transcripts via `hc file read` (line offset), streaming complete UTF-8 lines to subscribed
//! WebSocket clients.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use waddle_protocol::wire::ServerMsg;

use crate::machine;
use crate::server::carry::Carry;
use crate::server::terminals::{ClientId, ClientSink};

struct Subscription {
    sink: ClientSink,
    offset: u64,
    /// Where the lines this subscription got start, once its first chunk went out: a tail's cut,
    /// or the offset a client subscribed from.
    cut: Option<u64>,
    /// The Agent calls before `cut` it got (see `Carry::lines`).
    carried: HashSet<String>,
}

/// A client's view of a session: the main chat (`None`) or a subagent's.
type Viewer = (ClientId, Option<String>);

pub struct TranscriptHub {
    /// `session_id -> (viewer -> Subscription)`.
    subs: HashMap<String, HashMap<Viewer, Subscription>>,
    /// The carry of each local transcript a subscription got a cut part of.
    carries: HashMap<String, Carry>,
}

impl TranscriptHub {
    pub fn new() -> Self {
        Self { subs: HashMap::new(), carries: HashMap::new() }
    }

    pub fn subscribe(&mut self, session: String, viewer: Viewer, sink: ClientSink, from_offset: u64) {
        self.subs.entry(session).or_default().insert(viewer, Subscription { sink, offset: from_offset, cut: None, carried: HashSet::new() });
    }

    pub fn unsubscribe(&mut self, session: &str, viewer: &Viewer) {
        if let Some(map) = self.subs.get_mut(session) {
            map.remove(viewer);
            if map.is_empty() { self.subs.remove(session); self.carries.remove(session); }
        }
    }

    pub fn disconnect(&mut self, client: ClientId) {
        self.subs.retain(|_, map| {
            map.retain(|(c, _), _| *c != client);
            !map.is_empty()
        });
        self.carries.retain(|s, _| self.subs.contains_key(s));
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
            (None, local) => poll_local(session, local, map, &mut self.carries),
            (Some(m), remote) => poll_remote(session, m, remote, map),
        }
        if map.is_empty() { self.subs.remove(session); self.carries.remove(session); }
    }
}

/// How much of a local transcript a subscription from offset 0 gets; the client pages in the
/// rest (see `history`). Rounded to whole lines.
const TAIL_BYTES: u64 = 2 << 20;

fn poll_local(session: &str, path: &Path, map: &mut HashMap<Viewer, Subscription>, carries: &mut HashMap<String, Carry>) {
    let Ok(mut file) = std::fs::File::open(path) else { return };
    let Ok(len) = file.metadata().map(|m| m.len()) else { return };
    let mut drop_clients = Vec::new();
    for (viewer, sub) in map.iter_mut() {
        let mut reset = len < sub.offset;
        if reset { (sub.offset, sub.cut) = (0, None); sub.carried.clear() }
        let head = sub.cut.is_none() && sub.offset == 0;
        if head && len > TAIL_BYTES {
            let Ok(start) = line_start(&mut file, len - TAIL_BYTES) else { continue };
            sub.offset = start;
            reset |= start > 0;
            carries.entry(session.into()).or_insert_with(|| Carry::load(path)).update(&mut file, path, start);
        }
        if len <= sub.offset { continue }
        let start = sub.offset;
        let cut = *sub.cut.get_or_insert(start);
        if file.seek(SeekFrom::Start(sub.offset)).is_err() { continue }
        let mut buf = Vec::new();
        if file.read_to_end(&mut buf).is_err() { continue }
        let Some(end) = buf.iter().rposition(|&b| b == b'\n') else { continue };
        let chunk = &buf[..=end];
        sub.offset += chunk.len() as u64;
        let carried = match cut {
            0 => String::new(),
            _ => carries.entry(session.into()).or_insert_with(|| Carry::load(path)).lines(head, chunk, cut, &mut sub.carried),
        };
        let data = carried + &String::from_utf8_lossy(chunk);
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

    /// A tail cut after the bridge's `started` line still tells the chat that the bridge queues
    /// and its defaults (not an earlier run's), holds the messages on their way to claude and the
    /// subagents still running, and puts a subagent's lines under its Agent call; pages loaded
    /// in front of it later read as the whole file does. The carry is kept next to the transcript
    /// and read on from there.
    #[test]
    fn a_cut_tail_carries_the_state_set_before_it() {
        use waddle_protocol::chat::{Item, Transcript};
        let dir = std::env::temp_dir().join(format!("waddle-transcript-carry-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");
        let started = |at: &str| format!(r#"{{"type":"waddle","event":"started","queue":true,"queue_ops":true,"written_at":"2026-12-16T15:{at}Z"}}"#);
        let defaults = |effort: &str| format!(r#"{{"type":"waddle","event":"defaults","effort":"{effort}","mode":"auto"}}"#);
        let filler = format!("{{\"type\":\"system\",\"subtype\":\"x\",\"pad\":\"{}\"}}\n", "x".repeat(999)).repeat(3 * TAIL_BYTES as usize / 1000);
        let msg = |event: &str, uuid: &str| format!(r#"{{"type":"waddle","event":"{event}","uuid":"{uuid}","message":{{"role":"user","content":[{{"type":"text","text":"{uuid}"}}]}}}}"#);
        let echo = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"taken"}]},"uuid":"taken","isReplay":true}"#;
        let call = |id: &str| format!(r#"{{"type":"assistant","parent_tool_use_id":null,"message":{{"content":[{{"type":"text","text":"On it."}},{{"type":"tool_use","id":"{id}","name":"Agent","input":{{"description":"Job {id}","prompt":"Go.","run_in_background":true}}}}]}}}}"#);
        let task = |sub: &str, id: &str| format!(r#"{{"type":"system","subtype":"task_{sub}","task_id":"t-{id}","tool_use_id":"{id}","task_type":"local_agent","written_at":"2026-12-16T15:27:00Z"}}"#);
        let launched = |id: &str| format!(r#"{{"type":"user","parent_tool_use_id":null,"message":{{"content":[{{"type":"tool_result","tool_use_id":"{id}","content":"Async agent launched"}}]}}}}"#);
        let said = |id: &str| format!(r#"{{"type":"assistant","parent_tool_use_id":"{id}","message":{{"content":[{{"type":"text","text":"Working."}}]}}}}"#);
        let before = [started("00:00"), defaults("high"), started("26:41"), msg("sent", "taken"), echo.into(), msg("queued", "held"),
            call("done"), task("started", "done"), launched("done"), task("notification", "done"),
            call("running"), task("started", "running"), launched("running")].join("\n");
        std::fs::write(&path, format!("{before}\n{filler}{}\n", said("running"))).unwrap();
        let open = |path: &Path| {
            let mut hub = TranscriptHub::new();
            let (sink, mut rx) = tokio::sync::mpsc::unbounded_channel();
            hub.subscribe("s".into(), (1, None), sink, 0);
            hub.poll_one("s", path);
            let Ok(ServerMsg::TranscriptChunk { start, data, .. }) = rx.try_recv() else { panic!("no chunk") };
            let mut t = Transcript::new();
            t.feed(data.as_bytes());
            (start, data, t, hub, rx)
        };
        let append = |text: String| {
            let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
            std::io::Write::write_all(&mut file, text.as_bytes()).unwrap();
        };
        let (start, data, mut t, mut hub, mut rx) = open(&path);
        assert!(start > 0);
        assert!(t.bridge_queues && t.bridge_queue_ops);
        assert_eq!(t.started, waddle_protocol::time::parse_utc("2026-12-16T15:26:41Z"));
        assert_eq!(t.default_effort, None);
        assert_eq!(t.outbox.iter().map(|o| o.text.as_str()).collect::<Vec<_>>(), ["held"]);
        let calls: Vec<_> = t.items.iter().filter_map(|i| match i { Item::Tool(c) => Some(c), _ => None }).collect();
        assert_eq!(calls.len(), 1, "only the running subagent's call is carried");
        assert!(calls[0].children.iter().any(|c| matches!(c, Item::Assistant { text, .. } if text == "Working.")));
        assert!(!t.items.iter().any(|i| matches!(i, Item::Assistant { .. })), "a subagent's line shows in the main chat");
        assert_eq!(t.running().len(), 1);
        // claude resumes a subagent whose call sits before the cut.
        append(format!("{}\n{}\n", task("started", "done"), said("done")));
        hub.poll_one("s", &path);
        let Ok(ServerMsg::TranscriptChunk { data: resumed, .. }) = rx.try_recv() else { panic!("no chunk") };
        t.feed(resumed.as_bytes());
        assert!(!t.items.iter().any(|i| matches!(i, Item::Assistant { .. })), "a resumed subagent's line shows in the main chat");
        assert_eq!(t.running().len(), 2);
        let data = data + &resumed;

        let mut raw = data.into_bytes();
        let mut before = start;
        while before > 0 {
            let (start, page) = history(&path, before).unwrap();
            raw.splice(0..0, page.into_bytes());
            before = start;
        }
        let mut paged = Transcript::new();
        paged.feed(&raw);
        let mut whole = Transcript::new();
        whole.feed(&std::fs::read(&path).unwrap());
        assert_eq!(paged.items.len(), whole.items.len());
        assert_eq!((paged.running().len(), paged.outbox.len(), paged.default_effort), (2, whole.outbox.len(), whole.default_effort));

        append(format!("{}\n{filler}{}\n", defaults("medium"), said("running")));
        let (start, _, t, ..) = open(&path);
        assert_eq!(t.default_effort.as_deref(), Some("medium"));
        let carry = path.with_extension("carry.json");
        let read = || serde_json::from_slice::<serde_json::Value>(&std::fs::read(&carry).unwrap()).unwrap();
        let grown = read();
        assert_eq!(grown["offset"], start);
        std::fs::remove_file(&carry).unwrap();
        open(&path);
        assert_eq!(read(), grown, "reading on from the saved carry differs from reading the whole file");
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
