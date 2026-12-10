//! Bots: long-lived claude sessions pinned in the sidebar. Each bot has a folder
//! `~/.config/paddock/bots/<name>/` where its claude runs, holding:
//! - `SOUL.md`: who the bot is and what it does (the owner writes this),
//! - `MEMORY.md`: what it keeps across context restarts (the bot writes this),
//! - `CLAUDE.md`: loads both into every new context.
//!
//! The bot's bridge restarts claude when the context fills (see `bridge`).

use std::path::PathBuf;

const SOUL: &str = include_str!("../templates/bot/SOUL.md");
const MEMORY: &str = include_str!("../templates/bot/MEMORY.md");
const CLAUDE: &str = include_str!("../templates/bot/CLAUDE.md");

pub fn dir() -> PathBuf {
    crate::store::config_dir().join("bots")
}

/// Bot names, from their folders.
pub fn list() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir()).into_iter().flatten().flatten()
        .filter(|e| e.path().join("SOUL.md").exists())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Creates a bot's folder from the template; an existing file is left alone.
pub fn create(name: &str) -> Result<PathBuf, String> {
    let valid = !name.is_empty() && name.len() <= 28
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !valid { return Err("a bot name is a-z, 0-9 and -".into()) }
    let folder = dir().join(name);
    if folder.join("SOUL.md").exists() { return Err(format!("{name} already exists")) }
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    for (file, text) in [("SOUL.md", SOUL), ("MEMORY.md", MEMORY), ("CLAUDE.md", CLAUDE)] {
        let path = folder.join(file);
        if !path.exists() {
            std::fs::write(&path, text.replace("{name}", name)).map_err(|e| e.to_string())?;
        }
    }
    Ok(folder)
}
