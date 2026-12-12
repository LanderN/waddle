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

    pub fn other(self) -> Agent {
        match self {
            Agent::Claude => Agent::Antigravity,
            Agent::Antigravity => Agent::Claude,
        }
    }

    /// The last-picked default agent from `settings.json`, or Claude if unset.
    pub fn preferred() -> Agent {
        crate::store::settings()["agent"].as_str().and_then(Agent::parse).unwrap_or(Agent::Claude)
    }

    pub fn set_preferred(agent: Agent) -> Result<(), String> {
        crate::store::save_setting("agent", agent.id().into())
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
}
