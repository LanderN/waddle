//! The Settings modal: the server's shared settings and this window's zoom and opacity, each applied as soon
//! as it changes.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, Sizable};
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::switch::Switch;
use gpui_kit::prelude::*;
use gpui_kit::*;
use waddle_protocol::agent::Agent;
use waddle_protocol::model::{AgentUpdateInfo, AgentUpdateState, Fonts};
use waddle_protocol::wire::ClientMsg;

use super::{Modal, Target, Waddle};
use crate::actions::Act;
use crate::{platform, theme, ui};
use crate::ui::CONTROL;

const fn r(px: f32) -> Rems {
    Rems(px / theme::REM)
}

const ROW_MIN: Rems = r(52.);
const SECTION_TOP: Rems = r(22.);
const FIELD: Rems = r(200.);
const FIELD_WIDE: Rems = r(320.);
/// Below this column width (padding included) a row's control goes under its label.
const STACK_BELOW: f32 = 520. / theme::REM;

/// The Chat width choices, in px at 100% zoom.
const CHAT_WIDTHS: [(Option<u32>, &str); 4] = [(None, "Full"), (Some(960), "960"), (Some(800), "800"), (Some(720), "720")];

/// The most font names a font field's list shows.
const FONT_LIST_MAX: usize = 200;
const FONT_LIST_H: f32 = 320.;

/// The Settings modal's text fields, kept while it is open.
pub(super) struct Form {
    folder: Entity<InputState>,
    peer_name: Entity<InputState>,
    peer_url: Entity<InputState>,
    fonts: [Entity<InputState>; 3],
    /// The font families the system has, for the font fields' lists.
    font_names: Vec<String>,
    /// The column's width in rems (see `theme::width_probe`).
    width: std::rc::Rc<std::cell::Cell<f32>>,
    /// The folder field shows in place of "+ Add folder".
    adding_folder: bool,
    /// The peer fields show in place of "+ Add machine".
    adding_peer: bool,
    /// Why the last Pair failed.
    pair_error: Option<String>,
    _subs: Vec<Subscription>,
}

impl Waddle {
    pub(super) fn settings_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let narrow = self.settings_form.as_ref().map_or(platform::is_touch(cx), |f| f.width.get() < STACK_BELOW);
        let mut column = div().relative().flex().flex_col();
        if let Some(form) = &self.settings_form {
            column = column.child(theme::width_probe(form.width.clone(), cx.entity_id()));
        }
        column = column.child(section("Size and fonts"));
        column = column.child(row(narrow,
            "Zoom",
            Some("Everything: terminals, panels, text."),
            div().flex().items_center().gap(theme::ICON_GAP)
                .child(ui::stepper("zoom", format!("{:.0}%", theme::scale() * 100.),
                    cx.listener(|this, _, window, cx| this.run(Act::ZoomOut, Target::Focused, window, cx)),
                    cx.listener(|this, _, window, cx| this.run(Act::ZoomIn, Target::Focused, window, cx))))
                .child(ui::glass_button(Button::new("zoom-reset"), cx).h(CONTROL).label("Reset")
                    .on_click(cx.listener(|this, _, window, cx| this.run(Act::ZoomReset, Target::Focused, window, cx)))),
        ));
        if theme::is_blurred() {
            column = column.child(row(narrow, "Opacity", Some("Lower shows more of the desktop."), ui::stepper("opacity", format!("{:.0}%", theme::opacity() * 100.),
                cx.listener(|this, _, window, cx| this.set_opacity(theme::opacity() - 0.05, window, cx)),
                cx.listener(|this, _, window, cx| this.set_opacity(theme::opacity() + 0.05, window, cx)))));
        }
        let width = self.settings.chat_width;
        column = column.child(row(narrow, "Chat width", None, ui::segmented(
            "chat-width",
            CHAT_WIDTHS.into_iter().map(|(w, label)| (label, w == width, cx.listener(move |this, _, _, _| {
                this.client.send(ClientMsg::SetChatWidth { width: w });
            }))).collect(),
        )));
        if let Some(form) = &self.settings_form {
            let f = &self.settings.fonts;
            column = column
                .child(row(narrow, "Terminal font", None, div().min_w_0().when(narrow, |d| d.flex_1()).flex().items_center().gap(theme::ICON_GAP)
                    .child(self.font_field(form, FontField::Terminal, narrow, cx))
                    .child(self.size_stepper("terminal-size", f.terminal_size, |f| &mut f.terminal_size, cx))))
                .child(row(narrow, "Code font", Some("Code in chats and diffs."), div().min_w_0().when(narrow, |d| d.flex_1()).flex().items_center().gap(theme::ICON_GAP)
                    .child(self.font_field(form, FontField::Code, narrow, cx))
                    .child(self.size_stepper("code-size", f.code_size, |f| &mut f.code_size, cx))))
                .child(row(narrow, "Interface font", None, self.font_field(form, FontField::Ui, narrow, cx)))
                .child(font_preview());
        }

        let agents: Vec<Agent> = if self.available_agents.is_empty() { Agent::ALL.to_vec() } else { self.available_agents.clone() };
        let agent = self.settings.agent;
        column = column.child(section("Agents"))
            .child(row(narrow, "Default agent", Some("Used by New task and New pane."), ui::segmented(
                "agent",
                agents.into_iter().map(|a| (a.label(), a == agent, cx.listener(move |this, _, _, _| {
                    this.client.send(ClientMsg::SetAgent { agent: a });
                }))).collect(),
            )))
            .child(row(narrow, "Run agents in their own CLI", Some("Chats open the agent's terminal UI instead of Waddle's chat view."),
                Switch::new("agent-cli").checked(self.settings.agent_cli)
                    .on_click(cx.listener(|this, on: &bool, _, _| this.client.send(ClientMsg::SetAgentCli { on: *on })))))
            .child(row(narrow, "Default permission mode", None, self.mode_menu(narrow, cx)))
            .child(row(narrow, "Resume after usage limits", Some("Continue paused chats when the limit resets."),
                Switch::new("auto-resume").checked(self.settings.auto_resume)
                    .on_click(cx.listener(|this, on: &bool, _, _| this.client.send(ClientMsg::SetAutoResume { on: *on })))));

        let updates: Vec<AgentUpdateInfo> = if !self.agent_updates.is_empty() {
            self.agent_updates.clone()
        } else {
            self.available_agents
                .iter()
                .map(|&agent| AgentUpdateInfo { agent, version: None, state: AgentUpdateState::Idle })
                .collect()
        };
        if updates.len() > 1 {
            let all_updating = updates.iter().all(|u| u.state == AgentUpdateState::Updating);
            column = column.child(row(narrow, "Updates", None, self.update_all_control(all_updating, cx)));
        }
        for info in &updates {
            column = column.child(row(narrow, info.agent.label(), info.version.as_deref(), self.agent_update_control(info, narrow, cx)));
        }

        if let Some(form) = &self.settings_form {
            column = column.child(section("Projects"))
                .child(row(narrow, "Project folders", Some("Where New task looks for repos."), self.folder_chips(form, narrow, cx)))
                .child(section("Machines"));
            for (i, (name, url)) in self.settings.peers.iter().enumerate() {
                column = column.child(row(narrow, name, Some(url.as_str()), self.peer_row_control(i, name, narrow, cx)));
            }
            column = column
                .child(row(narrow, "Remote servers", Some("Other waddle serve instances over Tailscale."), self.add_peer_control(form, narrow, cx)))
                .child(section("Time tracking"))
                .child(row(narrow, "MetroGnome", None, self.timer_pairing_control(form, cx)));
        }

        if let Some(push) = &self.hooks.push {
            column = column.child(section("Notifications")).child(row(narrow, "Push notifications", None,
                Switch::new("push").checked((push.is_subscribed)())
                    .on_click(cx.listener(|this, _: &bool, window, cx| this.run(Act::TogglePush, Target::Focused, window, cx)))));
        }

        ui::modal("Settings", None, ui::column_pane("settings", column), platform::is_touch(cx),
            cx.listener(|this, _: &(), window, cx| this.close_modal(window, cx)))
    }

    fn update_all_control(&self, all_updating: bool, cx: &mut Context<Self>) -> Div {
        let d = div().min_w_0().flex().items_center().gap(theme::ICON_GAP);
        if all_updating {
            d.child(updating_spinner("update-all-spin"))
                .child(div().text_xs().text_color(theme::secondary()).child("Updating…"))
        } else {
            d.child(ui::glass_button(Button::new("update-all-agents"), cx)
                .flex_none().h(CONTROL).label("Update all")
                .on_click(cx.listener(|this, _, _, _| this.client.send(ClientMsg::UpdateAgent { agent: None }))))
        }
    }

    fn agent_update_control(&self, info: &AgentUpdateInfo, narrow: bool, cx: &mut Context<Self>) -> Div {
        let agent = info.agent;
        let id = agent as usize;
        let note = |colour: Hsla, text: String| div().min_w_0().text_xs().text_color(colour).child(text);
        let button = |label: &'static str, cx: &mut Context<Self>| ui::glass_button(Button::new(("update-agent", id)), cx)
            .flex_none().h(CONTROL).label(label)
            .on_click(cx.listener(move |this, _, _, _| this.client.send(ClientMsg::UpdateAgent { agent: Some(agent) })));
        let d = div().min_w_0().flex().flex_wrap().when(!narrow, |d| d.justify_end()).items_center().gap(theme::ICON_GAP);
        match &info.state {
            AgentUpdateState::Idle => d.child(button("Update", cx)),
            AgentUpdateState::Updating => d
                .child(updating_spinner(("update-spin", id)))
                .child(note(theme::secondary(), "Updating…".into())),
            AgentUpdateState::Done { message } => d
                .child(note(theme::success(), message.clone()))
                .child(button("Update", cx)),
            AgentUpdateState::Failed { error } => d
                .child(note(theme::error(), error.clone()))
                .child(button("Retry", cx)),
        }
    }

    /// Pair, the wait for the answer, or Paired with Unpair.
    fn timer_pairing_control(&self, form: &Form, cx: &mut Context<Self>) -> Div {
        let note = |colour: Hsla, text: String| div().min_w_0().text_xs().text_color(colour).child(text);
        let button = |id: &'static str, label: &'static str, msg: ClientMsg, cx: &mut Context<Self>| ui::glass_button(Button::new(id), cx)
            .flex_none().h(CONTROL).label(label).on_click(cx.listener(move |this, _, _, cx| {
                if let Some(form) = &mut this.settings_form { form.pair_error = None }
                this.client.send(msg.clone());
                cx.notify();
            }));
        let d = div().min_w_0().flex().items_center().gap(theme::ICON_GAP);
        if self.timer.is_some() {
            d.child(note(theme::success(), "Paired".into())).child(button("timer-unpair", "Unpair", ClientMsg::UnpairTimer, cx))
        } else if self.timer_pairing {
            d.child(note(theme::secondary(), "Say yes on the MetroGnome character".into()))
        } else {
            d.children(form.pair_error.clone().map(|e| note(theme::error(), e))).child(button("timer-pair", "Pair", ClientMsg::PairTimer, cx))
        }
    }

    /// Shows why pairing failed in its row while Settings is open, which covers the window's error
    /// line, else in that line.
    pub(super) fn pairing_failed(&mut self, error: String) {
        match &mut self.settings_form {
            Some(form) if self.modal == Some(Modal::Settings) => form.pair_error = Some(error),
            _ => self.error = Some(format!("Timer: {error}")),
        }
    }

    fn set_opacity(&mut self, opacity: f32, window: &mut Window, cx: &mut Context<Self>) {
        let applied = theme::set_opacity(opacity);
        window.set_background_appearance(theme::window_background());
        theme::reapply(cx);
        if let Err(e) = (self.hooks.save_pref)("opacity", &format!("{applied:.2}")) {
            self.error = Some(format!("settings: {e}"));
        }
    }

    /// A font family field with a list of the system's families matching what it holds.
    fn font_field(&self, form: &Form, which: FontField, narrow: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let state = form.fonts[which as usize].clone();
        let query = state.read(cx).value().to_lowercase();
        let current = self.settings.fonts.clone();
        let names: Vec<String> = form.font_names.iter().filter(|n| n.to_lowercase().contains(&query)).take(FONT_LIST_MAX).cloned().collect();
        // A field holding a whole name lists every family, to pick another.
        let names = if names.len() <= 1 { form.font_names.iter().take(FONT_LIST_MAX).cloned().collect() } else { names };
        let weak = cx.entity().downgrade();
        let list = ui::ghost_button(Button::new(("font-list", which as usize))).h(CONTROL)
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
        // Narrows instead of spilling over the row's label when the column is tight.
        ui::glass(field_width(div(), narrow).min_w_0().flex().items_center()
            .when(which != FontField::Ui, |d| d.font_family(theme::font_mono()))
            .child(div().flex_1().min_w_0().child(Input::new(&state).appearance(false).h(CONTROL)))
            .child(list), theme::CAPSULE)
    }

    /// A font size between − and + buttons, a px at a time.
    fn size_stepper(&self, id: &'static str, size: f32, field: fn(&mut Fonts) -> &mut f32, cx: &mut Context<Self>) -> Div {
        ui::stepper(id, format!("{size:.0}"),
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

    fn peer_row_control(&self, idx: usize, name: &str, narrow: bool, cx: &mut Context<Self>) -> Div {
        let status = self.machines.iter().find(|m| m.name == name);
        let (colour, label) = match status.and_then(|m| m.error.as_deref()) {
            None if status.is_some() => (theme::success(), "Connected".to_string()),
            Some(err) => (theme::error(), err.to_string()),
            None => (theme::faint(), "Connecting…".to_string()),
        };
        let mut next = self.settings.peers.clone();
        next.remove(name);
        div().min_w_0().flex().flex_wrap().when(!narrow, |d| d.justify_end()).items_center().gap(theme::ICON_GAP)
            .child(div().min_w_0().truncate().text_xs().text_color(colour).child(label))
            .child(ui::ghost_button(Button::new(("remove-peer", idx))).h(CONTROL).label("Remove")
                .on_click(cx.listener(move |this, _, _, _| this.client.send(ClientMsg::SetPeers { peers: next.clone() }))))
    }

    fn add_peer_control(&self, form: &Form, narrow: bool, cx: &mut Context<Self>) -> Div {
        if form.adding_peer {
            div().min_w_0().flex().flex_wrap().when(!narrow, |d| d.justify_end()).items_center().gap(theme::TIGHT_GAP)
                .child(div().w(r(110.)).font_family(theme::font_mono())
                    .child(ui::field(Input::new(&form.peer_name).small(), form.peer_name.read(cx).text_input_configuration(), theme::CAPSULE)))
                .child(div().w(FIELD).font_family(theme::font_mono())
                    .child(ui::field(Input::new(&form.peer_url).small(), form.peer_url.read(cx).text_input_configuration(), theme::CAPSULE)))
                .child(ui::glass_button(Button::new("save-peer"), cx).h(CONTROL).label("Add")
                    .on_click(cx.listener(|this, _, window, cx| this.commit_peer(window, cx))))
        } else {
            div().flex().when(!narrow, |d| d.justify_end()).child(
                div().id("add-peer").h(theme::CHIP).px(theme::CARD_ROW_PAD_X).flex().items_center().rounded_full()
                    .border_1().border_color(theme::divider()).bg(theme::surface()).text_xs()
                    .cursor_pointer().text_color(theme::faint()).hover(|s| s.text_color(theme::text()))
                    .child("+ Add machine")
                    .on_click(cx.listener(|this, _, window, cx| {
                        let Some(form) = &mut this.settings_form else { return };
                        form.adding_peer = true;
                        form.peer_name.update(cx, |s, cx| {
                            s.set_value("", window, cx);
                            s.focus(window, cx);
                        });
                        form.peer_url.update(cx, |s, cx| s.set_value("", window, cx));
                        cx.notify();
                    })),
            )
        }
    }

    fn commit_peer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.settings_form else { return };
        let name = form.peer_name.read(cx).value().trim().to_string();
        let url = form.peer_url.read(cx).value().trim().to_string();
        form.adding_peer = false;
        if !name.is_empty() && !name.contains('/') && !name.contains(':') && !url.is_empty() {
            let mut peers = self.settings.peers.clone();
            peers.insert(name, url);
            self.client.send(ClientMsg::SetPeers { peers });
            form.peer_name.update(cx, |s, cx| s.set_value("", window, cx));
            form.peer_url.update(cx, |s, cx| s.set_value("", window, cx));
        }
        cx.notify();
    }

    /// A chip per project folder with a remove button, then "+ Add folder".
    fn folder_chips(&self, form: &Form, narrow: bool, cx: &mut Context<Self>) -> Div {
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
            div().w(FIELD).font_family(theme::font_mono()).child(ui::field(Input::new(&form.folder).small(), form.folder.read(cx).text_input_configuration(), theme::CAPSULE)).into_any_element()
        } else {
            chip().id("add-folder").cursor_pointer().text_color(theme::faint()).hover(|s| s.text_color(theme::text()))
                .child("+ Add folder")
                .on_click(cx.listener(|this, _, window, cx| this.pick_folder(window, cx)))
                .into_any_element()
        };
        div().flex().flex_wrap().when(!narrow, |d| d.justify_end()).items_center().gap(theme::TIGHT_GAP + theme::ROW_GAP).children(chips).child(add)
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

    /// Makes the Settings fields while the Settings modal is open, and drops them when it closes.
    pub(super) fn sync_settings_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.modal == Some(Modal::Settings);
        match (shown, self.settings_form.is_some()) {
            // Drawn until the modal has faded out, but it saves nothing more.
            (false, true) => if let Some(form) = &mut self.settings_form { form._subs.clear() },
            (true, false) => {
                let fonts = [FontField::Terminal, FontField::Code, FontField::Ui]
                    .map(|_| cx.new(|cx| InputState::new(window, cx).placeholder("Font family")));
                let folder = cx.new(|cx| InputState::new(window, cx).placeholder("~/dev"));
                let peer_name = cx.new(|cx| InputState::new(window, cx).placeholder("eevee"));
                let peer_url = cx.new(|cx| InputState::new(window, cx).placeholder("http://100.x.y.z:7420"));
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
                subs.push(cx.subscribe_in(&folder, window, |this: &mut Self, field, ev: &InputEvent, _, cx| {
                    match ev {
                        InputEvent::PressEnter { .. } => this.add_folders([field.read(cx).value().trim().to_string()]),
                        InputEvent::Blur => {}
                        _ => return,
                    }
                    if let Some(form) = &mut this.settings_form { form.adding_folder = false }
                    cx.notify();
                }));
                subs.push(cx.subscribe_in(&peer_url, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
                    if matches!(ev, InputEvent::PressEnter { .. }) {
                        this.commit_peer(window, cx);
                    }
                }));
                let font_names = cx.text_system().all_font_names();
                // The window's width until the probe measures the column.
                let width = std::rc::Rc::new(std::cell::Cell::new(platform::viewport(window).width / window.rem_size()));
                self.settings_form = Some(Form {
                    folder,
                    peer_name,
                    peer_url,
                    fonts,
                    font_names,
                    width,
                    adding_folder: false,
                    adding_peer: false,
                    pair_error: None,
                    _subs: subs,
                });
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
            (&form.fonts[FontField::Terminal as usize], fonts.terminal.clone()),
            (&form.fonts[FontField::Code as usize], fonts.code.clone()),
            (&form.fonts[FontField::Ui as usize], fonts.ui.clone()),
        ];
        for (field, value) in values {
            if field.read(cx).focus_handle(cx).is_focused(window) { continue }
            field.update(cx, |s, cx| if s.value() != value { s.set_value(value, window, cx) });
        }
    }

    /// The default agent's permission modes; picking one makes it the default.
    fn mode_menu(&self, narrow: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let agent = self.settings.agent;
        let current = agent.normalize_mode(self.settings.mode.as_deref());
        let label = agent.modes().iter().find(|(v, _)| v.map(String::from) == current).map_or("Default", |(_, l)| l);
        let weak = cx.entity().downgrade();
        let menu = ui::field_button("mode", label, cx).when(narrow, |b| b.w_full()).dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
            for (value, label) in agent.modes() {
                let weak = weak.clone();
                let mode = value.map(String::from);
                menu = menu.item(PopupMenuItem::new(*label).checked(mode == current).on_click(move |_, _, cx| {
                    let mode = mode.clone();
                    weak.update(cx, |this, _| this.client.send(ClientMsg::SetMode { mode })).ok();
                }));
            }
            menu
        });
        // A column stretches the menu's trigger, and so the button, across a narrow row.
        div().when(narrow, |d| d.flex_1().flex().flex_col()).child(menu)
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
    let t = &theme::TERMINAL;
    let (bg, fg, green, yellow) = (theme::c(t.background), theme::c(t.foreground), theme::c(t.ansi[2]), theme::c(t.ansi[3]));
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

fn updating_spinner(id: impl Into<ElementId>) -> impl IntoElement {
    Icon::new(IconName::LoaderCircle)
        .size(theme::ICON_SM)
        .text_color(theme::secondary())
        .with_animation(id, Animation::new(std::time::Duration::from_secs(1)).repeat(), |icon, t| {
            icon.rotate(percentage(t))
        })
}

/// A section's heading: faint, small capitals.
fn section(title: &str) -> Div {
    div().pt(SECTION_TOP).pb(theme::SUBLINE_GAP + theme::ROW_GAP).text_size(theme::TEXT_TINY).font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::faint()).child(title.to_uppercase())
}

/// One setting: its label and an optional description on the left, `control` on the right; when
/// `narrow`, the control goes under them, from the left edge.
fn row(narrow: bool, label: &str, description: Option<&str>, control: impl IntoElement) -> Div {
    let text = div().flex().flex_col().gap(theme::ROW_GAP)
        .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(theme::text()).child(label.to_string()))
        .children(description.map(|d| div().text_xs().text_color(theme::faint()).child(d.to_string())));
    let control = div().min_w_0().flex().child(control);
    div().flex().gap(theme::SECTION_GAP).min_h(ROW_MIN).py(theme::CARD_ROW_PAD_Y + theme::SUBLINE_GAP)
        .border_b_1().border_color(theme::divider())
        .map(|d| match narrow {
            true => d.flex_col().gap(theme::ICON_GAP).child(text).child(control.w_full()),
            false => d.items_center()
                .child(text.flex_1().min_w_0())
                .child(control.flex_none().max_w(relative(0.7)).justify_end()),
        })
}

/// A field's width: fixed, or filling the row's control space when `narrow`.
fn field_width(d: Div, narrow: bool) -> Div {
    if narrow { d.flex_1() } else { d.w(FIELD_WIDE) }
}

