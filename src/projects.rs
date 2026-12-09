//! Projects are the git repos directly under `~/dev`. A session runs in a project's folder or in a
//! new worktree of it at `~/.worktrees/<repo>/<branch-slug>`.

use std::path::{Path, PathBuf};
use std::process::Command;

pub fn list() -> Vec<PathBuf> {
    let mut repos: Vec<PathBuf> = std::fs::read_dir(crate::store::home().join("dev")).into_iter().flatten()
        .flatten().map(|e| e.path())
        .filter(|p| p.join(".git").exists())
        .collect();
    repos.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    repos
}

pub fn name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// `feature/cor-1-x` → `feature-cor-1-x`.
pub fn slug(branch: &str) -> String {
    branch.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '-' })
        .collect::<String>().to_lowercase()
}

/// Creates branch `branch` in a new worktree off the repo's default branch and returns its path.
pub fn add_worktree(repo: &Path, branch: &str) -> Result<PathBuf, String> {
    let dir = crate::store::home().join(".worktrees").join(name(repo)).join(slug(branch));
    let base = git(repo, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
        .unwrap_or_else(|_| "HEAD".into());
    let dir_s = dir.to_string_lossy();
    git(repo, &["worktree", "add", "-b", branch, &dir_s, base.trim()])?;
    Ok(dir)
}

fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git").arg("-C").arg(repo).args(args).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// The checked-out branch of a folder, if it is in a git repo.
pub fn branch(dir: &Path) -> Option<String> {
    git(dir, &["branch", "--show-current"]).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}
