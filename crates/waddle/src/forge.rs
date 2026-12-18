//! A task's merge requests: for each repo in the task, the MR (GitLab, through `glab`) or PR
//! (GitHub, through `gh`) of its checked-out branch, with its pipeline. The CLI follows the
//! `origin` remote's host. These calls block; run them off the UI thread.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

pub use waddle_protocol::model::{GitFile, GitStatus, Pipeline, RepoStatus, Review, ReviewState as State};

/// The repos of a task folder: its links (see `projects`), or the folder itself when it is a repo
/// (a session's folder from before tasks).
pub fn repos(task: &Path) -> Vec<PathBuf> {
    if task.join(".git").exists() { return vec![task.to_path_buf()] }
    let mut repos: Vec<PathBuf> = std::fs::read_dir(task).into_iter().flatten().flatten()
        .map(|e| e.path()).filter(|p| p.join(".git").exists()).collect();
    repos.sort();
    repos
}

/// The names of a task's repos (see `repos`).
pub fn repo_names(task: &Path) -> Vec<String> {
    repos(task).iter().map(|r| crate::projects::name(r)).collect()
}

/// Each of the task's repos with its merge request and local git status (see `status`).
pub fn statuses(task: &Path) -> Vec<RepoStatus> {
    repos(task).iter().map(|r| status(r)).collect()
}

/// Fast local-only git status for each repo in `task` (no forge network calls).
pub fn git_statuses(task: &Path) -> Vec<RepoStatus> {
    repos(task).iter().map(|r| local_status(r)).collect()
}

fn local_status(repo: &Path) -> RepoStatus {
    let (porcelain_branch, git) = git_status_of(repo);
    let branch = porcelain_branch.or_else(|| {
        run(repo, "git", &["branch", "--show-current"])
            .ok()
            .map(|b| b.trim().to_string())
            .filter(|b| !b.is_empty())
    });
    let default = run(repo, "git", &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]).ok();
    let on_default = branch.as_deref().is_some_and(|b| {
        default.as_deref().map(str::trim).and_then(|d| d.strip_prefix("origin/")) == Some(b)
    });
    RepoStatus {
        repo: crate::projects::name(repo),
        path: Some(std::fs::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf())),
        branch,
        review: Review::Unknown,
        main: crate::projects::is_main(repo),
        on_default,
        git,
    }
}

pub fn status(repo: &Path) -> RepoStatus {
    let mut s = local_status(repo);
    s.review = review(repo, s.branch.as_deref());
    s
}

const MAX_FILES_PER_SECTION: usize = 200;

fn git_status_of(repo: &Path) -> (Option<String>, Option<GitStatus>) {
    let Ok(porcelain) = run(repo, "git", &["status", "--porcelain=v2", "--branch", "--untracked-files=normal"]) else {
        return (None, None);
    };
    let staged_stat = run(repo, "git", &["diff", "--cached", "--numstat"]).unwrap_or_default();
    let unstaged_stat = run(repo, "git", &["diff", "--numstat"]).unwrap_or_default();
    let (branch, status) = parse_git_status(&porcelain, &staged_stat, &unstaged_stat);
    (branch, Some(status))
}

fn parse_numstat(text: &str) -> HashMap<String, (u32, u32)> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(add), Some(del), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let (Ok(a), Ok(d)) = (add.parse::<u32>(), del.parse::<u32>()) else { continue };
        let path = rename_dest(path);
        map.insert(path, (a, d));
    }
    map
}

/// Resolves git's `old => new` or `dir/{old => new}/file` numstat rename path to the destination path.
fn rename_dest(path: &str) -> String {
    if let Some((prefix, rest)) = path.split_once('{')
        && let Some((inner, suffix)) = rest.split_once('}')
        && let Some((_, new)) = inner.split_once(" => ")
    {
        return format!("{prefix}{new}{suffix}").replace("//", "/");
    }
    if let Some((_, new)) = path.split_once(" => ") {
        return new.to_string();
    }
    path.to_string()
}

fn parse_git_status(porcelain: &str, staged_stat: &str, unstaged_stat: &str) -> (Option<String>, GitStatus) {
    let staged_nums = parse_numstat(staged_stat);
    let unstaged_nums = parse_numstat(unstaged_stat);
    let mut branch: Option<String> = None;
    let mut head_oid: Option<String> = None;
    let mut gs = GitStatus::default();

    for line in porcelain.lines() {
        if let Some(rest) = line.strip_prefix("# branch.oid ") {
            if rest != "(initial)" && !rest.is_empty() {
                head_oid = Some(rest.chars().take(7).collect());
            }
        } else if let Some(rest) = line.strip_prefix("# branch.head ") {
            if rest != "(detached)" && !rest.is_empty() {
                branch = Some(rest.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("# branch.ab ") {
            for tok in rest.split_whitespace() {
                if let Some(n) = tok.strip_prefix('+').and_then(|s| s.parse::<u32>().ok()) {
                    gs.ahead = n;
                } else if let Some(n) = tok.strip_prefix('-').and_then(|s| s.parse::<u32>().ok()) {
                    gs.behind = n;
                }
            }
        } else if let Some(rest) = line.strip_prefix("1 ") {
            // `1 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <path>`
            let mut fields = rest.splitn(8, ' ');
            let Some(xy) = fields.next() else { continue };
            let Some(path) = fields.nth(6) else { continue };
            push_xy(&mut gs, xy, path, &staged_nums, &unstaged_nums);
        } else if let Some(rest) = line.strip_prefix("2 ") {
            // `2 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <X><score> <path>\t<origPath>`
            let mut fields = rest.splitn(9, ' ');
            let Some(xy) = fields.next() else { continue };
            let Some(paths) = fields.nth(7) else { continue };
            let path = paths.split('\t').next().unwrap_or(paths);
            push_xy(&mut gs, xy, path, &staged_nums, &unstaged_nums);
        } else if let Some(rest) = line.strip_prefix("u ") {
            // `u <XY> <sub> <m1> <m2> <m3> <mW> <h1> <h2> <h3> <path>`
            let mut fields = rest.splitn(10, ' ');
            if let Some(path) = fields.nth(9)
                && gs.conflicts.len() < MAX_FILES_PER_SECTION
            {
                gs.conflicts.push(path.to_string());
            }
        } else if let Some(path) = line.strip_prefix("? ")
            && gs.untracked.len() < MAX_FILES_PER_SECTION
        {
            gs.untracked.push(path.to_string());
        }
    }

    if branch.is_none() {
        gs.head_sha = head_oid;
    }
    (branch, gs)
}

fn push_xy(
    gs: &mut GitStatus,
    xy: &str,
    path: &str,
    staged_nums: &HashMap<String, (u32, u32)>,
    unstaged_nums: &HashMap<String, (u32, u32)>,
) {
    let mut chars = xy.chars();
    let x = chars.next().unwrap_or('.');
    let y = chars.next().unwrap_or('.');
    if x != '.' && gs.staged.len() < MAX_FILES_PER_SECTION {
        let (added, deleted) = staged_nums.get(path).copied().unwrap_or((0, 0));
        gs.staged.push(GitFile { code: x.to_string(), path: path.to_string(), added, deleted });
    }
    if y != '.' && gs.unstaged.len() < MAX_FILES_PER_SECTION {
        let (added, deleted) = unstaged_nums.get(path).copied().unwrap_or((0, 0));
        gs.unstaged.push(GitFile { code: y.to_string(), path: path.to_string(), added, deleted });
    }
}

/// A remote URL's host: `git@gitlab.com:a/b.git`, `ssh://git@host:22/a`, `https://github.com/a`.
fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let rest = rest.split_once('@').filter(|(user, _)| !user.contains('/')).map_or(rest, |(_, r)| r);
    rest.split([':', '/']).next().unwrap_or("")
}

fn review(repo: &Path, branch: Option<&str>) -> Review {
    let Some(remote) = run(repo, "git", &["remote", "get-url", "origin"]).ok() else { return Review::NoRemote };
    let host = host(remote.trim());
    let Some(branch) = branch else {
        return if host.contains("gitlab") || host.contains("github") { Review::None } else { Review::NoRemote };
    };
    if host.contains("gitlab") {
        let Ok(list) = run(repo, "glab", &["mr", "list", "--all", "--source-branch", branch, "-F", "json"]) else { return Review::Unknown };
        let Some(iid) = json(&list).and_then(|v| v[0]["iid"].as_u64()) else {
            return if json(&list).is_some() { Review::None } else { Review::Unknown };
        };
        // The list leaves out the pipeline; the MR itself has it.
        match run(repo, "glab", &["mr", "view", &iid.to_string(), "-F", "json"]).ok().as_deref().and_then(json) {
            Some(mr) => gitlab(&mr),
            None => Review::Unknown,
        }
    } else if host.contains("github") {
        match run(repo, "gh", &["pr", "list", "--head", branch, "--state", "all", "--limit", "1",
            "--json", "number,state,isDraft,url,statusCheckRollup"]).ok().as_deref().and_then(json) {
            Some(list) if list[0].is_object() => github(&list[0]),
            Some(_) => Review::None,
            None => Review::Unknown,
        }
    } else {
        Review::NoRemote
    }
}

/// An MR from `glab mr view -F json`.
fn gitlab(mr: &Value) -> Review {
    let state = match mr["state"].as_str() {
        Some("merged") => State::Merged,
        Some("closed" | "locked") => State::Closed,
        _ if mr["draft"] == true => State::Draft,
        _ => State::Open,
    };
    let pipeline = match mr["head_pipeline"]["status"].as_str() {
        Some("success") => Some(Pipeline::Passed),
        Some("failed") => Some(Pipeline::Failed),
        Some("canceled") => Some(Pipeline::Canceled),
        Some("created" | "waiting_for_resource" | "preparing" | "pending" | "running") => Some(Pipeline::Running),
        _ => None,
    };
    Review::Mr { number: mr["iid"].as_u64().unwrap_or(0), state, pipeline, url: mr["web_url"].as_str().unwrap_or("").into() }
}

/// A PR from `gh pr list --json number,state,isDraft,url,statusCheckRollup`. Its checks are check
/// runs (`status`, `conclusion`) and commit statuses (`state`).
fn github(pr: &Value) -> Review {
    let state = match pr["state"].as_str() {
        Some("MERGED") => State::Merged,
        Some("CLOSED") => State::Closed,
        _ if pr["isDraft"] == true => State::Draft,
        _ => State::Open,
    };
    let outcomes: Vec<&str> = pr["statusCheckRollup"].as_array().into_iter().flatten().map(|c| {
        match (c["status"].as_str(), c["conclusion"].as_str(), c["state"].as_str()) {
            (Some("COMPLETED"), Some(conclusion), _) => conclusion,
            (Some(_), _, _) => "PENDING",
            (None, _, Some(state)) => state,
            _ => "",
        }
    }).collect();
    let any = |names: &[&str]| outcomes.iter().any(|o| names.contains(o));
    let pipeline = if outcomes.is_empty() { None }
        else if any(&["FAILURE", "ERROR", "TIMED_OUT", "ACTION_REQUIRED", "STARTUP_FAILURE"]) { Some(Pipeline::Failed) }
        else if any(&["PENDING", "EXPECTED"]) { Some(Pipeline::Running) }
        else if any(&["CANCELLED"]) { Some(Pipeline::Canceled) }
        else { Some(Pipeline::Passed) };
    Review::Mr { number: pr["number"].as_u64().unwrap_or(0), state, pipeline, url: pr["url"].as_str().unwrap_or("").into() }
}

fn json(text: &str) -> Option<Value> {
    serde_json::from_str(text).ok()
}

fn run(dir: &Path, program: &str, args: &[&str]) -> Result<String, String> {
    // Polling `git status` would otherwise refresh the index and take `index.lock`, failing a
    // commit the owner or an agent runs in that repo at the same moment.
    let out = Command::new(program).args(args).current_dir(dir).env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    if out.status.success() { Ok(String::from_utf8_lossy(&out.stdout).into_owned()) }
    else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

/// Opens a URL, file or folder with `open` on macOS, `xdg-open` elsewhere. Without
/// `KDE_SESSION_VERSION`, `xdg-open` under KDE falls back to `kfmclient` and opens nothing.
pub fn open(url: &str) {
    let cmd = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let mut command = Command::new(cmd);
    if std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.contains("KDE")) && std::env::var_os("KDE_SESSION_VERSION").is_none() {
        command.env("KDE_SESSION_VERSION", "6");
    }
    if let Ok(mut child) = command.arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        std::thread::spawn(move || child.wait());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_states_and_pipelines_of_both_forges() {
        let mr = gitlab(&json!({"iid": 89, "state": "opened", "draft": false, "web_url": "u",
            "head_pipeline": {"status": "running"}}));
        assert_eq!(mr, Review::Mr { number: 89, state: State::Open, pipeline: Some(Pipeline::Running), url: "u".into() });
        let pr = github(&json!({"number": 3, "state": "OPEN", "isDraft": true, "url": "u", "statusCheckRollup": [
            {"status": "COMPLETED", "conclusion": "SUCCESS"}, {"state": "FAILURE"}]}));
        assert_eq!(pr, Review::Mr { number: 3, state: State::Draft, pipeline: Some(Pipeline::Failed), url: "u".into() });
        assert_eq!(host("git@gitlab.com:a/b.git"), "gitlab.com");
        assert_eq!(host("ssh://git@gitlab.example.com:22/a"), "gitlab.example.com");
        assert_eq!(host("https://github.com/acme/gitlab-mirror"), "github.com");
    }

    #[test]
    fn parses_porcelain_v2_git_status_and_numstat() {
        let porcelain = "\
# branch.oid 6a443ce1234567890abcdef
# branch.head feature/git-bar
# branch.upstream origin/feature/git-bar
# branch.ab +2 -1
1 MM N... 100644 100644 100644 aaa bbb src/app.rs
2 R. N... 100644 100644 100644 aaa bbb R100 src/new.rs\tsrc/old.rs
u UU N... 100644 100644 100644 100644 aaa bbb ccc src/conflict.rs
? scratch/untracked.txt
";
        let staged = "10\t2\tsrc/app.rs\n5\t0\tsrc/{old.rs => new.rs}\n";
        let unstaged = "4\t1\tsrc/app.rs\n";
        let (branch, gs) = parse_git_status(porcelain, staged, unstaged);
        assert_eq!(branch.as_deref(), Some("feature/git-bar"));
        assert_eq!(gs.head_sha, None);
        assert_eq!((gs.ahead, gs.behind), (2, 1));
        assert_eq!(gs.staged.len(), 2);
        assert_eq!(gs.staged[0], GitFile { code: "M".into(), path: "src/app.rs".into(), added: 10, deleted: 2 });
        assert_eq!(gs.staged[1], GitFile { code: "R".into(), path: "src/new.rs".into(), added: 5, deleted: 0 });
        assert_eq!(gs.unstaged, vec![GitFile { code: "M".into(), path: "src/app.rs".into(), added: 4, deleted: 1 }]);
        assert_eq!(gs.conflicts, vec!["src/conflict.rs"]);
        assert_eq!(gs.untracked, vec!["scratch/untracked.txt"]);

        let (det_branch, det_gs) = parse_git_status("# branch.oid abcdef123456\n# branch.head (detached)\n", "", "");
        assert_eq!(det_branch, None);
        assert_eq!(det_gs.head_sha.as_deref(), Some("abcdef1"));
        assert!(det_gs.is_clean());
    }
}
