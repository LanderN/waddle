//! Plans a new task from the person's description: a one-shot `claude -p` picks the repos it
//! changes, the branch type and a slug, answering in JSON that matches a schema. Each candidate
//! repo comes with one line on what it is: its row in `~/.config/agents/repo-map.md` (a table
//! whose first column is the repo's path and last column what it is), else its README's first
//! lines.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

use crate::projects;

const MODEL: &str = "claude-sonnet-5-5";
const SYSTEM: &str = "You set up a coding task. From its description you pick the repos it changes, \
    the branch type and a short name. Answer only through the JSON schema.";

pub struct Plan {
    pub slug: String,
    pub kind: &'static str,
    pub repos: Vec<PathBuf>,
}

/// Asks claude for the task's plan, then checks it (see `check`).
pub fn plan(text: &str) -> Result<Plan, String> {
    let repos = projects::list();
    let map = std::fs::read_to_string(crate::store::home().join(".config/agents/repo-map.md")).unwrap_or_default();
    let listed: Vec<String> = repos.iter().map(|r| format!("- {}: {}", projects::name(r), describe(r, &map))).collect();
    let prompt = format!("Task description:\n{text}\n\nRepos (name: what it is):\n{}\n\nPick the repos the task \
        changes (none when it changes none of these), its branch type, and a short kebab-case slug for its \
        folder and branch. When the description names a ticket key such as COR-1545, the slug starts with it.",
        listed.join("\n"));
    let names: Vec<String> = repos.iter().map(|r| projects::name(r)).collect();
    let items = if names.is_empty() { json!({"type": "string", "maxItems": 0}) } else { json!({"type": "string", "enum": names}) };
    let schema = json!({
        "type": "object", "additionalProperties": false, "required": ["slug", "type", "repos"],
        "properties": {
            "slug": {"type": "string", "description": "kebab-case, a few words, ticket key first"},
            "type": {"type": "string", "enum": projects::KINDS},
            "repos": {"type": "array", "items": items},
        },
    });
    // No tools, MCP servers or settings: the prompt is all it needs, and it stays a cent or so.
    let out = Command::new("claude")
        .args(["-p", "--model", MODEL, "--output-format", "json", "--no-session-persistence", "--tools", "",
            "--strict-mcp-config", "--setting-sources", "", "--system-prompt", SYSTEM, "--json-schema"])
        .arg(schema.to_string()).arg(prompt)
        .current_dir(std::env::temp_dir())
        .output().map_err(|e| format!("claude: {e}"))?;
    let reply: Value = serde_json::from_slice(&out.stdout)
        .map_err(|_| format!("claude: {}", String::from_utf8_lossy(&out.stderr).trim()))?;
    if reply["is_error"] != false { return Err(format!("claude: {}", reply["result"].as_str().unwrap_or("no answer"))) }
    check(&reply["structured_output"], &repos, projects::taken)
}

/// Turns claude's answer into a plan: the repos must be among `repos`, the type one of
/// `projects::KINDS`, and the slug is cleaned and, while `taken`, gets `-2`, `-3`, ….
fn check(answer: &Value, repos: &[PathBuf], taken: impl Fn(&str, &str, &[PathBuf]) -> bool) -> Result<Plan, String> {
    let kind = answer["type"].as_str().and_then(|t| projects::KINDS.iter().find(|k| **k == t))
        .ok_or_else(|| format!("the plan has no branch type: {answer}"))?;
    let mut picked = vec![];
    for name in answer["repos"].as_array().into_iter().flatten() {
        let name = name.as_str().unwrap_or_default();
        picked.push(repos.iter().find(|r| projects::name(r) == name).cloned()
            .ok_or_else(|| format!("the plan names {name}, which is no repo here"))?);
    }
    let base = projects::slug(answer["slug"].as_str().unwrap_or_default());
    if base.is_empty() { return Err(format!("the plan has no name: {answer}")) }
    let mut slug = base.clone();
    let mut n = 1;
    while taken(&slug, kind, &picked) {
        n += 1;
        slug = format!("{base}-{n}");
    }
    Ok(Plan { slug, kind, repos: picked })
}

/// What a repo is: its repo map row, else the first lines of its README.
fn describe(repo: &Path, map: &str) -> String {
    let home = crate::store::home();
    let row = map.lines().find_map(|line| {
        let cells: Vec<&str> = line.split('|').map(str::trim).collect();
        let path = cells.get(1)?.trim_matches('`');
        let path = path.strip_prefix("~/").map(|p| home.join(p)).unwrap_or_else(|| PathBuf::from(path));
        (cells.len() > 3 && path == repo).then(|| cells[cells.len() - 2].to_string())
    });
    if let Some(row) = row.filter(|r| !r.is_empty() && r != "—") { return row }
    let readme = ["README.md", "README", "readme.md"].iter().find_map(|f| std::fs::read_to_string(repo.join(f)).ok());
    let lines: Vec<&str> = readme.as_deref().unwrap_or_default().lines()
        .map(|l| l.trim_start_matches('#').trim()).filter(|l| !l.is_empty()).take(3).collect();
    let text = lines.join(" ");
    if text.is_empty() { "no description".into() } else { text.chars().take(300).collect() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plan_names_known_repos_and_a_free_slug() {
        let repos = vec![PathBuf::from("/r/alpha"), PathBuf::from("/r/beta")];
        let answer = json!({"slug": "COR-1545 Camera DHCP!", "type": "fix", "repos": ["beta"]});
        let taken = |slug: &str, _: &str, _: &[PathBuf]| slug == "cor-1545-camera-dhcp" || slug == "cor-1545-camera-dhcp-2";
        let plan = check(&answer, &repos, taken).unwrap();
        assert_eq!((plan.slug.as_str(), plan.kind, plan.repos), ("cor-1545-camera-dhcp-3", "fix", vec![PathBuf::from("/r/beta")]));
        let none = check(&json!({"slug": "notes", "type": "chore", "repos": []}), &repos, |_, _, _| false).unwrap();
        assert!(none.repos.is_empty());
        assert!(check(&json!({"slug": "x", "type": "fix", "repos": ["gamma"]}), &repos, |_, _, _| false).is_err());
        assert!(check(&json!({"slug": "x", "type": "hotfix", "repos": []}), &repos, |_, _, _| false).is_err());
        assert!(check(&json!({"slug": "!!", "type": "fix", "repos": []}), &repos, |_, _, _| false).is_err());
    }

    #[test]
    fn a_repo_is_described_by_its_map_row_else_its_readme() {
        let dir = std::env::temp_dir().join(format!("paddock-planner-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("README.md"), "# Alpha\n\nThe Core's logic engine.\n").unwrap();
        let map = format!("| Path | Remote | What it is |\n|---|---|---|\n| `{}` | `core/alpha` | Lua scenes. |\n", dir.display());
        assert_eq!(describe(&dir, &map), "Lua scenes.");
        assert_eq!(describe(&dir, ""), "Alpha The Core's logic engine.");
        std::fs::remove_dir_all(&dir).ok();
    }
}
