//! Paddock's own state on disk, under `$XDG_STATE_HOME/paddock/` (`~/.local/state/paddock/`):
//! - `sessions.json`: every chat Paddock started (`Session`).
//! - `sessions/<id>.jsonl`: a session's transcript, written by its bridge.
//! - `sessions/<id>.first`: the first message, read once by a starting bridge.
//! - `sessions/<id>.<uuid>.in`: a message too large for `hc send`, read once by the bridge.
//!
//! Bots live under `$XDG_CONFIG_HOME/paddock/bots/<name>/` (`~/.config/paddock/bots/`, see `bots`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Session {
    /// Paddock's id; also claude's session id when it started.
    pub id: String,
    /// The first message's first line; empty until one is sent. Once the first turn ends, claude's
    /// title for the chat (see `titles`).
    pub title: String,
    /// Whether claude was asked for its title, which it is once.
    #[serde(default)]
    pub titled: bool,
    /// Where its claude runs; `<machine>:<path>` on another machine (see `machine`).
    pub cwd: PathBuf,
    /// The task folder (`~/.paddock/tasks/<task-slug>/`) it belongs to; the task's key. A session
    /// started before tasks existed has none and belongs to its own folder (see `folder`).
    #[serde(default)]
    pub task: Option<PathBuf>,
    /// The bot this session runs, if any.
    #[serde(default)]
    pub bot: Option<String>,
    /// Which coding agent runs this session (Claude Code by default).
    #[serde(default)]
    pub agent: crate::agent::Agent,
    pub created_ms: u64,
    /// The terminal address and turn the owner last looked at; a later finished turn is unread.
    #[serde(default)]
    pub seen: Option<(String, u64)>,
    /// The model, effort and permission mode the owner picked in the composer; none is claude's
    /// default. A running claude gets them as control requests, a starting one as flags.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    /// Archived sessions leave the sidebar.
    #[serde(default)]
    pub archived: bool,
}

impl Session {
    /// The folder the sidebar lists it under and whose tab shows it.
    pub fn folder(&self) -> &Path {
        self.task.as_deref().unwrap_or(&self.cwd)
    }

    /// The machine it runs on; none for this one.
    pub fn machine(&self) -> Option<&str> {
        crate::machine::split(&self.cwd).0
    }
}

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into()))
}

/// `$XDG_CONFIG_HOME/paddock/` (`~/.config/paddock/`): bots, themes and settings.
pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".config")).join("paddock")
}

/// `settings.json` in the config dir: the theme, `ui_scale` and the window's place.
pub fn settings() -> serde_json::Value {
    std::fs::read_to_string(config_dir().join("settings.json")).ok().and_then(|s| serde_json::from_str(&s).ok())
        .filter(serde_json::Value::is_object).unwrap_or_else(|| serde_json::json!({}))
}

/// Sets one key of `settings.json`, keeping the rest.
pub fn save_setting(key: &str, value: serde_json::Value) -> Result<(), String> {
    let mut s = settings();
    s[key] = value;
    std::fs::create_dir_all(config_dir()).map_err(|e| e.to_string())?;
    std::fs::write(config_dir().join("settings.json"), serde_json::to_string_pretty(&s).unwrap()).map_err(|e| e.to_string())
}

pub fn state_dir() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".local/state"));
    let dir = base.join("paddock/sessions");
    std::fs::create_dir_all(&dir).ok();
    dir.parent().unwrap().to_path_buf()
}

/// A session's file `<id>.<kind>` under `sessions/` in `state`, the state folder of the machine it
/// runs on: `state_dir()` here.
pub fn session_file(state: &Path, id: &str, kind: &str) -> PathBuf {
    state.join("sessions").join(format!("{id}.{kind}"))
}

pub fn transcript_path(id: &str) -> PathBuf {
    session_file(&state_dir(), id, "jsonl")
}

/// How long ago a file changed: `now`, `5m`, `3h`, `2d`.
pub fn ago(path: &Path) -> Option<String> {
    let secs = std::fs::metadata(path).and_then(|m| m.modified()).ok()?.elapsed().ok()?.as_secs();
    Some(match secs {
        0..60 => "now".into(),
        60..3600 => format!("{}m", secs / 60),
        3600..86400 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86400),
    })
}

pub fn first_message_path(id: &str) -> PathBuf {
    session_file(&state_dir(), id, "first")
}

/// A new file for one message too large to paste through hc, in `state` (see `session_file`); the
/// bridge reads and removes it.
pub fn spool_path(state: &Path, id: &str) -> PathBuf {
    session_file(state, id, &format!("{}.in", crate::bridge::new_uuid()))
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
