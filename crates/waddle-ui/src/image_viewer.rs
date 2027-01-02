//! Zoom and pan of the image viewer overlay.
//!
//! Scales are logical pixels per image pixel. With no zoom set the image shows at
//! `min(100%, fit)`, following window resizes; the first zoom or pan pins the scale.
//!
//! An image clicked in a chat grows from its `Spot` there and goes back to it.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use gpui_kit::*;

use crate::motion;

const MAX_SCALE: f32 = 8.;
const MIN_SCALE: f32 = 0.1;
/// Zoom per wheel notch, per `+`/`-` press, and per 100 px of a pixel-precise scroll.
pub const STEP: f32 = 1.25;

/// Where an image stands in a chat.
#[derive(Default)]
pub struct Spot {
    /// Its bounds and the part of the window they are seen through, laid out this frame; the
    /// viewer, which is laid out after the chats, takes them.
    place: Mutex<Option<(Bounds<Pixels>, Bounds<Pixels>)>>,
    /// Whether the viewer has the image, which leaves its spot empty.
    out: AtomicBool,
}

impl Spot {
    pub fn is_out(&self) -> bool {
        self.out.load(Relaxed)
    }

    /// Records its own bounds as the spot's.
    pub fn mark(self: &Arc<Self>) -> Canvas<()> {
        let spot = self.clone();
        canvas(move |bounds, window, _| *spot.place.lock().unwrap() = Some((bounds, window.content_mask().bounds)), |_, _, _, _| {})
    }
}

/// Image dimensions in pixels after applying EXIF orientation (matching GPUI's decoder).
pub(crate) fn image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    use image::ImageDecoder as _;
    use image::metadata::Orientation;

    let mut decoder = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_decoder()
        .ok()?;
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let swapped = matches!(
        decoder.orientation().unwrap_or(Orientation::NoTransforms),
        Orientation::Rotate90 | Orientation::Rotate270 | Orientation::Rotate90FlipH | Orientation::Rotate270FlipH
    );
    Some(if swapped { (h, w) } else { (w, h) })
}

#[derive(Clone, Default)]
pub struct ImageView {
    /// The image that is open, or on its way out.
    image: Option<Arc<Image>>,
    spot: Arc<Spot>,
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
    pub fn image(&self) -> Option<&Arc<Image>> {
        self.image.as_ref()
    }

    /// Starts over for `image`, keeping the measured view. An image on its way out stays as it is
    /// and comes back.
    pub fn show(&mut self, image: Arc<Image>, spot: Arc<Spot>) {
        if self.image.as_ref() == Some(&image) { return }
        self.clear();
        let size = image_dimensions(&image.bytes).map(|(w, h)| size(w as f32, h as f32));
        spot.out.store(true, Relaxed);
        *self = Self { image: Some(image), spot, size, view: self.view.clone(), ..Self::default() };
    }

    /// Lets go of the image, which is back in its spot.
    pub fn clear(&mut self) {
        self.spot.out.store(false, Relaxed);
        *self = Self { view: self.view.clone(), ..Self::default() };
    }

    /// The image, `shown` this far; it fills the view and measures it.
    pub fn picture(&self, shown: f32) -> Option<impl IntoElement + use<>> {
        let (image, this) = (self.image.clone()?, self.clone());
        Some(canvas(
            move |view, window, cx| {
                // The zoom label and the pointer were drawn for the old size.
                if this.view.replace(Some(view)) != Some(view) { window.refresh() }
                let (at, through, opacity) = this.drawn(view, shown);
                let mut picture = img(image).w(at.size.width).h(at.size.height).opacity(opacity).into_any_element();
                picture.prepaint_as_root(at.origin, at.size.map(AvailableSpace::Definite), window, cx);
                (picture, through)
            },
            |_, (mut picture, through), window, cx| {
                window.with_content_mask(Some(ContentMask { bounds: through }), |window| picture.paint(window, cx));
            },
        ).absolute().inset_0())
    }

    /// Where in the window to draw the image `shown` this far, what to show it through, and its
    /// opacity. Without a spot in sight it fades in place.
    fn drawn(&self, view: Bounds<Pixels>, shown: f32) -> (Bounds<Pixels>, Bounds<Pixels>, f32) {
        let place = self.image_bounds().unwrap_or_default() + view.origin;
        match self.spot.place.lock().unwrap().take().map(|(spot, seen)| (spot, spot.intersect(&seen))) {
            Some((spot, seen)) if !seen.is_empty() => (motion::between(spot, place, shown), motion::between(seen, view, shown), 1.),
            _ => (motion::grown(place, shown), view, shown),
        }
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
    fn an_image_goes_from_its_spot_in_sight_to_where_it_is_zoomed() {
        let mut v = view(800., 600., Some((1600., 1200.)));
        v.zoom_by(2., None);
        let (whole, zoomed) = (v.view.get().unwrap(), v.image_bounds().unwrap() + point(px(100.), px(50.)));
        let spot = Bounds::new(point(px(10.), px(20.)), size(px(80.), px(60.)));
        let chat = Bounds::new(point(px(0.), px(50.)), size(px(500.), px(500.)));
        let lay_out = |v: &ImageView, spot| *v.spot.place.lock().unwrap() = Some((spot, chat));
        let seen = Bounds::new(point(px(10.), px(50.)), size(px(80.), px(30.)));
        lay_out(&v, spot);
        assert_eq!(v.drawn(whole, 0.), (spot, seen, 1.));
        lay_out(&v, spot);
        assert_eq!(v.drawn(whole, 1.), (zoomed, whole, 1.));
        assert_eq!(v.drawn(whole, 1.), (zoomed, whole, 1.), "not laid out this frame");
        lay_out(&v, spot - point(px(0.), px(100.)));
        assert_eq!(v.drawn(whole, 0.).2, 0., "scrolled out of sight");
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

    #[test]
    fn image_dimensions_applies_exif_orientation() {
        // Minimal 4x2 JPEG with an APP1 EXIF orientation tag injected after SOI.
        let mut base = Vec::new();
        image::DynamicImage::new_rgb8(4, 2)
            .write_to(&mut std::io::Cursor::new(&mut base), image::ImageFormat::Jpeg)
            .unwrap();
        assert_eq!(super::image_dimensions(&base), Some((4, 2)));

        let with_orient = |orient: u16| {
            let mut exif = b"Exif\0\0MM\x00\x2a\x00\x00\x00\x08\x00\x01\x01\x12\x00\x03\x00\x00\x00\x01".to_vec();
            exif.extend_from_slice(&orient.to_be_bytes());
            exif.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
            let mut out = Vec::new();
            out.extend_from_slice(&base[..2]);
            out.extend_from_slice(&[0xff, 0xe1]);
            out.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
            out.extend_from_slice(&exif);
            out.extend_from_slice(&base[2..]);
            out
        };
        assert_eq!(super::image_dimensions(&with_orient(1)), Some((4, 2)));
        assert_eq!(super::image_dimensions(&with_orient(3)), Some((4, 2)));
        assert_eq!(super::image_dimensions(&with_orient(6)), Some((2, 4)));
        assert_eq!(super::image_dimensions(&with_orient(8)), Some((2, 4)));
    }
}
