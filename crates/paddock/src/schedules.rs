//! Scheduled prompts for bots: `schedule.toml` in a bot's folder lists runs, each a cron line in
//! the server's local time and the prompt `paddock serve` sends the bot when it is due:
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
    pub prompt: String,
}

pub const FILE: &str = "schedule.toml";

pub fn parse(text: &str) -> Result<Vec<Run>, String> {
    let file: File = toml::from_str(text).map_err(|e| e.to_string())?;
    file.run.into_iter().map(|r| {
        if r.prompt.trim().is_empty() { return Err(format!("{}: the prompt is empty", r.cron)) }
        Ok(Run { cron: Cron::parse(&r.cron)?, prompt: r.prompt.trim().to_string() })
    }).collect()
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
        let [minute, hour, day, month, weekday] = &self.fields;
        let (d, w) = (day[at.day as usize], weekday[at.weekday as usize]);
        let days = match (self.any_day, self.any_weekday) {
            (false, false) => d || w,
            _ => d && w,
        };
        minute[at.minute as usize] && hour[at.hour as usize] && month[at.month as usize] && days
    }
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
}
