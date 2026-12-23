//! `waddle bridge`: the program inside each session's hc terminal.
//!
//! It runs claude in stream-json mode on pipes and connects it to the terminal:
//! - input: what hc pastes into the terminal (`hc send`, from Waddle or another agent) becomes a
//!   user message; a pasted line that is already a stream-json object (a control_response, an
//!   image message, a permission or question answer) goes to claude as it is. Esc or ctrl+c (`hc interrupt`) interrupts the turn.
//!   A `waddle_queue` object holds a user message until the running turn ends (see `release`).
//!   Each user message gets a uuid and a `sent` line in the transcript, so the chat shows it at
//!   once and knows it was taken in when claude replays it with that uuid.
//! - output: every line claude prints is appended to the session's transcript (see
//!   `store::transcript_path`), which Waddle renders; the terminal shows a readable summary so
//!   `hc read` works for people and other agents.
//! - status: OSC 7501 reports (working, blocked, done, idle) so hc, `hc wait` and Waddle's inbox
//!   know where the session is.
//!
//! A bot's bridge also restarts claude once its context passes `BOT_CONTEXT_LIMIT`, after asking it
//! to save what matters to MEMORY.md.
//!
//! When a turn ends on the plan's usage limit, the bridge sends "continue" once the limit resets
//! (see `AutoResume`).
//!
//! A `waddle_bash` object runs a shell command, as Claude Code's bash mode does (see
//! `start_bash`).

use std::collections::{HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;

use serde_json::{Value, json};
use waddle_protocol::chat::{looks_like_command, model_label};

use crate::store;

/// The share of the context window after which a bot saves its memory and starts over.
pub(crate) const BOT_CONTEXT_LIMIT: f64 = 0.7;
/// Tells the agent about `waddle split`, `waddle panes`, `waddle ls`, `waddle chat new`, `waddle task new`, `waddle task issue`, `waddle task title` and `waddle show` (see `control`), and `waddle todo` (see `todos`).
const SPLIT_NOTE: &str = "To run something long-running or interactive that the person should see (a dev server, a watcher, a test run, logs), run `waddle split --name <name> -- <command> [args…]`: it opens the command in a terminal pane to the right of this chat (add `--place down` only when the person asks for it) and prints its hc address, for `hc read` (while it runs: hc keeps no screen once it exits), `hc wait`, `hc send` and `hc kill`. Name each split by its purpose (build, test, server, logs) and reuse the name: the next command with that name ends what still runs there and takes the same pane. Open another name only for something that must run at the same time. When the person points at a pane that is already open (\"the right pane\"), run `waddle panes`: it lists the panes beside this chat with their position, name and hc address. To run a command in one, use `waddle split --pane <address> -- <command>` (it ends what runs there); to type into the shell or program running there, `hc send <address> \"<text>\"`. Run `waddle ls [--all] [--json]` to list Waddle's active tasks and sessions. `waddle chat new [--prompt <text>|-]` opens another agent chat in this task, in a pane to the right of this chat (add `--place down` only when the person asks for it), and prints its session id and hc address (`waddle chat --help` for the agent and its settings). `waddle task new [--project <dir>]… --prompt <text>|-` is only for separate work: it starts a new task with its own folder and agent chat (`waddle task --help`). `waddle show <file>…` opens images in Waddle's image viewer for the person. `waddle todo list|add|update|close` reads and keeps the owner's todo list (`waddle todo --help`). Waddle's bots (long-lived assistants listed by `waddle ls`, where `done` means idle, not ended) take messages with `hc send bot-<name> \"<message>\"`. `waddle task issue <KEY>|clear` links a Linear issue to this chat's task as its timer target; otherwise the task's branches and name give it. When the task turns out to be about something else than its name says, rename it with `waddle task title \"<title>\"`.";

/// Tells an agent whose replies Waddle's chat view shows (not a CLI chat's terminal) what renders there (see `markdown.rs` in waddle-ui).
const MARKDOWN_NOTE: &str = "Your replies render as markdown in Waddle's chat view (tables, fenced code with a language tag where shell blocks get a Run button, images as `![alt](/absolute/path.png)`, links, task lists); write plain prose and use these only where they help the reader, not for decoration.";

/// `note` with `MARKDOWN_NOTE`, for the bridges whose chats show in the chat view.
pub(crate) fn chat_view_note(note: String) -> String {
    format!("{note}\n\n{MARKDOWN_NOTE}")
}

/// Tells the agent to link each repo it works on into the task folder, so the sidebar shows them (see `forge::repos`),
/// and lists any context folders selected when creating the task.
fn task_note(task: &std::path::Path) -> String {
    task_note_for(task, &crate::projects::task_projects(task))
}

fn task_note_for(task: &std::path::Path, projects: &[PathBuf]) -> String {
    let (dir, slug) = (task.display(), crate::projects::name(task));
    let mut note = format!("{dir} is this task's folder. Before you change a repo, link it here, named after the repo: \
        `ln -s <path> {dir}/<repo>`, where <path> is the worktree you made for it (~/.worktrees/{slug}/<repo>, per your rules) \
        or its main checkout. Don't switch the branch of a main checkout that another task links or that is not on its default branch; \
        make a worktree instead. For a second branch or MR of a repo this task already links, make another worktree \
        (~/.worktrees/{slug}/<repo>-<short-branch>) and link it as `{dir}/<repo>-<short-branch>`. \
        Waddle's sidebar shows each link with its branch and MR.");
    if !projects.is_empty() {
        let list: Vec<String> = projects.iter().map(|p| p.display().to_string()).collect();
        note.push_str(&format!("\n\nContext folders for this task: {}.", list.join(", ")));
    }
    note
}

/// The system prompt note for a session: `waddle split` and, in a task folder, where links go.
pub(crate) fn system_note(task: Option<&std::path::Path>) -> String {
    let task = task.filter(|t| t.parent() == Some(&crate::projects::tasks_dir()));
    match task {
        Some(task) => format!("{SPLIT_NOTE}\n\n{}", task_note(task)),
        None => SPLIT_NOTE.to_string(),
    }
}

/// Configured `add_dirs` from `settings.json`, tilde-expanded, existing directories only, deduplicated.
fn configured_add_dirs(settings: &Value, home: &std::path::Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for raw in settings["add_dirs"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        let Some(path) = store::expand_dir(raw, home) else { continue };
        if !path.is_dir() {
            continue;
        }
        let real = std::fs::canonicalize(&path).unwrap_or(path);
        if !dirs.iter().any(|d| real.starts_with(d)) {
            dirs.retain(|d| !d.starts_with(&real));
            dirs.push(real);
        }
    }
    dirs
}

/// Dedicated parent directories of `WADDLE_SOCKET` and `HC_TERMINAL_SOCKET` so sandboxed agents
/// can run `waddle split`, `waddle ls`, and `hc`. Skips shared runtime roots (`/`, `/tmp`,
/// `/run`, `/run/user/<uid>`, `$XDG_RUNTIME_DIR`).
fn socket_dirs() -> Vec<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .map(|p| std::fs::canonicalize(&p).unwrap_or(p));
    let candidates = [
        std::env::var_os("WADDLE_SOCKET").map(PathBuf::from),
        std::env::var_os("HC_TERMINAL_SOCKET").map(PathBuf::from),
    ];
    socket_dirs_from(&candidates, runtime.as_deref())
}

fn is_shared_runtime_root(dir: &std::path::Path, runtime: Option<&std::path::Path>) -> bool {
    if runtime.is_some_and(|r| dir == r) {
        return true;
    }
    if matches!(dir.to_str(), Some("/" | "/tmp" | "/run" | "/var/run")) {
        return true;
    }
    // Never expose all of `/run/user/<uid>` (holds D-Bus, systemd, Wayland/X11, ssh-agent).
    dir.parent() == Some(std::path::Path::new("/run/user"))
}

fn socket_dirs_from(sockets: &[Option<PathBuf>], runtime: Option<&std::path::Path>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for sock in sockets.iter().flatten() {
        let Some(parent) = sock.parent() else { continue };
        if !parent.is_absolute() || !parent.is_dir() {
            continue;
        }
        let real = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
        if is_shared_runtime_root(&real, runtime) {
            continue;
        }
        if !dirs.iter().any(|d| real.starts_with(d)) {
            dirs.retain(|d| !d.starts_with(&real));
            dirs.push(real);
        }
    }
    dirs
}

/// Extra workspace directories for a session: `add_dirs` from `settings.json`, dedicated socket
/// directories (`WADDLE_SOCKET`, `HC_TERMINAL_SOCKET`), plus, in a task folder, its worktree
/// root (`~/.worktrees/<slug>`), linked repos, and selected context folders.
pub(crate) fn extra_dirs(task: Option<&std::path::Path>) -> Vec<PathBuf> {
    let mut configured = configured_add_dirs(&crate::store::settings(), &crate::store::home());
    for dir in socket_dirs() {
        if !configured.iter().any(|d| dir.starts_with(d)) {
            configured.push(dir);
        }
    }
    let task = task.filter(|t| t.parent() == Some(&crate::projects::tasks_dir()));
    let worktrees = task.map(crate::projects::worktrees_of);
    let selected = task.map(crate::projects::task_projects).unwrap_or_default();
    extra_dirs_for(task, worktrees, selected, configured)
}

fn extra_dirs_for(
    task: Option<&std::path::Path>,
    worktrees: Option<PathBuf>,
    selected: Vec<PathBuf>,
    mut dirs: Vec<PathBuf>,
) -> Vec<PathBuf> {
    if let (Some(task), Some(worktrees)) = (task, worktrees) {
        let wt_canon = std::fs::canonicalize(&worktrees).unwrap_or_else(|_| worktrees.clone());
        if !dirs.iter().any(|d| wt_canon.starts_with(d)) {
            dirs.push(worktrees);
        }
        let mut links: Vec<PathBuf> = crate::projects::links(std::slice::from_ref(&task.to_path_buf()))
            .into_iter()
            .map(|(real, _)| real)
            .collect();
        links.sort();
        for real in links {
            if !real.starts_with(&wt_canon) && !dirs.iter().any(|d| real.starts_with(d)) {
                dirs.push(real);
            }
        }
        for path in selected {
            let real = std::fs::canonicalize(&path).unwrap_or(path);
            if !real.starts_with(&wt_canon) && !dirs.iter().any(|d| real.starts_with(d)) {
                dirs.push(real);
            }
        }
    }
    dirs
}

/// System prompt note including bot `SOUL.md` / `MEMORY.md` inline (for agents that don't expand `@file` imports).
pub(crate) fn system_note_with_bot(args: &Args) -> String {
    let mut note = system_note(args.task.as_deref());
    if args.bot {
        let cwd = std::env::current_dir().unwrap_or_default();
        if let Ok(soul) = std::fs::read_to_string(cwd.join("SOUL.md"))
            && !soul.trim().is_empty()
        {
            note.push_str("\n\n");
            note.push_str(soul.trim());
        }
        if let Ok(memory) = std::fs::read_to_string(cwd.join("MEMORY.md"))
            && !memory.trim().is_empty()
        {
            note.push_str("\n\n");
            note.push_str(memory.trim());
        }
        note.push_str(
            "\n\nYour context is restarted or compacted when it fills up; only `SOUL.md` and `MEMORY.md` (in this folder) carry over in full. \
             Keep `MEMORY.md` current: open work, decisions, and what the owner told you. Edit it as things change, not only \
             when asked, and keep it short. Never edit `SOUL.md` unless the owner asks.",
        );
    }
    note
}

/// `PATH` with this binary's directory appended so agents can invoke `waddle split`.
pub(crate) fn path_with_own_exe() -> Option<std::ffi::OsString> {
    let dir = crate::hc::own_exe().ok()?.parent()?.to_path_buf();
    let mut paths: Vec<PathBuf> = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
    if !paths.iter().any(|p| p == &dir) { paths.push(dir) }
    std::env::join_paths(paths).ok()
}

/// Starts with "[waddle] " so the chat shows it as Waddle's note, not the owner's message.
pub(crate) const SAVE_MEMORY: &str = "[waddle] Your context is nearly full and you will be restarted with a fresh one after this turn. Update MEMORY.md now with everything you need to keep: open work, decisions, what the owner told you. Reply only \"saved\".";

pub struct Args {
    pub session: String,
    pub agent: crate::agent::Agent,
    /// The task folder it works in, for the note on where the task's repos go.
    pub task: Option<PathBuf>,
    pub resume: bool,
    pub bot: bool,
    /// Runs the agent's own interactive CLI instead of Waddle's chat (see `bridge_cli`).
    pub cli: bool,
    /// Model, effort and permission mode picked in the composer.
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<String>,
}

enum Event {
    /// A line claude printed; the number tells a restarted claude from the one before it.
    Out(u32, String),
    /// claude's stdout closed.
    Exited(u32),
    /// Text submitted in the terminal.
    Submit(String),
    Interrupt,
    /// An auto-resume's time came; the number tells it from one cancelled since.
    Resume(u64),
    /// A `!` command ended: the message with its output, for claude (see `start_bash`).
    BashDone(Value),
}

pub fn run(args: Args) -> ! {
    if args.cli { crate::bridge_cli::run(args) }
    crate::snapshot::remove_archived(&store::load(), &args.session, crate::snapshot::store_dir);
    match args.agent {
        crate::agent::Agent::Claude => run_claude(args),
        crate::agent::Agent::Antigravity => crate::bridge_agy::run(args),
        crate::agent::Agent::Codex => crate::bridge_codex::run(args),
    }
}

fn run_claude(mut args: Args) -> ! {
    let transcript = store::transcript_path(&args.session);
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open(&transcript)
        .unwrap_or_else(|e| fail(&format!("cannot open {}: {e}", transcript.display())));
    let first = store::first_message_path(&args.session);

    let (tx, rx) = mpsc::channel();
    let _raw = RawMode::enable();
    // Bracketed paste, so a multi-line paste arrives as one message.
    print!("\x1b[?2004h");
    spawn_input(tx.clone(), Event::Submit, || Event::Interrupt);

    // claude's project folder is named after the folder it starts in: this process's.
    let (config, cwd) = (claude_config_dir(), std::env::current_dir().unwrap_or_default());
    let resume_id = args.resume.then(|| last_session_id(&transcript)).flatten()
        .map(|id| latest_claude_id(&config, &cwd, &id));
    if args.resume {
        for line in cli_turns(&config, &cwd, &std::fs::read_to_string(&transcript).unwrap_or_default()) {
            writeln!(log, "{line}").ok();
        }
    }
    let fresh_id = (!args.resume || resume_id.is_none()).then(|| fresh_claude_id(&args.session));
    let mut generation = 0;
    let mut claude = Claude::start(&args, resume_id.as_deref(), fresh_id.as_deref(), generation, tx.clone());
    // Marks where claude started and ended, for the chat's running subagents and its clock; `queue` / `queue_ops` advertise queue capabilities.
    writeln!(log, "{}", json!({"type": "waddle", "event": "started", "queue": true, "queue_ops": true, "written_at": crate::probes::format_utc(crate::probes::now())})).ok();
    // The last list, until claude answers.
    let models = store::claude_models();
    if !models.is_empty() { writeln!(log, "{}", models_line(&models)).ok(); }
    status("idle");

    if let Ok(text) = std::fs::read_to_string(&first) {
        let _ = std::fs::remove_file(&first);
        tx.send(Event::Submit(text)).ok();
    }

    // A bot that asked claude to save its memory restarts once that turn ends.
    let mut saving_memory = false;
    let mut context_used = 0u64;
    // Subagents still running, and whether a turn is.
    let mut tasks = HashSet::new();
    let mut turn_running = false;
    // Messages queued while a turn runs: they go to claude, joined, once it ends.
    let mut queue: Vec<Value> = vec![];
    let mut tool_input = None;
    let mut auto = AutoResume::default();
    // `!` commands: the running one's process group, those waiting for it or a turn to end, and
    // the output of one that ended during a turn claude started itself.
    let (mut bash, mut bash_queue, mut bash_out) = (None::<Option<i32>>, VecDeque::<(Value, String)>::new(), None::<Value>);
    let mut snapshots = crate::snapshot::TurnTracker::new(args.task.clone(), cwd.clone(), crate::snapshot::store_dir(&args.session));
    for event in rx {
        match event {
            Event::Submit(text) => {
                let line = to_input_line(&text);
                let mut v = serde_json::from_str::<Value>(&line).unwrap_or(Value::Null);
                // The owner's own message takes over from a pending resume.
                if matches!(v["type"].as_str(), Some("waddle_resume_cancel" | "user" | "waddle_queue" | "waddle_queue_now"))
                    && auto.cancel()
                {
                    writeln!(log, "{}", json!({"type": "waddle", "event": "auto_resume", "at": null})).ok();
                }
                if v["type"] == "waddle_resume_cancel" { continue }
                // Also drops a message an earlier claude never took in (see `Transcript::unsent`).
                if v["type"] == "waddle_queue_drop" {
                    if let Some(uuid) = v["uuid"].as_str() {
                        drop_queued(&mut queue, uuid);
                        bash_queue.retain(|(m, _)| m["uuid"] != uuid);
                        writeln!(log, "{}", json!({"type": "waddle", "event": "dropped", "uuid": uuid})).ok();
                    }
                    continue;
                }
                if v["type"] == "waddle_queue_now" {
                    if let Some(uuid) = v["uuid"].as_str() && let Some(message) = take_queued(&mut queue, uuid) {
                        writeln!(log, "{}", sent_line(&message, &[uuid.to_string()])).ok();
                        snapshots.begin();
                        status("working");
                        turn_running = true;
                        claude.send(&message.to_string());
                    }
                    continue;
                }
                if v["type"] == "waddle_queue" {
                    let message = v["message"].take();
                    if turn_running || bash.is_some() {
                        hold(&mut log, &mut queue, message);
                        continue;
                    }
                    v = message;
                }
                if let Some(command) = v["command"].as_str().filter(|_| v["type"] == "waddle_bash").map(String::from) {
                    // A `!` message as the chat shows it while it waits.
                    let mut v = waddle_protocol::chat::user_message(&format!("!{command}"), &[]);
                    let uuid = stamp(&mut v);
                    if turn_running || bash.is_some() {
                        writeln!(log, "{}", json!({"type": "waddle", "event": "queued", "uuid": uuid, "message": v["message"]})).ok();
                        bash_queue.push_back((v, command));
                    } else {
                        bash = Some(start_bash(&mut claude, v, &command, tx.clone()));
                    }
                    continue;
                }
                // claude doesn't replay its built-in commands (`/clear`, `/cost`): log what was
                // sent. A leading-slash message is a command only when shaped like one; a path such
                // as `/home/x` or `/tmp/a b.log` is an ordinary user message that must reach claude,
                // not swallowed as an unknown slash command.
                let command = text.trim();
                match classify(command, &v) {
                    Typed::Command => {
                        writeln!(log, "{}", json!({"type": "waddle", "event": "command", "text": command, "uuid": new_uuid()})).ok();
                        print!("\r\n> {command}\r\n");
                    }
                    // claude would start a turn on it before the `!` command's output.
                    Typed::SendUser if bash.is_some() => {
                        hold(&mut log, &mut queue, v);
                        continue;
                    }
                    Typed::SendUser => {
                        stamp(&mut v);
                        writeln!(log, "{}", sent_line(&v, &[])).ok();
                    }
                    Typed::Passthrough => {}
                }
                if v["type"] == "control_request" && v["request"]["subtype"] == "set_permission_mode" {
                    args.mode = crate::agent::Agent::Claude.normalize_mode(v["request"]["mode"].as_str());
                    writeln!(log, "{}", json!({"type": "waddle", "event": "mode", "mode": v["request"]["mode"]})).ok();
                }
                if v["type"] == "control_response" || v["type"] == "user" {
                    if v["type"] == "user" { snapshots.begin(); }
                    status("working");
                    turn_running = true;
                }
                claude.send(&v.to_string());
                if v["type"] == "control_request" && matches!(v["request"]["subtype"].as_str(), Some("set_model" | "apply_flag_settings")) {
                    claude.ask_defaults();
                }
            }
            Event::Interrupt => {
                // Not SIGINT: the command's processes run with it ignored.
                if let Some(Some(group)) = bash { unsafe { libc::kill(-group, libc::SIGTERM) }; }
                claude.send(&json!({"type": "control_request", "request_id": new_uuid(),
                    "request": {"subtype": "interrupt"}}).to_string());
            }
            Event::Resume(token) => {
                if auto.fire(token) {
                    writeln!(log, "{}", json!({"type": "waddle", "event": "auto_resume", "at": null})).ok();
                    let message = waddle_protocol::chat::user_message("continue", &[]);
                    tx.send(Event::Submit(json!({"type": "waddle_queue", "message": message}).to_string())).ok();
                }
            }
            Event::BashDone(message) => {
                bash = None;
                if turn_running { bash_out = Some(message) } else { claude.send(&message.to_string()) }
            }
            Event::Out(g, _) | Event::Exited(g) if g != generation => {}
            Event::Out(_, line) => {
                let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                if let Some(kept) = keep_line(&v, &line, &mut tool_input) {
                    writeln!(log, "{kept}").ok();
                }
                if let Some(models) = claude_models(&v) { store::save_claude_models(&models) }
                show(&v);
                match v["type"].as_str() {
                    Some("control_request") if v["request"]["subtype"] == "can_use_tool" => {
                        status(if v["request"]["tool_name"] == "AskUserQuestion" { "blocked:kind=question" }
                            else { "blocked:kind=permission" });
                    }
                    // claude withdrew the request it was waiting on, e.g. after an interrupt.
                    Some("control_cancel_request") => status("working"),
                    Some("assistant") => {
                        if auto.seen(&v) {
                            writeln!(log, "{}", json!({"type": "waddle", "event": "auto_resume", "at": null})).ok();
                        }
                        if let Some(u) = v["message"].get("usage") {
                            context_used = ["input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"]
                                .iter().map(|k| u[k].as_u64().unwrap_or(0)).sum();
                        }
                    }
                    // claude starts every turn with `init`, also one it starts itself for a
                    // subagent's report, a task notification or another session's message.
                    Some("system") if v["subtype"] == "init" => {
                        snapshots.begin();
                        status("working");
                        turn_running = true;
                    }
                    Some("system") => {
                        if track_task(&v, &mut tasks) && tasks.is_empty() && !turn_running {
                            if let Some(snap) = snapshots.finish() { writeln!(log, "{snap}").ok(); }
                            status("done");
                        }
                    }
                    Some("result") => {
                        turn_running = false;
                        // Subagents left running still edit files for this turn. A restart ends them.
                        if (tasks.is_empty() || saving_memory) && let Some(snap) = snapshots.finish() {
                            writeln!(log, "{snap}").ok();
                        }
                        claude.ask_defaults();
                        let on = store::settings()["auto_resume"].as_bool() != Some(false);
                        if let Some((at, token)) = auto.turn_ended(on) {
                            writeln!(log, "{}", json!({"type": "waddle", "event": "auto_resume", "at": at})).ok();
                            let tx = tx.clone();
                            std::thread::spawn(move || {
                                // Short sleeps against the wall clock, so a suspend doesn't push the resume back.
                                while crate::probes::now() < at { std::thread::sleep(std::time::Duration::from_secs(10)) }
                                tx.send(Event::Resume(token)).ok();
                            });
                        }
                        if saving_memory {
                            saving_memory = false;
                            claude.stop();
                            let id = new_uuid();
                            writeln!(log, "{}", json!({"type": "waddle", "event": "restarted", "session_id": id,
                                "written_at": crate::probes::format_utc(crate::probes::now())})).ok();
                            println!("\r\n── context restarted with MEMORY.md ──\r");
                            generation += 1;
                            claude = Claude::start(&args, None, Some(&id), generation, tx.clone());
                            tasks.clear();
                            status("done");
                        } else {
                            status(if tasks.is_empty() && bash.is_none() { "done" } else { "working" });
                            let window = v["modelUsage"].as_object()
                                .and_then(|m| m.values().filter_map(|u| u["contextWindow"].as_u64()).max())
                                .unwrap_or(200_000);
                            if args.bot && context_used as f64 > window as f64 * BOT_CONTEXT_LIMIT {
                                saving_memory = true;
                                tx.send(Event::Submit(SAVE_MEMORY.into())).ok();
                                continue;
                            }
                        }
                        // Each `!` message to claude ends in a result of its own, which brings the next step.
                        if let Some(message) = bash_out.take() {
                            claude.send(&message.to_string());
                        } else if bash.is_none() {
                            if let Some((message, command)) = bash_queue.pop_front() {
                                bash = Some(start_bash(&mut claude, message, &command, tx.clone()));
                            } else if let Some((message, ids)) = release(&mut queue) {
                                writeln!(log, "{}", sent_line(&message, &ids)).ok();
                                snapshots.begin();
                                status("working");
                                turn_running = true;
                                claude.send(&message.to_string());
                            }
                        }
                    }
                    _ => {}
                }
            }
            Event::Exited(_) => {
                if let Some(snap) = snapshots.finish() { writeln!(log, "{snap}").ok(); }
                writeln!(log, "{}", json!({"type": "waddle", "event": "exited"})).ok();
                status("idle");
                print!("\x1b[?2004l");
                drop(_raw);
                println!("\r\nclaude exited\r");
                std::process::exit(claude.wait());
            }
        }
    }
    std::process::exit(0)
}

/// Seconds after the limit's reset time that the resume waits, so the first request lands after it.
const RESUME_SLACK: i64 = 30;

/// A "continue" pending for when the plan's usage limit resets: set when a turn ends on claude's
/// limit message, dropped when the owner sends something, cancels it, or claude replies again.
#[derive(Default)]
struct AutoResume {
    /// The reset time of the limit the running turn hit.
    hit: Option<i64>,
    /// When the pending resume fires.
    at: Option<i64>,
    /// Tells the pending resume's timer from those cancelled before it.
    token: u64,
}

impl AutoResume {
    /// Notes a main-chat message from claude; true when it was a real reply that drops a pending resume.
    fn seen(&mut self, v: &Value) -> bool {
        if !v["parent_tool_use_id"].is_null() { return false }
        if let Some(resets) = waddle_protocol::chat::usage_limit(v) {
            self.hit = resets;
            return false;
        }
        v["message"]["model"] != "<synthetic>" && self.cancel()
    }

    /// At a turn's result: the time and token of a newly scheduled resume, when the turn hit the limit.
    fn turn_ended(&mut self, on: bool) -> Option<(i64, u64)> {
        let at = self.hit.take().filter(|_| on)? + RESUME_SLACK;
        if self.at == Some(at) { return None }
        self.at = Some(at);
        self.token += 1;
        Some((at, self.token))
    }

    /// Drops the pending resume; true when there was one.
    fn cancel(&mut self) -> bool {
        self.token += 1;
        self.at.take().is_some()
    }

    /// True when the timer with `token` is still the pending resume, which it then uses up.
    fn fire(&mut self, token: u64) -> bool {
        token == self.token && self.at.take().is_some()
    }
}

struct Claude {
    child: Child,
    stdin: ChildStdin,
}

impl Claude {
    fn start(args: &Args, resume: Option<&str>, session_id: Option<&str>, generation: u32, tx: mpsc::Sender<Event>) -> Claude {
        let mut cmd = Command::new("claude");
        // claude inherits this process's folder.
        crate::claude_env::apply(&mut cmd, Path::new("."));
        for (flag, val) in [("--model", &args.model), ("--effort", &args.effort)] {
            if let Some(v) = val { cmd.args([flag, v.as_str()]); }
        }
        cmd.args(claude_permission_args(args.mode.as_deref(), unsafe { libc::geteuid() } == 0));
        let session = args.session.as_str();
        // `waddle split` from claude's commands: this binary at the end of PATH, and who is calling.
        cmd.env("WADDLE_SESSION", session);
        if let Some(joined) = path_with_own_exe() { cmd.env("PATH", joined); }
        let note = chat_view_note(system_note(args.task.as_deref()));
        cmd.args(["--append-system-prompt", &note]);
        if let Some(task) = args.task.as_deref().filter(|t| t.parent() == Some(&crate::projects::tasks_dir())) {
            for dir in crate::projects::task_projects(task) {
                cmd.arg("--add-dir").arg(dir);
            }
        }
        cmd.args(["--output-format", "stream-json", "--verbose", "--input-format", "stream-json",
            "--permission-prompt-tool=stdio", "--setting-sources=user,project,local",
            // Replays user messages and control responses, so the transcript has the owner's side.
            "--include-partial-messages", "--replay-user-messages",
            // A subagent's text and thinking, tagged with its Agent call's id.
            "--forward-subagent-text",
            // A `prompt_suggestion` line after each turn: the composer's placeholder.
            "--prompt-suggestions", "true",
            // Without this thinking blocks arrive empty.
            "--settings", r#"{"showThinkingSummaries":true}"#]);
        if let Some(id) = resume {
            cmd.args(["--resume", id]);
        }
        if let Some(id) = session_id {
            cmd.args(["--session-id", id]);
        }
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit())
            .spawn().unwrap_or_else(|e| fail(&format!("cannot start claude: {e}")));
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(Event::Out(generation, line)).is_err() { return }
            }
            tx.send(Event::Exited(generation)).ok();
        });
        let mut claude = Claude { child, stdin };
        claude.ask_defaults();
        claude.ask_models();
        claude
    }

    /// Asks claude for the models it offers; `keep_line` logs the answer as a `models` line. claude
    /// takes `initialize` once per run. Prompt suggestions and subagent text are flags of `start`
    /// that `initialize` has as options too, so it asks for the same.
    fn ask_models(&mut self) {
        self.send(&json!({"type": "control_request", "request_id": MODELS_REQUEST,
            "request": {"subtype": "initialize", "promptSuggestions": true, "forwardSubagentText": true}}).to_string());
    }

    /// Asks claude for the effort and permission mode it falls back to, and its spinner verbs;
    /// `keep_line` logs the answer as a `defaults` line. claude works these out from its flags,
    /// environment, settings files and the model, so Waddle doesn't.
    fn ask_defaults(&mut self) {
        self.send(&json!({"type": "control_request", "request_id": DEFAULTS_REQUEST,
            "request": {"subtype": "get_settings"}}).to_string());
    }

    fn send(&mut self, line: &str) {
        writeln!(self.stdin, "{line}").ok();
        self.stdin.flush().ok();
    }

    /// Ends claude without letting its reader report the exit as the end of the session.
    fn stop(&mut self) {
        unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
        self.child.wait().ok();
    }

    fn wait(&mut self) -> i32 {
        self.child.wait().ok().and_then(|s| s.code()).unwrap_or(1)
    }
}

/// CLI permission flags for `claude`: enables runtime switching into `bypassPermissions`
/// (except under root unless explicitly requested, since Claude refuses the flag for root).
pub(crate) fn claude_permission_args(mode: Option<&str>, is_root: bool) -> Vec<String> {
    let mode = crate::agent::Agent::Claude.normalize_mode(mode);
    let mut out = Vec::new();
    if !is_root || mode.as_deref() == Some("bypassPermissions") {
        out.push("--allow-dangerously-skip-permissions".into());
    }
    if let Some(m) = mode {
        out.push("--permission-mode".into());
        out.push(m);
    }
    out
}

/// What the bridge does with a line typed in the chat view, once any `waddle_queue` wrapper is off
/// and `v` is the parsed input: a shaped slash command, a user message to send now (claude takes
/// one sent while a turn runs in at its next tool call), else a control line passed through
/// untouched.
#[derive(Debug, PartialEq, Eq)]
enum Typed {
    Command,
    SendUser,
    Passthrough,
}

fn classify(text: &str, v: &Value) -> Typed {
    if looks_like_command(text) {
        Typed::Command
    } else if v["type"] == "user" {
        Typed::SendUser
    } else {
        Typed::Passthrough
    }
}

/// Runs a command the owner typed after `!` (Claude Code's bash mode), sent as a `waddle_bash`
/// object so that text another agent sends never runs. Sends claude `message`, the `!` message,
/// as the command's `<bash-input>`; the output comes back as `Event::BashDone`, for a second
/// message. Both have `shouldQuery: false`, so claude stores them as its CLI stores bash mode and
/// starts no turn. The bridge holds a command sent while a turn or another command runs until
/// that ends, since claude would take such a message into the running turn. Returns the
/// command's process group, none when it could not start.
fn start_bash(claude: &mut Claude, mut message: Value, command: &str, tx: mpsc::Sender<Event>) -> Option<i32> {
    message["message"]["content"] = json!([{"type": "text", "text": format!("<bash-input>{}</bash-input>", escape_tag(command))}]);
    message["shouldQuery"] = false.into();
    claude.send(&message.to_string());
    status("working");
    use std::os::unix::process::CommandExt;
    let child = Command::new("bash").args(["-c", command])
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .process_group(0).spawn();
    let group = child.as_ref().ok().map(|c| c.id() as i32);
    std::thread::spawn(move || {
        let done = match child.and_then(|c| c.wait_with_output()) {
            Ok(out) => bash_output(&out.stdout, &out.stderr, out.status.code()),
            Err(e) => bash_output(b"", e.to_string().as_bytes(), None),
        };
        tx.send(Event::BashDone(done)).ok();
    });
    group
}

/// The most of a `!` command's stdout or stderr that goes to claude, in characters, as for its
/// own Bash calls.
const BASH_OUTPUT_LIMIT: usize = 30_000;

/// The message giving claude a `!` command's output, as Claude Code writes it; the exit code only
/// when not 0 (none: killed by a signal).
fn bash_output(stdout: &[u8], stderr: &[u8], code: Option<i32>) -> Value {
    let tag = |name: &str, bytes: &[u8]| {
        let text = String::from_utf8_lossy(bytes);
        let text = text.trim_end();
        let cut = text.char_indices().nth(BASH_OUTPUT_LIMIT).map_or(text.to_string(), |(i, _)| format!("{}\n… output truncated", &text[..i]));
        format!("<{name}>{}</{name}>", escape_tag(&cut))
    };
    let mut text = tag("bash-stdout", stdout) + &tag("bash-stderr", stderr);
    if code != Some(0) {
        text += &format!("<bash-exit-code>{}</bash-exit-code>", code.map_or("killed".into(), |c| c.to_string()));
    }
    let mut message = json!({"type": "user", "shouldQuery": false, "message": {"role": "user", "content": [{"type": "text", "text": text}]}});
    stamp(&mut message);
    message
}

/// Text inside one of claude's tags, escaped as claude escapes it.
fn escape_tag(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// What a submitted text becomes on claude's stdin: a stream-json object stays as it is, a
/// `waddle_file` object is replaced by its file's contents (see `store::spool_path`), and
/// anything else is a user message.
pub(crate) fn to_input_line(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.starts_with('{')
        && let Ok(v) = serde_json::from_str::<Value>(trimmed)
        && v.get("type").is_some()
    {
        if v["type"] == "waddle_file"
            && let Some(path) = v["path"].as_str()
            && let Ok(contents) = std::fs::read_to_string(path)
        {
            std::fs::remove_file(path).ok();
            return to_input_line(&contents);
        }
        return v.to_string();
    }
    json!({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": trimmed}]}})
        .to_string()
}

/// Gives a user message the uuid claude replays it with, so the chat can tell when claude took
/// it in; one it already has stays.
pub(crate) fn stamp(message: &mut Value) -> String {
    if message["uuid"].as_str().is_none() {
        message["uuid"] = new_uuid().into();
    }
    message["uuid"].as_str().unwrap_or_default().to_string()
}

/// The transcript line for a user message written to claude's stdin: the chat shows it as sent
/// until claude replays it. `queued` names the queued messages it joins.
pub(crate) fn sent_line(message: &Value, queued: &[String]) -> Value {
    let mut line = json!({"type": "waddle", "event": "sent", "uuid": message["uuid"], "message": message["message"]});
    if !queued.is_empty() { line["queued"] = queued.into() }
    line
}

/// Holds a user message until the running turn or `!` command ends (see `release`).
fn hold(log: &mut std::fs::File, queue: &mut Vec<Value>, mut message: Value) {
    let uuid = stamp(&mut message);
    writeln!(log, "{}", json!({"type": "waddle", "event": "queued", "uuid": uuid, "message": message["message"]})).ok();
    print!("{}", summary(&message).replacen("> ", "(queued) > ", 1));
    std::io::stdout().flush().ok();
    queue.push(message);
}

/// Removes a queued message by `uuid`, returning it if still queued.
pub(crate) fn take_queued(queue: &mut Vec<Value>, uuid: &str) -> Option<Value> {
    let pos = queue.iter().position(|m| m["uuid"].as_str() == Some(uuid))?;
    Some(queue.remove(pos))
}

/// Drops a queued message by `uuid`, returning true if it was still queued.
pub(crate) fn drop_queued(queue: &mut Vec<Value>, uuid: &str) -> bool {
    take_queued(queue, uuid).is_some()
}

/// Empties the queue into one user message, as Claude Code joins its queued messages: every
/// image, then the texts separated by blank lines. A single message goes as it is. Returns the
/// message and the uuids of the queued ones.
pub(crate) fn release(queue: &mut Vec<Value>) -> Option<(Value, Vec<String>)> {
    let ids = queue.iter().filter_map(|m| m["uuid"].as_str().map(String::from)).collect();
    if queue.len() <= 1 { return queue.pop().map(|m| (m, ids)) }
    let (mut images, mut texts) = (vec![], vec![]);
    for m in queue.drain(..) {
        match &m["message"]["content"] {
            Value::String(s) => texts.push(s.clone()),
            Value::Array(blocks) => for b in blocks {
                match b["text"].as_str() {
                    Some(t) if b["type"] == "text" => texts.push(t.to_string()),
                    _ => images.push(b.clone()),
                }
            },
            _ => {}
        }
    }
    if !texts.is_empty() { images.push(json!({"type": "text", "text": texts.join("\n\n")})) }
    let mut message = json!({"type": "user", "message": {"role": "user", "content": images}});
    stamp(&mut message);
    Some((message, ids))
}

const MODELS_REQUEST: &str = "waddle-models";

/// The models in claude's answer to `ask_models`, value and name, in the menu's order; none for any
/// other line. Older versions (`overflow`) are left out: their value is a full model id, which
/// `model_label` names.
fn claude_models(v: &Value) -> Option<Vec<(String, String)>> {
    let r = &v["response"];
    if v["type"] != "control_response" || r["request_id"] != MODELS_REQUEST { return None }
    let mut models: Vec<(String, String)> = r["response"]["models"].as_array()?.iter()
        .filter(|m| m["overflow"] != true)
        .filter_map(|m| {
            let value = m["value"].as_str()?;
            let name = match m["resolvedModel"].as_str() {
                Some(id) if value == "default" => format!("Default ({})", model_label(id)),
                _ => m["displayName"].as_str()?.to_string(),
            };
            Some((value.to_string(), name))
        })
        .collect();
    let order = crate::agent::Agent::Claude.models();
    models.sort_by_key(|(value, _)| match value.as_str() {
        "default" => 0,
        value => order.iter().position(|(v, _)| *v == Some(value)).unwrap_or(order.len()),
    });
    (!models.is_empty()).then_some(models)
}

fn models_line(models: &[(String, String)]) -> String {
    json!({"type": "waddle", "event": "models", "models": models}).to_string()
}

/// The transcript line for one of claude's lines: every line as it is, except partial messages,
/// which become small `delta` lines (Waddle shows them until the whole block arrives) or, for the
/// partial-message events Waddle doesn't stream, nothing, and `ui_invalidate`, which is dropped.
/// `tool` follows the input of the tool call claude is writing.
const DEFAULTS_REQUEST: &str = "waddle-defaults";

fn keep_line(v: &Value, line: &str, tool: &mut Option<ToolInput>) -> Option<String> {
    match v["type"].as_str()? {
        // The answer carries every settings file in full, `env` included: only the values Waddle
        // shows stay.
        "control_response" if v["response"]["request_id"] == DEFAULTS_REQUEST => {
            let r = &v["response"]["response"];
            (v["response"]["subtype"] == "success").then(|| json!({"type": "waddle", "event": "defaults",
                "effort": r["applied"]["effort"], "mode": r["effective"]["permissions"]["defaultMode"],
                "spinner_verbs": r["effective"]["spinnerVerbs"]}).to_string())
        }
        // The rest of the answer lists every command and agent and names the account.
        "control_response" if v["response"]["request_id"] == MODELS_REQUEST => claude_models(v).map(|m| models_line(&m)),
        // Partial messages keep what Waddle streams: text, the start of a thinking block, which
        // tool claude starts calling, and what that call works on once claude has written it. A
        // subagent's partials are not forwarded by claude.
        "stream_event" => {
            let e = &v["event"];
            let delta = &e["delta"];
            let kept = match (e["type"].as_str()?, delta["type"].as_str()) {
                ("content_block_delta", Some("text_delta")) => json!({"type": "delta", "text": delta["text"]}),
                ("content_block_start", _) if e["content_block"]["type"] == "thinking" => json!({"type": "delta", "thinking": true}),
                ("content_block_start", _) if e["content_block"]["type"] == "tool_use" => {
                    let name = e["content_block"]["name"].as_str().unwrap_or_default();
                    *tool = Some(ToolInput::new(name));
                    json!({"type": "delta", "tool": name})
                }
                ("content_block_delta", Some("input_json_delta")) =>
                    json!({"type": "delta", "target": tool.as_mut()?.push(delta["partial_json"].as_str()?)?}),
                _ => return None,
            };
            Some(kept.to_string())
        }
        // A redraw hint with no content, sent every second while claude runs.
        "system" if v["subtype"] == "ui_invalidate" => None,
        _ => Some(line.to_string()),
    }
}

/// The input of a tool call claude is writing, as the JSON so far, scanned for the points where
/// a top-level field's value is complete.
struct ToolInput {
    name: String,
    json: String,
    depth: u32,
    in_string: bool,
    escaped: bool,
    /// After a top-level `:`, before the next `,`.
    in_value: bool,
    target: String,
}

impl ToolInput {
    fn new(name: &str) -> ToolInput {
        ToolInput { name: name.into(), json: String::new(), depth: 0, in_string: false, escaped: false,
            in_value: false, target: String::new() }
    }

    /// Adds a piece of the input's JSON; the call's target (see `chat::tool_target`) when this
    /// piece completes a field that changes it.
    fn push(&mut self, piece: &str) -> Option<String> {
        let mut complete = None;
        for (i, c) in piece.char_indices() {
            let end = self.json.len() + i + 1;
            if self.in_string {
                match c {
                    _ if self.escaped => self.escaped = false,
                    '\\' => self.escaped = true,
                    '"' => {
                        self.in_string = false;
                        if self.depth == 1 && self.in_value { complete = Some(end) }
                    }
                    _ => {}
                }
                continue;
            }
            match c {
                '"' => self.in_string = true,
                '{' | '[' => self.depth += 1,
                '}' | ']' => {
                    self.depth = self.depth.saturating_sub(1);
                    if self.depth == 1 { complete = Some(end) }
                }
                ':' if self.depth == 1 => self.in_value = true,
                ',' if self.depth == 1 => self.in_value = false,
                _ => {}
            }
        }
        self.json.push_str(piece);
        // Everything up to a complete value, closed, is the input so far.
        let input: Value = serde_json::from_str(&format!("{}}}", &self.json[..complete?])).ok()?;
        let target = crate::chat::tool_target(&self.name, &input);
        if target.is_empty() || target == self.target { return None }
        self.target = target.clone();
        Some(target)
    }
}

/// Keeps `tasks` to the subagents claude reports running; true when `v` ended one. Background
/// commands don't count: a chat they run in is done once its turn ends.
fn track_task(v: &Value, tasks: &mut HashSet<String>) -> bool {
    let Some(id) = v["task_id"].as_str() else { return false };
    match v["subtype"].as_str() {
        Some("task_started") => { if v["task_type"] == "local_agent" { tasks.insert(id.to_string()); } false }
        Some("task_notification") => tasks.remove(id),
        Some("task_updated") => match v["patch"]["status"].as_str() {
            Some("pending" | "running") | None => false,
            Some(_) => tasks.remove(id),
        },
        _ => false,
    }
}

/// A readable line in the terminal for `hc read`.
fn show(v: &Value) {
    let mut out = String::new();
    match v["type"].as_str() {
        Some("user") => out = summary(v),
        Some("assistant") => {
            for block in v["message"]["content"].as_array().into_iter().flatten() {
                match block["type"].as_str() {
                    Some("text") => out += &format!("\r\n{}\r\n", block["text"].as_str().unwrap_or("").replace('\n', "\r\n")),
                    Some("tool_use") => out += &format!("· {} {}\r\n", block["name"].as_str().unwrap_or(""),
                        crate::chat::tool_summary(block["name"].as_str().unwrap_or(""), &block["input"])),
                    _ => {}
                }
            }
        }
        Some("control_request") if v["request"]["subtype"] == "can_use_tool" => {
            out += &format!("? permission: {}\r\n", v["request"]["tool_name"].as_str().unwrap_or(""));
        }
        _ => {}
    }
    if !out.is_empty() {
        print!("{out}");
        std::io::stdout().flush().ok();
    }
}

/// A user message's text as the terminal shows it.
pub(crate) fn summary(v: &Value) -> String {
    let mut out = String::new();
    for block in v["message"]["content"].as_array().into_iter().flatten() {
        if block["type"] == "text" {
            out += &format!("\r\n> {}\r\n", block["text"].as_str().unwrap_or("").replace('\n', "\r\n  "));
        }
    }
    if let Some(text) = v["message"]["content"].as_str() {
        out += &format!("\r\n> {}\r\n", text.replace('\n', "\r\n  "));
    }
    out
}

/// Reports the session's state to hc (`hc get`, `hc wait`, Waddle's inbox).
pub(crate) fn status(state: &str) {
    print!("\x1b]7501;state={state}\x07");
    std::io::stdout().flush().ok();
}

/// Last agent session/thread id from the transcript's last init, restart or CLI start line, for
/// resume.
pub(crate) fn last_session_id(transcript: &PathBuf) -> Option<String> {
    last_session_id_in(&std::fs::read_to_string(transcript).ok()?)
}

/// `last_session_id` of a transcript's text.
pub(crate) fn last_session_id_in(text: &str) -> Option<String> {
    text.lines().rev()
        .filter(|l| l.contains("\"subtype\":\"init\"") || l.contains("\"event\":\"restarted\"") || l.contains("\"event\":\"started\""))
        .find_map(|l| serde_json::from_str::<Value>(l).ok()?["session_id"].as_str().map(String::from))
}

/// The id a fresh claude starts with: the session's own, unless claude already has a conversation
/// by that id (a bot that switched between Waddle's chat and its CLI), which it refuses to reuse.
pub(crate) fn fresh_claude_id(session: &str) -> String {
    if claude_has_session(session) { new_uuid() } else { session.to_string() }
}

/// Claude's config folder on this machine.
pub(crate) fn claude_config_dir() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).unwrap_or_else(|| store::home().join(".claude"))
}

/// The file where claude, with config folder `config`, keeps conversation `id` that it started
/// in `cwd`: its projects folder names a cwd with every character but ASCII letters and digits
/// as `-`.
pub(crate) fn claude_transcript(config: &Path, cwd: &Path, id: &str) -> PathBuf {
    let project: String = cwd.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    config.join("projects").join(project).join(format!("{id}.jsonl"))
}

/// Claude's transcripts of the CLI started as conversation `id` (see `claude_transcript`), oldest
/// first: `/clear` moves the CLI to a new conversation in another file, whose lines still carry
/// `id` as their `session_id`. Only files written since `id`'s own are read, since a `/clear`
/// ends that one.
pub(crate) fn claude_transcripts(config: &Path, cwd: &Path, id: &str) -> Vec<PathBuf> {
    let first = claude_transcript(config, cwd, id);
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let Some(since) = modified(&first) else { return vec![first] };
    let marker = format!(r#""session_id":"{id}""#);
    let mut later: Vec<(std::time::SystemTime, PathBuf)> = first.parent().and_then(|d| std::fs::read_dir(d).ok())
        .into_iter().flatten().flatten()
        .map(|e| e.path())
        .filter(|p| *p != first && p.extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|p| Some((modified(&p).filter(|m| *m >= since)?, p)))
        .filter(|(_, p)| std::fs::read_to_string(p).is_ok_and(|t| t.contains(&marker)))
        .collect();
    later.sort();
    std::iter::once(first).chain(later.into_iter().map(|(_, p)| p)).collect()
}

/// The conversation the CLI started as `id` is in now: the `sessionId` of the newest of
/// `claude_transcripts`, so `--resume` continues after the last `/clear`; `id` without one.
pub(crate) fn latest_claude_id(config: &Path, cwd: &Path, id: &str) -> String {
    let latest = claude_transcripts(config, cwd, id).pop().filter(|p| *p != claude_transcript(config, cwd, id));
    latest.and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|text| text.lines().rev()
            .find_map(|l| serde_json::from_str::<Value>(l).ok()?["sessionId"].as_str().map(String::from)))
        .unwrap_or_else(|| id.to_string())
}

/// The chat's lines for the turns that ran in claude's CLI since the chat last ran in Waddle's
/// (see `chat_line`), from claude's transcripts of each CLI start after that (see
/// `claude_transcripts`), oldest first; none when the last start was not in the CLI. The CLI
/// writes nothing of its turns to Waddle's `transcript`.
pub(crate) fn cli_turns(config: &Path, cwd: &Path, transcript: &str) -> Vec<Value> {
    let starts: Vec<Value> = transcript.lines()
        .filter(|l| l.contains("\"event\":\"started\""))
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let cli = &starts[starts.iter().rposition(|s| s["cli"] != true).map_or(0, |i| i + 1)..];
    let Some(since) = cli.first().and_then(|s| waddle_protocol::time::parse_utc(s["written_at"].as_str()?)) else { return vec![] };
    let mut ids: Vec<&str> = cli.iter().filter_map(|s| s["session_id"].as_str()).collect();
    ids.dedup();
    let mut seen = HashSet::new();
    let mut entries: Vec<Value> = ids.into_iter()
        .flat_map(|id| claude_transcripts(config, cwd, id))
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .flat_map(|text| text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).collect::<Vec<_>>())
        .filter(|e| e["timestamp"].as_str().and_then(waddle_protocol::time::parse_utc).is_some_and(|t| t >= since))
        .filter(|e| e["uuid"].as_str().is_none_or(|u| seen.insert(u.to_string())))
        .collect();
    // ISO times in UTC with the same precision: their text sorts as the times do.
    entries.sort_by(|a, b| a["timestamp"].as_str().cmp(&b["timestamp"].as_str()));
    entries.iter().filter_map(chat_line).collect()
}

/// A line of claude's own transcript as the line its stream-json prints for it, which the chat
/// draws: the owner's messages, tool results (with the details an edit's diff comes from),
/// claude's replies and scheduled tasks firing. A slash command becomes the `command` line the
/// bridge writes for one. Skips subagents' lines, claude's own notes (`isMeta`), command output
/// and other kinds of line.
fn chat_line(entry: &Value) -> Option<Value> {
    if entry["isSidechain"] == true || entry["isMeta"] == true { return None }
    if entry["type"] == "system" && entry["subtype"] == "scheduled_task_fire" {
        return Some(json!({"type": "system", "subtype": "scheduled_task_fire", "content": entry["content"], "prompt": entry["prompt"]}));
    }
    let kind = entry["type"].as_str().filter(|k| matches!(*k, "user" | "assistant"))?;
    if let Some(text) = entry["message"]["content"].as_str().filter(|t| t.starts_with('<') && !t.starts_with("<bash-")) {
        let tag = |name: &str| text.split_once(&format!("<{name}>"))
            .and_then(|(_, rest)| rest.split_once(&format!("</{name}>"))).map(|(inner, _)| inner.trim());
        let command = format!("{} {}", tag("command-name")?, tag("command-args").unwrap_or_default());
        return Some(json!({"type": "waddle", "event": "command", "text": command.trim()}));
    }
    let mut line = json!({"type": kind, "message": entry["message"], "parent_tool_use_id": null,
        "session_id": entry["sessionId"], "uuid": entry["uuid"]});
    if !entry["toolUseResult"].is_null() { line["tool_use_result"] = entry["toolUseResult"].clone() }
    Some(line)
}

/// The folder the Bash tool of the claude that Waddle's `transcript` records runs in now (a `cd`
/// moves it): the `cwd` on the last line of claude's latest transcript (see `claude_transcripts`)
/// that has one, given claude's config folder and the `cwd` it started in. None when `transcript`
/// names no claude session id, or the folder is gone.
pub(crate) fn claude_cwd(config: &Path, cwd: &Path, transcript: &Path) -> Option<PathBuf> {
    let log = std::fs::read_to_string(latest_claude_transcript(config, cwd, &std::fs::read_to_string(transcript).ok()?)?).ok()?;
    last_cwd_in(&log).filter(|dir| dir.is_dir())
}

/// The latest of `claude_transcripts` of the claude that Waddle's transcript `text` (or its tail)
/// records, given claude's config folder and the `cwd` it started in. None when `text` names no
/// claude session id.
pub(crate) fn latest_claude_transcript(config: &Path, cwd: &Path, text: &str) -> Option<PathBuf> {
    claude_transcripts(config, cwd, &last_session_id_in(text)?).pop()
}

/// The `cwd` of the last line of a claude transcript that has one.
fn last_cwd_in(text: &str) -> Option<PathBuf> {
    text.lines().rev()
        .find_map(|l| serde_json::from_str::<Value>(l).ok()?["cwd"].as_str().map(PathBuf::from))
}

/// Whether claude keeps a conversation with this id.
pub(crate) fn claude_has_session(id: &str) -> bool {
    std::fs::read_dir(claude_config_dir().join("projects")).into_iter().flatten().flatten()
        .any(|project| project.path().join(format!("{id}.jsonl")).exists())
}

/// Reads the terminal: plain keys collect into a line submitted on Enter, a bracketed paste is
/// one block of text, and a lone Esc or ctrl+c interrupts.
pub(crate) fn spawn_input<E: Send + 'static>(tx: mpsc::Sender<E>, on_submit: fn(String) -> E, on_interrupt: fn() -> E) {
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buf = [0u8; 65536];
        let mut pending: Vec<u8> = Vec::new();
        let mut line: Vec<u8> = Vec::new();
        let mut in_paste = false;
        loop {
            let n = match stdin.read(&mut buf) { Ok(0) | Err(_) => return, Ok(n) => n };
            let chunk = &buf[..n];
            if !in_paste && pending.is_empty() && (chunk == b"\x1b" || chunk == b"\x03") {
                tx.send(on_interrupt()).ok();
                continue;
            }
            pending.extend_from_slice(chunk);
            let mut i = 0;
            while i < pending.len() {
                let rest = &pending[i..];
                if rest.starts_with(b"\x1b[200~") { in_paste = true; i += 6; continue }
                if rest.starts_with(b"\x1b[201~") { in_paste = false; i += 6; continue }
                // A paste marker split across reads: wait for the rest.
                if rest[0] == 0x1b && rest.len() < 6 && (b"\x1b[200~".starts_with(rest) || b"\x1b[201~".starts_with(rest)) { break }
                let c = rest[0];
                i += 1;
                if !in_paste && (c == b'\r' || c == b'\n') {
                    if !line.is_empty() {
                        tx.send(on_submit(String::from_utf8_lossy(&line).into_owned())).ok();
                        line.clear();
                    }
                } else if !in_paste && c == 0x7f {
                    line.pop();
                } else if in_paste || c >= 0x20 || c == b'\t' || c >= 0x80 {
                    line.push(if c == b'\r' { b'\n' } else { c });
                }
            }
            pending.drain(..i);
        }
    });
}

/// Puts the terminal in raw mode for the bridge's life: no echo, no line editing or line-length
/// limit, no signals from ctrl+c.
pub(crate) struct RawMode(Option<libc::termios>);

impl RawMode {
    pub(crate) fn enable() -> RawMode {
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut t) != 0 { return RawMode(None) }
            let saved = t;
            libc::cfmakeraw(&mut t);
            // Keep output newline handling off too; the bridge writes \r\n itself.
            libc::tcsetattr(0, libc::TCSANOW, &t);
            RawMode(Some(saved))
        }
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        if let Some(t) = self.0 {
            unsafe { libc::tcsetattr(0, libc::TCSANOW, &t) };
        }
    }
}

/// A random (version 4) UUID.
pub fn new_uuid() -> String {
    use std::io::Read;
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b))
        .unwrap_or_else(|_| fail("cannot read /dev/urandom"));
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

pub(crate) fn fail(msg: &str) -> ! {
    eprintln!("waddle bridge: {msg}");
    std::process::exit(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_transcript_is_under_the_cwd_named_as_claude_names_it() {
        let path = claude_transcript(Path::new("/h/.claude"), Path::new("/h/.waddle/tasks/my_task"), "s1");
        assert_eq!(path, Path::new("/h/.claude/projects/-h--waddle-tasks-my-task/s1.jsonl"));
    }

    #[test]
    fn claude_transcripts_follow_clear_into_later_files_naming_the_first_id() {
        let config = std::env::temp_dir().join(format!("waddle-claude-transcripts-{}", std::process::id()));
        let cwd = Path::new("/t/a");
        let first = claude_transcript(&config, cwd, "s1");
        std::fs::create_dir_all(first.parent().unwrap()).unwrap();
        assert_eq!(claude_transcripts(&config, cwd, "s1"), std::slice::from_ref(&first));
        let write = |id: &str, text: &str| {
            let path = claude_transcript(&config, cwd, id);
            std::fs::write(&path, text).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
            path
        };
        write("s1", r#"{"sessionId":"s1","session_id":"s1"}"#);
        assert_eq!(latest_claude_id(&config, cwd, "s1"), "s1");
        let cleared = write("s2", r#"{"sessionId":"s2","session_id":"s1"}"#);
        assert_eq!(latest_claude_id(&config, cwd, "s1"), "s2");
        write("other", r#"{"sessionId":"other","session_id":"other"}"#);
        let cleared_again = write("s3", r#"{"sessionId":"s3","session_id":"s1"}"#);
        assert_eq!(claude_transcripts(&config, cwd, "s1"), [first, cleared, cleared_again]);
        assert_eq!(latest_claude_id(&config, cwd, "s1"), "s3");
        std::fs::remove_dir_all(&config).unwrap();
    }

    #[test]
    fn cli_turns_become_the_chats_lines() {
        use waddle_protocol::chat::{Item, Transcript};
        let config = std::env::temp_dir().join(format!("waddle-cli-turns-{}", std::process::id()));
        let cwd = Path::new("/t/a");
        let at = |s: u32| format!("2026-12-16T10:00:{s:02}.500Z");
        let entry = |s: u32, v: Value| {
            let mut v = v;
            v["timestamp"] = at(s).into();
            v["uuid"] = format!("u{s}").into();
            v.to_string()
        };
        let user = |text: Value| json!({"type": "user", "sessionId": "c1", "message": {"role": "user", "content": text}});
        let assistant = |blocks: Value| json!({"type": "assistant", "sessionId": "c1", "message": {"role": "assistant", "content": blocks}});
        let first = [
            entry(1, user("Ran in the chat".into())),
            entry(11, json!({"type": "user", "isMeta": true, "message": {"content": "<local-command-caveat>Caveat</local-command-caveat>"}})),
            entry(12, user("<command-name>/model</command-name>\n<command-message>model</command-message>\n<command-args>opus</command-args>".into())),
            entry(13, user("<local-command-stdout>Set model to opus</local-command-stdout>".into())),
            entry(14, user("Fix the build".into())),
            entry(15, assistant(json!([{"type": "text", "text": "Looking."},
                {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "make"}}]))),
            entry(16, json!({"type": "user", "sessionId": "c1", "toolUseResult": {"stdout": "ok"},
                "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]}})),
            entry(17, json!({"type": "assistant", "isSidechain": true, "message": {"content": [{"type": "text", "text": "Subagent."}]}})),
            entry(18, assistant(json!([{"type": "text", "text": "Fixed."}]))),
            entry(19, json!({"type": "system", "subtype": "scheduled_task_fire", "content": "Running scheduled task (Dec 16 11:00am)",
                "prompt": "Check the build", "sessionId": "c1"})),
            json!({"type": "summary", "summary": "Build fix"}).to_string(),
        ];
        let path = claude_transcript(&config, cwd, "c1");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, first.join("\n")).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let mut cleared = user("Thanks".into());
        cleared["session_id"] = "c1".into();
        let bash = [entry(21, user("<bash-input> git status</bash-input>".into())),
            entry(22, user("<bash-stdout>clean</bash-stdout><bash-stderr></bash-stderr>".into()))];
        std::fs::write(claude_transcript(&config, cwd, "c2"), [entry(20, cleared), bash.join("\n")].join("\n")).unwrap();

        let chat = format!("{}\n{}\n",
            json!({"type": "waddle", "event": "started", "queue": true, "written_at": "2026-12-16T10:00:00Z"}),
            json!({"type": "system", "subtype": "init", "session_id": "c1"}));
        assert_eq!(cli_turns(&config, cwd, &chat), Vec::<Value>::new());
        let chat = format!("{chat}{}\n",
            json!({"type": "waddle", "event": "started", "cli": true, "session_id": "c1", "written_at": "2026-12-16T10:00:10Z"}));
        let lines = cli_turns(&config, cwd, &chat);
        assert_eq!(lines[0], json!({"type": "waddle", "event": "command", "text": "/model opus"}));
        assert_eq!(lines[1], json!({"type": "user", "message": {"role": "user", "content": "Fix the build"},
            "parent_tool_use_id": null, "session_id": "c1", "uuid": "u14"}));
        assert_eq!(lines[3]["tool_use_result"], json!({"stdout": "ok"}));
        assert_eq!(lines.len(), 9);

        let mut t = Transcript::new();
        for line in &lines { t.add(line) }
        let drawn: Vec<String> = t.view(None).iter().map(|item| match item {
            Item::User { text, .. } => format!("> {text}"),
            Item::Assistant { text, .. } => text.clone(),
            Item::Tool(tool) => format!("{} {}", tool.name, tool.result.as_deref().unwrap_or("-")),
            Item::Folded { label, body } => format!("{label}: {body}"),
            _ => "other".into(),
        }).collect();
        assert_eq!(drawn, ["> /model opus", "> Fix the build", "Looking.", "Bash ok", "Fixed.",
            "Running scheduled task · Dec 16 11:00am: Check the build", "> Thanks", "Bash clean"]);
        std::fs::remove_dir_all(&config).unwrap();
    }

    #[test]
    fn last_cwd_is_the_last_line_with_one() {
        let log = concat!(
            r#"{"type":"user","cwd":"/home/u/.waddle/tasks/t","sessionId":"s1"}"#, "\n",
            r#"{"type":"assistant","cwd":"/home/u/dev/api","sessionId":"s1"}"#, "\n",
            r#"{"type":"last-prompt","sessionId":"s1"}"#, "\n",
        );
        assert_eq!(last_cwd_in(log), Some(PathBuf::from("/home/u/dev/api")));
        assert_eq!(last_cwd_in(r#"0","cwd":"/cut"}"#), None);
    }

    #[test]
    fn tracks_background_tasks() {
        let mut tasks = HashSet::new();
        let ev = |s: &str| serde_json::from_str::<Value>(s).unwrap();
        assert!(!track_task(&ev(r#"{"type":"system","subtype":"task_started","task_id":"a","task_type":"local_agent"}"#), &mut tasks));
        track_task(&ev(r#"{"type":"system","subtype":"task_started","task_id":"b","task_type":"local_agent"}"#), &mut tasks);
        track_task(&ev(r#"{"type":"system","subtype":"task_started","task_id":"c","task_type":"local_bash"}"#), &mut tasks);
        assert!(!track_task(&ev(r#"{"type":"system","subtype":"task_updated","task_id":"a","patch":{"is_backgrounded":true}}"#), &mut tasks));
        assert!(track_task(&ev(r#"{"type":"system","subtype":"task_updated","task_id":"a","patch":{"status":"killed"}}"#), &mut tasks));
        assert!(track_task(&ev(r#"{"type":"system","subtype":"task_notification","task_id":"b","status":"completed"}"#), &mut tasks));
        assert!(tasks.is_empty());
        assert!(!track_task(&ev(r#"{"type":"system","subtype":"task_notification","task_id":"c","status":"completed"}"#), &mut tasks));
    }

    /// A turn that ends on the limit schedules one resume; the owner's message or a reply drops it.
    #[test]
    fn resumes_once_after_a_turn_ends_on_the_usage_limit() {
        let limit = json!({"type": "assistant", "parent_tool_use_id": null, "error": "rate_limit",
            "message": {"model": "<synthetic>", "content": [{"type": "text", "text": "You've hit your 5-hour limit · resets 1:40pm (Europe/Brussels)"}]},
            "api_error": "usage_limit_reached", "api_error_params": {"rate_limit_info": {"status": "rejected", "resetsAt": 1797338400}}});
        let subagent = json!({"type": "assistant", "parent_tool_use_id": "toolu_a", "error": "rate_limit",
            "message": {"model": "<synthetic>", "content": []},
            "api_error": "usage_limit_reached", "api_error_params": {"rate_limit_info": {"resetsAt": 1797338400}}});
        let reply = json!({"type": "assistant", "parent_tool_use_id": null, "message": {"model": "claude-opus-5-5", "content": []}});
        let mut auto = AutoResume::default();
        auto.seen(&subagent);
        assert_eq!(auto.turn_ended(true), None);
        auto.seen(&limit);
        assert_eq!(auto.turn_ended(false), None);
        auto.seen(&limit);
        let (at, first) = auto.turn_ended(true).expect("scheduled");
        assert_eq!(at, 1797338430);
        auto.seen(&limit);
        assert_eq!(auto.turn_ended(true), None);
        assert!(auto.cancel());
        assert!(!auto.fire(first));
        auto.seen(&limit);
        let (_, second) = auto.turn_ended(true).expect("scheduled again");
        assert!(auto.fire(second));
        assert!(!auto.fire(second));
        auto.seen(&limit);
        auto.turn_ended(true);
        assert!(auto.seen(&reply));
    }

    /// Queued messages go as one, images kept; a single one goes as it is.
    #[test]
    fn releases_the_queue_joined() {
        let mut queue = vec![];
        assert!(release(&mut queue).is_none());
        let mut first = serde_json::from_str::<Value>(&to_input_line("one")).unwrap();
        let uuid = stamp(&mut first);
        assert_eq!(stamp(&mut first), uuid);
        queue.push(first.clone());
        assert_eq!(release(&mut queue), Some((first.clone(), vec![uuid.clone()])));
        let image = json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AA=="}});
        let mut second = json!({"type": "user", "message": {"role": "user", "content": [image, {"type": "text", "text": "two"}]}});
        let second_id = stamp(&mut second);
        queue = vec![first, second];
        let (joined, ids) = release(&mut queue).unwrap();
        assert!(queue.is_empty());
        assert_eq!(ids, [uuid.clone(), second_id]);
        assert_eq!(joined["message"]["content"], json!([image, {"type": "text", "text": "one\n\ntwo"}]));
        assert!(joined["uuid"].as_str().is_some_and(|u| u != uuid));
        let sent = sent_line(&joined, &ids);
        assert_eq!((&sent["event"], &sent["uuid"], &sent["queued"][1]), (&json!("sent"), &joined["uuid"], &json!(ids[1])));

        let mut a = serde_json::from_str::<Value>(&to_input_line("a")).unwrap();
        let mut b = serde_json::from_str::<Value>(&to_input_line("b")).unwrap();
        let (ua, ub) = (stamp(&mut a), stamp(&mut b));
        queue = vec![a, b];
        assert!(drop_queued(&mut queue, &ua));
        assert!(!drop_queued(&mut queue, &ua));
        let taken = take_queued(&mut queue, &ub).unwrap();
        assert_eq!(taken["uuid"].as_str(), Some(ub.as_str()));
        assert!(queue.is_empty());
    }

    #[test]
    fn runs_a_bash_mode_command() {
        let (tx, rx) = mpsc::channel();
        // `cat` stands in for claude, printing what it is sent.
        let mut child = Command::new("cat").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let (stdin, stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
        let mut claude = Claude { child, stdin };
        let command = "printf 'a<b'; echo oops >&2; exit 3";
        let group = start_bash(&mut claude, waddle_protocol::chat::user_message(&format!("!{command}"), &[]), command, tx);
        assert!(group.is_some());
        let sent: Value = serde_json::from_str(&BufReader::new(stdout).lines().next().unwrap().unwrap()).unwrap();
        assert_eq!((&sent["shouldQuery"], &sent["message"]["content"][0]["text"]),
            (&json!(false), &json!("<bash-input>printf 'a&lt;b'; echo oops &gt;&amp;2; exit 3</bash-input>")));
        claude.stop();
        let Ok(Event::BashDone(done)) = rx.recv() else { panic!("no output") };
        assert_eq!(done["shouldQuery"], false);
        assert_eq!(done["message"]["content"][0]["text"],
            "<bash-stdout>a&lt;b</bash-stdout><bash-stderr>oops</bash-stderr><bash-exit-code>3</bash-exit-code>");
        assert!(done["uuid"].is_string());
    }

    /// A leading-slash path is a user message to claude, not a swallowed slash command, and a
    /// message without a `waddle_queue` wrapper goes at once, also while a turn runs (Ctrl+Enter).
    #[test]
    fn slash_path_is_a_user_message_not_a_command() {
        let user = |t: &str| serde_json::from_str::<Value>(&to_input_line(t)).unwrap();
        for cmd in ["/clear", "/model opus"] {
            assert_eq!(classify(cmd, &user(cmd)), Typed::Command, "{cmd}");
        }
        for text in ["/home/lander/x.docx", "/tmp/a b.log", "/", "read the document"] {
            assert_eq!(classify(text, &user(text)), Typed::SendUser, "{text}");
        }
        let control = json!({"type": "control_response", "response": {}});
        assert_eq!(classify("{\"type\":\"control_response\"}", &control), Typed::Passthrough);
    }

    /// A thinking block's start reaches the transcript, and a tool call's target once claude has
    /// written all of it, and once.
    #[test]
    fn keeps_block_starts_and_a_tool_calls_target() {
        let mut tool = None;
        let mut keep = |event: Value| keep_line(&json!({"type": "stream_event", "event": event}), "", &mut tool);
        let start = |name: &str| json!({"type": "content_block_start", "content_block": {"type": "tool_use", "name": name}});
        let input = |json: &str| json!({"type": "content_block_delta", "delta": {"type": "input_json_delta", "partial_json": json}});
        let thinking = json!({"type": "content_block_start", "content_block": {"type": "thinking", "thinking": ""}});
        assert_eq!(keep(thinking).as_deref(), Some(r#"{"type":"delta","thinking":true}"#));
        assert_eq!(keep(start("Edit")).as_deref(), Some(r#"{"type":"delta","tool":"Edit"}"#));
        assert_eq!(keep(input(r#"{"file_path": "/w/src/ch"#)), None);
        assert_eq!(keep(input(r#"at.rs", "old_string": "a \"q\" }"#)).as_deref(), Some(r#"{"type":"delta","target":"/w/src/chat.rs"}"#));
        assert_eq!(keep(input(r#"", "new_string": "b"}"#)), None);
        keep(start("Agent"));
        assert_eq!(keep(input(r#"{"subagent_type": "Explore", "description": "Fix bridge"#)), None);
        assert_eq!(keep(input(r#" start", "prompt": "Go."}"#)).as_deref(), Some(r#"{"type":"delta","target":"Fix bridge start"}"#));
    }

    #[test]
    fn keeps_only_effort_mode_and_spinner_verbs_of_claudes_settings() {
        let answer = json!({"type": "control_response", "response": {"subtype": "success", "request_id": DEFAULTS_REQUEST,
            "response": {"applied": {"model": "claude-opus-5-5", "effort": "medium"},
                "effective": {"env": {"TOKEN": "secret"}, "permissions": {"defaultMode": "auto"},
                    "spinnerVerbs": {"mode": "append", "verbs": ["Waddling"]}}}}});
        assert_eq!(keep_line(&answer, "", &mut None).as_deref(),
            Some(r#"{"type":"waddle","event":"defaults","effort":"medium","mode":"auto","spinner_verbs":{"mode":"append","verbs":["Waddling"]}}"#));
        let refused = json!({"type": "control_response", "response": {"subtype": "error", "request_id": DEFAULTS_REQUEST, "error": "no"}});
        assert_eq!(keep_line(&refused, "", &mut None), None);
    }

    #[test]
    fn keeps_the_current_models_and_their_versions_from_claudes_initialize_answer() {
        let model = |value: &str, id: &str, name: &str| json!({"value": value, "resolvedModel": id, "displayName": name});
        let mut older = model("claude-opus-5-5", "claude-opus-5-5", "Opus 5.5");
        older["overflow"] = true.into();
        let answer = |response: Value| json!({"type": "control_response",
            "response": {"subtype": "success", "request_id": MODELS_REQUEST, "response": response}});
        let models = answer(json!({"account": {"email": "a@b.c"}, "models": [
            model("default", "claude-opus-5-6", "Default (recommended)"), model("opus", "claude-opus-5-6", "Opus 5.6"),
            model("fable", "claude-fable-5-2", "Fable 5.2"), model("sonnet", "claude-sonnet-5-6", "Sonnet 5.6"), older]}));
        assert_eq!(keep_line(&models, "", &mut None).as_deref(),
            Some(r#"{"type":"waddle","event":"models","models":[["default","Default (Opus 5.6)"],["opus","Opus 5.6"],["sonnet","Sonnet 5.6"],["fable","Fable 5.2"]]}"#));
        assert_eq!(keep_line(&answer(json!({"commands": []})), "", &mut None), None);
    }

    #[test]
    fn extra_dirs_merges_configured_add_dirs_worktrees_and_external_links() {
        let root = std::env::temp_dir().join(format!("waddle-extra-dirs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (home, task, wts, own_repo, ext_repo, other_repo) = (
            root.join("home"),
            root.join("tasks/my-task"),
            root.join("home/.worktrees/my-task"),
            root.join("home/.worktrees/my-task/alpha"),
            root.join("home/dev/beta"),
            root.join("other/gamma"),
        );
        std::fs::create_dir_all(&task).unwrap();
        std::fs::create_dir_all(own_repo.join(".git")).unwrap();
        std::fs::create_dir_all(ext_repo.join(".git")).unwrap();
        std::fs::create_dir_all(other_repo.join(".git")).unwrap();
        std::os::unix::fs::symlink(&own_repo, task.join("alpha")).unwrap();
        std::os::unix::fs::symlink(&ext_repo, task.join("beta")).unwrap();
        std::os::unix::fs::symlink(&other_repo, task.join("gamma")).unwrap();

        // Without configured add_dirs: worktree root + external links + selected context folders.
        let ctx_dir = root.join("context/docs");
        std::fs::create_dir_all(&ctx_dir).unwrap();
        assert_eq!(
            extra_dirs_for(Some(&task), Some(wts.clone()), vec![ctx_dir.clone()], vec![]),
            vec![
                wts.clone(),
                std::fs::canonicalize(&ext_repo).unwrap(),
                std::fs::canonicalize(&other_repo).unwrap(),
                std::fs::canonicalize(&ctx_dir).unwrap(),
            ]
        );
        assert!(task_note_for(&task, std::slice::from_ref(&ctx_dir)).contains("Context folders for this task:"));
        assert!(!task_note_for(&task, &[]).contains("Context folders for this task:"));

        // Configured add_dirs expands `~`, drops missing/relative entries, deduplicates parent/child,
        // and covers matching worktree roots and repo links.
        let settings = json!({
            "add_dirs": [
                "~/dev/beta",
                "~/dev",
                "~/.worktrees",
                "~/missing",
                "relative/path",
                42
            ]
        });
        let configured = configured_add_dirs(&settings, &home);
        let dev_canon = std::fs::canonicalize(home.join("dev")).unwrap();
        let wts_root_canon = std::fs::canonicalize(home.join(".worktrees")).unwrap();
        assert_eq!(configured, vec![dev_canon.clone(), wts_root_canon.clone()]);
        assert_eq!(
            extra_dirs_for(Some(&task), Some(wts), vec![ext_repo.clone()], configured.clone()),
            vec![dev_canon.clone(), wts_root_canon.clone(), std::fs::canonicalize(&other_repo).unwrap()]
        );
        assert_eq!(extra_dirs_for(None, None, vec![], configured), vec![dev_canon, wts_root_canon]);

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn socket_dirs_includes_dedicated_subdirs_and_skips_shared_roots() {
        let root = std::env::temp_dir().join(format!("waddle-sock-dirs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let runtime = root.join("runtime");
        let waddle_dir = runtime.join("waddle");
        let hc_dir = runtime.join("herdr-core");
        std::fs::create_dir_all(&waddle_dir).unwrap();
        std::fs::create_dir_all(&hc_dir).unwrap();

        let rt_canon = std::fs::canonicalize(&runtime).unwrap();
        let waddle_canon = std::fs::canonicalize(&waddle_dir).unwrap();
        let hc_canon = std::fs::canonicalize(&hc_dir).unwrap();

        let found = socket_dirs_from(
            &[
                Some(waddle_dir.join("waddle.sock")),
                Some(hc_dir.join("default.sock")),
                Some(runtime.join("waddle.sock")),
                Some(PathBuf::from("/tmp/loose.sock")),
                Some(root.join("missing/a.sock")),
                None,
            ],
            Some(&rt_canon),
        );
        assert_eq!(found, vec![waddle_canon, hc_canon]);
        assert!(is_shared_runtime_root(std::path::Path::new("/run/user/568"), None));
        assert!(!is_shared_runtime_root(std::path::Path::new("/run/user/568/waddle"), None));

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn builds_claude_permission_args() {
        assert_eq!(claude_permission_args(None, false), vec!["--allow-dangerously-skip-permissions"]);
        assert_eq!(claude_permission_args(None, true), Vec::<String>::new());
        assert_eq!(
            claude_permission_args(Some("yolo"), false),
            vec!["--allow-dangerously-skip-permissions", "--permission-mode", "bypassPermissions"]
        );
        assert_eq!(
            claude_permission_args(Some("full-access"), true),
            vec!["--allow-dangerously-skip-permissions", "--permission-mode", "bypassPermissions"]
        );
        assert_eq!(
            claude_permission_args(Some("plan"), false),
            vec!["--allow-dangerously-skip-permissions", "--permission-mode", "plan"]
        );
    }
}
