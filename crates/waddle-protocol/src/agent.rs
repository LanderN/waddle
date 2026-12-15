//! Supported coding agent backends: Claude Code, Antigravity (`agy acp`), and Codex (`codex app-server`).

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    #[default]
    Claude,
    Antigravity,
    Codex,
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

/// Permission modes in Shift+Tab's order.
const CLAUDE_MODES: [(Option<&str>, &str); 5] = [
    (None, "Ask before edits"),
    (Some("acceptEdits"), "Accept edits"),
    (Some("plan"), "Plan mode"),
    (Some("auto"), "Auto mode"),
    (Some("bypassPermissions"), "Bypass permissions"),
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

const AGY_MODES: [(Option<&str>, &str); 5] = [
    (None, "Default"),
    (Some("accept-edits"), "Accept edits"),
    (Some("auto"), "Auto"),
    (Some("plan"), "Plan"),
    (Some("bypass-permissions"), "Bypass permissions"),
];

/// Fallback lists before `codex app-server` responds to `model/list`.
const CODEX_MODELS: [(Option<&str>, &str); 3] = [
    (None, "Default model"),
    (Some("gpt-6-luna"), "GPT-6-Luna"),
    (Some("gpt-5.6-luna"), "GPT-5.6-Luna"),
];

const CODEX_EFFORTS: [(Option<&str>, &str); 6] = [
    (None, "Default effort"),
    (Some("low"), "Low"),
    (Some("medium"), "Medium"),
    (Some("high"), "High"),
    (Some("xhigh"), "Extra high"),
    (Some("max"), "Max"),
];

const CODEX_MODES: [(Option<&str>, &str); 5] = [
    (None, "Default"),
    (Some("on-request"), "Ask"),
    (Some("auto"), "Auto"),
    (Some("read-only"), "Read-only"),
    (Some("full-access"), "Full access"),
];

impl Agent {
    pub const ALL: [Agent; 3] = [Agent::Claude, Agent::Antigravity, Agent::Codex];

    pub fn id(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Antigravity => "antigravity",
            Agent::Codex => "codex",
        }
    }

    pub fn parse(s: &str) -> Option<Agent> {
        match s.trim().to_ascii_lowercase().as_str() {
            "claude" => Some(Agent::Claude),
            "antigravity" | "agy" => Some(Agent::Antigravity),
            "codex" => Some(Agent::Codex),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Agent::Claude => "Claude",
            Agent::Antigravity => "Antigravity",
            Agent::Codex => "Codex",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Antigravity => "agy",
            Agent::Codex => "codex",
        }
    }

    /// CLI executable name looked up on `PATH`.
    pub fn binary(self) -> &'static str {
        self.short()
    }

    pub fn models(self) -> &'static [(Option<&'static str>, &'static str)] {
        match self {
            Agent::Claude => &CLAUDE_MODELS,
            Agent::Antigravity => &AGY_MODELS,
            Agent::Codex => &CODEX_MODELS,
        }
    }

    pub fn efforts(self) -> &'static [(Option<&'static str>, &'static str)] {
        match self {
            Agent::Claude => &CLAUDE_EFFORTS,
            Agent::Antigravity => &AGY_EFFORTS,
            Agent::Codex => &CODEX_EFFORTS,
        }
    }

    pub fn modes(self) -> &'static [(Option<&'static str>, &'static str)] {
        match self {
            Agent::Claude => &CLAUDE_MODES,
            Agent::Antigravity => &AGY_MODES,
            Agent::Codex => &CODEX_MODES,
        }
    }

    /// Whether `mode` skips permission prompts (Claude `bypassPermissions`, Antigravity `bypass-permissions`, Codex `full-access`).
    pub fn is_bypass_mode(mode: Option<&str>) -> bool {
        matches!(
            mode.map(str::trim),
            Some("bypassPermissions" | "bypass-permissions" | "bypass" | "full-access" | "yolo")
        )
    }

    /// Normalizes a permission mode to this agent's spelling (`None` for default).
    pub fn normalize_mode(self, mode: Option<&str>) -> Option<String> {
        match mode.map(str::trim).filter(|m| !m.is_empty()) {
            None | Some("default") => None,
            Some("acceptEdits" | "accept-edits") => Some(
                match self {
                    Agent::Claude => "acceptEdits",
                    Agent::Antigravity => "accept-edits",
                    Agent::Codex => "auto",
                }
                .into(),
            ),
            Some("auto") => Some("auto".into()),
            Some("plan" | "read-only") => Some(
                match self {
                    Agent::Claude | Agent::Antigravity => "plan",
                    Agent::Codex => "read-only",
                }
                .into(),
            ),
            Some("on-request") => (self == Agent::Codex).then(|| "on-request".into()),
            Some("bypassPermissions" | "bypass-permissions" | "bypass" | "full-access" | "yolo") => Some(
                match self {
                    Agent::Claude => "bypassPermissions",
                    Agent::Antigravity => "bypass-permissions",
                    Agent::Codex => "full-access",
                }
                .into(),
            ),
            Some(other) => {
                if self.modes().iter().any(|(m, _)| *m == Some(other)) {
                    Some(other.into())
                } else {
                    None
                }
            }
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
        assert_eq!(Agent::parse("codex"), Some(Agent::Codex));
        assert_eq!(Agent::parse("unknown"), None);
        let s: Agent = serde_json::from_str("\"antigravity\"").unwrap();
        assert_eq!(s, Agent::Antigravity);
        assert_eq!(serde_json::to_string(&s).unwrap(), "\"antigravity\"");
        let c: Agent = serde_json::from_str("\"codex\"").unwrap();
        assert_eq!(c, Agent::Codex);
        assert_eq!(serde_json::to_string(&c).unwrap(), "\"codex\"");
    }

    #[test]
    fn normalizes_modes_between_agents() {
        assert_eq!(Agent::Antigravity.normalize_mode(Some("acceptEdits")), Some("accept-edits".into()));
        assert_eq!(Agent::Claude.normalize_mode(Some("accept-edits")), Some("acceptEdits".into()));
        assert_eq!(Agent::Codex.normalize_mode(Some("acceptEdits")), Some("auto".into()));
        assert_eq!(Agent::Codex.normalize_mode(Some("plan")), Some("read-only".into()));
        assert_eq!(Agent::Claude.normalize_mode(Some("read-only")), Some("plan".into()));
        assert_eq!(Agent::Codex.normalize_mode(Some("on-request")), Some("on-request".into()));
        assert_eq!(Agent::Claude.normalize_mode(Some("on-request")), None);
        assert_eq!(Agent::Codex.normalize_mode(Some("full-access")), Some("full-access".into()));
        assert_eq!(Agent::Claude.normalize_mode(Some("full-access")), Some("bypassPermissions".into()));
        assert_eq!(Agent::Antigravity.normalize_mode(Some("full-access")), Some("bypass-permissions".into()));
        assert_eq!(Agent::Codex.normalize_mode(Some("bypassPermissions")), Some("full-access".into()));
        assert_eq!(Agent::Antigravity.normalize_mode(Some("yolo")), Some("bypass-permissions".into()));
        assert_eq!(Agent::Claude.normalize_mode(Some("bypass-permissions")), Some("bypassPermissions".into()));
        assert!(Agent::is_bypass_mode(Some("bypassPermissions")));
        assert!(Agent::is_bypass_mode(Some("bypass-permissions")));
        assert!(Agent::is_bypass_mode(Some("full-access")));
        assert!(!Agent::is_bypass_mode(Some("auto")));
        assert_eq!(Agent::Antigravity.normalize_mode(Some("auto")), Some("auto".into()));
        assert_eq!(Agent::Antigravity.normalize_mode(Some("default")), None);
        assert_eq!(Agent::Claude.normalize_mode(None), None);
    }

    #[test]
    fn cycles_modes_in_order() {
        assert_eq!(Agent::Claude.next_mode(None), Some("acceptEdits".into()));
        assert_eq!(Agent::Claude.next_mode(Some("auto")), Some("bypassPermissions".into()));
        assert_eq!(Agent::Claude.next_mode(Some("bypassPermissions")), None);
        assert_eq!(Agent::Antigravity.next_mode(None), Some("accept-edits".into()));
        assert_eq!(Agent::Antigravity.next_mode(Some("plan")), Some("bypass-permissions".into()));
        assert_eq!(Agent::Antigravity.next_mode(Some("bypass-permissions")), None);
        assert_eq!(Agent::Codex.next_mode(None), Some("on-request".into()));
        assert_eq!(Agent::Codex.next_mode(Some("full-access")), None);
    }
}
