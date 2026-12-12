//! The window's layout and the main area: the active tab's panes, their headers and menus, and
//! the borders between them, which a drag moves.

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::menu::{ContextMenuExt, DropdownMenu};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{Paddock, Target};
use crate::actions::Act;
use crate::layout::{Content, Dir, Drop, Node};
use crate::theme;

/// A pane border being dragged: the path of its split in the tab (see `Layout::set_ratio`).
#[derive(Clone)]
struct Border(Vec<bool>);

/// A pane being dragged by its grip.
#[derive(Clone)]
struct PaneDrag(u64);

/// What a dragged border or pane shows under the mouse: nothing (a pane's drop preview shows
/// where it lands).
struct Nothing;

impl Render for Nothing {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl Render for Paddock {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = window.viewport_size().width / window.rem_size();
        let roomy = roomy(width);
        self.sidebar_over &= !roomy;
        let beside = roomy && self.sidebar;
        let height = window.viewport_size().height / window.rem_size();
        self.layout.area = (width - if beside { theme::SIDEBAR.0 } else { 0. } - 2. * theme::PANE_GAP.0,
            height - theme::BAR.0 - 2. * theme::PANE_GAP.0);
        let focused = self.layout.tab().focus;
        let alone = self.zoomed == Some(focused);
        let root = match alone {
            true => Node::Pane { id: focused, content: self.layout.focused().1 },
            false => self.layout.tab().root.clone(),
        };
        let overlay = self.new_task_modal(cx).or_else(|| self.picker_overlay(cx)).or_else(|| self.removing_overlay(cx)).or_else(|| self.removing_bot_overlay(cx))
            .or_else(|| self.closing_overlay(cx)).or_else(|| self.image_overlay(cx));
        let over = self.sidebar_over.then(|| div().absolute().inset_0().occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { this.sidebar_over = false; cx.notify() }))
            .child(div().absolute().inset_0().bg(theme::scrim()))
            .child(div().absolute().top_0().bottom_0().left_0().flex().shadow(theme::shadow())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(self.sidebar(cx))));
        div().relative().size_full().flex().flex_col().bg(theme::sidebar()).text_color(theme::text())
            .font_family(theme::FONT).text_size(theme::TEXT)
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::command_key))
            // A border drag ends with the mouse coming up anywhere.
            .capture_any_mouse_up(cx.listener(|this, _, _, _| {
                if std::mem::take(&mut this.dragged) { crate::layout::save(&this.layout) }
            }))
            .child(div().relative().flex_1().min_h_0().flex()
                .when(beside, |d| d.child(self.sidebar(cx)))
                .child(div().flex_1().min_w_0().min_h_0().flex().p(theme::PANE_GAP)
                    .child(self.node(&root, focused, !alone, vec![], cx)))
                .children(over))
            .child({ let alerts = self.alerts(cx); self.status_bar(alerts, width, window, cx) })
            .children(overlay)
    }
}

/// Whether a window `width` rems wide has room for the sidebar beside the panes.
fn roomy(width: f32) -> bool {
    width >= theme::SIDEBAR.0 + theme::MAIN_MIN.0
}

/// The drop zone at a point of a pane, as fractions of its size: within a quarter of an edge,
/// beside it on that side (the nearest edge), else the centre.
fn zone(x: f32, y: f32) -> Drop {
    let edges = [(x, Drop::Left), (1. - x, Drop::Right), (y, Drop::Top), (1. - y, Drop::Bottom)];
    let (d, side) = edges.into_iter().min_by(|a, b| a.0.total_cmp(&b.0)).unwrap_or((1., Drop::Swap));
    if d < 0.25 { side } else { Drop::Swap }
}

impl Paddock {
    /// Shows or hides the sidebar: beside the panes when the window has room for both, else over
    /// them.
    pub(super) fn toggle_sidebar(&mut self, window: &Window) {
        if roomy(window.viewport_size().width / window.rem_size()) {
            self.sidebar = !self.sidebar;
            if let Err(e) = crate::store::save_setting("sidebar", self.sidebar.into()) { self.error = Some(format!("settings: {e}")) }
        } else {
            self.sidebar_over = !self.sidebar_over;
        }
    }

    /// What the status bar shows of Paddock's own state: the prefix or resize mode, and the last
    /// error (a click dismisses it).
    fn alerts(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mode = if self.resizing { Some("RESIZE  h/j/k/l, any other key ends") } else if self.prefix { Some("ctrl+b") } else { None };
        div().flex().items_center().gap(theme::ICON_GAP).min_w_0()
            .when_some(mode, |d, m| d.child(div().flex_none().px(theme::ICON_GAP).rounded(theme::RADIUS_SM).bg(theme::warning()).text_xs()
                .text_color(theme::pane()).font_weight(FontWeight::SEMIBOLD).child(m)))
            .when_some(self.error.clone(), |d, e| d.child(div().id("error").min_w_0().truncate()
                .text_color(theme::error()).cursor_pointer().child(e)
                .on_click(cx.listener(|this, _, _, cx| { this.error = None; cx.notify() }))))
    }

    /// A terminal pane's name: its title, else its name or program.
    fn terminal_title(&self, address: &str, cx: &App) -> String {
        let title = self.terms.get(address).map(|t| t.read(cx).title.clone()).unwrap_or_default();
        if !title.is_empty() { return title }
        self.others.iter().chain(&self.finished).find(|t| t.address == address)
            .map(|t| t.name.clone().unwrap_or_else(|| t.agent.clone())).unwrap_or_else(|| address.to_string())
    }

    /// A split's two sides with a border between them; dragging the border moves it. `movable`:
    /// its panes can be dragged.
    fn node(&self, node: &Node, focused: u64, movable: bool, path: Vec<bool>, cx: &mut Context<Self>) -> AnyElement {
        let Node::Split { dir, ratio, first, second } = node else {
            let Node::Pane { id, content } = node else { unreachable!() };
            // The top left pane's header holds the sidebar's button.
            let corner = path.iter().all(|second| !second);
            return self.pane(*id, content, *id == focused, movable, corner, cx).into_any_element();
        };
        let mut a_path = path.clone();
        a_path.push(false);
        let mut b_path = path.clone();
        b_path.push(true);
        let (a, b) = (self.node(first, focused, movable, a_path, cx), self.node(second, focused, movable, b_path, cx));
        let dir = *dir;
        let key = path.iter().map(|&s| if s { '1' } else { '0' }).collect::<String>();
        let border = div().id(SharedString::from(format!("border-{key}"))).flex_none()
            .map(|d| match dir {
                Dir::Right => d.w(theme::PANE_GAP).h_full().cursor_col_resize(),
                Dir::Down => d.h(theme::PANE_GAP).w_full().cursor_row_resize(),
            })
            .on_drag(Border(path.clone()), |_, _, _, cx| cx.new(|_| Nothing));
        let mine = path.clone();
        let container = div().id(SharedString::from(format!("split-{key}"))).size_full().flex()
            .on_drag_move(cx.listener(move |this, e: &DragMoveEvent<Border>, _, cx| {
                if e.drag(cx).0 != mine { return }
                let b = e.bounds;
                let ratio = match dir {
                    Dir::Right => (e.event.position.x - b.left()) / b.size.width,
                    Dir::Down => (e.event.position.y - b.top()) / b.size.height,
                };
                this.layout.set_ratio(&mine, ratio);
                this.dragged = true;
                cx.notify();
            }));
        match dir {
            Dir::Right => container.flex_row()
                .child(div().h_full().w(relative(*ratio)).flex_none().child(a))
                .child(border)
                .child(div().h_full().flex_1().min_w_0().child(b)),
            Dir::Down => container.flex_col()
                .child(div().w_full().h(relative(*ratio)).flex_none().child(a))
                .child(border)
                .child(div().w_full().flex_1().min_h_0().child(b)),
        }.into_any_element()
    }

    /// A pane's header text: a chat's title as the sidebar shows it (a bot's name), a subagent's
    /// description, a terminal's title.
    fn header_text(&self, content: &Content, cx: &App) -> String {
        match content {
            Content::Chat(id) => match self.session(id) {
                Some(s) => s.bot.clone().unwrap_or_else(|| if s.title.is_empty() { "New chat".into() } else { s.title.clone() }),
                None => String::new(),
            },
            Content::Subagent { session, tool } => self.agents.get(&(session.clone(), tool.clone()))
                .and_then(|v| v.read(cx).title()).unwrap_or_else(|| "Subagent".into()),
            Content::Terminal { address, .. } => {
                let end = self.terms.get(address).filter(|t| t.read(cx).closed)
                    .map(|_| match self.finished.iter().find(|t| &t.address == address).and_then(|t| t.exit_code) {
                        Some(code) => format!("  ·  exited {code}"),
                        None => "  ·  ended".into(),
                    });
                format!("{}{}", self.terminal_title(address, cx), end.unwrap_or_default())
            }
            Content::Empty => "Empty".into(),
        }
    }

    /// `corner`: the top left pane, whose header starts with the sidebar's button.
    fn pane(&self, id: u64, content: &Content, focused: bool, movable: bool, corner: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let body: AnyElement = match content {
            Content::Chat(sid) => match self.chats.get(sid) {
                Some(chat) => chat.clone().into_any_element(),
                None => div().into_any_element(),
            },
            Content::Subagent { session, tool } => match self.agents.get(&(session.clone(), tool.clone())) {
                Some(view) => view.clone().into_any_element(),
                None => div().into_any_element(),
            },
            Content::Terminal { address, .. } => match self.terms.get(address) {
                Some(t) => div().size_full().p(theme::TIGHT_GAP).child(t.clone()).into_any_element(),
                None => div().into_any_element(),
            },
            Content::Empty => self.chooser(id, cx),
        };
        let items = self.pane_menu(id, content);
        let weak = cx.entity().downgrade();
        let (items2, weak2) = (items.clone(), weak.clone());
        let width = self.widths.borrow_mut().entry(id).or_default().clone();
        // As herdr-app: one-pane tabs and a zoomed tab don't drag.
        let movable = movable && matches!(self.layout.tab().root, Node::Split { .. });
        let grip = div().absolute().top_0().left_0().right_0().flex().justify_center()
            .child(div().id(("grip", id as usize)).px(theme::ICON_GAP).py(theme::TIGHT_GAP).cursor_grab()
                .invisible().group_hover(SharedString::from(format!("header-{id}")), |s| s.visible())
                .on_drag(PaneDrag(id), |_, _, _, cx| cx.new(|_| Nothing))
                .child(div().w(theme::GRIP_W).h(theme::GRIP_H).rounded_full().bg(theme::faint())));
        let roomy = width.get() >= theme::HEADER_BUTTONS.0;
        let zoomed = self.zoomed == Some(id) && focused;
        let header = div().id(("header", id as usize)).group(SharedString::from(format!("header-{id}"))).relative().h(theme::ROW).flex_none().pl(if corner { theme::TIGHT_GAP } else { theme::PANEL_PAD }).pr(theme::TIGHT_GAP)
            .flex().items_center().gap(theme::TIGHT_GAP).border_b_1().border_color(theme::divider()).text_sm().text_color(theme::faint())
            .child(theme::width_probe(width, cx.entity_id()))
            .when(movable, |d| d.child(grip))
            .when(corner, |d| d.child(self.header_button(id, Act::ToggleSidebar, IconName::PanelLeft, None, cx)))
            .child(div().flex_1().min_w_0().truncate().child(self.header_text(content, cx)))
            .when(roomy, |d| d.children([
                self.header_button(id, Act::SplitRight, IconName::Columns2, None, cx),
                self.header_button(id, Act::SplitDown, IconName::Rows2, None, cx),
                if zoomed { self.header_button(id, Act::ZoomPane, IconName::Minimize2, Some("Unzoom pane"), cx) }
                else { self.header_button(id, Act::ZoomPane, IconName::Maximize2, None, cx) },
                self.header_button(id, Act::ClosePane, IconName::Close, None, cx),
            ]))
            .child(Button::new(("pane-menu", id as usize)).ghost().xsmall().icon(IconName::Ellipsis)
                .dropdown_menu(move |menu, _, _| super::commands::fill_menu(menu, &weak, &items)))
            .context_menu(move |menu, _, _| super::commands::fill_menu(menu, &weak2, &items2));
        let preview = self.drop_at.filter(|d| d.0 == id).map(|(_, zone)| {
            let half = relative(0.5);
            let area = div().absolute().bg(theme::info().opacity(0.15)).border_2().border_color(theme::info());
            match zone {
                Drop::Swap => area.inset_0(),
                Drop::Left => area.top_0().bottom_0().left_0().w(half),
                Drop::Right => area.top_0().bottom_0().right_0().w(half),
                Drop::Top => area.left_0().right_0().top_0().h(half),
                Drop::Bottom => area.left_0().right_0().bottom_0().h(half),
            }
        });
        div().id(("pane", id as usize)).relative().size_full().flex().flex_col().rounded(theme::RADIUS).bg(theme::pane())
            .border_1().border_color(if focused { theme::faint() } else { theme::divider() }).overflow_hidden()
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| {
                if this.layout.tab().focus != id {
                    this.layout.focus(id);
                    this.sync(window, cx);
                }
            }))
            .on_drag_move(cx.listener(move |this, e: &DragMoveEvent<PaneDrag>, _, cx| {
                let at = if e.bounds.contains(&e.event.position) && e.drag(cx).0 != id {
                    let b = e.bounds;
                    Some((id, zone((e.event.position.x - b.left()) / b.size.width, (e.event.position.y - b.top()) / b.size.height)))
                } else { None };
                // Every pane hears every move; only the one under the mouse sets or clears its own.
                let mine = this.drop_at.is_some_and(|d| d.0 == id);
                if (at.is_some() || mine) && this.drop_at != at {
                    this.drop_at = at;
                    cx.notify();
                }
            }))
            .on_drop(cx.listener(move |this, drag: &PaneDrag, window, cx| {
                if let Some((target, zone)) = this.drop_at.take().filter(|d| d.0 == id)
                    && this.layout.move_pane(drag.0, target, zone) {
                        crate::layout::save(&this.layout);
                        this.sync(window, cx);
                    }
                cx.notify();
            }))
            .child(header)
            .child(div().flex_1().min_h_0().child(body))
            .children(preview)
    }

    /// An empty pane's body: a row each for a new chat and a shell in it, with their keys (see
    /// `Paddock::choose`), over where else things come from.
    fn chooser(&self, pane: u64, cx: &mut Context<Self>) -> AnyElement {
        let row = |act: Act, icon: IconName, cx: &mut Context<Self>| {
            let a = crate::actions::action(act);
            super::commands::list_row(SharedString::from(format!("{act:?}-{pane}")), false).h(theme::FOOT).items_center()
                .border_1().border_color(theme::divider()).text_color(theme::text())
                .on_click(cx.listener(move |this, _, window, cx| this.run(act, Target::Pane(pane), window, cx)))
                .child(Icon::new(icon).size(theme::ICON_LG).text_color(theme::secondary()))
                .child(div().flex_1().min_w_0().truncate().child(a.label))
                .when_some(a.key.map(crate::actions::hint), |d, h| d.child(super::commands::hint(h)))
        };
        div().size_full().p(theme::CONTENT_PAD).flex().flex_col().gap(theme::SECTION_GAP).items_center().justify_center()
            .child(div().w_full().max_w(theme::CHOOSER).flex().flex_col().gap(theme::ICON_GAP)
                .child(row(Act::ChooseChat, IconName::Bot, cx))
                .child(row(Act::ChooseAntigravity, IconName::Sparkles, cx))
                .child(row(Act::ChooseTerminal, IconName::SquareTerminal, cx)))
            .child(div().flex().flex_col().gap(theme::TIGHT_GAP).items_center().text_center().text_sm().text_color(theme::faint())
                .child("Or pick a task, chat or terminal in the sidebar, or start a New task")
                .child("The ⋯ menu and right-click hold every action; ctrl+shift+p searches them"))
            .into_any_element()
    }

    /// A small icon button in a pane's header that runs `act` on the pane; its tooltip is the
    /// action's label (or `label`) and key.
    fn header_button(&self, pane: u64, act: Act, icon: IconName, label: Option<&str>, cx: &mut Context<Self>) -> AnyElement {
        let a = crate::actions::action(act);
        let tip = format!("{}{}", label.unwrap_or(a.label), a.key.map(|k| format!("  {}", crate::actions::hint(k))).unwrap_or_default());
        Button::new(SharedString::from(format!("{act:?}-{pane}"))).ghost().xsmall()
            .icon(Icon::new(icon).size(theme::ICON_SM).text_color(theme::faint()))
            .tooltip(tip)
            .on_click(cx.listener(move |this, _, window, cx| this.run(act, Target::Pane(pane), window, cx)))
            .into_any_element()
    }

    /// A pane's menu: the pane's own actions, then its chat's.
    fn pane_menu(&self, pane: u64, content: &Content) -> Vec<Option<(crate::actions::Act, Target)>> {
        use crate::actions::Act::*;
        let t = Target::Pane(pane);
        let mut items: Vec<Option<_>> = [SplitRight, SplitDown, ZoomPane, ClosePane].into_iter().map(|a| Some((a, t.clone()))).collect();
        items.push(None);
        items.extend([FocusLeft, FocusRight, FocusUp, FocusDown, ResizeMode].into_iter().map(|a| Some((a, t.clone()))));
        if let Content::Chat(id) = content {
            items.push(None);
            items.extend(self.session_acts(id).into_iter().map(|a| Some((a, t.clone()))));
        }
        items
    }
}
