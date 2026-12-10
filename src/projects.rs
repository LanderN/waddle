//! Repos and tasks on disk. The repos are the git repos directly under `$PADDOCK_REPOS_DIR`
//! (default `~/dev`). A task is the folder `~/.worktrees/<task-slug>/` holding a worktree of each
//! repo it touches, all on the branch `<type>/<task-slug>` (ADR-0001).

use std::path::{Path, PathBuf};
use std::process::Command;

/// Branch types, as the branch's first part.
pub const KINDS: [&str; 6] = ["feature", "fix", "refactor", "perf", "chore", "tooling"];

fn repos_dir() -> PathBuf {
    std::env::var_os("PADDOCK_REPOS_DIR").map(PathBuf::from).unwrap_or_else(|| crate::store::home().join("dev"))
}

pub fn list() -> Vec<PathBuf> {
    let mut repos: Vec<PathBuf> = std::fs::read_dir(repos_dir()).into_iter().flatten()
        .flatten().map(|e| e.path())
        .filter(|p| p.join(".git").exists())
        .collect();
    repos.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    repos
}

pub fn name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// `Fix the Core's boot!` → `fix-the-core-s-boot`.
pub fn slug(name: &str) -> String {
    let dashed: String = name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    dashed.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-")
}

fn task_dir(slug: &str) -> PathBuf {
    crate::store::home().join(".worktrees").join(slug)
}

/// Creates the task folder with a worktree of each repo on branch `<kind>/<slug>`, branched off
/// the repo's remote default branch, or `HEAD` without a remote. Returns the folder. When one
/// worktree fails, the ones already made are removed again.
pub fn create_task(name: &str, repos: &[PathBuf], kind: &str) -> Result<PathBuf, String> {
    let slug = slug(name);
    if slug.is_empty() { return Err("Name the task".into()) }
    if repos.is_empty() { return Err("Pick at least one repo".into()) }
    let dir = task_dir(&slug);
    if dir.exists() { return Err(format!("{} already exists", dir.display())) }
    let branch = format!("{kind}/{slug}");
    let mut made: Vec<PathBuf> = vec![];
    for repo in repos {
        let base = git(repo, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
            .map(|b| b.trim().to_string()).unwrap_or_else(|_| "HEAD".into());
        let path = dir.join(self::name(repo));
        if let Err(e) = git(repo, &["worktree", "add", "-b", &branch, &path.to_string_lossy(), &base]) {
            remove_task(name, &made, kind);
            return Err(format!("{}: {e}", self::name(repo)));
        }
        made.push(repo.clone());
    }
    Ok(dir)
}

/// Undoes `create_task`: removes each repo's worktree and branch, then the emptied folder.
pub fn remove_task(name: &str, repos: &[PathBuf], kind: &str) {
    let slug = slug(name);
    let (dir, branch) = (task_dir(&slug), format!("{kind}/{slug}"));
    for repo in repos {
        git(repo, &["worktree", "remove", "--force", &dir.join(self::name(repo)).to_string_lossy()]).ok();
        git(repo, &["branch", "-D", &branch]).ok();
    }
    std::fs::remove_dir(&dir).ok();
}

fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git").arg("-C").arg(repo).args(args).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn slugs_task_names() {
        assert_eq!(super::slug("  Fix the Core's boot!  "), "fix-the-core-s-boot");
    }
}
