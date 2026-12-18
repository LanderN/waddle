//! The state of the GitLab merge requests and Linear issues the todos link: merge requests through
//! `glab api graphql`, issues through Linear's API with the key in `linear-api-key` in the config
//! folder (without it, issue links have no state). These calls block; run them off the UI thread.

use std::collections::HashMap;
use std::io::Write;
use std::process::{Command, Stdio};

use waddle_protocol::model::ReviewState;
use waddle_protocol::todo::LinkState;
use serde_json::Value;

#[derive(Debug, PartialEq)]
struct Mr {
    url: String,
    host: String,
    project: String,
    iid: String,
}

#[derive(Debug, PartialEq)]
struct Issue {
    url: String,
    key: String,
}

fn parse(urls: &[String]) -> (Vec<Mr>, Vec<Issue>) {
    let (mut mrs, mut issues) = (vec![], vec![]);
    for url in urls {
        let Some(rest) = url.strip_prefix("https://") else { continue };
        if let Some((before, after)) = rest.split_once("/-/merge_requests/")
            && let Some((host, project)) = before.split_once('/')
        {
            let iid: String = after.chars().take_while(char::is_ascii_digit).collect();
            let mr = Mr { url: url.clone(), host: host.into(), project: project.into(), iid };
            if !mr.iid.is_empty() && !mrs.contains(&mr) { mrs.push(mr) }
        } else if let Some(rest) = rest.strip_prefix("linear.app/")
            && let Some((_, after)) = rest.split_once("/issue/")
        {
            let key = after.split('/').next().unwrap_or(after).to_string();
            let issue = Issue { url: url.clone(), key };
            if waddle_protocol::time::is_issue_key(&issue.key) && !issues.contains(&issue) { issues.push(issue) }
        }
    }
    (mrs, issues)
}

/// The states it could fetch, by URL. A failed lookup leaves its links out.
pub fn states(urls: &[String]) -> HashMap<String, LinkState> {
    let (mrs, issues) = parse(urls);
    let mut states = HashMap::new();
    let mut hosts: Vec<&str> = mrs.iter().map(|m| m.host.as_str()).collect();
    hosts.sort();
    hosts.dedup();
    for host in hosts {
        let of_host: Vec<&Mr> = mrs.iter().filter(|m| m.host == host).collect();
        let out = Command::new("glab")
            .args(["api", "graphql", "--hostname", host, "-f", &format!("query={}", gitlab_query(&of_host))])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        if let Ok(out) = out
            && let Ok(v) = serde_json::from_slice::<Value>(&out.stdout)
        {
            states.extend(gitlab_states(&of_host, &v["data"]));
        }
    }
    if !issues.is_empty()
        && let Some(v) = linear(&linear_query(&issues))
    {
        states.extend(linear_states(&issues, &v["data"]));
    }
    states
}

// One `projects` field rather than an aliased `project` per project: GitLab's query complexity
// limit refuses more than a few aliased projects.
fn gitlab_query(mrs: &[&Mr]) -> String {
    let mut projects: Vec<&str> = mrs.iter().map(|m| m.project.as_str()).collect();
    let mut iids: Vec<&str> = mrs.iter().map(|m| m.iid.as_str()).collect();
    projects.sort();
    projects.dedup();
    iids.sort();
    iids.dedup();
    format!(
        "query {{ projects(fullPaths: {}, first: 100) {{ nodes {{ fullPath mergeRequests(iids: {}) {{ nodes {{ iid state draft conflicts headPipeline {{ status }} }} }} }} }} }}",
        serde_json::to_string(&projects).unwrap(),
        serde_json::to_string(&iids).unwrap(),
    )
}

fn gitlab_states(mrs: &[&Mr], data: &Value) -> HashMap<String, LinkState> {
    let mut states = HashMap::new();
    for project in data["projects"]["nodes"].as_array().into_iter().flatten() {
        let path = project["fullPath"].as_str().unwrap_or_default();
        for node in project["mergeRequests"]["nodes"].as_array().into_iter().flatten() {
            let state = match node["state"].as_str() {
                Some("merged") => ReviewState::Merged,
                Some("closed" | "locked") => ReviewState::Closed,
                _ if node["draft"] == true => ReviewState::Draft,
                _ => ReviewState::Open,
            };
            let blocked = node["conflicts"] == true || node["headPipeline"]["status"] == "FAILED";
            for mr in mrs.iter().filter(|m| Some(m.iid.as_str()) == node["iid"].as_str() && m.project.eq_ignore_ascii_case(path)) {
                states.insert(mr.url.clone(), LinkState::Mr { state, blocked });
            }
        }
    }
    states
}

fn linear_query(issues: &[Issue]) -> String {
    let fields: Vec<String> = issues.iter().enumerate()
        .map(|(i, issue)| format!("i{i}: issue(id: {}) {{ state {{ name type color }} }}", serde_json::to_string(&issue.key).unwrap()))
        .collect();
    format!("query {{ {} }}", fields.join(" "))
}

// An issue Linear can't find fails only its own alias; the rest still come back in `data`.
fn linear_states(issues: &[Issue], data: &Value) -> HashMap<String, LinkState> {
    issues.iter().enumerate().filter_map(|(i, issue)| {
        let state = &data[format!("i{i}")]["state"];
        let text = |k: &str| state[k].as_str().map(String::from);
        Some((issue.url.clone(), LinkState::Issue { kind: text("type")?, name: text("name")?, color: text("color")? }))
    }).collect()
}

/// Linear's team keys, which tell an issue key in a task's name or branch from other
/// `<letters>-<digits>` such as a merge request's, and the workspace's URL key, which issue links
/// start with; none without the API key or when Linear fails.
pub fn teams() -> Option<(Vec<String>, Option<String>)> {
    teams_reply(&linear("query { teams(first: 250) { nodes { key } } organization { urlKey } }")?["data"])
}

fn teams_reply(data: &Value) -> Option<(Vec<String>, Option<String>)> {
    let keys: Vec<String> = data["teams"]["nodes"].as_array()?.iter()
        .filter_map(|t| t["key"].as_str().map(String::from)).collect();
    let url_key = data["organization"]["urlKey"].as_str().map(String::from);
    (!keys.is_empty()).then_some((keys, url_key))
}

/// Posts a GraphQL query to Linear. The key goes to curl on stdin, out of the process list.
fn linear(query: &str) -> Option<Value> {
    let key = std::fs::read_to_string(crate::store::config_dir().join("linear-api-key")).ok()?;
    let body = serde_json::json!({ "query": query }).to_string();
    let config = format!(
        "header = \"Authorization: {}\"\nheader = \"Content-Type: application/json\"\ndata = {}\n",
        key.trim(),
        serde_json::to_string(&body).unwrap(),
    );
    let mut child = Command::new("curl")
        .args(["-sS", "--max-time", "20", "-K", "-", "https://api.linear.app/graphql"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    child.stdin.take()?.write_all(config.as_bytes()).ok()?;
    serde_json::from_slice(&child.wait_with_output().ok()?.stdout).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_merge_request_and_issue_states() {
        let urls = vec![
            "https://gitlab.com/basaltians/core/clogics/-/merge_requests/3447".to_string(),
            "https://gitlab.com/basaltians/core/clogics/-/merge_requests/3447/diffs".to_string(),
            "https://linear.app/basalte/issue/COR-1191/title".to_string(),
            "https://example.com/doc".to_string(),
        ];
        let (mrs, issues) = parse(&urls);
        assert_eq!(mrs.len(), 2);
        assert_eq!((mrs[0].host.as_str(), mrs[0].project.as_str(), mrs[0].iid.as_str()), ("gitlab.com", "basaltians/core/clogics", "3447"));
        assert_eq!(issues[0].key, "COR-1191");

        let mr_refs: Vec<&Mr> = mrs.iter().collect();
        assert!(gitlab_query(&mr_refs).contains(r#"fullPaths: ["basaltians/core/clogics"]"#));
        let data = serde_json::json!({"projects": {"nodes": [{"fullPath": "Basaltians/core/clogics",
            "mergeRequests": {"nodes": [{"iid": "3447", "state": "opened", "draft": false, "conflicts": false,
                "headPipeline": {"status": "FAILED"}}]}}]}});
        let states = gitlab_states(&mr_refs, &data);
        assert_eq!(states[&urls[0]], LinkState::Mr { state: ReviewState::Open, blocked: true });
        assert_eq!(states[&urls[0]], states[&urls[1]]);

        assert!(linear_query(&issues).contains(r#"i0: issue(id: "COR-1191")"#));
        let data = serde_json::json!({"i0": {"state": {"name": "In Progress", "type": "started", "color": "#f2c94c"}}});
        assert_eq!(linear_states(&issues, &data)[&urls[2]],
            LinkState::Issue { kind: "started".into(), name: "In Progress".into(), color: "#f2c94c".into() });

        let data = serde_json::json!({"teams": {"nodes": [{"key": "COR"}]}, "organization": {"urlKey": "basalte"}});
        assert_eq!(teams_reply(&data), Some((vec!["COR".to_string()], Some("basalte".to_string()))));
    }
}
