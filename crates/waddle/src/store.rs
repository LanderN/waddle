//! Waddle's own state on disk, under `$XDG_STATE_HOME/waddle/` (`~/.local/state/waddle/`):
//! - `sessions.json`: every chat Waddle started (`Session`).
//! - `sessions/<id>.jsonl`: a session's transcript, written by its bridge.
//! - `sessions/<id>.snapshots/`: the git objects of its turn snapshots (see `snapshot`).
//! - `sessions/<id>.first`: the first message, read once by a starting bridge.
//! - `sessions/<id>.<uuid>.in`: a message too large for `hc send`, read once by the bridge.
//!
//! Bots live under `$XDG_CONFIG_HOME/waddle/bots/<name>/` (`~/.config/waddle/bots/`, see `bots`).

use std::path::{Path, PathBuf};

pub use waddle_protocol::model::Session;
use waddle_protocol::model::{Fonts, SharedSettings};

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into()))
}

/// `$XDG_CONFIG_HOME/waddle/` (`~/.config/waddle/`): bots and settings.
pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".config")).join("waddle")
}

/// `settings.json` in the config dir: `ui_scale` and the window's place.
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

/// `Fonts` from the font keys of `settings` (see `Fonts`); a missing key keeps its default.
pub fn fonts(settings: &serde_json::Value) -> Fonts {
    let d = Fonts::default();
    let family = |k: &str, or: String| settings[k].as_str().map_or(or, String::from);
    let size = |k: &str, or: f32| settings[k].as_f64().map_or(or, |n| n as f32);
    Fonts {
        ui: family("ui_font", d.ui),
        code: family("code_font", d.code),
        code_size: size("code_font_size", d.code_size),
        terminal: family("terminal_font", d.terminal),
        terminal_size: size("terminal_font_size", d.terminal_size),
    }
    .clean()
}

/// `chat_width` from `settings` (see `SharedSettings::chat_width`); a missing or unreadable one
/// keeps the default.
pub fn chat_width(settings: &serde_json::Value) -> Option<u32> {
    match &settings["chat_width"] {
        v if v == "full" => None,
        v => v.as_u64().filter(|w| *w > 0).map(|w| w as u32).or(SharedSettings::default().chat_width),
    }
}

pub fn save_chat_width(width: Option<u32>) -> Result<(), String> {
    save_setting("chat_width", width.map_or("full".into(), Into::into))
}

pub fn save_fonts(f: &Fonts) -> Result<(), String> {
    save_setting("ui_font", f.ui.clone().into())?;
    save_setting("code_font", f.code.clone().into())?;
    save_setting("code_font_size", f.code_size.into())?;
    save_setting("terminal_font", f.terminal.clone().into())?;
    save_setting("terminal_font_size", f.terminal_size.into())
}

pub fn state_dir() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".local/state"));
    let dir = base.join("waddle/sessions");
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
    let tmp = state_dir().join(format!("sessions.json.{}.tmp", std::process::id()));
    if std::fs::write(&tmp, serde_json::to_string_pretty(sessions).unwrap()).is_ok() {
        std::fs::rename(tmp, path).ok();
    }
}

fn claude_models_path() -> PathBuf {
    state_dir().join("claude_models.json")
}

/// The models claude on this machine last offered a chat, value and name; empty before the first.
pub fn claude_models() -> Vec<(String, String)> {
    std::fs::read(claude_models_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn save_claude_models(models: &[(String, String)]) {
    let tmp = state_dir().join(format!("claude_models.json.{}.tmp", std::process::id()));
    if std::fs::write(&tmp, serde_json::to_string(models).unwrap()).is_ok() {
        std::fs::rename(tmp, claude_models_path()).ok();
    }
}

/// Atomically loads, mutates, and saves `sessions.json` under an advisory file lock.
pub fn update_sessions(f: impl FnOnce(&mut Vec<Session>) -> bool) {
    let lock_path = state_dir().join("sessions.lock");
    let lock = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(&lock_path).ok();
    #[cfg(unix)]
    if let Some(ref file) = lock {
        use std::os::unix::io::AsRawFd;
        // SAFETY: `file` owns a valid open file descriptor.
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
    }
    let mut sessions = load();
    if f(&mut sessions) {
        save(&sessions);
    }
    drop(lock);
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
}

/// Expands a leading `~` or `~/` against `home`; ignores empty and relative paths.
pub fn expand_dir(raw: &str, home: &Path) -> Option<PathBuf> {
    let trimmed = raw.trim();
    let path = if trimmed == "~" {
        home.to_path_buf()
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        let rest = rest.trim_start_matches('/');
        if rest.is_empty() { home.to_path_buf() } else { home.join(rest) }
    } else {
        PathBuf::from(trimmed)
    };
    path.is_absolute().then_some(path)
}

/// `~` for `home`, for display.
pub fn tilde_with_home(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// `~` for the home folder, for display.
pub fn tilde(path: &Path) -> String {
    tilde_with_home(path, &home())
}

#[cfg(test)]
mod tests {
    #[test]
    fn chat_width_reads_px_or_full_and_defaults_otherwise() {
        let read = |v: serde_json::Value| super::chat_width(&serde_json::json!({ "chat_width": v }));
        assert_eq!(read(800.into()), Some(800));
        assert_eq!(read("full".into()), None);
        assert_eq!(read(serde_json::Value::Null), Some(960));
        assert_eq!(read("wide".into()), Some(960));
    }
}
