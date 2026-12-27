//! O(1) scroll-delta probing and O(N) hinted vote-rect collection for [`super::plan_scroll`].
//!
//! Avoids full-stream `vote_axis` sorting and `changed_inner_inline` HashMap thrashing on clean
//! rigid scroll frames while preserving 100% exact validation inside `plan_scroll_for_delta`.

#![forbid(unsafe_code)]

use crate::render::{Instance, Kind};

use super::super::diff::{area_u64, bounds, intersect_rect, join};
use super::geom::{Axis, clamp_blit_dst, moved_by, safe_clip_rect, validate_stream, vote_key};
use super::super::MANY;
use super::{MAX_SCROLL_INSTANCES, MIN_SCROLL_VOTES, ScrollPlan, is_scroll_voter};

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

#[inline]
fn is_fractional_axis_shift(o: &Instance, n: &Instance, max_dx: f32, max_dy: f32) -> bool {
    let (dx, dy) = (n.rect[0] - o.rect[0], n.rect[1] - o.rect[1]);
    if !dx.is_finite()
        || !dy.is_finite()
        || (dx == 0.0) == (dy == 0.0)
        || (dx.fract() == 0.0 && dy.fract() == 0.0)
        || dx.abs() >= max_dx
        || dy.abs() >= max_dy
    {
        return false;
    }
    o.rect[2] == n.rect[2]
        && o.rect[3] == n.rect[3]
        && o.params == n.params
        && o.uv == n.uv
        && o.fill == n.fill
}

/// Outcome of the `O(1)` stratified [`detect_fast_scroll_delta_probe`] scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum FastScrollDelta {
    /// No dominant axis-aligned rigid translation was detected.
    None,
    /// Dominant axis-aligned translation carries a fractional pixel shift (`dx.fract() != 0.0 ||
    /// dy.fract() != 0.0`), which cannot match `ScrollBlit`'s integer-pixel `vote_axis` pass.
    FractionalShift,
    /// Dominant integer axis-aligned rigid translation `(dx, dy)`.
    Integer(i32, i32),
}

/// Result of [`super::plan_scroll_hinted`], distinguishing a `(delta, vote_rect)` pair that was
/// actually evaluated and rejected by `plan_scroll_for_delta` from a pre-check or hinted
/// vote-rect collection that produced no candidate without running `plan_scroll_for_delta`.
#[doc(hidden)] pub enum HintedScrollOutcome {
    Planned(ScrollPlan),
    /// `plan_scroll_for_delta` ran on the hinted `(dx, dy)` with this `vote_rect` and returned `None`.
    RejectedAfterDelta([u32; 4]),
    /// Pre-check or hinted vote-rect collection failed before running `plan_scroll_for_delta`.
    NoCandidate,
}

/// Per-frame scroll-planning context shared between pre-diff and post-diff planning:
/// - deduplicates `(delta, vote_rect)` pairs already rejected by `plan_scroll_for_delta`,
/// - caches `validate_stream(old, size)` and `validate_stream(new, size)` across both passes, and
/// - optionally restricts `vote_axis` to a single axis when continuity pins the scroll direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct ScrollPlanContext {
    tested_deltas: [((i32, i32), [u32; 4]); 4],
    tested_len: u8,
    old_valid: Option<Option<(bool, bool)>>,
    new_valid: Option<Option<(bool, bool)>>,
    only_axis: Option<Axis>,
}

impl ScrollPlanContext {
    /// Returns `true` if `(delta, vote_rect)` has already been tested and rejected by
    /// `plan_scroll_for_delta`.
    #[inline]
    #[doc(hidden)] pub fn was_tested(&self, delta: (i32, i32), vote_rect: [u32; 4]) -> bool {
        self.tested_deltas[..usize::from(self.tested_len)].contains(&(delta, vote_rect))
    }

    /// Records `(delta, vote_rect)` as already tested and rejected by `plan_scroll_for_delta`
    /// (deduplicated, without overwriting earlier recorded entries).
    #[inline]
    #[doc(hidden)] pub fn record_tested(&mut self, delta: (i32, i32), vote_rect: [u32; 4]) {
        if self.was_tested(delta, vote_rect) {
            return;
        }
        let idx = usize::from(self.tested_len);
        if idx < self.tested_deltas.len() {
            self.tested_deltas[idx] = (delta, vote_rect);
            self.tested_len += 1;
        }
    }

    #[inline]
    pub(super) fn validate_old(&mut self, old: &[Instance], size: (u32, u32)) -> Option<(bool, bool)> {
        *self.old_valid.get_or_insert_with(|| validate_stream(old, size))
    }

    #[inline]
    pub(super) fn validate_new(&mut self, new: &[Instance], size: (u32, u32)) -> Option<(bool, bool)> {
        *self.new_valid.get_or_insert_with(|| validate_stream(new, size))
    }

    #[inline]
    pub(in super::super) fn is_invalid(&self) -> bool {
        self.old_valid == Some(None) || self.new_valid == Some(None)
    }

    #[inline]
    pub(in super::super) fn set_only_axis_from_delta(&mut self, dx: i32, dy: i32) {
        self.only_axis = match (dx != 0, dy != 0) {
            (false, true) => Some(Axis::Vertical),
            (true, false) => Some(Axis::Horizontal),
            _ => None,
        };
    }

    #[inline]
    pub(super) fn should_vote_axis(&self, axis: Axis) -> bool {
        self.only_axis.is_none_or(|only| only == axis)
    }
}

/// O(1) bounded-sample probe detecting a dominant axis-aligned integer scroll delta `(dx, dy)`
/// across `old[prefix..old_end]` -> `new[prefix..new_end]` before running `changed_inner_inline`
/// or `vote_axis`. Checks both same-index pairs and bounded-offset anchors (for virtualized lists).
#[doc(hidden)] pub fn detect_fast_scroll_delta(
    old: &[Instance],
    new: &[Instance],
    prefix: usize,
    suffix: usize,
    size: (u32, u32),
) -> Option<(i32, i32)> {
    match detect_fast_scroll_delta_probe(old, new, prefix, suffix, size) {
        FastScrollDelta::Integer(dx, dy) => Some((dx, dy)),
        FastScrollDelta::None | FastScrollDelta::FractionalShift => None,
    }
}

/// Like [`detect_fast_scroll_delta`], returning [`FastScrollDelta::FractionalShift`] when sampled
/// voters translate rigidly by a non-integer pixel delta so callers can skip `vote_axis`.
#[doc(hidden)] pub fn detect_fast_scroll_delta_probe(
    old: &[Instance],
    new: &[Instance],
    prefix: usize,
    suffix: usize,
    size: (u32, u32),
) -> FastScrollDelta {
    if size.0 < 64
        || size.1 < 64
        || old.len().saturating_add(new.len()) > MAX_SCROLL_INSTANCES
    {
        return FastScrollDelta::None;
    }
    let (old_mid, new_mid) = (&old[prefix..old.len() - suffix], &new[prefix..new.len() - suffix]);
    let min_len = old_mid.len().min(new_mid.len());
    if min_len < MIN_SCROLL_VOTES as usize {
        return FastScrollDelta::None;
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
    let mut tally = [(0i32, 0i32, 0u32); 4];
    let mut fractional_hits = 0u32;
    let samples = min_len.min(32);
    for k in 0..samples {
        let idx = stratified_probe_index(k, min_len, samples);
        let (o, n) = (&old_mid[idx], &new_mid[idx]);
        if !is_scroll_voter(o) || !is_scroll_voter(n) {
            continue;
        }
        let Some((dx, dy)) = axis_delta_if_moved(o, n, max_dx, max_dy) else {
            if is_fractional_axis_shift(o, n, max_dx, max_dy) {
                fractional_hits += 1;
            }
            continue;
        };
        for slot in &mut tally {
            if slot.2 == 0 || (slot.0 == dx && slot.1 == dy) {
                slot.0 = dx;
                slot.1 = dy;
                slot.2 += 1;
                break;
            }
        }
    }
    for &(dx, dy, count) in &tally {
        consider(&mut best, count, dx, dy);
    }
    if let Some((hits, _, dx, dy)) = best
        && hits.saturating_mul(8) >= (samples as u32).saturating_mul(7)
    {
        return FastScrollDelta::Integer(dx, dy);
    }
    if best.is_none()
        && fractional_hits >= MIN_SCROLL_VOTES
        && fractional_hits.saturating_mul(8) >= (samples as u32).saturating_mul(7)
    {
        return FastScrollDelta::FractionalShift;
    }
    let probes = new_mid.len().min(32);
    let min_fractional = (samples.max(probes) as u32 / 2).max(MIN_SCROLL_VOTES);
    let mut tested = [(0isize, 0i32, 0i32); 24];
    let mut tested_len = 0usize;
    let mut fractional_anchors_checked = 0usize;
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
                    if best.is_none()
                        && fractional_hits < min_fractional
                        && fractional_anchors_checked < 2
                        && is_fractional_axis_shift(o, n, max_dx, max_dy)
                    {
                        fractional_anchors_checked += 1;
                        let (fdx, fdy) = (n.rect[0] - o.rect[0], n.rect[1] - o.rect[1]);
                        let shift = oi as isize - nj as isize;
                        let mut fhits = 0u32;
                        for pk in 0..probes {
                            let pj = stratified_probe_index(pk, new_mid.len(), probes);
                            let pi = pj as isize + shift;
                            if pi < 0 || pi as usize >= old_mid.len() {
                                continue;
                            }
                            let (po, pn) = (&old_mid[pi as usize], &new_mid[pj]);
                            if is_scroll_voter(pn)
                                && is_scroll_voter(po)
                                && is_fractional_axis_shift(po, pn, max_dx, max_dy)
                                && (pn.rect[0] - po.rect[0] - fdx).abs() <= 1e-3
                                && (pn.rect[1] - po.rect[1] - fdy).abs() <= 1e-3
                            {
                                fhits += 1;
                            }
                        }
                        fractional_hits = fractional_hits.max(fhits);
                    }
                    continue;
                };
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
                if let Some((h, _, bdx, bdy)) = best
                    && h.saturating_mul(8) >= (probes as u32).saturating_mul(7)
                {
                    return FastScrollDelta::Integer(bdx, bdy);
                }
            }
        }
    }
    if let Some((_, _, dx, dy)) = best {
        FastScrollDelta::Integer(dx, dy)
    } else if fractional_hits >= min_fractional {
        FastScrollDelta::FractionalShift
    } else {
        FastScrollDelta::None
    }
}

/// Computes the exact `vote_rect` for a hinted integer scroll delta `(dx, dy)` in one linear
/// two-pointer pass over `[prefix..end)`, avoiding `vote_axis`'s sort + hash map on clean scrolls.
#[doc(hidden)] pub fn collect_hinted_vote_rect(
    old: &[Instance],
    new: &[Instance],
    prefix: usize,
    suffix: usize,
    dx: i32,
    dy: i32,
    size: (u32, u32),
) -> Option<[u32; 4]> {
    let (old_end, new_end) = (old.len() - suffix, new.len() - suffix);
    let (mut oi, mut nj) = (prefix, prefix);
    let mut acc: Option<[u32; 4]> = None;
    let mut votes = 0u32;
    let mut remaining_probes = MAX_HINT_RESYNC_PROBES;
    let shifted_voter = |o: &Instance, n: &Instance| {
        is_scroll_voter(o) && is_scroll_voter(n) && moved_by(n, o, dx, dy)
    };
    while oi < old_end && nj < new_end {
        if shifted_voter(&old[oi], &new[nj]) {
            if let Some(nb) = bounds(&new[nj], size)
                && let Some(sc) = safe_clip_rect(&old[oi], &new[nj], dx, dy, size)
                && let Some(clipped) = intersect_rect(nb, sc)
                && let Some(r) = clamp_blit_dst(clipped, dx, dy, size)
            {
                acc = Some(acc.map_or(r, |a| join(a, r)));
                votes = votes.saturating_add(scroll_vote_weight(&new[nj], r, size));
            }
            oi += 1;
            nj += 1;
            continue;
        }
        if remaining_probes == 0 {
            if votes == 0 {
                return None;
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
    let rect = acc?;
    (votes >= MIN_SCROLL_VOTES && rect[2] > rect[0] && rect[3] > rect[1]).then_some(rect)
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
#[doc(hidden)] pub fn should_fast_accept_scroll(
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

/// Appends voters from `old[..prefix]` and `old[old.len() - suffix..]` whose `vote_key` appears in
/// `new_voters` into `out`, using a 4,096-bit stack Bloom prefilter and exact binary search over
/// the sorted `new_voters` slice so unrelated edge items are neither pushed nor sorted while
/// preserving exact stationary edge-twin suppression, closer edge matches, and `MAX_VOTE_BUCKET`
/// counts.
pub(super) fn append_matching_edge_voters(
    old: &[Instance],
    prefix: usize,
    suffix: usize,
    axis: Axis,
    new_voters: &mut [(u64, u32)],
    out: &mut Vec<(u64, u32)>,
) {
    const WORDS: usize = 64;
    const MASK: usize = WORDS * 64 - 1;
    #[inline]
    fn bits(k: u64) -> (usize, usize) {
        let m = (k ^ (k >> 33)).wrapping_mul(0xff51_afd7_ed55_8ccd);
        (((m >> 52) as usize) & MASK, ((m >> 40) as usize) & MASK)
    }
    rune_core::sort::sort_u64_u32_pairs(new_voters);
    let mut bloom = [0u64; WORDS];
    for &(k, _) in &*new_voters {
        let (b0, b1) = bits(k);
        bloom[b0 >> 6] |= 1u64 << (b0 & 63);
        bloom[b1 >> 6] |= 1u64 << (b1 & 63);
    }
    let suffix_start = old.len() - suffix;
    for idx in (0..prefix).chain(suffix_start..old.len()) {
        let inst = &old[idx];
        if !is_scroll_voter(inst) {
            continue;
        }
        let k = vote_key(inst, axis);
        let (b0, b1) = bits(k);
        if (bloom[b0 >> 6] & (1u64 << (b0 & 63))) == 0
            || (bloom[b1 >> 6] & (1u64 << (b1 & 63))) == 0
        {
            continue;
        }
        let at = new_voters.partition_point(|e| e.0 < k);
        if new_voters.get(at).is_some_and(|e| e.0 == k) {
            out.push((k, idx as u32));
        }
    }
}

/// Whether `now` covers enough of `size` (`InlineArea::All | Many`, or `InlineArea::Rects`
/// totaling at least `MIN_BLIT_PCT_NUM / MIN_BLIT_PCT_DEN` of the viewport) to warrant trying
/// [`super::plan_scroll_with_context`]. Skips tiny hover/caret partial updates (`< 16.7%`) in `O(1)`.
#[inline]
#[doc(hidden)] pub fn worth_trying_scroll(now: &super::super::InlineArea, size: (u32, u32)) -> bool {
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
#[doc(hidden)] pub fn prefer_scroll_over_area(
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

/// Returns `true` when `r` alone covers at least `MIN_BLIT_PCT_NUM / MIN_BLIT_PCT_DEN` of `size`
/// and meets `MIN_BLIT_DIM` on both axes.
#[inline]
fn is_large_blit_rect(r: [u32; 4], size: (u32, u32)) -> bool {
    let min_area_scaled =
        u128::from(size.0) * u128::from(size.1) * u128::from(super::MIN_BLIT_PCT_NUM);
    r[2] > r[0]
        && r[3] > r[1]
        && r[2] - r[0] >= super::MIN_BLIT_DIM
        && r[3] - r[1] >= super::MIN_BLIT_DIM
        && u128::from(area_u64(r)) * u128::from(super::MIN_BLIT_PCT_DEN) >= min_area_scaled
}

/// Vote weight of a matched scrolling instance covering clamped blit rect `r`.
///
/// A single page-sized `Kind::Image` covering at least `1/6` of the viewport carries a full
/// [`MIN_SCROLL_VOTES`] quorum so scrolling one or two large images qualifies for a GPU scroll
/// blit without splitting them into strips.
#[inline]
pub(super) fn scroll_vote_weight(inst: &Instance, r: [u32; 4], size: (u32, u32)) -> u32 {
    if inst.kind() == Some(Kind::Image) && is_large_blit_rect(r, size) {
        MIN_SCROLL_VOTES
    } else {
        1
    }
}

/// Returns `true` when `instances` can reach [`MIN_SCROLL_VOTES`], either by count or because it
/// contains a single `Kind::Image` covering at least `1/6` of `size`.
#[inline]
pub(super) fn has_voter_quorum(instances: &[Instance], size: (u32, u32)) -> bool {
    instances.len() >= MIN_SCROLL_VOTES as usize
        || instances.iter().any(|i| {
            i.kind() == Some(Kind::Image)
                && bounds(i, size).is_some_and(|b| is_large_blit_rect(b, size))
        })
}
