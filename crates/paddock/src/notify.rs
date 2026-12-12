//! Desktop notifications via `notify-send`.

/// Shows a desktop notification; `clicked` runs when the user clicks it.
pub fn send(title: String, body: String, clicked: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        let out = std::process::Command::new("notify-send")
            .args(["--app-name", "Paddock", "--action=default=Open", "--", &title, &body])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output();
        if out.is_ok_and(|o| o.stdout.trim_ascii() == b"default") {
            clicked();
        }
    });
}

#[cfg(test)]
mod tests {
    use paddock_protocol::model::Status::*;
    use paddock_protocol::model::notify_event as event;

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
