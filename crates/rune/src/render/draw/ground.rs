//! Fail-closed detection and draw-range skipping for an opaque, full-target root fill instance
//! whose shaded output matches a cleared pass's `LoadOp::Clear` colour bit-for-bit.
//!
//! When a render pass opens with `LoadOp::Clear(clear)` and `instances[0]` is a plain, opaque,
//! unclipped `KIND_RECT` covering the whole viewport in the exact same premultiplied blend-space
//! colour, skipping instance `0` avoids shading a full screen of redundant uber-shader fragments
//! per frame with zero pixel delta.

use std::ops::Range;

use crate::render::{Instance, KIND_RECT, Renderer};

/// Maximum finite coordinate magnitude (`px`) accepted for a full-target ground rect. Matches
/// `upload::occlude::MAX_OCCLUDER_COORD` and stays well below `shader.wgsl`'s `quad_finite`
/// guard so `base_vs` projection arithmetic never overflows.
const MAX_GROUND_COORD: f32 = 1e6;

/// Cached summary of `instances[0]` when it is an opaque, unclipped, unrounded, borderless,
/// non-slanted `KIND_RECT` covering the entire prepared viewport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::render) struct GroundFill {
    pub(in crate::render) fill: [f32; 4],
    pub(in crate::render) srgb_blend: bool,
}

/// Whether `format`'s colour transfer agrees with `srgb_blend` (or is a wide-colour / 10-bit
/// target that supports both linear and extended-sRGB encoding directly).
#[inline]
pub(super) const fn format_matches_blend(format: wgpu::TextureFormat, srgb_blend: bool) -> bool {
    use wgpu::TextureFormat as F;
    match format {
        F::Bgra8Unorm | F::Rgba8Unorm => srgb_blend,
        F::Bgra8UnormSrgb | F::Rgba8UnormSrgb => !srgb_blend,
        F::Rgba16Float | F::Rgb10a2Unorm => true,
        _ => false,
    }
}

/// Returns `Some(GroundFill)` when `first` (`instances[0]`) is a plain, opaque `KIND_RECT` that
/// shades every pixel in `viewport` to `first.fill` exactly (coverage `1.0`, clip `1.0`, alpha
/// `1.0`), matching `shader.wgsl`'s vertex and fragment paths.
#[inline]
pub(in crate::render) fn ground_of(
    first: Option<&Instance>,
    viewport: (u32, u32),
    srgb_blend: bool,
) -> Option<GroundFill> {
    if viewport.0 == 0 || viewport.1 == 0 {
        return None;
    }
    let i = first?;
    if i.params[1] != KIND_RECT {
        return None;
    }
    // No border (`params[0] == 0`), no corner radii (`radii == 0`), non-negative softness `<= 0.5`
    // (keeps `base_vs` `grow = 1.0 + params.z * 2.0 >= 1.0` and `soft = max(params.z, 0.5) == 0.5`),
    // no band window / slant / per-side borders (`uv == 0`), no fade or rounded clip (`fade == 0`),
    // and strictly opaque finite colour (`fill[3] == 1.0`, which also disables `flat_fill` rounding).
    let plain = i.params[0] == 0.0
        && i.params[2] >= 0.0
        && i.params[2] <= 0.5
        && i.radii == [0.0; 4]
        && i.uv == [0.0; 4]
        && i.fade == [0; 4]
        && i.fill[3] == 1.0
        && i.fill[0].is_finite()
        && i.fill[1].is_finite()
        && i.fill[2].is_finite();
    if !plain {
        return None;
    }

    let (w, h) = (viewport.0 as f32, viewport.1 as f32);
    let [rx, ry, rw, rh] = i.rect;
    let finite_rect = rx.is_finite()
        && ry.is_finite()
        && rw.is_finite()
        && rh.is_finite()
        && rw > 0.0
        && rh > 0.0
        && rx.abs() <= MAX_GROUND_COORD
        && ry.abs() <= MAX_GROUND_COORD
        && rw <= 2.0 * MAX_GROUND_COORD
        && rh <= 2.0 * MAX_GROUND_COORD;
    if !finite_rect || !(rx <= 0.0 && ry <= 0.0 && rx + rw >= w && ry + rh >= h) {
        return None;
    }

    // Verify `shader.wgsl`'s exact `sd_rounded` interior evaluation (`q <= -0.5`) at the four
    // extreme pixel centres `(0.5, 0.5)` and `(w - 0.5, h - 0.5)`, catching large finite
    // coordinates whose `f32` `half`/`center` rounding would drop edge coverage below `1.0`.
    let (hx, hy) = (rw * 0.5, rh * 0.5);
    let (cx, cy) = (rx + hx, ry + hy);
    let full_sdf = (0.5 - cx).abs() - hx <= -0.5
        && (w - 0.5 - cx).abs() - hx <= -0.5
        && (0.5 - cy).abs() - hy <= -0.5
        && (h - 0.5 - cy).abs() - hy <= -0.5;
    if !full_sdf {
        return None;
    }

    // Verify `clip_alpha_stops` evaluates to `1.0` at every pixel centre `[0.5, w - 0.5] x
    // [0.5, h - 0.5]` and that `i.clip` stays finite for `base_vs`.
    let [cx0, cy0, cx1, cy1] = i.clip;
    let unclipped = cx0.is_finite()
        && cy0.is_finite()
        && cx1.is_finite()
        && cy1.is_finite()
        && cx0 <= 0.0
        && cy0 <= 0.0
        && cx1 >= w
        && cy1 >= h;
    if !unclipped {
        return None;
    }

    Some(GroundFill { fill: i.fill, srgb_blend })
}

/// Returns whether `clear` matches `ground` bit-for-bit (`f32 -> f64` exact equality) with
/// opaque alpha `1.0`.
#[inline]
pub(super) fn clear_matches_ground(clear: wgpu::Color, ground: [f32; 4]) -> bool {
    clear.r == f64::from(ground[0])
        && clear.g == f64::from(ground[1])
        && clear.b == f64::from(ground[2])
        && clear.a == f64::from(ground[3])
}

/// Pure decision function for skipping `instances[0]` on a render pass that opens with `load`.
#[inline]
pub(super) fn cleared_ground_range(
    ground: Option<GroundFill>,
    srgb_blend: bool,
    format: wgpu::TextureFormat,
    has_active_surfaces: bool,
    vertex_entry_is_vs: bool,
    load: &wgpu::LoadOp<wgpu::Color>,
    range: Range<u32>,
) -> Range<u32> {
    if has_active_surfaces || !vertex_entry_is_vs || range.start != 0 || range.end == 0 {
        return range;
    }
    let (wgpu::LoadOp::Clear(clear), Some(ground)) = (load, ground) else {
        return range;
    };
    if ground.srgb_blend != srgb_blend
        || !format_matches_blend(format, srgb_blend)
        || !clear_matches_ground(*clear, ground.fill)
    {
        return range;
    }
    1..range.end
}

impl Renderer {
    /// Returns `1..range.end` when this pass opens with `LoadOp::Clear` matching the prepared
    /// full-target opaque ground rect (`instances[0]`), or `range` unchanged otherwise.
    #[inline]
    pub(in crate::render) fn cleared_range(
        &self,
        load: &wgpu::LoadOp<wgpu::Color>,
        format: wgpu::TextureFormat,
        range: Range<u32>,
    ) -> Range<u32> {
        let has_active_surfaces = self.surfaces.as_ref().is_some_and(|s| !s.draws_nothing());
        cleared_ground_range(
            self.ground,
            self.srgb_blend,
            format,
            has_active_surfaces,
            self.vertex_entry == "vs",
            load,
            range,
        )
    }
}
