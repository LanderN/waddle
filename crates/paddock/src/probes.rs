//! The status bar's probes, each a blocking call run off the UI thread: Claude plan usage, the
//! MetroGnome timer and local heavy builds.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub use paddock_protocol::model::{AgyUsage, CodexLimit, CodexUsage, Heavy, Issue, IssueLabel as Label, Limit, Timer, Usage};
pub use paddock_protocol::time::{is_issue_key, parse_utc};

use crate::store::home;

/// Plan usage from the OAuth usage API with the stored login. Err carries a retry-after in
/// seconds when rate-limited (0 otherwise). The token goes to curl on stdin, never in argv.
pub fn usage() -> Result<Usage, u64> {
    let creds: Value = std::fs::read_to_string(home().join(".claude/.credentials.json")).ok()
        .and_then(|s| serde_json::from_str(&s).ok()).ok_or(0u64)?;
    let token = creds["claudeAiOauth"]["accessToken"].as_str().ok_or(0u64)?;
    let mut child = Command::new("curl")
        .args(["-s", "--max-time", "20", "https://api.anthropic.com/api/oauth/usage",
            "-H", "anthropic-beta: oauth-2025-04-20", "-H", "@-", "-w", "\n%header{retry-after}"])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|_| 0u64)?;
    writeln!(child.stdin.take().unwrap(), "Authorization: Bearer {token}").ok();
    let out = child.wait_with_output().map_err(|_| 0u64)?;
    let text = String::from_utf8_lossy(&out.stdout);
    let (body, retry) = text.rsplit_once('\n').unwrap_or((&text, ""));
    if let Ok(secs) = retry.trim().parse::<u64>() && secs > 0 { return Err(secs) }
    let v: Value = serde_json::from_str(body).map_err(|_| 0u64)?;
    let limit = |kind: &str| v["limits"].as_array()?.iter().find(|l| l["kind"] == kind).and_then(|l| Some(Limit {
        percent: l["percent_precise"].as_f64().or(l["percent"].as_f64())?,
        resets_at: l["resets_at"].as_str().and_then(parse_utc),
    }));
    Ok(Usage { session: limit("session").ok_or(0u64)?, week: limit("weekly_all").ok_or(0u64)? })
}

/// Antigravity quota usage from `agy usage --json`.
pub fn agy_usage() -> Result<AgyUsage, ()> {
    let out = Command::new("agy").args(["usage", "--json"])
        .stdin(Stdio::null()).stderr(Stdio::null()).output().map_err(|_| ())?;
    if !out.status.success() { return Err(()) }
    parse_agy_usage(&serde_json::from_slice(&out.stdout).map_err(|_| ())?).ok_or(())
}

fn parse_agy_usage(v: &Value) -> Option<AgyUsage> {
    if v["status"] != "SUCCESS" { return None }
    let groups = v["command"]["data"]["groups"].as_array()?;
    let bucket_usage = |group: &Value| -> Option<Usage> {
        let buckets = group["buckets"].as_array()?;
        let find = |window: &str| {
            let b = buckets.iter().find(|b| b["window"] == window)?;
            let remaining = b["remaining_fraction"].as_f64()?;
            Some(Limit {
                percent: ((1.0 - remaining) * 100.0).clamp(0.0, 100.0),
                resets_at: b["reset_time"].as_str().and_then(parse_utc),
            })
        };
        Some(Usage { session: find("5h")?, week: find("weekly")? })
    };
    let mut out = AgyUsage::default();
    for g in groups {
        let name = g["name"].as_str().unwrap_or("").to_ascii_lowercase();
        if name.contains("gemini") {
            out.gemini = bucket_usage(g);
        } else if name.contains("claude") || name.contains("gpt") {
            out.third_party = bucket_usage(g);
        }
    }
    (out.gemini.is_some() || out.third_party.is_some()).then_some(out)
}

/// Codex quota usage from `codex app-server --stdio` (`account/rateLimits/read`).
pub fn codex_usage() -> Result<CodexUsage, ()> {
    let mut child = Command::new("codex")
        .args(["app-server", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| ())?;
    let mut stdin = child.stdin.take().ok_or(())?;
    let stdout = child.stdout.take().ok_or(())?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "clientInfo": {"name": "paddock-probe", "version": env!("CARGO_PKG_VERSION")},
            "capabilities": null,
        }
    });
    let mut result = Err(());
    if writeln!(stdin, "{init}").is_ok() && stdin.flush().is_ok() {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut sent_read = false;
        while let Some(rem) = deadline.checked_duration_since(Instant::now()) {
            let Ok(line) = rx.recv_timeout(rem) else { break };
            let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
            if msg["id"] == 1 && !sent_read {
                if msg.get("error").is_some() {
                    break;
                }
                sent_read = true;
                let initialized = json!({"jsonrpc": "2.0", "method": "initialized", "params": {}});
                let read = json!({"jsonrpc": "2.0", "id": 2, "method": "account/rateLimits/read", "params": {}});
                if writeln!(stdin, "{initialized}\n{read}").is_err() || stdin.flush().is_err() {
                    break;
                }
            } else if msg["id"] == 2 {
                result = parse_codex_usage(&msg["result"]).ok_or(());
                break;
            }
        }
    }
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn parse_codex_usage(v: &Value) -> Option<CodexUsage> {
    let snap = v["rateLimitsByLimitId"]
        .get("codex")
        .filter(|s| !s.is_null())
        .unwrap_or(&v["rateLimits"]);
    let parse_window = |w: &Value, default_label: &str, default_multi_day: bool| -> Option<CodexLimit> {
        if w.is_null() {
            return None;
        }
        let percent = w["usedPercent"].as_f64()?.clamp(0.0, 100.0);
        let resets_at = w["resetsAt"].as_i64();
        let (label, multi_day) = match w["windowDurationMins"].as_u64() {
            Some(m) if m >= 40_320 => ("MO".to_string(), true),
            Some(10_080) => ("WK".to_string(), true),
            Some(m) if m >= 1440 => (format!("{}D", m / 1440), true),
            Some(m) if m >= 60 => (format!("{}H", m / 60), false),
            Some(m) if m > 0 => (format!("{m}M"), false),
            _ => (default_label.to_string(), default_multi_day),
        };
        Some(CodexLimit { label, limit: Limit { percent, resets_at }, multi_day })
    };
    let primary = parse_window(&snap["primary"], "5H", false);
    let secondary = parse_window(&snap["secondary"], "WK", true);
    (primary.is_some() || secondary.is_some()).then_some(CodexUsage { primary, secondary })
}

/// The running MetroGnome timer from the fill-timesheet skill's `tracker.ts status`:
/// Ok(None) when no timer runs, Err when the tracker could not be asked.
pub fn timer() -> Result<Option<Timer>, ()> {
    let out = Command::new(home().join(".claude/skills/fill-timesheet/tracker.ts")).arg("status")
        .stdin(Stdio::null()).stderr(Stdio::null()).output().map_err(|_| ())?;
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|_| ())?;
    if v["active"].is_null() { return Ok(None) }
    Ok(Some(Timer {
        label: v["label"].as_str().unwrap_or("?").to_string(),
        since: v["active"]["startTime"].as_str().and_then(parse_utc).ok_or(())?,
        issue: None,
    }))
}

/// The issue from the fill-timesheet skill's `metrognome.ts search` (Linear through MetroGnome),
/// None when it finds no such issue or cannot be asked. Run through deno, as the file is not
/// executable.
pub fn issue(key: &str) -> Option<Issue> {
    let out = Command::new("deno").args(["run", "--allow-net", "--allow-read", "--allow-write", "--allow-env"])
        .arg(home().join(".claude/skills/fill-timesheet/metrognome.ts")).args(["search", key])
        .stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    parse_issue(&serde_json::from_slice(&out.stdout).ok()?, key)
}

fn parse_issue(hits: &Value, key: &str) -> Option<Issue> {
    let hit = hits.as_array()?.iter().find(|i| i["type"] == "issue" && i["identifier"] == key)?;
    let labels = hit["labels"].as_array().into_iter().flatten().filter_map(|l| Some(Label {
        name: l["name"].as_str()?.to_string(),
        colour: l["color"].as_str().and_then(|c| u32::from_str_radix(c.strip_prefix('#')?, 16).ok()).filter(|c| *c <= 0xffffff),
    })).collect();
    Some(Issue { title: hit["title"].as_str()?.to_string(), project: hit["projectName"].as_str().map(String::from), labels })
}

/// Local heavy builds. Each `heavy-build` runs its command in a memory-capped systemd --user scope
/// named heavy-build-<pid>, so those scopes are the running builds and their MemoryCurrent the
/// build's RAM; a `heavy-build` process without a scope waits for a slot.
pub fn heavy() -> Heavy {
    let run = |cmd: &str, args: &[&str]| Command::new(cmd).args(args).stdin(Stdio::null()).stderr(Stdio::null())
        .output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let units: Vec<String> = run("systemctl", &["--user", "list-units", "--type=scope", "--no-legend", "--plain", "heavy-build-*"])
        .lines().filter_map(|l| l.split_whitespace().next().map(String::from)).collect();
    let builds = if units.is_empty() { vec![] } else {
        let mut args = vec!["--user", "show", "-p", "Description", "-p", "MemoryCurrent"];
        args.extend(units.iter().map(String::as_str));
        parse_show(&run("systemctl", &args))
    };
    let procs: usize = run("pgrep", &["-fc", "[/]heavy-build "]).trim().parse().unwrap_or(0);
    let slots = std::env::var("HEAVY_SLOTS").ok().and_then(|s| s.parse().ok()).unwrap_or(2);
    Heavy { slots, waiting: procs.saturating_sub(builds.len()), builds }
}

/// `systemctl show -p Description -p MemoryCurrent <units>`: one block per unit, blank-line separated.
fn parse_show(out: &str) -> Vec<(String, u64)> {
    out.trim().split("\n\n").filter(|b| !b.trim().is_empty()).map(|block| {
        let prop = |k: &str| block.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix('=')).unwrap_or("");
        let desc = prop("Description").trim_start_matches("[systemd-run] ");
        // `/usr/bin/cargo build` reads as `cargo build`.
        let cmd = match desc.split_once(' ') {
            Some((exe, rest)) if exe.starts_with('/') => format!("{} {rest}", exe.rsplit('/').next().unwrap_or(exe)),
            _ if desc.starts_with('/') => desc.rsplit('/').next().unwrap_or(desc).to_string(),
            _ => desc.to_string(),
        };
        (cmd, prop("MemoryCurrent").parse().unwrap_or(0))
    }).collect()
}

/// A time as `2026-12-09T15:59:59Z`, as claude writes `written_at`.
pub fn format_utc(t: i64) -> String {
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::gmtime_r(&(t as libc::time_t), &mut tm);
        tm
    };
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
}

pub fn now() -> i64 {
    crate::store::now_ms() as i64 / 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_utc_with_offset_and_fraction() {
        assert_eq!(parse_utc("1970-01-02T00:00:00Z"), Some(86400));
        assert_eq!(parse_utc("2026-12-09T15:59:59.707344+00:00"), parse_utc("2026-12-09T16:59:59+01:00"));
        assert_eq!(parse_utc("2026-12-09T14:05:16.053Z"), Some(1796825116));
        assert_eq!(format_utc(1796825116), "2026-12-09T14:05:16Z");
    }

    #[test]
    fn formats_timer_and_heavy_builds() {
        assert_eq!(paddock_protocol::time::hm(3600 + 5 * 60 + 59), "1:05");
        assert!(is_issue_key("COR-623") && !is_issue_key("Support") && !is_issue_key("COR-") && !is_issue_key("cor-1"));
        let h = Heavy { slots: 2, waiting: 1, builds: vec![("cargo build".into(), 3 << 30)] };
        assert_eq!(h.lines(), vec!["cargo build · 3.0G", "1 waiting for a slot"]);
    }

    #[test]
    fn parses_an_issue_with_its_labels() {
        let hits: Value = serde_json::from_str(r##"[
            {"type":"project","name":"COR-1"},
            {"type":"issue","identifier":"COR-1","title":"t","projectName":"P",
             "labels":[{"name":"CLogics","color":"#4cb782"},{"name":"odd","color":"red"}]},
            {"type":"issue","identifier":"COR-2","title":"other"}]"##).unwrap();
        let issue = parse_issue(&hits, "COR-1").unwrap();
        assert_eq!(issue.project.as_deref(), Some("P"));
        assert_eq!(issue.labels, vec![Label { name: "CLogics".into(), colour: Some(0x4cb782) }, Label { name: "odd".into(), colour: None }]);
        assert!(parse_issue(&hits, "COR-2").unwrap().labels.is_empty());
        assert!(parse_issue(&hits, "COR-3").is_none());
    }

    #[test]
    fn parses_systemctl_show() {
        let out = "Description=[systemd-run] /usr/bin/cargo build -j 8\nMemoryCurrent=1073741824\n\nMemoryCurrent=5\nDescription=bitbake core-image\n";
        assert_eq!(parse_show(out), vec![("cargo build -j 8".into(), 1073741824), ("bitbake core-image".into(), 5)]);
    }

    #[test]
    fn parses_agy_usage_json() {
        let raw: Value = serde_json::from_str(r#"{
            "status": "SUCCESS",
            "command": {"name": "usage", "data": {"groups": [
                {"name": "Gemini Models", "buckets": [
                    {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.8, "reset_time": "2026-12-13T12:34:30Z"},
                    {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.85, "reset_time": "2026-12-12T17:23:55Z"}
                ]},
                {"name": "Claude and GPT models", "buckets": [
                    {"id": "3p-weekly", "window": "weekly", "remaining_fraction": 1},
                    {"id": "3p-5h", "window": "5h", "remaining_fraction": 1}
                ]}
            ]}}
        }"#).unwrap();
        let u = parse_agy_usage(&raw).unwrap();
        let gem = u.gemini.unwrap();
        assert!((gem.session.percent - 15.0).abs() < 0.01);
        assert!((gem.week.percent - 20.0).abs() < 0.01);
        assert!(gem.session.resets_at.is_some());
        let tp = u.third_party.unwrap();
        assert_eq!(tp.session.percent, 0.0);
        assert_eq!(tp.session.resets_at, None);
    }

    #[test]
    fn parses_codex_rate_limits() {
        let plus: Value = serde_json::from_str(r#"{
            "rateLimits": {
                "primary": {"usedPercent": 18, "windowDurationMins": 300, "resetsAt": 1796825116},
                "secondary": {"usedPercent": 42, "windowDurationMins": 10080, "resetsAt": 1797400000}
            }
        }"#).unwrap();
        let u = parse_codex_usage(&plus).unwrap();
        let p = u.primary.unwrap();
        assert_eq!((p.label.as_str(), p.limit.percent, p.multi_day), ("5H", 18.0, false));
        let s = u.secondary.unwrap();
        assert_eq!((s.label.as_str(), s.limit.percent, s.multi_day), ("WK", 42.0, true));

        let monthly: Value = serde_json::from_str(r#"{
            "rateLimits": {
                "primary": {"usedPercent": 2, "windowDurationMins": 43200, "resetsAt": 1798958360},
                "secondary": null
            }
        }"#).unwrap();
        let u2 = parse_codex_usage(&monthly).unwrap();
        assert_eq!(u2.primary.as_ref().unwrap().label, "MO");
        assert!(u2.primary.as_ref().unwrap().multi_day);
        assert!(u2.secondary.is_none());
    }
}
