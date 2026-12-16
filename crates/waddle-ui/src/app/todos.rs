//! The Todos pane: the owner's todo list as a board with a column per open status, and the last
//! week's closed todos behind a toggle. A card's check mark closes it as done; dragging it to
//! another column moves it there. Clicking a card hands a reference to it to a chat in the same
//! tab, a bot's first (see `Waddle::talk_about`).

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::prelude::*;
use gpui_kit::*;
use waddle_protocol::layout::Content;
use waddle_protocol::model::ReviewState;
use waddle_protocol::todo::{LinkState, Todo, TodoStatus, link_label};
use waddle_protocol::wire::ClientMsg;

use super::Waddle;
use crate::theme;

/// Below this pane width, in rems, the columns stack.
const BOARD_MIN: f32 = 720. / theme::REM;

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

impl Waddle {
    pub(super) fn todos_pane(&self, pane: u64, cx: &mut Context<Self>) -> AnyElement {
        let width = self.widths.borrow().get(&pane).map(|w| w.get()).unwrap_or(0.);
        let closed: Vec<&Todo> = {
            let mut c: Vec<&Todo> = self.todos.iter().filter(|t| !t.status.is_open()).collect();
            c.sort_by(|a, b| b.closed_at.cmp(&a.closed_at));
            c
        };
        let toggle = (!closed.is_empty()).then(|| {
            div().id("todos-closed").flex_none().text_xs().text_color(theme::faint()).cursor_pointer()
                .hover(|s| s.text_color(theme::secondary()))
                .child(format!("{} closed this week · {}", if self.show_closed { "Hide" } else { "Show" }, closed.len()))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.show_closed = !this.show_closed;
                    cx.notify();
                }))
        });
        let mut columns: Vec<AnyElement> = TodoStatus::OPEN.iter().map(|&status| {
            let todos: Vec<&Todo> = self.todos.iter().filter(|t| t.status == status).collect();
            self.todo_column(status.title(), Some(status), &todos, cx)
        }).collect();
        if self.show_closed {
            columns.push(self.todo_column("Closed this week", None, &closed, cx));
        }
        // Side by side, columns stretch to the tallest so a card drops anywhere below the last one.
        let board = div().flex().gap(theme::PANE_GAP)
            .map(|d| if width < BOARD_MIN { d.flex_col() } else { d.flex_row().items_stretch() })
            .children(columns);
        div().id(("todos", pane as usize)).size_full().overflow_y_scrollbar().p(theme::PANEL_PAD)
            .flex().flex_col().gap(theme::PANE_GAP)
            .children(toggle)
            .child(board)
            .into_any_element()
    }

    /// A column of cards. An open column takes the cards dropped on it.
    fn todo_column(&self, title: &str, status: Option<TodoStatus>, todos: &[&Todo], cx: &mut Context<Self>) -> AnyElement {
        let heading = div().flex_none().px(theme::TIGHT_GAP).text_xs().text_color(theme::faint())
            .child(format!("{title} · {}", todos.len()));
        let column = div().id(SharedString::from(format!("todo-col-{title}"))).flex_1().min_w_0().w_full()
            .flex().flex_col().gap(theme::CARD_GAP).p(theme::TIGHT_GAP).rounded(theme::RADIUS_LG).bg(theme::sidebar())
            .child(heading)
            .children(todos.iter().map(|t| self.todo_card(t, cx)));
        match status {
            Some(status) => column
                .drag_over::<TodoDrag>(|s, _, _, _| s.bg(theme::selected()))
                .on_drop(cx.listener(move |this, drag: &TodoDrag, _, cx| this.set_todo_status(&drag.id, status, cx)))
                .into_any_element(),
            None => column.into_any_element(),
        }
    }

    fn todo_card(&self, todo: &Todo, cx: &mut Context<Self>) -> AnyElement {
        let id = todo.id.clone();
        let note = todo.waiting_on.clone().filter(|_| todo.status == TodoStatus::Waiting)
            .or_else(|| todo.description.as_deref().map(preview).filter(|p| !p.is_empty()));
        let links = div().flex().flex_wrap().gap_x(theme::SUBLINE_GAP).gap_y(theme::ROW_GAP)
            .children(todo.links.iter().enumerate().map(|(i, url)| self.todo_link(&id, i, url)));
        let check = todo.status.is_open().then(|| {
            let id = id.clone();
            div().id(SharedString::from(format!("todo-done-{id}"))).flex_none().p(theme::ROW_GAP).rounded(theme::RADIUS_SM)
                .text_color(theme::faint()).cursor_pointer()
                .hover(|s| s.bg(theme::selected()).text_color(theme::success()))
                .child(Icon::new(IconName::Check).size(theme::ICON_SM))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.set_todo_status(&id, TodoStatus::Done, cx);
                }))
        });
        let (talk_id, talk_title) = (id.clone(), todo.title.clone());
        div().id(SharedString::from(format!("todo-{id}"))).flex().flex_col().gap(theme::ROW_GAP)
            .px(theme::CARD_ROW_PAD_X).py(theme::CARD_ROW_PAD_Y).rounded(theme::RADIUS)
            .bg(theme::surface()).border_1().border_color(theme::divider()).cursor_pointer()
            .hover(|s| s.border_color(theme::faint()))
            .when(!todo.status.is_open(), |d| d.opacity(theme::ENDED_OPACITY))
            .child(div().flex().items_start().gap(theme::ICON_GAP)
                .child(div().flex_1().min_w_0().text_sm().text_color(theme::text()).child(todo.title.clone()))
                .children(check))
            .children(note.map(|n| div().text_xs().text_color(theme::faint()).line_clamp(3).child(n)))
            .when(!todo.links.is_empty(), |d| d.child(links))
            .when(todo.status.is_open(), |d| {
                let drag = TodoDrag { id: id.clone(), title: todo.title.clone().into() };
                d.on_drag(drag, |drag, _, _, cx| cx.new(|_| drag.clone()))
            })
            .on_click(cx.listener(move |this, _, window, cx| this.talk_about(&talk_id, &talk_title, window, cx)))
            .into_any_element()
    }

    /// A link as its reference, coloured and with an icon by its state as GitLab and Linear show it.
    fn todo_link(&self, todo: &str, i: usize, url: &str) -> AnyElement {
        let (icon, color): (Option<IconName>, Hsla) = match self.link_states.get(url) {
            Some(LinkState::Mr { state, blocked }) => match state {
                ReviewState::Merged => (Some(IconName::GitMerge), rgb(0x1f75cb).into()),
                ReviewState::Closed => (Some(IconName::GitPullRequestClosed), rgb(0xdd2b0e).into()),
                ReviewState::Draft => (Some(IconName::GitPullRequestDraft), theme::faint()),
                ReviewState::Open if *blocked => (Some(IconName::GitPullRequest), rgb(0xab6100).into()),
                ReviewState::Open => (Some(IconName::GitPullRequest), rgb(0x108548).into()),
            },
            Some(LinkState::Issue { kind, color, .. }) => {
                let icon = match kind.as_str() {
                    "completed" => IconName::CircleCheck,
                    "canceled" => IconName::CircleX,
                    _ => IconName::CircleAlert,
                };
                let color = u32::from_str_radix(color.trim_start_matches('#'), 16).map(|c| rgb(c).into()).unwrap_or(theme::secondary());
                (Some(icon), color)
            }
            None => (None, theme::secondary()),
        };
        let url = url.to_string();
        div().id(SharedString::from(format!("todo-link-{todo}-{i}"))).flex().items_center().gap(theme::ROW_GAP)
            .text_xs().text_color(color).cursor_pointer().hover(|s| s.underline())
            .children(icon.map(|i| Icon::new(i).size(theme::ICON_XS)))
            .child(link_label(&url))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                cx.open_url(&url);
            })
            .into_any_element()
    }

    /// Moves the card at once; the server's `TodosChanged` follows.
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
