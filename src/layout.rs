//! The main area as Herdr lays it out: tabs, each a tree of panes split right or down. A tab is a
//! task's one view, named by its folder (see `store::Session::task`). Saved in `layout.json` in
//! Paddock's state folder (see `store`) and restored at start.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Content {
    /// Nothing: a new tab or split, a shell still starting, or a pane whose chat was archived. It
    /// shows the chooser (see `Paddock::choose`) and is saved and restored as it is.
    Empty,
    /// A Paddock session's chat.
    Chat(String),
    /// A subagent's conversation, read-only: the session and its Agent call's id.
    Subagent { session: String, tool: String },
    /// An hc terminal by address. `owned`: this pane started it, and closing the pane ends it.
    /// `split`: an agent's `paddock split`, which stays after its command exits (see
    /// `Layout::close_terminal`).
    Terminal { address: String, owned: bool, #[serde(default)] split: bool },
}

impl Content {
    /// The same chat or terminal; a terminal is the same whichever pane started it.
    fn same(&self, other: &Content) -> bool {
        match (self, other) {
            (Content::Terminal { address: a, .. }, Content::Terminal { address: b, .. }) => a == b,
            (a, b) => a == b,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Dir {
    /// Side by side.
    Right,
    /// One above the other.
    Down,
}

/// Where a dragged pane lands on another: the centre swaps the two, an edge puts it beside the
/// other on that side.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Drop { Swap, Left, Right, Top, Bottom }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Node {
    Pane { id: u64, content: Content },
    /// `ratio` is the first child's share.
    Split { dir: Dir, ratio: f32, first: Box<Node>, second: Box<Node> },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tab {
    /// The task folder the tab shows; none for a tab opened before any task.
    #[serde(default)]
    pub task: Option<PathBuf>,
    pub root: Node,
    pub focus: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Layout {
    pub tabs: Vec<Tab>,
    pub active: usize,
    next_id: u64,
    /// The turn the owner last looked at of each terminal that is not a session, by address (see
    /// `Session::seen`).
    #[serde(default)]
    pub seen: std::collections::HashMap<String, u64>,
    /// The main area's width and height in rems, as last drawn; new splits fit in it (see `fit`).
    #[serde(skip)]
    pub area: (f32, f32),
}

/// The direction to split a pane `w` × `h` rems in when `dir` is asked for: `dir`, unless its two
/// halves would be narrower than `theme::PANE_MIN` (shorter than `theme::PANE_MIN_HEIGHT` for a
/// split down) and the other direction's would not.
pub fn fit(dir: Dir, w: f32, h: f32) -> Dir {
    let fits = |d| match d {
        Dir::Right => w / 2. >= crate::theme::PANE_MIN.0,
        Dir::Down => h / 2. >= crate::theme::PANE_MIN_HEIGHT.0,
    };
    let other = match dir { Dir::Right => Dir::Down, Dir::Down => Dir::Right };
    if !fits(dir) && fits(other) { other } else { dir }
}

/// A pane's place in its tab, as fractions of the tab's area.
#[derive(Clone, Copy, Debug)]
pub struct Rect { pub x: f32, pub y: f32, pub w: f32, pub h: f32 }

impl Default for Layout {
    fn default() -> Self {
        Layout { tabs: vec![Tab { task: None, root: Node::Pane { id: 1, content: Content::Empty }, focus: 1 }], active: 0, next_id: 2, seen: Default::default(), area: (0., 0.) }
    }
}

impl Tab {
    /// No task and nothing shown.
    fn blank(&self) -> bool {
        self.task.is_none() && matches!(self.root, Node::Pane { content: Content::Empty, .. })
    }
}

impl Node {
    pub fn panes(&self, out: &mut Vec<(u64, Content)>) {
        match self {
            Node::Pane { id, content } => out.push((*id, content.clone())),
            Node::Split { first, second, .. } => { first.panes(out); second.panes(out) }
        }
    }

    fn rects(&self, r: Rect, out: &mut Vec<(u64, Rect)>) {
        match self {
            Node::Pane { id, .. } => out.push((*id, r)),
            Node::Split { dir: Dir::Right, ratio, first, second } => {
                first.rects(Rect { w: r.w * ratio, ..r }, out);
                second.rects(Rect { x: r.x + r.w * ratio, w: r.w * (1. - ratio), ..r }, out);
            }
            Node::Split { dir: Dir::Down, ratio, first, second } => {
                first.rects(Rect { h: r.h * ratio, ..r }, out);
                second.rects(Rect { y: r.y + r.h * ratio, h: r.h * (1. - ratio), ..r }, out);
            }
        }
    }

    fn contains(&self, pane: u64) -> bool {
        match self {
            Node::Pane { id, .. } => *id == pane,
            Node::Split { first, second, .. } => first.contains(pane) || second.contains(pane),
        }
    }

    fn content_mut(&mut self, pane: u64) -> Option<&mut Content> {
        match self {
            Node::Pane { id, content } => (*id == pane).then_some(content),
            Node::Split { first, second, .. } => first.content_mut(pane).or_else(|| second.content_mut(pane)),
        }
    }

    /// Replaces the pane with a split holding it first and `new` second.
    fn split(&mut self, pane: u64, dir: Dir, new: Node) -> bool {
        match self {
            Node::Pane { id, .. } if *id == pane => {
                let old = std::mem::replace(self, Node::Pane { id: 0, content: Content::Empty });
                *self = Node::Split { dir, ratio: 0.5, first: Box::new(old), second: Box::new(new) };
                true
            }
            Node::Pane { .. } => false,
            Node::Split { first, second, .. } => first.split(pane, dir, new.clone()) || second.split(pane, dir, new),
        }
    }

    /// Puts `new` beside the pane: a split along `dir`, `new` first when `before`.
    fn insert(&mut self, pane: u64, dir: Dir, new: Node, before: bool) -> bool {
        if !self.split(pane, dir, new) { return false }
        if before {
            let Some(Node::Split { first, second, .. }) = self.split_of(pane) else { return true };
            std::mem::swap(first, second);
        }
        true
    }

    /// The split whose child is the pane.
    fn split_of(&mut self, pane: u64) -> Option<&mut Node> {
        let Node::Split { first, second, .. } = self else { return None };
        let here = [&**first, &**second].iter().any(|n| matches!(n, Node::Pane { id, .. } if *id == pane));
        if here { return Some(self) }
        let Node::Split { first, second, .. } = self else { return None };
        first.split_of(pane).or_else(|| second.split_of(pane))
    }

    /// Exchanges the two panes, ids and contents, leaving the splits as they are.
    fn swap(&mut self, a: (u64, &Content), b: (u64, &Content)) {
        match self {
            Node::Pane { id, content } if *id == a.0 => { *id = b.0; *content = b.1.clone() }
            Node::Pane { id, content } if *id == b.0 => { *id = a.0; *content = a.1.clone() }
            Node::Pane { .. } => {}
            Node::Split { first, second, .. } => { first.swap(a, b); second.swap(a, b) }
        }
    }

    /// Removes the pane; its sibling takes the split's place. False when it is this whole node.
    fn remove(&mut self, pane: u64) -> bool {
        let Node::Split { first, second, .. } = self else { return false };
        let keep = if matches!(**first, Node::Pane { id, .. } if id == pane) { Some(second.as_ref().clone()) }
            else if matches!(**second, Node::Pane { id, .. } if id == pane) { Some(first.as_ref().clone()) }
            else { None };
        match keep {
            Some(node) => { *self = node; true }
            None => first.remove(pane) || second.remove(pane),
        }
    }

    /// Moves the border of the closest split along `dir` around the pane by `delta`.
    fn resize(&mut self, pane: u64, dir: Dir, delta: f32) -> bool {
        let Node::Split { dir: d, ratio, first, second } = self else { return false };
        if first.resize(pane, dir, delta) || second.resize(pane, dir, delta) { return true }
        if *d == dir && (first.contains(pane) || second.contains(pane)) {
            *ratio = (*ratio + delta).clamp(0.1, 0.9);
            return true;
        }
        false
    }
}

impl Layout {
    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    pub fn focused(&self) -> (u64, Content) {
        let tab = self.tab();
        let mut panes = Vec::new();
        tab.root.panes(&mut panes);
        panes.into_iter().find(|(id, _)| *id == tab.focus).unwrap_or((0, Content::Empty))
    }

    /// Every pane in every tab, with its tab index.
    pub fn all(&self) -> Vec<(usize, u64, Content)> {
        let mut out = Vec::new();
        for (i, t) in self.tabs.iter().enumerate() {
            let mut panes = Vec::new();
            t.root.panes(&mut panes);
            out.extend(panes.into_iter().map(|(id, c)| (i, id, c)));
        }
        out
    }

    /// The pane, in any tab, that shows this chat or terminal. Two panes on one terminal would
    /// both drive it, so a terminal is shown once.
    pub fn showing(&self, content: &Content) -> Option<u64> {
        self.all().into_iter().find(|p| p.2.same(content)).map(|p| p.1)
    }

    /// Closes each pane that repeats what an earlier pane shows, as an older Paddock could save
    /// them; the pane that stays owns the terminal if either did.
    fn drop_duplicates(&mut self) {
        loop {
            let all = self.all();
            let Some((keep, drop, content)) = all.iter().enumerate().filter(|(_, p)| p.2 != Content::Empty)
                .find_map(|(i, p)| all[..i].iter().find(|q| q.2.same(&p.2)).map(|q| (q.1, p.1, p.2.clone()))) else { return };
            if let Content::Terminal { owned: true, .. } = content
                && let Some(Content::Terminal { owned, .. }) = self.tabs.iter_mut().find_map(|t| t.root.content_mut(keep)) {
                    *owned = true;
                }
            self.remove(drop);
        }
    }

    /// Closes a pane in whichever tab holds it; a tab's last pane empties instead, so the tab stays.
    fn remove(&mut self, pane: u64) {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.root.contains(pane)) else { return };
        if tab.root.remove(pane) {
            if tab.focus == pane {
                let mut panes = Vec::new();
                tab.root.panes(&mut panes);
                tab.focus = panes[0].0;
            }
        } else {
            tab.root = Node::Pane { id: pane, content: Content::Empty };
        }
    }

    /// The terminal's program ended: its pane closes, unless it is an agent's split and
    /// `keep_split`, when it stays to show the output and exit code. Returns whether a pane closed.
    pub fn close_terminal(&mut self, address: &str, keep_split: bool) -> bool {
        let closing: Vec<u64> = self.all().into_iter()
            .filter(|p| matches!(&p.2, Content::Terminal { address: a, split, .. } if a == address && !(keep_split && *split)))
            .map(|p| p.1).collect();
        for &pane in &closing { self.remove(pane) }
        !closing.is_empty()
    }

    pub fn set(&mut self, pane: u64, content: Content) {
        for t in &mut self.tabs {
            if let Some(c) = t.root.content_mut(pane) { *c = content; return }
        }
    }

    /// Focuses a pane in whichever tab holds it.
    pub fn focus(&mut self, pane: u64) {
        if let Some(i) = self.tabs.iter().position(|t| t.root.contains(pane)) {
            self.active = i;
            self.tabs[i].focus = pane;
        }
    }

    /// Splits the focused pane; the new pane takes the focus. Returns its id.
    pub fn split(&mut self, dir: Dir, content: Content) -> u64 {
        let id = self.split_beside(self.tab().focus, dir, content);
        self.tab_mut().focus = id;
        id
    }

    /// Puts `content` in the focused pane when it shows nothing, else in a new pane right of it
    /// (see `split_beside`), so no pane's chat or terminal is replaced. Returns the pane.
    pub fn place(&mut self, content: Content) -> u64 {
        match self.focused() {
            (pane, Content::Empty) => { self.set(pane, content); pane }
            _ => self.split(Dir::Right, content),
        }
    }

    /// Moves `pane` onto `target` in the active tab (see `Drop`), keeping the focus on it. Nothing
    /// happens when either is not there or they are the same pane.
    pub fn move_pane(&mut self, pane: u64, target: u64, drop: Drop) -> bool {
        let tab = self.tab_mut();
        let mut panes = Vec::new();
        tab.root.panes(&mut panes);
        let (Some(a), Some(b)) = (panes.iter().find(|p| p.0 == pane), panes.iter().find(|p| p.0 == target)) else { return false };
        if pane == target { return false }
        let moved = Node::Pane { id: pane, content: a.1.clone() };
        match drop {
            Drop::Swap => tab.root.swap((a.0, &a.1), (b.0, &b.1)),
            side => {
                // Taken out first, the pane's sibling closes the gap and the tree stays normalised.
                tab.root.remove(pane);
                let (dir, before) = match side {
                    Drop::Left => (Dir::Right, true),
                    Drop::Right => (Dir::Right, false),
                    Drop::Top => (Dir::Down, true),
                    _ => (Dir::Down, false),
                };
                tab.root.insert(target, dir, moved, before);
            }
        }
        tab.focus = pane;
        true
    }

    /// Splits a pane in whichever tab holds it along `dir`, or the other way when only that fits
    /// (see `fit`), leaving the focus alone. Returns the new pane's id.
    pub fn split_beside(&mut self, pane: u64, dir: Dir, content: Content) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let (w, h) = self.area;
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.root.contains(pane)) {
            let mut rects = Vec::new();
            tab.root.rects(Rect { x: 0., y: 0., w: 1., h: 1. }, &mut rects);
            let dir = rects.iter().find(|(p, _)| *p == pane).map_or(dir, |(_, r)| fit(dir, r.w * w, r.h * h));
            tab.root.split(pane, dir, Node::Pane { id, content });
        }
        id
    }

    /// The focused pane of the task's tab, if it has one.
    pub fn task_focus(&self, task: &Path) -> Option<u64> {
        self.tabs.iter().find(|t| t.task.as_deref() == Some(task)).map(|t| t.focus)
    }

    /// Opens a tab; a blank one closes.
    pub fn new_tab(&mut self) {
        let id = self.next_id;
        self.next_id += 1;
        self.tabs.retain(|t| !t.blank());
        self.tabs.push(Tab { task: None, root: Node::Pane { id, content: Content::Empty }, focus: id });
        self.active = self.tabs.len() - 1;
    }

    /// Closes the focused pane, or its tab when it is the tab's last; the last tab stays, emptied.
    pub fn close(&mut self) {
        let tab = self.tab_mut();
        let focus = tab.focus;
        if tab.root.remove(focus) {
            let mut panes = Vec::new();
            tab.root.panes(&mut panes);
            tab.focus = panes.first().map(|p| p.0).unwrap_or(0);
        } else {
            self.close_tab();
        }
    }

    pub fn close_tab(&mut self) {
        if self.tabs.len() == 1 {
            let tab = self.tab_mut();
            tab.root = Node::Pane { id: tab.focus, content: Content::Empty };
            tab.task = None;
            return;
        }
        self.tabs.remove(self.active);
        self.active = self.active.min(self.tabs.len() - 1);
    }

    /// Shows the task's tab. Without one, the active tab takes the task when it is blank;
    /// otherwise a new tab opens.
    pub fn show_task(&mut self, task: &Path) {
        if let Some(i) = self.tabs.iter().position(|t| t.task.as_deref() == Some(task)) {
            self.active = i;
            return;
        }
        if !self.tab().blank() { self.new_tab(); }
        self.tab_mut().task = Some(task.to_path_buf());
    }

    /// Focuses the nearest pane to the left (-1, 0), right (1, 0), up (0, -1) or down (0, 1).
    pub fn focus_toward(&mut self, dx: f32, dy: f32) {
        let mut rects = Vec::new();
        let tab = self.tab_mut();
        tab.root.rects(Rect { x: 0., y: 0., w: 1., h: 1. }, &mut rects);
        let Some(&(_, from)) = rects.iter().find(|(id, _)| *id == tab.focus) else { return };
        let (cx, cy) = (from.x + from.w / 2., from.y + from.h / 2.);
        let best = rects.iter().filter(|(id, r)| {
            *id != tab.focus && match (dx as i32, dy as i32) {
                (-1, _) => r.x + r.w <= from.x + 1e-4,
                (1, _) => r.x >= from.x + from.w - 1e-4,
                (_, -1) => r.y + r.h <= from.y + 1e-4,
                _ => r.y >= from.y + from.h - 1e-4,
            }
        }).min_by(|(_, a), (_, b)| {
            let d = |r: &Rect| ((r.x + r.w / 2. - cx).powi(2) + (r.y + r.h / 2. - cy).powi(2)).sqrt();
            d(a).total_cmp(&d(b))
        });
        if let Some((id, _)) = best { tab.focus = *id }
    }

    /// Sets the share of the active tab's split at `path` (from the root: false is the first
    /// child, true the second), as a border drag does.
    pub fn set_ratio(&mut self, path: &[bool], ratio: f32) {
        let mut node = &mut self.tab_mut().root;
        for &second in path {
            let Node::Split { first, second: s, .. } = node else { return };
            node = if second { s } else { first };
        }
        if let Node::Split { ratio: r, .. } = node { *r = ratio.clamp(0.1, 0.9) }
    }

    /// Grows (positive) or shrinks the focused pane's share along `dir`.
    pub fn resize(&mut self, dir: Dir, delta: f32) {
        let tab = self.tab_mut();
        let focus = tab.focus;
        tab.root.resize(focus, dir, delta);
    }
}

fn path() -> std::path::PathBuf {
    crate::store::state_dir().join("layout.json")
}

pub fn load() -> Layout {
    let mut layout: Layout = std::fs::read_to_string(path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    layout.drop_duplicates();
    layout
}

pub fn save(layout: &Layout) {
    let path = path();
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::to_string_pretty(layout).unwrap()).is_ok() {
        std::fs::rename(tmp, path).ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_the_way_that_leaves_panes_room() {
        let (w, h) = (crate::theme::PANE_MIN.0, crate::theme::PANE_MIN_HEIGHT.0);
        assert_eq!(fit(Dir::Right, 3. * w, 3. * h), Dir::Right);
        assert_eq!(fit(Dir::Right, 1.5 * w, 3. * h), Dir::Down);
        assert_eq!(fit(Dir::Down, 3. * w, 1.5 * h), Dir::Right);
        // Neither fits: as asked.
        assert_eq!(fit(Dir::Right, 1.5 * w, 1.5 * h), Dir::Right);
        assert_eq!(fit(Dir::Down, 1.5 * w, 1.5 * h), Dir::Down);
        // A chat beside another pane, each 1.5 minimum widths: its subagent goes under it.
        let mut l = Layout { area: (3. * w, 3. * h), ..Layout::default() };
        l.place(Content::Chat("a".into()));
        let b = l.place(Content::Chat("b".into()));
        l.split_beside(b, Dir::Right, Content::Empty);
        let Node::Split { dir: Dir::Right, second, .. } = &l.tab().root else { panic!() };
        assert!(matches!(**second, Node::Split { dir: Dir::Down, .. }));
    }

    #[test]
    fn splits_focus_resize_and_close_like_herdr() {
        let mut l = Layout::default();
        assert_eq!(l.place(Content::Chat("a".into())), 1);
        let right = l.place(Content::Chat("b".into()));
        assert_eq!(l.all().len(), 2);
        l.set(right, Content::Empty);
        let below = l.split(Dir::Down, Content::Empty);
        assert_eq!(l.tab().focus, below);
        l.focus_toward(-1., 0.);
        assert_eq!(l.tab().focus, 1);
        l.focus_toward(1., 0.);
        assert!(l.tab().focus == right || l.tab().focus == below);
        l.focus(below);
        l.focus_toward(0., -1.);
        assert_eq!(l.tab().focus, right);
        l.resize(Dir::Right, -0.1);
        let Node::Split { ratio, .. } = &l.tab().root else { panic!() };
        assert!((ratio - 0.4).abs() < 1e-6);
        l.close();
        let mut panes = Vec::new();
        l.tab().root.panes(&mut panes);
        assert_eq!(panes.iter().map(|p| p.0).collect::<Vec<_>>(), vec![1, below]);
        let saved: Layout = serde_json::from_str(&serde_json::to_string(&l).unwrap()).unwrap();
        assert_eq!(saved.all(), l.all());
        l.close();
        l.close();
        assert_eq!(l.all(), vec![(0, l.tab().focus, Content::Empty)]);
        // A blank tab takes the first task shown; another gets its own tab.
        l.show_task(Path::new("/w1"));
        assert_eq!(l.tabs.len(), 1);
        l.set(l.tab().focus, Content::Chat("a".into()));
        l.show_task(Path::new("/w2"));
        assert_eq!((l.tabs.len(), l.active), (2, 1));
        l.show_task(Path::new("/w1"));
        assert_eq!(l.active, 0);
        // A blank tab goes once another opens.
        l.close_tab();
        l.new_tab();
        l.new_tab();
        assert_eq!((l.tabs.len(), l.active), (2, 1));
        // A tab of its own has no task and stays when a task opens.
        l.set(l.tab().focus, Content::Terminal { address: "s".into(), owned: true, split: false });
        l.show_task(Path::new("/w3"));
        assert_eq!((l.tabs.len(), l.active, l.tabs[1].task.clone()), (3, 2, None));
    }

    #[test]
    fn a_terminal_shows_in_one_pane_whichever_pane_started_it() {
        let shell = |owned| Content::Terminal { address: "t1".into(), owned, split: false };
        let mut l = Layout::default();
        l.set(1, shell(true));
        // Opened again from the sidebar: found, not shown twice.
        assert_eq!(l.showing(&shell(false)), Some(1));
        // A layout.json that already shows it twice keeps the first pane, which still owns it.
        l.split(Dir::Right, shell(false));
        l.drop_duplicates();
        assert_eq!(l.all(), vec![(0, 1, shell(true))]);
        assert_eq!(l.tab().focus, 1);
    }

    #[test]
    fn an_ended_terminal_closes_its_pane_but_an_agent_split_can_stay() {
        let t = |address: &str, split| Content::Terminal { address: address.into(), owned: true, split };
        let mut l = Layout::default();
        l.set(1, Content::Chat("a".into()));
        l.split(Dir::Right, t("shell", false));
        l.split_beside(1, Dir::Down, t("agent", true));
        assert!(l.close_terminal("shell", true));
        assert_eq!(l.tab().focus, 1);
        assert!(!l.close_terminal("agent", true));
        assert!(l.close_terminal("agent", false));
        assert_eq!(l.all(), vec![(0, 1, Content::Chat("a".into()))]);
        // A tab's last pane empties; the tab stays.
        l.set(1, t("shell", false));
        l.close_terminal("shell", false);
        assert_eq!(l.all(), vec![(0, 1, Content::Empty)]);
    }

    /// A tree as text: `R(1,D(2,3))` is pane 1 left of 2 above 3.
    fn shape(n: &Node) -> String {
        match n {
            Node::Pane { id, .. } => id.to_string(),
            Node::Split { dir, first, second, .. } =>
                format!("{}({},{})", if *dir == Dir::Right { "R" } else { "D" }, shape(first), shape(second)),
        }
    }

    #[test]
    fn a_dragged_pane_swaps_or_lands_beside_another() {
        // 1 | (2 over 3), focus on 3.
        let three = || {
            let mut l = Layout::default();
            l.split(Dir::Right, Content::Chat("b".into()));
            l.split(Dir::Down, Content::Chat("c".into()));
            l
        };
        let mut l = three();
        assert_eq!(shape(&l.tab().root), "R(1,D(2,3))");
        assert!(l.move_pane(1, 3, Drop::Swap));
        assert_eq!(shape(&l.tab().root), "R(3,D(2,1))");
        assert_eq!(l.focused(), (1, Content::Empty));
        assert_eq!(l.all().iter().find(|p| p.1 == 3).unwrap().2, Content::Chat("c".into()));
        // Out of the nested split: 3's sibling 2 takes that split's place.
        for (drop, want) in [(Drop::Left, "R(R(3,1),2)"), (Drop::Right, "R(R(1,3),2)"),
                             (Drop::Top, "R(D(3,1),2)"), (Drop::Bottom, "R(D(1,3),2)")] {
            let mut l = three();
            assert!(l.move_pane(3, 1, drop));
            assert_eq!(shape(&l.tab().root), want, "{drop:?}");
            assert_eq!(l.tab().focus, 3);
        }
        // Onto its own sibling: the split closes and opens again the other way.
        let mut l = three();
        assert!(l.move_pane(3, 2, Drop::Left));
        assert_eq!(shape(&l.tab().root), "R(1,R(3,2))");
        assert!(!l.move_pane(3, 3, Drop::Top));
    }
}
