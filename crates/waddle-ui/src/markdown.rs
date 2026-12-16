//! How the chat view draws markdown: gpui-kit's `TextView` with code blocks, tables and quotes as
//! cards and a language and Copy capsule on each code block.

use gpui_kit::base::text::CodeBlock;
use gpui_kit::base::{TextView, TextViewStyle};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::theme;

/// The text views' style: the theme's colours, cards for code, tables and quotes.
pub fn style() -> TextViewStyle {
    let st = theme::style();
    let glass = st.glass.is_some();
    let edge = st.edge.unwrap_or_else(theme::divider);
    let card = st.card.unwrap_or_else(theme::surface);
    let radius = if glass { theme::RADIUS_XL } else { theme::RADIUS };
    // A 1px inset line along the top, as the timeline's glass cards have.
    let lit = |s: StyleRefinement| match st.highlight.filter(|_| glass) {
        Some(c) => s.shadow(vec![BoxShadow { color: c, offset: point(px(0.), px(1.)), blur_radius: px(0.), spread_radius: px(0.), inset: true }]),
        None => s,
    };
    let framed = || lit(StyleRefinement::default().bg(card).border_1().border_color(edge).rounded(radius));

    // Unwrapped lines keep their width in a flex row (a block child is cut to the box), so the
    // block scrolls sideways.
    let mut code = framed().pt(CODE_BAR).px(theme::CONTENT_PAD).max_h(CODE_MAX).flex();
    code.text.white_space = Some(WhiteSpace::Nowrap);
    code.overflow.x = Some(Overflow::Scroll);
    // `max_h` with a vertical scroll keeps the code block's bar pinned while it scrolls sideways.
    code.overflow.y = Some(Overflow::Scroll);
    code.restrict_scroll_to_axis = Some(true);

    let mut table = framed();
    table.overflow.x = Some(Overflow::Scroll);

    TextViewStyle::default()
        .with_foreground(theme::text())
        .with_muted_foreground(theme::secondary())
        .with_link(theme::primary())
        .with_selection(theme::primary().opacity(0.28))
        .with_code_background(card)
        .with_border(edge)
        .with_heading(|level| {
            let s = StyleRefinement::default().font_weight(FontWeight::SEMIBOLD);
            match level {
                1 => s.text_size(rems(1.5)),
                2 => s.text_size(rems(1.2)),
                3 => s.text_size(rems(1.05)),
                _ => s.text_size(rems(0.95)).text_color(theme::secondary()),
            }
        })
        .with_code_block(code)
        .with_table(table)
        .with_table_head(StyleRefinement::default().bg(glass_fill()).text_color(theme::secondary())
            .font_weight(FontWeight::SEMIBOLD).text_size(theme::TEXT_NOTE))
        // Rows keep their rules (the border colour); columns go without.
        .with_table_cell(StyleRefinement::default().border_color(transparent_black()))
        .with_table_row_hover(glass_fill())
        .with_inline_code_style(StyleRefinement::default().bg(glass_hover()).rounded(rems(999.)).px(rems(0.4)))
        // One border colour per box, so the quote card has the bar and no rim.
        .with_blockquote_style(lit(StyleRefinement::default().bg(card).rounded(radius)).border_l_2().border_color(theme::info().opacity(0.6))
            .text_color(theme::text()).py(theme::ICON_GAP).px(theme::PANEL_PAD))
        .with_dark(theme::pane().l < 0.5)
}

/// Room above a code block's first line for its bar.
const CODE_BAR: Rems = Rems(2.2);
/// How tall a code block grows before it scrolls.
const CODE_MAX: Rems = Rems(30.);

fn glass_fill() -> Hsla {
    theme::style().glass.unwrap_or_else(|| theme::text().opacity(0.04))
}

fn glass_hover() -> Hsla {
    theme::style().glass_hover.unwrap_or_else(|| theme::text().opacity(0.08))
}

/// A code block's bar: its language and a Copy button.
fn code_bar(block: &CodeBlock, _: &mut Window, _: &mut App) -> Div {
    let code = block.code().to_string();
    let capsule = || div().h(theme::PILL).px(theme::ICON_GAP).flex().items_center().rounded(rems(999.))
        .text_xs().text_color(theme::secondary());
    div().flex().gap(theme::TIGHT_GAP)
        .children(block.lang().filter(|l| !l.is_empty()).map(|l| capsule().bg(glass_hover()).child(l)))
        .child(capsule().id("copy").bg(glass_fill()).border_1().border_color(theme::style().edge.unwrap_or_else(theme::divider))
            .cursor_pointer().hover(|s| s.bg(glass_hover()).text_color(theme::text()))
            .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(code.clone())))
            .child("Copy"))
}

/// `view` with the chat view's look.
pub fn dress(view: TextView) -> TextView {
    view.style(style()).code_block_actions(code_bar)
}
