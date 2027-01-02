//! The window's layout and main area: the active tab's panes, headers, menus, and border drags.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::menu::{ContextMenuExt, DropdownMenu};
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::{Icon, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use waddle_protocol::fold::{self, Form, Placed};
use waddle_protocol::layout::{Content, Dir, Drop, Node};
use waddle_protocol::model::Status;
use waddle_protocol::wire::LayoutOp;

use super::folds::Pose;
use super::frame::{Frame, corners, dimmed, round_corners};
use super::{Leaving, Modal, Waddle, Target};
use crate::actions::Act;
use crate::{motion, theme, ui};

#[derive(Clone)]
struct Border { path: Vec<bool>, past: usize }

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
        let viewport = crate::platform::viewport(window);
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
        let frame = self.frame(window);
        // What the strip takes from the panes' height.
        let strip_h = if frame == Frame::System { 0. } else { theme::STRIP.0 + theme::PANE_GAP.0 };
        let height = (viewport.height - top_inset - bottom_inset) / window.rem_size() - strip_h;
        let main_w = width - if beside { sidebar_w } else { 0. } - 2. * theme::PANE_GAP.0;
        self.layout.area = (
            main_w,
            height - if drop_bottom_gap { theme::PANE_GAP.0 } else { 2. * theme::PANE_GAP.0 },
        );
        // Measured as if the keyboard were closed, so opening it never switches tab view.
        let plain_h = (viewport.height - top_inset - crate::platform::safe_area_bottom(window)) / window.rem_size() - strip_h - 2. * theme::PANE_GAP.0;
        // On a desktop the splits stay however small they get, unless the window is too narrow
        // for two panes side by side.
        let narrow = crate::platform::is_touch(cx) || main_w < 2. * waddle_protocol::layout::PANE_MIN_REMS;
        let tabbed = narrow && !self.layout.tab().root.fits(main_w, plain_h);
        if tabbed != self.tabbed && self.set_tabbed(tabbed) {
            cx.defer_in(window, |this, window, cx| this.sync_views(window, cx));
        }
        #[cfg(target_family = "wasm")]
        self.accepts_paste_images.set(self.accepts_pasted_images());
        let weak = cx.entity().downgrade();
        // Placed in the room that is left, whatever is docked under the panes on touch.
        let panes = container_query(move |size, window, cx| {
            weak.update(cx, |this, cx| this.panes(size, window, cx)).unwrap_or_else(|_| div().into_any_element())
        });
        let layers: Vec<_> = self.layers(window, cx).into_iter()
            .map(|l| div().absolute().top(top_inset).left(left_inset).right(right_inset).bottom(bottom_inset).child(l)).collect();
        let beside_shown = if roomy { self.folds.sidebar(self.sidebar) } else { 0. };
        if beside_shown > 0. && beside_shown < 1. { window.request_animation_frame() }
        let over_shown = self.overlays.sidebar.sample(self.sidebar_over, motion::PLACE, motion::PLACE, window, cx);
        let side = (beside_shown > 0.).then(|| {
            div().absolute().top_0().bottom_0().left(rems((beside_shown - 1.) * sidebar_w)).flex().opacity(beside_shown)
                .child(self.sidebar(rems(sidebar_w), theme::clear(theme::sidebar(), theme::window()), window, cx))
        });
        let over = (over_shown > 0. && !roomy).then(|| {
            let over_w = self.sidebar_width.clamp(theme::SIDEBAR_MIN.0, theme::SIDEBAR_MAX.0).min(width * 0.85);
            let over = div().absolute().inset_0().occlude()
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { this.sidebar_over = false; cx.notify() }))
                .child(dimmed(over_shown, corners(window, cx)))
                .child(div().absolute().top_0().bottom_0().left(rems((over_shown - 1.) * over_w)).w(rems(over_w)).flex().when(!self.flat_panels(window), |d| d.shadow(theme::shadow()))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(self.sidebar(rems(over_w), theme::sidebar(), window, cx)));
            if self.sidebar_over { over.into_any_element() } else { motion::inert(over).into_any_element() }
        });
        // Out of sight, its cards move at once.
        if side.is_none() && over.is_none() { self.card_order = Default::default() }
        let alert = (!touch).then(|| self.alerts(window, cx)).flatten();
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
        let buttons = (frame == Frame::Own).then(|| self.window_buttons(window, cx));
        let strip = (frame != Frame::System).then(|| self.strip(frame, beside, cx));
        round_corners(div(), corners(window, cx)).relative().size_full().pt(top_inset).pb(bottom_inset).pl(left_inset).pr(right_inset).flex().flex_col().bg(theme::backdrop()).text_color(theme::text())
            .font_family(theme::font_ui()).text_size(theme::TEXT)
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::command_key))
            .on_drag_move(cx.listener(|this, e: &DragMoveEvent<SidebarBorder>, window, cx| {
                let visible = window.fully_visible_bounds();
                let viewport_w = visible.size.width.min(crate::platform::viewport(window).width) / window.rem_size();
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
                .children(side)
                .child(div().flex_1().when(beside, |d| d.ml(rems(sidebar_w))).min_w_0().min_h_0().flex().flex_col().children(strip)
                    .child(div().flex_1().min_h_0().flex().p(theme::PANE_GAP).when(drop_bottom_gap, |d| d.pb_0()).when(strip_h > 0., |d| d.pt_0()).child(panes)))
                .when(beside, |d| d.child(sidebar_handle))
                .children(alert)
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
            .children(layers)
            .children(buttons)
    }
}

/// A pane header's buttons, in one glass capsule.
fn header_buttons(buttons: Vec<AnyElement>) -> AnyElement {
    ui::glass(div().flex_none().flex().items_center().gap(theme::ROW_GAP).px(theme::TIGHT_GAP).py(theme::ROW_GAP).children(buttons), theme::CAPSULE)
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
    /// What covers the window, bottom to top: the Settings or Automations modal, the image viewer,
    /// the prefix sheet, then a dialog fading out and the open one. The modal comes first since the
    /// automation editor opens over it.
    fn layers(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let r = corners(window, cx);
        let layer = |id: ElementId, open: bool, shown: f32, scrim: bool, child: AnyElement| {
            let layer = div().id(id).absolute().inset_0()
                .when(scrim, |d| d.child(dimmed(shown, r)))
                .child(motion::risen(shown, child));
            if open { layer.into_any_element() } else { motion::inert(layer).into_any_element() }
        };
        let mut layers = vec![];

        let shown = self.overlays.modal.sample(self.modal.is_some(), motion::OPEN, motion::CLOSE, window, cx);
        self.overlays.last_modal = self.modal.or(self.overlays.last_modal.filter(|_| shown > 0.));
        match self.overlays.last_modal {
            Some(m) => {
                let modal = match m { Modal::Settings => self.settings_modal(cx), Modal::Automations => self.automations_modal(cx) };
                layers.push(layer("modal-layer".into(), self.modal.is_some(), shown, true, modal));
            }
            None => self.settings_form = None,
        }

        let dialog = self.dialog(window, cx);
        let image = self.image_overlay(window, cx);
        if dialog.is_none() { layers.extend(image) }

        let shown = self.overlays.prefix.sample(self.prefix, motion::OPEN, motion::CLOSE, window, cx);
        if shown > 0. { layers.push(layer("prefix-layer".into(), self.prefix, shown, false, self.prefix_sheet(cx))) }

        let shown = self.leaving.shown.sample(false, motion::OPEN, motion::CLOSE, window, cx);
        self.swap_leaving();
        let leaving = self.dialog(window, cx);
        self.swap_leaving();
        let nth = self.leaving.nth;
        match leaving {
            Some(d) if shown > 0. => layers.push(layer(("dialog-layer", nth).into(), false, shown, true, d)),
            Some(_) => self.leaving = Leaving { nth, ..Default::default() },
            None => {}
        }

        let shown = self.overlays.dialog.sample(dialog.is_some(), motion::OPEN, motion::CLOSE, window, cx);
        layers.extend(dialog.map(|d| layer(("dialog-layer", nth + 1).into(), true, shown, true, d)));

        let sudo_open = !self.sudo_requests.is_empty();
        let sudo_shown = self.overlays.sudo.sample(sudo_open, motion::OPEN, motion::CLOSE, window, cx);
        self.overlays.last_sudo = self.sudo_requests.first().cloned().or_else(|| self.overlays.last_sudo.clone().filter(|_| sudo_shown > 0.));
        if let Some(req) = self.overlays.last_sudo.clone() {
            let extra = self.sudo_requests.len().saturating_sub(1);
            layers.push(layer("sudo-layer".into(), sudo_open, sudo_shown, true, self.sudo_overlay(&req, extra, cx)));
        }
        layers
    }

    /// Approval prompt for a pending remote `sudo` request.
    fn sudo_overlay(&self, req: &waddle_protocol::model::SudoRequest, extra: usize, cx: &mut Context<Self>) -> AnyElement {
        let touch = crate::platform::is_touch(cx);
        let now_s = crate::platform::now_secs().max(0) as u64;
        let remaining = (req.expires_ms / 1000).saturating_sub(now_s);
        let who = match &req.rhost {
            Some(r) => format!("{} from {r}", req.user),
            None => req.user.clone(),
        };
        let (id_allow, id_deny) = (req.id.clone(), req.id.clone());
        let header = div()
            .flex()
            .items_center()
            .gap(theme::ICON_GAP)
            .child(Icon::new(IconName::ShieldAlert).size(theme::ICON_LG).text_color(theme::warning()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(format!("sudo on {}", req.host)),
            )
            .child(
                div()
                    .flex_none()
                    .font_family(theme::font_mono())
                    .text_xs()
                    .text_color(if remaining <= 10 { theme::warning() } else { theme::faint() })
                    .child(format!("{remaining}s")),
            );
        let cmd_box = div()
            .p(theme::ICON_GAP)
            .rounded(theme::RADIUS_SM)
            .bg(theme::in_pane(theme::sidebar()))
            .border_1()
            .border_color(theme::divider())
            .child(
                div()
                    .id("sudo-command")
                    .max_h(theme::LIST_SM)
                    .overflow_y_scrollbar()
                    .font_family(theme::font_mono())
                    .text_size(theme::code_size())
                    .text_color(theme::text())
                    .child(req.command.clone()),
            );
        let card = div()
            .id("sudo-dialog")
            .w_full()
            .max_w(theme::DIALOG)
            .p(if touch { theme::CONTENT_PAD } else { theme::CARD_PAD })
            .flex()
            .flex_col()
            .gap(theme::ICON_GAP)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(header)
            .child(div().text_xs().text_color(theme::faint()).child(who))
            .child(cmd_box)
            .child(
                div()
                    .pt(theme::ICON_GAP)
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(theme::ICON_GAP)
                    .when(extra > 0, |d| {
                        d.child(div().text_xs().text_color(theme::faint()).child(format!("+{extra} more")))
                            .child(div().flex_1())
                    })
                    .child(ui::text_button("sudo-deny", "Deny", None, touch).on_click(cx.listener(move |this, _, _, cx| {
                        this.answer_sudo(id_deny.clone(), false, cx);
                    })))
                    .child(ui::text_button("sudo-allow", "Allow", Some(theme::primary()), touch).on_click(cx.listener(move |this, _, _, cx| {
                        this.answer_sudo(id_allow.clone(), true, cx);
                    }))),
            );
        div()
            .id("sudo-scrim")
            .absolute()
            .inset_0()
            .occlude()
            .p(if touch { theme::PANEL_PAD } else { theme::CONTENT_PAD })
            .flex()
            .items_center()
            .justify_center()
            .child(ui::panel(card, theme::surface()))
            .into_any_element()
    }

    /// The open dialog.
    fn dialog(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.new_task_modal(window, cx)
            .or_else(|| self.picker_overlay(cx))
            .or_else(|| self.removing_overlay(cx))
            .or_else(|| self.removing_bot_overlay(cx))
            .or_else(|| self.renaming_overlay(cx))
            .or_else(|| self.automation_overlay(cx))
            .or_else(|| self.closing_overlay(cx))
    }

    pub(super) fn toggle_sidebar(&mut self, window: &Window, cx: &App) {
        let width = window.fully_visible_bounds().size.width.min(crate::platform::viewport(window).width) / window.rem_size();
        if roomy(width) {
            self.sidebar = !self.sidebar;
            if !cx.reduce_motion() { self.folds.slide(self.sidebar, clamp_sidebar(self.sidebar_width, width)) }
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
    fn prefix_sheet(&self, cx: &mut Context<Self>) -> AnyElement {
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
        let card = ui::panel(div().p(theme::CARD_PAD).flex().flex_col().gap(theme::SECTION_GAP)
            .child(div().text_size(theme::TEXT_NOTE).text_color(theme::faint()).font_family(theme::font_mono()).child("ctrl+b"))
            .child(div().flex().gap(theme::HINT_GAP).child(column(&rows[..half])).child(column(&rows[half..]))), theme::surface());
        div().id("prefix-sheet").absolute().inset_0().occlude().flex().items_center().justify_center()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { this.prefix = false; cx.notify() }))
            .child(card).into_any_element()
    }

    /// The key mode and the last error, floating over the main area's bottom right corner so
    /// they never resize panes; None when there is neither, once the last has slid out.
    fn alerts(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let mode = self.resizing.then_some("RESIZE  h/j/k/l, any other key ends");
        let on = mode.is_some() || self.error.is_some();
        let shown = self.overlays.alert.sample(on, motion::ALERT, motion::ALERT, window, cx);
        if on { self.overlays.last_alert = (mode, self.error.clone()) }
        if shown == 0. { return None }
        let (mode, error) = self.overlays.last_alert.clone();
        let alert = div().absolute().bottom(theme::PANE_GAP * 2.).right(theme::PANE_GAP.to_pixels(window.rem_size()) * 2. + motion::alert_offset(shown)).opacity(shown).max_w(relative(0.6)).px(theme::ICON_GAP).py(theme::TIGHT_GAP)
            .rounded(theme::RADIUS).bg(theme::surface()).border_1().border_color(theme::divider()).shadow(theme::shadow()).text_size(theme::TEXT_NOTE)
            .flex().items_center().gap(theme::ICON_GAP).min_w_0()
            .when_some(mode, |d, m| d.child(div().flex_none().px(theme::ICON_GAP).rounded(theme::RADIUS_SM).bg(theme::warning()).text_xs()
                .text_color(theme::pane()).font_weight(FontWeight::SEMIBOLD).child(m)))
            .when_some(error, |d, e| d.child(div().id("error").min_w_0().truncate()
                .text_color(theme::error()).cursor_pointer().child(e)
                .on_click(cx.listener(|this, _, _, cx| { this.error = None; cx.notify() }))));
        Some(if on { alert.into_any_element() } else { motion::inert(alert).into_any_element() })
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
                (1, Status::Blocked) => "needs you".to_string(),
                (1, _) => s.label().to_string(),
                _ => format!("{n} {}", s.label()),
            };
            let c = theme::status_colour(s);
            ui::pill(c).child(text)
        });
        let trigger = ui::ghost_button(Button::new("pane-selector")).w_full().justify_start()
            .h(if touch { theme::TOUCH_SM } else { theme::CHIP }).px(theme::TIGHT_GAP)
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
    fn pane_status(&self, content: &Content, cx: &App) -> Option<Status> {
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
            Content::Review { .. } => Icon::new(IconName::FileDiff),
            Content::Terminal { .. } => Icon::new(IconName::SquareTerminal),
            Content::Empty => Icon::new(IconName::Plus),
            Content::Todos => Icon::new(IconName::ListTodo),
        }
    }

    /// The active tab's panes in `size`, or its zoomed or tab view's one pane, each where
    /// `place_panes` puts it.
    fn panes(&mut self, size: Size<Pixels>, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let rem = window.rem_size();
        let area = (size.width / rem, size.height / rem);
        let focused = self.layout.tab().focus;
        let alone = self.tabbed || self.zoomed == Some(focused);
        let root = match alone {
            true => Node::Pane { id: focused, content: self.layout.focused().1 },
            false => self.layout.tab().root.clone(),
        };
        let (placement, poses, moving) = self.place_panes(&root, alone, area, cx);
        if moving { window.request_animation_frame() }
        let mut contents = Vec::new();
        root.panes(&mut contents);
        let panes: Vec<_> = placement.panes.iter().filter_map(|placed| {
            let content = &contents.iter().find(|c| c.0 == placed.pane)?.1;
            Some(self.pane(placed, poses.get(&placed.pane)?, content, window, cx))
        }).collect();
        let dividers: Vec<_> = placement.dividers.iter().map(|d| {
            let key = d.path.iter().map(|&s| if s { '1' } else { '0' }).collect::<String>();
            div().id(SharedString::from(format!("border-{key}-{}", d.past))).absolute()
                .left(rems(d.rect.x)).top(rems(d.rect.y)).w(rems(d.rect.w)).h(rems(d.rect.h))
                .map(|e| match d.dir { Dir::Right => e.cursor_col_resize(), Dir::Down => e.cursor_row_resize() })
                .on_drag(Border { path: d.path.clone(), past: d.past }, |_, _, _, cx| cx.new(|_| Nothing))
        }).collect();
        div().id("panes").relative().size_full()
            .on_drag_move(cx.listener(move |this, e: &DragMoveEvent<Border>, window, cx| {
                let Border { path, past } = e.drag(cx);
                let Some(d) = placement.dividers.iter().find(|d| (&d.path, &d.past) == (path, past)) else { return };
                let at = match d.dir {
                    Dir::Right => (e.event.position.x - e.bounds.left()) / window.rem_size(),
                    Dir::Down => (e.event.position.y - e.bounds.top()) / window.rem_size(),
                } - theme::PANE_GAP.0 / 2.;
                let ratio = this.divider_ratio(&placement, d, area, at, cx);
                this.layout.set_ratio(&d.path, ratio);
                this.dragged = Some((d.path.clone(), ratio));
                cx.notify();
            }))
            .children(panes)
            .children(dividers)
            .into_any_element()
    }

    fn exit_code(&self, address: &str) -> Option<i64> {
        self.finished.iter().find(|t| t.address == address).and_then(|t| t.exit_code)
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
            Content::Review { .. } => "Review".into(),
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
                    .map(|_| match self.exit_code(address) {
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
        }
    }

    /// A pane drawn at `pose`: open, with its content at the size it has once in place, or folded.
    fn pane(&self, placed: &Placed, pose: &Pose, content: &Content, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let id = placed.pane;
        let open = matches!(placed.form, Form::Open { .. });
        let focused = open && self.layout.tab().focus == id;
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
        let radius = if open { theme::panel_radius() } else { theme::RADIUS_XL };
        let fill = if open { theme::pane_fill() } else { theme::clear(theme::folded(), theme::window()) };
        let frame = div().id((if open { "pane" } else { "folded-pane" }, id as usize)).absolute()
            .left(rems(pose.rect.x)).top(rems(pose.rect.y)).w(rems(pose.rect.w)).h(rems(pose.rect.h))
            .rounded(radius).border_1().border_color(if focused { theme::edge().opacity(2.) } else { theme::edge() })
            .bg(fill).when(!self.flat_panels(window), |d| d.shadow(theme::panel_shadow(fill))).overflow_hidden()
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
            }));
        let frame = if open {
            self.open_pane(frame, placed, pose, content, window, cx)
        } else {
            self.folded_pane(frame, placed, pose, content, window, cx)
        };
        frame.children(preview).child(theme::highlight(radius)).into_any_element()
    }

    /// The header's arrow, which turns while the pane folds or opens.
    fn fold_arrow(&self, pose: &Pose) -> Icon {
        Icon::new(IconName::ChevronDown).size(theme::ICON_SM).flex_none().text_color(theme::faint())
            .rotate(radians(pose.arrow.to_radians()))
    }

    /// A folded pane in `frame`: its arrow, status dot and name along a bar, with a terminal's last
    /// line, or down a strip. A click opens it.
    fn folded_pane(&self, frame: Stateful<Div>, placed: &Placed, pose: &Pose, content: &Content, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let id = placed.pane;
        let name = self.header_text(content, cx);
        let term = match content { Content::Terminal { address, .. } => self.terms.get(address), _ => None };
        let failed = matches!(content, Content::Terminal { address, .. } if self.exit_code(address).is_some_and(|code| code != 0));
        let status = match self.pane_status(content, cx) {
            _ if failed => Status::Blocked,
            Some(s @ (Status::Blocked | Status::Done | Status::Working)) => s,
            _ if term.is_some_and(|t| t.read(cx).unread) => Status::Done,
            s => s.unwrap_or(Status::Ended),
        };
        // It covers the pane, whose click opens it.
        let toggle = (placed.rect.x == 0. && placed.rect.y == 0.)
            .then(|| div().flex_none().occlude().child(self.header_button(id, Act::ToggleSidebar, IconName::PanelLeft, None, cx)));
        let corner = toggle.is_some();
        // Its size once folded, so a move doesn't shift it.
        let rem = window.rem_size();
        let label = div().w(rem * placed.rect.w - px(2.)).h(rem * placed.rect.h - px(2.)).flex().items_center().gap(theme::ICON_GAP).text_sm().text_color(theme::faint())
            .children(toggle).child(self.fold_arrow(pose)).child(theme::status_dot(status));
        // A bar beside others is too short for more than its name.
        let roomy = placed.rect.w >= theme::HEADER_BUTTONS.0;
        let label = if placed.form == Form::Strip {
            // The strip's length less its padding, arrow and dot.
            let room = placed.rect.h - 2. * theme::PANEL_PAD.0 - theme::ICON_SM.0 - theme::DOT.0 - 2. * theme::ICON_GAP.0;
            label.flex_col().py(theme::PANEL_PAD).child(ui::sideways(&name, theme::TEXT_SIDE, room, theme::faint(), window))
        } else {
            label.pl(if corner { theme::TIGHT_GAP } else { theme::PANEL_PAD }).pr(theme::PANEL_PAD)
                .child(div().flex_none().max_w(relative(0.7)).truncate().child(name))
                .child(div().flex_1().min_w_0().flex().justify_end().font_family(theme::font_mono()).text_size(theme::TEXT_TINY)
                    .child(div().min_w_0().truncate().children(term.filter(|_| roomy).map(|t| t.read(cx).last_line()))))
        };
        let (items, app) = (self.pane_menu(id, content), cx.entity().downgrade());
        frame.cursor_pointer().child(motion::light(false, true, theme::clear(theme::card(), theme::folded()), theme::panel_radius()))
            .on_click(cx.listener(move |this, _, window, cx| this.focus_on(id, window, cx)))
            .child(div().id(("folded-label", id as usize)).size_full().child(label)
                .context_menu(move |menu, _, _| super::commands::fill_menu(menu, &app, &items)))
    }

    fn open_pane(&self, frame: Stateful<Div>, placed: &Placed, pose: &Pose, content: &Content, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let id = placed.pane;
        let focused = self.layout.tab().focus == id;
        let foldable = self.foldable(id);
        let corner = placed.rect.x == 0. && placed.rect.y == 0.;
        let width = placed.rect.w;
        let body: AnyElement = match content {
            Content::Chat(sid) => match self.chats.get(sid) {
                Some(chat) => chat.clone().into_any_element(),
                None => div().into_any_element(),
            },
            Content::Subagent { session, tool } => match self.agents.get(&(session.clone(), tool.clone())) {
                Some(view) => view.clone().into_any_element(),
                None => div().into_any_element(),
            },
            Content::Review { session, .. } => match self.review_views.get(session) {
                Some(view) => view.clone().into_any_element(),
                None => div().into_any_element(),
            },
            Content::Terminal { address, .. } => match self.terms.get(address) {
                Some(t) => div().size_full().p(theme::TIGHT_GAP).child(t.clone()).into_any_element(),
                None => div().into_any_element(),
            },
            Content::Empty => self.chooser(id, cx),
            Content::Todos => self.todos_pane(id, width, cx),
        };
        let items = self.pane_menu(id, content);
        let weak = cx.entity().downgrade();
        let (items2, weak2) = (items.clone(), weak.clone());
        let touch = crate::platform::is_touch(cx);
        let movable = !touch && foldable;
        let grip = div().absolute().top_0().left_0().right_0().flex().justify_center()
            .child(div().id(("grip", id as usize)).px(theme::ICON_GAP).py(theme::TIGHT_GAP).cursor_grab()
                .invisible().group_hover(SharedString::from(format!("header-{id}")), |s| s.visible())
                .on_drag(PaneDrag(id), |_, _, _, cx| cx.new(|_| Nothing))
                .child(div().w(theme::GRIP_W).h(theme::GRIP_H).rounded_full().bg(theme::faint())));
        let roomy = width >= if touch { theme::MAIN_MIN.0 } else { theme::HEADER_BUTTONS.0 };
        let zoomed = self.zoomed == Some(id) && focused;
        let mut buttons = vec![];
        if matches!(content, Content::Chat(s) if self.session(s).is_some_and(|s| s.bot.is_some())) {
            buttons.push(self.header_button(id, Act::Todos, IconName::ListTodo, None, cx));
        }
        if matches!(content, Content::Chat(s) if self.session(s).is_some_and(|s| !s.cli && s.bot.is_none())) {
            buttons.push(self.header_button(id, Act::Review, IconName::FileDiff, None, cx));
        }
        if roomy {
            buttons.push(self.header_button(id, Act::SplitRight, IconName::Columns2, None, cx));
            buttons.push(self.header_button(id, Act::SplitDown, IconName::Rows2, None, cx));
            if foldable {
                let pin = if self.layout.tab().pinned.contains(&id) { Act::LetFold } else { Act::KeepOpen };
                buttons.push(self.header_button(id, pin, IconName::Pin, None, cx));
            }
            // Tab view already shows one pane at a time.
            if !self.tabbed {
                buttons.push(if zoomed { self.header_button(id, Act::ZoomPane, IconName::Minimize2, Some("Unzoom pane"), cx) }
                    else { self.header_button(id, Act::ZoomPane, IconName::Maximize2, None, cx) });
            }
            buttons.push(self.header_button(id, Act::ClosePane, IconName::Close, None, cx));
        }
        buttons.push(ui::ghost_button(Button::new(("pane-menu", id as usize)))
            .when(!touch, |b| b.xsmall())
            .when(touch, |b| b.size(theme::TOUCH_SM))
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
        let header_h = if touch { theme::TOUCH } else { theme::ROW };
        let header = div().id(("header", id as usize)).group(SharedString::from(format!("header-{id}"))).relative()
            .h(header_h).flex_none().pl(if corner { theme::TIGHT_GAP } else { theme::PANEL_PAD }).pr(theme::TIGHT_GAP)
            .flex().items_center().gap(theme::TIGHT_GAP)
            .text_sm().text_color(theme::faint())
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
            .child(div().id(("title", id as usize)).h_full().flex_1().min_w_0().flex().items_center().gap(theme::ICON_GAP)
                .when(foldable, |d| d.cursor_pointer().child(self.fold_arrow(pose))
                    // Letting go of the pane's grip over its own header is no click.
                    .on_click(cx.listener(move |this, _, window, cx| if !cx.has_active_drag() { this.toggle_fold(id, window, cx) })))
                .map(|d| match self.tabbed {
                    true => d.child(self.pane_selector(id, touch, cx)),
                    false => d.child(div().min_w_0().truncate().child(self.header_text(content, cx))),
                })
                .children(todo_count))
            .children(todo_toggle)
            .child(header_buttons(buttons))
            .context_menu(move |menu, _, _| super::commands::fill_menu(menu, &weak2, &items2));
        // The size once in place, less the rim and the header, so a move never wraps text again or
        // resizes a terminal at each step. A chat's height follows the move, which wraps nothing and
        // keeps its composer in view.
        let rem = window.rem_size();
        let height = match content {
            Content::Chat(_) => pose.rect.h.max(placed.rect.h.min(fold::CHAT_MIN.1)),
            _ => placed.rect.h,
        };
        let (w, h) = (rem * placed.rect.w - px(2.), rem * (height - header_h.0) - px(2.));
        // A chat's centred column stays centred in the frame while it moves.
        let margin = |w: f32| match (content, self.settings.chat_width) {
            (Content::Chat(_) | Content::Subagent { .. }, Some(cap)) => (w - cap as f32 / theme::REM).max(0.) / 2.,
            _ => 0.,
        };
        let shift = rems(margin(pose.rect.w) - margin(placed.rect.w));
        frame.flex().flex_col()
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| {
                if this.layout.tab().focus != id { this.focus_on(id, window, cx) }
            }))
            .child(header)
            .child(div().flex_none().ml(shift).w(w).h(h).child(body))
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
            ui::glass(ui::lit_row(SharedString::from(format!("{act:?}-{pane}")), false, theme::glass_hover())
                .h(theme::FOOT).items_center().text_color(theme::text())
                .on_click(cx.listener(move |this, _, window, cx| this.run(act, Target::Pane(pane), window, cx)))
                .child(icon.size(theme::ICON_LG).text_color(theme::secondary()))
                .child(div().flex_1().min_w_0().truncate().child(crate::actions::action(act).label))
                .when(!touch, |d| d.child(ui::hint(n.to_string()))), theme::CAPSULE)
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
        // A pinned pane's pin is lit; the sidebar's button leaves the focus and a folded pane alone.
        let colour = if act == Act::LetFold { theme::warning() } else { theme::faint() };
        let target = if act == Act::ToggleSidebar { Target::Focused } else { Target::Pane(pane) };
        let tip = format!("{}{}", label.unwrap_or(a.label), a.key.map(|k| format!("  {}", crate::actions::hint(k))).unwrap_or_default());
        ui::ghost_button(Button::new(SharedString::from(format!("{act:?}-{pane}"))))
            .when(!touch, |b| b.xsmall())
            .when(touch, |b| b.size(theme::TOUCH_SM))
            .icon(Icon::new(icon).size(if touch { theme::ICON_LG } else { theme::ICON_SM }).text_color(colour))
            .tooltip(tip)
            .on_click(cx.listener(move |this, _, window, cx| this.run(act, target.clone(), window, cx)))
            .into_any_element()
    }

    fn pane_menu(&self, pane: u64, content: &Content) -> Vec<Option<(Act, Target)>> {
        use Act::*;
        let t = Target::Pane(pane);
        let mut items: Vec<Option<_>> = [SplitRight, SplitDown, ZoomPane].into_iter()
            .chain(self.fold_acts(pane)).chain([ClosePane]).map(|a| Some((a, t.clone()))).collect();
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
    status: Option<Status>,
    items: super::commands::MenuItems,
}

/// Tab view's list of the tab's panes in reading order, the shown one marked, then New pane. A
/// tap shows the pane; a long press or right-click opens its pane menu.
fn pane_list(rows: &[PaneRow], shown: u64, app: &WeakEntity<Waddle>, touch: bool, (width, max_h): (Rems, Rems), cx: &mut Context<PopoverState>) -> impl IntoElement + use<> {
    let row_h = if touch { theme::TOUCH } else { theme::ROW };
    let icon_size = if touch { theme::ICON_LG } else { theme::ICON_SM };
    let row = |id: ElementId, on: bool| div().id(id).min_h(row_h).py(theme::TIGHT_GAP).px(theme::ROW_PAD_X).rounded(theme::RADIUS)
        .flex().items_center().gap(theme::ICON_GAP).cursor_pointer()
        .child(motion::light(on, true, theme::selected(), theme::RADIUS));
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
