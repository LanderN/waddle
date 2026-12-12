//! Paddock: a native app for running coding agents on herdr-core (hc). See README.md.

mod actions;
mod agent;
mod app;
mod attach;
mod bots;
mod bridge;
mod bridge_agy;
mod chat;
mod chat_view;
mod control;
mod diff_view;
mod forge;
mod hc;
mod planner;
mod placement;
mod layout;
mod machine;
mod notify;
mod probes;
mod projects;
mod status_bar;
mod status_line;
mod store;
mod terminal_view;
mod theme;
mod titles;
mod tool_view;

use gpui_kit::*;

gpui_kit::assets::icon_assets!(ExtraIcons, [GitPullRequest, GitPullRequestDraft, GitPullRequestClosed, GitMerge, CircleSlash,
    Sparkles, Brain, ShieldCheck, Columns2, Rows2, Maximize2, Minimize2, FilePen, FilePlus, FolderSearch, ListTodo,
    Wrench, Pencil]);

/// gpui-kit's icons and the few more the sidebar's merge requests, the composer, the pane headers and the
/// chat's tool calls use.
struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<std::borrow::Cow<'static, [u8]>>> {
        match ExtraIcons.load(path)? {
            Some(bytes) => Ok(Some(bytes)),
            None => gpui_kit::assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("split") {
        std::process::exit(control::split(&args[2..]));
    }
    if args.get(1).map(String::as_str) == Some("remote") {
        std::process::exit(machine::serve(&args[2..]));
    }
    if args.get(1).map(String::as_str) == Some("bridge") {
        let flag = |name: &str| args.iter().any(|a| a == name);
        let value = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
        let session = value("--session")
            .unwrap_or_else(|| { eprintln!("usage: paddock bridge --session <id> [--agent claude|antigravity] [--task <folder>] [--resume] [--bot]"); std::process::exit(2) });
        let agent = match value("--agent") {
            Some(a) => agent::Agent::parse(&a).unwrap_or_else(|| { eprintln!("paddock bridge: unknown agent {a}"); std::process::exit(2) }),
            None => agent::Agent::Claude,
        };
        bridge::run(bridge::Args {
            session,
            agent,
            task: value("--task").map(Into::into),
            resume: flag("--resume"),
            bot: flag("--bot"),
            model: value("--model"),
            effort: value("--effort"),
            mode: value("--permission-mode"),
        });
    }

    gpui_kit::application().with_assets(AppAssets).run(|cx| {
        gpui_kit::init(cx);
        let options = WindowOptions {
            window_bounds: Some(placement::initial(cx)),
            titlebar: Some(TitlebarOptions { title: Some("Paddock".into()), ..Default::default() }),
            app_id: Some("paddock".into()),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| app::Paddock::new(window, cx))).detach();
    });
}
