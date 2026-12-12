//! Paddock's GPUI interface, compiled for both native desktop and `wasm32-unknown-unknown`.

pub mod actions;
pub mod app;
pub mod chat_view;
pub mod client;
pub mod diff_view;
pub mod platform;
pub mod status_bar;
pub mod status_line;
pub mod terminal_view;
pub mod theme;
pub mod tool_view;

use gpui_kit::*;

gpui_kit::assets::icon_assets!(ExtraIcons, [
    GitPullRequest, GitPullRequestDraft, GitPullRequestClosed, GitMerge, CircleSlash,
    Sparkles, Brain, ShieldCheck, Columns2, Rows2, Maximize2, Minimize2, FilePen, FilePlus,
    FolderSearch, ListTodo, Wrench, Pencil
]);

/// `gpui-kit`'s icons plus the extra icons used across the sidebar, composer, pane headers, and chat.
pub struct AppAssets {
    base: gpui_kit::assets::Assets,
}

impl AppAssets {
    /// Creates an asset source. `endpoint` is the HTTP origin (e.g. `http://127.0.0.1:7420`)
    /// used on wasm32 to fetch `gpui-kit` base icons; ignored on native.
    pub fn new(endpoint: impl Into<SharedString>) -> Self {
        Self { base: gpui_kit::assets::Assets::new(endpoint) }
    }
}

impl Default for AppAssets {
    fn default() -> Self {
        Self::new("")
    }
}

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<std::borrow::Cow<'static, [u8]>>> {
        match ExtraIcons.load(path)? {
            Some(bytes) => Ok(Some(bytes)),
            None => self.base.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = self.base.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}
