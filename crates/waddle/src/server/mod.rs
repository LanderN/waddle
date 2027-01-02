//! HTTP + WebSocket server (`waddle serve`) hosting the authoritative state, static WASM UI,
//! host fonts, bot memory viewer, and client discovery/auto-start for the desktop binary.

mod carry;
pub mod peers;
pub mod state;
pub mod term_images;
pub mod terminals;
pub mod transcripts;

use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use gpui_kit::AssetSource;
use waddle_protocol::model::Fonts;
use waddle_protocol::wire::ClientMsg;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tower_http::compression::CompressionLayer;
use tower_http::services::ServeDir;
use tower_http::set_header::SetResponseHeader;

use crate::push::{self, PushHub};
use crate::server::state::{ServerState, SharedState};
use crate::server::terminals::ClientSink;
use crate::{bots, control, hc, machine, store, sudo};

pub const DEFAULT_HOST: &str = "127.0.0.1";
pub const DEFAULT_PORT: u16 = 7420;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ServerInfo {
    url: String,
    pid: u32,
    version: String,
}

#[derive(Clone)]
struct AppState {
    hub: SharedState,
    fonts: Arc<FontCatalog>,
    push: PushHub,
    web_dir: Option<PathBuf>,
}

/// Largest file the browser can drop on a chat's composer, as large as a WebSocket message.
const UPLOAD_LIMIT: usize = 64 * 1024 * 1024;

#[derive(Deserialize)]
struct UploadQuery {
    name: String,
}

#[derive(Deserialize)]
struct UnsubscribeReq {
    endpoint: String,
}

#[derive(Deserialize)]
struct SudoReq {
    user: String,
    command: String,
    #[serde(default)]
    rhost: Option<String>,
    #[serde(default)]
    timeout_s: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct FontEntry {
    pub id: String,
    pub url: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct FontManifest {
    pub ui_family: String,
    pub mono_family: String,
    pub term_family: String,
    pub files: Vec<FontEntry>,
}

/// The host's font files the web client may fetch, by id. Ids come from the file's path, so a
/// cached file stays right when the settings name other fonts.
#[derive(Default)]
struct FontCatalog {
    paths: std::sync::RwLock<std::collections::HashMap<String, PathBuf>>,
}

impl FontCatalog {
    /// The files and resolved families for `fonts`, found again on every call so a font
    /// setting applies without a restart.
    fn manifest(&self, fonts: &Fonts) -> FontManifest {
        let (manifest, paths) = discover_fonts(fonts);
        self.paths.write().unwrap().extend(paths);
        manifest
    }

    fn path(&self, id: &str) -> Option<PathBuf> {
        self.paths.read().unwrap().get(id).cloned()
    }
}

/// Resolves regular/bold/italic font files for `fonts` from the host via `fc-match` so
/// `waddle-web` renders with the host's installed fonts, or clean system fallbacks (sans-serif,
/// monospace, the code font for the terminal) for a family the host lacks, without checking
/// binary font files into the repo.
fn discover_fonts(fonts: &Fonts) -> (FontManifest, Vec<(String, PathBuf)>) {
    let mut files = Vec::new();
    let mut paths: Vec<(String, PathBuf)> = Vec::new();

    let mut add = |pattern: &str, expect_prefix: Option<&str>| -> Option<String> {
        let out = Command::new("fc-match")
            .args(["-f", "%{file}\n%{family}\n", pattern])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() { return None }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut lines = text.lines();
        let file = PathBuf::from(lines.next()?.trim());
        let family = lines.next()?.split(',').next()?.trim().to_string();
        if let Some(prefix) = expect_prefix
            && !family.to_ascii_lowercase().starts_with(&prefix.to_ascii_lowercase())
        {
            return None;
        }
        if !file.is_file() { return None }
        // GPUI's cosmic-text / swash loader supports TTF and OTF directly.
        let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        if ext != "ttf" && ext != "otf" { return None }
        if !paths.iter().any(|(_, p)| *p == file) {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            file.hash(&mut h);
            let id = format!("f{:016x}.{ext}", h.finish());
            files.push(FontEntry { id: id.clone(), url: format!("/api/fonts/{id}") });
            paths.push((id, file));
        }
        Some(family)
    };

    let ui_family = add(&format!("{}:style=Regular", fonts.ui), Some(&fonts.ui))
        .or_else(|| add("sans-serif:style=Regular", None))
        .unwrap_or_else(|| fonts.ui.clone());
    for style in ["Medium", "SemiBold", "Bold"] {
        let _ = add(&format!("{ui_family}:style={style}"), Some(&ui_family));
    }

    let mono_family = add(&format!("{}:style=Regular", fonts.code), Some(&fonts.code))
        .or_else(|| add("monospace:style=Regular", None))
        .unwrap_or_else(|| fonts.code.clone());
    let _ = add(&format!("{mono_family}:style=Bold"), Some(&mono_family));

    let term_family = add(&format!("{}:style=Regular", fonts.terminal), Some(&fonts.terminal))
        .unwrap_or_else(|| mono_family.clone());
    for style in ["Bold", "Italic"] {
        let _ = add(&format!("{term_family}:style={style}"), Some(&term_family));
    }

    // Include a symbol fallback font for UI glyphs (`⇧`, `⋯`, `↻`) absent from Noto Sans.
    let _ = add(":charset=21e7", None);
    let _ = add(":charset=22ef", None);

    (FontManifest { ui_family, mono_family, term_family, files }, paths)
}

pub fn server_info_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        return PathBuf::from(dir).join("waddle-server.json");
    }
    let dir = store::state_dir().join("run");
    std::fs::create_dir_all(&dir).ok();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).ok();
    dir.join("waddle-server.json")
}

/// Resolves the static directory holding the built `waddle-web` bundle.
fn default_web_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("WADDLE_WEB_DIR") {
        let p = PathBuf::from(dir);
        if p.is_dir() { return Some(p) }
    }
    if let Ok(exe) = hc::own_exe() {
        for ancestor in exe.ancestors().skip(1).take(4) {
            let candidate = ancestor.join("web-dist");
            if candidate.is_dir() { return Some(candidate) }
        }
    }
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| store::home().join(".local/share"))
        .join("waddle/web");
    data.is_dir().then_some(data)
}

/// Runs `waddle serve [--bind <ip>] [--port <port>] [--web-dir <dir>]`.
pub fn run(args: &[String]) -> i32 {
    let mut host = std::env::var("WADDLE_BIND").unwrap_or_else(|_| DEFAULT_HOST.into());
    let mut port: u16 = std::env::var("WADDLE_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_PORT);
    let mut web_dir: Option<PathBuf> = None;

    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("usage: waddle serve [--bind <ip>] [--port <port>] [--web-dir <dir>]");
                return 0;
            }
            "--bind" => match it.next() {
                Some(v) => host = v.clone(),
                None => { eprintln!("waddle serve: missing --bind value"); return 2 }
            },
            "--port" => match it.next().and_then(|v| v.parse().ok()) {
                Some(v) => port = v,
                None => { eprintln!("waddle serve: invalid --port value"); return 2 }
            },
            "--web-dir" => match it.next() {
                Some(v) => web_dir = Some(PathBuf::from(v)),
                None => { eprintln!("waddle serve: missing --web-dir value"); return 2 }
            },
            other => {
                eprintln!("waddle serve: unknown option {other}");
                return 2;
            }
        }
    }

    let addr: SocketAddr = match format!("{host}:{port}").parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("waddle serve: invalid address {host}:{port}: {e}");
            return 2;
        }
    };

    let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("waddle serve: runtime: {e}");
            return 1;
        }
    };

    rt.block_on(async move {
        let listener = match tokio::net::TcpListener::bind(addr).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("waddle serve: cannot bind {addr}: {e}");
                return 1;
            }
        };
        let bound = listener.local_addr().unwrap_or(addr);
        let connect_host = if bound.ip().is_unspecified() { "127.0.0.1".to_string() } else { bound.ip().to_string() };
        let url = format!("http://{connect_host}:{}", bound.port());

        let info_path = server_info_path();
        let info = ServerInfo {
            url: url.clone(),
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").to_string(),
        };
        if let Ok(json) = serde_json::to_string_pretty(&info) {
            let _ = std::fs::write(&info_path, json);
            let _ = std::fs::set_permissions(&info_path, std::fs::Permissions::from_mode(0o600));
        }

        let push = PushHub::load();
        let hub = ServerState::new(tokio::runtime::Handle::current(), push.clone());
        let fonts = Arc::new(FontCatalog::default());
        let resolved_web_dir = web_dir.or_else(default_web_dir);
        let app_state = AppState { hub, fonts, push, web_dir: resolved_web_dir.clone() };

        let mut router = Router::new()
            .route("/health", get(health))
            .route("/ws", get(ws_upgrade))
            .route("/api/fonts", get(font_manifest))
            .route("/api/fonts/{id}", get(font_file))
            .route("/api/bots/{name}/memory", get(bot_memory))
            .route("/api/sessions/{id}/upload", post(upload).layer(DefaultBodyLimit::max(UPLOAD_LIMIT)))
            .route("/api/image", get(image_file))
            .route("/api/push/key", get(push_key))
            .route("/api/push/subscribe", post(push_subscribe))
            .route("/api/push/unsubscribe", post(push_unsubscribe))
            .route("/api/sudo/request", post(sudo_request))
            .route("/sw.js", get(service_worker))
            .route("/assets/{*path}", get(asset_file))
            .route("/favicon.ico", get(|| async { StatusCode::NO_CONTENT }))
            .with_state(app_state);

        if let Some(dir) = resolved_web_dir {
            eprintln!("waddle serve: listening on {url} (web UI from {})", dir.display());
            // Revalidate the bundle on every load: a cached one from before a deploy cannot read
            // the new server's messages.
            router = router.fallback_service(SetResponseHeader::overriding(
                ServeDir::new(dir),
                header::CACHE_CONTROL,
                HeaderValue::from_static("no-cache"),
            ));
        } else {
            eprintln!("waddle serve: listening on {url} (no web-dist directory found)");
        }
        let router = router.layer(CompressionLayer::new());

        let shutdown = async {
            let _ = tokio::signal::ctrl_c().await;
        };

        let result = axum::serve(listener, router).with_graceful_shutdown(shutdown).await;
        let _ = std::fs::remove_file(&info_path);
        match result {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("waddle serve: {e}");
                1
            }
        }
    })
}

async fn health() -> impl IntoResponse {
    Json(serde_json::json!({ "version": env!("CARGO_PKG_VERSION") }))
}

async fn font_manifest(State(st): State<AppState>) -> impl IntoResponse {
    let fonts = st.hub.lock().await.fonts();
    let catalog = st.fonts.clone();
    Json(tokio::task::spawn_blocking(move || catalog.manifest(&fonts)).await.ok())
}

async fn font_file(State(st): State<AppState>, AxumPath(id): AxumPath<String>) -> Response {
    let Some(path) = st.fonts.path(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(bytes) = tokio::fs::read(&path).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mime = if path.extension().and_then(|e| e.to_str()) == Some("otf") {
        "font/otf"
    } else {
        "font/ttf"
    };
    let mut res = bytes.into_response();
    res.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=86400"));
    res
}

async fn asset_file(AxumPath(path): AxumPath<String>) -> Response {
    if !path.starts_with("icons/") || !path.ends_with(".svg") || path.contains("..") {
        return StatusCode::NOT_FOUND.into_response();
    }
    match waddle_ui::AppAssets::default().load(&path) {
        Ok(Some(bytes)) => {
            let mut res = bytes.into_owned().into_response();
            res.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("image/svg+xml"));
            res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=86400"));
            res
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Deserialize)]
struct ImageQuery {
    path: PathBuf,
}

#[derive(Deserialize, Default)]
struct WsQuery {
    #[serde(default)]
    peer: bool,
}

/// Any image file this user can read, for markdown images in the web UI; never another file.
/// Paths prefixed with `<peer>:` proxy to that peer's `/api/image`.
async fn image_file(State(st): State<AppState>, Query(q): Query<ImageQuery>) -> Response {
    if let (Some(peer), remote_path) = machine::split(&q.path) {
        let Some(base) = st.hub.lock().await.peer_url(peer) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let url = peers::peer_image_url(&base, remote_path);
        return peers::proxy_http(Method::GET, &url, Bytes::new()).await;
    }
    tokio::task::spawn_blocking(move || image_response(&q.path))
        .await
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn image_response(path: &Path) -> Response {
    if !path.is_absolute() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    match control::load_image(path) {
        Ok(bytes) => {
            let mime = waddle_protocol::chat::sniff_image_mime(&bytes, "application/octet-stream").to_string();
            ([(header::CONTENT_TYPE, mime)], bytes).into_response()
        }
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn bot_memory(State(st): State<AppState>, AxumPath(name): AxumPath<String>) -> Response {
    if !bots::valid_name(&name) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let (folder, peer_base) = {
        let hub = st.hub.lock().await;
        let folder = hub.bot_folder(&name);
        let peer_base = folder
            .as_deref()
            .and_then(|f| machine::split(f).0)
            .and_then(|m| hub.peer_url(m));
        (folder, peer_base)
    };
    if let Some(base) = peer_base {
        let url = format!("{}/api/bots/{}/memory", base.trim_end_matches('/'), peers::encode_query_value(&name));
        return peers::proxy_http(Method::GET, &url, Bytes::new()).await;
    }
    let Some(folder) = folder else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match tokio::fs::read_to_string(folder.join("MEMORY.md")).await {
        Ok(text) => ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Saves a file dropped on a chat's composer in the browser (see `ServerState::uploads_dir`) and
/// replies `{"path"}`, the path on the chat's machine.
async fn upload(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<UploadQuery>,
    body: Bytes,
) -> Response {
    let peer_base = st.hub.lock().await.peer_url_for_session(&id);
    if let Some(base) = peer_base {
        let url = format!(
            "{}/api/sessions/{}/upload?name={}",
            base.trim_end_matches('/'),
            peers::encode_query_value(&id),
            peers::encode_query_value(&q.name),
        );
        return peers::proxy_http(Method::POST, &url, body).await;
    }
    let dir = match st.hub.lock().await.uploads_dir(&id) {
        Ok(dir) => dir,
        Err(msg) => return (StatusCode::NOT_FOUND, msg).into_response(),
    };
    let path = upload_path(&dir, &crate::bridge::new_uuid()[..8], &q.name);
    let written = path.clone();
    let res = tokio::task::spawn_blocking(move || {
        if let Some(parent) = written.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        std::fs::write(&written, &body).map_err(|e| format!("{}: {e}", written.display()))
    })
    .await;
    match res {
        Ok(Ok(())) => Json(serde_json::json!({ "path": path })).into_response(),
        Ok(Err(msg)) => (StatusCode::INTERNAL_SERVER_ERROR, msg).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// `<dir>/<unique>/<name>`: a folder per upload keeps the browser's file name, which claude reads,
/// without overwriting an earlier file of the same name. Only the name's last component is kept.
fn upload_path(dir: &Path, unique: &str, name: &str) -> PathBuf {
    let name = Path::new(name).file_name().and_then(|n| n.to_str()).filter(|n| !n.is_empty()).unwrap_or("file");
    dir.join(unique).join(name)
}

async fn push_key(State(st): State<AppState>) -> Response {
    let mut res = Json(serde_json::json!({ "public_key": st.push.public_key() })).into_response();
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

async fn push_subscribe(State(st): State<AppState>, Json(sub): Json<push::Subscription>) -> Response {
    match st.push.subscribe(sub) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(msg) => (StatusCode::BAD_REQUEST, msg).into_response(),
    }
}

async fn push_unsubscribe(State(st): State<AppState>, Json(req): Json<UnsubscribeReq>) -> Response {
    st.push.unsubscribe(&req.endpoint);
    StatusCode::NO_CONTENT.into_response()
}

async fn service_worker(State(st): State<AppState>) -> Response {
    let Some(dir) = &st.web_dir else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match tokio::fs::read(dir.join("sw.js")).await {
        Ok(bytes) => {
            let mut res = bytes.into_response();
            res.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/javascript; charset=utf-8"),
            );
            res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            res
        }
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn sudo_request(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SudoReq>,
) -> Response {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .unwrap_or("");
    let Some(host) = sudo::verify_token(bearer) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "error": "unauthorized" }))).into_response();
    };
    let user = req.user.trim();
    let command = req.command.trim();
    if user.is_empty() || user.len() > 128 || command.is_empty() || command.len() > 8192 {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "invalid request" }))).into_response();
    }
    let rhost = req.rhost.map(|s| s.trim().to_string()).filter(|s| !s.is_empty() && s.len() <= 128);
    let timeout_s = req.timeout_s.unwrap_or(60).clamp(5, 120);

    let (id, rx) = match st.hub.lock().await.begin_sudo(host, user.to_string(), rhost, command.to_string(), timeout_s) {
        Ok(pair) => pair,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e }))).into_response(),
    };

    // If the PAM helper disconnects (SIGTERM/SIGHUP/timeout), Axum drops this future and the guard
    // immediately removes the prompt from every connected client.
    struct CancelGuard {
        hub: SharedState,
        id: String,
        armed: bool,
    }
    impl Drop for CancelGuard {
        fn drop(&mut self) {
            if self.armed {
                let (hub, id) = (self.hub.clone(), self.id.clone());
                tokio::spawn(async move {
                    hub.lock().await.cancel_sudo(&id);
                });
            }
        }
    }
    let mut guard = CancelGuard { hub: st.hub.clone(), id: id.clone(), armed: true };

    match tokio::time::timeout(Duration::from_secs(timeout_s), rx).await {
        Ok(Ok(true)) => {
            guard.armed = false;
            (StatusCode::OK, Json(serde_json::json!({ "decision": "allow" }))).into_response()
        }
        Ok(Ok(false)) | Ok(Err(_)) => {
            guard.armed = false;
            (StatusCode::OK, Json(serde_json::json!({ "decision": "deny" }))).into_response()
        }
        Err(_) => {
            guard.armed = false;
            st.hub.lock().await.cancel_sudo(&id);
            (StatusCode::REQUEST_TIMEOUT, Json(serde_json::json!({ "decision": "timeout" }))).into_response()
        }
    }
}

async fn ws_upgrade(
    ws: WebSocketUpgrade,
    Query(q): Query<WsQuery>,
    State(st): State<AppState>,
) -> impl IntoResponse {
    ws.max_message_size(64 * 1024 * 1024)
        .on_upgrade(move |socket| handle_ws(socket, st.hub, q.peer))
}

async fn handle_ws(socket: WebSocket, hub: SharedState, peer: bool) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let client_id = {
        let mut st = hub.lock().await;
        st.connect(ClientSink::new(tx), peer)
    };

    let writer = tokio::spawn(async move {
        let mut ping = tokio::time::interval(Duration::from_secs(15));
        ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ping.tick().await;
        loop {
            tokio::select! {
                msg = rx.recv() => match msg {
                    Some(msg) => {
                        let Ok(text) = serde_json::to_string(&msg) else { continue };
                        if ws_tx.send(Message::Text(text.into())).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                },
                _ = ping.tick() => {
                    if ws_tx.send(Message::Ping(Vec::new().into())).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    while let Some(Ok(frame)) = ws_rx.next().await {
        match frame {
            Message::Text(text) => {
                if let Ok(msg) = serde_json::from_str::<ClientMsg>(&text) {
                    let mut st = hub.lock().await;
                    st.handle_client(&hub, client_id, msg);
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    writer.abort();
    let mut st = hub.lock().await;
    st.disconnect(client_id);
}

/// Returns the HTTP base URL of a reachable `waddle serve`, starting a local daemon if none is
/// running and no explicit URL was given.
pub fn discover_or_start(explicit_url: Option<&str>) -> Result<String, String> {
    if let Some(url) = explicit_url {
        return Ok(url.trim_end_matches('/').to_string());
    }
    if let Ok(url) = std::env::var("WADDLE_URL")
        && !url.trim().is_empty()
    {
        return Ok(url.trim().trim_end_matches('/').to_string());
    }

    let info_path = server_info_path();
    if let Ok(text) = std::fs::read_to_string(&info_path)
        && let Ok(info) = serde_json::from_str::<ServerInfo>(&text)
        && is_reachable(&info.url)
    {
        return Ok(info.url);
    }

    let default_url = format!("http://{DEFAULT_HOST}:{DEFAULT_PORT}");
    if is_reachable(&default_url) {
        return Ok(default_url);
    }

    // Spawn `waddle serve` detached so it survives closing the desktop window.
    let exe = hc::own_exe().map_err(|e| format!("waddle exe: {e}"))?;
    spawn_detached(&exe)?;

    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(100));
        if let Ok(text) = std::fs::read_to_string(&info_path)
            && let Ok(info) = serde_json::from_str::<ServerInfo>(&text)
            && is_reachable(&info.url)
        {
            return Ok(info.url);
        }
        if is_reachable(&default_url) {
            return Ok(default_url);
        }
    }
    Err(format!("waddle serve did not become ready at {default_url}"))
}

fn spawn_detached(exe: &Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let mut cmd = Command::new(exe);
    cmd.arg("serve")
        .env_remove("HC_TERMINAL_ID")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: `setsid` is async-signal-safe and detaches the server into its own session.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn().map_err(|e| format!("cannot start waddle serve: {e}"))?;
    Ok(())
}

fn is_reachable(url: &str) -> bool {
    let host_port = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .or_else(|| url.strip_prefix("ws://"))
        .or_else(|| url.strip_prefix("wss://"))
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or("");
    let Ok(addr) = host_port.parse::<SocketAddr>() else { return false };
    TcpStream::connect_timeout(&addr, Duration::from_millis(150)).is_ok()
}

/// Converts an HTTP base URL (`http://127.0.0.1:7420`) to its WebSocket URL (`ws://127.0.0.1:7420/ws`).
pub fn ws_url(base: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.starts_with("ws://") || base.starts_with("wss://") {
        if base.ends_with("/ws") { base.to_string() } else { format!("{base}/ws") }
    } else if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}/ws")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}/ws")
    } else {
        format!("ws://{base}/ws")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_http_and_https_urls_to_ws() {
        assert_eq!(ws_url("http://127.0.0.1:7420"), "ws://127.0.0.1:7420/ws");
        assert_eq!(ws_url("http://127.0.0.1:7420/"), "ws://127.0.0.1:7420/ws");
        assert_eq!(ws_url("https://eevee.tailnet.ts.net"), "wss://eevee.tailnet.ts.net/ws");
        assert_eq!(ws_url("ws://127.0.0.1:7420/ws"), "ws://127.0.0.1:7420/ws");
    }

    #[test]
    fn upload_keeps_only_the_file_name() {
        let dir = Path::new("/state/uploads/s1");
        assert_eq!(upload_path(dir, "ab12cd34", "my notes.txt"), Path::new("/state/uploads/s1/ab12cd34/my notes.txt"));
        assert_eq!(upload_path(dir, "u", "../../etc/passwd"), Path::new("/state/uploads/s1/u/passwd"));
        assert_eq!(upload_path(dir, "u", ".."), Path::new("/state/uploads/s1/u/file"));
        assert_eq!(upload_path(dir, "u", ""), Path::new("/state/uploads/s1/u/file"));
    }

    #[test]
    fn image_endpoint_serves_only_images() {
        let dir = std::env::temp_dir().join(format!("waddle-image-endpoint-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // The content decides, not the name.
        let (png, text) = (dir.join("image.txt"), dir.join("text.png"));
        std::fs::write(&png, b"\x89PNG\r\n\x1a\nrest").unwrap();
        std::fs::write(&text, b"not an image").unwrap();
        let res = image_response(&png);
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()[header::CONTENT_TYPE], "image/png");
        assert_eq!(image_response(&text).status(), StatusCode::NOT_FOUND);
        assert_eq!(image_response(Path::new("a.png")).status(), StatusCode::BAD_REQUEST);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn font_catalog_discovers_system_fonts() {
        let cat = FontCatalog::default();
        let manifest = cat.manifest(&Fonts::default());
        assert!(!manifest.ui_family.is_empty());
        assert!(!manifest.mono_family.is_empty());
        assert!(
            manifest.term_family == manifest.mono_family
                || manifest.term_family.to_ascii_lowercase().starts_with("monaspice"),
            "unexpected term_family: {}",
            manifest.term_family
        );
        assert!(!manifest.files.is_empty());
        assert!(manifest.files.iter().all(|f| cat.path(&f.id).is_some()));
        // A family the host lacks falls back instead of naming a font nobody can load.
        let missing = cat.manifest(&Fonts { ui: "No Such Font Family".into(), ..Fonts::default() });
        assert_ne!(missing.ui_family, "No Such Font Family");
    }
}
