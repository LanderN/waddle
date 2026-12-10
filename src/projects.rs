//! Tasks on disk. A task is the folder `~/.worktrees/<task-slug>/`; the chat working on it puts
//! each repo it works on there, as a worktree or as a link to the repo's main checkout.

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

fn task_dir(slug: &str) -> PathBuf {
    crate::store::home().join(".worktrees").join(slug)
}

/// Whether the task folder `slug` exists.
pub fn taken(slug: &str) -> bool {
    task_dir(slug).exists()
}

/// Creates the empty task folder `slug` and returns it.
pub fn create_task(slug: &str) -> Result<PathBuf, String> {
    let dir = task_dir(slug);
    std::fs::create_dir_all(crate::store::home().join(".worktrees")).ok();
    std::fs::create_dir(&dir).map_err(|e| format!("{}: {e}", crate::store::tilde(&dir)))?;
    Ok(dir)
}

/// Every task folder: the folders directly under `~/.worktrees`.
pub fn task_folders() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(crate::store::home().join(".worktrees")).into_iter().flatten().flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')))
        .collect();
    dirs.sort();
    dirs
}

/// The main checkouts the task folders link to: each checkout's real path and the link to it
/// (`~/.worktrees/<task-slug>/<repo>` → `~/dev/<repo>`).
pub fn links(folders: &[PathBuf]) -> Vec<(PathBuf, PathBuf)> {
    folders.iter().flat_map(|f| std::fs::read_dir(f).into_iter().flatten().flatten())
        .map(|e| e.path()).filter(|p| p.is_symlink() && p.join(".git").exists())
        .filter_map(|p| Some((std::fs::canonicalize(&p).ok()?, p))).collect()
}

/// `path` as the task folders see it: in a linked main checkout, the same place through the link,
/// so it falls under the task that holds the checkout.
pub fn through_links(path: &Path, links: &[(PathBuf, PathBuf)]) -> PathBuf {
    links.iter().find_map(|(real, link)| {
        let rest = path.strip_prefix(real).ok()?;
        Some(if rest.as_os_str().is_empty() { link.clone() } else { link.join(rest) })
    }).unwrap_or_else(|| path.to_path_buf())
}

/// Removes a task: each worktree in its folder (`git worktree remove`, which refuses one with
/// changes), then each link to a main checkout (the link only), then the folder. Branches stay.
/// Stops at the first worktree that cannot go.
pub fn remove_task(dir: &Path) -> Result<(), String> {
    let entries: Vec<PathBuf> = std::fs::read_dir(dir).map_err(|e| e.to_string())?.flatten().map(|e| e.path()).collect();
    for wt in entries.iter().filter(|p| !p.is_symlink() && p.join(".git").is_file()) {
        let common = git(wt, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        let out = Command::new("git").arg("--git-dir").arg(common.trim()).args(["worktree", "remove"]).arg(wt)
            .output().map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(format!("{}: {}", self::name(wt), String::from_utf8_lossy(&out.stderr).trim()));
        }
    }
    for link in entries.iter().filter(|p| p.is_symlink()) {
        std::fs::remove_file(link).map_err(|e| format!("{}: {e}", self::name(link)))?;
    }
    std::fs::remove_dir(dir).map_err(|_| {
        let left: Vec<String> = std::fs::read_dir(dir).into_iter().flatten().flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        format!("{} still holds {}", crate::store::tilde(dir), left.join(", "))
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
    fn removing_a_task_drops_its_links_but_not_the_checkouts() {
        let root = std::env::temp_dir().join(format!("paddock-remove-{}", std::process::id()));
        let (checkout, task) = (root.join("dev/alpha"), root.join("wt/task"));
        std::fs::create_dir_all(checkout.join(".git")).unwrap();
        std::fs::write(checkout.join("work.txt"), "kept").unwrap();
        std::fs::create_dir_all(&task).unwrap();
        std::os::unix::fs::symlink(&checkout, task.join("alpha")).unwrap();
        assert_eq!(super::links(std::slice::from_ref(&task)), vec![(checkout.canonicalize().unwrap(), task.join("alpha"))]);
        super::remove_task(&task).unwrap();
        assert!(!task.exists());
        assert_eq!(std::fs::read_to_string(checkout.join("work.txt")).unwrap(), "kept");
        std::fs::remove_dir_all(&root).ok();
    }
}
