//! Back/forward history of the pane the main area shows, like a browser's: the mouse's back and
//! forward buttons and the Back/Forward actions walk it (`Waddle::navigate`). Each window keeps
//! its own, in memory. Entries are pane ids, which the layout never reuses.

const CAP: usize = 50;

#[derive(Default)]
pub(super) struct History {
    back: Vec<u64>,
    forward: Vec<u64>,
}

impl History {
    /// Records leaving pane `from` for somewhere new, which drops the forward entries.
    pub fn leave(&mut self, from: u64) {
        self.forward.clear();
        push(&mut self.back, from);
    }

    /// The pane one step back from `current`, skipping `current` itself and panes `exists` rejects.
    pub fn back(&mut self, current: u64, exists: impl Fn(u64) -> bool) -> Option<u64> {
        step(&mut self.back, &mut self.forward, current, exists)
    }

    /// The pane one step forward from `current`; see `back`.
    pub fn forward(&mut self, current: u64, exists: impl Fn(u64) -> bool) -> Option<u64> {
        step(&mut self.forward, &mut self.back, current, exists)
    }
}

fn step(from: &mut Vec<u64>, to: &mut Vec<u64>, current: u64, exists: impl Fn(u64) -> bool) -> Option<u64> {
    while let Some(pane) = from.pop() {
        if pane != current && exists(pane) {
            push(to, current);
            return Some(pane);
        }
    }
    None
}

fn push(stack: &mut Vec<u64>, pane: u64) {
    if stack.last() == Some(&pane) { return }
    stack.push(pane);
    if stack.len() > CAP { stack.remove(0); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walks_back_and_forward() {
        let mut h = History::default();
        let all = |_| true;
        h.leave(1);
        h.leave(2);
        assert_eq!(h.back(3, all), Some(2));
        assert_eq!(h.back(2, all), Some(1));
        assert_eq!(h.back(1, all), None);
        assert_eq!(h.forward(1, all), Some(2));
        assert_eq!(h.forward(2, all), Some(3));
        assert_eq!(h.forward(3, all), None);
    }

    #[test]
    fn going_somewhere_new_drops_forward() {
        let mut h = History::default();
        let all = |_| true;
        h.leave(1);
        assert_eq!(h.back(2, all), Some(1));
        h.leave(1);
        assert_eq!(h.forward(4, all), None);
        assert_eq!(h.back(4, all), Some(1));
    }

    #[test]
    fn collapses_repeats_and_skips_current() {
        let mut h = History::default();
        let all = |_| true;
        h.leave(1);
        h.leave(1);
        h.leave(2);
        // Leaving 2 for 2 (a click on what is already shown) adds nothing to step through.
        h.leave(2);
        assert_eq!(h.back(2, all), Some(1));
        assert_eq!(h.back(1, all), None);
    }

    #[test]
    fn skips_closed_panes() {
        let mut h = History::default();
        h.leave(1);
        h.leave(2);
        h.leave(3);
        let open = |p| p != 2;
        assert_eq!(h.back(4, open), Some(3));
        assert_eq!(h.back(3, open), Some(1));
        assert_eq!(h.forward(1, open), Some(3));
        assert_eq!(h.forward(3, open), Some(4));
    }

    #[test]
    fn keeps_the_latest_entries() {
        let mut h = History::default();
        for p in 0..(CAP as u64 + 10) { h.leave(p) }
        let mut n = 0;
        let mut at = 1000;
        while let Some(p) = h.back(at, |_| true) { at = p; n += 1 }
        assert_eq!((n, at), (CAP, 10));
    }
}
