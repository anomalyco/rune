//! Pure-Rust in-canvas window and overlay geometry, hit-testing, chrome composition, and
//! multi-window lifecycle coordination for single-canvas web hosts (`wasm32`).
//!
//! Lives under `platform/web_math` so every state transition, hit test, composition pass, and
//! real `Runtime<S>` window/overlay lifecycle test executes on native `cargo test`.

use crate::{OverlayLevel, ResizeAnchor, ResizeEdge, WindowPlacement};

pub(crate) mod compose;
pub(crate) mod drain;
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) mod host;
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) mod input;
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) mod machine;
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) mod overlay;
mod slot;
pub(crate) mod window;

#[cfg_attr(not(target_arch = "wasm32"), allow(unused_imports))]
pub(crate) use host::InCanvasManager;
#[cfg_attr(not(target_arch = "wasm32"), allow(unused_imports))]
pub(crate) use overlay::{PendingWebOverlay, WebOverlayBuilder, WebOverlayDefaults};
pub(crate) use window::PendingInCanvasWindow;

/// Height of the standard in-canvas window title bar, in logical points.
pub(crate) const TITLEBAR_HEIGHT: f32 = 28.0;
/// Outer corner radius of a titled in-canvas window, in logical points.
pub(crate) const CORNER_RADIUS: f32 = 10.0;
/// Interior grab strip thickness for interactive edge/corner resizing, in logical points.
pub(crate) const RESIZE_BORDER: f32 = 6.0;
/// Side length of the square title-bar close button hit target, in logical points.
pub(crate) const CLOSE_BUTTON_SIZE: f32 = 18.0;
/// Margin between the close button and the right edge of the title bar, in logical points.
pub(crate) const CLOSE_BUTTON_INSET: f32 = 6.0;
/// Starting top-left cascade offset for newly opened unpositioned windows, in logical points.
pub(crate) const CASCADE_OFFSET: (f32, f32) = (32.0, 32.0);
/// Per-window diagonal cascade step, in logical points.
pub(crate) const CASCADE_STEP: f32 = 24.0;
/// Minimum horizontal span of a titled window's title bar kept reachable inside the canvas.
pub(crate) const MIN_VISIBLE_TITLEBAR: f32 = 48.0;
/// Minimum visible overlap for dragged/cascaded borderless windows, in logical points.
pub(crate) const MIN_VISIBLE_BORDERLESS: f32 = 24.0;
/// Default minimum content size when neither `WindowOptions` nor `AppSpec` specifies one.
pub(crate) const DEFAULT_MIN_CONTENT: (f32, f32) = (180.0, 120.0);

/// Where a logical canvas pointer hit inside an in-canvas window's outer frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HitRegion {
    /// Close button inside the title bar.
    CloseButton,
    /// Draggable title bar strip.
    TitleBar,
    /// Resizable outer edge or corner strip.
    Resize(ResizeEdge),
    /// The window's own view content area.
    Content,
}

/// Stacking band ordering windows and overlays bottom-to-top inside one canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ZBand {
    NormalWindow,
    AlwaysOnTopWindow,
    OverlayStatus,
    OverlayAboveStatus,
    OverlayAboveOverlays,
}

impl ZBand {
    pub(crate) const fn for_window(always_on_top: bool) -> Self {
        if always_on_top { Self::AlwaysOnTopWindow } else { Self::NormalWindow }
    }

    pub(crate) const fn for_overlay(level: OverlayLevel) -> Self {
        match level {
            OverlayLevel::Status => Self::OverlayStatus,
            OverlayLevel::AboveStatus => Self::OverlayAboveStatus,
            OverlayLevel::AboveOverlays => Self::OverlayAboveOverlays,
        }
    }
}

/// Chrome decoration and resize capability descriptors for one in-canvas window frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FrameMetrics {
    /// Draws a draggable title bar, close button, border, and rounded corners.
    pub(crate) titled: bool,
    /// Allows interactive edge/corner resizing.
    pub(crate) resizable: bool,
}

impl FrameMetrics {
    pub(crate) const fn borderless() -> Self {
        Self { titled: false, resizable: false }
    }

    #[inline]
    pub(crate) const fn titlebar_height(self) -> f32 {
        if self.titled { TITLEBAR_HEIGHT } else { 0.0 }
    }

    #[inline]
    pub(crate) fn outer_from_content(self, content: (f32, f32)) -> (f32, f32) {
        (sanitize_dim(content.0), sanitize_dim(content.1) + self.titlebar_height())
    }

    #[inline]
    pub(crate) fn content_from_outer(self, outer: [f32; 4]) -> [f32; 4] {
        let tb = self.titlebar_height();
        [outer[0], outer[1] + tb, sanitize_dim(outer[2]), sanitize_dim(outer[3] - tb)]
    }

    #[inline]
    pub(crate) fn titlebar_rect(self, outer: [f32; 4]) -> Option<[f32; 4]> {
        self.titled.then_some([outer[0], outer[1], outer[2].max(1.0), TITLEBAR_HEIGHT.min(outer[3].max(0.0))])
    }

    #[inline]
    pub(crate) fn close_button_rect(self, outer: [f32; 4]) -> Option<[f32; 4]> {
        let tb = self.titlebar_rect(outer)?;
        let size = CLOSE_BUTTON_SIZE.min(tb[3]).min(tb[2]);
        if size <= 0.0 {
            return None;
        }
        let x = (tb[0] + tb[2] - CLOSE_BUTTON_INSET - size).max(tb[0]);
        let y = tb[1] + (tb[3] - size) * 0.5;
        Some([x, y, size, size])
    }

    /// Hit-tests `pos` (in logical canvas points) against `outer`.
    pub(crate) fn hit_test(self, outer: [f32; 4], pos: (f32, f32)) -> Option<HitRegion> {
        if !point_in_rect(outer, pos) {
            return None;
        }
        if let Some(close) = self.close_button_rect(outer)
            && point_in_rect(close, pos)
        {
            return Some(HitRegion::CloseButton);
        }
        if self.titled && self.resizable {
            let b = RESIZE_BORDER.min(outer[2] * 0.25).min(outer[3] * 0.25);
            let left = pos.0 < outer[0] + b;
            let right = pos.0 >= outer[0] + outer[2] - b;
            let top = pos.1 < outer[1] + b;
            let bottom = pos.1 >= outer[1] + outer[3] - b;
            let edge = match (top, bottom, left, right) {
                (true, _, true, _) => Some(ResizeEdge::NorthWest),
                (true, _, _, true) => Some(ResizeEdge::NorthEast),
                (_, true, true, _) => Some(ResizeEdge::SouthWest),
                (_, true, _, true) => Some(ResizeEdge::SouthEast),
                (true, _, _, _) => Some(ResizeEdge::North),
                (_, true, _, _) => Some(ResizeEdge::South),
                (_, _, true, _) => Some(ResizeEdge::West),
                (_, _, _, true) => Some(ResizeEdge::East),
                _ => None,
            };
            if let Some(edge) = edge {
                return Some(HitRegion::Resize(edge));
            }
        }
        if let Some(tb) = self.titlebar_rect(outer)
            && point_in_rect(tb, pos)
        {
            return Some(HitRegion::TitleBar);
        }
        Some(HitRegion::Content)
    }
}

#[inline]
pub(crate) fn sanitize_dim(v: f32) -> f32 {
    if v.is_finite() { v.max(1.0) } else { 1.0 }
}

#[inline]
pub(crate) fn sanitize_coord(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

#[inline]
pub(crate) fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 { scale } else { 1.0 }
}

#[inline]
pub(crate) fn point_in_rect(rect: [f32; 4], pos: (f32, f32)) -> bool {
    pos.0.is_finite()
        && pos.1.is_finite()
        && rect[2] > 0.0
        && rect[3] > 0.0
        && pos.0 >= rect[0]
        && pos.0 < rect[0] + rect[2]
        && pos.1 >= rect[1]
        && pos.1 < rect[1] + rect[3]
}

/// Clamps an outer window origin so its title bar (or a corner of a borderless window) stays
/// reachable inside `canvas` during drags, resizes, canvas shrinks, and default cascading.
pub(crate) fn clamp_origin(
    origin: (f32, f32),
    outer_size: (f32, f32),
    canvas: (f32, f32),
    titled: bool,
) -> (f32, f32) {
    let cw = if canvas.0.is_finite() && canvas.0 > 0.0 { canvas.0 } else { 0.0 };
    let ch = if canvas.1.is_finite() && canvas.1 > 0.0 { canvas.1 } else { 0.0 };
    let ow = sanitize_dim(outer_size.0);
    let oh = sanitize_dim(outer_size.1);
    let ox = if origin.0.is_finite() { origin.0 } else { 0.0 };
    let oy = if origin.1.is_finite() { origin.1 } else { 0.0 };
    let keep_x = if titled { MIN_VISIBLE_TITLEBAR } else { MIN_VISIBLE_BORDERLESS }.min(ow).min(cw);
    let min_x = keep_x - ow;
    let max_x = (cw - keep_x).max(min_x);
    let (min_y, max_y) = if titled {
        let keep_y = TITLEBAR_HEIGHT.min(ch);
        (0.0, (ch - keep_y).max(0.0))
    } else {
        let keep_y = MIN_VISIBLE_BORDERLESS.min(oh).min(ch);
        let min_y = keep_y - oh;
        (min_y, (ch - keep_y).max(min_y))
    };
    (ox.clamp(min_x, max_x), oy.clamp(min_y, max_y))
}

/// Clamps content dimensions against `(min, max)` and optional `aspect_ratio`, ensuring finite
/// dimensions of at least `1.0` point per axis.
pub(crate) fn clamp_content_size(
    size: (f32, f32),
    min: (f32, f32),
    max: Option<(f32, f32)>,
    aspect: Option<(f32, f32)>,
) -> (f32, f32) {
    let raw = (sanitize_dim(size.0), sanitize_dim(size.1));
    let min = (
        if min.0.is_finite() { min.0.max(1.0) } else { 1.0 },
        if min.1.is_finite() { min.1.max(1.0) } else { 1.0 },
    );
    let max = max
        .filter(|&(w, h)| w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0)
        .map(|(w, h)| (w.max(1.0), h.max(1.0)));
    let min = match max {
        Some((mw, mh)) => (min.0.min(mw), min.1.min(mh)),
        None => min,
    };
    let (mut w, mut h) = crate::window::frame::clamp_size(raw, min, max);
    if let Some((rw, rh)) = aspect
        && rw.is_finite()
        && rh.is_finite()
        && rw > 0.0
        && rh > 0.0
    {
        let target = f64::from(rw) / f64::from(rh);
        if target.is_finite() && target > 0.0 {
            let min_w = f64::from(min.0);
            let min_h = f64::from(min.1);
            let (max_w, max_h) = match max {
                Some((mw, mh)) => (f64::from(mw), f64::from(mh)),
                None => (f64::from(f32::MAX), f64::from(f32::MAX)),
            };
            let mut wf = f64::from(w);
            let mut hf = f64::from(h);
            let current = wf / hf.max(1e-3);
            if (current - target).abs() > 1e-4 {
                let candidate_h = wf / target;
                if candidate_h >= min_h && candidate_h <= max_h {
                    hf = candidate_h;
                } else {
                    hf = candidate_h.clamp(min_h, max_h);
                    wf = (hf * target).clamp(min_w, max_w);
                }
            }
            w = wf.clamp(1.0, f64::from(f32::MAX)) as f32;
            h = hf.clamp(1.0, f64::from(f32::MAX)) as f32;
        }
    }
    (sanitize_dim(w), sanitize_dim(h))
}

/// Computes the next outer rect while dragging `edge` by `delta` from `start_outer`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_resize_edge(
    start_outer: [f32; 4],
    edge: ResizeEdge,
    delta: (f32, f32),
    canvas: (f32, f32),
    min_content: (f32, f32),
    max_content: Option<(f32, f32)>,
    aspect: Option<(f32, f32)>,
    titled: bool,
) -> [f32; 4] {
    let tb = if titled { TITLEBAR_HEIGHT } else { 0.0 };
    let dx = if delta.0.is_finite() { delta.0 } else { 0.0 };
    let dy = if delta.1.is_finite() { delta.1 } else { 0.0 };
    let moves_left = matches!(edge, ResizeEdge::West | ResizeEdge::NorthWest | ResizeEdge::SouthWest);
    let moves_right = matches!(edge, ResizeEdge::East | ResizeEdge::NorthEast | ResizeEdge::SouthEast);
    let moves_top = matches!(edge, ResizeEdge::North | ResizeEdge::NorthWest | ResizeEdge::NorthEast);
    let moves_bottom = matches!(edge, ResizeEdge::South | ResizeEdge::SouthWest | ResizeEdge::SouthEast);

    let start_cw = sanitize_dim(start_outer[2]);
    let start_ch = sanitize_dim(start_outer[3] - tb);
    let raw_cw = if moves_left {
        start_cw - dx
    } else if moves_right {
        start_cw + dx
    } else {
        start_cw
    };
    let raw_ch = if moves_top {
        start_ch - dy
    } else if moves_bottom {
        start_ch + dy
    } else {
        start_ch
    };
    let (cw, ch) = clamp_content_size((raw_cw, raw_ch), min_content, max_content, aspect);
    let ow = cw;
    let oh = ch + tb;
    let x = if moves_left { start_outer[0] + (start_outer[2] - ow) } else { start_outer[0] };
    let mut y = if moves_top { start_outer[1] + (start_outer[3] - oh) } else { start_outer[1] };
    let mut final_oh = oh;
    if titled && moves_top && y < 0.0 {
        let bottom = start_outer[1] + start_outer[3];
        y = 0.0;
        let max_ch = (bottom - tb).max(1.0);
        let (_, clamped_ch) = clamp_content_size((cw, max_ch), min_content, max_content, None);
        final_oh = clamped_ch + tb;
        if final_oh > bottom {
            y = 0.0;
        }
    }
    let (cx, cy) = clamp_origin((x, y), (ow, final_oh), canvas, titled);
    [cx, cy, ow, final_oh]
}

/// Computes an outer rect resized to `new_content` while holding `anchor` pinned.
pub(crate) fn anchored_outer_rect(
    current_outer: [f32; 4],
    new_content: (f32, f32),
    anchor: ResizeAnchor,
    titled: bool,
) -> [f32; 4] {
    let tb = if titled { TITLEBAR_HEIGHT } else { 0.0 };
    let ow = sanitize_dim(new_content.0);
    let oh = sanitize_dim(new_content.1) + tb;
    let x = if anchor.pins_right() {
        current_outer[0] + (current_outer[2] - ow)
    } else if anchor.centers_x() {
        current_outer[0] + (current_outer[2] - ow) * 0.5
    } else {
        current_outer[0]
    };
    let y = if anchor.pins_bottom() {
        current_outer[1] + (current_outer[3] - oh)
    } else if anchor.centers_y() {
        current_outer[1] + (current_outer[3] - oh) * 0.5
    } else {
        current_outer[1]
    };
    [x, y, ow, oh]
}

/// Centers an outer window of `outer_size` inside `canvas`, keeping its top-left at least `(0, 0)`
/// when the window is larger than the canvas.
pub(crate) fn center_origin(outer_size: (f32, f32), canvas: (f32, f32)) -> (f32, f32) {
    let cw = if canvas.0.is_finite() && canvas.0 > 0.0 { canvas.0 } else { 0.0 };
    let ch = if canvas.1.is_finite() && canvas.1 > 0.0 { canvas.1 } else { 0.0 };
    let ow = sanitize_dim(outer_size.0);
    let oh = sanitize_dim(outer_size.1);
    (((cw - ow) * 0.5).max(0.0), ((ch - oh) * 0.5).max(0.0))
}

/// Computes a wrapped diagonal cascade origin for an unpositioned newly opened window.
pub(crate) fn default_cascade_origin(
    outer_size: (f32, f32),
    canvas: (f32, f32),
    cascade_index: u32,
    titled: bool,
) -> (f32, f32) {
    let slots = 8u32;
    let step = (cascade_index % slots) as f32 * CASCADE_STEP;
    let max_x = (canvas.0 - outer_size.0).max(0.0);
    let max_y = (canvas.1 - outer_size.1).max(0.0);
    let raw = (
        (CASCADE_OFFSET.0 + step).min(max_x),
        (CASCADE_OFFSET.1 + step).min(max_y),
    );
    clamp_origin(raw, outer_size, canvas, titled)
}

/// Builds a [`WindowPlacement`] snapshot in physical canvas pixels matching `WindowHandle::placement`.
pub(crate) fn window_placement(
    outer: [f32; 4],
    content: [f32; 4],
    canvas: (f32, f32),
    scale: f32,
) -> WindowPlacement {
    let scale = f64::from(sanitize_scale(scale));
    let px_pos = |x: f32, y: f32| -> (i32, i32) {
        (
            (f64::from(x) * scale).round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32,
            (f64::from(y) * scale).round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32,
        )
    };
    let px_size = |w: f32, h: f32| -> (u32, u32) {
        (
            (f64::from(sanitize_dim(w)) * scale).round().max(1.0) as u32,
            (f64::from(sanitize_dim(h)) * scale).round().max(1.0) as u32,
        )
    };
    let display = Some(((0, 0), px_size(canvas.0, canvas.1)));
    WindowPlacement {
        position: px_pos(outer[0], outer[1]),
        content_position: px_pos(content[0], content[1]),
        content_size: px_size(content[2], content[3]),
        scale,
        maximized: false,
        minimized: false,
        full_screen: false,
        restore: None,
        display,
        work_area: display,
    }
}

#[cfg(test)]
#[path = "in_canvas/tests.rs"]
mod tests;