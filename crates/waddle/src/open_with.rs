//! The programs that can open a folder from the desktop window: the system file browser, VS Code
//! and Zed. The file browser's name is read from its `.desktop` entry; an editor whose command is
//! not on `PATH` is left out.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use waddle_ui::platform::{OpenDir, OpenTarget};

use crate::{forge, store};

const FILES: &str = "files";

/// Resolves the targets once and opens folders with them.
pub fn open_dir() -> OpenDir {
    let mut targets = vec![file_browser()];
    let mut commands: Vec<(&'static str, String)> = vec![];
    for (id, label, commands_to_try) in [("vscode", "VS Code", &["code"][..]), ("zed", "Zed", &["zed", "zeditor"][..])] {
        let Some(command) = commands_to_try.iter().find(|c| on_path(c)) else { continue };
        commands.push((id, command.to_string()));
        targets.push(OpenTarget { id, label: label.to_string() });
    }
    let open = move |id: &str, dir: &Path| match commands.iter().find(|(i, _)| *i == id) {
        Some((_, command)) => spawn(command, dir),
        None => forge::open(&dir.to_string_lossy()),
    };
    OpenDir { targets, open: std::sync::Arc::new(open) }
}

fn spawn(command: &str, dir: &Path) {
    if let Ok(mut child) = Command::new(command).arg(dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        std::thread::spawn(move || child.wait());
    }
}

fn on_path(command: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(command).is_file()))
}

/// The default handler of folders, else a plain "file browser".
fn file_browser() -> OpenTarget {
    let label = if cfg!(target_os = "macos") {
        Some("Finder".to_string())
    } else {
        Command::new("xdg-mime").args(["query", "default", "inode/directory"]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().trim_end_matches(".desktop").to_string())
            .and_then(|id| desktop_name(&id))
    };
    OpenTarget { id: FILES, label: label.unwrap_or_else(|| "file browser".into()) }
}

/// The `Name=` of `<id>.desktop` in the applications folders.
fn desktop_name(id: &str) -> Option<String> {
    let text = data_dirs().into_iter().find_map(|d| std::fs::read_to_string(d.join("applications").join(format!("{id}.desktop"))).ok())?;
    text.lines().take_while(|l| !l.starts_with("[Desktop Action")).find_map(|l| l.strip_prefix("Name=")).map(str::to_string)
}

fn data_dirs() -> Vec<PathBuf> {
    let home = store::home();
    let mut dirs = vec![std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".local/share"))];
    let system = std::env::var("XDG_DATA_DIRS").unwrap_or_default();
    let system = if system.is_empty() { "/usr/local/share:/usr/share".to_string() } else { system };
    dirs.extend(system.split(':').filter(|d| !d.is_empty()).map(PathBuf::from));
    dirs
}
