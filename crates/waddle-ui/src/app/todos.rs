//! The Todos pane: a tab per open status over the list of that status, with the selected todo's
//! details beside the list, or in its place when the pane is narrow. The last week's closed todos
//! show below the list behind a toggle in the pane header. Dropping a dragged todo on a tab moves
//! it to that status. The details' Chat button hands a reference to the todo to a chat in the
//! same tab, a bot's first (see `Waddle::talk_about`).

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::text::TextView;
use gpui_kit::component::{Icon, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use waddle_protocol::layout::Content;
use waddle_protocol::model::ReviewState;
use waddle_protocol::time;
use waddle_protocol::todo::{LinkState, Todo, TodoStatus, link_label};
use waddle_protocol::wire::ClientMsg;

use super::Waddle;
use crate::{platform, theme};

/// From this pane width, in rems, the details show beside the list.
const SPLIT_MIN: f32 = 760. / theme::REM;
/// A link pill's widest label in a list row.
const PILL_MAX: Rems = Rems(12.);

/// What the Todos pane shows.
pub(super) struct TodoView {
    pub tab: TodoStatus,
    /// The todo whose details show; the tab's first when unset or gone.
    pub selected: Option<String>,
    /// A narrow pane shows the selected todo's details instead of the list.
    pub detail: bool,
    /// The last week's closed todos show below the list.
    pub closed: bool,
}

impl Default for TodoView {
    fn default() -> TodoView {
        TodoView { tab: TodoStatus::NeedsYou, selected: None, detail: false, closed: false }
    }
}

#[derive(Clone)]
struct TodoDrag {
    id: String,
    title: SharedString,
}

impl Render for TodoDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().max_w(theme::POPOVER).px(theme::CARD_ROW_PAD_X).py(theme::CARD_ROW_PAD_Y).rounded(theme::RADIUS)
            .bg(theme::surface()).border_1().border_color(theme::faint()).text_sm().text_color(theme::text())
            .truncate().child(self.title.clone())
    }
}

/// A status's colour: its mark, its tab's count and its pill.
fn status_colour(status: TodoStatus) -> Hsla {
    match status {
        TodoStatus::NeedsYou => theme::warning(),
        TodoStatus::Waiting => theme::info(),
        TodoStatus::Planned => theme::secondary(),
        TodoStatus::Parked | TodoStatus::Canceled => theme::faint(),
        TodoStatus::Done => theme::success(),
    }
}

/// A status's mark: a pause sign for parked, a check or cross for closed, else a dot.
fn status_mark(status: TodoStatus) -> AnyElement {
    let icon = |name| Icon::new(name).size(theme::ICON_XS).text_color(status_colour(status)).into_any_element();
    match status {
        TodoStatus::Parked => icon(IconName::Pause),
        TodoStatus::Done => icon(IconName::Check),
        TodoStatus::Canceled => icon(IconName::Close),
        _ => div().flex_none().size(theme::DOT).rounded_full().bg(status_colour(status)).into_any_element(),
    }
}

/// How long ago a todo's `2026-12-15T08:30:00.000Z` time was: `now`, `5m`, `3h`, `2d`.
fn ago(at: &str) -> String {
    time::parse_utc(at).and_then(|s| time::ago_ms(s.max(0) as u64 * 1000, platform::now_ms())).unwrap_or_default()
}

impl Waddle {
    /// The open count and the closed toggle for the pane header.
    pub(super) fn todos_header(&self, cx: &mut Context<Self>) -> (AnyElement, Option<AnyElement>) {
        let open = self.todos.iter().filter(|t| t.status.is_open()).count();
        let count = div().flex_none().text_color(theme::faint()).child(open.to_string()).into_any_element();
        let closed = self.todos.len() - open;
        let style = theme::style();
        let toggle = (closed > 0).then(|| {
            let label = if self.todo_view.closed { "Hide closed".to_string() } else { format!("Closed · {closed}") };
            let radius = theme::capsule(theme::RADIUS_SM);
            let hover = style.glass_hover.unwrap_or_else(theme::selected);
            div().id("todos-closed").relative().flex_none().px(theme::ICON_GAP).py(theme::ROW_GAP)
                .rounded(radius).text_xs().text_color(theme::faint()).cursor_pointer()
                .when_some(style.glass, |d, g| d.bg(g).text_color(theme::secondary()).children(theme::highlight(radius)))
                .hover(move |s| s.bg(hover).text_color(theme::text()))
                .child(label)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.todo_view.closed = !this.todo_view.closed;
                    cx.notify();
                }))
                .into_any_element()
        });
        (count, toggle)
    }

    pub(super) fn todos_pane(&self, pane: u64, cx: &mut Context<Self>) -> AnyElement {
        let width = self.widths.borrow().get(&pane).map(|w| w.get()).unwrap_or(0.);
        let split = width >= SPLIT_MIN;
        let selected = self.selected_todo();
        let body = div().id(("todos", pane as usize)).size_full().p(theme::PANEL_PAD).flex().gap(theme::PANE_GAP);
        if !split && self.todo_view.detail && let Some(todo) = selected {
            return body.flex_col().child(self.todo_detail(todo, true, cx)).into_any_element();
        }
        let mut rows: Vec<AnyElement> = self.todos.iter().filter(|t| t.status == self.todo_view.tab)
            .map(|t| self.todo_row(t, split && selected.is_some_and(|s| s.id == t.id), split, cx))
            .collect();
        if rows.is_empty() {
            rows.push(div().p(theme::PANEL_PAD).text_sm().text_color(theme::faint()).child("Empty").into_any_element());
        }
        let list = div().id(("todo-list", pane as usize)).flex_1().min_h_0().overflow_y_scrollbar()
            .flex().flex_col().gap(theme::ROW_GAP)
            .children(rows)
            .children(self.todo_view.closed.then(|| self.closed_todos(split, selected, cx)));
        let left = div().min_w_0().flex().flex_col().gap(theme::PANE_GAP).child(self.todo_tabs(cx)).child(list);
        if !split {
            return body.flex_col().child(left.flex_1().min_h_0()).into_any_element();
        }
        let detail = match selected {
            Some(todo) => self.todo_detail(todo, false, cx),
            None => detail_card().items_center().justify_center().text_sm().text_color(theme::faint())
                .child("No todo selected").into_any_element(),
        };
        body.flex_row().child(left.flex_none().w(relative(0.4)).h_full()).child(detail).into_any_element()
    }

    /// The selected todo; the tab's first when none is selected or it is gone.
    fn selected_todo(&self) -> Option<&Todo> {
        let shown = |t: &&Todo| t.status.is_open() || self.todo_view.closed;
        self.todo_view.selected.as_ref().and_then(|id| self.todos.iter().filter(shown).find(|t| &t.id == id))
            .or_else(|| self.todos.iter().find(|t| t.status == self.todo_view.tab))
    }

    /// A tab per open status with its count; a todo dropped on one moves there.
    fn todo_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let style = theme::style();
        let on_bg = style.glass_hover.unwrap_or_else(|| theme::text().opacity(0.08));
        let radius = theme::capsule(theme::RADIUS_SM);
        let tabs = TodoStatus::OPEN.map(|status| {
            let on = status == self.todo_view.tab;
            let count = self.todos.iter().filter(|t| t.status == status).count();
            div().id(SharedString::from(format!("todo-tab-{}", status.name()))).relative().flex_1().min_w_0()
                .flex().items_center().justify_center().gap(theme::ICON_GAP).h(theme::CHIP).px(theme::TIGHT_GAP)
                .rounded(radius).text_xs().cursor_pointer()
                .text_color(if on { theme::text() } else { theme::faint() })
                .when(on, |d| d.bg(on_bg).children(theme::highlight(radius)))
                .hover(|s| s.text_color(theme::secondary()))
                .child(status_mark(status))
                .child(div().min_w_0().truncate().child(status.title()))
                .child(div().flex_none().text_color(if on { status_colour(status) } else { theme::faint() }).child(count.to_string()))
                .drag_over::<TodoDrag>(|s, _, _, _| s.bg(theme::info().opacity(0.2)))
                .on_drop(cx.listener(move |this, drag: &TodoDrag, _, cx| this.set_todo_status(&drag.id, status, cx)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.todo_view.tab = status;
                    this.todo_view.selected = None;
                    cx.notify();
                }))
        });
        let outer = theme::capsule(theme::RADIUS);
        div().relative().flex_none().flex().gap(theme::ROW_GAP).p(theme::ROW_GAP).rounded(outer)
            .bg(style.glass.unwrap_or_else(theme::surface)).border_1().border_color(theme::divider())
            .children(tabs)
            .children(theme::highlight(outer))
            .into_any_element()
    }

    /// A todo in the list: its title, a line of its notes (or what it waits on), its links and age.
    fn todo_row(&self, todo: &Todo, on: bool, split: bool, cx: &mut Context<Self>) -> AnyElement {
        let id = todo.id.clone();
        let style = theme::style();
        let note = match (&todo.waiting_on, todo.status) {
            (Some(w), TodoStatus::Waiting) => Some(div().flex().items_center().gap(theme::ROW_GAP).text_xs().text_color(theme::secondary())
                .child(Icon::new(IconName::Clock).size(theme::ICON_XS).text_color(theme::info()))
                .child(div().min_w_0().truncate().child(w.clone()))),
            _ => todo.description.as_deref().map(preview).filter(|p| !p.is_empty())
                .map(|p| div().text_xs().text_color(theme::faint()).truncate().child(p)),
        };
        let shown = if split { 2 } else { 3 };
        let more = todo.links.len().saturating_sub(shown);
        let pills = div().flex_1().min_w_0().flex().gap(theme::ROW_GAP).overflow_hidden()
            .children(todo.links.iter().take(shown).enumerate().map(|(i, url)| self.link_pill(&id, i, url, false)))
            .when(more > 0, |d| d.child(pill_box(theme::faint()).child(format!("+{more}"))));
        let (sel_id, radius) = (id.clone(), theme::card_radius());
        let hover = style.card_hover.unwrap_or_else(theme::selected);
        div().id(SharedString::from(format!("todo-{id}"))).relative().flex_none().flex().flex_col().gap(theme::ROW_GAP)
            .px(theme::CARD_ROW_PAD_X).py(theme::CARD_ROW_PAD_Y).rounded(radius).border_1().border_color(transparent_black())
            .cursor_pointer()
            .map(|d| if on {
                d.bg(style.card.unwrap_or_else(theme::surface)).border_color(theme::divider()).children(theme::highlight(radius))
            } else {
                d.hover(move |s| s.bg(hover))
            })
            .child(div().text_sm().text_color(theme::text()).line_clamp(2).child(todo.title.clone()))
            .children(note)
            .child(div().flex().items_center().gap(theme::ICON_GAP)
                .child(pills)
                .child(div().flex_none().text_xs().text_color(theme::faint()).child(ago(&todo.updated_at))))
            .when(todo.status.is_open(), |d| {
                let drag = TodoDrag { id: id.clone(), title: todo.title.clone().into() };
                d.on_drag(drag, |drag, _, _, cx| cx.new(|_| drag.clone()))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.todo_view.selected = Some(sel_id.clone());
                this.todo_view.detail = !split;
                cx.notify();
            }))
            .into_any_element()
    }

    /// The last week's closed todos, newest first.
    fn closed_todos(&self, split: bool, selected: Option<&Todo>, cx: &mut Context<Self>) -> AnyElement {
        let mut closed: Vec<&Todo> = self.todos.iter().filter(|t| !t.status.is_open()).collect();
        closed.sort_by(|a, b| b.closed_at.cmp(&a.closed_at));
        let rows = closed.into_iter().map(|t| {
            let id = t.id.clone();
            let on = split && selected.is_some_and(|s| s.id == t.id);
            div().id(SharedString::from(format!("todo-closed-{id}"))).flex_none().flex().items_center().gap(theme::ICON_GAP)
                .px(theme::CARD_ROW_PAD_X).py(theme::ROW_GAP).rounded(theme::capsule(theme::RADIUS_SM)).cursor_pointer()
                .text_xs().text_color(theme::secondary())
                .when(on, |d| d.bg(theme::selected()))
                .hover(|s| s.bg(theme::selected()))
                .child(status_mark(t.status))
                .child(div().flex_1().min_w_0().truncate().line_through().child(t.title.clone()))
                .child(div().flex_none().text_color(theme::faint()).child(t.closed_at.as_deref().map(ago).unwrap_or_default()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.todo_view.selected = Some(id.clone());
                    this.todo_view.detail = !split;
                    cx.notify();
                }))
        });
        div().flex_none().flex().flex_col().gap(theme::ROW_GAP).mt(theme::PANE_GAP)
            .child(div().px(theme::CARD_ROW_PAD_X).text_xs().text_color(theme::faint()).child("Closed this week"))
            .children(rows)
            .into_any_element()
    }

    /// A todo's details: status, times, title, links, notes and what to do with it. `back` adds
    /// a link back to the list, for a narrow pane.
    fn todo_detail(&self, todo: &Todo, back: bool, cx: &mut Context<Self>) -> AnyElement {
        let id = todo.id.clone();
        let back = back.then(|| {
            div().id("todo-back").flex_none().flex().items_center().gap(theme::ROW_GAP).text_xs().text_color(theme::faint())
                .cursor_pointer().hover(|s| s.text_color(theme::secondary()))
                .child(Icon::new(IconName::ChevronLeft).size(theme::ICON_XS))
                .child(self.todo_view.tab.title())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.todo_view.detail = false;
                    cx.notify();
                }))
        });
        let meta = div().flex().flex_wrap().items_center().gap(theme::ICON_GAP).text_xs().text_color(theme::faint())
            .child(self.status_pill(todo, cx))
            .child(format!("updated {}", ago(&todo.updated_at)))
            .child(format!("· created {}", ago(&todo.created_at)))
            .child(div().font_family(theme::font_mono()).child(id.clone()));
        let waiting = todo.waiting_on.clone().filter(|_| todo.status == TodoStatus::Waiting).map(|w| {
            div().flex().items_center().gap(theme::ICON_GAP).px(theme::CARD_ROW_PAD_X).py(theme::CARD_ROW_PAD_Y)
                .rounded(theme::capsule(theme::RADIUS_SM)).bg(theme::info().opacity(0.1)).text_xs().text_color(theme::secondary())
                .child(Icon::new(IconName::Clock).size(theme::ICON_XS).text_color(theme::info()))
                .child(div().min_w_0().child(w))
        });
        let label = |text: &'static str| div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(theme::faint()).child(text);
        let links = (!todo.links.is_empty()).then(|| {
            div().flex().flex_col().items_start().gap(theme::ROW_GAP)
                .children(todo.links.iter().enumerate().map(|(i, url)| self.link_pill(&id, i, url, true)))
        });
        let notes = todo.description.clone().filter(|d| !d.trim().is_empty()).map(|d| {
            div().text_sm().text_color(theme::secondary())
                .child(TextView::markdown(SharedString::from(format!("todo-notes-{id}")), d).selectable(true))
        });
        let (talk_id, talk_title) = (id.clone(), todo.title.clone());
        let mut buttons = vec![detail_button("todo-chat", IconName::MessageSquare, "Chat", cx)
            .on_click(cx.listener(move |this, _, window, cx| this.talk_about(&talk_id, &talk_title, window, cx)))];
        if todo.status.is_open() {
            for (key, icon, text, status) in [("todo-done", IconName::Check, "Done", TodoStatus::Done), ("todo-cancel", IconName::Close, "Cancel", TodoStatus::Canceled)] {
                let id = id.clone();
                buttons.push(detail_button(key, icon, text, cx).on_click(cx.listener(move |this, _, _, cx| this.set_todo_status(&id, status, cx))));
            }
        }
        let content = div().id(SharedString::from(format!("todo-detail-{id}"))).flex_1().min_h_0().overflow_y_scrollbar()
            .flex().flex_col().gap(theme::CARD_GAP + theme::ROW_GAP)
            .children(back)
            .child(meta)
            .child(div().text_base().font_weight(FontWeight::SEMIBOLD).text_color(theme::text()).child(todo.title.clone()))
            .children(waiting)
            .when_some(links, |d, l| d.child(label("LINKS")).child(l))
            .when_some(notes, |d, n| d.child(label("NOTES")).child(n));
        detail_card()
            .child(content)
            .child(div().flex_none().flex().flex_wrap().gap(theme::ICON_GAP).pt(theme::ICON_GAP).children(buttons))
            .into_any_element()
    }

    /// The todo's status as a pill whose menu moves it to another status or closes it.
    fn status_pill(&self, todo: &Todo, cx: &mut Context<Self>) -> AnyElement {
        let colour = status_colour(todo.status);
        let weak = cx.entity().downgrade();
        let (id, current) = (todo.id.clone(), todo.status);
        Button::new("todo-status").xsmall().rounded(button_radius())
            .custom(ButtonCustomVariant::new(cx).color(colour.opacity(0.14)).foreground(colour).hover(colour.opacity(0.24)).active(colour.opacity(0.3)))
            .child(div().flex().items_center().gap(theme::TIGHT_GAP)
                .child(status_mark(todo.status))
                .child(todo.status.title())
                .child(Icon::new(IconName::ChevronDown).size(theme::ICON_XS)))
            .dropdown_menu(move |mut menu, _, _| {
                for status in TodoStatus::ALL {
                    if status == TodoStatus::Done { menu = menu.separator() }
                    let (weak, id) = (weak.clone(), id.clone());
                    menu = menu.item(PopupMenuItem::new(status.title()).checked(status == current).on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| {
                            // Follow a todo moved to another open status, so it stays selected in its list.
                            if status.is_open() {
                                this.todo_view.tab = status;
                                this.todo_view.selected = Some(id.clone());
                            }
                            this.set_todo_status(&id, status, cx);
                        }).ok();
                    }));
                }
                menu
            })
            .into_any_element()
    }

    /// A link as its reference, coloured and with an icon by its state as GitLab and Linear show
    /// it; `full` adds the state's name and lets the label run its length.
    fn link_pill(&self, todo: &str, i: usize, url: &str, full: bool) -> AnyElement {
        let (icon, color, state): (Option<IconName>, Hsla, Option<String>) = match self.link_states.get(url) {
            Some(LinkState::Mr { state, blocked }) => match state {
                ReviewState::Merged => (Some(IconName::GitMerge), theme::mr_merged(), Some("merged".into())),
                ReviewState::Closed => (Some(IconName::GitPullRequestClosed), theme::mr_closed(), Some("closed".into())),
                ReviewState::Draft => (Some(IconName::GitPullRequestDraft), theme::mr_draft(), Some("draft".into())),
                ReviewState::Open if *blocked => (Some(IconName::GitPullRequest), theme::warning(), Some("blocked".into())),
                ReviewState::Open => (Some(IconName::GitPullRequest), theme::mr_open(), Some("open".into())),
            },
            Some(LinkState::Issue { kind, name, color }) => {
                let icon = match kind.as_str() {
                    "completed" => IconName::CircleCheck,
                    "canceled" => IconName::CircleX,
                    _ => IconName::CircleAlert,
                };
                let color = u32::from_str_radix(color.trim_start_matches('#'), 16).map(theme::c).unwrap_or_else(|_| theme::secondary());
                (Some(icon), color, Some(name.clone()))
            }
            None => (None, theme::secondary(), None),
        };
        let url = url.to_string();
        pill_box(color).id(SharedString::from(format!("todo-link-{todo}-{i}"))).cursor_pointer()
            .when(!full, |d| d.max_w(PILL_MAX))
            .hover(move |s| s.bg(color.opacity(0.24)))
            .children(icon.map(|i| Icon::new(i).size(theme::ICON_XS)))
            .child(div().min_w_0().truncate().child(link_label(&url)))
            .when_some(state.filter(|_| full), |d, s| d.child(div().flex_none().text_color(theme::faint()).child(s)))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                cx.open_url(&url);
            })
            .into_any_element()
    }

    /// Moves the todo at once; the server's `TodosChanged` follows.
    fn set_todo_status(&mut self, id: &str, status: TodoStatus, cx: &mut Context<Self>) {
        let Some(todo) = self.todos.iter_mut().find(|t| t.id == id) else { return };
        if todo.status == status { return }
        todo.status = status;
        self.client.send(ClientMsg::SetTodoStatus { id: id.to_string(), status });
        cx.notify();
    }

    /// Puts `About todo <id> (<title>): ` in front of the owner in a chat in this tab, a bot's
    /// first: in its composer, or for a CLI chat (see `Session::cli`) pasted into its terminal
    /// without Enter. A chat that can't take it (a CLI chat whose terminal ended) is skipped.
    fn talk_about(&mut self, id: &str, title: &str, window: &mut Window, cx: &mut Context<Self>) {
        let chats: Vec<(u64, String, bool, bool)> = self.layout.all().into_iter()
            .filter(|(tab, _, _)| *tab == self.layout.active)
            .filter_map(|(_, pane, content)| match content { Content::Chat(s) => Some((pane, s)), _ => None })
            .map(|(pane, s)| {
                let bot = self.session(&s).is_some_and(|s| s.bot.is_some());
                let writable = match self.session(&s).is_some_and(|s| s.cli) {
                    true => self.cli_terminal(&s).is_some(),
                    false => self.chats.contains_key(&s),
                };
                (pane, s, bot, writable)
            })
            .collect();
        let Some(i) = pick_chat(chats.iter().map(|(_, _, bot, writable)| (*bot, *writable))) else { return };
        let (pane, session) = (chats[i].0, chats[i].1.clone());
        let text = format!("About todo {id} ({title}): ");
        self.history.leave(self.layout.focused().0);
        self.layout.focus(pane);
        self.send_layout(waddle_protocol::wire::LayoutOp::Focus { pane });
        if let Some(address) = self.cli_terminal(&session) {
            self.client.send(ClientMsg::TermPaste { address, text });
            self.focus_pane(window, cx);
        } else if let Some(chat) = self.chats.get(&session).cloned() {
            chat.update(cx, |c, cx| c.insert_text(&text, window, cx));
        }
    }
}

/// The details' panel.
fn detail_card() -> Stateful<Div> {
    let style = theme::style();
    let radius = theme::card_radius();
    div().id("todo-detail").relative().flex_1().min_w_0().h_full().flex().flex_col()
        .px(theme::CONTENT_PAD).py(theme::PANEL_PAD).rounded(radius)
        .bg(style.card.unwrap_or_else(theme::surface)).border_1().border_color(theme::divider())
        .children(theme::highlight(radius))
}

/// A small pill tinted with `color`, for links and the `+N` after them.
fn pill_box(color: Hsla) -> Div {
    div().flex_none().flex().items_center().gap(theme::ROW_GAP).h(theme::META_LINE).px(theme::ICON_GAP)
        .rounded(theme::capsule(theme::RADIUS_SM)).bg(color.opacity(0.13)).text_xs().text_color(color).overflow_hidden()
}

/// A button's corner radius: a capsule when the theme draws capsules.
fn button_radius() -> Pixels {
    px(theme::capsule(theme::RADIUS_SM).0 * theme::REM)
}

/// A button at the bottom of the details.
pub(super) fn detail_button(id: impl Into<ElementId>, icon: IconName, label: &'static str, cx: &App) -> Button {
    let bg = theme::style().glass_hover.unwrap_or_else(|| theme::text().opacity(0.08));
    Button::new(id).small().rounded(button_radius())
        .custom(ButtonCustomVariant::new(cx).color(bg).foreground(theme::secondary()).hover(Hsla { a: (bg.a * 1.6).min(1.), ..bg }).hover_foreground(theme::text()).active(bg))
        .icon(Icon::new(icon).size(theme::ICON_XS))
        .label(label)
}

/// The index of the chat a todo goes to, from each chat's (is a bot, can take text): the first
/// one that can take it, bots before the rest.
fn pick_chat(chats: impl Iterator<Item = (bool, bool)>) -> Option<usize> {
    chats.enumerate().filter(|(_, (_, writable))| *writable).min_by_key(|(_, (bot, _))| !bot).map(|(i, _)| i)
}

/// A description's non-empty lines as plain text, list markers dropped, joined with " · ".
fn preview(description: &str) -> String {
    let lines: Vec<String> = description.lines().map(str::trim).filter(|l| !l.is_empty()).map(|l| {
        let l = l.strip_prefix("- ").or_else(|| l.strip_prefix("* ")).unwrap_or(l);
        let l = l.strip_prefix("[ ] ").or_else(|| l.strip_prefix("[x] ")).unwrap_or(l);
        let l = l.trim_start_matches(|c: char| c.is_ascii_digit()).strip_prefix(". ").filter(|_| l.starts_with(|c: char| c.is_ascii_digit())).unwrap_or(l);
        plain(l)
    }).collect();
    lines.join(" · ")
}

/// A markdown line as plain text: `[text](url)` as its text, without backticks.
fn plain(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        match after.find("](").map(|close| (close, &after[close + 2..])) {
            Some((close, tail)) if tail.contains(')') => {
                out.push_str(&rest[..open]);
                out.push_str(&after[..close]);
                rest = &tail[tail.find(')').unwrap() + 1..];
            }
            _ => {
                out.push_str(&rest[..=open]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out.replace('`', "")
}

#[cfg(test)]
mod tests {
    #[test]
    fn todo_goes_to_the_first_writable_chat_bots_first() {
        // (bot, writable)
        assert_eq!(super::pick_chat([(false, true), (true, false), (true, true)].into_iter()), Some(2));
        assert_eq!(super::pick_chat([(false, false), (false, true), (false, true)].into_iter()), Some(1));
        assert_eq!(super::pick_chat([(true, false)].into_iter()), None);
    }

    #[test]
    fn markdown_lines_read_as_plain_text() {
        assert_eq!(super::plain("[COR-1545](https://linear.app/x). Picked up on `~/dev` [a] b"), "COR-1545. Picked up on ~/dev [a] b");
    }

    #[test]
    fn description_lines_join_without_list_markers() {
        let d = "Two datasheets, from Klaas (2026-12-15).\n\n- [M585H19D_1550.docx](https://x)\n* [CGI 2026.docx](https://y)\n1. one\n- [x] done\n- [ ] open";
        assert_eq!(super::preview(d), "Two datasheets, from Klaas (2026-12-15). · M585H19D_1550.docx · CGI 2026.docx · one · done · open");
    }
}
