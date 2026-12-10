//! Where the window opens: where the owner left it (`window` in `settings.json`), else 80% of the
//! display, centred. Wayland lets no client place its window, so there only the size returns.

use gpui_kit::{App, Bounds, Window, WindowBounds, point, px, size};
use serde_json::json;

/// The saved place if its centre is still on a display, shrunk and moved to fit that display;
/// else 80% of the display, centred.
pub fn initial(cx: &App) -> WindowBounds {
    let displays = cx.displays();
    let w = &crate::store::settings()["window"];
    let n = |key: &str| w[key].as_f64().map(|v| px(v as f32));
    let saved = (|| Some(Bounds::new(point(n("x")?, n("y")?), size(n("width")?, n("height")?))))();
    if let Some(b) = saved
        && let Some(d) = displays.iter().find(|d| d.bounds().contains(&b.center())) {
        let area = d.visible_bounds();
        let size = b.size.min(&area.size);
        let origin = point(b.origin.x.clamp(area.left(), area.right() - size.width),
            b.origin.y.clamp(area.top(), area.bottom() - size.height));
        let b = Bounds::new(origin, size);
        return if w["maximized"] == true { WindowBounds::Maximized(b) } else { WindowBounds::Windowed(b) };
    }
    // Wayland names no primary display.
    let area = cx.primary_display().or_else(|| displays.first().cloned()).map(|d| d.visible_bounds())
        .unwrap_or(Bounds::new(point(px(0.), px(0.)), size(px(1920.), px(1080.))));
    WindowBounds::Windowed(Bounds::centered_at(area.center(), size(area.size.width * 0.8, area.size.height * 0.8)))
}

/// Saves the window's place; a maximized or fullscreen window keeps its restored bounds and comes
/// back maximized.
pub fn save(window: &Window) -> Result<(), String> {
    let (b, maximized) = match window.window_bounds() {
        WindowBounds::Windowed(b) => (b, false),
        WindowBounds::Maximized(b) | WindowBounds::Fullscreen(b) => (b, true),
    };
    crate::store::save_setting("window", json!({
        "x": f32::from(b.origin.x), "y": f32::from(b.origin.y),
        "width": f32::from(b.size.width), "height": f32::from(b.size.height), "maximized": maximized,
    }))
}
