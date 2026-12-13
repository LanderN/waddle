//! How tool calls read in the chat: each call as a verb and its argument ("Ran cargo test",
//! "Read src/chat.rs") and each edit's hunks.

use std::path::Path;

use gpui_kit::assets::IconName;
use paddock_protocol::chat::{Tool, file_path, is_agent_name};
use paddock_protocol::time;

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

pub fn subject(name: &str) -> String {
    match name.strip_prefix("mcp__").and_then(|n| n.split_once("__")) {
        Some((server, tool)) => format!("{server} · {tool}"),
        None => name.to_string(),
    }
}

pub fn is_agent(tool: &Tool) -> bool {
    is_agent_name(&tool.name)
}

pub fn edit_stats(tool: &Tool) -> Option<(&str, usize, usize)> {
    let i = &tool.input;
    let lines = |v: &serde_json::Value| v.as_str().map_or(0, |s| s.lines().count());
    let (added, removed) = match tool.name.as_str() {
        "Edit" => (lines(&i["new_string"]), lines(&i["old_string"])),
        "MultiEdit" => i["edits"].as_array().into_iter().flatten()
            .fold((0, 0), |(a, r), e| (a + lines(&e["new_string"]), r + lines(&e["old_string"]))),
        "Write" => (lines(&i["content"]), 0),
        "NotebookEdit" => (lines(&i["new_source"]), 0),
        "edit_file" => {
            if let Some(edits) = i["Edits"].as_array() {
                edits.iter().fold((0, 0), |(a, r), e| (a + lines(&e["Replacement"]), r + lines(&e["Target"])))
            } else {
                (lines(&i["Replacement"]), lines(&i["Target"]))
            }
        }
        "write_file" | "write_to_file" => (lines(&i["Content"]), 0),
        "apply_patch" => {
            let mut added = 0;
            let mut removed = 0;
            for h in tool.patch.as_array().into_iter().flatten() {
                for l in h["lines"].as_array().into_iter().flatten().filter_map(|v| v.as_str()) {
                    if l.starts_with('+') {
                        added += 1;
                    } else if l.starts_with('-') {
                        removed += 1;
                    }
                }
            }
            (added, removed)
        }
        _ => return None,
    };
    let path = file_path(i)?;
    Some((path, added, removed))
}

#[derive(Clone, PartialEq, Debug)]
pub struct Hunk {
    pub start: Option<(usize, usize)>,
    pub lines: Vec<String>,
}

pub fn hunks(tool: &Tool) -> Vec<Hunk> {
    let patch: Vec<Hunk> = tool.patch.as_array().into_iter().flatten().map(|h| Hunk {
        start: h["oldStart"].as_u64().zip(h["newStart"].as_u64()).map(|(o, n)| (o as usize, n as usize)),
        lines: h["lines"].as_array().into_iter().flatten().filter_map(|l| l.as_str()).map(String::from).collect(),
    }).collect();
    if patch.is_empty() { input_hunks(&tool.name, &tool.input) } else { patch }
}

pub fn input_hunks(name: &str, input: &serde_json::Value) -> Vec<Hunk> {
    let lines = |v: &serde_json::Value, sign: char| v.as_str().unwrap_or("").lines().map(|l| format!("{sign}{l}")).collect::<Vec<_>>();
    let replace = |e: &serde_json::Value| Hunk { start: None, lines: [lines(&e["old_string"], '-'), lines(&e["new_string"], '+')].concat() };
    let agy_replace = |e: &serde_json::Value| Hunk { start: None, lines: [lines(&e["Target"], '-'), lines(&e["Replacement"], '+')].concat() };
    match name {
        "Edit" => vec![replace(input)],
        "MultiEdit" => input["edits"].as_array().into_iter().flatten().map(replace).collect(),
        "Write" => vec![Hunk { start: Some((0, 1)), lines: lines(&input["content"], '+') }],
        "NotebookEdit" => vec![Hunk { start: None, lines: lines(&input["new_source"], '+') }],
        "edit_file" => match input["Edits"].as_array() {
            Some(edits) => edits.iter().map(agy_replace).collect(),
            None => vec![agy_replace(input)],
        },
        "write_file" | "write_to_file" => vec![Hunk { start: Some((0, 1)), lines: lines(&input["Content"], '+') }],
        "apply_patch" => input["diff"]
            .as_str()
            .map(paddock_protocol::chat::parse_unified_diff)
            .unwrap_or_default()
            .into_iter()
            .map(|h| Hunk {
                start: h["oldStart"].as_u64().zip(h["newStart"].as_u64()).map(|(o, n)| (o as usize, n as usize)),
                lines: h["lines"].as_array().into_iter().flatten().filter_map(|l| l.as_str()).map(String::from).collect(),
            })
            .collect(),
        _ => vec![],
    }
}

pub fn short_path(path: &str, cwd: Option<&Path>, home: &Path) -> String {
    let p = Path::new(path);
    match cwd.and_then(|c| p.strip_prefix(c).ok()) {
        Some(rel) if !rel.as_os_str().is_empty() => rel.display().to_string(),
        _ => time::tilde(p, home),
    }
}
