//! Sub-pixel boundary sliver and small-fill AA detection plus translation-invariant mask-anchor
//! calculation for `shape::mask`.

use super::{MAX_MASK_PIXELS, MAX_MASK_SIDE};

/// Returns `true` when any triangulated boundary triangle is a sub-pixel sliver in device pixels
/// whose hard shared interior edge(s) would clip away the 1 px AA ramp on its marked boundary edge.
pub(in super::super) fn has_aa_sliver_triangle(
    verts: &[[f32; 2]],
    tris: &[([usize; 3], u32)],
    k: [f32; 2],
) -> bool {
    const MIN_EDGE_LEN_SQ: f64 = 4.0; // >= 2.0 device px
    const MAX_ALT_SQ: f64 = 0.25; // < 0.5 device px
    const MAX_RATIO_SQ: f64 = 0.0025; // h / L < 0.05
    let (kx, ky) = (f64::from(k[0]), f64::from(k[1]));
    if !(kx.is_finite() && ky.is_finite() && kx != 0.0 && ky != 0.0) {
        return false;
    }
    let sc = |p: [f32; 2]| [f64::from(p[0]) * kx, f64::from(p[1]) * ky];
    for &([ia, ib, ic], aa) in tris {
        if aa == 0 || aa == 0b111 {
            continue;
        }
        let (Some(&pa), Some(&pb), Some(&pc)) = (verts.get(ia), verts.get(ib), verts.get(ic)) else {
            continue;
        };
        let (a, b, c) = (sc(pa), sc(pb), sc(pc));
        let area2 = ((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])).abs();
        let area2_sq = area2 * area2;
        if !area2_sq.is_finite() {
            continue;
        }
        for (bit, u, v) in [(1u32, a, b), (2u32, b, c), (4u32, c, a)] {
            if aa & bit == 0 {
                continue;
            }
            let (dx, dy) = (v[0] - u[0], v[1] - u[1]);
            let len_sq = dx * dx + dy * dy;
            if len_sq >= MIN_EDGE_LEN_SQ
                && area2_sq < MAX_ALT_SQ * len_sq
                && area2_sq < MAX_RATIO_SQ * len_sq * len_sq
            {
                return true;
            }
        }
    }
    false
}

/// Returns `true` for small multi-triangle solid fills (bounding box `<= 16 × 16` device px,
/// `>= 3` triangles, e.g. small dots and curved points) whose boundary triangles are narrower
/// than `0.75` device px even when every boundary edge is shorter than `2` device px.
///
/// Single triangles and 2-triangle quads/diamonds/arrowheads stay on `KIND_TRIANGLE`.
pub(super) fn has_small_fill_subpixel_tri(
    verts: &[[f32; 2]],
    tris: &[([usize; 3], u32)],
    k: [f32; 2],
) -> bool {
    const MAX_SMALL_SPAN: f64 = 28.0;
    const MAX_ALT_SQ: f64 = 1.0; // < 1.0 device px (full 1 px AA ramp)
    if tris.len() < 3 || verts.is_empty() {
        return false;
    }
    let (kx, ky) = (f64::from(k[0]), f64::from(k[1]));
    if !(kx.is_finite() && ky.is_finite() && kx != 0.0 && ky != 0.0) {
        return false;
    }
    let (mut x0, mut y0, mut x1, mut y1) =
        (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for &p in verts {
        let (x, y) = (f64::from(p[0]) * kx, f64::from(p[1]) * ky);
        if !(x.is_finite() && y.is_finite()) {
            return false;
        }
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
        if x1 - x0 > MAX_SMALL_SPAN || y1 - y0 > MAX_SMALL_SPAN {
            return false;
        }
    }
    if !(x1 > x0 && y1 > y0) {
        return false;
    }
    let sc = |p: [f32; 2]| [f64::from(p[0]) * kx, f64::from(p[1]) * ky];
    for &([ia, ib, ic], aa) in tris {
        if aa == 0 || aa == 0b111 {
            continue;
        }
        let (Some(&pa), Some(&pb), Some(&pc)) = (verts.get(ia), verts.get(ib), verts.get(ic)) else {
            continue;
        };
        let (a, b, c) = (sc(pa), sc(pb), sc(pc));
        let area2 = ((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])).abs();
        let area2_sq = area2 * area2;
        if !area2_sq.is_finite() {
            continue;
        }
        for (bit, u, v) in [(1u32, a, b), (2u32, b, c), (4u32, c, a)] {
            if aa & bit == 0 {
                continue;
            }
            let (dx, dy) = (v[0] - u[0], v[1] - u[1]);
            let len_sq = dx * dx + dy * dy;
            if len_sq > 1e-6 && area2_sq < MAX_ALT_SQ * len_sq {
                return true;
            }
        }
    }
    false
}

/// Computes a translation-invariant `(ox, oy, mw, mh)` mask anchor for a non-inverse antialiased
/// shape that fits inside (or within 64 px of) the viewport clip `[ix0, iy0, ix1, iy1]`.
///
/// Anchoring at `(px0 - 1, py0 - 1)` with a guaranteed >= 1 px transparent border lets a shape
/// shifting by sub-pixel amounts reuse the exact same cached coverage mask and atlas slot via
/// bilinear sampling instead of re-rasterizing and re-uploading every frame.
pub(super) fn anchored_mask_box(
    [px0, py0, px1, py1]: [f64; 4],
    [ix0, iy0, ix1, iy1]: [i32; 4],
) -> Option<(f64, f64, u32, u32)> {
    const MARGIN: f64 = 64.0;
    if px0 < f64::from(ix0) - MARGIN
        || py0 < f64::from(iy0) - MARGIN
        || px1 > f64::from(ix1) + MARGIN
        || py1 > f64::from(iy1) + MARGIN
    {
        return None;
    }
    let (raw_w, raw_h) = (px1 - px0, py1 - py0);
    if !(raw_w.is_finite() && raw_h.is_finite() && raw_w >= 0.0 && raw_h >= 0.0) {
        return None;
    }
    // Round span to 1/16 px before ceiling so f32 translation jitter does not flip mask size,
    // and add 3 px (>= 1 px empty border on each side even after rounding).
    let sw = ((raw_w * 16.0).round() * (1.0 / 16.0)).ceil();
    let sh = ((raw_h * 16.0).round() * (1.0 / 16.0)).ceil();
    if sw > f64::from(MAX_MASK_SIDE) || sh > f64::from(MAX_MASK_SIDE) {
        return None;
    }
    let (aw, ah) = (sw as u64 + 3, sh as u64 + 3);
    if aw > u64::from(MAX_MASK_SIDE) || ah > u64::from(MAX_MASK_SIDE) || aw * ah > MAX_MASK_PIXELS {
        return None;
    }
    Some((px0 - 1.0, py0 - 1.0, aw as u32, ah as u32))
}