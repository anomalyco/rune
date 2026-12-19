//! CSS `clip-path` composition combining an enclosing [`NativeViewRoundedClip`](super::super::NativeViewRoundedClip)
//! with optional non-modal overlay occlusion cutouts on web (`wasm32`).

#![forbid(unsafe_code)]
#![cfg_attr(
    not(any(target_arch = "wasm32", test, feature = "test-hooks")),
    allow(dead_code)
)]

use super::super::cutout::{
    ClipCutout, MAX_SUBTRACT_RECTS, MaskPlan, rounded_clip_scanline_bands, subtract_rects,
};
use super::plan::{css_clip_path, push_css_num, push_cutout_subpath, push_rect_subpath, round2};

/// Edge tolerance in CSS pixels matching `cutout::CLIP_EDGE_EPS`.
const EDGE_EPS: f64 = 0.01;
/// Conservative rounding margin (CSS px) guarding against `round2` (0.01 px) drift on curved
/// boundaries when checking even-odd subset containment.
const CONTAIN_EPS: f64 = 0.02;

/// Formats a `clip_frame`-local rounded clip as CSS
/// `inset(Tpx Rpx Bpx Lpx round TLpx TRpx BRpx BLpx)`, or returns `None` when all radii round
/// below the 0.05 CSS px threshold.
#[doc(hidden)]
pub fn format_inset_rounded(clip_w: f64, clip_h: f64, rc: &ClipCutout) -> Option<String> {
    let [lx, ly, lw, lh] = rc.rect;
    let radii = rc.radii.map(|v| {
        let r = round2(v.max(0.0));
        if r < 0.05 { 0.0 } else { r }
    });
    if radii == [0.0; 4] {
        return None;
    }
    let offsets = [ly, clip_w - (lx + lw), clip_h - (ly + lh), lx];
    let mut out = String::with_capacity(72);
    out.push_str("inset(");
    for (idx, val) in offsets.into_iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        push_css_num(&mut out, val);
        out.push_str("px");
    }
    out.push_str(" round");
    for r in radii {
        out.push(' ');
        push_css_num(&mut out, r);
        out.push_str("px");
    }
    out.push(')');
    Some(out)
}

/// Appends conservative axis-aligned L-bar pairs covering the full circular corner spandrel
/// `bbox(rect) \ rounded(rect, radii)` so `nonzero` shield fallbacks never leak clicks through
/// visually opaque or ancestor-clipped rounded corners.
pub(super) fn push_corner_spandrel_shields(
    out: &mut Vec<ClipCutout>,
    rect: [f64; 4],
    radii: [f64; 4],
) {
    let [x0, y0, w, h] = rect;
    let (x1, y1) = (x0 + w, y0 + h);
    let factor = 1.0 - std::f64::consts::FRAC_1_SQRT_2;
    let mut push = |r: [f64; 4]| {
        if r[2] > 0.0 && r[3] > 0.0 {
            out.push(ClipCutout { rect: r, radii: [0.0; 4] });
        }
    };
    for (idx, &rad) in radii.iter().enumerate() {
        let r = rad.min(w).min(h);
        if r <= 0.0 {
            continue;
        }
        // Any (dx, dy) in [0, r]^2 with (r - dx)^2 + (r - dy)^2 >= r^2 satisfies
        // min(dx, dy) <= r * (1 - 1/sqrt(2)); ceil to 0.01 px to stay conservative.
        let k = (((r * factor) * 100.0).ceil() / 100.0).min(r);
        match idx {
            0 => {
                push([x0, y0, r, k]);
                push([x0, y0, k, r]);
            }
            1 => {
                push([x1 - r, y0, r, k]);
                push([x1 - k, y0, k, r]);
            }
            2 => {
                push([x1 - r, y1 - k, r, k]);
                push([x1 - k, y1 - r, k, r]);
            }
            _ => {
                push([x0, y1 - k, r, k]);
                push([x0, y1 - r, k, r]);
            }
        }
    }
}

/// Clamps an `Under` pointer-shield region `[x0, y0, x1, y1]` (layer CSS pixels) to an optional
/// `unshifted_clip`-local `rounded_clip` shifted by `shift = [sx, sy]`.
///
/// Returns the clamped bounds plus the shifted layer-space rounded clip, or `None` when empty.
pub(super) fn clamp_shield_bounds_to_rounded(
    [x0, y0, x1, y1]: [f64; 4],
    [sx, sy]: [f64; 2],
    rounded_clip: Option<&ClipCutout>,
) -> Option<([f64; 4], Option<ClipCutout>)> {
    let Some(rc) = rounded_clip else {
        return (x1 > x0 && y1 > y0).then_some(([x0, y0, x1, y1], None));
    };
    let rx0 = sx + rc.rect[0];
    let ry0 = sy + rc.rect[1];
    let nx0 = x0.max(rx0);
    let ny0 = y0.max(ry0);
    let nx1 = x1.min(rx0 + rc.rect[2]);
    let ny1 = y1.min(ry0 + rc.rect[3]);
    if nx1 <= nx0 || ny1 <= ny0 {
        return None;
    }
    let layer_rc = ClipCutout { rect: [rx0, ry0, rc.rect[2], rc.rect[3]], radii: rc.radii };
    Some(([nx0, ny0, nx1, ny1], Some(layer_rc)))
}

/// Merges an optional layer-space `rounded_clip` into an `Under` shield hole's per-corner `radii`.
///
/// Flush corners whose radius fits within `rect`'s half-short-side combine via `max` (keeping the
/// exact `evenodd` path). Any partially trimmed or oversized corner whose arc still intersects
/// `rect` returns `Some(*rc)` so the caller routes through the conservative `nonzero` shield path.
pub(super) fn merge_shield_rounded_radii(
    rect: [f64; 4],
    mut radii: [f64; 4],
    rounded_clip: Option<&ClipCutout>,
) -> ([f64; 4], Option<ClipCutout>) {
    let Some(rc) = rounded_clip else {
        return (radii, None);
    };
    let [x0, y0, rw, rh] = rect;
    let (x1, y1) = (x0 + rw, y0 + rh);
    let [rx0, ry0, rbw, rbh] = rc.rect;
    let (rx1, ry1) = (rx0 + rbw, ry0 + rbh);
    let trim_l = x0 > rx0 + EDGE_EPS;
    let trim_t = y0 > ry0 + EDGE_EPS;
    let trim_r = x1 < rx1 - EDGE_EPS;
    let trim_b = y1 < ry1 - EDGE_EPS;
    let cap = (rw.min(rh) * 0.5).max(0.0);
    let corners = [
        (0, trim_t || trim_l, rx0, ry0, rx0 + rc.radii[0], ry0 + rc.radii[0]),
        (1, trim_t || trim_r, rx1 - rc.radii[1], ry0, rx1, ry0 + rc.radii[1]),
        (2, trim_b || trim_r, rx1 - rc.radii[2], ry1 - rc.radii[2], rx1, ry1),
        (3, trim_b || trim_l, rx0, ry1 - rc.radii[3], rx0 + rc.radii[3], ry1),
    ];
    let mut partial = false;
    for (idx, trimmed, cx0, cy0, cx1, cy1) in corners {
        let r = round2(rc.radii[idx].max(0.0));
        if r < 0.05 {
            continue;
        }
        if trimmed {
            if x0 < cx1 && x1 > cx0 && y0 < cy1 && y1 > cy0 {
                partial = true;
            }
        } else if r <= cap + EDGE_EPS {
            radii[idx] = radii[idx].max(r.min(cap));
        } else {
            partial = true;
        }
    }
    (radii, partial.then_some(*rc))
}

/// True when `inner` lies completely inside `outer` (including rounded corner arcs, with a small
/// conservative margin for `round2` serialization when `outer`'s corner radius exceeds `inner`'s).
fn rounded_rect_contains(outer: &ClipCutout, inner: &ClipCutout) -> bool {
    let [ox0, oy0, ow, oh] = outer.rect;
    let [ix0, iy0, iw, ih] = inner.rect;
    let (ox1, oy1) = (ox0 + ow, oy0 + oh);
    let (ix1, iy1) = (ix0 + iw, iy0 + ih);
    if ix0 < ox0 || iy0 < oy0 || ix1 > ox1 || iy1 > oy1 {
        return false;
    }
    let corners = [
        (outer.radii[0], inner.radii[0], ix0 - ox0, iy0 - oy0),
        (outer.radii[1], inner.radii[1], ox1 - ix1, iy0 - oy0),
        (outer.radii[2], inner.radii[2], ox1 - ix1, oy1 - iy1),
        (outer.radii[3], inner.radii[3], ix0 - ox0, oy1 - iy1),
    ];
    corners.into_iter().all(|(or, ir, dx, dy)| {
        if or <= 0.0 || ir >= or || dx >= or || dy >= or {
            return true;
        }
        let d = or - ir;
        let px = (d - dx).max(0.0);
        let py = (d - dy).max(0.0);
        let safe = (d - CONTAIN_EPS).max(0.0);
        px * px + py * py <= safe * safe
    })
}

fn rc_i32_bounds(rc: &ClipCutout) -> [i32; 4] {
    let [lx, ly, lw, lh] = rc.rect;
    let rx0 = lx.clamp(-1_000_000.0, 1_000_000.0).round() as i32;
    let ry0 = ly.clamp(-1_000_000.0, 1_000_000.0).round() as i32;
    let rx1 = (lx + lw).clamp(-1_000_000.0, 1_000_000.0).round() as i32;
    let ry1 = (ly + lh).clamp(-1_000_000.0, 1_000_000.0).round() as i32;
    [rx0, ry0, rx1.saturating_sub(rx0), ry1.saturating_sub(ry0)]
}

/// Computes merged horizontal scanline bands `[x0, y0, x1, y1]` covering rounded occluder `rect`
/// clipped to `[0, 0, cw, ch]`. When coarse vertical stepping (`step > 1`) is active, picks the
/// widest row in each step so occluded pixels are never left exposed.
fn occluder_scanline_bands(cw: i32, ch: i32, rect: [i32; 4], radii: [f64; 4]) -> Vec<[i32; 4]> {
    if cw <= 0 || ch <= 0 || rect[2] <= 0 || rect[3] <= 0 {
        return Vec::new();
    }
    let [rx, ry, rw, rh] = rect;
    let (rx1, ry1) = (rx.saturating_add(rw), ry.saturating_add(rh));
    let (y_start, y_end) = (ry.max(0), ry1.min(ch));
    let (bx0, bx1) = (rx.max(0), rx1.min(cw));
    if y_end <= y_start || bx1 <= bx0 {
        return Vec::new();
    }
    if radii.iter().all(|&r| r <= 0.5) {
        return vec![[bx0, y_start, bx1, y_end]];
    }
    let top_rows = (radii[0].max(radii[1]).ceil() as i32).clamp(0, rh);
    let bot_rows = (radii[2].max(radii[3]).ceil() as i32).clamp(0, rh);
    let top_end = ry.saturating_add(top_rows).clamp(y_start, y_end);
    let bot_start = ry1.saturating_sub(bot_rows).clamp(top_end, y_end);
    let corner_rows = (top_end - y_start).saturating_add(y_end - bot_start);
    let step = if corner_rows > 256 { (corner_rows as u32).div_ceil(256) as i32 } else { 1 };
    let mut out: Vec<[i32; 4]> = Vec::with_capacity(((corner_rows / step) as usize) + 3);
    let push_band = |out: &mut Vec<[i32; 4]>, x0: i32, y0: i32, x1: i32, y1: i32| {
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        if let Some(last) = out.last_mut()
            && last[0] == x0
            && last[2] == x1
            && last[3] == y0
        {
            last[3] = y1;
            return;
        }
        out.push([x0, y0, x1, y1]);
    };
    let corner_inset = |r: f64, dist_from_edge: i32| -> i32 {
        if r <= 0.5 || dist_from_edge < 0 {
            return 0;
        }
        let dy = r - (f64::from(dist_from_edge) + 0.5);
        if dy <= 0.0 {
            return 0;
        }
        (r - (r * r - dy * dy).max(0.0).sqrt()).floor() as i32
    };
    let emit_range = |out: &mut Vec<[i32; 4]>, start: i32, end: i32| {
        let mut y = start;
        while y < end {
            let y_next = y.saturating_add(step).min(end);
            let dt = (y_next - 1).saturating_sub(ry);
            let db = ry1.saturating_sub(1).saturating_sub(y);
            let left_in = corner_inset(radii[0], dt).max(corner_inset(radii[3], db));
            let right_in = corner_inset(radii[1], dt).max(corner_inset(radii[2], db));
            push_band(
                out,
                rx.saturating_add(left_in).max(bx0),
                y,
                rx1.saturating_sub(right_in).min(bx1),
                y_next,
            );
            y = y_next;
        }
    };
    emit_range(&mut out, y_start, top_end);
    push_band(&mut out, bx0, top_end, bx1, bot_start);
    emit_range(&mut out, bot_start, y_end);
    out
}

/// Subtracts rounded (and sharp) `cutouts` from `rc` via horizontal scanline bands clipped to
/// `[0, 0, clip_w, clip_h]`, preserving occluder corner radii without even-odd parity inversion.
/// Returns `None` if the merged rectangle count exceeds [`MAX_SUBTRACT_RECTS`].
fn subtract_rounded_from_rounded(
    clip_w: f64,
    clip_h: f64,
    rc: &ClipCutout,
    cutouts: &[ClipCutout],
) -> Option<Vec<[f64; 4]>> {
    let cw = clip_w.ceil().clamp(0.0, 1_000_000.0) as i32;
    let ch = clip_h.ceil().clamp(0.0, 1_000_000.0) as i32;
    let rc_bands = rounded_clip_scanline_bands(cw, ch, rc_i32_bounds(rc), rc.radii);
    if rc_bands.is_empty() {
        return Some(Vec::new());
    }
    let mut occ_lists: Vec<Vec<[i32; 4]>> = Vec::with_capacity(cutouts.len());
    let mut ys: Vec<i32> = Vec::with_capacity(rc_bands.len() * 2);
    for &[_, y0, _, y1] in &rc_bands {
        ys.push(y0);
        ys.push(y1);
    }
    for c in cutouts {
        if !c.rect.iter().all(|v| v.is_finite()) || c.rect[2] <= 0.0 || c.rect[3] <= 0.0 {
            continue;
        }
        let cx0 = c.rect[0].floor().clamp(-1_000_000.0, 1_000_000.0) as i32;
        let cy0 = c.rect[1].floor().clamp(-1_000_000.0, 1_000_000.0) as i32;
        let cx1 = (c.rect[0] + c.rect[2]).ceil().clamp(-1_000_000.0, 1_000_000.0) as i32;
        let cy1 = (c.rect[1] + c.rect[3]).ceil().clamp(-1_000_000.0, 1_000_000.0) as i32;
        let bands = occluder_scanline_bands(
            cw,
            ch,
            [cx0, cy0, cx1.saturating_sub(cx0), cy1.saturating_sub(cy0)],
            c.radii,
        );
        if bands.is_empty() {
            continue;
        }
        for &[_, y0, _, y1] in &bands {
            ys.push(y0);
            ys.push(y1);
        }
        occ_lists.push(bands);
    }
    ys.sort_unstable();
    ys.dedup();
    if ys.len() > MAX_SUBTRACT_RECTS * 2 {
        return None;
    }

    let mut rc_idx = 0usize;
    let mut occ_idx = vec![0usize; occ_lists.len()];
    let mut spans: Vec<(i32, i32)> = Vec::new();
    let mut next_spans: Vec<(i32, i32)> = Vec::new();
    let mut raw_out: Vec<[i32; 4]> = Vec::new();
    let mut prev_start = 0usize;
    let mut prev_end_y: Option<i32> = None;

    for pair in ys.windows(2) {
        let (y0, y1) = (pair[0], pair[1]);
        while rc_idx < rc_bands.len() && rc_bands[rc_idx][3] <= y0 {
            rc_idx += 1;
        }
        if rc_idx >= rc_bands.len() || rc_bands[rc_idx][1] > y0 {
            continue;
        }
        let rb = rc_bands[rc_idx];
        spans.clear();
        spans.push((rb[0], rb[2]));
        for (list, cur) in occ_lists.iter().zip(&mut occ_idx) {
            while *cur < list.len() && list[*cur][3] <= y0 {
                *cur += 1;
            }
            if *cur >= list.len() || list[*cur][1] > y0 {
                continue;
            }
            let [ox0, _, ox1, _] = list[*cur];
            next_spans.clear();
            for &(sx0, sx1) in &spans {
                if ox1 <= sx0 || ox0 >= sx1 {
                    next_spans.push((sx0, sx1));
                } else {
                    if ox0 > sx0 {
                        next_spans.push((sx0, ox0));
                    }
                    if ox1 < sx1 {
                        next_spans.push((ox1, sx1));
                    }
                }
            }
            std::mem::swap(&mut spans, &mut next_spans);
            if spans.is_empty() {
                break;
            }
        }
        if spans.is_empty() {
            continue;
        }
        let can_merge = prev_end_y == Some(y0) && {
            let prev = &raw_out[prev_start..];
            prev.len() == spans.len()
                && prev.iter().zip(&spans).all(|(r, &(sx0, sx1))| r[0] == sx0 && r[2] == sx1)
        };
        if can_merge {
            for r in &mut raw_out[prev_start..] {
                r[3] = y1;
            }
        } else {
            if raw_out.len() + spans.len() > MAX_SUBTRACT_RECTS {
                return None;
            }
            prev_start = raw_out.len();
            for &(sx0, sx1) in &spans {
                raw_out.push([sx0, y0, sx1, y1]);
            }
        }
        prev_end_y = Some(y1);
    }

    let out = raw_out
        .into_iter()
        .filter_map(|[x0, y0, x1, y1]| {
            let fx0 = f64::from(x0);
            let fy0 = f64::from(y0);
            let fx1 = f64::from(x1).min(clip_w);
            let fy1 = f64::from(y1).min(clip_h);
            (fx1 > fx0 && fy1 > fy0).then_some([fx0, fy0, fx1 - fx0, fy1 - fy0])
        })
        .collect();
    Some(out)
}

/// Intersects disjoint visible rectangles against `rc`'s merged scanline bands, keeping the output
/// capped at [`MAX_SUBTRACT_RECTS`].
fn intersect_rects_with_rounded_clip(
    clip_w: f64,
    clip_h: f64,
    visible: &[[f64; 4]],
    rc: &ClipCutout,
) -> Vec<[f64; 4]> {
    let cw = clip_w.ceil().clamp(0.0, 1_000_000.0) as i32;
    let ch = clip_h.ceil().clamp(0.0, 1_000_000.0) as i32;
    let bands = rounded_clip_scanline_bands(cw, ch, rc_i32_bounds(rc), rc.radii);
    if bands.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for &v in visible {
        let vx0 = v[0];
        let vy0 = v[1];
        let vx1 = v[0] + v[2];
        let vy1 = v[1] + v[3];
        for &[bx0, by0, bx1, by1] in &bands {
            let x0 = vx0.max(f64::from(bx0));
            let y0 = vy0.max(f64::from(by0));
            let x1 = vx1.min(f64::from(bx1)).min(clip_w);
            let y1 = vy1.min(f64::from(by1)).min(clip_h);
            if x1 > x0 && y1 > y0 {
                if out.len() >= MAX_SUBTRACT_RECTS {
                    return out;
                }
                out.push([x0, y0, x1 - x0, y1 - y0]);
            }
        }
    }
    out
}

/// Builds the CSS `clip-path` value for a clip box of size `(clip_w, clip_h)` combining an
/// optional `rounded_clip` ancestor mask with overlay `cutouts` under `plan`.
#[doc(hidden)]
pub fn css_clip_path_with_rounded(
    clip_w: f64,
    clip_h: f64,
    cutouts: &[ClipCutout],
    plan: &MaskPlan,
    rounded_clip: Option<&ClipCutout>,
) -> Option<String> {
    let Some(rc) = rounded_clip else {
        return css_clip_path(clip_w, clip_h, cutouts, plan);
    };
    let Some(inset) = format_inset_rounded(clip_w, clip_h, rc) else {
        return css_clip_path(clip_w, clip_h, cutouts, plan);
    };
    let has_rounded_cutout = cutouts.iter().any(|c| c.radii.iter().any(|&r| r > 0.5));
    match plan {
        MaskPlan::None => Some(inset),
        // `plan_mask` collapses overlapping cutouts using their bounding boxes; when any cutout
        // is rounded and no single cutout covers `rc`, fall through to rounded scanline subtraction
        // so visible corner crescents are not hidden prematurely.
        MaskPlan::FullyOccluded
            if !has_rounded_cutout || cutouts.iter().any(|c| rounded_rect_contains(c, rc)) =>
        {
            Some("inset(50%)".into())
        }
        MaskPlan::EvenOddCutouts if cutouts.iter().any(|c| rounded_rect_contains(c, rc)) => {
            Some("inset(50%)".into())
        }
        MaskPlan::EvenOddCutouts if cutouts.iter().all(|c| rounded_rect_contains(rc, c)) => {
            let mut path = String::with_capacity(96 + cutouts.len() * 64);
            push_cutout_subpath(&mut path, rc);
            for cutout in cutouts {
                push_cutout_subpath(&mut path, cutout);
            }
            Some(format!("path(evenodd, '{path}')"))
        }
        MaskPlan::FullyOccluded | MaskPlan::EvenOddCutouts | MaskPlan::DisjointVisibleRects(_) => {
            let clipped = if has_rounded_cutout {
                subtract_rounded_from_rounded(clip_w, clip_h, rc, cutouts)
            } else {
                None
            }
            .unwrap_or_else(|| {
                let owned;
                let visible = match plan {
                    MaskPlan::FullyOccluded => return Vec::new(),
                    MaskPlan::DisjointVisibleRects(v) => v.as_slice(),
                    _ => {
                        owned = subtract_rects([0.0, 0.0, clip_w, clip_h], cutouts);
                        owned.as_slice()
                    }
                };
                intersect_rects_with_rounded_clip(clip_w, clip_h, visible, rc)
            });
            if clipped.is_empty() {
                return Some("inset(50%)".into());
            }
            let mut path = String::with_capacity(clipped.len() * 48);
            for rect in clipped {
                push_rect_subpath(&mut path, rect);
            }
            Some(format!("path(nonzero, '{path}')"))
        }
    }
}
