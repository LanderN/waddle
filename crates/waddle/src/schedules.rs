//! Scheduled prompts for bots: `schedule.toml` in a bot's folder lists runs, each a cron line in
//! the server's local time and the prompt `waddle serve` sends the bot when it is due:
//!
//! ```toml
//! [[run]]
//! cron = "30 8 * * 1-5"
//! prompt = "Morning review"
//! ```
//!
//! The cron line has five fields: minute, hour, day of month, month, day of week (0 or 7 is
//! Sunday). Each takes `*`, a number, a range `a-b`, a step `*/n` or `a-b/n`, or a comma list of
//! these; a field starting with `*` leaves its days unrestricted. When both day fields are
//! restricted, either one matching is enough, as in cron. Times are wall-clock minutes, with no
//! daylight-saving special case: a run in the hour the clock skips doesn't happen, and one in the
//! hour it repeats happens twice. A run that falls while the server is down is skipped.

use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    run: Vec<RawRun>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRun {
    cron: String,
    prompt: String,
}

pub struct Run {
    pub cron: Cron,
    /// The cron line as written.
    pub line: String,
    pub prompt: String,
}

pub const FILE: &str = "schedule.toml";

pub fn parse(text: &str) -> Result<Vec<Run>, String> {
    let file: File = toml::from_str(text).map_err(|e| e.to_string())?;
    file.run.into_iter().map(|r| {
        if r.prompt.trim().is_empty() { return Err(format!("{}: the prompt is empty", r.cron)) }
        Ok(Run { cron: Cron::parse(&r.cron)?, line: r.cron, prompt: r.prompt.trim().to_string() })
    }).collect()
}

/// `text` with its `index`th run set to `cron` and `prompt`, the rest of the file as it was.
/// Refuses a cron line that doesn't parse, an empty prompt, and a file whose `index`th run is no
/// longer `old` (cron line as written, prompt) because it changed since it was read.
pub fn rewrite(text: &str, index: usize, old: (&str, &str), cron: &str, prompt: &str) -> Result<String, String> {
    let (cron, prompt) = (cron.trim(), prompt.trim());
    Cron::parse(cron)?;
    if prompt.is_empty() { return Err("the prompt is empty".into()) }
    let runs = parse(text)?;
    if !runs.get(index).is_some_and(|r| r.line == old.0 && r.prompt == old.1.trim()) {
        return Err("changed since the list was read; nothing was saved".to_string());
    }
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    let run = doc["run"].as_array_of_tables_mut().and_then(|r| r.get_mut(index)).expect("`parse` read this run");
    // Only a changed field is rewritten, keeping its comment and the other one's formatting.
    if cron != runs[index].line { set_value(run, "cron", cron.into()) }
    if prompt != runs[index].prompt { set_value(run, "prompt", prompt.into()) }
    Ok(doc.to_string())
}

/// `text` with a run of `cron` and `prompt` added at its end. Refuses a cron line that doesn't
/// parse, an empty prompt, and a file that doesn't.
pub fn append(text: &str, cron: &str, prompt: &str) -> Result<String, String> {
    let (cron, prompt) = (cron.trim(), prompt.trim());
    Cron::parse(cron)?;
    if prompt.is_empty() { return Err("the prompt is empty".into()) }
    parse(text)?;
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    let mut run = toml_edit::Table::new();
    run["cron"] = toml_edit::value(cron);
    run["prompt"] = toml_edit::value(prompt);
    match doc.get_mut("run").and_then(|r| r.as_array_of_tables_mut()) {
        Some(runs) => runs.push(run),
        None => doc["run"] = toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::from_iter([run])),
    }
    Ok(doc.to_string())
}

/// Sets `key` in `table` to `value`, keeping the old value's comments and spacing.
pub(crate) fn set_value(table: &mut toml_edit::Table, key: &str, mut value: toml_edit::Value) {
    if let Some(old) = table.get(key).and_then(|i| i.as_value()) {
        *value.decor_mut() = old.decor().clone();
    }
    table[key] = toml_edit::Item::Value(value);
}

/// The prompts due at `at`, joined by blank lines into one message.
pub fn due(runs: &[Run], at: Minute) -> Option<String> {
    let prompts: Vec<&str> = runs.iter().filter(|r| r.cron.matches(at)).map(|r| r.prompt.as_str()).collect();
    (!prompts.is_empty()).then(|| prompts.join("\n\n"))
}

/// A local time to match: minute, hour, day of month (1-31), month (1-12), day of week (0-6, Sunday 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Minute {
    pub minute: u32,
    pub hour: u32,
    pub day: u32,
    pub month: u32,
    pub weekday: u32,
}

impl Minute {
    /// The local time of `secs` since the epoch.
    pub fn local(secs: i64) -> Minute {
        let t = secs as libc::time_t;
        // SAFETY: `localtime_r` writes only into `tm`.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        unsafe { libc::localtime_r(&t, &mut tm) };
        Minute {
            minute: tm.tm_min as u32,
            hour: tm.tm_hour as u32,
            day: tm.tm_mday as u32,
            month: tm.tm_mon as u32 + 1,
            weekday: tm.tm_wday as u32,
        }
    }
}

pub struct Cron {
    fields: [Vec<bool>; 5],
    /// Whether the day-of-month and day-of-week fields were `*`.
    any_day: bool,
    any_weekday: bool,
}

impl Cron {
    pub fn parse(line: &str) -> Result<Cron, String> {
        let parts: Vec<&str> = line.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = parts[..] else {
            return Err(format!("{line}: a cron line has five fields"));
        };
        let field = |text: &str, lo: u32, hi: u32| set(text, lo, hi).map_err(|e| format!("{line}: {e}"));
        let mut weekdays = field(weekday, 0, 7)?;
        if weekdays[7] { weekdays[0] = true }
        Ok(Cron {
            fields: [field(minute, 0, 59)?, field(hour, 0, 23)?, field(day, 1, 31)?, field(month, 1, 12)?, weekdays],
            any_day: day.starts_with('*'),
            any_weekday: weekday.starts_with('*'),
        })
    }

    pub fn matches(&self, at: Minute) -> bool {
        let [minute, hour, ..] = &self.fields;
        minute[at.minute as usize] && hour[at.hour as usize] && self.day_matches(at)
    }

    fn day_matches(&self, at: Minute) -> bool {
        let [_, _, day, month, weekday] = &self.fields;
        let (d, w) = (day[at.day as usize], weekday[at.weekday as usize]);
        let days = match (self.any_day, self.any_weekday) {
            (false, false) => d || w,
            _ => d && w,
        };
        month[at.month as usize] && days
    }

    /// The first local minute after `secs` the line matches, in seconds since the epoch; none
    /// within four years (e.g. `0 0 30 2 *`).
    pub fn next_after(&self, secs: i64) -> Option<i64> {
        let [minute, hour, ..] = &self.fields;
        let t = secs as libc::time_t;
        // SAFETY: `localtime_r` writes only into `tm`; `mktime` normalises the `tm` it is given.
        let mut day: libc::tm = unsafe { std::mem::zeroed() };
        unsafe { libc::localtime_r(&t, &mut day) };
        let (mut from_hour, mut from_minute) = (day.tm_hour, day.tm_min + 1);
        for _ in 0..4 * 366 {
            (day.tm_hour, day.tm_min, day.tm_sec, day.tm_isdst) = (12, 0, 0, -1);
            unsafe { libc::mktime(&mut day) };
            let at = Minute { minute: 0, hour: 0, day: day.tm_mday as u32, month: day.tm_mon as u32 + 1, weekday: day.tm_wday as u32 };
            if self.day_matches(at) {
                for h in (from_hour..24).filter(|h| hour[*h as usize]) {
                    let first = if h == from_hour { from_minute } else { 0 };
                    for m in (first..60).filter(|m| minute[*m as usize]) {
                        let mut tm = day;
                        (tm.tm_hour, tm.tm_min, tm.tm_isdst) = (h, m, -1);
                        let when = unsafe { libc::mktime(&mut tm) } as i64;
                        if when > secs { return Some(when) }
                    }
                }
            }
            day.tm_mday += 1;
            (from_hour, from_minute) = (0, 0);
        }
        None
    }
}

/// A valid cron line in plain words where it is simple (`Weekdays 08:30`, `Every 15 minutes`),
/// otherwise the line itself.
pub fn describe(line: &str) -> String {
    let num = |s: &str| s.parse::<u32>().ok();
    let days = |w: &str| -> Option<String> {
        const NAMES: [&str; 8] = ["Sundays", "Mondays", "Tuesdays", "Wednesdays", "Thursdays", "Fridays", "Saturdays", "Sundays"];
        Some(match w {
            "*" => "Daily".into(),
            "1-5" => "Weekdays".into(),
            "0,6" | "6,0" | "6,7" | "6-7" => "Weekends".into(),
            w => NAMES.get(num(w)? as usize)?.to_string(),
        })
    };
    let parts: Vec<&str> = line.split_whitespace().collect();
    let words = match parts[..] {
        ["*", "*", "*", "*", "*"] => Some("Every minute".into()),
        [m, "*", "*", "*", "*"] => num(m).map(|m| format!("Hourly at :{m:02}"))
            .or_else(|| m.strip_prefix("*/").and_then(num).map(|n| format!("Every {n} minutes"))),
        [m, h, "*", "*", w] => match (num(m), num(h), days(w)) {
            (Some(m), Some(h), Some(d)) => Some(format!("{d} {h:02}:{m:02}")),
            _ => None,
        },
        _ => None,
    };
    words.unwrap_or_else(|| line.to_string())
}

/// The values `lo..=hi` a field allows, indexed by value.
fn set(text: &str, lo: u32, hi: u32) -> Result<Vec<bool>, String> {
    let mut on = vec![false; hi as usize + 1];
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, s)) => (r, s.parse::<u32>().ok().filter(|s| *s > 0).ok_or(format!("bad step in {part}"))?),
            None => (part, 1),
        };
        let num = |s: &str| s.parse::<u32>().ok().filter(|n| (lo..=hi).contains(n)).ok_or(format!("{s} is not in {lo}-{hi}"));
        let (from, to) = match range {
            "*" => (lo, hi),
            r => match r.split_once('-') {
                Some((a, b)) => (num(a)?, num(b)?),
                None if step > 1 => (num(r)?, hi),
                None => (num(r)?, num(r)?),
            },
        };
        if from > to { return Err(format!("{part} runs backwards")) }
        for v in (from..=to).step_by(step as usize) { on[v as usize] = true }
    }
    Ok(on)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(minute: u32, hour: u32, day: u32, month: u32, weekday: u32) -> Minute {
        Minute { minute, hour, day, month, weekday }
    }

    #[test]
    fn cron_lines_match_their_minutes() {
        let weekdays = Cron::parse("30 8 * * 1-5").unwrap();
        assert!(weekdays.matches(at(30, 8, 15, 12, 2)));
        assert!(!weekdays.matches(at(30, 8, 13, 12, 0)));
        assert!(!weekdays.matches(at(31, 8, 15, 12, 2)));

        let steps = Cron::parse("*/15 9-17/4,20 * * 7").unwrap();
        assert!(steps.matches(at(45, 13, 1, 1, 0)));
        assert!(steps.matches(at(0, 20, 1, 1, 0)));
        assert!(!steps.matches(at(0, 10, 1, 1, 0)));

        // A stepped star leaves the days unrestricted, so the weekday alone decides.
        let stepped = Cron::parse("0 0 */2 * 1").unwrap();
        assert!(stepped.matches(at(0, 0, 3, 1, 1)) && !stepped.matches(at(0, 0, 4, 1, 2)));

        // Both day fields restricted: either matches.
        let either = Cron::parse("0 0 1 * 1").unwrap();
        assert!(either.matches(at(0, 0, 1, 3, 4)) && either.matches(at(0, 0, 9, 3, 1)));
        assert!(!either.matches(at(0, 0, 9, 3, 2)));

        for bad in ["30 8 * *", "60 * * * *", "* * 0 * *", "5-1 * * * *", "*/0 * * * *"] {
            assert!(Cron::parse(bad).is_err(), "{bad}");
        }
    }

    /// Local 2026-`month`-`day` `hour`:`minute` in seconds since the epoch.
    fn local(month: i32, day: i32, hour: i32, minute: i32) -> i64 {
        // SAFETY: `mktime` only normalises the `tm` it is given.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        (tm.tm_year, tm.tm_mon, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_isdst) = (126, month - 1, day, hour, minute, -1);
        unsafe { libc::mktime(&mut tm) as i64 }
    }

    #[test]
    fn next_run_is_the_first_matching_minute_after_now() {
        // Tuesday 2026-12-15.
        let weekdays = Cron::parse("30 8 * * 1-5").unwrap();
        assert_eq!(weekdays.next_after(local(12, 15, 8, 0)), Some(local(12, 15, 8, 30)));
        assert_eq!(weekdays.next_after(local(12, 15, 8, 30)), Some(local(12, 16, 8, 30)));
        assert_eq!(weekdays.next_after(local(12, 18, 9, 0)), Some(local(12, 21, 8, 30)));
        let steps = Cron::parse("*/15 * * * *").unwrap();
        assert_eq!(steps.next_after(local(12, 31, 23, 50)), Some(local(13, 1, 0, 0)));
        assert_eq!(Cron::parse("0 0 30 2 *").unwrap().next_after(local(12, 15, 0, 0)), None);
    }

    #[test]
    fn simple_lines_read_in_plain_words() {
        for (line, words) in [
            ("30 8 * * 1-5", "Weekdays 08:30"),
            ("0 18 * * *", "Daily 18:00"),
            ("5 9 * * 6,0", "Weekends 09:05"),
            ("0 7 * * 1", "Mondays 07:00"),
            ("15 * * * *", "Hourly at :15"),
            ("*/10 * * * *", "Every 10 minutes"),
            ("0 9 1 * *", "0 9 1 * *"),
            ("0 8-17 * * 1-5", "0 8-17 * * 1-5"),
        ] {
            assert_eq!(describe(line), words);
        }
    }

    #[test]
    fn reads_a_schedule_file() {
        let s = parse("[[run]]\ncron = \"30 8 * * 1-5\"\nprompt = \"\"\"\nMorning review\n\"\"\"\n").unwrap();
        assert_eq!((s.len(), s[0].prompt.as_str()), (1, "Morning review"));
        assert_eq!(due(&s, at(30, 8, 15, 12, 2)).as_deref(), Some("Morning review"));
        assert_eq!(due(&s, at(31, 8, 15, 12, 2)), None);
        let two = parse("[[run]]\ncron = \"0 9 * * *\"\nprompt = \"a\"\n[[run]]\ncron = \"0 9 * * 1\"\nprompt = \"b\"\n").unwrap();
        assert_eq!(due(&two, at(0, 9, 15, 12, 1)).as_deref(), Some("a\n\nb"));
        assert!(parse("[[runs]]\ncron = \"0 9 * * *\"\nprompt = \"a\"\n").is_err());
        assert!(parse("[[run]]\ncron = \"30 8 * *\"\nprompt = \"x\"\n").is_err());
        assert!(parse("").unwrap().is_empty());
    }

    #[test]
    fn rewrites_one_run_and_keeps_the_rest_of_the_file() {
        let head = "# Daily runs\n[[run]]\ncron = \"30 8 * * 1-5\"   # weekdays\nprompt = \"\"\"\nMorning \\\nreview\n\"\"\"\n";
        let file = format!("{head}\n[[run]]\ncron = \"0 18 * * *\"\nprompt = \"Evening\"\n");
        let morning = ("30 8 * * 1-5", "Morning review");
        let prompt = "Wrap up\n\nthe \"week\" \\ '''";
        let out = rewrite(&file, 1, ("0 18 * * *", "Evening"), "0 19 * * 5", prompt).unwrap();
        let runs = parse(&out).unwrap();
        assert_eq!((runs[1].line.as_str(), runs[1].prompt.as_str()), ("0 19 * * 5", prompt));
        assert!(out.starts_with(head), "{out}");

        // Only the cron line changes: its comment stays, and the prompt as written.
        let out = rewrite(&file, 0, morning, "45 8 * * 1-5", "Morning review").unwrap();
        assert_eq!(out, file.replace("30 8", "45 8"));

        // The run no longer is what was read: nothing is written.
        assert!(rewrite(&file, 0, ("30 8 * * *", "Morning review"), "0 9 * * *", "x").unwrap_err().contains("changed"));
        assert!(rewrite(&file, 2, morning, "0 9 * * *", "x").unwrap_err().contains("changed"));
        assert!(rewrite(&file, 0, morning, "61 8 * * *", "x").is_err());
        assert!(rewrite(&file, 0, morning, "0 9 * * *", "  ").is_err());

        // A run added at the end keeps the file as it was before it.
        let out = append(&file, "0 7 * * 1", "Plan the week").unwrap();
        assert!(out.starts_with(&file), "{out}");
        let runs = parse(&out).unwrap();
        assert_eq!((runs.len(), runs[2].line.as_str(), runs[2].prompt.as_str()), (3, "0 7 * * 1", "Plan the week"));
        assert_eq!(parse(&append("", "0 7 * * 1", "x").unwrap()).unwrap().len(), 1);
        assert!(append(&file, "0 7 * *", "x").is_err() && append(&file, "0 7 * * 1", " ").is_err());
    }
}
