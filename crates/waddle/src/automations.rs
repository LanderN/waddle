//! Task automations: `automations/<name>.toml` in the config folder, each a cron line (see
//! `schedules`) and a prompt. A run makes a new task with a worktree of a local project on its own
//! branch and one chat that starts with the prompt:
//!
//! ```toml
//! cron = "0 7 * * 1-5"
//! prompt = "Run cargo update, build and test."
//! project = "~/dev/waddle"
//! agent = "claude"      # optional: claude, antigravity or codex; else the default agent
//! model = "opus"        # optional, as are effort
//! cleanup_days = 7      # optional: finished runs' tasks older than this are removed
//! notes = true          # optional: the run reads automations/<name>/notes.md first
//! ```
//!
//! Each run is a line in `automations/<name>/runs.jsonl` in the state folder.

use std::path::PathBuf;

use serde::Deserialize;
use waddle_protocol::agent::Agent;
use waddle_protocol::model::{AutomationRun, RunOutcome, Status, TaskAutomation};

use crate::schedules::{self, Cron};
use crate::{projects, store};

pub const CLEANUP_DAYS: u32 = 7;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    cron: String,
    prompt: String,
    project: String,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    cleanup_days: Option<u32>,
    #[serde(default)]
    notes: bool,
}

/// `automations/` in the config folder.
pub fn dir() -> PathBuf {
    store::config_dir().join("automations")
}

fn file_of(name: &str) -> PathBuf {
    dir().join(format!("{name}.toml"))
}

/// The folder holding the automation's `notes.md`, beside its file.
pub fn notes_dir(name: &str) -> PathBuf {
    dir().join(name)
}

fn runs_file(name: &str) -> PathBuf {
    store::state_dir().join("automations").join(name).join("runs.jsonl")
}

/// A name that makes a file name, a task slug and a branch: one line, no slashes, not hidden.
pub fn valid_name(name: &str) -> bool {
    name == name.trim()
        && name.chars().count() <= 64
        && !name.starts_with('.')
        && !name.chars().any(|c| c == '/' || c == '\\' || c.is_control())
        && !projects::slug(name).is_empty()
}

pub fn parse(name: &str, text: &str) -> Result<TaskAutomation, String> {
    let f: File = toml::from_str(text).map_err(|e| e.to_string())?;
    let agent = f.agent.map(|a| Agent::parse(&a).ok_or(format!("unknown agent {a}"))).transpose()?;
    let a = TaskAutomation {
        name: name.to_string(),
        cron: f.cron,
        prompt: f.prompt.trim().to_string(),
        project: f.project,
        agent,
        model: f.model.filter(|m| !m.is_empty()),
        effort: f.effort.filter(|e| !e.is_empty()),
        cleanup_days: f.cleanup_days.unwrap_or(CLEANUP_DAYS),
        notes: f.notes,
    };
    check(&a)?;
    Ok(a)
}

fn check(a: &TaskAutomation) -> Result<(), String> {
    if !valid_name(&a.name) { return Err(format!("{:?} is not a name for an automation", a.name)) }
    Cron::parse(a.cron.trim())?;
    if a.prompt.trim().is_empty() { return Err("the prompt is empty".into()) }
    if a.project.trim().is_empty() { return Err("no project".into()) }
    Ok(())
}

/// An automation file's settings and modification time in seconds since the epoch, or why it
/// doesn't parse.
pub type Read = Result<(TaskAutomation, i64), String>;

/// Every automation file, by name.
pub fn list() -> Vec<(String, Read)> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir()).into_iter().flatten().flatten().map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "toml") && p.is_file()).collect();
    files.sort();
    files.into_iter().filter_map(|path| {
        let name = path.file_stem()?.to_string_lossy().into_owned();
        let read = std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|text| {
            let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
            Ok((parse(&name, &text)?, mtime))
        });
        Some((name.clone(), read.map_err(|e| format!("{}: {e}", path.display()))))
    }).collect()
}

/// Automation `name`, read from its file.
pub fn read(name: &str) -> Result<TaskAutomation, String> {
    let text = std::fs::read_to_string(file_of(name)).map_err(|e| format!("{}: {e}", store::tilde(&file_of(name))))?;
    parse(name, &text)
}

/// Writes automation `new`: a new file with no `old`, else over the file, keeping its comments and
/// formatting (see `rewrite`).
pub fn save(old: Option<&TaskAutomation>, new: &TaskAutomation) -> Result<(), String> {
    let path = file_of(&new.name);
    if old.is_some_and(|o| o.name != new.name) { return Err("an automation keeps its name".into()) }
    let project = store::expand_dir(&new.project, &store::home()).ok_or(format!("{}: no such folder", new.project))?;
    if !project.join(".git").exists() { return Err(format!("{} is not a git repo", store::tilde(&project))) }
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.to_string()),
    };
    let out = rewrite(text.as_deref(), old, new)?;
    std::fs::create_dir_all(dir()).map_err(|e| e.to_string())?;
    std::fs::write(&path, out).map_err(|e| format!("{}: {e}", store::tilde(&path)))
}

/// `text` (none for a file not there yet) holding `new`, each field rewritten only where it
/// changed. Refuses an automation that doesn't check out, a new one whose file exists, and a file
/// that no longer holds `old` because it changed since it was read.
pub fn rewrite(text: Option<&str>, old: Option<&TaskAutomation>, new: &TaskAutomation) -> Result<String, String> {
    check(new)?;
    match (text, old) {
        (Some(_), None) => return Err(format!("an automation named {} exists", new.name)),
        (None, Some(_)) => return Err("changed since the list was read; nothing was saved".into()),
        (Some(t), Some(old)) if parse(&new.name, t).ok().as_ref() != Some(old) => {
            return Err("changed since the list was read; nothing was saved".into());
        }
        _ => {}
    }
    let mut doc: toml_edit::DocumentMut = text.unwrap_or("").parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    let table = doc.as_table_mut();
    let text = |s: &str| Some(toml_edit::Value::from(s.trim()));
    let opt = |s: &Option<String>| s.as_deref().filter(|s| !s.trim().is_empty()).and_then(text);
    put(table, "cron", text(&new.cron));
    put(table, "prompt", text(&new.prompt));
    put(table, "project", text(&new.project));
    put(table, "agent", new.agent.map(|a| a.id().into()));
    put(table, "model", opt(&new.model));
    put(table, "effort", opt(&new.effort));
    let days = (new.cleanup_days != CLEANUP_DAYS || table.contains_key("cleanup_days")).then(|| i64::from(new.cleanup_days).into());
    put(table, "cleanup_days", days);
    put(table, "notes", new.notes.then(|| true.into()));
    Ok(doc.to_string())
}

/// Sets `key` to `value` unless it holds that already, or removes it with no `value`.
fn put(table: &mut toml_edit::Table, key: &str, value: Option<toml_edit::Value>) {
    let Some(value) = value else {
        table.remove(key);
        return;
    };
    let same = table.get(key).and_then(|i| i.as_value()).is_some_and(|old| match (old, &value) {
        (toml_edit::Value::String(a), toml_edit::Value::String(b)) => a.value().trim() == b.value(),
        (toml_edit::Value::Integer(a), toml_edit::Value::Integer(b)) => a.value() == b.value(),
        (toml_edit::Value::Boolean(a), toml_edit::Value::Boolean(b)) => a.value() == b.value(),
        _ => false,
    });
    if !same { schedules::set_value(table, key, value) }
}

/// The automation's runs, oldest first; a line that doesn't parse is skipped.
pub fn runs(name: &str) -> Vec<AutomationRun> {
    std::fs::read_to_string(runs_file(name)).unwrap_or_default().lines()
        .filter_map(|l| serde_json::from_str(l).ok()).collect()
}

/// Adds run `run` to the automation's log.
pub fn log(name: &str, run: &AutomationRun) -> Result<(), String> {
    use std::io::Write;
    let path = runs_file(name);
    std::fs::create_dir_all(path.parent().expect("in a folder")).map_err(|e| e.to_string())?;
    let line = serde_json::to_string(run).map_err(|e| e.to_string())?;
    std::fs::OpenOptions::new().create(true).append(true).open(&path)
        .and_then(|mut f| writeln!(f, "{line}")).map_err(|e| format!("{}: {e}", store::tilde(&path)))
}

/// Rewrites the line of run `run.at` in the automation's log.
pub fn update(name: &str, run: &AutomationRun) -> Result<(), String> {
    let path = runs_file(name);
    let mut all = runs(name);
    let Some(old) = all.iter_mut().rev().find(|r| r.at == run.at) else { return log(name, run) };
    *old = run.clone();
    let mut text = String::new();
    for r in &all {
        text.push_str(&serde_json::to_string(r).map_err(|e| e.to_string())?);
        text.push('\n');
    }
    std::fs::write(&path, text).map_err(|e| format!("{}: {e}", store::tilde(&path)))
}

/// The local time of `secs` since the epoch.
fn local(secs: i64) -> libc::tm {
    let t = secs as libc::time_t;
    // SAFETY: `localtime_r` writes only into `tm`.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    tm
}

/// `20261218-0700`, in local time.
fn stamp(at: i64) -> String {
    let t = local(at);
    format!("{}{:02}{:02}-{:02}{:02}", t.tm_year + 1900, t.tm_mon + 1, t.tm_mday, t.tm_hour, t.tm_min)
}

/// The folder name of run `at`'s task: `auto-<name>-<yyyymmdd-hhmm>`.
pub fn task_slug(name: &str, at: i64) -> String {
    format!("auto-{}-{}", projects::slug(name), stamp(at))
}

/// The branch of run `at`'s worktree: `auto/<name>-<yyyymmdd-hhmm>`.
pub fn branch(name: &str, at: i64) -> String {
    format!("auto/{}-{}", projects::slug(name), stamp(at))
}

/// The title of run `at`'s task: `<name> · 18 Dec`.
pub fn task_title(name: &str, at: i64) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let t = local(at);
    format!("{name} · {} {}", t.tm_mday, MONTHS[t.tm_mon.clamp(0, 11) as usize])
}

/// The latest minute `cron` matches after `after` and no later than `now`: a server that was down
/// or asleep across several runs makes one, for the latest.
pub fn latest_due(cron: &Cron, after: i64, now: i64) -> Option<i64> {
    let mut due = cron.next_after(after).filter(|t| *t <= now)?;
    while let Some(next) = cron.next_after(due).filter(|t| *t <= now) {
        due = next;
    }
    Some(due)
}

/// Whether a run due now is skipped: the last run that wasn't is still working or waiting on the
/// owner.
pub fn busy(runs: &[AutomationRun]) -> bool {
    runs.iter().rev().find(|r| r.outcome != RunOutcome::Skipped)
        .is_some_and(|r| matches!(r.outcome, RunOutcome::Started | RunOutcome::NeedsYou))
}

/// A run's outcome now, from the statuses of its task's chats.
pub fn outcome(logged: RunOutcome, chats: &[Status]) -> RunOutcome {
    if chats.contains(&Status::Blocked) {
        RunOutcome::NeedsYou
    } else if chats.contains(&Status::Working) {
        RunOutcome::Started
    } else if chats.iter().any(|s| matches!(s, Status::Done | Status::Idle)) {
        RunOutcome::Done
    } else if logged == RunOutcome::Started {
        // Its chat ended mid-turn, or is gone.
        RunOutcome::Failed
    } else {
        logged
    }
}

/// The runs whose tasks cleanup removes at `now`: finished more than `days` ago, not tried before.
pub fn to_clean(runs: &[AutomationRun], now: i64, days: u32) -> Vec<i64> {
    runs.iter()
        .filter(|r| r.outcome == RunOutcome::Done && !r.cleaned && r.task.is_some() && r.at + i64::from(days) * 86400 <= now)
        .map(|r| r.at).collect()
}

/// The run's first message: a note on what it is, then the prompt.
pub fn first_message(a: &TaskAutomation) -> String {
    let mut note = format!(
        "This is an automated run of the Waddle automation \"{}\" ({}). Don't push or open merge requests unless the prompt below says so.",
        a.name, schedules::describe(a.cron.trim()),
    );
    if a.notes {
        let notes = store::tilde(&notes_dir(&a.name).join("notes.md"));
        note.push_str(&format!(" Read `{notes}` first if it exists, and append to it only when the prompt asks."));
    }
    format!("{note}\n\n{}", a.prompt)
}

/// Makes run `at`'s task: the folder with its title and project, and a worktree of the project on
/// a new branch from its remote's default branch (else its `HEAD`), linked in the folder under the
/// repo's name. Removes what it made when a step fails.
pub fn make_task(a: &TaskAutomation, at: i64) -> Result<PathBuf, String> {
    let project = store::expand_dir(&a.project, &store::home()).ok_or(format!("{}: no such folder", a.project))?;
    if !project.join(".git").exists() {
        return Err(format!("{} is not a git repo", store::tilde(&project)));
    }
    let task = projects::create_task(&task_slug(&a.name, at))?;
    let made = (|| {
        projects::set_task_title(&task, Some(&task_title(&a.name, at)))?;
        projects::write_projects(&task, std::slice::from_ref(&a.project))?;
        let repo = projects::name(&project);
        let worktree = projects::worktrees_of(&task).join(&repo);
        let base = if projects::git(&project, &["rev-parse", "--verify", "-q", "refs/remotes/origin/HEAD"]).is_ok() { "origin/HEAD" } else { "HEAD" };
        let wt = worktree.to_string_lossy();
        projects::git(&project, &["worktree", "add", "-q", "-b", &branch(&a.name, at), &wt, base])?;
        std::os::unix::fs::symlink(&worktree, task.join(&repo)).map_err(|e| e.to_string())?;
        if a.notes {
            std::fs::create_dir_all(notes_dir(&a.name)).map_err(|e| e.to_string())?;
        }
        Ok::<_, String>(())
    })();
    match made {
        Ok(()) => Ok(task),
        Err(e) => {
            let _ = projects::remove_task(&task, false);
            Err(e)
        }
    }
}

/// Seconds since the epoch, at the start of the current minute.
pub fn minute_now() -> i64 {
    (store::now_ms() / 60_000 * 60) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auto() -> TaskAutomation {
        TaskAutomation {
            name: "Dependency bumps".into(),
            cron: "0 7 * * 1-5".into(),
            prompt: "Run cargo update".into(),
            project: "~/dev/waddle".into(),
            agent: None,
            model: None,
            effort: None,
            cleanup_days: CLEANUP_DAYS,
            notes: false,
        }
    }

    #[test]
    fn writes_a_new_file_and_rewrites_only_what_changed() {
        let a = auto();
        let text = rewrite(None, None, &a).unwrap();
        assert_eq!(parse(&a.name, &text).unwrap(), a);
        assert!(!text.contains("cleanup_days") && !text.contains("notes") && !text.contains("agent"), "{text}");

        let file = "# Weekday bumps\ncron = \"0 7 * * 1-5\"   # at seven\nprompt = '''\nRun cargo update\n'''\nproject = \"~/dev/waddle\"\n";
        let b = TaskAutomation { agent: Some(Agent::Codex), model: Some("gpt-5.5".into()), cleanup_days: 3, notes: true, ..a.clone() };
        let out = rewrite(Some(file), Some(&a), &b).unwrap();
        assert!(out.starts_with(file), "{out}");
        assert_eq!(parse(&a.name, &out).unwrap(), b);
        // Back again: the optional keys go, a kept cleanup_days stays.
        let c = TaskAutomation { cleanup_days: CLEANUP_DAYS, ..a.clone() };
        let back = rewrite(Some(&out), Some(&b), &c).unwrap();
        assert_eq!(parse(&a.name, &back).unwrap(), c);
        assert!(back.starts_with(file) && back.contains("cleanup_days = 7") && !back.contains("agent"), "{back}");

        // The cron line alone changes: its comment stays.
        let d = TaskAutomation { cron: "30 6 * * 1-5".into(), ..a.clone() };
        assert_eq!(rewrite(Some(file), Some(&a), &d).unwrap(), file.replace("0 7", "30 6"));
    }

    #[test]
    fn refuses_a_changed_file_a_taken_name_and_bad_fields() {
        let a = auto();
        let file = rewrite(None, None, &a).unwrap();
        let read = TaskAutomation { prompt: "Something else".into(), ..a.clone() };
        assert!(rewrite(Some(&file), Some(&read), &a).unwrap_err().contains("changed"));
        assert!(rewrite(None, Some(&a), &a).unwrap_err().contains("changed"));
        assert!(rewrite(Some(&file), None, &a).unwrap_err().contains("exists"));
        for bad in [
            TaskAutomation { cron: "61 7 * * *".into(), ..a.clone() },
            TaskAutomation { prompt: " ".into(), ..a.clone() },
            TaskAutomation { project: "".into(), ..a.clone() },
            TaskAutomation { name: "a/b".into(), ..a.clone() },
        ] {
            assert!(rewrite(None, None, &bad).is_err(), "{bad:?}");
        }
        assert!(parse("x", "cron = \"0 7 * * *\"\nprompt = \"p\"\nproject = \"~/x\"\nextra = 1\n").is_err());
        assert!(parse("x", "cron = \"0 7 * * *\"\nprompt = \"p\"\nproject = \"~/x\"\nagent = \"gpt\"\n").is_err());
    }

    /// Local 2026-12-`day` `hour`:`minute` in seconds since the epoch.
    fn dec(day: i32, hour: i32, minute: i32) -> i64 {
        // SAFETY: `mktime` only normalises the `tm` it is given.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        (tm.tm_year, tm.tm_mon, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_isdst) = (126, 11, day, hour, minute, -1);
        unsafe { libc::mktime(&mut tm) as i64 }
    }

    #[test]
    fn runs_once_for_the_latest_missed_minute() {
        // Thursday 2026-12-17 and Friday 18th.
        let cron = Cron::parse("0 7 * * 1-5").unwrap();
        assert_eq!(latest_due(&cron, dec(17, 6, 0), dec(17, 7, 0)), Some(dec(17, 7, 0)));
        assert_eq!(latest_due(&cron, dec(17, 7, 0), dec(17, 7, 1)), None);
        // Asleep from Wednesday to Friday 9:00: Friday's run, once.
        assert_eq!(latest_due(&cron, dec(16, 6, 0), dec(18, 9, 0)), Some(dec(18, 7, 0)));
        let every = Cron::parse("*/15 * * * *").unwrap();
        assert_eq!(latest_due(&every, dec(17, 9, 0), dec(17, 11, 20)), Some(dec(17, 11, 15)));
    }

    #[test]
    fn a_working_or_waiting_run_skips_the_next_and_cleanup_takes_old_finished_ones() {
        let run = |at: i64, outcome, cleaned| AutomationRun { at, task: Some(PathBuf::from("/t")), outcome, note: None, cleaned };
        assert!(busy(&[run(0, RunOutcome::Started, false)]));
        assert!(busy(&[run(0, RunOutcome::NeedsYou, false), run(1, RunOutcome::Skipped, false)]));
        assert!(!busy(&[run(0, RunOutcome::Started, false), run(1, RunOutcome::Done, false)]));
        assert!(!busy(&[run(0, RunOutcome::Failed, false)]) && !busy(&[]));

        assert_eq!(outcome(RunOutcome::Started, &[Status::Done, Status::Blocked]), RunOutcome::NeedsYou);
        assert_eq!(outcome(RunOutcome::NeedsYou, &[Status::Idle]), RunOutcome::Done);
        assert_eq!(outcome(RunOutcome::Started, &[Status::Ended]), RunOutcome::Failed);
        assert_eq!(outcome(RunOutcome::Done, &[]), RunOutcome::Done);

        let day = 86400;
        let runs = [
            run(0, RunOutcome::Done, false),
            run(1, RunOutcome::Done, true),
            run(2, RunOutcome::NeedsYou, false),
            run(3 * day, RunOutcome::Done, false),
        ];
        assert_eq!(to_clean(&runs, 7 * day + 2, 7), vec![0]);
        assert_eq!(to_clean(&runs, 10 * day, 7), vec![0, 3 * day]);
    }

    #[test]
    fn names_a_run_by_its_automation_and_minute() {
        let at = dec(18, 7, 5);
        assert_eq!(task_slug("Dependency bumps", at), "auto-dependency-bumps-20261218-0705");
        assert_eq!(branch("Dependency bumps", at), "auto/dependency-bumps-20261218-0705");
        assert_eq!(task_title("Dependency bumps", at), "Dependency bumps · 18 Dec");
        assert!(valid_name("Dependency bumps") && !valid_name(".x") && !valid_name("a/b") && !valid_name(" a") && !valid_name("--"));
        let msg = first_message(&TaskAutomation { notes: true, ..auto() });
        assert!(msg.starts_with("This is an automated run of the Waddle automation \"Dependency bumps\" (Weekdays 07:00)"), "{msg}");
        assert!(msg.contains("notes.md` first") && msg.ends_with("\n\nRun cargo update"), "{msg}");
    }
}
