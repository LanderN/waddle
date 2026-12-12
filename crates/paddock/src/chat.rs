//! Native filesystem and `hc` helpers around `paddock_protocol::chat`.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub use paddock_protocol::chat::{last_lines, tool_target};

/// One-line gist of a tool call with `~` for the local home folder.
pub fn tool_summary(name: &str, input: &serde_json::Value) -> String {
    paddock_protocol::chat::tool_summary(name, input, &crate::store::home())
}

/// Whole lines of `path` on `machine` from line `from` (counted from 0), through `hc`.
pub fn fetch(machine: &str, path: &Path, from: u64) -> Vec<u8> {
    let text = crate::hc::read_lines(machine, path, from).unwrap_or_default().into_bytes();
    let end = text.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    text[..end].to_vec()
}

const TAIL_BYTES: u64 = 16 * 1024;

/// Last `lines` lines of a background command's output file on disk.
pub fn output_tail(path: &Path, lines: usize) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let from = file.metadata().ok()?.len().saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    Some(last_lines(&String::from_utf8_lossy(&buf), lines, from > 0))
}
