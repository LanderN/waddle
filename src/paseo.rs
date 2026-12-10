//! A client of the local Paseo daemon (`~/.paseo`) over its WebSocket protocol: hello, the
//! workspace and agent directory, one agent's timeline, and terminal streams. What each message
//! carries, and where Paseo defines it, is in docs/paseo-protocol.md.
//!
//! Every user (a chat pane, a terminal pane, a one-off listing) opens its own connection, pumped
//! by its own thread. Messages are read tolerantly, as Paseo's own clients do: the serde types
//! below hold only the fields Paddock reads, unknown fields are ignored, and an item or event of
//! a type Paddock does not know is skipped.

use std::io::ErrorKind;
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::mpsc::{self, TryRecvError};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tungstenite::{Message, WebSocket};


/// The only WebSocket protocol version Paseo has (its `WS_PROTOCOL_VERSION`).
const PROTOCOL_VERSION: u32 = 1;

/// The client capabilities Paddock implements, advertised in hello (Paseo's `CLIENT_CAPS`). The
/// daemon sends a newer shape (chunked terminal replay, child timelines, …) only to a client that
/// advertises it.
const CAPABILITIES: &[&str] = &[
    "owned_subscriptions",
    "selective_agent_timeline",
    "explicit_event_subscriptions",
    "terminal_chunked_replay",
    "hello_rejection",
    "evolvable_hello_rejection",
    "agent_active_turn_behaviors",
    "provider_subagents",
    "projected_subagent_timeline",
    "timeline_notifications",
    "all_providers",
];

/// How long a read waits before the pump thread sends what is queued: the most a key or message
/// waits behind an idle socket.
const POLL: Duration = Duration::from_millis(5);

pub enum Event {
    /// A JSON message: the session message itself, out of its `{"type": "session"}` envelope.
    Message(Value),
    /// A binary frame: terminal stream frames start with an opcode and the terminal's slot.
    Binary(Vec<u8>),
    Closed(String),
}

/// What a terminal pane receives.
pub enum Incoming {
    /// A replay of the screen and history starts, drawn at this size: the pane starts over at it.
    ReplayBegin { cols: u16, rows: u16 },
    /// Terminal output: the replay, then live bytes.
    Bytes(Vec<u8>),
    /// The replay is done: from here the pane draws at its own size again.
    ReplayEnd,
    /// The program exited.
    Exited,
    /// The stream broke (connection lost, or the daemon gave up on it); attaching again recovers.
    Lost(String),
}

pub enum AttachError {
    /// The daemon could not be reached; try again.
    Unreachable(String),
    /// The daemon has no such terminal.
    Gone(String),
}

/// One connection to the daemon. Dropping it closes the socket.
pub struct Conn {
    out: mpsc::Sender<Message>,
}

impl Conn {
    pub fn send(&self, message: Value) {
        let frame = json!({"type": "session", "message": message}).to_string();
        self.out.send(Message::text(frame)).ok();
    }

    fn binary(&self, bytes: Vec<u8>) {
        self.out.send(Message::binary(bytes)).ok();
    }
}

fn home() -> PathBuf {
    match std::env::var_os("PASEO_HOME") {
        Some(home) => PathBuf::from(home),
        None => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".paseo"),
    }
}

pub fn request_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Connects to the local daemon, starting it with `paseo daemon start` when none answers. The
/// daemon keeps running when Paddock closes.
pub fn connect() -> Result<(Conn, async_channel::Receiver<Event>), String> {
    // One start at a time: every pane connects on its own when Paddock opens.
    static STARTING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    if let Ok(connected) = open() { return Ok(connected) }
    let _one = STARTING.lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(connected) = open() { return Ok(connected) }
    let out = std::process::Command::new("paseo").args(["daemon", "start"]).output()
        .map_err(|e| format!("paseo daemon start: {e}"))?;
    if !out.status.success() {
        return Err(format!("paseo daemon start: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    open()
}

/// Connects the way the `paseo` CLI does: the address the daemon publishes in `paseo.pid`, and
/// the token in `local-credential` as hello's credential. Returns once the daemon accepted hello
/// (answered with `server_info`); the daemon closes a socket that sends anything before that.
fn open() -> Result<(Conn, async_channel::Receiver<Event>), String> {
    let home = home();
    let pid = std::fs::read_to_string(home.join("paseo.pid"))
        .map_err(|e| format!("no Paseo daemon running ({}: {e})", home.display()))?;
    let pid: Value = serde_json::from_str(&pid).map_err(|e| format!("paseo.pid: {e}"))?;
    let listen = pid["listen"].as_str().ok_or("paseo.pid names no listen address")?.to_string();
    let token = std::fs::read_to_string(home.join("local-credential")).ok().map(|t| t.trim().to_string());

    let stream = TcpStream::connect(&listen).map_err(|e| format!("Paseo daemon at {listen}: {e}"))?;
    stream.set_read_timeout(Some(Duration::from_secs(15))).ok();
    let (mut ws, _) = tungstenite::client(format!("ws://{listen}/ws"), stream)
        .map_err(|e| format!("Paseo daemon at {listen}: {e}"))?;
    let capabilities: serde_json::Map<String, Value> =
        CAPABILITIES.iter().map(|c| (c.to_string(), Value::Bool(true))).collect();
    // No `appVersion`: the daemon reads it as a Paseo app release and gates features on it.
    let mut hello = json!({
        "type": "hello",
        "clientId": format!("paddock-{}", std::process::id()),
        "clientType": "browser",
        "protocolVersion": PROTOCOL_VERSION,
        "clientInfo": {"name": "Paddock", "platform": "linux", "appKind": "desktop"},
        "capabilities": capabilities,
    });
    if let Some(token) = token {
        hello["auth"] = json!({"kind": "localCredential", "token": token});
    }
    ws.send(Message::text(hello.to_string())).map_err(|e| e.to_string())?;
    loop {
        match ws.read().map_err(|e| format!("Paseo hello: {e}"))? {
            Message::Text(text) => {
                let v: Value = serde_json::from_str(&text).unwrap_or_default();
                if v["type"] == "hello.rejected" {
                    return Err(format!("Paseo refused hello: {} {}", v["reason"], v["message"].as_str().unwrap_or("")));
                }
                if v["message"]["type"] == "status" && v["message"]["payload"]["status"] == "server_info" { break }
            }
            Message::Close(frame) => {
                return Err(format!("Paseo closed the connection: {}", frame.map(|f| f.reason.to_string()).unwrap_or_default()));
            }
            _ => {}
        }
    }
    ws.get_ref().set_read_timeout(Some(POLL)).ok();
    let (out, queued) = mpsc::channel();
    let (tx, rx) = async_channel::unbounded();
    std::thread::spawn(move || pump(ws, queued, tx));
    Ok((Conn { out }, rx))
}

/// Writes what the owner queued and reads what the daemon sends, until either side goes away.
fn pump(mut ws: WebSocket<TcpStream>, queued: mpsc::Receiver<Message>, tx: async_channel::Sender<Event>) {
    let why = 'run: loop {
        loop {
            match queued.try_recv() {
                Ok(m) => if let Err(e) = ws.send(m) { break 'run e.to_string() },
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => { ws.close(None).ok(); ws.flush().ok(); return }
            }
        }
        let event = match ws.read() {
            Ok(Message::Text(text)) => match serde_json::from_str::<Value>(&text) {
                Ok(mut v) if v["type"] == "session" => Event::Message(v["message"].take()),
                Ok(v) => Event::Message(v),
                Err(_) => continue,
            },
            Ok(Message::Binary(bytes)) => Event::Binary(bytes.to_vec()),
            Ok(Message::Close(frame)) => break frame.map(|f| f.reason.to_string()).unwrap_or_else(|| "closed".into()),
            Ok(_) => continue,
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => continue,
            Err(e) => break e.to_string(),
        };
        if tx.send_blocking(event).is_err() { ws.close(None).ok(); ws.flush().ok(); return }
    };
    tx.send_blocking(Event::Closed(why)).ok();
}

/// Sends a request and waits for the response with its `requestId`; returns its payload, or the
/// error of an `rpc_error`. Other messages on the connection are dropped.
fn call(conn: &Conn, rx: &async_channel::Receiver<Event>, mut message: Value) -> Result<Value, String> {
    let id = request_id();
    message["requestId"] = id.clone().into();
    conn.send(message);
    loop {
        match rx.recv_blocking() {
            Ok(Event::Message(mut m)) if m["payload"]["requestId"] == id.as_str() => {
                if m["type"] == "rpc_error" {
                    return Err(m["payload"]["error"].as_str().unwrap_or("request failed").to_string());
                }
                return Ok(m["payload"].take());
            }
            Ok(Event::Closed(why)) => return Err(why),
            Err(_) => return Err("connection ended".into()),
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Directory: workspaces, agents and terminals, kept current by the daemon.

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub workspace_directory: Option<String>,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Agent {
    pub id: String,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    pub cwd: String,
    /// `initializing`, `idle`, `running`, `error` or `closed`.
    pub status: String,
    #[serde(default)]
    pub pending_permissions: Vec<PermissionRequest>,
    #[serde(default)]
    pub last_usage: Option<Usage>,
    #[serde(default)]
    pub archived_at: Option<String>,
    /// ISO 8601, so it sorts as text.
    #[serde(default)]
    pub updated_at: String,
    /// Plugins' keys on the agent (Paseo's `EntityMetadata`).
    #[serde(default)]
    pub metadata: Value,
}

impl Agent {
    /// The Paseo Bots plugin's bot this agent is the chat of: the plugin marks each bot's agent
    /// with its bot id under this metadata key.
    pub fn bot(&self) -> Option<&str> {
        self.metadata["personal-assistants.bot-id"].as_str()
    }

    /// Waiting on the owner: a permission request or question is open.
    pub fn waiting(&self) -> bool {
        !self.pending_permissions.is_empty()
    }
}

#[derive(Deserialize, Clone)]
pub struct TerminalInfo {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
}

/// Parses each element of a JSON array as `T`, skipping the ones that do not fit.
fn each<T: for<'de> Deserialize<'de>>(list: &Value) -> Vec<T> {
    list.as_array().into_iter().flatten().filter_map(|v| T::deserialize(v).ok()).collect()
}

/// What the directory connection delivers, parsed.
pub enum DirectoryUpdate {
    Workspaces(Vec<Workspace>),
    Workspace(Workspace),
    WorkspaceGone(String),
    Agents(Vec<Agent>),
    Agent(Box<Agent>),
    AgentGone(String),
    Terminals { workspace: String, terminals: Vec<TerminalInfo> },
}

/// A connection that lists the active workspaces and the agents, and keeps both current
/// (`subscribe` on each list). Agents include background ones, where the Bots plugin keeps its
/// bots. A workspace's terminals are followed once `watch_terminals` names it.
pub struct DirectoryFeed {
    conn: Conn,
}

impl DirectoryFeed {
    pub fn open() -> Result<(DirectoryFeed, async_channel::Receiver<Event>), String> {
        let (conn, rx) = connect()?;
        conn.send(json!({"type": "fetch_workspaces_request", "requestId": request_id(), "subscribe": {}}));
        conn.send(json!({"type": "fetch_agents_request", "requestId": request_id(), "subscribe": {},
            "includeBackground": true, "page": {"limit": 200}}));
        Ok((DirectoryFeed { conn }, rx))
    }

    pub fn watch_terminals(&self, workspace: &str) {
        self.conn.send(json!({"type": "subscribe_terminals_request", "requestId": request_id(),
            "workspaceId": workspace}));
    }
}

/// Reads one message of the directory connection; `None` for messages Paddock has no use for.
pub fn parse_directory(message: &Value) -> Option<DirectoryUpdate> {
    let p = &message["payload"];
    let kind = p["kind"].as_str();
    Some(match message["type"].as_str()? {
        "fetch_workspaces_response" => DirectoryUpdate::Workspaces(each(&p["entries"])),
        "fetch_agents_response" => DirectoryUpdate::Agents(each(&Value::Array(
            p["entries"].as_array().into_iter().flatten().map(|e| e["agent"].clone()).collect()))),
        "workspace_update" if kind == Some("upsert") => DirectoryUpdate::Workspace(Workspace::deserialize(&p["workspace"]).ok()?),
        "workspace_update" if kind == Some("remove") => DirectoryUpdate::WorkspaceGone(p["id"].as_str()?.to_string()),
        "agent_update" if kind == Some("upsert") => DirectoryUpdate::Agent(Box::new(Agent::deserialize(&p["agent"]).ok()?)),
        "agent_update" if kind == Some("remove") => DirectoryUpdate::AgentGone(p["agentId"].as_str()?.to_string()),
        "terminals_changed" => DirectoryUpdate::Terminals {
            workspace: p["workspaceId"].as_str()?.to_string(),
            terminals: each(&p["terminals"]),
        },
        _ => return None,
    })
}

/// Starts a shell in a workspace, in `cwd`; returns its terminal id.
pub fn create_terminal(workspace: &str, cwd: &str) -> Result<String, String> {
    let (conn, rx) = connect()?;
    let reply = call(&conn, &rx, json!({"type": "create_terminal_request", "cwd": cwd, "workspaceId": workspace}))?;
    match reply["terminal"]["id"].as_str() {
        Some(id) => Ok(id.to_string()),
        None => Err(reply["error"].as_str().unwrap_or("create_terminal failed").to_string()),
    }
}

/// Registers a folder as a workspace: a task folder, which is not a git repo itself (Paseo
/// takes it as a `non_git` directory workspace). Returns the workspace id.
pub fn create_workspace(title: &str, path: &str) -> Result<String, String> {
    let (conn, rx) = connect()?;
    let reply = call(&conn, &rx, json!({"type": "workspace.create.request", "title": title,
        "source": {"kind": "directory", "path": path}}))?;
    match reply["workspace"]["id"].as_str() {
        Some(id) => Ok(id.to_string()),
        None => Err(reply["error"].as_str().unwrap_or("workspace.create failed").to_string()),
    }
}

/// Starts a Claude Code agent in a workspace with a first message; the provider's default model
/// and mode apply. Returns the agent id.
pub fn create_agent(workspace: &str, cwd: &str, prompt: &str) -> Result<String, String> {
    let (conn, rx) = connect()?;
    let reply = call(&conn, &rx, json!({"type": "agent.create.request", "workspaceId": workspace,
        "config": {"provider": "claude", "cwd": cwd}, "initialPrompt": prompt, "clientMessageId": request_id()}))?;
    match reply["agent"]["id"].as_str() {
        Some(id) => Ok(id.to_string()),
        None => Err(reply["error"].as_str().unwrap_or("agent.create failed").to_string()),
    }
}

pub fn kill_terminal(terminal: &str) -> Result<(), String> {
    let (conn, rx) = connect()?;
    let reply = call(&conn, &rx, json!({"type": "kill_terminal_request", "terminalId": terminal}))?;
    if reply["success"] == true { Ok(()) } else { Err(format!("Paseo did not end terminal {terminal}")) }
}

// ---------------------------------------------------------------------------------------------
// An agent's timeline.

#[derive(Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub context_window_max_tokens: Option<u64>,
    pub context_window_used_tokens: Option<u64>,
}

#[derive(Deserialize, Clone)]
pub struct PermissionRequest {
    pub id: String,
    /// The tool's name, e.g. `Bash` or `AskUserQuestion`.
    pub name: String,
    /// `tool`, `plan`, `question`, `mode` or `other`.
    pub kind: String,
    #[serde(default)]
    pub input: Value,
    /// Claude Code's permission suggestions, passed through as Claude Code sent them.
    #[serde(default)]
    pub suggestions: Value,
}

#[derive(Deserialize, Clone)]
pub struct UploadedImage {
    pub path: String,
    #[serde(rename = "mimeType")]
    pub mime_type: String,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TimelineItem {
    UserMessage {
        #[serde(default)]
        text: String,
        #[serde(default)]
        images: Vec<UploadedImage>,
    },
    AssistantMessage {
        text: String,
        #[serde(default, rename = "messageId")]
        message_id: Option<String>,
    },
    Reasoning { text: String },
    ToolCall(Box<ToolCall>),
    Error { message: String },
    Notification { message: String },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    pub call_id: String,
    pub name: String,
    /// `running`, `completed`, `failed` or `canceled`.
    pub status: String,
    pub detail: ToolDetail,
    #[serde(default)]
    pub error: Value,
}

/// Paseo's provider-neutral view of a tool call (`ToolCallDetail`).
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum ToolDetail {
    Shell { #[serde(default)] command: String, output: Option<String> },
    Read { #[serde(default)] file_path: String, content: Option<String> },
    Edit { #[serde(default)] file_path: String, old_string: Option<String>, new_string: Option<String> },
    Write { #[serde(default)] file_path: String, content: Option<String> },
    Search {
        #[serde(default)] query: String,
        /// `search`, `grep`, `glob` or `web_search`.
        tool_name: Option<String>,
        content: Option<String>,
        file_paths: Option<Vec<String>>,
        num_files: Option<u64>,
        web_results: Option<Vec<WebResult>>,
    },
    Fetch { #[serde(default)] url: String, result: Option<String> },
    SubAgent { sub_agent_type: Option<String>, description: Option<String> },
    PlainText { label: Option<String>, text: Option<String> },
    Plan { #[serde(default)] text: String },
    Unknown { #[serde(default)] input: Value, #[serde(default)] output: Value },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
pub struct WebResult {
    pub title: String,
    pub url: String,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum StreamEvent {
    Timeline { item: TimelineItem },
    TurnStarted {},
    TurnCompleted { usage: Option<Usage> },
    TurnFailed { error: String },
    TurnCanceled {},
    UsageUpdated { usage: Usage },
    PermissionRequested { request: PermissionRequest },
    PermissionResolved { request_id: String, resolution: Value },
    #[serde(other)]
    Other,
}

/// What an agent's connection delivers, parsed.
pub enum Update {
    /// The latest turns of the agent's history (projected rows), and the agent's state.
    Page { agent: Option<Agent>, entries: Vec<TimelineItem>, end_seq: u64 },
    /// A live event; a timeline row carries its sequence number.
    Stream { seq: Option<u64>, event: StreamEvent },
    /// A subagent's own rows, by the id of the tool call that started it.
    Subagent { call_id: String, entries: Vec<TimelineItem> },
    /// The answer to a message or request: `error` when the daemon refused it.
    Reply { request_id: String, error: Option<String> },
    Error(String),
}

fn entries(list: &Value) -> Vec<TimelineItem> {
    list.as_array().into_iter().flatten().filter_map(|e| TimelineItem::deserialize(&e["item"]).ok()).collect()
}

/// Reads one message of an agent's connection; `None` for messages Paddock has no use for.
pub fn parse(message: &Value) -> Option<Update> {
    let p = &message["payload"];
    match message["type"].as_str()? {
        "fetch_agent_timeline_response" if !p["error"].is_null() =>
            Some(Update::Error(format!("Paseo history: {}", p["error"].as_str().unwrap_or("failed")))),
        "fetch_agent_timeline_response" => Some(Update::Page {
            agent: Agent::deserialize(&p["agent"]).ok(),
            entries: entries(&p["entries"]),
            end_seq: p["endCursor"]["seq"].as_u64().unwrap_or(0),
        }),
        "agent_stream" => Some(Update::Stream {
            seq: p["seq"].as_u64(),
            event: StreamEvent::deserialize(&p["event"]).ok()?,
        }),
        "agent.provider_subagents.timeline.get.response" => Some(Update::Subagent {
            call_id: p["subagentId"].as_str()?.to_string(),
            entries: entries(&p["rows"]),
        }),
        "send_agent_message_response" => Some(Update::Reply {
            request_id: p["requestId"].as_str()?.to_string(),
            error: (p["accepted"] != true).then(|| p["error"].as_str().unwrap_or("not accepted").to_string()),
        }),
        "rpc_error" => Some(Update::Reply {
            request_id: p["requestId"].as_str().unwrap_or_default().to_string(),
            error: Some(p["error"].as_str().unwrap_or("request failed").to_string()),
        }),
        _ => None,
    }
}

/// One agent's chat: its history, live events, and what the owner sends it.
pub struct AgentFeed {
    conn: Conn,
    agent: String,
}

impl AgentFeed {
    /// Subscribes to the agent's live events, then asks for its latest turns. Live events reach
    /// only a subscribed connection (`selective_agent_timeline`).
    pub fn open(agent: &str) -> Result<(AgentFeed, async_channel::Receiver<Event>), String> {
        let (conn, rx) = connect()?;
        conn.send(json!({"type": "agent.timeline.set_subscription.request", "agentIds": [agent],
            "requestId": request_id()}));
        conn.send(json!({"type": "fetch_agent_timeline_request", "agentId": agent, "requestId": request_id(),
            "direction": "tail", "projection": "projected", "wholeTurns": true, "limit": 200}));
        Ok((AgentFeed { conn, agent: agent.to_string() }, rx))
    }

    /// A message from the owner. Mid-turn it steers, as typing into Claude Code does: Claude reads
    /// it at its next step. (Paseo's default for a person is to interrupt the turn.) Returns the
    /// request id its `Update::Reply` carries.
    pub fn send(&self, text: &str, images: &[(String, Vec<u8>)]) -> String {
        use base64::Engine;
        let images: Vec<Value> = images.iter().map(|(mime, bytes)| json!({"mimeType": mime,
            "data": base64::engine::general_purpose::STANDARD.encode(bytes)})).collect();
        let id = request_id();
        self.conn.send(json!({"type": "send_agent_message_request", "requestId": id,
            "agentId": self.agent, "text": text, "messageId": request_id(), "activeTurnBehavior": "steer",
            "images": images}));
        id
    }

    /// Answers a permission request or question with Claude Code's own response shape
    /// (`behavior`, `updatedInput`, `updatedPermissions`, `message`, `interrupt`).
    pub fn respond(&self, request_id: &str, mut response: Value) {
        // Paseo delivers an AskUserQuestion answer only as a string; Claude Code joins a
        // multi-select answer with ", ".
        if let Some(answers) = response.pointer_mut("/updatedInput/answers").and_then(Value::as_object_mut) {
            for a in answers.values_mut() {
                if let Value::Array(picked) = a {
                    *a = picked.iter().filter_map(|p| p.as_str()).collect::<Vec<_>>().join(", ").into();
                }
            }
        }
        self.conn.send(json!({"type": "agent_permission_response", "agentId": self.agent,
            "requestId": request_id, "response": response}));
    }

    pub fn interrupt(&self) {
        self.conn.send(json!({"type": "cancel_agent_request", "agentId": self.agent, "requestId": request_id()}));
    }

    /// Asks for a subagent's own rows; they arrive as `Update::Subagent`.
    pub fn fetch_subagent(&self, call_id: &str) {
        self.conn.send(json!({"type": "agent.provider_subagents.timeline.get.request",
            "parentAgentId": self.agent, "subagentId": call_id, "requestId": request_id(),
            "direction": "tail", "limit": 0}));
    }
}

// ---------------------------------------------------------------------------------------------
// A terminal stream.

/// Binary frame opcodes (Paseo's `TerminalStreamOpcode`): `[opcode, slot, payload…]`.
const OUTPUT: u8 = 0x01;
const INPUT: u8 = 0x02;
const RESIZE: u8 = 0x03;
/// The whole replay in one frame, from a daemon that does not chunk it.
const RESTORE: u8 = 0x05;
const REPLAY_BEGIN: u8 = 0x06;
const REPLAY_DATA: u8 = 0x07;
const REPLAY_END: u8 = 0x08;

pub struct TerminalStream {
    conn: Conn,
    slot: u8,
}

impl TerminalStream {
    /// Attaches to a terminal: first its screen and history replayed as ANSI, then live output.
    pub fn open(terminal: &str, cols: u16, rows: u16) -> Result<(TerminalStream, async_channel::Receiver<Incoming>), AttachError> {
        let (conn, rx) = connect().map_err(AttachError::Unreachable)?;
        let reply = call(&conn, &rx, json!({"type": "subscribe_terminal_request", "terminalId": terminal,
            "restore": {"mode": "full-snapshot", "size": {"rows": rows, "cols": cols}}}))
            .map_err(AttachError::Unreachable)?;
        let slot = match reply["slot"].as_u64() {
            Some(slot) => slot as u8,
            None => return Err(AttachError::Gone(reply["error"].as_str().unwrap_or("no such terminal").to_string())),
        };
        let (tx, out) = async_channel::unbounded();
        std::thread::spawn(move || {
            while let Ok(event) = rx.recv_blocking() {
                let incoming = match event {
                    Event::Binary(frame) if frame.len() >= 2 && frame[1] == slot => match frame[0] {
                        OUTPUT | RESTORE | REPLAY_DATA => Incoming::Bytes(frame[2..].to_vec()),
                        REPLAY_BEGIN => {
                            let size: Value = serde_json::from_slice(&frame[2..]).unwrap_or_default();
                            match (size["cols"].as_u64(), size["rows"].as_u64()) {
                                (Some(cols), Some(rows)) => Incoming::ReplayBegin { cols: cols as u16, rows: rows as u16 },
                                _ => continue,
                            }
                        }
                        REPLAY_END => Incoming::ReplayEnd,
                        _ => continue,
                    },
                    // With an `error` the daemon dropped the stream, not the program.
                    Event::Message(m) if m["type"] == "terminal_stream_exit" => match m["payload"]["error"].as_str() {
                        Some(e) => Incoming::Lost(e.to_string()),
                        None => Incoming::Exited,
                    },
                    Event::Closed(why) => Incoming::Lost(why),
                    _ => continue,
                };
                let ended = matches!(incoming, Incoming::Exited | Incoming::Lost(_));
                if tx.send_blocking(incoming).is_err() || ended { return }
            }
        });
        Ok((TerminalStream { conn, slot }, out))
    }

    pub fn input(&self, bytes: &[u8]) {
        self.frame(INPUT, bytes.to_vec());
    }

    /// Claims the terminal's size: Paseo sizes a terminal to its last-resizing viewer.
    pub fn resize(&self, cols: u16, rows: u16) {
        self.frame(RESIZE, json!({"rows": rows, "cols": cols, "intent": "claim"}).to_string().into_bytes());
    }

    fn frame(&self, opcode: u8, payload: Vec<u8>) {
        let mut frame = vec![opcode, self.slot];
        frame.extend(payload);
        self.conn.binary(frame);
    }
}
