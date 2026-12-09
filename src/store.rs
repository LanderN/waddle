//! Paddock's own state on disk, under `$XDG_STATE_HOME/paddock/` (`~/.local/state/paddock/`):
//! - `sessions.json`: every chat Paddock started (`Session`).
//! - `sessions/<id>.jsonl`: a session's transcript, written by its bridge.
//! - `sessions/<id>.first`: the first message, read once by a starting bridge.
//! - `sessions/<id>.<uuid>.in`: a message too large for `hc send`, read once by the bridge.
//!
//! Bots live under `~/.config/paddock/bots/<name>/` (see `bots`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Session {
    /// Paddock's id; also claude's session id when it started.
    pub id: String,
    pub title: String,
    /// The repo's directory name under ~/dev, or the bot's name.
    pub project: String,
    pub cwd: PathBuf,
    /// The bot this session runs, if any.
    #[serde(default)]
    pub bot: Option<String>,
    /// The worktree branch Paddock created for it, if any.
    #[serde(default)]
    pub branch: Option<String>,
    pub created_ms: u64,
    /// The terminal address and turn the owner last looked at; a later finished turn is unread.
    #[serde(default)]
    pub seen: Option<(String, u64)>,
    /// Archived sessions leave the inbox.
    #[serde(default)]
    pub archived: bool,
}

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into()))
}

pub fn state_dir() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".local/state"));
    let dir = base.join("paddock/sessions");
    std::fs::create_dir_all(&dir).ok();
    dir.parent().unwrap().to_path_buf()
}

pub fn transcript_path(id: &str) -> PathBuf {
    state_dir().join("sessions").join(format!("{id}.jsonl"))
}

pub fn first_message_path(id: &str) -> PathBuf {
    state_dir().join("sessions").join(format!("{id}.first"))
}

/// A new file for one message too large to paste through hc; the bridge reads and removes it.
pub fn spool_path(id: &str) -> PathBuf {
    state_dir().join("sessions").join(format!("{id}.{}.in", crate::bridge::new_uuid()))
}

fn sessions_path() -> PathBuf {
    state_dir().join("sessions.json")
}

pub fn load() -> Vec<Session> {
    std::fs::read_to_string(sessions_path()).ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save(sessions: &[Session]) {
    let path = sessions_path();
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::to_string_pretty(sessions).unwrap()).is_ok() {
        std::fs::rename(tmp, path).ok();
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
}

/// `~` for the home folder, for display.
pub fn tilde(path: &Path) -> String {
    let home = home();
    match path.strip_prefix(&home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}
