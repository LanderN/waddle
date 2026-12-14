//! Tasks on disk. A task is the folder `~/.paddock/tasks/<task-slug>/`, holding one link per repo
//! it works on, named after the repo: to the worktree the chat made for it
//! (`~/.worktrees/<task-slug>/<repo>`, by the owner's rules) or to the repo's main checkout.

use std::path::{Path, PathBuf};
use std::process::Command;

pub fn name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// `Fix the Core's boot!` → `fix-the-core-s-boot`.
pub fn slug(name: &str) -> String {
    let dashed: String = name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    dashed.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-")
}

/// `~/.paddock/tasks`: every folder in it is a task.
pub fn tasks_dir() -> PathBuf {
    crate::store::home().join(".paddock/tasks")
}

/// Whether `task` is a folder directly under `.paddock/tasks` on its machine.
pub fn is_task_folder(task: &Path) -> bool {
    let (machine, path) = crate::machine::split(task);
    if machine.is_none() {
        path.parent() == Some(tasks_dir().as_path())
    } else {
        path.parent().is_some_and(|p| p.ends_with(".paddock/tasks"))
    }
}

/// Where the owner's rules put a task's worktrees: `~/.worktrees/<task-slug>`.
pub(crate) fn worktrees_of(task: &Path) -> PathBuf {
    crate::store::home().join(".worktrees").join(name(task))
}

/// Whether the task folder `slug` exists.
pub fn taken(slug: &str) -> bool {
    tasks_dir().join(slug).exists()
}

/// Creates the empty task folder `slug` and returns it.
pub fn create_task(slug: &str) -> Result<PathBuf, String> {
    let dir = tasks_dir().join(slug);
    std::fs::create_dir_all(tasks_dir()).ok();
    std::fs::create_dir(&dir).map_err(|e| format!("{}: {e}", crate::store::tilde(&dir)))?;
    Ok(dir)
}

/// Every task folder: the folders directly under `~/.paddock/tasks`.
pub fn task_folders() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(tasks_dir()).into_iter().flatten().flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')))
        .collect();
    dirs.sort();
    dirs
}

/// The checkouts the task folders link to: each one's real path and the link to it.
pub fn links(folders: &[PathBuf]) -> Vec<(PathBuf, PathBuf)> {
    folders.iter().flat_map(|f| std::fs::read_dir(f).into_iter().flatten().flatten())
        .map(|e| e.path()).filter(|p| p.is_symlink() && p.join(".git").exists())
        .filter_map(|p| Some((std::fs::canonicalize(&p).ok()?, p))).collect()
}

/// Whether a task's repo is a link to a main checkout (whose `.git` is a folder) rather than to a
/// worktree (whose `.git` is a file).
pub fn is_main(repo: &Path) -> bool {
    repo.is_symlink() && repo.join(".git").is_dir()
}

/// `path` as the task folders see it: in a linked checkout (`~/.worktrees/<task-slug>/<repo>` or
/// `~/dev/<repo>`), the same place through the link, so it falls under the task that links it.
pub fn through_links(path: &Path, links: &[(PathBuf, PathBuf)]) -> PathBuf {
    links.iter().find_map(|(real, link)| {
        let rest = path.strip_prefix(real).ok()?;
        Some(if rest.as_os_str().is_empty() { link.clone() } else { link.join(rest) })
    }).unwrap_or_else(|| path.to_path_buf())
}

/// The worktrees a task's links point to that are the task's own: under `~/.worktrees/<task-slug>/`.
pub fn own_worktrees(task: &Path) -> Vec<PathBuf> {
    let root = std::fs::canonicalize(worktrees_of(task)).unwrap_or_else(|_| worktrees_of(task));
    std::fs::read_dir(task).into_iter().flatten().flatten().map(|e| e.path())
        .filter(|p| p.is_symlink() && p.join(".git").is_file())
        .filter_map(|p| std::fs::canonicalize(p).ok()).filter(|t| t.starts_with(&root)).collect()
}

/// Removes a task (see `remove`), its worktrees being those under `~/.worktrees/<task-slug>/`.
pub fn remove_task(task: &Path) -> Result<(), String> {
    remove(task, &worktrees_of(task))
}

/// Removes the task folder `task`: the worktrees its links point to under `worktrees`
/// (`git worktree remove`, which refuses one with changes; it stops at the first that cannot go),
/// then `worktrees` if that leaves it empty, then the links, then the folder. Branches and main
/// checkouts stay as they are.
fn remove(task: &Path, worktrees: &Path) -> Result<(), String> {
    let entries: Vec<PathBuf> = std::fs::read_dir(task).map_err(|e| e.to_string())?.flatten().map(|e| e.path()).collect();
    let root = std::fs::canonicalize(worktrees).unwrap_or_else(|_| worktrees.to_path_buf());
    for link in entries.iter().filter(|p| p.is_symlink() && p.join(".git").is_file()) {
        let Ok(wt) = std::fs::canonicalize(link) else { continue };
        if !wt.starts_with(&root) { continue }
        let common = git(&wt, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        let out = Command::new("git").arg("--git-dir").arg(common.trim()).args(["worktree", "remove"]).arg(&wt)
            .output().map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(format!("{}: {}", self::name(link), String::from_utf8_lossy(&out.stderr).trim()));
        }
    }
    std::fs::remove_dir(worktrees).ok();
    for link in entries.iter().filter(|p| p.is_symlink()) {
        std::fs::remove_file(link).map_err(|e| format!("{}: {e}", self::name(link)))?;
    }
    std::fs::remove_dir(task).map_err(|_| {
        let left: Vec<String> = std::fs::read_dir(task).into_iter().flatten().flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        format!("{} still holds {}", crate::store::tilde(task), left.join(", "))
    })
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
    use std::path::{Path, PathBuf};

    #[test]
    fn slugs_task_names() {
        assert_eq!(super::slug("  Fix the Core's boot!  "), "fix-the-core-s-boot");
    }

    #[test]
    fn a_path_in_a_linked_checkout_is_seen_through_its_link() {
        let links = vec![(PathBuf::from("/dev/alpha"), PathBuf::from("/wt/task/alpha"))];
        assert_eq!(super::through_links(Path::new("/dev/alpha/src"), &links), Path::new("/wt/task/alpha/src"));
        assert_eq!(super::through_links(Path::new("/dev/alpha"), &links).as_os_str(), "/wt/task/alpha");
        assert_eq!(super::through_links(Path::new("/dev/alphabet"), &links), Path::new("/dev/alphabet"));
    }

    #[test]
    fn removing_a_task_removes_its_worktrees_and_links_but_not_main_checkouts() {
        let root = std::env::temp_dir().join(format!("paddock-remove-{}", std::process::id()));
        let git = |dir: &Path, args: &[&str]| assert!(std::process::Command::new("git").arg("-C").arg(dir).args(args)
            .output().unwrap().status.success(), "git {args:?}");
        let (main, wts, task) = (root.join("dev/alpha"), root.join("worktrees/t"), root.join("tasks/t"));
        std::fs::create_dir_all(&main).unwrap();
        git(&main, &["init", "-q", "-b", "main"]);
        git(&main, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "init"]);
        std::fs::write(main.join("work.txt"), "kept").unwrap();
        git(&main, &["worktree", "add", "-q", "-b", "fix/t", wts.join("alpha").to_str().unwrap()]);
        std::fs::create_dir_all(&task).unwrap();
        std::os::unix::fs::symlink(&main, task.join("main-alpha")).unwrap();
        std::os::unix::fs::symlink(wts.join("alpha"), task.join("alpha")).unwrap();
        assert!(super::is_main(&task.join("main-alpha")) && !super::is_main(&task.join("alpha")));
        assert_eq!(super::links(std::slice::from_ref(&task)).len(), 2);
        super::remove(&task, &wts).unwrap();
        assert!(!task.exists() && !wts.exists());
        assert_eq!(std::fs::read_to_string(main.join("work.txt")).unwrap(), "kept");
        git(&main, &["rev-parse", "--verify", "-q", "refs/heads/fix/t"]);
        std::fs::remove_dir_all(&root).ok();
    }
}
