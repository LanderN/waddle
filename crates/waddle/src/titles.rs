//! Names a chat once its first turn has ended: uses an agent-provided title (such as Antigravity's
//! `session_info_update` or Codex's `thread/name/updated`) when the transcript carries one, else
//! asks `claude -p`, `agy -p`, or `codex exec` (see `planner::ask_with_fallback`) from the first
//! exchange. A chat in claude's own CLI is titled from claude's transcript of it. A title the
//! owner gives a conversation in claude (`/rename`) or in Waddle lives in claude's transcript as a
//! `custom-title` entry (see `claude_rename`).

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use serde_json::{Value, json};

use crate::agent::Agent;

const CLAUDE_MODEL: &str = "claude-haiku-5-5";
const AGY_MODEL: &str = "gemini-4-hydrogen";
const SYSTEM: &str = "You title a chat with a coding agent from its first exchange. Answer only through the JSON schema.";
/// Characters of the message and of the reply the prompt quotes.
const CAP: usize = 2000;

/// A title for the chat whose transcript (the JSONL its bridge writes) is `transcript`; none
/// before its first turn has a result.
pub fn generate(agent: Agent, transcript: &[u8], in_task: bool) -> Result<String, String> {
    if let Some(title) = agent_title(transcript) {
        return Ok(title);
    }
    let (message, reply) = first_exchange(transcript).ok_or("the first turn has not ended")?;
    ask(agent, &message, &reply, in_task)
}

/// A title for a chat running in claude's own CLI, from claude's transcript of it (see
/// `bridge::claude_transcript`), once its first turn has ended.
pub fn generate_from_claude(transcript: &[u8], in_task: bool) -> Result<String, String> {
    let (message, reply) = claude_first_exchange(transcript).ok_or("the first turn has no reply")?;
    ask(Agent::Claude, &message, &reply, in_task)
}

fn ask(agent: Agent, message: &str, reply: &str, in_task: bool) -> Result<String, String> {
    let task = if in_task { " The chat belongs to a task named after its repo or ticket: leave that name out." } else { "" };
    let prompt = format!("First message:\n{message}\n\nThe agent's reply:\n{reply}\n\nGive the chat a short title, 3 to 7 \
        words in sentence case without a trailing period or quotes, naming what it is about.{task}");
    let schema = json!({
        "type": "object", "additionalProperties": false, "required": ["title"],
        "properties": {"title": {"type": "string", "description": "3 to 7 words, sentence case"}},
    });
    let answer = crate::planner::ask_with_fallback(agent, CLAUDE_MODEL, AGY_MODEL, SYSTEM, &prompt, &schema)?;
    let title = answer["title"].as_str().unwrap_or_default().trim().trim_matches(['"', '\'']).trim_end_matches('.').trim();
    if title.is_empty() { return Err(format!("the answer has no title: {answer}")) }
    Ok(title.to_string())
}

/// The latest title the agent itself emitted into the transcript (`waddle/title`).
fn agent_title(transcript: &[u8]) -> Option<String> {
    transcript.split(|&b| b == b'\n').rev()
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .find(|v| v["type"] == "waddle" && v["event"] == "title")
        .and_then(|v| v["title"].as_str().map(str::trim).filter(|t| !t.is_empty()).map(String::from))
}

/// The end of a claude transcript `claude_rename` reads: claude keeps appending a conversation's
/// custom title again as the transcript grows, so it stays in the end its own session list reads.
const CLAUDE_TAIL: u64 = 64 * 1024;

/// The title last given the conversation in claude's transcript at `path`: its last
/// `custom-title` entry in the file's last `CLAUDE_TAIL` bytes.
pub fn claude_rename(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(CLAUDE_TAIL))).ok()?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail).ok()?;
    custom_title(&tail)
}

fn custom_title(log: &[u8]) -> Option<String> {
    log.split(|&b| b == b'\n').rev()
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .find(|v| v["type"] == "custom-title")
        .and_then(|v| v["customTitle"].as_str().map(str::trim).filter(|t| !t.is_empty()).map(String::from))
}

/// Gives the conversation in claude's transcript at `path` the title `title` as the Agent SDK's
/// `renameSession` does: a `custom-title` entry at its end, which a claude running it reads.
pub fn write_claude_title(path: &Path, title: &str) -> std::io::Result<()> {
    let id = path.file_stem().unwrap_or_default().to_string_lossy();
    let line = json!({"type": "custom-title", "customTitle": title, "sessionId": id});
    std::fs::OpenOptions::new().append(true).open(path)?.write_all(format!("{line}\n").as_bytes())
}

/// The first message's text and the first turn's result, each trimmed and cut to `CAP`
/// characters; none until that result is in the transcript.
fn first_exchange(transcript: &[u8]) -> Option<(String, String)> {
    let mut message = None;
    for line in transcript.split(|&b| b == b'\n') {
        let Ok(v) = serde_json::from_slice::<Value>(line) else { continue };
        match v["type"].as_str() {
            Some("user") if message.is_none() && v["parent_tool_use_id"].is_null() => message = text_of(&v["message"]["content"]),
            Some("result") => return Some((message?, cap(v["result"].as_str()?)?)),
            _ => {}
        }
    }
    None
}

/// The first message the owner typed that claude answered with text, and claude's last text reply
/// before the next message, from claude's transcript: it marks no turn's end, so the caller asks
/// only after one. A message whose turn was interrupted before any text gives way to the next. Skips
/// subagents' lines, claude's own notes (`isMeta`) and slash commands and their output, which
/// start with a tag.
fn claude_first_exchange(transcript: &[u8]) -> Option<(String, String)> {
    let (mut message, mut reply) = (None, None);
    for line in transcript.split(|&b| b == b'\n') {
        let Ok(v) = serde_json::from_slice::<Value>(line) else { continue };
        if v["isSidechain"] == true || v["isMeta"] == true { continue }
        let text = || text_of(&v["message"]["content"]);
        match v["type"].as_str() {
            Some("user") => match text().filter(|t| !t.starts_with('<')) {
                Some(_) if reply.is_some() => break,
                Some(t) => message = Some(t),
                None => {}
            },
            Some("assistant") if message.is_some() => reply = text().or(reply),
            _ => {}
        }
    }
    Some((message?, reply?))
}

/// A message's text: the content itself, or its text blocks joined; none without text.
fn text_of(content: &Value) -> Option<String> {
    let text = match content {
        Value::String(s) => s.clone(),
        blocks => blocks.as_array()?.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n"),
    };
    cap(&text)
}

fn cap(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.chars().take(CAP).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_exchange_is_the_first_message_and_result() {
        let long = "x".repeat(3000);
        let lines = [
            json!({"type": "user", "parent_tool_use_id": null, "message": {"content": [{"type": "text", "text": "  Fix the build "}]}}),
            json!({"type": "user", "parent_tool_use_id": "agent1", "message": {"content": "A subagent's prompt"}}),
            json!({"type": "assistant", "parent_tool_use_id": null, "message": {"content": [{"type": "text", "text": "Done."}]}}),
        ];
        let mut transcript: String = lines.iter().map(|l| format!("{l}\n")).collect();
        assert_eq!(first_exchange(transcript.as_bytes()), None);
        transcript += &format!("{}\n", json!({"type": "result", "result": long}));
        let (message, reply) = first_exchange(transcript.as_bytes()).unwrap();
        assert_eq!(message, "Fix the build");
        assert_eq!(reply.len(), CAP);
    }

    #[test]
    fn claude_first_exchange_is_the_first_answered_message_and_last_reply_before_the_next() {
        let lines = [
            json!({"type": "user", "message": {"content": "Continue"}}),
            json!({"type": "assistant", "message": {"content": [{"type": "thinking", "thinking": "Hm."}, {"type": "tool_use", "id": "t0"}]}}),
            json!({"type": "user", "message": {"content": [{"type": "text", "text": "[Request interrupted by user]"}]}}),
            json!({"type": "user", "isMeta": true, "message": {"content": "Caveat: local commands"}}),
            json!({"type": "user", "message": {"content": "<command-name>/clear</command-name>"}}),
            json!({"type": "user", "message": {"content": "Fix the build"}}),
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "Looking."}, {"type": "tool_use", "id": "t1"}]}}),
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]}}),
            json!({"type": "assistant", "isSidechain": true, "message": {"content": [{"type": "text", "text": "Subagent."}]}}),
            json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "t2"}]}}),
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "Fixed."}]}}),
            json!({"type": "user", "message": {"content": "Thanks"}}),
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "Welcome."}]}}),
        ];
        let transcript: String = lines.iter().map(|l| format!("{l}\n")).collect();
        assert_eq!(claude_first_exchange(lines[..6].iter().map(|l| format!("{l}\n")).collect::<String>().as_bytes()), None);
        assert_eq!(claude_first_exchange(transcript.as_bytes()), Some(("Fix the build".into(), "Fixed.".into())));
    }

    #[test]
    fn prefers_agent_reported_title_from_transcript() {
        let transcript = format!("{}\n", json!({"type": "waddle", "event": "title", "title": "Fix login timeout"}));
        assert_eq!(generate(Agent::Antigravity, transcript.as_bytes(), true).unwrap(), "Fix login timeout");
    }

    #[test]
    fn claude_rename_is_the_last_custom_title_near_the_end_and_reads_back_a_written_one() {
        let dir = std::env::temp_dir().join(format!("waddle-claude-rename-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s1.jsonl");
        let line = |v: Value| format!("{v}\n");
        let filler = line(json!({"type": "assistant", "message": {"content": "x".repeat(CLAUDE_TAIL as usize)}}));
        std::fs::write(&path, line(json!({"type": "custom-title", "customTitle": "Gone", "sessionId": "s1"})) + &filler).unwrap();
        assert_eq!(claude_rename(&path), None);
        let renamed = line(json!({"type": "custom-title", "customTitle": " From rename ", "sessionId": "s1"}));
        std::fs::write(&path, filler + &renamed + &line(json!({"type": "user", "message": {"content": "Hi"}}))).unwrap();
        assert_eq!(claude_rename(&path).as_deref(), Some("From rename"));
        write_claude_title(&path, "Mine").unwrap();
        assert_eq!(claude_rename(&path).as_deref(), Some("Mine"));
        let last = std::fs::read_to_string(&path).unwrap().lines().last().map(String::from).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&last).unwrap()["sessionId"], "s1");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
