//! Turn and session change summaries, unified diff parsing, inline word-diff spans, and inline
//! review comment formatting. Pure Rust shared across server, desktop, and wasm32.

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::chat::{Item, Sender, Tool, Transcript, file_path, is_agent_name, parse_unified_diff};
use crate::timeline;

/// How many changed files of a repo a turn's summary and a diff list.
pub const MAX_FILES: usize = 2000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    #[default]
    Modified,
    Added,
    Deleted,
    Renamed,
}

impl FileStatus {
    pub fn short(self) -> &'static str {
        match self {
            Self::Modified => "M",
            Self::Added => "A",
            Self::Deleted => "D",
            Self::Renamed => "R",
        }
    }
}

/// Before/after git tree OIDs captured for one repository across a turn (or merged across a session).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoSnapshot {
    pub repo: String,
    pub before: String,
    pub after: String,
}

/// One changed file's summary counts, stored in a `turn_snapshot` line or derived from tool calls.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotFile {
    pub path: String,
    pub added: usize,
    pub removed: usize,
    #[serde(default)]
    pub status: FileStatus,
    #[serde(default)]
    pub binary: bool,
    /// The path a renamed file had before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
}

/// A git snapshot recorded by a bridge at the end of a turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnSnapshot {
    /// `Transcript::items.len()` when this snapshot was recorded.
    pub at_item: usize,
    pub repos: Vec<RepoSnapshot>,
    pub files: Vec<SnapshotFile>,
}

/// One unified diff hunk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHunk {
    pub old_start: Option<usize>,
    pub new_start: Option<usize>,
    /// Lines prefixed with `' '`, `'-'`, or `'+'`.
    pub lines: Vec<String>,
}

impl DiffHunk {
    pub fn old_count(&self) -> usize {
        self.lines.iter().filter(|l| l.starts_with(' ') || l.starts_with('-')).count()
    }

    pub fn new_count(&self) -> usize {
        self.lines.iter().filter(|l| l.starts_with(' ') || l.starts_with('+')).count()
    }

    pub fn added(&self) -> usize {
        self.lines.iter().filter(|l| l.starts_with('+')).count()
    }

    pub fn removed(&self) -> usize {
        self.lines.iter().filter(|l| l.starts_with('-')).count()
    }
}

/// Full diff data for one file in the Review pane.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFile {
    /// Absolute path on the session's machine.
    pub path: String,
    #[serde(default)]
    pub status: FileStatus,
    pub added: usize,
    pub removed: usize,
    #[serde(default)]
    pub binary: bool,
    /// The path a renamed file had before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub hunks: Vec<DiffHunk>,
    /// Total line count of the new version when known, so trailing unchanged lines can be expanded.
    #[serde(default)]
    pub new_total_lines: Option<usize>,
    /// Git repo root, snapshot tree OID, and repo-relative path when sourced from a git snapshot.
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub after_tree: Option<String>,
    #[serde(default)]
    pub repo_rel: Option<String>,
}

/// Summary of one turn in a chat transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnSummary {
    /// 0-based index among turns in the loaded transcript.
    pub index: usize,
    /// Item index range `[start, end)` in `Transcript::items`.
    pub start: usize,
    pub end: usize,
    /// Last non-hidden item in `start..end`, where the chat renders the turn summary card.
    pub anchor_item: usize,
    /// First non-empty line of the turn's user message, for the `For Turn` chip.
    pub prompt: String,
    pub finished: bool,
    pub repos: Vec<RepoSnapshot>,
    pub files: Vec<SnapshotFile>,
}

impl TurnSummary {
    pub fn totals(&self) -> (usize, usize, usize) {
        let added = self.files.iter().map(|f| f.added).sum();
        let removed = self.files.iter().map(|f| f.removed).sum();
        (self.files.len(), added, removed)
    }
}

/// Which side of a diff line an inline review comment attaches to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommentSide {
    Added,
    Removed,
    Context,
}

impl CommentSide {
    pub fn label(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Removed => "removed",
            Self::Context => "context",
        }
    }

    pub fn prefix(self) -> char {
        match self {
            Self::Added => '+',
            Self::Removed => '-',
            Self::Context => ' ',
        }
    }
}

/// A draft inline review comment pinned to a file and line in the Review pane.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewComment {
    pub id: String,
    pub path: String,
    pub display_path: String,
    /// 1-based line number (old line for `Removed`, new line for `Added`/`Context`).
    pub line: usize,
    pub side: CommentSide,
    pub code: String,
    pub body: String,
}

/// Formats draft review comments into a single markdown message for the agent.
pub fn format_comments(comments: &[ReviewComment]) -> String {
    let mut out = String::from("Review comments:\n");
    for c in comments {
        out.push_str(&format!("\n- `{}:{}` ({}):\n", c.display_path, c.line, c.side.label()));
        if !c.code.is_empty() {
            out.push_str(&format!("  ```\n  {}{}\n  ```\n", c.side.prefix(), c.code));
        }
        for line in c.body.trim().lines() {
            out.push_str("  ");
            out.push_str(line);
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}

/// Splits `transcript` into turns and computes each turn's changed files (merging git turn
/// snapshots with any non-git file-edit tool calls, including subagents).
pub fn turns(transcript: &Transcript) -> Vec<TurnSummary> {
    let items = &transcript.items;
    if items.is_empty() {
        return vec![];
    }

    let mut raw_turns: Vec<(usize, usize, String)> = Vec::new();
    let mut cur_start: Option<usize> = None;
    let mut cur_prompt = String::new();

    for (ix, item) in items.iter().enumerate() {
        match item {
            Item::User { text, .. } => {
                if let Some(start) = cur_start.take() {
                    raw_turns.push((start, ix, std::mem::take(&mut cur_prompt)));
                }
                cur_start = Some(ix);
                cur_prompt = first_line(text);
            }
            Item::Message { from: Sender::Terminal(_), text, .. } => {
                if let Some(start) = cur_start.take() {
                    raw_turns.push((start, ix, std::mem::take(&mut cur_prompt)));
                }
                cur_start = Some(ix);
                cur_prompt = first_line(text);
            }
            Item::Cleared | Item::Restarted => {
                if let Some(start) = cur_start.take() {
                    raw_turns.push((start, ix, std::mem::take(&mut cur_prompt)));
                }
            }
            _ => {
                if cur_start.is_none() {
                    cur_start = Some(ix);
                    cur_prompt.clear();
                }
            }
        }
    }
    if let Some(start) = cur_start {
        raw_turns.push((start, items.len(), cur_prompt));
    }

    let total_turns = raw_turns.len();
    let cwd = transcript.cwd.as_deref();
    let mut out = Vec::with_capacity(total_turns);

    for (index, (start, end, prompt)) in raw_turns.into_iter().enumerate() {
        let is_last = index + 1 == total_turns;
        let turn_snaps: Vec<&TurnSnapshot> = transcript
            .snapshots
            .iter()
            .filter(|s| s.at_item > start && s.at_item <= end)
            .collect();
        let finished = !is_last || transcript.turn_ended || !turn_snaps.is_empty();

        // Merge repo snapshots within this turn (first before -> last after).
        let mut repos: Vec<RepoSnapshot> = Vec::new();
        for snap in &turn_snaps {
            for r in &snap.repos {
                if let Some(existing) = repos.iter_mut().find(|e| e.repo == r.repo) {
                    existing.after = r.after.clone();
                } else {
                    repos.push(r.clone());
                }
            }
        }
        repos.retain(|r| r.before != r.after);

        // Files from git snapshots (latest entry per path wins within a turn).
        let mut files: Vec<SnapshotFile> = Vec::new();
        for snap in &turn_snaps {
            for f in &snap.files {
                if let Some(existing) = files.iter_mut().find(|e| e.path == f.path) {
                    *existing = f.clone();
                } else {
                    files.push(f.clone());
                }
            }
        }

        // Supplement with succeeded file-edit tool calls for files outside any snapshotted repo
        // (covers non-git files and older sessions without git snapshots).
        let mut tool_edits = Vec::new();
        collect_edit_tools(&items[start..end], &mut tool_edits);
        let mut extra_order: Vec<String> = Vec::new();
        let mut extra_stats: HashMap<String, (usize, usize, FileStatus)> = HashMap::new();
        for tool in tool_edits {
            let Some((raw_path, added, removed)) = tool_edit_counts(tool) else { continue };
            let resolved = resolve_path(raw_path, cwd);
            if repos.iter().any(|r| path_in_repo(&resolved, &r.repo)) {
                continue;
            }
            if files.iter().any(|f| f.path == resolved) {
                continue;
            }
            let status = if matches!(tool.name.as_str(), "Write" | "write_file" | "write_to_file") && removed == 0 {
                FileStatus::Added
            } else {
                FileStatus::Modified
            };
            if let Some(entry) = extra_stats.get_mut(&resolved) {
                entry.0 += added;
                entry.1 += removed;
            } else {
                extra_order.push(resolved.clone());
                extra_stats.insert(resolved, (added, removed, status));
            }
        }
        for path in extra_order {
            if let Some((added, removed, status)) = extra_stats.remove(&path) {
                files.push(SnapshotFile { path, added, removed, status, binary: false, old_path: None });
            }
        }

        let anchor_item = (start..end)
            .rev()
            .find(|&ix| !timeline::hidden(&items[ix]))
            .unwrap_or(end.saturating_sub(1));

        out.push(TurnSummary {
            index,
            start,
            end,
            anchor_item,
            prompt,
            finished,
            repos,
            files,
        });
    }

    out
}

/// Merges repo snapshots across all turns into net `(first_before, last_after)` per repository.
pub fn session_repos(turns: &[TurnSummary]) -> Vec<RepoSnapshot> {
    let mut out: Vec<RepoSnapshot> = Vec::new();
    for t in turns {
        for r in &t.repos {
            if let Some(existing) = out.iter_mut().find(|e| e.repo == r.repo) {
                existing.after = r.after.clone();
            } else {
                out.push(r.clone());
            }
        }
    }
    out.retain(|r| r.before != r.after);
    out
}

/// Builds `ReviewFile` entries from transcript tool calls in `range`, skipping files inside
/// `covered_repos` (pass `&[]` to include all tool edits as a fallback).
pub fn tool_review_files(
    transcript: &Transcript,
    range: Range<usize>,
    covered_repos: &[RepoSnapshot],
) -> Vec<ReviewFile> {
    let end = range.end.min(transcript.items.len());
    let start = range.start.min(end);
    let mut tools = Vec::new();
    collect_edit_tools(&transcript.items[start..end], &mut tools);

    let cwd = transcript.cwd.as_deref();
    let mut order: Vec<String> = Vec::new();
    let mut by_path: HashMap<String, ReviewFile> = HashMap::new();

    for tool in tools {
        let Some(raw_path) = file_path(&tool.input) else { continue };
        let path = resolve_path(raw_path, cwd);
        if covered_repos.iter().any(|r| path_in_repo(&path, &r.repo)) {
            continue;
        }
        let hunks = tool_hunks(tool);
        if hunks.is_empty() {
            continue;
        }
        let added: usize = hunks.iter().map(DiffHunk::added).sum();
        let removed: usize = hunks.iter().map(DiffHunk::removed).sum();
        let status = if matches!(tool.name.as_str(), "Write" | "write_file" | "write_to_file") && removed == 0 {
            FileStatus::Added
        } else {
            FileStatus::Modified
        };
        if let Some(existing) = by_path.get_mut(&path) {
            existing.added += added;
            existing.removed += removed;
            existing.hunks.extend(hunks);
        } else {
            order.push(path.clone());
            by_path.insert(
                path.clone(),
                ReviewFile {
                    path,
                    status,
                    added,
                    removed,
                    binary: false,
                    old_path: None,
                    hunks,
                    new_total_lines: None,
                    repo: None,
                    after_tree: None,
                    repo_rel: None,
                },
            );
        }
    }

    order.into_iter().filter_map(|p| by_path.remove(&p)).collect()
}

/// Extracts `DiffHunk`s from a file-editing tool call (`structuredPatch` when present, else input).
pub fn tool_hunks(tool: &Tool) -> Vec<DiffHunk> {
    let patch: Vec<DiffHunk> = tool
        .patch
        .as_array()
        .into_iter()
        .flatten()
        .map(|h| DiffHunk {
            old_start: h["oldStart"].as_u64().map(|n| n as usize),
            new_start: h["newStart"].as_u64().map(|n| n as usize),
            lines: h["lines"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|l| l.as_str())
                .map(String::from)
                .collect(),
        })
        .filter(|h| !h.lines.is_empty())
        .collect();
    if !patch.is_empty() {
        return patch;
    }
    input_hunks(&tool.name, &tool.input)
}

/// The hunks a file-editing call's input describes.
pub fn input_hunks(name: &str, input: &Value) -> Vec<DiffHunk> {
    let lines = |v: &Value, sign: char| -> Vec<String> {
        v.as_str().unwrap_or("").lines().map(|l| format!("{sign}{l}")).collect()
    };
    let replace = |e: &Value| DiffHunk {
        old_start: None,
        new_start: None,
        lines: [lines(&e["old_string"], '-'), lines(&e["new_string"], '+')].concat(),
    };
    let agy_replace = |e: &Value| DiffHunk {
        old_start: None,
        new_start: None,
        lines: [lines(&e["Target"], '-'), lines(&e["Replacement"], '+')].concat(),
    };
    let hunks = match name {
        "Edit" => vec![replace(input)],
        "MultiEdit" => input["edits"].as_array().into_iter().flatten().map(replace).collect(),
        "Write" => vec![DiffHunk { old_start: Some(0), new_start: Some(1), lines: lines(&input["content"], '+') }],
        "NotebookEdit" => vec![DiffHunk { old_start: None, new_start: None, lines: lines(&input["new_source"], '+') }],
        "edit_file" => match input["Edits"].as_array() {
            Some(edits) => edits.iter().map(agy_replace).collect(),
            None => vec![agy_replace(input)],
        },
        "write_file" | "write_to_file" => {
            vec![DiffHunk { old_start: Some(0), new_start: Some(1), lines: lines(&input["Content"], '+') }]
        }
        "apply_patch" => input["diff"]
            .as_str()
            .map(parse_unified_diff)
            .unwrap_or_default()
            .into_iter()
            .map(|h| DiffHunk {
                old_start: h["oldStart"].as_u64().map(|n| n as usize),
                new_start: h["newStart"].as_u64().map(|n| n as usize),
                lines: h["lines"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|l| l.as_str())
                    .map(String::from)
                    .collect(),
            })
            .collect(),
        _ => vec![],
    };
    hunks.into_iter().filter(|h| !h.lines.is_empty()).collect()
}

fn tool_edit_counts(tool: &Tool) -> Option<(&str, usize, usize)> {
    let path = file_path(&tool.input)?;
    let hunks = tool_hunks(tool);
    if !hunks.is_empty() {
        let added = hunks.iter().map(DiffHunk::added).sum();
        let removed = hunks.iter().map(DiffHunk::removed).sum();
        return Some((path, added, removed));
    }
    timeline::edit_stats(tool)
}

fn collect_edit_tools<'a>(items: &'a [Item], out: &mut Vec<&'a Tool>) {
    for item in items {
        let Item::Tool(t) = item else { continue };
        if is_agent_name(&t.name) {
            collect_edit_tools(&t.children, out);
        } else if t.result.is_some() && !t.is_error && timeline::group_of(t) == Some(timeline::Group::Edit) {
            out.push(t);
        }
    }
}

fn first_line(text: &str) -> String {
    text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").to_string()
}

fn resolve_path(raw: &str, cwd: Option<&Path>) -> String {
    let p = Path::new(raw);
    if p.is_absolute() {
        normalize_path(p)
    } else if let Some(cwd) = cwd {
        normalize_path(&cwd.join(p))
    } else {
        raw.to_string()
    }
}

fn normalize_path(path: &Path) -> String {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => { out.pop(); }
            other => out.push(other),
        }
    }
    out.to_string_lossy().into_owned()
}

pub fn path_in_repo(path: &str, repo: &str) -> bool {
    let repo = repo.trim_end_matches('/');
    path == repo || path.strip_prefix(repo).is_some_and(|rest| rest.starts_with('/'))
}

/// Parses `git diff` output (with git's default `a/` and `b/` prefixes and no colour) into
/// `ReviewFile` entries for `repo` at `after_tree`.
pub fn parse_git_diff(repo: &str, after_tree: &str, diff: &str) -> Vec<ReviewFile> {
    let repo_clean = repo.trim_end_matches('/');
    let mut files: Vec<ReviewFile> = Vec::new();
    let mut cur: Option<ReviewFile> = None;
    let mut cur_hunk: Option<DiffHunk> = None;

    let flush_hunk = |cur: &mut Option<ReviewFile>, hunk: &mut Option<DiffHunk>| {
        if let (Some(f), Some(h)) = (cur.as_mut(), hunk.take())
            && !h.lines.is_empty()
        {
            f.added += h.added();
            f.removed += h.removed();
            f.hunks.push(h);
        }
    };
    let flush_file = |cur: &mut Option<ReviewFile>, hunk: &mut Option<DiffHunk>, out: &mut Vec<ReviewFile>| {
        flush_hunk(cur, hunk);
        if let Some(f) = cur.take() {
            out.push(f);
        }
    };

    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush_file(&mut cur, &mut cur_hunk, &mut files);
            let rel = parse_diff_git_b_path(rest).unwrap_or_default();
            let full = format!("{repo_clean}/{rel}");
            cur = Some(ReviewFile {
                path: full,
                status: FileStatus::Modified,
                added: 0,
                removed: 0,
                binary: false,
                old_path: None,
                hunks: Vec::new(),
                new_total_lines: None,
                repo: Some(repo_clean.to_string()),
                after_tree: Some(after_tree.to_string()),
                repo_rel: Some(rel),
            });
            continue;
        }
        let Some(f) = cur.as_mut() else { continue };
        if cur_hunk.is_none() {
            if line.starts_with("new file mode ") {
                f.status = FileStatus::Added;
                continue;
            }
            if line.starts_with("deleted file mode ") {
                f.status = FileStatus::Deleted;
                continue;
            }
            if let Some(from) = line.strip_prefix("rename from ") {
                f.old_path = Some(format!("{repo_clean}/{}", unquote_git_path(from)));
                continue;
            }
            if let Some(to) = line.strip_prefix("rename to ") {
                let rel = unquote_git_path(to);
                f.status = FileStatus::Renamed;
                f.path = format!("{repo_clean}/{rel}");
                f.repo_rel = Some(rel);
                continue;
            }
            if line.starts_with("Binary files ") || line == "GIT binary patch" {
                f.binary = true;
                continue;
            }
            if let Some(to) = line.strip_prefix("+++ ")
                && to != "/dev/null"
            {
                // Git ends a path that has a space with a tab, and quotes one that has a tab itself.
                let unq = unquote_git_path(to.trim_end_matches('\t'));
                let rel = unq.strip_prefix("b/").unwrap_or(&unq).to_string();
                f.path = format!("{repo_clean}/{rel}");
                f.repo_rel = Some(rel);
                continue;
            }
        }
        if let Some(rest) = line.strip_prefix("@@ ")
            && let Some(header) = rest.split(" @@").next()
            && let Some((old_start, new_start)) = parse_hunk_starts(header)
        {
            flush_hunk(&mut cur, &mut cur_hunk);
            cur_hunk = Some(DiffHunk {
                old_start: Some(old_start),
                new_start: Some(new_start),
                lines: Vec::new(),
            });
            continue;
        }
        if let Some(h) = cur_hunk.as_mut() {
            if line.starts_with(' ') || line.starts_with('+') || line.starts_with('-') {
                h.lines.push(line.to_string());
            } else if line.starts_with('\\') {
                // "\ No newline at end of file"
                continue;
            }
        }
    }
    flush_file(&mut cur, &mut cur_hunk, &mut files);
    files
}

fn parse_hunk_starts(header: &str) -> Option<(usize, usize)> {
    let mut parts = header.split_whitespace();
    let old = parts.next()?.strip_prefix('-')?;
    let new = parts.next()?.strip_prefix('+')?;
    let old_start = old.split(',').next()?.parse().ok()?;
    let new_start = new.split(',').next()?.parse().ok()?;
    Some((old_start, new_start))
}

/// Extracts the `b/...` path from the remainder of a `diff --git a/... b/...` header.
fn parse_diff_git_b_path(rest: &str) -> Option<String> {
    if let Some(idx) = rest.rfind(" \"b/") {
        let quoted = &rest[idx + 1..];
        let unq = unquote_git_path(quoted);
        return Some(unq.strip_prefix("b/").unwrap_or(&unq).to_string());
    }
    if let Some(idx) = rest.rfind(" b/") {
        return Some(rest[idx + 3..].to_string());
    }
    None
}

/// Decodes git's C-quoted path (`"path/with \"spaces\""` or octal UTF-8 escapes) when quoted.
pub fn unquote_git_path(s: &str) -> String {
    let Some(inner) = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return s.to_string();
    };
    let mut bytes = Vec::with_capacity(inner.len());
    let mut chars = inner.bytes().peekable();
    while let Some(b) = chars.next() {
        if b != b'\\' {
            bytes.push(b);
            continue;
        }
        match chars.next() {
            Some(b'n') => bytes.push(b'\n'),
            Some(b't') => bytes.push(b'\t'),
            Some(b'r') => bytes.push(b'\r'),
            Some(b'\\') => bytes.push(b'\\'),
            Some(b'"') => bytes.push(b'"'),
            Some(d1 @ b'0'..=b'3') => {
                let mut val = d1 - b'0';
                for _ in 0..2 {
                    if let Some(&d @ b'0'..=b'7') = chars.peek() {
                        chars.next();
                        val = val * 8 + (d - b'0');
                    }
                }
                bytes.push(val);
            }
            Some(other) => bytes.push(other),
            None => break,
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Computes word/token-aligned byte ranges that differ between a paired removed line (`old`) and
/// added line (`new`), for inline diff highlighting. Returns empty ranges when lines are identical
/// or have no meaningful shared prefix/suffix (completely rewritten lines).
pub fn inline_diff_spans(old: &str, new: &str) -> (Option<Range<usize>>, Option<Range<usize>>) {
    if old == new || old.is_empty() || new.is_empty() {
        return (None, None);
    }
    let old_b = old.as_bytes();
    let new_b = new.as_bytes();

    // Common prefix in bytes, snapped back to a valid UTF-8 char boundary.
    let mut pre = old_b.iter().zip(new_b).take_while(|(a, b)| a == b).count();
    while pre > 0 && (!old.is_char_boundary(pre) || !new.is_char_boundary(pre)) {
        pre -= 1;
    }
    // Snap prefix back to a token boundary if we landed inside an alphanumeric word so e.g.
    // `100%` vs `40%` or `false` vs `true` highlights whole tokens rather than half a word.
    let pre = snap_back_word(old, pre);

    // Common suffix after `pre`.
    let old_rem = &old_b[pre..];
    let new_rem = &new_b[pre..];
    let mut suf = old_rem.iter().rev().zip(new_rem.iter().rev()).take_while(|(a, b)| a == b).count();
    while suf > 0 && (!old.is_char_boundary(old.len() - suf) || !new.is_char_boundary(new.len() - suf)) {
        suf -= 1;
    }
    let suf = snap_forward_word(old, old.len() - suf, new);

    let old_end = old.len().saturating_sub(suf).max(pre);
    let new_end = new.len().saturating_sub(suf).max(pre);

    // Skip inline highlight if almost nothing matched (both lines are completely different).
    let shared = pre + suf;
    let min_len = old.len().min(new.len());
    if shared == 0 || shared * 4 < min_len {
        return (None, None);
    }

    let old_span = (pre < old_end).then_some(pre..old_end);
    let new_span = (pre < new_end).then_some(pre..new_end);
    (old_span, new_span)
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn snap_back_word(s: &str, mut at: usize) -> usize {
    let bytes = s.as_bytes();
    if at < bytes.len() && is_word_byte(bytes[at]) {
        while at > 0 && is_word_byte(bytes[at - 1]) {
            at -= 1;
        }
    }
    at
}

fn snap_forward_word(old: &str, old_suf_start: usize, new: &str) -> usize {
    let ob = old.as_bytes();
    let nb = new.as_bytes();
    let mut suf = old.len() - old_suf_start;
    while suf > 0 {
        let oi = old.len() - suf;
        let ni = new.len() - suf;
        let mid_old = oi > 0 && is_word_byte(ob[oi - 1]) && is_word_byte(ob[oi]);
        let mid_new = ni > 0 && is_word_byte(nb[ni - 1]) && is_word_byte(nb[ni]);
        if mid_old || mid_new {
            suf -= 1;
        } else {
            break;
        }
    }
    suf
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_git_diff_with_modifications_additions_deletions_and_renames() {
        let diff = "\
diff --git a/src/a.rs b/src/a.rs
index 111..222 100644
--- a/src/a.rs
+++ b/src/a.rs
@@ -10,3 +10,4 @@ fn main() {
     let x = 1;
-    let y = 2;
+    let y = 3;
+    let z = 4;
 }
diff --git a/src/new.rs b/src/new.rs
new file mode 100644
--- /dev/null
+++ b/src/new.rs
@@ -0,0 +1,2 @@
+fn hi() {}
+fn bye() {}
diff --git a/src/old.rs b/src/old.rs
deleted file mode 100644
--- a/src/old.rs
+++ /dev/null
@@ -1,1 +0,0 @@
-gone
diff --git a/img.png b/img.png
Binary files a/img.png and b/img.png differ
diff --git a/with space.txt b/with space.txt
--- a/with space.txt\t
+++ b/with space.txt\t
@@ -1 +1 @@
-a
+b
diff --git a/from.rs b/to.rs
similarity index 100%
rename from from.rs
rename to to.rs
";
        let files = parse_git_diff("/repo", "abc123", diff);
        assert_eq!(files.len(), 6);
        assert_eq!((files[4].path.as_str(), files[4].repo_rel.as_deref()), ("/repo/with space.txt", Some("with space.txt")));
        assert_eq!((files[5].path.as_str(), files[5].old_path.as_deref()), ("/repo/to.rs", Some("/repo/from.rs")));
        assert_eq!(files[0].path, "/repo/src/a.rs");
        assert_eq!(files[0].status, FileStatus::Modified);
        assert_eq!((files[0].added, files[0].removed), (2, 1));
        assert_eq!(files[0].hunks[0].old_start, Some(10));
        assert_eq!(files[0].hunks[0].new_start, Some(10));
        assert_eq!(files[1].status, FileStatus::Added);
        assert_eq!((files[1].added, files[1].removed), (2, 0));
        assert_eq!(files[2].status, FileStatus::Deleted);
        assert_eq!((files[2].added, files[2].removed), (0, 1));
        assert!(files[3].binary);
    }

    #[test]
    fn inline_diff_highlights_changed_tokens() {
        let (o, n) = inline_diff_spans("crowd_density = 100%", "crowd_density = 40%");
        assert_eq!(o.map(|r| &"crowd_density = 100%"[r]), Some("100"));
        assert_eq!(n.map(|r| &"crowd_density = 40%"[r]), Some("40"));

        let (o, n) = inline_diff_spans(r#"  "allowTearing": false,"#, r#"  "allowTearing": true,"#);
        assert_eq!(o.map(|r| &r#"  "allowTearing": false,"#[r]), Some("false"));
        assert_eq!(n.map(|r| &r#"  "allowTearing": true,"#[r]), Some("true"));
    }

    #[test]
    fn turns_merge_git_snapshots_and_non_git_tool_edits() {
        let mut t = Transcript::new();
        t.add(&json!({"type": "system", "subtype": "init", "cwd": "/repo"}));
        t.add(&json!({"type": "user", "message": {"role": "user", "content": "change config"}}));
        t.add(&json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "t1", "name": "Edit", "input": {"file_path": "/repo/src/lib.rs", "old_string": "a", "new_string": "b"}},
            {"type": "tool_use", "id": "t2", "name": "Edit", "input": {"file_path": "/etc/other.json", "old_string": "false", "new_string": "true"}}
        ]}}));
        t.add(&json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": "ok"},
            {"type": "tool_result", "tool_use_id": "t2", "content": "ok"}
        ]}}));
        t.add(&json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "Done"}]}}));
        t.add(&json!({"type": "result", "subtype": "success", "is_error": false}));
        t.add(&json!({
            "type": "waddle",
            "event": "turn_snapshot",
            "repos": [{"repo": "/repo", "before": "aaa", "after": "bbb"}],
            "files": [{"path": "/repo/src/lib.rs", "added": 5, "removed": 2, "status": "modified"}]
        }));

        let list = turns(&t);
        assert_eq!(list.len(), 1);
        assert!(list[0].finished);
        assert_eq!(list[0].prompt, "change config");
        assert_eq!(list[0].files.len(), 2);
        assert_eq!(list[0].files[0].path, "/repo/src/lib.rs");
        assert_eq!((list[0].files[0].added, list[0].files[0].removed), (5, 2));
        assert_eq!(list[0].files[1].path, "/etc/other.json");
        assert_eq!((list[0].files[1].added, list[0].files[1].removed), (1, 1));
    }

    #[test]
    fn formats_review_comments_cleanly() {
        let out = format_comments(&[
            ReviewComment {
                id: "1".into(),
                path: "/repo/settings.ini".into(),
                display_path: "settings.ini".into(),
                line: 10,
                side: CommentSide::Removed,
                code: "crowd_density = 100%".into(),
                body: "Keep this at 80%".into(),
            },
        ]);
        assert!(out.contains("`settings.ini:10` (removed)"));
        assert!(out.contains("-crowd_density = 100%"));
        assert!(out.contains("Keep this at 80%"));
    }
}
