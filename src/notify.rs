//! Desktop notifications when a chat needs the owner or finishes a turn while they are not looking
//! at it, as Herdr's: `notify-send`, app name "Paddock", the chat's title and Herdr's words.
//! `notifications: false` in `settings.json` turns them off.

use crate::theme::Status;

/// What a status change says, in Herdr's words: needing the owner, or a turn that finished. None
/// while the owner looks at the chat (its pane focused in the active window) or nothing changed.
pub fn event(old: Status, new: Status, looking: bool) -> Option<&'static str> {
    if looking || old == new { return None }
    match (old, new) {
        (_, Status::Blocked) => Some("needs attention"),
        (Status::Working | Status::Blocked, Status::Done) => Some("finished"),
        _ => None,
    }
}

pub fn enabled() -> bool {
    crate::store::settings()["notifications"].as_bool() != Some(false)
}

/// Shows the notification; `clicked` runs when the owner clicks it. `notify-send` waits for the
/// click or close, so it runs on a thread of its own.
pub fn send(title: String, body: &'static str, clicked: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        let out = std::process::Command::new("notify-send")
            .args(["--app-name", "Paddock", "--action=default=Open", "--", &title, body])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output();
        if out.is_ok_and(|o| o.stdout.trim_ascii() == b"default") { clicked() }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use Status::*;

    #[test]
    fn notifies_herdrs_transitions_unless_looking() {
        assert_eq!(event(Working, Blocked, false), Some("needs attention"));
        assert_eq!(event(Idle, Blocked, false), Some("needs attention"));
        assert_eq!(event(Working, Done, false), Some("finished"));
        assert_eq!(event(Blocked, Done, false), Some("finished"));
        assert_eq!(event(Working, Blocked, true), None);
        assert_eq!(event(Working, Done, true), None);
        assert_eq!(event(Blocked, Blocked, false), None);
        assert_eq!(event(Idle, Done, false), None);
        assert_eq!(event(Working, Idle, false), None);
        assert_eq!(event(Idle, Working, false), None);
        assert_eq!(event(Working, Ended, false), None);
        assert_eq!(event(Ended, Blocked, false), Some("needs attention"));
    }
}
