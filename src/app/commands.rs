//! Carrying out actions (`actions`) on what they target, the menus that list them with their key
//! hints, and the picker overlay: the command palette and the theme picker.

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{Closing, Paddock};
use crate::actions::{self, Act};
use crate::agent::Agent;
use crate::layout::Dir;
use crate::theme;

/// What an action applies to.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// The focused pane, and the chat or task it shows.
    Focused,
    /// A pane, which takes the focus first.
    Pane(u64),
    Session(String),
    /// A bot by name, which may not have a session yet.
    Bot(String),
    Task(PathBuf),
    /// A terminal, and the task it belongs to.
    Terminal(String, Option<PathBuf>),
}

/// A menu: actions on targets, `None` for a separator.
pub type MenuItems = Vec<Option<(Act, Target)>>;

/// Fills a gpui-component menu with the items, each with its key hint on the right.
pub fn fill_menu(mut menu: PopupMenu, app: &WeakEntity<Paddock>, items: &MenuItems) -> PopupMenu {
    for item in items {
        let Some((act, target)) = item else { menu = menu.separator(); continue };
        let (act, target, app) = (*act, target.clone(), app.clone());
        let action = actions::action(act);
        let hint = action.key.map(actions::hint);
        menu = menu.item(PopupMenuItem::element(move |_, _| item_row(action.label, hint.clone()))
            .on_click(move |_, window, cx| { app.update(cx, |this, cx| this.run(act, target.clone(), window, cx)).ok(); }));
    }
    menu
}

/// A menu's row content: the label, and the key right-aligned (see `hint`). The menu item around
/// it is gpui-kit's, with the same hover and selected background as `list_row`.
fn item_row(label: impl Into<SharedString>, key: Option<String>) -> Div {
    div().w_full().h(theme::ROW).px(theme::MENU_ROW_PAD_X).flex().items_center().justify_between().gap(theme::HINT_GAP)
        .child(div().min_w_0().truncate().text_color(theme::text()).child(label.into()))
        .when_some(key, |d, h| d.child(hint(h)))
}

/// The row every list shares (sidebar, palette, theme picker; menus match it): its padding,
/// rounding, and the selected and hovered background. Rows never shrink, so a scrolling list
/// keeps their height.
pub(super) fn list_row(id: impl Into<ElementId>, on: bool) -> Stateful<Div> {
    lit_row(id, on, theme::selected())
}

/// A list row whose hover and selected background is `lit`.
pub(super) fn lit_row(id: impl Into<ElementId>, on: bool, lit: Hsla) -> Stateful<Div> {
    div().id(id).flex_none().px(theme::ROW_PAD_X).rounded(theme::RADIUS).flex().gap(theme::ICON_GAP).cursor_pointer()
        .when(on, |d| d.bg(lit)).hover(|s| s.bg(lit))
}

/// A key as a row shows it: right-aligned, muted.
pub(super) fn hint(key: impl Into<SharedString>) -> Div {
    div().flex_none().text_size(theme::TEXT_NOTE).text_color(theme::faint()).child(key.into())
}

#[derive(Clone, Copy, PartialEq)]
pub enum PickerKind { Palette, Themes }

pub struct Picker {
    kind: PickerKind,
    query: Entity<InputState>,
    selected: usize,
    _sub: Subscription,
}

/// One row of the picker.
#[derive(Clone)]
struct Pick {
    label: String,
    hint: Option<String>,
    run: PickRun,
}

#[derive(Clone)]
enum PickRun { Act(Act), Theme(String) }

impl Paddock {
    /// The actions on a session: interrupt while it works, End or Resume, and a
    /// bot's MEMORY.md. Closing a chat's pane archives it (see `Paddock::close`).
    pub(super) fn session_acts(&self, id: &str) -> Vec<Act> {
        let Some(s) = self.session(id) else { return vec![] };
        let mut acts = vec![];
        if self.word(id) == "working" { acts.push(Act::Interrupt) }
        if self.live_or_starting(id) { acts.push(Act::End) }
        else if self.has_transcript(s) { acts.push(Act::Resume) }
        if s.bot.is_some() { acts.push(Act::OpenMemory) }
        acts
    }

    /// Runs an action on its target.
    pub fn run(&mut self, act: Act, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        if let Target::Pane(id) = target
            && self.layout.tab().focus != id {
                self.layout.focus(id);
                self.sync(window, cx);
            }
        let session = match &target {
            Target::Session(id) => Some(id.clone()),
            Target::Bot(name) => self.sessions.iter().rev().find(|s| s.bot.as_deref() == Some(name) && !s.archived).map(|s| s.id.clone()),
            Target::Focused | Target::Pane(_) => self.selected(),
            _ => None,
        };
        let task = match &target { Target::Task(t) => Some(t.clone()), _ => self.tab_task() };
        let focus = |this: &mut Self, dx: f32, dy: f32, window: &mut Window, cx: &mut Context<Self>| {
            this.layout.focus_toward(dx, dy);
            this.sync(window, cx);
        };
        match act {
            Act::NewTask => self.new_task(window, cx),
            Act::NewBot => self.adding_bot(true, window, cx),
            Act::Palette => self.toggle_picker(PickerKind::Palette, window, cx),
            Act::Themes => self.toggle_picker(PickerKind::Themes, window, cx),
            Act::ZoomIn | Act::ZoomOut | Act::ZoomReset => {
                let scale = match act { Act::ZoomIn => theme::scale() + 0.1, Act::ZoomOut => theme::scale() - 0.1, _ => 1. };
                if let Err(e) = theme::set_scale(scale, cx) { self.error = Some(format!("settings: {e}")) }
            }
            Act::SplitRight => self.split(Dir::Right, window, cx),
            Act::ShellTab => self.shell_tab(window, cx),
            Act::SplitDown => self.split(Dir::Down, window, cx),
            Act::ChooseChat | Act::ChooseAntigravity | Act::ChooseTerminal => if let (pane, crate::layout::Content::Empty) = self.layout.focused() {
                let agent = match act {
                    Act::ChooseChat => Some(Agent::Claude),
                    Act::ChooseAntigravity => Some(Agent::Antigravity),
                    _ => None,
                };
                self.choose(pane, agent, window, cx)
            },
            Act::ClosePane => self.close(Closing::Pane, false, window, cx),
            Act::ZoomPane => {
                let focus = self.layout.tab().focus;
                self.zoomed = if self.zoomed == Some(focus) { None } else { Some(focus) };
            }
            Act::ToggleSidebar => self.toggle_sidebar(window),
            Act::FocusLeft => focus(self, -1., 0., window, cx),
            Act::FocusRight => focus(self, 1., 0., window, cx),
            Act::FocusUp => focus(self, 0., -1., window, cx),
            Act::FocusDown => focus(self, 0., 1., window, cx),
            Act::ResizeMode => self.resizing = true,
            Act::NextTab => self.step_task(1, None, window, cx),
            Act::PrevTab => self.step_task(-1, None, window, cx),
            Act::CloseTab => self.close(Closing::Tab, false, window, cx),
            Act::AddAgent => if let Some(t) = task { { self.add_agent(t, None, window, cx); } },
            Act::AddClaude => if let Some(t) = task { { self.add_agent(t, Some(Agent::Claude), window, cx); } },
            Act::AddAntigravity => if let Some(t) = task { { self.add_agent(t, Some(Agent::Antigravity), window, cx); } },
            Act::AddTerminal => if let Some(t) = task { self.add_terminal(t, window, cx) },
            Act::RemoveTask => if let Some(t) = task {
                // The window takes the keys: Enter removes, Esc cancels (see `command_key`).
                self.removing = Some(t);
                window.focus(&self.focus, cx);
            },
            Act::RemoveBot => if let Target::Bot(name) = target {
                // The window takes the keys: Enter removes, Esc cancels (see `command_key`).
                self.removing_bot = Some(name);
                window.focus(&self.focus, cx);
            },
            Act::OpenMemory => if let Some(s) = session.as_deref().and_then(|id| self.session(id)) {
                crate::forge::open(&s.cwd.join("MEMORY.md").to_string_lossy());
            },
            Act::Open => match target {
                Target::Session(id) => self.select(&id, window, cx),
                Target::Bot(name) => self.open_bot(&name, window, cx),
                Target::Task(t) => self.open_task(t, window, cx),
                Target::Terminal(address, task) =>
                    self.open(task.as_deref(), crate::layout::Content::Terminal { address, owned: false, split: false }, window, cx),
                Target::Focused | Target::Pane(_) => {}
            },
            Act::Interrupt => if let Some(id) = session { self.interrupt(&id, cx) },
            Act::End => if let Some(id) = session { self.end(&id, cx) },
            Act::Resume => if let Some(id) = session { self.resume(&id, cx) },
        }
        cx.notify();
    }

    fn toggle_picker(&mut self, kind: PickerKind, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.take().is_some_and(|p| p.kind == kind) { return self.sync(window, cx) }
        let query = cx.new(|cx| InputState::new(window, cx)
            .placeholder(if kind == PickerKind::Palette { "Search actions" } else { "Search themes" }));
        let sub = cx.subscribe_in(&query, window, |this: &mut Self, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => { if let Some(p) = &mut this.picker { p.selected = 0 } cx.notify() }
            InputEvent::PressEnter { .. } => this.pick(None, window, cx),
            _ => {}
        });
        query.update(cx, |s, cx| s.focus(window, cx));
        let selected = if kind == PickerKind::Themes {
            theme::names().iter().position(|n| *n == theme::active().name).unwrap_or(0)
        } else { 0 };
        self.picker = Some(Picker { kind, query, selected, _sub: sub });
        cx.notify();
    }

    /// The palette's actions: those of the whole window, the focused pane's, and its task's and
    /// chat's.
    fn palette_items(&self) -> Vec<Pick> {
        let mut acts = vec![Act::NewTask, Act::NewBot, Act::Themes, Act::ZoomIn, Act::ZoomOut, Act::ZoomReset, Act::ShellTab, Act::SplitRight, Act::SplitDown, Act::ClosePane, Act::ZoomPane,
            Act::FocusLeft, Act::FocusRight, Act::FocusUp, Act::FocusDown, Act::ResizeMode,
            Act::NextTab, Act::PrevTab, Act::CloseTab];
        if self.tab_task().is_some() { acts.extend([Act::AddAgent, Act::AddClaude, Act::AddAntigravity, Act::AddTerminal, Act::RemoveTask]) }
        if let Some(id) = self.selected() { acts.extend(self.session_acts(&id)) }
        acts.into_iter().map(|act| {
            let a = actions::action(act);
            Pick { label: a.label.into(), hint: a.key.map(actions::hint), run: PickRun::Act(act) }
        }).collect()
    }

    fn picks(&self, cx: &App) -> Vec<Pick> {
        let Some(p) = &self.picker else { return vec![] };
        let query = p.query.read(cx).value().to_lowercase();
        let all = match p.kind {
            PickerKind::Palette => self.palette_items(),
            PickerKind::Themes => theme::names().into_iter()
                .map(|n| Pick { label: n.clone(), hint: None, run: PickRun::Theme(n) }).collect(),
        };
        all.into_iter().filter(|i| i.label.to_lowercase().contains(&query)).collect()
    }

    /// Runs the picked row (`None`: the selected one) and closes the picker.
    fn pick(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let picks = self.picks(cx);
        let Some(p) = self.picker.take() else { return };
        self.sync(window, cx);
        let Some(pick) = picks.get(index.unwrap_or(p.selected)).cloned() else { return };
        match pick.run {
            PickRun::Act(act) => self.run(act, super::Target::Focused, window, cx),
            PickRun::Theme(name) => if let Err(e) = theme::choose(&name, cx) { self.error = Some(e) },
        }
        cx.notify();
    }

    fn picker_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.picks(cx).len();
        let Some(p) = &mut self.picker else { return };
        match ev.keystroke.key.as_str() {
            "escape" => { self.picker = None; self.sync(window, cx) }
            "down" => p.selected = (p.selected + 1).min(count.saturating_sub(1)),
            "up" => p.selected = p.selected.saturating_sub(1),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// Asks before removing a task (see `remove_task`).
    pub(super) fn removing_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let task = self.removing.clone()?;
        let chats = self.sessions.iter().filter(|s| !s.archived && s.folder() == task).count();
        let links = self.repo_names(&task).map_or(0, |names| names.len());
        // On another machine the worktrees are counted there, when it removes them.
        let worktrees = if crate::machine::split(&task).0.is_some() { 0 } else { crate::projects::own_worktrees(&task).len() };
        let plural = |n: usize| if n == 1 { "" } else { "s" };
        let mut parts = vec![];
        if worktrees > 0 { parts.push(format!("the {worktrees} worktree{} in ~/.worktrees/{}", plural(worktrees), crate::projects::name(&task))) }
        if links > 0 { parts.push(format!("the {links} link{}", plural(links))) }
        parts.push(match crate::machine::split(&task) {
            (Some(m), path) => format!("the folder {} on {m}", path.display()),
            (None, _) => format!("the folder {}", crate::store::tilde(&task)),
        });
        let what = format!("Removes {}, and archives its {chats} chat{}. Branches and main checkouts stay.{}", parts.join(", "),
            plural(chats), if worktrees == 0 { "" } else { " A worktree with uncommitted changes stops it." });
        let confirm = task.clone();
        Some(dialog(format!("Remove task {}?", super::sidebar::task_name(&task)), what, "Remove task",
            cx.listener(move |this, _, window, cx| this.remove_task(confirm.clone(), window, cx)),
            cx.listener(|this, _: &(), window, cx| { this.removing = None; this.sync(window, cx) })))
    }

    /// Asks before removing a bot (see `remove_bot`).
    pub(super) fn removing_bot_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let name = self.removing_bot.clone()?;
        let confirm = name.clone();
        Some(dialog(format!("Remove bot {name}?"), "Its folder with SOUL.md and MEMORY.md moves to the trash and its chat ends.".into(), "Remove",
            cx.listener(move |this, _, window, cx| this.remove_bot(confirm.clone(), window, cx)),
            cx.listener(|this, _: &(), window, cx| { this.removing_bot = None; this.sync(window, cx) })))
    }

    /// Asks before closing a chat that is mid-turn (see `Paddock::close`).
    pub(super) fn closing_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let what = self.closing?;
        Some(dialog("An agent is still working. Close and stop it?".into(), String::new(), "Close",
            cx.listener(move |this, _, window, cx| this.close(what, true, window, cx)),
            cx.listener(|this, _: &(), window, cx| { this.closing = None; this.sync(window, cx) })))
    }

    /// Shows an image from a chat over the window (see `image_overlay`).
    pub fn show_image(&mut self, image: Arc<Image>, window: &mut Window, cx: &mut Context<Self>) {
        self.image = Some(image);
        self.sync(window, cx);
    }

    /// The image opened from a chat, as large as the window allows. A click anywhere but on the
    /// image, the close button, or Esc closes it.
    pub(super) fn image_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let image = self.image.clone()?;
        let close = cx.listener(|this, _, window, cx| { this.image = None; this.sync(window, cx) });
        Some(div().id("image-scrim").absolute().inset_0().occlude().p(theme::CARD_PAD).flex().items_center().justify_center()
            .bg(theme::scrim())
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| { this.image = None; this.sync(window, cx) }))
            .child(img(image).size_full().object_fit(ObjectFit::Contain)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()))
            .child(div().id("image-close").absolute().top(theme::PANEL_PAD).right(theme::PANEL_PAD).p(theme::ICON_GAP).rounded(theme::RADIUS)
                .cursor_pointer().bg(theme::selected()).hover(|s| s.opacity(0.9)).on_click(close)
                .child(Icon::new(IconName::Close).size(theme::ICON).text_color(theme::text())))
            .into_any_element())
    }

    /// The command palette or theme picker over the window, while open.
    pub(super) fn picker_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = self.picker.as_ref()?;
        let current = theme::active().name.clone();
        let mut list = div().id("picks").max_h(theme::LIST).overflow_y_scroll().flex().flex_col().gap(theme::ROW_GAP).p(theme::LIST_PAD);
        for (i, pick) in self.picks(cx).into_iter().enumerate() {
            let on = i == p.selected;
            let check = matches!(&pick.run, PickRun::Theme(n) if *n == current);
            list = list.child(list_row(("pick", i), on).h(theme::ROW).items_center().text_sm()
                .on_click(cx.listener(move |this, _, window, cx| this.pick(Some(i), window, cx)))
                .when(p.kind == PickerKind::Themes, |d| d.child(div().w(theme::ICON).flex_none()
                    .when(check, |d| d.child(Icon::new(IconName::Check).size(theme::ICON).text_color(theme::text())))))
                .child(div().flex_1().min_w_0().truncate().text_color(theme::text()).child(pick.label))
                .when_some(pick.hint, |d, h| d.child(hint(h))));
        }
        let card = div().id("picker").w(theme::MODAL).mt(theme::MODAL_TOP).flex().flex_col().rounded(theme::RADIUS_XL).border_1()
            .border_color(theme::divider()).bg(theme::surface()).overflow_hidden()
            .shadow(theme::shadow())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .capture_key_down(cx.listener(Self::picker_key))
            .child(div().px(theme::PANEL_PAD).py(theme::ICON_GAP).border_b_1().border_color(theme::divider())
                .child(Input::new(&p.query).appearance(false)
                    .prefix(Icon::new(IconName::Search).size(theme::ICON).text_color(theme::faint()))))
            .child(list);
        Some(div().id("picker-scrim").absolute().inset_0().occlude().flex().flex_col().items_center()
            .bg(theme::scrim())
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| { this.picker = None; this.sync(window, cx) }))
            .child(card)
            .into_any_element())
    }
}

/// A confirmation card over the window: a title, an optional text, Cancel and a red button.
/// Enter and Escape answer it too (see `Paddock::command_key`).
fn dialog(title: String, text: String, confirm: &'static str, on_confirm: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_cancel: impl Fn(&(), &mut Window, &mut App) + 'static) -> AnyElement {
    let button = |id: &'static str, label: &'static str, bg: Hsla, fg: Hsla| div().id(id).h(theme::ROW).px(theme::ROW_PAD_X).rounded(theme::RADIUS)
        .flex().items_center().cursor_pointer().bg(bg).text_color(fg).text_sm().hover(|s| s.opacity(0.9)).child(label);
    let cancel = std::rc::Rc::new(on_cancel);
    let cancel2 = cancel.clone();
    let card = div().id("dialog").w(theme::DIALOG).p(theme::CARD_PAD).flex().flex_col().gap(theme::SECTION_GAP).rounded(theme::RADIUS_XL)
        .border_1().border_color(theme::divider()).bg(theme::surface())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(div().text_base().font_weight(FontWeight::SEMIBOLD).text_color(theme::text()).child(title))
        .when(!text.is_empty(), |d| d.child(div().text_sm().text_color(theme::secondary()).child(text)))
        .child(div().pt(theme::ICON_GAP).flex().justify_end().gap(theme::ICON_GAP)
            .child(button("dialog-cancel", "Cancel", theme::selected(), theme::text()).on_click(move |_, window, cx| cancel2(&(), window, cx)))
            .child(button("dialog-confirm", confirm, theme::error(), theme::pane()).on_click(on_confirm)));
    div().id("dialog-scrim").absolute().inset_0().occlude().flex().items_center().justify_center()
        .bg(theme::scrim())
        .on_mouse_down(MouseButton::Left, move |_, window, cx| cancel(&(), window, cx))
        .child(card)
        .into_any_element()
}
