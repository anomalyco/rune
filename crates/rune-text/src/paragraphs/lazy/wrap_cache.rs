//! Per-row `[w_lo, w_hi)` break-validity interval cache and span-free run-key digest table for
//! deferred `fixed_wrap` waiting runs (`Part of #7351`).

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::rc::Rc;

use crate::layout::cache::CacheLease;

use super::super::{Lazy, ParagraphLayout};
use super::{AsciiLine, FixedWrapCfg, FixedWrapMetrics};

mod builder;
mod groups;
#[cfg(test)]
mod groups_tests;
mod mutate;
#[cfg(test)]
mod mutate_tests;
#[cfg(test)]
mod prefix_preflight_tests;
#[cfg(test)] mod wrap_anywhere_tests;
mod rebreak;
mod rows;
mod stage;

pub(in crate::paragraphs) use groups::{
    BreakGroupPlan, GROUP_MIN_BYTES, MonoCellSums, encode_break_groups, measure_break_groups,
};
pub(in crate::paragraphs) use mutate::{finish_layout_wrap_cache, finish_spliced_wrap_cache_with_len};
#[cfg(test)]
pub(in crate::paragraphs) use mutate::finish_spliced_wrap_cache;
pub(in crate::paragraphs) use rebreak::{WrapCacheLookup, try_rebreak_fixed_wrap_run};
#[cfg(test)]
pub(in crate::paragraphs) use rebreak::{
    take_wrap_cache_group_hits, take_wrap_cache_row_hits, take_wrap_cache_row_misses,
    take_wrap_cache_run_digest_hits, take_wrap_cache_run_rehashes,
};
#[cfg(test)]
pub(in crate::paragraphs) use rows::take_row_chunk_allocs;
#[cfg(test)]
use stage::take_wrap_cache_merge_peak_bytes;

/// Maximum source-line byte length stored in a packed [`FixedWrapRow`] (`14` bits).
pub(in crate::paragraphs) const FIXED_WRAP_ROW_MAX_BYTES: usize = (1 << 14) - 1;
const FIXED_WRAP_ROW_MAX_LINES: u32 = (1 << 14) - 1;
const ROW_LEN_MASK: u32 = (1 << 14) - 1;
const ROW_LINES_SHIFT: u32 = 14;
const ROW_HAS_TAB: u32 = 1 << 28;
const ROW_HAS_LETTER: u32 = 1 << 29;
const ROW_CRLF: u32 = 1 << 30;

const MAX_WRAP_SHIFTS: usize = 32;

/// Per-layout heap-byte cap for [`FixedWrapCache`] (8 MiB desktop, 2 MiB web/mobile).
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(in crate::paragraphs) const FIXED_WRAP_CACHE_MAX_BYTES: usize = 2 * 1024 * 1024;
/// Per-layout heap-byte cap for [`FixedWrapCache`] (8 MiB desktop, 2 MiB web/mobile).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(in crate::paragraphs) const FIXED_WRAP_CACHE_MAX_BYTES: usize = 8 * 1024 * 1024;

#[inline]
pub(super) const fn rc_box_bytes() -> usize {
    (2 * size_of::<usize>()).saturating_add(size_of::<RefCell<FixedWrapCache>>())
}

#[inline]
const fn payload_budget(max_bytes: usize) -> usize {
    max_bytes.saturating_sub(rc_box_bytes())
}

#[inline]
fn try_push_bounded<T>(vec: &mut Vec<T>, item: T, max_total_bytes: usize) {
    let elem = size_of::<T>();
    if elem == 0 || vec.len().saturating_add(1).saturating_mul(elem) > max_total_bytes {
        return;
    }
    if vec.len() == vec.capacity() {
        let max_cap = max_total_bytes / elem;
        let cur = vec.capacity();
        if cur >= max_cap {
            return;
        }
        let target = if cur == 0 { 16.min(max_cap) } else { cur.saturating_mul(2).min(max_cap) };
        vec.reserve_exact(target - cur);
    }
    vec.push(item);
}

/// Cached break summary for one non-empty `\n`-free source row, valid for every wrap width `mw`
/// satisfying `w_lo <= mw && mw < w_hi`.
#[derive(Clone, Copy, Debug)]
struct FixedWrapRow {
    raw_start: u32,
    packed: u32,
    w_lo: f32,
    w_hi: f32,
    width: f32,
    full_width: f32,
}

const _: () = assert!(size_of::<FixedWrapRow>() == 24);

impl FixedWrapRow {
    const ZERO: Self = Self { raw_start: 0, packed: 0, w_lo: 0.0, w_hi: 0.0, width: 0.0, full_width: 0.0 };

    #[inline]
    fn new(start: usize, byte_len: usize, m: FixedWrapMetrics, has_letter: bool, crlf: bool) -> Option<Self> {
        if byte_len == 0
            || byte_len > FIXED_WRAP_ROW_MAX_BYTES
            || m.lines == 0
            || m.lines > FIXED_WRAP_ROW_MAX_LINES
        {
            return None;
        }
        let raw_start = u32::try_from(start).ok()?;
        let packed = (byte_len as u32)
            | (m.lines << ROW_LINES_SHIFT)
            | if m.has_tab { ROW_HAS_TAB } else { 0 }
            | if has_letter { ROW_HAS_LETTER } else { 0 }
            | if crlf { ROW_CRLF } else { 0 };
        Some(Self { raw_start, packed, w_lo: m.w_lo, w_hi: m.w_hi, width: m.widths[0], full_width: m.widths[1] })
    }

    /// Placeholder slot preserving chunk alignment for a row that became non-ASCII (`lines == 0`,
    /// empty width interval `[+inf, 0.0)`, no break groups); every lookup/cursor read misses it.
    #[inline]
    fn invalid(start: usize, byte_len: usize, crlf: bool) -> Option<Self> {
        if byte_len == 0 || byte_len > FIXED_WRAP_ROW_MAX_BYTES { return None; }
        let raw_start = u32::try_from(start).ok()?;
        let packed = (byte_len as u32) | if crlf { ROW_CRLF } else { 0 };
        Some(Self { raw_start, packed, w_lo: f32::INFINITY, w_hi: 0.0, width: 0.0, full_width: 0.0 })
    }

    #[inline] const fn byte_len(self) -> usize { (self.packed & ROW_LEN_MASK) as usize }
    #[inline] const fn end_u32(self) -> u32 { self.raw_start.saturating_add(self.byte_len() as u32) }
    #[inline] const fn lines(self) -> u32 { (self.packed >> ROW_LINES_SHIFT) & ROW_LEN_MASK }
    #[inline] const fn is_valid(self) -> bool { self.lines() != 0 }
    #[inline] const fn has_tab(self) -> bool { self.packed & ROW_HAS_TAB != 0 }
    #[inline] const fn has_letter(self) -> bool { self.packed & ROW_HAS_LETTER != 0 }
    #[inline] const fn crlf(self) -> bool { self.packed & ROW_CRLF != 0 }
    #[inline] const fn sep_len(self) -> usize { if self.crlf() { 2 } else { 1 } }
    #[inline] fn hits(self, mw: f32) -> bool { self.is_valid() && self.w_lo <= mw && mw < self.w_hi }
    #[inline] fn bits_eq(self, o: Self) -> bool {
        self.raw_start == o.raw_start && self.packed == o.packed
            && self.w_lo.to_bits() == o.w_lo.to_bits() && self.w_hi.to_bits() == o.w_hi.to_bits()
            && self.width.to_bits() == o.width.to_bits() && self.full_width.to_bits() == o.full_width.to_bits()
    }
}

/// Intermediate `KeyHasher` state captured right before hashing `(lines, "run")` for a span-free
/// packed waiting run (`src_lines >= 2`) whose rows are cached (`fixed_wrap` or fully cached 1-line).
#[derive(Clone, Copy, Debug)]
struct FixedWrapRunDigest {
    raw_start: u32,
    raw_end: u32,
    pre_lines_hash: u64,
}

const _: () = assert!(size_of::<FixedWrapRunDigest>() == 16);

/// Piecewise-constant cumulative byte shift starting at `(from_row, from_run)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WrapShiftSpan {
    from_row: u32,
    from_run: u32,
    d_byte: i32,
}

const _: () = assert!(size_of::<WrapShiftSpan>() == 12);

/// Value-based validity stamp guarding [`FixedWrapCache`] (never a raw `Rc` pointer).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::paragraphs) struct WrapCacheStamp {
    doc_len: usize,
    style_key: u64,
    scale_bits: u32,
    shaped_epoch: u64,
    family_features_hash: u64,
    proportional: bool,
    mono_style: bool,
    tab_columns: u8,
    wrap_anywhere: bool,
    group_plan: Option<groups::BreakGroupPlanKey>,
}

impl WrapCacheStamp {
    #[inline]
    pub(in crate::paragraphs) fn from_ascii_cfg(
        doc_len: usize,
        style_key: u64,
        shaped_epoch: u64,
        family_features_hash: u64,
        ascii: &AsciiLine,
        cfg: FixedWrapCfg,
    ) -> Self {
        Self {
            doc_len, style_key, scale_bits: cfg.scale.to_bits(), shaped_epoch, family_features_hash,
            proportional: cfg.proportional, mono_style: cfg.mono_style, tab_columns: cfg.tab_columns,
            wrap_anywhere: cfg.wrap_anywhere,
            group_plan: groups::BreakGroupPlan::from_ascii_cfg(ascii, cfg).map(groups::BreakGroupPlan::key),
        }
    }
}

/// Pass-local staging buffer of newly measured [`FixedWrapRow`]s, optional break-group words, and
/// [`FixedWrapRunDigest`]s in the *new* document's byte coordinates.
pub(in crate::paragraphs) struct WrapStage {
    staged: stage::StagedRows,
    runs: Vec<FixedWrapRunDigest>,
    max_bytes: usize,
    existing_live_bytes: usize,
}

impl Default for WrapStage {
    #[inline] fn default() -> Self { Self::with_max_bytes(FIXED_WRAP_CACHE_MAX_BYTES) }
}

impl WrapStage {
    #[inline]
    pub(in crate::paragraphs) const fn with_max_bytes(max_bytes: usize) -> Self {
        Self::with_existing_bytes(max_bytes, 0)
    }

    #[inline]
    pub(in crate::paragraphs) const fn with_existing_bytes(max_bytes: usize, existing_live_bytes: usize) -> Self {
        Self { staged: stage::StagedRows::empty(), runs: Vec::new(), max_bytes, existing_live_bytes }
    }

    #[inline]
    pub(in crate::paragraphs) fn for_existing(existing: Option<&Rc<RefCell<FixedWrapCache>>>, stamp: Option<&WrapCacheStamp>) -> Self {
        let live = existing
            .and_then(|wc| wc.try_borrow().ok())
            .filter(|c| stamp.is_none_or(|s| c.matches_stamp(s)))
            .map_or(0, |c| c.heap_bytes());
        Self::with_existing_bytes(FIXED_WRAP_CACHE_MAX_BYTES, live)
    }

    #[inline] pub(in crate::paragraphs) fn is_empty(&self) -> bool { self.staged.is_empty() && self.runs.is_empty() }

    #[inline]
    fn live_base_bytes(&self) -> usize {
        self.existing_live_bytes.max(rc_box_bytes())
    }

    #[inline]
    fn stage_budget(&self) -> usize {
        self.max_bytes.saturating_sub(self.live_base_bytes())
    }

    #[inline]
    fn remaining_row_budget(&self) -> usize {
        self.stage_budget().saturating_sub(self.runs.capacity().saturating_mul(size_of::<FixedWrapRunDigest>()))
    }

    #[inline]
    fn row_peak_base(&self) -> usize {
        self.live_base_bytes().saturating_add(self.runs.capacity().saturating_mul(size_of::<FixedWrapRunDigest>()))
    }

    #[inline]
    fn note_stage_peak(&self) {
        stage::note_merge_peak(self.row_peak_base().saturating_add(self.staged.allocated_bytes()));
    }

    #[inline]
    pub(in crate::paragraphs) fn can_stage_groups(&self) -> bool {
        self.staged.can_stage_groups(self.remaining_row_budget(), self.max_bytes)
    }

    #[inline]
    pub(in crate::paragraphs) fn push_row(&mut self, start: usize, byte_len: usize, m: FixedWrapMetrics, has_letter: bool, crlf: bool) {
        if let Some(row) = FixedWrapRow::new(start, byte_len, m, has_letter, crlf) {
            let (rem, peak_base) = (self.remaining_row_budget(), self.row_peak_base());
            self.staged.push(row, None, false, rem, self.max_bytes, peak_base);
            self.note_stage_peak();
        }
    }

    #[inline]
    pub(in crate::paragraphs) fn push_row_with_groups(&mut self, start: usize, byte_len: usize, m: FixedWrapMetrics, has_letter: bool, crlf: bool, words: &[u16]) {
        if let Some(row) = FixedWrapRow::new(start, byte_len, m, has_letter, crlf) {
            let (rem, peak_base) = (self.remaining_row_budget(), self.row_peak_base());
            self.staged.push(row, Some(words), false, rem, self.max_bytes, peak_base);
            self.note_stage_peak();
        }
    }

    #[inline]
    pub(in crate::paragraphs) fn push_row_keep_groups(&mut self, start: usize, byte_len: usize, m: FixedWrapMetrics, has_letter: bool, crlf: bool) {
        if let Some(row) = FixedWrapRow::new(start, byte_len, m, has_letter, crlf) {
            let (rem, peak_base) = (self.remaining_row_budget(), self.row_peak_base());
            self.staged.push(row, None, true, rem, self.max_bytes, peak_base);
            self.note_stage_peak();
        }
    }

    #[inline]
    pub(in crate::paragraphs) fn push_run(&mut self, start: usize, end: usize, pre_lines_hash: u64) {
        let budget = self.stage_budget();
        let max_run_bytes = (payload_budget(self.max_bytes) / 8).min(budget.saturating_sub(self.staged.budget_bytes()));
        if self.runs.len().saturating_add(1).saturating_mul(size_of::<FixedWrapRunDigest>()) > max_run_bytes {
            self.note_stage_peak();
            return;
        }
        if start < end && let (Ok(raw_start), Ok(raw_end)) = (u32::try_from(start), u32::try_from(end)) {
            try_push_bounded(&mut self.runs, FixedWrapRunDigest { raw_start, raw_end, pre_lines_hash }, max_run_bytes);
            self.note_stage_peak();
        }
    }

    #[inline]
    fn mark(&self) -> (usize, usize, usize, usize, bool) {
        let (a, b, c, d) = self.staged.mark();
        (a, b, c, self.runs.len(), d)
    }

    #[inline]
    fn rollback(&mut self, (a, b, c, runm, d): (usize, usize, usize, usize, bool)) {
        self.staged.rollback((a, b, c, d));
        self.runs.truncate(runm);
    }

    #[inline]
    fn into_parts(self) -> (stage::StagedRows, Vec<FixedWrapRunDigest>) { (self.staged, self.runs) }

    #[cfg(test)] pub(super) fn row_len(&self) -> usize { self.staged.len() }
    #[cfg(test)] pub(super) fn allocated_bytes(&self) -> usize {
        self.staged.allocated_bytes().saturating_add(self.runs.capacity().saturating_mul(size_of::<FixedWrapRunDigest>()))
    }

    fn normalize(&mut self, max_bytes: usize, cache_live: usize) {
        let fixed_live = cache_live.saturating_add(self.runs.capacity().saturating_mul(size_of::<FixedWrapRunDigest>()));
        stage::note_merge_peak(fixed_live.saturating_add(self.staged.allocated_bytes()));
        self.staged.normalize(max_bytes.saturating_sub(fixed_live), fixed_live);
        if self.runs.len() > 1 {
            if !self.runs.is_sorted_by_key(|d| d.raw_start) {
                rune_core::sort::small_sort_unstable_by(&mut self.runs, |a, b| {
                    a.raw_start
                        .cmp(&b.raw_start)
                        .then_with(|| a.raw_end.cmp(&b.raw_end))
                        .then_with(|| a.pre_lines_hash.cmp(&b.pre_lines_hash))
                        .is_lt()
                });
            }
            let mut w = 0usize;
            for r in 0..self.runs.len() {
                while w > 0 && self.runs[w - 1].raw_end > self.runs[r].raw_start { w -= 1; }
                self.runs[w] = self.runs[r];
                w += 1;
            }
            self.runs.truncate(w);
        }
    }

    fn all_inside(&self, lo: usize, hi: usize) -> bool {
        self.staged.all_inside(lo, hi)
            && self.runs.iter().all(|d| (d.raw_start as usize) >= lo && (d.raw_end as usize) <= hi)
    }
}

/// Monotonic forward cursor over a [`FixedWrapCache`] (holds no borrow so `RefCell` borrows stay
/// scoped to each query).
#[derive(Clone, Copy, Default)]
pub(in crate::paragraphs) struct WrapCacheCursor {
    row_idx: usize,
    row_shift_idx: usize,
    row_shift: i32,
    run_idx: usize,
}

impl WrapCacheCursor {
    #[inline]
    fn sync_shift(&mut self, shifts: &[WrapShiftSpan]) {
        while self.row_shift_idx < shifts.len() && (shifts[self.row_shift_idx].from_row as usize) <= self.row_idx {
            self.row_shift = shifts[self.row_shift_idx].d_byte;
            self.row_shift_idx += 1;
        }
    }

    #[inline]
    fn reset_row(&mut self, cache: &FixedWrapCache, idx: usize) {
        self.row_idx = idx;
        if cache.shifts.is_empty() {
            (self.row_shift_idx, self.row_shift) = (0, 0);
        } else {
            let p = cache.shifts.partition_point(|s| (s.from_row as usize) <= idx);
            self.row_shift_idx = p;
            self.row_shift = if p == 0 { 0 } else { cache.shifts[p - 1].d_byte };
        }
    }

    #[inline]
    fn seek_row(&mut self, cache: &FixedWrapCache, byte: usize) {
        if let Some(row) = cache.rows.get(self.row_idx) {
            if !cache.shifts.is_empty() {
                self.sync_shift(&cache.shifts);
            }
            if let Some(cur) = (row.raw_start as usize).checked_add_signed(self.row_shift as isize) {
                if cur == byte {
                    return;
                }
                if cur < byte && cache.shifts.is_empty() {
                    let b = u32::try_from(byte).unwrap_or(u32::MAX);
                    self.row_idx = cache.rows.partition_point_from(self.row_idx, |r| r.raw_start < b);
                    return;
                }
            }
        }
        let idx = cache.row_lower_bound(byte);
        self.reset_row(cache, idx);
    }

    #[inline]
    fn current_row(&mut self, cache: &FixedWrapCache) -> Option<(usize, FixedWrapRow)> {
        let row = cache.rows.get(self.row_idx)?;
        if !row.is_valid() { return None; }
        if !cache.shifts.is_empty() {
            self.sync_shift(&cache.shifts);
        }
        let start = (row.raw_start as usize).checked_add_signed(self.row_shift as isize)?;
        Some((start, row))
    }

    #[inline]
    fn find_run_digest(&mut self, cache: &FixedWrapCache, start: usize, end: usize) -> Option<u64> {
        if self.run_idx < cache.runs.len()
            && cache.run_range_at(self.run_idx) == Some((start, end))
        {
            let h = cache.runs[self.run_idx].pre_lines_hash;
            self.run_idx += 1;
            return Some(h);
        }
        let idx = cache.run_lower_bound(start);
        self.run_idx = idx;
        if idx < cache.runs.len() && cache.run_range_at(idx) == Some((start, end)) {
            let h = cache.runs[idx].pre_lines_hash;
            self.run_idx = idx + 1;
            Some(h)
        } else {
            None
        }
    }
}

/// Sorted, shift-indexed per-row `[w_lo, w_hi)` break-validity cache attached to [`Lazy`].
pub(in crate::paragraphs) struct FixedWrapCache {
    stamp: WrapCacheStamp,
    rows: rows::RowStorage,
    runs: Vec<FixedWrapRunDigest>,
    shifts: Vec<WrapShiftSpan>,
    lease: CacheLease,
}

impl FixedWrapCache {
    #[inline]
    pub(super) fn empty_with_stamp(stamp: WrapCacheStamp) -> Self {
        Self { stamp, rows: rows::RowStorage::empty(), runs: Vec::new(), shifts: Vec::new(), lease: CacheLease::default() }
    }

    #[inline] pub(super) fn is_empty(&self) -> bool { self.rows.is_empty() && self.runs.is_empty() }
    #[inline] pub(in crate::paragraphs) fn matches_stamp(&self, stamp: &WrapCacheStamp) -> bool { self.stamp == *stamp }
    #[inline] pub(super) fn set_shaped_epoch(&mut self, shaped_epoch: u64) { self.stamp.shaped_epoch = shaped_epoch; }

    #[inline]
    fn own_heap_bytes(&self) -> usize {
        rc_box_bytes()
            .saturating_add(self.rows.pointer_vec_bytes())
            .saturating_add(self.runs.capacity().saturating_mul(size_of::<FixedWrapRunDigest>()))
            .saturating_add(self.shifts.capacity().saturating_mul(size_of::<WrapShiftSpan>()))
    }

    /// Exact heap bytes referenced by this live `Rc<RefCell<FixedWrapCache>>` allocation (including
    /// the `Rc` control block, `RefCell` wrapper, and any shared chunk/lineage boxes).
    #[inline]
    pub(in crate::paragraphs) fn heap_bytes(&self) -> usize {
        self.own_heap_bytes().saturating_add(self.rows.external_chunk_bytes())
    }

    #[inline]
    fn sync_gauge(&mut self) {
        let own = self.own_heap_bytes();
        self.lease.set(own);
        self.rows.sync_lineage_own(own);
    }

    fn clear_all(&mut self) {
        self.rows = rows::RowStorage::empty();
        self.runs = Vec::new();
        self.shifts = Vec::new();
        self.sync_gauge();
    }

    fn clone_cow(&self) -> Self {
        let mut next = Self {
            stamp: self.stamp,
            rows: self.rows.clone_cow(),
            runs: self.runs.clone(),
            shifts: self.shifts.clone(),
            lease: CacheLease::default(),
        };
        next.sync_gauge();
        next
    }

    #[inline]
    fn row_delta_at(&self, idx: usize) -> i32 {
        if self.shifts.is_empty() { return 0; }
        let p = self.shifts.partition_point(|s| (s.from_row as usize) <= idx);
        if p == 0 { 0 } else { self.shifts[p - 1].d_byte }
    }

    #[inline]
    fn run_delta_at(&self, idx: usize) -> i32 {
        if self.shifts.is_empty() { return 0; }
        let p = self.shifts.partition_point(|s| (s.from_run as usize) <= idx);
        if p == 0 { 0 } else { self.shifts[p - 1].d_byte }
    }

    #[inline]
    fn row_start_at(&self, idx: usize) -> Option<usize> {
        (self.rows.get(idx)?.raw_start as usize).checked_add_signed(self.row_delta_at(idx) as isize)
    }

    #[inline]
    fn run_range_at(&self, idx: usize) -> Option<(usize, usize)> {
        let d = self.run_delta_at(idx) as isize;
        let rec = &self.runs[idx];
        Some((
            (rec.raw_start as usize).checked_add_signed(d)?,
            (rec.raw_end as usize).checked_add_signed(d)?,
        ))
    }

    fn row_lower_bound(&self, byte: usize) -> usize {
        if self.shifts.is_empty() {
            let b = u32::try_from(byte).unwrap_or(u32::MAX);
            return self.rows.partition_point_from(0, |r| r.raw_start < b);
        }
        let (mut lo, mut hi) = (0usize, self.rows.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.row_start_at(mid).is_some_and(|s| s < byte) { lo = mid + 1; } else { hi = mid; }
        }
        lo
    }

    fn run_lower_bound(&self, byte: usize) -> usize {
        if self.shifts.is_empty() {
            let b = u32::try_from(byte).unwrap_or(u32::MAX);
            return self.runs.partition_point(|d| d.raw_start < b);
        }
        let (mut lo, mut hi) = (0usize, self.runs.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.run_range_at(mid).is_some_and(|(s, _)| s < byte) { lo = mid + 1; } else { hi = mid; }
        }
        lo
    }

    fn enforce_cap(&mut self, max_bytes: usize) {
        if self.heap_bytes() <= max_bytes { return; }
        self.rows.shrink_to_fit();
        self.runs.shrink_to_fit();
        self.shifts.shrink_to_fit();
        if self.heap_bytes() <= max_bytes { return; }
        if !self.materialize_shifts() { return; }
        self.shifts = Vec::new();
        let Some(budget) = max_bytes.checked_sub(rc_box_bytes()) else {
            self.clear_all();
            return;
        };
        let max_runs = (budget / 8) / size_of::<FixedWrapRunDigest>();
        if self.runs.len() > max_runs {
            self.runs.truncate(max_runs);
            self.runs.shrink_to_fit();
        }
        let run_bytes = self.runs.capacity().saturating_mul(size_of::<FixedWrapRunDigest>());
        self.rows.truncate_to_budget(budget.saturating_sub(run_bytes), max_bytes);
        self.prune_trailing_runs();
        if self.heap_bytes() > max_bytes {
            self.clear_all();
        }
    }

    fn prune_trailing_runs(&mut self) {
        if !self.shifts.is_empty() {
            return;
        }
        if let Some(last) = self.rows.last() {
            let limit = last.end_u32();
            let keep = self.runs.partition_point(|d| d.raw_end <= limit);
            if keep < self.runs.len() {
                self.runs.truncate(keep);
                self.runs.shrink_to_fit();
            }
        } else if !self.runs.is_empty() || self.runs.capacity() > 0 {
            self.runs = Vec::new();
        }
    }

    pub(super) fn trim_idle(&mut self, clear: bool) -> bool {
        let before = self.heap_bytes();
        if clear {
            self.clear_all();
            return self.heap_bytes() != before;
        }
        self.rows.shrink_to_fit();
        self.runs.shrink_to_fit();
        self.shifts.shrink_to_fit();
        self.sync_gauge();
        self.heap_bytes() != before
    }

    /// Looks up a single hitting row at `start..start + byte_len` for `mw` (used by eviction).
    pub(super) fn lookup_hit(&self, stamp: &WrapCacheStamp, start: usize, byte_len: usize, mw: f32) -> Option<([f32; 2], u32)> {
        if self.stamp != *stamp { return None; }
        let idx = self.row_lower_bound(start);
        let row = self.rows.get(idx)?;
        (self.row_start_at(idx) == Some(start) && row.byte_len() == byte_len && row.hits(mw))
            .then_some(([row.width, row.full_width], row.lines()))
    }

    /// Looks up a cached `pre_lines_hash` digest for a span-free run `start..end`.
    pub(super) fn lookup_run_digest(&self, stamp: &WrapCacheStamp, start: usize, end: usize) -> Option<u64> {
        if self.stamp != *stamp { return None; }
        let idx = self.run_lower_bound(start);
        (idx < self.runs.len() && self.run_range_at(idx) == Some((start, end)))
            .then(|| self.runs[idx].pre_lines_hash)
    }

    /// Populates `(start, end, widths, vlines, wrapped, vis_start)` for every row of a packed
    /// `fixed_wrap` run `r_start..r_end` when every row is present and hits `mw` with no gaps.
    pub(super) fn collect_run_rows(
        &self,
        r_start: usize,
        r_end: usize,
        mw: f32,
        group_plan: Option<groups::BreakGroupPlan>,
        out: &mut Vec<(usize, usize, [f32; 2], u32, bool, usize)>,
    ) -> bool {
        if r_start >= r_end { return false; }
        let mut cursor = WrapCacheCursor::default();
        let mut mono_sums = groups::MonoCellSums::default();
        cursor.seek_row(self, r_start);
        let (mut expect, mut vis) = (r_start, 0usize);
        while expect < r_end {
            let Some((s, row)) = cursor.current_row(self) else { return false };
            if s != expect { return false; }
            let Some(e) = s.checked_add(row.byte_len()) else { return false };
            if e > r_end { return false; }
            let (vlines, width, full_width) = if row.hits(mw) {
                (row.lines(), row.width, row.full_width)
            } else if !row.has_tab()
                && let Some(plan) = group_plan
                && let Some(m) = groups::measure_break_groups(plan, self.rows.row_groups(cursor.row_idx), mw, 0.0, &mut mono_sums)
            {
                (m.lines, m.widths[0], m.widths[1])
            } else {
                return false;
            };
            let (widths, wrapped) = if vlines == 1 && !row.has_tab() && AsciiLine::fits_one_line(full_width, Some(mw)) {
                ([full_width, full_width], false)
            } else {
                ([width, full_width], true)
            };
            out.push((s, e, widths, vlines, wrapped, vis));
            vis += vlines as usize;
            cursor.row_idx += 1;
            if e == r_end { return true; }
            expect = e + row.sep_len();
        }
        false
    }

    #[cfg(test)]
    pub(super) fn gauge_bytes(&self) -> usize { self.lease.bytes().saturating_add(self.rows.gauge_bytes()) }
    #[cfg(test)]
    pub(super) fn dedup_gauge_bytes(caches: &[&Rc<RefCell<Self>>]) -> usize {
        let (mut seen_wc, mut seen_lineage) = (rune_core::fx::FxHashSet::default(), rune_core::fx::FxHashSet::default());
        let (mut seen_chunks, mut seen_groups) = (rune_core::fx::FxHashSet::default(), rune_core::fx::FxHashSet::default());
        let mut total = 0usize;
        for wc in caches {
            if seen_wc.insert(Rc::as_ptr(wc).addr()) {
                let c = wc.borrow();
                total = total.saturating_add(c.lease.bytes());
                c.rows.collect_gauge_bytes(&mut seen_lineage, &mut seen_chunks, &mut seen_groups, &mut total);
            }
        }
        total
    }
    #[cfg(test)]
    pub(super) fn shared_chunk_count(&self, other: &Self) -> usize { self.rows.shared_chunk_count(&other.rows) }
    #[cfg(test)]
    pub(super) fn group_block_count(&self) -> usize { self.rows.group_block_count() }
    #[cfg(test)]
    pub(super) fn shared_group_block_count(&self, other: &Self) -> usize { self.rows.shared_group_block_count(&other.rows) }
    #[cfg(test)]
    pub(super) fn row_has_groups_at(&self, idx: usize) -> bool { !self.rows.row_groups(idx).is_empty() }
    #[cfg(test)] pub(super) fn is_chunked(&self) -> bool { self.rows.is_chunked() }
    #[cfg(test)] pub(super) fn lineage_live_bytes(&self) -> Option<usize> { self.rows.lineage_live_bytes() }
    #[cfg(test)] pub(super) fn lineage_weak(&self) -> Option<std::rc::Weak<dyn std::any::Any>> { self.rows.lineage_weak() }
    #[cfg(test)] pub(super) fn row_count(&self) -> usize { self.rows.len() }
    #[cfg(test)] pub(super) fn run_count(&self) -> usize { self.runs.len() }
    #[cfg(test)] pub(super) fn shift_count(&self) -> usize { self.shifts.len() }
    #[cfg(test)]
    pub(super) fn row_snapshot(&self) -> Vec<(usize, usize, u32)> {
        (0..self.rows.len())
            .filter_map(|i| {
                let r = self.rows.get(i)?;
                self.row_start_at(i).map(|s| (s, r.byte_len(), r.lines()))
            })
            .collect()
    }
    #[cfg(test)]
    pub(super) fn full_row_snapshot(&self) -> Vec<(usize, u32, u32, u32, u32, u32)> {
        (0..self.rows.len())
            .map(|i| {
                let r = self.rows.get(i).expect("row index in bounds");
                let s = self.row_start_at(i).expect("valid shifted row start");
                (s, r.packed, r.w_lo.to_bits(), r.w_hi.to_bits(), r.width.to_bits(), r.full_width.to_bits())
            })
            .collect()
    }
    #[cfg(test)] pub(super) fn reserve_slack_for_test(&mut self, extra_rows: usize) {
        self.rows.reserve(extra_rows);
        self.sync_gauge();
    }
    #[cfg(test)] pub(super) fn enforce_cap_for_test(&mut self, max_bytes: usize) {
        self.enforce_cap(max_bytes);
        self.sync_gauge();
    }
    #[cfg(test)] pub(super) fn clear_for_test(&mut self) { self.clear_all(); }
}

impl ParagraphLayout {
    #[inline]
    pub(crate) fn has_wrap_cache(&self) -> bool {
        self.lazy.as_deref().is_some_and(|lz| lz.wrap_cache.is_some())
    }

    /// Visits `(alloc_addr, heap_bytes)` for every allocation reachable from this layout's
    /// `FixedWrapCache` (`Rc<RefCell<FixedWrapCache>>` own bytes plus shared chunk/lineage boxes).
    #[inline]
    pub(crate) fn visit_wrap_cache_allocs(&self, mut f: impl FnMut(usize, usize)) {
        let Some(wc) = self.lazy.as_deref().and_then(|lz| lz.wrap_cache.as_ref()) else { return };
        let Ok(c) = wc.try_borrow() else { return };
        f(Rc::as_ptr(wc).addr(), c.own_heap_bytes());
        c.rows.visit_allocs(f);
    }

    /// Returns `(lazy_addr, lazy_strong, lazy_weak, wc_addr, wc_strong, wc_weak)` for
    /// cache-only shared-owner aggregation during idle trimming.
    #[inline]
    pub(crate) fn wrap_cache_ref_info(&self) -> Option<(usize, usize, usize, usize, usize, usize)> {
        let lz = self.lazy.as_ref()?;
        let wc = lz.wrap_cache.as_ref()?;
        Some((
            Rc::as_ptr(lz).addr(),
            Rc::strong_count(lz),
            Rc::weak_count(lz),
            Rc::as_ptr(wc).addr(),
            Rc::strong_count(wc),
            Rc::weak_count(wc),
        ))
    }

    #[inline]
    pub(crate) fn wrap_cache_is_empty(&self) -> bool {
        self.lazy.as_deref().and_then(|lz| lz.wrap_cache.as_ref())
            .is_some_and(|wc| wc.try_borrow().is_ok_and(|c| c.is_empty()))
    }

    #[inline]
    pub(crate) fn trim_idle_wrap_cache_unique(&self, unpinned: bool) -> bool {
        Lazy::trim_idle_wrap_cache(&self.lazy, unpinned)
    }

    /// Trims `wrap_cache` in place via `try_borrow_mut`, skipping entries with an active borrow.
    #[inline]
    pub(crate) fn trim_idle_wrap_cache_unchecked(&self, clear: bool) -> bool {
        self.lazy.as_deref().and_then(|lz| lz.wrap_cache.as_ref())
            .is_some_and(|wc| wc.try_borrow_mut().is_ok_and(|mut c| c.trim_idle(clear)))
    }

    /// Releases `Lazy::wrap_cache` to `None` when empty and this layout exclusively owns `Lazy`.
    #[inline]
    pub(crate) fn drop_empty_wrap_cache(&mut self) -> bool {
        let Some(lz) = self.lazy.as_mut() else { return false };
        let Some(m) = Rc::get_mut(lz) else { return false };
        if m.wrap_cache.as_ref().is_some_and(|wc| wc.try_borrow().is_ok_and(|c| c.is_empty())) {
            m.wrap_cache = None;
            return true;
        }
        false
    }
    #[cfg(test)] pub(crate) fn wrap_cache_metrics(&self) -> Option<[usize; 5]> { self.lazy.as_deref()?.wrap_cache.as_ref()?.try_borrow().ok().map(|c| [rc_box_bytes(), c.heap_bytes(), c.gauge_bytes(), c.row_capacity() + c.run_capacity() + c.shift_capacity(), c.row_count() + c.run_count() + c.shift_count()]) }
}
