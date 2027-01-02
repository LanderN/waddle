//! Native filesystem helpers around `waddle_protocol::chat`.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub use waddle_protocol::chat::{last_lines, tool_target};

/// One-line gist of a tool call with `~` for the local home folder.
pub fn tool_summary(name: &str, input: &serde_json::Value) -> String {
    waddle_protocol::chat::tool_summary(name, input, &crate::store::home())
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
