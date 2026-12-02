//! Pure `zwlr_layer_surface_v1` placement geometry (size, anchors, margins, exclusive zone, and
//! output-local origin), kept cross-platform so clamping and edge placement run unit tests on
//! every host without a Wayland compositor.

use crate::el::Align;
use crate::overlay::{Placement, ScreenEdge};
use crate::OverlayPlacement;

/// Edges passed to `zwlr_layer_surface_v1.set_anchor`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LayerAnchor {
    pub top: bool,
    pub bottom: bool,
    pub left: bool,
    pub right: bool,
}

impl LayerAnchor {
    pub(crate) const NONE: Self = Self { top: false, bottom: false, left: false, right: false };
    pub(crate) const ALL: Self = Self { top: true, bottom: true, left: true, right: true };
    pub(crate) const TOP_LEFT: Self = Self { top: true, bottom: false, left: true, right: false };
}

/// Resolved `zwlr_layer_surface_v1` configure inputs and derived output-local origin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LayerGeometry {
    /// Requested logical size `(width, height)` passed to `set_size` (`(0, 0)` for `FullScreen`).
    pub size: (u32, u32),
    /// Anchor edges passed to `set_anchor`.
    pub anchor: LayerAnchor,
    /// Margins `(top, right, bottom, left)` passed to `set_margin`.
    pub margins: (i32, i32, i32, i32),
    /// Value passed to `set_exclusive_zone` (`-1` for `FullScreen`, `0` otherwise).
    pub exclusive_zone: i32,
    /// Surface top-left origin in output-local logical points, when derivable, so pointer input on
    /// this layer surface converts cleanly back to output-local logical coordinates.
    pub origin: Option<(f32, f32)>,
}

fn round_margin(value: f32) -> i32 {
    if !value.is_finite() {
        return 0;
    }
    value.round().clamp(i32::MIN as f32, i32::MAX as f32) as i32
}

/// Computes `zwlr_layer_surface_v1` size, anchors, margins, exclusive zone, and output-local
/// origin for `at` and `placement`.
///
/// For `OverlayPlacement::AtPointer { offset }`:
/// - When `pointer_anchor` is `Some((px, py))` with finite coordinates, anchors `Top | Left` and
///   clamps margins inside `output_area` (using `at.size`), or clamps to non-negative margins
///   when `output_area` is unavailable.
/// - When `pointer_anchor` is `None` (or non-finite), uses empty anchors and zero margins so the
///   compositor centers the overlay on the output.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) fn compute(
    at: Placement,
    placement: Option<OverlayPlacement>,
    output_area: Option<(f32, f32)>,
    pointer_anchor: Option<(f32, f32)>,
) -> LayerGeometry {
    let exclusive_zone = super::exclusive_zone(placement);
    match placement {
        Some(OverlayPlacement::FullScreen) => LayerGeometry {
            size: (0, 0),
            anchor: LayerAnchor::ALL,
            margins: (0, 0, 0, 0),
            exclusive_zone,
            origin: Some((0.0, 0.0)),
        },
        Some(OverlayPlacement::Rect { x, y, .. }) => {
            let left = round_margin(x);
            let top = round_margin(y);
            LayerGeometry {
                size: (at.size.0.ceil().max(1.0) as u32, at.size.1.ceil().max(1.0) as u32),
                anchor: LayerAnchor::TOP_LEFT,
                margins: (top, 0, 0, left),
                exclusive_zone,
                origin: Some((left as f32, top as f32)),
            }
        }
        Some(OverlayPlacement::AtPointer { offset }) => {
            let w = if at.size.0.is_finite() { at.size.0.max(1.0) } else { 1.0 };
            let h = if at.size.1.is_finite() { at.size.1.max(1.0) } else { 1.0 };
            let size = (w.ceil() as u32, h.ceil() as u32);
            match pointer_anchor {
                Some((px, py)) if px.is_finite() && py.is_finite() => {
                    let (lx, ly) = match output_area {
                        Some(area) => crate::overlay::options::clamp_at_pointer((w, h), offset, Some((px, py)), area),
                        None => {
                            let dx = if offset.0.is_finite() { offset.0 } else { 0.0 };
                            let dy = if offset.1.is_finite() { offset.1 } else { 0.0 };
                            ((px + dx).max(0.0), (py + dy).max(0.0))
                        }
                    };
                    let left = round_margin(lx);
                    let top = round_margin(ly);
                    LayerGeometry {
                        size,
                        anchor: LayerAnchor::TOP_LEFT,
                        margins: (top, 0, 0, left),
                        exclusive_zone,
                        origin: Some((left as f32, top as f32)),
                    }
                }
                _ => {
                    let origin = output_area.map(|(aw, ah)| {
                        let aw = if aw.is_finite() && aw > 0.0 { aw } else { 0.0 };
                        let ah = if ah.is_finite() && ah > 0.0 { ah } else { 0.0 };
                        (((aw - w).max(0.0) / 2.0).round(), ((ah - h).max(0.0) / 2.0).round())
                    });
                    LayerGeometry {
                        size,
                        anchor: LayerAnchor::NONE,
                        margins: (0, 0, 0, 0),
                        exclusive_zone,
                        origin,
                    }
                }
            }
        }
        Some(OverlayPlacement::Edge { edge, margin, align, inset }) => {
            let eff = Placement { size: at.size, edge, margin, align, inset };
            edge_geometry(eff, output_area, exclusive_zone)
        }
        None => edge_geometry(at, output_area, exclusive_zone),
    }
}

fn edge_geometry(at: Placement, output_area: Option<(f32, f32)>, exclusive_zone: i32) -> LayerGeometry {
    let (margin, inset) = (round_margin(at.margin), round_margin(at.inset));
    let (top_anchor, bottom_anchor, top, bottom) = match at.edge {
        ScreenEdge::Top => (true, false, margin, 0),
        ScreenEdge::Bottom => (false, true, 0, margin),
    };
    let (left_anchor, right_anchor, left, right) = match at.align {
        Align::Start => (true, false, inset, 0),
        Align::Center => (false, false, 0, 0),
        Align::End => (false, true, 0, inset),
    };
    let origin = match output_area {
        Some(area) => {
            let r = crate::overlay::options::local_rect(at, None, area);
            Some((r[0].round(), r[1].round()))
        }
        None if at.edge == ScreenEdge::Top && at.align == Align::Start => {
            Some((inset as f32, margin as f32))
        }
        None => None,
    };
    LayerGeometry {
        size: (at.size.0.ceil() as u32, at.size.1.ceil() as u32),
        anchor: LayerAnchor { top: top_anchor, bottom: bottom_anchor, left: left_anchor, right: right_anchor },
        margins: (top, right, bottom, left),
        exclusive_zone,
        origin,
    }
}

#[cfg(test)]
#[path = "placement_tests.rs"]
mod tests;
