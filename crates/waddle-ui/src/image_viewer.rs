//! Zoom and pan of the image viewer overlay.
//!
//! Scales are logical pixels per image pixel. With no zoom set the image shows at
//! `min(100%, fit)`, following window resizes; the first zoom or pan pins the scale.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::*;

const MAX_SCALE: f32 = 8.;
const MIN_SCALE: f32 = 0.1;
/// Zoom per wheel notch, per `+`/`-` press, and per 100 px of a pixel-precise scroll.
pub const STEP: f32 = 1.25;

#[derive(Default)]
pub struct ImageView {
    /// The shown image's size in pixels; `None` when its header can't be read, and the image
    /// is then sized to the view.
    size: Option<Size<f32>>,
    /// `None`: the default scale.
    zoom: Option<f32>,
    /// The image centre's distance from the view centre.
    offset: Point<f32>,
    /// Where a mouse drag started, and `offset` then.
    drag: Option<(Point<Pixels>, Point<f32>)>,
    /// The view's window bounds, measured while painting.
    view: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl ImageView {
    /// Starts over for `image`, keeping the measured view.
    pub fn show(&mut self, image: Option<&Image>) {
        let size = image
            .and_then(|i| image::ImageReader::new(std::io::Cursor::new(&i.bytes)).with_guessed_format().ok())
            .and_then(|r| r.into_dimensions().ok())
            .filter(|&(w, h)| w > 0 && h > 0)
            .map(|(w, h)| size(w as f32, h as f32));
        *self = Self { size, view: self.view.clone(), ..Self::default() };
    }

    /// The cell `prepaint` stores the view's bounds in.
    pub fn view_cell(&self) -> Rc<Cell<Option<Bounds<Pixels>>>> {
        self.view.clone()
    }

    fn view(&self) -> Option<Size<f32>> {
        self.view.get().map(|b| size(f32::from(b.size.width), f32::from(b.size.height)))
    }

    fn image_size(&self, view: Size<f32>) -> Size<f32> {
        self.size.unwrap_or(view)
    }

    fn default_scale(&self, view: Size<f32>) -> f32 {
        let i = self.image_size(view);
        (view.width / i.width).min(view.height / i.height).min(1.)
    }

    fn scale_in(&self, view: Size<f32>) -> f32 {
        self.zoom.unwrap_or_else(|| self.default_scale(view))
    }

    /// The current scale, for the zoom label.
    pub fn scale(&self) -> Option<f32> {
        self.view().map(|v| self.scale_in(v))
    }

    /// `offset` limited so a side larger than the view can't leave a gap at its edges, and a
    /// smaller one stays centred.
    fn clamped(&self, offset: Point<f32>, scale: f32, view: Size<f32>) -> Point<f32> {
        let i = self.image_size(view);
        let axis = |o: f32, img: f32, v: f32| {
            let slack = ((img * scale - v) / 2.).max(0.);
            o.clamp(-slack, slack)
        };
        point(axis(offset.x, i.width, view.width), axis(offset.y, i.height, view.height))
    }

    /// The image's bounds inside the view, once the view is measured.
    pub fn image_bounds(&self) -> Option<Bounds<Pixels>> {
        let view = self.view()?;
        let scale = self.scale_in(view);
        let i = self.image_size(view);
        let (w, h) = (i.width * scale, i.height * scale);
        let o = self.clamped(self.offset, scale, view);
        Some(Bounds::new(
            point(px((view.width - w) / 2. + o.x), px((view.height - h) / 2. + o.y)),
            size(px(w), px(h)),
        ))
    }

    /// Whether the window position `at` is on the image.
    pub fn is_over_image(&self, at: Point<Pixels>) -> bool {
        let Some(view) = self.view.get() else { return false };
        self.image_bounds().is_some_and(|b| b.contains(&(at - view.origin)))
    }

    /// Whether the image is larger than the view on some side.
    pub fn pannable(&self) -> bool {
        self.view().is_some_and(|v| {
            let s = self.scale_in(v);
            let i = self.image_size(v);
            i.width * s > v.width + 0.5 || i.height * s > v.height + 0.5
        })
    }

    /// `at` in window coordinates, relative to the view centre.
    fn centre_offset(&self, at: Point<Pixels>) -> Option<Point<f32>> {
        let b = self.view.get()?;
        let c = b.center();
        Some(point(f32::from(at.x - c.x), f32::from(at.y - c.y)))
    }

    /// Multiplies the scale by `factor`, keeping the image point under `at` (window
    /// coordinates; `None`: the view centre) in place.
    pub fn zoom_by(&mut self, factor: f32, at: Option<Point<Pixels>>) {
        self.pinch(factor, at, at);
    }

    /// Multiplies the scale by `factor` and moves the image point under `from` to `to` (window
    /// coordinates; `None`: the view centre).
    pub fn pinch(&mut self, factor: f32, from: Option<Point<Pixels>>, to: Option<Point<Pixels>>) {
        let Some(view) = self.view() else { return };
        let from = from.and_then(|a| self.centre_offset(a)).unwrap_or_default();
        let to = to.and_then(|a| self.centre_offset(a)).unwrap_or_default();
        let scale = self.scale_in(view);
        let default = self.default_scale(view);
        let next = (scale * factor).clamp(default.min(MIN_SCALE), MAX_SCALE.max(default));
        let offset = self.clamped(self.offset, scale, view);
        let r = next / scale;
        self.offset = self.clamped(point(to.x - (from.x - offset.x) * r, to.y - (from.y - offset.y) * r), next, view);
        self.zoom = Some(next);
    }

    /// 1 image pixel per logical pixel, around the view centre.
    pub fn actual_size(&mut self) {
        if let Some(s) = self.scale() {
            self.zoom_by(1. / s, None);
        }
    }

    pub fn reset(&mut self) {
        self.zoom = None;
        self.offset = Point::default();
    }

    pub fn pan_by(&mut self, delta: Point<Pixels>) {
        let Some(view) = self.view() else { return };
        let scale = self.scale_in(view);
        let o = self.clamped(self.offset, scale, view);
        self.offset = self.clamped(point(o.x + f32::from(delta.x), o.y + f32::from(delta.y)), scale, view);
        self.zoom = Some(scale);
    }

    pub fn start_drag(&mut self, at: Point<Pixels>) {
        let Some(view) = self.view() else { return };
        self.drag = Some((at, self.clamped(self.offset, self.scale_in(view), view)));
    }

    /// Follows a drag to `at`; false when no drag is going on.
    pub fn drag_to(&mut self, at: Point<Pixels>) -> bool {
        let Some((start, offset)) = self.drag else { return false };
        self.offset = offset;
        self.pan_by(at - start);
        true
    }

    pub fn end_drag(&mut self) {
        self.drag = None;
    }

    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// Carries out a viewer key: `+`/`=` and `-` zoom, `0` resets, `1` shows 100%. False for
    /// other keys.
    pub fn key(&mut self, key: &str) -> bool {
        match key {
            "+" | "=" | "plus" | "equal" => self.zoom_by(STEP, None),
            "-" | "minus" => self.zoom_by(1. / STEP, None),
            "0" => self.reset(),
            "1" => self.actual_size(),
            _ => return false,
        }
        true
    }
}

/// The zoom factor for a mouse wheel or trackpad scroll of `delta`.
pub fn scroll_factor(delta: &ScrollDelta) -> f32 {
    let notches = match delta {
        // One event per notch, which Linux reports as 3 lines and macOS as 1 or more.
        ScrollDelta::Lines(d) => (if d.y != 0. { d.y } else { d.x }).clamp(-1., 1.),
        ScrollDelta::Pixels(d) => f32::from(if d.y != px(0.) { d.y } else { d.x }) / 100.,
    };
    STEP.powf(notches)
}

#[cfg(test)]
mod tests {
    use super::ImageView;
    use gpui_kit::{Bounds, point, px, size};

    fn view(w: f32, h: f32, img: Option<(f32, f32)>) -> ImageView {
        let v = ImageView { size: img.map(|(w, h)| size(w, h)), ..Default::default() };
        v.view.set(Some(Bounds::new(point(px(100.), px(50.)), size(px(w), px(h)))));
        v
    }

    #[test]
    fn default_is_actual_size_or_fit_never_larger() {
        assert_eq!(view(800., 600., Some((200., 100.))).scale(), Some(1.));
        assert_eq!(view(800., 600., Some((1600., 600.))).scale(), Some(0.5));
        // Unknown size: sized to the view.
        assert_eq!(view(800., 600., None).scale(), Some(1.));
        let b = view(800., 600., Some((200., 100.))).image_bounds().unwrap();
        assert_eq!((b.origin, b.size), (point(px(300.), px(250.)), size(px(200.), px(100.))));
        // In the window, the image starts at (400, 300).
        let v = view(800., 600., Some((200., 100.)));
        assert!(v.is_over_image(point(px(401.), px(301.))) && !v.is_over_image(point(px(399.), px(301.))));
    }

    #[test]
    fn zoom_keeps_the_point_under_the_pointer_and_stays_in_limits() {
        // Fitted at 50%; image pixel (400, 300) is at view point (200, 150), window (300, 200).
        let mut big = view(800., 600., Some((1600., 1200.)));
        big.zoom_by(2., Some(point(px(300.), px(200.))));
        let b = big.image_bounds().unwrap();
        assert_eq!((b.origin, b.size), (point(px(-200.), px(-150.)), size(px(1600.), px(1200.))));
        // A pinch also carries the point under its centre along.
        big.pinch(1., Some(point(px(300.), px(200.))), Some(point(px(310.), px(205.))));
        assert_eq!(big.image_bounds().unwrap().origin, point(px(-190.), px(-145.)));
        // An image smaller than the view stays centred.
        let mut v = view(800., 600., Some((200., 100.)));
        v.zoom_by(2., Some(point(px(400.), px(350.))));
        assert_eq!(v.image_bounds().unwrap().origin, point(px(200.), px(200.)));
        v.zoom_by(1000., None);
        assert_eq!(v.scale(), Some(super::MAX_SCALE));
        v.zoom_by(0.0001, None);
        assert_eq!(v.scale(), Some(super::MIN_SCALE));
        // A large image can't zoom out past its fit.
        let mut larger = view(800., 600., Some((8000., 6000.)));
        larger.zoom_by(0.0001, None);
        assert_eq!(larger.scale(), Some(0.1));
        let mut huge = view(800., 600., Some((80000., 60000.)));
        huge.zoom_by(0.5, None);
        assert_eq!(huge.scale(), Some(0.01));
        v.key("0");
        assert_eq!(v.scale(), Some(1.));
    }

    #[test]
    fn pan_stops_at_the_edges_and_small_images_stay_centred() {
        let mut v = view(800., 600., Some((1600., 1200.)));
        v.key("1");
        v.pan_by(point(px(10_000.), px(-10_000.)));
        let b = v.image_bounds().unwrap();
        assert_eq!(b.origin, point(px(0.), px(-600.)));
        let mut small = view(800., 600., Some((200., 100.)));
        small.pan_by(point(px(50.), px(50.)));
        assert_eq!(small.image_bounds().unwrap().origin, point(px(300.), px(250.)));
        assert!(!small.pannable());
        assert!(v.pannable());
    }
}
