//! Geometry, clip-invariance, and stream-safety helpers for GPU [`super::plan_scroll`].
//!
//! Every predicate here matches `shader.wgsl`, `clip.wgsl`, and `rune-paint/src/place.rs`
//! conservatively (failing closed on non-finite values, unsupported kinds, or non-in-place layers).

#![forbid(unsafe_code)]

use crate::render::{
    INSTANCE_WORDS, Instance, Kind, corner_extent, f16_bits_to_f32, unpack_clip_radii, word,
};

use super::super::diff::{bounds, clip_bounds, intersect_rect};

/// Antialiasing safety margin in device pixels.
const AA_MARGIN: f32 = 1.0;

#[inline]
pub(super) fn words(i: &Instance) -> &[u32; INSTANCE_WORDS] {
    bytemuck::cast_ref(i)
}

#[inline]
fn all_finite(v: [f32; 4]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite() && v[3].is_finite()
}

/// Whether `inst` is a balanced, pointwise, in-place `Kind::Layer` safe to carry across a GPU
/// scroll blit (plain opacity/clip/cutout or `El::cache`, with no blur, turn, affine/perspective
/// transform, custom shader, mask, motion blur, drop shadow, scroll-fade blur, or layer fade stops).
#[inline]
pub(super) fn is_scroll_safe_layer(inst: &Instance) -> bool {
    inst.kind() == Some(Kind::Layer)
        && inst.params[2] == 0.0
        && inst.border[1] == 0.0
        && (inst.params[3] == 0.0 || inst.params[3] == 1.0)
        && !inst.is_affine_layer()
        && !inst.is_perspective_layer()
        && inst.layer_fade_stops().is_none()
        && all_finite(inst.rect)
        && all_finite(inst.clip)
        && all_finite(inst.radii)
        && all_finite(inst.fill)
}

/// Expands an axis-aligned instance's `rect ∩ clip` outward by `pad + 1.0` device pixels, clamped
/// to `size`. Returns `None` on non-finite geometry or negative padding, `Some(None)` when empty.
#[inline]
fn hazard_expanded_bounds(inst: &Instance, pad: f32, size: (u32, u32)) -> Option<Option<[u32; 4]>> {
    if !all_finite(inst.rect) || !all_finite(inst.clip) || !pad.is_finite() || pad < 0.0 {
        return None;
    }
    let x0 = inst.rect[0].max(inst.clip[0]);
    let y0 = inst.rect[1].max(inst.clip[1]);
    let x1 = (inst.rect[0] + inst.rect[2]).min(inst.clip[2]);
    let y1 = (inst.rect[1] + inst.rect[3]).min(inst.clip[3]);
    if !(x1 > x0 && y1 > y0) {
        return Some(None);
    }
    let m = pad + 1.0;
    let (w, h) = (size.0 as f32, size.1 as f32);
    let rx0 = (x0 - m).floor().clamp(0.0, w) as u32;
    let ry0 = (y0 - m).floor().clamp(0.0, h) as u32;
    let rx1 = (x1 + m).ceil().clamp(0.0, w) as u32;
    let ry1 = (y1 + m).ceil().clamp(0.0, h) as u32;
    Some((rx1 > rx0 && ry1 > ry0).then_some([rx0, ry0, rx1, ry1]))
}

/// Whether `inst` is an axis-aligned non-scroll-safe `Kind::Layer` (plain blur, `LAYER_MASK_PARAM`,
/// or `LAYER_FADE_STOPS_PARAM`) whose footprint can be conservatively bounded in screen space when
/// it sits completely inside the unchanged `prefix` or `suffix` and stays disjoint from the scroll
/// blit and dirty rects.
#[inline]
fn edge_disjoint_layer_pad(inst: &Instance) -> Option<f32> {
    if inst.kind() != Some(Kind::Layer)
        || inst.is_affine_layer()
        || inst.is_perspective_layer()
        || inst.border[1] != 0.0
        || !inst.params[2].is_finite()
        || inst.params[2] < 0.0
        || !all_finite(inst.rect)
        || !all_finite(inst.clip)
        || !all_finite(inst.radii)
        || !all_finite(inst.fill)
    {
        return None;
    }
    if !(inst.params[3] == 0.0
        || inst.params[3] == 1.0
        || inst.params[3] == crate::render::LAYER_MASK_PARAM
        || inst.params[3] == crate::render::LAYER_FADE_STOPS_PARAM)
    {
        return None;
    }
    Some((3.0 * inst.params[2]).ceil() + 2.0)
}

#[inline]
fn overlaps_any(r: [u32; 4], regions: &[[u32; 4]]) -> bool {
    regions.iter().any(|&reg| intersect_rect(r, reg).is_some())
}

#[inline]
fn expand_rect_clamped(r: [u32; 4], pad: f32, size: (u32, u32)) -> [u32; 4] {
    let m = pad.max(0.0).ceil() as u32;
    [
        r[0].saturating_sub(m),
        r[1].saturating_sub(m),
        r[2].saturating_add(m).min(size.0),
        r[3].saturating_add(m).min(size.1),
    ]
}

/// Validates `instances` for GPU scroll-blit safety and balanced layer scopes, scoping strict
/// scroll-safe layer / backdrop-blur rejection to the active differing middle slice and scopes
/// overlapping `active` (`join(init_dst, init_src)`).
///
/// Self-contained, axis-aligned unchanged edge hazards (`BackdropBlur`, `LAYER_MASK_PARAM`,
/// `LAYER_FADE_STOPS_PARAM`, or blurred layers sitting strictly inside `0..prefix` or
/// `suffix_start..instances.len()` and disjoint from `active`) are admitted and flagged via the
/// second tuple element so [`disjoint_edge_hazards_clear`] verifies them against final dirty rects.
pub(super) fn validate_stream(
    instances: &[Instance],
    active: [u32; 4],
    size: (u32, u32),
    prefix: usize,
    suffix_start: usize,
) -> Option<(bool, bool)> {
    let mut depth = 0usize;
    let mut has_layers = false;
    let mut has_edge_hazards = false;
    let mut disjoint_layer: Option<(usize, bool, f32)> = None;
    let active_slice = [active];

    for (idx, inst) in instances.iter().enumerate() {
        if idx == prefix && disjoint_layer.is_some() {
            return None;
        }
        let in_edge = idx < prefix || idx >= suffix_start;
        match inst.kind() {
            Some(Kind::Layer) => {
                if let Some((open_depth, was_prefix, outer_pad)) = disjoint_layer {
                    let pad = edge_disjoint_layer_pad(inst)?;
                    let total_pad = outer_pad + pad;
                    if let Some(b) = hazard_expanded_bounds(inst, total_pad, size)?
                        && overlaps_any(b, &active_slice)
                    {
                        return None;
                    }
                    disjoint_layer = Some((open_depth, was_prefix, total_pad));
                    depth += 1;
                    has_layers = true;
                } else if is_scroll_safe_layer(inst) {
                    depth += 1;
                    has_layers = true;
                } else if in_edge {
                    let pad = edge_disjoint_layer_pad(inst)?;
                    if let Some(b) = hazard_expanded_bounds(inst, pad, size)?
                        && overlaps_any(b, &active_slice)
                    {
                        return None;
                    }
                    disjoint_layer = Some((depth, idx < prefix, pad));
                    has_edge_hazards = true;
                    depth += 1;
                    has_layers = true;
                } else {
                    return None;
                }
            }
            Some(Kind::LayerEnd) => {
                depth = depth.checked_sub(1)?;
                has_layers = true;
                if let Some((open_depth, was_prefix, _)) = disjoint_layer
                    && open_depth == depth
                {
                    if was_prefix != (idx < prefix) {
                        return None;
                    }
                    disjoint_layer = None;
                }
            }
            Some(Kind::BackdropBlur) => {
                if !in_edge || !inst.params[0].is_finite() || inst.params[0] < 0.0 {
                    return None;
                }
                let pad = (3.0 * inst.params[0]).ceil() + 2.0;
                if let Some(b) = hazard_expanded_bounds(inst, pad, size)?
                    && overlaps_any(b, &active_slice)
                {
                    return None;
                }
                has_edge_hazards = true;
            }
            Some(Kind::Effect) | None => return None,
            Some(kind) => {
                if !all_finite(inst.rect) || !all_finite(inst.clip) {
                    return None;
                }
                if matches!(kind, Kind::Rect | Kind::Shadow) && !all_finite(inst.uv) {
                    return None;
                }
                if let Some((_, _, blur_pad)) = disjoint_layer
                    && let Some(b) = bounds(inst, size)
                    && overlaps_any(expand_rect_clamped(b, blur_pad, size), &active_slice)
                {
                    return None;
                }
            }
        }
    }
    (depth == 0 && disjoint_layer.is_none()).then_some((has_layers, has_edge_hazards))
}

/// Verifies every unchanged edge `BackdropBlur` or non-scroll-safe `Kind::Layer` (and its
/// children, expanded by any enclosing blur filter radius) in `0..prefix` and
/// `suffix_start..instances.len()` stays strictly disjoint from all `regions` (final `draw_xy`,
/// `dst_rect`, and `src_rect`).
pub(super) fn disjoint_edge_hazards_clear(
    instances: &[Instance],
    regions: &[[u32; 4]],
    size: (u32, u32),
    prefix: usize,
    suffix_start: usize,
) -> bool {
    if regions.is_empty() {
        return true;
    }
    for slice in [&instances[..prefix], &instances[suffix_start..]] {
        let mut depth = 0usize;
        let mut disjoint_depth: Option<(usize, f32)> = None;
        for inst in slice {
            match inst.kind() {
                Some(Kind::Layer) => {
                    if disjoint_depth.is_some() || !is_scroll_safe_layer(inst) {
                        let Some(pad) = edge_disjoint_layer_pad(inst) else {
                            return false;
                        };
                        let total_pad = disjoint_depth.map_or(pad, |(_, outer)| outer + pad);
                        let Some(maybe_b) = hazard_expanded_bounds(inst, total_pad, size) else {
                            return false;
                        };
                        if maybe_b.is_some_and(|b| overlaps_any(b, regions)) {
                            return false;
                        }
                        disjoint_depth = Some(match disjoint_depth {
                            Some((d, _)) => (d, total_pad),
                            None => (depth, total_pad),
                        });
                    }
                    depth += 1;
                }
                Some(Kind::LayerEnd) => {
                    let Some(next) = depth.checked_sub(1) else {
                        return false;
                    };
                    depth = next;
                    if let Some((d, _)) = disjoint_depth
                        && d == depth
                    {
                        disjoint_depth = None;
                    }
                }
                Some(Kind::BackdropBlur) => {
                    let pad = (3.0 * inst.params[0].max(0.0)).ceil() + 2.0;
                    let Some(maybe_b) = hazard_expanded_bounds(inst, pad, size) else {
                        return false;
                    };
                    if maybe_b.is_some_and(|b| overlaps_any(b, regions)) {
                        return false;
                    }
                }
                Some(_) => {
                    if let Some((_, blur_pad)) = disjoint_depth
                        && let Some(b) = bounds(inst, size)
                        && overlaps_any(expand_rect_clamped(b, blur_pad, size), regions)
                    {
                        return false;
                    }
                }
                None => return false,
            }
        }
    }
    true
}

/// Translation axis mode for voter bucketing.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Axis {
    Vertical,
    Horizontal,
    Both,
}

/// FNV-1a hash of an instance ignoring coordinates moved along `axis` and clip words.
#[inline]
pub(super) fn vote_key(i: &Instance, axis: Axis) -> u64 {
    let p = i.points();
    let y = (1u32 << word::RECT_Y) | (1u32 << word::CLIP_Y0) | (1u32 << word::CLIP_Y1) | p.y_words_mask();
    let x = (1u32 << word::RECT_X) | (1u32 << word::CLIP_X0) | (1u32 << word::CLIP_X1) | p.x_words_mask();
    let skip = match axis {
        Axis::Vertical => y,
        Axis::Horizontal => x,
        Axis::Both => x | y,
    };
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for (k, &w) in words(i).iter().enumerate() {
        if (skip >> k) & 1 != 0 {
            continue;
        }
        h = (h ^ u64::from(w)).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// FNV-1a hash of an instance ignoring its four clip words (`CLIP_X0..=CLIP_Y1`).
#[inline]
pub(super) fn hash_noclip(i: &Instance) -> u64 {
    let skip = (1u32 << word::CLIP_X0)
        | (1u32 << word::CLIP_Y0)
        | (1u32 << word::CLIP_X1)
        | (1u32 << word::CLIP_Y1);
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for (k, &w) in words(i).iter().enumerate() {
        if (skip >> k) & 1 != 0 {
            continue;
        }
        h = (h ^ u64::from(w)).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// FNV-1a hash of a flat opaque `Kind::Rect`'s non-`rect` style (`radii`, `fill`, `border`,
/// `params`, `uv`, `clip`, `fade`).
#[inline]
pub(super) fn hash_flat_style(i: &Instance) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &w in &words(i)[4..] {
        h = (h ^ u64::from(w)).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Whether `new_inst` is `old_inst` with every geometric point translated by `(dx, dy)` (clip
/// excluded), bit for bit.
#[inline]
pub(super) fn moved_by(new_inst: &Instance, old_inst: &Instance, dx: i32, dy: i32) -> bool {
    let kind = new_inst.kind();
    if kind != old_inst.kind() || matches!(kind, Some(Kind::LayerEnd | Kind::Effect | Kind::BackdropBlur) | None) {
        return false;
    }
    let mut shifted = *old_inst;
    shifted.translate_geometry(dx as f32, dy as f32);
    let (wa, ws) = (words(new_inst), words(&shifted));
    new_inst.rect[0] == old_inst.rect[0] + dx as f32
        && new_inst.rect[1] == old_inst.rect[1] + dy as f32
        && (0..INSTANCE_WORDS).all(|k| {
            k == word::CLIP_X0
                || k == word::CLIP_Y0
                || k == word::CLIP_X1
                || k == word::CLIP_Y1
                || wa[k] == ws[k]
        })
}

/// Whether every clip edge of `a` either stayed equal to `b` or shifted by `(dx, dy)`.
#[inline]
pub(super) fn clip_edges_compatible(a: [f32; 4], b: [f32; 4], dx: i32, dy: i32) -> bool {
    let (fdx, fdy) = (dx as f32, dy as f32);
    let ok = |ae: f32, be: f32, d: f32| ae == be || ae == be + d;
    ok(a[0], b[0], fdx) && ok(a[1], b[1], fdy) && ok(a[2], b[2], fdx) && ok(a[3], b[3], fdy)
}

#[inline]
fn max_corner_reach(w: f32, h: f32, radii: [f32; 4]) -> f32 {
    let max_r = (w * 0.5).min(h * 0.5).max(0.0);
    radii.iter().fold(0.0f32, |acc, &r| {
        if !r.is_finite() {
            return f32::INFINITY;
        }
        let reach = if r < 0.0 {
            corner_extent(-(-r).min(max_r))
        } else {
            r.min(max_r)
        };
        acc.max(reach)
    })
}

/// Decodes conservative clip-edge fade insets `[left, top, right, bottom]` matching `clip.wgsl`.
#[inline]
fn clip_fade_inset(fade: [u32; 4]) -> Option<[f32; 4]> {
    if fade == [0; 4] {
        return Some([0.5; 4]);
    }
    let half = |w: u32, hi: bool| f16_bits_to_f32((if hi { w >> 16 } else { w }) as u16);
    let f = [
        half(fade[0], false),
        half(fade[0], true),
        half(fade[1], false),
        half(fade[1], true),
    ];
    if !all_finite(f) {
        return None;
    }
    Some(std::array::from_fn(|e| {
        let off = ((fade[2] >> (e * 8)) & 0x7f) as f32 / 127.0;
        if off >= 1.0 || f[e] == 0.0 {
            0.5
        } else {
            f[e].abs().max(0.5)
        }
    }))
}

/// Region `[x0, y0, x1, y1)` in new-frame device pixels where `new_inst`'s clip at `(x, y)` is
/// guaranteed to evaluate identically to `old_inst`'s clip at `(x - dx, y - dy)`.
pub(super) fn safe_clip_rect(
    old_inst: &Instance,
    new_inst: &Instance,
    dx: i32,
    dy: i32,
    size: (u32, u32),
) -> Option<[u32; 4]> {
    if !(new_inst.clip[2] > new_inst.clip[0]
        && new_inst.clip[3] > new_inst.clip[1]
        && old_inst.clip[2] > old_inst.clip[0]
        && old_inst.clip[3] > old_inst.clip[1])
    {
        return None;
    }
    let (fdx, fdy) = (dx as f32, dy as f32);
    let moved = [
        new_inst.clip[0] == old_inst.clip[0] + fdx,
        new_inst.clip[1] == old_inst.clip[1] + fdy,
        new_inst.clip[2] == old_inst.clip[2] + fdx,
        new_inst.clip[3] == old_inst.clip[3] + fdy,
    ];
    if moved == [true; 4] {
        return Some([0, 0, size.0, size.1]);
    }
    let mut new_inset = clip_fade_inset(new_inst.fade)?;
    let mut old_inset = clip_fade_inset(old_inst.fade)?;
    // If the clip has rounded corners and did not translate rigidly as a whole, require pixels to
    // stay clear of both old and new rounded corner extents on all four edges.
    let mut force_all_edges = false;
    if new_inst.fade[3] != 0 {
        let nr = unpack_clip_radii(new_inst.fade[3]);
        let n_reach = max_corner_reach(
            new_inst.clip[2] - new_inst.clip[0],
            new_inst.clip[3] - new_inst.clip[1],
            nr,
        );
        let o_reach = max_corner_reach(
            old_inst.clip[2] - old_inst.clip[0],
            old_inst.clip[3] - old_inst.clip[1],
            nr,
        );
        if !n_reach.is_finite() || !o_reach.is_finite() {
            return None;
        }
        for (ni, oi) in new_inset.iter_mut().zip(&mut old_inset) {
            *ni = ni.max(n_reach + 0.5);
            *oi = oi.max(o_reach + 0.5);
        }
        force_all_edges = true;
    }
    let (w, h) = (size.0 as f32, size.1 as f32);
    let x0 = if !force_all_edges && moved[0] {
        0u32
    } else {
        (new_inst.clip[0] + new_inset[0] + 0.5)
            .max(old_inst.clip[0] + fdx + old_inset[0] + 0.5)
            .ceil()
            .max(0.0)
            .min(w) as u32
    };
    let y0 = if !force_all_edges && moved[1] {
        0u32
    } else {
        (new_inst.clip[1] + new_inset[1] + 0.5)
            .max(old_inst.clip[1] + fdy + old_inset[1] + 0.5)
            .ceil()
            .max(0.0)
            .min(h) as u32
    };
    let x1 = if !force_all_edges && moved[2] {
        size.0
    } else {
        (new_inst.clip[2] - new_inset[2] - 0.5)
            .min(old_inst.clip[2] + fdx - old_inset[2] - 0.5)
            .floor()
            .max(0.0)
            .min(w) as u32
    };
    let y1 = if !force_all_edges && moved[3] {
        size.1
    } else {
        (new_inst.clip[3] - new_inset[3] - 0.5)
            .min(old_inst.clip[3] + fdy - old_inset[3] - 0.5)
            .floor()
            .max(0.0)
            .min(h) as u32
    };
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
}

/// Whether stationary instance `inst` paints identical fragments at `(x, y)` and `(x - dx, y - dy)`
/// everywhere across `both` (`join(D, S)`): either flat solid interior over all of `both`, or
/// vertical-scroll row-invariant (`dx == 0`), or horizontal-slide column-invariant (`dy == 0`).
pub(super) fn stationary_invariant(inst: &Instance, both: [u32; 4], dx: i32, dy: i32) -> bool {
    if inst.kind() != Some(Kind::Rect)
        || inst.fade != [0; 4]
        || inst.params[2] != 0.0
        || inst.uv != [0.0; 4]
        || !all_finite(inst.rect)
        || !all_finite(inst.radii)
        || !all_finite(inst.fill)
        || !all_finite(inst.border)
        || !all_finite(inst.params)
        || !all_finite(inst.clip)
    {
        return false;
    }
    let [rx, ry, rw, rh] = inst.rect;
    if !(rw > 0.0 && rh > 0.0 && inst.params[0] >= 0.0)
        || !(inst.clip[2] > inst.clip[0] && inst.clip[3] > inst.clip[1])
    {
        return false;
    }
    let bw = inst.params[0];
    let bx0 = both[0] as f32;
    let by0 = both[1] as f32;
    let bx1 = both[2] as f32;
    let by1 = both[3] as f32;
    let max_r = (rw * 0.5).min(rh * 0.5);
    let reach = |r: f32| {
        if r < 0.0 {
            corner_extent(-(-r).min(max_r))
        } else {
            r.min(max_r)
        }
    };
    let [r_tl, r_tr, r_br, r_bl] = inst.radii.map(reach);
    let m = bw + AA_MARGIN;
    let clip_ok_x = bx0 >= inst.clip[0] + AA_MARGIN
        && bx1 <= inst.clip[2] - AA_MARGIN
        && bx0 - inst.clip[0] >= 0.5
        && inst.clip[2] - bx1 >= 0.5;
    let clip_ok_y = by0 >= inst.clip[1] + AA_MARGIN
        && by1 <= inst.clip[3] - AA_MARGIN
        && by0 - inst.clip[1] >= 0.5
        && inst.clip[3] - by1 >= 0.5;
    // 1. Flat solid interior (horizontal-trimmed or vertical-trimmed core covers all of `both`).
    if clip_ok_x && clip_ok_y {
        let horiz = bx0 >= rx + r_tl.max(r_bl) + m
            && bx1 <= rx + rw - r_tr.max(r_br) - m
            && by0 >= ry + m
            && by1 <= ry + rh - m;
        let vert = bx0 >= rx + m
            && bx1 <= rx + rw - m
            && by0 >= ry + r_tl.max(r_tr) + m
            && by1 <= ry + rh - r_bl.max(r_br) - m;
        if horiz || vert {
            return true;
        }
    }
    // 2. Vertical scroll (`dx == 0`): straight middle rows depend on x alone.
    let reach_all = r_tl.max(r_tr).max(r_br).max(r_bl);
    let axis_m = reach_all + bw + 2.0;
    if dx == 0 && clip_ok_y && by0 >= ry + axis_m && by1 <= ry + rh - axis_m {
        return true;
    }
    // 3. Horizontal slide (`dy == 0`): straight middle columns depend on y alone.
    if dy == 0 && clip_ok_x && bx0 >= rx + axis_m && bx1 <= rx + rw - axis_m {
        return true;
    }
    false
}

/// Translates `[x0, y0, x1, y1]` by `(dx, dy)` clamping to `[0..size]`, returning `None` if empty.
#[inline]
pub(super) fn shift_rect_clamped(
    r: [u32; 4],
    dx: i32,
    dy: i32,
    size: (u32, u32),
) -> Option<[u32; 4]> {
    let x0 = (i64::from(r[0]) + i64::from(dx)).clamp(0, i64::from(size.0)) as u32;
    let y0 = (i64::from(r[1]) + i64::from(dy)).clamp(0, i64::from(size.1)) as u32;
    let x1 = (i64::from(r[2]) + i64::from(dx)).clamp(0, i64::from(size.0)) as u32;
    let y1 = (i64::from(r[3]) + i64::from(dy)).clamp(0, i64::from(size.1)) as u32;
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
}

/// Clamps candidate blit destination `r` so BOTH `r` and `r - (dx, dy)` stay strictly inside `size`.
#[inline]
pub(super) fn clamp_blit_dst(r: [u32; 4], dx: i32, dy: i32, size: (u32, u32)) -> Option<[u32; 4]> {
    let min_x = dx.max(0) as u32;
    let min_y = dy.max(0) as u32;
    let max_x = (i64::from(size.0) + i64::from(dx.min(0))).max(0) as u32;
    let max_y = (i64::from(size.1) + i64::from(dy.min(0))).max(0) as u32;
    let x0 = r[0].max(min_x).min(size.0);
    let y0 = r[1].max(min_y).min(size.1);
    let x1 = r[2].min(max_x).min(size.0);
    let y1 = r[3].min(max_y).min(size.1);
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
}

/// Shared upper bound on total instances visited across all `Kind::Layer` scope walks in one
/// scroll-plan attempt so deeply nested layers never go quadratic.
pub(super) const MAX_LAYER_SCOPE_VISITS: usize = 8_192;

/// Walks a `Kind::Layer` scope `[begin..=end]` and invokes `emit` with the clipped pixel bounds of
/// every visible instance inside it. Returns `false` (without walking) if `budget` is exceeded.
pub(super) fn visit_layer_scope_bounds(
    instances: &[Instance],
    begin: usize,
    end: usize,
    size: (u32, u32),
    clip_stack: &mut Vec<[u32; 4]>,
    budget: &mut usize,
    mut emit: impl FnMut([u32; 4]),
) -> bool {
    let needed = end.saturating_sub(begin) + 1;
    if *budget < needed {
        *budget = 0;
        return false;
    }
    *budget -= needed;
    clip_stack.clear();
    let outer = clip_bounds(instances[begin].clip, size);
    clip_stack.push(outer);
    if let Some(r) = bounds(&instances[begin], size).and_then(|r| intersect_rect(r, outer)) {
        emit(r);
    }
    for inst in &instances[begin + 1..=end] {
        match inst.kind() {
            Some(Kind::Layer) => {
                let parent = *clip_stack.last().unwrap_or(&[0, 0, size.0, size.1]);
                let next = intersect_rect(parent, clip_bounds(inst.clip, size)).unwrap_or([0; 4]);
                clip_stack.push(next);
                if let Some(r) = bounds(inst, size).and_then(|r| intersect_rect(r, next)) {
                    emit(r);
                }
            }
            Some(Kind::LayerEnd) => {
                clip_stack.pop();
            }
            _ => {
                let active = *clip_stack.last().unwrap_or(&[0, 0, size.0, size.1]);
                if let Some(r) = bounds(inst, size).and_then(|r| intersect_rect(r, active)) {
                    emit(r);
                }
            }
        }
    }
    true
}
