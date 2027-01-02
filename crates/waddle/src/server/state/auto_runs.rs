//! Task automations in the server (see `crate::automations`): a run starts when its cron line is
//! due, once for the latest minute a down or sleeping server missed, unless the last run still
//! works or waits on the owner; a run's outcome follows its chat; a finished run's task is removed
//! once it is older than the automation's `cleanup_days`.

use std::collections::HashMap;

use waddle_protocol::model::{AUTOMATION_RUNS, Automation, AutomationRun, RunOutcome, Status, TaskAutomation};
use waddle_protocol::wire::ServerMsg;

use super::{Remover, ServerState, SharedState, chosen, title_of};
use crate::schedules::{self, Cron};
use crate::{automations, projects};

impl ServerState {
    /// Bots' scheduled prompts (local and peer) and local task automations, soonest first.
    pub(super) fn all_automations(&self) -> Vec<Automation> {
        let mut all: Vec<Automation> = self
            .automations
            .iter()
            .chain(self.peers.iter().flat_map(|(_, d)| d.automations.iter()))
            .chain(&self.task_automations)
            .cloned()
            .collect();
        all.sort_by_key(|a| (a.next_run.is_none(), a.next_run));
        all
    }

    pub(super) fn emit_automations(&mut self) {
        let automations = self.all_automations();
        self.broadcast(ServerMsg::AutomationsChanged { automations });
        let local = self.automations.clone();
        self.broadcast_peers(ServerMsg::AutomationsChanged { automations: local });
    }

    /// Reads the automation files and their runs, settles the runs' outcomes, starts the runs due,
    /// cleans up old ones, and sends the list when it changed. Runs start, settle and clean only
    /// once hc has listed its terminals, which the chats' statuses come from.
    pub(super) fn tick_automations(&mut self, shared: &SharedState, errors: &mut HashMap<String, String>) {
        let now = automations::minute_now();
        let mut list = vec![];
        let mut origins = HashMap::new();
        for (name, file) in automations::list() {
            let (a, mtime) = match file {
                Ok(f) => {
                    errors.remove(&name);
                    f
                }
                Err(e) => {
                    if errors.get(&name) != Some(&e) {
                        errors.insert(name, e.clone());
                        self.broadcast(ServerMsg::Error { message: e });
                    }
                    continue;
                }
            };
            let mut runs = automations::runs(&name);
            let cron = Cron::parse(a.cron.trim()).expect("`automations::parse` checked it");
            if self.listed {
                self.settle_runs(&name, &mut runs);
                // A new or edited file doesn't run for a minute that passed before it was written.
                let after = runs.last().map_or(mtime, |r| r.at.max(mtime));
                if let Some(at) = automations::latest_due(&cron, after, now) {
                    if automations::busy(&runs) {
                        let run = AutomationRun { at, task: None, outcome: RunOutcome::Skipped, note: None, cleaned: false };
                        self.log_run(&name, &run);
                        runs.push(run);
                    } else if let Some(run) = self.start_run(shared, &a, at) {
                        runs.push(run);
                    }
                }
                for at in automations::to_clean(&runs, now, a.cleanup_days) {
                    let run = runs.iter_mut().find(|r| r.at == at).expect("`to_clean` picked it");
                    run.cleaned = true;
                    let (run, task) = (run.clone(), run.task.clone().expect("`to_clean` picks runs with a task"));
                    if let Err(e) = automations::update(&name, &run) {
                        self.broadcast(ServerMsg::Error { message: e });
                        continue;
                    }
                    self.remove_task(shared, Remover::Automation { name: name.clone(), at }, task, false);
                }
            }
            for r in &runs {
                if let Some(task) = &r.task {
                    origins.insert(task.clone(), (name.clone(), r.at));
                }
            }
            list.push(Automation {
                bot: String::new(),
                index: 0,
                cron: a.cron.clone(),
                schedule: schedules::describe(a.cron.trim()),
                next_run: cron.next_after(now),
                prompt: a.prompt.clone(),
                runs: runs.iter().rev().take(AUTOMATION_RUNS).cloned().collect(),
                task: Some(a),
            });
        }
        if self.auto_tasks != origins {
            self.auto_tasks = origins;
            self.emit_tasks();
        }
        if self.task_automations != list {
            self.task_automations = list;
            self.emit_automations();
        }
    }

    /// Brings each run's outcome up to date with its task's chats, while its task is there.
    fn settle_runs(&mut self, name: &str, runs: &mut [AutomationRun]) {
        for run in runs.iter_mut().filter(|r| !r.cleaned) {
            let Some(task) = run.task.clone() else { continue };
            if self.auto_making.contains(&task) || !self.folders.contains(&task) {
                continue;
            }
            let chats: Vec<(String, Status)> = self.sessions.iter()
                .filter(|s| !s.archived && s.folder() == task)
                .map(|s| (s.id.clone(), Status::of(self.word(&s.id))))
                .collect();
            let statuses: Vec<Status> = chats.iter().map(|c| c.1).collect();
            let outcome = automations::outcome(run.outcome, &statuses);
            if outcome == run.outcome {
                continue;
            }
            run.outcome = outcome;
            self.log_run(name, run);
            if outcome == RunOutcome::Failed {
                let session = chats.first().map(|c| c.0.clone()).unwrap_or_default();
                self.notify_run(name, session, "Run failed: its chat ended".into());
            }
        }
    }

    /// Starts run `at` of automation `a`: logs it, then makes its task off the lock and starts
    /// its chat with the first message. A failure marks the run failed and notifies.
    pub(super) fn start_run(&mut self, shared: &SharedState, a: &TaskAutomation, at: i64) -> Option<AutomationRun> {
        let task = projects::tasks_dir().join(automations::task_slug(&a.name, at));
        let run = AutomationRun { at, task: Some(task.clone()), outcome: RunOutcome::Started, note: None, cleaned: false };
        if let Err(e) = automations::log(&a.name, &run) {
            self.broadcast(ServerMsg::Error { message: e });
            return None;
        }
        self.auto_making.insert(task.clone());
        let (a, shared) = (a.clone(), shared.clone());
        self.rt.spawn(async move {
            let made = {
                let a = a.clone();
                tokio::task::spawn_blocking(move || automations::make_task(&a, at)).await.unwrap_or_else(|e| Err(e.to_string()))
            };
            let mut st = shared.lock().await;
            st.auto_making.remove(&task);
            let started = made.and_then(|dir| {
                st.add_task(&dir);
                let agent = a.agent.unwrap_or_else(|| st.default_agent_on(None));
                let mode = st.settings.mode.clone();
                let id = st.new_chat(dir.clone(), Some(dir), agent, chosen(a.model.clone()), chosen(a.effort.clone()), mode.as_deref());
                // Named after the prompt, not the note before it, until the agent's title comes.
                if let Some(s) = st.sessions.iter_mut().find(|s| s.id == id) {
                    s.title = title_of(&a.prompt);
                }
                st.send_message(&shared, &id, automations::first_message(&a), false)
            });
            if let Err(e) = started {
                let run = AutomationRun { at, task: task.exists().then_some(task), outcome: RunOutcome::Failed, note: Some(e.clone()), cleaned: false };
                st.log_run(&a.name, &run);
                st.notify_run(&a.name, String::new(), format!("Run failed: {e}"));
            }
            st.automations_saved.notify_one();
        });
        Some(run)
    }

    /// Records why cleanup left run `at`'s task.
    pub(super) fn note_run(&mut self, name: &str, at: i64, note: String) {
        let Some(mut run) = automations::runs(name).into_iter().rev().find(|r| r.at == at) else { return };
        run.note = Some(note);
        self.log_run(name, &run);
        self.automations_saved.notify_one();
    }

    fn log_run(&mut self, name: &str, run: &AutomationRun) {
        if let Err(message) = automations::update(name, run) {
            self.broadcast(ServerMsg::Error { message });
        }
    }

    /// Notifies the windows and push subscribers as a chat's status change does.
    fn notify_run(&mut self, name: &str, session: String, body: String) {
        if !self.settings.notifications {
            return;
        }
        let title = name.to_string();
        self.push.send_all(&self.rt, session.clone(), title.clone(), body.clone(), self.badge_count());
        self.broadcast(ServerMsg::Notify { session, title, body });
    }
}

