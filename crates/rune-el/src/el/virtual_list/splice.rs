//! Incremental contiguous-range rekeying for [`VirtualList`] when a bounded prefix/suffix edit
//! (insert, prepend, delete, or small window reorder) touches `<= 25%` of keys.

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::ops::Range;

use super::{OptExtent, Places, RowKey, VirtualList};
use rune_core::HashMap;

/// Reusable scratch buffers for [`VirtualList::try_splice_rekey`] so bounded inserts, deletes,
/// and window reorders allocate zero temporary vectors or hash sets per frame.
#[derive(Debug, Default)]
#[doc(hidden)] pub struct SpliceScratch {
    pub mid_keys: Vec<RowKey>,
    mid_born: Vec<u64>,
    mid_measured: Vec<OptExtent>,
    mid_known: Vec<OptExtent>,
    mid_estimates: Vec<OptExtent>,
    mid_no_anchor: Vec<bool>,
    mid_extents: Vec<Option<f64>>,
    /// Maps `Places::hash(k) -> idx` in `new_keys` during pre-validation and `in_new` membership
    /// checks (`new_mid > 8`), reusing capacity without cloning `RowKey`s.
    seen_by_hash: HashMap<u32, u32>,
    /// Indices in `new_keys` whose 32-bit hash collided with an earlier key in `new_keys`.
    seen_collided: Vec<u32>,
}

impl Clone for SpliceScratch {
    #[inline]
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl SpliceScratch {
    fn clear_work(&mut self) {
        self.mid_born.clear();
        self.mid_measured.clear();
        self.mid_known.clear();
        self.mid_estimates.clear();
        self.mid_no_anchor.clear();
        self.mid_extents.clear();
        self.seen_by_hash.clear();
        self.seen_collided.clear();
    }

    /// Shrinks oversized transient work buffers after an unusually large splice.
    fn shrink_if_bloated(&mut self) {
        const CAP: usize = 4096;
        const FLOOR: usize = 256;
        if self.mid_born.capacity() > CAP { self.mid_born.shrink_to(FLOOR); }
        if self.mid_measured.capacity() > CAP { self.mid_measured.shrink_to(FLOOR); }
        if self.mid_known.capacity() > CAP { self.mid_known.shrink_to(FLOOR); }
        if self.mid_estimates.capacity() > CAP { self.mid_estimates.shrink_to(FLOOR); }
        if self.mid_no_anchor.capacity() > CAP { self.mid_no_anchor.shrink_to(FLOOR); }
        if self.mid_extents.capacity() > CAP { self.mid_extents.shrink_to(FLOOR); }
        if self.seen_by_hash.capacity() > CAP { self.seen_by_hash.shrink_to(FLOOR); }
        if self.seen_collided.capacity() > CAP { self.seen_collided.shrink_to(FLOOR); }
    }

    #[doc(hidden)] pub fn rest(&mut self) {
        self.mid_keys.clear();
        self.clear_work();
        self.mid_keys.shrink_to_fit();
        self.mid_born.shrink_to_fit();
        self.mid_measured.shrink_to_fit();
        self.mid_known.shrink_to_fit();
        self.mid_estimates.shrink_to_fit();
        self.mid_no_anchor.shrink_to_fit();
        self.mid_extents.shrink_to_fit();
        self.seen_by_hash.shrink_to_fit();
        self.seen_collided.shrink_to_fit();
    }

    #[inline]
    #[doc(hidden)] pub fn estimated_bytes(&self) -> usize {
        let mid_keys_heap: usize = self.mid_keys.iter().map(RowKey::heap_bytes).sum();
        self.mid_keys
            .capacity()
            .saturating_mul(size_of::<RowKey>())
            .saturating_add(mid_keys_heap)
            .saturating_add(self.mid_born.capacity().saturating_mul(size_of::<u64>()))
            .saturating_add(self.mid_measured.capacity().saturating_mul(size_of::<OptExtent>()))
            .saturating_add(self.mid_known.capacity().saturating_mul(size_of::<OptExtent>()))
            .saturating_add(self.mid_estimates.capacity().saturating_mul(size_of::<OptExtent>()))
            .saturating_add(self.mid_no_anchor.capacity().saturating_mul(size_of::<bool>()))
            .saturating_add(self.mid_extents.capacity().saturating_mul(size_of::<Option<f64>>()))
            .saturating_add(
                self.seen_by_hash
                    .capacity()
                    .saturating_mul(size_of::<(u32, u32)>() + 1),
            )
            .saturating_add(self.seen_collided.capacity().saturating_mul(size_of::<u32>()))
    }
}

/// Releases excessive spare capacity after large deletions with 4×/2× hysteresis.
#[inline]
pub(super) fn shrink_hysteresis<T>(v: &mut Vec<T>) {
    let len = v.len();
    if v.capacity() > 256 && v.capacity() > len.saturating_mul(4) {
        v.shrink_to(len.saturating_mul(2).max(256));
    }
}

/// Releases excessive spare capacity on a [`VecDeque`] after large deletions with 4×/2× hysteresis.
#[inline]
#[doc(hidden)] pub fn shrink_hysteresis_deque<T>(d: &mut VecDeque<T>) {
    let len = d.len();
    if d.capacity() > 256 && d.capacity() > len.saturating_mul(4) {
        d.shrink_to(len.saturating_mul(2).max(256));
    }
}

#[inline]
fn reverse_deque_range<T>(d: &mut VecDeque<T>, mut lo: usize, mut hi: usize) {
    while lo + 1 < hi {
        hi -= 1;
        d.swap(lo, hi);
        lo += 1;
    }
}

/// Rotates `d[start..end]` left by `mid` (`0 < mid < end - start`).
#[inline]
fn rotate_deque_left<T>(d: &mut VecDeque<T>, start: usize, end: usize, mid: usize) {
    let split = start + mid;
    reverse_deque_range(d, start, split);
    reverse_deque_range(d, split, end);
    reverse_deque_range(d, start, end);
}

/// Splices `replacement` into `d[range]` in `O(min(prefix, suffix) + range.len() + replacement.len())`
/// safe swaps using `VecDeque`'s ring buffer ends so near-front and near-tail edits never
/// `memmove` the bulk of a 10k–50k list.
#[doc(hidden)] pub fn splice_deque<T>(
    d: &mut VecDeque<T>,
    range: Range<usize>,
    mut replacement: impl ExactSizeIterator<Item = T> + DoubleEndedIterator,
) {
    let old_len = d.len();
    let prefix = range.start;
    let old_mid = range.len();
    let new_mid = replacement.len();
    let suffix = old_len - range.end;
    if new_mid == old_mid {
        for (k, item) in replacement.enumerate() {
            d[prefix + k] = item;
        }
        return;
    }
    if prefix <= suffix {
        if new_mid > old_mid {
            let delta = new_mid - old_mid;
            d.reserve(delta);
            for i in (0..old_mid).rev() {
                d[prefix + i] = replacement.next_back().expect("replacement len");
            }
            while let Some(item) = replacement.next_back() {
                d.push_front(item);
            }
            if prefix > 0 {
                rotate_deque_left(d, 0, delta + prefix, delta);
            }
        } else {
            let shrink = old_mid - new_mid;
            let dst = range.end - new_mid;
            for (k, item) in replacement.enumerate() {
                d[dst + k] = item;
            }
            for i in (0..prefix).rev() {
                d.swap(i, i + shrink);
            }
            for _ in 0..shrink {
                d.pop_front();
            }
        }
    } else if new_mid > old_mid {
        let delta = new_mid - old_mid;
        d.reserve(delta);
        for i in range.start..range.end {
            d[i] = replacement.next().expect("replacement len");
        }
        for item in replacement {
            d.push_back(item);
        }
        if suffix > 0 {
            let new_len = d.len();
            rotate_deque_left(d, range.end, new_len, suffix);
        }
    } else {
        let shrink = old_mid - new_mid;
        for (k, item) in replacement.enumerate() {
            d[prefix + k] = item;
        }
        let dst = prefix + new_mid;
        for k in 0..suffix {
            d.swap(dst + k, range.end + k);
        }
        for _ in 0..shrink {
            d.pop_back();
        }
    }
}

/// Splices `src` into `d[range]` and drains `src` in place without inlining [`splice_deque`]
/// into callers.
#[inline(never)]
fn splice_deque_vec<T>(d: &mut VecDeque<T>, range: Range<usize>, src: &mut Vec<T>) {
    splice_deque(d, range, src.drain(..));
}

/// Splices `src` into `v[range]` and drains `src` in place so repeated `Vec::splice` call sites
/// (such as `known` and `estimates`, both `Vec<OptExtent>`) share one outlined instantiation.
#[inline(never)]
fn splice_vec_drain<T>(v: &mut Vec<T>, range: Range<usize>, src: &mut Vec<T>) {
    v.splice(range, src.drain(..));
}

impl VirtualList {
    /// Applies a bounded contiguous splice `old_range -> new_keys` on a non-grid list with exact
    /// parity to [`Self::set_keys_deduping`] (preserving `born`, `measured`, `known`, `estimates`,
    /// `row_no_anchor`, `extents`, `anchor`, `keys_fresh`, and `held`), while avoiding a full
    /// `O(N)` key collection, hash-table rebuild, and extent-tree rebuild.
    ///
    /// Calls `on_dropped` for each key removed from `old_range` that does not reappear in
    /// `new_keys`. Returns `None` without mutating `self` when `new_keys` contains duplicates
    /// (against itself or surviving prefix/suffix keys) or when the list is a 2D grid or empty,
    /// letting the caller fall back to [`Self::set_keys_deduping`].
    #[cfg(any(test, feature = "test-helpers"))]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn try_splice_rekey(
        &mut self,
        old_range: Range<usize>,
        mut new_keys: Vec<RowKey>,
        commit: u64,
        offset: Option<f64>,
        skip_anchor_on_reorder: bool,
        on_dropped: impl FnMut(&str),
    ) -> Option<Option<(RowKey, f64)>> {
        self.try_splice_rekey_with_buf(
            old_range,
            &mut new_keys,
            commit,
            offset,
            skip_anchor_on_reorder,
            on_dropped,
        )
    }

    /// Like [`Self::try_splice_rekey`], draining `new_keys` in place so callers can reuse a pooled
    /// key buffer across frames with zero heap allocations.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn try_splice_rekey_with_buf(
        &mut self,
        old_range: Range<usize>,
        new_keys: &mut Vec<RowKey>,
        commit: u64,
        offset: Option<f64>,
        skip_anchor_on_reorder: bool,
        mut on_dropped: impl FnMut(&str),
    ) -> Option<Option<(RowKey, f64)>> {
        self.try_splice_rekey_inner(
            old_range,
            new_keys,
            commit,
            offset,
            skip_anchor_on_reorder,
            &mut on_dropped,
        )
    }

    #[inline(never)]
    fn try_splice_rekey_inner(
        &mut self,
        old_range: Range<usize>,
        new_keys: &mut Vec<RowKey>,
        commit: u64,
        offset: Option<f64>,
        skip_anchor_on_reorder: bool,
        on_dropped: &mut dyn FnMut(&str),
    ) -> Option<Option<(RowKey, f64)>> {
        let old_len = self.keys.len();
        if self.grid_cols > 0
            || old_len == 0
            || old_range.start > old_range.end
            || old_range.end > old_len
            || (old_range.start == 0 && old_range.end == old_len)
        {
            return None;
        }
        let old_mid = old_range.len();
        let new_mid = new_keys.len();
        if u32::try_from(new_mid).is_err() {
            return None;
        }
        let pure_prepend = old_range.start == 0 && old_range.end == 0 && new_mid > 0;

        let mut scratch = std::mem::take(&mut self.splice_scratch);
        scratch.clear_work();

        // Pre-validate uniqueness before calling `materialize_pending()` or mutating `self`.
        if new_mid == 1 {
            if self
                .index_of(&new_keys[0])
                .is_some_and(|i| !old_range.contains(&i))
            {
                self.splice_scratch = scratch;
                return None;
            }
        } else if new_mid <= 8 {
            for (idx, k) in new_keys.iter().enumerate() {
                if new_keys[..idx]
                    .iter()
                    .any(|prev| prev.as_bytes() == k.as_bytes())
                    || self.index_of(k).is_some_and(|i| !old_range.contains(&i))
                {
                    self.splice_scratch = scratch;
                    return None;
                }
            }
        } else {
            scratch.seen_by_hash.reserve(new_mid);
            for (idx, k) in new_keys.iter().enumerate() {
                if self.index_of(k).is_some_and(|i| !old_range.contains(&i)) {
                    scratch.clear_work();
                    self.splice_scratch = scratch;
                    return None;
                }
                let h = Places::hash(k);
                match scratch.seen_by_hash.entry(h) {
                    std::collections::hash_map::Entry::Vacant(e) => {
                        e.insert(idx as u32);
                    }
                    std::collections::hash_map::Entry::Occupied(e) => {
                        if new_keys[*e.get() as usize].as_bytes() == k.as_bytes()
                            || scratch
                                .seen_collided
                                .iter()
                                .any(|&ci| new_keys[ci as usize].as_bytes() == k.as_bytes())
                        {
                            scratch.clear_work();
                            self.splice_scratch = scratch;
                            return None;
                        }
                        scratch.seen_collided.push(idx as u32);
                    }
                }
            }
        }

        // Pure prepends shift every existing row intact without removing entries, so keep any
        // pending lazy reconciliation and height-layer stamps for `sync_extents_checked` (matching
        // `append_row_keys_inner`).
        let splice_start = old_range.start;
        let was_clean_for_splice = !self.heights_cache.is_pending()
            && !self.extents.has_stale()
            && self.heights_cache.pending_splice.is_none();
        if !pure_prepend {
            self.materialize_pending();
        } else if self.heights_cache.pending_splice.is_some() {
            self.heights_cache.clear_stamp();
        }

        let track_known = !self.known.is_empty();
        let track_est = !self.estimates.is_empty();
        let track_no_anchor = !self.row_no_anchor.is_empty();
        scratch.mid_born.reserve(new_mid);
        scratch.mid_measured.reserve(new_mid);
        if track_known {
            scratch.mid_known.reserve(new_mid);
        }
        if track_est {
            scratch.mid_estimates.reserve(new_mid);
        }
        if track_no_anchor {
            scratch.mid_no_anchor.reserve(new_mid);
        }
        scratch.mid_extents.reserve(new_mid);
        let mut any_mid_extent = false;
        let mut all_existed = new_mid == old_mid;
        let mut same_order = new_mid == old_mid;

        for (k, key) in new_keys.iter().enumerate() {
            match self.index_of(key) {
                Some(old_i) => {
                    same_order &= old_i == old_range.start + k;
                    scratch.mid_born.push(self.born[old_i]);
                    let m = self.measured[old_i];
                    let kn = self.known.get(old_i).copied().unwrap_or(OptExtent::NONE);
                    let es = self.estimates.get(old_i).copied().unwrap_or(OptExtent::NONE);
                    let ext = m
                        .to_option()
                        .or_else(|| kn.to_option())
                        .or_else(|| es.to_option())
                        .map(f64::from);
                    any_mid_extent |= ext.is_some();
                    scratch.mid_extents.push(ext);
                    scratch.mid_measured.push(m);
                    if track_known {
                        scratch.mid_known.push(kn);
                    }
                    if track_est {
                        scratch.mid_estimates.push(es);
                    }
                    if track_no_anchor {
                        scratch.mid_no_anchor.push(self.is_row_no_anchor(old_i));
                    }
                }
                None => {
                    all_existed = false;
                    same_order = false;
                    scratch.mid_born.push(commit);
                    scratch.mid_extents.push(None);
                    scratch.mid_measured.push(OptExtent::NONE);
                    if track_known {
                        scratch.mid_known.push(OptExtent::NONE);
                    }
                    if track_est {
                        scratch.mid_estimates.push(OptExtent::NONE);
                    }
                    if track_no_anchor {
                        scratch.mid_no_anchor.push(false);
                    }
                }
            }
        }

        // Compute anchor, `held`, and dropped keys in an inner scope so borrows of `self`,
        // `new_keys`, and `scratch` end cleanly before mutating `self` and draining buffers.
        let (anchor, held) = {
            let seen_by_hash = &scratch.seen_by_hash;
            let seen_collided = &scratch.seen_collided;
            let in_new = |k: &str| -> bool {
                if new_mid == 0 {
                    false
                } else if new_mid > 8 {
                    let h = Places::hash(k);
                    let Some(&idx) = seen_by_hash.get(&h) else {
                        return false;
                    };
                    if new_keys[idx as usize].as_bytes() == k.as_bytes() {
                        return true;
                    }
                    seen_collided
                        .iter()
                        .any(|&ci| new_keys[ci as usize].as_bytes() == k.as_bytes())
                } else {
                    new_keys.iter().any(|nk| nk.as_bytes() == k.as_bytes())
                }
            };
            // At least one prefix or suffix row survives (`old_range != 0..old_len`), so
            // `any_stayed` is guaranteed true.
            let survives = |k: &str| -> bool {
                match self.index_of(k) {
                    Some(i) if !old_range.contains(&i) => true,
                    _ => in_new(k),
                }
            };
            let effective_offset = (!(skip_anchor_on_reorder && all_existed))
                .then_some(offset)
                .flatten();
            let anchor = effective_offset
                .filter(|&o| self.anchors_at(o))
                .and_then(|o| self.first_visible_in_viewport(o, &survives));
            let held = if !same_order {
                if let Some(o) = effective_offset {
                    anchor.is_some() || self.any_visible_in_viewport(o, &survives)
                } else {
                    true
                }
            } else {
                self.held
            };
            for idx in old_range.clone() {
                let old_key = &self.keys[idx];
                if !in_new(old_key.as_str()) {
                    on_dropped(old_key.as_str());
                }
            }
            (anchor, held)
        };

        if !same_order {
            self.keys_fresh = true;
            self.held = held;
        }

        let removed_known =
            track_known && self.known[old_range.clone()].iter().any(|k| k.is_some());
        let removed_est =
            track_est && self.estimates[old_range.clone()].iter().any(|e| e.is_some());
        let removed_no_anchor =
            track_no_anchor && self.row_no_anchor[old_range.clone()].iter().any(|&v| v);

        if pure_prepend && self.extents.has_stale() {
            self.extents.prepend_stale(new_mid);
        } else if any_mid_extent {
            self.extents
                .replace_range_fresh(old_range.clone(), scratch.mid_extents.iter().copied());
        } else {
            self.extents.splice_default(old_range.clone(), new_mid);
        }
        splice_deque_vec(&mut self.born, old_range.clone(), &mut scratch.mid_born);
        splice_deque_vec(&mut self.measured, old_range.clone(), &mut scratch.mid_measured);
        if track_known {
            let kept_any_new = scratch.mid_known.iter().any(|k| k.is_some());
            splice_vec_drain(&mut self.known, old_range.clone(), &mut scratch.mid_known);
            if removed_known && !kept_any_new && !self.known.iter().any(|k| k.is_some()) {
                self.known = Vec::new();
            }
        }
        if track_est {
            let kept_any_new = scratch.mid_estimates.iter().any(|e| e.is_some());
            splice_vec_drain(
                &mut self.estimates,
                old_range.clone(),
                &mut scratch.mid_estimates,
            );
            if removed_est && !kept_any_new && !self.estimates.iter().any(|e| e.is_some()) {
                self.estimates = Vec::new();
            }
        }
        if track_no_anchor {
            let kept_any_new = scratch.mid_no_anchor.iter().any(|&v| v);
            splice_vec_drain(
                &mut self.row_no_anchor,
                old_range.clone(),
                &mut scratch.mid_no_anchor,
            );
            if removed_no_anchor
                && !kept_any_new
                && !self.row_no_anchor.iter().any(|&v| v)
            {
                self.row_no_anchor = Vec::new();
            }
        }
        self.places
            .splice_range(&mut self.keys, old_range, new_keys.drain(..));
        if pure_prepend {
            let start = self.range.start.min(old_len);
            let end = self.range.end.min(old_len);
            if start < end {
                self.range = (start + new_mid)..(end + new_mid);
            }
        }

        if new_mid < old_mid {
            shrink_hysteresis_deque(&mut self.keys);
            shrink_hysteresis_deque(&mut self.born);
            shrink_hysteresis_deque(&mut self.measured);
            shrink_hysteresis(&mut self.known);
            shrink_hysteresis(&mut self.estimates);
            shrink_hysteresis(&mut self.row_no_anchor);
        }

        scratch.clear_work();
        scratch.shrink_if_bloated();
        self.splice_scratch = scratch;

        self.keys_gen = self.keys_gen.wrapping_add(1);
        self.layout_gen = self.layout_gen.wrapping_add(1);
        if !pure_prepend {
            self.heights_cache.clear_reconcile();
            if was_clean_for_splice
                && (self.heights_cache.known.has_stamp() || self.heights_cache.estimates.has_stamp())
            {
                self.heights_cache.pending_splice =
                    Some((old_len, splice_start, splice_start + new_mid));
            } else {
                self.heights_cache.clear_stamp();
            }
            self.recount_height_layers();
        }
        self.clear_reported_visible();
        #[cfg(debug_assertions)]
        {
            self.append_only_fast = false;
        }
        debug_assert_eq!(self.extents.has_stale(), self.heights_cache.is_pending());
        Some(anchor)
    }
}
