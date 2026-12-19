//! Occluder geometry for `Occlusion::rebuild`: the conservative inscribed opaque box of
//! an opaque `Kind::Rect`, a `Kind::BackdropBlur`'s source reach, an instance's candidate bounds,
//! and the bounded active-occluder list's lookup and insertion.

use super::{AA_MARGIN, BlurGuard, MAX_OCCLUDER_COORD, MAX_OCCLUDERS, MIN_OCCLUDER_AREA, Occluder};
use crate::{Instance, Kind, corner_extent};

#[derive(Clone, Copy)]
enum InscribedTrim {
    Both,
    Vertical,
    Horizontal,
}

/// Returns the conservative inscribed axis-aligned opaque box `[x0, y0, x1, y1]` (window device
/// pixels) where `inst` is guaranteed to shade with `alpha == 1.0` and overwrite the destination
/// under `Blend::SourceOver`, or `None` if `inst` cannot safely act as an occluder.
#[cfg(any(test, feature = "test-hooks"))]
pub fn occluder_opaque_box(inst: &Instance) -> Option<[f32; 4]> {
    let outer = validate_occluder_outer(inst)?;
    occluder_opaque_box_trimmed(inst, outer, InscribedTrim::Both)
}

/// Returns the larger-area conservative axis-trimmed opaque core `[x0, y0, x1, y1]`
/// (full-width vertical trim vs full-height horizontal trim) so rounded bottom sheets and dialogs
/// keep their full horizontal interior clear of rounded corner insets.
pub fn occluder_opaque_box_max_area(inst: &Instance) -> Option<[f32; 4]> {
    let outer = validate_occluder_outer(inst)?;
    if inst.radii == [0.0; 4] {
        return occluder_opaque_box_trimmed(inst, outer, InscribedTrim::Both);
    }
    let v = occluder_opaque_box_trimmed(inst, outer, InscribedTrim::Vertical);
    let h = occluder_opaque_box_trimmed(inst, outer, InscribedTrim::Horizontal);
    match (v, h) {
        (Some(vb), Some(hb)) => {
            let va = (vb[2] - vb[0]) * (vb[3] - vb[1]);
            let ha = (hb[2] - hb[0]) * (hb[3] - hb[1]);
            Some(if va >= ha { vb } else { hb })
        }
        (Some(b), None) | (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

#[inline]
fn validate_occluder_outer(inst: &Instance) -> Option<[f32; 4]> {
    let [rx, ry, rw, rh] = inst.rect;
    // Exact unit alpha: `< 1.0` blends with dst; `> 1.0` produces negative `1.0 - src.a` on
    // unclamped floating-point layer targets (`Rgba16Float`).
    if inst.kind() != Some(Kind::Rect)
        || inst.fill[3] != 1.0
        || !(rw > 0.0 && rh > 0.0 && rw * rh >= MIN_OCCLUDER_AREA)
        || inst.fade != [0; 4]
        // Exact zero soft edge: `> 0.0` feathers edges; `< 0.0` shrinks `base_vs`'s quad expansion.
        || inst.params[2] != 0.0
        || !all_instance_floats_finite(inst)
    {
        return None;
    }
    let outer = [rx, ry, rx + rw, ry + rh];
    if !outer.iter().all(|v| v.abs() <= MAX_OCCLUDER_COORD) {
        return None;
    }
    // Reject banded border rings (`uv[2] < 0`) and slanted rects (`uv[2] == 0 && uv[3] < 0`).
    if inst.uv[2] < 0.0 || (inst.uv[2] == 0.0 && inst.uv[3] < 0.0) {
        return None;
    }
    Some(outer)
}

fn occluder_opaque_box_trimmed(
    inst: &Instance,
    outer: [f32; 4],
    trim: InscribedTrim,
) -> Option<[f32; 4]> {
    let bw = inst.params[0];
    let box_inner = if bw <= 0.0 {
        if inst.uv != [0.0; 4] {
            return None;
        }
        inscribed_rounded_box(outer, inst.radii, AA_MARGIN, trim)
    } else if inst.uv == [0.0; 4] {
        // Uniform border: `d <= -(bw + AA_MARGIN)` guarantees `ring == 0` and `under == 1` in
        // `shader.wgsl`'s `border_over`, emitting `fill` unchanged regardless of border alpha.
        inscribed_rounded_box(outer, inst.radii, bw + AA_MARGIN, trim)
    } else {
        // Per-side border widths `[top, right, bottom, left]` in `uv`. Intersect the outer and
        // inner inscribed boxes so both `d <= -AA_MARGIN` and `inner_d <= -AA_MARGIN` hold even
        // for asymmetric continuous corners.
        let [bt, br, bb, bl] = inst.uv;
        if !(bt >= 0.0 && br >= 0.0 && bb >= 0.0 && bl >= 0.0) {
            return None;
        }
        let inner = [outer[0] + bl, outer[1] + bt, outer[2] - br, outer[3] - bb];
        if !(inner[2] > inner[0] && inner[3] > inner[1]) {
            return None;
        }
        let cut = [bt.max(bl), bt.max(br), bb.max(br), bb.max(bl)];
        let inner_radii = std::array::from_fn(|n| {
            (inst.radii[n].abs() - cut[n]).max(0.0).copysign(inst.radii[n])
        });
        let a = inscribed_rounded_box(outer, inst.radii, AA_MARGIN, trim);
        let b = inscribed_rounded_box(inner, inner_radii, AA_MARGIN, trim);
        [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])]
    };

    let ox0 = box_inner[0].max(inst.clip[0] + AA_MARGIN);
    let oy0 = box_inner[1].max(inst.clip[1] + AA_MARGIN);
    let ox1 = box_inner[2].min(inst.clip[2] - AA_MARGIN);
    let oy1 = box_inner[3].min(inst.clip[3] - AA_MARGIN);
    if !all_finite([ox0, oy0, ox1, oy1]) {
        return None;
    }
    // Guard against huge `clip` coordinates losing precision when adding/subtracting `AA_MARGIN`.
    if !(ox0 - inst.clip[0] >= 0.5
        && inst.clip[2] - ox1 >= 0.5
        && oy0 - inst.clip[1] >= 0.5
        && inst.clip[3] - oy1 >= 0.5)
    {
        return None;
    }
    let (ow, oh) = (ox1 - ox0, oy1 - oy0);
    if !(ow > 0.0 && oh > 0.0) {
        return None;
    }
    let area = ow * oh;
    (area.is_finite() && area >= MIN_OCCLUDER_AREA).then_some([ox0, oy0, ox1, oy1])
}

/// Shrinks `edges = [x0, y0, x1, y1]` past corner arcs (circular and negative Apple continuous
/// corners) plus `margin`. Both `Vertical` and `Horizontal` trims lie strictly inside
/// `sd_rounded <= -margin` because past a corner's extent along either axis both circular and
/// continuous SDFs reduce to straight-edge distance.
#[inline]
fn inscribed_rounded_box(edges: [f32; 4], radii: [f32; 4], margin: f32, trim: InscribedTrim) -> [f32; 4] {
    let max_r = ((edges[2] - edges[0]) * 0.5).min((edges[3] - edges[1]) * 0.5);
    let reach = |r: f32| {
        if r < 0.0 {
            corner_extent(-(-r).min(max_r))
        } else {
            r.min(max_r)
        }
    };
    let [r_tl, r_tr, r_br, r_bl] = radii.map(reach);
    match trim {
        InscribedTrim::Both => [
            edges[0] + r_tl.max(r_bl) + margin,
            edges[1] + r_tl.max(r_tr) + margin,
            edges[2] - r_tr.max(r_br) - margin,
            edges[3] - r_bl.max(r_br) - margin,
        ],
        InscribedTrim::Vertical => [
            edges[0] + margin,
            edges[1] + r_tl.max(r_tr) + margin,
            edges[2] - margin,
            edges[3] - r_bl.max(r_br) - margin,
        ],
        InscribedTrim::Horizontal => [
            edges[0] + r_tl.max(r_bl) + margin,
            edges[1] + margin,
            edges[2] - r_tr.max(r_br) - margin,
            edges[3] - margin,
        ],
    }
}

/// Conservative source-pixel reach `[x0, y0, x1, y1]` sampled by a `Kind::BackdropBlur` (`+3σ + 2`
/// expanded to integer pixel edges plus a `1 px` bilinear-clamp guard), without clamping to the
/// window viewport so isolated offscreen layers stay sound.
pub(super) fn blur_source_reach(inst: &Instance) -> Option<[f32; 4]> {
    rune_paint::backdrop_math::blur_source_reach(inst)
}

/// Conservative window device-pixel bounds `[x0, y0, x1, y1]` enclosing every pixel a
/// `Kind::BackdropBlur` composite may write (`(rect ± 1 px) ∩ (clip ± 1 px)`), or `None` if
/// `inst` has non-finite geometry or cannot be safely culled.
pub(super) fn blur_composite_bounds(inst: &Instance) -> Option<[f32; 4]> {
    if !inst.params[0].is_finite()
        || !all_finite(inst.rect)
        || !all_finite(inst.clip)
        || inst.rect[2] < 0.0
        || inst.rect[3] < 0.0
    {
        return None;
    }
    let x0 = (inst.rect[0] - 1.0).max(inst.clip[0] - 1.0);
    let y0 = (inst.rect[1] - 1.0).max(inst.clip[1] - 1.0);
    let x1 = (inst.rect[0] + inst.rect[2] + 1.0).min(inst.clip[2] + 1.0);
    let y1 = (inst.rect[1] + inst.rect[3] + 1.0).min(inst.clip[3] + 1.0);
    (all_finite([x0, y0, x1, y1]) && x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
}

/// Conservative window device-pixel bounds `[x0, y0, x1, y1]` enclosing every pixel centre `inst`
/// may rasterize, or `None` if `inst` must never be culled.
pub fn candidate_bounds(inst: &Instance) -> Option<[f32; 4]> {
    let kind = inst.kind()?;
    if kind == Kind::Glyph && inst.params[3] < 0.0 {
        return None;
    }
    if !all_finite(inst.rect) || !all_finite(inst.clip) || !all_finite(inst.params) {
        return None;
    }
    if matches!(kind, Kind::Rect | Kind::Shadow) && !all_finite(inst.uv) {
        return None;
    }
    if inst.rect[2] < 0.0 || inst.rect[3] < 0.0 {
        return None;
    }
    let [mut x0, mut y0, mut x1, mut y1] = inst.quad_bounds()?;
    if !all_finite([x0, y0, x1, y1]) || x1 < x0 || y1 < y0 {
        return None;
    }
    if kind == Kind::Glyph && inst.params[0] != 0.0 {
        x0 -= 1.0;
        y0 -= 1.0;
        x1 += 1.0;
        y1 += 1.0;
    }
    // Expand `clip` by `1.0 px`, strictly enclosing `clip_alpha_stops`'s `0.5 px` hard-edge AA ramp.
    let cx0 = x0.max(inst.clip[0] - 1.0);
    let cy0 = y0.max(inst.clip[1] - 1.0);
    let cx1 = x1.min(inst.clip[2] + 1.0);
    let cy1 = y1.min(inst.clip[3] + 1.0);
    (all_finite([cx0, cy0, cx1, cy1]) && cx1 > cx0 && cy1 > cy0).then_some([cx0, cy0, cx1, cy1])
}

#[inline]
pub(super) fn find_occluder(occluders: &[Occluder], blurs: &[BlurGuard], bounds: [f32; 4]) -> Option<u32> {
    for o in occluders {
        if !rect_contains(o.opaque, bounds) {
            continue;
        }
        let blocked = !blurs.is_empty()
            && blurs.iter().any(|b| b.index < o.index && o.index < b.covered_by && rects_overlap(bounds, b.reach));
        if !blocked {
            return Some(o.index);
        }
    }
    None
}

pub(super) fn insert_occluder(
    occluders: &mut [Occluder; MAX_OCCLUDERS],
    occ_len: &mut usize,
    blurs: &[BlurGuard],
    candidate: Occluder,
) {
    // Drop existing occluders strictly contained in `candidate`: because `candidate` has a smaller
    // painter index, it covers a superset of pixels with strictly fewer intervening blurs and a
    // tighter `draw_range` endpoint.
    let mut write = 0;
    for read in 0..*occ_len {
        let existing = occluders[read];
        if !rect_contains(candidate.opaque, existing.opaque) {
            occluders[write] = existing;
            write += 1;
        }
    }
    *occ_len = write;

    let slot = if *occ_len < MAX_OCCLUDERS {
        let s = *occ_len;
        *occ_len += 1;
        s
    } else {
        // When full, skip a candidate already contained in an existing occluder with no
        // intervening blur over its area so disjoint occluders keep their slots.
        let redundant = occluders[..*occ_len].iter().any(|o| {
            rect_contains(o.opaque, candidate.opaque)
                && !blurs.iter().any(|b| b.index < o.index && o.index < b.covered_by && rects_overlap(candidate.opaque, b.reach))
        });
        if redundant {
            return;
        }
        let mut min_idx = 0;
        let mut min_area = occluders[0].area;
        for (k, occ) in occluders[..*occ_len].iter().enumerate().skip(1) {
            if occ.area < min_area {
                min_area = occ.area;
                min_idx = k;
            }
        }
        if candidate.area < min_area {
            return;
        }
        min_idx
    };
    occluders[slot] = candidate;
    if slot > 0 && occluders[slot].area > occluders[0].area {
        occluders.swap(0, slot);
    }
}

#[inline]
fn non_finite_mask4(v: [f32; 4]) -> u32 {
    const EXP: u32 = 0x7F80_0000;
    const INC: u32 = 0x0080_0000;
    (v[0].to_bits() & EXP).wrapping_add(INC)
        | (v[1].to_bits() & EXP).wrapping_add(INC)
        | (v[2].to_bits() & EXP).wrapping_add(INC)
        | (v[3].to_bits() & EXP).wrapping_add(INC)
}

/// Returns `true` iff all 28 `f32` lanes across [`Instance`]'s seven `[f32; 4]` fields are finite
/// (neither `±inf` nor `NaN`), using branchless IEEE-754 exponent checks with zero `unsafe`.
///
/// `Instance::fade` is `[u32; 4]` and is intentionally excluded.
#[inline]
pub(crate) fn all_instance_floats_finite(inst: &Instance) -> bool {
    let bad = non_finite_mask4(inst.rect)
        | non_finite_mask4(inst.radii)
        | non_finite_mask4(inst.fill)
        | non_finite_mask4(inst.border)
        | non_finite_mask4(inst.params)
        | non_finite_mask4(inst.uv)
        | non_finite_mask4(inst.clip);
    (bad & 0x8000_0000) == 0
}

#[inline]
fn all_finite(v: [f32; 4]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite() && v[3].is_finite()
}

#[inline]
fn rect_contains(outer: [f32; 4], inner: [f32; 4]) -> bool {
    outer[0] <= inner[0] && outer[1] <= inner[1] && outer[2] >= inner[2] && outer[3] >= inner[3]
}

#[inline]
pub(super) fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] <= b[2] && a[2] >= b[0] && a[1] <= b[3] && a[3] >= b[1]
}

/// Updates active occluder and backdrop-blur guards for a single `Kind::BackdropBlur` instance at
/// `index`, returning `covered_by` (`VISIBLE` if unoccluded). Clears both lists when the blur's
/// source reach is non-finite or the guard cap overflows.
#[inline]
pub(super) fn record_backdrop_blur(
    inst: &Instance,
    index: usize,
    occluders: &[Occluder],
    occ_len: &mut usize,
    blurs: &mut [BlurGuard; super::MAX_BLUR_GUARDS],
    blur_len: &mut usize,
) -> u32 {
    if *occ_len == 0 {
        return super::VISIBLE;
    }
    let covered_by = blur_composite_bounds(inst)
        .and_then(|b| find_occluder(&occluders[..*occ_len], &blurs[..*blur_len], b))
        .unwrap_or(super::VISIBLE);
    let Some(reach) = blur_source_reach(inst) else {
        *occ_len = 0;
        *blur_len = 0;
        return covered_by;
    };
    if !occluders[..*occ_len]
        .iter()
        .any(|o| o.index < covered_by && rects_overlap(o.opaque, reach))
    {
        return covered_by;
    }
    if *blur_len < super::MAX_BLUR_GUARDS {
        blurs[*blur_len] = BlurGuard { index: index as u32, covered_by, reach };
        *blur_len += 1;
    } else {
        *occ_len = 0;
        *blur_len = 0;
    }
    covered_by
}

/// Rebuilds the active occluder and backdrop-blur guard arrays entering slot `0` by scanning only
/// the fence-free prefix `(1..end0).rev()`, where `end0` is the earliest `Layer`, `LayerEnd`,
/// `Effect`, or native-surface fence in `1..limit`. Leaves `occluded_by[1..end0]` untouched and
/// returns the number of instances scanned in `1..end0`.
pub(super) fn collect_slot0_occluders(
    instances: &[Instance],
    limit: usize,
    surface_fences: &[u32],
    occluders: &mut [Occluder; MAX_OCCLUDERS],
    occ_len: &mut usize,
    blurs: &mut [BlurGuard; super::MAX_BLUR_GUARDS],
    blur_len: &mut usize,
) -> usize {
    let mut end0 = limit.min(instances.len());
    let first_pos = surface_fences.partition_point(|&b| b == 0);
    if let Some(&b) = surface_fences.get(first_pos) {
        end0 = end0.min(b as usize);
    }
    for (j, inst) in instances.iter().enumerate().take(end0).skip(1) {
        if matches!(inst.kind(), Some(Kind::Layer | Kind::LayerEnd | Kind::Effect)) {
            end0 = j;
            break;
        }
    }
    *occ_len = 0;
    *blur_len = 0;
    for i in (1..end0).rev() {
        let inst = &instances[i];
        match inst.kind() {
            Some(Kind::BackdropBlur) => {
                let _ = record_backdrop_blur(inst, i, occluders, occ_len, blurs, blur_len);
            }
            Some(Kind::Rect) => {
                if let Some(opaque) = occluder_opaque_box_max_area(inst) {
                    let area = (opaque[2] - opaque[0]) * (opaque[3] - opaque[1]);
                    insert_occluder(
                        occluders,
                        occ_len,
                        &blurs[..*blur_len],
                        Occluder { index: i as u32, opaque, area },
                    );
                }
            }
            _ => {}
        }
    }
    end0.saturating_sub(1)
}

#[inline]
const fn plain_occlusion_kind(kind: Option<Kind>) -> Option<Kind> {
    match kind {
        Some(
            k @ (Kind::Rect
            | Kind::Shadow
            | Kind::Glyph
            | Kind::Inset
            | Kind::Gradient
            | Kind::Segment
            | Kind::Triangle
            | Kind::Image
            | Kind::Dashed
            | Kind::Radial),
        ) => Some(k),
        Some(Kind::Layer | Kind::LayerEnd | Kind::Effect | Kind::BackdropBlur) | None => None,
    }
}

/// Returns `true` when replacing `old` with `new` at painter index `index` preserves a valid,
/// empty [`super::Occlusion`] map that already satisfies `!any_occluder && !any_disable_layer`.
///
/// Rejects unknown (`None`) and structural/barrier kinds on either side so layer-scope pairing,
/// occlusion-disabling layer flags, and effect/blur boundaries still route through rebuild. For
/// `index > 0`, also rejects replacements that qualify as an opaque occluder; slot `0` is visited
/// last in `Occlusion::rebuild`, cannot occlude any earlier slot, and never sets `any_occluder`.
#[inline]
pub(in crate::upload) fn patched_slot_preserves_unoccluded_empty(
    index: usize,
    old: &Instance,
    new: &Instance,
) -> bool {
    if plain_occlusion_kind(old.kind()).is_none() {
        return false;
    }
    let Some(new_kind) = plain_occlusion_kind(new.kind()) else {
        return false;
    };
    index == 0 || new_kind != Kind::Rect || occluder_opaque_box_max_area(new).is_none()
}

#[cfg(test)]
mod tests {
    use bytemuck::Zeroable;

    use super::{all_instance_floats_finite, occluder_opaque_box_max_area};
    use crate::{Instance, KIND_GLYPH, KIND_RECT, NO_CLIP};

    fn base_rect(x: f32, y: f32, w: f32, h: f32) -> Instance {
        Instance {
            rect: [x, y, w, h],
            fill: [1.0, 1.0, 1.0, 1.0],
            params: [0.0, KIND_RECT, 0.0, 0.0],
            clip: NO_CLIP,
            ..Zeroable::zeroed()
        }
    }

    #[test]
    fn all_instance_floats_finite_matches_scalar_is_finite() {
        let samples = [
            0.0_f32,
            -0.0,
            f32::MAX,
            f32::MIN_POSITIVE,
            1e-40_f32,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
            f32::from_bits(0x7F80_0001),
        ];
        let base = Instance { fade: [u32::MAX; 4], ..Zeroable::zeroed() };
        assert!(all_instance_floats_finite(&base));

        for val in samples {
            let expected = val.is_finite();
            for field in 0..7 {
                for lane in 0..4 {
                    let mut inst = base;
                    match field {
                        0 => inst.rect[lane] = val,
                        1 => inst.radii[lane] = val,
                        2 => inst.fill[lane] = val,
                        3 => inst.border[lane] = val,
                        4 => inst.params[lane] = val,
                        5 => inst.uv[lane] = val,
                        _ => inst.clip[lane] = val,
                    }
                    assert_eq!(
                        all_instance_floats_finite(&inst),
                        expected,
                        "field={field} lane={lane} bits={:#010x}",
                        val.to_bits(),
                    );
                }
            }
        }
    }

    #[test]
    fn occluder_opaque_box_max_area_handles_borderline_and_nan_rects() {
        assert_eq!(occluder_opaque_box_max_area(&base_rect(0.0, 0.0, 64.0, 64.0)), None);
        assert_eq!(occluder_opaque_box_max_area(&base_rect(0.0, 0.0, 63.0, 65.0)), None);
        assert_eq!(
            occluder_opaque_box_max_area(&base_rect(0.0, 0.0, 66.0, 66.0)),
            Some([1.0, 1.0, 65.0, 65.0]),
        );
        assert_eq!(
            occluder_opaque_box_max_area(&base_rect(999_934.0, 0.0, 66.0, 66.0)),
            Some([999_935.0, 1.0, 999_999.0, 65.0]),
        );
        for bad in [
            base_rect(0.0, 0.0, f32::NAN, 100.0),
            base_rect(0.0, 0.0, 100.0, f32::NAN),
            base_rect(f32::NAN, 0.0, 100.0, 100.0),
            base_rect(0.0, 0.0, -100.0, 100.0),
            base_rect(0.0, 0.0, 0.0, 100.0),
            base_rect(0.0, 0.0, f32::INFINITY, 100.0),
            Instance { fill: [1.0, 1.0, 1.0, 0.99], ..base_rect(0.0, 0.0, 100.0, 100.0) },
            Instance { fill: [1.0, 1.0, 1.0, f32::NAN], ..base_rect(0.0, 0.0, 100.0, 100.0) },
            Instance { params: [0.0, KIND_GLYPH, 0.0, 0.0], ..base_rect(0.0, 0.0, 100.0, 100.0) },
            Instance {
                radii: [8.0; 4],
                border: [f32::NAN, 0.0, 0.0, 0.0],
                ..base_rect(0.0, 0.0, 200.0, 200.0)
            },
        ] {
            assert_eq!(occluder_opaque_box_max_area(&bad), None);
        }
        let wide_rounded = Instance { radii: [20.0; 4], ..base_rect(0.0, 0.0, 300.0, 120.0) };
        assert_eq!(occluder_opaque_box_max_area(&wide_rounded), Some([21.0, 1.0, 279.0, 119.0]));
    }
}
