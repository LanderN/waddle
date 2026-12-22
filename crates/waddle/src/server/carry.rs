//! What a transcript's tail leaves out: the lines before the cut that set state the tail still
//! needs, sent in front of it as stand-ins. Kept per transcript in `<id>.carry.json` next to it,
//! covering the transcript's first `offset` bytes, so each byte of it is read once.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use memchr::memmem;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use waddle_protocol::chat::{Outgoing, Transcript, is_agent_name, user_message};

#[derive(Default, Serialize, Deserialize)]
pub struct Carry {
    /// How many bytes of the transcript this covers, and the last of them, which tell a replaced
    /// file from a grown one.
    offset: u64,
    end: Vec<u8>,
    /// The bridge's latest `started` line, as a `capabilities` line (see `Transcript::add`).
    capabilities: Option<String>,
    /// The `defaults` line since that `started`.
    defaults: Option<String>,
    /// The latest `models` line.
    #[serde(default)]
    models: Option<String>,
    /// The messages on their way to claude and those left unsent, as `sent`, `queued` and `unsent`
    /// lines.
    outbox: Vec<String>,
    /// The `task_started` lines of the subagents and commands still running, by task id.
    tasks: BTreeMap<String, String>,
    /// Every Agent call, by tool id: claude can resume a subagent long after its call.
    agents: HashMap<String, AgentCall>,
    /// The tool id of each subagent's Agent call by its task id, from the call's result: a resumed
    /// subagent's task events name the SendMessage call instead.
    calls: HashMap<String, String>,
}

#[derive(Serialize, Deserialize)]
struct AgentCall {
    at: u64,
    parent: Option<String>,
    /// The call alone, marked `carried`, followed by its result once claude gave one.
    lines: String,
    answered: bool,
}

/// How many bytes before `offset` `end` keeps.
const END: u64 = 64;

impl Carry {
    pub fn load(transcript: &Path) -> Carry {
        std::fs::read(path(transcript)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// Reads `file` up to `to`, a line start, and saves the result next to `transcript`; reads it
    /// from the start when it is not the file this covers.
    pub fn update(&mut self, file: &mut File, transcript: &Path, to: u64) {
        if to < self.offset || self.end != tail(file, self.offset).unwrap_or_default() {
            *self = Carry::default();
        }
        if to == self.offset { return }
        let mut outbox = Transcript::new();
        outbox.feed(self.outbox.concat().as_bytes());
        if file.seek(SeekFrom::Start(self.offset)).is_err() { return }
        let mut reader = BufReader::with_capacity(1 << 20, file.by_ref().take(to - self.offset));
        let mut line = Vec::new();
        let mut at = self.offset;
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(n) => { self.add(at, &line, &mut outbox); at += n as u64 }
            }
        }
        let message = |event: &str, o: &Outgoing| {
            let images: Vec<_> = o.images.iter().map(|i| (i.kind.mime().to_string(), i.bytes.to_vec())).collect();
            let message = &user_message(&o.text, &images)["message"];
            format!("{}\n", json!({"type": "waddle", "event": event, "uuid": o.uuid, "message": message}))
        };
        self.outbox = outbox.unsent.iter().map(|o| message("unsent", o))
            .chain(outbox.outbox.iter().map(|o| message(if o.queued { "queued" } else { "sent" }, o)))
            .collect();
        self.offset = at;
        self.end = tail(file, at).unwrap_or_default();
        if let Ok(json) = serde_json::to_vec(self) {
            let (path, tmp) = (path(transcript), path(transcript).with_extension("json.tmp"));
            if std::fs::write(&tmp, json).and_then(|_| std::fs::rename(&tmp, &path)).is_err() {
                eprintln!("waddle serve: cannot save {}", path.display());
            }
        }
    }

    /// One line of the transcript, starting at byte `at`. Each kind of line a tail needs is one
    /// arm here; `outbox` follows the messages on their way to claude.
    fn add(&mut self, at: u64, line: &[u8], outbox: &mut Transcript) {
        let head = &line[..line.len().min(32)];
        let is = |kind: &[u8]| memmem::find(head, kind).is_some();
        if is(br#""type":"waddle""#) {
            let Ok(v) = serde_json::from_slice::<Value>(line) else { return };
            match v["event"].as_str() {
                Some("started") => {
                    self.capabilities = Some(format!("{}\n", json!({"type": "waddle", "event": "capabilities",
                        "queue": v["queue"], "queue_ops": v["queue_ops"], "agent": v["agent"], "written_at": v["written_at"]})));
                    self.defaults = None;
                    self.tasks.clear();
                }
                Some("defaults") => self.defaults = Some(String::from_utf8_lossy(line).into()),
                Some("models") => self.models = Some(String::from_utf8_lossy(line).into()),
                Some("exited" | "restarted") => self.tasks.clear(),
                _ => {}
            }
            outbox.add(&v);
        } else if is(br#""type":"system""#) && memmem::find(line, br#""subtype":"task_"#).is_some() {
            let Ok(v) = serde_json::from_slice::<Value>(line) else { return };
            let Some(task) = v["task_id"].as_str() else { return };
            let status = v["patch"]["status"].as_str();
            match v["subtype"].as_str() {
                Some("task_started") => { self.tasks.insert(task.into(), String::from_utf8_lossy(line).into()); }
                Some("task_notification") => { self.tasks.remove(task); }
                Some("task_updated") if !matches!(status, None | Some("pending" | "running")) => { self.tasks.remove(task); }
                Some("task_updated") if v["patch"]["is_backgrounded"] == true => {
                    if let Some(started) = self.tasks.get_mut(task)
                        && let Ok(mut s) = serde_json::from_str::<Value>(started) {
                        s["is_backgrounded"] = true.into();
                        *started = format!("{s}\n");
                    }
                }
                _ => {}
            }
        } else if is(br#""type":"assistant""#)
            && (memmem::find(line, br#""name":"Agent""#).is_some() || memmem::find(line, br#""name":"Task""#).is_some()) {
            let Ok(v) = serde_json::from_slice::<Value>(line) else { return };
            let parent = &v["parent_tool_use_id"];
            for block in v["message"]["content"].as_array().into_iter().flatten() {
                if block["type"] != "tool_use" || !block["name"].as_str().is_some_and(is_agent_name) { continue }
                let Some(id) = block["id"].as_str() else { continue };
                let lines = format!("{}\n", json!({"type": "assistant", "carried": true, "parent_tool_use_id": parent,
                    "message": {"role": "assistant", "content": [block]}}));
                self.agents.insert(id.into(), AgentCall { at, parent: parent.as_str().map(String::from), lines, answered: false });
            }
        } else if is(br#""type":"user""#) {
            let answers = refs(line).any(|id| self.agents.get(id).is_some_and(|a| !a.answered));
            let taken = values(line, br#""uuid":""#).any(|u| outbox.outbox.iter().chain(&outbox.unsent).any(|o| o.uuid == u));
            if !answers && !taken { return }
            let Ok(v) = serde_json::from_slice::<Value>(line) else { return };
            if taken { outbox.add(&v) }
            for block in v["message"]["content"].as_array().into_iter().flatten() {
                let Some(id) = block["tool_use_id"].as_str() else { continue };
                let Some(call) = self.agents.get_mut(id) else { continue };
                if block["type"] != "tool_result" || call.answered { continue }
                let task = &v["tool_use_result"]["agentId"];
                if let Some(task) = task.as_str() { self.calls.insert(task.into(), id.into()); }
                call.lines += &format!("{}\n", json!({"type": "user", "carried": true, "parent_tool_use_id": call.parent,
                    "message": {"role": "user", "content": [block]}, "tool_use_result": {"agentId": task}}));
                call.answered = true;
            }
        }
    }

    /// The lines to send in front of `data`, part of a tail cut at `cut`: the state lines when
    /// `head` (the start of the tail), and the Agent calls before the cut that `data` or those
    /// lines refer to, with the calls they sit in, unless `sent` holds them already.
    pub fn lines(&self, head: bool, data: &[u8], cut: u64, sent: &mut HashSet<String>) -> String {
        let mut state = String::new();
        if head {
            state.extend(self.capabilities.iter().chain(&self.defaults).chain(&self.models).chain(&self.outbox).chain(self.tasks.values()).cloned());
        }
        let named = |lines| refs(lines).chain(values(lines, br#""task_id":""#).filter_map(|t| self.calls.get(t)).map(String::as_str));
        let mut wanted: Vec<&str> = named(data).chain(named(state.as_bytes())).collect();
        let mut calls = Vec::new();
        while let Some(id) = wanted.pop() {
            let Some(call) = self.agents.get(id).filter(|c| c.at < cut) else { continue };
            if !sent.insert(id.to_string()) { continue }
            wanted.extend(call.parent.as_deref());
            calls.push(call);
        }
        calls.sort_by_key(|c| c.at);
        calls.into_iter().map(|c| c.lines.as_str()).chain([state.as_str()]).collect()
    }
}

fn path(transcript: &Path) -> PathBuf {
    transcript.with_extension("carry.json")
}

/// The `END` bytes before `offset`: fewer when the file is shorter.
fn tail(file: &mut File, offset: u64) -> std::io::Result<Vec<u8>> {
    let from = offset.saturating_sub(END);
    file.seek(SeekFrom::Start(from))?;
    let mut buf = Vec::new();
    file.by_ref().take(offset - from).read_to_end(&mut buf)?;
    Ok(buf)
}

/// The tool ids `data` names: a subagent's lines by `parent_tool_use_id`, task events and results
/// by `tool_use_id`.
fn refs(data: &[u8]) -> impl Iterator<Item = &str> {
    values(data, br#"tool_use_id":""#)
}

/// The string values after each `key` (which ends in its value's opening quote) in `data`.
fn values<'a>(data: &'a [u8], key: &'a [u8]) -> impl Iterator<Item = &'a str> {
    memmem::find_iter(data, key).filter_map(move |i| {
        let rest = &data[i + key.len()..];
        let end = memchr::memchr(b'"', rest)?;
        std::str::from_utf8(&rest[..end]).ok()
    })
}
