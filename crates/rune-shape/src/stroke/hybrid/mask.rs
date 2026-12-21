//! Corner/segment classification, bounded tubular proximity detection, and local patch-mask
//! expansion for [`super::try_expand_hybrid_ribbon`].

use std::f64::consts::PI;

use rune_core::sort::small_sort_unstable_by;

use super::super::joins::offset_pt;
use super::super::ribbon::{
    CornerKind, classify_corner, corner_end_u, corner_start_u, to_world_f32,
};
use super::super::simple::{point_seg_dist2, segments_touch_or_cross};
use super::super::{GEOM_EPS, LineCap};
use super::{
    HybridScratch, HybridSpec, MAX_SINGLE_PATCH_SEGS, MAX_TOTAL_PATCH_SEGS, MIN_MARGIN_SEGS,
    RibbonGeom,
};

pub(super) fn classify_segments(geom: RibbonGeom<'_>, spec: HybridSpec, hybrid: &mut HybridScratch) {
    let m = geom.dirs.len();
    let (closed, anchor, hw, cap) = (spec.closed, spec.anchor, spec.hw, spec.cap);
    let corner_opt = &mut hybrid.corner_opt;
    corner_opt.clear();
    corner_opt.resize(m, Some(CornerKind::Collinear));
    for i in (if closed { 0 } else { 1 })..m {
        let prev = if i == 0 { m - 1 } else { i - 1 };
        corner_opt[i] = classify_corner(
            geom.starts[i],
            geom.dirs[prev],
            geom.dirs[i],
            geom.left_n[prev],
            geom.left_n[i],
            geom.right_n[prev],
            geom.right_n[i],
            geom.lens[prev].min(geom.lens[i]),
            hw,
            spec.join,
            spec.miter_limit,
        );
    }

    let seg_ok = &mut hybrid.seg_ok;
    let cut_u = &mut hybrid.cut_u;
    seg_ok.clear();
    seg_ok.resize(m, false);
    cut_u.clear();
    cut_u.resize(m, None);
    for s in 0..m {
        let len = geom.lens[s];
        let (u_r0, u_l0) = if !closed && s == 0 {
            let ext = if cap == LineCap::Square { -hw } else { 0.0 };
            (ext, ext)
        } else {
            let Some(c0) = corner_opt[s] else {
                continue;
            };
            corner_start_u(c0)
        };
        let (u_r1, u_l1) = if !closed && s + 1 == m {
            let ext = if cap == LineCap::Square { len + hw } else { len };
            (ext, ext)
        } else {
            let Some(c1) = corner_opt[if s + 1 == m { 0 } else { s + 1 }] else {
                continue;
            };
            corner_end_u(c1, len)
        };
        let min_gap = (len * 1e-3).max(GEOM_EPS);
        if u_r1 - u_r0 <= min_gap || u_l1 - u_l0 <= min_gap {
            continue;
        }
        seg_ok[s] = true;
        let (u_lo, u_hi) = (u_r0.max(u_l0), u_r1.min(u_l1));
        if u_hi - u_lo > 2.0 * min_gap {
            let u = 0.5 * (u_lo + u_hi);
            let p_cut = [
                geom.starts[s][0] + geom.dirs[s][0] * u,
                geom.starts[s][1] + geom.dirs[s][1] * u,
            ];
            let rw = to_world_f32(offset_pt(p_cut, geom.right_n[s], hw), anchor);
            let lw = to_world_f32(offset_pt(p_cut, geom.left_n[s], hw), anchor);
            if let (Some(r), Some(l)) = (rw, lw)
                && r != l
            {
                cut_u[s] = Some(u);
            }
        }
    }
}

/// Marks non-adjacent segments whose expanded tubular ribbons (or miter tips) approach closely
/// enough to self-overlap, catching subdivided narrow spikes and locally rounded hairpins where
/// every individual corner passed `classify_corner` (`failed_seg == None`).
///
/// Uses an axis-adaptive 1D sweep over `(hw + 1e-3)`-padded segment AABBs with a hard `O(m)` probe
/// budget (`m * 64 + 512`). Whenever a pair `(i, j)` overlaps within `MAX_SINGLE_PATCH_SEGS`, the
/// shorter connecting span (or both open ends when `endpoints_overlap`) is bridged into `seg_ok`
/// so both segments are triangulated together inside one local patch. Returns `false` (fail closed
/// to full planar arrangement) on non-finite bounds, probe-budget overflow, or global crossings
/// separated by more than `MAX_SINGLE_PATCH_SEGS`.
pub(super) fn mark_overlapping_segments(
    geom: RibbonGeom<'_>,
    closed: bool,
    hw: f64,
    endpoints_overlap: bool,
    hybrid: &mut HybridScratch,
) -> bool {
    let corner_opt = hybrid.corner_opt.as_slice();
    let seg_ok = hybrid.seg_ok.as_mut_slice();
    let m = seg_ok.len();
    if m < if closed { 4 } else { 3 } {
        return true;
    }
    if !hw.is_finite() || hw <= 0.0 {
        return false;
    }

    let prefix = &mut hybrid.prefix;
    prefix.clear();
    prefix.reserve(m + 1);
    prefix.push(0.0f64);
    let mut total_len = 0.0f64;
    for &l in geom.lens {
        total_len += l;
        prefix.push(total_len);
    }
    if !total_len.is_finite() {
        return false;
    }

    let pad = hw + 1e-3;
    let boxes = &mut hybrid.boxes;
    boxes.clear();
    boxes.reserve(m);
    let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
    let mut sums = [0.0f64; 2];
    for s in 0..m {
        let (a, b) = (geom.starts[s], geom.seg_end(closed, m, s));
        let (mut x0, mut x1) = (a[0].min(b[0]), a[0].max(b[0]));
        let (mut y0, mut y1) = (a[1].min(b[1]), a[1].max(b[1]));
        if let Some(mpt) = outer_miter_of(corner_opt[s]) {
            x0 = x0.min(mpt[0]);
            x1 = x1.max(mpt[0]);
            y0 = y0.min(mpt[1]);
            y1 = y1.max(mpt[1]);
        }
        let bb = [x0 - pad, x1 + pad, y0 - pad, y1 + pad];
        if !bb.iter().all(|v| v.is_finite()) {
            return false;
        }
        min_x = min_x.min(bb[0]);
        max_x = max_x.max(bb[1]);
        min_y = min_y.min(bb[2]);
        max_y = max_y.max(bb[3]);
        sums[0] += bb[1] - bb[0];
        sums[1] += bb[3] - bb[2];
        boxes.push(bb);
    }

    let use_y = sums[1] * (max_x - min_x).max(1e-6) < sums[0] * (max_y - min_y).max(1e-6);
    let (pri_lo, pri_hi, sec_lo, sec_hi) = if use_y { (2, 3, 0, 1) } else { (0, 1, 2, 3) };
    let order = &mut hybrid.order;
    order.clear();
    order.extend(0..m);
    small_sort_unstable_by(order, |&a, &b| {
        boxes[a][pri_lo].total_cmp(&boxes[b][pri_lo]).then_with(|| a.cmp(&b)).is_lt()
    });

    let max_checks = m.saturating_mul(64).saturating_add(512);
    let mut checks = 0usize;
    let pi_hw = PI * hw;
    let far_thresh2 = (2.0 * hw + 2e-3) * (2.0 * hw + 2e-3);
    let miter_thresh2 = (hw + 2e-3) * (hw + 2e-3);
    let cover = &mut hybrid.cover;
    cover.clear();
    cover.resize(m + 1, 0);
    let mut any_covered = false;

    for k1 in 0..m {
        let idx1 = order[k1];
        let b1 = boxes[idx1];
        for &idx2 in &order[k1 + 1..] {
            let b2 = boxes[idx2];
            if b2[pri_lo] > b1[pri_hi] {
                break;
            }
            checks += 1;
            if checks > max_checks {
                return false;
            }
            if b2[sec_lo] > b1[sec_hi] || b1[sec_lo] > b2[sec_hi] {
                continue;
            }
            let (i, j) = if idx1 < idx2 { (idx1, idx2) } else { (idx2, idx1) };
            if j == i + 1 || (closed && i == 0 && j == m - 1) {
                continue;
            }

            let fwd = (prefix[j] - prefix[i + 1]).max(0.0);
            let gap = if closed {
                let wrap = ((total_len - prefix[j + 1]) + prefix[i]).max(0.0);
                fwd.min(wrap)
            } else {
                fwd
            };
            let far = gap >= pi_hw;
            let thresh2 = if far {
                far_thresh2
            } else {
                // Smooth curves with radius R >= hw satisfy chord >= 2 * hw * sin(gap / (2 * hw));
                // 1.96 leaves 2% headroom so tight-but-clean curves never false-trigger.
                let t = 1.96 * hw * (gap / (2.0 * hw)).sin();
                t * t
            };

            let (a_i, b_i) = (geom.starts[i], geom.seg_end(closed, m, i));
            let (a_j, b_j) = (geom.starts[j], geom.seg_end(closed, m, j));
            let mut hit = seg_seg_dist2(a_i, b_i, a_j, b_j) <= thresh2;
            if !hit && far {
                if let Some(mpt) = outer_miter_of(corner_opt[i])
                    && point_seg_dist2(mpt, a_j, b_j) <= miter_thresh2
                {
                    hit = true;
                } else if let Some(mpt) = outer_miter_of(corner_opt[j])
                    && point_seg_dist2(mpt, a_i, b_i) <= miter_thresh2
                {
                    hit = true;
                }
            }
            if !hit {
                continue;
            }

            let fwd_len = j - i + 1;
            let wrap_len = (i + 1) + (m - j);
            let use_wrap = (closed || endpoints_overlap) && wrap_len < fwd_len;
            let span_len = if use_wrap { wrap_len } else { fwd_len };
            if span_len > MAX_SINGLE_PATCH_SEGS {
                return false;
            }
            any_covered = true;
            if use_wrap {
                cover[j] += 1;
                cover[m] -= 1;
                cover[0] += 1;
                cover[i + 1] -= 1;
            } else {
                cover[i] += 1;
                cover[j + 1] -= 1;
            }
        }
    }

    if any_covered {
        let mut active = 0i64;
        for s in 0..m {
            active += cover[s];
            if active > 0 {
                seg_ok[s] = false;
            }
        }
    }
    true
}

#[derive(Clone, Copy)]
struct ExpandCfg {
    closed: bool,
    margin_dist: f64,
    aabb_pad2: f64,
    bad_seg: ([f64; 2], [f64; 2]),
}

pub(super) fn build_patch_mask(
    geom: RibbonGeom<'_>,
    closed: bool,
    hw: f64,
    pad_scale: f64,
    hybrid: &mut HybridScratch,
) -> Option<usize> {
    let seg_ok = hybrid.seg_ok.as_slice();
    let cut_u = hybrid.cut_u.as_slice();
    let m = seg_ok.len();
    let max_total = (m / 3).min(MAX_TOTAL_PATCH_SEGS);
    let raw_bad = seg_ok.iter().filter(|&&ok| !ok).count();
    if raw_bad == 0 || raw_bad > max_total {
        return None;
    }

    let in_patch = &mut hybrid.in_patch;
    in_patch.clear();
    in_patch.resize(m, false);
    let aabb_pad = hw * pad_scale.min(4.0) + 1e-3;
    let aabb_pad2 = aabb_pad * aabb_pad;
    let margin_dist = hw * 2.5;

    for s in 0..m {
        if seg_ok[s] {
            continue;
        }
        in_patch[s] = true;
        let cfg = ExpandCfg {
            closed,
            margin_dist,
            aabb_pad2,
            bad_seg: (geom.starts[s], geom.seg_end(closed, m, s)),
        };
        if !expand_patch_dir(geom, cfg, s, false, cut_u, in_patch)
            || !expand_patch_dir(geom, cfg, s, true, cut_u, in_patch)
        {
            return None;
        }
    }

    // Absorb 1-segment interior clean gaps and clean cut boundaries lacking a valid cut point.
    let mut changed = true;
    while changed {
        changed = false;
        for s in 0..m {
            if in_patch[s] {
                continue;
            }
            let prev_p = if s > 0 { in_patch[s - 1] } else { closed && in_patch[m - 1] };
            let next_p = if s + 1 < m { in_patch[s + 1] } else { closed && in_patch[0] };
            if (prev_p && next_p) || ((prev_p || next_p) && cut_u[s].is_none()) {
                in_patch[s] = true;
                changed = true;
            }
        }
    }

    let patch_segs = in_patch.iter().filter(|&&b| b).count();
    (patch_segs > 0 && patch_segs <= max_total && m - patch_segs >= 2).then_some(patch_segs)
}

fn expand_patch_dir(
    geom: RibbonGeom<'_>,
    cfg: ExpandCfg,
    start: usize,
    forward: bool,
    cut_u: &[Option<f64>],
    in_patch: &mut [bool],
) -> bool {
    let m = in_patch.len();
    let (mut dist, mut steps, mut cur) = (0.0f64, 0usize, start);
    while steps < MAX_SINGLE_PATCH_SEGS {
        let nxt = if forward {
            if !cfg.closed && cur + 1 == m {
                break;
            }
            if cur + 1 == m { 0 } else { cur + 1 }
        } else {
            if !cfg.closed && cur == 0 {
                break;
            }
            if cur == 0 { m - 1 } else { cur - 1 }
        };
        let nxt_a = geom.starts[nxt];
        let nxt_b = geom.seg_end(cfg.closed, m, nxt);
        let need = steps < MIN_MARGIN_SEGS
            || dist < cfg.margin_dist
            || cut_u[nxt].is_none()
            || seg_seg_dist2(nxt_a, nxt_b, cfg.bad_seg.0, cfg.bad_seg.1) <= cfg.aabb_pad2;
        if !need {
            break;
        }
        in_patch[nxt] = true;
        dist += geom.lens[nxt];
        steps += 1;
        cur = nxt;
    }
    steps < MAX_SINGLE_PATCH_SEGS
}

#[inline]
fn outer_miter_of(corner: Option<CornerKind>) -> Option<[f64; 2]> {
    match corner {
        Some(CornerKind::Turn { outer_miter, .. }) => outer_miter,
        _ => None,
    }
}

#[inline]
fn seg_seg_dist2(a1: [f64; 2], b1: [f64; 2], a2: [f64; 2], b2: [f64; 2]) -> f64 {
    if segments_touch_or_cross(a1, b1, a2, b2) {
        return 0.0;
    }
    point_seg_dist2(a1, a2, b2)
        .min(point_seg_dist2(b1, a2, b2))
        .min(point_seg_dist2(a2, a1, b1))
        .min(point_seg_dist2(b2, a1, b1))
}
