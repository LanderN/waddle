//! Peer `waddle serve` federation over `/ws?peer=1` and HTTP proxying.
//!
//! Each configured peer (`settings.json` `"peers": { "<name>": "http://host:7420" }`) runs a
//! reconnecting WebSocket task against `<url>/ws?peer=1`. The peer exports only its own local
//! state; this module prefixes incoming paths (`<peer>:<path>`) and terminal addresses
//! (`<peer>/<addr>`) so they integrate with Waddle's existing multi-machine keys.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::body::Bytes;
use axum::http::{HeaderValue, Method, Request, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full, Limited};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use waddle_protocol::agent::Agent;
use waddle_protocol::model::{
    Automation, BotInfo, MachineStatus, ProjectInfo, RepoStatus, Session, SessionView, Split,
    SudoRequest, TaskInfo, TerminalInfo,
};
use waddle_protocol::wire::{ClientMsg, ServerMsg, Snapshot};

use crate::machine;
use crate::server::terminals::ClientId;

/// Largest proxied HTTP response body (matches `UPLOAD_LIMIT`).
const MAX_PROXY_BODY: usize = 64 * 1024 * 1024;

/// Events delivered from peer WebSocket tasks into `ServerState`.
pub enum PeerEvent {
    Disconnected(String, String),
    Msg(String, Box<ServerMsg>),
}

/// Cached local state mirrored from one peer `waddle serve`, already prefixed with `<peer>:` and
/// `<peer>/`.
#[derive(Default)]
pub struct PeerData {
    pub url: String,
    pub connected: bool,
    pub error: Option<String>,
    pub home: Option<PathBuf>,
    pub bots_dir: Option<PathBuf>,
    pub agents: Vec<Agent>,
    pub projects: Vec<ProjectInfo>,
    pub claude_models: Vec<(String, String)>,
    pub sessions: Vec<SessionView>,
    pub terminals: Vec<TerminalInfo>,
    pub tasks: Vec<TaskInfo>,
    pub links: Vec<(PathBuf, PathBuf)>,
    pub bots: Vec<BotInfo>,
    pub reviews: HashMap<PathBuf, Vec<RepoStatus>>,
    pub sudo_requests: Vec<SudoRequest>,
    pub automations: Vec<Automation>,
}

impl PeerData {
    fn clear_live(&mut self) {
        self.connected = false;
        self.sessions.clear();
        self.terminals.clear();
        self.tasks.clear();
        self.links.clear();
        self.bots.clear();
        self.reviews.clear();
        self.sudo_requests.clear();
        self.automations.clear();
    }

    pub fn apply_snapshot(&mut self, peer: &str, snap: Snapshot) {
        self.connected = true;
        self.error = None;
        self.home = Some(snap.home);
        self.bots_dir = Some(machine::place(peer, &snap.bots_dir));
        self.agents = snap.available_agents;
        self.projects = snap.projects;
        self.claude_models = snap.claude_models;
        self.sessions = snap.sessions.into_iter().map(|s| prefix_session(peer, s)).collect();
        self.terminals = snap.terminals.into_iter().map(|t| prefix_terminal(peer, t)).collect();
        self.tasks = snap.tasks.into_iter().map(|t| prefix_task(peer, t)).collect();
        self.links = snap
            .links
            .into_iter()
            .map(|(a, b)| (machine::place(peer, &a), machine::place(peer, &b)))
            .collect();
        self.bots = snap.bots.into_iter().map(|b| prefix_bot(peer, b)).collect();
        self.reviews = snap
            .reviews
            .into_iter()
            .map(|(task, repos)| (machine::place(peer, &task), repos))
            .collect();
        self.sudo_requests = snap.sudo_requests;
        self.automations = snap.automations;
    }

    pub fn machine_status(&self, name: &str) -> MachineStatus {
        MachineStatus {
            name: name.to_string(),
            error: if self.connected { None } else { Some(self.error.clone().unwrap_or_else(|| "connecting…".into())) },
            agents: self.agents.clone(),
            home: self.home.clone(),
            bots_dir: self.bots_dir.clone(),
            projects: self.projects.clone(),
            claude_models: self.claude_models.clone(),
        }
    }
}

struct PeerEntry {
    data: PeerData,
    tx: mpsc::UnboundedSender<ClientMsg>,
    cancel: watch::Sender<bool>,
}

/// Manages outbound `/ws?peer=1` connections to every peer configured in `settings.json`.
pub struct PeerHub {
    peers: BTreeMap<String, PeerEntry>,
    ev_tx: mpsc::UnboundedSender<PeerEvent>,
    rt: tokio::runtime::Handle,
}

impl PeerHub {
    pub fn new(ev_tx: mpsc::UnboundedSender<PeerEvent>, rt: tokio::runtime::Handle) -> Self {
        Self { peers: BTreeMap::new(), ev_tx, rt }
    }

    /// Reconciles active peer connections against `desired` (`name -> base_url`). Returns whether
    /// any peer was added, removed, or changed URL.
    pub fn sync(&mut self, desired: &BTreeMap<String, String>) -> bool {
        let mut changed = false;
        let removed: Vec<String> = self
            .peers
            .iter()
            .filter(|(name, entry)| desired.get(*name).map(String::as_str) != Some(entry.data.url.as_str()))
            .map(|(name, _)| name.clone())
            .collect();
        for name in removed {
            if let Some(entry) = self.peers.remove(&name) {
                let _ = entry.cancel.send(true);
            }
            changed = true;
        }
        for (name, url) in desired {
            if self.peers.contains_key(name) {
                continue;
            }
            let (tx, out_rx) = mpsc::unbounded_channel();
            let (cancel, cancel_rx) = watch::channel(false);
            spawn_peer_task(name.clone(), url.clone(), out_rx, self.ev_tx.clone(), cancel_rx, &self.rt);
            let data = PeerData { url: url.clone(), ..Default::default() };
            self.peers.insert(name.clone(), PeerEntry { data, tx, cancel });
            changed = true;
        }
        changed
    }

    pub fn entry_mut(&mut self, peer: &str) -> Option<&mut PeerData> {
        self.peers.get_mut(peer).map(|e| &mut e.data)
    }

    pub fn mark_disconnected(&mut self, peer: &str, err: String) -> bool {
        let Some(entry) = self.peers.get_mut(peer) else { return false };
        let had_data = entry.data.connected || !entry.data.sessions.is_empty() || !entry.data.tasks.is_empty();
        entry.data.clear_live();
        entry.data.error = Some(err);
        had_data
    }

    pub fn send(&self, peer: &str, msg: ClientMsg) -> Result<(), String> {
        let entry = self.peers.get(peer).ok_or_else(|| format!("unknown machine {peer}"))?;
        if !entry.data.connected {
            return Err(format!("{peer}: not connected"));
        }
        entry.tx.send(msg).map_err(|_| format!("{peer}: connection closed"))
    }

    pub fn send_wrapped(&self, peer: &str, stream: ClientId, msg: ClientMsg) -> Result<(), String> {
        self.send(peer, ClientMsg::PeerWrap { stream, msg: Box::new(msg) })
    }

    pub fn disconnect_client(&self, client: ClientId) {
        for entry in self.peers.values() {
            if entry.data.connected {
                let _ = entry.tx.send(ClientMsg::PeerClientDisconnected { stream: client });
            }
        }
    }

    pub fn url_of(&self, peer: &str) -> Option<&str> {
        self.peers.get(peer).map(|e| e.data.url.as_str())
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &PeerData)> {
        self.peers.iter().map(|(k, v)| (k.as_str(), &v.data))
    }

    pub fn owner_of_session(&self, id: &str) -> Option<&str> {
        self.peers.iter().find_map(|(name, e)| {
            e.data.sessions.iter().any(|s| s.session.id == id).then_some(name.as_str())
        })
    }

    pub fn owner_of_bot(&self, name: &str) -> Option<&str> {
        self.peers.iter().find_map(|(peer, e)| {
            e.data.bots.iter().any(|b| b.name == name).then_some(peer.as_str())
        })
    }

    pub fn owner_of_sudo(&self, id: &str) -> Option<&str> {
        self.peers.iter().find_map(|(peer, e)| {
            e.data.sudo_requests.iter().any(|r| r.id == id).then_some(peer.as_str())
        })
    }

    pub fn remove_sudo(&mut self, peer: &str, id: &str) -> bool {
        let Some(entry) = self.peers.get_mut(peer) else { return false };
        let before = entry.data.sudo_requests.len();
        entry.data.sudo_requests.retain(|r| r.id != id);
        entry.data.sudo_requests.len() != before
    }

    pub fn prune_expired_sudo(&mut self, now_ms: u64) -> bool {
        let mut changed = false;
        for entry in self.peers.values_mut() {
            let before = entry.data.sudo_requests.len();
            entry.data.sudo_requests.retain(|r| r.expires_ms > now_ms);
            changed |= entry.data.sudo_requests.len() != before;
        }
        changed
    }

    pub fn session(&self, id: &str) -> Option<&Session> {
        self.peers
            .values()
            .find_map(|e| e.data.sessions.iter().find(|s| s.session.id == id).map(|v| &v.session))
    }

    pub fn bot_folder(&self, name: &str) -> Option<PathBuf> {
        self.peers.values().find_map(|e| {
            e.data.bots.iter().any(|b| b.name == name).then(|| {
                e.data.bots_dir.as_ref().map(|d| d.join(name))
            }).flatten()
        })
    }

    pub fn machine_statuses(&self) -> Vec<MachineStatus> {
        self.peers.iter().map(|(name, e)| e.data.machine_status(name)).collect()
    }

    pub fn default_agent_on(&self, peer: &str, fallback: Agent) -> Agent {
        let Some(agents) = self.peers.get(peer).map(|e| &e.data.agents) else { return fallback };
        if agents.is_empty() || agents.contains(&fallback) { fallback } else { agents[0] }
    }
}

fn spawn_peer_task(
    name: String,
    url: String,
    mut out_rx: mpsc::UnboundedReceiver<ClientMsg>,
    ev_tx: mpsc::UnboundedSender<PeerEvent>,
    mut cancel_rx: watch::Receiver<bool>,
    rt: &tokio::runtime::Handle,
) {
    let ws = peer_ws_url(&url);
    rt.spawn(async move {
        let mut backoff = Duration::from_secs(1);
        loop {
            if *cancel_rx.borrow() {
                return;
            }
            let config = WebSocketConfig::default().max_message_size(None).max_frame_size(None);
            let connect = tokio_tungstenite::connect_async_with_config(&ws, Some(config), false);
            let res = tokio::select! {
                _ = cancel_rx.changed() => return,
                r = tokio::time::timeout(Duration::from_secs(10), connect) => r,
            };
            match res {
                Ok(Ok((stream, _))) => {
                    backoff = Duration::from_secs(1);
                    let (mut ws_tx, mut ws_rx) = stream.split();
                    let mut ping = tokio::time::interval(Duration::from_secs(25));
                    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    ping.tick().await;
                    let why = loop {
                        tokio::select! {
                            _ = cancel_rx.changed() => {
                                let _ = ws_tx.send(Message::Close(None)).await;
                                return;
                            }
                            msg = out_rx.recv() => match msg {
                                Some(msg) => {
                                    if let Ok(text) = serde_json::to_string(&msg)
                                        && let Err(e) = ws_tx.send(Message::Text(text.into())).await
                                    {
                                        break e.to_string();
                                    }
                                }
                                None => return,
                            },
                            _ = ping.tick() => {
                                if let Ok(text) = serde_json::to_string(&ClientMsg::Ping)
                                    && let Err(e) = ws_tx.send(Message::Text(text.into())).await
                                {
                                    break e.to_string();
                                }
                            }
                            frame = ws_rx.next() => match frame {
                                Some(Ok(Message::Text(text))) => {
                                    if let Ok(msg) = serde_json::from_str::<ServerMsg>(text.as_str())
                                        && !matches!(msg, ServerMsg::Pong)
                                    {
                                        let _ = ev_tx.send(PeerEvent::Msg(name.clone(), Box::new(msg)));
                                    }
                                }
                                Some(Ok(Message::Ping(p))) => {
                                    let _ = ws_tx.send(Message::Pong(p)).await;
                                }
                                Some(Ok(Message::Close(_))) | None => break "disconnected".into(),
                                Some(Err(e)) => break e.to_string(),
                                _ => {}
                            }
                        }
                    };
                    let _ = ev_tx.send(PeerEvent::Disconnected(name.clone(), why));
                }
                Ok(Err(e)) => {
                    let _ = ev_tx.send(PeerEvent::Disconnected(name.clone(), e.to_string()));
                }
                Err(_) => {
                    let _ = ev_tx.send(PeerEvent::Disconnected(name.clone(), "connection timed out".into()));
                }
            }
            // Drain any stale outbound messages queued while disconnected.
            while out_rx.try_recv().is_ok() {}
            tokio::select! {
                _ = cancel_rx.changed() => return,
                _ = tokio::time::sleep(backoff) => {}
            }
            backoff = (backoff * 2).min(Duration::from_secs(5));
        }
    });
}

/// Validates and normalizes `peers` (`name -> url`): drops invalid names (`/` or `:`), trims
/// trailing slashes, and prepends `http://` when no scheme is given.
pub fn normalize_peers(raw: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    raw.iter()
        .filter_map(|(name, url)| {
            let name = name.trim();
            let url = url.trim().trim_end_matches('/');
            if name.is_empty() || name.contains('/') || name.contains(':') || url.is_empty() {
                return None;
            }
            let url = if url.starts_with("http://") || url.starts_with("https://") {
                url.to_string()
            } else {
                format!("http://{url}")
            };
            Some((name.to_string(), url))
        })
        .collect()
}

/// Converts a peer's HTTP base URL to its `/ws?peer=1` WebSocket URL.
pub fn peer_ws_url(base: &str) -> String {
    format!("{}?peer=1", super::ws_url(base))
}

pub fn prefix_session(peer: &str, mut view: SessionView) -> SessionView {
    view.session.cwd = machine::place(peer, &view.session.cwd);
    view.session.task = view.session.task.map(|t| machine::place(peer, &t));
    view.session.seen = view.session.seen.map(|(addr, turn)| (prefix_addr(peer, &addr), turn));
    view
}

pub fn prefix_terminal(peer: &str, mut t: TerminalInfo) -> TerminalInfo {
    t.address = prefix_addr(peer, &t.address);
    t.cwd = machine::place(peer, &t.cwd);
    t
}

pub fn prefix_task(peer: &str, mut t: TaskInfo) -> TaskInfo {
    t.path = machine::place(peer, &t.path);
    t
}

pub fn prefix_bot(peer: &str, mut b: BotInfo) -> BotInfo {
    b.machine = Some(peer.to_string());
    b
}

pub fn prefix_split(peer: &str, mut s: Split) -> Split {
    s.address = prefix_addr(peer, &s.address);
    s.replaces = s.replaces.map(|old| prefix_addr(peer, &old));
    s
}

/// Re-prefixes peer-local addresses/paths inside direct `PeerReply` messages before delivering
/// them to a local client.
pub fn prefix_reply(peer: &str, msg: ServerMsg) -> ServerMsg {
    match msg {
        ServerMsg::TermFrame(mut frame) => {
            frame.address = prefix_addr(peer, &frame.address);
            ServerMsg::TermFrame(frame)
        }
        ServerMsg::TermImage { address, id, png } => {
            ServerMsg::TermImage { address: prefix_addr(peer, &address), id, png }
        }
        ServerMsg::TermClipboard { address, text } => {
            ServerMsg::TermClipboard { address: prefix_addr(peer, &address), text }
        }
        ServerMsg::TaskLeftovers { task, leftovers } => {
            ServerMsg::TaskLeftovers { task: machine::place(peer, &task), leftovers }
        }
        other => other,
    }
}

pub fn prefix_addr(peer: &str, addr: &str) -> String {
    if addr.contains('/') { addr.to_string() } else { format!("{peer}/{addr}") }
}

/// Percent-encodes a query parameter value (RFC 3986 unreserved characters pass through).
pub fn encode_query_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Proxies an HTTP GET or POST request to a peer `waddle serve` and converts the result into an
/// Axum `Response`.
pub async fn proxy_http(method: Method, url: &str, body: Bytes) -> Response {
    let Ok(uri) = url.parse::<Uri>() else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    let Ok(https) = hyper_rustls::HttpsConnectorBuilder::new()
        .with_provider_and_webpki_roots(rustls::crypto::aws_lc_rs::default_provider())
    else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    let https = https.https_or_http().enable_http1().enable_http2().build();
    let client: Client<HttpsConnector<HttpConnector>, Full<Bytes>> =
        Client::builder(TokioExecutor::new()).build(https);
    let Ok(req) = Request::builder().method(method).uri(uri).body(Full::new(body)) else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    let Ok(Ok(res)) = tokio::time::timeout(Duration::from_secs(30), client.request(req)).await else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    let status = res.status();
    let content_type = res.headers().get(header::CONTENT_TYPE).cloned();
    let Ok(collected) = Limited::new(res.into_body(), MAX_PROXY_BODY).collect().await else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    let mut out = (status, collected.to_bytes()).into_response();
    if let Some(ct) = content_type.and_then(|v| HeaderValue::from_bytes(v.as_bytes()).ok()) {
        out.headers_mut().insert(header::CONTENT_TYPE, ct);
    }
    out
}

/// Encodes a peer's `/api/image` URL for a path on that peer.
pub fn peer_image_url(base: &str, path: &Path) -> String {
    format!("{}/api/image?path={}", base.trim_end_matches('/'), encode_query_value(&path.to_string_lossy()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_peers_and_builds_ws_urls() {
        let raw = BTreeMap::from([
            ("eevee".into(), "100.98.128.86:7420/".into()),
            ("mac".into(), "https://mac.ts.net/".into()),
            ("bad/name".into(), "http://x:7420".into()),
            ("bad:name".into(), "http://x:7420".into()),
            ("empty".into(), "   ".into()),
        ]);
        let norm = normalize_peers(&raw);
        assert_eq!(
            norm,
            BTreeMap::from([
                ("eevee".into(), "http://100.98.128.86:7420".into()),
                ("mac".into(), "https://mac.ts.net".into()),
            ])
        );
        assert_eq!(peer_ws_url(&norm["eevee"]), "ws://100.98.128.86:7420/ws?peer=1");
        assert_eq!(peer_ws_url(&norm["mac"]), "wss://mac.ts.net/ws?peer=1");
    }

    #[test]
    fn prefixes_peer_items_and_direct_replies() {
        let s = prefix_session(
            "eevee",
            SessionView {
                session: Session {
                    id: "s1".into(),
                    cwd: PathBuf::from("/t/a"),
                    task: Some(PathBuf::from("/t/a")),
                    seen: Some(("t4".into(), 2)),
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        assert_eq!(s.session.cwd, PathBuf::from("eevee:/t/a"));
        assert_eq!(s.session.task.as_deref(), Some(Path::new("eevee:/t/a")));
        assert_eq!(s.session.seen, Some(("eevee/t4".into(), 2)));

        let split = prefix_split(
            "eevee",
            Split { address: "t9".into(), session: Some("s1".into()), down: false, replaces: Some("t8".into()) },
        );
        assert_eq!(split.address, "eevee/t9");
        assert_eq!(split.replaces.as_deref(), Some("eevee/t8"));

        let reply = prefix_reply(
            "eevee",
            ServerMsg::TaskLeftovers { task: PathBuf::from("/t/a"), leftovers: vec!["x".into()] },
        );
        assert!(matches!(reply, ServerMsg::TaskLeftovers { task, .. } if task == Path::new("eevee:/t/a")));
        assert_eq!(
            peer_image_url("http://100.98.128.86:7420", Path::new("/tmp/a b.png")),
            "http://100.98.128.86:7420/api/image?path=%2Ftmp%2Fa%20b.png"
        );
    }
}
