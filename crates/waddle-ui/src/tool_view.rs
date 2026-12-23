//! How tool calls read in the chat: each call as a verb and its argument ("Ran cargo test",
//! "Read src/chat.rs") and each edit's hunks.

use std::path::Path;

use gpui_kit::assets::IconName;
use waddle_protocol::chat::{Background, Tool, is_agent_name};
use waddle_protocol::review;
use waddle_protocol::time;

pub struct Look {
    pub icon: IconName,
    pub running: &'static str,
    pub done: &'static str,
}

pub fn look(name: &str) -> Look {
    let (icon, running, done) = match name {
        "Bash" | "run_command" => (IconName::SquareTerminal, "Running", "Ran"),
        "Read" | "read_file" => (IconName::FileText, "Reading", "Read"),
        "Edit" | "MultiEdit" | "NotebookEdit" | "edit_file" | "apply_patch" => (IconName::FilePen, "Editing", "Edited"),
        "Write" | "write_file" | "write_to_file" => (IconName::FilePlus, "Writing", "Wrote"),
        "Grep" | "grep_search" => (IconName::Search, "Searching", "Searched"),
        "Glob" | "find_by_name" | "list_dir" => (IconName::FolderSearch, "Finding", "Found"),
        "WebFetch" | "read_url_content" => (IconName::Globe, "Fetching", "Fetched"),
        "WebSearch" | "search_web" => (IconName::Globe, "Searching the web", "Searched the web"),
        "ToolSearch" => (IconName::Search, "Loading tools", "Loaded tools"),
        "Skill" => (IconName::Sparkles, "Launching skill", "Launched skill"),
        "TodoWrite" | "update_steps" => (IconName::ListTodo, "Updating todos", "Updated todos"),
        "invoke_subagent" => (IconName::Bot, "Running subagent", "Ran subagent"),
        _ => (IconName::Wrench, "Calling", "Called"),
    };
    Look { icon, running, done }
}

/// How a call's background command is doing. One claude never reported the end of stopped with its
/// session, which `ended` tells: a killed session leaves no line in the transcript.
pub fn background(tool: &Tool, ended: bool) -> Option<Background> {
    tool.background.map(|b| if b == Background::Running && ended { Background::Stopped } else { b })
}

/// The verb of a call that waits for an earlier one.
pub const UP_NEXT: &str = "Up next";

/// A call's verb, with its `background` state.
pub fn verb(tool: &Tool, background: Option<Background>) -> &'static str {
    let look = look(&tool.name);
    match background {
        Some(Background::Running) => "Running in background",
        Some(Background::Stopped) => "Stopped",
        Some(_) => look.done,
        None if tool.waiting => UP_NEXT,
        None if tool.result.is_none() => look.running,
        None => look.done,
    }
}

pub fn subject(name: &str) -> String {
    match name.strip_prefix("mcp__").and_then(|n| n.split_once("__")) {
        Some((server, tool)) => format!("{server} · {tool}"),
        None => name.to_string(),
    }
}

pub fn is_agent(tool: &Tool) -> bool {
    is_agent_name(&tool.name)
}

#[derive(Clone, PartialEq, Debug)]
pub struct Hunk {
    pub start: Option<(usize, usize)>,
    pub lines: Vec<String>,
}

impl From<review::DiffHunk> for Hunk {
    fn from(h: review::DiffHunk) -> Hunk {
        Hunk { start: h.old_start.zip(h.new_start), lines: h.lines }
    }
}

pub fn hunks(tool: &Tool) -> Vec<Hunk> {
    review::tool_hunks(tool).into_iter().map(Hunk::from).collect()
}

pub fn input_hunks(name: &str, input: &serde_json::Value) -> Vec<Hunk> {
    review::input_hunks(name, input).into_iter().map(Hunk::from).collect()
}

pub fn short_path(path: &str, cwd: Option<&Path>, home: &Path) -> String {
    let p = Path::new(path);
    match cwd.and_then(|c| p.strip_prefix(c).ok()) {
        Some(rel) if !rel.as_os_str().is_empty() => rel.display().to_string(),
        _ => time::tilde(p, home),
    }
}
