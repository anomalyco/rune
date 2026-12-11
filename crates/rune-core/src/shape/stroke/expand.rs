//! Chooses direct ribbon expansion, localized hybrid patching, or full contour triangulation for
//! each dash group.

use std::f64::consts::SQRT_2;

use super::contours::triangulate_snapped_contours;
use super::dash::{DashOutcome, dash_polyline_into};
use super::hybrid::try_expand_hybrid_ribbon;
use super::joins::{cluster_aabbs_into, f32_ulp_at};
use super::ribbon::{DirectOutcome, try_expand_direct_ribbon, with_stroke_scratch};
use super::{
    LineCap, LineJoin, MAX_MITER_LIMIT, MAX_STROKE_COORD, MAX_STROKE_SPAN, MAX_STROKE_WIDTH,
    StrokeStyle, expand_piece_contours,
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

/// Core stroke expansion implementation.
pub(super) fn expand_stroke_into_impl(
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    style: &StrokeStyle,
    out_verts: &mut Vec<[f32; 2]>,
    out_tris: &mut Vec<([usize; 3], u32)>,
) -> ExpandMode {
    out_verts.clear();
    out_tris.clear();
    if points.len() < 2 || !width.is_finite() || width <= 0.0 || width > MAX_STROKE_WIDTH {
        return ExpandMode::Planar;
    }
    let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
    for &[x, y] in points {
        if !x.is_finite() || !y.is_finite() || x.abs() > MAX_STROKE_COORD || y.abs() > MAX_STROKE_COORD {
            return ExpandMode::Planar;
        }
        let (fx, fy) = (f64::from(x), f64::from(y));
        min_x = min_x.min(fx);
        max_x = max_x.max(fx);
        min_y = min_y.min(fy);
        max_y = max_y.max(fy);
    }
    let span = (max_x - min_x).max(max_y - min_y);
    if !span.is_finite() || span > f64::from(MAX_STROKE_SPAN) {
        return ExpandMode::Planar;
    }
    // Re-center in `f64` around the bounding-box midpoint so downstream `f32` triangulation keeps
    // full mantissa precision even when strokes sit far from the origin.
    let anchor = [min_x + (max_x - min_x) * 0.5, min_y + (max_y - min_y) * 0.5];
    let hw = f64::from(width) * 0.5;
    let miter_limit = f64::from(style.miter_limit.clamp(1.0, MAX_MITER_LIMIT));
    let pad_scale = match style.join {
        LineJoin::Miter => miter_limit.max(SQRT_2),
        LineJoin::Round | LineJoin::Bevel => {
            if style.cap == LineCap::Square { SQRT_2 } else { 1.0 }
        }
    };
    let max_abs_world =
        min_x.abs().max(max_x.abs()).max(min_y.abs()).max(max_y.abs()) + hw * pad_scale;
    let coord_ulp = f32_ulp_at(max_abs_world);

    with_stroke_scratch(|scratch| {
        scratch.local.clear();
        scratch.local.reserve(points.len());
        for &[x, y] in points {
            scratch.local.push([f64::from(x) - anchor[0], f64::from(y) - anchor[1]]);
        }

        let dashed = if style.dash_array.is_empty() {
            DashOutcome::Solid
        } else {
            dash_polyline_into(
                &scratch.local, closed, &style.dash_array, style.dash_offset, style.cap, &mut scratch.dash,
            )
        };

        match dashed {
            DashOutcome::Empty => ExpandMode::Planar,
            DashOutcome::Solid => {
                match try_expand_direct_ribbon(
                    &scratch.local, closed, anchor, hw, style.cap, style.join, miter_limit, &mut scratch.ribbon,
                ) {
                    DirectOutcome::Done => {
                        append_direct_world_mesh(&scratch.ribbon.verts, &scratch.ribbon.tris, out_verts, out_tris);
                        return ExpandMode::Direct;
                    }
                    DirectOutcome::NeedHybrid { failed_seg } => {
                        if let Some(res) = try_expand_hybrid_ribbon(
                            closed, anchor, hw, style.cap, style.join, miter_limit, failed_seg, &mut scratch.ribbon,
                        ) {
                            append_direct_world_mesh(
                                &scratch.ribbon.verts, &scratch.ribbon.tris, out_verts, out_tris,
                            );
                            return ExpandMode::Hybrid {
                                direct_segs: res.direct_segs,
                                patch_segs: res.patch_segs,
                            };
                        }
                    }
                    DirectOutcome::Fallback => {}
                }
                let raw = expand_piece_contours(
                    &scratch.local, closed, [1.0, 0.0], hw, style.cap, style.join, miter_limit,
                );
                if !raw.is_empty() && !triangulate_snapped_contours(&raw, anchor, out_verts, out_tris) {
                    return ExpandMode::Planar;
                }
                ExpandMode::Planar
            }
            DashOutcome::Pieces => {
                if scratch.dash.pieces.len() == 1 {
                    let p = scratch.dash.pieces[0];
                    let pts = &scratch.dash.pts[p.start as usize..(p.start + p.len) as usize];
                    match try_expand_direct_ribbon(
                        pts, p.closed, anchor, hw, style.cap, style.join, miter_limit, &mut scratch.ribbon,
                    ) {
                        DirectOutcome::Done => {
                            append_direct_world_mesh(
                                &scratch.ribbon.verts, &scratch.ribbon.tris, out_verts, out_tris,
                            );
                            return ExpandMode::Direct;
                        }
                        DirectOutcome::NeedHybrid { failed_seg } => {
                            if let Some(res) = try_expand_hybrid_ribbon(
                                p.closed, anchor, hw, style.cap, style.join, miter_limit, failed_seg, &mut scratch.ribbon,
                            ) {
                                append_direct_world_mesh(
                                    &scratch.ribbon.verts, &scratch.ribbon.tris, out_verts, out_tris,
                                );
                                return ExpandMode::Hybrid {
                                    direct_segs: res.direct_segs,
                                    patch_segs: res.patch_segs,
                                };
                            }
                        }
                        DirectOutcome::Fallback => {}
                    }
                    let raw = expand_piece_contours(
                        pts, p.closed, p.dot_dir, hw, style.cap, style.join, miter_limit,
                    );
                    if !raw.is_empty() && !triangulate_snapped_contours(&raw, anchor, out_verts, out_tris) {
                        return ExpandMode::Planar;
                    }
                    return ExpandMode::Planar;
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
                    let mut raw = Vec::new();
                    for m_off in g_start as usize..(g_start + g_len) as usize {
                        let idx = scratch.dash.group_members[m_off];
                        let p = scratch.dash.pieces[idx];
                        let pts = &scratch.dash.pts[p.start as usize..(p.start + p.len) as usize];
                        raw.extend(expand_piece_contours(
                            pts, p.closed, p.dot_dir, hw, style.cap, style.join, miter_limit,
                        ));
                    }
                    if raw.is_empty() {
                        continue;
                    }
                    if !triangulate_snapped_contours(&raw, anchor, out_verts, out_tris) {
                        return ExpandMode::Planar;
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
        }
    })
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
