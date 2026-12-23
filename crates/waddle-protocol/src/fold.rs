//! Accordion panes: where each pane of a tab goes when some are folded, and which panes fold for
//! lack of room. Splits in one direction count as one row or column. A folded pane is a strip in a
//! row and a bar in a column; a row or column with every pane folded takes one bar or strip as a
//! whole. All sizes are rems.

use std::collections::{BTreeSet, HashSet};

use crate::layout::{Content, Dir, Node, Rect};

/// The smallest width and height an open pane keeps: 300 × 150 px, and 420 × 220 px for a chat.
const MIN: (f32, f32) = (300. / 16., 150. / 16.);
pub const CHAT_MIN: (f32, f32) = (420. / 16., 220. / 16.);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    /// Open; `in_row`: beside its neighbours, so it folds sideways.
    Open { in_row: bool },
    /// Folded to its header's height.
    Bar,
    /// Folded to a vertical strip.
    Strip,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    pub pane: u64,
    pub rect: Rect,
    pub form: Form,
}

/// A gap between two open neighbours, or beside a folded pane between them, which drags the ratio of
/// the split at `path`.
#[derive(Clone, Debug, PartialEq)]
pub struct Divider {
    pub path: Vec<bool>,
    /// How many folded children lie between the open one before it and this gap.
    pub past: usize,
    pub dir: Dir,
    pub rect: Rect,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Placement {
    pub panes: Vec<Placed>,
    pub dividers: Vec<Divider>,
}

/// What placing panes goes by besides the tree and which panes are open.
#[derive(Clone, Copy)]
pub struct Rules<'a> {
    pub area: (f32, f32),
    pub gap: f32,
    /// A folded pane's thickness.
    pub bar: f32,
    /// Panes by last use, the latest first.
    pub used: &'a [u64],
    pub pinned: &'a BTreeSet<u64>,
}

/// Places the tab's panes with those in `folded` (by hand) and `auto` folded. The least recently
/// used panes that don't fit join `auto`, pinned panes and chats last and the latest used open
/// pane never. With `grow`, panes of `auto` that fit without folding another leave it, the latest
/// used first.
pub fn settle(root: &Node, rules: Rules, folded: &BTreeSet<u64>, auto: &mut HashSet<u64>, grow: bool) -> Placement {
    let mut panes = Vec::new();
    root.panes(&mut panes);
    let mut open: HashSet<u64> = panes.iter().map(|p| p.0).filter(|p| !folded.contains(p) && !auto.contains(p)).collect();
    let mut placed = loop {
        let (placed, squeezed) = solve(root, rules, open.clone());
        if squeezed.is_empty() { break placed }
        for pane in squeezed { open.remove(&pane); auto.insert(pane); }
    };
    for &pane in rules.used.iter().filter(|_| grow) {
        if folded.contains(&pane) || !auto.contains(&pane) || !root.contains(pane) { continue }
        let mut more = open.clone();
        more.insert(pane);
        let (next, squeezed) = solve(root, rules, more.clone());
        if squeezed.is_empty() {
            (open, placed) = (more, next);
            auto.remove(&pane);
        }
    }
    placed
}

/// The ratio that puts `divider` at `at` along its direction, with the same panes open
/// as in `placement`.
pub fn ratio_at(root: &Node, rules: Rules, placement: &Placement, divider: &Divider, at: f32) -> f32 {
    let open: HashSet<u64> = placement.panes.iter().filter(|p| matches!(p.form, Form::Open { .. })).map(|p| p.pane).collect();
    let mut root = root.clone();
    let (mut low, mut high) = (0., 1.);
    // Halving finds the ratio to a fraction of a pixel, whatever is folded or at its minimum.
    for _ in 0..14 {
        let ratio = (low + high) / 2.;
        root.set_ratio(&divider.path, ratio);
        let (placed, _) = solve(&root, rules, open.clone());
        let Some(d) = placed.dividers.iter().find(|d| (&d.path, d.past) == (&divider.path, divider.past)) else { break };
        let now = match d.dir { Dir::Right => d.rect.x, Dir::Down => d.rect.y };
        if now < at { low = ratio } else { high = ratio }
    }
    (low + high) / 2.
}

enum Group {
    Pane { id: u64, chat: bool },
    Line { dir: Dir, children: Vec<Child> },
}

struct Child {
    weight: f32,
    /// The path of the split whose border is before this child; unused for the first.
    border: Vec<bool>,
    group: Group,
}

/// `node` with its nested splits of one direction as one line of weighted children.
fn flatten(node: &Node, path: &[bool]) -> Group {
    let Node::Split { dir, ratio, first, second } = node else {
        let Node::Pane { id, content } = node else { unreachable!() };
        return Group::Pane { id: *id, chat: matches!(content, Content::Chat(_)) };
    };
    let side = |node, second, weight: f32| match flatten(node, &[path, &[second]].concat()) {
        Group::Line { dir: d, children } if d == *dir =>
            children.into_iter().map(|c| Child { weight: c.weight * weight, ..c }).collect(),
        group => vec![Child { weight, border: vec![], group }],
    };
    let mut children: Vec<Child> = side(first, false, *ratio);
    let mut rest: Vec<Child> = side(second, true, 1. - ratio);
    rest[0].border = path.to_vec();
    children.append(&mut rest);
    Group::Line { dir: *dir, children }
}

impl Group {
    fn panes(&self, out: &mut Vec<(u64, bool)>) {
        match self {
            Group::Pane { id, chat } => out.push((*id, *chat)),
            Group::Line { children, .. } => children.iter().for_each(|c| c.group.panes(out)),
        }
    }
}

struct Solver<'a> {
    rules: Rules<'a>,
    open: HashSet<u64>,
    /// The pane that never folds.
    keep: Option<u64>,
    squeezed: Vec<u64>,
    out: Placement,
}

/// Places the panes with `open` open, and names those that had to fold.
fn solve(root: &Node, rules: Rules, open: HashSet<u64>) -> (Placement, Vec<u64>) {
    let keep = rules.used.iter().copied().find(|p| open.contains(p));
    let mut s = Solver { rules, open, keep, squeezed: vec![], out: Placement::default() };
    s.place(&flatten(root, &[]), Rect { x: 0., y: 0., w: rules.area.0, h: rules.area.1 }, false);
    (s.out, s.squeezed)
}

impl Solver<'_> {
    fn open_panes(&self, group: &Group) -> Vec<(u64, bool)> {
        let mut panes = Vec::new();
        group.panes(&mut panes);
        panes.retain(|p| self.open.contains(&p.0));
        panes
    }

    /// The least an open group takes along `dir`: every open pane at its minimum, or with `hard`
    /// one open pane in each line.
    fn min(&self, group: &Group, dir: Dir, hard: bool) -> f32 {
        match group {
            Group::Pane { chat, .. } => {
                let (w, h) = if *chat { CHAT_MIN } else { MIN };
                match dir { Dir::Right => w, Dir::Down => h }
            }
            Group::Line { dir: d, children } => {
                let sizes = children.iter().map(|c| match self.open_panes(&c.group).is_empty() {
                    false => self.min(&c.group, dir, hard),
                    true if *d == dir => self.rules.bar,
                    true => 0.,
                });
                if *d != dir { return sizes.fold(0., f32::max) }
                let rest = children.len() as f32 - 1.;
                self.rules.gap * rest + if hard { self.rules.bar * rest + sizes.fold(0., f32::max) } else { sizes.sum() }
            }
        }
    }

    /// The child to fold next in a line that is too long: the one used longest ago, those with a
    /// chat or a pinned pane last.
    fn next_to_fold(&self, children: &[Child]) -> Option<Vec<(u64, bool)>> {
        children.iter().map(|c| self.open_panes(&c.group))
            .filter(|open| !open.is_empty() && !open.iter().any(|p| Some(p.0) == self.keep))
            .max_by_key(|open| {
                let spared = open.iter().any(|(id, chat)| *chat || self.rules.pinned.contains(id));
                let age = open.iter().map(|(id, _)| self.rules.used.iter().position(|u| u == id).unwrap_or(usize::MAX)).min();
                (!spared, age)
            })
    }

    fn place(&mut self, group: &Group, r: Rect, in_row: bool) {
        let (dir, children) = match group {
            Group::Pane { id, .. } => {
                self.out.panes.push(Placed { pane: *id, rect: r, form: Form::Open { in_row } });
                return;
            }
            Group::Line { dir, children } => (*dir, children),
        };
        let (gap, bar) = (self.rules.gap, self.rules.bar);
        let length = match dir { Dir::Right => r.w, Dir::Down => r.h };
        let need = |s: &Self, hard| gap * (children.len() as f32 - 1.) + children.iter()
            .map(|c| if s.open_panes(&c.group).is_empty() { bar } else { s.min(&c.group, dir, hard) }).sum::<f32>();
        while need(self, true) > length {
            let Some(fold) = self.next_to_fold(children) else { break };
            for (id, _) in fold { self.open.remove(&id); self.squeezed.push(id); }
        }
        let hard = need(self, false) > length;
        // Open children share what the folded ones leave by weight, each at least its minimum.
        let mut sizes = vec![None; children.len()];
        let mut rest: Vec<usize> = (0..children.len()).filter(|&i| !self.open_panes(&children[i].group).is_empty()).collect();
        let mut left = length - gap * (children.len() as f32 - 1.) - bar * (children.len() - rest.len()) as f32;
        while !rest.is_empty() {
            let sum: f32 = rest.iter().map(|&i| children[i].weight).sum();
            let share = |i: usize| left * children[i].weight / sum;
            let short = rest.iter().position(|&i| share(i) < self.min(&children[i].group, dir, hard) - 0.03);
            let Some(at) = short.filter(|_| rest.len() > 1) else {
                for &i in &rest { sizes[i] = Some(share(i).max(0.)) }
                break;
            };
            let i = rest.remove(at);
            let min = self.min(&children[i].group, dir, hard);
            sizes[i] = Some(min);
            left -= min;
        }
        let along = |r: Rect, at: f32, size: f32| match dir {
            Dir::Right => Rect { x: r.x + at, w: size, ..r },
            Dir::Down => Rect { y: r.y + at, h: size, ..r },
        };
        let mut at = 0.;
        // The open child the next gap comes after.
        let mut before: Option<usize> = None;
        for (i, c) in children.iter().enumerate() {
            let size = sizes[i].unwrap_or(bar);
            let rect = along(r, at, size);
            if let Some(b) = before && let Some(next) = (i..children.len()).find(|&n| sizes[n].is_some()) {
                // The outermost split between the two open children shares out both.
                let path = children[b + 1..=next].iter().map(|c| &c.border).min_by_key(|p| p.len()).unwrap().clone();
                self.out.dividers.push(Divider { path, past: i - b - 1, dir, rect: along(r, at - gap, gap) });
            }
            if sizes[i].is_some() { before = Some(i) }
            match sizes[i] {
                Some(_) => self.place(&c.group, rect, dir == Dir::Right),
                None => self.place_folded(&c.group, rect, dir),
            }
            at += size + gap;
        }
    }

    /// Shares a folded child's one strip (in a row) or bar (in a column) between its panes.
    fn place_folded(&mut self, group: &Group, r: Rect, dir: Dir) {
        let mut panes = Vec::new();
        group.panes(&mut panes);
        let (n, gap) = (panes.len() as f32, self.rules.gap);
        for (i, (pane, _)) in panes.into_iter().enumerate() {
            let share = |length: f32| ((length - gap * (n - 1.)) / n).max(0.);
            let (rect, form) = match dir {
                Dir::Right => (Rect { y: r.y + i as f32 * (share(r.h) + gap), h: share(r.h), ..r }, Form::Strip),
                Dir::Down => (Rect { x: r.x + i as f32 * (share(r.w) + gap), w: share(r.w), ..r }, Form::Bar),
            };
            self.out.panes.push(Placed { pane, rect, form });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GAP: f32 = 0.5;
    const BAR: f32 = 2.25;

    fn line(dir: Dir, children: Vec<(f32, Node)>) -> Node {
        let mut children = children.into_iter();
        let (weight, first) = children.next().unwrap();
        let rest: Vec<_> = children.collect();
        if rest.is_empty() { return first }
        let left: f32 = rest.iter().map(|c| c.0).sum();
        Node::Split { dir, ratio: weight / (weight + left), first: Box::new(first), second: Box::new(line(dir, rest)) }
    }

    fn term(id: u64) -> Node {
        Node::Pane { id, content: Content::Terminal { address: id.to_string(), owned: true, split: false } }
    }

    fn chat(id: u64) -> Node {
        Node::Pane { id, content: Content::Chat(id.to_string()) }
    }

    fn even(dir: Dir, nodes: Vec<Node>) -> Node {
        line(dir, nodes.into_iter().map(|n| (1., n)).collect())
    }

    struct Rig {
        root: Node,
        area: (f32, f32),
        used: Vec<u64>,
        folded: BTreeSet<u64>,
        pinned: BTreeSet<u64>,
        auto: HashSet<u64>,
    }

    impl Rig {
        fn new(root: Node, px: (f32, f32), used: &[u64]) -> Rig {
            Rig { root, area: (px.0 / 16., px.1 / 16.), used: used.to_vec(), folded: BTreeSet::new(), pinned: BTreeSet::new(), auto: HashSet::new() }
        }

        fn settle(&mut self, grow: bool) -> Placement {
            let rules = Rules { area: self.area, gap: GAP, bar: BAR, used: &self.used, pinned: &self.pinned };
            settle(&self.root, rules, &self.folded, &mut self.auto, grow)
        }

        fn auto(&self) -> Vec<u64> {
            let mut auto: Vec<u64> = self.auto.iter().copied().collect();
            auto.sort();
            auto
        }
    }

    fn at(p: &Placement, pane: u64) -> Placed {
        *p.panes.iter().find(|p| p.pane == pane).unwrap()
    }

    #[test]
    fn a_full_row_folds_the_panes_used_longest_ago_but_chats_and_pinned_ones_last() {
        // A chat and four terminals: the chat was used longest ago, yet it stays.
        let mut rig = Rig::new(even(Dir::Right, vec![chat(1), term(2), term(3), term(4), term(5)]), (1100., 800.), &[3, 5, 2, 4, 1]);
        let p = rig.settle(false);
        assert_eq!(rig.auto(), [2, 4, 5]);
        assert_eq!((at(&p, 2).form, at(&p, 2).rect.w), (Form::Strip, BAR));
        assert_eq!(at(&p, 1).form, Form::Open { in_row: true });
        let last = at(&p, 5).rect;
        assert!((last.x + last.w - rig.area.0).abs() < 0.01, "the row fills the area");
        // A pinned pane goes after the others.
        rig.auto.clear();
        rig.pinned.insert(4);
        rig.area.0 = 1400. / 16.;
        rig.settle(false);
        assert_eq!(rig.auto(), [2]);
        // However narrow, the pane in use stays open.
        rig.area.0 = 200. / 16.;
        let p = rig.settle(false);
        assert_eq!(rig.auto(), [1, 2, 4, 5]);
        assert_eq!(at(&p, 3).form, Form::Open { in_row: true });
    }

    #[test]
    fn a_folded_column_in_a_row_is_one_strip_and_a_folded_row_in_a_column_one_bar() {
        let root = even(Dir::Right, vec![chat(1), even(Dir::Down, vec![term(2), even(Dir::Right, vec![term(3), term(4)])])]);
        let mut rig = Rig::new(root, (1600., 900.), &[1, 2, 3, 4]);
        rig.folded.extend([3, 4]);
        let p = rig.settle(false);
        let (a, b) = (at(&p, 3), at(&p, 4));
        assert_eq!((a.form, a.rect.h, a.rect.y, a.rect.w), (Form::Bar, BAR, b.rect.y, b.rect.w));
        assert!(b.rect.x > a.rect.x && p.dividers.len() == 1, "no divider next to a bar with nothing open past it");
        rig.folded.insert(2);
        let p = rig.settle(false);
        for (pane, i) in [(2, 0.), (3, 1.), (4, 2.)] {
            let Placed { rect, form, .. } = at(&p, pane);
            let h = (rig.area.1 - 2. * GAP) / 3.;
            assert_eq!((form, rect.w), (Form::Strip, BAR));
            assert!((rect.y - i * (h + GAP)).abs() < 0.01 && (rect.h - h).abs() < 0.01);
        }
    }

    #[test]
    fn panes_reopen_with_room_the_latest_used_first_and_hand_folds_stay() {
        let mut rig = Rig::new(even(Dir::Down, (1..=5).map(term).collect()), (800., 500.), &[1, 2, 3, 4, 5]);
        rig.settle(true);
        assert_eq!(rig.auto(), [3, 4, 5]);
        // Folding one by hand opens no other.
        rig.folded.insert(2);
        rig.settle(false);
        assert_eq!(rig.auto(), [3, 4, 5]);
        rig.area.1 = 560. / 16.;
        rig.settle(true);
        assert_eq!(rig.auto(), [5], "3 and 4 open before 5, and 2 stays folded");
        rig.area.1 = 2000. / 16.;
        let p = rig.settle(true);
        assert!(rig.auto.is_empty());
        assert_eq!(at(&p, 2).form, Form::Bar);
    }

    #[test]
    fn a_dragged_divider_follows_the_pointer_past_folded_panes() {
        let mut rig = Rig::new(even(Dir::Right, (1..=4).map(term).collect()), (1600., 900.), &[1, 2, 3, 4]);
        rig.folded.insert(1);
        let p = rig.settle(false);
        assert_eq!(p.dividers.iter().map(|d| d.path.clone()).collect::<Vec<_>>(), [vec![true], vec![true, true]]);
        let rules = Rules { area: rig.area, gap: GAP, bar: BAR, used: &rig.used, pinned: &rig.pinned };
        for to in [30., 45.] {
            let mut root = rig.root.clone();
            root.set_ratio(&[true], ratio_at(&rig.root, rules, &p, &p.dividers[0], to));
            let moved = settle(&root, rules, &rig.folded, &mut HashSet::new(), false);
            assert!((moved.dividers[0].rect.x - to).abs() < 0.05, "{:?}", moved.dividers[0]);
        }
        // Both gaps beside a folded pane resize the open ones around it, whichever way the splits nest.
        let nested = |a, b, c| Node::Split { dir: Dir::Right, ratio: 0.5, first: Box::new(even(Dir::Right, vec![a, b])), second: Box::new(c) };
        for root in [nested(term(1), term(2), term(3)), even(Dir::Right, vec![term(1), term(2), term(3)])] {
            let folded = BTreeSet::from([2]);
            let p = settle(&root, rules, &folded, &mut HashSet::new(), false);
            assert_eq!(p.dividers.iter().map(|d| (d.path.as_slice(), d.past)).collect::<Vec<_>>(), [(&[][..], 0), (&[][..], 1)]);
            for (i, to) in [(0, 25.), (1, 25.), (0, 70.), (1, 70.)] {
                let mut root = root.clone();
                root.set_ratio(&[], ratio_at(&root, rules, &p, &p.dividers[i], to));
                let moved = settle(&root, rules, &folded, &mut HashSet::new(), false);
                assert!((moved.dividers[i].rect.x - to).abs() < 0.05, "{:?}", moved.dividers[i]);
            }
        }
    }
}
