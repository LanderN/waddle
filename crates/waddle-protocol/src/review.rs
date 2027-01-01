//! Turn and session change summaries, unified diff parsing, inline word-diff spans, and inline
//! review comment formatting. Pure Rust shared across server, desktop, and wasm32.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::chat::{BASH_MODE, Item, Tool, Transcript, file_path, is_agent_name, parse_unified_diff};
use crate::timeline;

/// How many changed files of a repo a turn's summary and a diff list.
pub const MAX_FILES: usize = 2000;

/// How much of a file's diff is listed, and of all the diffs of a repo together.
pub const MAX_FILE_LINES: usize = 5000;
const MAX_FILE_BYTES: usize = 512 << 10;
const MAX_DIFF_BYTES: usize = 4 << 20;

/// How much of one line a diff shows, in characters: a minified file can be a single line.
const MAX_LINE_CHARS: usize = 2000;

/// `line`, cut to `MAX_LINE_CHARS`.
pub fn cut_line(line: &str) -> Cow<'_, str> {
    match line.char_indices().nth(MAX_LINE_CHARS) {
        Some((at, _)) => format!("{}… +{} characters", &line[..at], line[at..].chars().count()).into(),
        None => line.into(),
    }
}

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
    /// The repo was linked during the turn and has uncommitted changes that can be older.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub earlier: bool,
    /// The repo's git folder, which outlives a worktree that is removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_dir: Option<String>,
    /// The tree each turn began with and that tree with what the turn brought in by a rebase, pull
    /// or branch switch, for turns that did. A turn's `before` is the latter; a session's is its
    /// first turn's, and the diff takes it through each of these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moved: Vec<(String, String)>,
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
    /// How many changed files `files` or the trees leave out, over the snapshot's limits.
    pub omitted: usize,
    /// Git could not capture some repo, or not in time.
    pub unrecorded: bool,
    /// The symlinks a tool call's path can go through to a file in a repo, as (link, real path).
    pub links: Vec<(String, String)>,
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

    /// Line `n` of `side`; a context line goes by its new number.
    pub fn line_at(&self, n: usize, side: CommentSide) -> Option<&str> {
        let (start, other) = if side == CommentSide::Removed { (self.old_start?, '+') } else { (self.new_start?, '-') };
        self.lines.iter().filter(|l| !l.starts_with(other)).nth(n.checked_sub(start)?)?.strip_prefix(side.prefix())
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
    /// `hunks` leaves out lines over the limits; `added` and `removed` count them.
    #[serde(default)]
    pub cut: bool,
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

/// The diffs of a turn's or session's git snapshots.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewDiff {
    pub files: Vec<ReviewFile>,
    /// The repos whose snapshots can't be read.
    #[serde(default)]
    pub unread: Vec<String>,
}

/// What a file's hunks can still take in.
struct Room {
    lines: usize,
    bytes: usize,
}

impl Room {
    /// Whether `line` fits; once one didn't, no later one does.
    fn take(&mut self, line: &str) -> bool {
        if self.lines == 0 || line.len() > self.bytes {
            self.lines = 0;
            return false;
        }
        self.lines -= 1;
        self.bytes -= line.len();
        true
    }
}

/// Summary of one turn in a chat transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnSummary {
    /// Names the turn in any window's copy of the transcript, whatever part of it is loaded (see
    /// `find_turn`): its first message's uuid, else the id of its last tool call or snapshot.
    pub id: String,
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
    /// How many changed files `files` or the diff leaves out (see `TurnSnapshot::omitted`).
    pub omitted: usize,
    /// See `TurnSnapshot::unrecorded`.
    pub unrecorded: bool,
}

impl TurnSummary {
    pub fn totals(&self) -> (usize, usize, usize) {
        let added = self.files.iter().map(|f| f.added).sum();
        let removed = self.files.iter().map(|f| f.removed).sum();
        (self.files.len(), added, removed)
    }

    /// Whether the turn changed files, listed or not, or can have.
    pub fn changed(&self) -> bool {
        !self.files.is_empty() || self.omitted > 0 || self.unrecorded
    }
}

/// Says that git could not capture some repo of a turn.
pub const UNRECORDED: &str = "Git snapshot failed · changes made by commands may be missing";

/// Says which of `repos` list changes that can be older than the first of their turns.
pub fn earlier_notice(repos: &[RepoSnapshot]) -> Option<String> {
    repo_notice("May include earlier changes", repos.iter().filter(|r| r.earlier).map(|r| r.repo.as_str()))
}

/// `files` by the folder of the repo they are in, in the order the repos come up; those outside
/// `repos` last.
pub fn by_repo<'a>(files: &'a [SnapshotFile], repos: &'a [RepoSnapshot]) -> Vec<(Option<&'a str>, Vec<&'a SnapshotFile>)> {
    let mut groups: Vec<(Option<&str>, Vec<&SnapshotFile>)> = vec![];
    for f in files {
        let repo = repos.iter().map(|r| r.repo.as_str()).filter(|r| Path::new(&f.path).starts_with(r)).max_by_key(|r| r.len());
        match groups.iter_mut().find(|g| g.0 == repo) {
            Some(g) => g.1.push(f),
            None => groups.push((repo, vec![f])),
        }
    }
    groups.sort_by_key(|g| g.0.is_none());
    groups
}

/// `text` with the folder names of `repos`, if any.
pub fn repo_notice<'a>(text: &str, repos: impl Iterator<Item = &'a str>) -> Option<String> {
    let names: Vec<&str> = repos.map(|r| r.rsplit('/').next().unwrap_or(r)).collect();
    (!names.is_empty()).then(|| format!("{text} · {}", names.join(", ")))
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
    /// The turn whose diff it was written on, by `TurnSummary::id`, or the full session's.
    pub turn: Option<String>,
}

/// Formats draft review comments into a single markdown message for the agent.
pub fn format_comments(comments: &[ReviewComment]) -> String {
    let mut out = String::from("Review comments:\n");
    for c in comments {
        out.push_str(&format!("\n- `{}:{}` ({}):\n", c.display_path, c.line, c.side.label()));
        if !c.code.is_empty() {
            // Longer than any fence in the code.
            let ticks = c.code.split(|ch| ch != '`').map(str::len).max().unwrap_or(0);
            let fence = "`".repeat(3.max(ticks + 1));
            out.push_str(&format!("  {fence}\n  {}{}\n  {fence}\n", c.side.prefix(), c.code));
        }
        for line in c.body.trim().lines() {
            out.push_str("  ");
            out.push_str(line);
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}

/// Splits `transcript` into turns (see `Transcript::turn_starts`) and computes each turn's changed
/// files: git's turn snapshots, and the tool calls that edited a file those don't list.
pub fn turns(transcript: &Transcript) -> Vec<TurnSummary> {
    let items = &transcript.items;
    let mut starts = transcript.turn_starts.iter().peekable();
    // Each turn's items, its message's uuid and its prompt.
    let mut raw_turns: Vec<(usize, usize, Option<&str>, String)> = Vec::new();
    let mut open: Option<(usize, Option<&str>, String)> = None;
    for (ix, item) in items.iter().enumerate() {
        let start = starts.next_if(|(at, _)| *at == ix);
        let ends = start.is_some() || matches!(item, Item::Cleared | Item::Restarted);
        if ends && let Some((start, id, prompt)) = open.take() {
            raw_turns.push((start, ix, id, prompt));
        }
        match (start, item) {
            (Some((_, id)), Item::User { text, .. } | Item::Message { text, .. }) => open = Some((ix, id.as_deref(), first_line(text))),
            _ if !ends && open.is_none() => open = Some((ix, None, String::new())),
            _ => {}
        }
    }
    if let Some((start, id, prompt)) = open {
        raw_turns.push((start, items.len(), id, prompt));
    }

    let total_turns = raw_turns.len();
    let edits = edits(transcript);
    let mut out = Vec::with_capacity(total_turns);
    for (index, (start, end, id, prompt)) in raw_turns.into_iter().enumerate() {
        let finished = index + 1 < total_turns || !transcript.turn_open;
        let snaps = || transcript.snapshots.iter().filter(|s| s.at_item > start && s.at_item <= end);
        let repos = merge_repos(snaps().flat_map(|s| &s.repos));

        // A turn has several snapshots when claude goes on by itself after a subagent's report:
        // each lists what changed since the one before.
        let mut files: Vec<SnapshotFile> = Vec::new();
        let mut at: HashMap<&str, usize> = HashMap::new();
        for f in snaps().flat_map(|s| &s.files) {
            match at.get(f.path.as_str()) {
                Some(&i) => {
                    let known = &mut files[i];
                    known.added += f.added;
                    known.removed += f.removed;
                    known.binary |= f.binary;
                    if known.status == FileStatus::Modified || f.status == FileStatus::Deleted { known.status = f.status }
                }
                None => {
                    at.insert(&f.path, files.len());
                    files.push(f.clone());
                }
            }
        }

        let listed: HashSet<String> = files.iter().flat_map(|f| [Some(f.path.clone()), f.old_path.clone()]).flatten().collect();
        let mut extra: HashMap<&str, usize> = HashMap::new();
        for e in in_range(&edits, start..end).filter(|e| !listed.contains(&e.path)) {
            let Some((added, removed)) = tool_edit_counts(e.tool) else { continue };
            match extra.get(e.path.as_str()) {
                Some(&i) => {
                    files[i].added += added;
                    files[i].removed += removed;
                }
                None => {
                    extra.insert(&e.path, files.len());
                    files.push(SnapshotFile { path: e.path.clone(), added, removed, status: edit_status(e.tool, removed), binary: false, old_path: None });
                }
            }
        }

        let anchor_item = (start..end)
            .rev()
            .find(|&ix| !timeline::hidden(&items[ix]))
            .unwrap_or(end.saturating_sub(1));
        let id = id.map(String::from)
            .or_else(|| items[start..end].iter().rev().find_map(tool_id).map(String::from))
            .or_else(|| repos.last().map(|r| r.after.clone()))
            .unwrap_or_default();
        let omitted = snaps().map(|s| s.omitted).sum();
        let unrecorded = snaps().any(|s| s.unrecorded);
        out.push(TurnSummary { id, index, start, end, anchor_item, prompt, finished, repos, files, omitted, unrecorded });
    }
    out
}

fn tool_id(item: &Item) -> Option<&str> {
    match item {
        Item::Tool(t) if t.id != BASH_MODE && !t.id.is_empty() => Some(&t.id),
        _ => None,
    }
}

/// The turn of `transcript` that `id` names, also when `id` comes from a copy of it that starts
/// halfway the turn.
pub fn find_turn<'a>(transcript: &Transcript, turns: &'a [TurnSummary], id: &str) -> Option<&'a TurnSummary> {
    turns.iter().find(|t| t.id == id)
        .or_else(|| turns.iter().find(|t| transcript.items[t.start..t.end].iter().any(|i| tool_id(i) == Some(id))))
        .or_else(|| turns.iter().find(|t| t.repos.iter().any(|r| r.after == id)))
}

/// Each repo's net range: its first `before` to its last `after`, unless those are the same and
/// nothing was brought in.
fn merge_repos<'a>(repos: impl Iterator<Item = &'a RepoSnapshot>) -> Vec<RepoSnapshot> {
    let mut out: Vec<RepoSnapshot> = Vec::new();
    for r in repos {
        match out.iter_mut().find(|e| e.repo == r.repo) {
            Some(known) => {
                known.after = r.after.clone();
                known.moved.extend(r.moved.iter().cloned());
            }
            None => out.push(r.clone()),
        }
    }
    out.retain(|r| r.before != r.after || !r.moved.is_empty());
    out
}

/// Merges repo snapshots across all turns into net `(first_before, last_after)` per repository.
pub fn session_repos(turns: &[TurnSummary]) -> Vec<RepoSnapshot> {
    merge_repos(turns.iter().flat_map(|t| &t.repos))
}

/// A tool call that edited a file.
struct Edit<'a> {
    /// The item the main chat was at when the call was made: a subagent goes on under its Agent
    /// call while later turns run.
    at: usize,
    path: String,
    tool: &'a Tool,
}

/// The succeeded file edits of `transcript`, subagents' included, by `at`.
fn edits(transcript: &Transcript) -> Vec<Edit<'_>> {
    fn collect<'a>(transcript: &'a Transcript, ix: usize, items: &'a [Item], out: &mut Vec<Edit<'a>>) {
        for item in items {
            let Item::Tool(tool) = item else { continue };
            if is_agent_name(&tool.name) {
                collect(transcript, ix, &tool.children, out);
            } else if tool.result.is_some() && !tool.is_error && timeline::group_of(tool) == Some(timeline::Group::Edit)
                && let Some(path) = file_path(&tool.input)
            {
                let at = transcript.child_at.get(&tool.id).map_or(ix, |&at| at.max(ix));
                out.push(Edit { at, path: resolve_path(path, transcript.cwd.as_deref(), links_at(transcript, at)), tool });
            }
        }
    }
    let mut out = Vec::new();
    for (ix, item) in transcript.items.iter().enumerate() {
        collect(transcript, ix, std::slice::from_ref(item), &mut out);
    }
    out.sort_by_key(|e| e.at);
    out
}

/// The links at item `ix`: those of the snapshot that ends its turn, else of the last one.
fn links_at(transcript: &Transcript, ix: usize) -> &[(String, String)] {
    let snaps = &transcript.snapshots;
    snaps.get(snaps.partition_point(|s| s.at_item <= ix)).or(snaps.last()).map_or(&[], |s| &s.links)
}

fn in_range<'a, 'b>(edits: &'b [Edit<'a>], range: Range<usize>) -> impl Iterator<Item = &'b Edit<'a>> {
    let from = edits.partition_point(|e| e.at < range.start);
    edits[from..].iter().take_while(move |e| e.at < range.end)
}

fn edit_status(tool: &Tool, removed: usize) -> FileStatus {
    if matches!(tool.name.as_str(), "Write" | "write_file" | "write_to_file") && removed == 0 {
        FileStatus::Added
    } else {
        FileStatus::Modified
    }
}

/// Builds `ReviewFile` entries from the file-edit tool calls in `range`.
pub fn tool_review_files(transcript: &Transcript, range: Range<usize>) -> Vec<ReviewFile> {
    let edits = edits(transcript);
    let mut out: Vec<ReviewFile> = Vec::new();
    let mut at: HashMap<&str, usize> = HashMap::new();
    for e in in_range(&edits, range) {
        let hunks = tool_hunks(e.tool);
        if hunks.is_empty() {
            continue;
        }
        let added: usize = hunks.iter().map(DiffHunk::added).sum();
        let removed: usize = hunks.iter().map(DiffHunk::removed).sum();
        if let Some(&i) = at.get(e.path.as_str()) {
            out[i].added += added;
            out[i].removed += removed;
            out[i].hunks.extend(hunks);
        } else {
            at.insert(&e.path, out.len());
            out.push(ReviewFile {
                path: e.path.clone(),
                status: edit_status(e.tool, removed),
                added,
                removed,
                binary: false,
                old_path: None,
                hunks,
                cut: false,
                new_total_lines: None,
                repo: None,
                after_tree: None,
                repo_rel: None,
            });
        }
    }
    for f in &mut out {
        let mut room = Room { lines: MAX_FILE_LINES, bytes: MAX_FILE_BYTES };
        for h in &mut f.hunks { h.lines.retain(|l| room.take(l) || { f.cut = true; false }) }
        f.hunks.retain(|h| !h.lines.is_empty());
    }
    out
}

/// Git's files, then the tool calls' files that git doesn't list: those outside a repo, ignored,
/// in a submodule or over the snapshot's limits, or all of them when the snapshot is gone.
pub fn merge_files(mut git: Vec<ReviewFile>, tools: Vec<ReviewFile>) -> Vec<ReviewFile> {
    let listed: HashSet<String> = git.iter().flat_map(|f| [Some(f.path.clone()), f.old_path.clone()]).flatten().collect();
    git.extend(tools.into_iter().filter(|f| !listed.contains(&f.path)));
    git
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

fn tool_edit_counts(tool: &Tool) -> Option<(usize, usize)> {
    let hunks = tool_hunks(tool);
    if !hunks.is_empty() {
        let added = hunks.iter().map(DiffHunk::added).sum();
        let removed = hunks.iter().map(DiffHunk::removed).sum();
        return Some((added, removed));
    }
    timeline::edit_stats(tool).map(|(_, added, removed)| (added, removed))
}

fn first_line(text: &str) -> String {
    text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").to_string()
}

fn resolve_path(raw: &str, cwd: Option<&Path>, links: &[(String, String)]) -> String {
    let p = Path::new(raw);
    let mut path = if p.is_absolute() {
        normalize_path(p)
    } else if let Some(cwd) = cwd {
        normalize_path(&cwd.join(p))
    } else {
        return raw.to_string();
    };
    // A real path goes through no link, so each link applies at most once.
    for _ in links {
        let link = links.iter().filter(|(link, _)| Path::new(&path).starts_with(link)).max_by_key(|(link, _)| link.len());
        let Some((link, real)) = link else { break };
        path = format!("{real}{}", &path[link.len()..]);
    }
    path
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

/// Parses the lines of `git diff` (with git's default `a/` and `b/` prefixes and no colour) into
/// `ReviewFile` entries for `repo` at `after_tree`: the first `MAX_FILES` files, and of those what
/// fits the limits.
pub fn parse_git_diff(repo: &str, after_tree: &str, diff: impl IntoIterator<Item = String>) -> Vec<ReviewFile> {
    let repo_clean = repo.trim_end_matches('/');
    let mut files: Vec<ReviewFile> = Vec::new();
    let mut cur: Option<ReviewFile> = None;
    let mut cur_hunk: Option<DiffHunk> = None;
    let mut left = MAX_DIFF_BYTES;
    let mut room = Room { lines: 0, bytes: 0 };

    let flush_hunk = |cur: &mut Option<ReviewFile>, hunk: &mut Option<DiffHunk>| {
        if let (Some(f), Some(h)) = (cur.as_mut(), hunk.take())
            && !h.lines.is_empty()
        {
            f.hunks.push(h);
        }
    };
    let flush_file = |cur: &mut Option<ReviewFile>, hunk: &mut Option<DiffHunk>, out: &mut Vec<ReviewFile>| {
        flush_hunk(cur, hunk);
        if let Some(f) = cur.take() {
            out.push(f);
        }
    };

    for line in diff {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush_file(&mut cur, &mut cur_hunk, &mut files);
            if files.len() == MAX_FILES { return files }
            room = Room { lines: MAX_FILE_LINES, bytes: MAX_FILE_BYTES.min(left) };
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
                cut: false,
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
            match line.as_bytes().first() {
                Some(b'+') => f.added += 1,
                Some(b'-') => f.removed += 1,
                Some(b' ') => {}
                // "\ No newline at end of file"
                _ => continue,
            }
            if room.take(&line) {
                left -= line.len();
                h.lines.push(line);
            } else {
                f.cut = true;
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
    fn files_group_by_the_innermost_repo_they_are_in() {
        let file = |path: &str| SnapshotFile { path: path.into(), added: 1, removed: 0, status: FileStatus::Modified, binary: false, old_path: None };
        let repo = |path: &str| RepoSnapshot { repo: path.into(), before: "a".into(), after: "b".into(), earlier: false, git_dir: None, moved: vec![] };
        let files = ["/tmp/x", "/w/b/1", "/w/a/1", "/w/b/sub/1", "/w/b2/1", "/w/b/2"].map(file);
        let repos = ["/w/a", "/w/b", "/w/b/sub"].map(repo);
        let groups: Vec<_> = by_repo(&files, &repos).into_iter().map(|(r, f)| (r, f.iter().map(|f| f.path.as_str()).collect::<Vec<_>>())).collect();
        assert_eq!(groups, [
            (Some("/w/b"), vec!["/w/b/1", "/w/b/2"]),
            (Some("/w/a"), vec!["/w/a/1"]),
            (Some("/w/b/sub"), vec!["/w/b/sub/1"]),
            (None, vec!["/tmp/x", "/w/b2/1"]),
        ]);
    }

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
        let files = parse_git_diff("/repo", "abc123", diff.lines().map(String::from));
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
    fn a_diff_over_the_limits_is_cut_with_its_files_and_counts_kept() {
        let file = |name: &str, lines: usize, len: usize| {
            let text = format!("+{}", "x".repeat(len - 1));
            [format!("diff --git a/{name} b/{name}"), format!("@@ -0,0 +1,{lines} @@")].into_iter().chain(std::iter::repeat_n(text, lines)).collect::<Vec<_>>()
        };
        let mut diff = [file("lines", MAX_FILE_LINES + 1, 10), file("bytes", 3, MAX_FILE_BYTES / 2)].concat();
        for i in 0..8 { diff.extend(file(&format!("full{i}"), 1, MAX_FILE_BYTES)) }
        diff.extend(file("small", 1, 10));
        let files = parse_git_diff("/repo", "abc", diff);
        let shown: Vec<_> = files.iter().map(|f| (f.added, f.hunks.iter().map(|h| h.lines.len()).sum::<usize>(), f.cut)).collect();
        assert_eq!(shown[..3], [(MAX_FILE_LINES + 1, MAX_FILE_LINES, true), (3, 2, true), (1, 1, false)]);
        assert_eq!(shown[9..], [(1, 0, true), (1, 1, false)], "over the repo's limit");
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

    fn user(uuid: &str, text: &str) -> Value {
        json!({"type": "user", "uuid": uuid, "isReplay": true, "message": {"role": "user", "content": text}})
    }

    /// A succeeded Edit of one line, by the main chat or a subagent.
    fn edit(id: &str, path: &str, parent: Option<&str>) -> [Value; 2] {
        [json!({"type": "assistant", "parent_tool_use_id": parent, "message": {"content": [
            {"type": "tool_use", "id": id, "name": "Edit", "input": {"file_path": path, "old_string": "a", "new_string": "b"}}]}}),
        json!({"type": "user", "parent_tool_use_id": parent, "message": {"content": [{"type": "tool_result", "tool_use_id": id, "content": "ok"}]}})]
    }

    fn result() -> Value {
        json!({"type": "result", "subtype": "success", "is_error": false})
    }

    fn snapshot(before: &str, after: &str, files: &[(&str, usize)]) -> Value {
        let files: Vec<Value> = files.iter().map(|(p, n)| json!({"path": p, "added": n, "removed": 0, "status": "modified"})).collect();
        json!({"type": "waddle", "event": "turn_snapshot", "repos": [{"repo": "/repo", "before": before, "after": after}], "files": files,
            "links": [["/task/repo", "/repo"], ["/tmp", "/private/tmp"]]})
    }

    fn transcript(lines: impl IntoIterator<Item = Value>) -> Transcript {
        let mut t = Transcript::new();
        for l in lines { t.add(&l) }
        t
    }

    fn paths(t: &TurnSummary) -> Vec<(&str, usize)> {
        t.files.iter().map(|f| (f.path.as_str(), f.added)).collect()
    }

    #[test]
    fn a_turn_lists_gits_files_and_the_tool_edits_git_does_not() {
        let mut lines = vec![json!({"type": "system", "subtype": "init", "cwd": "/task"}), user("u1", "change config")];
        lines.extend(edit("t1", "repo/src/lib.rs", None));
        lines.extend(edit("t2", "/etc/other.json", None));
        lines.extend(edit("t3", "/task/repo/.env", None));
        lines.extend(edit("t4", "/tmp/x", None));
        lines.extend([result(), snapshot("aaa", "bbb", &[("/repo/src/lib.rs", 5)])]);
        let t = transcript(lines);
        let list = turns(&t);
        assert_eq!(list.len(), 1);
        assert!(list[0].finished);
        assert_eq!((list[0].id.as_str(), list[0].prompt.as_str()), ("u1", "change config"));
        assert_eq!(paths(&list[0]), [("/repo/src/lib.rs", 5), ("/etc/other.json", 1), ("/repo/.env", 1), ("/private/tmp/x", 1)]);

        let git = ReviewFile { path: "/repo/src/new.rs".into(), old_path: Some("/repo/src/lib.rs".into()), repo: Some("/repo".into()),
            ..tool_review_files(&t, 0..t.items.len()).remove(0) };
        let merged = merge_files(vec![git], tool_review_files(&t, 0..t.items.len()));
        assert_eq!(merged.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["/repo/src/new.rs", "/etc/other.json", "/repo/.env", "/private/tmp/x"]);
    }

    #[test]
    fn a_sessions_range_keeps_what_each_turn_brought_in() {
        let repo = |before: &str, after: &str, moved: &[(&str, &str)]| RepoSnapshot { repo: "/repo".into(), before: before.into(), after: after.into(),
            earlier: false, git_dir: None, moved: moved.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect() };
        // The middle turn only pulled.
        let turns = [repo("1", "2", &[]), repo("3", "3", &[("2", "3")]), repo("5", "6", &[("4", "5")])];
        assert_eq!(merge_repos(turns.iter()), [repo("1", "6", &[("2", "3"), ("4", "5")])]);
        assert!(merge_repos([repo("1", "2", &[]), repo("2", "1", &[])].iter()).is_empty());
    }

    #[test]
    fn a_turn_lasts_until_its_subagents_end_and_takes_in_steering_messages() {
        let task = |sub: &str| json!({"type": "system", "subtype": format!("task_{sub}"), "task_id": "k", "tool_use_id": "a", "task_type": "local_agent"});
        let mut lines = vec![user("u1", "go")];
        lines.extend(edit("t1", "/repo/a", None));
        lines.push(user("u2", "also this"));
        lines.push(json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "a", "name": "Agent", "input": {}}]}}));
        lines.extend([task("started"), result(), user("u3", "and that"), result()]);
        let mut t = transcript(lines);
        assert_eq!(turns(&t).iter().map(|t| (t.id.as_str(), t.finished)).collect::<Vec<_>>(), [("u1", false)]);

        for l in edit("s1", "/repo/b", Some("a")) { t.add(&l) }
        t.add(&task("notification"));
        assert!(turns(&t)[0].finished);
        t.add(&snapshot("1", "2", &[("/repo/a", 1), ("/repo/b", 1)]));
        // claude goes on by itself on the report.
        for l in edit("t2", "/repo/b", None) { t.add(&l) }
        t.add(&result());
        t.add(&snapshot("2", "3", &[("/repo/b", 1)]));
        t.add(&json!({"type": "waddle", "event": "turn_snapshot", "unrecorded": true}));
        let list = turns(&t);
        assert_eq!((list.len(), list[0].unrecorded), (1, true));
        assert_eq!(paths(&list[0]), [("/repo/a", 1), ("/repo/b", 2)]);
        assert_eq!((list[0].repos[0].before.as_str(), list[0].repos[0].after.as_str()), ("1", "3"));

        // A subagent resumed in a later turn edits for that one.
        t.add(&user("u4", "resume it"));
        t.add(&task("started"));
        for l in edit("s2", "/etc/c", Some("a")) { t.add(&l) }
        t.add(&result());
        t.add(&task("notification"));
        let list = turns(&t);
        assert_eq!(list.len(), 2);
        assert_eq!((list[1].id.as_str(), paths(&list[1])), ("u4", vec![("/etc/c", 1)]));

        // Turns from claude's own CLI have no result.
        let t = transcript(["x", "y"].map(|u| json!({"type": "user", "uuid": u, "message": {"content": u}})));
        assert_eq!(turns(&t).len(), 2);
    }

    #[test]
    fn a_turns_id_finds_it_in_a_longer_copy_of_the_transcript() {
        let mut lines = vec![user("u1", "first"), result(), user("u2", "second")];
        lines.extend(edit("t1", "/repo/a", None));
        lines.extend(edit("t2", "/repo/a", None));
        lines.extend([result(), user("u3", "third"), result()]);
        let whole = transcript(lines.clone());
        let list = turns(&whole);
        for cut in 2..=4 {
            let tail = transcript(lines[cut..].to_vec());
            let id = turns(&tail)[0].id.clone();
            assert_eq!(find_turn(&whole, &list, &id).map(|t| t.prompt.as_str()), Some("second"), "cut at line {cut}");
        }
        assert_eq!(find_turn(&whole, &list, "none"), None);
    }

    #[test]
    fn a_hunk_finds_its_lines_by_number_and_side() {
        let hunk = DiffHunk { old_start: Some(4), new_start: Some(6), lines: [" a", "-b", "-c", "+d", " e"].map(String::from).to_vec() };
        let at = |n, side| hunk.line_at(n, side);
        assert_eq!((at(5, CommentSide::Removed), at(6, CommentSide::Removed)), (Some("b"), Some("c")));
        assert_eq!((at(7, CommentSide::Added), at(8, CommentSide::Context), at(5, CommentSide::Context)), (Some("d"), Some("e"), None));
        assert_eq!(at(8, CommentSide::Added), None, "a context line is not an added one");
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
                turn: None,
            },
        ]);
        assert!(out.contains("`settings.ini:10` (removed)"));
        assert!(out.contains("-crowd_density = 100%"));
        assert!(out.contains("Keep this at 80%"));
    }
}
