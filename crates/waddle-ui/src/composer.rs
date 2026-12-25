//! Shared composer card used by `ChatView` and the New task modal: attached image thumbnails,
//! textarea with image paste and file drop, "+" attach menu, model/effort/permission-mode
//! dropdowns, and action button.

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use waddle_protocol::agent::Agent;
use waddle_protocol::chat::{model_label, sniff_image_mime};
use waddle_protocol::model::SessionOption;

use crate::motion;
use crate::platform::{self, Upload};
use crate::{theme, ui};

pub struct OptionChoices {
    pub agent: Agent,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<String>,
    pub models: Vec<(Option<String>, String)>,
    pub efforts: Vec<(Option<String>, String)>,
    pub modes: Vec<(Option<String>, String)>,
    /// What the agent runs at while `effort` / `mode` is unset, when it says; set only while they
    /// are (see `with_defaults`).
    pub default_effort: Option<String>,
    pub default_mode: Option<String>,
}

fn from_static(list: &[(Option<&str>, &str)]) -> Vec<(Option<String>, String)> {
    list.iter().map(|(v, l)| (v.map(String::from), (*l).to_string())).collect()
}

impl OptionChoices {
    pub fn from_agent(
        agent: Agent,
        model: Option<String>,
        effort: Option<String>,
        mode: Option<String>,
    ) -> Self {
        Self {
            agent,
            model,
            effort,
            mode,
            models: from_static(agent.models()),
            efforts: from_static(agent.efforts()),
            modes: from_static(agent.modes()),
            default_effort: None,
            default_mode: None,
        }
    }

    pub fn from_live(
        agent: Agent,
        model: Option<String>,
        effort: Option<String>,
        mode: Option<String>,
        live_models: &[(String, String)],
        live_efforts: &[(String, String)],
        live_modes: &[(String, String)],
    ) -> Self {
        let models = if live_models.is_empty() {
            from_static(agent.models())
        } else {
            // claude names its own unset entry, `default`.
            let live = live_models.iter().map(|(v, l)| ((v != "default").then(|| v.clone()), l.clone()));
            if model.is_some() || live_models.iter().any(|(v, _)| v == "default") {
                live.collect()
            } else {
                std::iter::once((None, "Default model".to_string())).chain(live).collect()
            }
        };
        let efforts = if live_efforts.is_empty() {
            from_static(agent.efforts())
        } else {
            let live = live_efforts.iter().map(|(v, l)| (Some(v.clone()), l.clone()));
            if effort.is_some() {
                live.collect()
            } else {
                std::iter::once((None, "Default effort".to_string())).chain(live).collect()
            }
        };
        let modes = if live_modes.is_empty() {
            from_static(agent.modes())
        } else {
            let mut modes: Vec<(Option<String>, String)> = live_modes
                .iter()
                .map(|(v, l)| ((v != "default").then(|| v.clone()), l.clone()))
                .collect();
            if !modes.iter().any(|(v, _)| Agent::is_bypass_mode(v.as_deref()))
                && let Some((v, l)) = agent.modes().iter().find(|(v, _)| Agent::is_bypass_mode(*v))
            {
                modes.push((v.map(String::from), (*l).to_string()));
            }
            modes
        };
        Self { agent, model, effort, mode, models, efforts, modes, default_effort: None, default_mode: None }
    }

    /// Names the picked alias after the model claude reports when that is of its family (`opus`,
    /// `claude-opus-5-5`), for a chat whose bridge sends no models.
    pub fn with_reported_model(mut self, reported: Option<&str>) -> Self {
        if let (Some(alias), Some(id)) = (&self.model, reported)
            && id.strip_prefix("claude-").and_then(|r| r.strip_prefix(alias.as_str())).is_some_and(|r| r.starts_with('-'))
            && let Some((_, label)) = self.models.iter_mut().find(|(v, _)| v.as_ref() == Some(alias))
        {
            *label = model_label(id);
        }
        self
    }

    /// Takes the effort and permission mode the agent reports it runs at while the chat picked
    /// none. The unset effort entry names its effort; the unset mode entry is left alone, since
    /// picking it switches claude to its `default` mode, not to the reported one.
    pub fn with_defaults(mut self, effort: Option<&str>, mode: Option<&str>) -> Self {
        if self.effort.is_none()
            && let Some(effort) = effort
        {
            let label = label_of(&self.efforts, effort);
            if let Some((_, l)) = self.efforts.iter_mut().find(|(v, _)| v.is_none()) {
                *l = format!("Default ({label})");
            }
            self.default_effort = Some(effort.into());
        }
        // claude's `default` mode is the list's own unset entry.
        self.default_mode = mode.filter(|m| *m != "default" && self.mode.is_none()).map(String::from);
        self
    }

    /// The mode in force: the picked one, else the reported default.
    fn effective_mode(&self) -> Option<&str> {
        self.mode.as_deref().or(self.default_mode.as_deref())
    }
}

/// `value`'s label in `list`, else a label made from the value itself.
fn label_of(list: &[(Option<String>, String)], value: &str) -> String {
    list.iter().find(|(v, _)| v.as_deref() == Some(value)).map(|(_, l)| l.clone()).unwrap_or_else(|| model_label(value))
}

/// Renders the composer card: image thumbnails, textarea with paste support, and the toolbar
/// (`+` attach menu, model/effort/mode dropdowns, and right-aligned action button). `outer_w` is the
/// width in rems of the space the card is laid out in; the chips shrink to fit it (see `fit_chips`). Dropped images
/// are attached and other dropped files' paths typed at the cursor (see `drop_files`).
#[allow(clippy::too_many_arguments)]
pub fn card(
    id_prefix: &'static str,
    input: &Entity<TextareaState>,
    images: &[(String, Vec<u8>)],
    choices: Option<OptionChoices>,
    window: &mut Window,
    cx: &mut App,
    outer_w: f32,
    compact: bool,
    touch: bool,
    extra_right: Option<AnyElement>,
    action: AnyElement,
    on_images: impl Fn(Vec<(String, Vec<u8>)>, &mut App) + Clone + 'static,
    on_remove_image: impl Fn(usize, &mut App) + Clone + 'static,
    on_error: impl Fn(String, &mut App) + Clone + 'static,
    on_option: impl Fn(SessionOption, Option<String>, &mut App) + Clone + 'static,
    upload: Option<Upload>,
) -> Div {
    let thumbs = images.iter().enumerate().map(|(i, (mime, bytes))| (format!("{:p}", bytes.as_ptr()).into(), (i, attached(mime, bytes))));
    let thumbs: Vec<_> = motion::each((id_prefix.into(), "thumbs"), thumbs, window, cx).into_iter().filter_map(|((i, image), fold)| {
        let on_remove = on_remove_image.clone();
        fold.show_across(|| div().pr(theme::ICON_GAP).pb(theme::TIGHT_GAP).child(thumbnail(image, id_prefix, i, touch, move |_, _, cx| on_remove(i, cx))))
    }).collect();
    let thumbs = motion::maybe((id_prefix.into(), "attached"), (!images.is_empty()).then_some(()), window, cx)
        .and_then(|(_, fold)| fold.show(|| div().flex().flex_wrap().children(thumbs)));
    let attach = {
        let pick_cb = on_images.clone();
        let paste_cb = on_images.clone();
        let err_cb = on_error.clone();
        ui::glass_button(Button::new(SharedString::from(format!("{id_prefix}-attach"))), cx)
            .when(!touch, |b| b.xsmall())
            .when(touch, |b| b.size(theme::TOUCH_SM))
            .icon(
                Icon::new(IconName::Plus)
                    .size(if touch { theme::ICON_LG } else { theme::ICON })
                    .text_color(theme::secondary()),
            )
            .dropdown_menu(move |menu, _, _| {
                let pick_cb = pick_cb.clone();
                let paste_cb = paste_cb.clone();
                let err_cb = err_cb.clone();
                menu.item(menu_item("Add image", touch).icon(IconName::ImagePlus).on_click(move |_, _, cx| {
                    let pick_cb = pick_cb.clone();
                    pick_images(cx, move |imgs, cx| pick_cb(imgs, cx));
                }))
                .item(menu_item("Paste image", touch).icon(IconName::ClipboardPaste).on_click(move |_, _, cx| {
                    let paste_cb = paste_cb.clone();
                    let err_cb = err_cb.clone();
                    paste_images(cx, move |imgs, cx| paste_cb(imgs, cx), move |cx| err_cb(HTTPS_PASTE.into(), cx));
                }))
            })
    };
    let (option_buttons, ring) = match choices {
        Some(c) => {
            let texts = chip_texts(&c, compact);
            let row_w = outer_w - 2. * theme::PANEL_PAD.0 - 2. / theme::REM;
            let layout = fit_chips(row_w, &texts, touch, extra_right.is_some(), window);
            (options(id_prefix, c, texts, layout, touch, on_option, cx), layout.ring)
        }
        None => (Vec::new(), true),
    };
    let paste_cb = on_images.clone();
    let composer_box = div()
        .flex()
        .flex_col()
        .px(theme::PANEL_PAD)
        .py(theme::ICON_GAP)
        .drag_over::<ExternalPaths>(|s, _, _, _| s.border_color(theme::primary()))
        .on_drop({
            let input = input.clone();
            let on_images = on_images.clone();
            let on_error = on_error.clone();
            move |paths: &ExternalPaths, window, cx| {
                drop_files(paths, &input, upload.clone(), on_images.clone(), on_error.clone(), window, cx);
            }
        })
        .child(
            canvas(|_, _, _| (), |_, _, window, _| {
                window.on_mouse_event(|ev: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        platform::hover_while_dragging(ev, window, cx);
                    }
                });
            })
            .absolute()
            .size_0(),
        )
        .children(thumbs)
        .child(
            div()
                .capture_any_mouse_down({
                    let input = input.clone();
                    move |ev, _, cx| {
                        if ev.button == MouseButton::Left {
                            crate::platform::apply_web_text_input_config(&input.read(cx).text_input_configuration());
                        }
                    }
                })
                .child(Textarea::new(input).appearance(false).on_paste(move |item, _, cx| {
                    let imgs = clipboard_images(item);
                    let took = !imgs.is_empty();
                    if took {
                        paste_cb(imgs, cx);
                    }
                    took
                })),
        )
        .child(
            div()
                .mt(theme::TIGHT_GAP)
                .h(if touch { theme::TOUCH } else { theme::BAR })
                .min_w_0()
                .overflow_hidden()
                .flex()
                .items_center()
                .gap(theme::TIGHT_GAP)
                .child(div().flex_none().child(attach))
                .children(option_buttons)
                .child(div().flex_1().min_w(theme::TIGHT_GAP))
                .when_some(extra_right.filter(|_| ring), |d, el| d.child(div().flex_none().mr(theme::ICON_GAP).child(el)))
                .child(action),
        )
;
    let composer_box = ui::glass(composer_box, theme::panel_radius());
    #[cfg(target_family = "wasm")]
    let composer_box = {
        let input = input.clone();
        composer_box.capture_action(move |_: &gpui_kit::component::input::Paste, window, cx| {
            let on_images = on_images.clone();
            let on_error = on_error.clone();
            crate::platform::paste_textarea_web(
                input.clone(),
                window,
                cx,
                move |imgs, _, cx| on_images(imgs, cx),
                move |cx| on_error(HTTPS_PASTE.into(), cx),
            );
        })
    };
    composer_box
}

pub(crate) const HTTPS_PASTE: &str = "Clipboard paste requires HTTPS";

/// Attaches dropped images and types the other dropped files' paths at the cursor, quoted as the
/// terminal pastes them (see `terminal_view::quote_paths`).
#[cfg(not(target_family = "wasm"))]
fn drop_files(
    paths: &ExternalPaths,
    input: &Entity<TextareaState>,
    _upload: Option<Upload>,
    on_images: impl Fn(Vec<(String, Vec<u8>)>, &mut App),
    _on_error: impl Fn(String, &mut App),
    window: &mut Window,
    cx: &mut App,
) {
    let (images, others) = split_dropped(paths.paths());
    if !images.is_empty() {
        on_images(images, cx);
    }
    insert_paths(input, &others, window, cx);
}

/// In the browser a drop holds files, not paths: images are read and attached, and other files are
/// uploaded through `upload` (none in the New task modal, so they are refused there), whose
/// reply's path is typed at the cursor.
#[cfg(target_family = "wasm")]
fn drop_files(
    _paths: &ExternalPaths,
    input: &Entity<TextareaState>,
    upload: Option<Upload>,
    on_images: impl Fn(Vec<(String, Vec<u8>)>, &mut App) + 'static,
    on_error: impl Fn(String, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let (mut images, mut others) = (Vec::new(), Vec::new());
    for file in platform::take_dropped_files() {
        match platform::image_mime(&file.type_(), &file.name()) {
            Some(mime) => images.push((mime.to_string(), file)),
            None => others.push((file.name(), file)),
        }
    }
    if !images.is_empty() {
        let (tx, rx) = async_channel::bounded(1);
        platform::read_image_files(images, move |read| { let _ = tx.try_send(read); });
        cx.spawn(async move |cx| {
            if let Ok(read) = rx.recv().await && !read.is_empty() {
                cx.update(|cx| on_images(read, cx));
            }
        })
        .detach();
    }
    if others.is_empty() { return }
    let Some(upload) = upload else {
        on_error("Only images can be dropped here".into(), cx);
        return;
    };
    let (tx, rx) = async_channel::bounded(1);
    platform::read_files(others, move |read| { let _ = tx.try_send(read); });
    let input = input.clone();
    window
        .spawn(cx, async move |cx| {
            let Ok(read) = rx.recv().await else { return };
            for (name, bytes) in read {
                let saved = upload(name.clone(), bytes).await;
                cx.update(|window, cx| match saved {
                    Ok(path) => insert_paths(&input, &[PathBuf::from(path)], window, cx),
                    Err(e) => on_error(format!("{name} not uploaded: {e}"), cx),
                })
                .ok();
            }
        })
        .detach();
}

/// Dropped files split into images to attach, as `(mime, bytes)`, and the rest. An image that
/// cannot be read counts as the rest.
#[cfg(not(target_family = "wasm"))]
fn split_dropped(paths: &[PathBuf]) -> (Vec<(String, Vec<u8>)>, Vec<PathBuf>) {
    let mut images = Vec::new();
    let mut others = Vec::new();
    for path in paths {
        match read_image(path) {
            Some(image) => images.push(image),
            None => others.push(path.clone()),
        }
    }
    (images, others)
}

/// An image file's `(mime, bytes)`, picked by its extension; none for other files.
#[cfg(not(target_family = "wasm"))]
fn read_image(path: &std::path::Path) -> Option<(String, Vec<u8>)> {
    let mime = platform::image_mime("", &path.file_name()?.to_string_lossy())?;
    let bytes = std::fs::read(path).ok()?;
    Some((sniff_image_mime(&bytes, mime).into(), bytes))
}

fn insert_paths(input: &Entity<TextareaState>, paths: &[PathBuf], window: &mut Window, cx: &mut App) {
    if paths.is_empty() { return }
    let text = crate::terminal_view::quote_paths(paths);
    input.update(cx, |s, cx| s.insert(text, window, cx));
    window.focus(&input.read(cx).focus_handle(cx), cx);
}

fn short_mode_label(label: &str) -> String {
    match label {
        "Bypass permissions" => "Bypass".into(),
        "Accept edits" => "Edits".into(),
        "Plan mode" => "Plan".into(),
        "Full access" => "Full".into(),
        "Read-only" => "Read".into(),
        "On request" => "Ask".into(),
        "Auto (sandbox)" => "Auto".into(),
        other => other.to_string(),
    }
}

fn short_if(compact: bool, label: String) -> String {
    if compact { short_mode_label(&label) } else { label }
}

/// The chips' labels. An unset effort or mode the agent reported reads `<label> · default`.
fn chip_texts(choices: &OptionChoices, compact: bool) -> [String; 3] {
    let label = |list: &[(Option<String>, String)], value: &Option<String>| -> String {
        list.iter()
            .find(|(v, _)| v == value)
            .map(|(_, l)| l.clone())
            .or_else(|| value.as_deref().map(model_label))
            .unwrap_or_default()
    };
    let effort = match &choices.default_effort {
        Some(d) => format!("{} · default", label_of(&choices.efforts, d)),
        _ => label(&choices.efforts, &choices.effort),
    };
    let mode = match &choices.default_mode {
        Some(d) => format!("{} · default", short_if(compact, label_of(&choices.modes, d))),
        _ => short_if(compact, label(&choices.modes, &choices.mode)),
    };
    [label(&choices.models, &choices.model), effort, mode]
}

/// What the toolbar shows, see `fit_chips`. Index 0 is Model, 1 Effort, 2 Mode.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ChipLayout {
    icon_only: [bool; 3],
    shown: [bool; 3],
    ring: bool,
}

/// The layouts from roomiest to tightest: Effort, Mode and Model go icon-only in that order, then
/// Effort, Mode, the context ring and Model are dropped in that order. A chip is never truncated.
fn chip_layout(step: usize) -> ChipLayout {
    ChipLayout {
        icon_only: [step >= 3, step >= 1, step >= 2],
        shown: [step < 7, step < 4, step < 5],
        ring: step < 6,
    }
}

const CHIP_STEPS: usize = 8;

/// The first layout whose estimated width fits `row_w` (rems). The estimate measures each label
/// with the UI font at the button text size (`text-xs`) and adds the button's padding, icon and
/// gap; the `+`, action button and (when `has_ring`) context ring are always counted.
fn fit_chips(row_w: f32, texts: &[String; 3], touch: bool, has_ring: bool, window: &Window) -> ChipLayout {
    let measure = |t: &str| theme::text_width(t, Rems(0.75), window);
    let widths = texts.each_ref().map(|t| measure(t));
    chip_layout_for(row_w, widths, touch, has_ring)
}

fn chip_layout_for(row_w: f32, text_w: [f32; 3], touch: bool, has_ring: bool) -> ChipLayout {
    let gap = theme::TIGHT_GAP.0;
    let pad = if touch { theme::TIGHT_GAP.0 } else { theme::ICON_GAP.0 };
    let label_pad = theme::CHIP_PAD_X.0;
    let icon = if touch { theme::ICON_LG.0 } else { theme::ICON.0 };
    let button = if touch { theme::TOUCH_SM.0 } else { theme::BAR.0 };
    // Effort has no icon beside its label; Model and Mode do.
    let full = [text_w[0] + icon + gap, text_w[1], text_w[2] + icon + gap].map(|w| w + 2. * label_pad + gap);
    let icon_only = if touch { button } else { icon + 2. * pad } + gap;
    let ring = if has_ring { button + gap + theme::ICON_GAP.0 } else { 0. };
    // `+`, action button, the spacer's minimum and a margin for the estimate.
    let fixed = 2. * button + 3. * gap + 0.5;
    let width = |l: &ChipLayout| {
        let chips: f32 = (0..3).filter(|&i| l.shown[i]).map(|i| if l.icon_only[i] { icon_only } else { full[i] }).sum();
        fixed + chips + if l.ring { ring } else { 0. }
    };
    (0..CHIP_STEPS)
        .map(chip_layout)
        .find(|l| width(l) <= row_w)
        .unwrap_or_else(|| chip_layout(CHIP_STEPS - 1))
}

/// Model, effort and permission-mode dropdowns, laid out by `chip_layout`. An icon-only chip
/// carries its label as a tooltip. Chips never shrink or truncate, nor do the `+`, context ring
/// and action button.
fn options(
    id_prefix: &'static str,
    choices: OptionChoices,
    texts: [String; 3],
    layout: ChipLayout,
    touch: bool,
    on_pick: impl Fn(SessionOption, Option<String>, &mut App) + Clone + 'static,
    cx: &App,
) -> Vec<AnyElement> {
    let [model, effort, mode] = texts;
    let bypass = Agent::is_bypass_mode(choices.effective_mode());
    let current_mode = choices.effective_mode().map(String::from);
    let mode_icon = if bypass {
        Icon::new(IconName::ShieldAlert).text_color(theme::warning())
    } else {
        Icon::new(IconName::ShieldCheck)
    };
    let items = [
        (SessionOption::Model, "model", Some(crate::agent_icon(choices.agent)), model, choices.models, choices.model, false, false),
        (SessionOption::Effort, "effort", layout.icon_only[1].then(|| Icon::new(IconName::Brain)), effort, choices.efforts, choices.effort, true, false),
        (SessionOption::Mode, "mode", Some(mode_icon), mode, choices.modes, current_mode, !bypass, bypass),
    ];
    items
        .into_iter()
        .enumerate()
        .filter(|(i, _)| layout.shown[*i])
        .map(|(i, (option, kind, icon, text, list, current, muted, warn))| {
            let icons_only = layout.icon_only[i];
            let on_pick = on_pick.clone();
            let mut button = ui::glass_button(Button::new(SharedString::from(format!("{id_prefix}-{kind}"))), cx)
                .xsmall()
                .when(touch && icons_only, |b| b.size(theme::TOUCH_SM))
                .when(touch && !icons_only, |b| b.h(theme::TOUCH_SM))
                .when(!icons_only, |b| b.px(theme::CHIP_PAD_X));
            if let Some(icon) = icon {
                button = button.icon(icon);
            }
            let button = if icons_only { button.tooltip(text) } else { button.label(text) };
            let button = button
                .when(warn, |b| b.text_color(theme::warning()))
                .when(muted && !icons_only, |b| b.text_color(theme::secondary()))
                .dropdown_menu(move |mut menu, _, _| {
                    for (value, text) in &list {
                        let on_pick = on_pick.clone();
                        let value = value.clone();
                        menu = menu.item(
                            menu_item(text.clone(), touch)
                                .checked(value == current)
                                .on_click(move |_, _, cx| on_pick(option, value.clone(), cx)),
                        );
                    }
                    menu
                });
            div().flex_none().child(button).into_any_element()
        })
        .collect()
}

pub fn send_button(
    id: impl Into<ElementId>,
    active: bool,
    touch: bool,
    tooltip: Option<&'static str>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let size = if touch { theme::TOUCH_SM } else { theme::BAR };
    let (fill, hover) = if active { ui::tinted(theme::primary()) } else { (theme::glass(), theme::glass()) };
    let arrow = Icon::new(IconName::ArrowUp)
        .size(if touch { theme::ICON_LG } else { theme::ICON })
        .text_color(if active { theme::primary() } else { theme::faint() });
    ui::round_button(id, size, fill, hover, arrow)
        .on_click(on_click)
        .when_some(tooltip.filter(|_| !touch), |d, tip| {
            d.tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
        })
        .into_any_element()
}

/// In the send button's place while a turn runs: red-tinted glass with a stop square.
pub fn stop_button(
    id: impl Into<ElementId>,
    touch: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let size = if touch { theme::TOUCH_SM } else { theme::BAR };
    let square = div().size(theme::ICON_SM).rounded(theme::RADIUS_XS).bg(theme::error());
    let (fill, hover) = ui::tinted(theme::error());
    ui::round_button(id, size, fill, hover, square)
        .on_click(on_click)
        .into_any_element()
}

fn menu_item(label: impl Into<SharedString>, touch: bool) -> PopupMenuItem {
    let label: SharedString = label.into();
    if touch {
        PopupMenuItem::element(move |_, _| {
            div().h(theme::TOUCH).flex().items_center().text_color(theme::text()).child(label.clone())
        })
    } else {
        PopupMenuItem::new(label)
    }
}

/// The pasteable images on the clipboard, as (mime type, bytes).
pub fn clipboard_images(item: &ClipboardItem) -> Vec<(String, Vec<u8>)> {
    item.entries()
        .iter()
        .filter_map(|entry| {
            let ClipboardEntry::Image(image) = entry else { return None };
            let fallback = match image.format {
                ImageFormat::Png => "image/png",
                ImageFormat::Jpeg => "image/jpeg",
                ImageFormat::Gif => "image/gif",
                ImageFormat::Webp => "image/webp",
                _ => return None,
            };
            let mime = sniff_image_mime(&image.bytes, fallback);
            Some((mime.into(), image.bytes.clone()))
        })
        .collect()
}

fn attached(mime: &str, bytes: &[u8]) -> Arc<Image> {
    let format = match sniff_image_mime(bytes, mime) {
        "image/png" => ImageFormat::Png,
        "image/gif" => ImageFormat::Gif,
        "image/webp" => ImageFormat::Webp,
        _ => ImageFormat::Jpeg,
    };
    Arc::new(Image::from_bytes(format, bytes.to_vec()))
}

/// An attached image's thumbnail with a button that runs `remove`.
fn thumbnail(
    image: Arc<Image>,
    id_prefix: &'static str,
    i: usize,
    touch: bool,
    remove: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    div()
        .relative()
        .size(if touch { rems(4.75) } else { theme::THUMB })
        .rounded(theme::RADIUS)
        .overflow_hidden()
        .border_1()
        .border_color(theme::divider())
        .child(img(image).size_full().object_fit(ObjectFit::Cover))
        .child(
            div()
                .id(SharedString::from(format!("{id_prefix}-remove-image-{i}")))
                .absolute()
                .top(theme::TIGHT_GAP)
                .right(theme::TIGHT_GAP)
                .size(if touch { theme::AVATAR } else { theme::ICON_LG })
                .rounded_full()
                .bg(theme::scrim())
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_click(remove)
                .child(
                    Icon::new(IconName::Close)
                        .size(if touch { theme::ICON_SM } else { theme::ICON_XS })
                        .text_color(theme::text()),
                ),
        )
}

/// Opens a file picker for images and delivers chosen `(mime, bytes)` pairs to `on_images`.
fn pick_images(cx: &mut App, on_images: impl FnOnce(Vec<(String, Vec<u8>)>, &mut App) + 'static) {
    #[cfg(not(target_family = "wasm"))]
    {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach images".into()),
        });
        cx.spawn(async move |cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            let images: Vec<_> = paths.iter().filter_map(|path| read_image(path)).collect();
            if !images.is_empty() {
                cx.update(|cx| on_images(images, cx));
            }
        })
        .detach();
    }
    #[cfg(target_family = "wasm")]
    {
        let (tx, rx) = async_channel::bounded::<Vec<(String, Vec<u8>)>>(1);
        crate::platform::pick_images_web(move |items| {
            let _ = tx.try_send(items);
        });
        cx.spawn(async move |cx| {
            if let Ok(items) = rx.recv().await
                && !items.is_empty()
            {
                cx.update(|cx| on_images(items, cx));
            }
        })
        .detach();
    }
}

/// Reads images from the clipboard and delivers them to `on_images`.
fn paste_images(
    cx: &mut App,
    on_images: impl FnOnce(Vec<(String, Vec<u8>)>, &mut App) + 'static,
    on_https_error: impl FnOnce(&mut App) + 'static,
) {
    #[cfg(not(target_family = "wasm"))]
    {
        let _ = on_https_error;
        if let Some(item) = cx.read_from_clipboard() {
            let images = clipboard_images(&item);
            if !images.is_empty() {
                on_images(images, cx);
            }
        }
    }
    #[cfg(target_family = "wasm")]
    {
        let read = cx.read_from_clipboard_async();
        cx.spawn(async move |cx| match read.await {
            Ok(Some(clipboard)) => {
                let images = clipboard_images(&clipboard);
                if !images.is_empty() {
                    cx.update(|cx| on_images(images, cx));
                }
            }
            Ok(None) => {}
            Err(ClipboardReadError::Unavailable) => {
                cx.update(|cx| on_https_error(cx));
            }
            Err(_) => {}
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use waddle_protocol::agent::Agent;

    use super::{OptionChoices, chip_layout, chip_layout_for};

    #[test]
    fn dropped_images_attach_and_other_files_stay_paths() {
        let dir = std::env::temp_dir().join(format!("composer-drop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("shot.PNG");
        std::fs::write(&png, b"\x89PNG\r\n\x1a\nrest").unwrap();
        let notes = dir.join("my notes.txt");
        std::fs::write(&notes, b"hi").unwrap();
        let missing = dir.join("gone.png");

        let (images, others) = super::split_dropped(&[png, notes.clone(), missing.clone()]);
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].0, "image/png");
        assert_eq!(others, vec![notes, missing]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn option_choices_use_static_fallback_and_normalize_live_lists() {
        let fallback = OptionChoices::from_agent(Agent::Claude, Some("opus".into()), None, Some("plan".into()));
        assert_eq!(fallback.models[0], (None, "Default model".into()));
        assert!(fallback.models.iter().any(|(v, _)| v.as_deref() == Some("opus")));

        let live = OptionChoices::from_live(
            Agent::Antigravity,
            None,
            Some("high".into()),
            None,
            &[("gemini-4-neon".into(), "Gemini 4 Neon".into())],
            &[("high".into(), "High".into())],
            &[("default".into(), "Default".into()), ("auto".into(), "Auto".into())],
        );
        assert_eq!(live.models[0], (None, "Default model".into()));
        assert_eq!(live.models[1], (Some("gemini-4-neon".into()), "Gemini 4 Neon".into()));
        assert_eq!(live.efforts, vec![(Some("high".into()), "High".into())]);
        assert_eq!(
            live.modes,
            vec![
                (None, "Default".into()),
                (Some("auto".into()), "Auto".into()),
                (Some("bypass-permissions".into()), "Bypass permissions".into()),
            ]
        );
    }

    #[test]
    fn claude_models_read_with_their_versions() {
        let list = [("default", "Default (Opus 5.6)"), ("opus", "Opus 5.6")].map(|(v, l)| (v.to_string(), l.to_string()));
        let chat = |model: Option<&str>, list: &[(String, String)]| OptionChoices::from_live(Agent::Claude, model.map(String::from), None, None, list, &[], &[]);
        let chip = |c: OptionChoices| super::chip_texts(&c, false)[0].clone();
        assert_eq!(chat(Some("opus"), &list).models, [(None, "Default (Opus 5.6)".into()), (Some("opus".into()), "Opus 5.6".into())]);
        assert_eq!(chip(chat(None, &list)), "Default (Opus 5.6)");
        assert_eq!(chip(chat(Some("opus"), &list)), "Opus 5.6");
        assert_eq!(chip(chat(Some("claude-haiku-4-5-20251001"), &list)), "Haiku 4.5");
        // No list: a bridge started by an older Waddle.
        assert_eq!(chip(chat(Some("opus"), &[]).with_reported_model(Some("claude-opus-5-5"))), "Opus 5.5");
        assert_eq!(chip(chat(Some("sonnet"), &[]).with_reported_model(Some("claude-opus-5-5"))), "Sonnet");
        assert_eq!(chip(chat(Some("opus"), &[]).with_reported_model(None)), "Opus");
    }

    #[test]
    fn unset_effort_and_mode_show_what_claude_reports() {
        let unset = OptionChoices::from_agent(Agent::Claude, None, None, None).with_defaults(Some("medium"), Some("auto"));
        assert_eq!(unset.efforts[0], (None, "Default (Medium)".into()));
        assert_eq!(unset.modes[0], (None, "Ask before edits".into()));
        assert_eq!(super::chip_texts(&unset, false)[1..], ["Medium · default".to_string(), "Auto mode · default".into()]);

        let picked = OptionChoices::from_agent(Agent::Claude, None, Some("high".into()), Some("plan".into()))
            .with_defaults(Some("medium"), Some("auto"));
        assert_eq!(picked.efforts[0], (None, "Default effort".into()));
        assert_eq!(super::chip_texts(&picked, false)[1..], ["High".to_string(), "Plan mode".into()]);

        let unknown = OptionChoices::from_agent(Agent::Claude, None, None, None).with_defaults(None, Some("default"));
        assert_eq!(super::chip_texts(&unknown, false)[1..], ["Default effort".to_string(), "Ask before edits".into()]);
    }

    #[test]
    fn chips_go_icon_only_then_drop_as_room_shrinks() {
        let texts = [9., 3., 5.];
        let at = |w| chip_layout_for(w, texts, false, true);
        assert_eq!(at(100.), chip_layout(0));
        let mut prev = 0;
        for w in (0..100).rev() {
            let step = (0..super::CHIP_STEPS).find(|&s| chip_layout(s) == at(w as f32)).unwrap();
            assert!(step >= prev, "room {w} went back to step {step} from {prev}");
            prev = step;
        }
        assert_eq!(prev, super::CHIP_STEPS - 1);
        let order: Vec<_> = (0..super::CHIP_STEPS).map(chip_layout).collect();
        assert_eq!(order[1].icon_only, [false, true, false]);
        assert_eq!(order[2].icon_only, [false, true, true]);
        assert_eq!(order[3].icon_only, [true, true, true]);
        assert!(order[3].shown == [true; 3] && order[4].shown == [true, false, true]);
        assert!(order[5].shown == [true, false, false] && order[5].ring && !order[6].ring);
        assert!(order[6].shown == [true, false, false] && order[7].shown == [false; 3]);
        // Room for little more than `+` and the action button: no chip may push the button out.
        assert_eq!(at(2. * crate::theme::BAR.0 + 1.).shown, [false; 3]);
    }
}
