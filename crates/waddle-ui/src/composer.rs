//! Shared composer card used by `ChatView` and the New task modal: attached image thumbnails,
//! textarea with image paste and file drop, "+" attach menu, model/effort/permission-mode
//! dropdowns, and action button.

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use waddle_protocol::agent::Agent;
use waddle_protocol::chat::{model_label, sniff_image_mime};
use waddle_protocol::model::SessionOption;

use crate::platform::{self, Upload};
use crate::theme;

pub struct OptionChoices {
    pub agent: Agent,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<String>,
    pub models: Vec<(Option<String>, String)>,
    pub efforts: Vec<(Option<String>, String)>,
    pub modes: Vec<(Option<String>, String)>,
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
            let live = live_models.iter().map(|(v, l)| (Some(v.clone()), l.clone()));
            if model.is_some() {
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
        Self { agent, model, effort, mode, models, efforts, modes }
    }
}

/// Renders the composer card: image thumbnails, textarea with paste support, and the toolbar
/// (`+` attach menu, model/effort/mode dropdowns, and right-aligned action button). Dropped images
/// are attached and other dropped files' paths typed at the cursor (see `drop_files`).
#[allow(clippy::too_many_arguments)]
pub fn card(
    id_prefix: &'static str,
    input: &Entity<TextareaState>,
    images: &[(String, Vec<u8>)],
    choices: Option<OptionChoices>,
    icons_only: bool,
    narrow: bool,
    compact: bool,
    touch: bool,
    extra_right: Option<AnyElement>,
    action: AnyElement,
    on_images: impl Fn(Vec<(String, Vec<u8>)>, &mut App) + Clone + 'static,
    on_remove_image: impl Fn(usize, &mut App) + Clone + 'static,
    on_error: impl Fn(String, &mut App) + Clone + 'static,
    on_option: impl Fn(SessionOption, Option<String>, &mut App) + Clone + 'static,
    upload: Option<Upload>,
) -> impl IntoElement {
    let thumbs = images.iter().enumerate().map(|(i, (mime, bytes))| {
        let on_remove = on_remove_image.clone();
        thumbnail(mime, bytes, id_prefix, i, touch, move |_, _, cx| on_remove(i, cx))
    });
    let style_glass = theme::style().glass;
    let attach = {
        let pick_cb = on_images.clone();
        let paste_cb = on_images.clone();
        let err_cb = on_error.clone();
        Button::new(SharedString::from(format!("{id_prefix}-attach")))
            .ghost()
            .when(!touch, |b| b.xsmall())
            .when(touch, |b| b.size(theme::TOUCH_SM))
            .when_some(style_glass, |b, glass| b.rounded(px(999.)).bg(glass))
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
    let option_buttons = choices
        .map(|c| options(id_prefix, c, icons_only, narrow, compact, touch, on_option))
        .unwrap_or_default();
    let paste_cb = on_images.clone();
    let style = theme::style();
    let composer_box = div()
        .flex()
        .flex_col()
        .gap(theme::TIGHT_GAP)
        .px(theme::PANEL_PAD)
        .py(theme::ICON_GAP)
        .border_1()
        .map(|d| match style.glass {
            None => d.rounded(theme::RADIUS_XL).border_color(theme::divider()).bg(theme::surface()),
            Some(glass) => d.relative().rounded(theme::panel_radius()).border_color(style.edge.unwrap_or_else(theme::divider)).bg(glass),
        })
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
        .when(!images.is_empty(), |d| d.child(div().flex().flex_wrap().gap(theme::ICON_GAP).children(thumbs)))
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
                .h(if touch { theme::TOUCH } else { theme::BAR })
                .min_w_0()
                .overflow_hidden()
                .flex()
                .items_center()
                .gap(theme::TIGHT_GAP)
                .child(div().flex_none().child(attach))
                .children(option_buttons)
                .child(div().flex_1().min_w(theme::TIGHT_GAP))
                .when_some(extra_right.filter(|_| !narrow), |d, el| d.child(div().flex_none().mr(theme::ICON_GAP).child(el)))
                .child(action),
        )
        .children(style.glass.and_then(|_| theme::highlight(theme::panel_radius())));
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

const HTTPS_PASTE: &str = "Clipboard paste requires HTTPS";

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

/// Model, effort and permission-mode dropdowns. All three truncate their labels as space shrinks
/// (the `+`, context ring and action button never do); mode labels are shortened on narrow/touch
/// screens, and below `theme::COMPOSER_LABELS` (`icons_only`) only icons show with the label in a tooltip.
/// Below `theme::COMPOSER_NARROW` (`narrow`) only the model dropdown stays and the context ring is dropped.
fn options(
    id_prefix: &'static str,
    choices: OptionChoices,
    icons_only: bool,
    narrow: bool,
    compact: bool,
    touch: bool,
    on_pick: impl Fn(SessionOption, Option<String>, &mut App) + Clone + 'static,
) -> Vec<AnyElement> {
    let label = |list: &[(Option<String>, String)], value: &Option<String>| -> String {
        list.iter()
            .find(|(v, _)| v == value)
            .map(|(_, l)| l.clone())
            .or_else(|| value.as_deref().map(model_label))
            .unwrap_or_default()
    };
    let model = label(&choices.models, &choices.model);
    let effort = label(&choices.efforts, &choices.effort);
    let raw_mode = label(&choices.modes, &choices.mode);
    let mode = if compact { short_mode_label(&raw_mode) } else { raw_mode };
    let bypass = Agent::is_bypass_mode(choices.mode.as_deref());
    let mode_icon = if bypass {
        Icon::new(IconName::ShieldAlert).text_color(theme::warning())
    } else {
        Icon::new(IconName::ShieldCheck)
    };
    let items = [
        (SessionOption::Model, "model", Some(crate::agent_icon(choices.agent)), model, choices.models, choices.model, false, false),
        (SessionOption::Effort, "effort", icons_only.then(|| Icon::new(IconName::Brain)), effort, choices.efforts, choices.effort, true, false),
        (SessionOption::Mode, "mode", Some(mode_icon), mode, choices.modes, choices.mode, !bypass, bypass),
    ];
    let glass = theme::style().glass;
    items
        .into_iter()
        .filter(|(option, ..)| !(narrow && *option != SessionOption::Model))
        .map(|(option, kind, icon, text, list, current, muted, warn)| {
            let on_pick = on_pick.clone();
            let mut button = Button::new(SharedString::from(format!("{id_prefix}-{kind}")))
                .ghost()
                .xsmall()
                .when(touch && icons_only, |b| b.size(theme::TOUCH_SM))
                .when(touch && !icons_only, |b| b.h(theme::TOUCH_SM).px(theme::TIGHT_GAP))
                .when_some(glass, |b, glass| b.rounded(px(999.)).bg(glass).when(!icons_only && !touch, |b| b.px(theme::ICON_GAP)));
            if let Some(icon) = icon {
                button = button.icon(icon);
            }
            let button = if icons_only { button.tooltip(text) } else { button.label(text) };
            let button = button
                .max_w(relative(1.))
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
            if icons_only {
                div().flex_none().child(button).into_any_element()
            } else {
                div().min_w_0().flex_shrink(1.).truncate().child(button).into_any_element()
            }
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
    div()
        .id(id)
        .size(size)
        .flex_none()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .bg(if active { theme::primary() } else { theme::selected() })
        .hover(|s| s.opacity(0.9))
        .on_click(on_click)
        .when_some(tooltip.filter(|_| !touch), |d, tip| {
            d.tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
        })
        .child(
            Icon::new(IconName::ArrowUp)
                .size(if touch { theme::ICON_LG } else { theme::ICON })
                .text_color(if active { theme::pane() } else { theme::faint() }),
        )
        .into_any_element()
}

pub fn stop_button(
    id: impl Into<ElementId>,
    touch: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let size = if touch { theme::TOUCH_SM } else { theme::BAR };
    div()
        .id(id)
        .size(size)
        .flex_none()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .bg(theme::error())
        .hover(|s| s.opacity(0.9))
        .on_click(on_click)
        .child(div().size(theme::ICON_SM).rounded(theme::RADIUS_XS).bg(gpui_kit::white()))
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

/// An attached image's thumbnail with a button that runs `remove`.
fn thumbnail(
    mime: &str,
    bytes: &[u8],
    id_prefix: &'static str,
    i: usize,
    touch: bool,
    remove: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let format = match sniff_image_mime(bytes, mime) {
        "image/png" => ImageFormat::Png,
        "image/gif" => ImageFormat::Gif,
        "image/webp" => ImageFormat::Webp,
        _ => ImageFormat::Jpeg,
    };
    div()
        .relative()
        .size(if touch { rems(4.75) } else { theme::THUMB })
        .rounded(theme::RADIUS)
        .overflow_hidden()
        .border_1()
        .border_color(theme::divider())
        .child(img(Arc::new(Image::from_bytes(format, bytes.to_vec()))).size_full().object_fit(ObjectFit::Cover))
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

    use super::OptionChoices;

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
}
