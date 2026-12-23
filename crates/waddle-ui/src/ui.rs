//! The controls every view builds from, in Waddle's look (`theme` holds its values): rimmed glass
//! and card surfaces, buttons, pills, fields, segmented choices, steppers and menu rows.

use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::{Icon, Sizable};
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants};
use gpui_kit::prelude::*;
use gpui_kit::*;
use waddle_protocol::review::FileStatus;

use crate::{motion, platform, theme};

const fn r(px: f32) -> Rems {
    Rems(px / theme::REM)
}

/// The height of a form control: fields, field buttons, segmented choices, steppers.
pub const CONTROL: Rems = r(34.);
const FIELD: Rems = r(200.);
/// The widest a `column_pane`'s column grows.
const COLUMN: Rems = r(720.);
const STEP_VALUE: Rems = r(52.);
/// A `modal`'s share of the window's height.
const MODAL_HEIGHT: f32 = 0.86;

/// `e` rounded by `r`, filled with `fill`, in the rim, with the top highlight. Call it after adding
/// `e`'s children: the highlight goes last.
pub fn surface<E: Styled + ParentElement>(e: E, r: Rems, fill: Hsla) -> E {
    e.relative().rounded(r).bg(fill).border_1().border_color(theme::edge()).child(theme::highlight(r))
}

/// A floating `surface` with the panel radius and shadow: dialogs, the palette, the New task form.
pub fn panel<E: Styled + ParentElement>(e: E, fill: Hsla) -> E {
    surface(e.shadow(theme::panel_shadow(fill)), theme::panel_radius(), fill)
}

/// A glass `surface`: capsules, controls, inset panels.
pub fn glass<E: Styled + ParentElement>(e: E, r: Rems) -> E {
    surface(e, r, theme::glass())
}

/// A card `surface`: code blocks, images, a selected todo, the details panel.
pub fn card<E: Styled + ParentElement>(e: E, r: Rems) -> E {
    surface(e, r, theme::in_pane(theme::card()))
}

/// A glass capsule button, brightening under the pointer. It has the rim without the top highlight:
/// a `Button` puts its children inside its padding, where the highlight draws a second outline.
pub fn glass_button(b: Button, cx: &App) -> Button {
    b.custom(ButtonCustomVariant::new(cx).color(theme::glass()).foreground(theme::text())
        .hover(theme::glass_hover()).hover_foreground(theme::text()).active(theme::glass_active()))
        .rounded(px(theme::CAPSULE.0 * theme::REM)).bg(theme::glass()).border_1().border_color(theme::edge())
}

/// A round `glass_button` `size` across with an icon, on which `lit` fades in under the pointer: the
/// sidebar's top row and the window buttons.
pub fn round_icon_button(id: impl Into<ElementId>, icon: Icon, size: Rems, lit: Hsla, cx: &App) -> Button {
    let still = ButtonCustomVariant::new(cx).color(theme::glass()).foreground(theme::text())
        .hover(theme::glass()).hover_foreground(theme::text()).active(theme::glass_active());
    glass_button(Button::new(id), cx).custom(still).flex_none().size(size).p_0().icon(icon)
        .child(motion::light(false, true, lit, theme::CAPSULE))
}

/// A small `glass_button` with an icon and a label.
pub fn small_button(id: impl Into<ElementId>, icon: IconName, label: impl Into<SharedString>, cx: &App) -> Button {
    glass_button(Button::new(id), cx).small().px(theme::CHIP_PAD_X).icon(Icon::new(icon).size(theme::ICON_SM)).label(label)
}

/// A round button `size` across holding `child`, filled with `fill` in the rim with the top
/// highlight, filled with `hover` under the pointer: the composer's send and stop.
pub fn round_button(id: impl Into<ElementId>, size: Rems, fill: Hsla, hover: Hsla, child: impl IntoElement) -> Stateful<Div> {
    surface(div().id(id).size(size).flex_none().flex().items_center().justify_center().cursor_pointer()
        .hover(move |s| s.bg(hover)).active(move |s| s.bg(fill)).child(child), theme::CAPSULE, fill)
}

/// A capsule button with no fill until the pointer is over it.
pub fn ghost_button(b: Button) -> Button {
    b.ghost().rounded(px(theme::CAPSULE.0 * theme::REM))
}

/// Glass tinted with `colour`, and the same under the pointer.
pub fn tinted(colour: Hsla) -> (Hsla, Hsla) {
    (colour.opacity(0.18), colour.opacity(0.3))
}

/// A text button whose label may wrap: glass, with `tint` tinted glass and its text in that colour.
pub fn text_button(id: impl Into<ElementId>, label: impl Into<SharedString>, tint: Option<Hsla>, touch: bool) -> Stateful<Div> {
    let d = div().id(id).min_w_0().max_w_full()
        .min_h(if touch { theme::TOUCH } else { theme::CHIP })
        .px(if touch { theme::CONTENT_PAD } else { theme::ROW_PAD_X })
        .py(if touch { theme::ROW_PAD_Y } else { theme::TIGHT_GAP })
        .flex().flex_col().justify_center().text_sm().font_weight(FontWeight::MEDIUM).cursor_pointer()
        .child(div().min_w_0().child(label.into()));
    match tint {
        Some(colour) => {
            let (fill, hover) = tinted(colour);
            surface(d.text_color(colour).hover(move |s| s.bg(hover)).active(move |s| s.bg(fill)), theme::CAPSULE, fill)
        }
        None => glass(d.text_color(theme::text()).hover(|s| s.bg(theme::glass_hover())).active(|s| s.bg(theme::glass_active())), theme::CAPSULE),
    }
}

/// A field-shaped glass button with a caret, for a dropdown of choices.
pub fn field_button(id: impl Into<ElementId>, label: &str, cx: &App) -> Button {
    glass_button(Button::new(id), cx).h(CONTROL).min_w(FIELD).child(div().w_full().flex().items_center().justify_between().gap(theme::ICON_GAP)
        .child(div().truncate().text_sm().text_color(theme::text()).child(label.to_string()))
        .child(Icon::new(IconName::ChevronDown).size(theme::ICON_SM).text_color(theme::faint())))
}

/// A text field (an `Input` or `Textarea`) in glass inside the rim, rounded by `r`; the focus ring
/// stays. A click gives the web client's text input `config` (its state's
/// `text_input_configuration()`).
pub fn field(input: impl Styled + IntoElement, config: TextInputConfiguration, r: Rems) -> Div {
    div().relative()
        .capture_any_mouse_down(move |ev, _, _| {
            if ev.button == MouseButton::Left { platform::apply_web_text_input_config(&config) }
        })
        .child(input.rounded(r).bg(theme::glass()).border_color(theme::edge()))
        .child(theme::highlight(r))
}

/// A small capsule tinted with `colour`: links, a status count.
pub fn pill(colour: Hsla) -> Div {
    div().flex_none().flex().items_center().gap(theme::ROW_GAP).h(theme::META_LINE).px(theme::ICON_GAP)
        .rounded(theme::CAPSULE).bg(colour.opacity(0.13)).text_xs().text_color(colour).whitespace_nowrap().overflow_hidden()
}

/// A small capsule outlined in `colour`, usually an icon and a few words: a merge request, a timer,
/// what an automation makes.
pub fn outline_pill(colour: Hsla) -> Div {
    div().flex_none().h(theme::PILL).pl(theme::TIGHT_GAP).pr(theme::ICON_GAP).flex().items_center().gap(theme::TIGHT_GAP)
        .rounded(theme::CAPSULE).border_1().border_color(colour).text_color(colour)
        .text_size(theme::TEXT_TINY).font_weight(FontWeight::MEDIUM).whitespace_nowrap()
}

/// Lines added and removed: "+3 −1".
pub fn line_counts(added: usize, removed: usize) -> Div {
    div().flex_none().flex().gap(theme::TIGHT_GAP).font_family(theme::font_mono()).text_xs()
        .child(div().text_color(theme::success()).child(format!("+{added}")))
        .child(div().text_color(theme::error()).child(format!("−{removed}")))
}

/// A changed file, filling its row: icon, name, folder, its status unless modified, how many review
/// `comments` it has, and its line `counts` (`None`: a binary file).
pub fn file_label(path: &str, status: FileStatus, counts: Option<(usize, usize)>, comments: usize) -> Div {
    let (dir, name) = path.rsplit_once('/').map_or((None, path), |(d, n)| (Some(d.to_string()), n));
    let colour = match status {
        FileStatus::Added => theme::success(),
        FileStatus::Deleted => theme::error(),
        FileStatus::Renamed => theme::info(),
        FileStatus::Modified => theme::warning(),
    };
    div().flex_1().min_w_0().flex().items_center().gap(theme::ICON_GAP)
        .child(Icon::new(IconName::FileText).size(theme::ICON_SM).flex_none().text_color(colour))
        .child(div().min_w_0().truncate().text_sm().font_weight(FontWeight::MEDIUM).text_color(theme::text()).child(name.to_string()))
        .child(div().flex_1().min_w_0().truncate().text_xs().text_color(theme::faint()).children(dir))
        .when(status != FileStatus::Modified, |d| d.child(pill(colour).child(status.short())))
        .when(comments > 0, |d| d.child(pill(theme::primary()).child(comments.to_string())))
        .child(match counts {
            Some((added, removed)) => line_counts(added, removed),
            None => div().flex_none().text_xs().text_color(theme::faint()).child("binary"),
        })
}

/// Options side by side in one glass capsule, the current one raised as a capsule of its own, which
/// glides to the next choice.
pub fn segmented<S: Into<SharedString>>(id: &'static str, options: Vec<(S, bool, impl Fn(&ClickEvent, &mut Window, &mut App) + 'static)>) -> Div {
    let (current, mark) = (options.iter().position(|o| o.1), motion::Mark::default());
    let thumb = {
        let mark = mark.clone();
        canvas(|_, _, _| {}, move |bounds, _, window, cx| {
            let glide = window.use_keyed_state((ElementId::from(id), "thumb"), cx, |_, _| motion::Glide::default());
            let (moving, at) = glide.update(cx, |g, cx| {
                (g.to(current.map(ElementId::from), cx.reduce_motion()), g.draw(mark.get(), bounds.origin, bounds))
            });
            if moving { window.request_animation_frame() }
            if let Some(at) = at { window.paint_quad(fill(at.bounds, theme::glass_hover()).corner_radii(at.radius)) }
        }).absolute().inset_0()
    };
    let segments = options.into_iter().enumerate().map(|(i, (label, on, click))| {
        div().id((id, i)).h_full().px(theme::PANEL_PAD).flex().items_center().text_sm().cursor_pointer().rounded_full()
            .relative()
            .map(|d| if on { d.text_color(theme::text()).child(motion::mark(&mark, theme::CAPSULE)) } else { d.text_color(theme::secondary()) })
            .hover(|s| s.text_color(theme::text()))
            .on_click(click)
            .child(label.into())
    });
    glass(div().flex().h(CONTROL).overflow_hidden().p(px(3.)).gap(px(2.)).child(thumb).children(segments), theme::CAPSULE)
}

type Click = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// A value between − and + buttons.
pub fn stepper(id: &'static str, value: String, minus: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    plus: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Div {
    let side = |i: usize, label: &'static str, click: Click| div().id((id, i)).w(CONTROL).h_full().flex().items_center().justify_center()
        .text_color(theme::secondary()).cursor_pointer().rounded_full()
        .hover(|s| s.text_color(theme::text()).bg(theme::glass_hover())).active(|s| s.bg(theme::glass_active()))
        .on_click(click).child(label);
    glass(div().flex().items_center().h(CONTROL)
        .child(side(0, "−", Box::new(minus)))
        .child(div().min_w(STEP_VALUE).flex().justify_center().text_sm().font_weight(FontWeight::MEDIUM).text_color(theme::text()).child(value))
        .child(side(1, "+", Box::new(plus))), theme::CAPSULE)
}

/// A scrolling `column` (a flex column), centred and at most `COLUMN` wide: the body of a `modal`.
pub fn column_pane(id: impl Into<ElementId>, column: Div) -> impl IntoElement {
    div().id(id).size_full().overflow_y_scrollbar().flex().justify_center()
        .child(column.w_full().max_w(COLUMN).px(theme::CARD_PAD).pb(theme::CARD_PAD))
}

/// A `panel` as wide as a `column_pane` and most of the window's height, centred over the dimmed
/// window (filling it on touch): `title`, then `actions` and a close button, above `body`. The
/// close button or a click outside the panel runs `close`.
pub fn modal(
    title: impl Into<SharedString>,
    actions: Option<AnyElement>,
    body: impl IntoElement,
    touch: bool,
    close: impl Fn(&(), &mut Window, &mut App) + 'static,
) -> AnyElement {
    let close = std::rc::Rc::new(close);
    let close2 = close.clone();
    let header = div().flex_none().flex().items_center().gap(theme::ICON_GAP)
        .px(theme::CARD_PAD).pt(theme::CONTENT_PAD).pb(theme::PANEL_PAD)
        .child(div().flex_1().min_w_0().truncate().text_base().font_weight(FontWeight::SEMIBOLD).text_color(theme::text()).child(title.into()))
        .children(actions)
        .child(ghost_button(Button::new("modal-close"))
            .when(touch, |b| b.w(theme::TOUCH_SM).h(theme::TOUCH_SM))
            .icon(Icon::new(IconName::Close).size(if touch { theme::ICON } else { theme::ICON_SM }))
            .on_click(move |_, window, cx| close2(&(), window, cx)));
    let card = div().id("modal").flex().flex_col()
        .map(|d| if touch { d.size_full() } else { d.w_full().max_w(COLUMN).h(relative(MODAL_HEIGHT)) })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(header)
        .child(div().flex_1().min_h_0().child(body));
    div().id("modal-scrim").absolute().inset_0().occlude()
        .when(!touch, |d| d.p(theme::CONTENT_PAD))
        .flex().items_center().justify_center()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| close(&(), window, cx))
        .child(panel(card, theme::surface()))
        .into_any_element()
}

/// A menu row: icon, label, and the key hint on the right.
pub fn item_row(icon: Icon, label: impl Into<SharedString>, key: Option<String>, touch: bool) -> Div {
    div()
        .w_full()
        .h(if touch { theme::TOUCH } else { theme::ROW })
        .px(theme::MENU_ROW_PAD_X)
        .flex()
        .items_center()
        .gap(theme::HINT_GAP)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(theme::ICON_GAP)
                .child(icon.size(theme::ICON_SM).flex_none().text_color(theme::secondary()))
                .child(div().min_w_0().truncate().text_color(theme::text()).child(label.into())),
        )
        .when_some(key, |d, h| d.child(hint(h)))
}

/// A clickable list row, filled while `on` or under the pointer.
pub fn list_row(id: impl Into<ElementId>, on: bool) -> Stateful<Div> {
    lit_row(id, on, theme::clear(theme::selected(), theme::sidebar()))
}

/// A `list_row` lit with `lit`.
pub fn lit_row(id: impl Into<ElementId>, on: bool, lit: Hsla) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .px(theme::ROW_PAD_X)
        .rounded(theme::CAPSULE)
        .flex()
        .gap(theme::ICON_GAP)
        .cursor_pointer()
        .child(motion::light(on, true, lit, theme::CAPSULE))
}

/// `text` on one line reading downwards, at most `length` rems long. GPUI can't turn text, so an SVG
/// draws it; its fonts are the system's (in the browser, see `AppAssets::with_svg_font`).
pub fn sideways(text: &str, text_size: Rems, length: f32, colour: Hsla, window: &Window) -> Svg {
    let rem = window.rem_size();
    let font_size = text_size.to_pixels(rem);
    // The SVG is XML, which control characters break.
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    let (text, _) = window.text_system().line_wrapper(font(theme::font_ui()), font_size)
        .truncate_line(text.into(), rem * length, "…", &[], TruncateFrom::End);
    let (w, h) = ((font_size * 1.4).ceil(), (rem * theme::text_width(&text, text_size, window)).ceil() + px(2.));
    // The baseline, with capitals centred across the line.
    let x = f32::from(w) / 2. - f32::from(font_size) * 0.36;
    let escape = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;");
    let data = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{0}" height="{1}" viewBox="0 0 {0} {1}"><text transform="translate({x} 0) rotate(90)" font-family="{2}" font-size="{3}">{4}</text></svg>"#,
        f32::from(w), f32::from(h), escape(&theme::font_ui()), f32::from(font_size), escape(&text),
    );
    svg().data(data.as_bytes()).flex_none().w(w).h(h).text_color(colour)
}

/// A key hint.
pub fn hint(key: impl Into<SharedString>) -> Div {
    div().flex_none().text_size(theme::TEXT_NOTE).text_color(theme::faint()).child(key.into())
}
