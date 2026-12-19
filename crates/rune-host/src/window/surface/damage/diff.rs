//! Instance diffing, layer-scope expansion, middle-slice union bounding, and spatial clustering
//! for [`super::Damage`] and [`super::PresentDamage`].

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use crate::render::upload::prefix::{UploadCleanSpan, UploadCleanSpans};
use crate::render::{INSTANCE_WORDS, Instance, Kind};

use super::trim::trim_common_edges;
#[cfg(any(test, feature = "test-hooks"))]
use super::trim::{edge_skips, trim_common_edges_with_suffix};
use super::{
    Area, InlineArea, MANY, MOST_PCT, RECTS, RectList, SCRATCH_MIN_CAP, SCRATCH_SHRINK_FRAMES,
    exceeds_most_pct, max_area_px,
};

#[doc(hidden)] pub mod fast;
#[doc(hidden)] pub mod flat_rect;
#[doc(hidden)] pub mod layers;
#[doc(hidden)] pub mod many_flat;
#[path = "primitive_clusters.rs"]
#[doc(hidden)] pub mod primitive_clusters;

use fast::{FastDiffOutcome, try_same_len_fast_diff};
use flat_rect::{SymPair, finalize_with_holes_inline, middle_layers_safe, push_sym_diff_strips};
use layers::{
    expand_changed_layers, middle_union_with_occlude, prefix_has_open_spatial_layer,
    step_layer_stack,
};
#[doc(hidden)] pub use layers::layer_is_in_place;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use layers::middle_union;

/// Per-hash multiset tally across the trimmed `old` and `new` middle slices.
///
/// Tracks `seen_old` and `seen_new` independently of `net` because `old` and `new` entries are
/// inserted interleaved while streaming: a hash present twice in `old` and once in `new` has
/// `net == 1` with both flags set, keeping `flat_rect::collect_gap_pairs` uniqueness checks `O(1)`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[doc(hidden)] pub struct CountEntry {
    pub net: i32,
    pub seen_old: bool,
    pub seen_new: bool,
    pub at: usize,
}

#[doc(hidden)] pub type Counts = HashMap<u64, CountEntry, BuildHasherDefault<Hashed>>;

/// The map's keys are hashes already, mixed once more: FNV's multiply carries only upward, so its
/// low bits, which pick the bucket, come from the words' low bits alone, and most instances share
/// those (whole-pixel rects and clips). Unmixed, a scrolled list's thousands of instances fell in
/// a few long probe chains.
#[derive(Default)]
#[doc(hidden)] pub struct Hashed(u64);

impl Hasher for Hashed {
    fn finish(&self) -> u64 { self.0 }
    fn write(&mut self, _: &[u8]) { unreachable!("keys are u64") }
    fn write_u64(&mut self, v: u64) {
        // MurmurHash3's 64-bit finaliser.
        let mut h = v ^ (v >> 33);
        h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
        h ^= h >> 33;
        h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
        self.0 = h ^ (h >> 33);
    }
}

const _: () = assert!(INSTANCE_WORDS == 32);

/// 4-way unrolled Fx-style 64-bit hash over an instance's 32-bit words, zeroing any word whose bit
/// is set in `skip_mask`. Reads `[u32; INSTANCE_WORDS]` (matching `align_of::<Instance>() == 4`)
/// and packs adjacent pairs into 16 `u64` lanes across 4 independent accumulators, breaking
/// FNV-1a's 32-multiply serial dependency chain while keeping every single-bit flip distinct.
#[inline]
pub(super) fn hash_words_masked(i: &Instance, skip_mask: u32) -> u64 {
    const K0: u64 = 0x517c_c1b7_2722_0a95;
    const K1: u64 = 0x9e37_79b9_7f4a_7c15;
    const K2: u64 = 0xbf58_476d_1ce4_e5b9;
    const K3: u64 = 0x94d0_49bb_1331_11eb;
    let w = bytemuck::cast_ref::<Instance, [u32; INSTANCE_WORDS]>(i);
    let lane = |pair: usize| -> u64 {
        let lo_idx = pair * 2;
        let hi_idx = lo_idx + 1;
        let lo = if (skip_mask >> lo_idx) & 1 != 0 { 0 } else { w[lo_idx] };
        let hi = if (skip_mask >> hi_idx) & 1 != 0 { 0 } else { w[hi_idx] };
        u64::from(lo) | (u64::from(hi) << 32)
    };
    let mut h0 = 0x243f_6a88_85a3_08d3u64;
    let mut h1 = 0x1319_8a2e_0370_7344u64;
    let mut h2 = 0xa409_3822_299f_31d0u64;
    let mut h3 = 0x082e_fa98_ec4e_6c89u64;
    let mut p = 0;
    while p < INSTANCE_WORDS / 2 {
        h0 = (h0.rotate_left(5) ^ lane(p)).wrapping_mul(K0);
        h1 = (h1.rotate_left(5) ^ lane(p + 1)).wrapping_mul(K1);
        h2 = (h2.rotate_left(5) ^ lane(p + 2)).wrapping_mul(K2);
        h3 = (h3.rotate_left(5) ^ lane(p + 3)).wrapping_mul(K3);
        p += 4;
    }
    let mut h = (h0 ^ h1.rotate_left(17)).wrapping_mul(K0)
        ^ (h2.rotate_left(31) ^ h3.rotate_left(47)).wrapping_mul(K1);
    h = (h ^ (h >> 30)).wrapping_mul(K2);
    h = (h ^ (h >> 27)).wrapping_mul(K3);
    h ^ (h >> 31)
}

/// Fast 4-way unrolled 64-bit hash over all 128 bytes of an instance.
#[inline]
#[doc(hidden)] pub fn hash(i: &Instance) -> u64 {
    hash_words_masked(i, 0)
}

/// Reusable scratch buffers kept by `Damage` and `PresentDamage` across frames.
#[derive(Default)]
#[doc(hidden)] pub struct Scratch {
    #[doc(hidden)] pub old: Vec<u64>,
    #[doc(hidden)] pub new: Vec<u64>,
    #[doc(hidden)] pub counts: Counts,
    #[doc(hidden)] pub each: Vec<[u32; 4]>,
    #[doc(hidden)] pub diffs: Vec<usize>,
    #[doc(hidden)] pub fast_old: Vec<(u64, u32)>,
    #[doc(hidden)] pub fast_new: Vec<(u64, u32)>,
    #[doc(hidden)] pub old_layers: Vec<u64>,
    #[doc(hidden)] pub new_layers: Vec<u64>,
    #[doc(hidden)] pub clip_stack: Vec<[u32; 4]>,
    #[doc(hidden)] pub suffix_occluders: Vec<[u32; 4]>,
    #[doc(hidden)] pub sub_scratch: Vec<[u32; 4]>,
    #[doc(hidden)] pub sym_holes: Vec<[u32; 4]>,
    #[doc(hidden)] pub sym_pairs: Vec<SymPair>,
    #[doc(hidden)] pub small_frames: u8,
    #[doc(hidden)] pub diff_escalated: bool,
    #[doc(hidden)] pub small_peak: usize,
    pub(super) clean_spans: UploadCleanSpans,
}

impl Scratch {
    #[cfg(any(test, feature = "test-hooks"))] #[doc(hidden)] pub fn counts_capacity(&self) -> usize { self.counts.capacity() }
    #[cfg(any(test, feature = "test-hooks"))] #[doc(hidden)] pub fn counts_len(&self) -> usize { self.counts.len() }
    #[cfg(any(test, feature = "test-hooks"))] #[doc(hidden)] pub fn counts_is_empty(&self) -> bool { self.counts.is_empty() }

    /// Shrinks sparse scratch buffers after `SCRATCH_SHRINK_FRAMES` consecutive frames whose peak
    /// usage stays below a quarter of current capacity (above `SCRATCH_MIN_CAP`). Targeting
    /// `max(2 * peak, SCRATCH_MIN_CAP / 2)` keeps hashbrown's rounded bucket capacity at or below
    /// `max(4 * peak, SCRATCH_MIN_CAP)` so steady-state frames do not thrash `shrink_to`.
    fn record_usage(&mut self, used: usize) {
        let limit = used.saturating_mul(4).max(SCRATCH_MIN_CAP);
        let max_cap = self.counts.capacity()
            .max(self.old.capacity())
            .max(self.new.capacity())
            .max(self.each.capacity());
        if max_cap <= limit {
            self.small_frames = 0;
            self.small_peak = 0;
            return;
        }
        self.small_peak = self.small_peak.max(used);
        self.small_frames += 1;
        if self.small_frames >= SCRATCH_SHRINK_FRAMES {
            let target = self.small_peak.saturating_mul(2).max(SCRATCH_MIN_CAP / 2);
            self.counts.clear();
            self.counts.shrink_to(target);
            self.old.clear();
            self.old.shrink_to(target);
            self.new.clear();
            self.new.shrink_to(target);
            self.each.clear();
            self.each.shrink_to(target);
            self.small_frames = 0;
            self.small_peak = 0;
        }
    }
}

#[inline]
fn layer_markers_unchanged(
    old: &[Instance],
    old_h: &[u64],
    new: &[Instance],
    new_h: &[u64],
    counts: &Counts,
) -> bool {
    old.iter().zip(old_h).all(|(inst, h)| {
        !matches!(inst.kind(), Some(Kind::Layer | Kind::LayerEnd)) || counts[h].net == 0
    }) && new.iter().zip(new_h).all(|(inst, h)| {
        !matches!(inst.kind(), Some(Kind::Layer | Kind::LayerEnd)) || counts[h].net == 0
    })
}

fn push_old(inst: &Instance, idx: usize, s: &mut Scratch, has_layer: &mut bool, matched: &mut usize, added: &mut usize) {
    if matches!(inst.kind(), Some(Kind::Layer | Kind::LayerEnd)) { *has_layer = true; }
    let h = hash(inst);
    s.old.push(h);
    let entry = s.counts.entry(h).or_insert(CountEntry {
        net: 0,
        seen_old: true,
        seen_new: false,
        at: idx,
    });
    if entry.net < 0 {
        *added -= 1;
        *matched += 1;
    } else if entry.net == 0 {
        entry.at = idx;
    }
    entry.seen_old = true;
    entry.net += 1;
}

/// Zero-allocation variant of `changed_with_occlude` returning inline [`InlineArea`].
#[doc(hidden)] pub fn changed_with_occlude_inline(
    old_full: &[Instance],
    new_full: &[Instance],
    size: (u32, u32),
    s: &mut Scratch,
    allow_suffix_occlude: bool,
    skip_prefix: usize,
    most_pct: u32,
) -> (InlineArea, bool) {
    let edges = trim_common_edges(old_full, new_full, skip_prefix);
    s.clean_spans = UploadCleanSpans::EMPTY;
    changed_with_edges_inline(old_full, new_full, size, s, allow_suffix_occlude, edges, most_pct)
}

/// Like [`changed_with_occlude_inline`], reusing precomputed `edges = (start, end)` from
/// [`trim_common_edges`].
pub(super) fn changed_with_edges_inline(
    old_full: &[Instance],
    new_full: &[Instance],
    size: (u32, u32),
    s: &mut Scratch,
    allow_suffix_occlude: bool,
    edges: (usize, usize),
    most_pct: u32,
) -> (InlineArea, bool) {
    let clean_spans = std::mem::take(&mut s.clean_spans);
    let (area, raw_unchanged, used) = changed_inner_inline(
        old_full,
        new_full,
        size,
        s,
        true,
        allow_suffix_occlude,
        edges,
        clean_spans.as_slice(),
        most_pct,
    );
    s.record_usage(used);
    (area, raw_unchanged)
}

/// What differs between `old_full` and `new_full`.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn changed(old_full: &[Instance], new_full: &[Instance], size: (u32, u32), s: &mut Scratch) -> Area {
    changed_with_occlude_inline(old_full, new_full, size, s, true, 0, MOST_PCT).0.into_area()
}

/// Test-only entry point exercising [`changed_with_occlude_inline`] with an explicit certified `skip_prefix`.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn changed_with_prefix(
    old_full: &[Instance],
    new_full: &[Instance],
    size: (u32, u32),
    s: &mut Scratch,
    skip_prefix: usize,
) -> Area {
    changed_with_occlude_inline(old_full, new_full, size, s, true, skip_prefix, MOST_PCT).0.into_area()
}

/// Test-only entry point exercising edge trimming and the same-length fast path with normalized
/// certified `clean_spans` (unequal-length slices drop suffix and interior spans).
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn changed_with_clean_spans(
    old_full: &[Instance],
    new_full: &[Instance],
    size: (u32, u32),
    s: &mut Scratch,
    clean_spans: UploadCleanSpans,
) -> Area {
    let (skip_prefix, skip_suffix) = edge_skips(&clean_spans, old_full.len(), new_full.len());
    let edges = trim_common_edges_with_suffix(old_full, new_full, skip_prefix, skip_suffix);
    s.clean_spans = if old_full.len() == new_full.len() {
        clean_spans
    } else {
        UploadCleanSpans::EMPTY
    };
    changed_with_edges_inline(old_full, new_full, size, s, true, edges, MOST_PCT).0.into_area()
}

/// Test-only entry point exercising the general streaming multiset diff directly so unit tests
/// can verify exact parity against the same-length fast path.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn changed_general(old_full: &[Instance], new_full: &[Instance], size: (u32, u32), s: &mut Scratch) -> Area {
    changed_general_with_most(old_full, new_full, size, s, MOST_PCT).0.into_area()
}

/// Test-only entry point exercising the general streaming multiset diff with an explicit `most_pct`.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn changed_general_with_most(
    old_full: &[Instance],
    new_full: &[Instance],
    size: (u32, u32),
    s: &mut Scratch,
    most_pct: u32,
) -> (InlineArea, bool) {
    let edges = trim_common_edges(old_full, new_full, 0);
    s.clean_spans = UploadCleanSpans::EMPTY;
    let (area, raw_unchanged, used) =
        changed_inner_inline(old_full, new_full, size, s, false, true, edges, &[], most_pct);
    s.record_usage(used);
    (area, raw_unchanged)
}

fn rect_yx_lt(a: &[u32; 4], b: &[u32; 4]) -> bool {
    (a[1], a[0], a[3], a[2]) < (b[1], b[0], b[3], b[2])
}

#[doc(hidden)] pub fn finalize_each_inline(each: &mut Vec<[u32; 4]>, size: (u32, u32)) -> InlineArea {
    finalize_each_inline_with_most(each, size, MOST_PCT)
}

#[doc(hidden)] pub fn finalize_each_inline_with_most(each: &mut Vec<[u32; 4]>, size: (u32, u32), most_pct: u32) -> InlineArea {
    // Past 256 changed rects, bin linearly into a coarse spatial grid and merge nearest clusters
    // into at most `RECTS` rectangles instead of sorting every rect or folding distant panes into
    // one window-spanning box that falsely trips `most_pct`.
    if each.len() > 256 {
        return cluster_many_inline(each, size, most_pct);
    }
    rune_core::sort::small_sort_unstable_by(each, rect_yx_lt);
    let mut rects = RectList::new();
    for r in each.iter().copied() { add_inline(&mut rects, r); }
    InlineArea::Rects(rects)
}

fn narrow_with_suffix_inline(
    old_full: &[Instance],
    new_full: &[Instance],
    start: usize,
    end: usize,
    size: (u32, u32),
    rects: RectList<[u32; 4]>,
    s: &mut Scratch,
) -> InlineArea {
    if end == 0 || rects.is_empty() {
        return InlineArea::Rects(rects);
    }
    let dirty_bbox = rects.iter().copied().reduce(join);
    super::occlude::collect_suffix_occluders_in(
        old_full,
        new_full,
        start,
        end,
        size,
        dirty_bbox,
        &mut s.suffix_occluders,
    );
    if s.suffix_occluders.is_empty() {
        return InlineArea::Rects(rects);
    }
    let mut buf = std::mem::take(&mut s.each);
    buf.clear();
    buf.extend_from_slice(&rects);
    let narrowed = super::occlude::subtract_occluders(buf, &s.suffix_occluders, &mut s.sub_scratch);
    let out = RectList::try_from_slice(&narrowed).map_or(InlineArea::All, InlineArea::Rects);
    s.each = narrowed;
    s.each.clear();
    out
}

#[allow(clippy::too_many_arguments)]
fn changed_inner_inline(
    old_full: &[Instance],
    new_full: &[Instance],
    size: (u32, u32),
    s: &mut Scratch,
    allow_fast: bool,
    allow_suffix_occlude: bool,
    edges: (usize, usize),
    clean_spans: &[UploadCleanSpan],
    most_pct: u32,
) -> (InlineArea, bool, usize) {
    s.diff_escalated = false;
    let (start, end) = edges;
    debug_assert!(start <= old_full.len().min(new_full.len()) && end <= old_full.len().min(new_full.len()) - start);
    let (old, new) = (&old_full[start..old_full.len() - end], &new_full[start..new_full.len() - end]);
    if old.is_empty() && new.is_empty() {
        return (InlineArea::Rects(RectList::new()), true, 0);
    }
    if allow_fast && old.len() == new.len() {
        match try_same_len_fast_diff(&old_full[..start], old, new, size, s, most_pct, clean_spans) {
            FastDiffOutcome::Done(area, used) => {
                return match area {
                    InlineArea::Rects(r) if r.is_empty() => (InlineArea::Rects(r), true, used),
                    InlineArea::Rects(r) if allow_suffix_occlude => (narrow_with_suffix_inline(old_full, new_full, start, end, size, r, s), false, used),
                    InlineArea::Rects(r) => (InlineArea::Rects(r), false, used),
                    other => (other, false, used),
                };
            }
            FastDiffOutcome::BulkShifted => {
                return (InlineArea::from_area(middle_union_with_occlude(old_full, new_full, start, end, size, s, Area::Many, allow_suffix_occlude, most_pct)), false, 0);
            }
            FastDiffOutcome::DelegateGeneral => {}
        }
    }
    // Pigeonhole fast bail: adding or removing > MANY instances skips all hashing and map clears.
    if old.len().abs_diff(new.len()) > MANY {
        return (InlineArea::from_area(middle_union_with_occlude(old_full, new_full, start, end, size, s, Area::Many, allow_suffix_occlude, most_pct)), false, 0);
    }
    // Conservation (`removed - added == old.len() - new.len()`): crossing `max_added` guarantees
    // either `added > MANY` or `removed > MANY`.
    let max_added = MANY - old.len().saturating_sub(new.len());
    // Per distinct instance: how many more the old list has than the new, and one index for it.
    // Stream `old` only up to `matched + MANY + 1` while lazily hashing `new`: any un-reordered
    // match with `removed <= MANY` sits within that prefix, so disjoint swaps or scrolls bail
    // after ~`MANY + 1` hashes per side instead of hashing both full slices.
    s.counts.clear();
    s.old.clear();
    s.new.clear();
    let (mut old_next, mut matched, mut added) = (0usize, 0usize, 0usize);
    let mut has_layer = false;
    for (i, inst) in new.iter().enumerate() {
        while old_next < matched.saturating_add(MANY + 1).min(old.len()) {
            push_old(&old[old_next], old_next, s, &mut has_layer, &mut matched, &mut added);
            old_next += 1;
        }
        if matches!(inst.kind(), Some(Kind::Layer | Kind::LayerEnd)) { has_layer = true; }
        let h = hash(inst);
        if let Some(entry) = s.counts.get_mut(&h) {
            if entry.net > 0 {
                matched += 1;
                entry.seen_new = true;
                entry.net -= 1;
            } else {
                added += 1;
                if added > max_added {
                    let used = s.counts.len().max(s.old.len()).max(s.new.len());
                    return (InlineArea::from_area(middle_union_with_occlude(old_full, new_full, start, end, size, s, Area::Many, allow_suffix_occlude, most_pct)), false, used);
                }
                if entry.net == 0 { entry.at = old.len() + i; }
                entry.seen_new = true;
                entry.net -= 1;
            }
        } else {
            added += 1;
            if added > max_added {
                let used = s.counts.len().max(s.old.len()).max(s.new.len());
                return (InlineArea::from_area(middle_union_with_occlude(old_full, new_full, start, end, size, s, Area::Many, allow_suffix_occlude, most_pct)), false, used);
            }
            s.counts.insert(h, CountEntry {
                net: -1,
                seen_old: false,
                seen_new: true,
                at: old.len() + i,
            });
        }
        s.new.push(h);
    }
    while old_next < old.len() {
        push_old(&old[old_next], old_next, s, &mut has_layer, &mut matched, &mut added);
        old_next += 1;
    }
    let hash_used = s.counts.len().max(s.old.len()).max(s.new.len());
    // The instances both lists have, in order: if reordered, bound the differing middle slice as
    // a single union rectangle when safe and within `MOST`.
    let counts = &s.counts;
    s.each.clear();
    s.sym_holes.clear();
    s.sym_pairs.clear();
    let mut layers_safe: Option<bool> = None;
    if !has_layer {
        let mut j = 0;
        let (mut old_gap, mut new_gap) = (0usize, 0usize);
        for (i, &h) in s.old.iter().enumerate() {
            if counts[&h].net != 0 { continue; }
            if j < s.new.len() && s.new[j] == h {
                if old_gap < i
                    && new_gap < j
                    && *layers_safe.get_or_insert_with(|| middle_layers_safe(&old_full[..start], old, new, true))
                {
                    flat_rect::collect_gap_pairs(
                        old, new, &s.old, &s.new, counts, old_gap..i, new_gap..j, size,
                        &mut s.sym_pairs,
                    );
                }
                j += 1;
                old_gap = i + 1;
                new_gap = j;
                continue;
            }
            while j < s.new.len() && counts[&s.new[j]].net != 0 { j += 1; }
            if j >= s.new.len() || s.new[j] != h {
                return (InlineArea::from_area(middle_union_with_occlude(old_full, new_full, start, end, size, s, Area::All, allow_suffix_occlude, most_pct)), false, hash_used);
            }
            if old_gap < i
                && new_gap < j
                && *layers_safe.get_or_insert_with(|| middle_layers_safe(&old_full[..start], old, new, true))
            {
                flat_rect::collect_gap_pairs(
                    old, new, &s.old, &s.new, counts, old_gap..i, new_gap..j, size,
                    &mut s.sym_pairs,
                );
            }
            j += 1;
            old_gap = i + 1;
            new_gap = j;
        }
        if s.new[j..].iter().any(|h| counts[h].net == 0) {
            return (InlineArea::from_area(middle_union_with_occlude(old_full, new_full, start, end, size, s, Area::All, allow_suffix_occlude, most_pct)), false, hash_used);
        }
        if old_gap < s.old.len()
            && new_gap < s.new.len()
            && *layers_safe.get_or_insert_with(|| middle_layers_safe(&old_full[..start], old, new, true))
        {
            flat_rect::collect_gap_pairs(
                old, new, &s.old, &s.new, counts, old_gap..s.old.len(), new_gap..s.new.len(), size,
                &mut s.sym_pairs,
            );
        }
    } else {
        s.old_layers.clear();
        s.new_layers.clear();
        let (mut old_base, mut new_base) = (0i32, 0i32);
        let mut j = 0;
        let (mut old_gap, mut new_gap) = (0usize, 0usize);
        for (i, &h) in s.old.iter().enumerate() {
            if counts[&h].net != 0 {
                step_layer_stack(&old[i], h, &mut old_base, &mut s.old_layers);
                continue;
            }
            while j < s.new.len() && counts[&s.new[j]].net != 0 {
                step_layer_stack(&new[j], s.new[j], &mut new_base, &mut s.new_layers);
                j += 1;
            }
            if j >= s.new.len() || s.new[j] != h {
                let used = hash_used.max(s.each.len());
                return (InlineArea::from_area(middle_union_with_occlude(old_full, new_full, start, end, size, s, Area::All, allow_suffix_occlude, most_pct)), false, used);
            }
            if old_gap < i
                && new_gap < j
                && *layers_safe.get_or_insert_with(|| {
                    let unchanged = layer_markers_unchanged(old, &s.old, new, &s.new, counts);
                    middle_layers_safe(&old_full[..start], old, new, unchanged)
                })
            {
                flat_rect::collect_gap_pairs(
                    old, new, &s.old, &s.new, counts, old_gap..i, new_gap..j, size,
                    &mut s.sym_pairs,
                );
            }
            if (old_base != new_base || s.old_layers != s.new_layers)
                && let Some(r) = bounds(&old[i], size)
            {
                s.each.push(r);
            }
            step_layer_stack(&old[i], h, &mut old_base, &mut s.old_layers);
            step_layer_stack(&new[j], s.new[j], &mut new_base, &mut s.new_layers);
            j += 1;
            old_gap = i + 1;
            new_gap = j;
        }
        for (k, &h) in s.new[j..].iter().enumerate() {
            if counts[&h].net == 0 {
                let used = hash_used.max(s.each.len());
                return (InlineArea::from_area(middle_union_with_occlude(old_full, new_full, start, end, size, s, Area::All, allow_suffix_occlude, most_pct)), false, used);
            }
            step_layer_stack(&new[j + k], h, &mut new_base, &mut s.new_layers);
        }
        if old_base != new_base
            || (s.old_layers != s.new_layers
                && s.old_layers.iter().all(|h| counts[h].net == 0)
                && s.new_layers.iter().all(|h| counts[h].net == 0))
        {
            return (InlineArea::All, false, hash_used.max(s.each.len()));
        }
        if old_gap < s.old.len()
            && new_gap < s.new.len()
            && *layers_safe.get_or_insert_with(|| {
                let unchanged = layer_markers_unchanged(old, &s.old, new, &s.new, counts);
                middle_layers_safe(&old_full[..start], old, new, unchanged)
            })
        {
            flat_rect::collect_gap_pairs(
                old, new, &s.old, &s.new, counts, old_gap..s.old.len(), new_gap..s.new.len(), size,
                &mut s.sym_pairs,
            );
        }
    }
    // Emit thin exterior strips for paired resizing opaque `Kind::Rect`s before remaining diffs.
    for &pair in &s.sym_pairs {
        push_sym_diff_strips(
            &old[pair.old_idx],
            &new[pair.new_idx],
            pair.inter,
            size,
            &mut s.each,
            &mut s.sym_holes,
        );
    }
    // In reading order, so neighbours gather before rectangles run out.
    if s.sym_pairs.is_empty() {
        s.each.extend(counts.values().filter(|e| e.net != 0).filter_map(|e| {
            let inst = if e.at < old.len() { &old[e.at] } else { &new[e.at - old.len()] };
            if inst.kind() == Some(Kind::Layer) { return None; }
            bounds(inst, size)
        }));
    } else {
        // Suppress only exact paired occurrence indices (never globally by hash) so hash
        // collisions or unmatched excess occurrences still emit full bounds.
        let paired = &s.sym_pairs;
        for (i, &h) in s.old.iter().enumerate() {
            if counts[&h].net <= 0 || paired.iter().any(|p| p.old_idx == i) {
                continue;
            }
            if old[i].kind() != Some(Kind::Layer)
                && let Some(r) = bounds(&old[i], size)
            {
                s.each.push(r);
            }
        }
        for (j, &h) in s.new.iter().enumerate() {
            if counts[&h].net >= 0 || paired.iter().any(|p| p.new_idx == j) {
                continue;
            }
            if new[j].kind() != Some(Kind::Layer)
                && let Some(r) = bounds(&new[j], size)
            {
                s.each.push(r);
            }
        }
    }
    // A changed group marker composites its entire scope (including shadows, overflowing children,
    // and nested groups), which may extend past the trimmed middle slice into the common suffix.
    if (has_layer || prefix_has_open_spatial_layer(&old_full[..start]))
        && (!expand_changed_layers(old_full, start, &s.old, counts, size, &mut s.clip_stack, &mut s.each)
            || !expand_changed_layers(new_full, start, &s.new, counts, size, &mut s.clip_stack, &mut s.each))
    {
        return (InlineArea::All, false, hash_used.max(s.each.len()));
    }
    let used = hash_used.max(s.each.len());
    let raw_unchanged = s.each.is_empty();
    let area = match if s.sym_holes.is_empty() {
        finalize_each_inline_with_most(&mut s.each, size, most_pct)
    } else {
        finalize_with_holes_inline(&mut s.each, &s.sym_holes, size)
    } {
        InlineArea::Rects(r) if !raw_unchanged && allow_suffix_occlude => narrow_with_suffix_inline(old_full, new_full, start, end, size, r, s),
        other => other,
    };
    (area, raw_unchanged, used)
}

/// Pixel bounds of a layer marker's clip rect (with the same 1 px margin as `bounds`),
/// or `[0; 4]` when empty.
#[doc(hidden)] pub fn clip_bounds(c: [f32; 4], size: (u32, u32)) -> [u32; 4] {
    let x0 = (c[0] - 1.0).floor().max(0.0).min(size.0 as f32);
    let y0 = (c[1] - 1.0).floor().max(0.0).min(size.1 as f32);
    let x1 = (c[2] + 1.0).ceil().max(0.0).min(size.0 as f32);
    let y1 = (c[3] + 1.0).ceil().max(0.0).min(size.1 as f32);
    if x1 > x0 && y1 > y0 { [x0 as u32, y0 as u32, x1 as u32, y1 as u32] } else { [0; 4] }
}

#[doc(hidden)] pub fn intersect_rect(a: [u32; 4], b: [u32; 4]) -> Option<[u32; 4]> {
    let r = [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])];
    (r[2] > r[0] && r[3] > r[1]).then_some(r)
}

#[doc(hidden)] pub fn push_near(rects: &mut Vec<[u32; 4]>, mut r: [u32; 4]) {
    while let Some(i) = rects.iter().position(|q| near(*q, r)) {
        r = join(rects.swap_remove(i), r);
    }
    rects.push(r);
}

fn push_near_stack<const N: usize>(rects: &mut [[u32; 4]; N], len: &mut usize, mut r: [u32; 4]) {
    while let Some(i) = rects[..*len].iter().position(|q| near(*q, r)) {
        *len -= 1;
        let q = rects[i];
        rects[i] = rects[*len];
        r = join(q, r);
    }
    rects[*len] = r;
    *len += 1;
}

/// Stack-backed equivalent of [`cluster_many`] with zero heap allocations.
#[doc(hidden)] pub fn cluster_many_inline(each: &[[u32; 4]], size: (u32, u32), most_pct: u32) -> InlineArea {
    const GRID: usize = 8;
    const CELLS: usize = GRID * GRID;
    if size.0 == 0 || size.1 == 0 {
        return InlineArea::Rects(RectList::new());
    }
    let mut buckets: [Option<[u32; 4]>; CELLS] = [None; CELLS];
    let (w2, h2) = (u64::from(size.0) * 2, u64::from(size.1) * 2);
    for &r in each {
        let bx = (((u64::from(r[0]) + u64::from(r[2])) * GRID as u64) / w2).min((GRID - 1) as u64) as usize;
        let by = (((u64::from(r[1]) + u64::from(r[3])) * GRID as u64) / h2).min((GRID - 1) as u64) as usize;
        let slot = &mut buckets[by * GRID + bx];
        *slot = Some(slot.map_or(r, |b| join(b, r)));
    }
    let mut rects = [[0u32; 4]; CELLS];
    let mut len = 0usize;
    for b in buckets.into_iter().flatten() {
        push_near_stack(&mut rects, &mut len, b);
    }
    while len > RECTS {
        let total: u64 = rects[..len].iter().map(|&r| area_u64(r)).sum();
        if exceeds_most_pct(total, size, most_pct) {
            return InlineArea::Rects(
                rects[..len]
                    .iter()
                    .copied()
                    .reduce(join)
                    .map_or_else(RectList::new, RectList::single),
            );
        }
        let mut best = (u64::MAX, 0usize, 1usize);
        for a in 0..len {
            let area_a = area_u64(rects[a]);
            for b in a + 1..len {
                let waste = area_u64(join(rects[a], rects[b]))
                    .saturating_sub(area_a)
                    .saturating_sub(area_u64(rects[b]));
                if waste < best.0 {
                    best = (waste, a, b);
                    if waste == 0 {
                        break;
                    }
                }
            }
        }
        len -= 1;
        let rb = rects[best.2];
        rects[best.2] = rects[len];
        len -= 1;
        let ra = rects[best.1];
        rects[best.1] = rects[len];
        push_near_stack(&mut rects, &mut len, join(ra, rb));
    }
    RectList::try_from_slice(&rects[..len]).map_or(InlineArea::All, InlineArea::Rects)
}

/// Clusters more than 256 dirty rectangles into at most `RECTS` non-overlapping, non-`near` bounds
/// using an 8x8 spatial grid and minimum-waste greedy merging, returning a single union early when
/// the disjoint cluster area already exceeds `most_pct` percent of `size`.
#[doc(hidden)] pub fn cluster_many(each: &[[u32; 4]], size: (u32, u32), most_pct: u32) -> Vec<[u32; 4]> {
    match cluster_many_inline(each, size, most_pct) {
        InlineArea::Rects(r) => r.to_vec(),
        InlineArea::All | InlineArea::Many => each.iter().copied().reduce(join).into_iter().collect(),
    }
}

/// Inline equivalent of [`add`] operating on a stack-backed [`RectList`].
#[doc(hidden)] pub fn add_inline(rects: &mut RectList<[u32; 4]>, r: [u32; 4]) {
    if let Some(i) = rects.iter().position(|q| near(*q, r)) {
        let merged = join(rects.swap_remove(i), r);
        return add_inline(rects, merged);
    }
    if rects.try_push(r) { return; }
    let grow = |q: [u32; 4]| area_u64(join(q, r)) - area_u64(q);
    let i = (0..rects.len()).min_by_key(|&i| grow(rects[i])).unwrap_or(0);
    let merged = join(rects.swap_remove(i), r);
    add_inline(rects, merged);
}

/// Adds `r` to `rects`: into one it touches, or as its own until there are `RECTS`, then into
/// the one it grows least.
#[doc(hidden)] pub fn add(rects: &mut Vec<[u32; 4]>, r: [u32; 4]) {
    if let Some(i) = rects.iter().position(|q| near(*q, r)) {
        let merged = join(rects.swap_remove(i), r);
        return add(rects, merged);
    }
    if rects.len() < RECTS { rects.push(r); return; }
    let grow = |q: [u32; 4]| area_u64(join(q, r)) - area_u64(q);
    let i = (0..rects.len()).min_by_key(|&i| grow(rects[i])).unwrap_or(0);
    let merged = join(rects.swap_remove(i), r);
    add(rects, merged);
}

/// Whether two rectangles overlap or lie within 16 pixels of each other.
#[doc(hidden)] pub fn near(a: [u32; 4], b: [u32; 4]) -> bool {
    a[0] <= b[2].saturating_add(16) && b[0] <= a[2].saturating_add(16) && a[1] <= b[3].saturating_add(16) && b[1] <= a[3].saturating_add(16)
}

#[doc(hidden)] pub fn join(a: [u32; 4], b: [u32; 4]) -> [u32; 4] { [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])] }

#[doc(hidden)] pub fn bounds_from_quad(x0: f32, y0: f32, x1: f32, y1: f32, c: [f32; 4], size: (u32, u32)) -> Option<[u32; 4]> {
    if x1 <= x0 || y1 <= y0 { return None; }
    let (x0, y0) = ((x0.max(c[0]) - 1.0).floor().max(0.0), (y0.max(c[1]) - 1.0).floor().max(0.0));
    let (x1, y1) = ((x1.min(c[2]) + 1.0).ceil().min(size.0 as f32), (y1.min(c[3]) + 1.0).ceil().min(size.1 as f32));
    (x1 > x0 && y1 > y0).then_some([x0 as u32, y0 as u32, x1 as u32, y1 as u32])
}

/// The pixels an instance can touch: its quad as the shader grows it, inside its clip.
#[doc(hidden)] pub fn bounds(i: &Instance, size: (u32, u32)) -> Option<[u32; 4]> {
    let (x0, y0, x1, y1) = i.damage_quad_bounds()?;
    bounds_from_quad(x0, y0, x1, y1, i.clip, size)
}

/// Like [`bounds`], returning `None` when the clip or quad contains `NaN`.
#[doc(hidden)] pub fn checked_bounds(i: &Instance, size: (u32, u32)) -> Option<Option<[u32; 4]>> {
    if i.clip.iter().any(|v| v.is_nan()) { return None; }
    let Some((x0, y0, x1, y1)) = i.damage_quad_bounds() else { return Some(None); };
    if [x0, y0, x1, y1].iter().any(|v| v.is_nan()) { return None; }
    Some(bounds_from_quad(x0, y0, x1, y1, i.clip, size))
}

#[doc(hidden)] pub fn area_u64(r: [u32; 4]) -> u64 { u64::from(r[2] - r[0]) * u64::from(r[3] - r[1]) }
