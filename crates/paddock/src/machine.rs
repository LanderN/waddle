//! Tasks on other machines: the machines hc reaches (`hc machine`), each running hc and Paddock's
//! own binary as `paddock` on hc's `PATH` there (ADR-0003).
//!
//! A path on another machine is written `<machine>:<path>` (`eevee:/home/agent/.paddock/tasks/x`)
//! wherever Paddock keys by folder: a session's `cwd` and `task`, a tab's task, the sidebar's
//! tasks, a terminal's `cwd`. A path on this machine is absolute, so it never reads as one.
//! `split` takes it apart where Paddock calls hc.
//!
//! Paddock asks a machine's `paddock remote …` (see `serve`) for what it reads from disk here:
//! its task folders and links, making and removing a task, and its tasks' merge requests.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::agent::Agent;
use crate::forge::RepoStatus;
use crate::{forge, hc, projects};

/// `path` on `machine`, as Paddock keys it.
pub fn place(machine: &str, path: &Path) -> PathBuf {
    PathBuf::from(format!("{machine}:{}", path.display()))
}

/// The machine a path is on (none for this one) and the path there.
pub fn split(path: &Path) -> (Option<&str>, &Path) {
    let text = path.to_str().unwrap_or_default();
    match text.split_once(':') {
        Some((machine, rest)) if !machine.is_empty() && !machine.contains('/') && rest.starts_with('/') =>
            (Some(machine), Path::new(rest)),
        _ => (None, path),
    }
}

/// What `paddock remote tasks` reports: the machine's state folder (where its bridges write
/// transcripts, see `store`), its task folders with their repos' names (see `forge::repos`),
/// the checkouts they link to (see `projects::links`), and the agents installed on its `PATH`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Listing {
    pub state: PathBuf,
    pub tasks: Vec<(PathBuf, Vec<String>)>,
    pub links: Vec<(PathBuf, PathBuf)>,
    #[serde(default)]
    pub agents: Option<Vec<Agent>>,
}

impl Listing {
    /// The same listing with every path as Paddock keys it on `machine`.
    fn on(self, machine: &str) -> Listing {
        Listing {
            state: place(machine, &self.state),
            tasks: self.tasks.into_iter().map(|(t, repos)| (place(machine, &t), repos)).collect(),
            links: self.links.into_iter().map(|(real, link)| (place(machine, &real), place(machine, &link))).collect(),
            agents: self.agents,
        }
    }
}

/// The machine's listing (see `Listing`), its paths as Paddock keys them.
pub fn listing(machine: &str) -> Result<Listing, String> {
    let out = remote(machine, &["tasks"], 30)?;
    serde_json::from_str::<Listing>(&out).map(|l| l.on(machine)).map_err(|e| format!("{machine}: {e}"))
}

/// Makes the empty task folder `slug` on the machine and returns it.
pub fn create_task(machine: &str, slug: &str) -> Result<PathBuf, String> {
    let out = remote(machine, &["new-task", slug], 30)?;
    Ok(place(machine, Path::new(out.trim())))
}

/// Removes a task on its machine (see `projects::remove_task`).
pub fn remove_task(task: &Path) -> Result<(), String> {
    let (Some(machine), path) = split(task) else { return projects::remove_task(task) };
    remote(machine, &["remove-task", &path.to_string_lossy()], 600).map(|_| ())
}

/// The merge requests of a task's repos, looked up on its machine. When that fails, each of the
/// repos `names` (its machine's listing) is unknown.
pub fn reviews(task: &Path, names: &[String]) -> Vec<RepoStatus> {
    let (Some(machine), path) = split(task) else { return forge::statuses(task) };
    let out = remote(machine, &["reviews", &path.to_string_lossy()], 600);
    out.ok().and_then(|o| serde_json::from_str(&o).ok()).unwrap_or_else(|| names.iter()
        .map(|repo| RepoStatus { repo: repo.clone(), branch: None, review: forge::Review::Unknown, main: false, on_default: false }).collect())
}

/// Writes the file `path`, here or on its machine.
pub fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    match split(path) {
        (Some(machine), path) => hc::write_file(machine, path, bytes),
        (None, _) => std::fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display())),
    }
}

/// `paddock remote <args>` on `machine`, ended after `timeout` seconds.
fn remote(machine: &str, args: &[&str], timeout: u32) -> Result<String, String> {
    let mut argv = vec!["paddock", "remote"];
    argv.extend(args);
    hc::exec(machine, &argv, timeout).map_err(|e| format!("{machine}: {e}"))
}

const USAGE: &str = "usage: paddock remote tasks | new-task <slug> | remove-task <folder> | reviews <folder>";

/// `paddock remote …`, run by another machine's Paddock through `hc exec`: prints JSON (a path for
/// `new-task`) and exits 0, or prints why to stderr and exits 1.
pub fn serve(args: &[String]) -> i32 {
    let arg = |i: usize| args.get(i).map(String::as_str);
    let out = match (arg(0), arg(1)) {
        (Some("tasks"), None) => {
            let folders = projects::task_folders();
            let tasks = folders.iter().map(|f| (f.clone(), forge::repo_names(f))).collect();
            let listing = Listing {
                state: crate::store::state_dir(),
                links: projects::links(&folders),
                tasks,
                agents: Some(crate::agent::installed()),
            };
            Ok(serde_json::to_string(&listing).unwrap())
        }
        (Some("new-task"), Some(slug)) => projects::create_task(slug).map(|dir| dir.display().to_string()),
        (Some("remove-task"), Some(task)) => projects::remove_task(Path::new(task)).map(|_| String::new()),
        (Some("reviews"), Some(task)) => Ok(serde_json::to_string(&forge::statuses(Path::new(task))).unwrap()),
        _ => Err(USAGE.to_string()),
    };
    match out {
        Ok(text) => { println!("{text}"); 0 }
        Err(e) => { eprintln!("{e}"); 1 }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[test]
    fn a_place_on_a_machine_splits_back_and_a_local_path_stays() {
        let on = super::place("eevee", Path::new("/home/agent/.paddock/tasks/x"));
        assert_eq!(on.to_str(), Some("eevee:/home/agent/.paddock/tasks/x"));
        assert_eq!(super::split(&on), (Some("eevee"), Path::new("/home/agent/.paddock/tasks/x")));
        assert!(on.join("repo").starts_with(&on));
        assert_eq!(super::split(Path::new("/home/a:b/c")), (None, Path::new("/home/a:b/c")));
    }

    #[test]
    fn listing_preserves_agents_and_defaults_missing_field_to_none() {
        use crate::agent::Agent;

        let with_agents: super::Listing = serde_json::from_str(
            r#"{"state":"/s","tasks":[["/t",[]]],"links":[],"agents":["claude","codex"]}"#,
        )
        .unwrap();
        let placed = with_agents.on("box");
        assert_eq!(placed.agents, Some(vec![Agent::Claude, Agent::Codex]));

        let empty_agents: super::Listing =
            serde_json::from_str(r#"{"state":"/s","tasks":[],"links":[],"agents":[]}"#).unwrap();
        assert_eq!(empty_agents.on("box").agents, Some(vec![]));

        let legacy: super::Listing =
            serde_json::from_str(r#"{"state":"/s","tasks":[],"links":[]}"#).unwrap();
        assert_eq!(legacy.on("box").agents, None);
    }
}
