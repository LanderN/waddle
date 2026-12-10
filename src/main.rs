//! Paddock: a native app for running coding agents on herdr-core (hc). See README.md.

mod app;
mod attach;
mod bots;
mod bridge;
mod chat;
mod chat_view;
mod hc;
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
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("bridge") {
        let flag = |name: &str| args.iter().any(|a| a == name);
        let session = args.iter().position(|a| a == "--session").and_then(|i| args.get(i + 1)).cloned()
            .unwrap_or_else(|| { eprintln!("usage: paddock bridge --session <id> [--resume] [--bot]"); std::process::exit(2) });
        bridge::run(bridge::Args { session, resume: flag("--resume"), bot: flag("--bot") });
    }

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
