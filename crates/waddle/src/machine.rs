//! Machine-prefixed path and terminal address keys: `<machine>:<path>` (e.g.
//! `eevee:/home/agent/.waddle/tasks/x`) and `<machine>/<addr>` (e.g. `eevee/t7`). Local paths are
//! absolute and local addresses have no `/`, so local and peer keys never collide.

use std::path::{Path, PathBuf};

/// `path` on `machine`, as Waddle keys it.
pub fn place(machine: &str, path: &Path) -> PathBuf {
    PathBuf::from(format!("{machine}:{}", path.display()))
}

/// The machine a path is on (none for this one) and the path there.
pub fn split(path: &Path) -> (Option<&str>, &Path) {
    let text = path.to_str().unwrap_or_default();
    match text.split_once(':') {
        Some((machine, rest)) if !machine.is_empty() && !machine.contains('/') && rest.starts_with('/') =>
            (Some(machine), Path::new(rest)),
        _ => (None, path),
    }
}

/// The machine a terminal address is on (none for this one) and the address there.
pub fn split_address(address: &str) -> (Option<&str>, &str) {
    match address.split_once('/') {
        Some((machine, rest)) if !machine.is_empty() && !rest.is_empty() => (Some(machine), rest),
        _ => (None, address),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[test]
    fn a_place_on_a_machine_splits_back_and_a_local_path_stays() {
        let on = super::place("eevee", Path::new("/home/agent/.waddle/tasks/x"));
        assert_eq!(on.to_str(), Some("eevee:/home/agent/.waddle/tasks/x"));
        assert_eq!(super::split(&on), (Some("eevee"), Path::new("/home/agent/.waddle/tasks/x")));
        assert!(on.join("repo").starts_with(&on));
        assert_eq!(super::split(Path::new("/home/a:b/c")), (None, Path::new("/home/a:b/c")));
        assert_eq!(super::split_address("eevee/t7"), (Some("eevee"), "t7"));
        assert_eq!(super::split_address("t7"), (None, "t7"));
    }
}
