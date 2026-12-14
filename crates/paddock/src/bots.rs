//! Bots: long-lived claude sessions pinned in the sidebar. Each bot has a folder
//! `~/.config/paddock/bots/<name>/` where its claude runs, holding:
//! - `SOUL.md`: who the bot is and what it does (the owner writes this),
//! - `MEMORY.md`: what it keeps across context restarts (the bot writes this),
//! - `CLAUDE.md`: loads both into every new context.
//!
//! The bot's bridge restarts claude when the context fills (see `bridge`).

use std::path::PathBuf;

use paddock_protocol::model::BotInfo;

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
            BotInfo { name, agent, machine: None }
        })
        .collect()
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

/// Moves a bot's folder to the freedesktop trash with `gio trash`, else `trash` (trash-cli); the
/// folder stays when neither works.
pub fn remove(name: &str) -> Result<(), String> {
    if !valid_name(name) { return Err("a bot name is a-z, 0-9 and -".into()) }
    let folder = dir().join(name);
    if !folder.join("SOUL.md").exists() { return Err(format!("no bot {name}")) }
    let mut failure = "neither gio nor trash is installed".to_string();
    for (program, args) in [("gio", &["trash"][..]), ("trash", &[][..])] {
        match std::process::Command::new(program).args(args).arg(&folder).output() {
            Ok(out) if out.status.success() => return Ok(()),
            Ok(out) => failure = format!("{program}: {}", String::from_utf8_lossy(&out.stderr).trim()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => failure = format!("{program}: {e}"),
        }
    }
    Err(failure)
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
