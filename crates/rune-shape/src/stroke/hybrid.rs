//! Localized hybrid direct-ribbon + local-patch expansion for large polylines with a few locally
//! folding, tight, or endpoint-overlapping corners.
//!
//! When a large polyline (for example a 1024-anchor closed path under live single-anchor drag,
//! short curved corners, or an open loop whose endpoints meet) fails pure direct ribbon expansion
//! at only a few local corners, this module partitions the polyline at clean perpendicular
//! cross-section cuts: the long clean runs emit in `O(N)` via direct shared-vertex quads/joins,
//! while only the tiny local neighborhood around each bad corner runs through
//! `expand_piece_contours_capped` + `triangulate_snapped_contours`. Every cut edge is verified
//! unsplit, cleared of interior AA, welded onto exact shared world-`f32` vertex indices, and
//! proven globally non-overlapping by discrete Stokes' theorem via
//! [`super::simple::traced_aa_boundary_is_simple`]. Any violation fails closed (`None`) to full
//! planar arrangement.

mod mask;

use std::f64::consts::SQRT_2;

use rune_core::fx::FxHashMap;

use mask::{build_patch_mask, classify_segments, mark_overlapping_segments};
use super::contours::{expand_piece_contours_capped, triangulate_snapped_contours};
use super::joins::offset_pt;
use super::ribbon::{
    CornerKind, MIN_HYBRID_SEGS, RibbonScratch, emit_cap_arc, emit_join_arc, push_outer_pair,
    push_tri_checked, push_vert, to_world_f32,
};
use super::simple::traced_aa_boundary_is_simple;
use super::{LineCap, LineJoin, dist2_sq};

const MIN_MARGIN_SEGS: usize = 2;
const MAX_PATCHES: usize = 16;
const MAX_SINGLE_PATCH_SEGS: usize = 128;
const MAX_TOTAL_PATCH_SEGS: usize = 256;

/// Summary of a successful hybrid ribbon expansion.
pub(super) struct HybridResult {
    pub(super) direct_segs: usize,
    pub(super) patch_segs: usize,
}

/// Perpendicular butt-cut cross-section on a clean segment shared by a direct run and a patch.
struct CutPoint {
    p_cut: [f64; 2],
    r_f64: [f64; 2],
    l_f64: [f64; 2],
    r_f32: [f32; 2],
    l_f32: [f32; 2],
    r_idx: usize,
    l_idx: usize,
}

struct DirectRun {
    start_seg: usize,
    len: usize,
    start_cut: Option<usize>,
    end_cut: Option<usize>,
}

struct PatchRun {
    first_bad: usize,
    bad_len: usize,
    start_cut: Option<usize>,
    end_cut: Option<usize>,
}

struct ExpectedCut {
    u_pos: [f32; 2],
    v_pos: [f32; 2],
    u_idx: usize,
    v_idx: usize,
}

/// Attempts localized hybrid ribbon expansion using the cleaned segment geometry already stored
/// in `scratch` by [`super::ribbon::try_expand_direct_ribbon`]. On `Some`, `scratch.verts` and
/// `scratch.tris` hold the globally verified world-space mesh; on `None`, both are cleared so
/// the caller falls back cleanly to full-polyline planar arrangement.
pub(super) fn try_expand_hybrid_ribbon(
    closed: bool,
    anchor: [f64; 2],
    hw: f64,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f64,
    failed_seg: Option<usize>,
    scratch: &mut RibbonScratch,
) -> Option<HybridResult> {
    scratch.verts.clear();
    scratch.tris.clear();

    let m = scratch.dirs.len();
    let n_pts = scratch.clean.len();
    let expected_m = if closed { n_pts } else { n_pts.saturating_sub(1) };
    if m < MIN_HYBRID_SEGS || m != expected_m || (closed && m < 3) {
        return None;
    }

    let pad_scale = match join {
        LineJoin::Miter => miter_limit.max(SQRT_2),
        LineJoin::Round | LineJoin::Bevel => if cap == LineCap::Square { SQRT_2 } else { 1.0 },
    };

    // Step 1: Classify all corners and segments, locating valid perpendicular cuts.
    let (corner_opt, mut seg_ok, cut_u) =
        classify_segments(scratch, closed, anchor, hw, cap, join, miter_limit);

    if let Some(fs) = failed_seg && fs < m {
        seg_ok[fs] = false;
        if closed || fs > 0 {
            seg_ok[if fs == 0 { m - 1 } else { fs - 1 }] = false;
        }
    }

    let mut endpoints_overlap = false;
    if !closed {
        let end_pad = 2.5 * hw * pad_scale;
        if dist2_sq(scratch.clean[0], scratch.clean[n_pts - 1]) <= end_pad * end_pad {
            seg_ok[0] = false;
            seg_ok[m - 1] = false;
            endpoints_overlap = true;
        }
    }
    if !mark_overlapping_segments(scratch, &corner_opt, closed, hw, endpoints_overlap, &mut seg_ok) {
        return None;
    }
    if seg_ok.iter().all(|&ok| ok) {
        return None;
    }

    // Step 2: Expand bad segments into bounded local patch intervals and partition into runs.
    let in_patch = build_patch_mask(scratch, closed, hw, pad_scale, &seg_ok, &cut_u)?;
    let patch_segs = in_patch.iter().filter(|&&b| b).count();
    let (mut cuts, direct_runs, patch_runs) =
        partition_runs(scratch, closed, anchor, hw, &in_patch, &cut_u)?;
    let merge_ends = !closed
        && endpoints_overlap
        && patch_runs.len() >= 2
        && patch_runs[0].start_cut.is_none()
        && patch_runs[patch_runs.len() - 1].end_cut.is_none();
    if merge_ends
        && patch_runs[0].bad_len + patch_runs[patch_runs.len() - 1].bad_len > MAX_SINGLE_PATCH_SEGS
    {
        return None;
    }

    // Step 3: Emit all clean direct runs into `scratch.verts` / `scratch.tris`.
    scratch.r_start.clear();
    scratch.r_end.clear();
    scratch.l_start.clear();
    scratch.l_end.clear();
    scratch.r_start.resize(m, 0);
    scratch.r_end.resize(m, 0);
    scratch.l_start.resize(m, 0);
    scratch.l_end.resize(m, 0);
    scratch.verts.reserve(m * 3 + 32);
    scratch.tris.reserve(m * 3 + 32);

    for run in &direct_runs {
        if !emit_direct_run(run, &corner_opt, &mut cuts, m, closed, anchor, hw, cap, join, scratch) {
            return clear_fail(scratch);
        }
    }

    // Step 4: Expand each local patch via planar arrangement, verify exact cut seams and interior
    // manifoldness, clear seam AA bits, and weld onto the direct runs' cut vertices.
    let (mut patch_pts, mut patch_verts, mut patch_tris) = (Vec::new(), Vec::new(), Vec::new());
    let mut expected_cuts = Vec::with_capacity(2);

    if merge_ends {
        let last = patch_runs.len() - 1;
        let mut raw = build_patch_contours(
            &patch_runs[0], &cuts, closed, m, hw, cap, join, miter_limit, scratch, &mut patch_pts,
        );
        raw.extend(build_patch_contours(
            &patch_runs[last], &cuts, closed, m, hw, cap, join, miter_limit, scratch, &mut patch_pts,
        ));
        expected_cuts.clear();
        push_expected_cuts(&patch_runs[0], &cuts, &mut expected_cuts);
        push_expected_cuts(&patch_runs[last], &cuts, &mut expected_cuts);
        if !resolve_and_weld_patch(&raw, anchor, &expected_cuts, &mut patch_verts, &mut patch_tris, scratch) {
            return clear_fail(scratch);
        }
    }

    let range_start = usize::from(merge_ends);
    let range_end = if merge_ends { patch_runs.len() - 1 } else { patch_runs.len() };
    for pr in &patch_runs[range_start..range_end] {
        let raw = build_patch_contours(
            pr, &cuts, closed, m, hw, cap, join, miter_limit, scratch, &mut patch_pts,
        );
        expected_cuts.clear();
        push_expected_cuts(pr, &cuts, &mut expected_cuts);
        if !resolve_and_weld_patch(&raw, anchor, &expected_cuts, &mut patch_verts, &mut patch_tris, scratch) {
            return clear_fail(scratch);
        }
    }

    // Step 5: Trace all remaining AA-flagged boundary loops across the welded hybrid mesh and
    // prove global non-overlap via discrete Stokes' theorem.
    if !traced_aa_boundary_is_simple(&scratch.verts, &scratch.tris, &mut scratch.simple) {
        return clear_fail(scratch);
    }
    Some(HybridResult { direct_segs: m - patch_segs, patch_segs })
}

#[inline]
fn clear_fail(scratch: &mut RibbonScratch) -> Option<HybridResult> {
    scratch.verts.clear();
    scratch.tris.clear();
    None
}

#[inline]
fn seg_end(scratch: &RibbonScratch, closed: bool, m: usize, s: usize) -> [f64; 2] {
    if s + 1 < m {
        scratch.starts[s + 1]
    } else if closed {
        scratch.starts[0]
    } else {
        scratch.clean[scratch.clean.len() - 1]
    }
}

fn partition_runs(
    scratch: &RibbonScratch,
    closed: bool,
    anchor: [f64; 2],
    hw: f64,
    in_patch: &[bool],
    cut_u: &[Option<f64>],
) -> Option<(Vec<CutPoint>, Vec<DirectRun>, Vec<PatchRun>)> {
    let m = in_patch.len();
    let (mut cuts, mut direct_runs, mut patch_runs) = (Vec::new(), Vec::new(), Vec::new());

    if closed {
        let anchor_seg = (0..m).find(|&s| !in_patch[s] && in_patch[if s == 0 { m - 1 } else { s - 1 }])?;
        let mut pos = 0usize;
        while pos < m {
            let (s_start, start_pos) = ((anchor_seg + pos) % m, pos);
            let is_patch = in_patch[s_start];
            while pos < m && in_patch[(anchor_seg + pos) % m] == is_patch {
                pos += 1;
            }
            let run_len = pos - start_pos;
            if !is_patch {
                let s_end = (anchor_seg + pos - 1) % m;
                let c_start = cuts.len();
                cuts.push(make_cut(scratch, s_start, cut_u[s_start]?, hw, anchor)?);
                let c_end = cuts.len();
                cuts.push(make_cut(scratch, s_end, cut_u[s_end]?, hw, anchor)?);
                direct_runs.push(DirectRun {
                    start_seg: s_start, len: run_len, start_cut: Some(c_start), end_cut: Some(c_end),
                });
            } else {
                if run_len > MAX_SINGLE_PATCH_SEGS {
                    return None;
                }
                patch_runs.push(PatchRun {
                    first_bad: s_start, bad_len: run_len, start_cut: None, end_cut: None,
                });
            }
        }
        let k = direct_runs.len();
        if k == 0 || k != patch_runs.len() || k > MAX_PATCHES {
            return None;
        }
        for i in 0..k {
            patch_runs[i].start_cut = direct_runs[i].end_cut;
            patch_runs[i].end_cut = direct_runs[(i + 1) % k].start_cut;
        }
    } else {
        let (mut pos, mut last_direct_end_cut) = (0usize, None);
        while pos < m {
            let (s_start, is_patch) = (pos, in_patch[pos]);
            while pos < m && in_patch[pos] == is_patch {
                pos += 1;
            }
            let run_len = pos - s_start;
            if !is_patch {
                let s_end = pos - 1;
                let start_cut = if s_start > 0 {
                    let id = cuts.len();
                    cuts.push(make_cut(scratch, s_start, cut_u[s_start]?, hw, anchor)?);
                    Some(id)
                } else {
                    None
                };
                let end_cut = if s_end + 1 < m {
                    let id = cuts.len();
                    cuts.push(make_cut(scratch, s_end, cut_u[s_end]?, hw, anchor)?);
                    Some(id)
                } else {
                    None
                };
                if let Some(prev_p) = patch_runs.last_mut() && prev_p.end_cut.is_none() && s_start > 0 {
                    prev_p.end_cut = start_cut;
                }
                direct_runs.push(DirectRun { start_seg: s_start, len: run_len, start_cut, end_cut });
                last_direct_end_cut = end_cut;
            } else {
                if run_len > MAX_SINGLE_PATCH_SEGS {
                    return None;
                }
                let start_cut = if s_start > 0 { last_direct_end_cut } else { None };
                patch_runs.push(PatchRun { first_bad: s_start, bad_len: run_len, start_cut, end_cut: None });
            }
        }
        if direct_runs.is_empty() || patch_runs.is_empty() || patch_runs.len() > MAX_PATCHES {
            return None;
        }
    }
    Some((cuts, direct_runs, patch_runs))
}

fn make_cut(
    scratch: &RibbonScratch,
    seg: usize,
    u: f64,
    hw: f64,
    anchor: [f64; 2],
) -> Option<CutPoint> {
    let p_cut = [
        scratch.starts[seg][0] + scratch.dirs[seg][0] * u,
        scratch.starts[seg][1] + scratch.dirs[seg][1] * u,
    ];
    let r_f64 = offset_pt(p_cut, scratch.right_n[seg], hw);
    let l_f64 = offset_pt(p_cut, scratch.left_n[seg], hw);
    let (r_f32, l_f32) = (to_world_f32(r_f64, anchor)?, to_world_f32(l_f64, anchor)?);
    (r_f32 != l_f32).then_some(CutPoint {
        p_cut, r_f64, l_f64, r_f32, l_f32, r_idx: usize::MAX, l_idx: usize::MAX,
    })
}

fn emit_direct_run(
    run: &DirectRun,
    corner_opt: &[Option<CornerKind>],
    cuts: &mut [CutPoint],
    m: usize,
    closed: bool,
    anchor: [f64; 2],
    hw: f64,
    cap: LineCap,
    join: LineJoin,
    scratch: &mut RibbonScratch,
) -> bool {
    let n_pts = scratch.clean.len();
    let (s0, sl) = (run.start_seg, (run.start_seg + run.len - 1) % m);
    let ext_n = |n: [f64; 2], d: [f64; 2], s: f64| {
        if cap == LineCap::Square { [n[0] + d[0] * s, n[1] + d[1] * s] } else { n }
    };

    if let Some(cid) = run.start_cut {
        let (r_idx, l_idx) = (scratch.verts.len(), scratch.verts.len() + 1);
        scratch.verts.push(cuts[cid].r_f32);
        scratch.verts.push(cuts[cid].l_f32);
        (cuts[cid].r_idx, cuts[cid].l_idx) = (r_idx, l_idx);
        (scratch.r_start[s0], scratch.l_start[s0]) = (r_idx, l_idx);
    } else {
        if closed || s0 != 0 {
            return false;
        }
        let p0 = scratch.clean[0];
        let Some(rs0) = push_vert(&mut scratch.verts, offset_pt(p0, ext_n(scratch.right_n[0], scratch.dirs[0], -1.0), hw), anchor) else { return false; };
        let Some(ls0) = push_vert(&mut scratch.verts, offset_pt(p0, ext_n(scratch.left_n[0], scratch.dirs[0], -1.0), hw), anchor) else { return false; };
        (scratch.r_start[0], scratch.l_start[0]) = (rs0, ls0);
    }

    if let Some(cid) = run.end_cut {
        let (r_idx, l_idx) = (scratch.verts.len(), scratch.verts.len() + 1);
        scratch.verts.push(cuts[cid].r_f32);
        scratch.verts.push(cuts[cid].l_f32);
        (cuts[cid].r_idx, cuts[cid].l_idx) = (r_idx, l_idx);
        (scratch.r_end[sl], scratch.l_end[sl]) = (r_idx, l_idx);
    } else {
        if closed || sl + 1 != m {
            return false;
        }
        let pm = scratch.clean[n_pts - 1];
        let Some(re1) = push_vert(&mut scratch.verts, offset_pt(pm, ext_n(scratch.right_n[sl], scratch.dirs[sl], 1.0), hw), anchor) else { return false; };
        let Some(le1) = push_vert(&mut scratch.verts, offset_pt(pm, ext_n(scratch.left_n[sl], scratch.dirs[sl], 1.0), hw), anchor) else { return false; };
        (scratch.r_end[sl], scratch.l_end[sl]) = (re1, le1);
    }

    for t in 1..run.len {
        let (prev, cur) = ((run.start_seg + t - 1) % m, (run.start_seg + t) % m);
        let p = scratch.starts[cur];
        let Some(kind) = corner_opt[cur] else { return false; };
        match kind {
            CornerKind::Collinear => {
                let Some(rv) = push_vert(&mut scratch.verts, offset_pt(p, scratch.right_n[cur], hw), anchor) else { return false; };
                let Some(lv) = push_vert(&mut scratch.verts, offset_pt(p, scratch.left_n[cur], hw), anchor) else { return false; };
                (scratch.r_end[prev], scratch.r_start[cur]) = (rv, rv);
                (scratch.l_end[prev], scratch.l_start[cur]) = (lv, lv);
            }
            CornerKind::Turn { left_inner, inner, outer_miter, sweep, .. } => {
                let Some(iv) = push_vert(&mut scratch.verts, inner, anchor) else { return false; };
                let (o_prev, o_cur) = if let Some(mpt) = outer_miter {
                    let Some(ov) = push_vert(&mut scratch.verts, mpt, anchor) else { return false; };
                    (ov, ov)
                } else {
                    let (n_a, n_b) = if left_inner {
                        (scratch.right_n[prev], scratch.right_n[cur])
                    } else {
                        (scratch.left_n[prev], scratch.left_n[cur])
                    };
                    let Some(pair) = push_outer_pair(&mut scratch.verts, p, n_a, n_b, hw, join, sweep, anchor) else { return false; };
                    pair
                };
                if left_inner {
                    (scratch.l_end[prev], scratch.l_start[cur]) = (iv, iv);
                    (scratch.r_end[prev], scratch.r_start[cur]) = (o_prev, o_cur);
                } else {
                    (scratch.r_end[prev], scratch.r_start[cur]) = (iv, iv);
                    (scratch.l_end[prev], scratch.l_start[cur]) = (o_prev, o_cur);
                }
            }
        }
    }

    let flat_cap = cap != LineCap::Round;
    for t in 0..run.len {
        let s = (run.start_seg + t) % m;
        let (r0, r1, l1, l0) = (scratch.r_start[s], scratch.r_end[s], scratch.l_end[s], scratch.l_start[s]);
        let m1 = 0b010 | if t == 0 && run.start_cut.is_none() && flat_cap { 0b001 } else { 0 };
        let m2 = 0b010 | if t + 1 == run.len && run.end_cut.is_none() && flat_cap { 0b001 } else { 0 };
        if !push_tri_checked(&scratch.verts, &mut scratch.tris, l0, r0, r1, m1)
            || !push_tri_checked(&scratch.verts, &mut scratch.tris, r1, l1, l0, m2)
        {
            return false;
        }
    }

    scratch.arc_verts.clear();
    for t in 1..run.len {
        let (prev, cur) = ((run.start_seg + t - 1) % m, (run.start_seg + t) % m);
        if let Some(CornerKind::Turn { left_inner, outer_miter: None, sweep, .. }) = corner_opt[cur] {
            let (u_start, m_in, first_v, last_v) = if left_inner {
                (scratch.right_n[prev], scratch.l_end[prev], scratch.r_end[prev], scratch.r_start[cur])
            } else {
                (scratch.left_n[cur], scratch.r_end[prev], scratch.l_start[cur], scratch.l_end[prev])
            };
            if emit_join_arc(
                scratch.starts[cur], u_start, sweep, hw, join, m_in, first_v, last_v, anchor,
                &mut scratch.verts, &mut scratch.tris, &mut scratch.arc_verts,
            ).is_none() {
                return false;
            }
        }
    }

    if run.start_cut.is_none() && cap == LineCap::Round
        && !emit_cap_arc(
            scratch.clean[0], scratch.left_n[0], hw, scratch.l_start[0], scratch.r_start[0],
            anchor, &mut scratch.verts, &mut scratch.tris, &mut scratch.arc_verts,
        )
    {
        return false;
    }
    if run.end_cut.is_none() && cap == LineCap::Round
        && !emit_cap_arc(
            scratch.clean[n_pts - 1], scratch.right_n[sl], hw, scratch.r_end[sl], scratch.l_end[sl],
            anchor, &mut scratch.verts, &mut scratch.tris, &mut scratch.arc_verts,
        )
    {
        return false;
    }
    true
}

fn build_patch_contours(
    pr: &PatchRun,
    cuts: &[CutPoint],
    closed: bool,
    m: usize,
    hw: f64,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f64,
    scratch: &RibbonScratch,
    patch_pts: &mut Vec<[f64; 2]>,
) -> Vec<Vec<[f64; 2]>> {
    patch_pts.clear();
    patch_pts.reserve(pr.bad_len + 3);
    if let Some(cid) = pr.start_cut {
        patch_pts.push(cuts[cid].p_cut);
    }
    for step in 0..pr.bad_len {
        patch_pts.push(scratch.starts[(pr.first_bad + step) % m]);
    }
    patch_pts.push(seg_end(scratch, closed, m, (pr.first_bad + pr.bad_len - 1) % m));
    if let Some(cid) = pr.end_cut {
        patch_pts.push(cuts[cid].p_cut);
    }

    let start_cap = if pr.start_cut.is_some() { LineCap::Butt } else { cap };
    let end_cap = if pr.end_cut.is_some() { LineCap::Butt } else { cap };
    let start_rl = pr.start_cut.map(|cid| (cuts[cid].r_f64, cuts[cid].l_f64));
    let end_rl = pr.end_cut.map(|cid| (cuts[cid].r_f64, cuts[cid].l_f64));
    expand_piece_contours_capped(
        patch_pts, false, [1.0, 0.0], hw, start_cap, end_cap, start_rl, end_rl, join, miter_limit,
    )
}

fn push_expected_cuts(pr: &PatchRun, cuts: &[CutPoint], out: &mut Vec<ExpectedCut>) {
    if let Some(cid) = pr.start_cut {
        let c = &cuts[cid];
        out.push(ExpectedCut { u_pos: c.l_f32, v_pos: c.r_f32, u_idx: c.l_idx, v_idx: c.r_idx });
    }
    if let Some(cid) = pr.end_cut {
        let c = &cuts[cid];
        out.push(ExpectedCut { u_pos: c.r_f32, v_pos: c.l_f32, u_idx: c.r_idx, v_idx: c.l_idx });
    }
}

#[inline]
fn pt_key(p: [f32; 2]) -> (u32, u32) {
    let norm = |v: f32| if v == 0.0 { 0.0f32.to_bits() } else { v.to_bits() };
    (norm(p[0]), norm(p[1]))
}

#[inline]
fn add_edge_balance(
    bal: &mut FxHashMap<((u32, u32), (u32, u32)), i32>,
    ku: (u32, u32),
    kv: (u32, u32),
) -> bool {
    if ku == kv {
        return false;
    }
    if ku < kv {
        *bal.entry((ku, kv)).or_default() += 1;
    } else {
        *bal.entry((kv, ku)).or_default() -= 1;
    }
    true
}

fn resolve_and_weld_patch(
    raw: &[Vec<[f64; 2]>],
    anchor: [f64; 2],
    expected_cuts: &[ExpectedCut],
    patch_verts: &mut Vec<[f32; 2]>,
    patch_tris: &mut Vec<([usize; 3], u32)>,
    scratch: &mut RibbonScratch,
) -> bool {
    patch_verts.clear();
    patch_tris.clear();
    if raw.is_empty()
        || !triangulate_snapped_contours(raw, anchor, patch_verts, patch_tris)
        || patch_tris.is_empty()
    {
        return false;
    }

    for ec in expected_cuts {
        if ec.u_idx == usize::MAX || ec.v_idx == usize::MAX {
            return false;
        }
        let (ku, kv) = (pt_key(ec.u_pos), pt_key(ec.v_pos));
        let mut found: Option<(usize, u32)> = None;
        for (ti, &([a, b, c], mask)) in patch_tris.iter().enumerate() {
            for (u, v, bit) in [(a, b, 0b001u32), (b, c, 0b010), (c, a, 0b100)] {
                let (pu, pv) = (pt_key(patch_verts[u]), pt_key(patch_verts[v]));
                if pu == ku && pv == kv {
                    if (mask & bit) == 0 || found.is_some() {
                        return false;
                    }
                    found = Some((ti, bit));
                } else if pu == kv && pv == ku {
                    return false;
                }
            }
        }
        let Some((ti, bit)) = found else { return false; };
        patch_tris[ti].1 &= !bit;
    }

    let mut edge_bal: FxHashMap<((u32, u32), (u32, u32)), i32> = FxHashMap::default();
    edge_bal.reserve(patch_tris.len() * 2 + expected_cuts.len());
    for &([a, b, c], mask) in patch_tris.iter() {
        for (u, v, bit) in [(a, b, 0b001u32), (b, c, 0b010), (c, a, 0b100)] {
            if (mask & bit) == 0
                && !add_edge_balance(&mut edge_bal, pt_key(patch_verts[u]), pt_key(patch_verts[v]))
            {
                return false;
            }
        }
    }
    for ec in expected_cuts {
        if !add_edge_balance(&mut edge_bal, pt_key(ec.v_pos), pt_key(ec.u_pos)) {
            return false;
        }
    }
    if edge_bal.values().any(|&bal| bal != 0) {
        return false;
    }

    let mut remap = Vec::with_capacity(patch_verts.len());
    for &pv in patch_verts.iter() {
        let kp = pt_key(pv);
        let welded = expected_cuts.iter().find_map(|ec| {
            if kp == pt_key(ec.u_pos) {
                Some(ec.u_idx)
            } else if kp == pt_key(ec.v_pos) {
                Some(ec.v_idx)
            } else {
                None
            }
        });
        let idx = welded.unwrap_or_else(|| {
            let next_idx = scratch.verts.len();
            scratch.verts.push(pv);
            next_idx
        });
        remap.push(idx);
    }

    scratch.tris.reserve(patch_tris.len());
    for &([a, b, c], mask) in patch_tris.iter() {
        scratch.tris.push(([remap[a], remap[b], remap[c]], mask));
    }
    true
}
