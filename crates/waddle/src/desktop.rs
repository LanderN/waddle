//! Native desktop window host: discovers or auto-starts `waddle serve`, connects over WebSocket,
//! wires desktop `HostHooks` (window placement, `notify-send`, local prefs, `MEMORY.md`), and
//! mounts `waddle_ui::app::Waddle`.

#[cfg(target_os = "macos")]
use std::cell::Cell;
#[cfg(target_os = "macos")]
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::*;
use waddle_ui::AppAssets;
use waddle_ui::app::Waddle;
use waddle_ui::platform::HostHooks;

use crate::{blur, forge, http, notify, placement, server, store, transport};

actions!(waddle, [Quit, NewWindow]);

fn open_window(
    ws: String,
    hooks: HostHooks,
    blurred: bool,
    cx: &mut App,
) -> Task<Result<(AnyWindowHandle, Entity<Waddle>)>> {
    // Each window gets its own WebSocket so a reopened window receives a fresh server snapshot,
    // and closing a window drops its client and closes its socket.
    let client = transport::connect(ws);
    let options = WindowOptions {
        window_bounds: Some(placement::initial(cx)),
        titlebar: Some(TitlebarOptions {
            title: Some("Waddle".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(20.), px(16.))),
        }),
        window_decorations: Some(WindowDecorations::Client),
        app_id: Some("waddle".into()),
        ..Default::default()
    };
    gpui_kit::open_window(options, cx, move |window, cx| {
        if blurred {
            // The root view fills the window with the theme's background, under everything.
            window.defer(cx, |window, cx| base::Root::update(window, cx, |root, _, _| {
                root.style().background = Some(transparent_black().into());
            }));
        }
        let waddle = cx.new(|cx| Waddle::new(client, hooks, window, cx));
        // The opacity is known only now.
        window.set_background_appearance(waddle_ui::theme::window_background());
        waddle
    })
}

#[cfg(target_os = "macos")]
fn open_tracked(
    ws: String,
    hooks: HostHooks,
    blurred: bool,
    opening: &Rc<Cell<bool>>,
    cx: &mut App,
) {
    opening.set(true);
    let opening = opening.clone();
    let task = open_window(ws, hooks, blurred, cx);
    cx.spawn(async move |_| {
        let _ = task.await;
        opening.set(false);
    })
    .detach();
}

pub fn run(explicit_url: Option<&str>) {
    let base_url = match server::discover_or_start(explicit_url) {
        Ok(u) => u,
        Err(e) => {
            eprintln!("waddle: {e}");
            std::process::exit(1);
        }
    };
    let is_local = explicit_url.is_none() && std::env::var_os("WADDLE_URL").is_none();
    let ws = server::ws_url(&base_url);
    let base_for_memory = base_url.clone();

    let blurred = blur::available();
    if blurred { waddle_ui::theme::blurred() }

    let hooks = HostHooks {
        notify: Arc::new(|title, body, clicked| {
            notify::send(title, body, clicked);
        }),
        open_memory: Arc::new(move |bot, path| {
            if is_local && waddle_protocol::time::split_machine(path).0.is_none() {
                forge::open(&path.to_string_lossy());
            } else {
                forge::open(&format!("{base_for_memory}/api/bots/{bot}/memory"));
            }
        }),
        load_pref: Arc::new(|key| {
            let s = store::settings();
            match &s[key] {
                serde_json::Value::String(v) => Some(v.clone()),
                serde_json::Value::Bool(b) => Some(b.to_string()),
                serde_json::Value::Number(n) => Some(n.to_string()),
                _ => None,
            }
        }),
        save_pref: Arc::new(|key, value| {
            let val = match key {
                "sidebar" => serde_json::Value::Bool(value == "true"),
                "sidebar_width" => value
                    .parse::<f64>()
                    .map(|n| serde_json::json!(n.round() as i64))
                    .unwrap_or(serde_json::json!(310)),
                "ui_scale" | "opacity" => value
                    .parse::<f64>()
                    .map(|n| serde_json::json!((n * 100.).round() / 100.))
                    .unwrap_or(serde_json::json!(1.0)),
                _ => serde_json::Value::String(value.to_string()),
            };
            store::save_setting(key, val)
        }),
        save_window_bounds: Some(Arc::new(placement::save)),
        local_server: is_local,
        open_dir: is_local.then(crate::open_with::open_dir),
        own_frame: true,
        server_url: base_url.trim_end_matches('/').to_string(),
        ..Default::default()
    };

    let app = gpui_kit::application().with_assets(AppAssets::default());
    #[cfg(target_os = "macos")]
    let opening = Rc::new(Cell::new(false));
    #[cfg(target_os = "macos")]
    {
        let (ws, hooks, opening) = (ws.clone(), hooks.clone(), opening.clone());
        app.on_reopen(move |cx| {
            // AppKit also fires reopen when all windows are minimized; only open a new window
            // when none exist, otherwise AppKit unminimizes the existing one.
            if cx.windows().is_empty() && !opening.get() {
                open_tracked(ws.clone(), hooks.clone(), blurred, &opening, cx);
            }
            cx.activate(true);
        });
    }
    app.run(move |cx| {
        gpui_kit::init(cx);
        // macOS quits from the app menu or cmd-q, neither of which exists until the app defines it.
        #[cfg(target_os = "macos")]
        {
            let (ws_new, hooks_new) = (ws.clone(), hooks.clone());
            cx.on_action(|_: &Quit, cx| cx.quit());
            cx.on_action(move |_: &NewWindow, cx| {
                open_window(ws_new.clone(), hooks_new.clone(), blurred, cx).detach();
                cx.activate(true);
            });
            cx.bind_keys([
                KeyBinding::new("cmd-q", Quit, None),
                KeyBinding::new("cmd-n", NewWindow, None),
            ]);
            cx.set_menus(vec![
                Menu { name: "Waddle".into(), items: vec![MenuItem::action("Quit Waddle", Quit)], disabled: false },
                Menu { name: "File".into(), items: vec![MenuItem::action("New Window", NewWindow)], disabled: false },
            ]);
        }
        match http::Http::new() {
            Ok(client) => cx.set_http_client(Arc::new(client)),
            Err(e) => eprintln!("waddle: no HTTP client: {e}"),
        }
        #[cfg(target_os = "macos")]
        open_tracked(ws, hooks, blurred, &opening, cx);
        #[cfg(not(target_os = "macos"))]
        open_window(ws, hooks, blurred, cx).detach();
    });
}
