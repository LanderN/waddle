//! `waddle bridge --cli`: runs the agent's own interactive CLI (`claude`, `codex`, `agy`) in the
//! session's terminal in place of Waddle's chat. The bridge builds the command and execs it, so
//! the agent owns the terminal; hc reports its status from the agent itself. The transcript gets
//! only a `started` line per start (with claude's session id), which tells a later start to resume.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

use crate::agent::Agent;
use crate::bridge::{
    Args, claude_config_dir, claude_has_session, claude_permission_args, extra_dirs, fail, fresh_claude_id,
    last_session_id_in, latest_claude_id, path_with_own_exe, system_note, system_note_with_bot, to_input_line,
};
use crate::store;

/// Above this a prompt goes in a file the prompt points to: Linux refuses one argument over 128 KiB.
const MAX_PROMPT: usize = 64 * 1024;

/// How the CLI starts: a fresh conversation with this id (Claude), or resuming one.
#[derive(Debug, PartialEq)]
enum Start {
    Fresh(Option<String>),
    Resume(Option<String>),
}

pub fn run(args: Args) -> ! {
    let transcript = store::transcript_path(&args.session);
    let start = start(&args, &std::fs::read_to_string(&transcript).unwrap_or_default());
    let id = match &start { Start::Fresh(id) | Start::Resume(id) => id.clone() };
    let now = crate::probes::format_utc(crate::probes::now());
    let mut line = json!({"type": "waddle", "event": "started", "cli": true, "written_at": now});
    if let Some(id) = &id { line["session_id"] = id.clone().into() }
    if let Err(e) = std::fs::OpenOptions::new().create(true).append(true).open(&transcript)
        .and_then(|mut f| std::io::Write::write_all(&mut f, format!("{line}\n").as_bytes()))
    {
        fail(&format!("cannot write {}: {e}", transcript.display()));
    }
    let first = store::first_message_path(&args.session);
    let files = files_dir(&args.session).join(now.replace(':', ""));
    let (prompt, images) = match std::fs::read_to_string(&first) {
        Ok(text) => {
            let _ = std::fs::remove_file(&first);
            first_prompt(&text, &files)
        }
        Err(_) => (None, vec![]),
    };
    let prompt = prompt.map(|p| fit(p, &files));
    let argv = command(&args, &start, &extra_dirs(args.task.as_deref()), prompt.as_deref(), &images);
    let mut cmd = Command::new(args.agent.binary());
    cmd.args(&argv).env("WADDLE_SESSION", &args.session);
    if let Some(joined) = path_with_own_exe() { cmd.env("PATH", joined); }
    let err = cmd.exec();
    fail(&format!("cannot start {}: {err}", args.agent.binary()))
}

/// Claude resumes the last conversation the transcript names, from its CLI or Waddle's chat, when
/// claude has it here. The others resume only what an earlier CLI start of this session left:
/// `args.resume` alone also holds on another machine for any session.
fn start(args: &Args, transcript: &str) -> Start {
    let ran = transcript.lines().any(|l| l.contains("\"event\":\"started\"") && l.contains("\"cli\":true"));
    match args.agent {
        Agent::Claude => {
            // claude's project folder is named after the folder it starts in: this process's.
            let cwd = std::env::current_dir().unwrap_or_default();
            let last = last_session_id_in(transcript)
                .map(|id| latest_claude_id(&claude_config_dir(), &cwd, &id))
                .filter(|id| claude_has_session(id));
            match last {
                Some(id) if args.resume => Start::Resume(Some(id)),
                _ => Start::Fresh(Some(fresh_claude_id(&args.session))),
            }
        }
        _ if args.resume && ran => Start::Resume(None),
        _ => Start::Fresh(None),
    }
}

/// The agent's arguments; `prompt` goes last, after `--`, as its first message.
fn command(args: &Args, start: &Start, dirs: &[PathBuf], prompt: Option<&str>, images: &[PathBuf]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let model_effort = |out: &mut Vec<String>| for (flag, val) in [("--model", &args.model), ("--effort", &args.effort)] {
        if let Some(v) = val { out.extend([flag.into(), v.clone()]) }
    };
    match args.agent {
        Agent::Claude => {
            model_effort(&mut out);
            out.extend(claude_permission_args(args.mode.as_deref(), unsafe { libc::geteuid() } == 0));
            out.extend(["--append-system-prompt".into(), system_note(args.task.as_deref())]);
            if let Some(task) = args.task.as_deref().filter(|t| t.parent() == Some(&crate::projects::tasks_dir())) {
                for dir in crate::projects::task_projects(task) {
                    out.extend(["--add-dir".into(), dir.display().to_string()]);
                }
            }
            if let Some(dir) = images.first().and_then(|i| i.parent()) {
                out.extend(["--add-dir".into(), dir.display().to_string()]);
            }
            match start {
                Start::Resume(Some(id)) => out.extend(["--resume".into(), id.clone()]),
                Start::Fresh(Some(id)) => out.extend(["--session-id".into(), id.clone()]),
                _ => {}
            }
        }
        Agent::Codex => {
            if matches!(start, Start::Resume(_)) { out.extend(["resume".into(), "--last".into()]) }
            if let Some(m) = &args.model { out.extend(["-m".into(), m.clone()]) }
            if let Some(e) = &args.effort { out.extend(["-c".into(), format!("model_reasoning_effort={e}")]) }
            match args.mode.as_deref() {
                Some("on-request") => out.extend(["-s", "workspace-write", "-a", "on-request"].map(String::from)),
                Some("auto") => out.extend(["-s", "workspace-write", "-a", "never"].map(String::from)),
                Some("read-only") => out.extend(["-s", "read-only", "-a", "on-request"].map(String::from)),
                Some("full-access") => out.push("--dangerously-bypass-approvals-and-sandbox".into()),
                _ => {}
            }
            // TOML values: JSON's strings and arrays of strings are valid TOML. The roots apply
            // only under workspace-write, as the bridge's `writableRoots` do; the TUI exits on an
            // `--add-dir` it cannot apply.
            out.extend(["-c".into(), format!("developer_instructions={}", Value::from(system_note_with_bot(args)))]);
            let roots: Vec<String> = dirs.iter().map(|d| d.display().to_string()).collect();
            out.extend(["-c".into(), format!("sandbox_workspace_write.writable_roots={}", Value::from(roots))]);
            for image in images { out.push(format!("--image={}", image.display())) }
        }
        // Only the flags `planner` uses: no system note, permission mode or extra directories.
        Agent::Antigravity => model_effort(&mut out),
    }
    if let Some(prompt) = prompt {
        let mut text = prompt.to_string();
        // Codex takes images as `--image`; the others read them from the paths in the prompt.
        if args.agent != Agent::Codex && !images.is_empty() {
            let paths: Vec<String> = images.iter().map(|i| i.display().to_string()).collect();
            text = format!("{text}\n\nAttached images: {}", paths.join(", ")).trim().to_string();
        }
        out.extend(["--".into(), text]);
    }
    out
}

/// Where a session's first-message files (images, a long prompt) are saved for its CLI to read.
fn files_dir(session: &str) -> PathBuf {
    store::session_file(&store::state_dir(), session, "files")
}

/// The first message's text and its images, saved as files in `dir`.
fn first_prompt(text: &str, dir: &Path) -> (Option<String>, Vec<PathBuf>) {
    let v: Value = serde_json::from_str(&to_input_line(text)).unwrap_or(Value::Null);
    let mut texts = vec![];
    let mut images = vec![];
    for block in v["message"]["content"].as_array().into_iter().flatten() {
        match block["type"].as_str() {
            Some("text") => texts.extend(block["text"].as_str().map(String::from)),
            Some("image") => {
                let data = block["source"]["data"].as_str().unwrap_or_default();
                let Ok(bytes) = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, data) else { continue };
                let ext = block["source"]["media_type"].as_str().and_then(|m| m.strip_prefix("image/")).unwrap_or("png");
                let path = dir.join(format!("{}.{ext}", images.len() + 1));
                if std::fs::create_dir_all(dir).and_then(|_| std::fs::write(&path, bytes)).is_ok() {
                    images.push(path);
                }
            }
            _ => {}
        }
    }
    let text = texts.join("\n\n");
    ((!text.is_empty() || !images.is_empty()).then_some(text), images)
}

/// A prompt too long for one argument is saved in `dir`, and the prompt points to it.
fn fit(prompt: String, dir: &Path) -> String {
    if prompt.len() <= MAX_PROMPT { return prompt }
    let path = dir.join("prompt.md");
    match std::fs::create_dir_all(dir).and_then(|_| std::fs::write(&path, &prompt)) {
        Ok(()) => format!("The message is in {}; read it and do what it says.", path.display()),
        Err(e) => fail(&format!("cannot save the first message: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(agent: Agent) -> Args {
        Args {
            session: "s1".into(),
            agent,
            task: None,
            resume: false,
            bot: false,
            cli: true,
            model: Some("m".into()),
            effort: Some("high".into()),
            mode: None,
        }
    }

    #[test]
    fn claude_command_starts_or_resumes_its_session_and_ends_with_the_prompt() {
        let images = [PathBuf::from("/s/s1.files/t/1.png")];
        let argv = command(&args(Agent::Claude), &Start::Fresh(Some("s1".into())), &[], Some("fix it"), &images);
        assert_eq!(&argv[..4], ["--model", "m", "--effort", "high"]);
        assert!(argv.windows(2).any(|w| w == ["--session-id", "s1"]));
        assert!(argv.windows(2).any(|w| w == ["--add-dir", "/s/s1.files/t"]));
        assert_eq!(&argv[argv.len() - 2..], ["--", "fix it\n\nAttached images: /s/s1.files/t/1.png"]);
        let argv = command(&args(Agent::Claude), &Start::Resume(Some("c2".into())), &[], None, &[]);
        assert!(argv.windows(2).any(|w| w == ["--resume", "c2"]));
        assert!(!argv.contains(&"--".to_string()));
    }

    #[test]
    fn codex_command_maps_mode_and_passes_images_and_roots_as_config() {
        let mut a = args(Agent::Codex);
        a.mode = Some("read-only".into());
        let argv = command(&a, &Start::Resume(None), &[PathBuf::from("/w")], Some("go"), &[PathBuf::from("/i/1.png")]);
        assert_eq!(&argv[..2], ["resume", "--last"]);
        assert!(argv.windows(4).any(|w| w == ["-s", "read-only", "-a", "on-request"]));
        assert!(argv.iter().any(|a| a.starts_with("developer_instructions=\"")));
        assert!(argv.contains(&r#"sandbox_workspace_write.writable_roots=["/w"]"#.to_string()));
        assert!(argv.contains(&"--image=/i/1.png".to_string()));
        assert_eq!(&argv[argv.len() - 2..], ["--", "go"]);
    }

    #[test]
    fn resumes_only_after_a_cli_start() {
        let mut a = args(Agent::Codex);
        a.resume = true;
        assert_eq!(start(&a, r#"{"type":"waddle","event":"started","queue":true}"#), Start::Fresh(None));
        assert_eq!(start(&a, r#"{"type":"waddle","event":"started","cli":true}"#), Start::Resume(None));
        a.agent = Agent::Claude;
        a.session = format!("no-such-{}", std::process::id());
        let ran = r#"{"type":"waddle","event":"started","cli":true,"session_id":"gone"}"#;
        assert_eq!(start(&a, ran), Start::Fresh(Some(a.session.clone())));
    }

    #[test]
    fn first_prompt_saves_images_and_long_prompts() {
        let dir = std::env::temp_dir().join(format!("waddle-cli-first-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        let line = waddle_protocol::chat::user_message("look", &[("image/png".into(), png.to_vec())]).to_string();
        let (text, images) = first_prompt(&line, &dir);
        assert_eq!(text.as_deref(), Some("look"));
        assert_eq!(images, vec![dir.join("1.png")]);
        assert_eq!(std::fs::read(&images[0]).unwrap(), png);
        assert_eq!(first_prompt("plain", &dir), (Some("plain".into()), vec![]));
        let long = "x".repeat(MAX_PROMPT + 1);
        assert!(fit(long.clone(), &dir).contains("prompt.md"));
        assert_eq!(std::fs::read_to_string(dir.join("prompt.md")).unwrap(), long);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
