//! Diff review pane: shows per-turn or full-session file changes with syntax highlighting,
//! word-level inline diff highlights, expandable unchanged context lines, and draft inline line
//! comments that send to the session's chat.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName;
use gpui_kit::base::SelectableText;
use gpui_kit::component::button::Button;
use gpui_kit::component::highlighter::HighlightTheme;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::{ActiveTheme, Icon, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use waddle_protocol::chat::Transcript;
use waddle_protocol::review::{
    self, CommentSide, DiffHunk, FileStatus, RepoSnapshot, ReviewComment, ReviewFile, TurnSummary,
};
use waddle_protocol::wire::ClientMsg;

use crate::app::Waddle;
use crate::client::Client;
use crate::{diff_view, platform, theme, tool_view, ui};

/// Viewer key used to subscribe `ReviewView` to a session's transcript independently of `ChatView`.
pub const REVIEW_VIEWER: &str = "__waddle_review__";

/// Maximum context lines expanded in one "+N more lines" click.
const MAX_EXPAND_ALL: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq)]
struct DraftTarget {
    path: String,
    display_path: String,
    line: usize,
    side: CommentSide,
    code: String,
    /// When editing an existing draft comment, its id.
    editing_id: Option<String>,
}

/// Key describing what diff is currently loaded so unchanged updates do not re-fetch.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LoadedKey {
    turn: Option<usize>,
    repos: Vec<RepoSnapshot>,
    fallback_count: usize,
    fallback_lines: usize,
}

pub struct ReviewView {
    pub session: String,
    turn: Option<usize>,
    app: WeakEntity<Waddle>,
    client: Client,
    transcript: Transcript,
    transcript_offset: u64,
    history_start: u64,
    raw: Vec<u8>,
    turns: Vec<TurnSummary>,
    files: Vec<ReviewFile>,
    loading: bool,
    diff_req_id: u64,
    loaded_key: Option<LoadedKey>,
    /// Expanded unchanged context lines cached by `(file_path, 1-based new_line_number)`.
    expanded_lines: HashMap<(String, usize), String>,
    /// In-flight `ReadReviewLines` requests: `request_id -> (file_path, start_line)`.
    pending_line_reqs: HashMap<u64, (String, usize)>,
    collapsed_files: HashSet<String>,
    focus_file: Option<String>,
    search_open: bool,
    search_input: Entity<InputState>,
    active_draft: Option<DraftTarget>,
    draft_input: Entity<TextareaState>,
    _subs: Vec<Subscription>,
}

impl Drop for ReviewView {
    fn drop(&mut self) {
        self.client.send(ClientMsg::UnsubscribeTranscript {
            session: self.session.clone(),
            agent: Some(REVIEW_VIEWER.to_string()),
        });
    }
}

impl ReviewView {
    pub fn new(
        session: String,
        turn: Option<usize>,
        focus_file: Option<String>,
        client: Client,
        app: WeakEntity<Waddle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter files…"));
        let draft_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 8)
                .placeholder("Leave a comment")
                .submit_on_enter(true)
        });
        let sub_search = cx.subscribe(&search_input, |_, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        });
        let sub_draft = cx.subscribe_in(&draft_input, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { shift: false, .. } = ev {
                this.submit_draft(window, cx);
            }
        });
        client.send(ClientMsg::SubscribeTranscript {
            session: session.clone(),
            from_offset: 0,
            agent: Some(REVIEW_VIEWER.to_string()),
        });
        Self {
            session,
            turn,
            app,
            client,
            transcript: Transcript::new(),
            transcript_offset: 0,
            history_start: 0,
            raw: Vec::new(),
            turns: Vec::new(),
            files: Vec::new(),
            loading: false,
            diff_req_id: 0,
            loaded_key: None,
            expanded_lines: HashMap::new(),
            pending_line_reqs: HashMap::new(),
            collapsed_files: HashSet::new(),
            focus_file,
            search_open: false,
            search_input,
            active_draft: None,
            draft_input,
            _subs: vec![sub_search, sub_draft],
        }
    }

    pub fn reattach(&mut self) {
        self.client.send(ClientMsg::SubscribeTranscript {
            session: self.session.clone(),
            from_offset: self.transcript_offset,
            agent: Some(REVIEW_VIEWER.to_string()),
        });
    }

    /// Updates which turn is filtered (`None` = full session) and optionally focuses one file.
    pub fn set_scope(&mut self, turn: Option<usize>, focus_file: Option<String>, cx: &mut Context<Self>) {
        if self.turn != turn {
            self.turn = turn;
            self.expanded_lines.clear();
            self.pending_line_reqs.clear();
            self.active_draft = None;
            self.loaded_key = None;
        }
        if let Some(p) = focus_file {
            self.collapsed_files.remove(&p);
            self.focus_file = Some(p);
        }
        self.sync_diff(cx);
        cx.notify();
    }

    pub fn apply_transcript_chunk(
        &mut self,
        next_offset: u64,
        reset: bool,
        start: u64,
        data: &str,
        cx: &mut Context<Self>,
    ) {
        if reset {
            self.transcript.reset();
            self.expanded_lines.clear();
            self.pending_line_reqs.clear();
            self.loaded_key = None;
        }
        if reset || self.transcript_offset == 0 {
            self.history_start = start;
            self.raw.clear();
        }
        if self.history_start > 0 {
            self.raw.extend_from_slice(data.as_bytes());
        }
        self.transcript_offset = next_offset;
        if self.transcript.feed(data.as_bytes()) || reset {
            self.turns = review::turns(&self.transcript);
            self.sync_diff(cx);
            cx.notify();
        }
    }

    pub fn apply_transcript_history(&mut self, start: u64, before: u64, data: &str, cx: &mut Context<Self>) {
        if before != self.history_start || start >= before {
            return;
        }
        let mut raw = data.as_bytes().to_vec();
        raw.append(&mut self.raw);
        self.transcript.reset();
        self.transcript.feed(&raw);
        self.history_start = start;
        self.raw = if start > 0 { raw } else { Vec::new() };
        self.turns = review::turns(&self.transcript);
        self.loaded_key = None;
        self.sync_diff(cx);
        cx.notify();
    }

    pub fn apply_review_diff(&mut self, request_id: u64, mut git_files: Vec<ReviewFile>, cx: &mut Context<Self>) {
        if request_id != self.diff_req_id {
            return;
        }
        let (repos, range) = self.scope_inputs();
        if git_files.is_empty() {
            // Snapshot trees may have been pruned or remote binary predates `waddle remote diff`.
            self.files = review::tool_review_files(&self.transcript, range, &[]);
        } else {
            let fallback = review::tool_review_files(&self.transcript, range, &repos);
            for f in fallback {
                if !git_files.iter().any(|g| g.path == f.path) {
                    git_files.push(f);
                }
            }
            self.files = git_files;
        }
        self.loading = false;
        cx.notify();
    }

    pub fn apply_review_lines(&mut self, request_id: u64, lines: Vec<String>, cx: &mut Context<Self>) {
        let Some((path, start_line)) = self.pending_line_reqs.remove(&request_id) else { return };
        for (i, line) in lines.into_iter().enumerate() {
            self.expanded_lines.insert((path.clone(), start_line + i), line);
        }
        cx.notify();
    }

    fn scope_inputs(&self) -> (Vec<RepoSnapshot>, Range<usize>) {
        if let Some(idx) = self.turn
            && let Some(t) = self.turns.iter().find(|t| t.index == idx)
        {
            return (t.repos.clone(), t.start..t.end);
        }
        (review::session_repos(&self.turns), 0..self.transcript.items.len())
    }

    fn sync_diff(&mut self, cx: &mut Context<Self>) {
        let (repos, range) = self.scope_inputs();
        let fallback = review::tool_review_files(&self.transcript, range, &repos);
        let fallback_lines: usize = fallback.iter().map(|f| f.added + f.removed).sum();
        let key = LoadedKey {
            turn: self.turn,
            repos: repos.clone(),
            fallback_count: fallback.len(),
            fallback_lines,
        };
        if self.loaded_key.as_ref() == Some(&key) {
            return;
        }
        if self.loaded_key.as_ref().is_some_and(|prev| prev.repos != key.repos) {
            self.expanded_lines.clear();
            self.pending_line_reqs.clear();
        }
        self.loaded_key = Some(key);
        if repos.is_empty() {
            self.files = fallback;
            self.loading = false;
            cx.notify();
            return;
        }
        self.loading = true;
        self.diff_req_id += 1;
        self.client.send(ClientMsg::LoadReviewDiff {
            session: self.session.clone(),
            request_id: self.diff_req_id,
            repos,
        });
        cx.notify();
    }

    fn request_expand(&mut self, file: &ReviewFile, start_line: usize, end_line: usize, cx: &mut Context<Self>) {
        if start_line == 0 || end_line < start_line {
            return;
        }
        self.diff_req_id += 1;
        let req_id = self.diff_req_id;
        self.pending_line_reqs.insert(req_id, (file.path.clone(), start_line));
        self.client.send(ClientMsg::ReadReviewLines {
            session: self.session.clone(),
            request_id: req_id,
            path: file.path.clone(),
            repo: file.repo.clone(),
            after_tree: file.after_tree.clone(),
            repo_rel: file.repo_rel.clone(),
            start_line,
            end_line,
        });
        cx.notify();
    }

    fn open_draft(
        &mut self,
        target: DraftTarget,
        initial_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_draft = Some(target);
        self.draft_input.update(cx, |s, cx| {
            s.set_value(initial_text.to_string(), window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    fn cancel_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_draft = None;
        self.draft_input.update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    fn submit_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.active_draft.clone() else { return };
        let body = self.draft_input.read(cx).value().trim().to_string();
        if body.is_empty() {
            return;
        }
        let comment = ReviewComment {
            id: target.editing_id.unwrap_or_else(platform::new_uuid),
            path: target.path,
            display_path: target.display_path,
            line: target.line,
            side: target.side,
            code: target.code,
            body,
        };
        let session = self.session.clone();
        self.app
            .update(cx, |app, cx| app.add_or_update_review_comment(&session, comment, cx))
            .ok();
        self.cancel_draft(window, cx);
    }

    fn switch_turn(&mut self, turn: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.set_scope(turn, None, cx);
        let session = self.session.clone();
        self.app
            .update(cx, |app, cx| app.open_review(&session, turn, None, window, cx))
            .ok();
    }

    fn home(&self, cx: &App) -> PathBuf {
        self.app
            .upgrade()
            .map(|a| a.read(cx).home().to_path_buf())
            .unwrap_or_else(|| PathBuf::from("/"))
    }

    fn display_path(&self, file: &ReviewFile, home: &Path) -> String {
        tool_view::short_path(&file.path, self.transcript.cwd.as_deref(), home)
    }

    fn toolbar(&self, touch: bool, cx: &mut Context<Self>) -> Div {
        let entity = cx.entity().downgrade();
        let entity_clear = entity.clone();
        let changed_turns: Vec<(usize, String, usize, usize)> = self
            .turns
            .iter()
            .filter(|t| !t.files.is_empty())
            .map(|t| {
                let (_, a, r) = t.totals();
                let label = if t.prompt.is_empty() {
                    format!("Turn {}", t.index + 1)
                } else {
                    truncate(&t.prompt, 48)
                };
                (t.index, label, a, r)
            })
            .collect();

        let current_turn = self.turn.and_then(|idx| self.turns.iter().find(|t| t.index == idx));
        let all_collapsed = !self.files.is_empty()
            && self.files.iter().all(|f| self.collapsed_files.contains(&f.path));

        let scope_control: AnyElement = if let Some(t) = current_turn {
            let prompt = if t.prompt.is_empty() {
                format!("Turn {}", t.index + 1)
            } else {
                truncate(&t.prompt, 64)
            };
            let entity_menu = entity.clone();
            let turns_for_menu = changed_turns.clone();
            let current_idx = Some(t.index);
            let badge = ui::ghost_button(Button::new("review-scope-menu"))
                .when(!touch, |b| b.xsmall())
                .when(touch, |b| b.h(theme::TOUCH_SM))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(theme::TIGHT_GAP)
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text())
                        .child("For Turn")
                        .child(Icon::new(IconName::ChevronDown).size(theme::ICON_XS).text_color(theme::faint())),
                )
                .dropdown_menu(move |mut menu, _, _| {
                    let e = entity_menu.clone();
                    menu = menu.item(
                        PopupMenuItem::new("All session changes")
                            .checked(false)
                            .on_click(move |_, window, cx| {
                                e.update(cx, |this, cx| this.switch_turn(None, window, cx)).ok();
                            }),
                    );
                    menu = menu.separator();
                    for (idx, label, a, r) in &turns_for_menu {
                        let idx = *idx;
                        let e = entity_menu.clone();
                        menu = menu.item(
                            PopupMenuItem::new(format!("{label}  +{a} -{r}"))
                                .checked(current_idx == Some(idx))
                                .on_click(move |_, window, cx| {
                                    e.update(cx, |this, cx| this.switch_turn(Some(idx), window, cx)).ok();
                                }),
                        );
                    }
                    menu
                });

            ui::glass(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(theme::TIGHT_GAP)
                    .px(theme::TIGHT_GAP)
                    .py(px(2.))
                    .child(div().flex_none().child(badge))
                    .child(div().w(px(1.)).h(rems(0.9)).bg(theme::divider()).flex_none())
                    .child(div().flex_1().min_w_0().truncate().text_xs().text_color(theme::secondary()).child(prompt))
                    .child(
                        ui::ghost_button(Button::new("review-clear-turn"))
                            .when(!touch, |b| b.xsmall())
                            .when(touch, |b| b.size(theme::TOUCH_SM))
                            .icon(Icon::new(IconName::Close).size(theme::ICON_XS).text_color(theme::faint()))
                            .tooltip("Show full session diff")
                            .on_click(move |_, window, cx| {
                                entity_clear.update(cx, |this, cx| this.switch_turn(None, window, cx)).ok();
                            }),
                    ),
                theme::RADIUS,
            )
            .into_any_element()
        } else {
            let total_files = self.files.len();
            let total_added: usize = self.files.iter().map(|f| f.added).sum();
            let total_removed: usize = self.files.iter().map(|f| f.removed).sum();
            let summary = if total_files == 0 {
                "Full session".to_string()
            } else {
                format!("Full session · {total_files} file{}", if total_files == 1 { "" } else { "s" })
            };
            let entity_menu = entity.clone();
            let turns_for_menu = changed_turns.clone();
            ui::glass_button(Button::new("review-scope-session"), cx)
                .when(!touch, |b| b.xsmall())
                .when(touch, |b| b.h(theme::TOUCH_SM))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(theme::ICON_GAP)
                        .text_xs()
                        .child(div().text_color(theme::text()).child(summary))
                        .when(total_added > 0 || total_removed > 0, |d| {
                            d.child(counts_el(total_added, total_removed))
                        })
                        .when(!changed_turns.is_empty(), |d| {
                            d.child(Icon::new(IconName::ChevronDown).size(theme::ICON_XS).text_color(theme::faint()))
                        }),
                )
                .dropdown_menu(move |mut menu, _, _| {
                    let e = entity_menu.clone();
                    menu = menu.item(
                        PopupMenuItem::new("All session changes")
                            .checked(true)
                            .on_click(move |_, window, cx| {
                                e.update(cx, |this, cx| this.switch_turn(None, window, cx)).ok();
                            }),
                    );
                    if !turns_for_menu.is_empty() {
                        menu = menu.separator();
                        for (idx, label, a, r) in &turns_for_menu {
                            let idx = *idx;
                            let e = entity_menu.clone();
                            menu = menu.item(
                                PopupMenuItem::new(format!("{label}  +{a} -{r}"))
                                    .on_click(move |_, window, cx| {
                                        e.update(cx, |this, cx| this.switch_turn(Some(idx), window, cx)).ok();
                                    }),
                            );
                        }
                    }
                    menu
                })
                .into_any_element()
        };

        div()
            .flex_none()
            .px(theme::PANEL_PAD)
            .py(theme::TIGHT_GAP)
            .border_b_1()
            .border_color(theme::divider())
            .flex()
            .items_center()
            .gap(theme::ICON_GAP)
            .child(div().flex_1().min_w_0().flex().items_center().child(scope_control))
            .child(
                ui::ghost_button(Button::new("review-search-toggle"))
                    .when(!touch, |b| b.xsmall())
                    .when(touch, |b| b.size(theme::TOUCH_SM))
                    .icon(
                        Icon::new(IconName::Search)
                            .size(theme::ICON_SM)
                            .text_color(if self.search_open { theme::primary() } else { theme::faint() }),
                    )
                    .tooltip("Filter files")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.search_open = !this.search_open;
                        if this.search_open {
                            this.search_input.update(cx, |s, cx| s.focus(window, cx));
                        } else {
                            this.search_input.update(cx, |s, cx| s.set_value("", window, cx));
                        }
                        cx.notify();
                    })),
            )
            .child(
                ui::ghost_button(Button::new("review-collapse-all"))
                    .when(!touch, |b| b.xsmall())
                    .when(touch, |b| b.size(theme::TOUCH_SM))
                    .icon(
                        Icon::new(if all_collapsed { IconName::ChevronDown } else { IconName::ChevronRight })
                            .size(theme::ICON_SM)
                            .text_color(theme::faint()),
                    )
                    .tooltip(if all_collapsed { "Expand all files" } else { "Collapse all files" })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if all_collapsed {
                            this.collapsed_files.clear();
                        } else {
                            for f in &this.files {
                                this.collapsed_files.insert(f.path.clone());
                            }
                        }
                        cx.notify();
                    })),
            )
    }

    fn comments_footer(&self, comments: &[ReviewComment], touch: bool) -> Option<Div> {
        if comments.is_empty() {
            return None;
        }
        let n = comments.len();
        let label = format!("{n} comment{}", if n == 1 { "" } else { "s" });
        let send_label = format!("Send {label}");
        let (app_clear, sess_clear) = (self.app.clone(), self.session.clone());
        let (app_send, sess_send) = (self.app.clone(), self.session.clone());

        Some(
            div()
                .flex_none()
                .px(theme::PANEL_PAD)
                .py(theme::ROW_PAD_Y)
                .border_t_1()
                .border_color(theme::divider())
                .bg(theme::surface())
                .flex()
                .items_center()
                .gap(theme::ICON_GAP)
                .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(theme::text()).child(label))
                .child(div().flex_1())
                .child(
                    ui::ghost_button(Button::new("review-clear-comments"))
                        .when(!touch, |b| b.xsmall())
                        .when(touch, |b| b.h(theme::TOUCH_SM).px(theme::ROW_PAD_X))
                        .label("Clear")
                        .on_click(move |_, _, cx| {
                            app_clear.update(cx, |app, cx| app.clear_review_comments(&sess_clear, cx)).ok();
                        }),
                )
                .child(
                    ui::text_button("review-send-comments", send_label, Some(theme::primary()), touch).on_click(
                        move |_, _, cx| {
                            app_send.update(cx, |app, cx| app.send_review_comments(&sess_send, cx)).ok();
                        },
                    ),
                ),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_file(
        &self,
        file_ix: usize,
        file: &ReviewFile,
        home: &Path,
        comments: &[ReviewComment],
        highlight: &HighlightTheme,
        touch: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let display = self.display_path(file, home);
        let (dir, name) = match display.rsplit_once('/') {
            Some((d, n)) => (Some(d.to_string()), n.to_string()),
            None => (None, display.clone()),
        };
        let collapsed = self.collapsed_files.contains(&file.path);
        let focused = self.focus_file.as_deref() == Some(file.path.as_str());
        let file_comments: Vec<&ReviewComment> = comments.iter().filter(|c| c.path == file.path).collect();
        let status_col = match file.status {
            FileStatus::Added => theme::success(),
            FileStatus::Deleted => theme::error(),
            FileStatus::Renamed => theme::info(),
            FileStatus::Modified => theme::faint(),
        };
        let path_toggle = file.path.clone();

        let header = div()
            .id(("review-file-head", file_ix))
            .min_h(if touch { theme::TOUCH } else { theme::ROW })
            .px(theme::PANEL_PAD)
            .py(theme::TIGHT_GAP)
            .flex()
            .items_center()
            .gap(theme::ICON_GAP)
            .bg(if focused { theme::card_on() } else { theme::surface() })
            .cursor_pointer()
            .hover(|s| s.bg(theme::card_hover()))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.focus_file = None;
                if !this.collapsed_files.remove(&path_toggle) {
                    this.collapsed_files.insert(path_toggle.clone());
                }
                cx.notify();
            }))
            .child(Icon::new(IconName::FileText).size(theme::ICON_SM).flex_none().text_color(status_col))
            .child(div().flex_none().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(theme::text()).child(name))
            .when_some(dir, |d, dir| {
                d.child(div().flex_1().min_w_0().truncate().text_xs().text_color(theme::faint()).child(dir))
            })
            .when(file.status != FileStatus::Modified, |d| {
                d.child(ui::pill(status_col).child(file.status.short()))
            })
            .when(!file_comments.is_empty(), |d| {
                d.child(ui::pill(theme::primary()).child(format!("{}", file_comments.len())))
            })
            .when(file.binary, |d| d.child(div().flex_none().ml_auto().text_xs().text_color(theme::faint()).child("binary")))
            .when(!file.binary, |d| d.child(div().flex_none().ml_auto().child(counts_el(file.added, file.removed))))
            .child(
                Icon::new(if collapsed { IconName::ChevronRight } else { IconName::ChevronDown })
                    .size(theme::ICON_SM)
                    .flex_none()
                    .text_color(theme::faint()),
            );

        let body = (!collapsed).then(|| self.render_file_body(file_ix, file, &display, &file_comments, highlight, touch, cx));

        div()
            .flex()
            .flex_col()
            .border_b_1()
            .border_color(theme::divider())
            .child(header)
            .children(body)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_file_body(
        &self,
        file_ix: usize,
        file: &ReviewFile,
        display_path: &str,
        file_comments: &[&ReviewComment],
        highlight: &HighlightTheme,
        touch: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        if file.binary {
            return div()
                .px(theme::CONTENT_PAD)
                .py(theme::PANEL_PAD)
                .text_xs()
                .text_color(theme::faint())
                .child("Binary file changed");
        }
        if file.hunks.is_empty() {
            return div()
                .px(theme::CONTENT_PAD)
                .py(theme::PANEL_PAD)
                .text_xs()
                .text_color(theme::faint())
                .child("No textual diff available");
        }

        let lang = diff_view::language(&file.path);
        let max_line = file
            .new_total_lines
            .unwrap_or_else(|| {
                file.hunks
                    .iter()
                    .filter_map(|h| h.new_start.map(|s| s + h.new_count()).or(h.old_start.map(|s| s + h.old_count())))
                    .max()
                    .unwrap_or(1)
            })
            .max(1);
        let num_width = max_line.to_string().len().max(2);

        let mut rows: Vec<AnyElement> = Vec::new();
        let mut row_seq = 0usize;
        let can_expand = file.status != FileStatus::Deleted;

        // Leading gap before first hunk.
        if can_expand
            && let Some(first_new) = file.hunks.first().and_then(|h| h.new_start)
            && first_new > 1
        {
            self.push_gap_rows(
                &mut rows,
                &mut row_seq,
                file_ix,
                file,
                display_path,
                1,
                first_new - 1,
                false,
                true,
                num_width,
                lang.as_deref(),
                highlight,
                file_comments,
                touch,
                cx,
            );
        }

        for (hi, hunk) in file.hunks.iter().enumerate() {
            // Middle gap between previous hunk and this hunk.
            if hi > 0 {
                let prev = &file.hunks[hi - 1];
                match (prev.new_start, hunk.new_start) {
                    (Some(ps), Some(ns)) if can_expand && ps + prev.new_count() < ns => {
                        self.push_gap_rows(
                            &mut rows,
                            &mut row_seq,
                            file_ix,
                            file,
                            display_path,
                            ps + prev.new_count(),
                            ns - 1,
                            true,
                            true,
                            num_width,
                            lang.as_deref(),
                            highlight,
                            file_comments,
                            touch,
                            cx,
                        );
                    }
                    _ => {
                        rows.push(
                            div()
                                .px(theme::PANEL_PAD)
                                .py(px(2.))
                                .text_xs()
                                .font_family(theme::font_mono())
                                .text_color(theme::faint())
                                .child("⋯")
                                .into_any_element(),
                        );
                    }
                }
            }

            let rendered = build_hunk_lines(hunk, lang.as_deref(), highlight);
            for dl in rendered {
                let id_base = file_ix * 65536 + row_seq;
                row_seq += 1;
                rows.push(self.render_diff_line(
                    id_base,
                    file,
                    display_path,
                    dl,
                    num_width,
                    file_comments,
                    touch,
                    cx,
                ));
            }
        }

        // Trailing gap after the last hunk.
        if can_expand
            && let Some(last) = file.hunks.last()
            && let (Some(ls), Some(total)) = (last.new_start, file.new_total_lines)
        {
            let after_start = ls + last.new_count();
            if after_start <= total {
                self.push_gap_rows(
                    &mut rows,
                    &mut row_seq,
                    file_ix,
                    file,
                    display_path,
                    after_start,
                    total,
                    true,
                    false,
                    num_width,
                    lang.as_deref(),
                    highlight,
                    file_comments,
                    touch,
                    cx,
                );
            }
        }

        div()
            .flex()
            .flex_col()
            .bg(theme::code())
            .py(theme::TIGHT_GAP)
            .font_family(theme::font_mono())
            .text_size(theme::code_size())
            .children(rows)
    }

    /// Emits expanded context lines and remaining hidden-line gap controls across `[start..=end]`.
    #[allow(clippy::too_many_arguments)]
    fn push_gap_rows(
        &self,
        rows: &mut Vec<AnyElement>,
        row_seq: &mut usize,
        file_ix: usize,
        file: &ReviewFile,
        display_path: &str,
        start: usize,
        end: usize,
        has_above: bool,
        has_below: bool,
        num_width: usize,
        lang: Option<&str>,
        highlight: &HighlightTheme,
        file_comments: &[&ReviewComment],
        touch: bool,
        cx: &mut Context<Self>,
    ) {
        let mut cursor = start;
        while cursor <= end {
            if self.expanded_lines.contains_key(&(file.path.clone(), cursor)) {
                // Collect a contiguous run of expanded context lines so syntax highlighting sees
                // the whole block at once.
                let run_start = cursor;
                let mut raw_lines = Vec::new();
                while cursor <= end
                    && let Some(line) = self.expanded_lines.get(&(file.path.clone(), cursor))
                {
                    raw_lines.push(line.replace('\t', "    "));
                    cursor += 1;
                }
                let highlighted = highlight_context_block(&raw_lines, lang, highlight);
                for (offset, (text, styles)) in highlighted.into_iter().enumerate() {
                    let line_no = run_start + offset;
                    let id_base = file_ix * 65536 + *row_seq;
                    *row_seq += 1;
                    let dl = RenderedLine {
                        side: CommentSide::Context,
                        line_no: Some(line_no),
                        text,
                        styles,
                    };
                    rows.push(self.render_diff_line(
                        id_base,
                        file,
                        display_path,
                        dl,
                        num_width,
                        file_comments,
                        touch,
                        cx,
                    ));
                }
            } else {
                let gap_start = cursor;
                while cursor <= end && !self.expanded_lines.contains_key(&(file.path.clone(), cursor)) {
                    cursor += 1;
                }
                let gap_end = cursor - 1;
                let count = gap_end - gap_start + 1;
                let id_base = file_ix * 65536 + *row_seq;
                *row_seq += 1;
                rows.push(self.render_gap_bar(
                    id_base,
                    file,
                    gap_start,
                    gap_end,
                    count,
                    has_above || gap_start > start,
                    has_below || gap_end < end,
                    touch,
                    cx,
                ));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_gap_bar(
        &self,
        id_base: usize,
        file: &ReviewFile,
        gap_start: usize,
        gap_end: usize,
        count: usize,
        can_down: bool,
        can_up: bool,
        touch: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let expand_all_end = gap_end.min(gap_start + MAX_EXPAND_ALL - 1);
        let all_label = if count > MAX_EXPAND_ALL {
            format!("+{MAX_EXPAND_ALL} of {count} lines")
        } else {
            format!("+{count} more line{}", if count == 1 { "" } else { "s" })
        };
        let f_all = file.clone();
        let f_down = file.clone();
        let f_up = file.clone();

        let pill = |id: (&'static str, usize), label: String| {
            ui::glass(
                div()
                    .id(id)
                    .px(theme::ROW_PAD_X)
                    .when(touch, |d| d.py(theme::TIGHT_GAP))
                    .when(!touch, |d| d.py(px(2.)))
                    .font_family(theme::font_ui())
                    .text_xs()
                    .text_color(theme::secondary())
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::glass_hover()).text_color(theme::text()))
                    .child(label),
                theme::RADIUS_SM,
            )
        };

        div()
            .my(px(2.))
            .py(px(3.))
            .border_y_1()
            .border_color(theme::divider().opacity(0.6))
            .bg(theme::pane().opacity(0.6))
            .flex()
            .items_center()
            .justify_center()
            .gap(theme::ICON_GAP)
            .when(count > 10 && can_down, |d| {
                d.child(pill(("gap-down", id_base), "+10 ↓".into()).on_click(cx.listener(move |this, _, _, cx| {
                    this.request_expand(&f_down, gap_start, (gap_start + 9).min(gap_end), cx);
                })))
            })
            .child(pill(("gap-all", id_base), all_label).on_click(cx.listener(move |this, _, _, cx| {
                this.request_expand(&f_all, gap_start, expand_all_end, cx);
            })))
            .when(count > 10 && can_up, |d| {
                let up_start = gap_end.saturating_sub(9).max(gap_start);
                d.child(pill(("gap-up", id_base), "+10 ↑".into()).on_click(cx.listener(move |this, _, _, cx| {
                    this.request_expand(&f_up, up_start, gap_end, cx);
                })))
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_diff_line(
        &self,
        id_base: usize,
        file: &ReviewFile,
        display_path: &str,
        dl: RenderedLine,
        num_width: usize,
        file_comments: &[&ReviewComment],
        touch: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (bg, stripe) = match dl.side {
            CommentSide::Removed => (Some(theme::error().opacity(0.12)), Some(theme::error())),
            CommentSide::Added => (Some(theme::success().opacity(0.12)), Some(theme::success())),
            CommentSide::Context => (None, None),
        };
        let line_no = dl.line_no;
        let gutter_text = match line_no {
            Some(n) => format!("{n:>num_width$}"),
            None => " ".repeat(num_width),
        };
        let group_name = SharedString::from(format!("rev-line-{id_base}"));
        let code_for_comment = dl.text.clone();
        let shown_text = if dl.text.is_empty() { " ".to_string() } else { dl.text };

        let add_btn = line_no.map(|ln| {
            let target = DraftTarget {
                path: file.path.clone(),
                display_path: display_path.to_string(),
                line: ln,
                side: dl.side,
                code: code_for_comment,
                editing_id: None,
            };
            div()
                .id(("add-comment", id_base))
                .absolute()
                .right(px(2.))
                .size(rems(1.1))
                .rounded(theme::RADIUS_SM)
                .bg(theme::primary())
                .text_color(theme::pane())
                .font_family(theme::font_ui())
                .text_xs()
                .font_weight(FontWeight::BOLD)
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .when(!touch, |d| d.invisible().group_hover(group_name.clone(), |s| s.visible()))
                .hover(|s| s.opacity(0.9))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_draft(target.clone(), "", window, cx);
                }))
                .child("+")
        });

        let line_row = div()
            .id(("diff-row", id_base))
            .group(group_name)
            .flex()
            .items_start()
            .when_some(bg, |d, c| d.bg(c))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .flex()
                    .items_center()
                    .pl(theme::ICON_GAP)
                    .pr(theme::ICON_GAP)
                    .text_color(theme::faint())
                    .child(gutter_text)
                    .children(add_btn),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(2.))
                    .self_stretch()
                    .mr(theme::ICON_GAP)
                    .when_some(stripe, |d, c| d.bg(c)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pr(theme::PANEL_PAD)
                    .text_color(theme::text())
                    .child(SelectableText::new(("rev-text", id_base), shown_text).highlights(dl.styles)),
            );

        let matching_comments: Vec<&ReviewComment> = match line_no {
            Some(ln) => file_comments.iter().copied().filter(|c| c.line == ln && c.side == dl.side).collect(),
            None => vec![],
        };
        let draft_here = line_no.is_some_and(|ln| {
            self.active_draft.as_ref().is_some_and(|d| d.path == file.path && d.line == ln && d.side == dl.side)
        });

        if matching_comments.is_empty() && !draft_here {
            return line_row.into_any_element();
        }

        let comment_cards = matching_comments.into_iter().enumerate().map(|(ci, c)| {
            let cid_del = c.id.clone();
            let sess_del = self.session.clone();
            let app_del = self.app.clone();
            let edit_target = DraftTarget {
                path: c.path.clone(),
                display_path: c.display_path.clone(),
                line: c.line,
                side: c.side,
                code: c.code.clone(),
                editing_id: Some(c.id.clone()),
            };
            let edit_body = c.body.clone();
            let is_being_edited = self
                .active_draft
                .as_ref()
                .and_then(|d| d.editing_id.as_deref())
                == Some(c.id.as_str());
            if is_being_edited {
                return div().into_any_element();
            }
            div()
                .px(theme::CONTENT_PAD)
                .py(theme::TIGHT_GAP)
                .font_family(theme::font_ui())
                .child(ui::card(
                    div()
                        .px(theme::PANEL_PAD)
                        .py(theme::ROW_PAD_Y)
                        .flex()
                        .flex_col()
                        .gap(theme::TIGHT_GAP)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(theme::ICON_GAP)
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme::primary())
                                        .child(format!("Line {}", c.line)),
                                )
                                .child(div().flex_1())
                                .child(
                                    ui::ghost_button(Button::new(("edit-comment", id_base * 16 + ci)))
                                        .xsmall()
                                        .icon(Icon::new(IconName::Pencil).size(theme::ICON_XS).text_color(theme::faint()))
                                        .tooltip("Edit comment")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_draft(edit_target.clone(), &edit_body, window, cx);
                                        })),
                                )
                                .child(
                                    ui::ghost_button(Button::new(("del-comment", id_base * 16 + ci)))
                                        .xsmall()
                                        .icon(Icon::new(IconName::Trash).size(theme::ICON_XS).text_color(theme::faint()))
                                        .tooltip("Delete comment")
                                        .on_click(move |_, _, cx| {
                                            app_del
                                                .update(cx, |app, cx| app.delete_review_comment(&sess_del, &cid_del, cx))
                                                .ok();
                                        }),
                                ),
                        )
                        .child(div().text_sm().text_color(theme::text()).child(c.body.clone())),
                    theme::RADIUS,
                ))
                .into_any_element()
        });

        let draft_box = draft_here.then(|| {
            let is_edit = self.active_draft.as_ref().is_some_and(|d| d.editing_id.is_some());
            let has_text = !self.draft_input.read(cx).value().trim().is_empty();
            let config = self.draft_input.read(cx).text_input_configuration();
            div()
                .px(theme::CONTENT_PAD)
                .py(theme::TIGHT_GAP)
                .font_family(theme::font_ui())
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                    if ev.keystroke.key == "escape" {
                        cx.stop_propagation();
                        this.cancel_draft(window, cx);
                    }
                }))
                .child(ui::card(
                    div()
                        .p(theme::PANEL_PAD)
                        .flex()
                        .flex_col()
                        .gap(theme::ICON_GAP)
                        .child(ui::field(Textarea::new(&self.draft_input).appearance(true), config, theme::RADIUS_SM))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_end()
                                .gap(theme::ICON_GAP)
                                .child(
                                    ui::ghost_button(Button::new("draft-cancel"))
                                        .when(!touch, |b| b.small())
                                        .when(touch, |b| b.h(theme::TOUCH_SM).px(theme::ROW_PAD_X))
                                        .label("Cancel")
                                        .on_click(cx.listener(|this, _, window, cx| this.cancel_draft(window, cx))),
                                )
                                .child(
                                    ui::text_button(
                                        "draft-submit",
                                        if is_edit { "Save" } else { "Add Comment" },
                                        Some(if has_text { theme::primary() } else { theme::selected() }),
                                        touch,
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| this.submit_draft(window, cx))),
                                ),
                        ),
                    theme::RADIUS,
                ))
        });

        div()
            .flex()
            .flex_col()
            .child(line_row)
            .children(comment_cards)
            .children(draft_box)
            .into_any_element()
    }
}

impl Render for ReviewView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let touch = platform::is_touch(cx);
        let home = self.home(cx);
        let highlight = cx.theme().highlight_theme.clone();
        let comments = self
            .app
            .upgrade()
            .map(|a| a.read(cx).review_comments(&self.session).to_vec())
            .unwrap_or_default();

        let query = self.search_input.read(cx).value().trim().to_lowercase();
        let search_bar = self.search_open.then(|| {
            let config = self.search_input.read(cx).text_input_configuration();
            div()
                .flex_none()
                .px(theme::PANEL_PAD)
                .py(theme::TIGHT_GAP)
                .border_b_1()
                .border_color(theme::divider())
                .child(ui::field(
                    Input::new(&self.search_input)
                        .appearance(true)
                        .prefix(Icon::new(IconName::Search).size(theme::ICON_SM).text_color(theme::faint())),
                    config,
                    theme::CAPSULE,
                ))
        });

        let visible_files: Vec<(usize, &ReviewFile)> = self
            .files
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                query.is_empty() || self.display_path(f, &home).to_lowercase().contains(&query)
            })
            .collect();

        let body: AnyElement = if self.loading && self.files.is_empty() {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(theme::faint())
                .child("Loading diff…")
                .into_any_element()
        } else if visible_files.is_empty() {
            let msg = if !query.is_empty() {
                "No files match filter"
            } else if self.turn.is_some() {
                "No file changes in this turn"
            } else {
                "No file changes in this session yet"
            };
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(theme::faint())
                .child(msg)
                .into_any_element()
        } else {
            let rendered_files: Vec<Div> = visible_files
                .into_iter()
                .map(|(fi, f)| self.render_file(fi, f, &home, &comments, &highlight, touch, cx))
                .collect();
            div()
                .id("review-files-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .flex()
                .flex_col()
                .children(rendered_files)
                .into_any_element()
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .child(self.toolbar(touch, cx))
            .children(search_bar)
            .child(body)
            .children(self.comments_footer(&comments, touch))
    }
}

type HighlightSpan = (Range<usize>, HighlightStyle);

struct RenderedLine {
    side: CommentSide,
    line_no: Option<usize>,
    text: String,
    styles: Vec<HighlightSpan>,
}

/// Converts a `DiffHunk` into syntax-highlighted lines with word-level inline diff highlights on
/// paired removed/added lines.
fn build_hunk_lines(hunk: &DiffHunk, lang: Option<&str>, highlight: &HighlightTheme) -> Vec<RenderedLine> {
    let (mut old_buf, mut new_buf) = (String::new(), String::new());
    let mut entries: Vec<(RenderedLine, bool, Range<usize>)> = Vec::with_capacity(hunk.lines.len());
    let mut o = hunk.old_start.unwrap_or(0);
    let mut n = hunk.new_start.unwrap_or(0);
    let has_nums = hunk.old_start.is_some() || hunk.new_start.is_some();

    for raw in &hunk.lines {
        let (sign, rest) = raw.split_at(raw.chars().next().map_or(0, char::len_utf8));
        let text = rest.replace('\t', "    ");
        let side = match sign {
            "-" => CommentSide::Removed,
            "+" => CommentSide::Added,
            _ => CommentSide::Context,
        };
        let line_no = has_nums
            .then_some(match side {
                CommentSide::Removed => o,
                CommentSide::Added | CommentSide::Context => n,
            })
            .filter(|&v| v > 0);

        let is_added = side == CommentSide::Added;
        let side_buf = if is_added { &mut new_buf } else { &mut old_buf };
        let at = side_buf.len()..side_buf.len() + text.len();
        side_buf.push_str(&text);
        side_buf.push('\n');
        if side == CommentSide::Context {
            new_buf.push_str(&text);
            new_buf.push('\n');
        }
        if side != CommentSide::Added {
            o += 1;
        }
        if side != CommentSide::Removed {
            n += 1;
        }
        entries.push((RenderedLine { side, line_no, text, styles: vec![] }, is_added, at));
    }

    if let Some(lang) = lang {
        let old_styles = diff_view::styles(lang, &old_buf, highlight);
        let new_styles = diff_view::styles(lang, &new_buf, highlight);
        for (line, added, at) in &mut entries {
            let src = if *added { &new_styles } else { &old_styles };
            line.styles = src
                .iter()
                .filter_map(|(r, s)| {
                    let (start, end) = (r.start.max(at.start), r.end.min(at.end));
                    (start < end).then(|| (start - at.start..end - at.start, *s))
                })
                .collect();
        }
    }

    let mut lines: Vec<RenderedLine> = entries.into_iter().map(|(l, _, _)| l).collect();

    // Pair consecutive removed/added runs to apply word-level inline diff highlights.
    let mut i = 0;
    while i < lines.len() {
        if lines[i].side != CommentSide::Removed {
            i += 1;
            continue;
        }
        let rem_start = i;
        while i < lines.len() && lines[i].side == CommentSide::Removed {
            i += 1;
        }
        let rem_end = i;
        let add_start = i;
        while i < lines.len() && lines[i].side == CommentSide::Added {
            i += 1;
        }
        let add_end = i;
        let pairs = (rem_end - rem_start).min(add_end - add_start);
        for k in 0..pairs {
            let (old_span, new_span) =
                review::inline_diff_spans(&lines[rem_start + k].text, &lines[add_start + k].text);
            if let Some(span) = old_span {
                let base = std::mem::take(&mut lines[rem_start + k].styles);
                lines[rem_start + k].styles =
                    diff_view::overlay_background(base, span, theme::error().opacity(0.32));
            }
            if let Some(span) = new_span {
                let base = std::mem::take(&mut lines[add_start + k].styles);
                lines[add_start + k].styles =
                    diff_view::overlay_background(base, span, theme::success().opacity(0.32));
            }
        }
    }

    lines
}

fn highlight_context_block(
    lines: &[String],
    lang: Option<&str>,
    highlight: &HighlightTheme,
) -> Vec<(String, Vec<HighlightSpan>)> {
    let Some(lang) = lang else {
        return lines.iter().cloned().map(|l| (l, vec![])).collect();
    };
    let mut buf = String::new();
    let mut ranges = Vec::with_capacity(lines.len());
    for l in lines {
        let start = buf.len();
        buf.push_str(l);
        ranges.push(start..buf.len());
        buf.push('\n');
    }
    let all = diff_view::styles(lang, &buf, highlight);
    lines
        .iter()
        .cloned()
        .zip(ranges)
        .map(|(text, at)| {
            let s = all
                .iter()
                .filter_map(|(r, st)| {
                    let (start, end) = (r.start.max(at.start), r.end.min(at.end));
                    (start < end).then(|| (start - at.start..end - at.start, *st))
                })
                .collect();
            (text, s)
        })
        .collect()
}

fn counts_el(added: usize, removed: usize) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(theme::TIGHT_GAP)
        .font_family(theme::font_mono())
        .text_xs()
        .when(added > 0, |d| d.child(div().text_color(theme::success()).child(format!("+{added}"))))
        .when(removed > 0, |d| d.child(div().text_color(theme::error()).child(format!("-{removed}"))))
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max.saturating_sub(1)).collect::<String>())
    }
}
