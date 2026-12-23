//! The window's frame where Waddle draws it instead of the system (`HostHooks::own_frame`): the
//! strip over the panes, the window buttons, and what keeps to the window's rounded corners.
//! gpui-component's root view draws the shadow and the rim, and resizes from the edges.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, window_corner_radii};
use gpui_kit::prelude::*;
use gpui_kit::*;
use waddle_protocol::time;

use super::Waddle;
use crate::{theme, ui};

/// Who draws the frame and its buttons.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Frame {
    System,
    /// Waddle, on Linux: the strip holds the window buttons.
    Own,
    /// macOS draws its traffic lights over the top left corner, where the sidebar or the strip
    /// leaves room for them.
    Lights,
}

/// The window's rounded corners inside the rim, none in a frame the system draws.
pub(super) fn corners(window: &Window, cx: &App) -> Corners<Pixels> {
    window_corner_radii(window, cx).map(|r| (*r - px(1.)).max(px(0.)))
}

/// Fits what fills the window to its `corners`: GPUI clips children to a rectangle.
pub(super) fn round_corners<E: Styled>(e: E, r: Corners<Pixels>) -> E {
    e.rounded_tl(r.top_left).rounded_tr(r.top_right).rounded_bl(r.bottom_left).rounded_br(r.bottom_right)
}

/// The dimmed window under a dialog, a modal or the floating sidebar.
pub(super) fn dimmed(shown: f32, r: Corners<Pixels>) -> Div {
    round_corners(div().absolute().inset_0().bg(theme::scrim()).opacity(shown), r)
}

impl Waddle {
    pub(super) fn frame(&self, window: &Window) -> Frame {
        if !self.hooks.own_frame { return Frame::System }
        if cfg!(target_os = "macos") { return Frame::Lights }
        // The compositor has the last word.
        match window.window_decorations() {
            Decorations::Client { .. } => Frame::Own,
            Decorations::Server => Frame::System,
        }
    }

    /// The sidebar and the panes cast no shadow in a frame of our own: it would fill the window's
    /// rounded corners, outside the curve.
    pub(super) fn flat_panels(&self, window: &Window) -> bool {
        self.frame(window) == Frame::Own
    }

    /// Makes `e` act as a title bar: dragging moves the window, a double click maximizes or
    /// restores it, a right click opens the window's menu.
    pub(super) fn title_bar(e: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
        e.on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, window, _| {
            // The focus stays where it is.
            window.prevent_default();
            this.moving_window = ev.click_count == 1;
            if ev.click_count == 2 {
                if cfg!(target_os = "macos") { window.titlebar_double_click() } else { window.zoom_window() }
            }
        }))
        .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, _| {
            if std::mem::take(&mut this.moving_window) && ev.pressed_button == Some(MouseButton::Left) { window.start_window_move() }
        }))
        .on_mouse_down(MouseButton::Right, |ev, window, _| window.show_window_menu(ev.position))
    }

    /// The strip over the panes: the active tab's task with its first repo and branch, or its bot.
    pub(super) fn strip(&self, frame: Frame, beside: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (name, detail) = match (self.tab_task(), &self.layout.tab().task) {
            (Some(task), _) => {
                let repo = self.reviews.get(&task).and_then(|r| r.first());
                (self.heading_name(&task, &self.task_repos(&task)).name,
                    repo.map(|r| [Some(r.repo.as_str()), r.branch.as_deref()].into_iter().flatten().collect::<Vec<_>>().join(" · ")))
            }
            (None, Some(bot)) => (time::path_name(bot), None),
            (None, None) => (String::new(), None),
        };
        Self::title_bar(div().id("strip"), cx).flex_none().h(theme::STRIP + theme::PANE_GAP * 2.)
            .pl(if frame == Frame::Lights && !beside { theme::LIGHTS } else { theme::PANE_GAP + theme::PANEL_PAD })
            .pr(if frame == Frame::Own { theme::PANE_GAP * 2. + theme::STRIP * 3. + theme::ICON_GAP * 2. } else { theme::PANE_GAP })
            .flex().items_center().gap(theme::ICON_GAP).text_sm().text_color(theme::secondary())
            .child(div().flex_none().max_w_full().truncate().child(name))
            .child(div().flex_1().min_w_0().truncate().text_xs().text_color(theme::faint()).children(detail))
    }

    /// Minimize, maximize or restore, and close, over everything else so a dialog doesn't block them.
    pub(super) fn window_buttons(&self, window: &Window, cx: &App) -> impl IntoElement + use<> {
        let can = window.window_controls();
        let button = |id: &'static str, icon: IconName, hover: Hsla, act: fn(&mut Window)| {
            ui::round_icon_button(id, Icon::new(icon).size(theme::ICON_SM), theme::STRIP, hover, cx)
                .on_click(move |_, window, _| act(window))
        };
        let zoom = if window.is_maximized() { IconName::Copy } else { IconName::Square };
        div().absolute().top(theme::PANE_GAP).right(theme::PANE_GAP).occlude().flex().gap(theme::ICON_GAP)
            .when(can.minimize, |d| d.child(button("window-minimize", IconName::Minus, theme::glass_hover(), |w| w.minimize_window())))
            .when(can.maximize, |d| d.child(button("window-zoom", zoom, theme::glass_hover(), |w| w.zoom_window())))
            .child(button("window-close", IconName::Close, ui::tinted(theme::error()).1, Window::remove_window))
    }
}
