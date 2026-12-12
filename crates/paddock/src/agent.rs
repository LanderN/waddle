//! Supported coding agent backends, plus local `settings.json` default agent helpers.

pub use paddock_protocol::agent::Agent;

/// The last-picked default agent from `settings.json`, or Claude if unset.
pub fn preferred() -> Agent {
    crate::store::settings()["agent"].as_str().and_then(Agent::parse).unwrap_or(Agent::Claude)
}

pub fn set_preferred(agent: Agent) -> Result<(), String> {
    crate::store::save_setting("agent", agent.id().into())
}
