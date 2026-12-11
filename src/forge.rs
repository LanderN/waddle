//! A task's merge requests: for each repo in the task, the MR (GitLab, through `glab`) or PR
//! (GitHub, through `gh`) of its checked-out branch, with its pipeline. The CLI follows the
//! `origin` remote's host. These calls block; run them off the UI thread.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RepoStatus {
    pub repo: String,
    /// The checked-out branch; none on a detached HEAD (a rebase, a bisect).
    pub branch: Option<String>,
    pub review: Review,
    /// A link to the repo's main checkout rather than a worktree.
    pub main: bool,
    /// The branch is the remote's default (`origin/HEAD`).
    #[serde(default)]
    pub on_default: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Review {
    /// No remote on a forge Paddock knows.
    NoRemote,
    /// The CLI failed.
    Unknown,
    /// The branch has no MR, or there is no branch.
    None,
    Mr { number: u64, state: State, pipeline: Option<Pipeline>, url: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum State { Draft, Open, Merged, Closed }

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Pipeline { Running, Passed, Failed, Canceled }

impl State {
    pub fn label(self) -> &'static str {
        match self { State::Draft => "Draft", State::Open => "Open", State::Merged => "Merged", State::Closed => "Closed" }
    }
}

impl Pipeline {
    pub fn label(self) -> &'static str {
        match self {
            Pipeline::Running => "running", Pipeline::Passed => "passed",
            Pipeline::Failed => "failed", Pipeline::Canceled => "canceled",
        }
    }
}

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

/// Each of the task's repos with its merge request (see `status`).
pub fn statuses(task: &Path) -> Vec<RepoStatus> {
    repos(task).iter().map(|r| status(r)).collect()
}

pub fn status(repo: &Path) -> RepoStatus {
    let branch = run(repo, "git", &["branch", "--show-current"]).ok()
        .map(|b| b.trim().to_string()).filter(|b| !b.is_empty());
    let review = review(repo, branch.as_deref());
    let default = run(repo, "git", &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]).ok();
    let on_default = branch.as_deref().is_some_and(|b| default.as_deref().map(str::trim).and_then(|d| d.strip_prefix("origin/")) == Some(b));
    RepoStatus { repo: crate::projects::name(repo), branch, review, main: crate::projects::is_main(repo), on_default }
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
    let out = Command::new(program).args(args).current_dir(dir).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    if out.status.success() { Ok(String::from_utf8_lossy(&out.stdout).into_owned()) }
    else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

/// Opens a URL or file with `open` on macOS, `xdg-open` elsewhere.
pub fn open(url: &str) {
    let cmd = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    if let Ok(mut child) = Command::new(cmd).arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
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
}
