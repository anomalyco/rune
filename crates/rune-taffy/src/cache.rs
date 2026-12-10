//! Compact layout cache (64 bytes inline vs 408 bytes in `taffy::Cache`) with the exact 9-slot
//! second-chance clock semantics of `taffy::Cache`.
//!
//! Stores the final-layout entry and the first `ComputeSize` entry inline, and lazily allocates
//! overflow slots `1..9` or cold final-layout fields (`oof_candidates`, non-zero top/left
//! overflow, `baselines.last`, collapsible margins) in a shared [`CacheOverflowPool`] slab
//! indexed by a `u32` handle (`NO_OVERFLOW` when absent).

#![forbid(unsafe_code)]

use taffy::geometry::{Point, Rect, Size};
use taffy::style::AvailableSpace;
use taffy::tree::{
    Baselines, ClearState, CollapsibleMarginSet, LayoutInput, LayoutOutput, NodeId, OofCandidates, RequestedAxis,
    RunMode, SizingMode,
};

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
// bits 28..30 spare
const FINAL_DEF_SHIFT: u32 = 30; // bits 30..32

const INFINITY_BITS: u32 = f32::INFINITY.to_bits();
const NEG_INFINITY_BITS: u32 = f32::NEG_INFINITY.to_bits();

const SIGN_BIT_1: u64 = 1u64 << 63;
const SIGN_BIT_2: u64 = 1u64 << 31;
const BOTH_SIGN_BITS_MASK: u64 = SIGN_BIT_1 | SIGN_BIT_2;
const NON_SIGN_BITS_MASK: u64 = !BOTH_SIGN_BITS_MASK;
const X_AXIS_VALUE_MASK: u64 = (u32::MAX as u64) << 32;

#[inline(always)]
fn option_cache_key(input: Option<f32>) -> u32 {
    match input {
        Some(value) => value.to_bits(),
        None => INFINITY_BITS,
    }
}

#[inline(always)]
fn size_option_cache_key(input: Size<Option<f32>>) -> u64 {
    (option_cache_key(input.width) as u64) << 32 | option_cache_key(input.height) as u64
}

#[inline(always)]
fn available_space_cache_key(input: AvailableSpace) -> u32 {
    match input {
        AvailableSpace::Definite(value) => (-value).to_bits(),
        AvailableSpace::MinContent => NEG_INFINITY_BITS,
        AvailableSpace::MaxContent => INFINITY_BITS,
    }
}

#[inline(always)]
fn mixed_cache_key(kd: Option<f32>, avs: AvailableSpace) -> u32 {
    kd.map(f32::to_bits).unwrap_or_else(|| available_space_cache_key(avs))
}

#[inline(always)]
fn size_mixed_cache_key(kd: Size<Option<f32>>, avs: Size<AvailableSpace>) -> u64 {
    (mixed_cache_key(kd.width, avs.width) as u64) << 32 | mixed_cache_key(kd.height, avs.height) as u64
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CacheKey {
    kd_available_space: u64,
    parent_size: u64,
    kd_def: u8,
}

impl CacheKey {
    #[inline(always)]
    fn from_input(input: &LayoutInput) -> Self {
        let extra_bits = match input.axis {
            RequestedAxis::Horizontal => SIGN_BIT_1,
            RequestedAxis::Vertical => SIGN_BIT_2,
            RequestedAxis::Both => SIGN_BIT_1 | SIGN_BIT_2,
        };
        let def_w = input.known_dimensions_are_definite.width || input.known_dimensions.width.is_none();
        let def_h = input.known_dimensions_are_definite.height || input.known_dimensions.height.is_none();
        Self {
            kd_available_space: size_mixed_cache_key(input.known_dimensions, input.available_space),
            parent_size: (size_option_cache_key(input.parent_size) & NON_SIGN_BITS_MASK) | extra_bits,
            kd_def: (def_w as u8) | ((def_h as u8) << 1),
        }
    }

    #[inline(always)]
    fn x_axis_parent_size(parent_size: u64) -> u64 {
        parent_size & (X_AXIS_VALUE_MASK & NON_SIGN_BITS_MASK)
    }

    #[inline(always)]
    fn requested_axis_bits(parent_size: u64) -> u64 {
        parent_size & BOTH_SIGN_BITS_MASK
    }

    #[inline(always)]
    fn size_is_valid_for(entry_parent_size: u64, query_parent_size: u64) -> bool {
        let entry_axis = Self::requested_axis_bits(entry_parent_size);
        entry_axis == BOTH_SIGN_BITS_MASK || entry_axis == Self::requested_axis_bits(query_parent_size)
    }
}

#[inline(always)]
fn cache_mode(input: &LayoutInput) -> u8 {
    let inherent = matches!(input.sizing_mode, SizingMode::InherentSize) as u8;
    let c = input.vertical_margins_are_collapsible;
    inherent | ((c.start as u8) << 1) | ((c.end as u8) << 2)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct CompactMeasureEntry {
    kd_available_space: u64,
    parent_size: u64,
    size: Size<f32>,
}

impl CompactMeasureEntry {
    const ZERO: Self = Self {
        kd_available_space: 0,
        parent_size: 0,
        size: Size::ZERO,
    };
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct CompactFinalEntry {
    kd_available_space: u64,
    parent_size: u64,
    size: Size<f32>,
    overflow_br: Size<f32>,
    baseline_first: f32,
    meta: u32,
}

impl CompactFinalEntry {
    const ZERO: Self = Self {
        kd_available_space: 0,
        parent_size: 0,
        size: Size::ZERO,
        overflow_br: Size::ZERO,
        baseline_first: f32::NAN,
        meta: 0,
    };
}

#[derive(Debug, Clone, PartialEq)]
struct ColdFinalOutput {
    overflow_lt: Point<f32>,
    baseline_last: Option<f32>,
    top_margin: CollapsibleMarginSet,
    bottom_margin: CollapsibleMarginSet,
    margins_can_collapse_through: bool,
    oof_candidates: OofCandidates,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CacheOverflow {
    measures: [CompactMeasureEntry; OVERFLOW_MEASURES],
    /// 2-bit `kd_def` for overflow slots `1..9` (all 16 bits used).
    kd_defs: u16,
    cold_final: Option<ColdFinalOutput>,
}

impl Default for CacheOverflow {
    fn default() -> Self {
        Self {
            measures: [CompactMeasureEntry::ZERO; OVERFLOW_MEASURES],
            kd_defs: 0,
            cold_final: None,
        }
    }
}

/// Recycled slab of [`CacheOverflow`] entries shared across all slots in a [`crate::LayoutStore`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CacheOverflowPool {
    pub(crate) entries: Vec<CacheOverflow>,
    pub(crate) free: Vec<u32>,
}

impl CacheOverflowPool {
    /// Creates an empty pool with zero heap allocation.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
            free: Vec::new(),
        }
    }

    /// Number of currently allocated overflow entries in the slab.
    #[inline]
    pub fn live_count(&self) -> usize {
        self.entries.len().saturating_sub(self.free.len())
    }

    /// Backing `Vec` capacity in overflow entries.
    #[inline]
    pub fn capacity(&self) -> usize {
        self.entries.capacity()
    }

    #[inline]
    pub(crate) fn alloc(&mut self) -> u32 {
        if let Some(idx) = self.free.pop() {
            self.entries[idx as usize] = CacheOverflow::default();
            idx
        } else {
            let idx = self.entries.len() as u32;
            debug_assert!(idx != NO_OVERFLOW);
            self.entries.push(CacheOverflow::default());
            idx
        }
    }

    #[inline]
    pub(crate) fn release(&mut self, handle: &mut u32) {
        let idx = *handle;
        if idx != NO_OVERFLOW {
            *handle = NO_OVERFLOW;
            let ov = &mut self.entries[idx as usize];
            ov.kd_defs = 0;
            ov.cold_final = None;
            self.free.push(idx);
        }
    }

    #[inline]
    pub(crate) fn clear_and_release(&mut self) {
        self.entries = Vec::new();
        self.free = Vec::new();
    }

    /// Compacts overflow entries in place, updating each live slot's handle without altering any
    /// `SlotId` or discarding preserved cache entries. On `idle_rest`, shrinks to exact live
    /// occupancy; otherwise uses 2x hysteresis with 1.5x target capacity.
    pub(crate) fn compact_handles<'a>(&mut self, idle_rest: bool, handles: impl Iterator<Item = &'a mut u32>) {
        let live = self.live_count();
        if live == 0 {
            if self.entries.capacity() > 0 || self.free.capacity() > 0 {
                self.clear_and_release();
            }
            return;
        }
        if idle_rest {
            if self.free.is_empty() && self.entries.capacity() == live {
                if self.free.capacity() > 0 {
                    self.free = Vec::new();
                }
                return;
            }
            let mut next = Vec::with_capacity(live);
            for handle in handles {
                let old = *handle;
                if old != NO_OVERFLOW {
                    let new_idx = next.len() as u32;
                    next.push(core::mem::take(&mut self.entries[old as usize]));
                    *handle = new_idx;
                }
            }
            next.shrink_to_fit();
            self.entries = next;
            self.free = Vec::new();
            return;
        }
        let limit = live.saturating_mul(2).max(16);
        if self.entries.capacity() <= limit {
            let fcap = self.free.len().saturating_mul(2).max(16);
            if self.free.capacity() > fcap {
                self.free.shrink_to(fcap);
            }
            return;
        }
        let cap = live.saturating_add(live / 2).max(8);
        let mut next = Vec::with_capacity(cap);
        for handle in handles {
            let old = *handle;
            if old != NO_OVERFLOW {
                let new_idx = next.len() as u32;
                next.push(core::mem::take(&mut self.entries[old as usize]));
                *handle = new_idx;
            }
        }
        self.entries = next;
        self.free = Vec::new();
    }

    /// Total retained heap bytes for the slab, its free list, and any `OofCandidates` buffers.
    pub fn heap_bytes(&self) -> usize {
        let entries_bytes = self.entries.capacity() * core::mem::size_of::<CacheOverflow>();
        let free_bytes = self.free.capacity() * core::mem::size_of::<u32>();
        let oof_bytes: usize = self
            .entries
            .iter()
            .filter_map(|ov| ov.cold_final.as_ref())
            .map(|c| {
                let slice = c.oof_candidates.as_slice();
                if slice.is_empty() {
                    0
                } else {
                    core::mem::size_of::<Vec<taffy::tree::OofCandidate>>()
                        + core::mem::size_of_val(slice)
                }
            })
            .sum();
        entries_bytes + free_bytes + oof_bytes
    }
}

/// Compact per-node layout cache (64 bytes inline: `final_entry` + `m0`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompactCache {
    final_entry: CompactFinalEntry,
    m0: CompactMeasureEntry,
}

const _: () = assert!(core::mem::size_of::<CompactCache>() <= 64);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<CompactCache>() == 64);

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
        let meta = self.final_entry.meta;
        if (meta & VALID_BITS_MASK) == 0 || self.mode() != cache_mode(input) {
            return None;
        }
        let key = CacheKey::from_input(input);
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
                let (lt, baseline_last) = match cold {
                    Some(c) => (c.overflow_lt, c.baseline_last),
                    None => (Point::ZERO, None),
                };
                let baselines = Baselines {
                    first: (!by0.is_nan()).then_some(by0),
                    last: baseline_last,
                };
                let rect = Rect {
                    left: lt.x,
                    top: lt.y,
                    right: self.final_entry.overflow_br.width,
                    bottom: self.final_entry.overflow_br.height,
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
                        && CacheKey::x_axis_parent_size(entry.parent_size)
                            == CacheKey::x_axis_parent_size(key.parent_size)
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
                        && CacheKey::x_axis_parent_size(entry.parent_size)
                            == CacheKey::x_axis_parent_size(key.parent_size)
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

    pub fn store(
        &mut self,
        overflow: &mut u32,
        pool: &mut CacheOverflowPool,
        input: &LayoutInput,
        layout_output: LayoutOutput,
    ) {
        if input.run_mode == RunMode::PerformHiddenLayout {
            return;
        }
        let mode = cache_mode(input);
        if self.mode() != mode {
            self.clear(overflow, pool);
            self.set_mode(mode);
        }
        let key = CacheKey::from_input(input);
        match input.run_mode {
            RunMode::PerformLayout => {
                self.final_entry.meta |= FINAL_VALID_BIT;
                self.set_final_kd_def(key.kd_def);
                let meta = self.final_entry.meta;
                let r = layout_output.scrollable_overflow_rect;
                self.final_entry = CompactFinalEntry {
                    kd_available_space: key.kd_available_space,
                    parent_size: key.parent_size,
                    size: layout_output.size,
                    overflow_br: Size {
                        width: r.right,
                        height: r.bottom,
                    },
                    baseline_first: layout_output.baselines.first.unwrap_or(f32::NAN),
                    meta,
                };
                let needs_cold = r.left != 0.0
                    || r.top != 0.0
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
}
