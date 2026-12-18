//! What the sidebar's task cards call things: each name leaves out what the task's repos and slug
//! already say. An issue key counts only when its team is one of `teams`, Linear's team keys, or
//! any team while those are unknown (see `time::known_team`).

use waddle_protocol::time;

/// A task's name: the ticket key (`COR-623`) apart, and the rest of the slug without a leading
/// `<repo>-` of a repo the task links, dashes as spaces and the first letter up; the slug itself
/// when nothing is left (the slug is a repo's name). A title set by hand takes the rest's place,
/// and the key's too when it starts with it.
#[derive(Debug, PartialEq)]
pub struct TaskName {
    pub key: Option<String>,
    pub name: String,
}

pub fn task_name(slug: &str, repos: &[String], teams: &[String], title: Option<&str>) -> TaskName {
    match (split(slug, repos, teams), title) {
        ((key, _), Some(title)) => {
            let key = key.map(str::to_uppercase)
                .filter(|k| !strip_prefix(title, k).is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_digit())));
            TaskName { key, name: title.to_string() }
        }
        ((_, ""), None) => TaskName { key: None, name: slug.to_string() },
        ((key, rest), None) => TaskName { key: key.map(str::to_uppercase), name: capitalise(&rest.replace('-', " ")) },
    }
}

/// A chat's title in a task: a leading `<repo>: ` of one of the task's repos comes apart, to show
/// faint when the task has several repos and to drop when it has one, the rest then with its first
/// letter up.
pub fn chat_title<'a>(title: &'a str, repos: &[String]) -> (Option<&'a str>, String) {
    let split = repos.iter().find_map(|r| {
        let rest = strip_prefix(title, r)?.strip_prefix(": ").filter(|rest| !rest.is_empty())?;
        Some((&title[..r.len()], rest))
    });
    match split {
        Some((repo, rest)) if repos.len() > 1 => (Some(repo), rest.to_string()),
        Some((_, rest)) => (None, capitalise(rest)),
        None => (None, title.to_string()),
    }
}

/// The branch a task's repo line shows: `detached HEAD` without one, and none when it repeats the
/// task (its last segment is the slug, or the slug without its key and repo) or is the default
/// branch of a main checkout, which its "main" tag already says.
pub fn branch(branch: Option<&str>, main_default: bool, slug: &str, repos: &[String], teams: &[String]) -> Option<String> {
    let Some(branch) = branch else { return Some("detached HEAD".into()) };
    let last = branch.rsplit('/').next().unwrap_or(branch);
    (!main_default && last != slug && last != split(slug, repos, teams).1).then(|| branch.to_string())
}

/// A task's timer target: the one set by hand, else the key its slug starts with, else the issue
/// key one of its branches names. The slug's key is the one the task was made for; a branch can be
/// another issue's work the task picks up (a rebase, a review).
pub fn timer_target<'a>(issue: Option<&str>, branches: impl IntoIterator<Item = &'a str>, slug: &str, teams: &[String]) -> Option<String> {
    issue.map(String::from)
        .or_else(|| ticket_key(slug, teams).map(str::to_uppercase))
        .or_else(|| branches.into_iter().find_map(|b| branch_key(b, teams)))
}

/// The issue key a branch starts with after its type prefix, uppercased:
/// `feature/cor-1616-swupdate-install` → `COR-1616`.
fn branch_key(branch: &str, teams: &[String]) -> Option<String> {
    let rest = branch.split_once('/').map_or(branch, |(_, rest)| rest);
    let letters = rest.find(|c: char| !c.is_ascii_alphabetic()).filter(|&n| n > 0)?;
    let digits = rest[letters..].strip_prefix('-')?;
    let n = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
    let ends_word = !digits[n..].starts_with(|c: char| c.is_alphanumeric() || c == '_');
    (n > 0 && ends_word && time::known_team(&rest[..letters], teams)).then(|| rest[..letters + 1 + n].to_uppercase())
}

/// The issue's page in Linear, when the workspace's URL key is known and `key`'s team is one of
/// Linear's (not merely any team, as while the list is unknown).
pub fn issue_url(key: &str, teams: &[String], url_key: Option<&str>) -> Option<String> {
    let url_key = url_key.filter(|_| !teams.is_empty() && time::known_team(key, teams))?;
    Some(format!("https://linear.app/{url_key}/issue/{key}"))
}

/// A row's folder within its task, unless it is the task's only repo.
pub fn place(place: Option<String>, repos: &[String]) -> Option<String> {
    place.filter(|p| !matches!(repos, [only] if only == p))
}

/// The slug's ticket key (`cor-623`), and the rest without it and without a leading `<repo>-`.
fn split<'a>(slug: &'a str, repos: &[String], teams: &[String]) -> (Option<&'a str>, &'a str) {
    let (key, rest) = match ticket_key(slug, teams) {
        Some(key) => (Some(key), &slug[key.len() + 1..]),
        None => (None, slug),
    };
    let rest = repos.iter().filter_map(|r| strip_prefix(rest, r).and_then(|x| if x.is_empty() { Some(x) } else { x.strip_prefix('-') }))
        .min_by_key(|r| r.len()).unwrap_or(rest);
    (key, rest)
}

/// A leading `<letters>-<digits>` followed by a dash.
fn ticket_key<'a>(slug: &'a str, teams: &[String]) -> Option<&'a str> {
    let letters = slug.find(|c: char| !c.is_ascii_lowercase()).filter(|&n| n > 0)?;
    let digits = slug[letters..].strip_prefix('-')?;
    let n = digits.find(|c: char| !c.is_ascii_digit()).filter(|&n| n > 0)?;
    (digits[n..].starts_with('-') && time::known_team(&slug[..letters], teams)).then(|| &slug[..letters + 1 + n])
}

/// `s` without the prefix `p`, ignoring ASCII case.
fn strip_prefix<'a>(s: &'a str, p: &str) -> Option<&'a str> {
    s.get(..p.len()).filter(|h| h.eq_ignore_ascii_case(p)).map(|_| &s[p.len()..])
}

fn capitalise(s: &str) -> String {
    let mut chars = s.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_leave_out_what_the_task_says() {
        let one = vec!["grand-theft-basalte".to_string()];
        let two = vec!["clogics".to_string(), "core-system-yocto".to_string()];
        let nvr = vec!["basalte-nvr".to_string()];
        let name = |key: Option<&str>, name: &str| TaskName { key: key.map(String::from), name: name.into() };
        assert_eq!(task_name("grand-theft-basalte-godzilla-lunchbox", &one, &[], None), name(None, "Godzilla lunchbox"));
        assert_eq!(task_name("cor-623-core-super-swupdate-install", &two, &[], None), name(Some("COR-623"), "Core super swupdate install"));
        assert_eq!(task_name("basalte-nvr-recording-retention", &nvr, &[], None), name(None, "Recording retention"));
        assert_eq!(task_name("basalte-nvr", &nvr, &[], None), name(None, "basalte-nvr"));
        assert_eq!(task_name("cor-7-basalte-nvr", &nvr, &[], None), name(None, "cor-7-basalte-nvr"));
        assert_eq!(task_name("cor-623-core-super-swupdate-install", &two, &[], Some("Network boot")), name(Some("COR-623"), "Network boot"));
        assert_eq!(task_name("cor-623-core-super-swupdate-install", &two, &[], Some("cor-623 network boot")),
            name(None, "cor-623 network boot"));
        assert_eq!(task_name("basalte-nvr", &nvr, &[], Some("Retention")), name(None, "Retention"));
        assert_eq!(task_name("cor-623-core-super-swupdate-install", &two, &[], Some("COR-6234 x")), name(Some("COR-623"), "COR-6234 x"));

        assert_eq!(chat_title("grand-theft-basalte: you can now steal the lunchbox", &one), (None, "You can now steal the lunchbox".into()));
        assert_eq!(chat_title("Core-System-Yocto: check the A/B slot layout", &two),
            (Some("Core-System-Yocto"), "check the A/B slot layout".into()));
        assert_eq!(chat_title("Wire swupdate install into the core-super image", &two),
            (None, "Wire swupdate install into the core-super image".into()));

        let slug = "cor-623-core-super-swupdate-install";
        assert_eq!(branch(Some("feature/cor-623-core-super-swupdate-install"), false, slug, &two, &[]), None);
        assert_eq!(branch(Some("fix/recording-retention"), false, "basalte-nvr-recording-retention", &nvr, &[]), None);
        assert_eq!(branch(Some("main"), true, "grand-theft-basalte-godzilla-lunchbox", &one, &[]), None);
        assert_eq!(branch(Some("fix/other"), false, slug, &two, &[]).as_deref(), Some("fix/other"));
        assert_eq!(branch(None, false, slug, &two, &[]).as_deref(), Some("detached HEAD"));

        assert_eq!(place(Some("basalte-nvr".into()), &nvr), None);
        assert_eq!(place(Some("basalte-nvr/src".into()), &nvr).as_deref(), Some("basalte-nvr/src"));
        assert_eq!(place(Some("clogics".into()), &two).as_deref(), Some("clogics"));
    }

    #[test]
    fn a_timer_target_is_the_hand_set_one_else_the_slug_key_else_a_branch_key() {
        let slug = "cor-623-core-super-swupdate-install";
        assert_eq!(timer_target(Some("Support"), ["feature/cor-1616-x"], slug, &[]).as_deref(), Some("Support"));
        assert_eq!(timer_target(None, ["main", "feature/cor-1616-swupdate-install"], slug, &[]).as_deref(), Some("COR-623"));
        assert_eq!(timer_target(None, ["main", "feature/cor-1616-swupdate-install"], "waddle-swupdate", &[]).as_deref(), Some("COR-1616"));
        assert_eq!(timer_target(None, ["fix/COR-7"], "waddle-bot-subtitles", &[]).as_deref(), Some("COR-7"));
        assert_eq!(timer_target(None, ["cor-8.x"], "waddle-bot-subtitles", &[]).as_deref(), Some("COR-8"));
        assert_eq!(timer_target(None, ["feature/cor-16x", "feature/cor-", "feature/bot-subtitles"], slug, &[]).as_deref(), Some("COR-623"));
        assert_eq!(timer_target(None, ["feature/a/cor-9-x"], "waddle-bot-subtitles", &[]), None);
        assert_eq!(timer_target(None, [], "waddle-bot-subtitles", &[]), None);
        assert_eq!(timer_target(None, ["fix/mr-12-x"], "mr-3434-core-plus-measurement", &[]).as_deref(), Some("MR-3434"));
    }

    #[test]
    fn only_linear_teams_give_issue_keys_once_the_teams_are_known() {
        let teams = vec!["COR".to_string(), "APP".to_string()];
        let one = vec!["clogics".to_string()];
        assert_eq!(task_name("cor-623-x", &one, &teams, None), TaskName { key: Some("COR-623".into()), name: "X".into() });
        assert_eq!(task_name("mr-3434-core-plus-measurement", &one, &teams, None),
            TaskName { key: None, name: "Mr 3434 core plus measurement".into() });
        assert_eq!(timer_target(None, ["feature/cor-1616-x"], "mr-3434-y", &teams).as_deref(), Some("COR-1616"));
        assert_eq!(timer_target(None, ["fix/mr-12-x"], "mr-3434-y", &teams), None);
        assert_eq!(timer_target(None, ["fix/mr-12-x"], "cor-623-y", &teams).as_deref(), Some("COR-623"));
        assert_eq!(timer_target(Some("MR-1"), [], "x", &teams).as_deref(), Some("MR-1"));
        assert_eq!(issue_url("COR-623", &teams, Some("basalte")).as_deref(), Some("https://linear.app/basalte/issue/COR-623"));
        assert_eq!(issue_url("COR-623", &teams, None), None);
        assert_eq!(issue_url("COR-623", &[], Some("basalte")), None);
        assert_eq!(issue_url("MR-1", &teams, Some("basalte")), None);
    }
}
