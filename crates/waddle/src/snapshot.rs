//! Git tree snapshots at turn boundaries and server-side diff / context-line loading.
//!
//! A snapshot only reads the repository: it stages the working tree in a copy of the index and
//! writes objects into the session's own store (`sessions/<id>.snapshots/`), which borrows the
//! repository's objects as alternates.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};
use waddle_protocol::model::Session;
use waddle_protocol::review::{FileStatus, MAX_FILES, RepoSnapshot, ReviewDiff, ReviewFile, SnapshotFile, parse_git_diff};

/// Git's well-known empty tree OID (used as `before` for a brand-new repo with no commits).
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Maximum lines returned by a single `read_lines` context expansion request.
const MAX_READ_LINES: usize = 1000;

/// What a snapshot records of a repo's untracked files: files up to this size, and this many
/// files and bytes in all.
const MAX_UNTRACKED_SIZE: u64 = 5 << 20;
const MAX_UNTRACKED_FILES: usize = 2000;
const MAX_UNTRACKED_BYTES: u64 = 100 << 20;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Where session `id`'s snapshot objects live, in this machine's state folder.
pub fn store_dir(id: &str) -> PathBuf {
    crate::store::session_file(&crate::store::state_dir(), id, "snapshots")
}

/// Removes the snapshot stores of archived sessions, except `own`'s: a session being unarchived
/// can start before `sessions.json` says so.
pub fn remove_archived(sessions: &[Session], own: &str, store: impl Fn(&str) -> PathBuf) {
    for s in sessions.iter().filter(|s| s.archived && s.id != own) {
        let _ = std::fs::remove_dir_all(store(&s.id));
    }
}

/// How long a capture may hold up the chat. The slowest measured, of repos with thousands of
/// changed files, took a quarter of this.
const CAPTURE_LIMIT: Duration = Duration::from_secs(30);
/// The same once a capture of this bridge took longer than that: the next one likely does too.
const LATE_LIMIT: Duration = Duration::from_secs(2);

/// Tracks git tree snapshots across a single turn in a bridge process, which goes on without one
/// when git takes too long: it never returns on a dead mount or a hook that hangs.
pub struct TurnTracker {
    /// The captures, while none is running: a late one gives them back when git returns.
    captures: (Sender<Captures>, Receiver<Captures>),
    turn: Turn,
    limit: Duration,
}

enum Turn {
    Ended,
    Open,
    /// Open, but its start could not be captured in time.
    Unrecorded,
}

impl TurnTracker {
    pub fn new(task: Option<PathBuf>, cwd: PathBuf, store: PathBuf) -> Self {
        // What a killed bridge left behind.
        let _ = std::fs::remove_dir_all(store.join("tmp"));
        let captures = mpsc::channel();
        captures.0.send(Captures { task, cwd, store, before: None }).ok();
        Self { captures, turn: Turn::Ended, limit: CAPTURE_LIMIT }
    }

    /// Captures the pre-turn tree of every discovered repo if not already captured for the
    /// current turn.
    pub fn begin(&mut self) {
        if matches!(self.turn, Turn::Ended) {
            self.turn = if self.run(Captures::begin).is_some() { Turn::Open } else { Turn::Unrecorded };
        }
    }

    /// Captures post-turn trees and returns a `waddle` `turn_snapshot` JSONL event if at least one
    /// repo changed during the turn, or git could not tell.
    pub fn finish(&mut self) -> Option<Value> {
        let snapshot = match std::mem::replace(&mut self.turn, Turn::Ended) {
            Turn::Ended => return None,
            Turn::Open => self.run(Captures::finish),
            Turn::Unrecorded => None,
        };
        snapshot.unwrap_or_else(|| Some(json!({"type": "waddle", "event": "turn_snapshot", "unrecorded": true})))
    }

    /// `f`'s result, none when it takes too long or an earlier one still runs.
    fn run<T: Send + 'static>(&mut self, f: impl FnOnce(&mut Captures) -> T + Send + 'static) -> Option<T> {
        let mut captures = self.captures.1.try_recv().ok()?;
        let back = self.captures.0.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result = f(&mut captures);
            back.send(captures).ok();
            tx.send(result).ok();
        });
        let result = rx.recv_timeout(self.limit).ok();
        if result.is_none() { self.limit = LATE_LIMIT }
        result
    }
}

struct Captures {
    task: Option<PathBuf>,
    cwd: PathBuf,
    store: PathBuf,
    before: Option<Before>,
}

struct Before {
    /// When the turn began, in Unix seconds.
    at: i64,
    /// Each repo's state then, none for one git could not capture.
    repos: HashMap<PathBuf, Option<Capture>>,
}

impl Captures {
    fn begin(&mut self) {
        let at = crate::probes::now();
        let repos = discover_repos(self.task.as_deref(), &self.cwd).into_iter().map(|r| {
            let capture = capture(&r, &self.store, None);
            (r.root, capture)
        }).collect();
        self.before = Some(Before { at, repos });
    }

    fn finish(&mut self) -> Option<Value> {
        let before = self.before.take()?;
        let mut repos = Vec::new();
        let mut files = Vec::new();
        let mut omitted = 0;
        let mut unrecorded = false;

        let found = discover_repos(self.task.as_deref(), &self.cwd);
        for repo in &found {
            let start = match before.repos.get(&repo.root) {
                Some(None) => { unrecorded = true; continue }
                start => start.and_then(Option::as_ref),
            };
            let Some(after) = capture(repo, &self.store, start) else { unrecorded = true; continue };
            omitted += after.omitted;
            let (start_oid, head, earlier) = match start {
                Some(c) => (c.tree.clone(), c.head.clone(), false),
                None => {
                    let (commit, existed) = commit_at(repo, &self.store, "HEAD", before.at);
                    let tree = commit.as_ref().and_then(|c| commit_tree(repo, &self.store, c)).unwrap_or_else(|| EMPTY_TREE.to_string());
                    let head = commit.zip(repo.head.as_ref()).map(|(commit, h)| Head { commit, branch: h.branch.clone() });
                    (tree, head, existed && commit_tree(repo, &self.store, "HEAD").as_ref() != Some(&after.tree))
                }
            };
            let before_oid = head.and_then(|h| without_incoming(repo, &self.store, &h, &start_oid, before.at)).unwrap_or_else(|| start_oid.clone());
            let moved = if before_oid == start_oid { vec![] } else { vec![(start_oid, before_oid.clone())] };
            if before_oid == after.tree && moved.is_empty() {
                continue;
            }
            let mut repo_files = diff_summary(repo, &self.store, &before_oid, &after.tree);
            // Without files, the session's diff still needs to know what came in.
            if repo_files.is_empty() && moved.is_empty() {
                continue;
            }
            omitted += repo_files.len().saturating_sub(MAX_FILES);
            repo_files.truncate(MAX_FILES);
            repos.push(RepoSnapshot { repo: repo.root.to_string_lossy().into_owned(), before: before_oid, after: after.tree, earlier, moved,
                git_dir: Some(repo.git_dir.to_string_lossy().into_owned()) });
            files.extend(repo_files);
        }

        if repos.is_empty() && omitted == 0 && !unrecorded {
            return None;
        }
        Some(json!({
            "type": "waddle",
            "event": "turn_snapshot",
            "repos": repos,
            "files": files,
            "omitted": omitted,
            "unrecorded": unrecorded,
            "links": links(self.task.as_deref(), &self.cwd, &found),
        }))
    }
}

/// A git repository, by its real path, and where git keeps its index and objects.
struct Repo {
    root: PathBuf,
    index: PathBuf,
    objects: PathBuf,
    /// The git folder all worktrees of the repo share.
    git_dir: PathBuf,
    /// None without commits or on no branch.
    head: Option<Head>,
}

#[derive(Clone)]
struct Head {
    commit: String,
    /// In full, `refs/heads/…`.
    branch: String,
}

impl Repo {
    fn find(dir: &Path) -> Option<Repo> {
        let out = Command::new("git").arg("-C").arg(dir)
            .args(["rev-parse", "--show-toplevel", "--git-path", "index", "--git-path", "objects", "--git-common-dir",
                "HEAD", "--symbolic-full-name", "HEAD"])
            .output().ok()?;
        // Git fails on `HEAD` in a repo without commits, after printing the paths.
        let text = String::from_utf8(out.stdout).ok()?;
        let head = text.lines().skip(4).collect::<Vec<_>>();
        let head = match head[..] {
            [commit, branch] if branch.starts_with("refs/heads/") => Some(Head { commit: commit.into(), branch: branch.into() }),
            _ => None,
        };
        // Git gives the last three relative to `dir`.
        let mut lines = text.lines().map(|l| dir.join(l));
        let (root, index, objects, git_dir) = (lines.next()?, lines.next()?, lines.next()?, lines.next()?);
        Some(Repo {
            root: std::fs::canonicalize(&root).unwrap_or(root),
            index,
            objects: std::fs::canonicalize(objects).ok()?,
            git_dir: std::fs::canonicalize(git_dir).ok()?,
            head,
        })
    }

    /// The repo of `git_dir`, without a working tree: for reading trees when that is gone.
    fn bare(git_dir: &Path) -> Option<Repo> {
        let objects = std::fs::canonicalize(git_dir.join("objects")).ok()?;
        Some(Repo { root: git_dir.into(), index: git_dir.join("index"), objects, git_dir: git_dir.into(), head: None })
    }

    /// Git in this repo, reading and writing objects in `store` on top of the repo's own.
    fn git(&self, store: &Path) -> Command {
        let mut cmd = Command::new("git");
        // Staging runs the repo's `post-index-change` hook.
        cmd.arg("-C").arg(&self.root).args(["-c", "core.hooksPath=/dev/null"]).env("GIT_OPTIONAL_LOCKS", "0");
        let objects = store.join("objects");
        // Git takes a missing object directory for "not a repository".
        if objects.is_dir() {
            // Quoted, since a `:` separates alternates.
            let own = self.objects.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
            cmd.env("GIT_OBJECT_DIRECTORY", objects).env("GIT_ALTERNATE_OBJECT_DIRECTORIES", format!("\"{own}\""));
        }
        cmd
    }
}

/// The folders `task` links to, by the path under the task folder.
fn task_dirs(task: Option<&Path>) -> Vec<PathBuf> {
    let Some(task) = task.map(|t| std::fs::canonicalize(t).unwrap_or(t.into())) else { return vec![] };
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(task).into_iter().flatten().flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs
}

/// Lists deduplicated git repositories associated with `task` (its linked entries) and `cwd`.
fn discover_repos(task: Option<&Path>, cwd: &Path) -> Vec<Repo> {
    let mut seen = HashSet::new();
    task_dirs(task).iter().map(PathBuf::as_path).chain([cwd])
        .filter_map(Repo::find)
        .filter(|r| seen.insert(r.root.clone()))
        .collect()
}

/// The symlinks an agent's path to a file in `repos` can go through, as (link, real path): the
/// task's links, and folders above a repo such as macOS's `/tmp`.
fn links(task: Option<&Path>, cwd: &Path, repos: &[Repo]) -> Vec<(PathBuf, PathBuf)> {
    let above = ["/tmp", "/var"].map(PathBuf::from).into_iter()
        .chain([crate::store::home(), cwd.into()]).chain(task.map(PathBuf::from));
    task_dirs(task).into_iter().chain(above)
        .filter_map(|p| Some((std::fs::canonicalize(&p).ok()?, p)))
        .filter(|(real, p)| real != p && repos.iter().any(|r| r.root.starts_with(real) || real.starts_with(&r.root)))
        .map(|(real, p)| (p, real))
        .collect()
}

fn stdout_line(cmd: &mut Command) -> Option<String> {
    let out = cmd.stderr(Stdio::null()).output().ok()?;
    let line = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (out.status.success() && !line.is_empty()).then_some(line)
}

fn commit_tree(repo: &Repo, store: &Path, commit: &str) -> Option<String> {
    stdout_line(repo.git(store).args(["rev-parse", "--verify"]).arg(format!("{commit}^{{tree}}")))
}

/// The commit `name` (`HEAD` or a branch) was at when the turn began at `since`, none for one that
/// had no commits, and whether it existed then. A worktree, clone or branch made since starts at its
/// first commit in the reflog.
fn commit_at(repo: &Repo, store: &Path, name: &str, since: i64) -> (Option<String>, bool) {
    let log = repo.git(store).args(["log", "-g", "--no-show-signature", "--date=unix", "--format=%gd %H %gs", name, "--"])
        .output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let mut commit = Some(name.to_string());
    let mut existed = true;
    // Newest first: `<name>@{<seconds>} <commit> <what happened>`.
    for line in log.lines() {
        let Some((at, (hash, what))) = line.split_once("@{").and_then(|(_, l)| l.split_once("} "))
            .and_then(|(at, l)| Some((at.parse::<i64>().ok()?, l.split_once(' ')?))) else { continue };
        existed = at <= since;
        commit = (existed || !what.starts_with("commit (initial)")).then(|| hash.to_string());
        if existed { break }
    }
    (commit, existed)
}

/// `tree`, the working tree at `start` when the turn began at `since`, with what the turn brought in
/// but did not make: the branch it switched to, and the commits of the remotes' default branches
/// that a rebase, pull or merge put under its own. None when `HEAD` did not move or git can't tell.
fn without_incoming(repo: &Repo, store: &Path, start: &Head, tree: &str, since: i64) -> Option<String> {
    let end = repo.head.as_ref().filter(|h| h.commit != start.commit)?;
    let ident = stdout_line(repo.git(store).args(["var", "GIT_COMMITTER_IDENT"]))?;
    let me = ident.split_once('<')?.1.split_once('>')?.0;
    let (mut tree, mut from) = (tree.to_string(), start.commit.clone());
    if end.branch != start.branch {
        let there = commit_at(repo, store, &end.branch, since).0?;
        tree = replay(repo, store, &tree, &from, &there, me, since)?;
        from = there;
    }
    let defaults = repo.git(store).args(["for-each-ref", "--format=%(objectname)", "refs/remotes/*/HEAD"]).output().ok()?;
    let defaults = String::from_utf8(defaults.stdout).ok()?;
    let base = |commit: &str| {
        if defaults.is_empty() { return None }
        stdout_line(repo.git(store).args(["merge-base", commit]).args(defaults.lines()))
    };
    let rebased = base(&from).zip(base(&end.commit)).and_then(|(old, new)| replay(repo, store, &tree, &old, &new, me, since));
    Some(rebased.unwrap_or(tree))
}

/// `tree` with the changes between the commits `from` and `to`, except those of commits `me` made
/// since the turn began: one it pushed to the default branch is still its own. Commits are told by
/// date and email, since the worktree they were made in can be gone with its reflog.
fn replay(repo: &Repo, store: &Path, tree: &str, from: &str, to: &str, me: &str, since: i64) -> Option<String> {
    if from == to { return Some(tree.to_string()) }
    let log = repo.git(store).args(["log", "--no-show-signature", "--no-merges", "--topo-order", "--format=%ct%x09%ae%x09%ce%x09%H%x09%P"])
        .arg(format!("{from}..{to}")).arg("--").output().ok().filter(|o| o.status.success())?;
    let mut incoming = to.to_string();
    for line in String::from_utf8_lossy(&log.stdout).lines() {
        let [at, author, committer, commit, parent] = line.split('\t').collect::<Vec<_>>()[..] else { return None };
        if at.parse::<i64>().ok()? >= since && (author == me || committer == me) {
            incoming = merge(repo, store, commit, &incoming, if parent.is_empty() { EMPTY_TREE } else { parent })?;
        }
    }
    merge(repo, store, from, &incoming, tree)
}

/// The tree of `ours` with the changes from `base` to `theirs`. Lines both changed are as in
/// `theirs`, so that a conflict the turn resolved shows as an edit of the lines it began with. None
/// on any other conflict, such as an edited file that was deleted.
fn merge(repo: &Repo, store: &Path, base: &str, ours: &str, theirs: &str) -> Option<String> {
    if ours == theirs { return Some(ours.to_string()) }
    // Without it git would write to the repo.
    if !store.join("objects").is_dir() { return None }
    // No attributes: they can name a merge driver, a command of the repo's. No directory renames:
    // they would move untracked files that the real merge leaves in place.
    stdout_line(repo.git(store).args(["-c", "core.attributesFile=/dev/null", "-c", "merge.directoryRenames=false"])
        .arg(format!("--attr-source={EMPTY_TREE}"))
        .args(["merge-tree", "--write-tree", "--no-messages", "-X", "theirs"]).arg(format!("--merge-base={base}")).args([ours, theirs]))
}

/// A disposable copy of a repo's index.
struct TempIndex(PathBuf);

impl TempIndex {
    fn copy(from: &Path, store: &Path) -> std::io::Result<TempIndex> {
        let tmp = store.join("tmp");
        std::fs::create_dir_all(&tmp)?;
        let index = TempIndex(tmp.join(format!("{}.index", TEMP_SEQ.fetch_add(1, Ordering::Relaxed))));
        match std::fs::copy(from, &index.0) {
            Ok(_) => {
                // Git rereads the files as new as the index: it can't tell their later edits by time.
                let modified = std::fs::metadata(from)?.modified()?;
                std::fs::File::options().write(true).open(&index.0)?.set_modified(modified)?;
            }
            // Nothing was staged yet, or the index was deleted.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        Ok(index)
    }
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(self.0.with_extension("index.lock"));
    }
}

/// A working tree as captured.
struct Capture {
    tree: String,
    head: Option<Head>,
    index: TempIndex,
    /// The untracked files in `tree`, relative to the repo, and their size together.
    untracked: Vec<PathBuf>,
    bytes: u64,
    /// The untracked files over the limits, left out of `tree`.
    skipped: HashMap<PathBuf, (u64, Option<SystemTime>)>,
    /// How many files that changed since the turn began are not in `tree` as they are.
    omitted: usize,
}

/// Captures the working tree (tracked and non-ignored untracked files) of `repo` as a git tree in
/// `store`. The capture that ends a turn starts from `before`, the one that began it: what that
/// one left out stays out, so a file crossing a limit doesn't read as added or deleted.
fn capture(repo: &Repo, store: &Path, before: Option<&Capture>) -> Option<Capture> {
    std::fs::create_dir_all(store.join("objects")).ok()?;
    let index = TempIndex::copy(before.map_or(&repo.index, |b| &b.index.0), store).ok()?;
    // git-lfs keeps a copy of each file it reads: here, instead of in the repo.
    let lfs = store.join("tmp/lfs");
    let git = || {
        let mut cmd = repo.git(store);
        // A split index would put its shared half in the repo.
        cmd.env("GIT_INDEX_FILE", &index.0).stderr(Stdio::null())
            .args(["-c", "core.splitIndex=false", "-c"]).arg(format!("lfs.storage={}", lfs.display()));
        cmd
    };
    let update = |args: &[&str], paths: &[PathBuf]| -> Option<()> {
        if paths.is_empty() { return Some(()) }
        let mut child = git().arg("update-index").args(args).args(["-z", "--stdin"]).stdin(Stdio::piped()).spawn().ok()?;
        let mut stdin = child.stdin.take()?;
        for p in paths {
            stdin.write_all(p.as_os_str().as_bytes()).and_then(|_| stdin.write_all(b"\0")).ok()?;
        }
        drop(stdin);
        child.wait().ok()?.success().then_some(())
    };
    let meta = |p: &Path| std::fs::symlink_metadata(repo.root.join(p)).ok();

    let grown: Vec<PathBuf> = before.iter().flat_map(|b| &b.untracked)
        .filter(|p| meta(p).is_some_and(|m| m.len() > MAX_UNTRACKED_SIZE)).cloned().collect();
    update(&["--assume-unchanged"], &grown)?;
    // Exits 1 when it could not read some file, with the others staged.
    let staged = git().args(["add", "-u", "--ignore-errors"]).stdout(Stdio::null()).status().ok()?;
    if !matches!(staged.code(), Some(0 | 1)) {
        return None;
    }

    let list = git().args(["ls-files", "-o", "--exclude-standard", "-z"]).output().ok().filter(|o| o.status.success())?;
    let mut untracked = before.map_or(vec![], |b| b.untracked.clone());
    let mut bytes = before.map_or(0, |b| b.bytes);
    let (mut added, mut skipped, mut omitted, mut kept_out) = (vec![], HashMap::new(), grown.len(), 0);
    // A repo inside this one is listed as a folder.
    for path in list.stdout.split(|&b| b == 0).filter(|p| !p.is_empty() && !p.ends_with(b"/")) {
        let path = PathBuf::from(std::ffi::OsStr::from_bytes(path));
        let Some(m) = meta(&path) else { continue };
        let stat = (m.len(), m.modified().ok());
        if let Some(was) = before.and_then(|b| b.skipped.get(&path)) {
            kept_out += 1;
            omitted += usize::from(*was != stat);
            skipped.insert(path, stat);
        } else if m.len() > MAX_UNTRACKED_SIZE || untracked.len() >= MAX_UNTRACKED_FILES || bytes + m.len() > MAX_UNTRACKED_BYTES
            || m.is_file() && std::fs::File::open(repo.root.join(&path)).is_err()
        {
            omitted += usize::from(before.is_some());
            skipped.insert(path, stat);
        } else {
            bytes += m.len();
            untracked.push(path.clone());
            added.push(path);
        }
    }
    omitted += before.map_or(0, |b| b.skipped.len() - kept_out);
    // `--remove`: a file deleted since the listing is no error.
    update(&["--add", "--remove"], &added)?;
    let tree = stdout_line(git().arg("write-tree"));
    let _ = std::fs::remove_dir_all(&lfs);
    Some(Capture { tree: tree?, head: repo.head.clone(), index, untracked, bytes, skipped, omitted })
}

/// Computes per-file added/removed/status summary between two tree OIDs in `repo`.
fn diff_summary(repo: &Repo, store: &Path, before: &str, after: &str) -> Vec<SnapshotFile> {
    let statuses = diff_statuses(repo, store, before, after);
    let out = match repo.git(store)
        .args(["diff", "--numstat", "--find-renames", "-z", before, after])
        .output()
    {
        Ok(o) if o.status.success() => o.stdout,
        _ => return vec![],
    };

    let repo_clean = repo.root.to_string_lossy();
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
        let (rel, old) = if path_part.is_empty() {
            // Rename format in `git diff --numstat -z`: `<added>\t<removed>\t\0<old>\0<new>\0`.
            let (Some(old), Some(new)) = (parts.next(), parts.next()) else { break };
            (String::from_utf8_lossy(new).into_owned(), Some(String::from_utf8_lossy(old)))
        } else {
            (path_part.to_string(), None)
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
            old_path: old.map(|o| format!("{repo_clean}/{o}")),
        });
    }
    files
}

fn diff_statuses(repo: &Repo, store: &Path, before: &str, after: &str) -> HashMap<String, FileStatus> {
    let mut map = HashMap::new();
    let out = match repo.git(store)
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

/// Loads unified diffs + trailing line counts for one or more git snapshot ranges of the session
/// whose objects are in `store` (see `parse_git_diff` on their limits), and which repos' snapshots
/// can't be read.
pub fn load_diff(store: &Path, repos: &[RepoSnapshot]) -> ReviewDiff {
    let mut diff = ReviewDiff::default();
    for snap in repos {
        let read = |repo: Repo| {
            let mut files = read_diff(&repo, store, snap)?;
            populate_line_counts(&repo, store, &snap.after, &mut files);
            Some(files)
        };
        let from_git_dir = || {
            let dir = snap.git_dir.as_ref()?;
            let mut files = read(Repo::bare(Path::new(dir))?)?;
            for f in &mut files { f.repo = Some(dir.clone()) }
            Some(files)
        };
        match Repo::find(Path::new(&snap.repo)).and_then(read).or_else(from_git_dir) {
            Some(files) => diff.files.extend(files),
            None => diff.unread.push(snap.repo.clone()),
        }
    }
    diff
}

fn read_diff(repo: &Repo, store: &Path, snap: &RepoSnapshot) -> Option<Vec<ReviewFile>> {
    let before = snap.moved.iter().try_fold(snap.before.clone(), |b, (from, to)| merge(repo, store, from, to, &b)).unwrap_or_else(|| snap.before.clone());
    // The parser reads git's default format, whatever the user's config says.
    let mut child = repo.git(store)
        .args(["-c", "diff.suppressBlankEmpty=false", "diff", "-U3", "--no-ext-diff", "--no-textconv", "--no-color", "--find-renames", "--submodule=short",
            "--src-prefix=a/", "--dst-prefix=b/", &before, &snap.after])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = BufReader::new(child.stdout.take()?);
    let mut ended = false;
    let lines = std::iter::from_fn(|| {
        let mut line = Vec::new();
        ended = out.read_until(b'\n', &mut line).ok()? == 0;
        let text = String::from_utf8_lossy(&line);
        (!ended).then(|| text.lines().next().unwrap_or("").to_string())
    });
    let files = parse_git_diff(&snap.repo, &snap.after, lines);
    // The parser stops at `MAX_FILES`.
    if !ended { child.kill().ok(); }
    let status = child.wait().ok()?;
    (!ended || status.success()).then_some(files)
}

/// Populates `ReviewFile::new_total_lines` for non-deleted, non-binary files using a single
/// `git cat-file --batch` call per repo.
fn populate_line_counts(repo: &Repo, store: &Path, after_tree: &str, files: &mut [ReviewFile]) {
    let requests: Vec<(usize, String)> = files
        .iter()
        .enumerate()
        .filter(|(_, f)| f.status != FileStatus::Deleted && !f.binary)
        // `--batch` takes one request per line.
        .filter_map(|(i, f)| f.repo_rel.as_ref().filter(|r| !r.contains('\n')).map(|rel| (i, format!("{after_tree}:{rel}\n"))))
        .collect();
    if requests.is_empty() {
        return;
    }
    let Ok(mut child) = repo.git(store)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else { return };
    std::thread::scope(|s| {
        // Git stops reading requests while its answers wait to be read.
        let requests = &requests;
        s.spawn(move || requests.iter().try_for_each(|(_, r)| stdin.write_all(r.as_bytes())).ok());
        let mut out = BufReader::new(stdout);
        for (i, _) in requests {
            let Ok(count) = read_line_count(&mut out) else { break };
            files[*i].new_total_lines = count;
        }
    });
    child.wait().ok();
}

/// Reads one `cat-file --batch` answer and counts its lines, none when the object is missing.
fn read_line_count(out: &mut impl BufRead) -> std::io::Result<Option<usize>> {
    let mut header = String::new();
    out.read_line(&mut header)?;
    if header.ends_with(" missing\n") {
        return Ok(None);
    }
    let size: u64 = header.split_whitespace().nth(2).and_then(|s| s.parse().ok()).ok_or(std::io::ErrorKind::InvalidData)?;
    let mut blob = out.by_ref().take(size);
    let (mut lines, mut last) = (0, b'\n');
    loop {
        let buf = blob.fill_buf()?;
        let Some(&end) = buf.last() else { break };
        lines += buf.iter().filter(|&&b| b == b'\n').count();
        last = end;
        let n = buf.len();
        blob.consume(n);
    }
    out.read_exact(&mut [0])?;
    Ok(Some(lines + usize::from(last != b'\n')))
}

/// Reads 1-based inclusive `[start_line, end_line]` lines of a file from a git snapshot blob
/// (when `repo`/`after_tree`/`repo_rel` are set), falling back to reading `path` directly on disk.
pub fn read_lines(
    store: &Path,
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
            let out = Repo::find(Path::new(r)).or_else(|| Repo::bare(Path::new(r)))?
                .git(store)
                .args(["cat-file", "blob", &format!("{tree}:{rel}")])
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

    /// A repo with one commit and an untracked file, in a folder with room for a store beside it.
    struct Fixture(PathBuf);

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl Fixture {
        fn new(name: &str) -> Fixture {
            let dir = std::env::temp_dir().join(format!("waddle-snapshot-test-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("repo")).unwrap();
            let f = Fixture(std::fs::canonicalize(dir).unwrap());
            f.git(&["init", "-q"]);
            f.git(&["config", "user.email", "test@example.com"]);
            f.git(&["config", "user.name", "Test"]);
            // Git's own maintenance after a commit writes to `.git` in the background.
            f.git(&["config", "maintenance.auto", "false"]);
            f.write("a.txt", "line1\nline2\nline3\nline4\nline5\n");
            f.write("pre_untracked.txt", "already here\n");
            f.git(&["add", "a.txt"]);
            f.git(&["commit", "-q", "-m", "init"]);
            f
        }

        fn git(&self, args: &[&str]) -> String {
            let out = Command::new("git").arg("-C").arg(self.repo()).args(args).output().unwrap();
            assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8(out.stdout).unwrap()
        }

        fn repo(&self) -> PathBuf {
            self.0.join("repo")
        }

        fn store(&self) -> PathBuf {
            self.0.join("store")
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.repo().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        fn tracker(&self) -> TurnTracker {
            TurnTracker::new(None, self.repo(), self.store())
        }

        /// Every file under `.git` with its content.
        fn git_dir(&self) -> Vec<(PathBuf, Vec<u8>)> {
            let (mut dirs, mut files) = (vec![self.repo().join(".git")], vec![]);
            while let Some(dir) = dirs.pop() {
                for e in std::fs::read_dir(dir).unwrap().flatten() {
                    if e.path().is_dir() { dirs.push(e.path()) } else { files.push((e.path(), std::fs::read(e.path()).unwrap())) }
                }
            }
            files.sort();
            files
        }
    }

    fn repos(snap: &Value) -> Vec<RepoSnapshot> {
        serde_json::from_value(snap["repos"].clone()).unwrap()
    }

    fn files(snap: &Value) -> Vec<SnapshotFile> {
        serde_json::from_value(snap["files"].clone()).unwrap()
    }

    #[test]
    fn turn_tracker_captures_edits_and_new_files_without_touching_the_repo() {
        let f = Fixture::new("basic");
        // The diff parser needs git's own format.
        f.git(&["config", "diff.noprefix", "true"]);
        f.git(&["config", "diff.suppressBlankEmpty", "true"]);
        let hook = f.repo().join(".git/hooks/post-index-change");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, "#!/bin/sh\ntouch \"$(git rev-parse --git-common-dir)/hook-ran\"\n").unwrap();
        std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        f.write("blank.txt", "a\n\nc\n");
        f.git(&["add", "blank.txt"]);
        let _ = std::fs::remove_file(f.repo().join(".git/hook-ran"));
        let git_dir = f.git_dir();

        let mut tracker = f.tracker();
        tracker.begin();
        f.write("a.txt", "line1\nline2-edited\nline3\nline4\nline5\nline6\n");
        f.write("blank.txt", "a\n\nd\n");
        f.write("new.txt", "hello\nworld\n");
        f.write("with space.txt", "no newline at the end");

        let snap = tracker.finish().expect("turn changed files");
        assert_eq!(snap["event"], "turn_snapshot");
        assert_eq!(snap["omitted"], 0);
        let (repos, files) = (repos(&snap), files(&snap));
        assert_eq!(repos.len(), 1);
        assert_eq!(files.len(), 4, "pre_untracked.txt must not appear as changed");
        assert!(files.iter().any(|f| f.path.ends_with("/a.txt") && f.added == 2 && f.removed == 1));
        assert!(files.iter().any(|f| f.path.ends_with("/new.txt") && f.added == 2 && f.removed == 0 && f.status == FileStatus::Added));
        assert!(git_dir == f.git_dir(), "the snapshot wrote into .git");

        // Verify load_diff & read_lines from the captured snapshot trees.
        let loaded = load_diff(&f.store(), &repos).files;
        assert_eq!(loaded.len(), 4);
        let blank = loaded.iter().find(|f| f.path.ends_with("/blank.txt")).unwrap();
        assert_eq!(blank.hunks[0].lines, [" a", " ", "-c", "+d"]);
        let a = loaded.iter().find(|f| f.path.ends_with("/a.txt")).unwrap();
        assert_eq!(a.new_total_lines, Some(6));
        let lines = read_lines(&f.store(), &a.path, a.repo.as_deref(), a.after_tree.as_deref(), a.repo_rel.as_deref(), 2, 4);
        assert_eq!(lines, vec!["line2-edited", "line3", "line4"]);
        let spaced = loaded.iter().find(|f| f.repo_rel.as_deref() == Some("with space.txt")).unwrap();
        assert_eq!(spaced.new_total_lines, Some(1));

        let session = |archived: bool| serde_json::from_value::<Session>(json!({"id": "s", "title": "", "cwd": "/", "created_ms": 0, "archived": archived})).unwrap();
        remove_archived(&[session(false)], "", |_| f.store());
        remove_archived(&[session(true)], "s", |_| f.store());
        assert!(f.store().exists());
        remove_archived(&[session(true)], "other", |_| f.store());
        assert!(!f.store().exists());
    }

    #[test]
    fn no_snapshot_emitted_when_nothing_changed() {
        let f = Fixture::new("noop");
        // Files outside a sparse checkout are not deleted ones.
        f.write("in/x", "x\n");
        f.write("out/y", "y\n");
        f.git(&["add", "in", "out"]);
        f.git(&["commit", "-q", "-m", "more"]);
        f.git(&["sparse-checkout", "set", "in"]);
        assert!(!f.repo().join("out/y").exists());
        let mut tracker = f.tracker();
        tracker.begin();
        assert!(tracker.finish().is_none());
        tracker.begin();
        f.write("in/x", "changed\n");
        let snap = tracker.finish().unwrap();
        assert_eq!(files(&snap).len(), 1);
        assert!(f.git(&["ls-tree", "-r", "--name-only", "HEAD"]).contains("out/y"));
    }

    #[test]
    fn a_repo_linked_during_the_turn_is_compared_with_where_it_was_when_the_turn_began() {
        let f = Fixture::new("linked");
        let task = f.0.join("task");
        std::fs::create_dir(&task).unwrap();
        let mut tracker = TurnTracker::new(Some(task.clone()), task.clone(), f.store());
        let commit = |dir: &str, file: &str| {
            std::fs::write(f.0.join(dir).join(file), "new\n").unwrap();
            f.git(&["-C", &f.0.join(dir).to_string_lossy(), "add", file]);
            f.git(&["-C", &f.0.join(dir).to_string_lossy(), "commit", "-q", "-m", file]);
        };
        let changed = |snap: &Value| {
            let names: Vec<String> = files(snap).iter().map(|f| f.path.rsplit('/').next().unwrap().into()).collect();
            (names, repos(snap).iter().any(|r| r.earlier))
        };
        f.write("a.txt", "the owner's edit\n");
        commit("repo", "before.txt");
        f.write("a.txt", "another edit\n");
        // The reflog counts in seconds.
        let next_second = || std::thread::sleep(std::time::Duration::from_millis(1100));

        tracker.begin();
        next_second();
        f.git(&["worktree", "add", "-q", "-b", "fix", "../task/made"]);
        next_second();
        commit("task/made", "committed.txt");
        std::fs::write(task.join("made/edited.txt"), "new\n").unwrap();
        let snap = tracker.finish().unwrap();
        assert_eq!(changed(&snap), (vec!["committed.txt".into(), "edited.txt".into()], false));

        // The branch lands and its worktree goes.
        f.git(&["worktree", "remove", "--force", "../task/made"]);
        let made = repos(&snap);
        let loaded = load_diff(&f.store(), &made);
        assert_eq!((loaded.files.len(), loaded.unread.len()), (2, 0));
        let edited = &loaded.files[1];
        assert_eq!((edited.path.as_str(), edited.new_total_lines), (task.join("made/edited.txt").to_str().unwrap(), Some(1)));
        assert_eq!(read_lines(&f.store(), &edited.path, edited.repo.as_deref(), edited.after_tree.as_deref(), edited.repo_rel.as_deref(), 1, 1), ["new"]);

        tracker.begin();
        next_second();
        std::os::unix::fs::symlink(f.repo(), task.join("checkout")).unwrap();
        commit("repo", "committed.txt");
        assert_eq!(changed(&tracker.finish().unwrap()), (["a.txt", "committed.txt", "pre_untracked.txt"].map(String::from).into(), true));

        std::fs::remove_dir_all(f.store()).unwrap();
        assert_eq!(load_diff(&f.store(), &made).unread, [task.join("made").to_str().unwrap()]);
    }

    impl Fixture {
        /// On `main`, with `origin`'s default branch at the same commit.
        fn with_remote(name: &str) -> Fixture {
            let f = Fixture::new(name);
            f.git(&["branch", "-M", "main"]);
            f.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
            f.git(&["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"]);
            f.git(&["worktree", "add", "-q", "--detach", "../upstream"]);
            f
        }

        /// A colleague's commit on `origin/main`, fetched.
        fn incoming(&self, path: &str, text: &str) {
            let dir = self.0.join("upstream");
            let git = |args: &[&str]| self.git(&[&["-C", dir.to_str().unwrap(), "-c", "user.email=colleague@example.com"], args].concat());
            git(&["reset", "-q", "--hard", "origin/main"]);
            std::fs::write(dir.join(path), text).unwrap();
            git(&["add", "."]);
            git(&["commit", "-q", "-m", path]);
            git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        }

        fn commit(&self, path: &str, text: &str) {
            self.write(path, text);
            self.git(&["add", path]);
            self.git(&["commit", "-q", "-m", path]);
        }

        /// What a turn that does `f` is said to change, as `<path> +<added> -<removed>`.
        fn turn(&self, tracker: &mut TurnTracker, f: impl FnOnce()) -> (Vec<String>, Vec<RepoSnapshot>) {
            // Commits and the reflog count in seconds.
            let next_second = || std::thread::sleep(Duration::from_millis(1100));
            next_second();
            tracker.begin();
            next_second();
            f();
            let Some(snap) = tracker.finish() else { return (vec![], vec![]) };
            let root = format!("{}/", self.repo().display());
            let changed = files(&snap).iter().map(|f| format!("{} +{} -{}", f.path.strip_prefix(&root).unwrap(), f.added, f.removed)).collect();
            let repos = repos(&snap);
            let loaded = load_diff(&self.store(), &repos).files;
            assert_eq!(changed, loaded.iter().map(|f| format!("{} +{} -{}", f.repo_rel.as_deref().unwrap(), f.added, f.removed)).collect::<Vec<_>>());
            (changed, repos)
        }
    }

    #[test]
    fn a_turn_leaves_out_what_a_rebase_pull_or_merge_brings_in() {
        let f = Fixture::with_remote("rebase");
        let mut t = f.tracker();
        f.git(&["checkout", "-q", "-b", "feature"]);
        f.commit("older.txt", "older\n");
        f.write("a.txt", "dirty\nline2\nline3\nline4\nline5\n");
        let (changed, first) = f.turn(&mut t, || f.commit("own.txt", "own\n"));
        assert_eq!(changed, ["own.txt +1 -0"]);
        assert!(first[0].moved.is_empty());

        f.incoming("theirs.txt", "theirs\n");
        let (changed, second) = f.turn(&mut t, || {
            f.git(&["rebase", "-q", "--autostash", "origin/main"]);
            f.commit("own2.txt", "own\n");
            f.git(&["commit", "-q", "--amend", "-m", "amended"]);
            f.write("uncommitted.txt", "own\n");
        });
        assert_eq!(changed, ["own2.txt +1 -0", "uncommitted.txt +1 -0"]);

        // Fast-forwarding a dirty checkout makes no card, yet the session's diff knows of it.
        f.git(&["checkout", "-q", "-B", "main", "origin/main"]);
        f.incoming("theirs2.txt", "theirs\n");
        let (changed, third) = f.turn(&mut t, || { f.git(&["merge", "-q", "--ff-only", "origin/main"]); });
        assert!(changed.is_empty());
        assert_eq!(third[0].before, third[0].after);

        f.git(&["checkout", "-q", "feature"]);
        let (changed, fourth) = f.turn(&mut t, || {
            f.git(&["reset", "-q", "--soft", "HEAD~2"]);
            f.git(&["commit", "-q", "-m", "squashed"]);
            f.git(&["merge", "-q", "--no-edit", "origin/main"]);
            f.commit("own.txt", "own\nmore\n");
        });
        assert_eq!(changed, ["own.txt +1 -0"]);

        let session = RepoSnapshot { after: fourth[0].after.clone(), moved: [&second, &third, &fourth].iter().flat_map(|r| r[0].moved.clone()).collect(), ..first[0].clone() };
        let files = load_diff(&f.store(), &[session]).files;
        assert_eq!(files.iter().map(|f| f.repo_rel.as_deref().unwrap()).collect::<Vec<_>>(), ["own.txt", "own2.txt", "uncommitted.txt"]);
    }

    #[test]
    fn commits_a_turn_makes_on_the_default_branch_stay_its_own_once_pushed() {
        let f = Fixture::with_remote("pushed");
        let mut t = f.tracker();
        let git_dir = std::cell::RefCell::new(vec![]);
        let (changed, _) = f.turn(&mut t, || {
            f.commit("own.txt", "own\n");
            f.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
            f.incoming("theirs.txt", "theirs\n");
            f.git(&["merge", "-q", "--ff-only", "origin/main"]);
            f.commit("own2.txt", "own\n");
            *git_dir.borrow_mut() = f.git_dir();
        });
        assert_eq!(changed, ["own.txt +1 -0", "own2.txt +1 -0"]);
        let (had, has) = (git_dir.take(), f.git_dir());
        let changed: Vec<_> = had.iter().filter(|e| !has.contains(e)).chain(has.iter().filter(|e| !had.contains(e))).map(|e| &e.0).collect();
        assert!(changed.is_empty(), "the snapshot wrote into .git: {changed:?}");

        // Without a remote's default branch, all of it counts.
        f.git(&["symbolic-ref", "-d", "refs/remotes/origin/HEAD"]);
        f.incoming("theirs2.txt", "theirs\n");
        let (changed, _) = f.turn(&mut t, || { f.git(&["merge", "-q", "--no-edit", "origin/main"]); });
        assert_eq!(changed, ["theirs2.txt +1 -0"]);
    }

    #[test]
    fn a_conflict_resolved_in_a_rebase_is_the_turns_edit() {
        let f = Fixture::with_remote("conflict");
        let mut t = f.tracker();
        f.git(&["checkout", "-q", "-b", "feature"]);
        f.commit("a.txt", "line1\nmine\nline3\nline4\nline5\n");
        f.incoming("a.txt", "line1\ntheirs\nline3\nline4\nline5 theirs\n");
        f.incoming("theirs.txt", "theirs\n");
        let rebase = |resolve: &dyn Fn()| {
            let out = Command::new("git").arg("-C").arg(f.repo()).args(["rebase", "origin/main"]).output().unwrap();
            assert!(!out.status.success());
            resolve();
            f.git(&["-c", "core.editor=true", "rebase", "--continue"]);
        };
        let (changed, _) = f.turn(&mut t, || rebase(&|| {
            f.write("a.txt", "line1\nmine and theirs\nline3\nline4\nline5 theirs\n");
            f.git(&["add", "a.txt"]);
        }));
        assert_eq!(changed, ["a.txt +1 -1"]);

        // One that isn't of lines can't be replayed: everything counts.
        f.incoming("theirs2.txt", "theirs\n");
        f.git(&["-C", "../upstream", "rm", "-q", "a.txt"]);
        f.git(&["-C", "../upstream", "-c", "user.email=colleague@example.com", "commit", "-q", "-m", "rm"]);
        f.git(&["-C", "../upstream", "update-ref", "refs/remotes/origin/main", "HEAD"]);
        let (changed, _) = f.turn(&mut t, || rebase(&|| { f.git(&["add", "a.txt"]); }));
        assert_eq!(changed, ["theirs2.txt +1 -0"]);
    }

    #[test]
    fn a_turn_that_switches_branch_is_compared_with_that_branch() {
        let f = Fixture::with_remote("switch");
        let mut t = f.tracker();
        f.git(&["checkout", "-q", "-b", "other"]);
        f.commit("other.txt", "other\n");
        f.git(&["checkout", "-q", "main"]);
        f.write("dirty.txt", "dirty\n");
        f.incoming("theirs.txt", "theirs\n");
        let (changed, _) = f.turn(&mut t, || {
            f.git(&["checkout", "-q", "other"]);
            f.git(&["rebase", "-q", "origin/main"]);
            f.commit("own.txt", "own\n");
        });
        assert_eq!(changed, ["own.txt +1 -0"]);

        // A branch made during the turn, stacked on one of another remote.
        f.git(&["update-ref", "refs/remotes/fork/base", "HEAD"]);
        f.git(&["checkout", "-q", "main"]);
        let (changed, _) = f.turn(&mut t, || {
            f.git(&["checkout", "-q", "-b", "stacked", "fork/base"]);
            f.commit("own2.txt", "own\n");
            f.git(&["checkout", "-q", "-b", "on-top"]);
            f.commit("own3.txt", "own\n");
        });
        assert_eq!(changed, ["own2.txt +1 -0", "own3.txt +1 -0"]);

        // Rebased with the branch it is stacked on.
        f.incoming("theirs2.txt", "theirs\n");
        let (changed, _) = f.turn(&mut t, || {
            f.git(&["rebase", "-q", "--update-refs", "origin/main"]);
            f.commit("own4.txt", "own\n");
        });
        assert_eq!(changed, ["own4.txt +1 -0"]);

        f.incoming("theirs3.txt", "three\n");
        let (changed, _) = f.turn(&mut t, || {
            f.git(&["checkout", "-q", "--detach", "origin/main"]);
            f.write("own5.txt", "five\n");
        });
        assert!(changed.contains(&"theirs3.txt +1 -0".to_string()) && changed.contains(&"own5.txt +1 -0".to_string()));
    }

    #[test]
    fn captures_a_repo_without_commits_or_index() {
        let f = Fixture::new("unborn");
        std::fs::remove_dir_all(f.repo().join(".git")).unwrap();
        f.git(&["init", "-q"]);
        let mut tracker = f.tracker();
        tracker.begin();
        f.write("a.txt", "line1\n");
        let files = files(&tracker.finish().unwrap());
        assert_eq!(files.iter().map(|f| (f.added, f.removed, f.status)).collect::<Vec<_>>(), [(0, 4, FileStatus::Modified)]);
    }

    #[test]
    fn a_turn_goes_on_without_a_snapshot_while_git_hangs() {
        let f = Fixture::new("hang");
        let gate = f.0.join("gate");
        f.git(&["config", "filter.hang.clean", &format!("while [ -e '{}' ]; do sleep 0.05; done; cat", gate.display())]);
        f.write(".gitattributes", "a.txt filter=hang\n");
        f.write("a.txt", "edited\n");
        std::fs::write(&gate, "").unwrap();
        let mut tracker = f.tracker();
        tracker.limit = Duration::from_millis(300);
        tracker.begin();
        assert_eq!(tracker.finish().unwrap()["unrecorded"], true);
        assert_eq!(tracker.limit, LATE_LIMIT);

        std::fs::remove_file(&gate).unwrap();
        tracker.limit = CAPTURE_LIMIT;
        while tracker.run(|_| ()).is_none() { std::thread::sleep(Duration::from_millis(20)) }
        tracker.begin();
        f.write("a.txt", "edited again\n");
        let snap = tracker.finish().unwrap();
        assert_eq!((files(&snap).len(), &snap["unrecorded"]), (1, &json!(false)));
    }

    #[test]
    fn untracked_files_over_the_limits_are_left_out_and_counted() {
        let f = Fixture::new("limits");
        let big = |f: &Fixture, name: &str, len: u64| {
            std::fs::File::options().create(true).append(true).open(f.repo().join(name)).unwrap().set_len(len).unwrap();
        };
        for name in ["same.bin", "shrinks.bin", "gone.bin"] { big(&f, name, MAX_UNTRACKED_SIZE + 1) }
        let mut tracker = f.tracker();
        tracker.begin();
        f.write("a.txt", "edited\n");
        big(&f, "shrinks.bin", 10);
        std::fs::remove_file(f.repo().join("gone.bin")).unwrap();
        big(&f, "pre_untracked.txt", MAX_UNTRACKED_SIZE + 1);
        big(&f, "new.bin", MAX_UNTRACKED_SIZE + 1);
        let snap = tracker.finish().unwrap();
        assert_eq!(files(&snap).iter().map(|f| f.path.rsplit('/').next().unwrap()).collect::<Vec<_>>(), ["a.txt"]);
        assert_eq!(snap["omitted"], 4, "all but same.bin");

        for i in 0..MAX_UNTRACKED_FILES + 5 { f.write(&format!("many/{i}"), "") }
        tracker.begin();
        for i in 0..3 { std::fs::remove_file(f.repo().join(format!("many/{i}"))).unwrap() }
        let snap = tracker.finish().unwrap();
        assert_eq!(files(&snap).len(), 3, "files left out at first must not appear as added");
    }

    #[test]
    fn a_diff_of_many_files_loads_with_their_line_counts_up_to_the_limit() {
        let f = Fixture::new("many");
        let dir = "a-folder-with-a-long-name/".repeat(4);
        for i in 0..MAX_FILES + 10 { f.write(&format!("{dir}{i:05}.txt"), &format!("{i}\n").repeat(100)) }
        f.git(&["add", "."]);
        let mut tracker = f.tracker();
        tracker.begin();
        for i in 0..MAX_FILES + 10 { f.write(&format!("{dir}{i:05}.txt"), &format!("{i}!\n").repeat(100)) }
        let snap = tracker.finish().unwrap();
        assert_eq!((files(&snap).len(), &snap["omitted"]), (MAX_FILES, &json!(10)));
        let loaded = load_diff(&f.store(), &repos(&snap)).files;
        assert_eq!(loaded.len(), MAX_FILES);
        assert!(loaded.iter().all(|f| f.new_total_lines == Some(100)));
    }

    #[test]
    fn links_name_the_real_path_of_a_tasks_repo() {
        let f = Fixture::new("links");
        let task = f.0.join("task");
        std::fs::create_dir(&task).unwrap();
        std::os::unix::fs::symlink(f.repo(), task.join("project")).unwrap();
        std::os::unix::fs::symlink(&f.0, f.0.join("above")).unwrap();
        let mut tracker = TurnTracker::new(Some(f.0.join("above/task")), task.clone(), f.store());
        tracker.begin();
        f.write("a.txt", "edited\n");
        let snap = tracker.finish().unwrap();
        assert_eq!(repos(&snap).len(), 1);
        let links: Vec<(PathBuf, PathBuf)> = serde_json::from_value(snap["links"].clone()).unwrap();
        assert!(links.contains(&(task.join("project"), f.repo())));
    }
}
