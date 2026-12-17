//! Chat composer context ring popover (context window, uptime, prompt cache, working dir, agent
//! quota) and the git branch/status footer row under the composer (with changed-files popover).

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonRounded, ButtonVariants};
use gpui_kit::component::menu::{DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::progress::ProgressCircle;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::{Icon, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use waddle_protocol::agent::Agent;
use waddle_protocol::chat::{Transcript, model_label, tokens};
use waddle_protocol::model::{CodexLimit, CodexUsage, GitFile, GitStatus, ProbesSnapshot, RepoStatus, Review, Usage};
use waddle_protocol::time;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::platform::{self, OpenDir, OpenTarget};
use crate::theme;

const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MAX_POPOVER_FILES: usize = 60;

#[derive(Clone, Debug)]
pub struct QuotaRow {
    pub label: String,
    pub percent: f64,
    pub reset: String,
}

/// Resolves the active session's agent quota buckets from the latest probes snapshot.
pub fn quotas_for(agent: Agent, model: Option<&str>, probes: &ProbesSnapshot) -> Vec<QuotaRow> {
    let fmt_hm = |t: Option<i64>| {
        t.map(|t| {
            let (_, sh, sm) = platform::local(t);
            format!("{sh:02}:{sm:02}")
        })
        .unwrap_or_default()
    };
    let fmt_day = |t: Option<i64>| {
        t.map(|t| {
            let (wd, _, _) = platform::local(t);
            DAYS[wd.clamp(0, 6) as usize].to_string()
        })
        .unwrap_or_default()
    };
    let from_usage = |u: &Usage| {
        vec![
            QuotaRow { label: "Session (5h)".into(), percent: u.session.percent, reset: fmt_hm(u.session.resets_at) },
            QuotaRow { label: "Weekly".into(), percent: u.week.percent, reset: fmt_day(u.week.resets_at) },
        ]
    };
    let from_codex_limit = |c: &CodexLimit| QuotaRow {
        label: c.label.clone(),
        percent: c.limit.percent,
        reset: if c.multi_day { fmt_day(c.limit.resets_at) } else { fmt_hm(c.limit.resets_at) },
    };
    let from_codex = |u: &CodexUsage| {
        [u.primary.as_ref(), u.secondary.as_ref()]
            .into_iter()
            .flatten()
            .map(from_codex_limit)
            .collect()
    };
    match agent {
        Agent::Claude => probes.usage.as_ref().map(from_usage).unwrap_or_default(),
        Agent::Antigravity => probes
            .agy_usage
            .as_ref()
            .and_then(|u| {
                let is_3p = model.is_some_and(|m| m.starts_with("claude-") || m.starts_with("gpt-"));
                if is_3p {
                    u.third_party.as_ref().or(u.gemini.as_ref())
                } else {
                    u.gemini.as_ref().or(u.third_party.as_ref())
                }
            })
            .map(from_usage)
            .unwrap_or_default(),
        Agent::Codex => probes.codex_usage.as_ref().map(from_codex).unwrap_or_default(),
    }
}

fn level_color(percent: f64) -> Hsla {
    if percent >= 80. {
        theme::error()
    } else if percent >= 50. {
        theme::warning()
    } else {
        theme::success()
    }
}

/// Paseo-style circular context gauge placed beside the composer Send/Stop button; clicking opens
/// a popover with context tokens, session uptime, prompt cache countdown, working dir, and quotas.
#[allow(clippy::too_many_arguments)]
pub fn context_ring(
    transcript: &Transcript,
    agent: Agent,
    model: Option<String>,
    cwd: String,
    probes: &ProbesSnapshot,
    now: i64,
    touch: bool,
) -> AnyElement {
    let ctx = transcript
        .context
        .filter(|(_, w)| *w > 0)
        .map(|(used, win)| (used, win, (used * 100 + win / 2) / win));
    let pct = ctx.map_or(0.0, |(_, _, p)| p as f32);
    let ring_color = ctx.map_or_else(theme::faint, |(_, _, p)| level_color(p as f64));
    let has_cache = transcript.agent == Agent::Claude;
    let cache = has_cache.then(|| cache_left(transcript.cache_expires(), now)).flatten();
    let uptime = transcript.started.map(|started| time::hm(now - started));
    let quotas = quotas_for(agent, model.as_deref(), probes);
    let model_text = model.as_deref().map(model_label);

    let ring = ProgressCircle::new("ctx-ring")
        .value(pct)
        .color(ring_color)
        .size(if touch { theme::ICON_LG } else { theme::ICON });
    let btn = Button::new("ctx-ring-btn")
        .ghost()
        .when(!touch, |b| b.xsmall())
        .when(touch, |b| b.size(theme::TOUCH_SM))
        .icon(ring);

    Popover::new("ctx-popover")
        .anchor(Anchor::BottomRight)
        .trigger(btn)
        .content(move |_, _, _| {
            let mut body = div()
                .w(rems(18.))
                .max_w(rems(20.))
                .flex()
                .flex_col()
                .gap(theme::ICON_GAP)
                .text_xs()
                .text_color(theme::secondary());

            let subtitle = match ctx {
                Some((used, win, p)) => format!("{} / {} tokens · {p}%", tokens(used), tokens(win)),
                None => "No context data".into(),
            };
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(theme::TIGHT_GAP)
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(theme::text()).child("Context window"))
                    .child(div().text_color(theme::faint()).child(subtitle))
                    .when_some(ctx, |d, (_, _, p)| d.child(full_bar(p as f64, level_color(p as f64)))),
            );

            if let Some(up) = &uptime {
                body = body.child(kv_row("Session uptime", up.clone(), theme::text()));
            }
            if has_cache {
                let (val, col) = match cache {
                    Some(left) => (clock(left), if left < 60 { theme::warning() } else { theme::success() }),
                    None => ("cold".into(), theme::faint()),
                };
                body = body.child(kv_row("Prompt cache", val, col));
            }
            if !cwd.is_empty() {
                body = body.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(theme::ICON_GAP)
                        .child(div().flex_none().text_color(theme::secondary()).child("Working dir"))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(theme::font_mono())
                                .text_color(theme::faint())
                                .child(cwd.clone()),
                        ),
                );
            }

            if !quotas.is_empty() {
                let mut qsec = div()
                    .pt(theme::ICON_GAP)
                    .border_t_1()
                    .border_color(theme::divider())
                    .flex()
                    .flex_col()
                    .gap(theme::ICON_GAP)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(theme::ICON_GAP)
                            .child(crate::agent_icon(agent).size(theme::ICON))
                            .child(div().font_weight(FontWeight::SEMIBOLD).text_color(theme::text()).child(agent.label()))
                            .when_some(model_text.clone(), |d, m| {
                                d.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .px(theme::TIGHT_GAP)
                                        .rounded(theme::RADIUS_SM)
                                        .bg(theme::code())
                                        .text_color(theme::secondary())
                                        .child(m),
                                )
                            }),
                    );
                for q in &quotas {
                    let col = level_color(q.percent);
                    qsec = qsec.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .child(kv_row(&q.label, format!("{:.0}% used", q.percent), theme::text()))
                            .child(full_bar(q.percent, col))
                            .when(!q.reset.is_empty(), |d| {
                                d.child(div().text_color(theme::faint()).child(format!("resets {}", q.reset)))
                            }),
                    );
                }
                body = body.child(qsec);
            }
            body
        })
        .into_any_element()
}

fn kv_row(label: &str, value: String, color: Hsla) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(theme::ICON_GAP)
        .child(div().flex_none().text_color(theme::secondary()).child(label.to_string()))
        .child(div().flex_none().font_family(theme::font_mono()).text_color(color).child(value))
}

fn full_bar(percent: f64, color: Hsla) -> Div {
    let frac = (percent / 100.).clamp(0., 1.) as f32;
    div()
        .w_full()
        .h(px(5.))
        .rounded_full()
        .bg(theme::code())
        .overflow_hidden()
        .child(div().h_full().w(relative(frac)).rounded_full().bg(color))
}

/// Picks the default repo index to display: first conflicted/dirty repo, else 0.
pub fn default_repo_index(repos: &[RepoStatus]) -> usize {
    repos
        .iter()
        .position(|r| r.git.as_ref().is_some_and(GitStatus::has_conflicts))
        .or_else(|| repos.iter().position(|r| r.git.as_ref().is_some_and(|g| !g.is_clean())))
        .unwrap_or(0)
}

fn repo_dot_color(repo: &RepoStatus) -> Hsla {
    match repo.git.as_ref() {
        Some(g) if g.has_conflicts() => theme::error(),
        Some(g) if !g.is_clean() => theme::warning(),
        Some(_) => theme::success(),
        None => theme::faint(),
    }
}

fn dot(color: Hsla) -> Div {
    div().size(px(6.)).flex_none().rounded_full().bg(color)
}

fn branch_text(repo: &RepoStatus) -> (String, bool) {
    match &repo.branch {
        Some(b) => (b.clone(), false),
        None => {
            let sha = repo
                .git
                .as_ref()
                .and_then(|g| g.head_sha.as_deref())
                .map(|s| format!("@{s}"))
                .unwrap_or_else(|| "detached".into());
            (sha, true)
        }
    }
}

/// Remembers a picked target (id).
pub type PickFn = Rc<dyn Fn(&str, &mut App)>;

/// How the footer's folders open: the programs on this machine, the remembered one's id, the
/// chat's own folder, and what remembers a pick.
#[derive(Clone)]
pub struct Folders {
    pub open: OpenDir,
    pub current: String,
    pub task: PathBuf,
    pub pick: PickFn,
}

/// A program's monochrome icon in the colour of its parent's text.
pub fn target_icon(target: &OpenTarget) -> Icon {
    match target.id {
        "vscode" => Icon::empty().path("icons/vscode.svg"),
        "zed" => Icon::new(IconName::Zap),
        _ => Icon::new(IconName::Folder),
    }
    .size(theme::ICON_SM)
}

/// "Open with": one item per program, the remembered one checked; picking one opens `dir` with it
/// and remembers it.
fn open_menu(mut menu: PopupMenu, folders: &Folders, dir: &Path) -> PopupMenu {
    menu = menu.label("Open with");
    for target in &folders.open.targets {
        let (open, pick, dir, shown) = (folders.open.open.clone(), folders.pick.clone(), dir.to_path_buf(), target.clone());
        let id = target.id;
        menu = menu.item(
            PopupMenuItem::element(move |_, cx| {
                div().h(if platform::is_touch(cx) { theme::TOUCH } else { theme::ROW }).flex().items_center().gap(theme::ICON_GAP)
                    .text_color(theme::text()).child(div().text_color(theme::secondary()).child(target_icon(&shown))).child(shown.label.clone())
            })
            .checked(id == folders.current)
            .on_click(move |_, _, cx| {
                open(id, &dir);
                pick(id, cx);
            }),
        );
    }
    menu
}

/// `[icon] Open | ⌄`, outlined (a capsule in a capsule theme): the main part opens `dir` in the
/// remembered program, the chevron opens `open_menu`.
fn open_button(id: &'static str, dir: &Path, folders: &Folders, touch: bool) -> Div {
    let targets = &folders.open.targets;
    let current = targets.iter().find(|t| t.id == folders.current).unwrap_or(&targets[0]);
    let (open, pick, current_id, run_dir) = (folders.open.open.clone(), folders.pick.clone(), current.id, dir.to_path_buf());
    let (menu_folders, menu_dir) = (folders.clone(), dir.to_path_buf());
    let style = theme::style();
    // As the task cards' timer pill: `divider` vanishes on the popover.
    let edge = theme::faint().opacity(0.4);
    let part = |suffix: &str| {
        Button::new(SharedString::from(format!("{id}-{suffix}"))).ghost().xsmall().rounded(ButtonRounded::None)
            .text_color(theme::secondary())
            .when(touch, |b| b.h_full())
    };
    let radius = theme::capsule(theme::RADIUS_SM);
    div()
        .relative()
        .flex_none()
        .flex()
        .items_center()
        .when(touch, |d| d.h(theme::ROW))
        .rounded(radius)
        .border_1()
        .border_color(edge)
        .overflow_hidden()
        .when_some(style.glass, |d, glass| d.bg(glass))
        .child(
            part("open")
                .px(theme::ICON_GAP)
                .when(touch, |b| b.px(theme::ROW_PAD_X))
                .child(div().flex().items_center().gap(theme::TIGHT_GAP).child(target_icon(current)).child("Open"))
                .tooltip(SharedString::from(format!("Open in {}", current.label)))
                .on_click(move |_, _, cx| {
                    open(current_id, &run_dir);
                    pick(current_id, cx);
                }),
        )
        .child(div().w(px(1.)).h_full().bg(edge))
        .child(
            part("with")
                .when(touch, |b| b.px(theme::ICON_GAP))
                .icon(Icon::new(IconName::ChevronDown).size(theme::ICON_XS))
                .dropdown_menu(move |menu, _, _| open_menu(menu, &menu_folders, &menu_dir)),
        )
        .children(style.glass.and_then(|_| theme::highlight(radius)))
}

/// A folder (`shown`, ~-shortened) cut in the middle, so its last component stays readable,
/// followed by `open_button` when `dir` can be opened here.
fn location(id: &'static str, shown: &str, dir: Option<&Path>, folders: &Option<Folders>, touch: bool) -> Div {
    let (head, tail) = match shown.rfind('/') {
        Some(i) => (&shown[..i], &shown[i..]),
        None => ("", shown),
    };
    div()
        .flex()
        .items_center()
        .gap(theme::ICON_GAP)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .flex()
                .whitespace_nowrap()
                .font_family(theme::font_mono())
                .text_size(theme::TEXT_NOTE)
                .text_color(theme::faint())
                .child(div().min_w_0().truncate().child(head.to_string()))
                .child(div().flex_none().child(tail.to_string())),
        )
        .when_some(folders.as_ref().zip(dir), |d, (folders, dir)| d.child(open_button(id, dir, folders, touch)))
}

/// Footer row directly beneath the composer card: shows git branch + status (with clickable
/// changed-files popover), falling back to `cwd` when the task has no linked repos.
#[allow(clippy::too_many_arguments)]
pub fn git_footer(
    repos: Vec<RepoStatus>,
    selected: usize,
    cwd: String,
    home: PathBuf,
    folders: Option<Folders>,
    compact: bool,
    touch: bool,
    on_select: impl Fn(usize, &mut App) + Clone + 'static,
) -> Div {
    if repos.is_empty() {
        return div()
            .px(theme::TIGHT_GAP)
            .flex()
            .items_center()
            .gap(theme::TIGHT_GAP)
            .overflow_hidden()
            .whitespace_nowrap()
            .text_size(theme::TEXT_NOTE)
            .text_color(theme::faint())
            .child(Icon::new(IconName::Folder).size(theme::ICON_XS).text_color(theme::faint()))
            .child(div().min_w_0().truncate().font_family(theme::font_mono()).child(cwd));
    }

    let idx = selected.min(repos.len() - 1);
    let active = &repos[idx];
    let (branch, detached) = branch_text(active);
    let collapsed_multi = repos.len() > 1 && (compact || repos.len() > 2);

    let mut left = div().flex_1().min_w_0().flex().items_center().gap(theme::TIGHT_GAP).overflow_hidden();
    if repos.len() == 1 {
        left = left
            .child(dot(repo_dot_color(active)))
            .child(Icon::new(IconName::GitBranch).size(theme::ICON_XS).text_color(theme::faint()))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(theme::font_mono())
                    .text_color(if detached { theme::warning() } else { theme::secondary() })
                    .child(branch),
            );
    } else if collapsed_multi {
        let hidden_conflict = repos.iter().enumerate().any(|(i, r)| i != idx && r.git.as_ref().is_some_and(GitStatus::has_conflicts));
        let hidden_dirty = repos.iter().enumerate().any(|(i, r)| i != idx && r.git.as_ref().is_some_and(|g| !g.is_clean()));
        let hidden_dot = if hidden_conflict {
            Some(theme::error())
        } else if hidden_dirty {
            Some(theme::warning())
        } else {
            None
        };
        left = left
            .child(dot(repo_dot_color(active)))
            .child(div().flex_none().text_color(theme::faint()).child(active.repo.clone()))
            .child(Icon::new(IconName::GitBranch).size(theme::ICON_XS).text_color(theme::faint()))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(theme::font_mono())
                    .text_color(if detached { theme::warning() } else { theme::secondary() })
                    .child(branch),
            )
            .child(
                div()
                    .flex_none()
                    .px(px(5.))
                    .h(rems(1.1))
                    .rounded(theme::capsule(theme::RADIUS_SM))
                    .border_1()
                    .border_color(theme::divider())
                    .bg(theme::surface())
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .text_size(theme::TEXT_TINY)
                    .text_color(theme::secondary())
                    .when_some(hidden_dot, |d, col| d.child(dot(col)))
                    .child(format!("+{}", repos.len() - 1))
                    .child(Icon::new(IconName::ChevronDown).size(px(10.)).text_color(theme::faint())),
            );
    } else {
        for (i, r) in repos.iter().enumerate() {
            let (rb, rdet) = branch_text(r);
            left = left.child(
                div()
                    .min_w_0()
                    .px(px(5.))
                    .py(px(1.))
                    .rounded(theme::capsule(theme::RADIUS_SM))
                    .when(i == idx, |d| d.bg(theme::surface()).border_1().border_color(theme::divider()))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .overflow_hidden()
                    .child(dot(repo_dot_color(r)))
                    .child(div().flex_none().text_color(theme::faint()).child(r.repo.clone()))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(theme::font_mono())
                            .text_color(if rdet { theme::warning() } else { theme::secondary() })
                            .child(rb),
                    ),
            );
        }
    }

    let trigger = Button::new("git-footer-trigger")
        .ghost()
        .xsmall()
        .w_full()
        .h(if touch { theme::TOUCH_SM } else { theme::CHIP })
        .px(theme::TIGHT_GAP)
        .text_size(theme::TEXT_NOTE)
        .text_color(theme::faint())
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap(theme::ICON_GAP)
                .overflow_hidden()
                .whitespace_nowrap()
                .child(left)
                .child(git_counts(active, compact)),
        );

    let pop_w = if touch { rems(20.) } else { rems(34.) };
    let pop = Popover::new("git-status-popover")
        .anchor(Anchor::BottomLeft)
        .trigger(trigger)
        .content(move |_, _, _| {
            git_popover_body(&repos, idx, &cwd, &home, &folders, pop_w, touch, on_select.clone())
        });

    div().w_full().child(pop)
}

fn git_counts(repo: &RepoStatus, compact: bool) -> Div {
    let mut row = div()
        .flex_none()
        .flex()
        .items_center()
        .gap(theme::TIGHT_GAP)
        .font_family(theme::font_mono())
        .text_size(theme::TEXT_NOTE);
    let Some(g) = repo.git.as_ref() else {
        return row;
    };
    if g.has_conflicts() {
        let n = g.conflicts.len();
        row = row.child(
            div()
                .px(px(5.))
                .rounded(theme::capsule(theme::RADIUS_SM))
                .bg(theme::error().opacity(0.16))
                .text_color(theme::error())
                .child(format!("{n} conflict{}", if n == 1 { "" } else { "s" })),
        );
    } else if g.is_clean() {
        row = row.child(div().text_color(theme::faint()).child("clean"));
    } else {
        let (add, del) = (g.total_added(), g.total_deleted());
        if !compact && (add > 0 || del > 0) {
            row = row.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(3.))
                    .when(add > 0, |d| d.child(div().text_color(theme::success()).child(format!("+{add}"))))
                    .when(del > 0, |d| d.child(div().text_color(theme::error()).child(format!("-{del}")))),
            );
        }
        if !g.staged.is_empty() {
            row = row.child(div().text_color(theme::success()).child(format!("{}S", g.staged.len())));
        }
        if !g.unstaged.is_empty() {
            row = row.child(div().text_color(theme::warning()).child(format!("{}M", g.unstaged.len())));
        }
        if !g.untracked.is_empty() {
            row = row.child(div().text_color(theme::info()).child(format!("{}?", g.untracked.len())));
        }
    }
    if g.ahead > 0 || g.behind > 0 {
        row = row.child(
            div()
                .flex()
                .items_center()
                .when(g.ahead > 0, |d| d.child(div().text_color(theme::success()).child(format!("↑{}", g.ahead))))
                .when(g.behind > 0, |d| d.child(div().text_color(theme::error()).child(format!("↓{}", g.behind)))),
        );
    }
    row
}

#[allow(clippy::too_many_arguments)]
fn git_popover_body(
    repos: &[RepoStatus],
    idx: usize,
    cwd: &str,
    home: &Path,
    folders: &Option<Folders>,
    width: Rems,
    touch: bool,
    on_select: impl Fn(usize, &mut App) + Clone + 'static,
) -> Div {
    let r = &repos[idx.min(repos.len() - 1)];
    let (branch, detached) = branch_text(r);
    let sync_text = match (&r.branch, r.git.as_ref()) {
        (None, _) => "detached".to_string(),
        (_, Some(g)) if g.ahead > 0 || g.behind > 0 => {
            let mut s = String::new();
            if g.ahead > 0 { s.push_str(&format!("↑{}", g.ahead)); }
            if g.behind > 0 {
                if !s.is_empty() { s.push(' '); }
                s.push_str(&format!("↓{}", g.behind));
            }
            s
        }
        (_, Some(_)) => "synced".to_string(),
        (_, None) => String::new(),
    };

    let mr_badge = match &r.review {
        Review::Mr { number, state, url, .. } => {
            let url = url.clone();
            Some(
                div()
                    .id("git-pop-mr")
                    .flex_none()
                    .px(px(5.))
                    .py(px(1.))
                    .rounded(theme::RADIUS_SM)
                    .bg(theme::code())
                    .text_color(theme::secondary())
                    .cursor_pointer()
                    .hover(|s| s.text_color(theme::text()))
                    .on_click(move |_, _, cx| cx.open_url(&url))
                    .child(format!("#{number} {}", state.label())),
            )
        }
        _ => None,
    };

    let mut body = div().w(width).flex().flex_col().gap(theme::ICON_GAP).text_xs().text_color(theme::secondary());

    // Repo switcher tabs when multi-repo
    if repos.len() > 1 {
        let mut tabs = div().flex().flex_wrap().gap(theme::TIGHT_GAP).pb(theme::TIGHT_GAP).border_b_1().border_color(theme::divider());
        for (i, rp) in repos.iter().enumerate() {
            let on_select = on_select.clone();
            let (rb, _) = branch_text(rp);
            tabs = tabs.child(
                div()
                    .id(("git-repo-tab", i))
                    .px(theme::ICON_GAP)
                    .py(if touch { px(5.) } else { px(2.) })
                    .rounded(theme::RADIUS_SM)
                    .border_1()
                    .border_color(if i == idx { theme::faint() } else { theme::divider() })
                    .when(i == idx, |d| d.bg(theme::selected()).text_color(theme::text()))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::selected()))
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .on_click(move |_, _, cx| on_select(i, cx))
                    .child(dot(repo_dot_color(rp)))
                    .child(rp.repo.clone())
                    .child(div().font_family(theme::font_mono()).text_color(theme::faint()).child(rb)),
            );
        }
        body = body.child(tabs);
    }

    // Header: repo · branch + MR + upstream sync, then the repo's own folder
    let header = div()
            .flex()
            .items_center()
            .gap(theme::TIGHT_GAP)
            .child(Icon::new(IconName::GitBranch).size(theme::ICON_SM).text_color(theme::faint()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(theme::font_mono())
                    .text_color(if detached { theme::warning() } else { theme::text() })
                    .child(format!("{} · {branch}", r.repo)),
            )
            .children(mr_badge)
            .when(!sync_text.is_empty(), |d| {
                d.child(div().flex_none().font_family(theme::font_mono()).text_color(theme::faint()).child(sync_text))
            });
    body = body.child(div().flex().flex_col().gap(px(2.)).child(header).when_some(r.path.as_deref(), |d, path| {
        d.child(location("git-pop-repo", &time::tilde(path, home), Some(path), folders, touch))
    }));

    // File sections
    match r.git.as_ref() {
        None => {
            body = body.child(div().text_color(theme::faint()).child("Git status pending…"));
        }
        Some(g) if g.is_clean() => {
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::ICON_GAP)
                    .py(theme::TIGHT_GAP)
                    .text_color(theme::faint())
                    .child(Icon::new(IconName::CircleCheck).size(theme::ICON_SM).text_color(theme::success()))
                    .child("Working tree clean"),
            );
        }
        Some(g) => {
            let mut list = div()
                .id("git-files-scroll")
                .max_h(rems(16.))
                .overflow_y_scrollbar()
                .flex()
                .flex_col()
                .gap(theme::ICON_GAP);
            if !g.conflicts.is_empty() {
                list = list.child(path_section("Conflicts", &g.conflicts, "U", theme::error()));
            }
            if !g.staged.is_empty() {
                list = list.child(file_section("Staged", &g.staged, theme::success()));
            }
            if !g.unstaged.is_empty() {
                list = list.child(file_section("Modified", &g.unstaged, theme::warning()));
            }
            if !g.untracked.is_empty() {
                list = list.child(path_section("Untracked", &g.untracked, "?", theme::info()));
            }
            body = body.child(list);
        }
    }

    if !cwd.is_empty() {
        body = body.child(
            div()
                .pt(theme::TIGHT_GAP)
                .border_t_1()
                .border_color(theme::divider())
                .flex()
                .items_center()
                .gap(theme::ICON_GAP)
                .child(div().flex_none().text_size(theme::TEXT_NOTE).text_color(theme::faint()).child("Task folder"))
                .child(location("git-pop-folder", cwd, folders.as_ref().map(|f| f.task.as_path()), folders, touch).flex_1().min_w_0()),
        );
    }

    body
}

fn file_section(title: &str, files: &[GitFile], color: Hsla) -> Div {
    let mut sec = div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(div().text_size(theme::TEXT_TINY).text_color(theme::faint()).child(format!("{title} ({})", files.len())));
    for f in files.iter().take(MAX_POPOVER_FILES) {
        sec = sec.child(file_row(&f.code, &f.path, f.added, f.deleted, color));
    }
    if files.len() > MAX_POPOVER_FILES {
        sec = sec.child(div().text_color(theme::faint()).child(format!("… and {} more", files.len() - MAX_POPOVER_FILES)));
    }
    sec
}

fn path_section(title: &str, paths: &[String], code: &str, color: Hsla) -> Div {
    let mut sec = div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(div().text_size(theme::TEXT_TINY).text_color(theme::faint()).child(format!("{title} ({})", paths.len())));
    for p in paths.iter().take(MAX_POPOVER_FILES) {
        sec = sec.child(file_row(code, p, 0, 0, color));
    }
    if paths.len() > MAX_POPOVER_FILES {
        sec = sec.child(div().text_color(theme::faint()).child(format!("… and {} more", paths.len() - MAX_POPOVER_FILES)));
    }
    sec
}

fn file_row(code: &str, path: &str, added: u32, deleted: u32, color: Hsla) -> Div {
    let (dir, name) = match path.rsplit_once('/') {
        Some((d, n)) => (format!("{d}/"), n.to_string()),
        None => (String::new(), path.to_string()),
    };
    div()
        .flex()
        .items_center()
        .gap(theme::TIGHT_GAP)
        .font_family(theme::font_mono())
        .text_size(theme::TEXT_NOTE)
        .child(div().w(rems(0.9)).flex_none().font_weight(FontWeight::SEMIBOLD).text_color(color).child(code.to_string()))
        .child(
            // The folder gives way first, with an ellipsis, so the file name stays readable.
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .flex()
                .child(div().min_w_0().truncate().text_color(theme::faint()).child(dir))
                .child(div().flex_none().text_color(theme::text()).child(name)),
        )
        .when(added > 0 || deleted > 0, |d| {
            d.child(
                div()
                    .flex_none()
                    .ml(theme::ICON_GAP)
                    .flex()
                    .items_center()
                    .gap(px(3.))
                    .when(added > 0, |s| s.child(div().text_color(theme::success()).child(format!("+{added}"))))
                    .when(deleted > 0, |s| s.child(div().text_color(theme::error()).child(format!("-{deleted}")))),
            )
        })
}

pub fn ticks(transcript: &Transcript, now: i64) -> bool {
    cache_left(transcript.cache_expires(), now).is_some() || transcript.started.is_some_and(|s| (now - s) % 60 == 0)
}

fn cache_left(expires: Option<i64>, now: i64) -> Option<i64> {
    expires.map(|e| e - now).filter(|left| *left > 0)
}

fn clock(secs: i64) -> String {
    let secs = secs.max(0);
    if secs >= 3600 { format!("{}h {:02}m", secs / 3600, secs / 60 % 60) } else { format!("{}:{:02}", secs / 60, secs % 60) }
}
