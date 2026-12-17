//! Pure formatting, time parsing, and path helpers shared between server and clients.

use std::path::{Path, PathBuf};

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

/// Milliseconds since the epoch as `2026-12-09T15:59:59.707Z`.
pub fn utc_iso(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // Civil from days (Howard Hinnant).
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z", rem / 3600, rem / 60 % 60, rem % 60, ms % 1000)
}

/// Elapsed seconds as `h:mm`.
pub fn hm(secs: i64) -> String {
    let mins = secs.max(0) / 60;
    format!("{}:{:02}", mins / 60, mins % 60)
}

pub fn gb(bytes: u64) -> String {
    let g = bytes as f64 / 1073741824.0;
    if g >= 10.0 { format!("{g:.0}G") } else { format!("{g:.1}G") }
}

/// How long ago `at_ms` was relative to `now_ms`: `now`, `5m`, `3h`, `2d`.
pub fn ago_ms(at_ms: u64, now_ms: u64) -> Option<String> {
    if at_ms == 0 { return None }
    let secs = now_ms.saturating_sub(at_ms) / 1000;
    Some(match secs {
        0..60 => "now".into(),
        60..3600 => format!("{}m", secs / 60),
        3600..86400 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86400),
    })
}

/// A Linear issue key such as `COR-623`.
pub fn is_issue_key(label: &str) -> bool {
    label.split_once('-').is_some_and(|(team, n)|
        !team.is_empty() && team.bytes().all(|b| b.is_ascii_uppercase()) && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether `key`'s team (before the dash, any case) is one of `teams`, Linear's team keys; any team
/// when the list is unknown (empty).
pub fn known_team(key: &str, teams: &[String]) -> bool {
    let team = key.split_once('-').map_or(key, |(team, _)| team);
    teams.is_empty() || teams.iter().any(|t| t.eq_ignore_ascii_case(team))
}

/// `~` for `home`, for display.
pub fn tilde(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// `path` on `machine`, as Waddle keys it.
pub fn place_machine(machine: &str, path: &Path) -> PathBuf {
    PathBuf::from(format!("{machine}:{}", path.display()))
}

/// The machine a path is on (none for the server's own machine) and the path there.
pub fn split_machine(path: &Path) -> (Option<&str>, &Path) {
    let text = path.to_str().unwrap_or_default();
    match text.split_once(':') {
        Some((machine, rest)) if !machine.is_empty() && !machine.contains('/') && rest.starts_with('/') =>
            (Some(machine), Path::new(rest)),
        _ => (None, path),
    }
}

pub fn path_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// `Fix the Core's boot!` → `fix-the-core-s-boot`.
pub fn slug(name: &str) -> String {
    let dashed: String = name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    dashed.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-")
}

/// `path` as the task folders see it: in a linked checkout, the same place through the link.
pub fn through_links(path: &Path, links: &[(PathBuf, PathBuf)]) -> PathBuf {
    links.iter().find_map(|(real, link)| {
        let rest = path.strip_prefix(real).ok()?;
        Some(if rest.as_os_str().is_empty() { link.clone() } else { link.join(rest) })
    }).unwrap_or_else(|| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_utc_and_formats_helpers() {
        assert_eq!(parse_utc("1970-01-02T00:00:00Z"), Some(86400));
        assert_eq!(utc_iso(1_765_295_999_707), "2025-12-09T15:59:59.707Z");
        assert_eq!(parse_utc(&utc_iso(951_782_400_000)), Some(951_782_400));
        assert_eq!(parse_utc("2026-12-09T15:59:59.707344+00:00"), parse_utc("2026-12-09T16:59:59+01:00"));
        assert_eq!(hm(3600 + 5 * 60 + 59), "1:05");
        assert!(is_issue_key("COR-623") && !is_issue_key("Support") && !is_issue_key("COR-") && !is_issue_key("cor-1"));
        let teams = vec!["COR".to_string()];
        assert!(known_team("cor-623", &teams) && !known_team("MR-3434", &teams) && known_team("MR-3434", &[]));
        assert_eq!(slug("  Fix the Core's boot!  "), "fix-the-core-s-boot");
        assert_eq!(tilde(Path::new("/home/a/dev/x"), Path::new("/home/a")), "~/dev/x");
    }
}
