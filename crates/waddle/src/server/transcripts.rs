//! Server-side JSONL transcript tailer: reads local transcript files and remote transcripts (via
//! `waddle remote transcript`, with `hc file read` fallback for older remote binaries), streaming
//! the last 2 MiB with carried pre-cut state and paging older history on request.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use waddle_protocol::wire::ServerMsg;

use crate::machine;
use crate::server::carry::Carry;
use crate::server::terminals::{ClientId, ClientSink};

/// One incremental byte-offset read of a transcript file (local or via `waddle remote transcript`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Chunk {
    pub start: u64,
    pub next_offset: u64,
    pub cut: u64,
    pub reset: bool,
    /// Full set of Agent tool IDs before `cut` carried so far for this subscription.
    #[serde(default)]
    pub carried: Vec<String>,
    pub data: String,
}

/// Deduplicated read position for remote subscribers on the same session so multiple views share
/// one `hc` call.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RemoteCursor {
    pub offset: u64,
    pub cut: Option<u64>,
    pub carried: Vec<String>,
    /// True once this subscription fell back to line-offset `hc file read` on an older remote.
    pub legacy_lines: bool,
}

struct Subscription {
    sink: ClientSink,
    offset: u64,
    /// Where the lines this subscription got start, once its first chunk went out: a tail's cut,
    /// or the offset a client subscribed from.
    cut: Option<u64>,
    /// The Agent calls before `cut` it got (see `Carry::lines`).
    carried: HashSet<String>,
    /// True when this subscription reads line offsets through legacy `hc file read` instead of byte
    /// offsets through `waddle remote transcript`.
    legacy_lines: bool,
}

impl Subscription {
    fn cursor(&self) -> RemoteCursor {
        let mut carried: Vec<String> = self.carried.iter().cloned().collect();
        carried.sort();
        RemoteCursor {
            offset: self.offset,
            cut: self.cut,
            carried,
            legacy_lines: self.legacy_lines,
        }
    }
}

/// A client's view of a session: the main chat (`None`) or a subagent's.
type Viewer = (ClientId, Option<String>);

pub struct TranscriptHub {
    /// `session_id -> (viewer -> Subscription)`.
    subs: HashMap<String, HashMap<Viewer, Subscription>>,
    /// The carry of each local transcript a subscription got a cut part of.
    carries: HashMap<String, Carry>,
    /// Remote sessions with a poll currently running off-lock.
    in_flight_remote: HashSet<String>,
    /// Remote machines whose `waddle` binary rejected `waddle remote transcript`.
    legacy_machines: HashSet<String>,
}

impl TranscriptHub {
    pub fn new() -> Self {
        Self {
            subs: HashMap::new(),
            carries: HashMap::new(),
            in_flight_remote: HashSet::new(),
            legacy_machines: HashSet::new(),
        }
    }

    pub fn subscribe(&mut self, session: String, viewer: Viewer, sink: ClientSink, from_offset: u64) {
        self.subs.entry(session).or_default().insert(viewer, Subscription {
            sink,
            offset: from_offset,
            cut: None,
            carried: HashSet::new(),
            legacy_lines: false,
        });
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

    /// Reads newly appended complete lines for a local transcript at `path` and pushes chunks to
    /// every subscriber whose offset is behind.
    pub fn poll_one(&mut self, session: &str, path: &Path) {
        let Some(map) = self.subs.get_mut(session) else { return };
        if let (None, local) = machine::split(path) {
            poll_local(session, local, map, &mut self.carries);
        }
        if map.is_empty() { self.subs.remove(session); self.carries.remove(session); }
    }

    /// Claims the in-flight slot for polling a remote session; returns false if already running.
    pub fn try_begin_remote_poll(&mut self, session: &str) -> bool {
        self.subs.contains_key(session) && self.in_flight_remote.insert(session.to_string())
    }

    pub fn finish_remote_poll(&mut self, session: &str) {
        self.in_flight_remote.remove(session);
    }

    pub fn is_legacy_machine(&self, machine: &str) -> bool {
        self.legacy_machines.contains(machine)
    }

    pub fn mark_legacy_machine(&mut self, machine: &str) {
        self.legacy_machines.insert(machine.to_string());
    }

    pub fn clear_legacy_machines(&mut self) {
        self.legacy_machines.clear();
    }

    /// Unique subscriber cursors currently waiting on `session`.
    pub fn remote_cursors(&self, session: &str) -> Vec<RemoteCursor> {
        let Some(map) = self.subs.get(session) else { return Vec::new() };
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for sub in map.values() {
            let cursor = sub.cursor();
            if seen.insert(cursor.clone()) {
                out.push(cursor);
            }
        }
        out
    }

    /// Delivers a byte-offset chunk fetched via `waddle remote transcript` to every subscriber
    /// still at `cursor`.
    pub fn apply_remote_chunk(&mut self, session: &str, cursor: &RemoteCursor, chunk: Chunk) {
        let Some(map) = self.subs.get_mut(session) else { return };
        let mut drop_clients = Vec::new();
        let carried_set: HashSet<String> = chunk.carried.iter().cloned().collect();
        for (viewer, sub) in map.iter_mut() {
            if sub.cursor() != *cursor { continue }
            sub.offset = chunk.next_offset;
            sub.cut = Some(chunk.cut);
            sub.carried = carried_set.clone();
            let msg = ServerMsg::TranscriptChunk {
                session: session.to_string(),
                next_offset: sub.offset,
                reset: chunk.reset,
                data: chunk.data.clone(),
                start: chunk.start,
                agent: viewer.1.clone(),
            };
            if sub.sink.send(msg).is_err() { drop_clients.push(viewer.clone()) }
        }
        for cid in drop_clients { map.remove(&cid); }
        if map.is_empty() { self.subs.remove(session); }
    }

    /// Delivers line-offset bytes fetched via legacy `hc file read` to every subscriber still at
    /// `cursor`, locking those subscriptions into line-offset mode.
    pub fn apply_remote_lines(&mut self, session: &str, cursor: &RemoteCursor, bytes: &[u8]) {
        if bytes.is_empty() { return }
        let Some(map) = self.subs.get_mut(session) else { return };
        let lines = bytes.iter().filter(|&&b| b == b'\n').count() as u64;
        let data = String::from_utf8_lossy(bytes).into_owned();
        let mut drop_clients = Vec::new();
        for (viewer, sub) in map.iter_mut() {
            if sub.cursor() != *cursor { continue }
            sub.legacy_lines = true;
            sub.offset += lines;
            let msg = ServerMsg::TranscriptChunk {
                session: session.to_string(),
                next_offset: sub.offset,
                reset: false,
                data: data.clone(),
                start: 0,
                agent: viewer.1.clone(),
            };
            if sub.sink.send(msg).is_err() { drop_clients.push(viewer.clone()) }
        }
        for cid in drop_clients { map.remove(&cid); }
        if map.is_empty() { self.subs.remove(session); }
    }
}

/// How much of a transcript a subscription from offset 0 gets; the client pages in the rest (see
/// `history`). Rounded to whole lines.
const TAIL_BYTES: u64 = 2 << 20;

/// Reads the tail (from offset 0 when larger than `TAIL_BYTES`, carrying pre-cut state) or newly
/// appended complete lines after `offset` from a local transcript file. Returns `None` when no new
/// complete lines are available.
pub fn read_chunk(
    path: &Path,
    offset: u64,
    cut: Option<u64>,
    carried: &mut HashSet<String>,
    carry: &mut Option<Carry>,
) -> Option<Chunk> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let mut offset = offset;
    let mut cut = cut;
    let mut reset = len < offset;
    if reset {
        offset = 0;
        cut = None;
        carried.clear();
    }
    let head = cut.is_none() && offset == 0;
    if head && len > TAIL_BYTES {
        let start = line_start(&mut file, len - TAIL_BYTES).ok()?;
        offset = start;
        reset |= start > 0;
        carry.get_or_insert_with(|| Carry::load(path)).update(&mut file, path, start);
    }
    if len <= offset {
        return None;
    }
    let start = offset;
    let cut = cut.unwrap_or(start);
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    let end = buf.iter().rposition(|&b| b == b'\n')?;
    let chunk = &buf[..=end];
    let next_offset = offset + chunk.len() as u64;
    let carried_lines = match cut {
        0 => String::new(),
        _ => carry.get_or_insert_with(|| Carry::load(path)).lines(head, chunk, cut, carried),
    };
    let data = carried_lines + &String::from_utf8_lossy(chunk);
    let mut carried_out: Vec<String> = carried.iter().cloned().collect();
    carried_out.sort();
    Some(Chunk { start, next_offset, cut, reset, carried: carried_out, data })
}

fn poll_local(session: &str, path: &Path, map: &mut HashMap<Viewer, Subscription>, carries: &mut HashMap<String, Carry>) {
    let mut carry = carries.remove(session);
    let mut drop_clients = Vec::new();
    for (viewer, sub) in map.iter_mut() {
        let Some(chunk) = read_chunk(path, sub.offset, sub.cut, &mut sub.carried, &mut carry) else { continue };
        sub.offset = chunk.next_offset;
        sub.cut = Some(chunk.cut);
        let msg = ServerMsg::TranscriptChunk {
            session: session.to_string(),
            next_offset: sub.offset,
            reset: chunk.reset,
            data: chunk.data,
            start: chunk.start,
            agent: viewer.1.clone(),
        };
        if sub.sink.send(msg).is_err() { drop_clients.push(viewer.clone()) }
    }
    if let Some(c) = carry {
        carries.insert(session.into(), c);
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

/// The page of a local transcript before offset `before`: about `TAIL_BYTES` of whole lines, led by
/// the earlier Agent calls they refer to, and the offset it starts at.
pub fn history(path: &Path, before: u64) -> Option<(u64, String)> {
    let mut file = std::fs::File::open(path).ok()?;
    let before = before.min(file.metadata().ok()?.len());
    let start = line_start(&mut file, before.saturating_sub(TAIL_BYTES)).ok()?;
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    file.take(before - start).read_to_end(&mut buf).ok()?;
    let carried = if start > 0 { Carry::load(path).lines(false, &buf, start, &mut HashSet::new()) } else { String::new() };
    Some((start, carried + &String::from_utf8_lossy(&buf)))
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
        use waddle_protocol::chat::{Background, Item, Transcript};
        let dir = std::env::temp_dir().join(format!("waddle-transcript-carry-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");
        let started = |at: &str| format!(r#"{{"type":"waddle","event":"started","queue":true,"queue_ops":true,"written_at":"2026-12-16T15:{at}Z"}}"#);
        let models = r#"{"type":"waddle","event":"models","models":[["opus","Opus 5.6"]]}"#;
        let defaults = |effort: &str| format!(r#"{{"type":"waddle","event":"defaults","effort":"{effort}","mode":"auto"}}"#);
        let filler = format!("{{\"type\":\"system\",\"subtype\":\"x\",\"pad\":\"{}\"}}\n", "x".repeat(999)).repeat(3 * TAIL_BYTES as usize / 1000);
        let msg = |event: &str, uuid: &str| format!(r#"{{"type":"waddle","event":"{event}","uuid":"{uuid}","message":{{"role":"user","content":[{{"type":"text","text":"{uuid}"}}]}}}}"#);
        let echo = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"taken"}]},"uuid":"taken","isReplay":true}"#;
        let call = |id: &str| format!(r#"{{"type":"assistant","parent_tool_use_id":null,"message":{{"content":[{{"type":"text","text":"On it."}},{{"type":"tool_use","id":"{id}","name":"Agent","input":{{"description":"Job {id}","prompt":"Go.","run_in_background":true}}}}]}}}}"#);
        let task = |sub: &str, id: &str| format!(r#"{{"type":"system","subtype":"task_{sub}","task_id":"t-{id}","tool_use_id":"{id}","task_type":"local_agent","written_at":"2026-12-16T15:27:00Z"}}"#);
        let launched = |id: &str| format!(r#"{{"type":"user","parent_tool_use_id":null,"message":{{"content":[{{"type":"tool_result","tool_use_id":"{id}","content":"Async agent launched"}}]}},"tool_use_result":{{"agentId":"t-{id}"}}}}"#);
        // A resume's task events name the SendMessage call.
        let resumed = r#"{"type":"system","subtype":"task_started","task_id":"t-done","tool_use_id":"msg","task_type":"local_agent","written_at":"2026-12-16T16:00:00Z"}"#;
        let send = r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"msg","name":"SendMessage","input":{"to":"t-done"}}]}}"#;
        let runs = |t: &Transcript| t.running().iter().map(|(c, r)| (c.id.clone(), r.started)).collect::<Vec<_>>();
        let at = |s: &str| waddle_protocol::time::parse_utc(&format!("2026-12-16T{s}:00Z"));
        let said = |id: &str| format!(r#"{{"type":"assistant","parent_tool_use_id":"{id}","message":{{"content":[{{"type":"text","text":"Working."}}]}}}}"#);
        let before = [started("00:00"), defaults("high"), started("26:41"), models.into(), msg("sent", "taken"), echo.into(), msg("queued", "held"),
            call("done"), task("started", "done"), launched("done"), task("notification", "done"),
            call("running"), task("started", "running"), launched("running"),
            r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"sh","name":"Bash","input":{"command":"make"}}]}}"#.into(),
            r#"{"type":"system","subtype":"task_started","task_id":"t-sh","tool_use_id":"sh","task_type":"local_bash","is_backgrounded":true}"#.into(),
        ].join("\n");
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
        assert_eq!(t.models, [("opus".to_string(), "Opus 5.6".to_string())]);
        assert_eq!(t.outbox.iter().map(|o| o.text.as_str()).collect::<Vec<_>>(), ["held"]);
        let calls: Vec<_> = t.items.iter().filter_map(|i| match i { Item::Tool(c) => Some(c), _ => None }).collect();
        assert_eq!(calls.len(), 1, "only the running subagent's call is carried");
        assert!(calls[0].carried);
        assert!(calls[0].children.iter().any(|c| matches!(c, Item::Assistant { text, .. } if text == "Working.")));
        assert!(!t.items.iter().any(|i| matches!(i, Item::Assistant { .. })), "a subagent's line shows in the main chat");
        assert_eq!(t.running().len(), 1);
        // claude resumes a subagent whose call sits before the cut.
        append(format!("{send}\n{resumed}\n"));
        hub.poll_one("s", &path);
        let Ok(ServerMsg::TranscriptChunk { data: more, .. }) = rx.try_recv() else { panic!("no chunk") };
        t.feed(more.as_bytes());
        let both = [("running".to_string(), at("15:27")), ("done".to_string(), at("16:00"))];
        assert_eq!(runs(&t), both, "the resumed subagent runs under its Agent call");
        append(format!("{}\n", said("done")));
        hub.poll_one("s", &path);
        let Ok(ServerMsg::TranscriptChunk { data: said_more, .. }) = rx.try_recv() else { panic!("no chunk") };
        t.feed(said_more.as_bytes());
        assert!(!t.items.iter().any(|i| matches!(i, Item::Assistant { .. })), "a resumed subagent's line shows in the main chat");
        let data = data + &more + &said_more;

        let mut raw = data.into_bytes();
        let mut before = start;
        while before > 0 {
            let (start, page) = history(&path, before).unwrap();
            raw.splice(0..0, page.into_bytes());
            before = start;
        }
        let mut paged = Transcript::new();
        paged.feed(&raw);
        assert!(!paged.subagent("running").unwrap().carried, "the call itself is loaded");
        let command = |t: &Transcript| t.items.iter().find_map(|i| match i { Item::Tool(c) if c.id == "sh" => c.background, _ => None });
        assert_eq!((paged.background().len(), command(&paged)), (1, Some(Background::Running)));
        let mut whole = Transcript::new();
        whole.feed(&std::fs::read(&path).unwrap());
        assert_eq!(paged.items.len(), whole.items.len());
        assert_eq!((runs(&paged), paged.outbox.len(), paged.default_effort.clone()), (both.to_vec(), whole.outbox.len(), whole.default_effort));
        paged.add(&serde_json::json!({"type": "waddle", "event": "exited"}));
        assert_eq!(command(&paged), Some(Background::Stopped));

        append(format!("{}\n{filler}{}\n", defaults("medium"), said("running")));
        let (start, data, mut t, ..) = open(&path);
        assert_eq!(t.default_effort.as_deref(), Some("medium"));
        assert_eq!(runs(&t), both, "a resume before the cut");
        // The pages back to the resume, without the one holding the Agent call.
        let (mut raw, mut before) = (data, start);
        while !raw.contains(send) {
            let (start, page) = history(&path, before).unwrap();
            (raw, before) = (page + &raw, start);
        }
        assert!(before > 0);
        let mut paged = Transcript::new();
        paged.feed(raw.as_bytes());
        assert!(!paged.items.iter().any(|i| matches!(i, Item::Assistant { .. })), "a page's subagent line shows in the main chat");
        assert_eq!(runs(&paged), both);
        for t in [&mut t, &mut paged] {
            t.feed(format!("{}\n", task("notification", "done").replace(r#""tool_use_id":"done""#, r#""tool_use_id":"msg""#)).as_bytes());
            assert_eq!(runs(t), both[..1]);
        }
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

    #[test]
    fn remote_chunk_delivers_tail_with_carry_and_legacy_fallback_tracks_lines() {
        let dir = std::env::temp_dir().join(format!("waddle-transcript-remote-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");
        let filler = format!("{{\"type\":\"system\",\"subtype\":\"x\",\"pad\":\"{}\"}}\n", "x".repeat(999))
            .repeat(3 * TAIL_BYTES as usize / 1000);
        let started = r#"{"type":"waddle","event":"started","queue":true,"queue_ops":true}"#;
        std::fs::write(&path, format!("{started}\n{filler}")).unwrap();

        let mut hub = TranscriptHub::new();
        let (sink, mut rx) = tokio::sync::mpsc::unbounded_channel();
        hub.subscribe("s".into(), (1, None), sink, 0);
        assert!(hub.try_begin_remote_poll("s"));
        assert!(!hub.try_begin_remote_poll("s"));
        let cursors = hub.remote_cursors("s");
        assert_eq!(cursors.len(), 1);
        let mut carried = cursors[0].carried.iter().cloned().collect();
        let mut carry = None;
        let chunk = read_chunk(&path, cursors[0].offset, cursors[0].cut, &mut carried, &mut carry).unwrap();
        assert!(chunk.start > 0);
        assert!(chunk.data.contains(r#""event":"capabilities""#));
        hub.apply_remote_chunk("s", &cursors[0], chunk.clone());
        hub.finish_remote_poll("s");
        let Ok(ServerMsg::TranscriptChunk { start, next_offset, reset, .. }) = rx.try_recv() else {
            panic!("missing remote chunk");
        };
        assert_eq!((start, next_offset, reset), (chunk.start, chunk.next_offset, true));
        // Next poll at updated cursor sees no new lines.
        let cursors2 = hub.remote_cursors("s");
        assert_eq!(cursors2[0].offset, chunk.next_offset);
        assert_eq!(cursors2[0].cut, Some(chunk.cut));
        let mut carried2 = cursors2[0].carried.iter().cloned().collect();
        assert!(read_chunk(&path, cursors2[0].offset, cursors2[0].cut, &mut carried2, &mut None).is_none());

        // Legacy fallback locks subscription into line mode and advances line offset.
        let (sink_old, mut rx_old) = tokio::sync::mpsc::unbounded_channel();
        hub.subscribe("old".into(), (2, None), sink_old, 0);
        let old_cursors = hub.remote_cursors("old");
        hub.apply_remote_lines("old", &old_cursors[0], b"{\"a\":1}\n{\"b\":2}\n");
        let Ok(ServerMsg::TranscriptChunk { start, next_offset, reset, .. }) = rx_old.try_recv() else {
            panic!("missing legacy chunk");
        };
        assert_eq!((start, next_offset, reset), (0, 2, false));
        let next_old = hub.remote_cursors("old");
        assert!(next_old[0].legacy_lines);
        assert_eq!(next_old[0].offset, 2);
        std::fs::remove_dir_all(&dir).ok();
    }
}
