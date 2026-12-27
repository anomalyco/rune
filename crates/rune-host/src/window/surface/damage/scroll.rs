//! GPU scroll-blit planner for [`super::Damage`].
//!
//! When normal instance diffing falls back to a whole frame (`InlineArea::All | Many`), this
//! planner checks whether a dominant interior region shifted rigidly by an integer pixel delta
//! `(dx, dy)` (covering both vertical scrolling and horizontal sliding panes). If so, it pairs
//! instances in strictly ascending painter order (`Stationary`, `Shifted`, `FlatResized`), proves
//! pixel-exactness across both the shifted interior `D` and the stationary exterior `Viewport \ D`,
//! and returns a validated [`ScrollBlit`] paired with narrow dirty strip rectangles `draw` and a
//! conservative `present` footprint.

#![forbid(unsafe_code)]

use rune_core::fx::FxHashMap;

use crate::render::{INSTANCE_WORDS, Instance, Kind, ScrollBlit, word};

use super::diff::flat_rect::{finalize_with_holes_inline, push_hole, push_rect_diff};
use super::diff::{add_inline, area_u64, bounds, clip_bounds, intersect_rect, join};
use super::trim::trim_common_edges;
use super::{InlineArea, RectList};

mod flat;
mod geom;
mod hint;
mod match_order;
mod occlude;

use flat::{scroll_shared_opaque_interior, scroll_shared_shifted_opaque_interior};
use geom::{
    Axis, MAX_LAYER_SCOPE_VISITS, clamp_blit_dst, disjoint_hazards_clear, is_opaque_shifted_rect,
    is_stationary_enclosing_scroll_layer, moved_by, safe_clip_rect, shift_rect_clamped,
    visit_layer_scope_bounds, vote_key, words,
};
#[cfg(not(any(test, feature = "test-hooks")))]
use geom::stationary_invariant;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub use geom::stationary_invariant;
use occlude::{collect_stationary_occluders, subtract_later_occluders};
#[doc(hidden)] pub use hint::{
    FastScrollDelta, HintedScrollOutcome, ScrollPlanContext, detect_fast_scroll_delta,
    detect_fast_scroll_delta_probe, prefer_scroll_over_area, should_fast_accept_scroll,
    worth_trying_scroll,
};
use hint::{append_matching_edge_voters, collect_hinted_vote_rect, has_voter_quorum, scroll_vote_weight};
use match_order::{
    carve_stationary_borders, map_all_layer_ends, match_middle_instances, verify_layer_matches,
    verify_stationary_hazards,
};

/// Hard cap on total old + new instances scanned by the GPU scroll planner.
const MAX_SCROLL_INSTANCES: usize = 32_768;
/// Minimum matching voters agreeing on `(dx, dy)` required to attempt a scroll blit.
const MIN_SCROLL_VOTES: u32 = 8;
/// Per-key bucket size cap for 1D vertical/horizontal voting so repeated identical-key instances
/// are skipped in O(N) instead of scanning quadratically.
const MAX_VOTE_BUCKET: usize = 64;
/// Minimum width and height in pixels for a profitable scroll blit.
const MIN_BLIT_DIM: u32 = 32;
/// Maximum dirty strip share (`< 45%` of viewport area) to emit a scroll blit instead of whole.
const MAX_DIRTY_PCT_NUM: u64 = 45;
const MAX_DIRTY_PCT_DEN: u64 = 100;
/// Minimum shifted blit share (`>= 1 / 6` of viewport area).
const MIN_BLIT_PCT_NUM: u64 = 1;
const MIN_BLIT_PCT_DEN: u64 = 6;

/// Planned GPU scroll blit returned to [`super::Damage`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct ScrollPlan {
    pub blit: ScrollBlit,
    pub draw: RectList<[u32; 4]>,
    pub present: RectList<[i32; 4]>,
    pub shifted_matches: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MatchKind {
    Stationary,
    Shifted,
    FlatResized,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum Tag {
    #[default]
    Unmatched,
    Stationary(u32),
    Shifted(u32),
    FlatResized(u32),
}

#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct Pair {
    old_idx: u32,
    new_idx: u32,
    kind: MatchKind,
}

/// Reusable scratch buffers for [`plan_scroll`], released back to zero capacity after
/// `SCROLL_SCRATCH_SHRINK_FRAMES` consecutive non-scroll frames.
#[derive(Default)]
#[doc(hidden)] pub struct ScrollScratch {
    by_key: Vec<(u64, u32)>,
    by_exact: Vec<(u64, u32)>,
    by_flat: Vec<(u64, u32)>,
    votes: FxHashMap<(i32, i32), ([u32; 4], u32)>,
    old_claimed: Vec<bool>,
    pairs: Vec<Pair>,
    lis_tails: Vec<usize>,
    lis_prev: Vec<usize>,
    lis_keep: Vec<bool>,
    old_tags: Vec<Tag>,
    new_tags: Vec<Tag>,
    old_layer_end: Vec<u32>,
    new_layer_end: Vec<u32>,
    layer_open: Vec<u32>,
    old_lstack: Vec<u32>,
    new_lstack: Vec<u32>,
    clip_stack: Vec<[u32; 4]>,
    dirty: Vec<[u32; 4]>,
    holes: Vec<[u32; 4]>,
    idle_frames: u16,
    #[cfg(any(test, feature = "test-hooks"))]
    force_sorted_match: bool,
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub vote_axis_calls: usize,
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub delta_plan_calls: usize,
}

/// Consecutive non-scroll frames before releasing [`ScrollScratch`] (`~3.6 s` at 165 Hz), avoiding
/// realloc churn across short pauses while scrolling.
const SCROLL_SCRATCH_SHRINK_FRAMES: u16 = 600;

impl ScrollScratch {
    /// Notes a frame that did not invoke [`plan_scroll`]; releases scratch capacities after
    /// `SCROLL_SCRATCH_SHRINK_FRAMES` consecutive idle frames so non-scrolling windows hold zero bytes.
    #[doc(hidden)] pub fn note_unused(&mut self) {
        if self.by_key.capacity() == 0 && self.by_exact.capacity() == 0 && self.old_tags.capacity() == 0 {
            self.idle_frames = 0;
            return;
        }
        self.idle_frames = self.idle_frames.saturating_add(1);
        if self.idle_frames >= SCROLL_SCRATCH_SHRINK_FRAMES {
            *self = Self::default();
        }
    }
}

#[inline]
#[doc(hidden)] pub fn is_scroll_voter(i: &Instance) -> bool {
    match i.kind() {
        Some(Kind::Rect) => is_opaque_shifted_rect(i),
        Some(Kind::Glyph | Kind::Image) => true,
        _ => false,
    }
}

fn vote_axis(
    old: &[Instance],
    new: &[Instance],
    prefix: usize,
    suffix: usize,
    size: (u32, u32),
    s: &mut ScrollScratch,
    axis: Axis,
) -> Option<(i32, i32, [u32; 4])> {
    #[cfg(any(test, feature = "test-hooks"))]
    { s.vote_axis_calls += 1; }
    let (old_mid, new_mid) = (&old[prefix..old.len() - suffix], &new[prefix..new.len() - suffix]);
    if !has_voter_quorum(old, size) || !has_voter_quorum(new_mid, size) { return None; }
    s.by_exact.clear();
    s.by_exact.extend(
        new_mid.iter().enumerate().filter(|(_, i)| is_scroll_voter(i))
            .map(|(m, i)| (vote_key(i, axis), (prefix + m) as u32)),
    );
    if s.by_exact.len() < MIN_SCROLL_VOTES as usize && !s.by_exact.iter().any(|&(_, idx)| has_voter_quorum(std::slice::from_ref(&new[idx as usize]), size)) { return None; }
    s.by_key.clear();
    s.by_key.extend(
        old_mid.iter().enumerate().filter(|(_, i)| is_scroll_voter(i))
            .map(|(m, i)| (vote_key(i, axis), (prefix + m) as u32)),
    );
    if prefix > 0 || suffix > 0 {
        append_matching_edge_voters(old, prefix, suffix, axis, &mut s.by_exact, &mut s.by_key);
    }
    // Check `is_empty` (not `< MIN_SCROLL_VOTES`): multiple `new_mid` duplicates can vote against
    // the same single `old` entry without claiming it, while unrelated edge items were excluded.
    if s.by_key.is_empty() { return None; }
    rune_core::sort::sort_u64_u32_pairs(&mut s.by_key);
    // Pre-filter oversized buckets in one O(N) compaction pass so every key left in `by_key` has
    // at most `MAX_VOTE_BUCKET` entries, preventing O(N^2) scans.
    let max_bucket = MAX_VOTE_BUCKET;
    let (mut write, mut read) = (0usize, 0usize);
    while read < s.by_key.len() {
        let k = s.by_key[read].0;
        let mut end = read + 1;
        while end < s.by_key.len() && s.by_key[end].0 == k {
            end += 1;
        }
        let run_len = end - read;
        if run_len <= max_bucket {
            if write != read {
                s.by_key.copy_within(read..end, write);
            }
            write += run_len;
        }
        read = end;
    }
    s.by_key.truncate(write);
    s.votes.clear();
    let (max_dx, max_dy) = ((size.0 as f32).min(i32::MAX as f32), (size.1 as f32).min(i32::MAX as f32));
    for &(k, new_idx) in &s.by_exact {
        let i = &new[new_idx as usize];
        let Some(nb) = bounds(i, size) else { continue };
        let at = s.by_key.partition_point(|e| e.0 < k);
        let bucket = &s.by_key[at..];
        let end = bucket.iter().take_while(|e| e.0 == k).count();
        if end == 0 {
            continue;
        }
        let mut best: Option<(i32, i32, u32, &Instance)> = None;
        for e in &bucket[..end] {
            let o = &old[e.1 as usize];
            let dx = if axis == Axis::Vertical { 0.0 } else { i.rect[0] - o.rect[0] };
            let dy = if axis == Axis::Horizontal { 0.0 } else { i.rect[1] - o.rect[1] };
            if dx.fract() != 0.0 || dy.fract() != 0.0 || dx.abs() >= max_dx || dy.abs() >= max_dy {
                continue;
            }
            let (idx, idy) = (dx as i32, dy as i32);
            let dist = idx.unsigned_abs().saturating_add(idy.unsigned_abs());
            if best.is_some_and(|b| dist >= b.2) { continue; }
            if dist == 0 {
                let (wi, wo) = (words(i), words(o));
                let same = i.rect[0] == o.rect[0] && i.rect[1] == o.rect[1]
                    && (0..INSTANCE_WORDS).all(|k| matches!(k, word::CLIP_X0 | word::CLIP_Y0 | word::CLIP_X1 | word::CLIP_Y1) || wi[k] == wo[k]);
                if same { best = Some((0, 0, 0, o)); break; }
                continue;
            }
            if !moved_by(i, o, idx, idy) { continue; }
            best = Some((idx, idy, dist, o));
        }
        let Some((dx, dy, _, o)) = best else { continue };
        if (dx == 0) == (dy == 0) {
            continue;
        }
        let Some(sc) = safe_clip_rect(o, i, dx, dy, size) else { continue };
        let Some(clipped) = intersect_rect(nb, sc) else { continue };
        let Some(r) = clamp_blit_dst(clipped, dx, dy, size) else { continue };
        let w = scroll_vote_weight(i, r, size);
        s.votes.entry((dx, dy))
            .and_modify(|(acc, count)| { *acc = join(*acc, r); *count = count.saturating_add(w); })
            .or_insert((r, w));
    }
    let min_area_scaled = u128::from(size.0) * u128::from(size.1) * u128::from(MIN_BLIT_PCT_NUM);
    s.votes.iter().filter_map(|(&(dx, dy), &(rect, count))| {
        if count < MIN_SCROLL_VOTES || rect[2] <= rect[0] || rect[3] <= rect[1] { return None; }
        let init_dst = clamp_blit_dst(rect, dx, dy, size)?;
        shift_rect_clamped(init_dst, -dx, -dy, size)?;
        if init_dst[2] - init_dst[0] < MIN_BLIT_DIM || init_dst[3] - init_dst[1] < MIN_BLIT_DIM
            || u128::from(area_u64(init_dst)) * u128::from(MIN_BLIT_PCT_DEN) < min_area_scaled
        { return None; }
        let dist = dx.unsigned_abs().saturating_add(dy.unsigned_abs());
        Some(((count, std::cmp::Reverse(dist), dx, dy), (dx, dy, rect)))
    }).max_by_key(|&(k, _)| k).map(|(_, cand)| cand)
}

/// Plans a GPU [`ScrollBlit`] using precomputed `(prefix, suffix)` and hinted `(dx, dy)` without
/// `vote_axis`, distinguishing a rejected `plan_scroll_for_delta` run from a failed pre-check or
/// hinted vote-rect collection so callers only deduplicate deltas that were actually evaluated.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn plan_scroll_hinted(
    old: &[Instance], new: &[Instance], prefix: usize, suffix: usize, dx: i32, dy: i32,
    size: (u32, u32), extra_dirty: &[[u32; 4]], s: &mut ScrollScratch,
) -> HintedScrollOutcome {
    let mut ctx = ScrollPlanContext::default();
    plan_scroll_hinted_with_context(old, new, prefix, suffix, dx, dy, size, extra_dirty, &mut ctx, s)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn plan_scroll_hinted_with_context(
    old: &[Instance], new: &[Instance], prefix: usize, suffix: usize, dx: i32, dy: i32,
    size: (u32, u32), extra_dirty: &[[u32; 4]], ctx: &mut ScrollPlanContext, s: &mut ScrollScratch,
) -> HintedScrollOutcome {
    s.idle_frames = 0;
    if size.0 < 64 || size.1 < 64 || !has_voter_quorum(old, size)
        || !has_voter_quorum(new, size) || old.len().saturating_add(new.len()) > MAX_SCROLL_INSTANCES
    {
        return HintedScrollOutcome::NoCandidate;
    }
    let Some(vote_rect) = collect_hinted_vote_rect(old, new, prefix, suffix, dx, dy, size) else {
        return HintedScrollOutcome::NoCandidate;
    };
    let Some((ol, oh)) = ctx.validate_old(old, size) else {
        return HintedScrollOutcome::NoCandidate;
    };
    let Some((nl, nh)) = ctx.validate_new(new, size) else {
        return HintedScrollOutcome::NoCandidate;
    };
    let (has_layers, has_hazards) = (ol || nl, oh || nh);
    if has_layers { map_all_layer_ends(old, new, s); }
    match plan_scroll_for_delta(old, new, prefix, suffix, dx, dy, vote_rect, size, extra_dirty, has_layers, has_hazards, s) {
        Some(plan) => HintedScrollOutcome::Planned(plan),
        None => HintedScrollOutcome::RejectedAfterDelta(vote_rect),
    }
}

/// Attempts to plan a GPU [`ScrollBlit`] explaining `old -> new` on `size`, skipping
/// `[0..skip_prefix)` and optionally seeding `hint` before falling back to `vote_axis`.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn plan_scroll(
    old: &[Instance], new: &[Instance], size: (u32, u32), extra_dirty: &[[u32; 4]],
    skip_prefix: usize, hint: Option<(i32, i32)>, s: &mut ScrollScratch,
) -> Option<ScrollPlan> {
    plan_scroll_with_context(old, new, size, extra_dirty, skip_prefix, hint, ScrollPlanContext::default(), s)
}

/// Like [`plan_scroll`], reusing pre-diff context (`ctx`) so post-diff planning skips exact
/// duplicate `(delta, vote_rect)` evaluations without suppressing a wider full-scan `vote_rect`
/// for the same delta, while preserving full exactness across both axes.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn plan_scroll_with_context(
    old: &[Instance], new: &[Instance], size: (u32, u32), extra_dirty: &[[u32; 4]],
    skip_prefix: usize, hint: Option<(i32, i32)>, ctx: ScrollPlanContext, s: &mut ScrollScratch,
) -> Option<ScrollPlan> {
    let edges = trim_common_edges(old, new, skip_prefix);
    plan_scroll_with_context_and_edges_tracked(old, new, size, extra_dirty, edges, hint, ctx, s).0
}

#[allow(clippy::too_many_arguments)]
pub(super) fn plan_scroll_with_context_and_edges_tracked(
    old: &[Instance], new: &[Instance], size: (u32, u32), extra_dirty: &[[u32; 4]],
    edges: (usize, usize), hint: Option<(i32, i32)>, mut ctx: ScrollPlanContext, s: &mut ScrollScratch,
) -> (Option<ScrollPlan>, bool) {
    s.idle_frames = 0;
    let (prefix, suffix) = edges;
    let shared = old.len().min(new.len());
    if size.0 < 64 || size.1 < 64 || prefix > shared || suffix > shared - prefix
        || !has_voter_quorum(old, size)
        || !has_voter_quorum(&new[prefix..new.len() - suffix], size)
        || old.len().saturating_add(new.len()) > MAX_SCROLL_INSTANCES
    { return (None, false); }
    let Some((ol, oh)) = ctx.validate_old(old, size) else { return (None, false); };
    let Some((nl, nh)) = ctx.validate_new(new, size) else { return (None, false); };
    let (has_layers, has_hazards) = (ol || nl, oh || nh);
    let mut layers_mapped = false;
    if let Some((hdx, hdy)) = hint
        && let Some(vote_rect) = collect_hinted_vote_rect(old, new, prefix, suffix, hdx, hdy, size)
        && !ctx.was_tested((hdx, hdy), vote_rect)
    {
        if has_layers && !layers_mapped { map_all_layer_ends(old, new, s); layers_mapped = true; }
        if let Some(plan) = plan_scroll_for_delta(old, new, prefix, suffix, hdx, hdy, vote_rect, size, extra_dirty, has_layers, has_hazards, s) {
            return (Some(plan), false);
        }
        ctx.record_tested((hdx, hdy), vote_rect);
    }
    let mut voted = false;
    for axis in [Axis::Vertical, Axis::Horizontal] {
        if !ctx.should_vote_axis(axis) { continue; }
        voted = true;
        let Some((dx, dy, vote_rect)) = vote_axis(old, new, prefix, suffix, size, s, axis) else { continue };
        if ctx.was_tested((dx, dy), vote_rect) { continue; }
        if has_layers && !layers_mapped { map_all_layer_ends(old, new, s); layers_mapped = true; }
        if let Some(plan) = plan_scroll_for_delta(old, new, prefix, suffix, dx, dy, vote_rect, size, extra_dirty, has_layers, has_hazards, s) {
            return (Some(plan), true);
        }
        ctx.record_tested((dx, dy), vote_rect);
    }
    (None, voted)
}

#[allow(clippy::too_many_arguments)]
fn plan_scroll_for_delta(
    old: &[Instance], new: &[Instance], prefix: usize, suffix: usize, dx: i32, dy: i32,
    vote_rect: [u32; 4], size: (u32, u32), extra_dirty: &[[u32; 4]],
    has_layers: bool, has_hazards: bool, s: &mut ScrollScratch,
) -> Option<ScrollPlan> {
    #[cfg(any(test, feature = "test-hooks"))]
    { s.delta_plan_calls += 1; }
    if (dx == 0) == (dy == 0) {
        return None;
    }
    let init_dst = clamp_blit_dst(vote_rect, dx, dy, size)?;
    shift_rect_clamped(init_dst, -dx, -dy, size)?;
    let viewport_area = u64::from(size.0).saturating_mul(u64::from(size.1));
    if init_dst[2] - init_dst[0] < MIN_BLIT_DIM
        || init_dst[3] - init_dst[1] < MIN_BLIT_DIM
        || area_u64(init_dst).saturating_mul(MIN_BLIT_PCT_DEN)
            < viewport_area.saturating_mul(MIN_BLIT_PCT_NUM)
    {
        return None;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    if s.force_sorted_match {
        match_order::match_middle_instances_sorted(old, new, prefix, suffix, dx, dy, init_dst, size, s);
    } else {
        match_middle_instances(old, new, prefix, suffix, dx, dy, init_dst, size, s);
    }
    #[cfg(not(any(test, feature = "test-hooks")))]
    match_middle_instances(old, new, prefix, suffix, dx, dy, init_dst, size, s);
    let mut occluders =
        collect_stationary_occluders(old, &s.old_tags, &s.old_layer_end, size, has_layers);

    let dst_rect = carve_stationary_borders(
        old,
        &s.old_tags,
        &s.old_layer_end,
        occluders.as_slice(),
        init_dst,
        dx,
        dy,
        size,
        has_hazards,
    )?;
    let src_rect = shift_rect_clamped(dst_rect, -dx, -dy, size)?;
    if dst_rect[2] - dst_rect[0] < MIN_BLIT_DIM
        || dst_rect[3] - dst_rect[1] < MIN_BLIT_DIM
        || src_rect[2] - src_rect[0] != dst_rect[2] - dst_rect[0]
        || src_rect[3] - src_rect[1] != dst_rect[3] - dst_rect[1]
        || area_u64(dst_rect).saturating_mul(MIN_BLIT_PCT_DEN)
            < viewport_area.saturating_mul(MIN_BLIT_PCT_NUM)
    {
        return None;
    }
    let blit = ScrollBlit {
        src_x: src_rect[0],
        src_y: src_rect[1],
        dst_x: dst_rect[0],
        dst_y: dst_rect[1],
        width: dst_rect[2] - dst_rect[0],
        height: dst_rect[3] - dst_rect[1],
    };
    if !blit.is_valid_for(size) {
        return None;
    }

    const MAX_SCROLL_DIRTY_RECTS: usize = 16_384;
    let mut layer_budget = MAX_LAYER_SCOPE_VISITS;
    if has_layers {
        if !verify_layer_matches(old, new, dst_rect, src_rect, size, &mut layer_budget, s) {
            return None;
        }
        if !occluders.is_empty() {
            occluders =
                collect_stationary_occluders(old, &s.old_tags, &s.old_layer_end, size, true);
        }
    }
    if has_hazards && !verify_stationary_hazards(old, new, s) {
        return None;
    }

    // Accumulate exact dirty set `U` covering every pixel where `D` or `Viewport \ D` may differ.
    s.dirty.clear();
    s.holes.clear();
    push_hole(&mut s.holes, dst_rect);
    let both = join(dst_rect, src_rect);

    let push_old_unmatched = |r: [u32; 4], dirty: &mut Vec<[u32; 4]>| {
        push_rect_diff(r, dst_rect, dirty);
        if let Some(in_s) = intersect_rect(r, src_rect)
            && let Some(shifted) = shift_rect_clamped(in_s, dx, dy, size)
        {
            dirty.push(shifted);
        }
    };

    for (i, inst) in old.iter().enumerate() {
        match s.old_tags[i] {
            Tag::Unmatched => match inst.kind() {
                Some(Kind::Layer) => {
                    let end = s.old_layer_end[i] as usize;
                    if end >= old.len()
                        || !visit_layer_scope_bounds(old, i, end, size, &mut s.clip_stack, &mut layer_budget, |r| {
                            push_old_unmatched(r, &mut s.dirty);
                        })
                        || s.dirty.len() > MAX_SCROLL_DIRTY_RECTS
                    {
                        return None;
                    }
                }
                Some(Kind::LayerEnd) => {}
                _ => {
                    if let Some(ob) = bounds(inst, size) {
                        push_old_unmatched(ob, &mut s.dirty);
                    }
                }
            },
            Tag::Stationary(nj_u) => match inst.kind() {
                Some(Kind::Layer) => {
                    if !is_stationary_enclosing_scroll_layer(inst) {
                        continue;
                    }
                    let nj = nj_u as usize;
                    let new_inst = &new[nj];
                    let layer_clip = clip_bounds(inst.clip, size);
                    let in_d = intersect_rect(layer_clip, dst_rect);
                    let in_s_shifted = intersect_rect(layer_clip, src_rect)
                        .and_then(|in_s| shift_rect_clamped(in_s, dx, dy, size));
                    if in_d.is_none() && in_s_shifted.is_none() {
                        continue;
                    }
                    let sc = safe_clip_rect(inst, new_inst, dx, dy, size);
                    let covers = |r: Option<[u32; 4]>| match (r, sc) {
                        (None, _) => true,
                        (Some(r), Some(c)) => intersect_rect(r, c) == Some(r),
                        (Some(_), None) => false,
                    };
                    if covers(in_d) && covers(in_s_shifted) {
                        continue;
                    }
                    let o_end = s.old_layer_end[i] as usize;
                    let n_end = s.new_layer_end[nj] as usize;
                    let needed = (o_end.saturating_sub(i) + 1)
                        .saturating_add(n_end.saturating_sub(nj) + 1);
                    if o_end < old.len() && n_end < new.len() && needed <= layer_budget {
                        if !visit_layer_scope_bounds(
                            old,
                            i,
                            o_end,
                            size,
                            &mut s.clip_stack,
                            &mut layer_budget,
                            |r| {
                                if let Some(in_s) = intersect_rect(r, src_rect)
                                    && let Some(ss) = shift_rect_clamped(in_s, dx, dy, size)
                                {
                                    match sc {
                                        Some(c) => push_rect_diff(ss, c, &mut s.dirty),
                                        None => s.dirty.push(ss),
                                    }
                                }
                            },
                        ) || !visit_layer_scope_bounds(
                            new,
                            nj,
                            n_end,
                            size,
                            &mut s.clip_stack,
                            &mut layer_budget,
                            |r| {
                                if let Some(id) = intersect_rect(r, dst_rect) {
                                    match sc {
                                        Some(c) => push_rect_diff(id, c, &mut s.dirty),
                                        None => s.dirty.push(id),
                                    }
                                }
                            },
                        ) {
                            return None;
                        }
                    } else {
                        for r in [in_d, in_s_shifted].into_iter().flatten() {
                            match sc {
                                Some(c) => push_rect_diff(r, c, &mut s.dirty),
                                None => s.dirty.push(r),
                            }
                        }
                    }
                }
                Some(Kind::LayerEnd | Kind::BackdropBlur) => continue,
                _ => {
                    if let Some(ob) = bounds(inst, size)
                        && (intersect_rect(ob, dst_rect).is_some()
                            || intersect_rect(ob, src_rect).is_some())
                        && !stationary_invariant(inst, both, dx, dy)
                    {
                        if occluders.is_empty() {
                            if let Some(in_d) = intersect_rect(ob, dst_rect) {
                                s.dirty.push(in_d);
                            }
                            if let Some(in_s) = intersect_rect(ob, src_rect)
                                && let Some(shifted) = shift_rect_clamped(in_s, dx, dy, size)
                            {
                                s.dirty.push(shifted);
                            }
                        } else if let Some(ob_near) = intersect_rect(ob, both) {
                            let rem = subtract_later_occluders(ob_near, i, occluders.as_slice());
                            for &piece in rem.as_slice() {
                                if let Some(in_d) = intersect_rect(piece, dst_rect) {
                                    s.dirty.push(in_d);
                                }
                                if let Some(in_s) = intersect_rect(piece, src_rect)
                                    && let Some(shifted) = shift_rect_clamped(in_s, dx, dy, size)
                                {
                                    s.dirty.push(shifted);
                                }
                            }
                        }
                    }
                }
            },
            Tag::Shifted(nj_u) => {
                let nj = nj_u as usize;
                let new_inst = &new[nj];
                if inst.kind() == Some(Kind::LayerEnd) {
                    continue;
                }
                let sc = safe_clip_rect(inst, new_inst, dx, dy, size);
                if inst.kind() == Some(Kind::Layer) {
                    let o_end = s.old_layer_end[i] as usize;
                    let n_end = s.new_layer_end[nj] as usize;
                    if o_end >= old.len() || n_end >= new.len() {
                        return None;
                    }
                    // Always mark old and new scope bounds outside `dst_rect` independently of the
                    // interior clip proof so a moving layer clip/opacity over stationary exterior
                    // pixels always dirties revealed/hidden regions.
                    let interior_unsafe =
                        sc.is_none_or(|c| intersect_rect(dst_rect, c) != Some(dst_rect));
                    if !visit_layer_scope_bounds(old, i, o_end, size, &mut s.clip_stack, &mut layer_budget, |r| {
                        push_rect_diff(r, dst_rect, &mut s.dirty);
                        if interior_unsafe
                            && let Some(in_s) = intersect_rect(r, src_rect)
                            && let Some(ss) = shift_rect_clamped(in_s, dx, dy, size)
                        {
                            match sc {
                                Some(c) => push_rect_diff(ss, c, &mut s.dirty),
                                None => s.dirty.push(ss),
                            }
                        }
                    }) || !visit_layer_scope_bounds(new, nj, n_end, size, &mut s.clip_stack, &mut layer_budget, |r| {
                        push_rect_diff(r, dst_rect, &mut s.dirty);
                        if interior_unsafe
                            && let Some(in_d) = intersect_rect(r, dst_rect)
                        {
                            match sc {
                                Some(c) => push_rect_diff(in_d, c, &mut s.dirty),
                                None => s.dirty.push(in_d),
                            }
                        }
                    }) || s.dirty.len() > MAX_SCROLL_DIRTY_RECTS
                    {
                        return None;
                    }
                    continue;
                }
                if let Some(ob) = bounds(inst, size) {
                    push_rect_diff(ob, dst_rect, &mut s.dirty);
                    if let Some(in_s) = intersect_rect(ob, src_rect)
                        && let Some(ss) = shift_rect_clamped(in_s, dx, dy, size)
                    {
                        match sc {
                            Some(c) => push_rect_diff(ss, c, &mut s.dirty),
                            None => s.dirty.push(ss),
                        }
                    }
                }
                if let Some(nb) = bounds(new_inst, size) {
                    push_rect_diff(nb, dst_rect, &mut s.dirty);
                    if let Some(in_d) = intersect_rect(nb, dst_rect) {
                        match sc {
                            Some(c) => push_rect_diff(in_d, c, &mut s.dirty),
                            None => s.dirty.push(in_d),
                        }
                    }
                }
            }
            Tag::FlatResized(nj_u) => {
                let new_inst = &new[nj_u as usize];
                let inter_shift = scroll_shared_shifted_opaque_interior(inst, new_inst, dx, dy, size);
                let inter_stat = scroll_shared_opaque_interior(inst, new_inst, size);
                if let Some(h) = inter_shift {
                    push_hole(&mut s.holes, h);
                }
                if let Some(h) = inter_stat {
                    push_hole(&mut s.holes, h);
                }
                let ob = bounds(inst, size);
                let nb = bounds(new_inst, size);
                if let Some(nb) = nb
                    && let Some(in_d) = intersect_rect(nb, dst_rect)
                {
                    match inter_shift {
                        Some(h) => push_rect_diff(in_d, h, &mut s.dirty),
                        None => s.dirty.push(in_d),
                    }
                }
                if let Some(ob) = ob
                    && let Some(in_s) = intersect_rect(ob, src_rect)
                    && let Some(ss) = shift_rect_clamped(in_s, dx, dy, size)
                {
                    match inter_shift {
                        Some(h) => push_rect_diff(ss, h, &mut s.dirty),
                        None => s.dirty.push(ss),
                    }
                }
                for r in [ob, nb].into_iter().flatten() {
                    let start_len = s.dirty.len();
                    push_rect_diff(r, dst_rect, &mut s.dirty);
                    if let Some(h) = inter_stat {
                        let tail_count = s.dirty.len() - start_len;
                        let mut tmp = [[0u32; 4]; 4];
                        let n = tail_count.min(4);
                        tmp[..n].copy_from_slice(&s.dirty[start_len..start_len + n]);
                        s.dirty.truncate(start_len);
                        for &st in &tmp[..n] {
                            push_rect_diff(st, h, &mut s.dirty);
                        }
                    }
                }
            }
        }
        if s.dirty.len() > MAX_SCROLL_DIRTY_RECTS {
            return None;
        }
    }

    for (j, inst) in new.iter().enumerate() {
        if s.new_tags[j] != Tag::Unmatched {
            continue;
        }
        match inst.kind() {
            Some(Kind::Layer) => {
                let end = s.new_layer_end[j] as usize;
                if end >= new.len()
                    || !visit_layer_scope_bounds(new, j, end, size, &mut s.clip_stack, &mut layer_budget, |r| {
                        s.dirty.push(r);
                    })
                    || s.dirty.len() > MAX_SCROLL_DIRTY_RECTS
                {
                    return None;
                }
            }
            Some(Kind::LayerEnd) => {}
            _ => {
                if let Some(nb) = bounds(inst, size) {
                    s.dirty.push(nb);
                }
            }
        }
        if s.dirty.len() > MAX_SCROLL_DIRTY_RECTS {
            return None;
        }
    }

    let viewport = [0, 0, size.0, size.1];
    for &r in extra_dirty {
        if let Some(clamped) = intersect_rect(r, viewport) {
            s.dirty.push(clamped);
            if s.dirty.len() > MAX_SCROLL_DIRTY_RECTS {
                return None;
            }
        }
    }

    let InlineArea::Rects(draw_xy) = finalize_with_holes_inline(&mut s.dirty, &s.holes, size)
    else {
        return None;
    };
    let dirty_area: u64 = draw_xy.iter().map(|&r| area_u64(r)).sum();
    if dirty_area.saturating_mul(MAX_DIRTY_PCT_DEN)
        >= viewport_area.saturating_mul(MAX_DIRTY_PCT_NUM)
        || dirty_area >= area_u64(dst_rect)
    {
        return None;
    }

    let synthetic_draw = [[0u32, 0, 1, 1]];
    let draw_check: &[[u32; 4]] = if draw_xy.is_empty() { &synthetic_draw } else { &draw_xy };
    if has_hazards && !disjoint_hazards_clear(old, &[dst_rect, src_rect], draw_check, size) {
        return None;
    }

    let draw = if draw_xy.is_empty() {
        RectList::single([0, 0, 1, 1])
    } else {
        draw_xy.map(|r| [r[0], r[1], r[2] - r[0], r[3] - r[1]])
    };
    let mut present_u = RectList::single(dst_rect);
    for &r in &draw_xy {
        add_inline(&mut present_u, r);
    }
    let present = present_u.map(|r| r.map(|v| v as i32));
    let shifted_matches = s.pairs.iter().filter(|p| p.kind == MatchKind::Shifted).count();
    Some(ScrollPlan { blit, draw, present, shifted_matches })
}

/// Test-only full-scan reference planner (`skip_prefix = 0`, `vote_axis`, full sorted matcher).
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn plan_scroll_full_scan_reference(
    old: &[Instance],
    new: &[Instance],
    size: (u32, u32),
    extra_dirty: &[[u32; 4]],
) -> Option<ScrollPlan> {
    let mut s = ScrollScratch { force_sorted_match: true, ..Default::default() };
    plan_scroll(old, new, size, extra_dirty, 0, None, &mut s)
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn stationary_occluder_rects(old: &[Instance], size: (u32, u32)) -> Vec<[u32; 4]> {
    let tags: Vec<Tag> = (0..old.len()).map(|i| Tag::Stationary(i as u32)).collect();
    let mut s = ScrollScratch::default();
    let has_layers = old
        .iter()
        .any(|i| matches!(i.kind(), Some(Kind::Layer | Kind::LayerEnd)));
    if has_layers {
        map_all_layer_ends(old, old, &mut s);
    }
    collect_stationary_occluders(old, &tags, &s.old_layer_end, size, has_layers)
        .as_slice()
        .iter()
        .map(|o| o.rect)
        .collect()
}
