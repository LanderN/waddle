//! How tool calls read in the chat: each call as a verb and its argument ("Ran cargo test",
//! "Read src/chat.rs") and each edit's hunks. The wording follows tcode's chat (see
//! THIRD-PARTY-NOTICES).

use std::path::Path;

use gpui_kit::assets::IconName;

use crate::chat::Tool;

/// A tool call's icon and its verb while it runs and once done.
pub struct Look {
    pub icon: IconName,
    pub running: &'static str,
    pub done: &'static str,
}

pub fn look(name: &str) -> Look {
    let (icon, running, done) = match name {
        "Bash" | "run_command" => (IconName::SquareTerminal, "Running", "Ran"),
        "Read" | "read_file" => (IconName::FileText, "Reading", "Read"),
        "Edit" | "MultiEdit" | "NotebookEdit" | "edit_file" => (IconName::FilePen, "Editing", "Edited"),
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

/// A tool's name as the chat shows it after "Called": an MCP tool as `server · tool`.
pub fn subject(name: &str) -> String {
    match name.strip_prefix("mcp__").and_then(|n| n.split_once("__")) {
        Some((server, tool)) => format!("{server} · {tool}"),
        None => name.to_string(),
    }
}

/// A file path from either Claude Code (`file_path`/`notebook_path`) or Antigravity (`Path`).
pub fn file_path(input: &serde_json::Value) -> Option<&str> {
    input["file_path"].as_str().or(input["notebook_path"].as_str()).or(input["Path"].as_str())
}

/// True for the calls Paddock shows as their own card: a subagent's.
pub fn is_agent(tool: &Tool) -> bool {
    matches!(tool.name.as_str(), "Agent" | "Task")
}

/// A file edit's path and its added and removed line counts.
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
        _ => return None,
    };
    let path = file_path(i)?;
    Some((path, added, removed))
}

/// A stretch of a file edit: its lines, each prefixed with ` ` (context), `-` or `+`, and the
/// line numbers in the old and new file it starts at, when claude reported them.
#[derive(Clone, PartialEq, Debug)]
pub struct Hunk {
    pub start: Option<(usize, usize)>,
    pub lines: Vec<String>,
}

/// A file edit's hunks: claude's patch when its result carries one, else made from the call's
/// input (see `input_hunks`).
pub fn hunks(tool: &Tool) -> Vec<Hunk> {
    let patch: Vec<Hunk> = tool.patch.as_array().into_iter().flatten().map(|h| Hunk {
        start: h["oldStart"].as_u64().zip(h["newStart"].as_u64()).map(|(o, n)| (o as usize, n as usize)),
        lines: h["lines"].as_array().into_iter().flatten().filter_map(|l| l.as_str()).map(String::from).collect(),
    }).collect();
    if patch.is_empty() { input_hunks(&tool.name, &tool.input) } else { patch }
}

/// An edit call's hunks from its input alone: the replaced text removed and the new added, without
/// line numbers; a written file's content added from line 1.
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
        _ => vec![],
    }
}

/// `path` as the chat shows it: under the session's folder relative to it, else from home.
pub fn short_path(path: &str, cwd: Option<&Path>) -> String {
    let p = Path::new(path);
    match cwd.and_then(|c| p.strip_prefix(c).ok()) {
        Some(rel) if !rel.as_os_str().is_empty() => rel.display().to_string(),
        _ => crate::store::tilde(p),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::Item;
    use serde_json::json;

    fn tool(name: &str, input: serde_json::Value, result: Option<&str>, is_error: bool) -> Item {
        Item::Tool(Tool { id: String::new(), name: name.into(), input, result: result.map(String::from), is_error, images: vec![], children: vec![], run: None, denied: None, patch: serde_json::Value::Null })
    }

    #[test]
    fn edit_hunks_and_names() {
        let edit = json!({"file_path": "/w/src/a.rs", "old_string": "a\nb", "new_string": "a\nb\nc"});
        let items = vec![
            tool("Edit", edit.clone(), Some("ok"), false),
            {
                let Item::Tool(mut t) = tool("Edit", edit, Some("ok"), false) else { unreachable!() };
                t.patch = json!([{"oldStart": 3, "oldLines": 2, "newStart": 3, "newLines": 3, "lines": [" a", " b", "+c"]}]);
                Item::Tool(t)
            },
        ];
        let hunks_of = |ix: usize| if let Item::Tool(t) = &items[ix] { hunks(t) } else { vec![] };
        let lines = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(hunks_of(0), vec![Hunk { start: None, lines: lines(&["-a", "-b", "+a", "+b", "+c"]) }]);
        assert_eq!(hunks_of(1), vec![Hunk { start: Some((3, 3)), lines: lines(&[" a", " b", "+c"]) }]);
        assert_eq!(short_path("/w/src/a.rs", Some(Path::new("/w"))), "src/a.rs");
        assert_eq!(subject("mcp__hc__read"), "hc · read");
        let agy_edit = json!({"Path": "/w/src/b.rs", "Target": "old", "Replacement": "new1\nnew2"});
        let Item::Tool(t) = tool("edit_file", agy_edit, Some("ok"), false) else { unreachable!() };
        assert_eq!(edit_stats(&t), Some(("/w/src/b.rs", 2, 1)));
        assert_eq!(hunks(&t), vec![Hunk { start: None, lines: lines(&["-old", "+new1", "+new2"]) }]);
        assert_eq!(look("run_command").done, "Ran");
        assert_eq!(look("read_file").done, "Read");
    }
}
