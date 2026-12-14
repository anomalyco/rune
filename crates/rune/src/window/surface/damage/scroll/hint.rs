//! O(1) scroll-delta probing and O(N) hinted vote-rect collection for [`super::plan_scroll`].
//!
//! Avoids full-stream `vote_axis` sorting and `changed_inner_inline` HashMap thrashing on clean
//! rigid scroll frames while preserving 100% exact validation inside `plan_scroll_for_delta`.

#![forbid(unsafe_code)]

use crate::render::{Instance, Kind};

use super::super::diff::{area_u64, bounds, intersect_rect, join};
use super::geom::{clamp_blit_dst, moved_by, safe_clip_rect};
use super::super::MANY;
use super::{
    MAX_DIRTY_PCT_DEN, MAX_DIRTY_PCT_NUM, MAX_SCROLL_INSTANCES, MIN_SCROLL_VOTES, ScrollPlan,
    is_scroll_voter,
};

const RESYNC_INITIAL: usize = 512;
const RESYNC_DIAG: usize = 64;
/// Cumulative lookahead probe cap across `collect_hinted_vote_rect` so long stationary prefixes
/// before scrolling content stay strictly O(N) instead of repeating 512-step searches per element.
const MAX_HINT_RESYNC_PROBES: usize = 1024;

/// Stratified non-aliasing probe index in `0..len` for `pk in 0..probes` (`probes <= len`).
///
/// Mixing a Murmur3 finalizer inside each stratum `[base, next_base)` breaks periodicity against
/// regular `R`-instance row layouts (e.g. `len = 160, probes = 32, R = 5`) so repeating row
/// backgrounds cannot align all probes onto slot `0 mod R`.
#[inline]
fn stratified_probe_index(pk: usize, len: usize, probes: usize) -> usize {
    let base = (pk * len) / probes;
    let next_base = ((pk + 1) * len) / probes;
    let width = next_base - base;
    if width <= 1 {
        return base;
    }
    let mut x = (pk as u32).wrapping_add(1);
    x = (x ^ (x >> 16)).wrapping_mul(0x85EB_CA6B);
    x = (x ^ (x >> 13)).wrapping_mul(0xC2B2_AE35);
    x ^= x >> 16;
    base + (x as usize % width)
}

#[inline]
fn axis_delta_if_moved(o: &Instance, n: &Instance, max_dx: f32, max_dy: f32) -> Option<(i32, i32)> {
    let (dx, dy) = (n.rect[0] - o.rect[0], n.rect[1] - o.rect[1]);
    if (dx == 0.0) == (dy == 0.0)
        || dx.fract() != 0.0
        || dy.fract() != 0.0
        || dx.abs() >= max_dx
        || dy.abs() >= max_dy
    {
        return None;
    }
    let (idx, idy) = (dx as i32, dy as i32);
    moved_by(n, o, idx, idy).then_some((idx, idy))
}

/// Result of the O(1) bounded-sample fast scroll delta probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum FastDeltaProbe {
    /// Dominant rigid axis-aligned scroll delta `(dx, dy)` detected.
    Delta { dx: i32, dy: i32, saw_vertical: bool },
    /// Stratified same-index voters split across competing non-zero rigid deltas whose non-dominant
    /// moving footprint already exceeds `MAX_DIRTY_PCT_NUM` (`45%`) of the viewport — no single
    /// rigid `ScrollBlit` can pass the dirty-area gate, so post-diff `vote_axis` can be skipped.
    BimodalRejected,
    /// No dominant delta detected by the O(1) probe.
    None,
}
/// Result of [`super::plan_scroll_hinted`], carrying early bimodal rejection alongside `None`.
pub(in super::super) enum HintedScrollOutcome {
    Planned(ScrollPlan),
    BimodalRejected,
    Rejected,
}

/// Optional pre-diff probe context forwarded into [`super::plan_scroll_with_context`] so
/// post-diff scroll planning never re-runs `plan_scroll_for_delta` on an already-rejected delta,
/// skips `Axis::Vertical` when the sampled probe saw only horizontal motion (`dy == 0`), and
/// bails before `vote_axis` when competing moving panes already exceed `MAX_DIRTY_PCT_NUM`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in super::super) struct ScrollPlanContext {
    pub tested_delta: Option<(i32, i32)>,
    pub skip_vertical: bool,
    pub bimodal_rejected: bool,
}

/// Checks whether the stratified same-index probe tally shows at least two distinct non-zero
/// rigid deltas whose voter bounding footprints each cover `>= MAX_DIRTY_PCT_NUM` (`45%`) of the
/// viewport. When true, whichever single delta `ScrollBlit` picks, the competing moving pane alone
/// dirties `>= 45%` of the viewport and guarantees rejection.
fn competing_deltas_exceed_dirty_cap(
    tally: &[(i32, i32, u32, Option<[u32; 4]>); 4],
    size: (u32, u32),
) -> bool {
    let viewport_area = u64::from(size.0).saturating_mul(u64::from(size.1));
    if viewport_area == 0 {
        return false;
    }
    let cap_lhs = viewport_area.saturating_mul(MAX_DIRTY_PCT_NUM);
    let mut significant = 0usize;
    let mut first_area = 0u64;
    let mut second_area = 0u64;
    for &(_, _, count, rect) in tally {
        if count >= MIN_SCROLL_VOTES
            && let Some(r) = rect
        {
            let a = area_u64(r);
            if a > first_area {
                second_area = first_area;
                first_area = a;
            } else if a > second_area {
                second_area = a;
            }
            significant += 1;
        }
    }
    significant >= 2 && second_area.saturating_mul(MAX_DIRTY_PCT_DEN) >= cap_lhs
}

/// O(1) bounded-sample probe classifying whether `old[prefix..old_end]` -> `new[prefix..new_end]`
/// has a dominant rigid scroll delta, a provably un-blittable bimodal split-velocity slide, or no
/// fast delta before running `changed_inner_inline` or `vote_axis`.
pub(in super::super) fn probe_fast_scroll_delta(
    old: &[Instance],
    new: &[Instance],
    prefix: usize,
    suffix: usize,
    size: (u32, u32),
) -> FastDeltaProbe {
    if size.0 < 64
        || size.1 < 64
        || old.len().saturating_add(new.len()) > MAX_SCROLL_INSTANCES
    {
        return FastDeltaProbe::None;
    }
    let (old_mid, new_mid) = (&old[prefix..old.len() - suffix], &new[prefix..new.len() - suffix]);
    let min_len = old_mid.len().min(new_mid.len());
    if min_len < MIN_SCROLL_VOTES as usize {
        return FastDeltaProbe::None;
    }
    let (max_dx, max_dy) = (
        (size.0 as f32).min(i32::MAX as f32),
        (size.1 as f32).min(i32::MAX as f32),
    );
    // Score candidates by `(hits, Reverse(dist), dx, dy)` (matching `vote_axis`) using
    // non-aliasing evenly spread indices so repeating row backgrounds cannot alias onto a distant
    // delta with fewer matching probes than the real scroll shift.
    let mut best: Option<(u32, std::cmp::Reverse<u32>, i32, i32)> = None;
    let consider = |best: &mut Option<(u32, std::cmp::Reverse<u32>, i32, i32)>,
                    hits: u32,
                    dx: i32,
                    dy: i32| {
        if hits < MIN_SCROLL_VOTES {
            return;
        }
        let dist = dx.unsigned_abs().saturating_add(dy.unsigned_abs());
        let cand = (hits, std::cmp::Reverse(dist), dx, dy);
        if best.is_none_or(|cur| cand > cur) {
            *best = Some(cand);
        }
    };
    let mut tally = [(0i32, 0i32, 0u32, None::<[u32; 4]>); 4];
    let mut saw_vertical = false;
    let samples = min_len.min(32);
    for k in 0..samples {
        let idx = stratified_probe_index(k, min_len, samples);
        let (o, n) = (&old_mid[idx], &new_mid[idx]);
        if !is_scroll_voter(o) || !is_scroll_voter(n) {
            continue;
        }
        let Some((dx, dy)) = axis_delta_if_moved(o, n, max_dx, max_dy) else {
            continue;
        };
        if dy != 0 {
            saw_vertical = true;
        }
        let nb = bounds(n, size);
        for slot in &mut tally {
            if slot.2 == 0 || (slot.0 == dx && slot.1 == dy) {
                slot.0 = dx;
                slot.1 = dy;
                if let Some(r) = nb {
                    slot.3 = Some(slot.3.map_or(r, |prev| join(prev, r)));
                }
                slot.2 += 1;
                break;
            }
        }
    }
    if competing_deltas_exceed_dirty_cap(&tally, size) {
        return FastDeltaProbe::BimodalRejected;
    }
    for &(dx, dy, count, _) in &tally {
        consider(&mut best, count, dx, dy);
    }
    if best.is_some_and(|(hits, _, _, _)| hits.saturating_mul(8) >= (samples as u32).saturating_mul(7)) {
        return best.map_or(FastDeltaProbe::None, |(_, _, dx, dy)| FastDeltaProbe::Delta {
            dx,
            dy,
            saw_vertical: saw_vertical || dy != 0,
        });
    }
    let probes = new_mid.len().min(32);
    let mut tested = [(0isize, 0i32, 0i32); 24];
    let mut tested_len = 0usize;
    let last_new = new_mid.len() - 1;
    // Offset the three anchor bases by `+0, +1, +2` so periodic row strides dividing `len / 4`
    // (such as 32 rows × 5 instances = 160) still sample interior glyphs rather than only row rects.
    let anchor_bases = [
        new_mid.len() / 4,
        (new_mid.len() / 2 + 1).min(last_new),
        ((new_mid.len() * 3) / 4 + 2).min(last_new),
    ];
    for anchor_base in anchor_bases {
        let Some(nj) = (anchor_base..(anchor_base + 16).min(new_mid.len()))
            .find(|&j| is_scroll_voter(&new_mid[j]))
        else {
            continue;
        };
        let n = &new_mid[nj];
        let mut anchor_tested = 0usize;
        // Scan outward from `nj` so nearby virtual-list shifts are scored before distant repeats.
        for step_d in 1..=128usize {
            if anchor_tested >= 8 || tested_len >= tested.len() {
                break;
            }
            let candidates = [
                (nj + step_d < old_mid.len()).then_some(nj + step_d),
                nj.checked_sub(step_d).filter(|&oi| oi < old_mid.len()),
            ];
            for oi in candidates.into_iter().flatten() {
                if anchor_tested >= 8 || tested_len >= tested.len() {
                    break;
                }
                let o = &old_mid[oi];
                if o.rect[2] != n.rect[2]
                    || o.rect[3] != n.rect[3]
                    || o.params != n.params
                    || o.uv != n.uv
                    || o.fill != n.fill
                    || !is_scroll_voter(o)
                {
                    continue;
                }
                let Some((dx, dy)) = axis_delta_if_moved(o, n, max_dx, max_dy) else {
                    continue;
                };
                if dy != 0 {
                    saw_vertical = true;
                }
                let shift = oi as isize - nj as isize;
                if tested[..tested_len].contains(&(shift, dx, dy)) {
                    continue;
                }
                tested[tested_len] = (shift, dx, dy);
                tested_len += 1;
                anchor_tested += 1;
                let mut hits = 0u32;
                for pk in 0..probes {
                    let pj = stratified_probe_index(pk, new_mid.len(), probes);
                    let pi = pj as isize + shift;
                    if pi < 0 || pi as usize >= old_mid.len() {
                        continue;
                    }
                    if is_scroll_voter(&new_mid[pj])
                        && moved_by(&new_mid[pj], &old_mid[pi as usize], dx, dy)
                    {
                        hits += 1;
                    }
                }
                consider(&mut best, hits, dx, dy);
                if best.is_some_and(|(h, _, _, _)| {
                    h.saturating_mul(8) >= (probes as u32).saturating_mul(7)
                }) {
                    return best.map_or(FastDeltaProbe::None, |(_, _, bdx, bdy)| {
                        FastDeltaProbe::Delta {
                            dx: bdx,
                            dy: bdy,
                            saw_vertical: saw_vertical || bdy != 0,
                        }
                    });
                }
            }
        }
    }
    best.map_or(FastDeltaProbe::None, |(_, _, dx, dy)| FastDeltaProbe::Delta {
        dx,
        dy,
        saw_vertical: saw_vertical || dy != 0,
    })
}

/// O(1) bounded-sample probe returning the dominant axis-aligned integer scroll delta `(dx, dy)`
/// across `old[prefix..old_end]` -> `new[prefix..new_end]`, if any.
#[cfg(test)]
pub(in super::super) fn detect_fast_scroll_delta(
    old: &[Instance],
    new: &[Instance],
    prefix: usize,
    suffix: usize,
    size: (u32, u32),
) -> Option<(i32, i32)> {
    match probe_fast_scroll_delta(old, new, prefix, suffix, size) {
        FastDeltaProbe::Delta { dx, dy, .. } => Some((dx, dy)),
        FastDeltaProbe::BimodalRejected | FastDeltaProbe::None => None,
    }
}

/// Outcome of [`collect_hinted_vote_rect`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HintedVoteRect {
    /// Valid hinted vote rect covering at least `MIN_SCROLL_VOTES` matching voters.
    Matched([u32; 4]),
    /// The linear scan observed competing moving voters at a different delta whose combined
    /// bounding footprint already covers `>= MAX_DIRTY_PCT_NUM` (`45%`) of the viewport alongside
    /// the hinted delta, proving no single rigid `ScrollBlit` can succeed.
    BimodalRejected,
    /// Insufficient voters matched `(dx, dy)` without proving bimodal rejection.
    None,
}

/// Computes the exact `vote_rect` for a hinted integer scroll delta `(dx, dy)` in one linear
/// two-pointer pass over `[prefix..end)`, avoiding `vote_axis`'s sort + hash map on clean scrolls,
/// while tracking competing moving voters to detect bimodal split-velocity slides early.
pub(super) fn collect_hinted_vote_rect(
    old: &[Instance],
    new: &[Instance],
    prefix: usize,
    suffix: usize,
    dx: i32,
    dy: i32,
    size: (u32, u32),
) -> HintedVoteRect {
    let (old_end, new_end) = (old.len() - suffix, new.len() - suffix);
    let (mut oi, mut nj) = (prefix, prefix);
    let mut acc: Option<[u32; 4]> = None;
    let mut votes = 0u32;
    let mut competing_acc: Option<[u32; 4]> = None;
    let mut competing_votes = 0u32;
    let mut competing_delta: Option<(i32, i32)> = None;
    let mut remaining_probes = MAX_HINT_RESYNC_PROBES;
    let (max_dx, max_dy) = (
        (size.0 as f32).min(i32::MAX as f32),
        (size.1 as f32).min(i32::MAX as f32),
    );
    let shifted_voter = |o: &Instance, n: &Instance| {
        is_scroll_voter(o) && is_scroll_voter(n) && moved_by(n, o, dx, dy)
    };
    let mut note_competing = |o: &Instance, n: &Instance| {
        if !is_scroll_voter(o) || !is_scroll_voter(n) {
            return;
        }
        let Some((cdx, cdy)) = axis_delta_if_moved(o, n, max_dx, max_dy) else {
            return;
        };
        if (cdx, cdy) == (dx, dy) {
            return;
        }
        match competing_delta {
            None => competing_delta = Some((cdx, cdy)),
            Some(prev) if prev != (cdx, cdy) => return,
            Some(_) => {}
        }
        if let Some(nb) = bounds(n, size) {
            competing_acc = Some(competing_acc.map_or(nb, |a| join(a, nb)));
            competing_votes += 1;
        }
    };
    while oi < old_end && nj < new_end {
        if shifted_voter(&old[oi], &new[nj]) {
            if let Some(nb) = bounds(&new[nj], size)
                && let Some(sc) = safe_clip_rect(&old[oi], &new[nj], dx, dy, size)
                && let Some(clipped) = intersect_rect(nb, sc)
                && let Some(r) = clamp_blit_dst(clipped, dx, dy, size)
            {
                acc = Some(acc.map_or(r, |a| join(a, r)));
                votes += 1;
            }
            oi += 1;
            nj += 1;
            continue;
        }
        note_competing(&old[oi], &new[nj]);
        if remaining_probes == 0 {
            if votes == 0 && competing_votes < MIN_SCROLL_VOTES {
                return HintedVoteRect::None;
            }
            oi += 1;
            nj += 1;
            continue;
        }
        let win = if votes == 0 { RESYNC_INITIAL } else { 32 };
        let mut next = None;
        for d in 1..=win {
            if remaining_probes == 0 {
                break;
            }
            if d <= RESYNC_DIAG && oi + d < old_end && nj + d < new_end {
                remaining_probes -= 1;
                if shifted_voter(&old[oi + d], &new[nj + d]) {
                    next = Some((oi + d, nj + d));
                    break;
                }
                if remaining_probes == 0 {
                    break;
                }
            }
            if oi + d < old_end {
                remaining_probes -= 1;
                if shifted_voter(&old[oi + d], &new[nj]) {
                    next = Some((oi + d, nj));
                    break;
                }
                if remaining_probes == 0 {
                    break;
                }
            }
            if nj + d < new_end {
                remaining_probes -= 1;
                if shifted_voter(&old[oi], &new[nj + d]) {
                    next = Some((oi, nj + d));
                    break;
                }
            }
        }
        if let Some((no, nn)) = next {
            (oi, nj) = (no, nn);
        } else {
            oi += 1;
            nj += 1;
        }
    }
    let Some(rect) = acc else {
        return HintedVoteRect::None;
    };
    if votes < MIN_SCROLL_VOTES || rect[2] <= rect[0] || rect[3] <= rect[1] {
        return HintedVoteRect::None;
    }
    if competing_votes >= MIN_SCROLL_VOTES
        && let Some(comp) = competing_acc
    {
        let viewport_area = u64::from(size.0).saturating_mul(u64::from(size.1));
        if viewport_area > 0
            && area_u64(comp).saturating_mul(MAX_DIRTY_PCT_DEN)
                >= viewport_area.saturating_mul(MAX_DIRTY_PCT_NUM)
            && area_u64(rect).saturating_mul(MAX_DIRTY_PCT_DEN)
                >= viewport_area.saturating_mul(MAX_DIRTY_PCT_NUM)
        {
            return HintedVoteRect::BimodalRejected;
        }
    }
    HintedVoteRect::Matched(rect)
}

/// Zero-allocation, pairwise-disjoint `8×8` cell lower bound on the partial-damage pixel area
/// covered by scrolling primitives inside `dst` (excluding layer markers, large potentially
/// `flat_rect`-stripped backgrounds, and full-span axis-invariant rects).
fn partial_coverage_lower_bound(
    new_mid: &[Instance],
    dst: [u32; 4],
    dx: i32,
    dy: i32,
    size: (u32, u32),
) -> u64 {
    const GRID: usize = 8;
    if size.0 == 0 || size.1 == 0 {
        return 0;
    }
    let dst_area = area_u64(dst);
    let mut cells: [Option<[u32; 4]>; GRID * GRID] = [None; GRID * GRID];
    let (w, h) = (u64::from(size.0), u64::from(size.1));
    for inst in new_mid {
        let Some(kind) = inst.kind() else { continue };
        if matches!(kind, Kind::Layer | Kind::LayerEnd) {
            continue;
        }
        let Some(b) = bounds(inst, size) else { continue };
        let Some(in_d) = intersect_rect(b, dst) else { continue };
        if kind == Kind::Rect {
            let full_span = (dy != 0 && b[1] <= dst[1] && b[3] >= dst[3])
                || (dx != 0 && b[0] <= dst[0] && b[2] >= dst[2]);
            if full_span || area_u64(in_d).saturating_mul(2) >= dst_area {
                continue;
            }
        }
        let bx0 = ((u64::from(in_d[0]) * GRID as u64) / w).min((GRID - 1) as u64) as usize;
        let bx1 = (((u64::from(in_d[2] - 1) * GRID as u64) / w) + 1).min((GRID - 1) as u64) as usize;
        let by0 = ((u64::from(in_d[1]) * GRID as u64) / h).min((GRID - 1) as u64) as usize;
        let by1 = (((u64::from(in_d[3] - 1) * GRID as u64) / h) + 1).min((GRID - 1) as u64) as usize;
        for by in by0..=by1 {
            let cy0 = ((by as u64 * h) / GRID as u64) as u32;
            let cy1 = (((by + 1) as u64 * h) / GRID as u64) as u32;
            for bx in bx0..=bx1 {
                let cx0 = ((bx as u64 * w) / GRID as u64) as u32;
                let cx1 = (((bx + 1) as u64 * w) / GRID as u64) as u32;
                if let Some(piece) = intersect_rect(in_d, [cx0, cy0, cx1, cy1]) {
                    let slot = &mut cells[by * GRID + bx];
                    *slot = Some(slot.map_or(piece, |prev| join(prev, piece)));
                }
            }
        }
    }
    cells.into_iter().flatten().map(area_u64).sum()
}

/// Whether a pre-diff hinted [`ScrollPlan`] (with zero suffix opaque occluders) is provably
/// cheaper than `classify_changed_from_inline` (matching `scroll_beats_area`), either on `> MANY`
/// shifted matches or an active runtime scroll moving `> 20%` of the viewport with narrow dirty strips.
#[inline]
pub(in super::super) fn should_fast_accept_scroll(
    sp: &ScrollPlan,
    new_mid: &[Instance],
    dx: i32,
    dy: i32,
    size: (u32, u32),
    scrolling_hint: bool,
) -> bool {
    let dst = [
        sp.blit.dst_x,
        sp.blit.dst_y,
        sp.blit.dst_x + sp.blit.width,
        sp.blit.dst_y + sp.blit.height,
    ];
    let dst_area = u64::from(sp.blit.width).saturating_mul(u64::from(sp.blit.height));
    let dirty_area: u64 = sp
        .draw
        .iter()
        .map(|&[_, _, w, h]| u64::from(w).saturating_mul(u64::from(h)))
        .sum();
    let viewport_area = u64::from(size.0).saturating_mul(u64::from(size.1));
    if sp.shifted_matches <= MANY
        && (!scrolling_hint
            || sp.shifted_matches < 64
            || dst_area.saturating_mul(5) <= viewport_area
            || dirty_area.saturating_mul(2) >= dst_area)
    {
        return false;
    }
    let covered = partial_coverage_lower_bound(new_mid, dst, dx, dy, size);
    covered > dirty_area
        && (dirty_area.saturating_mul(2) < covered || covered.saturating_mul(5) > viewport_area)
}

/// Whether `now` covers enough of `size` (`InlineArea::All | Many`, or `InlineArea::Rects`
/// totaling at least `MIN_BLIT_PCT_NUM / MIN_BLIT_PCT_DEN` of the viewport) to warrant trying
/// [`super::plan_scroll_with_context`]. Skips tiny hover/caret partial updates (`< 16.7%`) in `O(1)`.
#[inline]
pub(in super::super) fn worth_trying_scroll(now: &super::super::InlineArea, size: (u32, u32)) -> bool {
    match now {
        super::super::InlineArea::All | super::super::InlineArea::Many => true,
        super::super::InlineArea::Rects(r) => {
            let viewport_area = u64::from(size.0).saturating_mul(u64::from(size.1));
            let rect_area: u64 = r.iter().map(|&x| area_u64(x)).sum();
            viewport_area > 0
                && rect_area.saturating_mul(super::MIN_BLIT_PCT_DEN)
                    >= viewport_area.saturating_mul(super::MIN_BLIT_PCT_NUM)
        }
    }
}

/// Whether a validated [`ScrollPlan`] beats `now`: always true when normal diffing fell back to a
/// whole frame (`All | Many`), and for `InlineArea::Rects` whenever the scroll blit's dirty strip
/// area is less than half of the non-scroll dirty area OR the non-scroll dirty area exceeds the
/// `20%` `MobileTbdr` retained-damage threshold.
#[inline]
pub(in super::super) fn prefer_scroll_over_area(
    now: &super::super::InlineArea,
    sp: &ScrollPlan,
    size: (u32, u32),
) -> bool {
    match now {
        super::super::InlineArea::All | super::super::InlineArea::Many => true,
        super::super::InlineArea::Rects(existing) => {
            let existing_rect_area: u64 = existing.iter().map(|&x| area_u64(x)).sum();
            let sp_dirty_area: u64 = sp
                .draw
                .iter()
                .map(|&[_, _, w, h]| u64::from(w).saturating_mul(u64::from(h)))
                .sum();
            let viewport_area = u64::from(size.0).saturating_mul(u64::from(size.1));
            sp_dirty_area.saturating_mul(2) < existing_rect_area
                || existing_rect_area.saturating_mul(5) > viewport_area
        }
    }
}
