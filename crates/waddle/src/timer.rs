//! The client of the MetroGnome desktop app's local HTTP API, which tells and switches the owner's
//! timer (ADR-0007). The app hands out its token once the owner says yes to its question; the token
//! stays in `metrognome-token` in the state folder and never goes to a window or a log.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::body::Bytes;
use http::{Method, Request, header};
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use serde_json::{Value, json};
use tokio::time::{Instant, sleep, timeout};
use waddle_protocol::model::{RunningTimer, TimerState};
use waddle_protocol::time;

const URL: &str = "http://127.0.0.1:19783";
const STATUS_TIMEOUT: Duration = Duration::from_secs(2);
/// For the calls the app passes on to its backend, and those that wait behind one.
const TIMEOUT: Duration = Duration::from_secs(20);
const PAIR_POLL: Duration = Duration::from_millis(1500);
const MAX_BODY: usize = 64 << 10;

#[derive(Debug)]
enum Failure {
    /// Nothing answers, or not as MetroGnome does.
    Unreachable,
    Timeout,
    Refused { status: u16, body: Value },
}

impl Failure {
    fn message(&self) -> String {
        let Failure::Refused { status, body } = self else {
            return match self {
                Failure::Timeout => "MetroGnome didn't answer",
                _ => "MetroGnome isn't running",
            }.into();
        };
        match body["error"].as_str().unwrap_or_default() {
            "unauthorized" => "MetroGnome no longer accepts Waddle, pair again in Settings".into(),
            "daily_limit_reached" => "Daily limit reached".into(),
            "not_signed_in" => "Not signed in to MetroGnome".into(),
            "pairing_pending" => "MetroGnome is already asking, answer it first".into(),
            "pairing_cooldown" => format!("Try again in {} s", body["retryAfter"].as_u64().unwrap_or(15)),
            code => match body["message"].as_str() {
                Some(message) => format!("MetroGnome: {message}"),
                None => format!("MetroGnome answered {status} {code}"),
            },
        }
    }
}

pub struct Tracker {
    url: String,
    token_path: PathBuf,
    token: Option<String>,
    http: Client<HttpConnector, Full<Bytes>>,
    /// What `refresh` last gave.
    state: Option<TimerState>,
}

impl Tracker {
    /// The app on this machine; `WADDLE_METROGNOME_URL` names another address, for a test rig.
    pub fn local() -> Self {
        let url = std::env::var("WADDLE_METROGNOME_URL").unwrap_or_else(|_| URL.into());
        Self::new(url, crate::store::state_dir().join("metrognome-token"))
    }

    fn new(url: String, token_path: PathBuf) -> Self {
        let token = std::fs::read_to_string(&token_path).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
        // Without kept connections: one the app closed when it restarted would fail the next call.
        let http = Client::builder(TokioExecutor::new()).pool_max_idle_per_host(0).build_http();
        Self { url, token_path, token, http, state: None }
    }

    /// Asks the app for its timer; none while not paired. A token the app refuses is dropped.
    pub async fn refresh(&mut self) -> Option<TimerState> {
        self.state = match &self.token {
            None => None,
            Some(_) => match self.call(Method::GET, "/tracking/status", None, STATUS_TIMEOUT).await {
                Ok(v) => Some(read_status(&v).unwrap_or(TimerState::AppNotRunning)),
                // The app answers one call at a time: a start or stop of another client holds this one up.
                Err(Failure::Timeout) => self.state.take().or(Some(TimerState::AppNotRunning)),
                Err(Failure::Refused { status: 401, .. }) => {
                    if let Err(e) = self.unpair() { eprintln!("waddle serve: timer: {e}") }
                    None
                }
                Err(_) => Some(TimerState::AppNotRunning),
            },
        };
        self.state.clone()
    }

    /// Starts the timer on `target`: an issue by its key, anything else as a fixed task's name.
    pub async fn start(&self, target: &str) -> Result<(), String> {
        let issue = time::is_issue_key(target);
        let body = if issue { json!({ "ticketId": target }) } else { json!({ "fixedTask": target }) };
        self.call(Method::POST, "/tracking/start", Some(body), TIMEOUT).await.map(drop).map_err(|e| match &e {
            Failure::Refused { body, .. } if body["error"] == "unknown_fixed_task" => format!("MetroGnome has no fixed task \"{target}\""),
            // An app from before `fixedTask` finds no target in the body.
            Failure::Refused { status: 400, .. } if !issue => "Update the MetroGnome app to track fixed tasks".into(),
            _ => e.message(),
        })
    }

    pub async fn stop(&self) -> Result<(), String> {
        self.call(Method::POST, "/tracking/stop", None, TIMEOUT).await.map(drop).map_err(|e| e.message())
    }

    /// Has the app ask the owner whether Waddle may use it, waits for the answer and keeps the token.
    pub async fn pair(&mut self) -> Result<(), String> {
        let asked = self.call(Method::POST, "/pair", None, TIMEOUT).await.map_err(|e| e.message())?;
        let id = asked["id"].as_str().ok_or_else(|| Failure::Unreachable.message())?;
        let path = format!("/pair?id={id}");
        let until = Instant::now() + Duration::from_secs(asked["expiresIn"].as_u64().unwrap_or(150));
        while Instant::now() < until {
            let answer = self.call(Method::GET, &path, None, TIMEOUT).await.map_err(|e| e.message())?;
            match (answer["state"].as_str(), answer["token"].as_str()) {
                (Some("pending"), _) => sleep(PAIR_POLL).await,
                (Some("paired"), Some(token)) => {
                    write_private(&self.token_path, token).map_err(|e| format!("{}: {e}", self.token_path.display()))?;
                    self.token = Some(token.into());
                    return Ok(());
                }
                (Some("denied"), _) => return Err("The answer was no".into()),
                _ => break,
            }
        }
        Err("The question expired without an answer".into())
    }

    pub fn unpair(&mut self) -> Result<(), String> {
        self.token = None;
        match std::fs::remove_file(&self.token_path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", self.token_path.display())),
            _ => Ok(()),
        }
    }

    async fn call(&self, method: Method, path: &str, body: Option<Value>, limit: Duration) -> Result<Value, Failure> {
        let mut req = Request::builder().method(method).uri(format!("{}{path}", self.url));
        if let Some(token) = &self.token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        if body.is_some() {
            req = req.header(header::CONTENT_TYPE, "application/json");
        }
        let req = req.body(Full::from(body.map(|b| b.to_string()).unwrap_or_default())).map_err(|_| Failure::Unreachable)?;
        let answer = async {
            let res = self.http.request(req).await.map_err(|_| Failure::Unreachable)?;
            let status = res.status();
            let bytes = Limited::new(res.into_body(), MAX_BODY).collect().await.map_err(|_| Failure::Unreachable)?.to_bytes();
            let body: Value = serde_json::from_slice(&bytes).map_err(|_| Failure::Unreachable)?;
            if status.is_success() { Ok(body) } else { Err(Failure::Refused { status: status.as_u16(), body }) }
        };
        timeout(limit, answer).await.unwrap_or(Err(Failure::Timeout))
    }
}

/// None when `v` is not a MetroGnome status.
fn read_status(v: &Value) -> Option<TimerState> {
    if !v["signedIn"].as_bool()? { return Some(TimerState::NotSignedIn) }
    let t = &v["tracking"];
    if t.is_null() { return Some(TimerState::Idle) }
    let text = |key: &str| t[key].as_str().map(String::from);
    // An entry whose task is gone has no label.
    let label = text("label").unwrap_or_else(|| "Unknown".into());
    let key = text("identifier");
    // An issue's label is `<key> — <title>`.
    let title = key.as_deref().and_then(|k| label.strip_prefix(k)?.strip_prefix(" — ")).map(String::from);
    Some(TimerState::Running(RunningTimer {
        since: time::parse_utc(t["startedAt"].as_str()?)?,
        title,
        url: text("url"),
        target: key.unwrap_or(label),
    }))
}

fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?.write_all(text.as_bytes())
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex};

    use super::*;

    /// A tracker with `token` on a fake app that gives `replies` in turn, then hangs; and the calls
    /// it got, as `<method> <path> <authorization> <body>`.
    async fn fake(name: &str, token: Option<&str>, replies: Vec<(u16, Value)>) -> (Tracker, Arc<Mutex<Vec<String>>>) {
        let calls: Arc<Mutex<Vec<String>>> = Arc::default();
        let (log, replies) = (calls.clone(), Arc::new(Mutex::new(VecDeque::from(replies))));
        let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
            let (log, replies) = (log.clone(), replies.clone());
            async move {
                let (head, body) = req.into_parts();
                let auth = head.headers.get("authorization").map_or("-", |a| a.to_str().unwrap()).to_string();
                let body = body.collect().await.unwrap().to_bytes();
                log.lock().unwrap().push(format!("{} {} {auth} {}", head.method, head.uri, String::from_utf8_lossy(&body)));
                let reply = replies.lock().unwrap().pop_front();
                let Some((status, body)) = reply else { return std::future::pending().await };
                (http::StatusCode::from_u16(status).unwrap(), axum::Json(body))
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let path = std::env::temp_dir().join(format!("waddle-timer-{name}-{}", std::process::id()));
        std::fs::remove_file(&path).ok();
        if let Some(token) = token { write_private(&path, token).unwrap() }
        (Tracker::new(url, path), calls)
    }

    #[tokio::test]
    async fn pairing_waits_for_the_answer_and_keeps_the_token_private() {
        let (mut t, calls) = fake("pair", None, vec![
            (200, json!({ "id": "ab", "expiresIn": 150 })),
            (200, json!({ "state": "pending" })),
            (200, json!({ "state": "paired", "token": "secret" })),
            (401, json!({ "error": "unauthorized" })),
        ]).await;
        assert_eq!(t.refresh().await, None);
        assert_eq!(t.pair().await, Ok(()));
        assert_eq!(std::fs::read_to_string(&t.token_path).unwrap(), "secret");
        assert_eq!(std::fs::metadata(&t.token_path).unwrap().permissions().mode() & 0o777, 0o600);
        // Revoked in the app: no longer paired.
        assert_eq!(t.refresh().await, None);
        assert!(t.token.is_none() && !t.token_path.exists());
        assert_eq!(*calls.lock().unwrap(), ["POST /pair - ", "GET /pair?id=ab - ", "GET /pair?id=ab - ", "GET /tracking/status Bearer secret "]);
    }

    #[tokio::test]
    async fn pairing_says_why_it_failed() {
        let asked = (200, json!({ "id": "ab", "expiresIn": 150 }));
        let (mut t, _) = fake("pair-errors", None, vec![
            (429, json!({ "error": "pairing_pending" })),
            (429, json!({ "error": "pairing_cooldown", "retryAfter": 31 })),
            asked.clone(), (200, json!({ "state": "denied" })),
            asked, (200, json!({ "state": "expired" })),
        ]).await;
        for want in ["MetroGnome is already asking, answer it first", "Try again in 31 s", "The answer was no", "The question expired without an answer"] {
            assert_eq!(t.pair().await, Err(want.into()));
        }
    }

    #[tokio::test]
    async fn a_status_becomes_the_timer_state() {
        let status = |tracking: Value| (200, json!({ "signedIn": true, "connected": true, "workStatus": "normal", "tracking": tracking }));
        let (mut t, _) = fake("status", Some("secret"), vec![
            (200, json!({ "signedIn": false, "tracking": null })),
            status(Value::Null),
            status(json!({ "kind": "issue", "identifier": "COR-1631", "label": "COR-1631 — Fix — it", "url": "https://linear.app/x", "startedAt": "2026-12-16T13:02:00.000Z" })),
            status(json!({ "kind": "fixed_task", "label": "Support", "startedAt": "2026-12-16T13:02:00.000Z" })),
        ]).await;
        let since = time::parse_utc("2026-12-16T13:02:00Z").unwrap();
        let support = TimerState::Running(RunningTimer { target: "Support".into(), since, title: None, url: None });
        for want in [
            TimerState::NotSignedIn,
            TimerState::Idle,
            TimerState::Running(RunningTimer { target: "COR-1631".into(), since, title: Some("Fix — it".into()), url: Some("https://linear.app/x".into()) }),
            support.clone(),
            // The app is busy, and answers nothing in time.
            support,
        ] {
            assert_eq!(t.refresh().await, Some(want));
        }
        // Nothing listens on the port a dropped listener had.
        t.url = format!("http://{}", tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap());
        assert_eq!(t.refresh().await, Some(TimerState::AppNotRunning));
        assert_eq!(t.stop().await, Err("MetroGnome isn't running".into()));
    }

    #[tokio::test]
    async fn an_issue_key_starts_a_ticket_and_another_label_a_fixed_task() {
        let ok = (200, json!({ "tracking": {} }));
        let (t, calls) = fake("start", Some("secret"), vec![ok.clone(), ok]).await;
        t.start("COR-1631").await.unwrap();
        t.start("Support").await.unwrap();
        assert_eq!(*calls.lock().unwrap(), [
            r#"POST /tracking/start Bearer secret {"ticketId":"COR-1631"}"#,
            r#"POST /tracking/start Bearer secret {"fixedTask":"Support"}"#,
        ]);
    }

    #[tokio::test]
    async fn a_failed_start_says_why() {
        let cases = [
            (409, json!({ "error": "daily_limit_reached" }), "Daily limit reached"),
            (503, json!({ "error": "not_signed_in" }), "Not signed in to MetroGnome"),
            (404, json!({ "error": "unknown_fixed_task" }), "MetroGnome has no fixed task \"Support\""),
            (400, json!({ "error": "bad_request" }), "Update the MetroGnome app to track fixed tasks"),
            (502, json!({ "error": "backend", "message": "no route" }), "MetroGnome: no route"),
        ];
        let (t, _) = fake("start-errors", Some("secret"), cases.iter().map(|(s, b, _)| (*s, b.clone())).collect()).await;
        for (_, _, want) in cases {
            assert_eq!(t.start("Support").await, Err(want.into()));
        }
    }
}
