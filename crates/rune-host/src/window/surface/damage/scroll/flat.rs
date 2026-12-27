//! Opaque resizing-rect matching helpers for GPU [`super::plan_scroll`].
//!
//! Allows resizing solid opaque `Kind::Rect` panels (unbordered, uniformly bordered, or per-side
//! bordered) whose clip moves alongside a sliding pane to pair as `FlatResized`, while failing
//! closed on translucency, soft edges, clip fades/rounded clips, banded rings, or slanted rects.

#![forbid(unsafe_code)]

use crate::render::{Instance, Kind, corner_extent, word};

use super::super::diff::{area_u64, hash_words_masked, intersect_rect};
use super::geom::{AA_MARGIN, all_finite, shift_rect_clamped};

/// Maximum finite coordinate magnitude accepted for scroll opaque-rect matching.
const MAX_SCROLL_FLAT_COORD: f32 = 1.0e6;

/// Minimum shared inscribed opaque area (in device pixels) required for a `FlatResized` pair.
pub(super) const MIN_FLAT_PAIR_AREA: u64 = 1024;

/// Whether `inst` is a solid opaque `Kind::Rect` (unbordered, uniformly bordered, or per-side
/// bordered) whose inscribed interior unconditionally shades exact opaque `fill`, failing closed
/// on translucency, soft edges, clip fades/rounded clips, banded rings, or slanted rects.
#[inline]
#[doc(hidden)] pub fn is_scroll_opaque_rect(inst: &Instance) -> bool {
    if inst.kind() != Some(Kind::Rect) || inst.fade != [0; 4] {
        return false;
    }
    if !all_finite(inst.rect)
        || !all_finite(inst.radii)
        || !all_finite(inst.fill)
        || !all_finite(inst.border)
        || !all_finite(inst.params)
        || !all_finite(inst.uv)
        || !all_finite(inst.clip)
    {
        return false;
    }
    if inst.fill[3] != 1.0 || inst.params[2] != 0.0 || inst.params[0] < 0.0 {
        return false;
    }
    let [rx, ry, rw, rh] = inst.rect;
    if !(rw > 0.0 && rh > 0.0) || !(inst.clip[2] > inst.clip[0] && inst.clip[3] > inst.clip[1]) {
        return false;
    }
    let outer = [rx, ry, rx + rw, ry + rh];
    if !all_finite(outer) || !outer.iter().all(|v| v.abs() <= MAX_SCROLL_FLAT_COORD) {
        return false;
    }
    if inst.params[0] == 0.0 {
        inst.uv == [0.0; 4]
    } else if inst.uv == [0.0; 4] {
        true
    } else {
        inst.uv[0] >= 0.0 && inst.uv[1] >= 0.0 && inst.uv[2] >= 0.0 && inst.uv[3] >= 0.0
    }
}

/// 4-way unrolled Fx hash of an opaque `Kind::Rect`'s style ignoring `rect` and `clip` so resizing
/// panels whose clip moves alongside a sliding pane still pair as `FlatResized`.
#[inline]
#[doc(hidden)] pub fn hash_scroll_flat_style(i: &Instance) -> u64 {
    let skip = (0b1111u32 << word::RECT)
        | (1u32 << word::CLIP_X0)
        | (1u32 << word::CLIP_Y0)
        | (1u32 << word::CLIP_X1)
        | (1u32 << word::CLIP_Y1);
    hash_words_masked(i, skip)
}

/// Whether `old` and `new` are solid opaque `Kind::Rect`s sharing identical appearance (`fill`,
/// `border`, `params`, `uv`, `radii`, `fade`), allowing `rect` and `clip` to resize/move.
#[inline]
#[doc(hidden)] pub fn same_scroll_opaque_rect_style(old: &Instance, new: &Instance) -> bool {
    is_scroll_opaque_rect(old)
        && is_scroll_opaque_rect(new)
        && bytemuck::bytes_of(&old.fill) == bytemuck::bytes_of(&new.fill)
        && bytemuck::bytes_of(&old.border) == bytemuck::bytes_of(&new.border)
        && bytemuck::bytes_of(&old.params) == bytemuck::bytes_of(&new.params)
        && bytemuck::bytes_of(&old.uv) == bytemuck::bytes_of(&new.uv)
        && bytemuck::bytes_of(&old.radii) == bytemuck::bytes_of(&new.radii)
        && old.fade == new.fade
}

#[inline]
fn inscribed_hv(edges: [f32; 4], radii: [f32; 4], margin: f32) -> ([f32; 4], [f32; 4]) {
    let max_r = ((edges[2] - edges[0]) * 0.5)
        .min((edges[3] - edges[1]) * 0.5)
        .max(0.0);
    let reach = |r: f32| {
        if r < 0.0 {
            corner_extent(-(-r).min(max_r))
        } else {
            r.min(max_r)
        }
    };
    let [r_tl, r_tr, r_br, r_bl] = radii.map(reach);
    (
        [
            edges[0] + r_tl.max(r_bl) + margin,
            edges[1] + margin,
            edges[2] - r_tr.max(r_br) - margin,
            edges[3] - margin,
        ],
        [
            edges[0] + margin,
            edges[1] + r_tl.max(r_tr) + margin,
            edges[2] - margin,
            edges[3] - r_bl.max(r_br) - margin,
        ],
    )
}

fn scroll_inscribed_opaque_hv(
    inst: &Instance,
    size: (u32, u32),
) -> (Option<[u32; 4]>, Option<[u32; 4]>) {
    if size.0 == 0 || size.1 == 0 || !is_scroll_opaque_rect(inst) {
        return (None, None);
    }
    let [rx, ry, rw, rh] = inst.rect;
    let outer = [rx, ry, rx + rw, ry + rh];
    let bw = inst.params[0];
    let (h_raw, v_raw) = if bw == 0.0 {
        inscribed_hv(outer, inst.radii, AA_MARGIN)
    } else if inst.uv == [0.0; 4] {
        inscribed_hv(outer, inst.radii, bw + AA_MARGIN)
    } else {
        let [bt, br, bb, bl] = inst.uv;
        let inner = [outer[0] + bl, outer[1] + bt, outer[2] - br, outer[3] - bb];
        if !(inner[2] > inner[0] && inner[3] > inner[1]) {
            return (None, None);
        }
        let cut = [bt.max(bl), bt.max(br), bb.max(br), bb.max(bl)];
        let inner_radii = std::array::from_fn(|n| {
            (inst.radii[n].abs() - cut[n]).max(0.0).copysign(inst.radii[n])
        });
        let (oh, ov) = inscribed_hv(outer, inst.radii, AA_MARGIN);
        let (ih, iv) = inscribed_hv(inner, inner_radii, AA_MARGIN);
        (
            [oh[0].max(ih[0]), oh[1].max(ih[1]), oh[2].min(ih[2]), oh[3].min(ih[3])],
            [ov[0].max(iv[0]), ov[1].max(iv[1]), ov[2].min(iv[2]), ov[3].min(iv[3])],
        )
    };
    let clamp_box = |inner: [f32; 4]| -> Option<[u32; 4]> {
        let ox0 = inner[0].max(inst.clip[0] + AA_MARGIN);
        let oy0 = inner[1].max(inst.clip[1] + AA_MARGIN);
        let ox1 = inner[2].min(inst.clip[2] - AA_MARGIN);
        let oy1 = inner[3].min(inst.clip[3] - AA_MARGIN);
        if !all_finite([ox0, oy0, ox1, oy1])
            || !(ox0 - inst.clip[0] >= 0.5
                && inst.clip[2] - ox1 >= 0.5
                && oy0 - inst.clip[1] >= 0.5
                && inst.clip[3] - oy1 >= 0.5)
        {
            return None;
        }
        let x0 = ox0.ceil().max(0.0).min(size.0 as f32) as u32;
        let y0 = oy0.ceil().max(0.0).min(size.1 as f32) as u32;
        let x1 = ox1.floor().max(0.0).min(size.0 as f32) as u32;
        let y1 = oy1.floor().max(0.0).min(size.1 as f32) as u32;
        (x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
    };
    (clamp_box(h_raw), clamp_box(v_raw))
}

#[inline]
fn pick_larger(a: Option<[u32; 4]>, b: Option<[u32; 4]>) -> Option<[u32; 4]> {
    match (a, b) {
        (Some(ra), Some(rb)) => Some(if area_u64(ra) >= area_u64(rb) { ra } else { rb }),
        (Some(r), None) | (None, Some(r)) => Some(r),
        (None, None) => None,
    }
}

/// Whether `inst` is a solid opaque `Kind::Rect` whose largest inscribed opaque interior can
/// reach [`MIN_FLAT_PAIR_AREA`], so it can participate in a `FlatResized` match.
#[inline]
pub(super) fn can_match_resized(inst: &Instance, size: (u32, u32)) -> bool {
    let (h, v) = scroll_inscribed_opaque_hv(inst, size);
    pick_larger(h, v).is_some_and(|r| area_u64(r) >= MIN_FLAT_PAIR_AREA)
}

/// Shared stationary opaque interior `[x0, y0, x1, y1)` for a `FlatResized` scroll pair.
#[inline]
#[doc(hidden)] pub fn scroll_shared_opaque_interior(
    old: &Instance,
    new: &Instance,
    size: (u32, u32),
) -> Option<[u32; 4]> {
    if !same_scroll_opaque_rect_style(old, new) {
        return None;
    }
    let (oh, ov) = scroll_inscribed_opaque_hv(old, size);
    let (nh, nv) = scroll_inscribed_opaque_hv(new, size);
    let ih = oh.and_then(|a| nh.and_then(|b| intersect_rect(a, b)));
    let iv = ov.and_then(|a| nv.and_then(|b| intersect_rect(a, b)));
    pick_larger(ih, iv)
}

/// Shared shifted opaque interior `[x0, y0, x1, y1)` in new-frame coordinates where `new` paints
/// solid `fill` at `p` and `old` painted the exact same solid `fill` at `p - (dx, dy)`.
#[inline]
#[doc(hidden)] pub fn scroll_shared_shifted_opaque_interior(
    old: &Instance,
    new: &Instance,
    dx: i32,
    dy: i32,
    size: (u32, u32),
) -> Option<[u32; 4]> {
    if !same_scroll_opaque_rect_style(old, new) {
        return None;
    }
    let (oh, ov) = scroll_inscribed_opaque_hv(old, size);
    let (nh, nv) = scroll_inscribed_opaque_hv(new, size);
    let ih = oh
        .and_then(|r| shift_rect_clamped(r, dx, dy, size))
        .and_then(|a| nh.and_then(|b| intersect_rect(a, b)));
    let iv = ov
        .and_then(|r| shift_rect_clamped(r, dx, dy, size))
        .and_then(|a| nv.and_then(|b| intersect_rect(a, b)));
    pick_larger(ih, iv)
}

#[cfg(test)]
#[path = "flat_tests.rs"]
mod tests;
