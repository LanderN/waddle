//! The external time tracker. `timer_command` in `settings.json` is an argv prefix, an argument's
//! leading `~/` standing for the home folder; Waddle appends `start <target>`, `stop` or `current`.
//! `current` prints one line of JSON: `{"target":"COR-1631","since":"2026-12-16T13:02:00Z"}`, or
//! `{"target":null}` when no timer runs. A non-zero exit is an error, the last line of stderr its
//! message. Targets are opaque labels. Without `timer_command`, clients show no timer.

use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::Value;
use waddle_protocol::model::RunningTimer;
use waddle_protocol::time;

/// `timer_command` from `settings.json`, when it is a non-empty array of strings.
pub fn command() -> Option<Vec<String>> {
    command_in(&crate::store::settings(), &crate::store::home())
}

fn command_in(settings: &Value, home: &Path) -> Option<Vec<String>> {
    let argv: Vec<String> = settings["timer_command"].as_array()?.iter()
        .map(|a| a.as_str().map(|a| expand(a, home)))
        .collect::<Option<_>>()?;
    (!argv.is_empty()).then_some(argv)
}

fn expand(arg: &str, home: &Path) -> String {
    match arg.strip_prefix("~/") {
        Some(rest) => home.join(rest).to_string_lossy().into_owned(),
        None if arg == "~" => home.to_string_lossy().into_owned(),
        None => arg.to_string(),
    }
}

/// Runs `argv` with `args` appended: its stdout, or the last line of its stderr when it fails.
pub fn run(argv: &[String], args: &[&str]) -> Result<String, String> {
    let (program, prefix) = argv.split_first().ok_or("timer_command is empty")?;
    let out = Command::new(program).args(prefix).args(args).stdin(Stdio::null()).output()
        .map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    Err(last_line(&stderr).map(String::from).unwrap_or_else(|| out.status.to_string()))
}

/// The running timer from `current`'s output (its last line), None when none runs.
pub fn parse_current(out: &str) -> Result<Option<RunningTimer>, String> {
    let line = last_line(out).ok_or("current printed nothing")?;
    let v: Value = serde_json::from_str(line).map_err(|e| format!("current: {e}"))?;
    match &v["target"] {
        Value::Null => Ok(None),
        Value::String(target) if !target.trim().is_empty() => {
            let since = v["since"].as_str().and_then(time::parse_utc).ok_or("current: no since time")?;
            Ok(Some(RunningTimer { target: target.trim().to_string(), since }))
        }
        _ => Err("current: no target".into()),
    }
}

fn last_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).rfind(|l| !l.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_is_a_string_array_with_home_expanded() {
        let home = Path::new("/home/a");
        let cmd = |v: Value| command_in(&serde_json::json!({ "timer_command": v }), home);
        assert_eq!(cmd(serde_json::json!(["~/bin/tracker.ts", "--x", "~"])),
            Some(vec!["/home/a/bin/tracker.ts".into(), "--x".into(), "/home/a".into()]));
        assert_eq!(cmd(serde_json::json!([])), None);
        assert_eq!(cmd(serde_json::json!("tracker")), None);
        assert_eq!(cmd(serde_json::json!(["tracker", 1])), None);
        assert_eq!(command_in(&serde_json::json!({}), home), None);
    }

    #[test]
    fn current_is_the_running_target_and_its_start_or_none() {
        assert_eq!(parse_current(r#"{"target":"COR-1631","since":"2026-12-16T13:02:00Z"}"#),
            Ok(Some(RunningTimer { target: "COR-1631".into(), since: time::parse_utc("2026-12-16T13:02:00Z").unwrap() })));
        assert_eq!(parse_current("warming up\n{\"target\":\"Support\",\"since\":\"2026-12-16T14:02:00+01:00\"}\n"),
            Ok(Some(RunningTimer { target: "Support".into(), since: time::parse_utc("2026-12-16T13:02:00Z").unwrap() })));
        assert_eq!(parse_current(r#"{"target":null}"#), Ok(None));
        assert!(parse_current(r#"{"target":"COR-1"}"#).is_err());
        assert!(parse_current("").is_err());
        assert!(parse_current("not json").is_err());
    }

    #[test]
    fn a_failing_command_reports_its_last_stderr_line() {
        let argv = vec!["sh".to_string(), "-c".into(), "echo one >&2; echo two >&2; exit 3".into()];
        assert_eq!(run(&argv, &[]), Err("two".into()));
        let argv = vec!["sh".to_string(), "-c".into(), "echo \"$0 $1\"".into()];
        assert_eq!(run(&argv, &["start", "COR-1"]), Ok("start COR-1\n".into()));
    }
}
