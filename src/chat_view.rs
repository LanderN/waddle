//! One session's chat: the transcript as messages, collapsed tool calls with their diffs and
//! images, permission requests, and the composer.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_kit::component::text::TextView;
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::Value;

use crate::app::Paddock;
use crate::chat::{Item, Tool, Transcript, image_message, tool_summary};
use crate::theme;

pub struct ChatView {
    pub session: String,
    app: WeakEntity<Paddock>,
    transcript: Transcript,
    scroller: Entity<MessageScrollerState>,
    input: Entity<TextareaState>,
    /// Tool calls the owner opened, by item index.
    open: HashSet<usize>,
    /// Images pasted into the composer: mime type and bytes.
    attachments: Vec<(String, Vec<u8>)>,
    _poll: Task<()>,
    _subscription: Subscription,
}

impl ChatView {
    pub fn new(session: String, app: WeakEntity<Paddock>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let transcript = Transcript::open(&session);
        let rows = transcript.items.len() + 1;
        let scroller = cx.new(|cx| MessageScrollerState::new(rows, cx));
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 12)
            .placeholder("Message  (Enter sends, Shift+Enter for a new line, Esc interrupts)")
            .submit_on_enter(true));
        let subscription = cx.subscribe_in(&input, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { shift: false, .. } = ev {
                this.submit(window, cx);
            }
        });
        // The bridge appends to the transcript; read what is new a few times a second.
        let poll = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(150)).await;
            let alive = this.update(cx, |this, cx| {
                let before = this.transcript.items.len();
                if this.transcript.poll() {
                    let after = this.transcript.items.len();
                    this.scroller.update(cx, |s, cx| {
                        if after > before { s.append(after - before, cx); }
                        // The last row holds the streaming text and the working marker.
                        s.remeasure_items(before.saturating_sub(1)..after + 1, cx);
                    });
                    cx.notify();
                }
            });
            if alive.is_err() { break }
        });
        input.update(cx, |s, cx| s.focus(window, cx));
        ChatView { session, app, transcript, scroller, input, open: HashSet::new(), attachments: vec![],
            _poll: poll, _subscription: subscription }
    }

    pub fn context(&self) -> Option<(u64, u64)> {
        self.transcript.context
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_string();
        if text.is_empty() && self.attachments.is_empty() { return }
        let line = if self.attachments.is_empty() { text } else { image_message(&text, &self.attachments) };
        self.attachments.clear();
        self.input.update(cx, |s, cx| s.set_value("", window, cx));
        let id = self.session.clone();
        self.app.update(cx, |app, cx| app.send(&id, line, false, cx)).ok();
    }

    fn interrupt(&mut self, cx: &mut Context<Self>) {
        let id = self.session.clone();
        self.app.update(cx, |app, cx| app.interrupt(&id, cx)).ok();
    }

    fn answer(&mut self, request_id: &str, input: &Value, allow: bool, cx: &mut Context<Self>) {
        let response = if allow {
            serde_json::json!({"behavior": "allow", "updatedInput": input})
        } else {
            serde_json::json!({"behavior": "deny", "message": "The owner denied this. Ask in chat if you need it."})
        };
        let line = serde_json::json!({"type": "control_response",
            "response": {"subtype": "success", "request_id": request_id, "response": response}}).to_string();
        let id = self.session.clone();
        self.app.update(cx, |app, cx| app.send(&id, line, true, cx)).ok();
    }

    fn paste(&mut self, item: &ClipboardItem) -> bool {
        let mut took = false;
        for entry in item.entries() {
            if let ClipboardEntry::Image(image) = entry {
                let mime = match image.format {
                    ImageFormat::Png => "image/png",
                    ImageFormat::Jpeg => "image/jpeg",
                    ImageFormat::Gif => "image/gif",
                    ImageFormat::Webp => "image/webp",
                    _ => continue,
                };
                self.attachments.push((mime.into(), image.bytes.clone()));
                took = true;
            }
        }
        took
    }

    fn row(&mut self, ix: usize, working: bool, cx: &mut Context<Self>) -> AnyElement {
        let Some(item) = self.transcript.items.get(ix) else {
            // The last row: the reply still streaming, or a marker while claude works.
            let partial = self.transcript.partial.clone();
            let streaming = !partial.is_empty();
            return div().px_4().pb_3()
                .when(streaming, |d| d.child(TextView::markdown(("partial", ix), partial).selectable(true)))
                .when(!streaming && working, |d| d.child(div().text_color(theme::accent()).text_sm().child("working…")))
                .into_any_element();
        };
        let entity = cx.entity().downgrade();
        match item {
            Item::User { text, images } => div().px_4().py_2().flex().justify_end().child(
                div().max_w(relative(0.85)).px_3().py_2().rounded_md().bg(theme::surface()).flex().flex_col().gap_2()
                    .children(images.iter().map(|i| image_el(i.clone())))
                    .when(!text.is_empty(), |d| d.child(TextView::markdown(("user", ix), text.clone()).selectable(true))))
                .into_any_element(),
            Item::Assistant { text } => div().px_4().py_2()
                .child(TextView::markdown(("assistant", ix), text.clone()).selectable(true))
                .into_any_element(),
            Item::Tool(tool) => {
                let open = self.open.contains(&ix);
                let mark = match (&tool.result, tool.is_error) {
                    (None, _) => theme::accent(),
                    (Some(_), true) => theme::red(),
                    (Some(_), false) => theme::dim(),
                };
                div().px_4().py(px(2.)).flex().flex_col()
                    .child(div().id(("tool", ix)).flex().gap_2().items_center().text_sm().cursor_pointer()
                        .rounded_sm().px_1().hover(|s| s.bg(theme::surface()))
                        .on_click(move |_, _, cx| { entity.update(cx, |this, cx| {
                            if !this.open.remove(&ix) { this.open.insert(ix); }
                            this.scroller.update(cx, |s, cx| { s.remeasure_items(ix..ix + 1, cx); });
                            cx.notify();
                        }).ok(); })
                        .child(div().text_color(mark).child(if open { "▾" } else { "▸" }))
                        .child(div().flex_none().text_color(theme::muted()).font_weight(FontWeight::MEDIUM).child(tool.name.clone()))
                        .child(div().min_w_0().truncate().text_color(theme::dim()).child(tool_summary(&tool.name, &tool.input))))
                    .when(open, |d| d.child(tool_body(tool)))
                    .children(tool.images.iter().map(|i| div().pl_5().pt_1().child(image_el(i.clone()))))
                    .into_any_element()
            }
            Item::Permission { request_id, tool, input, answer } => {
                let (rid, inp) = (request_id.clone(), input.clone());
                let (rid2, inp2) = (request_id.clone(), input.clone());
                let (allow_e, deny_e) = (entity.clone(), entity);
                div().px_4().py_2().child(div().p_3().rounded_md().border_1()
                    .border_color(if answer.is_none() { theme::amber() } else { theme::border() })
                    .flex().flex_col().gap_2()
                    .child(div().text_sm().text_color(theme::amber()).child(format!("{tool} wants permission")))
                    .child(div().text_xs().text_color(theme::dim()).child(tool_summary(tool, input)))
                    .child(div().p_2().rounded_sm().bg(theme::canvas()).max_h(px(320.)).overflow_hidden()
                        .child(tool_input(tool, input)))
                    .child(match answer {
                        None => div().flex().gap_2()
                            .child(pill(("allow", ix), "Allow", theme::accent(), move |_, cx| {
                                allow_e.update(cx, |this, cx| this.answer(&rid, &inp, true, cx)).ok();
                            }))
                            .child(pill(("deny", ix), "Deny", theme::surface(), move |_, cx| {
                                deny_e.update(cx, |this, cx| this.answer(&rid2, &inp2, false, cx)).ok();
                            })),
                        Some(true) => div().text_sm().text_color(theme::green()).child("Allowed"),
                        Some(false) => div().text_sm().text_color(theme::dim()).child("Denied"),
                    })).into_any_element()
            }
            Item::Restarted => div().px_4().py_3().text_sm().text_color(theme::dim()).flex().justify_center()
                .child("── context restarted with MEMORY.md ──").into_any_element(),
            Item::Info(text) => div().px_4().py_2().text_sm().text_color(theme::dim()).child(text.clone()).into_any_element(),
            Item::Notice(text) => div().px_4().py_1().text_sm().text_color(theme::red()).child(text.clone()).into_any_element(),
        }
    }
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let working = self.app.upgrade().map(|a| a.read(cx).word(&self.session) == "working").unwrap_or(false);
        let entity = cx.entity().downgrade();
        let paste_entity = entity.clone();
        let _ = window;
        div().size_full().flex().flex_col().min_h_0()
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" { this.interrupt(cx); }
            }))
            .child(div().flex_1().min_h_0().child(
                MessageScroller::new("messages", self.scroller.clone(), move |ix, _window, cx| {
                    entity.update(cx, |this, cx| this.row(ix, working, cx))
                        .unwrap_or_else(|_| div().into_any_element())
                }).size_full()))
            .child(div().p_3().border_t_1().border_color(theme::border()).flex().flex_col().gap_2()
                .when(!self.attachments.is_empty(), |d| d.child(div().flex().gap_2().items_center()
                    .children(self.attachments.iter().map(|(mime, bytes)| {
                        let format = if mime == "image/png" { ImageFormat::Png } else { ImageFormat::Jpeg };
                        div().size(px(48.)).rounded_sm().overflow_hidden()
                            .child(img(Arc::new(Image::from_bytes(format, bytes.clone()))).size_full().object_fit(ObjectFit::Cover))
                    }))
                    .child(div().id("clear-attachments").text_sm().text_color(theme::dim()).cursor_pointer()
                        .child("remove images")
                        .on_click(cx.listener(|this, _, _, cx| { this.attachments.clear(); cx.notify(); })))))
                .child(div().flex().gap_2().items_end()
                    .child(div().flex_1().child(Textarea::new(&self.input).on_paste(move |item, _, cx| {
                        paste_entity.update(cx, |this, cx| { let took = this.paste(item); cx.notify(); took }).unwrap_or(false)
                    })))
                    .when(working, |d| d.child(pill("stop", "Stop", theme::surface(), {
                        let e = cx.entity().downgrade();
                        move |_, cx| { e.update(cx, |this, cx| this.interrupt(cx)).ok(); }
                    })))))
    }
}

fn mono(text: String, color: Hsla) -> Div {
    div().font_family("Noto Sans Mono").text_xs().text_color(color).whitespace_normal().child(text)
}

/// A tool call's input: an edit as removed and added lines, a command as itself, else its JSON.
fn tool_input(name: &str, input: &Value) -> Div {
    let edits: Vec<(String, String)> = match name {
        "Edit" => vec![(str_of(&input["old_string"]), str_of(&input["new_string"]))],
        "MultiEdit" => input["edits"].as_array().into_iter().flatten()
            .map(|e| (str_of(&e["old_string"]), str_of(&e["new_string"]))).collect(),
        "Write" => vec![(String::new(), str_of(&input["content"]))],
        _ => vec![],
    };
    let mut body = div().flex().flex_col().gap_1();
    if edits.is_empty() {
        let text = match name {
            "Bash" => str_of(&input["command"]),
            _ => serde_json::to_string_pretty(input).unwrap_or_default(),
        };
        return body.child(mono(clip(&text, 40), theme::muted()));
    }
    for (old, new) in edits {
        body = body.children(old.lines().take(60).map(|l| mono(format!("- {l}"), theme::red())))
            .children(new.lines().take(60).map(|l| mono(format!("+ {l}"), theme::green())));
    }
    body
}

/// An expanded tool call: its input and output.
fn tool_body(tool: &Tool) -> impl IntoElement {
    let mut body = div().ml_5().my_1().p_2().rounded_sm().bg(theme::canvas()).flex().flex_col().gap_1()
        .max_h(px(480.)).overflow_hidden()
        .child(tool_input(&tool.name, &tool.input));
    if let Some(out) = &tool.result
        && !out.is_empty() {
            body = body.child(div().h(px(1.)).bg(theme::border()))
                .child(mono(clip(out, 40), if tool.is_error { theme::red() } else { theme::dim() }));
        }
    body
}

fn str_of(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

/// The first `lines` lines of a text, with a count of the rest.
fn clip(text: &str, lines: usize) -> String {
    let total = text.lines().count();
    let mut out: String = text.lines().take(lines).collect::<Vec<_>>().join("\n");
    if total > lines { out += &format!("\n… {} more lines", total - lines) }
    out
}

fn image_el(image: Arc<Image>) -> impl IntoElement {
    img(image).max_w(px(480.)).max_h(px(360.)).object_fit(ObjectFit::Contain)
}

/// A small text button.
pub fn pill(id: impl Into<ElementId>, label: &'static str, bg: Hsla, on_click: impl Fn(&mut Window, &mut App) + 'static) -> Stateful<Div> {
    let fg = if bg == theme::accent() { theme::background() } else { theme::ink() };
    div().id(id).flex_none().h(px(26.)).px_3().flex().items_center().justify_center().rounded_sm()
        .bg(bg).text_color(fg).text_sm().font_weight(FontWeight::MEDIUM).cursor_pointer()
        .hover(|s| s.opacity(0.85))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(label)
}
