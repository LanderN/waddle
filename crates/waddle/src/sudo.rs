//! Per-host bearer tokens for remote `sudo` approval (`POST /api/sudo/request`) and the
//! `waddle sudo token|list|revoke` CLI.
//!
//! Tokens live in `$XDG_STATE_HOME/waddle/sudo-tokens.json` (mode `0600`) so they stay
//! machine-local. Each token is bound to one host name; the server takes `host` from the token so
//! a compromised host cannot spoof another host in the approval prompt.

use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::store;

const USAGE: &str = "usage: waddle sudo token <host> | list | revoke <host>";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct TokenStore {
    #[serde(default)]
    tokens: BTreeMap<String, String>,
}

fn store_path() -> PathBuf {
    store::state_dir().join("sudo-tokens.json")
}

/// Validates a host label for a sudo token (`a-z`, `A-Z`, `0-9`, `.`, `_`, `-`; 1..=64 chars).
pub fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 64
        && host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Reads `n` random bytes from `/dev/urandom` and encodes them as lowercase hex.
pub fn random_hex(n: usize) -> Result<String, String> {
    let mut buf = vec![0u8; n];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .map_err(|e| format!("reading /dev/urandom: {e}"))?;
    let mut out = String::with_capacity(n * 2);
    for b in buf {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

fn load_at(path: &Path) -> TokenStore {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_at(path: &Path, data: &TokenStore) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    let json = serde_json::to_string_pretty(data).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
    let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// Constant-time byte slice comparison so token checks do not leak length/prefix timing.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Looks up the host bound to `token` in `sudo-tokens.json`.
pub fn verify_token(token: &str) -> Option<String> {
    verify_token_at(&store_path(), token)
}

fn verify_token_at(path: &Path, token: &str) -> Option<String> {
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    let data = load_at(path);
    let mut matched = None;
    for (host, stored) in &data.tokens {
        if ct_eq(stored.as_bytes(), token.as_bytes()) {
            matched = Some(host.clone());
        }
    }
    matched
}

/// Mints or rotates the bearer token for `host`.
pub fn mint_token(host: &str) -> Result<String, String> {
    mint_token_at(&store_path(), host)
}

fn mint_token_at(path: &Path, host: &str) -> Result<String, String> {
    if !valid_host(host) {
        return Err("host must be 1-64 characters of a-z, A-Z, 0-9, ., _, -".into());
    }
    let token = random_hex(32)?;
    let mut data = load_at(path);
    data.tokens.insert(host.to_string(), token.clone());
    save_at(path, &data)?;
    Ok(token)
}

fn revoke_token_at(path: &Path, host: &str) -> Result<bool, String> {
    let mut data = load_at(path);
    let existed = data.tokens.remove(host).is_some();
    if existed {
        save_at(path, &data)?;
    }
    Ok(existed)
}

/// `waddle sudo token <host> | list | revoke <host>`
pub fn cli(args: &[String]) -> i32 {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return 0;
    }
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["token", host] => match mint_token(host) {
            Ok(token) => {
                println!("{token}");
                0
            }
            Err(e) => {
                eprintln!("waddle sudo: {e}");
                1
            }
        },
        ["list"] => {
            let data = load_at(&store_path());
            for host in data.tokens.keys() {
                println!("{host}");
            }
            0
        }
        ["revoke", host] => match revoke_token_at(&store_path(), host) {
            Ok(true) => 0,
            Ok(false) => {
                eprintln!("waddle sudo: no token for {host}");
                1
            }
            Err(e) => {
                eprintln!("waddle sudo: {e}");
                1
            }
        },
        _ => {
            eprintln!("{USAGE}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mint_verify_rotate_and_revoke_tokens_with_private_permissions() {
        let dir = std::env::temp_dir().join(format!("waddle-sudo-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("sudo-tokens.json");

        assert!(mint_token_at(&path, "bad host").is_err());
        assert!(mint_token_at(&path, "").is_err());

        let t1 = mint_token_at(&path, "cachy-desktop").unwrap();
        assert_eq!(t1.len(), 64);
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(verify_token_at(&path, &t1).as_deref(), Some("cachy-desktop"));
        assert_eq!(verify_token_at(&path, "wrong"), None);
        assert_eq!(verify_token_at(&path, ""), None);

        let t2 = mint_token_at(&path, "cachy-desktop").unwrap();
        assert_ne!(t1, t2);
        assert_eq!(verify_token_at(&path, &t1), None);
        assert_eq!(verify_token_at(&path, &t2).as_deref(), Some("cachy-desktop"));

        assert!(revoke_token_at(&path, "cachy-desktop").unwrap());
        assert!(!revoke_token_at(&path, "cachy-desktop").unwrap());
        assert_eq!(verify_token_at(&path, &t2), None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
