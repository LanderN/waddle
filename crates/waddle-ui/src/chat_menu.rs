//! The chat transcript's right-click menu (a long press on touch, off text): copy the selection,
//! the link or code block under the pointer, or the whole row's text.

use gpui_kit::assets::IconName;
use gpui_kit::base::{TextSelection, TextViewState};
use gpui_kit::component::Icon;
use gpui_kit::component::menu::{ContextMenuExt, PopupMenu, PopupMenuItem};
use gpui_kit::prelude::*;
use gpui_kit::*;
use markdown::mdast::Node;

use crate::app::item_row;
use crate::theme;

/// `row` with the menu. `source` is the row's text as Copy message copies it; `view` its
/// markdown, which finds the link or code block under the pointer.
pub fn wrap(row: AnyElement, source: Option<(&'static str, String)>, view: Option<Entity<TextViewState>>) -> AnyElement {
    div().child(row)
        .context_menu(move |menu, window, cx| build(menu, source.as_ref(), view.as_ref(), window, cx))
        .into_any_element()
}

fn build(mut menu: PopupMenu, source: Option<&(&'static str, String)>, view: Option<&Entity<TextViewState>>, window: &mut Window, cx: &mut App) -> PopupMenu {
    // Read now: pressing a menu item can clear the selection before its click lands.
    let selected = TextSelection::has_selection(window, cx).then(|| TextSelection::selected_text(window, cx)).filter(|t| !t.is_empty());
    let at = window.mouse_position();
    let under = view.zip(source)
        .and_then(|(v, (_, text))| Some((v.read(cx).source_offset_for_point(at)?.offset(), text)))
        .and_then(|(offset, text)| under(text, offset))
        .filter(|u| !matches!(u, Under::Link(_)) || TextSelection::is_selectable_at(at, window, cx));
    let copy_key = if cfg!(target_os = "macos") { "⌘C" } else { "⌃C" };
    menu = item(menu, IconName::Copy, "Copy", Some(copy_key), selected);
    match under {
        Some(Under::Link(url)) => menu = item(menu, IconName::Link, "Copy link", None, Some(url)),
        Some(Under::Code(code)) => menu = item(menu, IconName::Code, "Copy code", None, Some(code)),
        None => {}
    }
    if let Some((label, text)) = source {
        menu = item(menu, IconName::MessageSquare, label, None, Some(text.clone()));
    }
    if let Some(view) = view.cloned() {
        menu = menu.item(PopupMenuItem::element(move |_, cx| row(IconName::TextCursor, "Select message", None, true, crate::platform::is_touch(cx)))
            .on_click(move |_, _, cx| view.update(cx, |v, cx| v.select_all(cx))));
    }
    menu
}

/// A row that puts `text` on the clipboard; shown disabled without it.
fn item(menu: PopupMenu, icon: IconName, label: &'static str, key: Option<&'static str>, text: Option<String>) -> PopupMenu {
    let on = text.is_some();
    menu.item(PopupMenuItem::element(move |_, cx| row(icon, label, key, on, crate::platform::is_touch(cx)))
        .disabled(!on)
        .on_click(move |_, _, cx| if let Some(t) = &text { cx.write_to_clipboard(ClipboardItem::new_string(t.clone())) }))
}

fn row(icon: IconName, label: &'static str, key: Option<&'static str>, on: bool, touch: bool) -> Div {
    div().w_full().flex().items_center().pl(theme::MENU_ROW_PAD_X)
        .when(!on, |d| d.opacity(0.5))
        .child(Icon::new(icon).size(theme::ICON_SM).text_color(theme::secondary()))
        .child(item_row(label, key.filter(|_| !touch).map(String::from), touch).pl(theme::ICON_GAP))
}

#[derive(Debug, PartialEq)]
enum Under {
    Link(String),
    Code(String),
}

/// The link or fenced code block of markdown `text` at byte `offset`.
fn under(text: &str, offset: usize) -> Option<Under> {
    find(&markdown::to_mdast(text, &markdown::ParseOptions::gfm()).ok()?, offset)
}

fn find(node: &Node, offset: usize) -> Option<Under> {
    let p = node.position()?;
    if offset < p.start.offset || offset > p.end.offset { return None }
    match node {
        Node::Link(l) => Some(Under::Link(l.url.clone())),
        Node::Code(c) => Some(Under::Code(c.value.clone())),
        _ => node.children()?.iter().find_map(|c| find(c, offset)),
    }
}

#[cfg(test)]
mod tests {
    use super::{Under, under};

    #[test]
    fn finds_the_link_or_code_block_at_an_offset() {
        let text = "See [the docs](https://example.com/d) or https://x.y.\n\n```sh\nls -la\n```\n";
        assert_eq!(under(text, text.find("docs").unwrap()), Some(Under::Link("https://example.com/d".into())));
        assert_eq!(under(text, text.find("x.y").unwrap()), Some(Under::Link("https://x.y".into())));
        assert_eq!(under(text, text.find("-la").unwrap()), Some(Under::Code("ls -la".into())));
        assert_eq!(under(text, 1), None);
    }
}
