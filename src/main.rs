//! Paddock: a native client of the Paseo daemon for working with coding agents. See README.md.

mod app;
mod chat;
mod chat_view;
mod layout;
mod paseo;
mod probes;
mod projects;
mod status_bar;
mod store;
mod terminal_view;
mod theme;

use gpui_kit::*;

fn main() {
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(|cx| {
        gpui_kit::init(cx);
        theme::install(cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1500.), px(940.)), cx))),
            titlebar: Some(TitlebarOptions { title: Some("Paddock".into()), ..Default::default() }),
            app_id: Some("paddock".into()),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| app::Paddock::new(window, cx))).detach();
    });
}
