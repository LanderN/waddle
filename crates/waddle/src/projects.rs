//! Tasks on disk. A task is the folder `~/.waddle/tasks/<task-slug>/`, holding one link per repo
//! it works on, named after the repo: to the worktree the chat made for it
//! (`~/.worktrees/<task-slug>/<repo>`, by the owner's rules) or to the repo's main checkout.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use waddle_protocol::model::ProjectInfo;

const PROJECTS_FILE: &str = ".projects";
/// The task's hand-set timer target (`waddle task issue`), one line.
const ISSUE_FILE: &str = ".issue";
/// The task's display title (`waddle task title`), one line; the folder keeps its slug.
const TITLE_FILE: &str = ".title";
/// What a task folder holds besides its links.
const META_FILES: [&str; 3] = [PROJECTS_FILE, ISSUE_FILE, TITLE_FILE];

pub fn name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// `Fix the Core's boot!` → `fix-the-core-s-boot`.
pub fn slug(name: &str) -> String {
    let dashed: String = name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    dashed.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-")
}

/// `~/.waddle/tasks`: every folder in it is a task.
pub fn tasks_dir() -> PathBuf {
    crate::store::home().join(".waddle/tasks")
}

/// Whether `task` is a folder directly under `.waddle/tasks` on its machine.
pub fn is_task_folder(task: &Path) -> bool {
    let (machine, path) = crate::machine::split(task);
    if machine.is_none() {
        path.parent() == Some(tasks_dir().as_path())
    } else {
        path.parent().is_some_and(|p| p.ends_with(".waddle/tasks"))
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

/// Scans depth-1 non-hidden directories under `project_roots` in `settings.json` (none if unset),
/// plus the git repos directly inside a depth-1 directory that is not itself a repo
/// (`~/dev/Asano_S4/clogics`). It never looks inside a repo, so submodules stay out.
pub fn scan_projects() -> Vec<ProjectInfo> {
    scan_projects_in(&crate::store::settings(), &crate::store::home())
}

fn scan_projects_in(settings: &serde_json::Value, home: &Path) -> Vec<ProjectInfo> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in settings["project_roots"].as_array().into_iter().flatten().filter_map(serde_json::Value::as_str) {
        let Some(root) = crate::store::expand_dir(raw, home) else { continue };
        for path in visible_dirs(&root) {
            let repo = path.join(".git").exists();
            let nested = if repo { vec![] } else { visible_dirs(&path) };
            let nested_repos = nested.into_iter().filter(|p| p.join(".git").exists());
            for (path, repo) in std::iter::once((path, repo)).chain(nested_repos.map(|p| (p, true))) {
                let key = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if seen.insert(key) {
                    let display = crate::store::tilde_with_home(&path, home);
                    out.push(ProjectInfo { path, display, repo });
                }
            }
        }
    }
    out.sort_by(|a, b| {
        name(&a.path)
            .to_lowercase()
            .cmp(&name(&b.path).to_lowercase())
            .then_with(|| a.display.to_lowercase().cmp(&b.display.to_lowercase()))
    });
    out
}

/// The non-hidden directories directly in `dir`, sorted.
fn visible_dirs(dir: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs
}

/// How many projects the New task dialog lists as recently used.
const RECENT_LIMIT: usize = 10;

/// `recent` with the projects `used` for a new task moved to the front, deduplicated, capped.
pub fn remember_recent(recent: &[String], used: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    used.iter().chain(recent).filter(|p| seen.insert(p.as_str())).take(RECENT_LIMIT).cloned().collect()
}

/// Saves a task's selected context project paths in its folder (no file written when empty).
pub fn write_projects(task: &Path, projects: &[String]) -> Result<(), String> {
    write_projects_in(task, projects, &crate::store::home())
}

fn write_projects_in(task: &Path, projects: &[String], home: &Path) -> Result<(), String> {
    let mut seen = HashSet::new();
    let mut lines = Vec::new();
    for raw in projects {
        if raw.contains(['\n', '\r']) {
            continue;
        }
        let Some(path) = crate::store::expand_dir(raw, home) else { continue };
        let key = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if seen.insert(key) {
            lines.push(path.to_string_lossy().into_owned());
        }
    }
    if lines.is_empty() {
        return Ok(());
    }
    let body = format!("{}\n", lines.join("\n"));
    std::fs::write(task.join(PROJECTS_FILE), body).map_err(|e| format!("{PROJECTS_FILE}: {e}"))
}

/// Existing context project directories saved for `task`.
pub fn task_projects(task: &Path) -> Vec<PathBuf> {
    task_projects_in(task, &crate::store::home())
}

pub(crate) fn task_projects_in(task: &Path, home: &Path) -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string(task.join(PROJECTS_FILE)) else {
        return vec![];
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for line in text.lines() {
        let Some(path) = crate::store::expand_dir(line, home) else { continue };
        if !path.is_dir() {
            continue;
        }
        let key = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if seen.insert(key) {
            out.push(path);
        }
    }
    out
}

/// The timer target set by hand for `task`, which wins over the one its branches and name give.
pub fn task_issue(task: &Path) -> Option<String> {
    read_line(task, ISSUE_FILE)
}

/// Sets `task`'s timer target (see `task_issue`), or clears it. An issue key comes uppercased
/// (`cor-1640` → `COR-1640`).
pub fn set_task_issue(task: &Path, issue: Option<&str>) -> Result<(), String> {
    let issue = issue.map(|i| {
        let upper = i.trim().to_ascii_uppercase();
        if waddle_protocol::time::is_issue_key(&upper) { upper } else { i.to_string() }
    });
    write_line(task, ISSUE_FILE, "an issue", issue.as_deref())
}

/// The title `task` shows in place of the name its slug gives.
pub fn task_title(task: &Path) -> Option<String> {
    read_line(task, TITLE_FILE)
}

/// Sets `task`'s title (see `task_title`), or clears it.
pub fn set_task_title(task: &Path, title: Option<&str>) -> Result<(), String> {
    write_line(task, TITLE_FILE, "a title", title)
}

/// The first line of the task's meta file `file`, trimmed, unless empty.
fn read_line(task: &Path, file: &str) -> Option<String> {
    let text = std::fs::read_to_string(task.join(file)).ok()?;
    text.lines().next().map(str::trim).filter(|l| !l.is_empty()).map(String::from)
}

/// Writes `value` as the task's meta file `file`, or removes the file when `value` is empty. The
/// folder keeps its modification time, which orders the sidebar.
fn write_line(task: &Path, file: &str, what: &str, value: Option<&str>) -> Result<(), String> {
    let path = task.join(file);
    let modified = std::fs::metadata(task).and_then(|m| m.modified()).map_err(|e| e.to_string())?;
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) if v.contains(['\n', '\r']) => return Err(format!("{what} is one line")),
        Some(v) => std::fs::write(&path, format!("{v}\n")).map_err(|e| format!("{file}: {e}"))?,
        None => match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("{file}: {e}")),
            _ => {}
        },
    }
    std::fs::File::open(task).and_then(|f| f.set_modified(modified)).map_err(|e| e.to_string())
}

/// Every task folder: the folders directly under `~/.waddle/tasks`.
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

/// What in a task folder `remove` would leave behind: everything but its links and `META_FILES`.
pub fn leftovers(task: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(task).into_iter().flatten().flatten()
        .filter(|e| !e.path().is_symlink() && !META_FILES.iter().any(|m| e.file_name() == *m))
        .map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

/// Moves `path` to the freedesktop trash with `gio trash`, else `trash` (trash-cli); it stays when
/// neither works.
pub fn trash(path: &Path) -> Result<(), String> {
    let mut failure = "neither gio nor trash is installed".to_string();
    for (program, args) in [("gio", &["trash"][..]), ("trash", &[][..])] {
        match Command::new(program).args(args).arg(path).output() {
            Ok(out) if out.status.success() => return Ok(()),
            Ok(out) => failure = format!("{program}: {}", String::from_utf8_lossy(&out.stderr).trim()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => failure = format!("{program}: {e}"),
        }
    }
    Err(failure)
}

/// Removes a task (see `remove`), its worktrees being those under `~/.worktrees/<task-slug>/`,
/// moving its `leftovers` to the trash first when `trash_leftovers`.
pub fn remove_task(task: &Path, trash_leftovers: bool) -> Result<(), String> {
    remove(task, &worktrees_of(task), trash_leftovers.then_some(&trash))
}

/// Moves a path out of the way, as `trash` does.
type Trash<'a> = &'a dyn Fn(&Path) -> Result<(), String>;

/// Removes the task folder `task`: the worktrees its links point to under `worktrees`, once
/// none of them has changes (`git status --ignore-submodules=none`, the check `git worktree
/// remove` makes; one with changes stops it before anything is removed), with `git worktree
/// remove --force`, which also removes a worktree holding submodules; then `worktrees` if that
/// leaves it empty, then the links, then the leftovers through `trash`
/// when given, then the folder. Branches and main checkouts stay as they are. A missing folder is
/// already removed.
fn remove(task: &Path, worktrees: &Path, trash: Option<Trash>) -> Result<(), String> {
    let entries: Vec<PathBuf> = match std::fs::read_dir(task) {
        Ok(dir) => dir.flatten().map(|e| e.path()).collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    let root = std::fs::canonicalize(worktrees).unwrap_or_else(|_| worktrees.to_path_buf());
    let own: Vec<(&PathBuf, PathBuf)> = entries.iter().filter(|p| p.is_symlink() && p.join(".git").is_file())
        .filter_map(|link| Some((link, std::fs::canonicalize(link).ok()?)))
        .filter(|(_, wt)| wt.starts_with(&root)).collect();
    for (link, wt) in &own {
        let changes = git(wt, &["status", "--porcelain", "--ignore-submodules=none"])
            .map_err(|e| format!("{}: {e}", self::name(link)))?;
        if !changes.trim().is_empty() {
            return Err(format!("{}: {} has uncommitted changes", self::name(link), crate::store::tilde(wt)));
        }
    }
    for (link, wt) in &own {
        let common = git(wt, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        let out = Command::new("git").arg("--git-dir").arg(common.trim()).args(["worktree", "remove", "--force"]).arg(wt)
            .output().map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(format!("{}: {}", self::name(link), String::from_utf8_lossy(&out.stderr).trim()));
        }
    }
    std::fs::remove_dir(worktrees).ok();
    for link in entries.iter().filter(|p| p.is_symlink()) {
        std::fs::remove_file(link).map_err(|e| format!("{}: {e}", self::name(link)))?;
    }
    for file in META_FILES {
        let meta = task.join(file);
        if meta.is_file() {
            std::fs::remove_file(&meta).map_err(|e| format!("{file}: {e}"))?;
        }
    }
    if let Some(trash) = trash {
        for name in leftovers(task) {
            trash(&task.join(&name)).map_err(|e| format!("{name}: {e}"))?;
        }
    }
    std::fs::remove_dir(task).map_err(|_| {
        let left: Vec<String> = std::fs::read_dir(task).into_iter().flatten().flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        format!("{} still holds {}", crate::store::tilde(task), left.join(", "))
    })
}

pub(crate) fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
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
        let root = std::env::temp_dir().join(format!("waddle-remove-{}", std::process::id()));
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
        super::write_projects_in(&task, &[main.to_string_lossy().into_owned()], &root).unwrap();
        assert_eq!(super::task_projects_in(&task, &root), vec![main.clone()]);
        assert!(super::is_main(&task.join("main-alpha")) && !super::is_main(&task.join("alpha")));
        assert_eq!(super::links(std::slice::from_ref(&task)).len(), 2);
        super::remove(&task, &wts, None).unwrap();
        assert!(!task.exists() && !wts.exists());
        super::remove(&task, &wts, None).unwrap();
        assert_eq!(std::fs::read_to_string(main.join("work.txt")).unwrap(), "kept");
        git(&main, &["rev-parse", "--verify", "-q", "refs/heads/fix/t"]);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_task_with_a_dirty_submodule_stays_whole_and_a_clean_one_is_removed() {
        let root = std::env::temp_dir().join(format!("waddle-submodules-{}", std::process::id()));
        let git = |dir: &Path, args: &[&str]| assert!(std::process::Command::new("git").arg("-C").arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "protocol.file.allow=always"]).args(args)
            .output().unwrap().status.success(), "git {args:?}");
        let (lib, sup, alpha) = (root.join("dev/lib"), root.join("dev/super"), root.join("dev/alpha"));
        let (wts, task) = (root.join("worktrees/t"), root.join("tasks/t"));
        for repo in [&lib, &sup, &alpha] {
            std::fs::create_dir_all(repo).unwrap();
            git(repo, &["init", "-q", "-b", "main"]);
        }
        std::fs::write(lib.join("lib.txt"), "lib").unwrap();
        git(&lib, &["add", "."]);
        git(&lib, &["commit", "-q", "-m", "lib"]);
        git(&alpha, &["commit", "-q", "--allow-empty", "-m", "init"]);
        git(&sup, &["submodule", "add", "-q", lib.to_str().unwrap(), "lib"]);
        git(&sup, &["commit", "-q", "-m", "add lib"]);
        std::fs::create_dir_all(&task).unwrap();
        for (repo, name) in [(&sup, "super"), (&alpha, "alpha")] {
            git(repo, &["worktree", "add", "-q", "-b", "fix/t", wts.join(name).to_str().unwrap()]);
            std::os::unix::fs::symlink(wts.join(name), task.join(name)).unwrap();
        }
        git(&wts.join("super"), &["submodule", "update", "-q", "--init"]);
        std::fs::write(wts.join("super/lib/lib.txt"), "changed").unwrap();
        let err = super::remove(&task, &wts, None).unwrap_err();
        assert!(err.starts_with("super: ") && err.ends_with("has uncommitted changes"), "{err}");
        assert!(wts.join("alpha/.git").is_file() && wts.join("super/.git").is_file() && task.join("alpha").is_symlink());
        std::fs::write(wts.join("super/lib/lib.txt"), "lib").unwrap();
        super::remove(&task, &wts, None).unwrap();
        assert!(!task.exists() && !wts.exists());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn leftovers_block_removal_until_trashed() {
        let root = std::env::temp_dir().join(format!("waddle-leftovers-{}", std::process::id()));
        let (task, bin, main) = (root.join("tasks/t"), root.join("bin"), root.join("dev/alpha"));
        std::fs::create_dir_all(task.join("scratchpad")).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(main.join(".git")).unwrap();
        std::fs::write(task.join("notes.txt"), "x").unwrap();
        std::os::unix::fs::symlink(&main, task.join("alpha")).unwrap();
        super::write_projects_in(&task, &[main.to_string_lossy().into_owned()], &root).unwrap();
        assert_eq!(super::task_issue(&task), None);
        let modified = std::fs::metadata(&task).unwrap().modified().unwrap();
        super::set_task_issue(&task, Some(" cor-1631 ")).unwrap();
        assert_eq!(super::task_issue(&task).as_deref(), Some("COR-1631"));
        assert_eq!(std::fs::metadata(&task).unwrap().modified().unwrap(), modified);
        super::set_task_issue(&task, None).unwrap();
        super::set_task_issue(&task, None).unwrap();
        assert_eq!(super::task_issue(&task), None);
        super::set_task_issue(&task, Some("Support")).unwrap();
        super::set_task_title(&task, Some(" Boot from the network ")).unwrap();
        assert_eq!(super::task_title(&task).as_deref(), Some("Boot from the network"));
        assert!(super::set_task_title(&task, Some("two\nlines")).is_err());
        super::set_task_title(&task, Some("")).unwrap();
        assert_eq!(super::task_title(&task), None);
        super::set_task_title(&task, Some("Boot from the network")).unwrap();
        assert_eq!(std::fs::metadata(&task).unwrap().modified().unwrap(), modified);
        assert_eq!(super::leftovers(&task), ["notes.txt", "scratchpad"]);
        let err = super::remove(&task, &root.join("worktrees/t"), None).unwrap_err();
        assert!(err.ends_with("still holds notes.txt, scratchpad") || err.ends_with("still holds scratchpad, notes.txt"), "{err}");
        let to_bin = |p: &Path| std::fs::rename(p, bin.join(p.file_name().unwrap())).map_err(|e| e.to_string());
        super::remove(&task, &root.join("worktrees/t"), Some(&to_bin)).unwrap();
        assert!(!task.exists() && bin.join("scratchpad").is_dir() && bin.join("notes.txt").is_file() && main.exists());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn recent_projects_put_the_latest_use_first_without_repeats() {
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let recent = names(&["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]);
        assert_eq!(super::remember_recent(&recent, &names(&["k", "c"])), names(&["k", "c", "a", "b", "d", "e", "f", "g", "h", "i"]));
        assert_eq!(super::remember_recent(&recent, &[]), recent);
    }

    #[test]
    fn scans_configured_project_roots_without_defaults() {
        let root = std::env::temp_dir().join(format!("waddle-scan-projects-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        let dev = home.join("dev");
        let ws = root.join("workspaces");
        std::fs::create_dir_all(dev.join("waddle/.git")).unwrap();
        std::fs::create_dir_all(dev.join("waddle/sub/.git")).unwrap();
        std::fs::create_dir_all(dev.join("group/clogics/.git")).unwrap();
        std::fs::create_dir_all(dev.join("group/plain")).unwrap();
        std::fs::create_dir_all(dev.join("group/.hidden/.git")).unwrap();
        std::fs::create_dir_all(dev.join("group/deeper/repo/.git")).unwrap();
        std::fs::create_dir_all(dev.join(".hidden")).unwrap();
        std::fs::write(dev.join("file.txt"), "not a dir").unwrap();
        std::fs::create_dir_all(ws.join("miel")).unwrap();
        std::os::unix::fs::symlink(dev.join("waddle"), ws.join("waddle-dup")).unwrap();

        assert!(super::scan_projects_in(&serde_json::json!({}), &home).is_empty());

        let settings = serde_json::json!({
            "project_roots": ["~/dev", ws.to_string_lossy(), "~/missing", "relative"]
        });
        let found = super::scan_projects_in(&settings, &home);
        // A plain folder's repos are listed beside it; nothing deeper, nothing inside a repo.
        let listed: Vec<(&str, bool)> = found.iter().map(|p| (p.display.as_str(), p.repo)).collect();
        let miel = ws.join("miel").display().to_string();
        assert_eq!(listed, [
            ("~/dev/group/clogics", true),
            ("~/dev/group", false),
            (miel.as_str(), false),
            ("~/dev/waddle", true),
        ]);
        assert_eq!(crate::store::expand_dir("~//dev/waddle", &home), Some(dev.join("waddle")));
        assert_eq!(crate::store::expand_dir("~///", &home), Some(home.clone()));
        std::fs::remove_dir_all(&root).ok();
    }
}
