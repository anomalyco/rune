//! Localized hybrid direct-ribbon + local-patch expansion for large polylines with a few locally
//! folding, tight, or endpoint-overlapping corners.
//!
//! When a large polyline (for example a 1024-anchor closed path under live single-anchor drag,
//! short curved corners, or an open loop whose endpoints meet) fails pure direct ribbon expansion
//! at only a few local corners, this module partitions the polyline at clean perpendicular
//! cross-section cuts: the long clean runs emit in `O(N)` via direct shared-vertex quads/joins,
//! while only the tiny local neighborhood around each bad corner runs through
//! `expand_piece_contours_capped_into` + `triangulate_snapped_contours`. Every cut edge is verified
//! unsplit, cleared of interior AA, welded onto exact shared world-`f32` vertex indices, and
//! proven globally non-overlapping by discrete Stokes' theorem via
//! [`super::simple::traced_aa_boundary_is_simple`]. Any violation fails closed (`None`) to full
//! planar arrangement.

mod mask;

use std::f64::consts::SQRT_2;

use rune_core::fx::{FxBuildHasher, FxHashMap};
use rune_core::rest_hooks::hash_usable_cap;

use mask::{build_patch_mask, classify_segments, mark_overlapping_segments};
use super::contours::{ContourPool, expand_piece_contours_capped_into, triangulate_snapped_contours};
use super::joins::offset_pt;
use super::ribbon::{
    CornerKind, MIN_HYBRID_SEGS, RibbonScratch, emit_cap_arc, emit_join_arc, push_outer_pair,
    push_tri_checked, push_vert, to_world_f32, trim_vec,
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

#[derive(Clone, Copy)]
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

type EdgeKey = ((u32, u32), (u32, u32));

/// Immutable view of the cleaned segment geometry in [`RibbonScratch`], borrowed disjointly from
/// [`HybridScratch`] and the emitted mesh buffers.
#[derive(Clone, Copy)]
struct RibbonGeom<'a> {
    clean: &'a [[f64; 2]],
    starts: &'a [[f64; 2]],
    dirs: &'a [[f64; 2]],
    left_n: &'a [[f64; 2]],
    right_n: &'a [[f64; 2]],
    lens: &'a [f64],
}

impl RibbonGeom<'_> {
    #[inline]
    fn seg_end(self, closed: bool, m: usize, s: usize) -> [f64; 2] {
        if s + 1 < m {
            self.starts[s + 1]
        } else if closed {
            self.starts[0]
        } else {
            self.clean[self.clean.len() - 1]
        }
    }
}

/// Stroke geometry and style parameters shared across hybrid partitioning and emission.
#[derive(Clone, Copy)]
struct HybridSpec {
    closed: bool,
    anchor: [f64; 2],
    hw: f64,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f64,
}

struct DirectOut<'a> {
    r_start: &'a mut Vec<usize>,
    r_end: &'a mut Vec<usize>,
    l_start: &'a mut Vec<usize>,
    l_end: &'a mut Vec<usize>,
    arc_verts: &'a mut Vec<usize>,
    verts: &'a mut Vec<[f32; 2]>,
    tris: &'a mut Vec<([usize; 3], u32)>,
}

/// Reused scratch buffers for [`try_expand_hybrid_ribbon`] and its `mask` helpers, embedded in
/// [`RibbonScratch`] so steady-state hybrid strokes avoid per-stroke scratch allocations while
/// inheriting `RibbonScratch`'s `Drop` trim guard, active soft trims, and hidden-window clears.
pub(super) struct HybridScratch {
    corner_opt: Vec<Option<CornerKind>>,
    seg_ok: Vec<bool>,
    cut_u: Vec<Option<f64>>,
    prefix: Vec<f64>,
    boxes: Vec<[f64; 4]>,
    order: Vec<usize>,
    cover: Vec<i64>,
    in_patch: Vec<bool>,
    cuts: Vec<CutPoint>,
    direct_runs: Vec<DirectRun>,
    patch_runs: Vec<PatchRun>,
    patch_pts: Vec<[f64; 2]>,
    patch_verts: Vec<[f32; 2]>,
    patch_tris: Vec<([usize; 3], u32)>,
    expected_cuts: Vec<ExpectedCut>,
    /// Shared with `expand.rs` fallback expansion; trimmed/cleared with `RibbonScratch`.
    pub(super) raw: ContourPool<[f64; 2]>,
    edge_bal: FxHashMap<EdgeKey, i32>,
    remap: Vec<usize>,
}

impl HybridScratch {
    pub(super) const fn new() -> Self {
        Self {
            corner_opt: Vec::new(),
            seg_ok: Vec::new(),
            cut_u: Vec::new(),
            prefix: Vec::new(),
            boxes: Vec::new(),
            order: Vec::new(),
            cover: Vec::new(),
            in_patch: Vec::new(),
            cuts: Vec::new(),
            direct_runs: Vec::new(),
            patch_runs: Vec::new(),
            patch_pts: Vec::new(),
            patch_verts: Vec::new(),
            patch_tris: Vec::new(),
            expected_cuts: Vec::new(),
            raw: ContourPool::new(),
            edge_bal: FxHashMap::with_hasher(FxBuildHasher),
            remap: Vec::new(),
        }
    }

    fn clear(&mut self) {
        self.corner_opt.clear();
        self.seg_ok.clear();
        self.cut_u.clear();
        self.prefix.clear();
        self.boxes.clear();
        self.order.clear();
        self.cover.clear();
        self.in_patch.clear();
        self.cuts.clear();
        self.direct_runs.clear();
        self.patch_runs.clear();
        self.patch_pts.clear();
        self.patch_verts.clear();
        self.patch_tris.clear();
        self.expected_cuts.clear();
        self.raw.clear();
        self.edge_bal.clear();
        self.remap.clear();
    }

    pub(super) fn trim_to(&mut self, max_pts: usize, max_verts: usize, max_tris: usize) {
        let max_pts_plus_one = if max_pts == 0 { 0 } else { max_pts.saturating_add(1) };
        trim_vec(&mut self.corner_opt, max_pts);
        trim_vec(&mut self.seg_ok, max_pts);
        trim_vec(&mut self.cut_u, max_pts);
        trim_vec(&mut self.prefix, max_pts_plus_one);
        trim_vec(&mut self.boxes, max_pts);
        trim_vec(&mut self.order, max_pts);
        trim_vec(&mut self.cover, max_pts_plus_one);
        trim_vec(&mut self.in_patch, max_pts);
        trim_vec(&mut self.cuts, max_pts);
        trim_vec(&mut self.direct_runs, max_pts);
        trim_vec(&mut self.patch_runs, max_pts);
        trim_vec(&mut self.patch_pts, max_pts);
        trim_vec(&mut self.patch_verts, max_verts);
        trim_vec(&mut self.patch_tris, max_tris);
        trim_vec(&mut self.expected_cuts, max_pts);
        self.raw.trim_to(max_pts);
        self.edge_bal.clear();
        if self.edge_bal.capacity() > hash_usable_cap(max_tris) {
            self.edge_bal = FxHashMap::with_hasher(FxBuildHasher);
        }
        trim_vec(&mut self.remap, max_verts);
    }

    pub(super) fn clear_all(&mut self) {
        *self = Self::new();
    }

    #[cfg(test)]
    pub(super) fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        self.corner_opt.capacity() * size_of::<Option<CornerKind>>()
            + (self.seg_ok.capacity() + self.in_patch.capacity()) * size_of::<bool>()
            + self.cut_u.capacity() * size_of::<Option<f64>>()
            + self.prefix.capacity() * size_of::<f64>()
            + self.boxes.capacity() * size_of::<[f64; 4]>()
            + (self.order.capacity() + self.remap.capacity()) * size_of::<usize>()
            + self.cover.capacity() * size_of::<i64>()
            + self.cuts.capacity() * size_of::<CutPoint>()
            + self.direct_runs.capacity() * size_of::<DirectRun>()
            + self.patch_runs.capacity() * size_of::<PatchRun>()
            + self.patch_pts.capacity() * size_of::<[f64; 2]>()
            + self.patch_verts.capacity() * size_of::<[f32; 2]>()
            + self.patch_tris.capacity() * size_of::<([usize; 3], u32)>()
            + self.expected_cuts.capacity() * size_of::<ExpectedCut>()
            + self.raw.heap_bytes()
            + self.edge_bal.capacity() * (size_of::<(EdgeKey, i32)>() + 1)
    }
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
    scratch.hybrid.clear();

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

    let spec = HybridSpec { closed, anchor, hw, cap, join, miter_limit };
    let geom = RibbonGeom {
        clean: &scratch.clean,
        starts: &scratch.starts,
        dirs: &scratch.dirs,
        left_n: &scratch.left_n,
        right_n: &scratch.right_n,
        lens: &scratch.lens,
    };
    let hybrid = &mut scratch.hybrid;

    // Step 1: Classify all corners and segments, locating valid perpendicular cuts.
    classify_segments(geom, spec, hybrid);

    if let Some(fs) = failed_seg && fs < m {
        hybrid.seg_ok[fs] = false;
        if closed || fs > 0 {
            hybrid.seg_ok[if fs == 0 { m - 1 } else { fs - 1 }] = false;
        }
    }

    let mut endpoints_overlap = false;
    if !closed {
        let end_pad = 2.5 * hw * pad_scale;
        if dist2_sq(geom.clean[0], geom.clean[n_pts - 1]) <= end_pad * end_pad {
            hybrid.seg_ok[0] = false;
            hybrid.seg_ok[m - 1] = false;
            endpoints_overlap = true;
        }
    }
    if !mark_overlapping_segments(geom, closed, hw, endpoints_overlap, hybrid) {
        return None;
    }
    if hybrid.seg_ok.iter().all(|&ok| ok) {
        return None;
    }

    // Step 2: Expand bad segments into bounded local patch intervals and partition into runs.
    let patch_segs = build_patch_mask(geom, closed, hw, pad_scale, hybrid)?;
    partition_runs(geom, spec, hybrid)?;
    let merge_ends = !closed
        && endpoints_overlap
        && hybrid.patch_runs.len() >= 2
        && hybrid.patch_runs[0].start_cut.is_none()
        && hybrid.patch_runs[hybrid.patch_runs.len() - 1].end_cut.is_none();
    if merge_ends
        && hybrid.patch_runs[0].bad_len + hybrid.patch_runs[hybrid.patch_runs.len() - 1].bad_len
            > MAX_SINGLE_PATCH_SEGS
    {
        return None;
    }

    // Step 3: Emit all clean direct runs into `scratch.verts` / `scratch.tris`.
    let mut out = DirectOut {
        r_start: &mut scratch.r_start,
        r_end: &mut scratch.r_end,
        l_start: &mut scratch.l_start,
        l_end: &mut scratch.l_end,
        arc_verts: &mut scratch.arc_verts,
        verts: &mut scratch.verts,
        tris: &mut scratch.tris,
    };
    out.r_start.clear();
    out.r_end.clear();
    out.l_start.clear();
    out.l_end.clear();
    out.r_start.resize(m, 0);
    out.r_end.resize(m, 0);
    out.l_start.resize(m, 0);
    out.l_end.resize(m, 0);
    out.verts.reserve(m * 3 + 32);
    out.tris.reserve(m * 3 + 32);

    for run in &hybrid.direct_runs {
        if !emit_direct_run(run, &hybrid.corner_opt, &mut hybrid.cuts, spec, geom, &mut out) {
            return clear_fail(out.verts, out.tris);
        }
    }

    // Step 4: Expand each local patch via planar arrangement, verify exact cut seams and interior
    // manifoldness, clear seam AA bits, and weld onto the direct runs' cut vertices.
    let (verts, tris) = (out.verts, out.tris);
    hybrid.expected_cuts.reserve(2);

    if merge_ends {
        let last = hybrid.patch_runs.len() - 1;
        hybrid.raw.clear();
        append_patch_contours(
            &hybrid.patch_runs[0], &hybrid.cuts, spec, geom, &mut hybrid.patch_pts, &mut hybrid.raw,
        );
        append_patch_contours(
            &hybrid.patch_runs[last], &hybrid.cuts, spec, geom, &mut hybrid.patch_pts, &mut hybrid.raw,
        );
        hybrid.expected_cuts.clear();
        push_expected_cuts(&hybrid.patch_runs[0], &hybrid.cuts, &mut hybrid.expected_cuts);
        push_expected_cuts(&hybrid.patch_runs[last], &hybrid.cuts, &mut hybrid.expected_cuts);
        if !resolve_and_weld_patch(anchor, hybrid, verts, tris) {
            hybrid.raw.clear();
            return clear_fail(verts, tris);
        }
    }

    let range_start = usize::from(merge_ends);
    let range_end = if merge_ends { hybrid.patch_runs.len() - 1 } else { hybrid.patch_runs.len() };
    for idx in range_start..range_end {
        let pr = hybrid.patch_runs[idx];
        hybrid.raw.clear();
        append_patch_contours(
            &pr, &hybrid.cuts, spec, geom, &mut hybrid.patch_pts, &mut hybrid.raw,
        );
        hybrid.expected_cuts.clear();
        push_expected_cuts(&pr, &hybrid.cuts, &mut hybrid.expected_cuts);
        if !resolve_and_weld_patch(anchor, hybrid, verts, tris) {
            hybrid.raw.clear();
            return clear_fail(verts, tris);
        }
    }
    hybrid.raw.clear();

    // Step 5: Trace all remaining AA-flagged boundary loops across the welded hybrid mesh and
    // prove global non-overlap via discrete Stokes' theorem.
    if !traced_aa_boundary_is_simple(verts, tris, &mut scratch.simple) {
        return clear_fail(verts, tris);
    }
    Some(HybridResult { direct_segs: m - patch_segs, patch_segs })
}

#[inline]
fn clear_fail(verts: &mut Vec<[f32; 2]>, tris: &mut Vec<([usize; 3], u32)>) -> Option<HybridResult> {
    verts.clear();
    tris.clear();
    None
}

fn partition_runs(geom: RibbonGeom<'_>, spec: HybridSpec, hybrid: &mut HybridScratch) -> Option<()> {
    let (closed, anchor, hw) = (spec.closed, spec.anchor, spec.hw);
    let in_patch = hybrid.in_patch.as_slice();
    let cut_u = hybrid.cut_u.as_slice();
    let cuts = &mut hybrid.cuts;
    let direct_runs = &mut hybrid.direct_runs;
    let patch_runs = &mut hybrid.patch_runs;
    cuts.clear();
    direct_runs.clear();
    patch_runs.clear();
    let m = in_patch.len();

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
                cuts.push(make_cut(geom, s_start, cut_u[s_start]?, hw, anchor)?);
                let c_end = cuts.len();
                cuts.push(make_cut(geom, s_end, cut_u[s_end]?, hw, anchor)?);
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
                    cuts.push(make_cut(geom, s_start, cut_u[s_start]?, hw, anchor)?);
                    Some(id)
                } else {
                    None
                };
                let end_cut = if s_end + 1 < m {
                    let id = cuts.len();
                    cuts.push(make_cut(geom, s_end, cut_u[s_end]?, hw, anchor)?);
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
    Some(())
}

fn make_cut(
    geom: RibbonGeom<'_>,
    seg: usize,
    u: f64,
    hw: f64,
    anchor: [f64; 2],
) -> Option<CutPoint> {
    let p_cut = [
        geom.starts[seg][0] + geom.dirs[seg][0] * u,
        geom.starts[seg][1] + geom.dirs[seg][1] * u,
    ];
    let r_f64 = offset_pt(p_cut, geom.right_n[seg], hw);
    let l_f64 = offset_pt(p_cut, geom.left_n[seg], hw);
    let (r_f32, l_f32) = (to_world_f32(r_f64, anchor)?, to_world_f32(l_f64, anchor)?);
    (r_f32 != l_f32).then_some(CutPoint {
        p_cut, r_f64, l_f64, r_f32, l_f32, r_idx: usize::MAX, l_idx: usize::MAX,
    })
}

fn emit_direct_run(
    run: &DirectRun,
    corner_opt: &[Option<CornerKind>],
    cuts: &mut [CutPoint],
    spec: HybridSpec,
    geom: RibbonGeom<'_>,
    out: &mut DirectOut<'_>,
) -> bool {
    let m = geom.dirs.len();
    let (closed, anchor, hw, cap, join) = (spec.closed, spec.anchor, spec.hw, spec.cap, spec.join);
    let n_pts = geom.clean.len();
    let (s0, sl) = (run.start_seg, (run.start_seg + run.len - 1) % m);
    let ext_n = |n: [f64; 2], d: [f64; 2], s: f64| {
        if cap == LineCap::Square { [n[0] + d[0] * s, n[1] + d[1] * s] } else { n }
    };

    if let Some(cid) = run.start_cut {
        let (r_idx, l_idx) = (out.verts.len(), out.verts.len() + 1);
        out.verts.push(cuts[cid].r_f32);
        out.verts.push(cuts[cid].l_f32);
        (cuts[cid].r_idx, cuts[cid].l_idx) = (r_idx, l_idx);
        (out.r_start[s0], out.l_start[s0]) = (r_idx, l_idx);
    } else {
        if closed || s0 != 0 {
            return false;
        }
        let p0 = geom.clean[0];
        let Some(rs0) = push_vert(out.verts, offset_pt(p0, ext_n(geom.right_n[0], geom.dirs[0], -1.0), hw), anchor) else { return false; };
        let Some(ls0) = push_vert(out.verts, offset_pt(p0, ext_n(geom.left_n[0], geom.dirs[0], -1.0), hw), anchor) else { return false; };
        (out.r_start[0], out.l_start[0]) = (rs0, ls0);
    }

    if let Some(cid) = run.end_cut {
        let (r_idx, l_idx) = (out.verts.len(), out.verts.len() + 1);
        out.verts.push(cuts[cid].r_f32);
        out.verts.push(cuts[cid].l_f32);
        (cuts[cid].r_idx, cuts[cid].l_idx) = (r_idx, l_idx);
        (out.r_end[sl], out.l_end[sl]) = (r_idx, l_idx);
    } else {
        if closed || sl + 1 != m {
            return false;
        }
        let pm = geom.clean[n_pts - 1];
        let Some(re1) = push_vert(out.verts, offset_pt(pm, ext_n(geom.right_n[sl], geom.dirs[sl], 1.0), hw), anchor) else { return false; };
        let Some(le1) = push_vert(out.verts, offset_pt(pm, ext_n(geom.left_n[sl], geom.dirs[sl], 1.0), hw), anchor) else { return false; };
        (out.r_end[sl], out.l_end[sl]) = (re1, le1);
    }

    for t in 1..run.len {
        let (prev, cur) = ((run.start_seg + t - 1) % m, (run.start_seg + t) % m);
        let p = geom.starts[cur];
        let Some(kind) = corner_opt[cur] else { return false; };
        match kind {
            CornerKind::Collinear => {
                let Some(rv) = push_vert(out.verts, offset_pt(p, geom.right_n[cur], hw), anchor) else { return false; };
                let Some(lv) = push_vert(out.verts, offset_pt(p, geom.left_n[cur], hw), anchor) else { return false; };
                (out.r_end[prev], out.r_start[cur]) = (rv, rv);
                (out.l_end[prev], out.l_start[cur]) = (lv, lv);
            }
            CornerKind::Turn { left_inner, inner, outer_miter, sweep, .. } => {
                let Some(iv) = push_vert(out.verts, inner, anchor) else { return false; };
                let (o_prev, o_cur) = if let Some(mpt) = outer_miter {
                    let Some(ov) = push_vert(out.verts, mpt, anchor) else { return false; };
                    (ov, ov)
                } else {
                    let (n_a, n_b) = if left_inner {
                        (geom.right_n[prev], geom.right_n[cur])
                    } else {
                        (geom.left_n[prev], geom.left_n[cur])
                    };
                    let Some(pair) = push_outer_pair(out.verts, p, n_a, n_b, hw, join, sweep, anchor) else { return false; };
                    pair
                };
                if left_inner {
                    (out.l_end[prev], out.l_start[cur]) = (iv, iv);
                    (out.r_end[prev], out.r_start[cur]) = (o_prev, o_cur);
                } else {
                    (out.r_end[prev], out.r_start[cur]) = (iv, iv);
                    (out.l_end[prev], out.l_start[cur]) = (o_prev, o_cur);
                }
            }
        }
    }

    let flat_cap = cap != LineCap::Round;
    for t in 0..run.len {
        let s = (run.start_seg + t) % m;
        let (r0, r1, l1, l0) = (out.r_start[s], out.r_end[s], out.l_end[s], out.l_start[s]);
        let m1 = 0b010 | if t == 0 && run.start_cut.is_none() && flat_cap { 0b001 } else { 0 };
        let m2 = 0b010 | if t + 1 == run.len && run.end_cut.is_none() && flat_cap { 0b001 } else { 0 };
        if !push_tri_checked(out.verts, out.tris, l0, r0, r1, m1)
            || !push_tri_checked(out.verts, out.tris, r1, l1, l0, m2)
        {
            return false;
        }
    }

    out.arc_verts.clear();
    for t in 1..run.len {
        let (prev, cur) = ((run.start_seg + t - 1) % m, (run.start_seg + t) % m);
        if let Some(CornerKind::Turn { left_inner, outer_miter: None, sweep, .. }) = corner_opt[cur] {
            let (u_start, m_in, first_v, last_v) = if left_inner {
                (geom.right_n[prev], out.l_end[prev], out.r_end[prev], out.r_start[cur])
            } else {
                (geom.left_n[cur], out.r_end[prev], out.l_start[cur], out.l_end[prev])
            };
            if emit_join_arc(
                geom.starts[cur], u_start, sweep, hw, join, m_in, first_v, last_v, anchor,
                out.verts, out.tris, out.arc_verts,
            ).is_none() {
                return false;
            }
        }
    }

    if run.start_cut.is_none() && cap == LineCap::Round
        && !emit_cap_arc(
            geom.clean[0], geom.left_n[0], hw, out.l_start[0], out.r_start[0],
            anchor, out.verts, out.tris, out.arc_verts,
        )
    {
        return false;
    }
    if run.end_cut.is_none() && cap == LineCap::Round
        && !emit_cap_arc(
            geom.clean[n_pts - 1], geom.right_n[sl], hw, out.r_end[sl], out.l_end[sl],
            anchor, out.verts, out.tris, out.arc_verts,
        )
    {
        return false;
    }
    true
}

fn append_patch_contours(
    pr: &PatchRun,
    cuts: &[CutPoint],
    spec: HybridSpec,
    geom: RibbonGeom<'_>,
    patch_pts: &mut Vec<[f64; 2]>,
    raw: &mut ContourPool<[f64; 2]>,
) {
    let m = geom.dirs.len();
    patch_pts.clear();
    patch_pts.reserve(pr.bad_len + 3);
    if let Some(cid) = pr.start_cut {
        patch_pts.push(cuts[cid].p_cut);
    }
    for step in 0..pr.bad_len {
        patch_pts.push(geom.starts[(pr.first_bad + step) % m]);
    }
    patch_pts.push(geom.seg_end(spec.closed, m, (pr.first_bad + pr.bad_len - 1) % m));
    if let Some(cid) = pr.end_cut {
        patch_pts.push(cuts[cid].p_cut);
    }

    let start_cap = if pr.start_cut.is_some() { LineCap::Butt } else { spec.cap };
    let end_cap = if pr.end_cut.is_some() { LineCap::Butt } else { spec.cap };
    let start_rl = pr.start_cut.map(|cid| (cuts[cid].r_f64, cuts[cid].l_f64));
    let end_rl = pr.end_cut.map(|cid| (cuts[cid].r_f64, cuts[cid].l_f64));
    expand_piece_contours_capped_into(
        patch_pts, false, [1.0, 0.0], spec.hw, start_cap, end_cap, start_rl, end_rl, spec.join,
        spec.miter_limit, raw,
    );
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
    bal: &mut FxHashMap<EdgeKey, i32>,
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
    anchor: [f64; 2],
    hybrid: &mut HybridScratch,
    verts: &mut Vec<[f32; 2]>,
    tris: &mut Vec<([usize; 3], u32)>,
) -> bool {
    let raw = hybrid.raw.as_slice();
    let expected_cuts = hybrid.expected_cuts.as_slice();
    let patch_verts = &mut hybrid.patch_verts;
    let patch_tris = &mut hybrid.patch_tris;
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

    let edge_bal = &mut hybrid.edge_bal;
    edge_bal.clear();
    edge_bal.reserve(patch_tris.len() * 2 + expected_cuts.len());
    for &([a, b, c], mask) in patch_tris.iter() {
        for (u, v, bit) in [(a, b, 0b001u32), (b, c, 0b010), (c, a, 0b100)] {
            if (mask & bit) == 0
                && !add_edge_balance(edge_bal, pt_key(patch_verts[u]), pt_key(patch_verts[v]))
            {
                return false;
            }
        }
    }
    for ec in expected_cuts {
        if !add_edge_balance(edge_bal, pt_key(ec.v_pos), pt_key(ec.u_pos)) {
            return false;
        }
    }
    if edge_bal.values().any(|&bal| bal != 0) {
        return false;
    }

    let remap = &mut hybrid.remap;
    remap.clear();
    remap.reserve(patch_verts.len());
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
            let next_idx = verts.len();
            verts.push(pv);
            next_idx
        });
        remap.push(idx);
    }

    tris.reserve(patch_tris.len());
    for &([a, b, c], mask) in patch_tris.iter() {
        tris.push(([remap[a], remap[b], remap[c]], mask));
    }
    true
}

#[cfg(test)]
mod scratch_tests {
    use super::super::ribbon::{ACTIVE_TRIM_PTS, stroke_scratch_bytes};
    use super::{HybridScratch, LineCap, LineJoin};
    use crate::{StrokeStyle, clear_stroke_scratch, expand_stroke, trim_stroke_scratch};

    #[test]
    fn hybrid_scratch_trims_and_clears_all_buffers() {
        let mut h = HybridScratch::new();
        assert_eq!(h.heap_bytes(), 0);

        let warm = ACTIVE_TRIM_PTS;
        h.corner_opt.reserve_exact(warm);
        h.prefix.reserve_exact(warm + 1);
        h.cover.reserve_exact(warm + 1);
        h.raw.push_ring().extend_from_slice(&[[0.0, 0.0]; 4]);
        h.raw.push_ring().resize(warm + 1, [1.0, 1.0]);
        let (warm_ptr, warm_cap) = (h.raw.as_slice()[0].as_ptr(), h.raw.as_slice()[0].capacity());
        h.edge_bal.insert(((0, 0), (1, 0)), 1);
        h.remap.reserve_exact(16);
        let before_trim = h.heap_bytes();
        assert!(before_trim > 0);

        h.trim_to(ACTIVE_TRIM_PTS, 4_096, 6_144);
        assert!(h.prefix.capacity() >= warm + 1);
        assert!(h.cover.capacity() >= warm + 1);
        assert!(h.raw.is_empty());
        assert!(h.edge_bal.is_empty());
        assert!(h.heap_bytes() < before_trim);
        let reused = h.raw.push_ring();
        assert!(reused.is_empty());
        assert!(std::ptr::eq(reused.as_ptr(), warm_ptr));
        assert_eq!(reused.capacity(), warm_cap);
        assert!(h.raw.heap_bytes() >= warm_cap * std::mem::size_of::<[f64; 2]>());

        h.prefix.reserve_exact(warm + 2);
        h.cover.reserve_exact(warm + 2);
        h.patch_verts.reserve_exact(4_097);
        h.patch_tris.reserve_exact(6_145);
        h.remap.reserve_exact(4_097);
        h.edge_bal.reserve(6_145 * 2);
        for _ in 0..17 {
            h.raw.push_ring();
        }
        h.trim_to(ACTIVE_TRIM_PTS, 4_096, 6_144);
        assert_eq!(h.prefix.capacity(), 0);
        assert_eq!(h.cover.capacity(), 0);
        assert_eq!(h.patch_verts.capacity(), 0);
        assert_eq!(h.patch_tris.capacity(), 0);
        assert_eq!(h.remap.capacity(), 0);
        assert_eq!(h.edge_bal.capacity(), 0);
        assert_eq!(h.raw.capacity(), 0);
        assert_eq!(h.raw.heap_bytes(), 0);
        assert!(h.heap_bytes() > 0);

        h.raw.push_ring().push([2.0, 3.0]);
        h.trim_to(0, 0, 0);
        assert_eq!(h.heap_bytes(), 0);

        h.raw.push_ring().push([2.0, 3.0]);
        h.clear_all();
        assert_eq!(h.heap_bytes(), 0);
    }

    #[test]
    fn stroke_scratch_trim_and_clear_cover_hybrid_path() {
        clear_stroke_scratch();
        assert_eq!(stroke_scratch_bytes(), 0);

        let n = 2_048usize;
        let mut pts: Vec<[f32; 2]> = (0..n)
            .map(|i| {
                let a = std::f32::consts::TAU * (i as f32) / (n as f32);
                [326.0 + 200.0 * a.cos(), 344.0 + 200.0 * a.sin()]
            })
            .collect();
        pts[0][0] += 20.0;
        let style = StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Miter);
        let (verts, tris) = expand_stroke(&pts, true, 2.66, &style);
        assert!(!verts.is_empty() && !tris.is_empty());

        let peak = stroke_scratch_bytes();
        assert!(peak > 0);
        trim_stroke_scratch();
        let trimmed = stroke_scratch_bytes();
        assert!(trimmed < peak, "hybrid scratch must shrink on trim ({peak} -> {trimmed})");
        clear_stroke_scratch();
        assert_eq!(stroke_scratch_bytes(), 0);
    }
}
