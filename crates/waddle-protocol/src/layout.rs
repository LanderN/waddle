//! The main area as Herdr lays it out: tabs, each a tree of panes split right or down. A tab is a
//! task's one view, named by its folder (`Session::task`). Pure data structure shared by server
//! and clients; persistence lives on the server.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The narrowest and shortest pane a new split leaves, in rems (at 16 px = 1 rem: 280 px × 200 px).
pub const PANE_MIN_REMS: f32 = 280.0 / 16.0;
pub const PANE_MIN_HEIGHT_REMS: f32 = 200.0 / 16.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Content {
    /// Nothing: a new tab or split, a shell still starting, or a pane whose chat was archived.
    /// A saved `Settings` or `Automations` pane, which older builds wrote, loads as this.
    #[serde(alias = "Automations", alias = "Settings")]
    Empty,
    /// A Waddle session's chat.
    Chat(String),
    /// A subagent's conversation, read-only: the session and its Agent call's id.
    Subagent { session: String, tool: String },
    /// A session's diff review pane (filtered to one turn, by `TurnSummary::id`, or the full
    /// session when `turn` is none).
    Review { session: String, #[serde(default)] turn: Option<String> },
    /// An hc terminal by address. `owned`: this pane started it, and closing the pane ends it.
    /// `split`: an agent's `waddle split`, which stays after its command exits.
    Terminal { address: String, owned: bool, #[serde(default)] split: bool },
    /// The owner's todo list.
    Todos,
}

impl Content {
    /// The same chat, review pane or terminal; a terminal is the same whichever pane started it,
    /// and a review pane is unique per session regardless of which turn it currently filters to.
    pub fn same(&self, other: &Content) -> bool {
        match (self, other) {
            (Content::Terminal { address: a, .. }, Content::Terminal { address: b, .. }) => a == b,
            (Content::Review { session: a, .. }, Content::Review { session: b, .. }) => a == b,
            (a, b) => a == b,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Dir {
    /// Side by side.
    Right,
    /// One above the other.
    Down,
}

/// Where a dragged pane lands on another: the centre swaps the two, an edge puts it beside the
/// other on that side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Drop {
    Swap,
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Node {
    Pane { id: u64, content: Content },
    /// `ratio` is the first child's share.
    Split { dir: Dir, ratio: f32, first: Box<Node>, second: Box<Node> },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tab {
    /// The task folder the tab shows; none for a tab opened before any task.
    #[serde(default)]
    pub task: Option<PathBuf>,
    pub root: Node,
    pub focus: u64,
    /// The panes folded by hand; a window folds more when they don't fit (see `fold::settle`).
    #[serde(default)]
    pub folded: BTreeSet<u64>,
    /// The panes marked "Keep open", which windows fold last.
    #[serde(default)]
    pub pinned: BTreeSet<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    pub tabs: Vec<Tab>,
    pub active: usize,
    next_id: u64,
    /// The turn the owner last looked at of each terminal that is not a session, by address.
    #[serde(default)]
    pub seen: HashMap<String, u64>,
    /// The task of each terminal `waddle split` opened from a task's chat, by address.
    #[serde(default)]
    pub split_tasks: HashMap<String, PathBuf>,
    /// The main area's width and height in rems, as last drawn; new splits fit in it.
    #[serde(skip)]
    pub area: (f32, f32),
}

/// The direction to split a pane `w` × `h` rems in when `dir` is asked for: `dir`, unless its two
/// halves would be narrower than `PANE_MIN_REMS` (shorter than `PANE_MIN_HEIGHT_REMS` for a split
/// down) and the other direction's would not.
pub fn fit(dir: Dir, w: f32, h: f32) -> Dir {
    let fits = |d| match d {
        Dir::Right => w / 2. >= PANE_MIN_REMS,
        Dir::Down => h / 2. >= PANE_MIN_HEIGHT_REMS,
    };
    let other = match dir { Dir::Right => Dir::Down, Dir::Down => Dir::Right };
    if !fits(dir) && fits(other) { other } else { dir }
}

/// A pane's place in its tab: fractions of the tab's area here, rems in `fold`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Default for Layout {
    fn default() -> Self {
        Layout {
            tabs: vec![Tab::empty(1)],
            active: 0,
            next_id: 2,
            seen: Default::default(),
            split_tasks: Default::default(),
            area: (0., 0.),
        }
    }
}

impl Tab {
    fn empty(pane: u64) -> Tab {
        Tab { task: None, root: Node::Pane { id: pane, content: Content::Empty }, focus: pane, folded: BTreeSet::new(), pinned: BTreeSet::new() }
    }

    /// The first pane not folded by hand, else the first.
    fn first(&self) -> u64 {
        let mut panes = Vec::new();
        self.root.panes(&mut panes);
        panes.iter().find(|p| !self.folded.contains(&p.0)).unwrap_or(&panes[0]).0
    }

    fn focus(&mut self, pane: u64) {
        self.focus = pane;
        self.folded.remove(&pane);
    }

    /// No task and nothing shown.
    pub fn blank(&self) -> bool {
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

    /// Whether every split leaves both its halves at least `PANE_MIN_REMS` × `PANE_MIN_HEIGHT_REMS`
    /// when the tree is drawn `w` × `h` rems. Each split counts as halving its space, as in `fit`,
    /// so dragging a border never changes the answer.
    pub fn fits(&self, w: f32, h: f32) -> bool {
        let Node::Split { dir, first, second, .. } = self else { return true };
        let (w, h) = match dir {
            Dir::Right => (w / 2., h),
            Dir::Down => (w, h / 2.),
        };
        w >= PANE_MIN_REMS && h >= PANE_MIN_HEIGHT_REMS && first.fits(w, h) && second.fits(w, h)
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

    pub fn contains(&self, pane: u64) -> bool {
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

    /// The columns beside `pane`: the largest parts without it whose first split, if any, is down.
    fn columns(&mut self, pane: u64) -> Vec<&mut Node> {
        if !matches!(self, Node::Split { dir: Dir::Right, .. }) && !self.contains(pane) { return vec![self] }
        let Node::Split { first, second, .. } = self else { return vec![] };
        let mut columns = first.columns(pane);
        columns.append(&mut second.columns(pane));
        columns
    }

    /// How many terminals `waddle split` opened it shows.
    fn agent_splits(&self) -> usize {
        let mut panes = Vec::new();
        self.panes(&mut panes);
        panes.iter().filter(|p| matches!(p.1, Content::Terminal { split: true, .. })).count()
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

    /// Sets the ratio of the split at `path` (false: the first child, true: the second).
    pub(crate) fn set_ratio(&mut self, path: &[bool], ratio: f32) {
        match (self, path) {
            (Node::Split { ratio: r, .. }, []) => *r = ratio.clamp(0.1, 0.9),
            (Node::Split { first, second, .. }, [to_second, rest @ ..]) => if *to_second { second } else { first }.set_ratio(rest, ratio),
            (Node::Pane { .. }, _) => {}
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

    /// The pane, in any tab, that shows this chat or terminal.
    pub fn showing(&self, content: &Content) -> Option<u64> {
        self.all().into_iter().find(|p| p.2.same(content)).map(|p| p.1)
    }

    /// The panes of the tab with `chat`'s pane, else of `task`'s tab, from left to right and top to
    /// bottom, each with its side of that pane: "this chat", "left", "right", "above" or "below";
    /// "-" without one.
    pub fn around(&self, chat: &str, task: &Path) -> Vec<(&'static str, Content)> {
        let chat = self.showing(&Content::Chat(chat.to_string()));
        let tab = self.tabs.iter().find(|t| match chat {
            Some(pane) => t.root.contains(pane),
            None => t.task.as_deref() == Some(task),
        });
        let Some(tab) = tab else { return vec![] };
        let (mut panes, mut rects) = (vec![], vec![]);
        tab.root.panes(&mut panes);
        tab.root.rects(Rect { x: 0., y: 0., w: 1., h: 1. }, &mut rects);
        let own = rects.iter().find(|r| Some(r.0) == chat).map(|r| r.1);
        let side = |r: Rect| match own {
            None => "-",
            Some(o) if r == o => "this chat",
            Some(o) if r.x > o.x + o.w - 1e-3 => "right",
            Some(o) if r.x + r.w < o.x + 1e-3 => "left",
            Some(o) if r.y < o.y => "above",
            Some(_) => "below",
        };
        let mut out: Vec<(Rect, Content)> = rects.into_iter().zip(panes).map(|(r, p)| (r.1, p.1)).collect();
        out.sort_by(|(a, _), (b, _)| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
        out.into_iter().map(|(r, content)| (side(r), content)).collect()
    }

    /// Closes each pane that repeats what an earlier pane shows.
    pub fn drop_duplicates(&mut self) {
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

    fn remove(&mut self, pane: u64) {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.root.contains(pane)) else { return };
        if tab.root.remove(pane) {
            if tab.focus == pane { tab.focus = tab.first() }
        } else {
            tab.root = Node::Pane { id: pane, content: Content::Empty };
        }
    }

    /// The terminal's program ended: its pane closes, unless it is an agent's split and `keep_split`.
    pub fn close_terminal(&mut self, address: &str, keep_split: bool) -> bool {
        let closing: Vec<u64> = self.all().into_iter()
            .filter(|p| matches!(&p.2, Content::Terminal { address: a, split, .. } if a == address && !(keep_split && *split)))
            .map(|p| p.1).collect();
        for &pane in &closing { self.remove(pane) }
        !closing.is_empty()
    }

    /// Shows `content` in the pane showing terminal `old`, in its place; false when none does.
    pub fn replace_terminal(&mut self, old: &str, content: Content) -> bool {
        let shown = Content::Terminal { address: old.to_string(), owned: false, split: false };
        let Some(pane) = self.showing(&shown) else { return false };
        self.set(pane, content);
        true
    }

    pub fn set(&mut self, pane: u64, content: Content) {
        for t in &mut self.tabs {
            if let Some(c) = t.root.content_mut(pane) { *c = content; return }
        }
    }

    /// Focuses a pane in whichever tab holds it, and opens it when folded.
    pub fn focus(&mut self, pane: u64) {
        self.show(pane);
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.root.contains(pane)) { tab.folded.remove(&pane); }
    }

    /// Moves the focus to a pane without opening it, for tab view, where folds do not apply.
    pub fn show(&mut self, pane: u64) {
        if let Some(i) = self.tabs.iter().position(|t| t.root.contains(pane)) {
            self.active = i;
            self.tabs[i].focus = pane;
        }
    }

    pub fn fold(&mut self, pane: u64) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.root.contains(pane)) { tab.folded.insert(pane); }
    }

    pub fn pin(&mut self, pane: u64, on: bool) {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.root.contains(pane)) else { return };
        if on { tab.pinned.insert(pane); } else { tab.pinned.remove(&pane); }
    }

    /// Forgets the folds and pins of panes that are gone, and the fold of a tab's only pane.
    pub fn prune_folds(&mut self) {
        for tab in &mut self.tabs {
            let root = &tab.root;
            tab.folded.retain(|&p| matches!(root, Node::Split { .. }) && root.contains(p));
            tab.pinned.retain(|&p| root.contains(p));
        }
    }

    /// Splits the focused pane; the new pane takes the focus. Returns its id.
    pub fn split(&mut self, dir: Dir, content: Content) -> u64 {
        let id = self.split_beside(self.tab().focus, dir, content);
        self.tab_mut().focus(id);
        id
    }

    /// Puts `content` in the focused pane when it shows nothing, else in a new pane right of it.
    pub fn place(&mut self, content: Content) -> u64 {
        match self.focused() {
            (pane, Content::Empty) => { self.set(pane, content); pane }
            _ => self.split(Dir::Right, content),
        }
    }

    /// Moves `pane` onto `target` in the active tab, keeping the focus on it.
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
        tab.focus(pane);
        true
    }

    /// Takes a client's main area for new splits; none keeps the last one (see `LayoutOp`).
    pub fn set_area(&mut self, area: Option<(f32, f32)>) {
        if let Some(area) = area { self.area = area }
    }

    /// Splits a pane in whichever tab holds it along `dir`, leaving the focus alone.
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

    /// Puts an agent's terminal on top of the column beside `pane` with the most of them, else right
    /// of `pane`, leaving the focus alone.
    pub fn stack_beside(&mut self, pane: u64, content: Content) -> u64 {
        let tab = self.tabs.iter_mut().find(|t| t.root.contains(pane));
        let column = tab.and_then(|t| t.root.columns(pane).into_iter().filter(|c| c.agent_splits() > 0).max_by_key(|c| c.agent_splits()));
        let Some(column) = column else { return self.split_beside(pane, Dir::Right, content) };
        let id = self.next_id;
        self.next_id += 1;
        let below = std::mem::replace(column, Node::Pane { id: 0, content: Content::Empty });
        *column = Node::Split { dir: Dir::Down, ratio: 0.5, first: Box::new(Node::Pane { id, content }), second: Box::new(below) };
        id
    }

    pub fn task_focus(&self, task: &Path) -> Option<u64> {
        self.tabs.iter().find(|t| t.task.as_deref() == Some(task)).map(|t| t.focus)
    }

    pub fn new_tab(&mut self) {
        let id = self.next_id;
        self.next_id += 1;
        self.tabs.retain(|t| !t.blank());
        self.tabs.push(Tab::empty(id));
        self.active = self.tabs.len() - 1;
    }

    pub fn close(&mut self) {
        let tab = self.tab_mut();
        let focus = tab.focus;
        if tab.root.remove(focus) {
            tab.focus = tab.first();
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

    /// Drops tabs for which `keep` returns false (leaving one empty tab if none remain),
    /// keeping `active` aligned. Returns true if any tab was removed.
    pub fn retain_tabs(&mut self, mut keep: impl FnMut(&Tab) -> bool) -> bool {
        let before = self.tabs.len();
        let mut active = self.active;
        let mut i = 0;
        self.tabs.retain(|t| {
            let ok = keep(t);
            if !ok && i < active {
                active = active.saturating_sub(1);
            }
            i += 1;
            ok
        });
        if self.tabs.is_empty() {
            let id = self.next_id;
            self.next_id += 1;
            self.tabs.push(Tab::empty(id));
            self.active = 0;
            return before > 0;
        }
        self.active = active.min(self.tabs.len() - 1);
        self.tabs.len() != before
    }

    /// Drops blank tabs when at least one non-blank tab exists, keeping `active` aligned.
    pub fn drop_blank_tabs(&mut self) {
        if self.tabs.len() <= 1 || !self.tabs.iter().any(|t| !t.blank()) {
            return;
        }
        let mut active = self.active;
        let mut i = 0;
        self.tabs.retain(|t| {
            let keep = !t.blank();
            if !keep && i < active {
                active -= 1;
            }
            i += 1;
            keep
        });
        self.active = active.min(self.tabs.len() - 1);
    }

    pub fn show_task(&mut self, task: &Path) {
        if let Some(i) = self.tabs.iter().position(|t| t.task.as_deref() == Some(task)) {
            self.active = i;
            return;
        }
        if !self.tab().blank() { self.new_tab(); }
        self.tab_mut().task = Some(task.to_path_buf());
    }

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
        if let Some((id, _)) = best { tab.focus(*id) }
    }

    pub fn set_ratio(&mut self, path: &[bool], ratio: f32) {
        self.tab_mut().root.set_ratio(path, ratio);
    }

    pub fn resize(&mut self, dir: Dir, delta: f32) {
        let tab = self.tab_mut();
        let focus = tab.focus;
        tab.root.resize(focus, dir, delta);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_the_way_that_leaves_panes_room() {
        let (w, h) = (PANE_MIN_REMS, PANE_MIN_HEIGHT_REMS);
        assert_eq!(fit(Dir::Right, 3. * w, 3. * h), Dir::Right);
        assert_eq!(fit(Dir::Right, 1.5 * w, 3. * h), Dir::Down);
        assert_eq!(fit(Dir::Down, 3. * w, 1.5 * h), Dir::Right);
        assert_eq!(fit(Dir::Right, 1.5 * w, 1.5 * h), Dir::Right);
        assert_eq!(fit(Dir::Down, 1.5 * w, 1.5 * h), Dir::Down);
        let mut l = Layout { area: (3. * w, 3. * h), ..Layout::default() };
        l.set_area(None);
        l.place(Content::Chat("a".into()));
        let b = l.place(Content::Chat("b".into()));
        l.split_beside(b, Dir::Right, Content::Empty);
        let Node::Split { dir: Dir::Right, second, .. } = &l.tab().root else { panic!() };
        assert!(matches!(**second, Node::Split { dir: Dir::Down, .. }));
    }

    #[test]
    fn an_agents_terminals_stack_in_one_column_the_newest_on_top() {
        let term = |n: &str| Content::Terminal { address: n.into(), owned: true, split: true };
        let mut l = Layout { area: (1000., 1000.), ..Layout::default() };
        let chat = l.place(Content::Chat("a".into()));
        let own = l.split(Dir::Right, Content::Terminal { address: "own".into(), owned: true, split: false });
        let first = l.stack_beside(chat, term("t1"));
        let second = l.stack_beside(chat, term("t2"));
        let third = l.stack_beside(chat, term("t3"));
        let mut rects = Vec::new();
        l.tab().root.rects(Rect { x: 0., y: 0., w: 1., h: 1. }, &mut rects);
        assert_eq!(rects.iter().map(|r| r.0).collect::<Vec<_>>(), [chat, third, second, first, own]);
        assert!(rects[1..4].iter().all(|r| (r.1.x, r.1.w) == (0.25, 0.25)));
        let below = l.split_beside(chat, Dir::Down, Content::Todos);
        let around = l.around("a", Path::new("/t"));
        assert_eq!(around.iter().map(|p| p.0).collect::<Vec<_>>(), ["this chat", "below", "right", "right", "right", "right"]);
        assert!(around[2].1.same(&term("t3")));
        l.remove(below);
        // Under the chat, where a narrow window puts the first one, they stack below it.
        let mut l = Layout::default();
        let chat = l.place(Content::Chat("a".into()));
        let first = l.split_beside(chat, Dir::Down, term("t1"));
        let second = l.stack_beside(chat, term("t2"));
        assert_eq!(l.all().into_iter().map(|p| p.1).collect::<Vec<_>>(), [chat, second, first]);
    }

    #[test]
    fn old_settings_and_automations_panes_load_empty() {
        let json = r#"{"tabs":[{"root":{"Split":{"dir":"Right","ratio":0.5,
            "first":{"Pane":{"id":1,"content":"Settings"}},"second":{"Pane":{"id":2,"content":"Automations"}}}},"focus":1}],"active":0,"next_id":3}"#;
        let l: Layout = serde_json::from_str(json).unwrap();
        assert_eq!(l.all().into_iter().map(|p| p.2).collect::<Vec<_>>(), [Content::Empty, Content::Empty]);
        assert!(l.tab().folded.is_empty() && l.tab().pinned.is_empty());
    }

    #[test]
    fn focusing_opens_a_folded_pane_and_closing_one_forgets_it() {
        let mut l = Layout::default();
        l.place(Content::Chat("a".into()));
        let b = l.split(Dir::Right, Content::Todos);
        let c = l.split(Dir::Right, Content::Empty);
        for pane in [1, b] { l.fold(pane) }
        l.pin(c, true);
        let mut l: Layout = serde_json::from_str(&serde_json::to_string(&l).unwrap()).unwrap();
        l.focus_toward(-1., 0.);
        assert_eq!((l.tab().focus, &l.tab().folded), (b, &BTreeSet::from([1])));
        l.show(1);
        assert!(l.tab().folded.contains(&1));
        l.focus(c);
        l.close();
        assert_eq!(l.tab().focus, b, "the first open pane");
        l.close();
        l.prune_folds();
        assert!(l.tab().folded.is_empty() && l.tab().pinned.is_empty());
    }

    #[test]
    fn fits_when_every_split_leaves_both_halves_the_minimum() {
        let pane = |id| Node::Pane { id, content: Content::Empty };
        let split = |dir, ratio, a, b| Node::Split { dir, ratio, first: Box::new(a), second: Box::new(b) };
        // chat | (terminal / subagent)
        let tree = split(Dir::Right, 0.5, pane(1), split(Dir::Down, 0.5, pane(2), pane(3)));
        let rems = |px: f32| px / 16.;
        assert!(tree.fits(rems(1600.), rems(900.)));
        assert!(!tree.fits(rems(390.), rems(780.)), "phone portrait: halves narrower than 280 px");
        assert!(!tree.fits(rems(844.), rems(360.)), "phone landscape: the split down leaves 180 px");
        assert!(split(Dir::Right, 0.1, pane(1), pane(2)).fits(rems(1600.), rems(900.)), "a dragged border counts as halving");
        assert!(pane(1).fits(rems(100.), rems(100.)));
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
        assert_eq!(l.all().len(), 2);
    }

    #[test]
    fn a_terminal_takes_over_another_terminals_pane_in_place() {
        let term = |a: &str| Content::Terminal { address: a.into(), owned: true, split: true };
        let mut l = Layout::default();
        let chat = l.place(Content::Chat("a".into()));
        l.split_beside(chat, Dir::Right, term("t1"));
        l.resize(Dir::Right, 0.1);
        let before = l.tab().root.clone();
        assert!(l.replace_terminal("t1", term("t2")));
        let Node::Split { first, second, ratio, .. } = &l.tab().root else { panic!() };
        let Node::Split { ratio: was, first: was_first, .. } = &before else { panic!() };
        assert_eq!((ratio, first), (was, was_first));
        assert!(matches!(&**second, Node::Pane { content, .. } if *content == term("t2")));
        assert!(!l.replace_terminal("t1", term("t3")));
    }

    #[test]
    fn drop_blank_tabs_removes_empty_untasked_tabs_and_preserves_active() {
        let mut l = Layout::default();
        let a = Content::Chat("a".into());
        let b = Content::Chat("b".into());
        l.place(a.clone());
        l.show_task(Path::new("/tasks/one"));
        l.place(b.clone());
        assert_eq!(l.tabs.len(), 2);
        assert_eq!(l.active, 1);

        let pane_a = l.showing(&a).unwrap();
        l.set(pane_a, Content::Empty);
        l.drop_blank_tabs();
        assert_eq!(l.tabs.len(), 1);
        assert_eq!(l.active, 0);
        assert_eq!(l.tab().task.as_deref(), Some(Path::new("/tasks/one")));
    }

    #[test]
    fn retain_tabs_drops_matching_tabs_and_keeps_active_aligned() {
        let mut l = Layout::default();
        l.show_task(Path::new("peer:/tasks/a"));
        l.place(Content::Chat("a".into()));
        l.show_task(Path::new("/tasks/local"));
        l.place(Content::Chat("b".into()));
        assert_eq!(l.tabs.len(), 2);
        assert_eq!(l.active, 1);

        assert!(l.retain_tabs(|t| t.task.as_deref() != Some(Path::new("peer:/tasks/a"))));
        assert_eq!(l.tabs.len(), 1);
        assert_eq!(l.active, 0);
        assert_eq!(l.tab().task.as_deref(), Some(Path::new("/tasks/local")));

        assert!(l.retain_tabs(|_| false));
        assert_eq!(l.tabs.len(), 1);
        assert!(l.tab().blank());
    }
}
