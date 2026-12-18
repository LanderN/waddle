//! The Settings pane: the server's shared settings and this window's zoom, each applied as soon
//! as it changes.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, Sizable};
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::switch::Switch;
use gpui_kit::prelude::*;
use gpui_kit::*;
use waddle_protocol::agent::Agent;
use waddle_protocol::layout::Content;
use waddle_protocol::model::Fonts;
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
pub(super) const CONTROL: Rems = r(34.);
const FIELD: Rems = r(200.);
const STEP_VALUE: Rems = r(52.);
const THEME_CARD: Rems = r(110.);
const THEME_SWATCH: Rems = r(56.);
const FIELD_WIDE: Rems = r(320.);

/// The Chat width choices, in px at 100% zoom.
const CHAT_WIDTHS: [(Option<u32>, &str); 4] = [(None, "Full"), (Some(960), "960"), (Some(800), "800"), (Some(720), "720")];

/// The most font names a font field's list shows.
const FONT_LIST_MAX: usize = 200;
const FONT_LIST_H: f32 = 320.;

/// The Settings pane's text fields, kept while a pane shows Settings.
pub(super) struct Form {
    timer: Entity<InputState>,
    folder: Entity<InputState>,
    fonts: [Entity<InputState>; 3],
    /// The font families the system has, for the font fields' lists.
    font_names: Vec<String>,
    /// The folder field shows in place of "+ Add folder".
    adding_folder: bool,
    _subs: Vec<Subscription>,
}

impl Form {
    fn fields(&self) -> impl Iterator<Item = &Entity<InputState>> {
        [&self.timer, &self.folder].into_iter().chain(&self.fonts)
    }
}

impl Waddle {
    pub(super) fn settings_pane(&self, pane: u64, cx: &mut Context<Self>) -> AnyElement {
        let mut column = div().w_full().max_w(COLUMN).px(theme::CARD_PAD).pb(theme::CARD_PAD).flex().flex_col();
        column = column.child(section("Appearance")).child(row("Theme", None, self.theme_cards(cx)));

        column = column.child(section("Size and fonts"));
        column = column.child(row(
            "Zoom",
            Some("Everything: terminals, panels, text."),
            div().flex().items_center().gap(theme::ICON_GAP)
                .child(stepper("zoom", format!("{:.0}%", theme::scale() * 100.),
                    cx.listener(|this, _, window, cx| this.run(Act::ZoomOut, Target::Focused, window, cx)),
                    cx.listener(|this, _, window, cx| this.run(Act::ZoomIn, Target::Focused, window, cx))))
                .child(control_button(Button::new("zoom-reset"), cx).h(CONTROL).label("Reset")
                    .on_click(cx.listener(|this, _, window, cx| this.run(Act::ZoomReset, Target::Focused, window, cx)))),
        ));
        let width = self.settings.chat_width;
        column = column.child(row("Chat width", None, segmented(
            "chat-width",
            CHAT_WIDTHS.into_iter().map(|(w, label)| (label, w == width, cx.listener(move |this, _, _, _| {
                this.client.send(ClientMsg::SetChatWidth { width: w });
            }))).collect(),
        )));
        if let Some(form) = &self.settings_form {
            let f = &self.settings.fonts;
            column = column
                .child(row("Terminal font", None, div().flex().items_center().gap(theme::ICON_GAP)
                    .child(self.font_field(form, FontField::Terminal, cx))
                    .child(self.size_stepper("terminal-size", f.terminal_size, |f| &mut f.terminal_size, cx))))
                .child(row("Code font", Some("Code in chats and diffs."), div().flex().items_center().gap(theme::ICON_GAP)
                    .child(self.font_field(form, FontField::Code, cx))
                    .child(self.size_stepper("code-size", f.code_size, |f| &mut f.code_size, cx))))
                .child(row("Interface font", None, self.font_field(form, FontField::Ui, cx)))
                .child(font_preview());
        }

        let agents: Vec<Agent> = if self.available_agents.is_empty() { Agent::ALL.to_vec() } else { self.available_agents.clone() };
        let agent = self.settings.agent;
        column = column.child(section("Agents"))
            .child(row("Default agent", Some("Used by New task and New pane."), segmented(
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

        if let Some(form) = &self.settings_form {
            column = column.child(section("Projects"))
                .child(row("Project folders", Some("Where New task looks for repos."), self.folder_chips(form, cx)))
                .child(section("Time tracking"))
                .child(row("Timer command", Some("Runs with start, stop and current."),
                    div().w(FIELD_WIDE).font_family(theme::font_mono()).child(Input::new(&form.timer).h(CONTROL))));
        }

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

    /// A font family field with a list of the system's families matching what it holds.
    fn font_field(&self, form: &Form, which: FontField, cx: &mut Context<Self>) -> impl IntoElement {
        let state = form.fonts[which as usize].clone();
        let query = state.read(cx).value().to_lowercase();
        let current = self.settings.fonts.clone();
        let names: Vec<String> = form.font_names.iter().filter(|n| n.to_lowercase().contains(&query)).take(FONT_LIST_MAX).cloned().collect();
        // A field holding a whole name lists every family, to pick another.
        let names = if names.len() <= 1 { form.font_names.iter().take(FONT_LIST_MAX).cloned().collect() } else { names };
        let weak = cx.entity().downgrade();
        let list = Button::new(("font-list", which as usize)).ghost().h(CONTROL)
            .child(Icon::new(IconName::ChevronDown).size(theme::ICON_SM).text_color(theme::faint()))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                menu = menu.scrollable(true).max_h(px(FONT_LIST_H));
                for name in &names {
                    let (weak, name) = (weak.clone(), name.clone());
                    let checked = which.get(&current) == name;
                    menu = menu.item(PopupMenuItem::new(name.clone()).checked(checked).on_click(move |_, _, cx| {
                        let name = name.clone();
                        weak.update(cx, |this, _| this.save_fonts(|f| *which.get_mut(f) = name)).ok();
                    }));
                }
                menu
            });
        control_box(div().w(FIELD_WIDE).flex().items_center()
            .when(which != FontField::Ui, |d| d.font_family(theme::font_mono()))
            .child(div().flex_1().min_w_0().child(Input::new(&state).appearance(false).h(CONTROL)))
            .child(list))
    }

    /// A font size between − and + buttons, a px at a time.
    fn size_stepper(&self, id: &'static str, size: f32, field: fn(&mut Fonts) -> &mut f32, cx: &mut Context<Self>) -> Div {
        stepper(id, format!("{size:.0}"),
            cx.listener(move |this, _, _, _| this.save_fonts(|f| *field(f) -= 1.)),
            cx.listener(move |this, _, _, _| this.save_fonts(|f| *field(f) += 1.)))
    }

    /// Sends the fonts with `change` made, when it changes them.
    fn save_fonts(&self, change: impl FnOnce(&mut Fonts)) {
        let mut fonts = self.settings.fonts.clone();
        change(&mut fonts);
        let fonts = fonts.clean();
        if fonts != self.settings.fonts {
            self.client.send(ClientMsg::SetFonts { fonts });
        }
    }

    /// A chip per project folder with a remove button, then "+ Add folder".
    fn folder_chips(&self, form: &Form, cx: &mut Context<Self>) -> Div {
        let chip = || div().h(theme::CHIP).px(theme::CARD_ROW_PAD_X).flex().items_center().gap(theme::TIGHT_GAP).rounded_full()
            .border_1().border_color(theme::divider()).bg(theme::surface()).text_xs();
        let roots = self.settings.project_roots.clone();
        let chips = roots.iter().enumerate().map(|(i, root)| {
            let rest: Vec<String> = roots.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, r)| r.clone()).collect();
            chip().font_family(theme::font_mono()).text_color(theme::text()).child(root.clone())
                .child(div().id(("remove-folder", i)).cursor_pointer().text_color(theme::faint()).hover(|s| s.text_color(theme::text()))
                    .child(Icon::new(IconName::Close).size(theme::ICON_XS))
                    .on_click(cx.listener(move |this, _, _, _| this.client.send(ClientMsg::SetProjectRoots { roots: rest.clone() }))))
        });
        let add = if form.adding_folder {
            div().w(FIELD).font_family(theme::font_mono()).child(Input::new(&form.folder).small()).into_any_element()
        } else {
            chip().id("add-folder").cursor_pointer().text_color(theme::faint()).hover(|s| s.text_color(theme::text()))
                .child("+ Add folder")
                .on_click(cx.listener(|this, _, window, cx| this.pick_folder(window, cx)))
                .into_any_element()
        };
        div().flex().flex_wrap().justify_end().items_center().gap(theme::TIGHT_GAP + theme::ROW_GAP).children(chips).child(add)
    }

    /// The system's folder picker when the server runs here, else a field to type the path in.
    fn pick_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(not(target_family = "wasm"))]
        if self.hooks.local_server {
            let picked = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: None });
            cx.spawn_in(window, async move |this, cx| {
                let picked = picked.await;
                this.update_in(cx, |this, window, cx| match picked {
                    Ok(Ok(Some(paths))) => {
                        let home = this.home.clone();
                        this.add_folders(paths.iter().map(|p| waddle_protocol::time::tilde(p, &home)));
                    }
                    Ok(Ok(None)) => {}
                    // No picker (no desktop portal, say): type it instead.
                    _ => this.type_folder(window, cx),
                }).ok();
            }).detach();
            return;
        }
        self.type_folder(window, cx);
    }

    fn type_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.settings_form else { return };
        form.adding_folder = true;
        form.folder.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    fn add_folders(&self, folders: impl IntoIterator<Item = String>) {
        let mut roots = self.settings.project_roots.clone();
        for folder in folders {
            if !folder.is_empty() && !roots.contains(&folder) {
                roots.push(folder);
            }
        }
        if roots != self.settings.project_roots {
            self.client.send(ClientMsg::SetProjectRoots { roots });
        }
    }

    /// Makes the Settings fields while a pane shows Settings, and drops them with the last one.
    pub(super) fn sync_settings_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.layout.all().iter().any(|p| p.2 == Content::Settings);
        match (shown, self.settings_form.is_some()) {
            (false, true) => self.settings_form = None,
            (true, false) => {
                let timer = cx.new(|cx| InputState::new(window, cx).placeholder("~/bin/tracker"));
                let fonts = [FontField::Terminal, FontField::Code, FontField::Ui]
                    .map(|_| cx.new(|cx| InputState::new(window, cx).placeholder("Font family")));
                let folder = cx.new(|cx| InputState::new(window, cx).placeholder("~/dev"));
                let mut subs: Vec<Subscription> = fonts.iter().enumerate().map(|(i, field)| {
                    let which = FontField::ALL[i];
                    cx.subscribe_in(field, window, move |this: &mut Self, field, ev: &InputEvent, _, cx| match ev {
                        InputEvent::PressEnter { .. } | InputEvent::Blur => {
                            let name = field.read(cx).value().trim().to_string();
                            this.save_fonts(|f| *which.get_mut(f) = name);
                        }
                        // The list follows what the field holds.
                        InputEvent::Change => cx.notify(),
                        InputEvent::Focus => {}
                    })
                }).collect();
                subs.extend([
                    cx.subscribe_in(&timer, window, |this: &mut Self, field, ev: &InputEvent, _, cx| {
                        if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                            let argv: Vec<String> = field.read(cx).value().split_whitespace().map(String::from).collect();
                            if argv != this.settings.timer_command {
                                this.client.send(ClientMsg::SetTimerCommand { argv });
                            }
                        }
                    }),
                    cx.subscribe_in(&folder, window, |this: &mut Self, field, ev: &InputEvent, _, cx| {
                        match ev {
                            InputEvent::PressEnter { .. } => this.add_folders([field.read(cx).value().trim().to_string()]),
                            InputEvent::Blur => {}
                            _ => return,
                        }
                        if let Some(form) = &mut this.settings_form { form.adding_folder = false }
                        cx.notify();
                    }),
                ]);
                let font_names = cx.text_system().all_font_names();
                self.settings_form = Some(Form { timer, folder, fonts, font_names, adding_folder: false, _subs: subs });
                self.refresh_settings_form(window, cx);
            }
            _ => {}
        }
    }

    /// Shows the shared settings in the fields the owner is not typing in.
    pub(super) fn refresh_settings_form(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.settings_form else { return };
        let fonts = &self.settings.fonts;
        let values = [
            (&form.timer, self.settings.timer_command.join(" ")),
            (&form.fonts[FontField::Terminal as usize], fonts.terminal.clone()),
            (&form.fonts[FontField::Code as usize], fonts.code.clone()),
            (&form.fonts[FontField::Ui as usize], fonts.ui.clone()),
        ];
        for (field, value) in values {
            if field.read(cx).focus_handle(cx).is_focused(window) { continue }
            field.update(cx, |s, cx| if s.value() != value { s.set_value(value, window, cx) });
        }
    }

    /// One of the Settings fields has the keyboard, so the pane keeps it (see `focus_pane`).
    pub(super) fn settings_field_focused(&self, window: &Window, cx: &App) -> bool {
        self.settings_form.as_ref().is_some_and(|f| f.fields().any(|s| s.read(cx).focus_handle(cx).is_focused(window)))
    }

    /// The default agent's permission modes; picking one makes it the default.
    fn mode_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let agent = self.settings.agent;
        let current = agent.normalize_mode(self.settings.mode.as_deref());
        let label = agent.modes().iter().find(|(v, _)| v.map(String::from) == current).map_or("Default", |(_, l)| l);
        let weak = cx.entity().downgrade();
        field_button("mode", label, cx).dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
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

#[derive(Clone, Copy, PartialEq)]
enum FontField {
    Terminal,
    Code,
    Ui,
}

impl FontField {
    const ALL: [FontField; 3] = [FontField::Terminal, FontField::Code, FontField::Ui];

    fn get(self, f: &Fonts) -> String {
        match self {
            FontField::Terminal => f.terminal.clone(),
            FontField::Code => f.code.clone(),
            FontField::Ui => f.ui.clone(),
        }
    }

    fn get_mut(self, f: &mut Fonts) -> &mut String {
        match self {
            FontField::Terminal => &mut f.terminal,
            FontField::Code => &mut f.code,
            FontField::Ui => &mut f.ui,
        }
    }
}

/// A terminal line and a chat line with inline code, in the fonts and sizes they get.
fn font_preview() -> Div {
    let t = theme::active();
    let (bg, fg, green, yellow) = match &t.terminal {
        Some(term) => (theme::c(term.background), theme::c(term.foreground), theme::c(term.ansi[2]), theme::c(term.ansi[3])),
        None => (theme::pane(), theme::text(), theme::success(), theme::warning()),
    };
    let line = || div().flex().whitespace_nowrap();
    let terminal = div().px(theme::PANEL_PAD).py(theme::PANEL_PAD).flex().flex_col().bg(bg).text_color(fg)
        .font_family(theme::font_term()).text_size(theme::terminal_font_size()).line_height(relative(1.4))
        .child(line().child(div().text_color(green).child("~/dev/waddle")).child(" ")
            .child(div().text_color(yellow).child("feature/settings")).child(" $ cargo test"))
        .child(line().child("test settings::fonts ... ").child(div().text_color(green).child("ok")));
    let chat = div().px(theme::PANEL_PAD).py(theme::PANEL_PAD).flex().flex_wrap().items_baseline().border_t_1().border_color(theme::divider())
        .font_family(theme::font_ui()).text_sm().text_color(theme::text())
        .child("Pagination now uses an opaque cursor; the API caps\u{a0}")
        .child(div().px(theme::TIGHT_GAP).rounded(theme::RADIUS_SM).bg(theme::surface()).font_family(theme::font_mono())
            .text_size(theme::code_size()).child("limit"))
        .child("\u{a0}at 200.");
    div().my(theme::PANEL_PAD).flex().flex_col().overflow_hidden().rounded(theme::RADIUS).border_1().border_color(theme::divider())
        .child(terminal)
        .child(chat)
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

/// A control's box: in a glass theme a glass capsule with the theme's rim, else a surface box with
/// a divider rim. Add the children first: the glass highlight goes last.
pub(super) fn control_box(d: Div) -> Div {
    let style = theme::style();
    match style.glass {
        Some(glass) => d.relative().rounded_full().bg(glass).border_1().border_color(style.edge.unwrap_or_else(theme::divider))
            .children(theme::highlight(Rems(999.))),
        None => d.rounded(theme::RADIUS).border_1().border_color(theme::divider()).bg(theme::surface()),
    }
}

/// A button shaped as a control (see `control_box`): an outline button outside a glass theme.
pub(super) fn control_button(button: Button, cx: &App) -> Button {
    let style = theme::style();
    match (style.glass, style.glass_hover) {
        (Some(glass), Some(hover)) => button
            .custom(ButtonCustomVariant::new(cx).color(glass).foreground(theme::text()).hover_foreground(theme::text()).hover(hover).active(hover))
            .relative().rounded(px(999.)).border_1().border_color(style.edge.unwrap_or_else(theme::divider))
            .children(theme::highlight(Rems(999.))),
        _ => button.outline(),
    }
}

/// Options side by side in one rim, the current one raised.
pub(super) fn segmented<S: Into<SharedString>>(id: &'static str, options: Vec<(S, bool, impl Fn(&ClickEvent, &mut Window, &mut App) + 'static)>) -> Div {
    let style = theme::style();
    let raised = style.glass_hover.unwrap_or_else(theme::selected);
    let segments = options.into_iter().enumerate().map(|(i, (label, on, click))| {
        div().id((id, i)).h_full().px(theme::PANEL_PAD).flex().items_center().text_sm().cursor_pointer()
            .when(style.glass.is_some(), |d| d.rounded_full())
            .map(|d| if on { d.bg(raised).text_color(theme::text()) } else { d.text_color(theme::secondary()) })
            .hover(|s| s.text_color(theme::text()))
            .on_click(click)
            .child(label.into())
    });
    let d = div().flex().h(CONTROL).overflow_hidden().children(segments);
    // Glass segments sit inside the capsule as capsules of their own.
    control_box(if style.glass.is_some() { d.p(px(3.)).gap(px(2.)) } else { d })
}

/// A value between − and + buttons.
pub(super) fn stepper(id: &'static str, value: String, minus: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    plus: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Div {
    let style = theme::style();
    let side = |i: usize, label: &'static str, click: Click| div().id((id, i)).w(CONTROL).h_full().flex().items_center().justify_center()
        .text_color(theme::secondary()).cursor_pointer()
        .when(style.glass.is_some(), |d| d.rounded_full())
        .hover(|s| match style.glass_hover {
            Some(hover) => s.text_color(theme::text()).bg(hover),
            None => s.text_color(theme::text()),
        })
        .on_click(click).child(label);
    control_box(div().flex().items_center().h(CONTROL)
        .child(side(0, "−", Box::new(minus)))
        .child(div().min_w(STEP_VALUE).flex().justify_center().text_sm().font_weight(FontWeight::MEDIUM).text_color(theme::text()).child(value))
        .child(side(1, "+", Box::new(plus))))
}

/// A field-shaped button with a caret, for a dropdown of choices.
pub(super) fn field_button(id: &'static str, label: &str, cx: &App) -> Button {
    control_button(Button::new(id), cx).h(CONTROL).min_w(FIELD).child(div().w_full().flex().items_center().justify_between().gap(theme::ICON_GAP)
        .child(div().truncate().text_sm().text_color(theme::text()).child(label.to_string()))
        .child(Icon::new(IconName::ChevronDown).size(theme::ICON_SM).text_color(theme::faint())))
}
