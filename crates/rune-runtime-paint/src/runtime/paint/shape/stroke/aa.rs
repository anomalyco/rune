//! Stroke anti-aliasing helpers: curved round-join detection and sub-pixel boundary sliver
//! routing onto the cached `rune-svg::aaa` coverage mask.

use crate::pixels::ImageAtlas;
use crate::render::Instance;
use crate::shape::{FillRule, StrokeStyle};

use super::super::{ShapeCtx, mask};

/// Returns `true` when a multi-segment opaque round-join polyline looks like a flattened curve
/// (at least 4 segments with a shallow bend or short segment) whose per-segment `KIND_SEGMENT`
/// AA fringes would visibly double-blend at joints.
pub(in super::super) fn has_curved_round_joints(points: &[[f32; 2]], closed: bool, k: [f32; 2]) -> bool {
    let n = points.len();
    let count = if closed { n } else { n.saturating_sub(1) };
    if count < 4 {
        return false;
    }
    let joints = if closed { n } else { n - 2 };
    for i in 0..joints {
        let p0 = points[i];
        let p1 = points[(i + 1) % n];
        let p2 = points[(i + 2) % n];
        let (ax, ay) = ((p1[0] - p0[0]) * k[0], (p1[1] - p0[1]) * k[1]);
        let (bx, by) = ((p2[0] - p1[0]) * k[0], (p2[1] - p1[1]) * k[1]);
        let (la, lb) = (ax.hypot(ay), bx.hypot(by));
        if !(la.is_finite() && lb.is_finite() && la > 1e-4 && lb > 1e-4) {
            continue;
        }
        if la < 8.0 || lb < 8.0 {
            return true;
        }
        let cos_t = (ax * bx + ay * by) / (la * lb);
        if cos_t > 0.5 && cos_t < 0.999_95 {
            return true;
        }
    }
    false
}

/// Returns `true` when an expanded stroke mesh (already in origin-relative device pixels) has a
/// sub-pixel boundary sliver triangle whose hard interior edge would clip the 1 px AA ramp.
#[inline]
pub(super) fn has_stroke_aa_sliver(verts: &[[f32; 2]], tris: &[([usize; 3], u32)]) -> bool {
    mask::has_aa_sliver_triangle(verts, tris, [1.0, 1.0])
}

/// Attempts to rasterize an expanded stroke's `NonZero` contours through the cached AAA mask when
/// its triangulated mesh contains a sub-pixel boundary sliver.
#[allow(clippy::too_many_arguments)]
pub(super) fn try_push_stroke_sliver_mask(
    out: &mut Vec<Instance>,
    local_px: &[[f32; 2]],
    closed: bool,
    width_px: f32,
    dev_style: &StrokeStyle,
    verts: &[[f32; 2]],
    tris: &[([usize; 3], u32)],
    eff_fill: [f32; 4],
    mctx: &ShapeCtx,
    images: Option<&mut ImageAtlas>,
    needs_images: &mut bool,
) -> bool {
    if !has_stroke_aa_sliver(verts, tris) {
        return false;
    }
    if images.is_none() {
        *needs_images = true;
        return false;
    }
    let contours = crate::shape::expand_stroke_contours(local_px, closed, width_px, dev_style);
    if contours.is_empty() {
        return false;
    }
    let dev_ctx = ShapeCtx { k: [1.0, 1.0], quantize: false, ..*mctx };
    mask::try_push_fill_mask_forced(out, &contours, FillRule::NonZero, eff_fill, &dev_ctx, images)
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(in super::super) fn push_expanded_shape_stroke(
    out: &mut Vec<Instance>,
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    style: &StrokeStyle,
    fill: [f32; 4],
    ctx: &ShapeCtx,
    images: Option<&mut ImageAtlas>,
    needs_images: &mut bool,
) -> bool {
    super::push_expanded_stroke_inner(
        out, points, closed, width, style, ctx.origin, ctx.k, ctx.stroke_k_px,
        ctx.quantize, ctx.turn_sc, fill, ctx.clip, ctx.cull_clip, ctx.fade,
        Some(ctx), images, needs_images,
    )
}