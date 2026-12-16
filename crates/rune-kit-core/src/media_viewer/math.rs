//! Pure aspect-locked viewport layout, letterbox/pillarbox geometry, synchronized camera math,
//! screen-to-normalized `[0.0, 1.0]` coordinate mapping, and A/B wipe hit testing.

use super::types::{
    AspectRatio, DEFAULT_MAX_ZOOM, DEFAULT_MIN_ZOOM, MediaRect, MediaSlot, NormPoint, PaneLayout,
    ViewerCamera, ViewerLayout, ViewerMode, WipeOrientation,
};

/// Computes the largest rectangle centred inside `container` whose aspect ratio matches `aspect`.
///
/// Produces letterboxing (top/bottom bars) when `container` is taller than `aspect`, or
/// pillarboxing (left/right bars) when `container` is wider than `aspect`.
pub fn fit_aspect_rect(container: MediaRect, aspect: AspectRatio) -> MediaRect {
    if container.is_empty() {
        return MediaRect::new(container.x, container.y, 0.0, 0.0);
    }
    let target = f64::from(aspect.ratio());
    let cw = f64::from(container.width);
    let ch = f64::from(container.height);
    let container_ratio = cw / ch;

    let (w, h) = if container_ratio > target {
        // Container is wider -> pillarboxed, height fills container.
        let fit_h = ch;
        let fit_w = (fit_h * target).min(cw);
        (fit_w, fit_h)
    } else {
        // Container is taller (or exact match) -> letterboxed, width fills container.
        let fit_w = cw;
        let fit_h = (fit_w / target).min(ch);
        (fit_w, fit_h)
    };

    let x = f64::from(container.x) + (cw - w) * 0.5;
    let y = f64::from(container.y) + (ch - h) * 0.5;
    MediaRect::new(x as f32, y as f32, w as f32, h as f32)
}

/// Returns the non-empty letterbox (top/bottom) or pillarbox (left/right) matte rectangles
/// surrounding `fitted` inside `container`.
pub fn letterbox_bars(container: MediaRect, fitted: MediaRect) -> Vec<MediaRect> {
    let mut bars = Vec::with_capacity(2);
    let left_w = (fitted.x - container.x).max(0.0);
    let right_w = (container.right() - fitted.right()).max(0.0);
    let top_h = (fitted.y - container.y).max(0.0);
    let bottom_h = (container.bottom() - fitted.bottom()).max(0.0);

    if left_w > 0.01 {
        bars.push(MediaRect::new(container.x, container.y, left_w, container.height));
    }
    if right_w > 0.01 {
        bars.push(MediaRect::new(fitted.right(), container.y, right_w, container.height));
    }
    if top_h > 0.01 {
        bars.push(MediaRect::new(container.x, container.y, container.width, top_h));
    }
    if bottom_h > 0.01 {
        bars.push(MediaRect::new(container.x, fitted.bottom(), container.width, bottom_h));
    }
    bars
}

/// Maximum normalized pan magnitude `0.5 * (1 - 1 / zoom)` that keeps the media covering the
/// entire fitted stage on each axis without exposing matte past the frame border.
#[inline]
pub fn max_camera_pan(zoom: f32) -> f32 {
    if !zoom.is_finite() || zoom <= 1.0 {
        0.0
    } else {
        (0.5 * (1.0 - 1.0 / zoom)).max(0.0)
    }
}

/// Clamps `camera` zoom to `[min_zoom, max_zoom]` and pan to `[-max_camera_pan, +max_camera_pan]`.
pub fn clamp_camera(camera: ViewerCamera, min_zoom: f32, max_zoom: f32) -> ViewerCamera {
    let min_z = if min_zoom.is_finite() && min_zoom >= 1.0 { min_zoom } else { DEFAULT_MIN_ZOOM };
    let max_z = if max_zoom.is_finite() && max_zoom >= min_z { max_zoom } else { DEFAULT_MAX_ZOOM.max(min_z) };
    let zoom = if camera.zoom.is_finite() { camera.zoom.clamp(min_z, max_z) } else { min_z };
    let limit = max_camera_pan(zoom);
    let px = if camera.pan[0].is_finite() { camera.pan[0].clamp(-limit, limit) } else { 0.0 };
    let py = if camera.pan[1].is_finite() { camera.pan[1].clamp(-limit, limit) } else { 0.0 };
    ViewerCamera { zoom, pan: [px + 0.0, py + 0.0] }
}

/// Computes the full (unclipped) displayed media rectangle in viewer-local points for `stage`
/// under `camera`.
pub fn displayed_media_rect(stage: MediaRect, camera: ViewerCamera) -> MediaRect {
    let cam = clamp_camera(camera, 1.0, f32::MAX);
    if stage.is_empty() {
        return MediaRect::new(stage.x, stage.y, 0.0, 0.0);
    }
    let z = f64::from(cam.zoom);
    let sw = f64::from(stage.width);
    let sh = f64::from(stage.height);
    let w = sw * z;
    let h = sh * z;
    let x = f64::from(stage.x) + sw * (0.5 - (0.5 + f64::from(cam.pan[0])) * z);
    let y = f64::from(stage.y) + sh * (0.5 - (0.5 + f64::from(cam.pan[1])) * z);
    MediaRect::new(x as f32, y as f32, w as f32, h as f32)
}

/// Maps a viewer-local screen point `[x, y]` into unclamped normalized source-media coordinates
/// `[u, v]` (`[0.0, 1.0]` inside the media frame).
///
/// Uses `f64` intermediates so screen -> normalized -> screen and screen -> normalized -> 4K export
/// round-trips preserve sub-pixel precision across all aspect ratios, letterbox margins, and zoom
/// levels.
pub fn screen_to_media(screen_pt: [f32; 2], stage: MediaRect, camera: ViewerCamera) -> [f32; 2] {
    let cam = clamp_camera(camera, 1.0, f32::MAX);
    if stage.is_empty() {
        return [0.0, 0.0];
    }
    let sx = f64::from(screen_pt[0]);
    let sy = f64::from(screen_pt[1]);
    let stx = f64::from(stage.x);
    let sty = f64::from(stage.y);
    let stw = f64::from(stage.width);
    let sth = f64::from(stage.height);
    let z = f64::from(cam.zoom);
    let px = f64::from(cam.pan[0]);
    let py = f64::from(cam.pan[1]);

    let u = ((0.5 + px) + ((sx - stx) / stw - 0.5) / z) as f32;
    let v = ((0.5 + py) + ((sy - sty) / sth - 0.5) / z) as f32;
    [if u.is_finite() { u } else { 0.0 }, if v.is_finite() { v } else { 0.0 }]
}

/// Maps a viewer-local screen point `[x, y]` into a clamped [`NormPoint`] inside `[0.0, 1.0]^2`.
pub fn screen_to_media_clamped(
    screen_pt: [f32; 2],
    stage: MediaRect,
    camera: ViewerCamera,
    pressure: f32,
) -> NormPoint {
    let [u, v] = screen_to_media(screen_pt, stage, camera);
    NormPoint::with_pressure(u, v, pressure)
}

/// Maps a normalized source-media coordinate `[u, v]` back into viewer-local logical points for
/// `stage` under `camera`.
pub fn media_to_screen(media_pt: [f32; 2], stage: MediaRect, camera: ViewerCamera) -> [f32; 2] {
    let cam = clamp_camera(camera, 1.0, f32::MAX);
    if stage.is_empty() {
        return [
            if stage.x.is_finite() { stage.x } else { 0.0 },
            if stage.y.is_finite() { stage.y } else { 0.0 },
        ];
    }
    let u = f64::from(media_pt[0]);
    let v = f64::from(media_pt[1]);
    let stx = f64::from(stage.x);
    let sty = f64::from(stage.y);
    let stw = f64::from(stage.width);
    let sth = f64::from(stage.height);
    let z = f64::from(cam.zoom);
    let px = f64::from(cam.pan[0]);
    let py = f64::from(cam.pan[1]);

    let sx = (stx + stw * (0.5 + (u - (0.5 + px)) * z)) as f32;
    let sy = (sty + sth * (0.5 + (v - (0.5 + py)) * z)) as f32;
    [if sx.is_finite() { sx } else { stage.x }, if sy.is_finite() { sy } else { stage.y }]
}

/// Projects a normalized [`NormPoint`] onto pixel coordinates of an export frame of dimensions
/// `[width, height]` (for example `[3840, 2160]` for 4K UHD).
#[inline]
pub fn media_to_export_px(pt: NormPoint, export_dims: [u32; 2]) -> [f32; 2] {
    [
        (f64::from(pt.x) * f64::from(export_dims[0])) as f32,
        (f64::from(pt.y) * f64::from(export_dims[1])) as f32,
    ]
}

/// Converts pixel coordinates inside an export frame `[width, height]` into a clamped
/// [`NormPoint`].
#[inline]
pub fn export_px_to_media(px: [f32; 2], export_dims: [u32; 2]) -> NormPoint {
    if export_dims[0] == 0 || export_dims[1] == 0 {
        return NormPoint::new(0.0, 0.0);
    }
    let u = (f64::from(px[0]) / f64::from(export_dims[0])) as f32;
    let v = (f64::from(px[1]) / f64::from(export_dims[1])) as f32;
    NormPoint::new(u, v)
}

/// Zooms `camera` to `next_zoom` while keeping the normalized media coordinate under
/// `screen_anchor` stationary in `stage`.
pub fn zoom_camera_at(
    camera: ViewerCamera,
    next_zoom: f32,
    screen_anchor: [f32; 2],
    stage: MediaRect,
    min_zoom: f32,
    max_zoom: f32,
) -> ViewerCamera {
    let min_z = if min_zoom.is_finite() && min_zoom >= 1.0 { min_zoom } else { DEFAULT_MIN_ZOOM };
    let max_z = if max_zoom.is_finite() && max_zoom >= min_z { max_zoom } else { DEFAULT_MAX_ZOOM.max(min_z) };
    let cam = clamp_camera(camera, min_z, max_z);
    let clamped_zoom = if next_zoom.is_finite() { next_zoom.clamp(min_z, max_z) } else { cam.zoom };

    if stage.is_empty() {
        return clamp_camera(ViewerCamera { zoom: clamped_zoom, pan: cam.pan }, min_z, max_z);
    }

    let center = stage.center();
    let anchor = [
        if screen_anchor[0].is_finite() { screen_anchor[0] } else { center[0] },
        if screen_anchor[1].is_finite() { screen_anchor[1] } else { center[1] },
    ];
    let [u, v] = screen_to_media(anchor, stage, cam);
    let nx = (f64::from(anchor[0]) - f64::from(stage.x)) / f64::from(stage.width) - 0.5;
    let ny = (f64::from(anchor[1]) - f64::from(stage.y)) / f64::from(stage.height) - 0.5;
    let nz = f64::from(clamped_zoom);
    let next_pan_x = (f64::from(u) - 0.5 - nx / nz) as f32;
    let next_pan_y = (f64::from(v) - 0.5 - ny / nz) as f32;

    clamp_camera(ViewerCamera { zoom: clamped_zoom, pan: [next_pan_x, next_pan_y] }, min_z, max_z)
}

/// Pans `camera` by a screen-space pointer translation `delta_px` (`[dx, dy]`: positive moves the
/// visible image right/down).
pub fn pan_camera_by(
    camera: ViewerCamera,
    delta_px: [f32; 2],
    stage: MediaRect,
    min_zoom: f32,
    max_zoom: f32,
) -> ViewerCamera {
    let cam = clamp_camera(camera, min_zoom, max_zoom);
    if stage.is_empty() || cam.zoom <= 1.0 {
        return cam;
    }
    let dx = if delta_px[0].is_finite() { delta_px[0] } else { 0.0 };
    let dy = if delta_px[1].is_finite() { delta_px[1] } else { 0.0 };
    let dx_norm = (f64::from(dx) / (f64::from(stage.width) * f64::from(cam.zoom))) as f32;
    let dy_norm = (f64::from(dy) / (f64::from(stage.height) * f64::from(cam.zoom))) as f32;
    clamp_camera(
        ViewerCamera { zoom: cam.zoom, pan: [cam.pan[0] - dx_norm, cam.pan[1] - dy_norm] },
        min_zoom,
        max_zoom,
    )
}

/// Computes the complete aspect-locked [`ViewerLayout`] for `viewport`, `aspect`, `mode`,
/// `camera`, and wipe settings.
pub fn compute_viewer_layout(
    viewport: [f32; 2],
    aspect: AspectRatio,
    mode: ViewerMode,
    camera: ViewerCamera,
    wipe_position: f32,
    wipe_orientation: WipeOrientation,
    two_up_gap: f32,
) -> ViewerLayout {
    let vw = if viewport[0].is_finite() { viewport[0].max(0.0) } else { 0.0 };
    let vh = if viewport[1].is_finite() { viewport[1].max(0.0) } else { 0.0 };
    let full = MediaRect::new(0.0, 0.0, vw, vh);
    let cam = clamp_camera(camera, 1.0, f32::MAX);

    match mode {
        ViewerMode::Single => {
            let stage = fit_aspect_rect(full, aspect);
            let media = displayed_media_rect(stage, cam);
            ViewerLayout {
                viewport: [vw, vh],
                mode,
                primary: PaneLayout { slot: MediaSlot::Primary, outer: full, stage, media, clip: stage },
                secondary: None,
                wipe_divider: None,
                wipe_handle: None,
            }
        }
        ViewerMode::TwoUp => {
            let gap = if two_up_gap.is_finite() { two_up_gap.max(0.0).min(vw * 0.25) } else { 0.0 };
            let half_w = ((vw - gap) * 0.5).max(0.0);
            let outer_a = MediaRect::new(0.0, 0.0, half_w, vh);
            let outer_b = MediaRect::new(half_w + gap, 0.0, half_w, vh);
            let stage_a = fit_aspect_rect(outer_a, aspect);
            let stage_b = fit_aspect_rect(outer_b, aspect);
            let media_a = displayed_media_rect(stage_a, cam);
            let media_b = displayed_media_rect(stage_b, cam);
            ViewerLayout {
                viewport: [vw, vh],
                mode,
                primary: PaneLayout {
                    slot: MediaSlot::Primary,
                    outer: outer_a,
                    stage: stage_a,
                    media: media_a,
                    clip: stage_a,
                },
                secondary: Some(PaneLayout {
                    slot: MediaSlot::Secondary,
                    outer: outer_b,
                    stage: stage_b,
                    media: media_b,
                    clip: stage_b,
                }),
                wipe_divider: None,
                wipe_handle: None,
            }
        }
        ViewerMode::SplitWipe => {
            let stage = fit_aspect_rect(full, aspect);
            let media = displayed_media_rect(stage, cam);
            let t = if wipe_position.is_finite() { wipe_position.clamp(0.0, 1.0) } else { 0.5 };

            let (clip_a, clip_b, divider, handle) = match wipe_orientation {
                WipeOrientation::Vertical => {
                    let split_w = stage.width * t;
                    let split_x = stage.x + split_w;
                    (
                        MediaRect::new(stage.x, stage.y, split_w, stage.height),
                        MediaRect::new(split_x, stage.y, (stage.width - split_w).max(0.0), stage.height),
                        ([split_x, stage.y], [split_x, stage.bottom()]),
                        [split_x, stage.y + stage.height * 0.5],
                    )
                }
                WipeOrientation::Horizontal => {
                    let split_h = stage.height * t;
                    let split_y = stage.y + split_h;
                    (
                        MediaRect::new(stage.x, stage.y, stage.width, split_h),
                        MediaRect::new(stage.x, split_y, stage.width, (stage.height - split_h).max(0.0)),
                        ([stage.x, split_y], [stage.right(), split_y]),
                        [stage.x + stage.width * 0.5, split_y],
                    )
                }
            };

            ViewerLayout {
                viewport: [vw, vh],
                mode,
                primary: PaneLayout { slot: MediaSlot::Primary, outer: full, stage, media, clip: clip_a },
                secondary: Some(PaneLayout {
                    slot: MediaSlot::Secondary,
                    outer: full,
                    stage,
                    media,
                    clip: clip_b,
                }),
                wipe_divider: Some(divider),
                wipe_handle: Some(handle),
            }
        }
    }
}

/// Returns `true` when `pt` is within `hit_slop` points of the active wipe divider line.
pub fn hit_test_wipe_handle(pt: [f32; 2], layout: &ViewerLayout, hit_slop: f32) -> bool {
    if layout.mode != ViewerMode::SplitWipe || !pt[0].is_finite() || !pt[1].is_finite() {
        return false;
    }
    let Some(([ax, ay], [bx, by])) = layout.wipe_divider else {
        return false;
    };
    let slop = if hit_slop.is_finite() { hit_slop.max(2.0) } else { 10.0 };
    let dx = bx - ax;
    let dy = by - ay;
    let len_sq = dx * dx + dy * dy;
    if len_sq <= 1e-6 {
        return false;
    }
    let t = (((pt[0] - ax) * dx + (pt[1] - ay) * dy) / len_sq).clamp(0.0, 1.0);
    let proj_x = ax + t * dx;
    let proj_y = ay + t * dy;
    let ex = pt[0] - proj_x;
    let ey = pt[1] - proj_y;
    let dist_sq = ex * ex + ey * ey;
    dist_sq <= slop * slop
}

/// Converts a viewer-local pointer position `pt` into a normalized wipe position in `[0.0, 1.0]`.
pub fn screen_to_wipe_position(
    pt: [f32; 2],
    stage: MediaRect,
    orientation: WipeOrientation,
) -> f32 {
    match orientation {
        WipeOrientation::Vertical => {
            if stage.width <= 0.0 || !pt[0].is_finite() {
                0.5
            } else {
                ((pt[0] - stage.x) / stage.width).clamp(0.0, 1.0)
            }
        }
        WipeOrientation::Horizontal => {
            if stage.height <= 0.0 || !pt[1].is_finite() {
                0.5
            } else {
                ((pt[1] - stage.y) / stage.height).clamp(0.0, 1.0)
            }
        }
    }
}

/// Returns the [`PaneLayout`] whose stage (or outer slot) contains `pt`.
pub fn pane_at_point(pt: [f32; 2], layout: &ViewerLayout) -> Option<&PaneLayout> {
    if layout.mode == ViewerMode::TwoUp {
        if let Some(sec) = &layout.secondary
            && (sec.stage.contains(pt) || sec.outer.contains(pt))
        {
            return Some(sec);
        }
        if layout.primary.stage.contains(pt) || layout.primary.outer.contains(pt) {
            return Some(&layout.primary);
        }
        None
    } else if layout.mode == ViewerMode::SplitWipe
        && let Some(sec) = &layout.secondary
        && !sec.clip.is_empty()
        && sec.clip.contains(pt)
        && (layout.primary.clip.is_empty() || !layout.primary.clip.contains(pt))
    {
        Some(sec)
    } else if layout.primary.stage.contains(pt) || layout.primary.outer.contains(pt) {
        Some(&layout.primary)
    } else {
        None
    }
}