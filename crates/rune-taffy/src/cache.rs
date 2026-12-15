//! Compact layout cache (56 bytes inline vs 408 bytes in `taffy::Cache`) with the exact 9-slot
//! second-chance clock semantics of `taffy::Cache`.
//!
//! Stores the final-layout entry and the first `ComputeSize` entry inline, and lazily allocates
//! overflow slots `1..9` or cold final-layout fields (`oof_candidates`, non-zero top/left
//! overflow, `overflow_br != size`, `baselines.last`, collapsible margins) in a shared
//! [`CacheOverflowPool`] slab indexed by a `u32` handle (`NO_OVERFLOW` when absent).

#![forbid(unsafe_code)]

mod key;
mod pool;

use taffy::geometry::{Point, Rect, Size};
use taffy::tree::{
    Baselines, ClearState, CollapsibleMarginSet, LayoutInput, LayoutOutput, NodeId, RunMode,
};

use key::{CacheKey, cache_mode};
pub use pool::CacheOverflowPool;
pub(crate) use pool::ParkedColdFinal;
use pool::{ColdFinalOutput, CompactMeasureEntry};

const CACHE_SIZE: usize = 9;
const INLINE_MEASURES: usize = 1;
const OVERFLOW_MEASURES: usize = CACHE_SIZE - INLINE_MEASURES;

/// Sentinel slab index indicating a [`CompactCache`] has no overflow entry in a [`CacheOverflowPool`].
pub const NO_OVERFLOW: u32 = u32::MAX;

const MEASURE_MASK_BITS: u32 = (1 << CACHE_SIZE) - 1; // bits 0..9
const INLINE_MEASURE_MASK: u32 = (1 << INLINE_MEASURES) - 1; // bit 0
const OVERFLOW_MEASURE_MASK: u32 = MEASURE_MASK_BITS & !INLINE_MEASURE_MASK; // bits 1..9
const FINAL_VALID_BIT: u32 = 1 << 9; // bit 9
const VALID_BITS_MASK: u32 = MEASURE_MASK_BITS | FINAL_VALID_BIT; // bits 0..10
const RECENT_SHIFT: u32 = 10; // bits 10..19
const NEXT_SHIFT: u32 = 19; // bits 19..23 (0..9)
const MODE_SHIFT: u32 = 23; // bits 23..26 (0..8)
const M0_DEF_SHIFT: u32 = 26; // bits 26..28
const FINAL_OVERFLOW_BR_EQ_SIZE_BIT: u32 = 1 << 28; // bit 28
// bit 29 spare
const FINAL_DEF_SHIFT: u32 = 30; // bits 30..32

#[derive(Debug, Clone, Copy, PartialEq)]
struct CompactFinalEntry {
    kd_available_space: u64,
    parent_size: u64,
    size: Size<f32>,
    baseline_first: f32,
    meta: u32,
}

impl CompactFinalEntry {
    const ZERO: Self = Self {
        kd_available_space: 0,
        parent_size: 0,
        size: Size::ZERO,
        baseline_first: f32::NAN,
        meta: 0,
    };
}

/// Compact per-node layout cache (56 bytes inline: `final_entry` + `m0`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompactCache {
    final_entry: CompactFinalEntry,
    m0: CompactMeasureEntry,
}

const _: () = assert!(core::mem::size_of::<CompactCache>() <= 56);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<CompactCache>() == 56);

impl Default for CompactCache {
    fn default() -> Self {
        Self::new()
    }
}

impl CompactCache {
    pub const fn new() -> Self {
        Self {
            final_entry: CompactFinalEntry::ZERO,
            m0: CompactMeasureEntry::ZERO,
        }
    }

    #[inline(always)]
    fn m0_kd_def(&self) -> u8 {
        ((self.final_entry.meta >> M0_DEF_SHIFT) & 0b11) as u8
    }

    #[inline(always)]
    fn set_m0_kd_def(&mut self, kd_def: u8) {
        let bits = (kd_def & 0b11) as u32;
        self.final_entry.meta = (self.final_entry.meta & !(0b11 << M0_DEF_SHIFT)) | (bits << M0_DEF_SHIFT);
    }

    #[inline(always)]
    fn final_kd_def(&self) -> u8 {
        ((self.final_entry.meta >> FINAL_DEF_SHIFT) & 0b11) as u8
    }

    #[inline(always)]
    fn set_final_kd_def(&mut self, kd_def: u8) {
        let bits = (kd_def & 0b11) as u32;
        self.final_entry.meta = (self.final_entry.meta & !(0b11 << FINAL_DEF_SHIFT)) | (bits << FINAL_DEF_SHIFT);
    }

    #[inline(always)]
    fn next_measure_entry(&self) -> u8 {
        ((self.final_entry.meta >> NEXT_SHIFT) & 0xF) as u8
    }

    #[inline(always)]
    fn set_next_measure_entry(&mut self, next: u8) {
        self.final_entry.meta =
            (self.final_entry.meta & !(0xF << NEXT_SHIFT)) | (((next & 0xF) as u32) << NEXT_SHIFT);
    }

    #[inline(always)]
    fn mode(&self) -> u8 {
        ((self.final_entry.meta >> MODE_SHIFT) & 0x7) as u8
    }

    #[inline(always)]
    fn set_mode(&mut self, mode: u8) {
        self.final_entry.meta =
            (self.final_entry.meta & !(0x7 << MODE_SHIFT)) | (((mode & 0x7) as u32) << MODE_SHIFT);
    }

    #[inline]
    pub fn get(&mut self, overflow: u32, pool: &CacheOverflowPool, input: &LayoutInput) -> Option<LayoutOutput> {
        self.get_masked(overflow, pool, input, false, false)
    }

    #[inline]
    pub(crate) fn get_masked(
        &mut self,
        overflow: u32,
        pool: &CacheOverflowPool,
        input: &LayoutInput,
        ignore_parent_w: bool,
        ignore_parent_h: bool,
    ) -> Option<LayoutOutput> {
        let meta = self.final_entry.meta;
        if (meta & VALID_BITS_MASK) == 0 || self.mode() != cache_mode(input) {
            return None;
        }
        let key = CacheKey::from_input_masked(input, ignore_parent_w, ignore_parent_h);
        match input.run_mode {
            RunMode::PerformLayout => {
                if (meta & FINAL_VALID_BIT) == 0 {
                    return None;
                }
                if self.final_entry.kd_available_space != key.kd_available_space
                    || self.final_entry.parent_size != key.parent_size
                    || self.final_kd_def() != key.kd_def
                {
                    return None;
                }
                let by0 = self.final_entry.baseline_first;
                let cold = (overflow != NO_OVERFLOW)
                    .then(|| pool.entries[overflow as usize].cold_final.as_ref())
                    .flatten();
                let (lt, br, baseline_last) = match cold {
                    Some(c) => (c.overflow_lt, c.overflow_br, c.baseline_last),
                    None => (
                        Point::ZERO,
                        if (meta & FINAL_OVERFLOW_BR_EQ_SIZE_BIT) != 0 {
                            self.final_entry.size
                        } else {
                            Size::ZERO
                        },
                        None,
                    ),
                };
                let baselines = Baselines {
                    first: (!by0.is_nan()).then_some(by0),
                    last: baseline_last,
                };
                let rect = Rect {
                    left: lt.x,
                    top: lt.y,
                    right: br.width,
                    bottom: br.height,
                };
                let mut out = LayoutOutput::from_sizes_and_baselines(self.final_entry.size, rect, baselines);
                if let Some(c) = cold {
                    out.top_margin = c.top_margin;
                    out.bottom_margin = c.bottom_margin;
                    out.margins_can_collapse_through = c.margins_can_collapse_through;
                    out.oof_candidates = c.oof_candidates.clone();
                }
                Some(out)
            }
            RunMode::ComputeSize => {
                let measure_mask = meta & MEASURE_MASK_BITS;
                if measure_mask == 0 {
                    return None;
                }
                if (measure_mask & 1) != 0 {
                    let entry = &self.m0;
                    if entry.kd_available_space == key.kd_available_space
                        && self.m0_kd_def() == key.kd_def
                        && CacheKey::parent_size_values(entry.parent_size)
                            == CacheKey::parent_size_values(key.parent_size)
                        && CacheKey::size_is_valid_for(entry.parent_size, key.parent_size)
                    {
                        self.final_entry.meta |= 1 << RECENT_SHIFT;
                        return Some(LayoutOutput::from_outer_size(entry.size));
                    }
                }
                if overflow == NO_OVERFLOW {
                    return None;
                }
                let ov = &pool.entries[overflow as usize];
                for index in INLINE_MEASURES..CACHE_SIZE {
                    if (measure_mask & (1 << index)) == 0 {
                        continue;
                    }
                    let ov_idx = index - INLINE_MEASURES;
                    let entry = &ov.measures[ov_idx];
                    let kd_def = ((ov.kd_defs >> (ov_idx * 2)) & 0b11) as u8;
                    if entry.kd_available_space == key.kd_available_space
                        && kd_def == key.kd_def
                        && CacheKey::parent_size_values(entry.parent_size)
                            == CacheKey::parent_size_values(key.parent_size)
                        && CacheKey::size_is_valid_for(entry.parent_size, key.parent_size)
                    {
                        let size = entry.size;
                        self.final_entry.meta |= 1 << (RECENT_SHIFT + index as u32);
                        return Some(LayoutOutput::from_outer_size(size));
                    }
                }
                None
            }
            RunMode::PerformHiddenLayout => None,
        }
    }

    #[inline]
    pub fn store(
        &mut self,
        overflow: &mut u32,
        pool: &mut CacheOverflowPool,
        input: &LayoutInput,
        layout_output: LayoutOutput,
    ) {
        self.store_masked(overflow, pool, input, layout_output, false, false);
    }

    pub(crate) fn store_masked(
        &mut self,
        overflow: &mut u32,
        pool: &mut CacheOverflowPool,
        input: &LayoutInput,
        layout_output: LayoutOutput,
        ignore_parent_w: bool,
        ignore_parent_h: bool,
    ) {
        if input.run_mode == RunMode::PerformHiddenLayout {
            return;
        }
        let mode = cache_mode(input);
        if self.mode() != mode {
            self.clear(overflow, pool);
            self.set_mode(mode);
        }
        let key = CacheKey::from_input_masked(input, ignore_parent_w, ignore_parent_h);
        match input.run_mode {
            RunMode::PerformLayout => {
                self.final_entry.meta |= FINAL_VALID_BIT;
                self.set_final_kd_def(key.kd_def);
                let r = layout_output.scrollable_overflow_rect;
                let br_is_zero = r.right.to_bits() == 0 && r.bottom.to_bits() == 0;
                let br_eq_size = r.right.to_bits() == layout_output.size.width.to_bits()
                    && r.bottom.to_bits() == layout_output.size.height.to_bits();
                let meta = if br_eq_size {
                    self.final_entry.meta | FINAL_OVERFLOW_BR_EQ_SIZE_BIT
                } else {
                    self.final_entry.meta & !FINAL_OVERFLOW_BR_EQ_SIZE_BIT
                };
                self.final_entry = CompactFinalEntry {
                    kd_available_space: key.kd_available_space,
                    parent_size: key.parent_size,
                    size: layout_output.size,
                    baseline_first: layout_output.baselines.first.unwrap_or(f32::NAN),
                    meta,
                };
                let needs_cold = r.left.to_bits() != 0
                    || r.top.to_bits() != 0
                    || (!br_is_zero && !br_eq_size)
                    || layout_output.baselines.last.is_some()
                    || layout_output.margins_can_collapse_through
                    || layout_output.top_margin != CollapsibleMarginSet::ZERO
                    || layout_output.bottom_margin != CollapsibleMarginSet::ZERO
                    || !layout_output.oof_candidates.is_empty();
                if needs_cold {
                    if *overflow == NO_OVERFLOW {
                        *overflow = pool.alloc();
                    }
                    pool.entries[*overflow as usize].cold_final = Some(ColdFinalOutput {
                        overflow_lt: Point { x: r.left, y: r.top },
                        overflow_br: Size {
                            width: r.right,
                            height: r.bottom,
                        },
                        baseline_last: layout_output.baselines.last,
                        top_margin: layout_output.top_margin,
                        bottom_margin: layout_output.bottom_margin,
                        margins_can_collapse_through: layout_output.margins_can_collapse_through,
                        oof_candidates: layout_output.oof_candidates,
                    });
                } else if *overflow != NO_OVERFLOW {
                    pool.entries[*overflow as usize].cold_final = None;
                    if (self.final_entry.meta & OVERFLOW_MEASURE_MASK) == 0 {
                        pool.release(overflow);
                    }
                }
            }
            RunMode::ComputeSize => {
                if layout_output.margins_can_collapse_through
                    || layout_output.top_margin != CollapsibleMarginSet::ZERO
                    || layout_output.bottom_margin != CollapsibleMarginSet::ZERO
                {
                    return;
                }
                let measure_mask = self.final_entry.meta & MEASURE_MASK_BITS;
                if measure_mask != 0 {
                    if (measure_mask & 1) != 0
                        && self.m0.kd_available_space == key.kd_available_space
                        && self.m0.parent_size == key.parent_size
                        && self.m0_kd_def() == key.kd_def
                    {
                        self.m0.size = layout_output.size;
                        self.final_entry.meta |= 1 << RECENT_SHIFT;
                        return;
                    }
                    if *overflow != NO_OVERFLOW {
                        let ov = &mut pool.entries[*overflow as usize];
                        for index in INLINE_MEASURES..CACHE_SIZE {
                            if (measure_mask & (1 << index)) == 0 {
                                continue;
                            }
                            let ov_idx = index - INLINE_MEASURES;
                            let entry = &mut ov.measures[ov_idx];
                            let kd_def = ((ov.kd_defs >> (ov_idx * 2)) & 0b11) as u8;
                            if entry.kd_available_space == key.kd_available_space
                                && entry.parent_size == key.parent_size
                                && kd_def == key.kd_def
                            {
                                entry.size = layout_output.size;
                                self.final_entry.meta |= 1 << (RECENT_SHIFT + index as u32);
                                return;
                            }
                        }
                    }
                }
                let mut next = self.next_measure_entry();
                while (self.final_entry.meta & (1 << (RECENT_SHIFT + next as u32))) != 0 {
                    self.final_entry.meta &= !(1 << (RECENT_SHIFT + next as u32));
                    next += 1;
                    if next == CACHE_SIZE as u8 {
                        next = 0;
                    }
                }
                let entry_index = next as usize;
                self.final_entry.meta |= (1 << entry_index) | (1 << (RECENT_SHIFT + entry_index as u32));
                let new_entry = CompactMeasureEntry {
                    kd_available_space: key.kd_available_space,
                    parent_size: key.parent_size,
                    size: layout_output.size,
                };
                if entry_index == 0 {
                    self.set_m0_kd_def(key.kd_def);
                    self.m0 = new_entry;
                } else {
                    if *overflow == NO_OVERFLOW {
                        *overflow = pool.alloc();
                    }
                    let ov = &mut pool.entries[*overflow as usize];
                    let ov_idx = entry_index - INLINE_MEASURES;
                    let shift = ov_idx * 2;
                    ov.kd_defs = (ov.kd_defs & !(0b11u16 << shift)) | (((key.kd_def & 0b11) as u16) << shift);
                    ov.measures[ov_idx] = new_entry;
                }
                next += 1;
                if next == CACHE_SIZE as u8 {
                    next = 0;
                }
                self.set_next_measure_entry(next);
            }
            RunMode::PerformHiddenLayout => {}
        }
    }

    #[inline]
    pub fn clear(&mut self, overflow: &mut u32, pool: &mut CacheOverflowPool) -> ClearState {
        if *overflow != NO_OVERFLOW {
            pool.release(overflow);
        }
        if (self.final_entry.meta & VALID_BITS_MASK) == 0 {
            return ClearState::AlreadyEmpty;
        }
        // Keep `mode` bits intact (same as upstream `taffy::Cache::clear`), clear valid + recent + next + kd_def.
        self.final_entry.meta &= 0x7 << MODE_SHIFT;
        ClearState::Cleared
    }

    /// Invalidates all `ComputeSize` entries and poisons the `PerformLayout` cache key so no
    /// subsequent layout pass can falsely hit after a temporarily pinned subtree style is
    /// restored, while keeping `FINAL_VALID_BIT` and `baseline_first` so `first_baseline()`
    /// stays exact and `mark_dirty_and_ancestors` cannot early-stop beneath warm ancestors.
    #[inline]
    pub(crate) fn invalidate_for_style_restore(
        &mut self,
        overflow: &mut u32,
        pool: &mut CacheOverflowPool,
    ) {
        self.strip_overflow_measures(overflow, pool);
        self.final_entry.meta &= !(INLINE_MEASURE_MASK | (INLINE_MEASURE_MASK << RECENT_SHIFT));
        self.set_next_measure_entry(0);
        // Every valid `CacheKey::from_input_masked` sets at least one axis sign bit in `parent_size`,
        // so `0` can never match any future `LayoutInput`.
        self.final_entry.parent_size = 0;
    }

    /// Drops overflow `ComputeSize` entries (`1..9`) during idle rest while preserving inline
    /// `m0` and `final_entry` (including any `cold_final` payload) so no warm ancestor ever sits
    /// above an emptied intermediate node and breaks `mark_dirty_and_ancestors` early-stop.
    /// Releases the slab entry when no `cold_final` payload remains.
    #[inline]
    pub(crate) fn strip_overflow_measures(&mut self, overflow: &mut u32, pool: &mut CacheOverflowPool) {
        let idx = *overflow;
        if idx == NO_OVERFLOW {
            return;
        }
        self.final_entry.meta &= !(OVERFLOW_MEASURE_MASK | (OVERFLOW_MEASURE_MASK << RECENT_SHIFT));
        let next = if (self.final_entry.meta & INLINE_MEASURE_MASK) != 0 { 1 } else { 0 };
        self.set_next_measure_entry(next);
        let ov = &mut pool.entries[idx as usize];
        ov.kd_defs = 0;
        if ov.cold_final.is_none() {
            pool.release(overflow);
        }
    }

    /// Remaps `NodeId`s held in cached `OofCandidates` after slot compaction, invalidating
    /// `FINAL_VALID_BIT` (and releasing the slab entry when no overflow measures remain) if any
    /// referenced candidate slot is no longer mounted.
    pub(crate) fn remap_oof_candidates(
        &mut self,
        overflow: &mut u32,
        pool: &mut CacheOverflowPool,
        remap_table: &[u32],
        unmounted: u32,
    ) {
        let idx = *overflow;
        if idx == NO_OVERFLOW {
            return;
        }
        let Some(cold) = pool.entries[idx as usize].cold_final.as_mut() else {
            return;
        };
        let mut all_valid = true;
        for cand in cold.oof_candidates.as_mut_slice() {
            let old_s = u64::from(cand.node) as usize;
            if let Some(&new_s) = remap_table.get(old_s)
                && new_s != unmounted
            {
                cand.node = NodeId::new(new_s as u64);
            } else {
                all_valid = false;
                break;
            }
        }
        if !all_valid {
            self.final_entry.meta &= !FINAL_VALID_BIT;
            pool.entries[idx as usize].cold_final = None;
            if (self.final_entry.meta & OVERFLOW_MEASURE_MASK) == 0 {
                pool.release(overflow);
            }
        }
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        (self.final_entry.meta & VALID_BITS_MASK) == 0
    }

    /// First baseline offset (from the node's top border edge) recorded by the latest valid
    /// `PerformLayout` cache entry, if any.
    #[inline(always)]
    pub fn final_first_baseline(&self) -> Option<f32> {
        if (self.final_entry.meta & FINAL_VALID_BIT) == 0 {
            return None;
        }
        let b = self.final_entry.baseline_first;
        (!b.is_nan()).then_some(b)
    }

    /// Updates `baseline_first` in place on a warm `PerformLayout` cache entry without changing
    /// its cached size or key, used after a bounded subtree solve when a first-in-flow child's
    /// baseline propagates up a baseline-inactive flex spine.
    #[inline(always)]
    pub(crate) fn set_final_first_baseline(&mut self, baseline: Option<f32>) {
        if (self.final_entry.meta & FINAL_VALID_BIT) != 0 {
            self.final_entry.baseline_first = baseline.unwrap_or(f32::NAN);
        }
    }
}

#[cfg(test)]
mod invariance_tests;
