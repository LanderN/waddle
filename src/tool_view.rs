//! How tool calls read in the chat: each call as a verb and its argument ("Ran cargo test",
//! "Read src/chat.rs"), a run of calls folded into one line that counts them ("2 commands ·
//! 3 reads"), and the files a turn changed. The wording and grouping follow tcode's chat (see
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

/// A run's line: how many calls of each kind, edits counted by file ("2 tool calls · 1 edit ·
/// 3 commands · 2 reads · 1 search"), then how many still run or failed.
pub fn run_label<'a>(tools: impl IntoIterator<Item = &'a Tool>) -> String {
    let mut count = HashMap::<_, usize>::new();
    let mut files = std::collections::HashSet::new();
    let (mut running, mut failed) = (0, 0);
    for t in tools {
        let kind = look(&t.name).kind;
        match edit_stats(t) {
            Some((path, ..)) if kind == Kind::Edit => { files.insert(path.to_string()); }
            _ => *count.entry(kind).or_default() += 1,
        }
        match (&t.result, t.is_error) {
            (None, _) => running += 1,
            (Some(_), true) => failed += 1,
            _ => {}
        }
    }
    let n = |kind| count.get(&kind).copied().unwrap_or(0);
    let plural = |n: usize, one: &str, many: &str| (n > 0).then(|| if n == 1 { format!("1 {one}") } else { format!("{n} {many}") });
    [plural(n(Kind::Other), "tool call", "tool calls"), plural(files.len(), "edit", "edits"),
     plural(n(Kind::Command), "command", "commands"), plural(n(Kind::Read), "read", "reads"),
     plural(n(Kind::Search), "search", "searches"),
     (running > 0).then(|| format!("{running} running")), (failed > 0).then(|| format!("{failed} failed"))]
        .into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

/// Which items fold together, worked out again whenever items arrive.
#[derive(Default)]
pub struct Layout {
    /// For each item in a run, the run's first item.
    pub run_of: Vec<Option<usize>>,
    /// Each run's last item, by its first.
    pub run_end: HashMap<usize, usize>,
    /// The files each turn changed, by its `Turn` item: path, lines added and removed.
    pub changed: HashMap<usize, Vec<(String, usize, usize)>>,
}

impl Layout {
    /// A run is two or more tool calls (a subagent's aside) and thinking blocks in a row, with the
    /// usage and system notes between them. The last run while items still arrive at its end is
    /// live: shown open.
    pub fn of(items: &[Item]) -> Layout {
        let mut l = Layout { run_of: vec![None; items.len()], ..Default::default() };
        let activity = |i: &Item| matches!(i, Item::Thinking { .. }) || matches!(i, Item::Tool(t) if !is_agent(t));
        let between = |i: &Item| matches!(i, Item::Usage(_) | Item::Note(_) | Item::Folded { .. });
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
        let mut turn: HashMap<String, (usize, usize)> = HashMap::new();
        let mut order = vec![];
        for (ix, item) in items.iter().enumerate() {
            match item {
                Item::Tool(t) if t.result.is_some() && !t.is_error => if let Some((path, a, r)) = edit_stats(t) {
                    let e = turn.entry(path.to_string()).or_insert_with(|| { order.push(path.to_string()); (0, 0) });
                    e.0 += a;
                    e.1 += r;
                },
                Item::Turn(_) => {
                    if !order.is_empty() {
                        let files = order.drain(..).map(|p| { let (a, r) = turn[&p]; (p, a, r) }).collect();
                        l.changed.insert(ix, files);
                    }
                    turn.clear();
                }
                _ => {}
            }
        }
        l
    }

    /// The live run: the last one, when the items end inside it.
    pub fn live(&self, items: &[Item]) -> Option<usize> {
        let last = self.run_of.last().copied().flatten()?;
        let end = self.run_end[&last];
        items[end + 1..].iter().all(|i| matches!(i, Item::Usage(_) | Item::Note(_) | Item::Folded { .. })).then_some(last)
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
    use crate::chat::TurnStats;
    use serde_json::json;

    fn tool(name: &str, input: serde_json::Value, result: Option<&str>, is_error: bool) -> Item {
        Item::Tool(Tool { name: name.into(), input, result: result.map(String::from), is_error, images: vec![], children: vec![] })
    }

    #[test]
    fn runs_fold_and_count_by_kind() {
        let edit = json!({"file_path": "/w/src/a.rs", "old_string": "a\nb", "new_string": "a\nb\nc"});
        let items = vec![
            Item::User { text: "go".into(), images: vec![] },
            tool("Bash", json!({"command": "ls"}), Some(""), false),
            Item::Usage("in 1".into()),
            tool("Read", json!({"file_path": "/w/src/a.rs"}), Some("x"), false),
            tool("Edit", edit.clone(), Some("ok"), false),
            tool("Edit", edit, Some("ok"), false),
            tool("Bash", json!({"command": "cargo test"}), Some("failed"), true),
            tool("mcp__hc__read", json!({}), None, false),
            Item::Assistant { text: "Done.".into() },
            tool("Read", json!({"file_path": "/w/b"}), Some(""), false),
            Item::Turn(TurnStats::default()),
        ];
        let l = Layout::of(&items);
        assert_eq!(l.run_of[1..8], [Some(1); 7]);
        assert_eq!((l.run_of[0], l.run_of[8], l.run_of[9]), (None, None, None));
        let tools: Vec<&Tool> = items[1..8].iter().filter_map(|i| if let Item::Tool(t) = i { Some(t) } else { None }).collect();
        assert_eq!(run_label(tools), "1 tool call · 1 edit · 2 commands · 1 read · 1 running · 1 failed");
        assert_eq!(l.changed[&10], vec![("/w/src/a.rs".to_string(), 6, 4)]);
        assert_eq!(l.live(&items), None);
        assert_eq!(Layout::of(&items[..8]).live(&items[..8]), Some(1));
        assert_eq!(short_path("/w/src/a.rs", Some(Path::new("/w"))), "src/a.rs");
        assert_eq!(subject("mcp__hc__read"), "hc · read");
    }
}
