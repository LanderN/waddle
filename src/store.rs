//! Paddock's own state on disk, under `$XDG_STATE_HOME/paddock/` (`~/.local/state/paddock/`):
//! `layout.json`, the tabs and their panes (see `layout`). Everything else comes from the Paseo
//! daemon.

use std::path::{Path, PathBuf};

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into()))
}

pub fn state_dir() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".local/state"));
    let dir = base.join("paddock");
    std::fs::create_dir_all(&dir).ok();
    dir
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
