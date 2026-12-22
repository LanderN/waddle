//! Diff review pane: shows per-turn or full-session file changes with virtualized rendering,
//! file-by-file or all-files navigation, syntax + inline word-diff highlighting, expandable
//! unchanged context lines, and draft inline line comments that send to the session's chat.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::{Disableable, SelectableText};
use gpui_kit::component::button::Button;
use gpui_kit::component::highlighter::HighlightTheme;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::scroll::Scrollbar;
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

/// Estimated height per diff row for `ListState` scrollbar sizing before rows are measured.
const ROW_HEIGHT_HINT: f32 = 22.0;

type HighlightSpan = (Range<usize>, HighlightStyle);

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
    turn: Option<String>,
    repos: Vec<RepoSnapshot>,
    tool_files: usize,
    tool_lines: usize,
}

/// Signature of all inputs that affect `ReviewView::rows`; when unchanged, scrolling and hover
/// re-renders do zero row rebuilding and zero syntax highlighting.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RowsSig {
    data_epoch: u64,
    single_file_mode: bool,
    selected_file: Option<String>,
    query: String,
    comments_hash: u64,
    active_draft: Option<DraftTarget>,
    highlight_ptr: usize,
}

/// One virtualized row inside `ReviewView`'s `ListState`.
enum ReviewRow {
    FileHeader {
        file_ix: usize,
        path: String,
        name: String,
        dir: Option<String>,
        status: FileStatus,
        added: usize,
        removed: usize,
        binary: bool,
        comment_count: usize,
        collapsed: bool,
    },
    Notice {
        text: &'static str,
    },
    Separator,
    GapBar {
        id_base: usize,
        file_ix: usize,
        gap_start: usize,
        gap_end: usize,
        count: usize,
        can_down: bool,
        can_up: bool,
    },
    DiffLine {
        id_base: usize,
        path: String,
        display_path: String,
        side: CommentSide,
        line_no: Option<usize>,
        text: String,
        styles: Rc<Vec<HighlightSpan>>,
        num_width: usize,
    },
    CommentCard {
        id_base: usize,
        comment: ReviewComment,
    },
    DraftBox {
        is_edit: bool,
    },
}

pub struct ReviewView {
    pub session: String,
    /// The turn shown, by `TurnSummary::id`, or the full session.
    turn: Option<String>,
    app: WeakEntity<Waddle>,
    client: Client,
    transcript: Transcript,
    transcript_offset: u64,
    /// Where the loaded lines start; the pages before it load until this is 0, so that the pane
    /// has every turn.
    history_start: u64,
    /// The loaded lines while pages before them are missing, last page first.
    raw: Vec<Vec<u8>>,
    turns: Vec<TurnSummary>,
    files: Vec<ReviewFile>,
    loading: bool,
    diff_req_id: u64,
    line_req_id: u64,
    loaded_key: Option<LoadedKey>,
    /// Expanded unchanged context lines cached by `(file_path, 1-based new_line_number)`.
    expanded_lines: HashMap<(String, usize), String>,
    /// In-flight `ReadReviewLines` requests: `request_id -> (file_path, start_line)`.
    pending_line_reqs: HashMap<u64, (String, usize)>,
    collapsed_files: HashSet<String>,
    /// File-by-file mode (true by default) vs stacked all-files mode.
    single_file_mode: bool,
    /// Selected file path in single-file mode (falls back to first visible file if absent).
    selected_file: Option<String>,
    search_open: bool,
    search_input: Entity<InputState>,
    active_draft: Option<DraftTarget>,
    draft_input: Entity<TextareaState>,
    /// Bumped whenever `files`, `collapsed_files`, or `expanded_lines` changes.
    data_epoch: u64,
    /// Reset scroll to top on next row rebuild (file/turn/mode/filter change).
    reset_scroll: bool,
    /// Reveal this row index after the next row rebuild (e.g. newly opened inline draft).
    reveal_draft: bool,
    rows_sig: Option<RowsSig>,
    rows: Vec<ReviewRow>,
    list_state: ListState,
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
        turn: Option<String>,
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
        let sub_search = cx.subscribe(&search_input, |this: &mut Self, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.reset_scroll = true;
                cx.notify();
            }
        });
        let sub_draft = cx.subscribe_in(&draft_input, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
            match ev {
                InputEvent::PressEnter { shift: false, .. } => this.submit_draft(window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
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
            line_req_id: 0,
            loaded_key: None,
            expanded_lines: HashMap::new(),
            pending_line_reqs: HashMap::new(),
            collapsed_files: HashSet::new(),
            single_file_mode: true,
            selected_file: focus_file,
            search_open: false,
            search_input,
            active_draft: None,
            draft_input,
            data_epoch: 0,
            reset_scroll: true,
            reveal_draft: false,
            rows_sig: None,
            rows: Vec::new(),
            list_state: ListState::new(0, ListAlignment::Top, px(300.)),
            _subs: vec![sub_search, sub_draft],
        }
    }

    pub fn reattach(&mut self) {
        self.client.send(ClientMsg::SubscribeTranscript {
            session: self.session.clone(),
            from_offset: self.transcript_offset,
            agent: Some(REVIEW_VIEWER.to_string()),
        });
        // A page asked for before the connection dropped won't come.
        self.request_history();
    }

    fn request_history(&self) {
        if self.history_start == 0 { return }
        self.client.send(ClientMsg::LoadTranscriptHistory {
            session: self.session.clone(),
            before: self.history_start,
            agent: Some(REVIEW_VIEWER.to_string()),
        });
    }

    /// Updates which turn is filtered (`None` = full session) and optionally selects one file.
    pub fn set_scope(&mut self, turn: Option<String>, focus_file: Option<String>, cx: &mut Context<Self>) {
        if self.turn != turn {
            self.turn = turn;
            self.expanded_lines.clear();
            self.pending_line_reqs.clear();
            self.active_draft = None;
            self.loaded_key = None;
            self.reset_scroll = true;
            self.data_epoch += 1;
        }
        if let Some(p) = focus_file {
            self.collapsed_files.remove(&p);
            self.selected_file = Some(p);
            self.single_file_mode = true;
            self.reset_scroll = true;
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
            self.reset_scroll = true;
            self.data_epoch += 1;
        }
        if reset || self.transcript_offset == 0 {
            self.history_start = start;
            self.raw = vec![vec![]];
            self.request_history();
        }
        if self.history_start > 0 {
            self.raw[0].extend_from_slice(data.as_bytes());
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
        self.raw.push(data.as_bytes().to_vec());
        self.history_start = start;
        if start > 0 {
            self.request_history();
            return;
        }
        self.transcript.reset();
        self.transcript.feed(&std::mem::take(&mut self.raw).into_iter().rev().flatten().collect::<Vec<u8>>());
        self.turns = review::turns(&self.transcript);
        self.sync_diff(cx);
        cx.notify();
    }

    pub fn apply_review_diff(&mut self, request_id: u64, git_files: Vec<ReviewFile>, cx: &mut Context<Self>) {
        if request_id != self.diff_req_id {
            return;
        }
        let trees = |files: &[ReviewFile]| -> Vec<_> {
            files.iter().filter_map(|f| Some((f.path.clone(), f.after_tree.clone()?))).collect()
        };
        // Context lines read from the old trees, also while this diff loaded, don't fit the new ones.
        if trees(&self.files) != trees(&git_files) {
            self.expanded_lines.clear();
            self.pending_line_reqs.clear();
        }
        let (_, range) = self.scope_inputs();
        self.files = review::merge_files(git_files, review::tool_review_files(&self.transcript, range));
        self.loading = false;
        self.data_epoch += 1;
        cx.notify();
    }

    pub fn apply_review_lines(&mut self, request_id: u64, lines: Vec<String>, cx: &mut Context<Self>) {
        let Some((path, start_line)) = self.pending_line_reqs.remove(&request_id) else { return };
        for (i, line) in lines.into_iter().enumerate() {
            self.expanded_lines.insert((path.clone(), start_line + i), line);
        }
        self.data_epoch += 1;
        cx.notify();
    }

    fn current_turn(&self) -> Option<&TurnSummary> {
        review::find_turn(&self.transcript, &self.turns, self.turn.as_deref()?)
    }

    /// Whether the scope's first lines are in a page not loaded yet.
    fn scope_cut(&self) -> bool {
        self.history_start > 0 && self.current_turn().is_none_or(|t| t.start == 0)
    }

    fn scope_inputs(&self) -> (Vec<RepoSnapshot>, Range<usize>) {
        if let Some(t) = self.current_turn() {
            return (t.repos.clone(), t.start..t.end);
        }
        (review::session_repos(&self.turns), 0..self.transcript.items.len())
    }

    fn sync_diff(&mut self, cx: &mut Context<Self>) {
        if self.scope_cut() {
            self.files.clear();
            self.loading = true;
            self.diff_req_id += 1;
            self.data_epoch += 1;
            cx.notify();
            return;
        }
        let (repos, range) = self.scope_inputs();
        let tools = review::tool_review_files(&self.transcript, range);
        let key = LoadedKey {
            turn: self.turn.clone(),
            repos: repos.clone(),
            tool_files: tools.len(),
            tool_lines: tools.iter().map(|f| f.added + f.removed).sum(),
        };
        if self.loaded_key.as_ref() == Some(&key) {
            return;
        }
        // Without a snapshot, context lines come from the file as it is on disk.
        if repos.is_empty() {
            self.expanded_lines.clear();
            self.pending_line_reqs.clear();
        }
        // Only the tool calls changed: git's files, loaded or on their way, still hold.
        let same_repos = self.loaded_key.as_ref().is_some_and(|prev| prev.turn == key.turn && prev.repos == key.repos);
        self.loaded_key = Some(key);
        if !same_repos { self.diff_req_id += 1 }
        if repos.is_empty() || same_repos {
            let git = if same_repos { std::mem::take(&mut self.files).into_iter().filter(|f| f.repo.is_some()).collect() } else { vec![] };
            self.files = review::merge_files(git, tools);
            self.loading &= same_repos;
            self.data_epoch += 1;
            cx.notify();
            return;
        }
        self.loading = true;
        self.client.send(ClientMsg::LoadReviewDiff {
            session: self.session.clone(),
            request_id: self.diff_req_id,
            repos,
        });
        cx.notify();
    }

    fn request_expand(&mut self, file_ix: usize, start_line: usize, end_line: usize, cx: &mut Context<Self>) {
        let Some(file) = self.files.get(file_ix) else { return };
        if start_line == 0 || end_line < start_line {
            return;
        }
        self.line_req_id += 1;
        let req_id = self.line_req_id;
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
        self.reveal_draft = true;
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

    fn switch_turn(&mut self, turn: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let (app, session) = (self.app.clone(), self.session.clone());
        // Deferred: it updates this view, which is being updated here.
        window.defer(cx, move |window, cx| {
            app.update(cx, |app, cx| app.open_review(&session, turn, None, window, cx)).ok();
        });
    }

    fn select_file(&mut self, path: String, cx: &mut Context<Self>) {
        self.selected_file = Some(path);
        self.single_file_mode = true;
        self.reset_scroll = true;
        cx.notify();
    }

    fn set_all_files_mode(&mut self, all: bool, cx: &mut Context<Self>) {
        self.single_file_mode = !all;
        self.reset_scroll = true;
        cx.notify();
    }

    fn step_file(&mut self, delta: isize, home: &Path, query: &str, cx: &mut Context<Self>) {
        let visible = self.visible_indices(home, query);
        if visible.is_empty() {
            return;
        }
        let cur = self.resolved_selected_pos(&visible);
        let next = (cur as isize + delta).clamp(0, visible.len() as isize - 1) as usize;
        if next != cur || !self.single_file_mode {
            self.selected_file = Some(self.files[visible[next]].path.clone());
            self.single_file_mode = true;
            self.reset_scroll = true;
            cx.notify();
        }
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

    fn visible_indices(&self, home: &Path, query: &str) -> Vec<usize> {
        self.files
            .iter()
            .enumerate()
            .filter(|(_, f)| query.is_empty() || self.display_path(f, home).to_lowercase().contains(query))
            .map(|(i, _)| i)
            .collect()
    }

    fn resolved_selected_pos(&self, visible: &[usize]) -> usize {
        self.selected_file
            .as_deref()
            .and_then(|sel| visible.iter().position(|&fi| self.files[fi].path == sel))
            .unwrap_or(0)
    }

    /// Rebuilds the flattened virtualized `self.rows` only when the inputs signature changed.
    fn ensure_rows(
        &mut self,
        visible: &[usize],
        home: &Path,
        query: &str,
        comments: &[ReviewComment],
        highlight: &HighlightTheme,
    ) {
        let resolved_selected = if self.single_file_mode && !visible.is_empty() {
            let pos = self.resolved_selected_pos(visible);
            Some(self.files[visible[pos]].path.clone())
        } else {
            None
        };
        let sig = RowsSig {
            data_epoch: self.data_epoch,
            single_file_mode: self.single_file_mode,
            selected_file: resolved_selected.clone(),
            query: query.to_string(),
            comments_hash: hash_comments(comments),
            active_draft: self.active_draft.clone(),
            highlight_ptr: highlight as *const HighlightTheme as usize,
        };
        if self.rows_sig.as_ref() == Some(&sig) {
            return;
        }
        self.rows_sig = Some(sig);

        let files_to_render: Vec<usize> = if self.single_file_mode {
            visible
                .get(self.resolved_selected_pos(visible))
                .copied()
                .into_iter()
                .collect()
        } else {
            visible.to_vec()
        };

        let mut rows = Vec::new();
        let mut draft_row_ix = None;
        let show_headers = !self.single_file_mode;

        for &file_ix in &files_to_render {
            let file = &self.files[file_ix];
            let display = self.display_path(file, home);
            let file_comments: Vec<&ReviewComment> =
                comments.iter().filter(|c| c.path == file.path).collect();
            let collapsed = show_headers && self.collapsed_files.contains(&file.path);

            if show_headers {
                let (dir, name) = match display.rsplit_once('/') {
                    Some((d, n)) => (Some(d.to_string()), n.to_string()),
                    None => (None, display.clone()),
                };
                rows.push(ReviewRow::FileHeader {
                    file_ix,
                    path: file.path.clone(),
                    name,
                    dir,
                    status: file.status,
                    added: file.added,
                    removed: file.removed,
                    binary: file.binary,
                    comment_count: file_comments.len(),
                    collapsed,
                });
            }
            if collapsed {
                continue;
            }
            self.push_file_rows(
                &mut rows,
                &mut draft_row_ix,
                file_ix,
                file,
                &display,
                &file_comments,
                highlight,
            );
        }

        let new_len = rows.len();
        self.rows = rows;
        let reset = std::mem::take(&mut self.reset_scroll);
        let reveal = std::mem::take(&mut self.reveal_draft);
        if reset {
            self.list_state.reset_with_uniform_height(new_len, px(ROW_HEIGHT_HINT));
        } else {
            let anchor = self.list_state.logical_scroll_top();
            self.list_state.reset_with_uniform_height(new_len, px(ROW_HEIGHT_HINT));
            if new_len > 0 {
                let clamped = ListOffset {
                    item_ix: anchor.item_ix.min(new_len - 1),
                    offset_in_item: anchor.offset_in_item,
                };
                self.list_state.scroll_to(clamped);
            }
        }
        if reveal && let Some(ix) = draft_row_ix {
            self.list_state.scroll_to_reveal_item(ix);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_file_rows(
        &self,
        rows: &mut Vec<ReviewRow>,
        draft_row_ix: &mut Option<usize>,
        file_ix: usize,
        file: &ReviewFile,
        display_path: &str,
        file_comments: &[&ReviewComment],
        highlight: &HighlightTheme,
    ) {
        if file.binary {
            rows.push(ReviewRow::Notice { text: "Binary file changed" });
            return;
        }
        if file.hunks.is_empty() {
            rows.push(ReviewRow::Notice { text: "No textual diff available" });
            return;
        }

        let lang = diff_view::language(&file.path);
        let max_line = file
            .new_total_lines
            .unwrap_or_else(|| {
                file.hunks
                    .iter()
                    .filter_map(|h| {
                        h.new_start
                            .map(|s| s + h.new_count())
                            .or(h.old_start.map(|s| s + h.old_count()))
                    })
                    .max()
                    .unwrap_or(1)
            })
            .max(1);
        let num_width = max_line.to_string().len().max(2);

        let mut row_seq = 0usize;
        let can_expand = file.status != FileStatus::Deleted;

        if can_expand
            && let Some(first_new) = file.hunks.first().and_then(|h| h.new_start)
            && first_new > 1
        {
            self.push_gap_rows(
                rows,
                draft_row_ix,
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
            );
        }

        for (hi, hunk) in file.hunks.iter().enumerate() {
            if hi > 0 {
                let prev = &file.hunks[hi - 1];
                match (prev.new_start, hunk.new_start) {
                    (Some(ps), Some(ns)) if can_expand && ps + prev.new_count() < ns => {
                        self.push_gap_rows(
                            rows,
                            draft_row_ix,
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
                        );
                    }
                    _ => rows.push(ReviewRow::Separator),
                }
            }

            let rendered = build_hunk_lines(hunk, lang.as_deref(), highlight);
            for dl in rendered {
                let id_base = file_ix * 65536 + row_seq;
                row_seq += 1;
                self.push_diff_line_rows(
                    rows,
                    draft_row_ix,
                    id_base,
                    file,
                    display_path,
                    dl,
                    num_width,
                    file_comments,
                );
            }
        }

        if can_expand
            && let Some(last) = file.hunks.last()
            && let (Some(ls), Some(total)) = (last.new_start, file.new_total_lines)
        {
            let after_start = ls + last.new_count();
            if after_start <= total {
                self.push_gap_rows(
                    rows,
                    draft_row_ix,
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
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_gap_rows(
        &self,
        rows: &mut Vec<ReviewRow>,
        draft_row_ix: &mut Option<usize>,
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
    ) {
        let mut cursor = start;
        while cursor <= end {
            if self.expanded_lines.contains_key(&(file.path.clone(), cursor)) {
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
                        styles: Rc::new(styles),
                    };
                    self.push_diff_line_rows(
                        rows,
                        draft_row_ix,
                        id_base,
                        file,
                        display_path,
                        dl,
                        num_width,
                        file_comments,
                    );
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
                rows.push(ReviewRow::GapBar {
                    id_base,
                    file_ix,
                    gap_start,
                    gap_end,
                    count,
                    can_down: has_above || gap_start > start,
                    can_up: has_below || gap_end < end,
                });
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_diff_line_rows(
        &self,
        rows: &mut Vec<ReviewRow>,
        draft_row_ix: &mut Option<usize>,
        id_base: usize,
        file: &ReviewFile,
        display_path: &str,
        dl: RenderedLine,
        num_width: usize,
        file_comments: &[&ReviewComment],
    ) {
        let line_no = dl.line_no;
        let side = dl.side;
        rows.push(ReviewRow::DiffLine {
            id_base,
            path: file.path.clone(),
            display_path: display_path.to_string(),
            side,
            line_no,
            text: dl.text,
            styles: dl.styles,
            num_width,
        });

        let Some(ln) = line_no else { return };
        let editing_id = self.active_draft.as_ref().and_then(|d| d.editing_id.as_deref());
        for (ci, c) in file_comments
            .iter()
            .copied()
            .filter(|c| c.line == ln && c.side == side)
            .enumerate()
        {
            if editing_id == Some(c.id.as_str()) {
                continue;
            }
            rows.push(ReviewRow::CommentCard {
                id_base: id_base * 16 + ci,
                comment: c.clone(),
            });
        }

        if let Some(draft) = &self.active_draft
            && draft.path == file.path
            && draft.line == ln
            && draft.side == side
        {
            *draft_row_ix = Some(rows.len());
            rows.push(ReviewRow::DraftBox { is_edit: draft.editing_id.is_some() });
        }
    }

    fn render_row(&self, ix: usize, touch: bool, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.rows.get(ix) else { return div().into_any_element() };
        match row {
            ReviewRow::FileHeader {
                file_ix,
                path,
                name,
                dir,
                status,
                added,
                removed,
                binary,
                comment_count,
                collapsed,
            } => {
                let status_col = status_color(*status);
                let path_toggle = path.clone();
                div()
                    .id(("review-file-head", *file_ix))
                    .min_h(if touch { theme::TOUCH } else { theme::ROW })
                    .px(theme::PANEL_PAD)
                    .py(theme::TIGHT_GAP)
                    .border_y_1()
                    .border_color(theme::divider())
                    .flex()
                    .items_center()
                    .gap(theme::ICON_GAP)
                    .bg(theme::surface())
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::card_hover()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.collapsed_files.remove(&path_toggle) {
                            this.collapsed_files.insert(path_toggle.clone());
                        }
                        this.data_epoch += 1;
                        cx.notify();
                    }))
                    .child(Icon::new(IconName::FileText).size(theme::ICON_SM).flex_none().text_color(status_col))
                    .child(
                        div()
                            .flex_none()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(name.clone()),
                    )
                    .when_some(dir.clone(), |d, dir| {
                        d.child(div().flex_1().min_w_0().truncate().text_xs().text_color(theme::faint()).child(dir))
                    })
                    .when(*status != FileStatus::Modified, |d| {
                        d.child(ui::pill(status_col).child(status.short()))
                    })
                    .when(*comment_count > 0, |d| {
                        d.child(ui::pill(theme::primary()).child(format!("{comment_count}")))
                    })
                    .when(*binary, |d| {
                        d.child(div().flex_none().ml_auto().text_xs().text_color(theme::faint()).child("binary"))
                    })
                    .when(!*binary, |d| {
                        d.child(div().flex_none().ml_auto().child(counts_el(*added, *removed)))
                    })
                    .child(
                        Icon::new(if *collapsed { IconName::ChevronRight } else { IconName::ChevronDown })
                            .size(theme::ICON_SM)
                            .flex_none()
                            .text_color(theme::faint()),
                    )
                    .into_any_element()
            }
            ReviewRow::Notice { text } => div()
                .px(theme::CONTENT_PAD)
                .py(theme::PANEL_PAD)
                .text_xs()
                .text_color(theme::faint())
                .child(*text)
                .into_any_element(),
            ReviewRow::Separator => div()
                .px(theme::PANEL_PAD)
                .py(px(2.))
                .text_xs()
                .font_family(theme::font_mono())
                .text_color(theme::faint())
                .child("⋯")
                .into_any_element(),
            ReviewRow::GapBar { id_base, file_ix, gap_start, gap_end, count, can_down, can_up } => {
                let (id_base, file_ix, gap_start, gap_end, count) =
                    (*id_base, *file_ix, *gap_start, *gap_end, *count);
                let expand_all_end = gap_end.min(gap_start + MAX_EXPAND_ALL - 1);
                let all_label = if count > MAX_EXPAND_ALL {
                    format!("+{MAX_EXPAND_ALL} of {count} lines")
                } else {
                    format!("+{count} more line{}", if count == 1 { "" } else { "s" })
                };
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
                    .when(count > 10 && *can_down, |d| {
                        d.child(pill(("gap-down", id_base), "+10 ↓".into()).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.request_expand(file_ix, gap_start, (gap_start + 9).min(gap_end), cx);
                            },
                        )))
                    })
                    .child(pill(("gap-all", id_base), all_label).on_click(cx.listener(move |this, _, _, cx| {
                        this.request_expand(file_ix, gap_start, expand_all_end, cx);
                    })))
                    .when(count > 10 && *can_up, |d| {
                        let up_start = gap_end.saturating_sub(9).max(gap_start);
                        d.child(pill(("gap-up", id_base), "+10 ↑".into()).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.request_expand(file_ix, up_start, gap_end, cx);
                            },
                        )))
                    })
                    .into_any_element()
            }
            ReviewRow::DiffLine { id_base, path, display_path, side, line_no, text, styles, num_width } => {
                let (bg, stripe) = match side {
                    CommentSide::Removed => (Some(theme::error().opacity(0.12)), Some(theme::error())),
                    CommentSide::Added => (Some(theme::success().opacity(0.12)), Some(theme::success())),
                    CommentSide::Context => (None, None),
                };
                let gutter_text = match line_no {
                    Some(n) => format!("{n:>num_width$}"),
                    None => " ".repeat(*num_width),
                };
                let id_base = *id_base;
                let group_name = SharedString::from(format!("rev-line-{id_base}"));
                let shown_text = if text.is_empty() { " ".to_string() } else { text.clone() };
                let add_btn = line_no.map(|ln| {
                    let target = DraftTarget {
                        path: path.clone(),
                        display_path: display_path.clone(),
                        line: ln,
                        side: *side,
                        code: text.clone(),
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
                div()
                    .id(("diff-row", id_base))
                    .group(group_name)
                    .font_family(theme::font_mono())
                    .text_size(theme::code_size())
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
                            .child(SelectableText::new(("rev-text", id_base), shown_text).highlights((**styles).clone())),
                    )
                    .into_any_element()
            }
            ReviewRow::CommentCard { id_base, comment } => {
                let id_base = *id_base;
                let cid_del = comment.id.clone();
                let sess_del = self.session.clone();
                let app_del = self.app.clone();
                let edit_target = DraftTarget {
                    path: comment.path.clone(),
                    display_path: comment.display_path.clone(),
                    line: comment.line,
                    side: comment.side,
                    code: comment.code.clone(),
                    editing_id: Some(comment.id.clone()),
                };
                let edit_body = comment.body.clone();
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
                                            .child(format!("Line {}", comment.line)),
                                    )
                                    .child(div().flex_1())
                                    .child(
                                        ui::ghost_button(Button::new(("edit-comment", id_base)))
                                            .xsmall()
                                            .icon(
                                                Icon::new(IconName::Pencil)
                                                    .size(theme::ICON_XS)
                                                    .text_color(theme::faint()),
                                            )
                                            .tooltip("Edit comment")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.open_draft(edit_target.clone(), &edit_body, window, cx);
                                            })),
                                    )
                                    .child(
                                        ui::ghost_button(Button::new(("del-comment", id_base)))
                                            .xsmall()
                                            .icon(
                                                Icon::new(IconName::Trash)
                                                    .size(theme::ICON_XS)
                                                    .text_color(theme::faint()),
                                            )
                                            .tooltip("Delete comment")
                                            .on_click(move |_, _, cx| {
                                                app_del
                                                    .update(cx, |app, cx| {
                                                        app.delete_review_comment(&sess_del, &cid_del, cx)
                                                    })
                                                    .ok();
                                            }),
                                    ),
                            )
                            .child(div().text_sm().text_color(theme::text()).child(comment.body.clone())),
                        theme::RADIUS,
                    ))
                    .into_any_element()
            }
            ReviewRow::DraftBox { is_edit } => {
                let is_edit = *is_edit;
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
                    .into_any_element()
            }
        }
    }

    fn toolbar(&self, touch: bool, cx: &mut Context<Self>) -> Div {
        let entity = cx.entity().downgrade();
        let entity_clear = entity.clone();
        let changed_turns: Vec<(String, String, usize, usize)> = self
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
                (t.id.clone(), label, a, r)
            })
            .collect();

        let current_turn = self.current_turn();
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
            let current_id = t.id.clone();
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
                    for (id, label, a, r) in &turns_for_menu {
                        let id = id.clone();
                        let e = entity_menu.clone();
                        menu = menu.item(
                            PopupMenuItem::new(format!("{label}  +{a} -{r}"))
                                .checked(current_id == id)
                                .on_click(move |_, window, cx| {
                                    e.update(cx, |this, cx| this.switch_turn(Some(id.clone()), window, cx)).ok();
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
                        for (id, label, a, r) in &turns_for_menu {
                            let id = id.clone();
                            let e = entity_menu.clone();
                            menu = menu.item(
                                PopupMenuItem::new(format!("{label}  +{a} -{r}"))
                                    .on_click(move |_, window, cx| {
                                        e.update(cx, |this, cx| this.switch_turn(Some(id.clone()), window, cx)).ok();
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
                            this.reset_scroll = true;
                        }
                        cx.notify();
                    })),
            )
            .when(!self.single_file_mode, |d| {
                d.child(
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
                            this.data_epoch += 1;
                            cx.notify();
                        })),
                )
            })
    }

    /// File-by-file navigation bar (`<` `>` file dropdown + `All` / `1 file` toggle).
    fn file_nav_bar(
        &self,
        visible: &[usize],
        home: &Path,
        query: &str,
        comments: &[ReviewComment],
        touch: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if visible.is_empty() {
            return None;
        }
        let pos = self.resolved_selected_pos(visible);
        let active_file = &self.files[visible[pos]];
        let single = self.single_file_mode;
        let many = visible.len() > 1;

        let menu_items: Vec<(String, String, bool)> = visible
            .iter()
            .map(|&fi| {
                let f = &self.files[fi];
                let disp = self.display_path(f, home);
                let c_count = comments.iter().filter(|c| c.path == f.path).count();
                let stats = if f.binary {
                    "binary".to_string()
                } else {
                    format!("+{} -{}", f.added, f.removed)
                };
                let c_part = if c_count > 0 { format!(" · {c_count}c") } else { String::new() };
                let label = format!("[{}] {}  {}{}", f.status.short(), disp, stats, c_part);
                let checked = single && f.path == active_file.path;
                (f.path.clone(), label, checked)
            })
            .collect();

        let entity_menu = cx.entity().downgrade();
        let all_count = visible.len();
        let all_checked = !single;

        let trigger_body: Div = if single {
            let disp = self.display_path(active_file, home);
            let (dir, name) = match disp.rsplit_once('/') {
                Some((d, n)) => (Some(d.to_string()), n.to_string()),
                None => (None, disp),
            };
            let status_col = status_color(active_file.status);
            let c_count = comments.iter().filter(|c| c.path == active_file.path).count();
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap(theme::ICON_GAP)
                .child(Icon::new(IconName::FileText).size(theme::ICON_SM).flex_none().text_color(status_col))
                .child(div().flex_none().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(theme::text()).child(name))
                .when_some(dir, |d, dir| {
                    d.child(div().flex_1().min_w_0().truncate().text_xs().text_color(theme::faint()).child(dir))
                })
                .when(active_file.status != FileStatus::Modified, |d| {
                    d.child(ui::pill(status_col).child(active_file.status.short()))
                })
                .when(c_count > 0, |d| d.child(ui::pill(theme::primary()).child(format!("{c_count}"))))
                .when(active_file.binary, |d| {
                    d.child(div().flex_none().ml_auto().text_xs().text_color(theme::faint()).child("binary"))
                })
                .when(!active_file.binary, |d| {
                    d.child(div().flex_none().ml_auto().child(counts_el(active_file.added, active_file.removed)))
                })
                .when(many, |d| {
                    d.child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(theme::faint())
                            .child(format!("{}/{}", pos + 1, visible.len())),
                    )
                })
                .when(many, |d| {
                    d.child(Icon::new(IconName::ChevronDown).size(theme::ICON_XS).flex_none().text_color(theme::faint()))
                })
        } else {
            let total_added: usize = visible.iter().map(|&fi| self.files[fi].added).sum();
            let total_removed: usize = visible.iter().map(|&fi| self.files[fi].removed).sum();
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap(theme::ICON_GAP)
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text())
                        .child(format!("All {} files", visible.len())),
                )
                .child(div().ml_auto().child(counts_el(total_added, total_removed)))
                .child(Icon::new(IconName::ChevronDown).size(theme::ICON_XS).flex_none().text_color(theme::faint()))
        };

        let picker = ui::ghost_button(Button::new("review-file-picker"))
            .w_full()
            .h(if touch { theme::TOUCH_SM } else { theme::ROW })
            .px(theme::TIGHT_GAP)
            .child(trigger_body)
            .dropdown_menu(move |mut menu, _, _| {
                if all_count > 1 {
                    let e = entity_menu.clone();
                    menu = menu.item(
                        PopupMenuItem::new(format!("All files ({all_count})"))
                            .checked(all_checked)
                            .on_click(move |_, _, cx| {
                                e.update(cx, |this, cx| this.set_all_files_mode(true, cx)).ok();
                            }),
                    );
                    menu = menu.separator();
                }
                for (path, label, checked) in &menu_items {
                    let path = path.clone();
                    let e = entity_menu.clone();
                    menu = menu.item(PopupMenuItem::new(label.clone()).checked(*checked).on_click(
                        move |_, _, cx| {
                            e.update(cx, |this, cx| this.select_file(path.clone(), cx)).ok();
                        },
                    ));
                }
                menu
            });

        let home_prev = home.to_path_buf();
        let query_prev = query.to_string();
        let home_next = home.to_path_buf();
        let query_next = query.to_string();

        Some(
            div()
                .flex_none()
                .px(theme::TIGHT_GAP)
                .py(px(2.))
                .border_b_1()
                .border_color(theme::divider())
                .bg(theme::surface())
                .flex()
                .items_center()
                .gap(theme::ROW_GAP)
                .when(single && many, |d| {
                    d.child(
                        ui::ghost_button(Button::new("review-prev-file"))
                            .when(!touch, |b| b.xsmall())
                            .when(touch, |b| b.size(theme::TOUCH_SM))
                            .disabled(pos == 0)
                            .icon(Icon::new(IconName::ChevronLeft).size(theme::ICON_SM).text_color(theme::faint()))
                            .tooltip("Previous file")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.step_file(-1, &home_prev, &query_prev, cx);
                            })),
                    )
                    .child(
                        ui::ghost_button(Button::new("review-next-file"))
                            .when(!touch, |b| b.xsmall())
                            .when(touch, |b| b.size(theme::TOUCH_SM))
                            .disabled(pos + 1 >= visible.len())
                            .icon(Icon::new(IconName::ChevronRight).size(theme::ICON_SM).text_color(theme::faint()))
                            .tooltip("Next file")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.step_file(1, &home_next, &query_next, cx);
                            })),
                    )
                })
                .child(div().flex_1().min_w_0().child(picker))
                .when(many, |d| {
                    d.child(
                        ui::ghost_button(Button::new("review-toggle-all-files"))
                            .when(!touch, |b| b.xsmall())
                            .when(touch, |b| b.h(theme::TOUCH_SM).px(theme::ROW_PAD_X))
                            .label(if single { "All" } else { "1 file" })
                            .tooltip(if single { "Show all files stacked" } else { "Review one file at a time" })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_all_files_mode(single, cx);
                            })),
                    )
                }),
        )
    }

    /// Says that the diff misses changes over the snapshot's limits.
    fn omitted_notice(&self) -> Option<Div> {
        let turns = match self.current_turn() { Some(t) => std::slice::from_ref(t), None => &self.turns };
        let mut listed: HashMap<&str, usize> = HashMap::new();
        for repo in self.files.iter().filter_map(|f| f.repo.as_deref()) {
            *listed.entry(repo).or_default() += 1;
        }
        let omitted: usize = turns.iter().map(|t| t.omitted).sum();
        let text = match omitted {
            0 if listed.values().all(|n| *n < review::MAX_FILES) => return None,
            0 => format!("Incomplete diff · first {} files per repo", review::MAX_FILES),
            1 => "Incomplete diff · 1 changed file left out".to_string(),
            n => format!("Incomplete diff · {n} changed files left out"),
        };
        Some(div().flex_none().px(theme::PANEL_PAD).py(theme::TIGHT_GAP).text_xs().text_color(theme::warning()).child(text))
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
        let visible = self.visible_indices(&home, &query);
        self.ensure_rows(&visible, &home, &query, &comments, &highlight);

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

        let file_nav = self.file_nav_bar(&visible, &home, &query, &comments, touch, cx);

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
        } else if visible.is_empty() {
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
            let entity = cx.entity().downgrade();
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .bg(theme::code())
                .child(
                    list(self.list_state.clone(), move |ix, _window, cx| {
                        entity
                            .update(cx, |this, cx| this.render_row(ix, touch, cx))
                            .unwrap_or_else(|_| div().into_any_element())
                    })
                    .size_full(),
                )
                .child(Scrollbar::vertical(&self.list_state).viewport_from_layout())
                .into_any_element()
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .child(self.toolbar(touch, cx))
            .children(search_bar)
            .children(file_nav)
            .children(self.omitted_notice())
            .child(body)
            .children(self.comments_footer(&comments, touch))
    }
}

struct RenderedLine {
    side: CommentSide,
    line_no: Option<usize>,
    text: String,
    styles: Rc<Vec<HighlightSpan>>,
}

struct RawHunkLine {
    side: CommentSide,
    line_no: Option<usize>,
    text: String,
    styles: Vec<HighlightSpan>,
    is_added: bool,
    at: Range<usize>,
}

/// Converts a `DiffHunk` into syntax-highlighted lines with word-level inline diff highlights on
/// paired removed/added lines.
fn build_hunk_lines(hunk: &DiffHunk, lang: Option<&str>, highlight: &HighlightTheme) -> Vec<RenderedLine> {
    let (mut old_buf, mut new_buf) = (String::new(), String::new());
    let mut entries: Vec<RawHunkLine> = Vec::with_capacity(hunk.lines.len());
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
        entries.push(RawHunkLine { side, line_no, text, styles: vec![], is_added, at });
    }

    if let Some(lang) = lang {
        let old_styles = diff_view::styles(lang, &old_buf, highlight);
        let new_styles = diff_view::styles(lang, &new_buf, highlight);
        for entry in &mut entries {
            let src = if entry.is_added { &new_styles } else { &old_styles };
            entry.styles = src
                .iter()
                .filter_map(|(r, s)| {
                    let (start, end) = (r.start.max(entry.at.start), r.end.min(entry.at.end));
                    (start < end).then(|| (start - entry.at.start..end - entry.at.start, *s))
                })
                .collect();
        }
    }

    // Pair consecutive removed/added runs to apply word-level inline diff highlights.
    let mut i = 0;
    while i < entries.len() {
        if entries[i].side != CommentSide::Removed {
            i += 1;
            continue;
        }
        let rem_start = i;
        while i < entries.len() && entries[i].side == CommentSide::Removed {
            i += 1;
        }
        let rem_end = i;
        let add_start = i;
        while i < entries.len() && entries[i].side == CommentSide::Added {
            i += 1;
        }
        let add_end = i;
        let pairs = (rem_end - rem_start).min(add_end - add_start);
        for k in 0..pairs {
            let (old_span, new_span) =
                review::inline_diff_spans(&entries[rem_start + k].text, &entries[add_start + k].text);
            if let Some(span) = old_span {
                let base = std::mem::take(&mut entries[rem_start + k].styles);
                entries[rem_start + k].styles =
                    diff_view::overlay_background(base, span, theme::error().opacity(0.32));
            }
            if let Some(span) = new_span {
                let base = std::mem::take(&mut entries[add_start + k].styles);
                entries[add_start + k].styles =
                    diff_view::overlay_background(base, span, theme::success().opacity(0.32));
            }
        }
    }

    entries
        .into_iter()
        .map(|e| RenderedLine {
            side: e.side,
            line_no: e.line_no,
            text: e.text,
            styles: Rc::new(e.styles),
        })
        .collect()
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

fn hash_comments(comments: &[ReviewComment]) -> u64 {
    let mut h = DefaultHasher::new();
    comments.len().hash(&mut h);
    for c in comments {
        c.id.hash(&mut h);
        c.path.hash(&mut h);
        c.line.hash(&mut h);
        c.side.hash(&mut h);
        c.body.hash(&mut h);
    }
    h.finish()
}

fn status_color(status: FileStatus) -> Hsla {
    match status {
        FileStatus::Added => theme::success(),
        FileStatus::Deleted => theme::error(),
        FileStatus::Renamed => theme::info(),
        FileStatus::Modified => theme::faint(),
    }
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
