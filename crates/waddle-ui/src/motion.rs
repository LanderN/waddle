//! Motion: the durations and easing every view animates with, and the pieces that move. Nothing
//! here asks for a frame once it is at rest, and with reduced motion everything is in place at once.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::base::animation::{Lerp, cubic_bezier};
use gpui_kit::base::{TextViewMotion, Transition, TransitionState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use web_time::Instant;

use crate::theme;

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// The sidebar sliding and panes moving to a new place.
pub const PLACE: Duration = ms(260);
/// The thumb of a segmented choice gliding to another option.
pub const GLIDE: Duration = ms(240);
/// Cards moving to a new place in their list.
pub const REORDER: Duration = ms(320);
/// A dialog opening, and closing.
pub const OPEN: Duration = ms(220);
pub const CLOSE: Duration = ms(140);
/// An alert sliding in or out.
pub const ALERT: Duration = ms(280);
/// A colour changing.
pub const FADE: Duration = ms(300);
/// A row or card lighting up under the pointer or as the selected one, and going out.
const LIT: Duration = ms(120);
const UNLIT: Duration = ms(220);
/// A chevron turning, and one control or icon turning into another.
pub const TURN: Duration = ms(200);
/// Content opening and closing below its row.
pub const UNFOLD: Duration = ms(240);
/// A row appearing in a chat.
const ARRIVE: Duration = ms(280);

/// How far a dialog or a chat's row rises while it opens, and an alert slides in from the right.
const RISE: f32 = 10.;
const SLIDE: f32 = 30.;
/// The size an image that comes from nowhere in particular grows from.
const SMALLER: f32 = 0.95;

fn ease(t: f32) -> f32 {
    cubic_bezier(0.2, 0.8, 0.2, 1.)(t)
}

/// The policy for `gpui_kit::base::transition` over `duration`.
pub fn over(duration: Duration) -> Transition {
    Transition::new(duration).ease(ease)
}

/// A run from 0 to 1, for things that move together and start again from where they are.
#[derive(Clone, Copy, Default)]
pub struct Run(Option<Instant>);

impl Run {
    pub fn start(&mut self) {
        self.0 = Some(Instant::now());
    }

    pub fn stop(&mut self) {
        self.0 = None;
    }

    /// The eased progress of a run that takes `duration`; none once it is over.
    pub fn at(&self, duration: Duration) -> Option<f32> {
        let t = self.0?.elapsed().as_secs_f32() / duration.as_secs_f32();
        (t < 1.).then(|| ease(t))
    }
}

/// How far something is shown, from 0 to 1. It starts hidden, so the first `sample` already opens it.
#[derive(Default)]
pub struct Shown {
    state: TransitionState<f32>,
    started: Cell<bool>,
}

impl Shown {
    pub fn sample(&self, on: bool, open: Duration, close: Duration, window: &mut Window, cx: &mut App) -> f32 {
        if !self.started.replace(true) {
            self.state.sample(0., over(open), window, cx);
        }
        self.state.sample(if on { 1. } else { 0. }, over(if on { open } else { close }), window, cx).value
    }
}

/// The way from `a` to `b`, `t` of it done.
pub fn between(a: Bounds<Pixels>, b: Bounds<Pixels>, t: f32) -> Bounds<Pixels> {
    Bounds::new(a.origin.lerp(&b.origin, t), size(a.size.width.lerp(&b.size.width, t), a.size.height.lerp(&b.size.height, t)))
}

/// Something at `place` that is `shown` this far, growing slightly around its centre.
pub fn grown(place: Bounds<Pixels>, shown: f32) -> Bounds<Pixels> {
    Bounds::centered_at(place.center(), place.size.map(|s| s * SMALLER.lerp(&1., shown)))
}

/// `child`, filling its parent, as a dialog that is `shown` this far: it fades in and rises.
pub fn risen(shown: f32, child: impl IntoElement) -> Div {
    div().absolute().left_0().top(px(RISE * (1. - shown))).size_full().opacity(shown).child(child)
}

/// A light's level, from 0 to 1; none until it is first drawn.
#[derive(Default)]
struct Light {
    from: f32,
    to: Option<f32>,
    run: Run,
}

impl Light {
    /// Turns it `on` or off, at once when `still`; its level now and whether that still changes.
    fn set(&mut self, on: bool, still: bool) -> (f32, bool) {
        let target = f32::from(on);
        let level = |s: &Self| {
            let to = s.to.unwrap_or(target);
            let t = s.run.at(if to > 0. { LIT } else { UNLIT });
            (t.map_or(to, |t| s.from.lerp(&to, t)), t.is_some())
        };
        if self.to != Some(target) {
            self.from = level(self).0;
            if self.to.is_none() || still { self.run.stop() } else { self.run.start() }
            self.to = Some(target);
        }
        level(self)
    }
}

/// Fills its parent, rounded by `radius`, with `colour` while `on` or, with `hover`, under the
/// pointer, fading in and out. It goes before the parent's other children, which it lies behind; the
/// parent has an id.
pub fn light(on: bool, hover: bool, colour: Hsla, radius: Rems) -> impl IntoElement {
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |bounds, hitbox, window, cx| {
            let under = hover && hitbox.is_hovered(window);
            let state = window.use_keyed_state("light", cx, |_, _| Light::default());
            let still = cx.reduce_motion();
            let (level, moving) = state.update(cx, |s, _| s.set(on || under, still));
            if moving { window.request_animation_frame() }
            if level > 0. {
                let radius = radius.to_pixels(window.rem_size()).min(bounds.size.height / 2.);
                window.paint_quad(fill(bounds, colour.opacity(level)).corner_radii(radius));
            }
            if hover {
                let view = window.current_view();
                window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture && hitbox.is_hovered(window) != under { cx.notify(view) }
                });
            }
        },
    ).absolute().inset_0()
}

/// A row on its way into a chat.
#[derive(Clone)]
pub struct Arrival {
    run: Run,
    content: Rc<Content>,
}

impl Arrival {
    pub fn now() -> Self {
        let mut run = Run::default();
        run.start();
        Arrival { run, content: Rc::default() }
    }

    pub fn running(&self) -> bool {
        self.run.at(ARRIVE).is_some()
    }

    /// `child` as it fades in and rises while its place opens.
    pub fn show(this: Option<&Self>, child: AnyElement, window: &Window, cx: &App) -> AnyElement {
        let Some((shown, content)) = this.filter(|_| !cx.reduce_motion()).and_then(|a| Some((a.run.at(ARRIVE)?, a.content.clone()))) else { return child };
        window.request_animation_frame();
        let fold = Fold { open: true, shown, closed: px(0.), content };
        fold.show(|| div().relative().top(px(RISE * (1. - shown))).child(child)).unwrap_or_else(|| div().into_any_element())
    }
}

/// How far from its place an alert that is `shown` this far stands.
pub fn alert_offset(shown: f32) -> Pixels {
    px(-SLIDE * (1. - shown))
}

/// Draws `child` as usual but out of the mouse's reach: something on its way out takes no clicks.
pub fn inert(child: impl IntoElement) -> Moved {
    Moved { child: child.into_any_element(), how: How::Inert }
}

/// Where a highlight stands and how round it is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Place {
    pub bounds: Bounds<Pixels>,
    pub radius: Pixels,
}

/// The place an item was laid out at this frame, for a `Glide` to go to.
pub type Mark = Rc<Cell<Option<Place>>>;

/// Records its parent's place in `mark`; the parent is `relative()` and rounded by `radius`.
pub fn mark(mark: &Mark, radius: Rems) -> impl IntoElement + use<> {
    let mark = mark.clone();
    let place = move |bounds: Bounds<Pixels>, window: &mut Window, _: &mut App| {
        let radius = radius.to_pixels(window.rem_size()).min(bounds.size.height / 2.);
        mark.set(Some(Place { bounds, radius }));
    };
    canvas(place, |_, _, _, _| {}).absolute().inset_0()
}

/// Where a highlight is while it goes from one item to another, relative to what holds the items, so
/// scrolling carries it along.
#[derive(Default)]
pub struct Glide {
    on: Option<ElementId>,
    from: Place,
    drawn: Option<Place>,
    run: Run,
}

impl Glide {
    /// Puts the highlight on item `on`, at once when `still`; whether it is still on its way there.
    pub fn to(&mut self, on: Option<ElementId>, still: bool) -> bool {
        if self.on != on {
            match self.drawn {
                Some(at) if on.is_some() && !still => { self.from = at; self.run.start() }
                _ => self.run.stop(),
            }
            self.on = on;
        }
        self.run.at(GLIDE).is_some()
    }

    /// Where to draw the highlight in window coordinates, for its item at `target` in a holder at
    /// `origin` seen through `view`. It is at `target` at once when either end is out of view.
    pub fn draw(&mut self, target: Option<Place>, origin: Point<Pixels>, view: Bounds<Pixels>) -> Option<Place> {
        let to = target.map(|p| Place { bounds: p.bounds - origin, ..p });
        let seen = |p: Place| view.intersects(&(p.bounds + origin));
        self.drawn = match (to, self.run.at(GLIDE)) {
            (Some(to), Some(t)) if seen(self.from) && seen(to) => {
                Some(Place { bounds: between(self.from.bounds, to.bounds, t), radius: self.from.radius.lerp(&to.radius, t) })
            }
            _ => to,
        };
        self.drawn.map(|p| Place { bounds: p.bounds + origin, ..p })
    }
}

/// The items of a list that glide to their new place when their order changes; a new one fades in and
/// a removed one leaves its fading shape. Their places are relative to `Order::start`, so scrolling
/// moves nothing.
#[derive(Clone, Default)]
pub struct Order(Rc<RefCell<OrderState>>);

#[derive(Default)]
struct OrderState {
    keys: Vec<SharedString>,
    items: HashMap<SharedString, Item>,
    gone: Vec<Bounds<Pixels>>,
    origin: Point<Pixels>,
    /// The height it is seen through: an item comes from no further away.
    view: Pixels,
    run: Run,
}

struct Item {
    drawn: Bounds<Pixels>,
    /// Where it started from its place in the list; none until it is laid out there.
    from: Option<Pixels>,
    new: bool,
}

impl Order {
    /// Takes in this frame's items, in place at once when `still`; whether they still move.
    pub fn set(&self, keys: Vec<SharedString>, still: bool) -> bool {
        let s = &mut *self.0.borrow_mut();
        if s.keys != keys {
            let first = s.keys.is_empty();
            s.gone.clear();
            let gone = &mut s.gone;
            s.items.retain(|k, item| {
                let kept = keys.contains(k);
                if !kept { gone.push(item.drawn) }
                (item.from, item.new) = (None, false);
                kept
            });
            s.keys = keys;
            if first || still { s.run.stop() } else { s.run.start() }
        }
        s.run.at(REORDER).is_some()
    }

    /// Goes before the items: where they are measured from, and the shapes of removed ones, filled
    /// with `fill` and rounded by `radius`.
    pub fn start(&self, fill: Hsla, radius: Rems) -> impl IntoElement + use<> {
        let (state, painted) = (self.0.clone(), self.0.clone());
        canvas(
            move |bounds, window, _| {
                let mut s = state.borrow_mut();
                (s.origin, s.view) = (bounds.origin, window.content_mask().bounds.size.height);
            },
            move |bounds, _, window, _| {
                let s = painted.borrow();
                let Some(t) = s.run.at(REORDER) else { return };
                for &gone in &s.gone {
                    window.paint_quad(gpui_kit::fill(gone + bounds.origin, fill.opacity(1. - t)).corner_radii(radius.to_pixels(window.rem_size())));
                }
            },
        ).absolute().top_0().left_0()
    }

    pub fn item(&self, key: SharedString, child: impl IntoElement) -> Moved {
        Moved { child: child.into_any_element(), how: How::Ordered(self.clone(), key) }
    }

    /// How visible `key` is: a new item fades in.
    pub fn opacity(&self, key: &SharedString) -> f32 {
        let s = self.0.borrow();
        let new = s.items.get(key).is_none_or(|i| i.new);
        s.run.at(REORDER).filter(|_| new).unwrap_or(1.)
    }

    /// How far to draw item `key` from `bounds`, its place in the list.
    fn offset(&self, key: &SharedString, bounds: Bounds<Pixels>) -> Pixels {
        let s = &mut *self.0.borrow_mut();
        let place = bounds - s.origin;
        let (t, view) = (s.run.at(REORDER).unwrap_or(1.), s.view);
        let new = !s.items.contains_key(key);
        let item = s.items.entry(key.clone()).or_insert(Item { drawn: place, from: None, new });
        let from = *item.from.get_or_insert((item.drawn.origin.y - place.origin.y).clamp(-view, view));
        let y = from * (1. - t);
        item.drawn = place + point(px(0.), y);
        y
    }
}

enum How {
    Inert,
    Ordered(Order, SharedString),
}

/// See `inert` and `Order::item`.
pub struct Moved {
    child: AnyElement,
    how: How,
}

impl Element for Moved {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) {
        match &self.how {
            // The mouse finds an element only inside the mask it was laid out under.
            How::Inert => window.with_content_mask(Some(ContentMask { bounds: Bounds::default() }), |window| self.child.prepaint(window, cx)),
            How::Ordered(order, key) => {
                let y = order.offset(key, bounds);
                window.with_element_offset(point(px(0.), y), |window| self.child.prepaint(window, cx))
            }
        };
    }

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), _: &mut (), window: &mut Window, cx: &mut App) {
        self.child.paint(window, cx);
    }
}

/// A fill and its rim. Where there is none, it is the colour it fades to, clear, so it fades without
/// turning dark.
#[derive(Clone, PartialEq)]
pub struct Colours {
    pub fill: Hsla,
    pub rim: Hsla,
}

impl Lerp for Colours {
    fn lerp(&self, to: &Self, t: f32) -> Self {
        // As RGB: between two hues lie others that mean another status.
        let mix = |a: Hsla, b: Hsla| {
            let (a, b) = (a.to_rgb(), b.to_rgb());
            Hsla::from(Rgba { r: a.r.lerp(&b.r, t), g: a.g.lerp(&b.g, t), b: a.b.lerp(&b.b, t), a: a.a.lerp(&b.a, t) })
        };
        Colours { fill: mix(self.fill, to.fill), rim: mix(self.rim, to.rim) }
    }
}

/// The colours of a card or tile that is selected or not, fading from one to the other. Call it while
/// its view renders.
pub fn card_colours(id: impl Into<SharedString>, colours: Colours, window: &mut Window, cx: &mut App) -> Colours {
    let id = ElementId::from(id.into());
    gpui_kit::base::transition((id, "card"), colours, over(LIT), window, cx)
}

/// `theme::status_dot`, fading to its next colour. Call it while its view renders.
pub fn status_dot(id: impl Into<SharedString>, status: waddle_protocol::model::Status, window: &mut Window, cx: &mut App) -> Div {
    let id = ElementId::from(id.into());
    let c = gpui_kit::base::transition((id, "dot"), theme::dot_colours(status), over(FADE), window, cx);
    theme::dot(c)
}

/// How far a chevron has turned from pointing right to pointing down, as degrees for `rotate`.
pub fn turned(id: impl Into<SharedString>, open: bool, window: &mut Window, cx: &mut App) -> Radians {
    let id = ElementId::from(id.into());
    let degrees: f32 = gpui_kit::base::transition((id, "turn"), if open { 90. } else { 0. }, over(TURN), window, cx);
    radians(degrees.to_radians())
}

/// `off`, or `on` once it is `lit`, cross-fading in between. Both have the same size; the one on its
/// way out takes no clicks. Call it while its view renders.
pub fn swap(id: impl Into<ElementId>, lit: bool, off: impl FnOnce() -> AnyElement, on: impl FnOnce() -> AnyElement, window: &mut Window, cx: &mut App) -> AnyElement {
    let t: f32 = gpui_kit::base::transition((id.into(), "swap"), if lit { 1. } else { 0. }, over(TURN), window, cx);
    if t <= 0. { return off() }
    if t >= 1. { return on() }
    let (off, on) = if lit { (inert(off()).into_any_element(), on()) } else { (off(), inert(on()).into_any_element()) };
    div().relative()
        .child(div().opacity(1. - t).child(off))
        .child(div().absolute().top_0().left_0().opacity(t).child(on))
        .into_any_element()
}

/// Content that opens below its row and closes again: its height grows from nothing, or from what
/// shows of it while closed (`from`). Content that is open when it first shows is just there.
pub struct Fold {
    open: bool,
    shown: f32,
    closed: Pixels,
    content: Rc<Content>,
}

#[derive(Default)]
struct Content {
    size: Cell<Size<Pixels>>,
    /// The height of what stands in for it while it is closed (see `Fold::instead_of`).
    closed: Cell<Pixels>,
    /// Whether it was laid out since it last opened. Its first frame can take longer than the whole
    /// animation, which waits for it.
    ready: Cell<bool>,
}

pub fn fold(id: impl Into<ElementId>, open: bool, window: &mut Window, cx: &mut App) -> Fold {
    let id = id.into();
    let content = window.use_keyed_state((id.clone(), "content"), cx, |_, _| Rc::new(Content { ready: Cell::new(open), ..Content::default() }))
        .read(cx).clone();
    let on = open && content.ready.get();
    let shown = gpui_kit::base::transition((id, "fold"), if on { 1. } else { 0. }, over(UNFOLD), window, cx);
    if open && !on { window.request_animation_frame() }
    if !open && shown <= 0. { content.ready.set(false) }
    Fold { open, shown, closed: px(0.), content }
}

impl Fold {
    pub fn from(mut self, closed: Pixels) -> Self {
        self.closed = closed;
        self
    }

    /// How far it is open, from 0 to 1.
    pub fn level(&self) -> f32 {
        self.shown
    }

    pub fn shut(&self) -> bool {
        !self.open && self.shown <= 0.
    }

    /// The content as far as it is open; none when it is shut.
    pub fn show<E: IntoElement>(&self, content: impl FnOnce() -> E) -> Option<AnyElement> {
        if self.shut() { return None }
        let content = div().w_full().relative().child(content()).child(self.measure());
        let holder = div().flex_none().w_full();
        if self.shown >= 1. && self.open { return Some(holder.child(content).into_any_element()) }
        let height = self.closed.lerp(&self.content.size.get().height.max(self.closed), self.shown);
        // What shows while closed stays as it is.
        let opacity = if self.closed > px(0.) { 1. } else { self.shown };
        Some(self.held(holder.overflow_hidden().h(height).child(content.opacity(opacity))))
    }

    /// As `show`, for something in a line, which makes room for it to the side.
    pub fn show_across<E: IntoElement>(&self, content: impl FnOnce() -> E) -> Option<AnyElement> {
        if self.shut() { return None }
        let content = div().relative().flex_none().whitespace_nowrap().child(content()).child(self.measure());
        if self.shown >= 1. && self.open { return Some(content.into_any_element()) }
        let width = self.content.size.get().width * self.shown;
        Some(self.held(div().flex_none().flex().overflow_hidden().w(width).child(content.opacity(self.shown))))
    }

    /// As `show`, for something that takes the place of what the last `over` drew: one fades into
    /// the other. Their parent is `relative()`.
    pub fn over<E: IntoElement>(&self, content: impl FnOnce() -> E) -> Option<AnyElement> {
        if self.shut() { return None }
        let content = div().opacity(self.shown).child(content());
        Some(self.held(if self.open { content.min_w_0().child(self.measure()) } else { content.absolute().top_0().left_0().w(self.content.size.get().width) }))
    }

    /// The content, which opens from `short`: that stands in its place while it is shut.
    pub fn instead_of<S: IntoElement, E: IntoElement>(mut self, short: impl FnOnce() -> S, content: impl FnOnce() -> E) -> Option<AnyElement> {
        if self.shut() {
            let laid_out = self.content.clone();
            let probe = canvas(move |bounds, _, _| laid_out.closed.set(bounds.size.height), |_, _, _, _| {}).absolute().inset_0();
            return Some(div().relative().child(short()).child(probe).into_any_element());
        }
        self.closed = self.content.closed.get();
        self.show(content)
    }

    fn measure(&self) -> impl IntoElement + use<> {
        let laid_out = self.content.clone();
        canvas(move |bounds, _, _| {
            laid_out.size.set(bounds.size);
            laid_out.ready.set(true);
        }, |_, _, _, _| {}).absolute().inset_0()
    }

    /// Something on its way out takes no clicks.
    fn held(&self, child: Div) -> AnyElement {
        if self.open { child.into_any_element() } else { inert(child).into_any_element() }
    }
}

/// Things that come and go, by key: a new one opens, and one that is gone stays as it was last until
/// it has closed. Those there when they first show are just there. Call it while their view renders.
pub fn each<T: Clone + 'static>(id: impl Into<ElementId>, values: impl IntoIterator<Item = (SharedString, T)>, window: &mut Window, cx: &mut App) -> Vec<(T, Fold)> {
    let id = id.into();
    let state = window.use_keyed_state((id.clone(), "each"), cx, |_, _| None);
    let last: Option<Vec<(SharedString, T)>> = state.update(cx, |s, _| s.take());
    let values: Vec<_> = values.into_iter().collect();
    for (key, _) in &values {
        if last.as_ref().is_some_and(|l| l.iter().all(|(k, _)| k != key)) { fold((id.clone(), key.clone()), false, window, cx); }
    }
    let all: Vec<_> = lingering(last.unwrap_or_default(), values).into_iter().map(|(key, value, on)| (fold((id.clone(), key.clone()), on, window, cx), key, value))
        .filter(|(fold, ..)| !fold.shut()).collect();
    state.update(cx, |s, _| *s = Some(all.iter().map(|(_, key, value)| (key.clone(), value.clone())).collect()));
    all.into_iter().map(|(fold, _, value)| (value, fold)).collect()
}

/// `values`, which are there, among those of `last` that are gone: each of these keeps its place
/// after the one it followed.
fn lingering<T>(last: Vec<(SharedString, T)>, values: Vec<(SharedString, T)>) -> Vec<(SharedString, T, bool)> {
    let mut all: Vec<_> = values.into_iter().map(|(key, value)| (key, value, true)).collect();
    let mut at = 0;
    for (key, value) in last {
        match all.iter().position(|(k, ..)| *k == key) {
            Some(i) => at = i + 1,
            None => { all.insert(at, (key, value, false)); at += 1 }
        }
    }
    all
}

/// `each` for one thing that is there or not.
pub fn maybe<T: Clone + 'static>(id: impl Into<ElementId>, value: Option<T>, window: &mut Window, cx: &mut App) -> Option<(T, Fold)> {
    each(id, value.map(|v| (SharedString::default(), v)), window, cx).pop()
}

/// How lit something is, from 0 to 1, that shows while the pointer is `on` its row.
pub fn lit(id: impl Into<ElementId>, on: bool, window: &mut Window, cx: &mut App) -> f32 {
    gpui_kit::base::transition((id.into(), "lit"), if on { 1. } else { 0. }, over(if on { LIT } else { UNLIT }), window, cx)
}

/// Streamed text fades in piece by piece.
pub fn streamed() -> TextViewMotion {
    TextViewMotion::default().with_stream_fade(FADE)
}

#[cfg(test)]
mod tests {
    use super::*;
    // The glob import brings gpui's own `test`.
    use core::prelude::v1::test;

    fn at(y: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(0.), px(y)), size(px(100.), px(20.)))
    }

    #[test]
    fn cards_start_from_where_they_were_drawn() {
        let order = Order::default();
        let (a, b): (SharedString, SharedString) = ("a".into(), "b".into());
        order.0.borrow_mut().view = px(500.);
        assert!(!order.set(vec![a.clone(), b.clone()], false), "the first list is just there");
        assert_eq!((order.offset(&a, at(0.)), order.offset(&b, at(30.))), (px(0.), px(0.)));
        // A card above that grows pushes the next one down at once.
        assert_eq!(order.offset(&b, at(50.)), px(0.));

        assert!(order.set(vec![b.clone(), a.clone()], false));
        let (up, down) = (order.offset(&b, at(0.)), order.offset(&a, at(30.)));
        assert!(up > px(0.) && up <= px(50.), "{up}");
        assert!(down < px(0.) && down >= px(-30.), "{down}");

        order.set(vec![a.clone()], false);
        assert_eq!(order.0.borrow().gone.len(), 1);
    }

    #[test]
    fn what_is_gone_lingers_in_its_place() {
        let list = |keys: &str| keys.chars().map(|c| (c.to_string().into(), ())).collect::<Vec<(SharedString, ())>>();
        let all = |last, values| lingering(list(last), list(values)).into_iter().map(|(k, _, on)| if on { k.to_uppercase() } else { k.to_string() }).collect::<String>();
        assert_eq!(all("abcd", "bde"), "aBcDE");
        assert_eq!(all("ab", ""), "ab");
        assert_eq!(all("", "ab"), "AB");
    }

    #[test]
    fn a_light_fades_from_where_it_is() {
        let mut light = Light::default();
        assert_eq!(light.set(true, false), (1., false), "lit from the start, it does not fade in");
        let (level, moving) = light.set(false, false);
        assert!(level > 0.5 && moving, "{level}");
        let (level, moving) = light.set(true, false);
        assert!(level > 0.5 && moving, "{level}");
        assert_eq!(light.set(false, true), (0., false));
    }

    #[test]
    fn a_highlight_glides_only_between_items_in_view() {
        let (mut glide, view) = (Glide::default(), at(0.).dilate(px(100.)));
        let at = |y| Place { bounds: at(y), radius: px(4.) };
        assert!(!glide.to(Some("a".into()), false));
        assert_eq!(glide.draw(Some(at(0.)), Point::default(), view), Some(at(0.)));
        assert!(glide.to(Some("b".into()), false));
        let y = glide.draw(Some(at(80.)), Point::default(), view).unwrap().bounds.origin.y;
        assert!(y < px(80.), "{y}");
        assert_eq!(glide.draw(Some(at(900.)), Point::default(), view), Some(at(900.)));
        assert!(!glide.to(None, false), "a highlight that goes away is gone at once");
    }
}
