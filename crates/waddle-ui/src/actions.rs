//! Every action the owner can take, defined once with its label, key and menu icon. The keymap
//! (`Waddle::command_key`), the menus, the command palette and their key hints all read this
//! table; `Waddle::run` carries an action out.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    NewTask,
    NewBot,
    Palette,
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
    FoldPane,
    OpenPane,
    KeepOpen,
    LetFold,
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
    Review,
    Todos,
    Automations,
    Settings,
    UpdateAgents,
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
    /// Shown before the label in menus. Icons outside `gpui-kit`'s default set must be in
    /// `ExtraIcons`, or they draw blank.
    pub icon: IconName,
}

const fn a(act: Act, label: &'static str, key: Option<Key>, icon: IconName) -> Action {
    Action { act, label, key, icon }
}

use gpui_kit::assets::IconName;
use IconName as I;
use Key::{Chord, Prefix};

pub const ACTIONS: &[Action] = &[
    a(Act::NewTask, "New task", None, I::Plus),
    a(Act::NewBot, "New bot…", None, I::Bot),
    a(Act::Palette, "Command palette", Some(Chord("ctrl-shift-p")), I::Command),
    a(Act::TogglePush, "Push notifications", None, I::Bell),
    a(Act::ToggleAgentCli, "Agent CLI instead of chat", None, I::Terminal),
    a(Act::ToggleAutoResume, "Auto-resume after usage limit", None, I::RotateCw),
    a(Act::ToggleTerminalRightClick, "Send right-clicks to pane", None, I::MousePointerClick),
    a(Act::ZoomIn, "Zoom in", Some(Chord("ctrl-=")), I::ZoomIn),
    a(Act::ZoomOut, "Zoom out", Some(Chord("ctrl--")), I::ZoomOut),
    a(Act::ZoomReset, "Reset zoom", Some(Chord("ctrl-0")), I::RotateCcw),
    a(Act::SplitRight, "Split right", Some(Prefix("v")), I::Columns2),
    a(Act::ShellTab, "New shell tab", None, I::SquareTerminal),
    a(Act::SplitDown, "Split down", Some(Prefix("-")), I::Rows2),
    // An empty pane's chooser (see `Waddle::chooser_options`), keyed by its digits.
    a(Act::ChooseChat, "Claude", None, I::MessageSquare),
    a(Act::ChooseAntigravity, "Antigravity", None, I::MessageSquare),
    a(Act::ChooseCodex, "Codex", None, I::MessageSquare),
    a(Act::ChooseTerminal, "Terminal", None, I::SquareTerminal),
    a(Act::ClosePane, "Close pane", Some(Prefix("x")), I::Close),
    a(Act::ZoomPane, "Zoom pane", Some(Prefix("z")), I::Maximize2),
    // The key folds the focused pane, or opens it when it is folded.
    a(Act::FoldPane, "Fold pane", Some(Prefix("f")), I::FoldVertical),
    a(Act::OpenPane, "Open pane", None, I::UnfoldVertical),
    a(Act::KeepOpen, "Keep open", None, I::Pin),
    a(Act::LetFold, "Don't keep open", None, I::PinOff),
    a(Act::ToggleSidebar, "Toggle sidebar", Some(Prefix("b")), I::PanelLeft),
    a(Act::FocusLeft, "Focus left", Some(Prefix("h")), I::ArrowLeft),
    a(Act::FocusRight, "Focus right", Some(Prefix("l")), I::ArrowRight),
    a(Act::FocusUp, "Focus up", Some(Prefix("k")), I::ArrowUp),
    a(Act::FocusDown, "Focus down", Some(Prefix("j")), I::ArrowDown),
    a(Act::ResizeMode, "Resize mode", Some(Prefix("r")), I::Move),
    a(Act::NextTab, "Next task", Some(Prefix("n")), I::ChevronDown),
    a(Act::PrevTab, "Previous task", Some(Prefix("p")), I::ChevronUp),
    a(Act::Back, "Back", None, I::ChevronLeft),
    a(Act::Forward, "Forward", None, I::ChevronRight),
    a(Act::CloseTab, "Close task view", Some(Prefix("shift-x")), I::SquareX),
    a(Act::NewPane, "New pane", Some(Prefix("a")), I::Plus),
    a(Act::OpenFolder, "Open folder", None, I::FolderOpen),
    a(Act::AddAgent, "New chat", None, I::MessageSquarePlus),
    a(Act::AddClaude, "New Claude chat", None, I::MessageSquarePlus),
    a(Act::AddAntigravity, "New Antigravity chat", None, I::MessageSquarePlus),
    a(Act::AddCodex, "New Codex chat", None, I::MessageSquarePlus),
    a(Act::AddTerminal, "New terminal", None, I::SquareTerminal),
    a(Act::RemoveTask, "Remove task…", None, I::Trash),
    a(Act::RemoveBot, "Remove bot…", None, I::Trash),
    a(Act::StartTimer, "Start timer", None, I::Timer),
    a(Act::StopTimer, "Stop timer", None, I::TimerOff),
    a(Act::SetIssue, "Set issue…", None, I::Tag),
    a(Act::Open, "Open", None, I::ArrowUpRight),
    a(Act::OpenMemory, "Open MEMORY.md", None, I::FileText),
    a(Act::Interrupt, "Interrupt", Some(Chord("escape")), I::CircleStop),
    // Claude Code's ctrl+b, pressed twice as in tmux, since ctrl+b is the prefix here. In a
    // terminal the app sends ctrl+b itself instead (`Waddle::command_key`).
    a(Act::Background, "Run in background", Some(Prefix("ctrl-b")), I::ArrowDownToLine),
    a(Act::End, "End session", None, I::Power),
    a(Act::Resume, "Resume session", None, I::Play),
    a(Act::SwitchToCli, "Switch to CLI", None, I::Terminal),
    a(Act::SwitchToChat, "Switch to chat view", None, I::MessageSquare),
    a(Act::Rename, "Rename…", None, I::Pencil),
    a(Act::Archive, "Archive chat", None, I::Archive),
    a(Act::Review, "Review changes", None, I::FileDiff),
    a(Act::Todos, "Todos", None, I::ListTodo),
    a(Act::Automations, "Automations", None, I::CalendarClock),
    a(Act::Settings, "Settings", None, I::Settings),
    a(Act::UpdateAgents, "Update agents", None, I::ArrowDownToLine),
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

    #[test]
    fn every_menu_icon_is_bundled() {
        use gpui_kit::AssetSource;
        let assets = crate::AppAssets::default();
        for a in ACTIONS {
            assert!(matches!(assets.load(&a.icon.path()), Ok(Some(_))), "{:?} has no SVG for {:?}", a.act, a.icon);
        }
    }
}
