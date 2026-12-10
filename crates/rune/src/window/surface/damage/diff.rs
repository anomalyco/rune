//! Instance diffing, layer-scope expansion, middle-slice union bounding, and spatial clustering
//! for [`super::Damage`] and [`super::PresentDamage`].

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use crate::render::{INSTANCE_WORDS, Instance, Kind};

use super::{Area, MANY, MOST, RECTS, SCRATCH_MIN_CAP, SCRATCH_SHRINK_FRAMES};

#[path = "primitive_clusters.rs"]
mod primitive_clusters;

/// Block size for vectorized equal-chunk skipping on the same-length fast path (`64 * 128 B = 8 KiB`).
const FAST_BLOCK: usize = 64;
/// Maximum mismatched indices handled on the zero-HashMap same-length fast path before delegating
/// to the general streaming multiset diff (`< MANY` so the exact `MANY` boundary and `> MANY`
/// shifted/disjoint slices keep using the streaming multiset path).
const FAST_DIFF_MAX: usize = MANY - 1;
/// Stack-only mismatch limit for the same-length fast path (covers typical steady-state frames
/// with a few animated elements without touching heap hash buffers).
const FAST_STACK_MAX: usize = 16;

type Counts = HashMap<u64, (i32, usize), BuildHasherDefault<Hashed>>;

/// The map's keys are hashes already, mixed once more: FNV's multiply carries only upward, so its
/// low bits, which pick the bucket, come from the words' low bits alone, and most instances share
/// those (whole-pixel rects and clips). Unmixed, a scrolled list's thousands of instances fell in
/// a few long probe chains.
#[derive(Default)]
struct Hashed(u64);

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

/// FNV-1a over an instance's 32 words: a few ns, against SipHash's ~100.
fn hash(i: &Instance) -> u64 {
    bytemuck::cast_ref::<Instance, [u32; INSTANCE_WORDS]>(i)
        .iter()
        .fold(0xcbf2_9ce4_8422_2325u64, |h, w| (h ^ u64::from(*w)).wrapping_mul(0x0100_0000_01b3))
}

/// Whether two equally long instance slices hold the same bytes. Folds XORs per word so the loop
/// auto-vectorizes across instances instead of branching per element.
#[inline]
fn same_block(a: &[Instance], b: &[Instance]) -> bool {
    let words = |l| bytemuck::cast_slice::<Instance, [u32; INSTANCE_WORDS]>(l);
    let mut acc = [0u32; INSTANCE_WORDS];
    for (x, y) in words(a).iter().zip(words(b)) {
        for j in 0..INSTANCE_WORDS {
            acc[j] |= x[j] ^ y[j];
        }
    }
    acc == [0; INSTANCE_WORDS]
}

/// Reusable scratch buffers kept by `Damage` and `PresentDamage` across frames.
#[derive(Default)]
pub(super) struct Scratch {
    pub(super) old: Vec<u64>,
    pub(super) new: Vec<u64>,
    counts: Counts,
    pub(super) each: Vec<[u32; 4]>,
    diffs: Vec<usize>,
    fast_old: Vec<(u64, usize)>,
    fast_new: Vec<(u64, usize)>,
    old_layers: Vec<u64>,
    new_layers: Vec<u64>,
    pub(super) clip_stack: Vec<[u32; 4]>,
    suffix_occluders: Vec<[u32; 4]>,
    sub_scratch: Vec<[u32; 4]>,
    pub(super) small_frames: u8,
    small_peak: usize,
}

impl Scratch {
    #[cfg(test)] pub(super) fn counts_capacity(&self) -> usize { self.counts.capacity() }
    #[cfg(test)] pub(super) fn counts_len(&self) -> usize { self.counts.len() }
    #[cfg(test)] pub(super) fn counts_is_empty(&self) -> bool { self.counts.is_empty() }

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

fn push_old(inst: &Instance, idx: usize, s: &mut Scratch, has_layer: &mut bool, matched: &mut usize, added: &mut usize) {
    if matches!(inst.kind(), Some(Kind::Layer | Kind::LayerEnd)) { *has_layer = true; }
    let h = hash(inst);
    s.old.push(h);
    let entry = s.counts.entry(h).or_insert((0, idx));
    if entry.0 < 0 {
        *added -= 1;
        *matched += 1;
    } else if entry.0 == 0 {
        entry.1 = idx;
    }
    entry.0 += 1;
}

/// What differs between `old_full` and `new_full`, optionally subtracting static opaque overlays
/// in the byte-identical suffix. Returns `(area, raw_unchanged)` where `raw_unchanged` is true
/// only when the un-subtracted diff found zero changed rectangles.
pub(super) fn changed_with_occlude(
    old_full: &[Instance],
    new_full: &[Instance],
    size: (u32, u32),
    s: &mut Scratch,
    allow_suffix_occlude: bool,
) -> (Area, bool) {
    let (area, raw_unchanged, used) = changed_inner(old_full, new_full, size, s, true, allow_suffix_occlude);
    s.record_usage(used);
    (area, raw_unchanged)
}

/// What differs between `old_full` and `new_full`.
#[cfg(test)]
pub(super) fn changed(old_full: &[Instance], new_full: &[Instance], size: (u32, u32), s: &mut Scratch) -> Area {
    changed_with_occlude(old_full, new_full, size, s, true).0
}

/// Test-only entry point exercising the general streaming multiset diff directly so unit tests
/// can verify exact parity against the same-length fast path.
#[cfg(test)]
pub(super) fn changed_general(old_full: &[Instance], new_full: &[Instance], size: (u32, u32), s: &mut Scratch) -> Area {
    let (area, _, used) = changed_inner(old_full, new_full, size, s, false, true);
    s.record_usage(used);
    area
}

/// Zero-HashMap fast path for equal-length trimmed slices `old` and `new`.
///
/// When `old.len() == new.len()`, byte-identical indices contribute `+1 - 1 = 0` to multiset counts
/// and appear at the same relative position in both lists. Skipping identical `FAST_BLOCK`-sized
/// chunks avoids hashing and probing `~2N` instances when two distant elements animate (e.g. a
/// sidebar spinner and a composer caret).
///
/// Returns `None` (delegating cleanly to the general multiset diff) whenever:
/// - mismatched indices reach `FAST_DIFF_MAX`,
/// - any mismatched entry is `Kind::Layer` or `Kind::LayerEnd` (which can alter enclosing layer
///   stacks or require full-scope expansion), or
/// - any hash in the mismatched subset cancels to net count `0` (e.g. swaps `[A, B] -> [B, A]` or
///   moves across unchanged middle items that require the full order check).
fn try_same_len_fast_diff(
    old: &[Instance],
    new: &[Instance],
    size: (u32, u32),
    s: &mut Scratch,
) -> Option<(Area, usize)> {
    debug_assert_eq!(old.len(), new.len());
    s.diffs.clear();
    let mut offset = 0usize;
    while offset < old.len() {
        let chunk_end = (offset + FAST_BLOCK).min(old.len());
        if same_block(&old[offset..chunk_end], &new[offset..chunk_end]) {
            offset = chunk_end;
            continue;
        }
        for i in offset..chunk_end {
            if bytemuck::bytes_of(&old[i]) != bytemuck::bytes_of(&new[i]) {
                if s.diffs.len() >= FAST_DIFF_MAX {
                    return None;
                }
                if matches!(old[i].kind(), Some(Kind::Layer | Kind::LayerEnd))
                    || matches!(new[i].kind(), Some(Kind::Layer | Kind::LayerEnd))
                {
                    return None;
                }
                s.diffs.push(i);
            }
        }
        offset = chunk_end;
    }
    let m = s.diffs.len();
    if m == 0 {
        return Some((Area::Rects(Vec::new()), 0));
    }
    s.each.clear();
    if m <= FAST_STACK_MAX {
        let mut old_h = [0u64; FAST_STACK_MAX];
        let mut new_h = [0u64; FAST_STACK_MAX];
        for (k, &i) in s.diffs.iter().enumerate() {
            old_h[k] = hash(&old[i]);
            new_h[k] = hash(&new[i]);
        }
        for a in 0..m {
            let h = old_h[a];
            if new_h[..m].contains(&h) {
                let old_c = old_h[..m].iter().filter(|&&x| x == h).count();
                let new_c = new_h[..m].iter().filter(|&&x| x == h).count();
                if old_c == new_c {
                    return None;
                }
            }
        }
        for a in 0..m {
            let h = old_h[a];
            if !old_h[..a].contains(&h)
                && let Some(r) = bounds(&old[s.diffs[a]], size)
            {
                s.each.push(r);
            }
        }
        for b in 0..m {
            let h = new_h[b];
            if !new_h[..b].contains(&h)
                && !old_h[..m].contains(&h)
                && let Some(r) = bounds(&new[s.diffs[b]], size)
            {
                s.each.push(r);
            }
        }
    } else {
        s.fast_old.clear();
        s.fast_new.clear();
        for &i in &s.diffs {
            s.fast_old.push((hash(&old[i]), i));
            s.fast_new.push((hash(&new[i]), i));
        }
        s.fast_old.sort_unstable_by_key(|&(h, _)| h);
        s.fast_new.sort_unstable_by_key(|&(h, _)| h);
        let (mut oi, mut ni) = (0usize, 0usize);
        while oi < m || ni < m {
            let next_h = match (oi < m, ni < m) {
                (true, true) => s.fast_old[oi].0.min(s.fast_new[ni].0),
                (true, false) => s.fast_old[oi].0,
                (false, true) => s.fast_new[ni].0,
                (false, false) => unreachable!(),
            };
            let o_start = oi;
            while oi < m && s.fast_old[oi].0 == next_h { oi += 1; }
            let n_start = ni;
            while ni < m && s.fast_new[ni].0 == next_h { ni += 1; }
            let o_cnt = oi - o_start;
            let n_cnt = ni - n_start;
            if o_cnt == n_cnt {
                return None;
            }
            let inst = if o_cnt > 0 { &old[s.fast_old[o_start].1] } else { &new[s.fast_new[n_start].1] };
            if let Some(r) = bounds(inst, size) {
                s.each.push(r);
            }
        }
    }
    let used = m.max(s.each.len());
    Some((finalize_each(&mut s.each, size), used))
}

fn finalize_each(each: &mut Vec<[u32; 4]>, size: (u32, u32)) -> Area {
    // Past 256 changed rects, bin linearly into a coarse spatial grid and merge nearest clusters
    // into at most `RECTS` rectangles instead of sorting every rect or folding distant panes into
    // one window-spanning box that falsely trips `MOST`.
    if each.len() > 256 {
        return Area::Rects(cluster_many(each, size));
    }
    each.sort_unstable_by_key(|r| (r[1], r[0], r[3], r[2]));
    let mut rects = Vec::new();
    for r in each.iter().copied() { add(&mut rects, r); }
    Area::Rects(rects)
}

fn narrow_with_suffix(
    old_full: &[Instance],
    new_full: &[Instance],
    start: usize,
    end: usize,
    size: (u32, u32),
    rects: Vec<[u32; 4]>,
    s: &mut Scratch,
) -> Vec<[u32; 4]> {
    if end == 0 || rects.is_empty() {
        return rects;
    }
    super::occlude::collect_suffix_occluders(old_full, new_full, start, end, size, &mut s.suffix_occluders);
    super::occlude::subtract_occluders(rects, &s.suffix_occluders, &mut s.sub_scratch)
}

fn changed_inner(
    old_full: &[Instance],
    new_full: &[Instance],
    size: (u32, u32),
    s: &mut Scratch,
    allow_fast: bool,
    allow_suffix_occlude: bool,
) -> (Area, bool, usize) {
    fn bytes(i: &Instance) -> &[u8] { bytemuck::bytes_of(i) }
    let start = old_full.iter().zip(new_full).take_while(|(a, b)| bytes(a) == bytes(b)).count();
    let end = old_full[start..].iter().rev().zip(new_full[start..].iter().rev()).take_while(|(a, b)| bytes(a) == bytes(b)).count();
    let (old, new) = (&old_full[start..old_full.len() - end], &new_full[start..new_full.len() - end]);
    if old.is_empty() && new.is_empty() {
        return (Area::Rects(Vec::new()), true, 0);
    }
    if allow_fast && old.len() == new.len()
        && let Some((area, used)) = try_same_len_fast_diff(old, new, size, s)
    {
        return match area {
            Area::Rects(r) if r.is_empty() => (Area::Rects(r), true, used),
            Area::Rects(r) if allow_suffix_occlude => (Area::Rects(narrow_with_suffix(old_full, new_full, start, end, size, r, s)), false, used),
            Area::Rects(r) => (Area::Rects(r), false, used),
            other => (other, false, used),
        };
    }
    // Pigeonhole fast bail: adding or removing > MANY instances skips all hashing and map clears.
    if old.len().abs_diff(new.len()) > MANY {
        return (middle_union_with_occlude(old_full, new_full, start, end, size, s, Area::Many, allow_suffix_occlude), false, 0);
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
            if entry.0 > 0 {
                matched += 1;
                entry.0 -= 1;
            } else {
                added += 1;
                if added > max_added {
                    let used = s.counts.len().max(s.old.len()).max(s.new.len());
                    return (middle_union_with_occlude(old_full, new_full, start, end, size, s, Area::Many, allow_suffix_occlude), false, used);
                }
                if entry.0 == 0 { entry.1 = old.len() + i; }
                entry.0 -= 1;
            }
        } else {
            added += 1;
            if added > max_added {
                let used = s.counts.len().max(s.old.len()).max(s.new.len());
                return (middle_union_with_occlude(old_full, new_full, start, end, size, s, Area::Many, allow_suffix_occlude), false, used);
            }
            s.counts.insert(h, (-1, old.len() + i));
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
    if !has_layer {
        let mut j = 0;
        for &h in &s.old {
            if counts[&h].0 != 0 { continue; }
            if j < s.new.len() && s.new[j] == h { j += 1; continue; }
            while j < s.new.len() && counts[&s.new[j]].0 != 0 { j += 1; }
            if j >= s.new.len() || s.new[j] != h {
                return (middle_union_with_occlude(old_full, new_full, start, end, size, s, Area::All, allow_suffix_occlude), false, hash_used);
            }
            j += 1;
        }
        if s.new[j..].iter().any(|h| counts[h].0 == 0) {
            return (middle_union_with_occlude(old_full, new_full, start, end, size, s, Area::All, allow_suffix_occlude), false, hash_used);
        }
    } else {
        s.old_layers.clear();
        s.new_layers.clear();
        let (mut old_base, mut new_base) = (0i32, 0i32);
        let mut j = 0;
        for (i, &h) in s.old.iter().enumerate() {
            if counts[&h].0 != 0 {
                step_layer_stack(&old[i], h, &mut old_base, &mut s.old_layers);
                continue;
            }
            while j < s.new.len() && counts[&s.new[j]].0 != 0 {
                step_layer_stack(&new[j], s.new[j], &mut new_base, &mut s.new_layers);
                j += 1;
            }
            if j >= s.new.len() || s.new[j] != h {
                let used = hash_used.max(s.each.len());
                return (middle_union_with_occlude(old_full, new_full, start, end, size, s, Area::All, allow_suffix_occlude), false, used);
            }
            if (old_base != new_base || s.old_layers != s.new_layers)
                && let Some(r) = bounds(&old[i], size)
            {
                s.each.push(r);
            }
            step_layer_stack(&old[i], h, &mut old_base, &mut s.old_layers);
            step_layer_stack(&new[j], s.new[j], &mut new_base, &mut s.new_layers);
            j += 1;
        }
        for (k, &h) in s.new[j..].iter().enumerate() {
            if counts[&h].0 == 0 {
                let used = hash_used.max(s.each.len());
                return (middle_union_with_occlude(old_full, new_full, start, end, size, s, Area::All, allow_suffix_occlude), false, used);
            }
            step_layer_stack(&new[j + k], h, &mut new_base, &mut s.new_layers);
        }
        if old_base != new_base
            || (s.old_layers != s.new_layers
                && s.old_layers.iter().all(|h| counts[h].0 == 0)
                && s.new_layers.iter().all(|h| counts[h].0 == 0))
        {
            return (Area::All, false, hash_used.max(s.each.len()));
        }
    }
    // In reading order, so neighbours gather before rectangles run out.
    s.each.extend(counts.values().filter(|(n, _)| *n != 0).filter_map(|(_, at)| {
        let inst = if *at < old.len() { &old[*at] } else { &new[*at - old.len()] };
        if inst.kind() == Some(Kind::Layer) { return None; }
        bounds(inst, size)
    }));
    // A changed group marker composites its entire scope (including shadows, overflowing children,
    // and nested groups), which may extend past the trimmed middle slice into the common suffix.
    if has_layer
        && (!expand_changed_layers(old_full, start, &s.old, counts, size, &mut s.clip_stack, &mut s.each)
            || !expand_changed_layers(new_full, start, &s.new, counts, size, &mut s.clip_stack, &mut s.each))
    {
        return (Area::All, false, hash_used.max(s.each.len()));
    }
    let used = hash_used.max(s.each.len());
    let raw_unchanged = s.each.is_empty();
    let area = match finalize_each(&mut s.each, size) {
        Area::Rects(r) if !raw_unchanged && allow_suffix_occlude => Area::Rects(narrow_with_suffix(old_full, new_full, start, end, size, r, s)),
        other => other,
    };
    (area, raw_unchanged, used)
}

#[derive(Clone, Copy)]
struct UnionCtx { size: (u32, u32), prefix_clip: Option<[u32; 4]>, max_area: f32, check_max: bool }

enum MiddleStep { Done(usize), Most, Unsafe }

/// Pointwise `Kind::Layer` check (no blur, rotation, or custom element shader; `params[3]` is
/// `0.0` plain or `1.0` `El::cache`).
pub(super) fn layer_is_in_place(inst: &Instance) -> bool {
    inst.params[2].is_finite() && inst.params[2] <= 0.0 && inst.border[1] == 0.0 && (inst.params[3] == 0.0 || inst.params[3] == 1.0)
}

/// Validates open `Kind::Layer` scopes in `prefix` and returns their intersected clip, or `None`
/// if an unclosed prefix layer is non-pointwise, has a `NaN` clip, or pops past depth zero.
fn prefix_layer_clip(prefix: &[Instance], size: (u32, u32), clip_stack: &mut Vec<[u32; 4]>) -> Option<Option<[u32; 4]>> {
    clip_stack.clear();
    let mut unsafe_depth: Option<usize> = None;
    for inst in prefix {
        match inst.kind() {
            Some(Kind::Layer) => {
                if unsafe_depth.is_none() && (!layer_is_in_place(inst) || inst.clip.iter().any(|v| v.is_nan())) {
                    unsafe_depth = Some(clip_stack.len());
                }
                let clip = clip_bounds(inst.clip, size);
                clip_stack.push(clip_stack.last().map_or(clip, |&p| intersect_rect(p, clip).unwrap_or([0; 4])));
            }
            Some(Kind::LayerEnd) => {
                clip_stack.pop()?;
                if unsafe_depth == Some(clip_stack.len()) { unsafe_depth = None; }
            }
            _ => {}
        }
    }
    unsafe_depth.is_none().then(|| clip_stack.last().copied())
}

/// Walks `full[start..slice_end]` and any suffix tail needed to close layers opened in that slice.
fn accumulate_slice_union(
    full: &[Instance], start: usize, slice_end: usize, ctx: UnionCtx,
    clip_stack: &mut Vec<[u32; 4]>, acc: &mut Option<[u32; 4]>,
) -> MiddleStep {
    clip_stack.clear();
    let mut k = start;
    while k < slice_end || !clip_stack.is_empty() {
        let Some(inst) = full.get(k) else { return MiddleStep::Unsafe; };
        let active_clip = clip_stack.last().copied().or(ctx.prefix_clip);
        let clip_for_inst = match inst.kind() {
            Some(Kind::Layer) => {
                if !layer_is_in_place(inst) || inst.clip.iter().any(|v| v.is_nan()) { return MiddleStep::Unsafe; }
                let layer_clip = clip_bounds(inst.clip, ctx.size);
                let next = active_clip.map_or(layer_clip, |p| intersect_rect(p, layer_clip).unwrap_or([0; 4]));
                clip_stack.push(next);
                Some(next)
            }
            Some(Kind::LayerEnd) => {
                if clip_stack.pop().is_none() { return MiddleStep::Unsafe; }
                k += 1;
                continue;
            }
            Some(Kind::Effect | Kind::BackdropBlur) | None => return MiddleStep::Unsafe,
            Some(_) => active_clip,
        };
        let Some(maybe_r) = checked_bounds(inst, ctx.size) else { return MiddleStep::Unsafe; };
        if let Some(r) = maybe_r.and_then(|r| clip_for_inst.map_or(Some(r), |c| intersect_rect(r, c))) {
            let u = acc.map_or(r, |a| join(a, r));
            if ctx.check_max && area_u64(u) as f32 > ctx.max_area { return MiddleStep::Most; }
            *acc = Some(u);
        }
        k += 1;
    }
    MiddleStep::Done(k - slice_end)
}

/// Bounds a reordered or `> MANY` middle slice (plus any matching suffix layer tail) as one union
/// rect, narrowing around static opaque suffix occluders when `allow_suffix_occlude` is true, and
/// returning `Area::All` if unsafe or `fallback` if the remaining area exceeds `MOST` of `size`.
#[allow(clippy::too_many_arguments)]
fn middle_union_with_occlude(
    old_full: &[Instance], new_full: &[Instance], start: usize, end: usize,
    size: (u32, u32), s: &mut Scratch, fallback: Area, allow_suffix_occlude: bool,
) -> Area {
    let Some(prefix_clip) = prefix_layer_clip(&old_full[..start], size, &mut s.clip_stack) else { return Area::All; };
    if allow_suffix_occlude && end > 0 {
        super::occlude::collect_suffix_occluders(old_full, new_full, start, end, size, &mut s.suffix_occluders);
    } else {
        s.suffix_occluders.clear();
    }
    let ctx = UnionCtx {
        size,
        prefix_clip,
        max_area: MOST * (u64::from(size.0) * u64::from(size.1)) as f32,
        check_max: s.suffix_occluders.is_empty(),
    };
    if fallback == Area::Many && prefix_clip.is_none() {
        let (old_mid, new_mid) = (&old_full[start..old_full.len() - end], &new_full[start..new_full.len() - end]);
        match primitive_clusters::try_cluster_middle(old_mid, new_mid, size, ctx.max_area, &s.suffix_occluders, &mut s.sub_scratch) {
            primitive_clusters::ClusterOutcome::Clustered(rects) => return Area::Rects(rects),
            primitive_clusters::ClusterOutcome::Many => return fallback,
            primitive_clusters::ClusterOutcome::Unsafe => return Area::All,
            primitive_clusters::ClusterOutcome::Fallback => {}
        }
    }
    let mut acc = None;
    let old_tail = match accumulate_slice_union(old_full, start, old_full.len() - end, ctx, &mut s.clip_stack, &mut acc) {
        MiddleStep::Done(t) => t, MiddleStep::Most => return fallback, MiddleStep::Unsafe => return Area::All,
    };
    let new_tail = match accumulate_slice_union(new_full, start, new_full.len() - end, ctx, &mut s.clip_stack, &mut acc) {
        MiddleStep::Done(t) => t, MiddleStep::Most => return fallback, MiddleStep::Unsafe => return Area::All,
    };
    if old_tail != new_tail { return Area::All; }
    let Some(u) = acc else { return Area::Rects(Vec::new()); };
    if !s.suffix_occluders.is_empty() {
        let rects = super::occlude::subtract_occluders(vec![u], &s.suffix_occluders, &mut s.sub_scratch);
        let total: u64 = rects.iter().map(|&r| area_u64(r)).sum();
        if total as f32 > ctx.max_area { return fallback; }
        return Area::Rects(rects);
    }
    Area::Rects(vec![u])
}

/// Bounds a reordered or `> MANY` middle slice (plus any matching suffix layer tail) as one union
/// rect, returning `Area::All` if unsafe or `fallback` if the union exceeds `MOST` of `size`.
#[cfg(test)]
pub(super) fn middle_union(
    old_full: &[Instance], new_full: &[Instance], start: usize, end: usize,
    size: (u32, u32), clip_stack: &mut Vec<[u32; 4]>, fallback: Area,
) -> Area {
    let mut s = Scratch { clip_stack: std::mem::take(clip_stack), ..Scratch::default() };
    let area = middle_union_with_occlude(old_full, new_full, start, end, size, &mut s, fallback, true);
    *clip_stack = s.clip_stack;
    area
}

fn step_layer_stack(inst: &Instance, h: u64, base_depth: &mut i32, stack: &mut Vec<u64>) {
    match inst.kind() {
        Some(Kind::Layer) => stack.push(h),
        Some(Kind::LayerEnd) => *base_depth -= i32::from(stack.pop().is_none()),
        _ => {}
    }
}

/// Adds the clipped bounds of every instance inside each changed `Kind::Layer` scope in
/// `full[start..start + hashes.len()]`. Returns `false` if a changed layer is unclosed.
fn expand_changed_layers(
    full: &[Instance],
    start: usize,
    hashes: &[u64],
    counts: &Counts,
    size: (u32, u32),
    clip_stack: &mut Vec<[u32; 4]>,
    each: &mut Vec<[u32; 4]>,
) -> bool {
    let mut i = 0;
    while i < hashes.len() {
        let idx = start + i;
        if full[idx].kind() == Some(Kind::Layer) && counts[&hashes[i]].0 != 0 {
            let Some(end_idx) = push_layer_scope_bounds(full, idx, size, clip_stack, each) else {
                return false;
            };
            // Everything inside `idx..=end_idx` (including any nested changed layers) is
            // already covered; jump past it so each instance is scanned at most once.
            i = (end_idx + 1).saturating_sub(start);
        } else {
            i += 1;
        }
    }
    true
}

/// Walks from `Kind::Layer` at `full[begin]` to its matching `Kind::LayerEnd`, pushing the
/// bounds of every instance in the scope intersected with the active layer clip stack.
/// Returns the index of the matching `Kind::LayerEnd`, or `None` if unclosed.
fn push_layer_scope_bounds(
    full: &[Instance],
    begin: usize,
    size: (u32, u32),
    clip_stack: &mut Vec<[u32; 4]>,
    each: &mut Vec<[u32; 4]>,
) -> Option<usize> {
    clip_stack.clear();
    let outer_clip = clip_bounds(full[begin].clip, size);
    clip_stack.push(outer_clip);
    if let Some(r) = bounds(&full[begin], size).and_then(|r| intersect_rect(r, outer_clip)) {
        each.push(r);
    }
    for (k, inst) in full.iter().enumerate().skip(begin + 1) {
        match inst.kind() {
            Some(Kind::Layer) => {
                let parent_clip = *clip_stack.last().unwrap();
                let next_clip = intersect_rect(parent_clip, clip_bounds(inst.clip, size)).unwrap_or([0; 4]);
                clip_stack.push(next_clip);
                if let Some(r) = bounds(inst, size).and_then(|r| intersect_rect(r, next_clip)) {
                    each.push(r);
                }
            }
            Some(Kind::LayerEnd) => {
                clip_stack.pop();
                if clip_stack.is_empty() {
                    return Some(k);
                }
            }
            _ => {
                let active_clip = *clip_stack.last().unwrap();
                if let Some(r) = bounds(inst, size).and_then(|r| intersect_rect(r, active_clip)) {
                    each.push(r);
                }
            }
        }
    }
    None
}

/// Pixel bounds of a layer marker's clip rect (with the same 1 px margin as `bounds`),
/// or `[0; 4]` when empty.
pub(super) fn clip_bounds(c: [f32; 4], size: (u32, u32)) -> [u32; 4] {
    let x0 = (c[0] - 1.0).floor().max(0.0).min(size.0 as f32);
    let y0 = (c[1] - 1.0).floor().max(0.0).min(size.1 as f32);
    let x1 = (c[2] + 1.0).ceil().max(0.0).min(size.0 as f32);
    let y1 = (c[3] + 1.0).ceil().max(0.0).min(size.1 as f32);
    if x1 > x0 && y1 > y0 { [x0 as u32, y0 as u32, x1 as u32, y1 as u32] } else { [0; 4] }
}

pub(super) fn intersect_rect(a: [u32; 4], b: [u32; 4]) -> Option<[u32; 4]> {
    let r = [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])];
    (r[2] > r[0] && r[3] > r[1]).then_some(r)
}

fn push_near(rects: &mut Vec<[u32; 4]>, mut r: [u32; 4]) {
    while let Some(i) = rects.iter().position(|q| near(*q, r)) {
        r = join(rects.swap_remove(i), r);
    }
    rects.push(r);
}

/// Clusters more than 256 dirty rectangles into at most `RECTS` non-overlapping, non-`near` bounds
/// using an 8x8 spatial grid and minimum-waste greedy merging, returning a single union early when
/// the disjoint cluster area already exceeds `MOST` of `size`.
pub(super) fn cluster_many(each: &[[u32; 4]], size: (u32, u32)) -> Vec<[u32; 4]> {
    const GRID: usize = 8;
    if size.0 == 0 || size.1 == 0 {
        return Vec::new();
    }
    let mut buckets: [Option<[u32; 4]>; GRID * GRID] = [None; GRID * GRID];
    let (w2, h2) = (u64::from(size.0) * 2, u64::from(size.1) * 2);
    for &r in each {
        let bx = (((u64::from(r[0]) + u64::from(r[2])) * GRID as u64) / w2).min((GRID - 1) as u64) as usize;
        let by = (((u64::from(r[1]) + u64::from(r[3])) * GRID as u64) / h2).min((GRID - 1) as u64) as usize;
        let slot = &mut buckets[by * GRID + bx];
        *slot = Some(slot.map_or(r, |b| join(b, r)));
    }
    let mut rects = Vec::with_capacity(RECTS.max(8));
    for b in buckets.into_iter().flatten() {
        push_near(&mut rects, b);
    }
    let max_area = MOST * (u64::from(size.0) * u64::from(size.1)) as f32;
    while rects.len() > RECTS {
        let total: u64 = rects.iter().map(|&r| area_u64(r)).sum();
        if total as f32 > max_area {
            return rects.into_iter().reduce(join).into_iter().collect();
        }
        let mut best = (u64::MAX, 0usize, 1usize);
        for a in 0..rects.len() {
            let area_a = area_u64(rects[a]);
            for b in a + 1..rects.len() {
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
        let rb = rects.swap_remove(best.2);
        let ra = rects.swap_remove(best.1);
        push_near(&mut rects, join(ra, rb));
    }
    rects
}

/// Adds `r` to `rects`: into one it touches, or as its own until there are `RECTS`, then into
/// the one it grows least.
pub(super) fn add(rects: &mut Vec<[u32; 4]>, r: [u32; 4]) {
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
fn near(a: [u32; 4], b: [u32; 4]) -> bool {
    a[0] <= b[2].saturating_add(16) && b[0] <= a[2].saturating_add(16) && a[1] <= b[3].saturating_add(16) && b[1] <= a[3].saturating_add(16)
}

pub(super) fn join(a: [u32; 4], b: [u32; 4]) -> [u32; 4] { [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])] }

pub(super) fn bounds_from_quad(x0: f32, y0: f32, x1: f32, y1: f32, c: [f32; 4], size: (u32, u32)) -> Option<[u32; 4]> {
    if x1 <= x0 || y1 <= y0 { return None; }
    let (x0, y0) = ((x0.max(c[0]) - 1.0).floor().max(0.0), (y0.max(c[1]) - 1.0).floor().max(0.0));
    let (x1, y1) = ((x1.min(c[2]) + 1.0).ceil().min(size.0 as f32), (y1.min(c[3]) + 1.0).ceil().min(size.1 as f32));
    (x1 > x0 && y1 > y0).then_some([x0 as u32, y0 as u32, x1 as u32, y1 as u32])
}

/// The pixels an instance can touch: its quad as the shader grows it, inside its clip.
pub(super) fn bounds(i: &Instance, size: (u32, u32)) -> Option<[u32; 4]> {
    let (x0, y0, x1, y1) = i.damage_quad_bounds()?;
    bounds_from_quad(x0, y0, x1, y1, i.clip, size)
}

/// Like [`bounds`], returning `None` when the clip or quad contains `NaN`.
pub(super) fn checked_bounds(i: &Instance, size: (u32, u32)) -> Option<Option<[u32; 4]>> {
    if i.clip.iter().any(|v| v.is_nan()) { return None; }
    let Some((x0, y0, x1, y1)) = i.damage_quad_bounds() else { return Some(None); };
    if [x0, y0, x1, y1].iter().any(|v| v.is_nan()) { return None; }
    Some(bounds_from_quad(x0, y0, x1, y1, i.clip, size))
}

pub(super) fn area_u64(r: [u32; 4]) -> u64 { u64::from(r[2] - r[0]) * u64::from(r[3] - r[1]) }
