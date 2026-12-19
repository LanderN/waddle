//! Git tree snapshots at turn boundaries and server-side diff / context-line loading.
//!
//! Snapshots write into a temporary `GIT_INDEX_FILE` with `GIT_OPTIONAL_LOCKS=0`, so the
//! repository's real index, working tree, branches, and `git status` are never touched.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};
use waddle_protocol::review::{FileStatus, RepoSnapshot, ReviewFile, SnapshotFile, parse_git_diff};

/// Git's well-known empty tree OID (used as `before` for a brand-new repo with no commits).
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Maximum lines returned by a single `read_lines` context expansion request.
const MAX_READ_LINES: usize = 1000;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Tracks git tree snapshots across a single turn in a bridge process.
pub struct TurnTracker {
    task: Option<PathBuf>,
    cwd: PathBuf,
    before: Option<HashMap<PathBuf, String>>,
}

impl TurnTracker {
    pub fn new(task: Option<PathBuf>, cwd: PathBuf) -> Self {
        Self { task, cwd, before: None }
    }

    /// Captures the pre-turn tree of every discovered repo if not already captured for the
    /// current turn.
    pub fn begin(&mut self) {
        if self.before.is_some() {
            return;
        }
        let mut map = HashMap::new();
        for repo in discover_repos(self.task.as_deref(), &self.cwd) {
            if let Some(tree) = capture_tree(&repo) {
                map.insert(repo, tree);
            }
        }
        self.before = Some(map);
    }

    /// Captures post-turn trees and returns a `waddle` `turn_snapshot` JSONL event if at least one
    /// repo changed during the turn.
    pub fn finish(&mut self) -> Option<Value> {
        let before = self.before.take()?;
        let mut repos = Vec::new();
        let mut files = Vec::new();

        for repo in discover_repos(self.task.as_deref(), &self.cwd) {
            let Some(after) = capture_tree(&repo) else { continue };
            let before_oid = before
                .get(&repo)
                .cloned()
                .or_else(|| head_tree(&repo))
                .unwrap_or_else(|| EMPTY_TREE.to_string());
            if before_oid == after {
                continue;
            }
            let repo_str = repo.to_string_lossy().into_owned();
            let repo_files = diff_summary(&repo, &before_oid, &after);
            if repo_files.is_empty() {
                continue;
            }
            repos.push(RepoSnapshot { repo: repo_str, before: before_oid, after });
            files.extend(repo_files);
        }

        if repos.is_empty() {
            return None;
        }
        Some(json!({
            "type": "waddle",
            "event": "turn_snapshot",
            "repos": repos,
            "files": files,
        }))
    }
}

/// Lists deduplicated canonical git repository roots associated with `task` (its linked entries)
/// and `cwd`.
pub fn discover_repos(task: Option<&Path>, cwd: &Path) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut push_repo = |dir: &Path| {
        if let Some(root) = git_toplevel(dir) {
            let canon = std::fs::canonicalize(&root).unwrap_or(root);
            if seen.insert(canon.clone()) {
                out.push(canon);
            }
        }
    };

    if let Some(task) = task
        && let Ok(entries) = std::fs::read_dir(task)
    {
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs {
            push_repo(&dir);
        }
    }
    push_repo(cwd);
    out
}

fn git_cmd(repo: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo).env("GIT_OPTIONAL_LOCKS", "0");
    cmd
}

fn git_toplevel(dir: &Path) -> Option<PathBuf> {
    let out = git_cmd(dir).args(["rev-parse", "--show-toplevel"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?;
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

fn head_tree(repo: &Path) -> Option<String> {
    let out = git_cmd(repo).args(["rev-parse", "--verify", "HEAD^{tree}"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (!s.is_empty()).then_some(s)
}

struct TempIndex(PathBuf);

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let mut lock = self.0.as_os_str().to_os_string();
        lock.push(".lock");
        let _ = std::fs::remove_file(PathBuf::from(lock));
    }
}

/// Captures the entire working tree (tracked + non-ignored untracked files) of `repo` as a git
/// tree OID using a disposable `GIT_INDEX_FILE`. Never touches `.git/index`.
pub fn capture_tree(repo: &Path) -> Option<String> {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let idx = TempIndex(std::env::temp_dir().join(format!("waddle-snap-{}-{seq}.idx", std::process::id())));

    // Seed from HEAD when present (ok to fail on an unborn branch with no commits yet).
    let _ = git_cmd(repo)
        .env("GIT_INDEX_FILE", &idx.0)
        .args(["read-tree", "HEAD"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    let add = git_cmd(repo)
        .env("GIT_INDEX_FILE", &idx.0)
        .args(["add", "-A", "--", "."])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;
    if !add.success() {
        return None;
    }

    let write = git_cmd(repo)
        .env("GIT_INDEX_FILE", &idx.0)
        .arg("write-tree")
        .output()
        .ok()?;
    if !write.status.success() {
        return None;
    }
    let oid = String::from_utf8(write.stdout).ok()?.trim().to_string();
    (!oid.is_empty()).then_some(oid)
}

/// Computes per-file added/removed/status summary between two tree OIDs in `repo`.
fn diff_summary(repo: &Path, before: &str, after: &str) -> Vec<SnapshotFile> {
    let statuses = diff_statuses(repo, before, after);
    let out = match git_cmd(repo)
        .args(["diff", "--numstat", "--find-renames", "-z", before, after])
        .output()
    {
        Ok(o) if o.status.success() => o.stdout,
        _ => return vec![],
    };

    let repo_clean = repo.to_string_lossy();
    let repo_clean = repo_clean.trim_end_matches('/');
    let mut files = Vec::new();
    let mut parts = out.split(|&b| b == 0).peekable();
    while let Some(head) = parts.next() {
        if head.is_empty() {
            continue;
        }
        let head_str = String::from_utf8_lossy(head);
        let mut cols = head_str.splitn(3, '\t');
        let (Some(a_str), Some(r_str), Some(path_part)) = (cols.next(), cols.next(), cols.next()) else {
            continue;
        };
        let rel = if path_part.is_empty() {
            // Rename format in `git diff --numstat -z`: `<added>\t<removed>\t\0<old>\0<new>\0`.
            let _old = parts.next();
            let Some(new_b) = parts.next() else { break };
            String::from_utf8_lossy(new_b).into_owned()
        } else {
            path_part.to_string()
        };
        let binary = a_str == "-" || r_str == "-";
        let added = a_str.parse().unwrap_or(0);
        let removed = r_str.parse().unwrap_or(0);
        let status = statuses.get(&rel).copied().unwrap_or(FileStatus::Modified);
        files.push(SnapshotFile {
            path: format!("{repo_clean}/{rel}"),
            added,
            removed,
            status,
            binary,
        });
    }
    files
}

fn diff_statuses(repo: &Path, before: &str, after: &str) -> HashMap<String, FileStatus> {
    let mut map = HashMap::new();
    let out = match git_cmd(repo)
        .args(["diff", "--name-status", "--find-renames", "-z", before, after])
        .output()
    {
        Ok(o) if o.status.success() => o.stdout,
        _ => return map,
    };
    let mut parts = out.split(|&b| b == 0).peekable();
    while let Some(code) = parts.next() {
        if code.is_empty() {
            continue;
        }
        let code = String::from_utf8_lossy(code);
        let status = match code.as_bytes().first() {
            Some(b'A') => FileStatus::Added,
            Some(b'D') => FileStatus::Deleted,
            Some(b'R') => FileStatus::Renamed,
            _ => FileStatus::Modified,
        };
        if matches!(status, FileStatus::Renamed) || code.starts_with('C') {
            let _old = parts.next();
            if let Some(new_p) = parts.next() {
                map.insert(String::from_utf8_lossy(new_p).into_owned(), status);
            }
        } else if let Some(p) = parts.next() {
            map.insert(String::from_utf8_lossy(p).into_owned(), status);
        }
    }
    map
}

/// Loads full unified diffs + trailing line counts for one or more git snapshot ranges.
pub fn load_diff(repos: &[RepoSnapshot]) -> Vec<ReviewFile> {
    let mut all = Vec::new();
    for snap in repos {
        let repo = Path::new(&snap.repo);
        let Ok(out) = git_cmd(repo)
            .args([
                "diff",
                "-U3",
                "--no-ext-diff",
                "--no-color",
                "--find-renames",
                &snap.before,
                &snap.after,
            ])
            .output()
        else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        let diff_text = String::from_utf8_lossy(&out.stdout);
        let mut files = parse_git_diff(&snap.repo, &snap.after, &diff_text);
        populate_line_counts(repo, &snap.after, &mut files);
        all.extend(files);
    }
    all
}

/// Populates `ReviewFile::new_total_lines` for non-deleted, non-binary files using a single
/// `git cat-file --batch` call per repo.
fn populate_line_counts(repo: &Path, after_tree: &str, files: &mut [ReviewFile]) {
    let indices: Vec<usize> = files
        .iter()
        .enumerate()
        .filter(|(_, f)| f.status != FileStatus::Deleted && !f.binary && f.repo_rel.is_some())
        .map(|(i, _)| i)
        .collect();
    if indices.is_empty() {
        return;
    }

    let Ok(mut child) = git_cmd(repo)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };

    if let Some(mut stdin) = child.stdin.take() {
        for &i in &indices {
            if let Some(rel) = &files[i].repo_rel {
                let _ = writeln!(stdin, "{after_tree}:{rel}");
            }
        }
    }

    let Ok(out) = child.wait_with_output() else { return };
    if !out.status.success() {
        return;
    }

    let buf = &out.stdout;
    let mut pos = 0;
    for &i in &indices {
        let Some(nl) = buf[pos..].iter().position(|&b| b == b'\n') else { break };
        let header = String::from_utf8_lossy(&buf[pos..pos + nl]);
        pos += nl + 1;
        if header.ends_with(" missing") {
            continue;
        }
        let Some(size) = header.split_whitespace().nth(2).and_then(|s| s.parse::<usize>().ok()) else {
            break;
        };
        if pos + size > buf.len() {
            break;
        }
        let content = &buf[pos..pos + size];
        let count = if content.is_empty() {
            0
        } else {
            let nl_count = content.iter().filter(|&&b| b == b'\n').count();
            if content.ends_with(b"\n") { nl_count } else { nl_count + 1 }
        };
        files[i].new_total_lines = Some(count);
        pos += size;
        if buf.get(pos) == Some(&b'\n') {
            pos += 1;
        }
    }
}

/// Reads 1-based inclusive `[start_line, end_line]` lines of a file from a git snapshot blob
/// (when `repo`/`after_tree`/`repo_rel` are set), falling back to reading `path` directly on disk.
pub fn read_lines(
    path: &str,
    repo: Option<&str>,
    after_tree: Option<&str>,
    repo_rel: Option<&str>,
    start_line: usize,
    end_line: usize,
) -> Vec<String> {
    if start_line == 0 || end_line < start_line {
        return vec![];
    }
    let end_line = end_line.min(start_line + MAX_READ_LINES - 1);
    let content = repo
        .zip(after_tree)
        .zip(repo_rel)
        .and_then(|((r, tree), rel)| {
            let out = git_cmd(Path::new(r))
                .args(["show", &format!("{tree}:{rel}")])
                .output()
                .ok()?;
            out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
        })
        .or_else(|| std::fs::read_to_string(path).ok());

    let Some(text) = content else { return vec![] };
    text.lines()
        .skip(start_line - 1)
        .take(end_line - start_line + 1)
        .map(String::from)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_repo(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("waddle-snapshot-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            let st = Command::new("git").arg("-C").arg(&dir).args(args).status().unwrap();
            assert!(st.success(), "git {args:?} failed");
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        std::fs::write(dir.join("a.txt"), "line1\nline2\nline3\nline4\nline5\n").unwrap();
        std::fs::write(dir.join("pre_untracked.txt"), "already here\n").unwrap();
        run(&["add", "a.txt"]);
        run(&["commit", "-q", "-m", "init"]);
        dir
    }

    #[test]
    fn turn_tracker_captures_edits_and_new_files_without_touching_index() {
        let dir = temp_repo("basic");
        let status_before = Command::new("git").arg("-C").arg(&dir).args(["status", "--porcelain"]).output().unwrap().stdout;

        let mut tracker = TurnTracker::new(None, dir.clone());
        tracker.begin();

        // Simulate edits (including an untracked new file and a modification).
        std::fs::write(dir.join("a.txt"), "line1\nline2-edited\nline3\nline4\nline5\nline6\n").unwrap();
        std::fs::write(dir.join("new.txt"), "hello\nworld\n").unwrap();

        let snap = tracker.finish().expect("turn changed files");
        assert_eq!(snap["event"], "turn_snapshot");
        let repos: Vec<RepoSnapshot> = serde_json::from_value(snap["repos"].clone()).unwrap();
        let files: Vec<SnapshotFile> = serde_json::from_value(snap["files"].clone()).unwrap();
        assert_eq!(repos.len(), 1);
        assert_eq!(files.len(), 2, "pre_untracked.txt must not appear as changed");
        assert!(files.iter().any(|f| f.path.ends_with("/a.txt") && f.added == 2 && f.removed == 1));
        assert!(files.iter().any(|f| f.path.ends_with("/new.txt") && f.added == 2 && f.removed == 0 && f.status == FileStatus::Added));

        // Verify real git index was never modified (new.txt is still untracked, a.txt is unstaged).
        let status_after = String::from_utf8(
            Command::new("git").arg("-C").arg(&dir).args(["status", "--porcelain"]).output().unwrap().stdout,
        ).unwrap();
        assert!(status_after.contains(" M a.txt"));
        assert!(status_after.contains("?? new.txt"));
        assert!(String::from_utf8_lossy(&status_before).contains("?? pre_untracked.txt"));

        // Verify load_diff & read_lines from the captured snapshot trees.
        let loaded = load_diff(&repos);
        assert_eq!(loaded.len(), 2);
        let a = loaded.iter().find(|f| f.path.ends_with("/a.txt")).unwrap();
        assert_eq!(a.new_total_lines, Some(6));
        let lines = read_lines(&a.path, a.repo.as_deref(), a.after_tree.as_deref(), a.repo_rel.as_deref(), 2, 4);
        assert_eq!(lines, vec!["line2-edited", "line3", "line4"]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_snapshot_emitted_when_nothing_changed() {
        let dir = temp_repo("noop");
        let mut tracker = TurnTracker::new(None, dir.clone());
        tracker.begin();
        assert!(tracker.finish().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
