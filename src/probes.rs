//! The status bar's probes, each a blocking call run off the UI thread: Claude plan usage, the
//! MetroGnome timer and local heavy builds.

use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::store::home;

#[derive(Clone, Debug, PartialEq)]
pub struct Limit {
    pub percent: f64,
    /// Seconds since the epoch; none when untouched (0% used).
    pub resets_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Usage {
    pub session: Limit,
    pub week: Limit,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgyUsage {
    pub gemini: Option<Usage>,
    pub third_party: Option<Usage>,
}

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

#[derive(Clone, Debug, PartialEq)]
pub struct Timer {
    /// An issue key, a fixed task or a project name.
    pub label: String,
    /// Seconds since the epoch.
    pub since: i64,
    /// The Linear issue, when the label is an issue key MetroGnome finds.
    pub issue: Option<Issue>,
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

/// A Linear issue key such as `COR-623`.
pub fn is_issue_key(label: &str) -> bool {
    label.split_once('-').is_some_and(|(team, n)|
        !team.is_empty() && team.bytes().all(|b| b.is_ascii_uppercase()) && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Issue {
    pub title: String,
    pub project: Option<String>,
    pub labels: Vec<Label>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Label {
    pub name: String,
    /// 0xrrggbb, None when Linear's `#rrggbb` does not parse.
    pub colour: Option<u32>,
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

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Heavy {
    pub slots: usize,
    pub waiting: usize,
    /// Each running build's command and RAM in bytes.
    pub builds: Vec<(String, u64)>,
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

/// Elapsed seconds as `h:mm`.
pub fn hm(secs: i64) -> String {
    let mins = secs.max(0) / 60;
    format!("{}:{:02}", mins / 60, mins % 60)
}

/// One line per running build, then how many wait.
pub fn heavy_lines(h: &Heavy) -> Vec<String> {
    h.builds.iter().map(|(cmd, bytes)| format!("{cmd} · {}", gb(*bytes)))
        .chain((h.waiting > 0).then(|| format!("{} waiting for a slot", h.waiting))).collect()
}

pub fn gb(bytes: u64) -> String {
    let g = bytes as f64 / 1073741824.0;
    if g >= 10.0 { format!("{g:.0}G") } else { format!("{g:.1}G") }
}

/// `2026-12-09T15:59:59.707+00:00` or `…Z` as seconds since the epoch.
pub fn parse_utc(s: &str) -> Option<i64> {
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?, num(14..16)?, num(17..19)?);
    // Days from civil (Howard Hinnant).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let mut t = days * 86400 + h * 3600 + mi * 60 + se;
    // An offset such as +01:00 after the seconds and any fraction.
    let tail = &s[19..];
    if let Some(pos) = tail.find(['+', '-']) {
        let off = &tail[pos..];
        let sign = if off.starts_with('-') { -1 } else { 1 };
        let oh: i64 = off.get(1..3)?.parse().ok()?;
        let om: i64 = off.get(4..6).and_then(|m| m.parse().ok()).unwrap_or(0);
        t -= sign * (oh * 3600 + om * 60);
    }
    Some(t)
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

/// Local (weekday 0 = Sunday, hour, minute) of a time.
pub fn local(t: i64) -> (i32, i32, i32) {
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&(t as libc::time_t), &mut tm);
        (tm.tm_wday, tm.tm_hour, tm.tm_min)
    }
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
        assert_eq!(hm(3600 + 5 * 60 + 59), "1:05");
        assert!(is_issue_key("COR-623") && !is_issue_key("Support") && !is_issue_key("COR-") && !is_issue_key("cor-1"));
        let h = Heavy { slots: 2, waiting: 1, builds: vec![("cargo build".into(), 3 << 30)] };
        assert_eq!(heavy_lines(&h), vec!["cargo build · 3.0G", "1 waiting for a slot"]);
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
}
