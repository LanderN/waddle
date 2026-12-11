//! How tool calls read in the chat: each call as a verb and its argument ("Ran cargo test",
//! "Read src/chat.rs"), a run of calls folded into one line that sums them up ("Edited a.rs +3 −1 ·
//! read 3 files"), and the files a turn changed. The wording and grouping follow tcode's chat (see
//! THIRD-PARTY-NOTICES).

use std::collections::HashMap;
use std::path::Path;

use gpui_kit::assets::IconName;

use crate::chat::{Item, Tool};

/// What a tool call counts as in a run's line.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    Command,
    Read,
    Edit,
    Search,
    /// Anything else: web, skills, MCP tools.
    Other,
}

/// A tool call's icon, its verb while it runs and once done, and its kind.
pub struct Look {
    pub icon: IconName,
    pub running: &'static str,
    pub done: &'static str,
    pub kind: Kind,
}

pub fn look(name: &str) -> Look {
    let (icon, running, done, kind) = match name {
        "Bash" => (IconName::SquareTerminal, "Running", "Ran", Kind::Command),
        "Read" => (IconName::FileText, "Reading", "Read", Kind::Read),
        "Edit" | "MultiEdit" | "NotebookEdit" => (IconName::FilePen, "Editing", "Edited", Kind::Edit),
        "Write" => (IconName::FilePlus, "Writing", "Wrote", Kind::Edit),
        "Grep" => (IconName::Search, "Searching", "Searched", Kind::Search),
        "Glob" => (IconName::FolderSearch, "Finding", "Found", Kind::Search),
        "WebFetch" => (IconName::Globe, "Fetching", "Fetched", Kind::Other),
        "WebSearch" => (IconName::Globe, "Searching the web", "Searched the web", Kind::Other),
        "ToolSearch" => (IconName::Search, "Loading tools", "Loaded tools", Kind::Other),
        "Skill" => (IconName::Sparkles, "Launching skill", "Launched skill", Kind::Other),
        "TodoWrite" => (IconName::ListTodo, "Updating todos", "Updated todos", Kind::Other),
        _ => (IconName::Wrench, "Calling", "Called", Kind::Other),
    };
    Look { icon, running, done, kind }
}

/// A tool's name as the chat shows it after "Called": an MCP tool as `server · tool`.
pub fn subject(name: &str) -> String {
    match name.strip_prefix("mcp__").and_then(|n| n.split_once("__")) {
        Some((server, tool)) => format!("{server} · {tool}"),
        None => name.to_string(),
    }
}

/// True for the calls Paddock shows as their own card, never folded: a subagent's.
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
        _ => return None,
    };
    let path = i["file_path"].as_str().or(i["notebook_path"].as_str())?;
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
    match name {
        "Edit" => vec![replace(input)],
        "MultiEdit" => input["edits"].as_array().into_iter().flatten().map(replace).collect(),
        "Write" => vec![Hunk { start: Some((0, 1)), lines: lines(&input["content"], '+') }],
        "NotebookEdit" => vec![Hunk { start: None, lines: lines(&input["new_source"], '+') }],
        _ => vec![],
    }
}

/// One part of a run's line; `lines` are the added and removed counts that follow `text`, drawn
/// in the diff colours.
pub struct Segment {
    pub text: String,
    pub lines: Option<(usize, usize)>,
}

/// Most files a kind names; more are counted.
const NAMED_FILES: usize = 2;
/// Longest command a run's line quotes, in characters.
const COMMAND_CHARS: usize = 40;

/// A run's line as parts: what the calls did, by kind ("Edited a.rs +3 −1", "read 6 files", "ran
/// cargo test", "searched 2 patterns", "1 tool call"), then how many still run or failed. Files
/// are named up to `NAMED_FILES`, else counted.
pub fn run_label<'a>(tools: impl IntoIterator<Item = &'a Tool>) -> Vec<Segment> {
    let mut edited = Vec::<&str>::new();
    let mut read = Vec::<&str>::new();
    let mut commands = Vec::<String>::new();
    let (mut searches, mut other) = (0, 0);
    let (mut added, mut removed) = (0, 0);
    let (mut running, mut failed) = (0, 0);
    let push_new = |list: &mut Vec<&'a str>, path| if !list.contains(&path) { list.push(path) };
    for t in tools {
        match (look(&t.name).kind, edit_stats(t)) {
            (Kind::Edit, Some((path, a, r))) => { push_new(&mut edited, path); added += a; removed += r }
            (Kind::Read, _) => push_new(&mut read, t.input["file_path"].as_str().unwrap_or_default()),
            (Kind::Command, _) => commands.push(crate::chat::tool_summary(&t.name, &t.input)),
            (Kind::Search, _) => searches += 1,
            _ => other += 1,
        }
        match (&t.result, t.is_error) {
            (None, _) => running += 1,
            (Some(_), true) => failed += 1,
            _ => {}
        }
    }
    let plural = |n: usize, one: &str, many: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {many}") };
    let files = |verb: &str, paths: &[&str]| {
        let named = paths.len() <= NAMED_FILES;
        let names: Vec<_> = paths.iter().map(|p| Path::new(p).file_name().map_or(p.to_string(), |n| n.to_string_lossy().into_owned())).collect();
        if named { format!("{verb} {}", names.join(", ")) } else { format!("{verb} {} files", paths.len()) }
    };
    let text = |text: String| Some(Segment { text, lines: None });
    let mut parts = vec![
        (other > 0).then(|| plural(other, "tool call", "tool calls")).and_then(text),
        (!edited.is_empty()).then(|| Segment { text: files("Edited", &edited), lines: Some((added, removed)) }),
        match commands.len() {
            0 => None,
            1 if !commands[0].is_empty() => text(format!("ran {}", truncate(&commands[0], COMMAND_CHARS))),
            n => text(format!("ran {}", plural(n, "command", "commands"))),
        },
        (!read.is_empty()).then(|| files("read", &read)).and_then(text),
        (searches > 0).then(|| format!("searched {}", plural(searches, "pattern", "patterns"))).and_then(text),
        (running > 0).then(|| format!("{running} running")).and_then(text),
        (failed > 0).then(|| format!("{failed} failed")).and_then(text),
    ].into_iter().flatten().collect::<Vec<_>>();
    if let Some(first) = parts.first_mut() {
        let mut c = first.text.chars();
        first.text = c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect());
    }
    parts
}

/// `s` cut to `max` characters, ending in "…" when cut.
fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_string() } else { s.chars().take(max - 1).collect::<String>() + "…" }
}

/// A run's line as plain text.
#[cfg(test)]
fn plain(parts: &[Segment]) -> String {
    parts.iter().map(|p| match p.lines {
        Some((a, r)) => format!("{} +{a} −{r}", p.text),
        None => p.text.clone(),
    }).collect::<Vec<_>>().join(" · ")
}

/// Which items fold together, worked out again whenever items arrive.
#[derive(Default)]
pub struct Layout {
    /// For each item in a run, the run's first item.
    pub run_of: Vec<Option<usize>>,
    /// Each run's last item, by its first.
    pub run_end: HashMap<usize, usize>,
}

impl Layout {
    /// A run is two or more tool calls (a subagent's aside) and thinking blocks in a row, with the
    /// system notes between them. The last run while items still arrive at its end is
    /// live: shown open.
    pub fn of(items: &[Item]) -> Layout {
        let mut l = Layout { run_of: vec![None; items.len()], ..Default::default() };
        let activity = |i: &Item| matches!(i, Item::Thinking { .. }) || matches!(i, Item::Tool(t) if !is_agent(t));
        let between = |i: &Item| matches!(i, Item::Note(_) | Item::Folded { .. });
        let mut ix = 0;
        while ix < items.len() {
            if !activity(&items[ix]) { ix += 1; continue }
            let start = ix;
            let mut end = ix;
            let mut count = 0;
            while ix < items.len() && (activity(&items[ix]) || between(&items[ix])) {
                if activity(&items[ix]) { count += 1; end = ix }
                ix += 1;
            }
            if count >= 2 {
                for slot in &mut l.run_of[start..=end] { *slot = Some(start) }
                l.run_end.insert(start, end);
            }
        }
        l
    }

    /// The live run: the last one, when the items end inside it.
    pub fn live(&self, items: &[Item]) -> Option<usize> {
        let last = self.run_of.last().copied().flatten()?;
        let end = self.run_end[&last];
        items[end + 1..].iter().all(|i| matches!(i, Item::Note(_) | Item::Folded { .. })).then_some(last)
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
    use serde_json::json;

    fn tool(name: &str, input: serde_json::Value, result: Option<&str>, is_error: bool) -> Item {
        Item::Tool(Tool { id: String::new(), name: name.into(), input, result: result.map(String::from), is_error, images: vec![], children: vec![], run: None, denied: None, patch: serde_json::Value::Null })
    }

    #[test]
    fn runs_fold_and_count_by_kind() {
        let edit = json!({"file_path": "/w/src/a.rs", "old_string": "a\nb", "new_string": "a\nb\nc"});
        let items = vec![
            Item::User { text: "go".into(), images: vec![] },
            tool("Bash", json!({"command": "ls"}), Some(""), false),
            Item::Note("api_retry".into()),
            tool("Read", json!({"file_path": "/w/src/a.rs"}), Some("x"), false),
            tool("Edit", edit.clone(), Some("ok"), false),
            {
                let Item::Tool(mut t) = tool("Edit", edit, Some("ok"), false) else { unreachable!() };
                t.patch = json!([{"oldStart": 3, "oldLines": 2, "newStart": 3, "newLines": 3, "lines": [" a", " b", "+c"]}]);
                Item::Tool(t)
            },
            tool("Bash", json!({"command": "cargo test"}), Some("failed"), true),
            tool("mcp__hc__read", json!({}), None, false),
            Item::Assistant { text: "Done.".into() },
            tool("Read", json!({"file_path": "/w/b"}), Some(""), false),
            Item::Turn,
        ];
        let l = Layout::of(&items);
        assert_eq!(l.run_of[1..8], [Some(1); 7]);
        assert_eq!((l.run_of[0], l.run_of[8], l.run_of[9]), (None, None, None));
        let tools: Vec<&Tool> = items[1..8].iter().filter_map(|i| if let Item::Tool(t) = i { Some(t) } else { None }).collect();
        assert_eq!(plain(&run_label(tools)), "1 tool call · Edited a.rs +6 −4 · ran 2 commands · read a.rs · 1 running · 1 failed");
        let hunks_of = |ix: usize| if let Item::Tool(t) = &items[ix] { hunks(t) } else { vec![] };
        let lines = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(hunks_of(4), vec![Hunk { start: None, lines: lines(&["-a", "-b", "+a", "+b", "+c"]) }]);
        assert_eq!(hunks_of(5), vec![Hunk { start: Some((3, 3)), lines: lines(&[" a", " b", "+c"]) }]);
        assert_eq!(l.live(&items), None);
        assert_eq!(Layout::of(&items[..8]).live(&items[..8]), Some(1));
        assert_eq!(short_path("/w/src/a.rs", Some(Path::new("/w"))), "src/a.rs");
        assert_eq!(subject("mcp__hc__read"), "hc · read");
    }

    #[test]
    fn run_label_names_few_files_and_counts_many() {
        let call = |name, input| { let Item::Tool(t) = tool(name, input, Some("ok"), false) else { unreachable!() }; t };
        let edit = |f: &str| call("Edit", json!({"file_path": f, "old_string": "a", "new_string": "a\nb"}));
        let read = |f: &str| call("Read", json!({"file_path": f}));
        let few = vec![edit("/w/MEMORY.md"), edit("/w/MEMORY.md"), read("/w/SOUL.md"), read("/w/src/chat.rs"),
            call("Bash", json!({"command": "cargo test"})), call("Grep", json!({"pattern": "x"}))];
        assert_eq!(plain(&run_label(&few)), "Edited MEMORY.md +4 −2 · ran cargo test · read SOUL.md, chat.rs · searched 1 pattern");
        let many: Vec<Tool> = (0..3).map(|i| edit(&format!("/w/{i}.rs")))
            .chain((0..3).map(|i| read(&format!("/w/{i}")))).chain([call("Bash", json!({"command": "a"})), call("Bash", json!({"command": "b"}))]).collect();
        assert_eq!(plain(&run_label(&many)), "Edited 3 files +6 −3 · ran 2 commands · read 3 files");
        let long = call("Bash", json!({"command": "x".repeat(60)}));
        assert_eq!(run_label([&long, &read("/w/a")]).first().map(|s| s.text.chars().count()), Some(4 + COMMAND_CHARS));
    }
}
