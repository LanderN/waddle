//! A session's transcript (the JSONL its bridge writes) read into chat items.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;

use base64::Engine;
use gpui_kit::{Image, ImageFormat};
use serde_json::Value;

pub enum Item {
    User { text: String, images: Vec<Arc<Image>> },
    Assistant { text: String },
    Tool(Tool),
    Permission { request_id: String, tool: String, input: Value, answer: Option<bool> },
    /// A bot's claude restarted with a fresh context.
    Restarted,
    /// A turn that ended in an error or was interrupted.
    Notice(String),
    /// A message Paddock itself sent, such as a bot's request to save its memory.
    Info(String),
}

pub struct Tool {
    pub name: String,
    pub input: Value,
    pub result: Option<String>,
    pub is_error: bool,
    pub images: Vec<Arc<Image>>,
}

#[derive(Default)]
pub struct Transcript {
    path: PathBuf,
    offset: u64,
    rest: Vec<u8>,
    pub items: Vec<Item>,
    /// Text of the assistant message still streaming.
    pub partial: String,
    tools: HashMap<String, usize>,
    permissions: HashMap<String, usize>,
    /// Tokens in the context after the last reply, and the window.
    pub context: Option<(u64, u64)>,
    last_used: u64,
}

impl Transcript {
    pub fn open(id: &str) -> Transcript {
        let mut t = Transcript { path: crate::store::transcript_path(id), ..Default::default() };
        t.poll();
        t
    }

    /// Reads what the bridge appended since the last call; true when anything changed.
    pub fn poll(&mut self) -> bool {
        let Ok(mut file) = std::fs::File::open(&self.path) else { return false };
        let Ok(len) = file.metadata().map(|m| m.len()) else { return false };
        if len <= self.offset { return false }
        let mut buf = Vec::new();
        if file.seek(SeekFrom::Start(self.offset)).is_err() || file.read_to_end(&mut buf).is_err() { return false }
        self.offset += buf.len() as u64;
        self.rest.extend_from_slice(&buf);
        let Some(end) = self.rest.iter().rposition(|&b| b == b'\n') else { return false };
        let complete: Vec<u8> = self.rest.drain(..=end).collect();
        for line in complete.split(|&b| b == b'\n') {
            if let Ok(v) = serde_json::from_slice::<Value>(line) {
                self.add(&v);
            }
        }
        true
    }

    fn add(&mut self, v: &Value) {
        match v["type"].as_str() {
            Some("delta") => self.partial.push_str(v["text"].as_str().unwrap_or("")),
            Some("user") => self.add_user(v),
            Some("assistant") => {
                if let Some(u) = v["message"].get("usage") {
                    self.last_used = ["input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"]
                        .iter().map(|k| u[k].as_u64().unwrap_or(0)).sum();
                }
                for block in v["message"]["content"].as_array().into_iter().flatten() {
                    match block["type"].as_str() {
                        Some("text") => {
                            self.partial.clear();
                            let text = block["text"].as_str().unwrap_or("").to_string();
                            if !text.trim().is_empty() { self.items.push(Item::Assistant { text }) }
                        }
                        Some("tool_use") => {
                            self.tools.insert(block["id"].as_str().unwrap_or("").into(), self.items.len());
                            self.items.push(Item::Tool(Tool {
                                name: block["name"].as_str().unwrap_or("?").into(),
                                input: block["input"].clone(),
                                result: None, is_error: false, images: vec![],
                            }));
                        }
                        _ => {}
                    }
                }
            }
            Some("control_request") if v["request"]["subtype"] == "can_use_tool" => {
                let id = v["request_id"].as_str().unwrap_or("").to_string();
                self.permissions.insert(id.clone(), self.items.len());
                self.items.push(Item::Permission {
                    request_id: id,
                    tool: v["request"]["tool_name"].as_str().unwrap_or("?").into(),
                    input: v["request"]["input"].clone(),
                    answer: None,
                });
            }
            Some("control_response") => {
                let r = &v["response"];
                if let Some(&i) = r["request_id"].as_str().and_then(|id| self.permissions.get(id))
                    && let Item::Permission { answer, .. } = &mut self.items[i] {
                        *answer = Some(r["response"]["behavior"] == "allow");
                    }
            }
            Some("result") => {
                self.partial.clear();
                // A turn that ends leaves no request open.
                for item in &mut self.items {
                    if let Item::Permission { answer: answer @ None, .. } = item { *answer = Some(false) }
                }
                let window = v["modelUsage"].as_object()
                    .and_then(|m| m.values().filter_map(|u| u["contextWindow"].as_u64()).max());
                if let Some(window) = window { self.context = Some((self.last_used, window)) }
                // An interrupt already shows as its own notice.
                let noticed = matches!(self.items.last(), Some(Item::Notice(_)));
                if (v["is_error"] == true || v["subtype"] != "success") && !noticed {
                    let why = v["result"].as_str().or(v["subtype"].as_str()).unwrap_or("error");
                    self.items.push(Item::Notice(why.to_string()));
                }
            }
            Some("paddock") if v["event"] == "restarted" => {
                self.context = None;
                self.items.push(Item::Restarted);
            }
            _ => {}
        }
    }

    fn add_user(&mut self, v: &Value) {
        if v["isSynthetic"] == true || v["isMeta"] == true { return }
        let content = &v["message"]["content"];
        if let Some(text) = content.as_str() {
            self.items.push(Item::User { text: text.into(), images: vec![] });
            return;
        }
        let (mut text, mut images) = (String::new(), vec![]);
        for block in content.as_array().into_iter().flatten() {
            match block["type"].as_str() {
                Some("text") => {
                    if !text.is_empty() { text.push('\n') }
                    text += block["text"].as_str().unwrap_or("");
                }
                Some("image") => images.extend(image(block)),
                Some("tool_result") => {
                    let Some(&i) = block["tool_use_id"].as_str().and_then(|id| self.tools.get(id)) else { continue };
                    let Item::Tool(tool) = &mut self.items[i] else { continue };
                    tool.is_error = block["is_error"] == true;
                    let mut out = String::new();
                    match &block["content"] {
                        Value::String(s) => out = s.clone(),
                        Value::Array(parts) => for p in parts {
                            match p["type"].as_str() {
                                Some("text") => out += p["text"].as_str().unwrap_or(""),
                                Some("image") => tool.images.extend(image(p)),
                                _ => {}
                            }
                        },
                        _ => {}
                    }
                    tool.result = Some(out);
                }
                _ => {}
            }
        }
        if text.starts_with("[Request interrupted") {
            self.items.push(Item::Notice("Interrupted".into()));
        } else if let Some(info) = text.strip_prefix("[paddock] ") {
            self.items.push(Item::Info(info.to_string()));
        } else if !text.is_empty() || !images.is_empty() {
            self.items.push(Item::User { text, images });
        }
    }
}

fn image(block: &Value) -> Option<Arc<Image>> {
    let src = &block["source"];
    let format = match src["media_type"].as_str()? {
        "image/png" => ImageFormat::Png,
        "image/jpeg" => ImageFormat::Jpeg,
        "image/gif" => ImageFormat::Gif,
        "image/webp" => ImageFormat::Webp,
        _ => return None,
    };
    let bytes = base64::engine::general_purpose::STANDARD.decode(src["data"].as_str()?).ok()?;
    Some(Arc::new(Image::from_bytes(format, bytes)))
}

/// A user message with images, as the stream-json line the bridge passes to claude.
pub fn image_message(text: &str, images: &[(String, Vec<u8>)]) -> String {
    let mut content: Vec<Value> = images.iter().map(|(mime, bytes)| serde_json::json!({
        "type": "image",
        "source": {"type": "base64", "media_type": mime,
            "data": base64::engine::general_purpose::STANDARD.encode(bytes)},
    })).collect();
    if !text.is_empty() { content.push(serde_json::json!({"type": "text", "text": text})) }
    serde_json::json!({"type": "user", "message": {"role": "user", "content": content}}).to_string()
}

/// The one-line gist of a tool call: its command, file or pattern.
pub fn tool_summary(name: &str, input: &Value) -> String {
    let field = |k: &str| input[k].as_str().map(String::from);
    let s = match name {
        "Bash" => field("command"),
        "Read" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit" =>
            field("file_path").map(|p| crate::store::tilde(std::path::Path::new(&p))),
        "Grep" | "Glob" => field("pattern"),
        "WebFetch" => field("url"),
        "WebSearch" => field("query"),
        "Task" | "Agent" => field("description"),
        "Skill" => field("skill"),
        _ => input.as_object().and_then(|o| o.values().find_map(|v| v.as_str().map(String::from))),
    }.unwrap_or_default();
    let line = s.lines().next().unwrap_or("").to_string();
    if line.chars().count() > 120 { line.chars().take(119).collect::<String>() + "…" } else { line }
}
