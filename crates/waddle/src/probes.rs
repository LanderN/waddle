//! The sidebar footer's probes, each a blocking call run off the UI thread: Claude plan usage, the
//! MetroGnome timer, local heavy builds and the machine's resources.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub use waddle_protocol::model::{AgyUsage, CodexLimit, CodexUsage, Disk, Heavy, Issue, IssueLabel as Label, Limit, Power, Resources, Timer, Usage};
pub use waddle_protocol::time::{is_issue_key, parse_utc};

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
            "clientInfo": {"name": "waddle-probe", "version": env!("CARGO_PKG_VERSION")},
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

/// One sample of this machine's resources: Linux and macOS each read their own sources (see
/// `linux` and `macos`). `cpu` carries the previous CPU counters between calls on Linux.
pub fn resources(cpu: &mut Option<(u64, u64)>) -> Resources {
    #[cfg(target_os = "macos")]
    { let _ = cpu; macos::resources() }
    #[cfg(not(target_os = "macos"))]
    { linux::resources(cpu) }
}

#[cfg(any(not(target_os = "macos"), test))]
mod linux {
    use super::*;

    /// One sample of this machine's resources: the cpu line of /proc/stat, the memory lines of
    /// /proc/meminfo, the coretemp package temperature, power-status.service's JSON, the dGPU's draw
    /// from nvidia-smi only while it is awake (nvidia-smi would wake it), and df's local filesystems
    /// except the boot and EFI partitions and read-only mounts. `cpu` carries the previous (idle, total)
    /// jiffies between calls.
    #[cfg(not(target_os = "macos"))]
        pub(super) fn resources(cpu: &mut Option<(u64, u64)>) -> Resources {
        let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
        let run = |cmd: &str, args: &[&str]| Command::new(cmd).args(args).stdin(Stdio::null()).stderr(Stdio::null())
            .output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        let stat = read("/proc/stat");
        let busy = parse_cpu(stat.lines().next().unwrap_or("")).and_then(|now| {
            let share = cpu.map(|(idle, total)| 1. - now.0.saturating_sub(idle) as f64 / (now.1.saturating_sub(total)).max(1) as f64);
            *cpu = Some(now);
            share
        });
        let mem = parse_meminfo(&read("/proc/meminfo"));
        let kb = |k: &str| mem.iter().find(|(n, _)| n == k).map(|(_, v)| v * 1024);
        let pair = |total: &str, free: &str| Some((kb(total)?.saturating_sub(kb(free)?), kb(total)?)).filter(|(_, t)| *t > 0);
        let temp = std::fs::read_dir("/sys/class/hwmon").into_iter().flatten().flatten()
            .find(|h| read(&h.path().join("name").to_string_lossy()).trim() == "coretemp")
            .and_then(|h| read(&h.path().join("temp1_input").to_string_lossy()).trim().parse::<f64>().ok())
            .map(|m| m / 1000.);
        let gpu_awake = std::fs::read_dir("/sys/bus/pci/drivers/nvidia").into_iter().flatten().flatten()
            .any(|d| read(&d.path().join("power/runtime_status").to_string_lossy()).trim() == "active");
        let gpu = gpu_awake.then(|| run("nvidia-smi", &["--format=csv,noheader,nounits",
            "--query-gpu=power.draw.average,enforced.power.limit,clocks_event_reasons.sw_power_cap,clocks_event_reasons.hw_power_brake_slowdown,clocks_event_reasons.sw_thermal_slowdown,clocks_event_reasons.hw_thermal_slowdown"]))
            .and_then(|csv| parse_gpu(&csv));
        let df = run("df", &["-lP", "-B1", "-x", "tmpfs", "-x", "devtmpfs", "-x", "efivarfs", "-x", "overlay"]);
        Resources {
            cpu: busy,
            temp,
            power: parse_power(&read("/run/power-status/status.json"), super::now() as f64),
            gpu,
            ram: pair("MemTotal", "MemAvailable"),
            swap: pair("SwapTotal", "SwapFree"),
            disks: parse_df(&df, &read_only_mounts(&read("/proc/self/mounts"))),
        }
    }

    /// `cpu  user nice system idle iowait …` as (idle + iowait, total) jiffies.
    pub(super) fn parse_cpu(line: &str) -> Option<(u64, u64)> {
        let mut f = line.split_whitespace();
        if f.next()? != "cpu" { return None }
        let n: Vec<u64> = f.filter_map(|x| x.parse().ok()).collect();
        Some((n.get(3)? + n.get(4)?, n.iter().sum()))
    }

    pub(super) fn parse_meminfo(s: &str) -> Vec<(String, u64)> {
        s.lines().filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            Some((k.to_string(), v.split_whitespace().next()?.parse().ok()?))
        }).collect()
    }

    /// power-status.service's JSON: the system draw, its share the CPU package against PL1, and the
    /// PL1/PL2 limits capping it. Without MSR access the service reports no reasons; then the CPU
    /// counts as capped at PL1 while it sits within 5% of it. None when the file is over 10 s old.
    pub(super) fn parse_power(json: &str, now: f64) -> Option<Power> {
        let v: Value = serde_json::from_str(json).ok()?;
        if now - v["time"].as_f64()? > 10. { return None }
        let package = v["package_w"].as_f64()?;
        let pl1 = v["pl1"].as_f64();
        let capped = match v["reasons"].as_array() {
            Some(r) => r.iter().filter_map(Value::as_str).filter(|r| *r == "PL1" || *r == "PL2").map(String::from).collect(),
            None => pl1.filter(|pl1| package >= 0.95 * pl1).map(|_| vec!["PL1".to_string()]).unwrap_or_default(),
        };
        let limit = pl1.filter(|l| *l > 0.).unwrap_or(package.max(1.));
        Some(Power { watts: v["psys_w"].as_f64().unwrap_or(package), frac: package / limit, capped })
    }

    /// nvidia-smi's CSV line: draw, limit, then whether the power cap, power brake, thermal and HW
    /// thermal throttles are active.
    pub(super) fn parse_gpu(csv: &str) -> Option<Power> {
        let f: Vec<&str> = csv.trim().split(',').map(str::trim).collect();
        if f.len() < 6 { return None }
        let (watts, limit) = (f[0].parse::<f64>().ok()?, f[1].parse::<f64>().unwrap_or(0.));
        let capped = ["power cap", "power brake", "thermal", "HW thermal"].iter().zip(&f[2..6])
            .filter(|(_, on)| **on == "Active").map(|(r, _)| r.to_string()).collect();
        Some(Power { watts, frac: watts / if limit > 0. { limit } else { 1. }, capped })
    }

    /// `df -lP -B1`: one disk per local filesystem, except /boot, /efi and read-only mounts
    /// (squashfs, AppImage FUSE mounts), which df shows as full.
    pub(super) fn parse_df(out: &str, read_only: &[String]) -> Vec<Disk> {
        out.lines().skip(1).filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let mount = f.get(5..)?.join(" ");
            if ["/boot", "/efi"].iter().any(|b| mount == *b || mount.starts_with(&format!("{b}/"))) { return None }
            if read_only.contains(&mount) { return None }
            let (used, avail): (u64, u64) = (f.get(2)?.parse().ok()?, f.get(3)?.parse().ok()?);
            Some(Disk { mount, used, total: used + avail })
        }).collect()
    }

    /// The mount points of /proc/self/mounts mounted `ro`. A mount point mounted over another
    /// takes the flags of its last line, the mount df reports.
    pub(super) fn read_only_mounts(mounts: &str) -> Vec<String> {
        let mut flags: Vec<(String, bool)> = Vec::new();
        for l in mounts.lines() {
            let f: Vec<&str> = l.split(' ').collect();
            let (Some(mount), Some(opts)) = (f.get(1), f.get(3)) else { continue };
            let mount = unescape_octal(mount);
            let ro = opts.split(',').any(|o| o == "ro");
            flags.retain(|(m, _)| *m != mount);
            flags.push((mount, ro));
        }
        flags.into_iter().filter(|(_, ro)| *ro).map(|(m, _)| m).collect()
    }

    /// The kernel writes space, tab, newline and backslash in mount points as `\ooo` octal escapes.
    fn unescape_octal(s: &str) -> String {
        let b = s.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            let oct = b.get(i + 1..i + 4).filter(|d| b[i] == b'\\' && d.iter().all(|c| (b'0'..=b'7').contains(c)));
            match oct {
                Some(d) => { out.push(d.iter().fold(0u8, |n, c| n.wrapping_mul(8) + (c - b'0'))); i += 4 }
                None => { out.push(b[i]); i += 1 }
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }
}

/// macOS has no /proc, coretemp or power-status.service: CPU from iostat, memory from vm_stat and
/// sysctl, the data volume from df, and no temperature, power or GPU readings.
#[cfg(any(target_os = "macos", test))]
mod macos {
    use super::*;

    #[cfg(target_os = "macos")]
    pub(super) fn resources() -> Resources {
        let run = |cmd: &str, args: &[&str]| Command::new(cmd).args(args).stdin(Stdio::null()).stderr(Stdio::null())
            .output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        Resources {
            cpu: parse_iostat(&run("iostat", &["-n", "0", "-c", "2", "-w", "1"])),
            ram: parse_vm_stat(&run("vm_stat", &[]), run("sysctl", &["-n", "hw.memsize"]).trim().parse().ok()),
            swap: parse_swapusage(&run("sysctl", &["-n", "vm.swapusage"])),
            disks: parse_df(&run("df", &["-kP", "/System/Volumes/Data"])),
            ..Resources::default()
        }
    }

    /// `iostat -n 0 -c 2 -w 1`: the busy share from the last sample's `id` column (the first
    /// sample averages since boot).
    pub(super) fn parse_iostat(out: &str) -> Option<f64> {
        let idle: f64 = out.lines().rev().find(|l| !l.trim().is_empty())?.split_whitespace().nth(2)?.parse().ok()?;
        Some((1. - idle / 100.).clamp(0., 1.))
    }

    /// `vm_stat` and `hw.memsize` as used and total bytes: free, inactive and speculative pages
    /// count as available.
    pub(super) fn parse_vm_stat(out: &str, total: Option<u64>) -> Option<(u64, u64)> {
        let total = total.filter(|t| *t > 0)?;
        let page: u64 = out.split("page size of ").nth(1)?.split_whitespace().next()?.parse().ok()?;
        let pages: u64 = out.lines().filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            ["Pages free", "Pages inactive", "Pages speculative"].contains(&k.trim()).then(|| v.trim().trim_end_matches('.').parse::<u64>().ok())?
        }).sum();
        Some((total.saturating_sub(pages * page), total))
    }

    /// `vm.swapusage` (`total = 2048.00M  used = 1024.50M  free = …`) as used and total bytes;
    /// none without swap.
    pub(super) fn parse_swapusage(out: &str) -> Option<(u64, u64)> {
        let value = |key: &str| {
            let v = out.split(&format!("{key} = ")).nth(1)?.split_whitespace().next()?;
            let (n, unit) = v.split_at(v.find(|c: char| c.is_ascii_alphabetic())?);
            let scale = match unit { "K" => 1u64 << 10, "M" => 1 << 20, "G" => 1 << 30, "T" => 1 << 40, _ => return None };
            Some((n.parse::<f64>().ok()? * scale as f64) as u64)
        };
        Some((value("used")?, value("total")?)).filter(|(_, t)| *t > 0)
    }

    /// `df -kP /System/Volumes/Data`: the data volume, which holds the user's files, shown as `/`.
    pub(super) fn parse_df(out: &str) -> Vec<Disk> {
        out.lines().skip(1).filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let (used, avail): (u64, u64) = (f.get(2)?.parse().ok()?, f.get(3)?.parse().ok()?);
            Some(Disk { mount: "/".into(), used: used * 1024, total: (used + avail) * 1024 })
        }).collect()
    }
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
        assert_eq!(waddle_protocol::time::hm(3600 + 5 * 60 + 59), "1:05");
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
    fn parses_linux_resource_samples() {
        use linux::*;
        assert_eq!(parse_cpu("cpu  10 0 5 80 5 0 0 0 0 0"), Some((85, 100)));
        assert_eq!(parse_cpu("intr 1"), None);
        let json = r#"{"time": 100.0, "psys_w": 60.0, "package_w": 48.0, "pl1": 50.0, "pl2": 77.0, "reasons": ["PL1", "THERM"]}"#;
        assert_eq!(parse_power(json, 105.), Some(Power { watts: 60., frac: 0.96, capped: vec!["PL1".into()] }));
        assert_eq!(parse_power(json, 120.), None);
        let no_msr = r#"{"time": 100.0, "package_w": 49.0, "pl1": 50.0}"#;
        assert_eq!(parse_power(no_msr, 100.).unwrap().capped, vec!["PL1".to_string()]);
        let gpu = parse_gpu("6.20, 80.00, Not Active, Not Active, Active, Not Active\n").unwrap();
        assert_eq!((gpu.watts, gpu.capped), (6.2, vec!["thermal".to_string()]));
        let df = "Filesystem 1-blocks Used Available Capacity Mounted on\n/dev/a 100 60 40 60% /\n/dev/b 10 1 9 10% /boot\n/dev/c 10 2 8 20% /mnt/my disk\n\
            rusty 5 5 0 100% /tmp/.mount_rusty\n/dev/d 5 5 0 100% /mnt/ro disk\n";
        let mounts = "/dev/a / ext4 rw,relatime 0 0\n/dev/c /mnt/my\\040disk ext4 rw 0 0\n\
            rusty /tmp/.mount_rusty fuse.rusty.AppImage ro,nosuid,nodev 0 0\n/dev/d /mnt/ro\\040disk ext4 rw 0 0\n/dev/d /mnt/ro\\040disk ext4 ro 0 0\n";
        assert_eq!(parse_df(df, &read_only_mounts(mounts)), vec![Disk { mount: "/".into(), used: 60, total: 100 }, Disk { mount: "/mnt/my disk".into(), used: 2, total: 10 }]);
    }

    #[test]
    fn parses_macos_resource_samples() {
        use macos::*;
        let iostat = "              cpu    load average\n    us sy id   1m   5m   15m\n     5  3 92  2.10 2.05 1.99\n    20 10 70  2.10 2.05 1.99\n";
        assert!((parse_iostat(iostat).unwrap() - 0.3).abs() < 1e-9);
        assert_eq!(parse_iostat(""), None);
        let vm_stat = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\nPages free:                               1000.\nPages active:                            5000.\nPages inactive:                           500.\nPages speculative:                        500.\nPages wired down:                        2000.\n";
        assert_eq!(parse_vm_stat(vm_stat, Some(17_179_869_184)), Some((17_179_869_184 - 2000 * 16384, 17_179_869_184)));
        assert_eq!(parse_vm_stat(vm_stat, None), None);
        assert_eq!(parse_swapusage("total = 2048.00M  used = 1024.50M  free = 1023.50M  (encrypted)"), Some((1_074_266_112, 2_147_483_648)));
        assert_eq!(parse_swapusage("total = 0.00M  used = 0.00M  free = 0.00M  (encrypted)"), None);
        let df = "Filesystem     1024-blocks      Used Available Capacity  Mounted on\n/dev/disk3s5    482797652 300000000 150000000    67%    /System/Volumes/Data\n";
        assert_eq!(parse_df(df), vec![Disk { mount: "/".into(), used: 300_000_000 * 1024, total: 450_000_000 * 1024 }]);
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
