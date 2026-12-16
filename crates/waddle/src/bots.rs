//! Bots: long-lived claude sessions pinned in the sidebar. Each bot has a folder
//! `~/.config/waddle/bots/<name>/` where its claude runs, holding:
//! - `SOUL.md`: who the bot is and what it does (the owner writes this),
//! - `MEMORY.md`: what it keeps across context restarts (the bot writes this),
//! - `CLAUDE.md`: loads both into every new context,
//! - `avatar.png` (or `avatar.jpg`), optional: the picture on its sidebar tile,
//! - `subtitle`, optional: its first line shows under the name on the tile,
//! - `timer`, optional: its first line is the bot's timer target (see `timer`).
//!
//! The bot's bridge restarts claude when the context fills (see `bridge`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use base64::Engine as _;
use waddle_protocol::chat::ImageKind;

use waddle_protocol::model::BotInfo;

const SOUL: &str = include_str!("../../../templates/bot/SOUL.md");
const MEMORY: &str = include_str!("../../../templates/bot/MEMORY.md");
const CLAUDE: &str = include_str!("../../../templates/bot/CLAUDE.md");
const AGENTS: &str = include_str!("../../../templates/bot/AGENTS.md");

pub fn dir() -> PathBuf {
    crate::store::config_dir().join("bots")
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 28
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Local bots, from their folders.
pub fn list_info() -> Vec<BotInfo> {
    list()
        .into_iter()
        .map(|name| {
            let agent = agent(&name);
            let folder = dir().join(&name);
            BotInfo { name, agent, machine: None, avatar: avatar(&folder), subtitle: subtitle(&folder), timer: timer(&folder) }
        })
        .collect()
}

/// Larger pictures are left out of the bot list every client gets.
const AVATAR_MAX: u64 = 1 << 20;

/// The bot's `avatar.png` or `avatar.jpg` in base64, when it is at most `AVATAR_MAX` bytes and
/// starts like a PNG or JPEG. Clients decode it and keep the letter avatar when that fails.
fn avatar(folder: &Path) -> Option<String> {
    let path = ["avatar.png", "avatar.jpg"].iter().map(|f| folder.join(f)).find(|p| p.is_file())?;
    cached(&path, |len| {
        (len <= AVATAR_MAX)
            .then(|| std::fs::read(&path).ok())
            .flatten()
            .filter(|b| matches!(ImageKind::sniff(b), Some(ImageKind::Png | ImageKind::Jpeg)))
            .map(|b| base64::engine::general_purpose::STANDARD.encode(b))
    })
}

/// Longer lines are cut; the tile shows fewer characters still, with an ellipsis.
const LINE_MAX: usize = 40;

/// The first line of the bot's `subtitle` file (see `first_line`).
fn subtitle(folder: &Path) -> Option<String> {
    first_line(&folder.join("subtitle"))
}

/// The first line of the bot's `timer` file (see `first_line`): its fixed timer target.
fn timer(folder: &Path) -> Option<String> {
    first_line(&folder.join("timer"))
}

/// The first line of the file at `path`, trimmed and cut to `LINE_MAX` characters, when it is not
/// empty.
fn first_line(path: &Path) -> Option<String> {
    use std::io::Read as _;
    cached(path, |_| {
        let mut bytes = Vec::new();
        std::fs::File::open(path).ok()?.take(4096).read_to_end(&mut bytes).ok()?;
        let text = String::from_utf8_lossy(&bytes);
        let line: String = text.lines().next()?.trim().chars().take(LINE_MAX).collect();
        let line = line.trim_end().to_owned();
        (!line.is_empty()).then_some(line)
    })
}

/// `read(len)` for the file at `path`, when it is a file. The bot list is read every few
/// seconds, so a file is read again only when its size or modification time changes.
fn cached(path: &Path, read: impl FnOnce(u64) -> Option<String>) -> Option<String> {
    type Read = (SystemTime, u64, Option<String>);
    static CACHE: Mutex<BTreeMap<PathBuf, Read>> = Mutex::new(BTreeMap::new());
    let meta = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    let (mtime, len) = (meta.modified().ok()?, meta.len());
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((t, l, value)) = cache.get(path)
        && (*t, *l) == (mtime, len)
    {
        return value.clone();
    }
    let value = read(len);
    cache.insert(path.to_path_buf(), (mtime, len, value.clone()));
    value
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

/// Moves a bot's folder to the trash (see `projects::trash`).
pub fn remove(name: &str) -> Result<(), String> {
    if !valid_name(name) { return Err("a bot name is a-z, 0-9 and -".into()) }
    let folder = dir().join(name);
    if !folder.join("SOUL.md").exists() { return Err(format!("no bot {name}")) }
    crate::projects::trash(&folder)
}

/// Which agent backend a bot uses (`agent` file in its folder, defaulting to Claude).
pub fn agent(name: &str) -> crate::agent::Agent {
    std::fs::read_to_string(dir().join(name).join("agent")).ok()
        .and_then(|s| crate::agent::Agent::parse(&s))
        .unwrap_or(crate::agent::Agent::Claude)
}

/// Creates a bot's folder from the template; an existing file is left alone.
pub fn create(name: &str, agent: crate::agent::Agent) -> Result<PathBuf, String> {
    if !valid_name(name) { return Err("a bot name is a-z, 0-9 and -".into()) }
    let folder = dir().join(name);
    if folder.join("SOUL.md").exists() { return Err(format!("{name} already exists")) }
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    for (file, text) in [("SOUL.md", SOUL), ("MEMORY.md", MEMORY), ("CLAUDE.md", CLAUDE), ("AGENTS.md", AGENTS)] {
        let path = folder.join(file);
        if !path.exists() {
            std::fs::write(&path, text.replace("{name}", name)).map_err(|e| e.to_string())?;
        }
    }
    if agent != crate::agent::Agent::Claude {
        std::fs::write(folder.join("agent"), format!("{}\n", agent.id())).map_err(|e| e.to_string())?;
    }
    Ok(folder)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avatar_needs_a_small_png_or_jpeg() {
        let dir = std::env::temp_dir().join(format!("waddle-bot-avatar-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(avatar(&dir), None);
        std::fs::write(dir.join("avatar.png"), b"not a picture").unwrap();
        assert_eq!(avatar(&dir), None);
        let png = b"\x89PNG\r\n\x1a\nrest";
        std::fs::write(dir.join("avatar.png"), png).unwrap();
        assert_eq!(avatar(&dir), Some(base64::engine::general_purpose::STANDARD.encode(png)));
        let mut big = png.to_vec();
        big.resize(AVATAR_MAX as usize + 1, 0);
        std::fs::write(dir.join("avatar.png"), big).unwrap();
        assert_eq!(avatar(&dir), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn subtitle_and_timer_are_the_trimmed_first_line_cut_short() {
        let dir = std::env::temp_dir().join(format!("waddle-bot-subtitle-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("subtitle");
        assert_eq!(subtitle(&dir), None);
        // Each write changes the size, so the cache reads the file again.
        for (text, want) in [
            ("", None),
            ("  \n", None),
            ("  Paddock overseer  \nsecond line\n", Some("Paddock overseer")),
            (&"é".repeat(50), Some("é".repeat(LINE_MAX)).as_deref()),
        ] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(subtitle(&dir).as_deref(), want, "{text:?}");
            std::fs::write(dir.join("timer"), text).unwrap();
            assert_eq!(timer(&dir).as_deref(), want, "{text:?}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
