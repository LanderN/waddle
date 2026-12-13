//! Supported coding agent backends: Claude Code and Antigravity (`agy acp`).

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    #[default]
    Claude,
    Antigravity,
}

const CLAUDE_MODELS: [(Option<&str>, &str); 5] = [
    (None, "Default model"),
    (Some("opus"), "Opus"),
    (Some("sonnet"), "Sonnet"),
    (Some("haiku"), "Haiku"),
    (Some("fable"), "Fable"),
];

const CLAUDE_EFFORTS: [(Option<&str>, &str); 6] = [
    (None, "Default effort"),
    (Some("low"), "Low"),
    (Some("medium"), "Medium"),
    (Some("high"), "High"),
    (Some("xhigh"), "Extra high"),
    (Some("max"), "Max"),
];

/// Permission modes in Shift+Tab's order. `bypassPermissions` needs claude started with it, so it
/// is not offered.
const CLAUDE_MODES: [(Option<&str>, &str); 4] = [
    (None, "Ask before edits"),
    (Some("acceptEdits"), "Accept edits"),
    (Some("plan"), "Plan mode"),
    (Some("auto"), "Auto mode"),
];

/// Fallback lists before `agy acp` sends its live `configOptions`.
const AGY_MODELS: [(Option<&str>, &str); 9] = [
    (None, "Default model"),
    (Some("gemini-4-neon"), "Gemini 4 Neon"),
    (Some("gemini-4-carbon"), "Gemini 4 Carbon"),
    (Some("gemini-4-hydrogen"), "Gemini 4 Hydrogen"),
    (Some("gemini-pro-orchestrator-neon"), "Orchestrator (Neon)"),
    (Some("gemini-pro-orchestrator"), "Orchestrator (Carbon)"),
    (Some("gemini-pro-orchestrator-argon"), "Orchestrator (Argon)"),
    (Some("claude-opus-5-5"), "Claude Opus 5.5"),
    (Some("claude-sonnet-5-5"), "Claude Sonnet 5.5"),
];

const AGY_EFFORTS: [(Option<&str>, &str); 5] = [
    (None, "Default effort"),
    (Some("low"), "Low"),
    (Some("medium"), "Medium"),
    (Some("high"), "High"),
    (Some("xhigh"), "Extra high"),
];

const AGY_MODES: [(Option<&str>, &str); 4] = [
    (None, "Default"),
    (Some("accept-edits"), "Accept edits"),
    (Some("auto"), "Auto"),
    (Some("plan"), "Plan"),
];

impl Agent {
    pub const ALL: [Agent; 2] = [Agent::Claude, Agent::Antigravity];

    pub fn id(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Antigravity => "antigravity",
        }
    }

    pub fn parse(s: &str) -> Option<Agent> {
        match s.trim().to_ascii_lowercase().as_str() {
            "claude" => Some(Agent::Claude),
            "antigravity" | "agy" => Some(Agent::Antigravity),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Agent::Claude => "Claude",
            Agent::Antigravity => "Antigravity",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Antigravity => "agy",
        }
    }

    /// CLI executable name looked up on `PATH`.
    pub fn binary(self) -> &'static str {
        self.short()
    }

    pub fn other(self) -> Agent {
        match self {
            Agent::Claude => Agent::Antigravity,
            Agent::Antigravity => Agent::Claude,
        }
    }

    pub fn models(self) -> &'static [(Option<&'static str>, &'static str)] {
        match self {
            Agent::Claude => &CLAUDE_MODELS,
            Agent::Antigravity => &AGY_MODELS,
        }
    }

    pub fn efforts(self) -> &'static [(Option<&'static str>, &'static str)] {
        match self {
            Agent::Claude => &CLAUDE_EFFORTS,
            Agent::Antigravity => &AGY_EFFORTS,
        }
    }

    pub fn modes(self) -> &'static [(Option<&'static str>, &'static str)] {
        match self {
            Agent::Claude => &CLAUDE_MODES,
            Agent::Antigravity => &AGY_MODES,
        }
    }

    /// Normalizes a permission mode to this agent's spelling (`None` for default).
    pub fn normalize_mode(self, mode: Option<&str>) -> Option<String> {
        match mode.map(str::trim).filter(|m| !m.is_empty()) {
            None | Some("default") => None,
            Some("acceptEdits" | "accept-edits") => Some(
                match self {
                    Agent::Claude => "acceptEdits",
                    Agent::Antigravity => "accept-edits",
                }
                .into(),
            ),
            Some(other) => Some(other.into()),
        }
    }

    /// Steps to the next permission mode in Shift+Tab's order.
    pub fn next_mode(self, current: Option<&str>) -> Option<String> {
        let modes = self.modes();
        let i = modes.iter().position(|(m, _)| *m == current).unwrap_or(0);
        modes[(i + 1) % modes.len()].0.map(String::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_roundtrips_agent_names() {
        assert_eq!(Agent::parse("claude"), Some(Agent::Claude));
        assert_eq!(Agent::parse("antigravity"), Some(Agent::Antigravity));
        assert_eq!(Agent::parse("agy"), Some(Agent::Antigravity));
        assert_eq!(Agent::parse("unknown"), None);
        let s: Agent = serde_json::from_str("\"antigravity\"").unwrap();
        assert_eq!(s, Agent::Antigravity);
        assert_eq!(serde_json::to_string(&s).unwrap(), "\"antigravity\"");
    }

    #[test]
    fn normalizes_modes_between_agents() {
        assert_eq!(Agent::Antigravity.normalize_mode(Some("acceptEdits")), Some("accept-edits".into()));
        assert_eq!(Agent::Claude.normalize_mode(Some("accept-edits")), Some("acceptEdits".into()));
        assert_eq!(Agent::Antigravity.normalize_mode(Some("auto")), Some("auto".into()));
        assert_eq!(Agent::Antigravity.normalize_mode(Some("default")), None);
        assert_eq!(Agent::Claude.normalize_mode(None), None);
    }

    #[test]
    fn cycles_modes_in_order() {
        assert_eq!(Agent::Claude.next_mode(None), Some("acceptEdits".into()));
        assert_eq!(Agent::Claude.next_mode(Some("auto")), None);
        assert_eq!(Agent::Antigravity.next_mode(None), Some("accept-edits".into()));
        assert_eq!(Agent::Antigravity.next_mode(Some("plan")), None);
    }
}
