//! Zoom and pan of a fitted image inside a clipping viewport (`@opencode/ui` `image-zoom.ts`).
//!
//! `scale` is relative to the fitted size, so 1 is "fit". `x` and `y` offset the image's centre
//! from the viewport's centre in points, and anchors use the same viewport-centre coordinates.

/// Upper zoom limit, relative to the image's natural pixel size.
const MAX_NATURAL_ZOOM: f32 = 8.0;

/// One zoom level step of the preview's buttons and keys (`image-preview.tsx` `STEP`).
pub const STEP: f32 = std::f32::consts::SQRT_2;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZoomView {
    pub scale: f32,
    pub x: f32,
    pub y: f32,
}

pub const FIT_VIEW: ZoomView = ZoomView { scale: 1.0, x: 0.0, y: 0.0 };

/// The fitted image and the viewport it zooms in, in points.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ZoomBounds {
    /// The image's fitted size, before any zoom.
    pub width: f32,
    pub height: f32,
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub max_scale: f32,
    /// Offset `[dx, dy]` of the fit inset centre from the viewport centre, in points.
    /// Applied while an axis fits inside the viewport (clamped to remaining slack so it fades
    /// smoothly to `0.0` at the viewport boundary without clipping or jumping).
    pub fit_bias: [f32; 2],
}

pub(super) fn non_neg_f64(v: f32) -> f64 {
    if v.is_finite() && v > 0.0 { f64::from(v) } else { 0.0 }
}

pub(super) fn sanitize_scale(scale: f32) -> f64 {
    if scale.is_finite() && scale > 0.0 { f64::from(scale) } else { 1.0 }
}

pub(super) fn sanitize_max_scale(max_scale: f32) -> f64 {
    if max_scale.is_finite() { f64::from(max_scale).max(1.0) } else { 1.0 }
}

pub(super) fn clamp_f32(v: f64) -> f32 {
    if v.is_nan() { 0.0 } else { v.clamp(-f64::from(f32::MAX), f64::from(f32::MAX)) as f32 }
}

pub(super) fn finite_point(p: [f32; 2]) -> bool {
    p[0].is_finite() && p[1].is_finite()
}

pub(super) fn level_percent(scale: f32, fit_ratio: f32) -> u32 {
    (non_neg_f64(scale) * non_neg_f64(fit_ratio) * 100.0)
        .round()
        .clamp(0.0, f64::from(u32::MAX)) as u32
}

pub(super) fn axis_range_f64(size: f64, viewport: f64, bias: f32) -> (f64, f64) {
    let size = if size.is_finite() && size > 0.0 { size } else { 0.0 };
    let viewport = if viewport.is_finite() && viewport > 0.0 { viewport } else { 0.0 };
    if size > viewport {
        let lim = ((size - viewport) * 0.5).clamp(0.0, f64::from(f32::MAX));
        (-lim, lim)
    } else {
        let slack = ((viewport - size) * 0.5).clamp(0.0, f64::from(f32::MAX));
        let bias = if bias.is_finite() { f64::from(bias) } else { 0.0 };
        let rest = bias.clamp(-slack, slack) + 0.0;
        (rest, rest)
    }
}

pub(super) fn clamp_offset_f64(offset: f64, lo: f64, hi: f64) -> f32 {
    let offset = if offset.is_nan() { 0.0 } else { offset };
    // Adding zero turns -0 into 0.
    (offset.clamp(lo, hi) + 0.0) as f32
}

fn clamp_view_f64(scale: f64, x: f64, y: f64, bounds: &ZoomBounds) -> ZoomView {
    let (x_lo, x_hi) = axis_range_f64(
        non_neg_f64(bounds.width) * scale,
        non_neg_f64(bounds.viewport_width),
        bounds.fit_bias[0],
    );
    let (y_lo, y_hi) = axis_range_f64(
        non_neg_f64(bounds.height) * scale,
        non_neg_f64(bounds.viewport_height),
        bounds.fit_bias[1],
    );
    ZoomView { scale: scale as f32, x: clamp_offset_f64(x, x_lo, x_hi), y: clamp_offset_f64(y, y_lo, y_hi) }
}

/// The largest fitted-relative scale, given how far the fitted image is shrunk from its natural
/// size.
pub fn max_scale(fit_ratio: f32) -> f32 {
    if !fit_ratio.is_finite() || fit_ratio <= 0.0 {
        return 1.0;
    }
    ((f64::from(MAX_NATURAL_ZOOM) / f64::from(fit_ratio)).min(f64::from(f32::MAX)) as f32).max(1.0)
}

/// Scales the view while the image point under `anchor` stays where it is on screen.
pub fn zoom_at(view: ZoomView, scale: f32, anchor: [f32; 2], bounds: &ZoomBounds) -> ZoomView {
    let max = sanitize_max_scale(bounds.max_scale);
    let cur = sanitize_scale(view.scale);
    let next = if scale.is_nan() { cur.clamp(1.0, max) } else { f64::from(scale).clamp(1.0, max) };
    let ratio = next / cur;
    let ax = if anchor[0].is_finite() { f64::from(anchor[0]) } else { 0.0 };
    let ay = if anchor[1].is_finite() { f64::from(anchor[1]) } else { 0.0 };
    let vx = if view.x.is_finite() { f64::from(view.x) } else { 0.0 };
    let vy = if view.y.is_finite() { f64::from(view.y) } else { 0.0 };
    clamp_view_f64(next, ax - (ax - vx) * ratio, ay - (ay - vy) * ratio, bounds)
}

pub fn pan_by(view: ZoomView, delta: [f32; 2], bounds: &ZoomBounds) -> ZoomView {
    let scale = sanitize_scale(view.scale);
    let vx = if view.x.is_nan() { 0.0 } else { f64::from(view.x) };
    let vy = if view.y.is_nan() { 0.0 } else { f64::from(view.y) };
    let dx = if delta[0].is_nan() { 0.0 } else { f64::from(delta[0]) };
    let dy = if delta[1].is_nan() { 0.0 } else { f64::from(delta[1]) };
    clamp_view_f64(scale, vx + dx, vy + dy, bounds)
}

/// Keeps the zoomed image covering the viewport on each axis it overflows, and centred inside
/// the fit inset (`bounds.fit_bias`) on each axis it fits.
pub fn clamp_view(view: ZoomView, bounds: &ZoomBounds) -> ZoomView {
    clamp_view_f64(sanitize_scale(view.scale), f64::from(view.x), f64::from(view.y), bounds)
}

/// The double-click target: 100% for a downscaled image, or twice the fitted size when 100% is
/// barely larger.
pub fn detail_scale(fit_ratio: f32) -> f32 {
    if !fit_ratio.is_finite() || fit_ratio <= 0.0 {
        return 2.0;
    }
    let actual = (1.0 / f64::from(fit_ratio)).min(f64::from(f32::MAX));
    if actual >= 1.5 { actual as f32 } else { 2.0 }
}

/// The zoom factor for one wheel event of `delta_y` (a browser's sign: positive scrolls down),
/// bounded so a coarse mouse-wheel notch is a step rather than a jump.
pub fn wheel_zoom_factor(delta_y: f32) -> f32 {
    if delta_y.is_nan() {
        return 1.0;
    }
    (-delta_y.clamp(-30.0, 30.0) / 100.0).exp()
}

/// Keeps one axis of a zoomed image of `size` covering a `viewport` it overflows, and centred in
/// one it fits.
pub fn clamp_axis(offset: f32, size: f32, viewport: f32) -> f32 {
    clamp_axis_biased(offset, size, viewport, 0.0)
}

/// Like [`clamp_axis`], but biases a non-overflowing axis toward `bias` (clamped to the
/// remaining viewport slack so the image never clips before it overflows and meets `0.0`
/// continuously when `size == viewport`).
pub(crate) fn clamp_axis_biased(offset: f32, size: f32, viewport: f32, bias: f32) -> f32 {
    let (lo, hi) = axis_range_f64(non_neg_f64(size), non_neg_f64(viewport), bias);
    clamp_offset_f64(f64::from(offset), lo, hi)
}
