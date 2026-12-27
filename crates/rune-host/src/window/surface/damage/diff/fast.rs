use crate::render::upload::prefix::UploadCleanSpan;
use crate::render::{Instance, Kind};

use super::super::RectList;
use super::super::trim::{FAST_BLOCK, same_block};
use super::flat_rect::{
    MAX_SYM_HOLES, PairCursor, SymPair, finalize_with_holes_inline, is_flat_opaque_rect,
    middle_layers_safe, push_sym_diff_strips, shared_opaque_interior,
};
use super::layers::layer_is_spatial;
use super::{InlineArea, MANY, Scratch, bounds, hash};

/// Maximum mismatched indices handled on the zero-HashMap same-length fast path before delegating
/// to the general streaming multiset diff (`< MANY` so the exact `MANY` boundary and `> MANY`
/// shifted/disjoint slices keep using the streaming multiset path).
const FAST_DIFF_MAX: usize = MANY - 1;
/// Stack-only mismatch limit for the same-length fast path (covers typical steady-state frames
/// with a few animated elements without touching heap hash buffers).
pub(super) const FAST_STACK_MAX: usize = 16;
const _: () = assert!(FAST_STACK_MAX <= u16::BITS as usize);
/// Maximum qualifying opaque `Kind::Rect` candidates scanned per contiguous diff run.
const MAX_RUN_CANDIDATES: usize = 16;
/// Early mismatch sample size at which `try_same_len_fast_diff` checks for a uniform or
/// bimodal rigid shift on `> MANY` slices so scroll and split-pane slide frames bail after 64
/// probes instead of scanning 1,023 instances.
const SCROLL_EARLY_BAIL: usize = 64;

/// Outcome of [`try_same_len_fast_diff`].
#[doc(hidden)] pub enum FastDiffOutcome {
    /// Exact partial-damage result computed without touching `Scratch::counts`.
    Done(InlineArea, usize),
    /// `> MANY` slice whose sampled mismatches translate rigidly across one or more deltas AND
    /// whose complete-`old` Bloom prefilter proves `new` contains `> MANY` unmatched additions
    /// without populating `Scratch::counts`.
    BulkShifted,
    /// Delegate to the general streaming multiset diff.
    DelegateGeneral,
}

/// Returns `true` when at least three-quarters of the sampled mismatched indices translate `rect`
/// by one or more non-zero finite axis-aligned or 2D deltas while preserving instance identity
/// fields (`rect[2..4]`, `params`, `uv`, `fill`) — covering both uniform scrolls and bimodal
/// split-velocity side-panel slides while leaving arbitrary disjoint pane swaps on the general path.
fn looks_like_bulk_shift(old: &[Instance], new: &[Instance], diffs: &[usize]) -> bool {
    let mut tally = [(0u32, 0u32, 0usize); 4];
    let threshold = (diffs.len() * 3) / 4;
    let mut shifted_total = 0usize;
    for &i in diffs {
        let (o, n) = (&old[i], &new[i]);
        let (dx, dy) = (n.rect[0] - o.rect[0], n.rect[1] - o.rect[1]);
        if (dx == 0.0 && dy == 0.0)
            || !dx.is_finite()
            || !dy.is_finite()
            || o.rect[2] != n.rect[2]
            || o.rect[3] != n.rect[3]
            || o.params != n.params
            || o.uv != n.uv
            || o.fill != n.fill
        {
            continue;
        }
        let bx = if dx == 0.0 { 0.0f32.to_bits() } else { dx.to_bits() };
        let by = if dy == 0.0 { 0.0f32.to_bits() } else { dy.to_bits() };
        for slot in &mut tally {
            if slot.2 == 0 || (slot.0 == bx && slot.1 == by) {
                slot.0 = bx;
                slot.1 = by;
                slot.2 += 1;
                shifted_total += 1;
                if shifted_total >= threshold {
                    return true;
                }
                break;
            }
        }
    }
    false
}

/// Zero-allocation stack Bloom prefilter proof that `changed_general` is mathematically guaranteed
/// to exceed `MANY` net additions on equal-length trimmed slices (`old.len() == new.len()`).
///
/// Inserts **every** element of `old` into a 65,536-bit stack Bloom filter (`[u64; 1024]`, 8 KiB,
/// `k = 2` hashes) before probing `new`. Because a Bloom filter has zero false negatives against
/// the complete `old` multiset, any `inst` in `new` that misses either bit is 100% guaranteed not
/// to appear *anywhere* in `old`, so it is a genuine unmatched addition regardless of element
/// ordering or duplicates (for example `A×1025, B×1024 -> B×1024, A, C, A×1023` records only `1`
/// miss for `C` and stays on the exact general path). Once `misses > MANY`, `changed_general` is
/// mathematically guaranteed to overflow `max_added = MANY` and return
/// `middle_union_with_occlude(..., Area::Many)` without allocating `Scratch::counts`.
fn proves_many_added_bloom(old: &[Instance], new: &[Instance]) -> bool {
    const WORDS: usize = 1024; // 65,536 bits = 8 KiB on the stack
    const BIT_MASK: usize = WORDS * 64 - 1;
    const MAX_BLOOM_OLD: usize = 32_768;
    #[inline]
    fn mix(h: u64) -> (usize, usize) {
        let mut x = h ^ (h >> 33);
        x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
        x ^= x >> 33;
        x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
        x ^= x >> 33;
        ((x as usize) & BIT_MASK, ((x >> 16) as usize) & BIT_MASK)
    }
    if old.len() <= MANY || new.len() <= MANY || old.len() > MAX_BLOOM_OLD {
        return false;
    }
    let mut bits = [0u64; WORDS];
    for inst in old {
        let (b0, b1) = mix(hash(inst));
        bits[b0 >> 6] |= 1u64 << (b0 & 63);
        bits[b1 >> 6] |= 1u64 << (b1 & 63);
    }
    let mut misses = 0usize;
    for inst in new {
        let (b0, b1) = mix(hash(inst));
        if (bits[b0 >> 6] & (1u64 << (b0 & 63))) == 0
            || (bits[b1 >> 6] & (1u64 << (b1 & 63))) == 0
        {
            misses += 1;
            if misses > MANY {
                return true;
            }
        }
    }
    false
}

/// `u16` index bitmasks summarising hash multiplicity for the `<= FAST_STACK_MAX` fast path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct StackHashMasks {
    pub(super) old_first: u16,
    pub(super) old_unique_only: u16,
    pub(super) new_first_only: u16,
    pub(super) new_unique_only: u16,
}

/// Classifies equal-length `old_h` and `new_h` (`m <= FAST_STACK_MAX <= 16`) into bitmasks in one
/// pass per side, returning `None` when any shared hash cancels (`old_c == new_c`) so the caller
/// delegates to the general path.
pub(super) fn classify_stack_hashes(old_h: &[u64], new_h: &[u64]) -> Option<StackHashMasks> {
    debug_assert_eq!(old_h.len(), new_h.len());
    let m = old_h.len();
    debug_assert!(m <= FAST_STACK_MAX);
    let (mut old_seen, mut new_in_old, mut old_first, mut old_unique_only) = (0u16, 0u16, 0u16, 0u16);
    for a in 0..m {
        let bit_a = 1u16 << a;
        if old_seen & bit_a != 0 { continue; }
        old_first |= bit_a;
        let h = old_h[a];
        let mut old_c = 1usize;
        for a2 in (a + 1)..m {
            if old_h[a2] == h { old_seen |= 1u16 << a2; old_c += 1; }
        }
        let mut new_c = 0usize;
        for b in 0..m {
            if new_h[b] == h { new_in_old |= 1u16 << b; new_c += 1; }
        }
        if old_c == new_c { return None; }
        if old_c == 1 && new_c == 0 { old_unique_only |= bit_a; }
    }
    let (mut new_seen, mut new_first_only, mut new_unique_only) = (new_in_old, 0u16, 0u16);
    for b in 0..m {
        let bit_b = 1u16 << b;
        if new_seen & bit_b != 0 { continue; }
        new_first_only |= bit_b;
        let h = new_h[b];
        let mut dup = false;
        for b2 in (b + 1)..m {
            if new_h[b2] == h { new_seen |= 1u16 << b2; dup = true; }
        }
        if !dup { new_unique_only |= bit_b; }
    }
    Some(StackHashMasks { old_first, old_unique_only, new_first_only, new_unique_only })
}

/// Emits bounds for every mismatched index in `diffs` not suppressed by `paired` (strictly
/// occurrence-indexed, never suppressing by hash).
fn emit_unpaired_diff_bounds(
    old: &[Instance], new: &[Instance], diffs: &[usize], paired: &[SymPair],
    size: (u32, u32), each: &mut Vec<[u32; 4]>,
) {
    debug_assert!(diffs.windows(2).all(|w| w[0] < w[1]), "diff indices must be strictly ascending");
    let mut cursor = PairCursor::new(paired);
    for &idx in diffs {
        if !cursor.contains_old(idx) && let Some(r) = bounds(&old[idx], size) { each.push(r); }
        if !cursor.contains_new(idx) && let Some(r) = bounds(&new[idx], size) { each.push(r); }
    }
}

/// Counts occurrences of `h` in a sorted `(hash, index)` slice.
#[inline]
fn sorted_count(sorted: &[(u64, u32)], h: u64) -> usize {
    let lo = sorted.partition_point(|&(x, _)| x < h);
    sorted[lo..].iter().take_while(|&&(x, _)| x == h).count()
}

/// Returns `true` when `needle` does not appear byte-identically at any unchanged index outside
/// `diffs` (matching `flat_rect.rs`'s middle-slice uniqueness guard `!counts[&h].seen_new` /
/// `!counts[&h].seen_old` so duplicate unchanged instances stay in exact parity).
fn absent_outside_diffs(slice: &[Instance], diffs: &[usize], needle: &Instance) -> bool {
    let needle_bytes = bytemuck::bytes_of(needle);
    let mut cursor = 0usize;
    for &d in diffs {
        for inst in &slice[cursor..d] {
            if inst.params[1] == needle.params[1]
                && inst.rect == needle.rect
                && bytemuck::bytes_of(inst) == needle_bytes
            {
                return false;
            }
        }
        cursor = d + 1;
    }
    for inst in &slice[cursor..] {
        if inst.params[1] == needle.params[1]
            && inst.rect == needle.rect
            && bytemuck::bytes_of(inst) == needle_bytes
        {
            return false;
        }
    }
    true
}

/// Compacts `cands[..*len]` to keep only entries absent outside `diffs`, then refills up to
/// `MAX_RUN_CANDIDATES` from `rest` so an early duplicate cannot crowd out a later valid candidate
/// when a single contiguous run exceeds `MAX_RUN_CANDIDATES`.
#[allow(clippy::too_many_arguments)]
fn compact_and_refill_cands(
    slice: &[Instance],
    diffs: &[usize],
    rest: std::ops::Range<usize>,
    hash_of: impl Fn(usize) -> u64,
    is_unique: impl Fn(usize, u64) -> bool,
    out_has_hash: impl Fn(u64) -> bool,
    cands: &mut [(usize, u64); MAX_RUN_CANDIDATES],
    len: &mut usize,
) {
    let mut write = 0usize;
    for read in 0..*len {
        let (idx, h) = cands[read];
        if absent_outside_diffs(slice, diffs, &slice[idx]) {
            cands[write] = (idx, h);
            write += 1;
        }
    }
    *len = write;
    for k in rest {
        if *len >= MAX_RUN_CANDIDATES {
            break;
        }
        let idx = diffs[k];
        if is_flat_opaque_rect(&slice[idx]) {
            let h = hash_of(k);
            if is_unique(k, h)
                && !out_has_hash(h)
                && !cands[..*len].iter().any(|&(_, ch)| ch == h)
                && absent_outside_diffs(slice, diffs, &slice[idx])
            {
                cands[*len] = (idx, h);
                *len += 1;
            }
        }
    }
}

/// Pairs unique (`+1` / `-1`) same-style opaque `Kind::Rect` instances within one contiguous run
/// of mismatched indices (`diffs[run_start..run_end]`), enforcing strictly increasing
/// `(old_idx, new_idx)` painter order to mirror `flat_rect::collect_gap_pairs`.
///
/// `absent_outside_diffs` scans are deferred until `shared_opaque_interior` matches a better pair
/// (and cached per candidate), except on a side whose run exceeds `MAX_RUN_CANDIDATES`, where
/// compacting preserves exact cap-boundary parity with `flat_rect::collect_gap_pairs`.
#[allow(clippy::too_many_arguments)]
fn collect_run_pairs(
    old: &[Instance],
    new: &[Instance],
    diffs: &[usize],
    run: std::ops::Range<usize>,
    size: (u32, u32),
    hash_of_old: impl Fn(usize) -> u64,
    hash_of_new: impl Fn(usize) -> u64,
    is_unique_old: impl Fn(usize, u64) -> bool,
    is_unique_new: impl Fn(usize, u64) -> bool,
    out: &mut Vec<SymPair>,
) {
    if out.len() >= MAX_SYM_HOLES {
        return;
    }
    let mut old_cands = [(0usize, 0u64); MAX_RUN_CANDIDATES];
    let mut old_ok: [Option<bool>; MAX_RUN_CANDIDATES] = [None; MAX_RUN_CANDIDATES];
    let mut old_n = 0usize;
    let mut old_overflow: Option<usize> = None;
    let mut new_cands = [(0usize, 0u64); MAX_RUN_CANDIDATES];
    let mut new_ok: [Option<bool>; MAX_RUN_CANDIDATES] = [None; MAX_RUN_CANDIDATES];
    let mut new_n = 0usize;
    let mut new_overflow: Option<usize> = None;
    let run_end = run.end;
    for k in run {
        let idx = diffs[k];
        if old_overflow.is_none() && is_flat_opaque_rect(&old[idx]) {
            let h = hash_of_old(k);
            if is_unique_old(k, h)
                && !out.iter().any(|p| p.old_hash == h)
                && !old_cands[..old_n].iter().any(|&(_, ch)| ch == h)
            {
                if old_n < MAX_RUN_CANDIDATES {
                    old_cands[old_n] = (idx, h);
                    old_n += 1;
                } else {
                    old_overflow = Some(k);
                }
            }
        }
        if new_overflow.is_none() && is_flat_opaque_rect(&new[idx]) {
            let h = hash_of_new(k);
            if is_unique_new(k, h)
                && !out.iter().any(|p| p.new_hash == h)
                && !new_cands[..new_n].iter().any(|&(_, ch)| ch == h)
            {
                if new_n < MAX_RUN_CANDIDATES {
                    new_cands[new_n] = (idx, h);
                    new_n += 1;
                } else {
                    new_overflow = Some(k);
                }
            }
        }
    }
    if old_n == 0 || new_n == 0 {
        return;
    }
    if let Some(first_k) = old_overflow {
        compact_and_refill_cands(
            old,
            diffs,
            first_k..run_end,
            &hash_of_old,
            &is_unique_old,
            |h| out.iter().any(|p| p.old_hash == h),
            &mut old_cands,
            &mut old_n,
        );
        if old_n == 0 {
            return;
        }
        old_ok[..old_n].fill(Some(true));
    }
    if let Some(first_k) = new_overflow {
        compact_and_refill_cands(
            new,
            diffs,
            first_k..run_end,
            &hash_of_new,
            &is_unique_new,
            |h| out.iter().any(|p| p.new_hash == h),
            &mut new_cands,
            &mut new_n,
        );
        if new_n == 0 {
            return;
        }
        new_ok[..new_n].fill(Some(true));
    }
    let mut min_new_slot = 0usize;
    for (o_slot, &(oi, oh)) in old_cands[..old_n].iter().enumerate() {
        if out.len() >= MAX_SYM_HOLES || min_new_slot >= new_n {
            break;
        }
        let mut best: Option<(usize, u64, [u32; 4])> = None;
        for (rel, &(nj, _)) in new_cands[min_new_slot..new_n].iter().enumerate() {
            let slot = min_new_slot + rel;
            if out.last().is_some_and(|prev| oi <= prev.old_idx || nj <= prev.new_idx) {
                continue;
            }
            if new_ok[slot] == Some(false) {
                continue;
            }
            let Some(inter) = shared_opaque_interior(&old[oi], &new[nj], size) else {
                continue;
            };
            let a = super::area_u64(inter);
            if best.is_some_and(|b| a <= b.1) {
                continue;
            }
            let old_absent = *old_ok[o_slot]
                .get_or_insert_with(|| absent_outside_diffs(old, diffs, &old[oi]));
            if !old_absent {
                break;
            }
            let new_absent = *new_ok[slot]
                .get_or_insert_with(|| absent_outside_diffs(new, diffs, &new[nj]));
            if !new_absent {
                continue;
            }
            best = Some((slot, a, inter));
        }
        if let Some((slot, _, inter)) = best {
            min_new_slot = slot + 1;
            let (nj, nh) = new_cands[slot];
            out.push(SymPair {
                old_hash: oh,
                new_hash: nh,
                old_idx: oi,
                new_idx: nj,
                inter,
            });
        }
    }
}

/// Returns `true` when `old_prefix` underflows or leaves a spatial `Kind::Layer` open across
/// `old`, or when any index in `diffs` (strictly ascending, containing no `Kind::Layer` or
/// `Kind::LayerEnd`) is enclosed by an open spatial `Kind::Layer` in `old` (or `old` underflows a
/// `Kind::LayerEnd` before the last diff).
///
/// Unchanged `clean_spans` are not skipped here because `UploadCleanSpan` does not guarantee
/// balanced layer depth across span boundaries; scanning stops at `diffs.last()`.
fn diff_inside_spatial_layer(old_prefix: &[Instance], old: &[Instance], diffs: &[usize]) -> bool {
    let mut depth = 0usize;
    let mut spatial_depth: Option<usize> = None;
    let step = |inst: &Instance, depth: &mut usize, spatial_depth: &mut Option<usize>| -> bool {
        match inst.kind() {
            Some(Kind::Layer) => {
                if spatial_depth.is_none() && layer_is_spatial(inst) {
                    *spatial_depth = Some(*depth);
                }
                *depth += 1;
            }
            Some(Kind::LayerEnd) => {
                let Some(next) = depth.checked_sub(1) else {
                    return true;
                };
                *depth = next;
                if *spatial_depth == Some(*depth) {
                    *spatial_depth = None;
                }
            }
            _ => {}
        }
        false
    };
    for inst in old_prefix {
        if step(inst, &mut depth, &mut spatial_depth) {
            return true;
        }
    }
    if spatial_depth.is_some() {
        return true;
    }
    let Some(&last_diff) = diffs.last() else {
        return false;
    };
    let mut diff_pos = 0usize;
    for (i, inst) in old[..=last_diff].iter().enumerate() {
        if i == diffs[diff_pos] {
            if spatial_depth.is_some() {
                return true;
            }
            diff_pos += 1;
            continue;
        }
        if step(inst, &mut depth, &mut spatial_depth) {
            return true;
        }
    }
    false
}

/// Zero-HashMap fast path for equal-length trimmed slices `old` and `new`.
///
/// When `old.len() == new.len()`, byte-identical indices contribute `+1 - 1 = 0` to multiset counts
/// and appear at the same relative position in both lists. Skipping identical `FAST_BLOCK`-sized
/// chunks avoids hashing and probing `~2N` instances when two distant elements animate (e.g. a
/// sidebar spinner and a composer caret).
///
/// Returns [`FastDiffOutcome::BulkShifted`] when a `> MANY` slice's sampled mismatches are a
/// uniform or bimodal rigid translation whose net additions are proven to exceed `MANY` without
/// allocating `Scratch::counts`, or [`FastDiffOutcome::DelegateGeneral`] whenever:
/// - mismatched indices reach `FAST_DIFF_MAX`,
/// - any mismatched entry is `Kind::Layer` or `Kind::LayerEnd` (which can alter enclosing layer
///   stacks or require full-scope expansion),
/// - `old_prefix` leaves an open spatial layer (or underflows) or `old` contains an unchanged
///   spatial `Kind::Layer` (which requires `expand_changed_layers` for changed children), or
/// - any hash in the mismatched subset cancels to net count `0` (e.g. swaps `[A, B] -> [B, A]` or
///   moves across unchanged middle items that require the full order check).
#[doc(hidden)] pub fn try_same_len_fast_diff(
    old_prefix: &[Instance],
    old: &[Instance],
    new: &[Instance],
    size: (u32, u32),
    s: &mut Scratch,
    most_pct: u32,
    clean_spans: &[UploadCleanSpan],
) -> FastDiffOutcome {
    debug_assert_eq!(old.len(), new.len());
    s.diffs.clear();
    let base = old_prefix.len();
    let mut span_idx = 0usize;
    let mut offset = 0usize;
    while offset < old.len() {
        let abs = base + offset;
        while span_idx < clean_spans.len()
            && (clean_spans[span_idx].is_empty() || (clean_spans[span_idx].end as usize) <= abs)
        {
            span_idx += 1;
        }
        let mut limit = old.len();
        if let Some(&sp) = clean_spans.get(span_idx) {
            let (sp_start, sp_end) = (sp.start as usize, sp.end as usize);
            if sp_start <= abs && abs < sp_end {
                let skip_end = (sp_end - base).min(old.len());
                debug_assert!(
                    same_block(&old[offset..skip_end], &new[offset..skip_end]),
                    "Damage clean_span [{abs}..{}) differed from previous instances",
                    base + skip_end,
                );
                offset = skip_end;
                continue;
            }
            if sp_start > abs {
                limit = limit.min(sp_start - base);
            }
        }
        let chunk_end = (offset + FAST_BLOCK).min(limit);
        if same_block(&old[offset..chunk_end], &new[offset..chunk_end]) {
            offset = chunk_end;
            continue;
        }
        for i in offset..chunk_end {
            if bytemuck::bytes_of(&old[i]) != bytemuck::bytes_of(&new[i]) {
                if s.diffs.len() >= FAST_DIFF_MAX {
                    return if proves_many_added_bloom(old, new) {
                        FastDiffOutcome::BulkShifted
                    } else {
                        FastDiffOutcome::DelegateGeneral
                    };
                }
                if matches!(old[i].kind(), Some(Kind::Layer | Kind::LayerEnd))
                    || matches!(new[i].kind(), Some(Kind::Layer | Kind::LayerEnd))
                {
                    return FastDiffOutcome::DelegateGeneral;
                }
                s.diffs.push(i);
                if s.diffs.len() == SCROLL_EARLY_BAIL
                    && old.len() > MANY
                    && looks_like_bulk_shift(old, new, &s.diffs)
                {
                    return if proves_many_added_bloom(old, new) {
                        FastDiffOutcome::BulkShifted
                    } else {
                        FastDiffOutcome::DelegateGeneral
                    };
                }
            }
        }
        offset = chunk_end;
    }
    let m = s.diffs.len();
    if m == 0 {
        return FastDiffOutcome::Done(InlineArea::Rects(RectList::new()), 0);
    }
    if diff_inside_spatial_layer(old_prefix, old, &s.diffs) {
        return FastDiffOutcome::DelegateGeneral;
    }
    s.each.clear();
    s.sym_holes.clear();
    s.sym_pairs.clear();
    let has_flat_cand = s.diffs.iter().any(|&i| is_flat_opaque_rect(&old[i]))
        && s.diffs.iter().any(|&i| is_flat_opaque_rect(&new[i]));
    // Lines 143-147 already rejected any mismatched `Kind::Layer | Kind::LayerEnd` index, so
    // every layer marker in `old` and `new` is unchanged (`layer_markers_unchanged == true`).
    // Mirror `diff.rs`'s `middle_layers_safe` guard for exact fast/general parity.
    let allow_sym = has_flat_cand && middle_layers_safe(old_prefix, old, new, true);
    if m <= FAST_STACK_MAX {
        let mut old_h = [0u64; FAST_STACK_MAX];
        let mut new_h = [0u64; FAST_STACK_MAX];
        for (k, &i) in s.diffs.iter().enumerate() {
            old_h[k] = hash(&old[i]);
            new_h[k] = hash(&new[i]);
        }
        let Some(masks) = classify_stack_hashes(&old_h[..m], &new_h[..m]) else {
            return FastDiffOutcome::DelegateGeneral;
        };
        if allow_sym {
            let mut run_start = 0usize;
            while run_start < m {
                let mut run_end = run_start + 1;
                while run_end < m && s.diffs[run_end] == s.diffs[run_end - 1] + 1 {
                    run_end += 1;
                }
                collect_run_pairs(
                    old,
                    new,
                    &s.diffs,
                    run_start..run_end,
                    size,
                    |k| old_h[k],
                    |k| new_h[k],
                    |k, _| (masks.old_unique_only >> k) & 1 != 0,
                    |k, _| (masks.new_unique_only >> k) & 1 != 0,
                    &mut s.sym_pairs,
                );
                run_start = run_end;
            }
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
        }
        if s.sym_pairs.is_empty() {
            for (slice, mut bits) in [(old, masks.old_first), (new, masks.new_first_only)] {
                while bits != 0 {
                    let k = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    if let Some(r) = bounds(&slice[s.diffs[k]], size) {
                        s.each.push(r);
                    }
                }
            }
        } else {
            emit_unpaired_diff_bounds(old, new, &s.diffs, &s.sym_pairs, size, &mut s.each);
        }
    } else {
        s.fast_old.clear();
        s.fast_new.clear();
        // Store the `s.diffs` slot (`< FAST_DIFF_MAX`) so `u32` never truncates 64-bit indices.
        for (slot, &i) in s.diffs.iter().enumerate() {
            s.fast_old.push((hash(&old[i]), slot as u32));
            s.fast_new.push((hash(&new[i]), slot as u32));
        }
        rune_core::sort::sort_u64_u32_pairs(&mut s.fast_old);
        rune_core::sort::sort_u64_u32_pairs(&mut s.fast_new);
        // First pass: detect cancelling multiset counts before any pairing or emission.
        {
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
                if oi - o_start == ni - n_start {
                    return FastDiffOutcome::DelegateGeneral;
                }
            }
        }
        if allow_sym {
            // Reuse `old_layers`/`new_layers` (unused on the fast path and bounded by
            // `FAST_DIFF_MAX`) to recover each `s.diffs` slot's already-computed hash without
            // allocating `s.old`/`s.new` or re-running the 4-way Fx hash.
            s.old_layers.clear();
            s.old_layers.resize(m, 0);
            s.new_layers.clear();
            s.new_layers.resize(m, 0);
            for &(h, slot) in &s.fast_old {
                s.old_layers[slot as usize] = h;
            }
            for &(h, slot) in &s.fast_new {
                s.new_layers[slot as usize] = h;
            }
            let mut run_start = 0usize;
            while run_start < m {
                let mut run_end = run_start + 1;
                while run_end < m && s.diffs[run_end] == s.diffs[run_end - 1] + 1 {
                    run_end += 1;
                }
                collect_run_pairs(
                    old,
                    new,
                    &s.diffs,
                    run_start..run_end,
                    size,
                    |k| s.old_layers[k],
                    |k| s.new_layers[k],
                    |_, h| sorted_count(&s.fast_old, h) == 1 && sorted_count(&s.fast_new, h) == 0,
                    |_, h| sorted_count(&s.fast_new, h) == 1 && sorted_count(&s.fast_old, h) == 0,
                    &mut s.sym_pairs,
                );
                run_start = run_end;
            }
            s.old_layers.clear();
            s.new_layers.clear();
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
        }
        if s.sym_pairs.is_empty() {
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
                let inst = if oi > o_start {
                    &old[s.diffs[s.fast_old[o_start].1 as usize]]
                } else {
                    &new[s.diffs[s.fast_new[n_start].1 as usize]]
                };
                if let Some(r) = bounds(inst, size) {
                    s.each.push(r);
                }
            }
        } else {
            emit_unpaired_diff_bounds(old, new, &s.diffs, &s.sym_pairs, size, &mut s.each);
        }
    }
    let used = m.max(s.each.len());
    let area = if s.sym_holes.is_empty() {
        super::finalize_each_inline_with_most(&mut s.each, size, most_pct)
    } else {
        finalize_with_holes_inline(&mut s.each, &s.sym_holes, size)
    };
    FastDiffOutcome::Done(area, used)
}
