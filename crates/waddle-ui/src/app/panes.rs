//! The window's layout and main area: the active tab's panes, headers, menus, and border drags.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::menu::{ContextMenuExt, DropdownMenu};
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::component::{Icon, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use waddle_protocol::layout::{Content, Dir, Drop, Node};
use waddle_protocol::wire::LayoutOp;

use super::{Waddle, Target};
use crate::actions::Act;
use crate::theme;

#[derive(Clone)]
struct Border(Vec<bool>);

#[derive(Clone)]
struct SidebarBorder;

#[derive(Clone)]
struct PaneDrag(u64);

struct Nothing;

impl Render for Nothing {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl Render for Waddle {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let visible = window.fully_visible_bounds();
        let top_inset = visible.top().max(px(0.));
        let left_inset = visible.left().max(px(0.));
        let right_inset = (viewport.width - visible.right()).max(px(0.));
        let touch = crate::platform::is_touch(cx);
        let keyboard_open = crate::platform::touch_keyboard_open(window, cx);
        let bottom_inset = if keyboard_open {
            (viewport.height - visible.bottom()).max(px(0.))
        } else {
            crate::platform::safe_area_bottom(window)
        };
        let key_bar = touch.then(|| self.focused_terminal()).flatten()
            .and_then(|a| self.terms.get(&a).cloned())
            .filter(|t| t.read(cx).focus.is_focused(window));
        let drop_bottom_gap = keyboard_open || (touch && bottom_inset >= theme::PANE_GAP.to_pixels(window.rem_size()));
        if self.sidebar_drag.is_some() && !cx.has_active_drag() {
            self.sidebar_drag = None;
            self.save_sidebar_width();
        }
        let width = (viewport.width - left_inset - right_inset) / window.rem_size();
        let roomy = roomy(width);
        self.sidebar_over &= !roomy;
        let beside = roomy && self.sidebar;
        let sidebar_w = clamp_sidebar(self.sidebar_width, width);
        let height = (viewport.height - top_inset - bottom_inset) / window.rem_size();
        let main_w = width - if beside { sidebar_w } else { 0. } - 2. * theme::PANE_GAP.0;
        self.layout.area = (
            main_w,
            height - if drop_bottom_gap { theme::PANE_GAP.0 } else { 2. * theme::PANE_GAP.0 },
        );
        // Measured as if the keyboard were closed, so opening it never switches tab view.
        let plain_h = (viewport.height - top_inset - crate::platform::safe_area_bottom(window)) / window.rem_size() - 2. * theme::PANE_GAP.0;
        // On a desktop the splits stay however small they get, unless the window is too narrow
        // for two panes side by side.
        let narrow = crate::platform::is_touch(cx) || main_w < 2. * waddle_protocol::layout::PANE_MIN_REMS;
        let tabbed = narrow && !self.layout.tab().root.fits(main_w, plain_h);
        if tabbed != self.tabbed && self.set_tabbed(tabbed) {
            cx.defer_in(window, |this, window, cx| this.sync_views(window, cx));
        }
        #[cfg(target_family = "wasm")]
        self.accepts_paste_images.set(self.accepts_pasted_images());
        let focused = self.layout.tab().focus;
        let alone = self.tabbed || self.zoomed == Some(focused);
        let root = match alone {
            true => Node::Pane { id: focused, content: self.layout.focused().1 },
            false => self.layout.tab().root.clone(),
        };
        let overlay = self.new_task_modal(window, cx)
            .or_else(|| self.picker_overlay(cx))
            .or_else(|| self.removing_overlay(cx))
            .or_else(|| self.removing_bot_overlay(cx))
            .or_else(|| self.renaming_overlay(cx))
            .or_else(|| self.automation_overlay(cx))
            .or_else(|| self.closing_overlay(cx))
            .or_else(|| self.image_overlay(cx));
        let over_w = rems(self.sidebar_width.clamp(theme::SIDEBAR_MIN.0, theme::SIDEBAR_MAX.0));
        let over = self.sidebar_over.then(|| {
            div().absolute().inset_0().occlude()
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { this.sidebar_over = false; cx.notify() }))
                .child(div().absolute().inset_0().bg(theme::scrim()))
                .child(div().absolute().top_0().bottom_0().left_0().w(over_w).max_w(relative(0.85)).flex().shadow(theme::shadow())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(self.sidebar(over_w, cx)))
        });
        let dragging_sidebar = self.sidebar_drag.is_some();
        let sidebar_handle = div()
            .id("sidebar-border")
            .group("sidebar-border")
            .absolute()
            .top_0()
            .bottom_0()
            .left(rems(sidebar_w - theme::PANE_GAP.0 * 0.5))
            .w(theme::PANE_GAP)
            .flex()
            .justify_center()
            .cursor_col_resize()
            .on_click(cx.listener(|this, ev: &ClickEvent, _, cx| {
                if ev.click_count() == 2 {
                    this.reset_sidebar_width(cx);
                }
            }))
            .on_drag(SidebarBorder, |_, _, _, cx| cx.new(|_| Nothing))
            .child(
                div()
                    .id("sidebar-border-line")
                    .w(px(2.))
                    .h_full()
                    .when(dragging_sidebar, |d| d.bg(theme::primary()))
                    .when(!dragging_sidebar, |d| d.group_hover("sidebar-border", |s| s.bg(theme::faint()))),
            );
        div().relative().size_full().pt(top_inset).pb(bottom_inset).pl(left_inset).pr(right_inset).flex().flex_col().bg(theme::window()).text_color(theme::text())
            .font_family(theme::font_ui()).text_size(theme::TEXT)
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::command_key))
            .on_drag_move(cx.listener(|this, e: &DragMoveEvent<SidebarBorder>, window, cx| {
                let visible = window.fully_visible_bounds();
                let viewport_w = visible.size.width / window.rem_size();
                let target = (e.event.position.x - e.bounds.left() - visible.left().max(px(0.))) / window.rem_size();
                let clamped = clamp_sidebar(target, viewport_w);
                let started = this.sidebar_drag.is_none();
                this.sidebar_drag.get_or_insert(this.sidebar_width);
                if started || (this.sidebar_width - clamped).abs() > 0.01 {
                    this.sidebar_width = clamped;
                    cx.notify();
                }
            }))
            // Captured here so a terminal pane under the pointer never gets these buttons.
            .capture_any_mouse_down(cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                let MouseButton::Navigate(dir) = ev.button else { return };
                cx.stop_propagation();
                if !this.overlay() { this.navigate(dir == NavigationDirection::Back, window, cx) }
            }))
            .capture_any_mouse_up(cx.listener(|this, _, _, cx| {
                if let Some((path, ratio)) = this.dragged.take() {
                    this.send_layout(LayoutOp::SetRatio { path, ratio });
                }
                if this.sidebar_drag.take().is_some() {
                    this.save_sidebar_width();
                    cx.notify();
                }
            }))
            .child(div().relative().flex_1().min_h_0().flex()
                .when(beside, |d| d.child(self.sidebar(rems(sidebar_w), cx)))
                .child(div().flex_1().min_w_0().min_h_0().flex().p(theme::PANE_GAP).when(drop_bottom_gap, |d| d.pb_0())
                    .child(self.node(&root, focused, !alone, vec![], cx)))
                .when(beside, |d| d.child(sidebar_handle))
                .when(!touch, |d| d.children(self.alerts(cx)))
                .children(over))
            .when_some(key_bar, |d, t| d.child(crate::terminal_view::key_bar(t, keyboard_open, cx)))
            .when(touch && !keyboard_open && self.error.is_some(), |d| {
                let err = self.error.clone().unwrap_or_default();
                d.child(
                    div()
                        .id("touch-error")
                        .flex_none()
                        .px(theme::PANEL_PAD)
                        .py(theme::TIGHT_GAP)
                        .border_t_1()
                        .border_color(theme::divider())
                        .bg(theme::sidebar())
                        .text_xs()
                        .text_color(theme::error())
                        .cursor_pointer()
                        .truncate()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.error = None;
                            cx.notify();
                        }))
                        .child(err),
                )
            })
            .children(overlay.or_else(|| self.prefix_sheet(cx)).map(|o| div().absolute().top(top_inset).left(left_inset).right(right_inset).bottom(bottom_inset).child(o)))
    }
}

/// A pane header's buttons, in one glass capsule when the theme has glass.
fn header_buttons(style: &theme::Style, buttons: Vec<AnyElement>) -> AnyElement {
    let Some(glass) = style.glass else {
        return div().flex_none().flex().items_center().gap(theme::TIGHT_GAP).children(buttons).into_any_element();
    };
    div().relative().flex_none().flex().items_center().gap(theme::ROW_GAP).px(theme::TIGHT_GAP).py(theme::ROW_GAP)
        .rounded_full().bg(glass).border_1().border_color(theme::divider())
        .children(buttons)
        .children(theme::highlight(theme::capsule(theme::RADIUS)))
        .into_any_element()
}

fn roomy(width: f32) -> bool {
    width >= theme::SIDEBAR.0 + theme::MAIN_MIN.0
}

pub(super) fn parse_sidebar_width(pref: Option<&str>) -> f32 {
    pref.and_then(|s| s.parse::<f32>().ok())
        .filter(|w| w.is_finite())
        .map(|px| (px / theme::REM).clamp(theme::SIDEBAR_MIN.0, theme::SIDEBAR_MAX.0))
        .unwrap_or(theme::SIDEBAR.0)
}

fn clamp_sidebar(desired: f32, viewport_width: f32) -> f32 {
    let max = (viewport_width - theme::MAIN_MIN.0).clamp(theme::SIDEBAR_MIN.0, theme::SIDEBAR_MAX.0);
    desired.clamp(theme::SIDEBAR_MIN.0, max)
}

fn zone(x: f32, y: f32) -> Drop {
    let edges = [(x, Drop::Left), (1. - x, Drop::Right), (y, Drop::Top), (1. - y, Drop::Bottom)];
    let (d, side) = edges.into_iter().min_by(|a, b| a.0.total_cmp(&b.0)).unwrap_or((1., Drop::Swap));
    if d < 0.25 { side } else { Drop::Swap }
}

impl Waddle {
    pub(super) fn toggle_sidebar(&mut self, window: &Window) {
        if roomy(window.fully_visible_bounds().size.width / window.rem_size()) {
            self.sidebar = !self.sidebar;
            if let Err(e) = (self.hooks.save_pref)("sidebar", if self.sidebar { "true" } else { "false" }) {
                self.error = Some(format!("settings: {e}"));
            }
        } else {
            self.sidebar_over = !self.sidebar_over;
        }
    }

    fn save_sidebar_width(&mut self) {
        let px = (self.sidebar_width * theme::REM).round();
        if let Err(e) = (self.hooks.save_pref)("sidebar_width", &format!("{px:.0}")) {
            self.error = Some(format!("settings: {e}"));
        }
    }

    fn reset_sidebar_width(&mut self, cx: &mut Context<Self>) {
        self.sidebar_drag = None;
        self.sidebar_width = theme::SIDEBAR.0;
        self.save_sidebar_width();
        cx.notify();
    }

    /// Every action behind ctrl+b with its key, centred over the window while the prefix waits
    /// for its next key; clicking anywhere dismisses it.
    fn prefix_sheet(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.prefix { return None }
        let in_terminal = self.focused_terminal().is_some();
        let mut rows: Vec<(String, &str)> = crate::actions::prefix_actions()
            .map(|(key, a)| (key, if a.act == Act::Background && in_terminal { "Send ctrl+b" } else { a.label }))
            .collect();
        rows.push(("1–9".into(), "Go to task"));
        let half = rows.len().div_ceil(2);
        let column = |rows: &[(String, &str)]| div().flex().flex_col().gap(theme::ROW_GAP).children(rows.iter().map(|(key, label)| {
            div().flex().items_center().gap(theme::ICON_GAP).text_sm()
                .child(div().flex_none().w(theme::CHIP).py(px(1.)).rounded(theme::RADIUS_SM)
                    .bg(theme::selected()).font_family(theme::font_mono()).text_size(theme::TEXT_NOTE)
                    .text_color(theme::text()).flex().justify_center().child(key.clone()))
                .child(div().text_color(theme::secondary()).child(label.to_string()))
        }));
        let card = div().p(theme::CARD_PAD).flex().flex_col().gap(theme::SECTION_GAP).rounded(theme::RADIUS_XL)
            .border_1().border_color(theme::divider()).bg(theme::surface()).shadow(theme::shadow())
            .child(div().text_size(theme::TEXT_NOTE).text_color(theme::faint()).font_family(theme::font_mono()).child("ctrl+b"))
            .child(div().flex().gap(theme::HINT_GAP).child(column(&rows[..half])).child(column(&rows[half..])));
        Some(div().id("prefix-sheet").absolute().inset_0().occlude().flex().items_center().justify_center()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { this.prefix = false; cx.notify() }))
            .child(card).into_any_element())
    }

    /// The key mode and the last error, floating over the main area's bottom right corner so
    /// they never resize panes; None when there is neither.
    fn alerts(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let mode = self.resizing.then_some("RESIZE  h/j/k/l, any other key ends");
        if mode.is_none() && self.error.is_none() { return None }
        Some(div().absolute().bottom(theme::PANE_GAP * 2.).right(theme::PANE_GAP * 2.).max_w(relative(0.6)).px(theme::ICON_GAP).py(theme::TIGHT_GAP)
            .rounded(theme::RADIUS).bg(theme::surface()).border_1().border_color(theme::divider()).shadow(theme::shadow()).text_size(theme::TEXT_NOTE)
            .flex().items_center().gap(theme::ICON_GAP).min_w_0()
            .when_some(mode, |d, m| d.child(div().flex_none().px(theme::ICON_GAP).rounded(theme::RADIUS_SM).bg(theme::warning()).text_xs()
                .text_color(theme::pane()).font_weight(FontWeight::SEMIBOLD).child(m)))
            .when_some(self.error.clone(), |d, e| d.child(div().id("error").min_w_0().truncate()
                .text_color(theme::error()).cursor_pointer().child(e)
                .on_click(cx.listener(|this, _, _, cx| { this.error = None; cx.notify() })))))
    }

    pub(super) fn terminal_title(&self, address: &str, cx: &App) -> String {
        let title = self.terms.get(address).map(|t| t.read(cx).title.clone()).unwrap_or_default();
        if !title.is_empty() { return title }
        self.others.iter().chain(&self.finished).find(|t| t.address == address)
            .map(|t| t.label().to_string()).unwrap_or_else(|| address.to_string())
    }

    /// Tab view's title for the shown pane: its title, a chevron, its place among the tab's panes
    /// and a badge when another pane needs you or is done. It opens the list of the tab's panes.
    fn pane_selector(&self, shown: u64, touch: bool, cx: &mut Context<Self>) -> AnyElement {
        let mut panes = Vec::new();
        self.layout.tab().root.panes(&mut panes);
        let rows: Vec<PaneRow> = panes.iter().map(|(id, content)| PaneRow {
            id: *id,
            icon: self.pane_icon(content),
            title: self.header_text(content, cx),
            status: self.pane_status(content, cx),
            items: self.pane_menu(*id, content),
        }).collect();
        let at = rows.iter().position(|r| r.id == shown).unwrap_or(0);
        let calling: Vec<_> = rows.iter().filter(|r| r.id != shown).filter_map(|r| r.status).filter(|&s| theme::status_wants_owner(s)).collect();
        let badge = (!calling.is_empty()).then(|| {
            let s = theme::status_most_urgent(calling.iter().copied());
            let n = calling.iter().filter(|&&c| c == s).count();
            let text = match (n, s) {
                (1, waddle_protocol::model::Status::Blocked) => "needs you".to_string(),
                (1, _) => s.label().to_string(),
                _ => format!("{n} {}", s.label()),
            };
            let c = theme::status_colour(s);
            div().flex_none().px(theme::ICON_GAP).rounded_full().bg(c.opacity(0.18)).text_xs().text_color(c).whitespace_nowrap().child(text)
        });
        let trigger = Button::new("pane-selector").ghost().w_full().justify_start()
            .h(if touch { theme::TOUCH_SM } else { theme::CHIP }).px(theme::TIGHT_GAP)
            .when(theme::style().capsules, |b| b.rounded(px(999.)))
            .child(div().w_full().min_w_0().flex().items_center().gap(theme::TIGHT_GAP)
                .child(div().min_w_0().truncate().text_color(theme::secondary()).child(rows[at].title.clone()))
                .child(Icon::new(IconName::ChevronDown).size(theme::ICON_SM).text_color(theme::faint()))
                .child(div().flex_none().text_xs().text_color(theme::faint()).child(format!("{}/{}", at + 1, rows.len())))
                .children(badge));
        let app = cx.entity().downgrade();
        let width = rems((self.layout.area.0 - 2. * theme::PANE_GAP.0).min(theme::POPOVER.0 * 1.5));
        // Room under the header for the rows; New pane stays in view below them.
        let max_h = rems((self.layout.area.1 - 2. * theme::TOUCH.0 - 2. * theme::PANEL_PAD.0).max(theme::TOUCH.0));
        Popover::new("pane-list")
            .anchor(Anchor::TopLeft)
            .trigger(trigger)
            .trigger_style(StyleRefinement::default().flex_1().min_w_0())
            .content(move |_, _, cx| pane_list(&rows, shown, &app, touch, (width, max_h), cx))
            .into_any_element()
    }

    /// The status a pane shows in tab view's list, as the sidebar shows it; none for a pane with no agent.
    fn pane_status(&self, content: &Content, cx: &App) -> Option<waddle_protocol::model::Status> {
        use waddle_protocol::model::Status;
        match content {
            Content::Chat(id) => self.session(id).map(|s| self.status(s)),
            Content::Terminal { address, .. } => self.others.iter().find(|t| &t.address == address).map(|t| self.terminal_status(t)),
            Content::Subagent { session, tool } => self.agents.get(&(session.clone(), tool.clone()))
                .filter(|v| v.read(cx).agent_running()).map(|_| Status::Working),
            _ => None,
        }
    }

    fn pane_icon(&self, content: &Content) -> Icon {
        match content {
            Content::Chat(id) => crate::agent_icon(self.session(id).map_or(waddle_protocol::agent::Agent::Claude, |s| s.agent)),
            Content::Subagent { .. } => Icon::new(IconName::Bot),
            Content::Terminal { .. } => Icon::new(IconName::SquareTerminal),
            Content::Empty => Icon::new(IconName::Plus),
            Content::Todos => Icon::new(IconName::ListTodo),
            Content::Automations => Icon::new(IconName::CalendarClock),
            Content::Settings => Icon::new(IconName::Settings),
        }
    }

    fn node(&self, node: &Node, focused: u64, movable: bool, path: Vec<bool>, cx: &mut Context<Self>) -> AnyElement {
        let Node::Split { dir, ratio, first, second } = node else {
            let Node::Pane { id, content } = node else { unreachable!() };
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
                this.dragged = Some((mine.clone(), ratio));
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

    pub(super) fn header_text(&self, content: &Content, cx: &App) -> String {
        match content {
            Content::Chat(id) => match self.session(id) {
                Some(s) => match &s.bot {
                    // A renamed bot chat shows its title after the bot's name.
                    Some(bot) => [Some(bot.as_str()), s.titled.then_some(s.title.as_str()), s.machine()]
                        .into_iter().flatten().collect::<Vec<_>>().join("  ·  "),
                    None => if s.title.is_empty() { "New chat".into() } else { s.title.clone() },
                },
                None => String::new(),
            },
            Content::Subagent { session, tool } => self.agents.get(&(session.clone(), tool.clone()))
                .and_then(|v| v.read(cx).title(&self.home)).unwrap_or_else(|| "Subagent".into()),
            Content::Terminal { address, .. } => {
                let task_machine = self
                    .layout
                    .tab()
                    .task
                    .as_deref()
                    .and_then(|t| waddle_protocol::time::split_machine(t).0);
                let host = address
                    .split_once('/')
                    .map(|(m, _)| m)
                    .filter(|m| task_machine != Some(*m))
                    .map(|m| format!("  ·  {m}"));
                let end = self.terms.get(address).filter(|t| t.read(cx).closed)
                    .map(|_| match self.finished.iter().find(|t| &t.address == address).and_then(|t| t.exit_code) {
                        Some(code) => format!("  ·  exited {code}"),
                        None => "  ·  ended".into(),
                    });
                format!(
                    "{}{}{}",
                    self.terminal_title(address, cx),
                    host.unwrap_or_default(),
                    end.unwrap_or_default()
                )
            }
            Content::Empty => "Empty".into(),
            Content::Todos => "Todos".into(),
            Content::Automations => "Automations".into(),
            Content::Settings => "Settings".into(),
        }
    }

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
            Content::Todos => self.todos_pane(id, cx),
            Content::Automations => self.automations_pane(id, cx),
            Content::Settings => self.settings_pane(id, cx),
        };
        let style = theme::style();
        let items = self.pane_menu(id, content);
        let weak = cx.entity().downgrade();
        let (items2, weak2) = (items.clone(), weak.clone());
        let width = self.widths.borrow_mut().entry(id).or_default().clone();
        let touch = crate::platform::is_touch(cx);
        let movable = !touch && movable && matches!(self.layout.tab().root, Node::Split { .. });
        let grip = div().absolute().top_0().left_0().right_0().flex().justify_center()
            .child(div().id(("grip", id as usize)).px(theme::ICON_GAP).py(theme::TIGHT_GAP).cursor_grab()
                .invisible().group_hover(SharedString::from(format!("header-{id}")), |s| s.visible())
                .on_drag(PaneDrag(id), |_, _, _, cx| cx.new(|_| Nothing))
                .child(div().w(theme::GRIP_W).h(theme::GRIP_H).rounded_full().bg(theme::faint())));
        let roomy = width.get() >= if touch { theme::MAIN_MIN.0 } else { theme::HEADER_BUTTONS.0 };
        let zoomed = self.zoomed == Some(id) && focused;
        let mut buttons = vec![];
        if matches!(content, Content::Chat(s) if self.session(s).is_some_and(|s| s.bot.is_some())) {
            buttons.push(self.header_button(id, Act::Todos, IconName::ListTodo, None, cx));
        }
        if roomy {
            buttons.push(self.header_button(id, Act::SplitRight, IconName::Columns2, None, cx));
            buttons.push(self.header_button(id, Act::SplitDown, IconName::Rows2, None, cx));
            // Tab view already shows one pane at a time.
            if !self.tabbed {
                buttons.push(if zoomed { self.header_button(id, Act::ZoomPane, IconName::Minimize2, Some("Unzoom pane"), cx) }
                    else { self.header_button(id, Act::ZoomPane, IconName::Maximize2, None, cx) });
            }
            buttons.push(self.header_button(id, Act::ClosePane, IconName::Close, None, cx));
        }
        buttons.push(Button::new(("pane-menu", id as usize)).ghost()
            .when(!touch, |b| b.xsmall())
            .when(touch, |b| b.size(theme::TOUCH_SM))
            .when(style.capsules, |b| b.rounded(px(999.)))
            .icon(Icon::new(IconName::Ellipsis).size(if touch { theme::ICON_LG } else { theme::ICON_SM }))
            .dropdown_menu(move |menu, _, _| super::commands::fill_menu(menu, &weak, &items))
            .into_any_element());
        let (todo_count, todo_toggle) = match content {
            Content::Todos => {
                let (count, toggle) = self.todos_header(cx);
                (Some(count), toggle)
            }
            _ => (None, None),
        };
        let header = div().id(("header", id as usize)).group(SharedString::from(format!("header-{id}"))).relative()
            .h(if touch { theme::TOUCH } else { theme::ROW }).flex_none().pl(if corner { theme::TIGHT_GAP } else { theme::PANEL_PAD }).pr(theme::TIGHT_GAP)
            .flex().items_center().gap(theme::TIGHT_GAP).when(style.glass.is_none(), |d| d.border_b_1().border_color(theme::divider()))
            .text_sm().text_color(theme::faint())
            .child(theme::width_probe(width, cx.entity_id()))
            .when(movable, |d| d.child(grip))
            .when(corner, |d| {
                let urgent = touch.then(|| self.urgent_status()).flatten();
                d.child(
                    div()
                        .relative()
                        .flex_none()
                        .child(self.header_button(id, Act::ToggleSidebar, IconName::PanelLeft, None, cx))
                        .when_some(urgent, |w, st| {
                            w.child(
                                div()
                                    .absolute()
                                    .top(px(5.))
                                    .right(px(5.))
                                    .size(px(6.))
                                    .rounded_full()
                                    .bg(theme::status_colour(st)),
                            )
                        }),
                )
            })
            .child(div().flex_1().min_w_0().flex().items_center().gap(theme::ICON_GAP)
                .map(|d| match self.tabbed {
                    true => d.child(self.pane_selector(id, touch, cx)),
                    false => d.child(div().min_w_0().truncate().child(self.header_text(content, cx))),
                })
                .children(todo_count))
            .children(todo_toggle)
            .child(header_buttons(&style, buttons))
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
        let edge = match style.edge {
            Some(e) if focused => Hsla { a: (e.a * 2.).min(1.), ..e },
            Some(e) => e,
            None if focused => theme::faint(),
            None => theme::divider(),
        };
        div().id(("pane", id as usize)).relative().size_full().flex().flex_col().rounded(theme::panel_radius()).bg(theme::pane())
            .border_1().border_color(edge).shadow(theme::panel_shadow()).overflow_hidden()
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| {
                if this.layout.tab().focus != id {
                    this.layout.focus(id);
                    this.send_layout(LayoutOp::Focus { pane: id });
                    this.sync_views(window, cx);
                }
            }))
            .on_drag_move(cx.listener(move |this, e: &DragMoveEvent<PaneDrag>, _, cx| {
                let at = if e.bounds.contains(&e.event.position) && e.drag(cx).0 != id {
                    let b = e.bounds;
                    Some((id, zone((e.event.position.x - b.left()) / b.size.width, (e.event.position.y - b.top()) / b.size.height)))
                } else { None };
                let mine = this.drop_at.is_some_and(|d| d.0 == id);
                if (at.is_some() || mine) && this.drop_at != at {
                    this.drop_at = at;
                    cx.notify();
                }
            }))
            .on_drop(cx.listener(move |this, drag: &PaneDrag, _, cx| {
                if let Some((target, zone)) = this.drop_at.take().filter(|d| d.0 == id) {
                    this.send_layout(LayoutOp::MovePane { pane: drag.0, target, drop: zone });
                }
                cx.notify();
            }))
            .child(header)
            .child(div().flex_1().min_h_0().child(body))
            .children(preview)
            .children(theme::highlight(theme::panel_radius()))
    }


    /// An empty pane's options in the order shown; digit N picks the Nth.
    pub(super) fn chooser_options(&self) -> Vec<Act> {
        use waddle_protocol::agent::Agent;
        let agents = [(Act::ChooseChat, Agent::Claude), (Act::ChooseAntigravity, Agent::Antigravity), (Act::ChooseCodex, Agent::Codex)];
        let mut acts = vec![Act::ChooseTerminal];
        acts.extend(agents.into_iter().filter(|&(_, agent)| self.can_choose(agent)).map(|(act, _)| act));
        acts
    }

    fn chooser(&self, pane: u64, cx: &mut Context<Self>) -> AnyElement {
        use waddle_protocol::agent::Agent;
        let touch = crate::platform::is_touch(cx);
        let row = |n: usize, act: Act, cx: &mut Context<Self>| {
            let icon = match act {
                Act::ChooseChat => crate::agent_icon(Agent::Claude),
                Act::ChooseAntigravity => crate::agent_icon(Agent::Antigravity),
                Act::ChooseCodex => crate::agent_icon(Agent::Codex),
                _ => Icon::new(IconName::SquareTerminal),
            };
            let style = theme::style();
            super::commands::lit_row(SharedString::from(format!("{act:?}-{pane}")), false, style.glass_hover.unwrap_or_else(theme::selected))
                .h(theme::FOOT).items_center()
                .relative().border_1().border_color(theme::divider()).text_color(theme::text())
                .when_some(style.glass, |d, glass| d.bg(glass))
                .children(theme::highlight(theme::capsule(theme::RADIUS)))
                .on_click(cx.listener(move |this, _, window, cx| this.run(act, Target::Pane(pane), window, cx)))
                .child(icon.size(theme::ICON_LG).text_color(theme::secondary()))
                .child(div().flex_1().min_w_0().truncate().child(crate::actions::action(act).label))
                .when(!touch, |d| d.child(super::commands::hint(n.to_string())))
        };
        let rows: Vec<_> = self.chooser_options().into_iter().enumerate().map(|(i, act)| row(i + 1, act, cx)).collect();
        div().size_full().p(theme::CONTENT_PAD).flex().flex_col().gap(theme::SECTION_GAP).items_center().justify_center()
            .child(div().w_full().max_w(theme::CHOOSER).flex().flex_col().gap(theme::ICON_GAP).children(rows))
            .child(div().flex().flex_col().gap(theme::TIGHT_GAP).items_center().text_center().text_sm().text_color(theme::faint())
                .child("Or pick a task, chat or terminal in the sidebar, or start a New task")
                .child("The ⋯ menu and right-click hold every action; ctrl+shift+p searches them"))
            .into_any_element()
    }

    fn header_button(&self, pane: u64, act: Act, icon: IconName, label: Option<&str>, cx: &mut Context<Self>) -> AnyElement {
        let touch = crate::platform::is_touch(cx);
        let a = crate::actions::action(act);
        let tip = format!("{}{}", label.unwrap_or(a.label), a.key.map(|k| format!("  {}", crate::actions::hint(k))).unwrap_or_default());
        Button::new(SharedString::from(format!("{act:?}-{pane}"))).ghost()
            .when(!touch, |b| b.xsmall())
            .when(theme::style().capsules, |b| b.rounded(px(999.)))
            .when(touch, |b| b.size(theme::TOUCH_SM))
            .icon(Icon::new(icon).size(if touch { theme::ICON_LG } else { theme::ICON_SM }).text_color(theme::faint()))
            .tooltip(tip)
            .on_click(cx.listener(move |this, _, window, cx| this.run(act, Target::Pane(pane), window, cx)))
            .into_any_element()
    }

    fn pane_menu(&self, pane: u64, content: &Content) -> Vec<Option<(Act, Target)>> {
        use Act::*;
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

/// A pane in tab view's list of panes.
struct PaneRow {
    id: u64,
    icon: Icon,
    title: String,
    status: Option<waddle_protocol::model::Status>,
    items: super::commands::MenuItems,
}

/// Tab view's list of the tab's panes in reading order, the shown one marked, then New pane. A
/// tap shows the pane; a long press or right-click opens its pane menu.
fn pane_list(rows: &[PaneRow], shown: u64, app: &WeakEntity<Waddle>, touch: bool, (width, max_h): (Rems, Rems), cx: &mut Context<PopoverState>) -> impl IntoElement + use<> {
    use waddle_protocol::model::Status;
    let row_h = if touch { theme::TOUCH } else { theme::ROW };
    let icon_size = if touch { theme::ICON_LG } else { theme::ICON_SM };
    let row = |id: ElementId, on: bool| div().id(id).min_h(row_h).py(theme::TIGHT_GAP).px(theme::ROW_PAD_X).rounded(theme::RADIUS)
        .flex().items_center().gap(theme::ICON_GAP).cursor_pointer()
        .when(on, |d| d.bg(theme::selected())).hover(|s| s.bg(theme::selected()));
    let panes = rows.iter().map(|r| {
        let (id, app2, items, menu_app) = (r.id, app.clone(), r.items.clone(), app.clone());
        row(("pane-list-row", r.id as usize).into(), r.id == shown)
            .child(r.icon.clone().size(icon_size).flex_none().text_color(theme::secondary()))
            .child(div().flex_1().min_w_0().line_clamp(2).text_ellipsis().text_color(theme::text()).child(r.title.clone()))
            .children(r.status.map(|s| div().flex_none().flex().items_center().gap(theme::TIGHT_GAP).text_xs()
                .text_color(if theme::status_wants_owner(s) { theme::status_colour(s) } else { theme::faint() })
                .child(if s == Status::Blocked { "needs you" } else { s.label() })
                .child(theme::status_dot(s))))
            .on_click(cx.listener(move |popover, _, window, cx| {
                popover.dismiss(window, cx);
                app2.update(cx, |this, cx| this.show_tab_pane(id, window, cx)).ok();
            }))
            .context_menu(move |menu, _, _| super::commands::fill_menu(menu, &menu_app, &items))
    }).collect::<Vec<_>>();
    let app = app.clone();
    div().w(width).flex().flex_col().gap(theme::ROW_GAP).text_sm()
        .child(div().id("pane-list-rows").max_h(max_h).overflow_y_scroll().flex().flex_col().gap(theme::ROW_GAP).children(panes))
        .child(div().h(px(1.)).mx(theme::ROW_PAD_X).my(theme::TIGHT_GAP).bg(theme::divider()))
        .child(row("pane-list-new".into(), false).text_color(theme::secondary())
            .child(Icon::new(IconName::Plus).size(icon_size).flex_none().text_color(theme::faint()))
            .child(div().flex_1().child("New pane"))
            .on_click(cx.listener(move |popover, _, window, cx| {
                popover.dismiss(window, cx);
                app.update(cx, |this, cx| this.run(Act::SplitRight, Target::Focused, window, cx)).ok();
            })))
}

#[cfg(test)]
mod tests {
    use super::{clamp_sidebar, parse_sidebar_width};
    use crate::theme;

    #[test]
    fn sidebar_width_parses_and_clamps_to_bounds() {
        assert_eq!(parse_sidebar_width(None), theme::SIDEBAR.0);
        assert_eq!(parse_sidebar_width(Some("not-a-number")), theme::SIDEBAR.0);
        assert_eq!(parse_sidebar_width(Some("NaN")), theme::SIDEBAR.0);
        assert_eq!(parse_sidebar_width(Some("50")), theme::SIDEBAR_MIN.0);
        assert_eq!(parse_sidebar_width(Some("1200")), theme::SIDEBAR_MAX.0);
        assert_eq!(parse_sidebar_width(Some("400")), 400. / theme::REM);

        assert_eq!(clamp_sidebar(5., 100.), theme::SIDEBAR_MIN.0);
        assert_eq!(clamp_sidebar(80., 100.), theme::SIDEBAR_MAX.0);
        assert_eq!(clamp_sidebar(35., 55.), 55. - theme::MAIN_MIN.0);
        assert_eq!(clamp_sidebar(35., 35.), theme::SIDEBAR_MIN.0);
    }
}
