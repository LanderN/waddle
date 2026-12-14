//! Tasks and bots on other machines: the machines hc reaches (`hc machine`), each running hc and
//! Paddock's own binary as `paddock` on hc's `PATH` there (ADR-0003).
//!
//! A path on another machine is written `<machine>:<path>` (`eevee:/home/agent/.paddock/tasks/x`)
//! wherever Paddock keys by folder: a session's `cwd` and `task`, a tab's task, the sidebar's
//! tasks, a terminal's `cwd`. A path on this machine is absolute, so it never reads as one.
//! `split` takes it apart where Paddock calls hc.
//!
//! Paddock asks a machine's `paddock remote …` (see `serve`) for what it reads from disk here:
//! its home, state, task, and bot folders, installed agents, making and removing tasks and bots,
//! and its tasks' merge requests.

use std::path::{Path, PathBuf};

use paddock_protocol::model::BotInfo;
use serde::{Deserialize, Serialize};

use crate::agent::Agent;
use crate::forge::RepoStatus;
use crate::{bots, forge, hc, projects, store};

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
/// transcripts, see `store`), its home and bots folders, its task folders with their repos' names
/// (see `forge::repos`), the checkouts they link to (see `projects::links`), the agents installed
/// on its `PATH`, and its bots.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Listing {
    pub state: PathBuf,
    #[serde(default)]
    pub home: Option<PathBuf>,
    #[serde(default)]
    pub bots_dir: Option<PathBuf>,
    pub tasks: Vec<(PathBuf, Vec<String>)>,
    pub links: Vec<(PathBuf, PathBuf)>,
    #[serde(default)]
    pub agents: Option<Vec<Agent>>,
    #[serde(default)]
    pub bots: Vec<BotInfo>,
}

impl Listing {
    /// The same listing with every path as Paddock keys it on `machine`.
    fn on(self, machine: &str) -> Listing {
        Listing {
            state: place(machine, &self.state),
            home: self.home,
            bots_dir: self.bots_dir.map(|d| place(machine, &d)),
            tasks: self.tasks.into_iter().map(|(t, repos)| (place(machine, &t), repos)).collect(),
            links: self.links.into_iter().map(|(real, link)| (place(machine, &real), place(machine, &link))).collect(),
            agents: self.agents,
            bots: self
                .bots
                .into_iter()
                .map(|mut b| {
                    b.machine = Some(machine.to_string());
                    b
                })
                .collect(),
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

/// Creates a bot folder on `machine` and returns it keyed by `machine`.
pub fn create_bot(machine: &str, name: &str, agent: Agent) -> Result<PathBuf, String> {
    let out = remote(machine, &["new-bot", name, agent.id()], 30)?;
    Ok(place(machine, Path::new(out.trim())))
}

/// Removes a bot on `machine` (this one when `None`).
pub fn remove_bot(machine: Option<&str>, name: &str) -> Result<(), String> {
    let Some(machine) = machine else { return bots::remove(name) };
    remote(machine, &["remove-bot", name], 30).map(|_| ())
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

const USAGE: &str = "usage: paddock remote tasks | new-task <slug> | remove-task <folder> | reviews <folder> | new-bot <name> [agent] | remove-bot <name>";

/// `paddock remote …`, run by another machine's Paddock through `hc exec`: prints JSON (a path for
/// `new-task` / `new-bot`) and exits 0, or prints why to stderr and exits 1.
pub fn serve(args: &[String]) -> i32 {
    let arg = |i: usize| args.get(i).map(String::as_str);
    let out = match (arg(0), arg(1), arg(2)) {
        (Some("tasks"), None, None) => {
            let folders = projects::task_folders();
            let tasks = folders.iter().map(|f| (f.clone(), forge::repo_names(f))).collect();
            let listing = Listing {
                state: store::state_dir(),
                home: Some(store::home()),
                bots_dir: Some(bots::dir()),
                links: projects::links(&folders),
                tasks,
                agents: Some(crate::agent::installed()),
                bots: bots::list_info(),
            };
            Ok(serde_json::to_string(&listing).unwrap())
        }
        (Some("new-task"), Some(slug), None) => projects::create_task(slug).map(|dir| dir.display().to_string()),
        (Some("remove-task"), Some(task), None) => projects::remove_task(Path::new(task)).map(|_| String::new()),
        (Some("reviews"), Some(task), None) => Ok(serde_json::to_string(&forge::statuses(Path::new(task))).unwrap()),
        (Some("new-bot"), Some(name), agent_arg) => match agent_arg {
            None => bots::create(name, Agent::Claude).map(|dir| dir.display().to_string()),
            Some(a) => match Agent::parse(a) {
                Some(agent) => bots::create(name, agent).map(|dir| dir.display().to_string()),
                None => Err(format!("unknown agent {a}")),
            },
        },
        (Some("remove-bot"), Some(name), None) => bots::remove(name).map(|_| String::new()),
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
    fn listing_preserves_agents_bots_and_defaults_legacy_fields() {
        use crate::agent::Agent;

        let full: super::Listing = serde_json::from_str(
            r#"{"state":"/s","home":"/h","bots_dir":"/c/bots","tasks":[["/t",[]]],"links":[],"agents":["claude","codex"],"bots":[{"name":"helper","agent":"codex"}]}"#,
        )
        .unwrap();
        let placed = full.on("box");
        assert_eq!(placed.home.as_deref(), Some(Path::new("/h")));
        assert_eq!(placed.bots_dir.as_deref(), Some(Path::new("box:/c/bots")));
        assert_eq!(placed.agents, Some(vec![Agent::Claude, Agent::Codex]));
        assert_eq!(placed.bots.len(), 1);
        assert_eq!(placed.bots[0].name, "helper");
        assert_eq!(placed.bots[0].agent, Agent::Codex);
        assert_eq!(placed.bots[0].machine.as_deref(), Some("box"));

        let empty_agents: super::Listing =
            serde_json::from_str(r#"{"state":"/s","tasks":[],"links":[],"agents":[]}"#).unwrap();
        assert_eq!(empty_agents.on("box").agents, Some(vec![]));

        let legacy: super::Listing =
            serde_json::from_str(r#"{"state":"/s","tasks":[],"links":[]}"#).unwrap();
        let placed_legacy = legacy.on("box");
        assert_eq!(placed_legacy.agents, None);
        assert_eq!(placed_legacy.home, None);
        assert_eq!(placed_legacy.bots_dir, None);
        assert!(placed_legacy.bots.is_empty());
    }
}
