//! Sparse eligibility and cleared-cache run tracking for culled vertical flex columns.

use crate::cache::NO_OVERFLOW;
use crate::scratch::{AUTO_HEIGHT_MASK, HEIGHT_MONO_MASK};
use crate::types::AlignItems;

use super::slot::{BoxLayout, SlotId};
use super::{CommitPhase, LayoutStore, UNMOUNTED};

/// Maximum cached culled columns retained per [`LayoutStore`].
pub(crate) const MAX_CULL_COLUMN_CACHES: usize = 16;

/// Cached child-scan summary and cleared-cache intervals for one culled vertical flex column.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CulledColumnCache {
    pub(crate) list_slot: u32,
    pub(crate) child_start: u32,
    pub(crate) count: u32,
    pub(crate) whole_rows: bool,
    pub(crate) has_pct_margin: bool,
    pub(crate) all_same: bool,
    pub(crate) gap_bits: u32,
    pub(crate) inset_top_bits: u32,
    pub(crate) inset_h_bits: u32,
    pub(crate) inset_left_bits: u32,
    pub(crate) cached_inner_w_bits: Option<u32>,
    pub(crate) align_items: AlignItems,
    pub(crate) first_child: u32,
    pub(crate) content_h: f32,
    /// Up to two sorted, disjoint, non-adjacent half-open child-ordinal ranges `[from, to)`
    /// whose `caches[ci]` is empty and `cache_overflow[ci] == NO_OVERFLOW`.
    /// Empty slots are stored as `(0, 0)`.
    pub(crate) cleared_runs: [(u32, u32); 2],
    /// Direct child slot currently being materialized (`UNMOUNTED` when idle) so its own
    /// `cache_store` does not flush unrelated `cleared_runs`.
    pub(crate) materializing_slot: u32,
}

/// Lookup parameters for [`LayoutStore::match_cull_column_cache`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct CullCacheKey {
    pub(crate) list_slot: u32,
    pub(crate) child_start: u32,
    pub(crate) count: u32,
    pub(crate) whole_rows: bool,
    pub(crate) gap_bits: u32,
    pub(crate) inset_top_bits: u32,
    pub(crate) inset_h_bits: u32,
    pub(crate) inset_left_bits: u32,
    pub(crate) inner_w_bits: Option<u32>,
    pub(crate) align_items: AlignItems,
}

/// Hoisted invariant parameters for a contiguous run of culled uniform rows `[from, to)`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct UniformCulledRun {
    pub(crate) list_slot: u32,
    pub(crate) child_start: u32,
    pub(crate) from: u32,
    pub(crate) to: u32,
    pub(crate) start_y: f32,
    pub(crate) gap: f32,
    pub(crate) margin_top: f32,
    pub(crate) step: f32,
    pub(crate) base_box: BoxLayout,
}

#[inline]
pub(super) fn keep_two_largest(items: [(u32, u32); 3], n: usize) -> [(u32, u32); 2] {
    match n {
        0 => [(0, 0); 2],
        1 => [items[0], (0, 0)],
        2 => [items[0], items[1]],
        _ => {
            let l0 = items[0].1 - items[0].0;
            let l1 = items[1].1 - items[1].0;
            let l2 = items[2].1 - items[2].0;
            if l0 <= l1 && l0 <= l2 {
                [items[1], items[2]]
            } else if l1 <= l2 {
                [items[0], items[2]]
            } else {
                [items[0], items[1]]
            }
        }
    }
}

#[inline]
pub(super) fn runs_contain(runs: [(u32, u32); 2], from: u32, to: u32) -> bool {
    from >= to || (runs[0].0 <= from && to <= runs[0].1) || (runs[1].0 <= from && to <= runs[1].1)
}

#[inline]
pub(super) fn insert_cleared_run(runs: &mut [(u32, u32); 2], from: u32, to: u32) {
    if from >= to {
        return;
    }
    let mut items = [(0u32, 0u32); 3];
    let mut n = 0usize;
    for r in *runs {
        if r.0 < r.1 {
            items[n] = r;
            n += 1;
        }
    }
    items[n] = (from, to);
    n += 1;
    if n >= 2 && items[0] > items[1] {
        items.swap(0, 1);
    }
    if n == 3 {
        if items[1] > items[2] {
            items.swap(1, 2);
        }
        if items[0] > items[1] {
            items.swap(0, 1);
        }
    }
    let mut merged = [(0u32, 0u32); 3];
    let mut m = 0usize;
    for &r in &items[..n] {
        if m > 0 && r.0 <= merged[m - 1].1 {
            merged[m - 1].1 = merged[m - 1].1.max(r.1);
        } else {
            merged[m] = r;
            m += 1;
        }
    }
    *runs = keep_two_largest(merged, m);
}

#[inline]
pub(super) fn remove_cleared_index(runs: &mut [(u32, u32); 2], k: u32) {
    let mut out = [(0u32, 0u32); 3];
    let mut n = 0usize;
    for (from, to) in *runs {
        if from >= to {
            continue;
        }
        if k < from || k >= to {
            out[n] = (from, to);
            n += 1;
        } else {
            if from < k {
                out[n] = (from, k);
                n += 1;
            }
            if k + 1 < to {
                out[n] = (k + 1, to);
                n += 1;
            }
        }
    }
    *runs = keep_two_largest(out, n);
}

/// Computes the exclusive end ordinal of a contiguous culled uniform run starting at `k`.
#[inline]
pub(crate) fn uniform_culled_run_end(
    pins: &[u32],
    pin_cursor: u32,
    count: u32,
    k: u32,
    start_y: f32,
    first_row_y: f32,
    gap: f32,
    margin_top: f32,
    step: f32,
    ch: f32,
    mat_y0: f32,
    mat_y1: f32,
) -> u32 {
    let pin_limit = pins
        .get(pin_cursor as usize)
        .copied()
        .unwrap_or(count)
        .min(count);
    if first_row_y > mat_y1 {
        return pin_limit;
    }
    let mut probe_y = start_y + step;
    let mut end = k + 1;
    while end < pin_limit && ((probe_y + gap) + margin_top) + ch < mat_y0 {
        probe_y += step;
        end += 1;
    }
    end
}

/// Returns the first `row_y` in a uniform run that contributes to scrollable overflow.
#[inline]
pub(crate) fn first_overflow_row_y(
    start_y: f32,
    gap: f32,
    margin_top: f32,
    step: f32,
    count: u32,
    first_row_y: f32,
    last_row_y: f32,
    border_top: f32,
    ch: f32,
    is_scroll: bool,
) -> Option<f32> {
    if !is_scroll || (first_row_y - border_top) + ch > 0.0 {
        return Some(first_row_y);
    }
    if (last_row_y - border_top) + ch <= 0.0 {
        return None;
    }
    let mut probe_y = start_y;
    for _ in 0..count {
        let ry = (probe_y + gap) + margin_top;
        if (ry - border_top) + ch > 0.0 {
            return Some(ry);
        }
        probe_y += step;
    }
    None
}

/// Mirrors `LayoutStore::mark_box_written`'s non-ascending `prev_boxes` insertion outside
/// `CommitPhase::PartialFlattening`.
#[cold]
#[inline(never)]
fn push_prev_box_slow(
    prev: &mut Vec<(u32, BoxLayout)>,
    sorted_len: &mut usize,
    all_sorted: &mut bool,
    key: u32,
    old: BoxLayout,
) {
    if *all_sorted {
        let len = prev.len();
        let min_pos = len.saturating_sub(8);
        let mut pos = len - 1;
        while pos > min_pos && prev[pos - 1].0 > key {
            pos -= 1;
        }
        if pos == 0 || prev[pos - 1].0 < key {
            prev.insert(pos, (key, old));
            *sorted_len = len + 1;
            return;
        }
        *sorted_len = len;
        *all_sorted = false;
    }
    prev.push((key, old));
}

impl LayoutStore {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn set_box_layout_precomputed(&mut self, idx: usize, next: BoxLayout) {
        if !self.boxes[idx].bit_eq(&next) {
            self.mark_box_written(idx);
            self.boxes[idx] = next;
            self.clear_hidden_cleared(idx);
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn clear_cull_column_caches(&mut self) {
        self.scratch.height_mono.clear();
        self.cull_column_caches.clear();
    }

    /// Clears all 8 packed bits of `height_mono` (both `auto_height` bits `0..6` and
    /// `subtree_height_monotonic` bits `6..8`) for `slot_id` and every cached ancestor, stepping
    /// past `slot_id` even when its own entry is `0` (e.g. a previously skipped `Absolute` or
    /// `Display::None` child promoted into flow).
    #[inline]
    fn invalidate_height_mono_slot(&mut self, slot_id: u32) {
        let memo = &mut self.scratch.height_mono;
        if memo.is_empty() {
            return;
        }
        let start = slot_id as usize;
        if let Some(entry) = memo.get_mut(start) {
            *entry = 0;
        }
        let mut cur = self.parents.get(start).copied().unwrap_or(UNMOUNTED);
        while cur != UNMOUNTED {
            let idx = cur as usize;
            let Some(entry) = memo.get_mut(idx) else { break };
            if *entry == 0 {
                break;
            }
            *entry = 0;
            cur = self.parents.get(idx).copied().unwrap_or(UNMOUNTED);
        }
    }

    /// Clears only the packed `auto_height` memo bits (`0..6`) for `slot_id` and every ancestor
    /// with any bit in `0..6` set, preserving `subtree_height_monotonic` bits (`6..8`). Steps past
    /// `slot_id` unconditionally so cached ancestors are cleared even if `slot_id`'s own entry is 0.
    #[cold]
    #[inline(never)]
    pub(super) fn invalidate_auto_height_bits(&mut self, slot_id: u32) {
        let memo = &mut self.scratch.height_mono;
        if memo.is_empty() {
            return;
        }
        let start = slot_id as usize;
        if let Some(entry) = memo.get_mut(start) {
            *entry &= HEIGHT_MONO_MASK;
        }
        let mut cur = self.parents.get(start).copied().unwrap_or(UNMOUNTED);
        while cur != UNMOUNTED {
            let idx = cur as usize;
            let Some(entry) = memo.get_mut(idx) else { break };
            if (*entry & AUTO_HEIGHT_MASK) == 0 {
                break;
            }
            *entry &= HEIGHT_MONO_MASK;
            cur = self.parents.get(idx).copied().unwrap_or(UNMOUNTED);
        }
    }

    #[inline]
    pub(super) fn invalidate_active_scroll_cull_auto_height(&mut self) {
        if self.scratch.height_mono.is_empty() || self.scroll_cull_targets.is_empty() {
            return;
        }
        for i in 0..self.scroll_cull_targets.len() {
            let list = self.scroll_cull_targets[i].list_slot.0;
            let vp = self.scroll_cull_targets[i].vp_slot.0;
            self.invalidate_auto_height_bits(list);
            if vp != list {
                self.invalidate_auto_height_bits(vp);
            }
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn clear_cull_materializing(&mut self) {
        if self.cull_column_caches.is_empty() {
            return;
        }
        for e in &mut self.cull_column_caches {
            e.materializing_slot = UNMOUNTED;
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn clear_cull_materializing_for(&mut self, list_slot: u32) {
        if self.cull_column_caches.is_empty() {
            return;
        }
        if let Some(e) = self
            .cull_column_caches
            .iter_mut()
            .find(|e| e.list_slot == list_slot)
        {
            e.materializing_slot = UNMOUNTED;
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn invalidate_cull_column_slot(&mut self, slot: u32) {
        self.invalidate_height_mono_slot(slot);
        if self.cull_column_caches.is_empty() {
            return;
        }
        let parent = self
            .parents
            .get(slot as usize)
            .copied()
            .unwrap_or(UNMOUNTED);
        self.cull_column_caches
            .retain(|e| e.list_slot != slot && e.list_slot != parent);
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn invalidate_cull_cleared_for_slot(&mut self, slot: u32) {
        if self.cull_column_caches.is_empty() {
            return;
        }
        let parent = self
            .parents
            .get(slot as usize)
            .copied()
            .unwrap_or(UNMOUNTED);
        if parent == UNMOUNTED {
            return;
        }
        for e in &mut self.cull_column_caches {
            if e.list_slot == parent && e.materializing_slot != slot {
                e.cleared_runs = [(0, 0); 2];
            }
        }
    }

    #[inline]
    pub(crate) fn match_cull_column_cache(&self, key: &CullCacheKey) -> Option<CulledColumnCache> {
        if self.cull_column_caches.is_empty() {
            return None;
        }
        self.cull_column_caches.iter().copied().find(|e| {
            e.list_slot == key.list_slot
                && e.child_start == key.child_start
                && e.count == key.count
                && e.whole_rows == key.whole_rows
                && e.gap_bits == key.gap_bits
                && e.inset_top_bits == key.inset_top_bits
                && e.inset_h_bits == key.inset_h_bits
                && if e.all_same {
                    !e.has_pct_margin || e.cached_inner_w_bits == key.inner_w_bits
                } else {
                    e.cached_inner_w_bits == key.inner_w_bits
                        && (key.inner_w_bits.is_none()
                            || (e.align_items == key.align_items
                                && e.inset_left_bits == key.inset_left_bits))
                }
        })
    }

    #[inline]
    pub(crate) fn upsert_cull_column_cache(
        &mut self,
        key: &CullCacheKey,
        has_pct_margin: bool,
        all_same: bool,
        first_child: u32,
        content_h: f32,
    ) {
        let mut entry = CulledColumnCache {
            list_slot: key.list_slot,
            child_start: key.child_start,
            count: key.count,
            whole_rows: key.whole_rows,
            has_pct_margin,
            all_same,
            gap_bits: key.gap_bits,
            inset_top_bits: key.inset_top_bits,
            inset_h_bits: key.inset_h_bits,
            inset_left_bits: key.inset_left_bits,
            cached_inner_w_bits: key.inner_w_bits,
            align_items: key.align_items,
            first_child,
            content_h,
            cleared_runs: [(0, 0); 2],
            materializing_slot: UNMOUNTED,
        };
        if let Some(pos) = self
            .cull_column_caches
            .iter()
            .position(|e| e.list_slot == key.list_slot)
        {
            let prev = self.cull_column_caches[pos];
            if prev.child_start == entry.child_start && prev.count == entry.count {
                entry.cleared_runs = prev.cleared_runs;
            }
            self.cull_column_caches[pos] = entry;
            return;
        }
        if self.cull_column_caches.len() >= MAX_CULL_COLUMN_CACHES {
            let Some(evict) = self
                .cull_column_caches
                .iter()
                .position(|e| e.materializing_slot == UNMOUNTED)
            else {
                return;
            };
            self.cull_column_caches.remove(evict);
        }
        self.cull_column_caches.push(entry);
    }

    #[inline]
    pub(crate) fn note_cull_child_materializing(
        &mut self,
        list_slot: u32,
        child_slot: u32,
        k: u32,
    ) {
        if self.cull_column_caches.is_empty() {
            return;
        }
        if let Some(e) = self
            .cull_column_caches
            .iter_mut()
            .find(|e| e.list_slot == list_slot)
        {
            remove_cleared_index(&mut e.cleared_runs, k);
            e.materializing_slot = child_slot;
        }
    }

    #[inline]
    pub(crate) fn cull_run_caches_cleared(&self, list_slot: u32, from: u32, to: u32) -> bool {
        self.cull_column_caches
            .iter()
            .find(|e| e.list_slot == list_slot)
            .is_some_and(|e| runs_contain(e.cleared_runs, from, to))
    }

    #[inline]
    fn record_cull_cleared_run(&mut self, list_slot: u32, child_start: u32, from: u32, to: u32) {
        if let Some(e) = self
            .cull_column_caches
            .iter_mut()
            .find(|e| e.list_slot == list_slot && e.child_start == child_start && to <= e.count)
        {
            insert_cleared_run(&mut e.cleared_runs, from, to);
        }
    }

    /// Writes `BoxLayout` and clears caches for `[run.from, run.to)`, returning `(end_y, last_row_y)`.
    pub(crate) fn apply_uniform_culled_run(&mut self, run: &UniformCulledRun) -> (f32, f32) {
        debug_assert!(run.from < run.to);
        let no_uniform_grids = self.uniform_grids.is_empty();
        let fast_boxes =
            self.phase != CommitPhase::PartialFlattening && self.hidden_cleared_count == 0;
        let mut cur_y = run.start_y;
        let mut last_row_y = (cur_y + run.gap) + run.margin_top;
        if !fast_boxes || !no_uniform_grids {
            for j in run.from..run.to {
                let row_y = (cur_y + run.gap) + run.margin_top;
                last_row_y = row_y;
                let child = SlotId(self.curr_children[run.child_start as usize + j as usize]);
                self.set_box_layout_precomputed(
                    child.0 as usize,
                    BoxLayout {
                        y: row_y,
                        ..run.base_box
                    },
                );
                self.clear_culled_subtree_cache(child);
                cur_y += run.step;
            }
            return (cur_y, last_row_y);
        }
        let skip_cache_clear = self.cull_run_caches_cleared(run.list_slot, run.from, run.to);
        let track_written = self.boxes_clean_since_apply;
        let slice_start = run.child_start as usize + run.from as usize;
        let run_len = (run.to - run.from) as usize;
        let Self {
            curr_children,
            boxes,
            caches,
            cache_overflow,
            cache_overflows,
            box_written_slots,
            prev_boxes,
            prev_boxes_sorted_len,
            ..
        } = self;
        let kids = &curr_children[slice_start..slice_start + run_len];
        let words_needed = boxes.len().div_ceil(64);
        let prev = prev_boxes.get_mut();
        let sorted_len = prev_boxes_sorted_len.get_mut();
        let prev_len = prev.len();
        let mut all_sorted = *sorted_len == prev_len;
        let mut has_prev = prev_len > 0;
        let mut last_key = if has_prev { prev[prev_len - 1].0 } else { 0 };
        let mut bits_resized = false;
        let mut prev_reserved = false;
        for (off, &child_raw) in kids.iter().enumerate() {
            let row_y = (cur_y + run.gap) + run.margin_top;
            last_row_y = row_y;
            let ci = child_raw as usize;
            let next = BoxLayout {
                y: row_y,
                ..run.base_box
            };
            let old = boxes[ci];
            if !old.bit_eq(&next) {
                if track_written {
                    if !bits_resized {
                        if box_written_slots.len() < words_needed {
                            box_written_slots.resize(words_needed, 0);
                        }
                        bits_resized = true;
                    }
                    let word = ci >> 6;
                    let bit = 1u64 << (ci & 63);
                    if (box_written_slots[word] & bit) == 0 {
                        box_written_slots[word] |= bit;
                        if !prev_reserved {
                            prev.reserve(run_len - off);
                            prev_reserved = true;
                        }
                        let key = ci as u32;
                        if all_sorted && (!has_prev || last_key < key) {
                            prev.push((key, old));
                            has_prev = true;
                            last_key = key;
                        } else {
                            push_prev_box_slow(prev, sorted_len, &mut all_sorted, key, old);
                        }
                    }
                }
                boxes[ci] = next;
            }
            if !skip_cache_clear {
                caches[ci].clear(&mut cache_overflow[ci], cache_overflows);
            } else {
                debug_assert!(caches[ci].is_empty() && cache_overflow[ci] == NO_OVERFLOW);
            }
            cur_y += run.step;
        }
        if track_written && all_sorted {
            *sorted_len = prev.len();
        }
        if !skip_cache_clear {
            self.record_cull_cleared_run(run.list_slot, run.child_start, run.from, run.to);
        }
        (cur_y, last_row_y)
    }
}
