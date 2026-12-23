//! Accordion panes in this window: which panes it folded for lack of room, the order panes were
//! last used in, and how panes move to a new place (`waddle_protocol::fold` finds the places) and
//! along with the sidebar.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use gpui_kit::*;
use waddle_protocol::fold::{self, Divider, Form, Placement, Rules};
use waddle_protocol::layout::{Layout, Node, Rect};
use waddle_protocol::wire::LayoutOp;

use super::Waddle;
use crate::actions::Act;
use crate::motion::{PLACE, Run};
use crate::theme;

/// A tab's area and its panes.
type Drawn = ((f32, f32), Vec<u64>);

#[derive(Default)]
pub(super) struct Folds {
    /// Every pane by last use, the latest first.
    used: Vec<u64>,
    /// The panes this window folded for lack of room.
    auto: HashSet<u64>,
    /// The size and panes each tab was last drawn with, by task: more room or a pane fewer lets
    /// `auto` panes open again.
    drawn: HashMap<Option<PathBuf>, Drawn>,
    /// The places last drawn, the tab's one pane or its zoomed one included.
    places: Vec<(u64, Form)>,
    alone: bool,
    moves: HashMap<u64, Move>,
    /// Runs while `moves` and `sidebar` do.
    run: Run,
    /// How far the sidebar was and will be open, from 0 to 1.
    sidebar: (f32, f32),
}

/// Where a pane is drawn, and its arrow's angle in degrees from pointing down.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Pose {
    pub rect: Rect,
    pub arrow: f32,
}

#[derive(Clone, Copy)]
struct Move {
    from: Pose,
    to: Pose,
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

impl Move {
    fn at(&self, t: f32) -> Pose {
        let (a, b) = (self.from, self.to);
        let mix = |a: f32, b: f32| mix(a, b, t);
        Pose {
            rect: Rect { x: mix(a.rect.x, b.rect.x), y: mix(a.rect.y, b.rect.y), w: mix(a.rect.w, b.rect.w), h: mix(a.rect.h, b.rect.h) },
            arrow: mix(a.arrow, b.arrow),
        }
    }
}

impl Folds {
    /// Takes in a new layout: forgets panes that are gone. A new pane counts as used just before
    /// the focused one, so one an agent splits off doesn't fold right away.
    pub fn sync(&mut self, layout: &Layout) {
        let panes: Vec<u64> = layout.all().into_iter().map(|p| p.1).collect();
        self.used.retain(|p| panes.contains(p));
        self.auto.retain(|p| panes.contains(p));
        self.drawn.retain(|task, _| layout.tabs.iter().any(|t| &t.task == task));
        for &pane in panes.iter().rev().filter(|p| !self.used.contains(p)).collect::<Vec<_>>() {
            self.used.insert(self.used.len().min(1), pane);
        }
    }

    /// Where the panes go after `placement`, and whether they are still moving there. They move
    /// when a pane folds, opens, comes, goes or changes places; otherwise (a dragged divider, a
    /// resized window) they are there at once.
    fn step(&mut self, placement: &Placement, alone: bool, still: bool) -> (HashMap<u64, Pose>, bool) {
        let places: Vec<_> = placement.panes.iter().map(|p| (p.pane, p.form)).collect();
        let t = self.run.at(PLACE);
        let restart = places != self.places && alone == self.alone;
        let snap = still || alone != self.alone || t.is_none();
        let t = t.unwrap_or(1.);
        self.moves = placement.panes.iter().map(|p| {
            let arrow = match p.form { Form::Open { in_row: true } => 90., Form::Open { .. } => 0., Form::Bar | Form::Strip => -90. };
            let to = Pose { rect: p.rect, arrow };
            let from = match self.moves.get(&p.pane) {
                Some(m) if restart && !still => m.at(t),
                Some(m) if !snap => m.from,
                _ => to,
            };
            (p.pane, Move { from, to })
        }).collect();
        if restart || snap {
            self.sidebar.0 = mix(self.sidebar.0, self.sidebar.1, if snap { 1. } else { t });
            if self.moves.values().any(|m| m.from != m.to) { self.run.start() } else { self.run.stop() }
        }
        (self.places, self.alone) = (places, alone);
        let t = if restart { 0. } else { t };
        (self.moves.iter().map(|(&pane, m)| (pane, m.at(t))).collect(), self.run.at(PLACE).is_some())
    }

    /// The sidebar, `width` rems wide, opens beside the panes or closes: it and the panes, whose area
    /// changes at once, move from where they are.
    pub fn slide(&mut self, open: bool, width: f32) {
        let t = self.run.at(PLACE).unwrap_or(1.);
        self.sidebar = (self.sidebar(!open), f32::from(open));
        for m in self.moves.values_mut() {
            m.from = m.at(t);
            m.from.rect.x += if open { -width } else { width };
        }
        self.run.start();
    }

    /// How far the sidebar, which is `open` or closed, is open now.
    pub fn sidebar(&self, open: bool) -> f32 {
        let to = f32::from(open);
        match self.run.at(PLACE) {
            Some(t) if self.sidebar.1 == to => mix(self.sidebar.0, to, t),
            _ => to,
        }
    }
}

/// A folded pane's thickness: a header's height.
pub(super) fn bar(touch: bool) -> f32 {
    if touch { theme::TOUCH.0 } else { theme::ROW.0 }
}

impl Waddle {
    /// Places the active tab's panes, or `root` alone, in `area` rems; the poses are where to draw
    /// them now, and the last value whether they still move.
    pub(super) fn place_panes(&mut self, root: &Node, alone: bool, area: (f32, f32), cx: &App) -> (Placement, HashMap<u64, Pose>, bool) {
        let tab = self.layout.tab();
        let folds = &mut self.folds;
        folds.used.retain(|p| *p != tab.focus);
        folds.used.insert(0, tab.focus);
        folds.auto.remove(&tab.focus);
        let rules = Rules { area, gap: theme::PANE_GAP.0, bar: bar(crate::platform::is_touch(cx)), used: &folds.used, pinned: &tab.pinned };
        let placement = if alone {
            fold::settle(root, rules, &Default::default(), &mut HashSet::new(), false)
        } else {
            let mut panes = Vec::new();
            root.panes(&mut panes);
            let panes: Vec<u64> = panes.into_iter().map(|p| p.0).collect();
            let roomier = folds.drawn.get(&tab.task).is_none_or(|(had, before)| {
                area.0 > had.0 || area.1 > had.1 || before.iter().any(|p| !panes.contains(p))
            });
            folds.drawn.insert(tab.task.clone(), (area, panes));
            fold::settle(root, rules, &tab.folded, &mut folds.auto, roomier)
        };
        let (poses, moving) = self.folds.step(&placement, alone, cx.reduce_motion());
        (placement, poses, moving)
    }

    /// The ratio for the split at `path` that brings its divider to `at` rems.
    pub(super) fn divider_ratio(&self, placement: &Placement, divider: &Divider, area: (f32, f32), at: f32, cx: &App) -> f32 {
        let tab = self.layout.tab();
        let rules = Rules { area, gap: theme::PANE_GAP.0, bar: bar(crate::platform::is_touch(cx)), used: &self.folds.used, pinned: &tab.pinned };
        fold::ratio_at(&tab.root, rules, placement, divider, at)
    }

    /// Whether `pane` can fold: not in tab view, zoomed, or as its tab's only pane.
    pub(super) fn foldable(&self, pane: u64) -> bool {
        !self.tabbed && self.zoomed != Some(pane) && matches!(self.layout.tab().root, Node::Split { .. })
    }

    fn is_folded(&self, pane: u64) -> bool {
        self.layout.tab().folded.contains(&pane) || self.folds.auto.contains(&pane)
    }

    /// Folds `pane`, moving the focus from it to the open pane used last, or opens and focuses it.
    pub(super) fn toggle_fold(&mut self, pane: u64, window: &mut Window, cx: &mut Context<Self>) {
        if !self.foldable(pane) { return }
        if self.is_folded(pane) { return self.focus_on(pane, window, cx) }
        let root = &self.layout.tab().root;
        let next = self.folds.used.iter().copied().find(|&p| p != pane && root.contains(p) && !self.is_folded(p));
        let focus = next.filter(|_| self.layout.tab().focus == pane);
        self.send_layout(LayoutOp::Fold { pane, focus });
    }

    /// The fold and "Keep open" actions of `pane`'s menus.
    pub(super) fn fold_acts(&self, pane: u64) -> Vec<Act> {
        if !self.foldable(pane) { return vec![] }
        vec![
            if self.is_folded(pane) { Act::OpenPane } else { Act::FoldPane },
            if self.layout.tab().pinned.contains(&pane) { Act::LetFold } else { Act::KeepOpen },
        ]
    }
}
