//! Chooses direct ribbon expansion, localized hybrid patching, or full contour triangulation for
//! each dash group.

use std::f64::consts::SQRT_2;

use super::contours::triangulate_snapped_contours;
use super::dash::{DashOutcome, DashStraightOutcome, dash_polyline_into, dash_straight_segment};
use super::hybrid::try_expand_hybrid_ribbon;
use super::joins::{cluster_aabbs_into, f32_ulp_at};
use super::ribbon::{DirectOutcome, RibbonScratch, try_expand_direct_ribbon, with_stroke_scratch};
use super::{
    DASH_EPS, GEOM_EPS, LineCap, LineJoin, MAX_MITER_LIMIT, MAX_STROKE_COORD, MAX_STROKE_SPAN,
    MAX_STROKE_WIDTH, StrokeStyle, expand_piece_contours,
};

/// Which expansion path handled a stroke (used by tests to verify direct/hybrid fast paths).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExpandMode {
    /// Every emitted piece stayed on the pure `O(N)` direct ribbon path with zero planar calls.
    Direct,
    /// Clean segment runs emitted directly in `O(N)` while only tiny local patches ran planar.
    Hybrid { direct_segs: usize, patch_segs: usize },
    /// At least one piece fell back to full-polyline contour + planar arrangement.
    Planar,
}

/// Expands a polyline stroke into positive-winding [`crate::FillRule::NonZero`] outline contours
/// in the caller's coordinate space (including dashes, caps, and joins), without triangulating.
pub(super) fn expand_stroke_contours_impl(
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    style: &StrokeStyle,
    corner_tangents: &[([f32; 2], [f32; 2], [f32; 2])],
) -> Vec<Vec<[f32; 2]>> {
    if points.len() < 2 || !width.is_finite() || width <= 0.0 || width > MAX_STROKE_WIDTH {
        return Vec::new();
    }
    let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
    for &[x, y] in points {
        if !x.is_finite() || !y.is_finite() || x.abs() > MAX_STROKE_COORD || y.abs() > MAX_STROKE_COORD {
            return Vec::new();
        }
        let (fx, fy) = (f64::from(x), f64::from(y));
        min_x = min_x.min(fx);
        max_x = max_x.max(fx);
        min_y = min_y.min(fy);
        max_y = max_y.max(fy);
    }
    let span = (max_x - min_x).max(max_y - min_y);
    if !span.is_finite() || span > f64::from(MAX_STROKE_SPAN) {
        return Vec::new();
    }
    let anchor = [min_x + (max_x - min_x) * 0.5, min_y + (max_y - min_y) * 0.5];
    let hw = f64::from(width) * 0.5;
    let miter_limit = f64::from(style.miter_limit.clamp(1.0, MAX_MITER_LIMIT));
    super::joins::with_corner_tangents(corner_tangents, anchor, || with_stroke_scratch(|scratch| {
        scratch.local.clear();
        scratch.local.reserve(points.len());
        for &[x, y] in points {
            scratch.local.push([f64::from(x) - anchor[0], f64::from(y) - anchor[1]]);
        }
        let mut clipped_any = false;
        let dashed = if style.dash_array.is_empty() {
            DashOutcome::Solid
        } else {
            dash_polyline_into(
                &scratch.local, closed, &style.dash_array, style.dash_offset, style.cap,
                None, &mut clipped_any, &mut scratch.dash,
            )
        };
        let raw = &mut scratch.ribbon.hybrid.raw;
        raw.clear();
        match dashed {
            DashOutcome::Empty => return Vec::new(),
            DashOutcome::Solid => {
                expand_piece_contours(
                    &scratch.local, closed, [1.0, 0.0], hw, style.cap, style.join, miter_limit, raw,
                );
            }
            DashOutcome::Pieces => {
                for p in &scratch.dash.pieces {
                    let pts = &scratch.dash.pts[p.start as usize..(p.start + p.len) as usize];
                    expand_piece_contours(
                        pts, p.closed, p.dot_dir, hw, style.cap, style.join, miter_limit, raw,
                    );
                }
            }
        }
        raw.as_slice()
            .iter()
            .filter(|r| r.len() >= 3)
            .map(|r| r.iter().map(|&[x, y]| [(x + anchor[0]) as f32, (y + anchor[1]) as f32]).collect())
            .collect()
    }))
}

/// Attempts to expand an undashed polyline stroke using only the `O(N)` direct ribbon and
/// localized hybrid ribbon paths. Returns `false` without invoking full-polyline planar
/// `triangulate_compound` when the stroke would fall back to planar arrangement (leaving callers
/// free to rasterize contours straight into a coverage mask instead).
pub(super) fn try_expand_stroke_no_planar_into_impl(
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    style: &StrokeStyle,
    out_verts: &mut Vec<[f32; 2]>,
    out_tris: &mut Vec<([usize; 3], u32)>,
) -> bool {
    out_verts.clear();
    out_tris.clear();
    if !style.dash_array.is_empty()
        || points.len() < 2
        || !width.is_finite()
        || width <= 0.0
        || width > MAX_STROKE_WIDTH
    {
        return false;
    }
    let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
    for &[x, y] in points {
        if !x.is_finite() || !y.is_finite() || x.abs() > MAX_STROKE_COORD || y.abs() > MAX_STROKE_COORD {
            return true;
        }
        let (fx, fy) = (f64::from(x), f64::from(y));
        min_x = min_x.min(fx);
        max_x = max_x.max(fx);
        min_y = min_y.min(fy);
        max_y = max_y.max(fy);
    }
    let span = (max_x - min_x).max(max_y - min_y);
    if !span.is_finite() || span > f64::from(MAX_STROKE_SPAN) {
        return true;
    }
    let anchor = [min_x + (max_x - min_x) * 0.5, min_y + (max_y - min_y) * 0.5];
    let hw = f64::from(width) * 0.5;
    let miter_limit = f64::from(style.miter_limit.clamp(1.0, MAX_MITER_LIMIT));
    with_stroke_scratch(|scratch| {
        scratch.local.clear();
        scratch.local.reserve(points.len());
        for &[x, y] in points {
            scratch.local.push([f64::from(x) - anchor[0], f64::from(y) - anchor[1]]);
        }
        match try_expand_direct_ribbon(
            &scratch.local, closed, anchor, hw, style.cap, style.join, miter_limit, &mut scratch.ribbon,
        ) {
            DirectOutcome::Done => {
                append_direct_world_mesh(&scratch.ribbon.verts, &scratch.ribbon.tris, out_verts, out_tris);
                true
            }
            DirectOutcome::NeedHybrid { failed_seg } => {
                if try_expand_hybrid_ribbon(
                    closed, anchor, hw, style.cap, style.join, miter_limit, failed_seg, &mut scratch.ribbon,
                )
                .is_some()
                {
                    append_direct_world_mesh(&scratch.ribbon.verts, &scratch.ribbon.tris, out_verts, out_tris);
                    true
                } else {
                    false
                }
            }
            DirectOutcome::Fallback => false,
        }
    })
}

/// Core stroke expansion implementation. Returns `(mode, clip_culled)`.
#[allow(clippy::too_many_arguments)]
pub(super) fn expand_stroke_into_impl(
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    style: &StrokeStyle,
    out_verts: &mut Vec<[f32; 2]>,
    out_tris: &mut Vec<([usize; 3], u32)>,
    local_clip: Option<[f32; 4]>,
) -> (ExpandMode, bool) {
    out_verts.clear();
    out_tris.clear();
    if points.len() < 2 || !width.is_finite() || width <= 0.0 || width > MAX_STROKE_WIDTH {
        return (ExpandMode::Planar, false);
    }
    let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
    for &[x, y] in points {
        if !x.is_finite() || !y.is_finite() || x.abs() > MAX_STROKE_COORD || y.abs() > MAX_STROKE_COORD {
            return (ExpandMode::Planar, false);
        }
        let (fx, fy) = (f64::from(x), f64::from(y));
        min_x = min_x.min(fx);
        max_x = max_x.max(fx);
        min_y = min_y.min(fy);
        max_y = max_y.max(fy);
    }
    let span = (max_x - min_x).max(max_y - min_y);
    if !span.is_finite() || span > f64::from(MAX_STROKE_SPAN) {
        return (ExpandMode::Planar, false);
    }
    // Re-center in `f64` around the unclipped bounding-box midpoint so downstream `f32` rounding
    // stays identical whether or not off-screen dashes are culled.
    let anchor = [min_x + (max_x - min_x) * 0.5, min_y + (max_y - min_y) * 0.5];
    let hw = f64::from(width) * 0.5;
    let miter_limit = f64::from(style.miter_limit.clamp(1.0, MAX_MITER_LIMIT));
    let pad_scale = clip_pad_scale(style.cap, style.join, miter_limit);
    let max_abs_world =
        min_x.abs().max(max_x.abs()).max(min_y.abs()).max(max_y.abs()) + hw * pad_scale;
    let coord_ulp = f32_ulp_at(max_abs_world);

    with_stroke_scratch(|scratch| {
        scratch.local.clear();
        scratch.local.reserve(points.len());
        for &[x, y] in points {
            scratch.local.push([f64::from(x) - anchor[0], f64::from(y) - anchor[1]]);
        }

        let mut clipped_any = false;
        let dashed = if style.dash_array.is_empty() {
            DashOutcome::Solid
        } else {
            let padded_clip =
                recenter_padded_clip(local_clip, [min_x, min_y, max_x, max_y], anchor, hw * pad_scale + 4.0);
            dash_polyline_into(
                &scratch.local, closed, &style.dash_array, style.dash_offset, style.cap,
                padded_clip, &mut clipped_any, &mut scratch.dash,
            )
        };

        let mode = match dashed {
            DashOutcome::Empty => ExpandMode::Planar,
            DashOutcome::Solid => expand_single_piece_into(
                &scratch.local, closed, [1.0, 0.0], anchor, hw, style.cap, style.join, miter_limit,
                &mut scratch.ribbon, out_verts, out_tris,
            )
            .unwrap_or(ExpandMode::Planar),
            DashOutcome::Pieces => {
                if scratch.dash.pieces.len() == 1 {
                    let p = scratch.dash.pieces[0];
                    let pts = &scratch.dash.pts[p.start as usize..(p.start + p.len) as usize];
                    let mode = expand_single_piece_into(
                        pts, p.closed, p.dot_dir, anchor, hw, style.cap, style.join, miter_limit,
                        &mut scratch.ribbon, out_verts, out_tris,
                    )
                    .unwrap_or(ExpandMode::Planar);
                    return (mode, clipped_any);
                }

                // Conservative bound for every piece's expanded silhouette so disjoint dashes stay
                // on the O(N)-expected direct ribbon path while touching or post-snap-overlapping
                // dashes cluster together.
                let pad = hw * pad_scale + 1e-3;
                scratch.dash.boxes.clear();
                scratch.dash.boxes.reserve(scratch.dash.pieces.len());
                for p in &scratch.dash.pieces {
                    let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
                    for &[px, py] in &scratch.dash.pts[p.start as usize..(p.start + p.len) as usize] {
                        b[0] = b[0].min(px - pad);
                        b[1] = b[1].min(py - pad);
                        b[2] = b[2].max(px + pad);
                        b[3] = b[3].max(py + pad);
                    }
                    scratch.dash.boxes.push(b);
                }
                cluster_aabbs_into(&mut scratch.dash, 2.0 * coord_ulp);
                let mut all_direct = !scratch.dash.group_ranges.is_empty();
                let mut any_planar = false;
                let mut hybrid_direct = 0usize;
                let mut hybrid_patch = 0usize;
                for gi in 0..scratch.dash.group_ranges.len() {
                    let (g_start, g_len) = scratch.dash.group_ranges[gi];
                    if g_len == 1 {
                        let idx = scratch.dash.group_members[g_start as usize];
                        let p = scratch.dash.pieces[idx];
                        let pts = &scratch.dash.pts[p.start as usize..(p.start + p.len) as usize];
                        match try_expand_direct_ribbon(
                            pts, p.closed, anchor, hw, style.cap, style.join, miter_limit, &mut scratch.ribbon,
                        ) {
                            DirectOutcome::Done => {
                                append_direct_world_mesh(
                                    &scratch.ribbon.verts, &scratch.ribbon.tris, out_verts, out_tris,
                                );
                                continue;
                            }
                            DirectOutcome::NeedHybrid { failed_seg } => {
                                if let Some(res) = try_expand_hybrid_ribbon(
                                    p.closed, anchor, hw, style.cap, style.join, miter_limit, failed_seg, &mut scratch.ribbon,
                                ) {
                                    all_direct = false;
                                    hybrid_direct += res.direct_segs;
                                    hybrid_patch += res.patch_segs;
                                    append_direct_world_mesh(
                                        &scratch.ribbon.verts, &scratch.ribbon.tris, out_verts, out_tris,
                                    );
                                    continue;
                                }
                            }
                            DirectOutcome::Fallback => {}
                        }
                    }
                    all_direct = false;
                    any_planar = true;
                    let raw = &mut scratch.ribbon.hybrid.raw;
                    raw.clear();
                    for m_off in g_start as usize..(g_start + g_len) as usize {
                        let idx = scratch.dash.group_members[m_off];
                        let p = scratch.dash.pieces[idx];
                        let pts = &scratch.dash.pts[p.start as usize..(p.start + p.len) as usize];
                        expand_piece_contours(
                            pts, p.closed, p.dot_dir, hw, style.cap, style.join, miter_limit, raw,
                        );
                    }
                    if raw.is_empty() {
                        continue;
                    }
                    if !triangulate_snapped_contours(raw.as_slice(), anchor, out_verts, out_tris) {
                        return (ExpandMode::Planar, clipped_any);
                    }
                }
                if all_direct {
                    ExpandMode::Direct
                } else if !any_planar && hybrid_direct > 0 {
                    ExpandMode::Hybrid { direct_segs: hybrid_direct, patch_segs: hybrid_patch }
                } else {
                    ExpandMode::Planar
                }
            }
        };
        (mode, clipped_any)
    })
}

#[inline]
fn clip_pad_scale(cap: LineCap, join: LineJoin, miter_limit: f64) -> f64 {
    match join {
        LineJoin::Miter => miter_limit.max(SQRT_2),
        LineJoin::Round | LineJoin::Bevel => {
            if cap == LineCap::Square { SQRT_2 } else { 1.0 }
        }
    }
}

/// Recenters and pads `local_clip` around `anchor`. Returns `None` when the clip is absent,
/// non-finite, or already encloses the padded unclipped polyline `bbox` (fast unclipped path).
/// Preserves empty/inverted clips as an empty rectangle so off-screen dashed strokes emit nothing.
fn recenter_padded_clip(
    local_clip: Option<[f32; 4]>,
    bbox: [f64; 4],
    anchor: [f64; 2],
    clip_pad: f64,
) -> Option<[f64; 4]> {
    let lc = local_clip?;
    let (cx0, cy0, cx1, cy1) = (f64::from(lc[0]), f64::from(lc[1]), f64::from(lc[2]), f64::from(lc[3]));
    if !cx0.is_finite() || !cy0.is_finite() || !cx1.is_finite() || !cy1.is_finite() || !clip_pad.is_finite() {
        return None;
    }
    if cx0 >= cx1 || cy0 >= cy1 {
        return Some([0.0, 0.0, 0.0, 0.0]);
    }
    if bbox[0] - clip_pad >= cx0
        && bbox[1] - clip_pad >= cy0
        && bbox[2] + clip_pad <= cx1
        && bbox[3] + clip_pad <= cy1
    {
        return None;
    }
    let rect = [
        cx0 - clip_pad - anchor[0],
        cy0 - clip_pad - anchor[1],
        cx1 + clip_pad - anchor[0],
        cy1 + clip_pad - anchor[1],
    ];
    rect.iter().all(|v| v.is_finite()).then_some(rect)
}

/// Expands one dash or solid piece via direct ribbon, localized hybrid patching, or snapped
/// contour triangulation. Returns `None` if fallback triangulation failed closed.
#[allow(clippy::too_many_arguments)]
fn expand_single_piece_into(
    pts: &[[f64; 2]],
    closed: bool,
    dot_dir: [f64; 2],
    anchor: [f64; 2],
    hw: f64,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f64,
    ribbon: &mut RibbonScratch,
    out_verts: &mut Vec<[f32; 2]>,
    out_tris: &mut Vec<([usize; 3], u32)>,
) -> Option<ExpandMode> {
    match try_expand_direct_ribbon(pts, closed, anchor, hw, cap, join, miter_limit, ribbon) {
        DirectOutcome::Done => {
            append_direct_world_mesh(&ribbon.verts, &ribbon.tris, out_verts, out_tris);
            return Some(ExpandMode::Direct);
        }
        DirectOutcome::NeedHybrid { failed_seg } => {
            if let Some(res) = try_expand_hybrid_ribbon(
                closed, anchor, hw, cap, join, miter_limit, failed_seg, ribbon,
            ) {
                append_direct_world_mesh(&ribbon.verts, &ribbon.tris, out_verts, out_tris);
                return Some(ExpandMode::Hybrid {
                    direct_segs: res.direct_segs,
                    patch_segs: res.patch_segs,
                });
            }
        }
        DirectOutcome::Fallback => {}
    }
    let raw = &mut ribbon.hybrid.raw;
    raw.clear();
    expand_piece_contours(pts, closed, dot_dir, hw, cap, join, miter_limit, raw);
    if !raw.is_empty() && !triangulate_snapped_contours(raw.as_slice(), anchor, out_verts, out_tris) {
        return None;
    }
    Some(ExpandMode::Planar)
}

/// Returns `Some((start, end))` when an open multi-vertex piece is a single strictly forward
/// collinear segment (no corners or 180° reversals), matching [`super::joins::collapse_collinear_vertices`].
fn collinear_straight_endpoints(pts: &[[f64; 2]]) -> Option<([f64; 2], [f64; 2])> {
    if pts.len() < 3 {
        return None;
    }
    let first = pts[0];
    let last = *pts.last()?;
    let chord = [last[0] - first[0], last[1] - first[1]];
    let chord_len = chord[0].hypot(chord[1]);
    if chord_len <= GEOM_EPS {
        return None;
    }
    let dir = [chord[0] / chord_len, chord[1] / chord_len];
    let mut prev = first;
    for &p in &pts[1..] {
        let seg = [p[0] - prev[0], p[1] - prev[1]];
        let seg_len = seg[0].hypot(seg[1]);
        if seg_len > GEOM_EPS {
            let u = [seg[0] / seg_len, seg[1] / seg_len];
            let cross = (dir[0] * u[1] - dir[1] * u[0]).abs();
            let dot = dir[0] * u[0] + dir[1] * u[1];
            if cross > GEOM_EPS || dot <= 0.0 {
                return None;
            }
        }
        let perp = ((p[0] - first[0]) * dir[1] - (p[1] - first[1]) * dir[0]).abs();
        if perp > 1e-6 {
            return None;
        }
        prev = p;
    }
    Some((first, last))
}

#[inline]
fn polyline_is_zero_length(pts: &[[f64; 2]], closed: bool) -> bool {
    let n = pts.len();
    let edge_count = if closed { n } else { n.saturating_sub(1) };
    let mut total = 0.0f64;
    for i in 0..edge_count {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        let d = (b[0] - a[0]).hypot(b[1] - a[1]);
        if !d.is_finite() {
            return false;
        }
        total += d;
        if total > DASH_EPS {
            return false;
        }
    }
    true
}

/// Splits an opaque dashed `Butt`/`Round` stroke into non-overlapping straight `KIND_SEGMENT`
/// endpoints and single round dots via `on_segment`, and expands any corner-crossing or closed
/// dash piece via overlap-free CPU expansion into `out_verts` / `out_tris`.
///
/// Open 2-point straight lines stream directly into `on_segment` with zero heap allocation and
/// without touching TLS scratch. Multi-edge/closed polylines reuse TLS `StrokeScratch` for dashing
/// and direct ribbon expansion; complex folding or self-crossing corner pieces may still allocate
/// inside the hybrid/contour fallback.
///
/// Returns `(ok, clip_culled)` where `ok` is `false` when an open 2-point segment fell back to
/// solid (invalid pattern or `MAX_STROKE_DASH_SEGMENTS` cap), so the caller can truncate any
/// segments emitted so far and emit the single solid segment instead.
#[allow(clippy::too_many_arguments)]
pub(super) fn expand_opaque_dashed_stroke_into_impl(
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f32,
    dash_array: &[f32],
    dash_offset: f32,
    mut on_segment: impl FnMut([f32; 2], [f32; 2]),
    out_verts: &mut Vec<[f32; 2]>,
    out_tris: &mut Vec<([usize; 3], u32)>,
    local_clip: Option<[f32; 4]>,
) -> (bool, bool) {
    out_verts.clear();
    out_tris.clear();
    if points.len() < 2
        || cap == LineCap::Square
        || !width.is_finite()
        || width <= 0.0
        || width > MAX_STROKE_WIDTH
    {
        return (true, false);
    }

    // Zero-scratch hot path for open 2-point straight lines: no corners, no wrap-around, no TLS.
    if !closed && points.len() == 2 {
        let (p0, p1) = (points[0], points[1]);
        if !p0[0].is_finite()
            || !p0[1].is_finite()
            || !p1[0].is_finite()
            || !p1[1].is_finite()
            || p0[0].abs() > MAX_STROKE_COORD
            || p0[1].abs() > MAX_STROKE_COORD
            || p1[0].abs() > MAX_STROKE_COORD
            || p1[1].abs() > MAX_STROKE_COORD
        {
            return (true, false);
        }
        let (x0, y0) = (f64::from(p0[0]), f64::from(p0[1]));
        let (x1, y1) = (f64::from(p1[0]), f64::from(p1[1]));
        let (min_x, max_x) = (x0.min(x1), x0.max(x1));
        let (min_y, max_y) = (y0.min(y1), y0.max(y1));
        let span = (max_x - min_x).max(max_y - min_y);
        if !span.is_finite() || span > f64::from(MAX_STROKE_SPAN) {
            return (true, false);
        }
        let anchor = [min_x + (max_x - min_x) * 0.5, min_y + (max_y - min_y) * 0.5];
        let padded_clip = recenter_padded_clip(
            local_clip, [min_x, min_y, max_x, max_y], anchor, f64::from(width) * 0.5 + 4.0,
        );
        let mut clipped_any = false;
        return match dash_straight_segment(
            p0, p1, dash_array, dash_offset, cap, padded_clip, &mut clipped_any, &mut on_segment,
        ) {
            DashStraightOutcome::Done => (true, clipped_any),
            DashStraightOutcome::Solid => (false, false),
        };
    }

    let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
    for &[x, y] in points {
        if !x.is_finite()
            || !y.is_finite()
            || x.abs() > MAX_STROKE_COORD
            || y.abs() > MAX_STROKE_COORD
        {
            return (true, false);
        }
        let (fx, fy) = (f64::from(x), f64::from(y));
        min_x = min_x.min(fx);
        max_x = max_x.max(fx);
        min_y = min_y.min(fy);
        max_y = max_y.max(fy);
    }
    let span = (max_x - min_x).max(max_y - min_y);
    if !span.is_finite() || span > f64::from(MAX_STROKE_SPAN) {
        return (true, false);
    }

    let anchor = [min_x + (max_x - min_x) * 0.5, min_y + (max_y - min_y) * 0.5];
    let hw = f64::from(width) * 0.5;
    let miter_limit = f64::from(miter_limit.clamp(1.0, MAX_MITER_LIMIT));
    let pad_scale = clip_pad_scale(cap, join, miter_limit);
    let mut clipped_any = false;

    with_stroke_scratch(|scratch| {
        scratch.local.clear();
        scratch.local.reserve(points.len());
        for &[x, y] in points {
            scratch.local.push([f64::from(x) - anchor[0], f64::from(y) - anchor[1]]);
        }

        let dashed = if dash_array.is_empty() {
            DashOutcome::Solid
        } else {
            let padded_clip =
                recenter_padded_clip(local_clip, [min_x, min_y, max_x, max_y], anchor, hw * pad_scale + 4.0);
            dash_polyline_into(
                &scratch.local, closed, dash_array, dash_offset, cap,
                padded_clip, &mut clipped_any, &mut scratch.dash,
            )
        };

        match dashed {
            DashOutcome::Empty => {}
            DashOutcome::Solid => {
                if polyline_is_zero_length(&scratch.local, closed) {
                    if cap == LineCap::Round {
                        on_segment(points[0], points[0]);
                    }
                    return;
                }
                if !closed
                    && let Some((s, e)) = collinear_straight_endpoints(&scratch.local)
                {
                    let a = [(s[0] + anchor[0]) as f32, (s[1] + anchor[1]) as f32];
                    let b = [(e[0] + anchor[0]) as f32, (e[1] + anchor[1]) as f32];
                    on_segment(a, b);
                    return;
                }
                let _ = expand_single_piece_into(
                    &scratch.local,
                    closed,
                    [1.0, 0.0],
                    anchor,
                    hw,
                    cap,
                    join,
                    miter_limit,
                    &mut scratch.ribbon,
                    out_verts,
                    out_tris,
                );
            }
            DashOutcome::Pieces => {
                for &p in &scratch.dash.pieces {
                    let pts = &scratch.dash.pts[p.start as usize..(p.start + p.len) as usize];
                    if pts.len() == 1 {
                        if cap == LineCap::Round {
                            let pt = [(pts[0][0] + anchor[0]) as f32, (pts[0][1] + anchor[1]) as f32];
                            on_segment(pt, pt);
                        }
                        continue;
                    }
                    if pts.len() == 2 && !p.closed {
                        let a = [(pts[0][0] + anchor[0]) as f32, (pts[0][1] + anchor[1]) as f32];
                        let b = [(pts[1][0] + anchor[0]) as f32, (pts[1][1] + anchor[1]) as f32];
                        on_segment(a, b);
                        continue;
                    }
                    if !p.closed
                        && let Some((s, e)) = collinear_straight_endpoints(pts)
                    {
                        let a = [(s[0] + anchor[0]) as f32, (s[1] + anchor[1]) as f32];
                        let b = [(e[0] + anchor[0]) as f32, (e[1] + anchor[1]) as f32];
                        on_segment(a, b);
                        continue;
                    }
                    // Keep any corner-crossing or closed dash piece (including Round joins) on
                    // overlap-free CPU expansion instead of splitting it into meeting KIND_SEGMENTs.
                    if expand_single_piece_into(
                        pts,
                        p.closed,
                        p.dot_dir,
                        anchor,
                        hw,
                        cap,
                        join,
                        miter_limit,
                        &mut scratch.ribbon,
                        out_verts,
                        out_tris,
                    )
                    .is_none()
                    {
                        return;
                    }
                }
            }
        }
    });
    (true, clipped_any)
}

/// Appends already-verified world-space ribbon vertices and triangles into output buffers.
fn append_direct_world_mesh(
    world_verts: &[[f32; 2]],
    tris: &[([usize; 3], u32)],
    out_verts: &mut Vec<[f32; 2]>,
    out_tris: &mut Vec<([usize; 3], u32)>,
) {
    if tris.is_empty() {
        return;
    }
    let base = out_verts.len();
    out_verts.extend_from_slice(world_verts);
    out_tris.reserve(tris.len());
    if base == 0 {
        out_tris.extend_from_slice(tris);
    } else {
        out_tris.extend(tris.iter().map(|&([a, b, c], aa)| ([a + base, b + base, c + base], aa)));
    }
}
