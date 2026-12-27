//! Pure-Rust Wayland `wl_subsurface` visibility, logical geometry, and input-region planning.
//!
//! Kept free of `rune-wayland` so every policy decision runs under deterministic unit tests on
//! all targets.

#![cfg_attr(
    not(any(
        test, feature = "test-hooks",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
    )),
    allow(dead_code)
)]

use crate::Occluder;

use super::super::{NativeViewDraw, NativeViewId, dedup_last_indices, upgrade_inner};
use super::plan::sanitize_px;

/// Edge tolerance in physical pixels when checking whether a clip rect cuts into a draw rect on
/// Wayland (avoids hiding on sub-half-pixel float rounding noise).
const PARTIAL_CLIP_EPS: f32 = 0.5;

/// Why a Wayland `wl_subsurface` slot must stay hidden (unmapped) for a frame rather than
/// misclipping or leaking input above Rune content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WaylandHideReason {
    /// Element bounds (or visible clipped bounds) collapsed to zero or non-finite area.
    EmptyRect,
    /// Enclosing scroll view, clipping ancestor, or window edge clips into the element, and the
    /// slot has not opted into [`NativeView::set_self_clipped`](super::super::NativeView::set_self_clipped).
    /// Core `wl_subsurface` cannot clip child buffers without attaching a conflicting
    /// `wp_viewport`, so Rune hides rather than bleeding pixels past the clip rect.
    PartiallyClipped,
    /// One or more non-modal Rune occluders intersect the visible portion of the element. Core
    /// `wl_subsurface` has no cutout mask primitive, so Rune hides rather than drawing above
    /// Rune's overlay.
    Occluded,
}

/// Last-applied Wayland surface-local logical state for one visible hosted `wl_subsurface`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct WaylandAppliedState {
    #[doc(hidden)] pub view_id: NativeViewId,
    /// Surface-local logical X coordinate passed to `wl_subsurface.set_position`.
    ///
    /// Equals the visible clip's left edge when a `self_clipped` slot is partially clipped.
    #[doc(hidden)] pub x: i32,
    /// Surface-local logical Y coordinate passed to `wl_subsurface.set_position`.
    ///
    /// Equals the visible clip's top edge when a `self_clipped` slot is partially clipped.
    #[doc(hidden)] pub y: i32,
    /// Logical width in surface coordinates (advisory / change-detection only; Rune never
    /// attaches a `wp_viewport` to the embedder's `wl_surface`).
    #[doc(hidden)] pub w: i32,
    /// Logical height in surface coordinates.
    #[doc(hidden)] pub h: i32,
    /// `true` for interactive input, `false` for `El::inert` (empty `wl_region` so pointer input
    /// passes through to Rune).
    #[doc(hidden)] pub hit_enabled: bool,
    /// Surface-local logical input-region size `(w, h)` anchored at `(0, 0)` when a
    /// `self_clipped` slot is partially clipped, or `None` to leave the full surface interactive
    /// (`set_input_region(None)`). Ignored when `hit_enabled` is `false`.
    #[doc(hidden)] pub input_clip: Option<(i32, i32)>,
}

/// Per-slot Wayland presentation decision for one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WaylandSlotPlan {
    Visible(WaylandAppliedState),
    Hidden(#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))] WaylandHideReason),
}

/// Whether `clip` trims any edge of `rect` by more than [`PARTIAL_CLIP_EPS`] physical pixels.
#[inline]
#[doc(hidden)] pub fn is_partially_clipped(rect: [f32; 4], clip: Option<[f32; 4]>) -> bool {
    let Some(c) = clip else {
        return false;
    };
    if !rect.iter().all(|v| v.is_finite()) || !c.iter().all(|v| v.is_finite()) {
        return true;
    }
    c[0] > rect[0] + PARTIAL_CLIP_EPS
        || c[1] > rect[1] + PARTIAL_CLIP_EPS
        || (c[0] + c[2]) < (rect[0] + rect[2]) - PARTIAL_CLIP_EPS
        || (c[1] + c[3]) < (rect[1] + rect[3]) - PARTIAL_CLIP_EPS
}

/// Whether any non-modal occluder in `occluders` intersects `rect` with positive physical area.
#[inline]
#[doc(hidden)] pub fn has_intersecting_occluder(rect: [f32; 4], occluders: &[Occluder]) -> bool {
    if !rect.iter().all(|v| v.is_finite()) || rect[2] <= 0.0 || rect[3] <= 0.0 {
        return false;
    }
    let rx0 = rect[0];
    let ry0 = rect[1];
    let rx1 = rect[0] + rect[2];
    let ry1 = rect[1] + rect[3];
    occluders.iter().any(|occ| {
        if !occ.rect.iter().all(|v| v.is_finite()) || occ.rect[2] <= 0.0 || occ.rect[3] <= 0.0 {
            return false;
        }
        let ox0 = occ.rect[0];
        let oy0 = occ.rect[1];
        let ox1 = occ.rect[0] + occ.rect[2];
        let oy1 = occ.rect[1] + occ.rect[3];
        ox1 > rx0 && oy1 > ry0 && ox0 < rx1 && oy0 < ry1
    })
}

/// Plans Wayland `wl_subsurface` visibility, logical surface position, and input-region gating for
/// one [`NativeViewDraw`].
///
/// When the slot has opted into `NativeView::set_self_clipped(true)`, a partially clipped draw
/// stays mapped at the visible clip origin `(clip.x, clip.y)` with a clip-sized input region
/// `(0, 0, w, h)` while the embedder crops its own buffer or `wp_viewport`. Non-modal occluders
/// intersecting the visible portion still hide the slot until they close.
#[doc(hidden)] pub fn plan_wayland_slot(draw: &NativeViewDraw, scale: f32) -> WaylandSlotPlan {
    if !draw.rect.iter().all(|v| v.is_finite()) || draw.rect[2] <= 0.0 || draw.rect[3] <= 0.0 {
        return WaylandSlotPlan::Hidden(WaylandHideReason::EmptyRect);
    }
    let partially_clipped = is_partially_clipped(draw.rect, draw.clip);
    let self_clipped = upgrade_inner(draw).is_some_and(|inner| inner.self_clipped.get());
    if partially_clipped && !self_clipped {
        return WaylandSlotPlan::Hidden(WaylandHideReason::PartiallyClipped);
    }
    let visible_px = if partially_clipped {
        let Some(c) = draw.clip else {
            return WaylandSlotPlan::Hidden(WaylandHideReason::EmptyRect);
        };
        if !c.iter().all(|v| v.is_finite()) || c[2] <= 0.0 || c[3] <= 0.0 {
            return WaylandSlotPlan::Hidden(WaylandHideReason::EmptyRect);
        }
        let x0 = draw.rect[0].max(c[0]);
        let y0 = draw.rect[1].max(c[1]);
        let x1 = (draw.rect[0] + draw.rect[2]).min(c[0] + c[2]);
        let y1 = (draw.rect[1] + draw.rect[3]).min(c[1] + c[3]);
        if x1 <= x0 || y1 <= y0 {
            return WaylandSlotPlan::Hidden(WaylandHideReason::EmptyRect);
        }
        [x0, y0, x1 - x0, y1 - y0]
    } else {
        draw.rect
    };
    if has_intersecting_occluder(visible_px, &draw.occluders) {
        return WaylandSlotPlan::Hidden(WaylandHideReason::Occluded);
    }
    let (x, y, w, h) = if partially_clipped {
        let s = f64::from(scale.max(1e-3));
        let x0 = sanitize_px((f64::from(visible_px[0]) / s) as f32).round() as i32;
        let y0 = sanitize_px((f64::from(visible_px[1]) / s) as f32).round() as i32;
        let x1 = sanitize_px((f64::from(visible_px[0] + visible_px[2]) / s) as f32).round() as i32;
        let y1 = sanitize_px((f64::from(visible_px[1] + visible_px[3]) / s) as f32).round() as i32;
        (x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0))
    } else {
        let (rect_pt, _, _) = draw.points(scale);
        (
            sanitize_px(rect_pt[0] as f32).round() as i32,
            sanitize_px(rect_pt[1] as f32).round() as i32,
            sanitize_px(rect_pt[2] as f32).round() as i32,
            sanitize_px(rect_pt[3] as f32).round() as i32,
        )
    };
    if w <= 0 || h <= 0 {
        return WaylandSlotPlan::Hidden(WaylandHideReason::EmptyRect);
    }
    WaylandSlotPlan::Visible(WaylandAppliedState {
        view_id: draw.view_id,
        x,
        y,
        w,
        h,
        hit_enabled: !draw.inert,
        input_clip: partially_clipped.then_some((w, h)),
    })
}

/// Whether `shown` (currently mapped Wayland subsurfaces in back-to-front paint order) exactly
/// matches `draws` at `scale`.
#[doc(hidden)] pub fn shown_matches_wayland_draws(
    shown: &[WaylandAppliedState],
    draws: &[NativeViewDraw],
    scale: f32,
) -> bool {
    let winners = dedup_last_indices(draws);
    let mut visible_count = 0usize;
    for idx in winners {
        if let WaylandSlotPlan::Visible(state) = plan_wayland_slot(&draws[idx], scale) {
            if shown.get(visible_count) != Some(&state) {
                return false;
            }
            visible_count += 1;
        }
    }
    visible_count == shown.len()
}
