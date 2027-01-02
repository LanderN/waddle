//! Web Push (RFC 8030 / RFC 8291 / RFC 8292) with Declarative Web Push payloads for iOS PWAs
//! and standard browser push subscriptions.
//!
//! State (VAPID keypair and active subscriptions) lives in `$XDG_STATE_HOME/waddle/web-push.json`
//! (mode `0600`) so private keys and per-device endpoints stay machine-local.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD};
use http::{HeaderValue, StatusCode, Uri};
use http_body_util::{BodyExt, Full};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use serde::{Deserialize, Serialize};
use web_push_native::jwt_simple::algorithms::{ECDSAP256PublicKeyLike, ES256KeyPair};
use web_push_native::p256::PublicKey;
use web_push_native::{Auth, WebPushBuilder};

use crate::store;

const FALLBACK_VAPID_SUBJECT: &str = "https://github.com/LanderN/waddle";
const PUSH_TIMEOUT: Duration = Duration::from_secs(15);

type HttpClient = Client<HttpsConnector<HttpConnector>, Full<Bytes>>;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Subscription {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
    /// Client base URL without trailing slash (e.g. `https://eevee.tailnet.ts.net`), used for
    /// Declarative Web Push `navigate` targets and as the VAPID `sub` claim when HTTPS.
    pub base_url: String,
    #[serde(default)]
    pub created_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PushStore {
    /// Base64url-encoded (no padding) raw 32-byte P-256 scalar.
    vapid_private: String,
    #[serde(default)]
    subscriptions: Vec<Subscription>,
}

struct Inner {
    path: PathBuf,
    vapid_private: String,
    subscriptions: Vec<Subscription>,
}

#[derive(Clone)]
pub struct PushHub {
    key_pair: Arc<ES256KeyPair>,
    public_key: Arc<String>,
    inner: Arc<Mutex<Inner>>,
    http: HttpClient,
}

impl PushHub {
    pub fn load() -> Self {
        Self::load_at(store::state_dir().join("web-push.json"))
    }

    fn load_at(path: PathBuf) -> Self {
        let (key_pair, subscriptions, needs_save) = match std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<PushStore>(&s).ok())
            .and_then(|ps| {
                let raw = decode_b64(&ps.vapid_private).ok()?;
                let kp = ES256KeyPair::from_bytes(&raw).ok()?;
                Some((kp, ps.subscriptions))
            }) {
            Some((kp, subs)) => (kp, subs, false),
            None => (ES256KeyPair::generate(), Vec::new(), true),
        };
        let public_key = Arc::new(encode_public_key(&key_pair));
        let vapid_private = URL_SAFE_NO_PAD.encode(key_pair.to_bytes());
        let inner = Inner { path, vapid_private, subscriptions };
        if needs_save {
            save_store(&inner);
        }

        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_provider_and_webpki_roots(rustls::crypto::aws_lc_rs::default_provider())
            .expect("aws-lc-rs crypto provider")
            .https_only()
            .enable_http1()
            .enable_http2()
            .build();
        let http = Client::builder(TokioExecutor::new()).build(https);

        Self {
            key_pair: Arc::new(key_pair),
            public_key,
            inner: Arc::new(Mutex::new(inner)),
            http,
        }
    }

    pub fn public_key(&self) -> String {
        (*self.public_key).clone()
    }

    pub fn subscribe(&self, mut sub: Subscription) -> Result<(), String> {
        validate_subscription(&mut sub)?;
        sub.created_ms = store::now_ms();
        let mut inner = self.inner.lock().unwrap();
        if let Some(existing) = inner.subscriptions.iter_mut().find(|s| s.endpoint == sub.endpoint) {
            *existing = sub;
        } else {
            inner.subscriptions.push(sub);
        }
        save_store(&inner);
        Ok(())
    }

    pub fn unsubscribe(&self, endpoint: &str) {
        let mut inner = self.inner.lock().unwrap();
        let before = inner.subscriptions.len();
        inner.subscriptions.retain(|s| s.endpoint != endpoint);
        if inner.subscriptions.len() != before {
            save_store(&inner);
        }
    }

    /// Spawns asynchronous Web Push delivery for every stored subscription.
    ///
    /// Dead endpoints (`404`/`410`) are automatically pruned from disk.
    pub fn send_all(&self, rt: &tokio::runtime::Handle, session: String, title: String, body: String, badge: u32) {
        let subs = {
            let inner = self.inner.lock().unwrap();
            if inner.subscriptions.is_empty() {
                return;
            }
            inner.subscriptions.clone()
        };
        let title = if title.trim().is_empty() { "Waddle".to_string() } else { title };
        for sub in subs {
            let hub = self.clone();
            let (session, title, body) = (session.clone(), title.clone(), body.clone());
            rt.spawn(async move {
                if let Err(err) = deliver_one(&hub, &sub, &session, &title, &body, badge).await {
                    eprintln!("waddle push: {err}");
                }
            });
        }
    }
}

async fn deliver_one(
    hub: &PushHub,
    sub: &Subscription,
    session: &str,
    title: &str,
    body: &str,
    badge: u32,
) -> Result<(), String> {
    let payload = declarative_payload(sub, session, title, body, badge);
    let req = build_push_request(&hub.key_pair, sub, payload.as_bytes())?;
    let host = req.uri().host().unwrap_or("unknown").to_string();
    let req = req.map(|bytes| Full::new(Bytes::from(bytes)));

    let resp = tokio::time::timeout(PUSH_TIMEOUT, hub.http.request(req))
        .await
        .map_err(|_| format!("{host}: request timed out"))?
        .map_err(|e| format!("{host}: {e}"))?;

    let status = resp.status();
    if status.is_success() {
        return Ok(());
    }
    if matches!(status, StatusCode::NOT_FOUND | StatusCode::GONE) {
        hub.unsubscribe(&sub.endpoint);
        return Ok(());
    }
    let body_bytes = resp
        .into_body()
        .collect()
        .await
        .map(|c| c.to_bytes())
        .unwrap_or_default();
    let detail = String::from_utf8_lossy(&body_bytes);
    let detail = detail.trim();
    if detail.is_empty() {
        Err(format!("{host}: HTTP {status}"))
    } else {
        Err(format!("{host}: HTTP {status}: {detail}"))
    }
}

fn build_push_request(
    kp: &ES256KeyPair,
    sub: &Subscription,
    payload: &[u8],
) -> Result<http::Request<Vec<u8>>, String> {
    let (uri, ua_public, ua_auth) = parse_subscription_keys(sub)?;
    let subject = vapid_subject(&sub.base_url);
    let mut req = WebPushBuilder::new(uri, ua_public, ua_auth)
        .with_vapid(kp, &subject)
        .build(payload)
        .map_err(|e| format!("encrypt/sign failed: {e}"))?;
    req.headers_mut().insert("Urgency", HeaderValue::from_static("high"));
    Ok(req)
}

/// Declarative Web Push (RFC 8030 / WebKit 18.4+) JSON payload; also parsed by `sw.js` on browsers
/// that route pushes through a Service Worker.
fn declarative_payload(sub: &Subscription, session: &str, title: &str, body: &str, badge: u32) -> String {
    let base = sub.base_url.trim_end_matches('/');
    let (navigate, tag) = if session.is_empty() {
        (format!("{base}/"), "waddle-sudo".to_string())
    } else {
        (format!("{base}/?session={session}"), format!("waddle-{session}"))
    };
    serde_json::json!({
        "web_push": 8030,
        "notification": {
            "title": title,
            "body": body,
            "navigate": navigate,
            "tag": tag,
            "silent": false,
        },
        "app_badge": badge,
    })
    .to_string()
}

/// Apple's `web.push.apple.com` rejects `localhost` / loopback VAPID subjects with `403 BadJwtToken`.
/// Use the PWA's own HTTPS origin when it has a dotted non-loopback host, else a public repo URL.
fn vapid_subject(base_url: &str) -> String {
    if let Ok(uri) = base_url.parse::<Uri>()
        && uri.scheme_str() == Some("https")
        && let Some(host) = uri.host()
        && host.contains('.')
        && host != "127.0.0.1"
        && !host.ends_with(".localhost")
    {
        return format!("https://{host}");
    }
    FALLBACK_VAPID_SUBJECT.to_string()
}

fn validate_subscription(sub: &mut Subscription) -> Result<(), String> {
    sub.endpoint = sub.endpoint.trim().to_string();
    sub.p256dh = sub.p256dh.trim().to_string();
    sub.auth = sub.auth.trim().to_string();
    sub.base_url = sub.base_url.trim().trim_end_matches('/').to_string();

    let base_uri: Uri = sub.base_url.parse().map_err(|_| "invalid base_url".to_string())?;
    if !matches!(base_uri.scheme_str(), Some("http" | "https")) || base_uri.host().is_none() {
        return Err("base_url must be http(s)".into());
    }
    parse_subscription_keys(sub)?;
    Ok(())
}

fn parse_subscription_keys(sub: &Subscription) -> Result<(Uri, PublicKey, Auth), String> {
    let uri: Uri = sub.endpoint.parse().map_err(|_| "invalid push endpoint".to_string())?;
    if uri.scheme_str() != Some("https") || uri.host().is_none() {
        return Err("push endpoint must be https".into());
    }
    let key_bytes = decode_b64(&sub.p256dh).map_err(|_| "invalid p256dh encoding".to_string())?;
    let ua_public = PublicKey::from_sec1_bytes(&key_bytes).map_err(|_| "invalid p256dh key".to_string())?;
    let auth_bytes = decode_b64(&sub.auth).map_err(|_| "invalid auth encoding".to_string())?;
    let ua_auth = Auth::try_from(auth_bytes.as_slice()).map_err(|_| "auth must be 16 bytes".to_string())?;
    Ok((uri, ua_public, ua_auth))
}

fn encode_public_key(kp: &ES256KeyPair) -> String {
    URL_SAFE_NO_PAD.encode(kp.public_key().public_key().to_bytes_uncompressed())
}

fn decode_b64(input: &str) -> Result<Vec<u8>, base64::DecodeError> {
    URL_SAFE_NO_PAD
        .decode(input)
        .or_else(|_| URL_SAFE.decode(input))
        .or_else(|_| STANDARD.decode(input))
}

fn save_store(inner: &Inner) {
    let data = PushStore {
        vapid_private: inner.vapid_private.clone(),
        subscriptions: inner.subscriptions.clone(),
    };
    let Ok(json) = serde_json::to_string_pretty(&data) else { return };
    if let Some(parent) = inner.path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = inner.path.with_extension("json.tmp");
    if std::fs::write(&tmp, json).is_ok() {
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        let _ = std::fs::rename(&tmp, &inner.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_subscription() -> Subscription {
        let kp = ES256KeyPair::generate();
        let p256dh = encode_public_key(&kp);
        let auth = URL_SAFE_NO_PAD.encode([7u8; 16]);
        Subscription {
            endpoint: "https://web.push.apple.com/QExampleToken123".into(),
            p256dh,
            auth,
            base_url: "https://eevee.tailnet.ts.net".into(),
            created_ms: 0,
        }
    }

    #[test]
    fn persists_vapid_keypair_and_subscriptions() {
        let dir = std::env::temp_dir().join(format!("waddle-push-test-{}", crate::bridge::new_uuid()));
        let path = dir.join("web-push.json");

        let hub = PushHub::load_at(path.clone());
        let pub_key = hub.public_key();
        assert_eq!(decode_b64(&pub_key).unwrap().len(), 65);

        let sub = sample_subscription();
        hub.subscribe(sub.clone()).unwrap();
        // Re-subscribing same endpoint updates in place rather than duplicating.
        hub.subscribe(sub.clone()).unwrap();

        let reloaded = PushHub::load_at(path.clone());
        assert_eq!(reloaded.public_key(), pub_key);
        assert_eq!(reloaded.inner.lock().unwrap().subscriptions.len(), 1);

        reloaded.unsubscribe(&sub.endpoint);
        assert!(PushHub::load_at(path).inner.lock().unwrap().subscriptions.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn builds_encrypted_declarative_push_request() {
        let kp = ES256KeyPair::generate();
        let sub = sample_subscription();
        let payload = declarative_payload(&sub, "sess-1", "Fix tests", "needs attention", 2);
        let v: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(v["web_push"], 8030);
        assert_eq!(v["notification"]["title"], "Fix tests");
        assert_eq!(v["notification"]["body"], "needs attention");
        assert_eq!(v["notification"]["navigate"], "https://eevee.tailnet.ts.net/?session=sess-1");
        assert_eq!(v["app_badge"], 2);

        let req = build_push_request(&kp, &sub, payload.as_bytes()).unwrap();
        assert_eq!(req.headers().get("content-encoding").unwrap(), "aes128gcm");
        assert_eq!(req.headers().get("urgency").unwrap(), "high");
        assert!(req.headers().get("authorization").unwrap().to_str().unwrap().starts_with("vapid "));
        assert!(!req.body().is_empty());
    }

    #[test]
    fn vapid_subject_avoids_localhost_for_apple() {
        assert_eq!(vapid_subject("https://eevee.tailnet.ts.net/waddle"), "https://eevee.tailnet.ts.net");
        assert_eq!(vapid_subject("http://127.0.0.1:7420"), FALLBACK_VAPID_SUBJECT);
        assert_eq!(vapid_subject("https://localhost:7420"), FALLBACK_VAPID_SUBJECT);
        assert_eq!(vapid_subject("https://127.0.0.1:7420"), FALLBACK_VAPID_SUBJECT);
    }

    #[test]
    fn rejects_invalid_subscriptions() {
        let mut sub = sample_subscription();
        sub.endpoint = "http://insecure.example.com/push".into();
        assert!(validate_subscription(&mut sub).is_err());

        let mut sub = sample_subscription();
        sub.auth = URL_SAFE_NO_PAD.encode([1u8; 8]);
        assert!(validate_subscription(&mut sub).is_err());
    }
}
