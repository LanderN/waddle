//! The main area as Herdr lays it out: tabs, each a tree of panes split right or down. A tab is a
//! Paseo workspace, named by its id. Saved in `layout.json` in Paddock's state folder
//! (see `store`) and restored at start.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Content {
    /// Nothing yet: a new tab, or a shell still starting.
    Empty,
    /// A Paseo agent's chat, by agent id.
    Chat(String),
    /// A Paseo terminal by id. `owned`: this pane started it, and closing the pane ends it.
    Terminal { id: String, owned: bool },
    /// The new-task form; saved as `Empty`.
    NewTask,
    /// The first message of a new agent in the tab's workspace; saved as `Empty`.
    NewAgent,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Dir {
    /// Side by side.
    Right,
    /// One above the other.
    Down,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Node {
    Pane { id: u64, content: Content },
    /// `ratio` is the first child's share.
    Split { dir: Dir, ratio: f32, first: Box<Node>, second: Box<Node> },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tab {
    /// The Paseo workspace the tab shows; empty for a tab that has none yet.
    #[serde(default)]
    pub workspace: String,
    pub root: Node,
    pub focus: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Layout {
    pub tabs: Vec<Tab>,
    pub active: usize,
    next_id: u64,
}

/// A pane's place in its tab, as fractions of the tab's area.
#[derive(Clone, Copy, Debug)]
pub struct Rect { pub x: f32, pub y: f32, pub w: f32, pub h: f32 }

impl Default for Layout {
    fn default() -> Self {
        Layout { tabs: vec![Tab { workspace: String::new(), root: Node::Pane { id: 1, content: Content::Empty }, focus: 1 }],
            active: 0, next_id: 2 }
    }
}

impl Tab {
    /// No workspace and nothing shown.
    fn blank(&self) -> bool {
        self.workspace.is_empty() && matches!(self.root, Node::Pane { content: Content::Empty, .. })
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

    fn clear_chats(&mut self) {
        match self {
            Node::Pane { content, .. } => if matches!(content, Content::Chat(_)) { *content = Content::Empty },
            Node::Split { first, second, .. } => { first.clear_chats(); second.clear_chats() }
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
        let id = self.next_id;
        self.next_id += 1;
        let tab = self.tab_mut();
        let focus = tab.focus;
        tab.root.split(focus, dir, Node::Pane { id, content });
        tab.focus = id;
        id
    }

    /// Opens a tab; a blank one it replaces closes.
    pub fn new_tab(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.tabs.retain(|t| !t.blank());
        self.tabs.push(Tab { workspace: String::new(), root: Node::Pane { id, content: Content::Empty }, focus: id });
        self.active = self.tabs.len() - 1;
        id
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
            tab.workspace.clear();
            return;
        }
        self.tabs.remove(self.active);
        self.active = self.active.min(self.tabs.len() - 1);
    }

    /// Shows the workspace's tab. Without one, the active tab takes the workspace when it has
    /// none and shows nothing; otherwise a new tab opens.
    pub fn show_workspace(&mut self, workspace: &str) {
        if let Some(i) = self.tabs.iter().position(|t| t.workspace == workspace) {
            self.active = i;
            return;
        }
        if !self.tab().blank() { self.new_tab(); }
        self.tab_mut().workspace = workspace.to_string();
    }

    /// Gives the active tab a workspace (a task it just created).
    pub fn set_workspace(&mut self, workspace: &str) {
        self.tab_mut().workspace = workspace.to_string();
    }

    /// Closes the tabs of a workspace that is gone. Another active tab stays active.
    pub fn drop_workspace(&mut self, workspace: &str) {
        let keep = self.tab().workspace != workspace;
        let mut i = 0;
        while i < self.tabs.len() {
            if self.tabs[i].workspace != workspace { i += 1; continue }
            if self.tabs.len() == 1 {
                self.active = 0;
                return self.close_tab();
            }
            self.tabs.remove(i);
            if keep && i < self.active { self.active -= 1 }
        }
        self.active = self.active.min(self.tabs.len() - 1);
    }

    pub fn goto_tab(&mut self, i: usize) {
        if i < self.tabs.len() { self.active = i }
    }

    pub fn step_tab(&mut self, by: isize) {
        let n = self.tabs.len() as isize;
        self.active = (self.active as isize + by).rem_euclid(n) as usize;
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
    let Some(saved) = std::fs::read_to_string(path()).ok().and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        else { return Layout::default() };
    let Ok(mut layout) = Layout::deserialize(&saved) else { return Layout::default() };
    // A tab saved without a workspace is from before Paddock used Paseo: its chats are hc sessions.
    for (tab, t) in layout.tabs.iter_mut().zip(saved["tabs"].as_array().into_iter().flatten()) {
        if t.get("workspace").is_none() { tab.root.clear_chats() }
    }
    layout
}

pub fn save(layout: &Layout) {
    let mut layout = layout.clone();
    for (_, pane, content) in layout.all() {
        if matches!(content, Content::NewTask | Content::NewAgent) { layout.set(pane, Content::Empty) }
    }
    let path = path();
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::to_string_pretty(&layout).unwrap()).is_ok() {
        std::fs::rename(tmp, path).ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_focus_resize_and_close_like_herdr() {
        let mut l = Layout::default();
        l.set(1, Content::Chat("a".into()));
        let right = l.split(Dir::Right, Content::Empty);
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
        assert_eq!(saved.all().len(), 2);
        l.close();
        l.close();
        assert_eq!(l.all(), vec![(0, l.tab().focus, Content::Empty)]);
        // An empty tab takes the first workspace shown; another gets its own tab.
        l.show_workspace("w1");
        assert_eq!(l.tabs.len(), 1);
        l.set(l.tab().focus, Content::Chat("a".into()));
        l.show_workspace("w2");
        assert_eq!((l.tabs.len(), l.active), (2, 1));
        l.show_workspace("w1");
        assert_eq!(l.active, 0);
        // A blank tab goes once another opens.
        l.new_tab();
        l.new_tab();
        assert_eq!((l.tabs.len(), l.active), (3, 2));
        l.drop_workspace("w1");
        assert_eq!(l.tabs.iter().map(|t| t.workspace.as_str()).collect::<Vec<_>>(), vec!["w2", ""]);
        assert_eq!(l.active, 1);
    }
}
