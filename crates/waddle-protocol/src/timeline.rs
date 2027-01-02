//! How the chat view lays out tool activity: which items sit on the activity rail, which runs of
//! calls fold into one row ("Explored 3 files, 1 search", "Edited 4 files +121 −9"), and the short
//! result a command's row shows ("7 passed", a commit's hash, a failing line). UI-only: the
//! transcript's items stay as they are.

use crate::chat::{Answer, BASH_MODE, Item, Tool, file_path, is_agent_name};

/// What a run of calls folds into.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Group {
    /// Reads, searches, globs and directory listings.
    Explore,
    /// File edits and writes.
    Edit,
}

/// An item's place in the layout, by item index (see `layout`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Slot {
    /// A row of its own.
    Single,
    /// The first call of a run of two or more: it shows the group's row; `end` is one past the
    /// run's last item.
    Head { group: Group, end: usize },
    /// A later call of a run: shown only while its head is open.
    Member { head: usize },
}

/// The group a call can join, if any.
pub fn group_of(tool: &Tool) -> Option<Group> {
    match tool.name.as_str() {
        "Read" | "read_file" | "view_file" | "Grep" | "grep_search" | "Glob" | "find_by_name" | "LS" | "list_dir" => Some(Group::Explore),
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" | "edit_file" | "write_file" | "write_to_file" | "apply_patch" => Some(Group::Edit),
        _ => None,
    }
}

/// Each item's slot: consecutive calls of one group fold into their first. Anything between two
/// calls (text, thinking, a permission request, another tool) ends the run.
pub fn layout(items: &[Item]) -> Vec<Slot> {
    let mut slots = vec![Slot::Single; items.len()];
    let mut i = 0;
    while i < items.len() {
        let Some(group) = item_group(&items[i]) else { i += 1; continue };
        let end = (i + 1..items.len()).find(|&j| item_group(&items[j]) != Some(group)).unwrap_or(items.len());
        if end - i > 1 {
            slots[i] = Slot::Head { group, end };
            for s in &mut slots[i + 1..end] { *s = Slot::Member { head: i } }
        }
        i = end;
    }
    slots
}

fn item_group(item: &Item) -> Option<Group> {
    match item { Item::Tool(t) => group_of(t), _ => None }
}

/// The first item of the group `ix` belongs to, or `ix`.
pub fn row_start(slots: &[Slot], ix: usize) -> usize {
    match slots.get(ix) { Some(Slot::Member { head }) => *head, _ => ix }
}

/// The call claude's turn waits on: the latest unanswered foreground call since its last message
/// that has started. Subagents and backgrounded commands are left out; their panels show them.
pub fn running_call(items: &[Item]) -> Option<usize> {
    let start = calls_start(items);
    items[start..].iter()
        .rposition(|i| matches!(i, Item::Tool(t) if t.result.is_none() && !t.waiting && t.background.is_none() && !is_agent_name(&t.name)))
        .map(|ix| start + ix)
}

/// The latest unanswered foreground call in the current turn that has started, scanning back to
/// the last user/peer message or conversation break (so a call started before an interim
/// assistant reply is still found, unless it moved to the background).
pub fn turn_running_call(items: &[Item]) -> Option<usize> {
    let start = items.iter()
        .rposition(|i| matches!(i, Item::User { .. } | Item::Message { .. } | Item::Restarted | Item::Cleared))
        .map_or(0, |i| i + 1);
    items[start..].iter()
        .rposition(|i| matches!(i, Item::Tool(t) if t.result.is_none() && !t.waiting && t.background.is_none() && !is_agent_name(&t.name)))
        .map(|ix| start + ix)
}

/// Where the items after claude's or the user's last message start.
fn calls_start(items: &[Item]) -> usize {
    items.iter().rposition(|i| matches!(i, Item::User { .. } | Item::Assistant { .. })).map_or(0, |i| i + 1)
}

/// Sets `Tool::waiting` on the calls since the last message, and gives the first one it changed;
/// one that stops waiting starts `at`.
/// Claude sends several calls at once but starts none behind a command, an edit or an MCP call
/// before that one is done. Its stream doesn't tell when a call starts.
pub fn mark_waiting(items: &mut [Item], at: Option<i64>) -> Option<usize> {
    let start = calls_start(items);
    let (mut blocked, mut changed) = (false, None);
    for (ix, item) in items.iter_mut().enumerate().skip(start) {
        let Item::Tool(t) = item else { continue };
        let waiting = blocked && t.result.is_none();
        if t.waiting != waiting {
            t.waiting = waiting;
            if !waiting { t.started = at.or(t.started) }
            changed = changed.or(Some(ix));
        }
        blocked |= t.result.is_none() && t.id != BASH_MODE && runs_alone(&t.name);
    }
    changed
}

fn runs_alone(name: &str) -> bool {
    matches!(name, "Bash" | "Edit" | "MultiEdit" | "Write" | "NotebookEdit") || name.starts_with("mcp__")
}

/// Whether an item sits on the activity rail. Messages, claude's prose and the dividers across
/// the chat break out of it; a withdrawn request shows nothing.
pub fn on_rail(item: &Item) -> bool {
    !matches!(item, Item::User { .. } | Item::Message { .. } | Item::Assistant { .. } | Item::Restarted | Item::Cleared | Item::Compacted { .. })
        && !hidden(item)
}

/// An item that renders nothing.
pub fn hidden(item: &Item) -> bool {
    matches!(item, Item::Permission { answer: Answer::Withdrawn, .. } | Item::Question { answer: Answer::Withdrawn, .. })
}

/// An Explore group's counts: "3 files, 1 search, 1 glob" (zero counts left out). Files count
/// once per path.
pub fn explore_label<'a>(tools: impl IntoIterator<Item = &'a Tool>) -> String {
    let (mut files, mut searches, mut globs, mut lists) = (Vec::new(), 0, 0, 0);
    for t in tools {
        match t.name.as_str() {
            "Grep" | "grep_search" => searches += 1,
            "Glob" | "find_by_name" => globs += 1,
            "LS" | "list_dir" => lists += 1,
            _ => {
                let path = file_path(&t.input).or(t.input["AbsolutePath"].as_str()).unwrap_or("");
                if !files.contains(&path) { files.push(path) }
            }
        }
    }
    let part = |n: usize, one: &str, many: &str| (n > 0).then(|| format!("{n} {}", if n == 1 { one } else { many }));
    [part(files.len(), "file", "files"), part(searches, "search", "searches"), part(globs, "glob", "globs"), part(lists, "list", "lists")]
        .into_iter().flatten().collect::<Vec<_>>().join(", ")
}

/// An edit's file and the lines it adds and removes.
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

/// An Edit group's files (each counted once) and its lines added and removed, over the calls
/// that succeeded.
pub fn edit_totals<'a>(tools: impl IntoIterator<Item = &'a Tool>) -> (usize, usize, usize) {
    let (mut files, mut added, mut removed) = (Vec::new(), 0, 0);
    for t in tools {
        let Some((path, a, r)) = edit_stats(t) else { continue };
        if !files.contains(&path) { files.push(path) }
        if t.result.is_some() && !t.is_error { added += a; removed += r }
    }
    (files.len(), added, removed)
}

/// Whether a call runs a shell command.
pub fn is_command(tool: &Tool) -> bool {
    matches!(tool.name.as_str(), "Bash" | "run_command")
}

/// The short result a finished command's row shows on its right: the test runner's count
/// ("7 passed", "1 failed"), or for `git commit` the new commit's hash. None when the output has
/// neither, or the command went on in the background: its result holds at most the start of its output.
pub fn command_summary(tool: &Tool) -> Option<String> {
    if tool.background.is_some() { return None }
    let out = tool.result.as_deref()?;
    if let Some(s) = test_summary(out) { return Some(s) }
    let command = tool.input["command"].as_str().or(tool.input["CommandLine"].as_str()).unwrap_or("");
    if tool.is_error || !command.contains("git commit") { return None }
    commit_hash(out)
}

/// A test run's result from cargo's `test result:` lines (summed), pytest's closing line or jest's
/// `Tests:` line: "1 failed" when any failed, else "7 passed".
pub fn test_summary(out: &str) -> Option<String> {
    let (mut passed, mut failed, mut seen) = (0u64, 0u64, false);
    let count = |s: &str, word: &str| -> Option<u64> {
        let words: Vec<&str> = s.split(|c: char| c.is_whitespace() || c == ',' || c == ';').filter(|w| !w.is_empty()).collect();
        words.windows(2).find(|w| w[1] == word).and_then(|w| w[0].parse().ok())
    };
    for line in out.lines().map(str::trim) {
        let body = if let Some(rest) = line.strip_prefix("test result:") {
            rest
        } else if let Some(rest) = line.strip_prefix("Tests:") {
            rest
        } else if line.starts_with('=') && line.ends_with('=') && (line.contains(" passed") || line.contains(" failed")) && line.contains(" in ") {
            line.trim_matches(|c| c == '=' || c == ' ')
        } else {
            continue;
        };
        let (p, f) = (count(body, "passed"), count(body, "failed"));
        if p.is_none() && f.is_none() { continue }
        seen = true;
        passed += p.unwrap_or(0);
        failed += f.unwrap_or(0);
    }
    if !seen { return None }
    Some(if failed > 0 { format!("{failed} failed") } else { format!("{passed} passed") })
}

/// The commit `git commit` made, from its `[branch 3f9c2ab] subject` line.
pub fn commit_hash(out: &str) -> Option<String> {
    out.lines().find_map(|l| {
        let inner = l.trim().strip_prefix('[')?.split(']').next()?;
        let hash = inner.rsplit(' ').next()?;
        (hash.len() >= 7 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hash.to_string())
    })
}

/// The line of a failed command's output that says what went wrong: the last panic, else the last
/// line that reads as an error or failed assertion, else the last line. Claude Code's `Exit code`
/// line and cargo's closing "to rerun pass" hint are skipped.
pub fn error_excerpt(out: &str) -> Option<String> {
    let lines: Vec<&str> = out.lines().map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("Exit code") && !l.contains("to rerun pass")).collect();
    let errorish = |l: &&&str| {
        l.starts_with("E ") || l.contains("error") || l.contains("Error") || l.contains("FAILED")
            || l.contains("left:") || l.contains("assert") || l.contains("fatal:")
    };
    let line = lines.iter().rev().find(|l| l.contains("panicked"))
        .or_else(|| lines.iter().rev().find(errorish))
        .or(lines.last())?;
    Some(line.to_string())
}

/// A subagent call's step count: the calls it made.
pub fn subagent_steps(tool: &Tool) -> usize {
    if !is_agent_name(&tool.name) { return 0 }
    tool.children.iter().filter(|c| matches!(c, Item::Tool(_))).count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn tool(name: &str, input: Value, result: Option<&str>) -> Item {
        Item::Tool(Tool { id: String::new(), name: name.into(), input, result: result.map(String::from), stderr: String::new(), is_error: false,
            images: vec![], children: vec![], run: None, denied: None, patch: Value::Null, duration_ms: None, started: None, background: None, carried: false, waiting: false })
    }

    fn read(path: &str) -> Item { tool("Read", json!({"file_path": path}), Some("…")) }

    fn tools(items: &[Item], range: std::ops::Range<usize>) -> impl Iterator<Item = &Tool> {
        items[range].iter().filter_map(|i| match i { Item::Tool(t) => Some(t), _ => None })
    }

    #[test]
    fn consecutive_reads_and_searches_fold_into_one_row() {
        let items = vec![
            Item::User { text: "go".into(), images: vec![] },
            read("src/a.rs"),
            tool("Grep", json!({"pattern": "fn list"}), Some("")),
            read("src/b.rs"),
            tool("Glob", json!({"pattern": "tests/*.rs"}), Some("")),
            read("src/a.rs"),
            Item::Assistant { text: "ok".into(), summary: false },
            read("src/c.rs"),
        ];
        let slots = layout(&items);
        assert_eq!(slots[0], Slot::Single);
        assert_eq!(slots[1], Slot::Head { group: Group::Explore, end: 6 });
        assert!(slots[2..6].iter().all(|s| *s == Slot::Member { head: 1 }));
        assert_eq!(slots[7], Slot::Single, "a lone call stays a row of its own");
        assert_eq!(row_start(&slots, 4), 1);
        assert_eq!(explore_label(tools(&items, 1..6)), "2 files, 1 search, 1 glob");
    }

    #[test]
    fn edits_fold_with_line_totals_but_not_across_thinking_or_a_permission() {
        let edit = |path: &str, old: &str, new: &str| tool("Edit", json!({"file_path": path, "old_string": old, "new_string": new}), Some("ok"));
        let items = vec![
            tool("Write", json!({"file_path": "src/cursor.rs", "content": "a\nb\nc"}), Some("ok")),
            edit("src/db.rs", "x", "y\nz"),
            edit("src/db.rs", "p\nq", "r"),
            Item::Thinking { text: "hm".into() },
            edit("src/api.rs", "a", "b"),
            Item::Permission { request_id: "r".into(), tool: "Edit".into(), input: json!({}), suggestions: json!([]), options: json!([]), answer: Answer::Allowed },
            edit("src/api.rs", "a", "b"),
            read("src/api.rs"),
        ];
        let slots = layout(&items);
        assert_eq!(slots[0], Slot::Head { group: Group::Edit, end: 3 });
        assert_eq!(edit_totals(tools(&items, 0..3)), (2, 3 + 2 + 1, 1 + 2));
        assert_eq!(&slots[3..], &[Slot::Single; 5], "thinking, a permission and a change of kind end a run");
    }

    #[test]
    fn rail_holds_activity_and_leaves_out_messages_and_dividers() {
        assert!(on_rail(&read("a")));
        assert!(on_rail(&Item::Info("Resumed".into())));
        assert!(!on_rail(&Item::Assistant { text: "x".into(), summary: false }));
        assert!(!on_rail(&Item::Cleared));
        assert!(!on_rail(&Item::Message { from: crate::chat::Sender::Session("x".into()), text: "x".into(), at: None }));
        let withdrawn = Item::Question { request_id: "q".into(), input: json!({}), answer: Answer::Withdrawn, answers: json!({}), acp_prompt: false };
        assert!(!on_rail(&withdrawn) && hidden(&withdrawn));
    }

    #[test]
    fn the_running_call_is_the_latest_unanswered_one_since_claudes_message() {
        let bash = |cmd: &str, result: Option<&str>| tool("Bash", json!({"command": cmd}), result);
        let mut items = vec![bash("make", None), Item::Assistant { text: "next".into(), summary: false }, bash("ls", Some("")),
            bash("sleep 9", None), tool("Agent", json!({"description": "look"}), None)];
        assert_eq!(running_call(&items), Some(3), "a subagent's call is not it, nor one before claude's message");
        items[3] = bash("sleep 9", Some(""));
        assert_eq!(running_call(&items), None);
        assert_eq!(turn_running_call(&items), Some(0), "turn_running_call still finds an earlier unanswered call in the same turn");
        if let Item::Tool(t) = &mut items[0] {
            t.background = Some(crate::chat::Background::Running);
        }
        assert_eq!(turn_running_call(&items), None, "a backgrounded call moves to the background pill instead of the spinner");
        if let Item::Tool(t) = &mut items[0] {
            t.background = None;
        }
        items.insert(1, Item::User { text: "next turn".into(), images: vec![] });
        assert_eq!(turn_running_call(&items), None, "a new user message ends the previous turn's scope");
    }

    #[test]
    fn calls_wait_behind_an_unanswered_command() {
        let bash = |result| tool("Bash", json!({"command": "make"}), result);
        let waiting = |items: &[Item]| items.iter().map(|i| matches!(i, Item::Tool(t) if t.waiting)).collect::<Vec<_>>();
        let mut items = vec![read("a"), bash(None), tool("Read", json!({}), None), bash(None)];
        assert_eq!(mark_waiting(&mut items, Some(1)), Some(2));
        assert_eq!((waiting(&items), running_call(&items)), (vec![false, false, true, true], Some(1)));

        items[1] = bash(Some(""));
        assert_eq!(mark_waiting(&mut items, Some(9)), Some(2));
        assert_eq!(waiting(&items), [false; 4]);
        assert!(matches!(&items[2], Item::Tool(t) if t.started == Some(9)));

        let mut items = vec![tool("Read", json!({}), None), tool("Grep", json!({}), None), tool("Agent", json!({}), None), bash(None)];
        assert_eq!(mark_waiting(&mut items, None), None, "reads and subagents run beside other calls");
    }

    #[test]
    fn test_runner_results_read_as_counts() {
        let cargo_ok = "running 3 tests\ntest result: ok. 3 passed; 0 failed; 0 ignored\n\nrunning 4 tests\ntest result: ok. 4 passed; 0 failed; 0 ignored";
        assert_eq!(test_summary(cargo_ok).as_deref(), Some("7 passed"));
        let cargo_fail = "test result: FAILED. 6 passed; 1 failed; 0 ignored; 0 measured";
        assert_eq!(test_summary(cargo_fail).as_deref(), Some("1 failed"));
        assert_eq!(test_summary("===== 7 passed, 1 warning in 0.12s =====").as_deref(), Some("7 passed"));
        assert_eq!(test_summary("=========== 2 failed, 5 passed in 1.03s ===========").as_deref(), Some("2 failed"));
        assert_eq!(test_summary("Tests:       1 failed, 6 passed, 7 total").as_deref(), Some("1 failed"));
        assert_eq!(test_summary("Compiling foo\nFinished"), None);
    }

    #[test]
    fn a_commit_shows_its_hash_and_other_commands_nothing() {
        let Item::Tool(commit) = tool("Bash", json!({"command": "git commit -m 'Add x'"}),
            Some("[feature/cor-1631 3f9c2ab] Add x\n 2 files changed")) else { unreachable!() };
        assert_eq!(command_summary(&commit).as_deref(), Some("3f9c2ab"));
        let Item::Tool(ls) = tool("Bash", json!({"command": "ls"}), Some("[a 1234567] b")) else { unreachable!() };
        assert_eq!(command_summary(&ls), None);
    }

    #[test]
    fn failed_tests_excerpt_the_panic() {
        let out = "Exit code 101\n   Compiling api v0.1.0\nrunning 7 tests\ntest last_page_has_no_cursor ... FAILED\n\n\
            thread 'last_page_has_no_cursor' panicked at src/db/events.rs:70:5:\nassertion `left == right` failed\n  left: Some(..)\n right: None\n\n\
            test result: FAILED. 6 passed; 1 failed; 0 ignored\n\nerror: test failed, to rerun pass `--lib`";
        assert_eq!(error_excerpt(out).as_deref(), Some("thread 'last_page_has_no_cursor' panicked at src/db/events.rs:70:5:"));
        let pytest = "tests/test_x.py F\n\nE       assert 1 == 2\n\n========= short test summary info =========\nFAILED tests/test_x.py::test_y - assert 1 == 2\n===== 1 failed in 0.03s =====";
        assert_eq!(error_excerpt(pytest).as_deref(), Some("FAILED tests/test_x.py::test_y - assert 1 == 2"));
        assert_eq!(error_excerpt("Exit code 1\nno such thing\n").as_deref(), Some("no such thing"));
        assert_eq!(error_excerpt("Exit code 2"), None);
    }
}
