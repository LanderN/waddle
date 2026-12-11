//! Names a new task from the person's description: a one-shot `claude -p` answers with a slug in
//! JSON that matches a schema.

use std::process::Command;

use serde_json::{Value, json};

use crate::projects;

const MODEL: &str = "claude-sonnet-5-5";
const SYSTEM: &str = "You name a coding task from its description. Answer only through the JSON schema.";

/// Asks claude for the task's slug, then checks it against the task folders `taken` (see `check`).
pub fn plan(text: &str, taken: impl Fn(&str) -> bool) -> Result<String, String> {
    let prompt = format!("Task description:\n{text}\n\nGive a short kebab-case slug for the task's folder and \
        branch. When the description names a ticket key such as COR-1545, the slug starts with it.");
    let schema = json!({
        "type": "object", "additionalProperties": false, "required": ["slug"],
        "properties": {"slug": {"type": "string", "description": "kebab-case, a few words, ticket key first"}},
    });
    check(&ask(MODEL, SYSTEM, &prompt, &schema)?, taken)
}

/// A one-shot `claude -p` with `model`: its answer to `prompt`, a JSON value matching `schema`.
pub fn ask(model: &str, system: &str, prompt: &str, schema: &Value) -> Result<Value, String> {
    // No tools, MCP servers or settings: the prompt is all it needs, and it stays a cent or so.
    let out = Command::new("claude")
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

/// Turns claude's answer into a slug: cleaned and, while `taken`, with `-2`, `-3`, ….
fn check(answer: &Value, taken: impl Fn(&str) -> bool) -> Result<String, String> {
    let base = projects::slug(answer["slug"].as_str().unwrap_or_default());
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
    }
}
