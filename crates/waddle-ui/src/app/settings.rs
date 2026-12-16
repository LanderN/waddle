//! The Settings pane: the server's shared settings and this window's zoom, each applied as soon
//! as it changes.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::button::Button;
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::switch::Switch;
use gpui_kit::prelude::*;
use gpui_kit::*;
use waddle_protocol::agent::Agent;
use waddle_protocol::wire::ClientMsg;

use super::{Target, Waddle};
use crate::actions::Act;
use crate::theme;

const fn r(px: f32) -> Rems {
    Rems(px / theme::REM)
}

const COLUMN: Rems = r(720.);
const ROW_MIN: Rems = r(52.);
const SECTION_TOP: Rems = r(22.);
const CONTROL: Rems = r(34.);
const FIELD: Rems = r(200.);
const STEP_VALUE: Rems = r(52.);
const THEME_CARD: Rems = r(110.);
const THEME_SWATCH: Rems = r(56.);

impl Waddle {
    pub(super) fn settings_pane(&self, pane: u64, cx: &mut Context<Self>) -> AnyElement {
        let mut column = div().w_full().max_w(COLUMN).px(theme::CARD_PAD).pb(theme::CARD_PAD).flex().flex_col();
        column = column.child(section("Appearance")).child(row("Theme", None, self.theme_cards(cx)));

        column = column.child(section("Size and fonts")).child(row(
            "Zoom",
            Some("Everything: terminals, panels, text."),
            div().flex().items_center().gap(theme::ICON_GAP)
                .child(stepper("zoom", format!("{:.0}%", theme::scale() * 100.),
                    cx.listener(|this, _, window, cx| this.run(Act::ZoomOut, Target::Focused, window, cx)),
                    cx.listener(|this, _, window, cx| this.run(Act::ZoomIn, Target::Focused, window, cx))))
                .child(Button::new("zoom-reset").outline().h(CONTROL).label("Reset")
                    .on_click(cx.listener(|this, _, window, cx| this.run(Act::ZoomReset, Target::Focused, window, cx)))),
        ));

        let agents: Vec<Agent> = if self.available_agents.is_empty() { Agent::ALL.to_vec() } else { self.available_agents.clone() };
        let agent = self.settings.agent;
        column = column.child(section("Agents"))
            .child(row("Default agent", Some("Used by New task and + agent."), segmented(
                "agent",
                agents.into_iter().map(|a| (a.label(), a == agent, cx.listener(move |this, _, _, _| {
                    this.client.send(ClientMsg::SetAgent { agent: a });
                }))).collect(),
            )))
            .child(row("Run agents in their own CLI", Some("Chats open the agent's terminal UI instead of Waddle's chat view."),
                Switch::new("agent-cli").checked(self.settings.agent_cli)
                    .on_click(cx.listener(|this, on: &bool, _, _| this.client.send(ClientMsg::SetAgentCli { on: *on })))))
            .child(row("Default permission mode", None, self.mode_menu(cx)))
            .child(row("Resume after usage limits", Some("Continue paused chats when the limit resets."),
                Switch::new("auto-resume").checked(self.settings.auto_resume)
                    .on_click(cx.listener(|this, on: &bool, _, _| this.client.send(ClientMsg::SetAutoResume { on: *on })))));

        if let Some(push) = &self.hooks.push {
            column = column.child(section("Notifications")).child(row("Push notifications", None,
                Switch::new("push").checked((push.is_subscribed)())
                    .on_click(cx.listener(|this, _: &bool, window, cx| this.run(Act::TogglePush, Target::Focused, window, cx)))));
        }

        div().id(("settings", pane as usize)).size_full().overflow_y_scrollbar()
            .flex().justify_center()
            .child(column)
            .into_any_element()
    }

    /// A card per theme the server has, with its window, sidebar and pane colours; a click applies it.
    fn theme_cards(&self, cx: &mut Context<Self>) -> Div {
        let active = theme::active().name.clone();
        div().flex().flex_wrap().justify_end().gap(theme::ICON_GAP).children(self.themes.iter().enumerate().map(|(i, def)| {
            let t = theme::preview(def);
            let on = t.name == active;
            let edge = t.style.edge.unwrap_or(t.colors.divider);
            let radius = Rems(t.style.panel_radius.min(9.) / theme::REM);
            let name = def.name.clone();
            div().id(("theme", i)).w(THEME_CARD).flex().flex_col().overflow_hidden().rounded(theme::RADIUS_LG)
                .border_1().border_color(if on { theme::primary() } else { theme::divider() }).cursor_pointer()
                .hover(|s| s.border_color(theme::faint()))
                .child(div().h(THEME_SWATCH).flex().gap(theme::TIGHT_GAP).p(theme::SUBLINE_GAP + theme::ROW_GAP)
                    .bg(t.style.window.unwrap_or(t.colors.sidebar))
                    .child(div().flex_1().rounded(radius).bg(t.colors.sidebar))
                    .child(div().flex_1().rounded(radius).bg(t.colors.pane).border_1().border_color(edge)))
                .child(div().px(theme::CARD_ROW_PAD_X).py(theme::CARD_ROW_PAD_Y).border_t_1().border_color(theme::divider())
                    .text_xs().text_color(theme::text()).truncate().child(def.name.clone()))
                .on_click(cx.listener(move |this, _, _, _| this.client.send(ClientMsg::SetTheme { name: name.clone() })))
        }))
    }

    /// The default agent's permission modes; picking one makes it the default.
    fn mode_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let agent = self.settings.agent;
        let current = agent.normalize_mode(self.settings.mode.as_deref());
        let label = agent.modes().iter().find(|(v, _)| v.map(String::from) == current).map_or("Default", |(_, l)| l);
        let weak = cx.entity().downgrade();
        field_button("mode", label).dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
            for (value, label) in agent.modes() {
                let weak = weak.clone();
                let mode = value.map(String::from);
                menu = menu.item(PopupMenuItem::new(*label).checked(mode == current).on_click(move |_, _, cx| {
                    let mode = mode.clone();
                    weak.update(cx, |this, _| this.client.send(ClientMsg::SetMode { mode })).ok();
                }));
            }
            menu
        })
    }
}

/// A section's heading: faint, small capitals.
fn section(title: &str) -> Div {
    div().pt(SECTION_TOP).pb(theme::SUBLINE_GAP + theme::ROW_GAP).text_size(theme::TEXT_TINY).font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::faint()).child(title.to_uppercase())
}

/// One setting: its label and an optional description on the left, `control` on the right.
fn row(label: &str, description: Option<&str>, control: impl IntoElement) -> Div {
    div().flex().items_center().gap(theme::SECTION_GAP).min_h(ROW_MIN).py(theme::CARD_ROW_PAD_Y + theme::SUBLINE_GAP)
        .border_b_1().border_color(theme::divider())
        .child(div().flex_1().min_w_0().flex().flex_col().gap(theme::ROW_GAP)
            .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(theme::text()).child(label.to_string()))
            .children(description.map(|d| div().text_xs().text_color(theme::faint()).child(d.to_string()))))
        .child(div().flex_none().max_w(relative(0.7)).flex().justify_end().child(control))
}

type Click = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// Options side by side in one rim, the current one raised.
fn segmented(id: &'static str, options: Vec<(&'static str, bool, impl Fn(&ClickEvent, &mut Window, &mut App) + 'static)>) -> Div {
    div().flex().h(CONTROL).rounded(theme::RADIUS).overflow_hidden().border_1().border_color(theme::divider()).bg(theme::surface())
        .children(options.into_iter().enumerate().map(|(i, (label, on, click))| {
            div().id((id, i)).h_full().px(theme::PANEL_PAD).flex().items_center().text_sm().cursor_pointer()
                .map(|d| if on { d.bg(theme::selected()).text_color(theme::text()) } else { d.text_color(theme::secondary()) })
                .hover(|s| s.text_color(theme::text()))
                .on_click(click)
                .child(label)
        }))
}

/// A value between − and + buttons.
fn stepper(id: &'static str, value: String, minus: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    plus: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Div {
    let side = |i: usize, label: &'static str, click: Click| div().id((id, i)).w(CONTROL).h_full().flex().items_center().justify_center()
        .text_color(theme::secondary()).cursor_pointer().hover(|s| s.text_color(theme::text())).on_click(click).child(label);
    div().flex().items_center().h(CONTROL).rounded(theme::RADIUS).border_1().border_color(theme::divider()).bg(theme::surface())
        .child(side(0, "−", Box::new(minus)))
        .child(div().min_w(STEP_VALUE).flex().justify_center().text_sm().font_weight(FontWeight::MEDIUM).text_color(theme::text()).child(value))
        .child(side(1, "+", Box::new(plus)))
}

/// A field-shaped button with a caret, for a dropdown of choices.
fn field_button(id: &'static str, label: &str) -> Button {
    Button::new(id).outline().h(CONTROL).min_w(FIELD).child(div().w_full().flex().items_center().justify_between().gap(theme::ICON_GAP)
        .child(div().truncate().text_sm().text_color(theme::text()).child(label.to_string()))
        .child(Icon::new(IconName::ChevronDown).size(theme::ICON_SM).text_color(theme::faint())))
}
