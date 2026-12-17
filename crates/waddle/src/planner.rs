//! Names a new task from the person's description: a one-shot `claude -p`, `agy -p`, or
//! `codex exec` answers with a slug in JSON that matches a schema, falling back to other CLIs when
//! the first fails.

use std::process::Command;

use serde_json::{Value, json};

use crate::agent::Agent;
use crate::projects;

const CLAUDE_MODEL: &str = "claude-sonnet-5-5";
const AGY_MODEL: &str = "gemini-4-hydrogen";
const SYSTEM: &str = "You name a coding task from its description. Answer only through the JSON schema.";

/// Asks `agent` (falling back to the other CLI) for the task's slug, then checks it against the
/// task folders `taken` (see `check`).
pub fn plan(agent: Agent, text: &str, projects: &[String], taken: impl Fn(&str) -> bool) -> Result<String, String> {
    let prompt = build_prompt(text, projects);
    let schema = json!({
        "type": "object", "additionalProperties": false, "required": ["slug"],
        "properties": {"slug": {"type": "string", "description": "kebab-case, a few words, ticket key first"}},
    });
    check(&ask_with_fallback(agent, CLAUDE_MODEL, AGY_MODEL, SYSTEM, &prompt, &schema)?, taken)
}

fn build_prompt(text: &str, projects: &[String]) -> String {
    let names: Vec<String> = projects
        .iter()
        .filter_map(|p| std::path::Path::new(p.trim().trim_end_matches('/')).file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .collect();
    let prefix = if names.is_empty() {
        String::new()
    } else {
        format!("Context projects: {}\n", names.join(", "))
    };
    format!(
        "{prefix}Task description:\n{text}\n\nGive a short kebab-case slug for the task's folder and \
        branch. When the description names a ticket key such as COR-1545, the slug starts with it."
    )
}

/// Runs a one-shot structured JSON prompt using `agent`, falling back to other CLIs on failure.
pub fn ask_with_fallback(agent: Agent, claude_model: &str, agy_model: &str, system: &str, prompt: &str, schema: &Value) -> Result<Value, String> {
    let run = |a: Agent| match a {
        Agent::Claude => ask_claude(claude_model, system, prompt, schema),
        Agent::Antigravity => ask_agy(agy_model, system, prompt, schema),
        Agent::Codex => ask_codex(system, prompt, schema),
    };
    let order = fallback_order(agent, &crate::agent::installed());
    let mut iter = order.into_iter();
    let first_agent = iter.next().unwrap_or(agent);
    let first = match run(first_agent) {
        Ok(v) => return Ok(v),
        Err(e) => e,
    };
    for fallback in iter {
        if let Ok(v) = run(fallback) {
            return Ok(v);
        }
    }
    Err(first)
}

fn fallback_order(preferred: Agent, installed: &[Agent]) -> Vec<Agent> {
    let pool: &[Agent] = if installed.is_empty() { &Agent::ALL } else { installed };
    let mut order = Vec::with_capacity(pool.len());
    if pool.contains(&preferred) {
        order.push(preferred);
    }
    for &a in pool {
        if !order.contains(&a) {
            order.push(a);
        }
    }
    order
}

/// A one-shot `claude -p` with `model`: its answer to `prompt`, a JSON value matching `schema`.
fn ask_claude(model: &str, system: &str, prompt: &str, schema: &Value) -> Result<Value, String> {
    // No tools, MCP servers or settings: the prompt is all it needs, and it stays a cent or so.
    let mut cmd = Command::new("claude");
    crate::claude_env::apply(&mut cmd, &std::env::temp_dir());
    let out = cmd
        .args(["-p", "--model", model, "--output-format", "json", "--no-session-persistence", "--tools", "",
            "--strict-mcp-config", "--setting-sources", "", "--system-prompt", system, "--json-schema"])
        .arg(schema.to_string()).arg(prompt)
        .current_dir(std::env::temp_dir())
        .output().map_err(|e| format!("claude: {e}"))?;
    let reply: Value = serde_json::from_slice(&out.stdout)
        .map_err(|_| format!("claude: {}", String::from_utf8_lossy(&out.stderr).trim()))?;
    if reply["is_error"] != false { return Err(format!("claude: {}", reply["result"].as_str().unwrap_or("no answer"))) }
    Ok(reply["structured_output"].clone())
}

/// A one-shot `agy -p` with `model`: its answer to `prompt`, a JSON value matching `schema`.
fn ask_agy(model: &str, system: &str, prompt: &str, schema: &Value) -> Result<Value, String> {
    let full = format!("{system}\n\n{prompt}");
    let out = Command::new("agy")
        .args(agy_args(model, &full, &schema.to_string()))
        .current_dir(std::env::temp_dir())
        .output().map_err(|e| format!("agy: {e}"))?;
    parse_agy_reply(&out.stdout, &out.stderr)
}

fn agy_args(model: &str, prompt: &str, schema: &str) -> Vec<String> {
    // `agy` takes the prompt as `-p`'s flag value; attaching `=` prevents other flags from being consumed.
    vec![
        "--model".into(), model.into(),
        "--effort".into(), "low".into(),
        "--output-format".into(), "json".into(),
        "--disable-slash-commands".into(),
        "--json-schema".into(), schema.into(),
        format!("-p={prompt}"),
    ]
}

fn parse_agy_reply(stdout: &[u8], stderr: &[u8]) -> Result<Value, String> {
    let reply: Value = serde_json::from_slice(stdout)
        .map_err(|_| format!("agy: {}", String::from_utf8_lossy(stderr).trim()))?;
    if reply["status"] != "SUCCESS" {
        let why = reply["error"].as_str().or(reply["status"].as_str()).unwrap_or("no answer");
        return Err(format!("agy: {why}"));
    }
    if !reply["structured_output"].is_null() {
        return Ok(reply["structured_output"].clone());
    }
    reply["response"].as_str()
        .and_then(|s| serde_json::from_str(s).ok())
        .ok_or_else(|| "agy: missing structured output".into())
}

/// A one-shot `codex exec`: its answer to `prompt`, a JSON value matching `schema`.
fn ask_codex(system: &str, prompt: &str, schema: &Value) -> Result<Value, String> {
    let dir = std::env::temp_dir().join(format!("waddle-codex-{}", crate::bridge::new_uuid()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("codex: {e}"))?;
    let schema_path = dir.join("schema.json");
    let out_path = dir.join("out.json");
    let result = (|| {
        std::fs::write(&schema_path, schema.to_string()).map_err(|e| format!("codex: {e}"))?;
        let full = format!("{system}\n\n{prompt}");
        let out = Command::new("codex")
            .args([
                "exec",
                "--ephemeral",
                "--skip-git-repo-check",
                "--sandbox",
                "read-only",
                "-c",
                "model_reasoning_effort=\"low\"",
                "--output-schema",
            ])
            .arg(&schema_path)
            .arg("-o")
            .arg(&out_path)
            .arg(&full)
            .current_dir(&dir)
            .output()
            .map_err(|e| format!("codex: {e}"))?;
        let text = std::fs::read_to_string(&out_path).ok();
        parse_codex_reply(out.status.success(), text.as_deref(), &out.stderr)
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

fn parse_codex_reply(success: bool, output_file: Option<&str>, stderr: &[u8]) -> Result<Value, String> {
    if !success {
        let err = String::from_utf8_lossy(stderr).trim().to_string();
        return Err(format!("codex: {}", if err.is_empty() { "failed".into() } else { err }));
    }
    let text = output_file.map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| "codex: missing output".to_string())?;
    serde_json::from_str(text).map_err(|_| format!("codex: invalid JSON output: {text}"))
}

/// The answer's `key` string, trimmed. Claude sometimes leaks its tool-call markup into the value
/// (`"\n<parameter name=\"slug\">TRI-314-…"`); that is cut off.
pub fn answer_text<'a>(answer: &'a Value, key: &str) -> &'a str {
    let text = answer[key].as_str().unwrap_or_default();
    let text = text.split_once("<parameter name=").and_then(|(_, rest)| rest.split_once('>')).map_or(text, |(_, value)| value);
    text.split("</parameter>").next().unwrap_or_default().trim()
}

/// Turns the answer into a slug: cleaned and, while `taken`, with `-2`, `-3`, ….
fn check(answer: &Value, taken: impl Fn(&str) -> bool) -> Result<String, String> {
    let base = projects::slug(answer_text(answer, "slug"));
    if base.is_empty() { return Err(format!("the answer has no name: {answer}")) }
    let mut slug = base.clone();
    let mut n = 1;
    while taken(&slug) {
        n += 1;
        slug = format!("{base}-{n}");
    }
    Ok(slug)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_gives_a_clean_free_slug() {
        let taken = |slug: &str| slug == "cor-1545-camera-dhcp" || slug == "cor-1545-camera-dhcp-2";
        assert_eq!(check(&json!({"slug": "COR-1545 Camera DHCP!"}), taken).unwrap(), "cor-1545-camera-dhcp-3");
        assert!(check(&json!({"slug": "!!"}), |_| false).is_err());
        let leaked = json!({"slug": "\n<parameter name=\"slug\">TRI-314-shadow-mismatch</parameter>"});
        assert_eq!(check(&leaked, |_| false).unwrap(), "tri-314-shadow-mismatch");
        let with_projects = build_prompt("add selector", &["/home/agent/dev/waddle".into(), "/workspaces/miel/".into()]);
        assert!(with_projects.starts_with("Context projects: waddle, miel\nTask description:\n"));
        assert!(build_prompt("add selector", &[]).starts_with("Task description:\n"));
    }

    #[test]
    fn parses_agy_json_schema_reply() {
        let ok = br#"{"status":"SUCCESS","structured_output":{"slug":"cor-42-fix-timeout"}}"#;
        assert_eq!(parse_agy_reply(ok, b"").unwrap(), json!({"slug": "cor-42-fix-timeout"}));
        let err = br#"{"status":"ERROR","error":"bad model"}"#;
        assert!(parse_agy_reply(err, b"").unwrap_err().contains("bad model"));
    }

    #[test]
    fn agy_attaches_prompt_to_print_flag() {
        let args = agy_args("gemini-4-hydrogen", "name this task", "{}");
        assert!(args.contains(&"-p=name this task".to_string()));
        assert!(!args.contains(&"-p".to_string()));
        assert!(args.windows(2).any(|w| w == ["--model", "gemini-4-hydrogen"]));
    }

    #[test]
    fn parses_codex_structured_reply() {
        assert_eq!(parse_codex_reply(true, Some(r#"{"slug":"waddle-codex"}"#), b"").unwrap(), json!({"slug": "waddle-codex"}));
        assert!(parse_codex_reply(false, None, b"auth expired").unwrap_err().contains("auth expired"));
        assert!(parse_codex_reply(true, None, b"").is_err());
    }

    #[test]
    fn fallback_order_prefers_installed_agents() {
        assert_eq!(
            fallback_order(Agent::Codex, &[Agent::Antigravity, Agent::Codex]),
            vec![Agent::Codex, Agent::Antigravity]
        );
        assert_eq!(
            fallback_order(Agent::Claude, &[Agent::Antigravity, Agent::Codex]),
            vec![Agent::Antigravity, Agent::Codex]
        );
        assert_eq!(
            fallback_order(Agent::Codex, &[]),
            vec![Agent::Codex, Agent::Claude, Agent::Antigravity]
        );
    }
}
