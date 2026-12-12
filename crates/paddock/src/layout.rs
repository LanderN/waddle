//! Disk persistence for `paddock_protocol::layout::Layout` (`layout.json`).

pub use paddock_protocol::layout::Layout;

fn path() -> std::path::PathBuf {
    crate::store::state_dir().join("layout.json")
}

pub fn load() -> Layout {
    let mut layout: Layout = std::fs::read_to_string(path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    layout.drop_duplicates();
    layout
}

pub fn save(layout: &Layout) {
    let path = path();
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::to_string_pretty(layout).unwrap()).is_ok() {
        std::fs::rename(tmp, path).ok();
    }
}
