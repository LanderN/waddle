//! Every action the owner can take, defined once with its label and key. The keymap
//! (`Waddle::command_key`), the menus, the command palette and their key hints all read this
//! table; `Waddle::run` carries an action out.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    NewTask,
    NewBot,
    Palette,
    Themes,
    TogglePush,
    ToggleAgentCli,
    ToggleAutoResume,
    ToggleTerminalRightClick,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    SplitRight,
    SplitDown,
    ChooseChat,
    ChooseAntigravity,
    ChooseCodex,
    ChooseTerminal,
    ShellTab,
    ClosePane,
    ZoomPane,
    ToggleSidebar,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    ResizeMode,
    NextTab,
    PrevTab,
    Back,
    Forward,
    CloseTab,
    NewPane,
    OpenFolder,
    AddAgent,
    AddClaude,
    AddAntigravity,
    AddCodex,
    AddTerminal,
    RemoveTask,
    RemoveBot,
    StartTimer,
    StopTimer,
    SetIssue,
    Open,
    OpenMemory,
    Interrupt,
    Background,
    End,
    Resume,
    SwitchToCli,
    SwitchToChat,
    Rename,
    Archive,
    Todos,
    Automations,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// `ctrl+b`, then this key (`shift-x` for X).
    Prefix(&'static str),
    /// One keystroke, e.g. `ctrl-shift-p`.
    Chord(&'static str),
}

pub struct Action {
    pub act: Act,
    pub label: &'static str,
    pub key: Option<Key>,
}

const fn a(act: Act, label: &'static str, key: Option<Key>) -> Action {
    Action { act, label, key }
}

use Key::{Chord, Prefix};

pub const ACTIONS: &[Action] = &[
    a(Act::NewTask, "New task", None),
    a(Act::NewBot, "New bot…", None),
    a(Act::Palette, "Command palette", Some(Chord("ctrl-shift-p"))),
    a(Act::Themes, "Theme…", Some(Prefix("t"))),
    a(Act::TogglePush, "Push notifications", None),
    a(Act::ToggleAgentCli, "Agent CLI instead of chat", None),
    a(Act::ToggleAutoResume, "Auto-resume after usage limit", None),
    a(Act::ToggleTerminalRightClick, "Send right-clicks to pane", None),
    a(Act::ZoomIn, "Zoom in", Some(Chord("ctrl-="))),
    a(Act::ZoomOut, "Zoom out", Some(Chord("ctrl--"))),
    a(Act::ZoomReset, "Reset zoom", Some(Chord("ctrl-0"))),
    a(Act::SplitRight, "Split right", Some(Prefix("v"))),
    a(Act::ShellTab, "New shell tab", None),
    a(Act::SplitDown, "Split down", Some(Prefix("-"))),
    // An empty pane's chooser (see `Waddle::chooser_options`), keyed by its digits.
    a(Act::ChooseChat, "Claude", None),
    a(Act::ChooseAntigravity, "Antigravity", None),
    a(Act::ChooseCodex, "Codex", None),
    a(Act::ChooseTerminal, "Terminal", None),
    a(Act::ClosePane, "Close pane", Some(Prefix("x"))),
    a(Act::ZoomPane, "Zoom pane", Some(Prefix("z"))),
    a(Act::ToggleSidebar, "Toggle sidebar", Some(Prefix("b"))),
    a(Act::FocusLeft, "Focus left", Some(Prefix("h"))),
    a(Act::FocusRight, "Focus right", Some(Prefix("l"))),
    a(Act::FocusUp, "Focus up", Some(Prefix("k"))),
    a(Act::FocusDown, "Focus down", Some(Prefix("j"))),
    a(Act::ResizeMode, "Resize mode", Some(Prefix("r"))),
    a(Act::NextTab, "Next task", Some(Prefix("n"))),
    a(Act::PrevTab, "Previous task", Some(Prefix("p"))),
    a(Act::Back, "Back", None),
    a(Act::Forward, "Forward", None),
    a(Act::CloseTab, "Close task view", Some(Prefix("shift-x"))),
    a(Act::NewPane, "New pane", Some(Prefix("a"))),
    a(Act::OpenFolder, "Open folder", None),
    a(Act::AddAgent, "New chat", None),
    a(Act::AddClaude, "New Claude chat", None),
    a(Act::AddAntigravity, "New Antigravity chat", None),
    a(Act::AddCodex, "New Codex chat", None),
    a(Act::AddTerminal, "New terminal", None),
    a(Act::RemoveTask, "Remove task…", None),
    a(Act::RemoveBot, "Remove bot…", None),
    a(Act::StartTimer, "Start timer", None),
    a(Act::StopTimer, "Stop timer", None),
    a(Act::SetIssue, "Set issue…", None),
    a(Act::Open, "Open", None),
    a(Act::OpenMemory, "Open MEMORY.md", None),
    a(Act::Interrupt, "Interrupt", Some(Chord("escape"))),
    // Claude Code's ctrl+b, pressed twice as in tmux, since ctrl+b is the prefix here. In a
    // terminal the app sends ctrl+b itself instead (`Waddle::command_key`).
    a(Act::Background, "Run in background", Some(Prefix("ctrl-b"))),
    a(Act::End, "End session", None),
    a(Act::Resume, "Resume session", None),
    a(Act::SwitchToCli, "Switch to CLI", None),
    a(Act::SwitchToChat, "Switch to chat view", None),
    a(Act::Rename, "Rename…", None),
    a(Act::Archive, "Archive chat", None),
    a(Act::Todos, "Todos", None),
    a(Act::Automations, "Automations", None),
    a(Act::Settings, "Settings", None),
];

pub fn action(act: Act) -> &'static Action {
    ACTIONS.iter().find(|a| a.act == act).expect("every Act is in ACTIONS")
}

/// The action a key after ctrl+b runs; arrows move focus like h/j/k/l. With ctrl held, a key
/// without its own ctrl action runs the plain key's.
pub fn after_prefix(key: &str, shift: bool, ctrl: bool) -> Option<Act> {
    let key = match key { "left" => "h", "right" => "l", "up" => "k", "down" => "j", k => k };
    let name = if shift { format!("shift-{key}") } else { key.to_string() };
    let find = |name: &str| ACTIONS.iter().find(|a| matches!(a.key, Some(Prefix(k)) if k == name)).map(|a| a.act);
    ctrl.then(|| find(&format!("ctrl-{name}"))).flatten().or_else(|| find(&name))
}

/// Every action behind the prefix, with the key after ctrl+b as `key_label` shows it.
pub fn prefix_actions() -> impl Iterator<Item = (String, &'static Action)> {
    ACTIONS.iter().filter_map(|a| match a.key {
        Some(Prefix(k)) => Some((key_label(k), a)),
        _ => None,
    })
}

/// The action a single keystroke runs, e.g. "ctrl-shift-p".
pub fn chord(stroke: &str) -> Option<Act> {
    ACTIONS.iter().find(|a| matches!(a.key, Some(Chord(k)) if k == stroke)).map(|a| a.act)
}

/// A keystroke as the table writes it: `ctrl-shift-p`, `escape`.
pub fn stroke(k: &gpui_kit::Keystroke) -> String {
    let m = k.modifiers;
    let mut s = String::new();
    if m.control { s += "ctrl-" }
    if m.alt { s += "alt-" }
    if m.shift { s += "shift-" }
    s + &k.key.to_lowercase()
}

/// One keystroke as menus show it: `V`, `⇧X`, `⌃⇧P`, `Esc`.
pub fn key_label(mut s: &str) -> String {
    let mut out = String::new();
    for (prefix, symbol) in [("ctrl-", "⌃"), ("alt-", "⌥"), ("shift-", "⇧")] {
        if let Some(rest) = s.strip_prefix(prefix) { out += symbol; s = rest }
    }
    out + &if s == "escape" { "Esc".to_string() } else { s.to_uppercase() }
}

/// A key as menus show it: `⌃B V`, `⌃B ⇧X`, `⌃⇧P`, `Esc`.
pub fn hint(key: Key) -> String {
    match key {
        Prefix(k) => format!("⌃B {}", key_label(k)),
        Chord(k) => key_label(k),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_hints_come_from_one_table() {
        assert_eq!(after_prefix("right", false, false), Some(Act::FocusRight));
        assert_eq!(after_prefix("a", false, false), Some(Act::NewPane));
        assert_eq!(after_prefix("x", true, false), Some(Act::CloseTab));
        assert_eq!(after_prefix("h", false, true), Some(Act::FocusLeft));
        assert_eq!(after_prefix("b", false, true), Some(Act::Background));
        assert_eq!(hint(action(Act::Background).key.unwrap()), "⌃B ⌃B");
        assert_eq!(chord("ctrl-shift-p"), Some(Act::Palette));
        assert_eq!(hint(action(Act::CloseTab).key.unwrap()), "⌃B ⇧X");
        assert_eq!(hint(action(Act::Palette).key.unwrap()), "⌃⇧P");
        assert!(prefix_actions().any(|(k, a)| k == "⇧X" && a.act == Act::CloseTab));
    }
}
