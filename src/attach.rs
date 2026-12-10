//! A raw stream to a terminal: an hc terminal through `hc connect` in framed mode, then
//! `terminal.attach`; or a Paseo terminal (address `paseo:<terminal id>`, see `paseo.rs`).
//!
//! A frame is `[channel u32 LE][kind u8][len u32 LE][payload]`; channel 0 carries JSON-RPC, the
//! attach gets its own channel (herdr-core's `wire.rs`).

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};

const DATA: u8 = 0;
const CREDIT: u8 = 1;
const CLOSE: u8 = 2;
const RESIZE: u8 = 3;
const AUTOMATIC_INPUT: u8 = 6;
const SIZE_CONTROL: u8 = 7;

/// Scrollback lines hc replays first, so a reopened pane can scroll back.
const HISTORY: usize = 10_000;

pub enum Incoming {
    /// Terminal output: the first paint, then live bytes.
    Bytes(Vec<u8>),
    /// The terminal's size, when another viewer leads it.
    Size(u16, u16),
    /// The stream ended: the program exited, or hc dropped it.
    Closed,
}

pub enum Attach {
    Hc(HcAttach),
    Paseo(crate::paseo::TerminalStream),
}

impl Attach {
    /// Attaches to `terminal` (an hc address or name, or `paseo:<id>`) at `cols`×`rows`; output
    /// arrives on the channel.
    pub fn open(terminal: &str, cols: u16, rows: u16) -> Result<(Attach, async_channel::Receiver<Incoming>), String> {
        match terminal.strip_prefix("paseo:") {
            Some(id) => crate::paseo::TerminalStream::open(id, cols, rows).map(|(t, rx)| (Attach::Paseo(t), rx)),
            None => HcAttach::open(terminal, cols, rows).map(|(t, rx)| (Attach::Hc(t), rx)),
        }
    }

    /// Keys typed by the owner.
    pub fn input(&self, bytes: &[u8]) {
        match self { Attach::Hc(a) => a.send(DATA, bytes), Attach::Paseo(t) => t.input(bytes) }
    }

    /// Replies the terminal emulator generates (device attributes, size reports), which hc must not
    /// count as the owner typing. Paseo takes them as input.
    pub fn reply(&self, bytes: &[u8]) {
        match self { Attach::Hc(a) => a.send(AUTOMATIC_INPUT, bytes), Attach::Paseo(t) => t.input(bytes) }
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        match self {
            Attach::Hc(a) => {
                let mut payload = cols.to_le_bytes().to_vec();
                payload.extend_from_slice(&rows.to_le_bytes());
                a.send(RESIZE, &payload);
            }
            Attach::Paseo(t) => t.resize(cols, rows),
        }
    }
}

pub struct HcAttach {
    writer: Arc<Mutex<ChildStdin>>,
    channel: u32,
    child: Child,
}

impl HcAttach {
    fn open(terminal: &str, cols: u16, rows: u16) -> Result<(HcAttach, async_channel::Receiver<Incoming>), String> {
        let mut child = Command::new("hc").arg("connect")
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
            .spawn().map_err(|e| format!("hc connect: {e}"))?;
        let mut stdin = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let hello = r#"{"jsonrpc":"2.0","id":0,"method":"hello","params":{"framed":true}}"#;
        writeln!(stdin, "{hello}").map_err(|e| e.to_string())?;
        reader.read_line(&mut String::new()).map_err(|e| e.to_string())?;
        let request = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "terminal.attach",
            "params": {"terminal": terminal, "cols": cols, "rows": rows, "size_control": true, "history": HISTORY}});
        stdin.write_all(&frame(0, DATA, request.to_string().as_bytes())).map_err(|e| e.to_string())?;
        let channel = loop {
            let (channel, kind, payload) = read_frame(&mut reader).ok_or("hc connect closed")?;
            if channel == 0 && kind == DATA {
                let reply: serde_json::Value = serde_json::from_slice(&payload).map_err(|e| e.to_string())?;
                match reply["result"]["channel"].as_u64() {
                    Some(c) => break c as u32,
                    None => return Err(format!("hc attach {terminal}: {}", reply["error"]["message"])),
                }
            }
        };
        let writer = Arc::new(Mutex::new(stdin));
        let (tx, rx) = async_channel::unbounded();
        let credit = writer.clone();
        std::thread::spawn(move || read_stream(reader, channel, credit, tx));
        Ok((HcAttach { writer, channel, child }, rx))
    }

    fn send(&self, kind: u8, payload: &[u8]) {
        if let Ok(mut w) = self.writer.lock() {
            w.write_all(&frame(self.channel, kind, payload)).ok();
        }
    }
}

impl Drop for HcAttach {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

fn read_stream(mut reader: BufReader<ChildStdout>, channel: u32, writer: Arc<Mutex<ChildStdin>>,
    tx: async_channel::Sender<Incoming>) {
    while let Some((c, kind, payload)) = read_frame(&mut reader) {
        if c != channel { continue }
        let event = match kind {
            DATA => {
                // Credit at once: Paddock keeps up by parsing on arrival, so hc never has to hold
                // output back.
                if let Ok(mut w) = writer.lock() {
                    w.write_all(&frame(channel, CREDIT, &(payload.len() as u32).to_le_bytes())).ok();
                }
                Incoming::Bytes(payload)
            }
            SIZE_CONTROL if payload.len() >= 4 => Incoming::Size(
                u16::from_le_bytes([payload[0], payload[1]]), u16::from_le_bytes([payload[2], payload[3]])),
            CLOSE => break,
            _ => continue,
        };
        if tx.send_blocking(event).is_err() { return }
    }
    tx.send_blocking(Incoming::Closed).ok();
}

fn frame(channel: u32, kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + payload.len());
    out.extend_from_slice(&channel.to_le_bytes());
    out.push(kind);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn read_frame(r: &mut impl Read) -> Option<(u32, u8, Vec<u8>)> {
    let mut header = [0u8; 9];
    r.read_exact(&mut header).ok()?;
    let channel = u32::from_le_bytes(header[0..4].try_into().unwrap());
    let len = u32::from_le_bytes(header[5..9].try_into().unwrap()) as usize;
    let mut payload = vec![0; len];
    r.read_exact(&mut payload).ok()?;
    Some((channel, header[4], payload))
}
