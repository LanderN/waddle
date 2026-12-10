// Parts of this file are adapted from herdr-app's `src/control.rs`
// (https://github.com/herdrdev/herdr-app), Copyright the herdr-app authors, licensed under the
// Apache License, Version 2.0 (http://www.apache.org/licenses/LICENSE-2.0). Changed for Paddock:
// one request (a split), no replies. See THIRD-PARTY-NOTICES.

//! `paddock split`: an agent runs a command in an hc terminal shown in a pane beside its own chat.
//! The CLI starts the terminal, then tells the running Paddock over a socket where to show it:
//! `$XDG_RUNTIME_DIR/paddock.sock`, else `paddock/run/paddock.sock` in the state folder (mode
//! 0700); `PADDOCK_SOCKET` overrides both. One JSON line per request. The
//! caller is the session in `PADDOCK_SESSION`, which each bridge sets for its claude. Without a
//! running Paddock the terminal still starts, and the sidebar lists it under its task.
//!
//! A bridge on another machine has `RELAY` set instead: there the split goes into the hc document
//! `SPLITS` on that machine, whose change reaches Paddock as an hc event (see `take`).

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Where a split goes, beside the caller's chat pane.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Split {
    pub address: String,
    /// The calling session; none from a plain shell (then beside the focused pane).
    pub session: Option<String>,
    /// Below the pane instead of right of it.
    pub down: bool,
}

/// Set for a bridge on another machine (see `hc::start`).
pub const RELAY: &str = "PADDOCK_RELAY";
/// The hc document holding a machine's splits until Paddock places them: a list of `Split`s.
pub const SPLITS: &str = "paddock-splits";

pub fn socket() -> PathBuf {
    if let Some(path) = std::env::var_os("PADDOCK_SOCKET") { return path.into() }
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") { return PathBuf::from(dir).join("paddock.sock") }
    let dir = crate::store::state_dir().join("run");
    std::fs::create_dir_all(&dir).ok();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).ok();
    dir.join("paddock.sock")
}

/// Serves the socket, passing each split on. A live socket means another Paddock serves it.
pub fn listen(tx: async_channel::Sender<Split>) -> Result<(), String> {
    let path = socket();
    if UnixStream::connect(&path).is_ok() {
        return Err(format!("another Paddock serves {}", path.display()));
    }
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).map_err(|e| format!("cannot serve {}: {e}", path.display()))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).ok();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let tx = tx.clone();
            // Each client on its own thread, with a time and size limit, so one cannot hold up the rest.
            std::thread::spawn(move || {
                stream.set_read_timeout(Some(std::time::Duration::from_secs(2))).ok();
                let mut line = String::new();
                if BufReader::new((&stream).take(64 * 1024)).read_line(&mut line).is_ok()
                    && let Ok(split) = serde_json::from_str::<Split>(&line) {
                        tx.send_blocking(split).ok();
                    }
            });
        }
    });
    Ok(())
}

const USAGE: &str = "usage: paddock split [--place right|down] [--folder <dir>] [--name <name>] -- <command> [args…]";

/// The `paddock split` command: prints the terminal's hc address.
pub fn split(args: &[String]) -> i32 {
    let (mut down, mut folder, mut name, mut argv) = (false, None, None, vec![]);
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--place" => match it.next().map(String::as_str) {
                Some("right") => down = false,
                Some("down") => down = true,
                _ => return fail(USAGE),
            },
            "--folder" => match it.next() { Some(f) => folder = Some(f.clone()), None => return fail(USAGE) },
            "--name" => match it.next() { Some(n) => name = Some(n.clone()), None => return fail(USAGE) },
            "--" => { argv = it.by_ref().cloned().collect(); }
            _ => return fail(USAGE),
        }
    }
    if argv.is_empty() { return fail(USAGE) }
    let here = std::env::current_dir().unwrap_or_else(|_| crate::store::home());
    let folder = folder.map_or_else(|| here.clone(), |f| here.join(f));
    let address = match crate::hc::run(&folder, name.as_deref(), &argv) {
        Ok(a) => a,
        Err(e) => return fail(&format!("hc: {e}")),
    };
    let split = Split { address: address.clone(), session: std::env::var("PADDOCK_SESSION").ok(), down };
    if std::env::var_os(RELAY).is_some() {
        if let Err(e) = relay(&split) { eprintln!("paddock split: the pane is not placed: {e}") }
    } else if let Ok(mut stream) = UnixStream::connect(socket()) {
        // No running Paddock: the sidebar lists the terminal under its task when it opens.
        writeln!(stream, "{}", serde_json::to_string(&split).unwrap()).ok();
    }
    println!("{address}");
    0
}

/// Adds the split to this machine's `SPLITS` document, retrying when another write got in first.
fn relay(split: &Split) -> Result<(), String> {
    let mut last = String::new();
    for _ in 0..5 {
        let doc = crate::hc::call("doc.get", serde_json::json!({"name": SPLITS}))?;
        let mut splits: Vec<Split> = serde_json::from_value(doc["value"].clone()).unwrap_or_default();
        splits.push(split.clone());
        match crate::hc::call("doc.set", serde_json::json!({"name": SPLITS, "value": splits, "version": doc["version"]})) {
            Ok(_) => return Ok(()),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// The machine whose `SPLITS` document an `hc events` line says changed.
pub fn relayed(event: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(event).ok()?;
    let p = &v["params"];
    (p["type"] == "doc" && p["data"]["name"] == SPLITS).then(|| p["machine"].as_str().map(String::from))?
}

/// Takes the splits waiting in `machine`'s `SPLITS` document, their addresses as this machine's hc
/// reaches them. None when another write got in first; its event brings them back.
pub fn take(machine: &str) -> Result<Vec<Split>, String> {
    let doc = crate::hc::call("doc.get", serde_json::json!({"name": SPLITS, "on": machine}))?;
    let splits: Vec<Split> = serde_json::from_value(doc["value"].clone()).unwrap_or_default();
    if splits.is_empty() { return Ok(vec![]) }
    let cleared = serde_json::json!({"name": SPLITS, "on": machine, "value": null, "version": doc["version"]});
    if crate::hc::call("doc.set", cleared).is_err() { return Ok(vec![]) }
    Ok(splits.into_iter().map(|s| Split { address: format!("{machine}/{}", s.address), ..s }).collect())
}

fn fail(message: &str) -> i32 {
    eprintln!("paddock split: {message}");
    2
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_machines_splits_document_event_names_the_machine() {
        let doc = |name: &str| format!(r#"{{"jsonrpc":"2.0","method":"event","params":{{"data":{{"name":"{name}","version":4}},"machine":"eevee","seq":181,"type":"doc"}}}}"#);
        assert_eq!(super::relayed(&doc(super::SPLITS)).as_deref(), Some("eevee"));
        assert_eq!(super::relayed(&doc("other")), None);
        assert_eq!(super::relayed(r#"{"jsonrpc":"2.0","method":"event","params":{"terminal":"t1","type":"status"}}"#), None);
    }
}
