//! Compact 56-byte inline layout cache with 16-bucket direct-mapped placement (dynamic inline `m0`
//! plus 15-slot overflow) and parent-size axis masking.

mod key;
mod pool;

use crate::geom::{Point, Rect, Size};
use crate::types::{
    Baselines, ClearState, CollapsibleMarginSet, LayoutInput, LayoutOutput, NodeId, RunMode,
};

use key::{CacheKey, cache_mode, compute_cache_slot};
pub use pool::CacheOverflowPool;
pub(crate) use pool::ParkedColdFinal;
use pool::{ColdFinalOutput, CompactMeasureEntry};

pub(super) const CACHE_SIZE: usize = 16;
const INLINE_MEASURES: usize = 1;
const OVERFLOW_MEASURES: usize = CACHE_SIZE - INLINE_MEASURES;

/// Sentinel slab index indicating no overflow entry in a [`CacheOverflowPool`].
pub const NO_OVERFLOW: u32 = u32::MAX;

const MEASURE_MASK_BITS: u32 = (1 << CACHE_SIZE) - 1;
const FINAL_VALID_BIT: u32 = 1 << CACHE_SIZE;
const VALID_BITS_MASK: u32 = MEASURE_MASK_BITS | FINAL_VALID_BIT;
const M0_BUCKET_SHIFT: u32 = CACHE_SIZE as u32 + 1;
const M0_BUCKET_MASK: u32 = 0xF << M0_BUCKET_SHIFT;
const FINAL_KD_SOME_SHIFT: u32 = M0_BUCKET_SHIFT + 4;
const MODE_SHIFT: u32 = 23;
const M0_DEF_SHIFT: u32 = 26;
const FINAL_OVERFLOW_BR_EQ_SIZE_BIT: u32 = 1 << 28;
const FINAL_DEF_SHIFT: u32 = 30;

const _: () = assert!(CACHE_SIZE <= 16);
const _: () = assert!(FINAL_KD_SOME_SHIFT + 2 <= MODE_SHIFT);
const _: () = assert!(OVERFLOW_MEASURES * 2 <= u32::BITS as usize);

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

/// Compact per-node layout cache (`56 B` inline: `final_entry` + `m0`).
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
        Self { final_entry: CompactFinalEntry::ZERO, m0: CompactMeasureEntry::ZERO }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn m0_kd_def(&self) -> u8 { ((self.final_entry.meta >> M0_DEF_SHIFT) & 0b11) as u8 }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn set_m0_kd_def(&mut self, kd_def: u8) {
        self.final_entry.meta =
            (self.final_entry.meta & !(0b11 << M0_DEF_SHIFT)) | (((kd_def & 0b11) as u32) << M0_DEF_SHIFT);
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn final_kd_def(&self) -> u8 { ((self.final_entry.meta >> FINAL_DEF_SHIFT) & 0b11) as u8 }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn set_final_kd_def(&mut self, kd_def: u8) {
        self.final_entry.meta = (self.final_entry.meta & !(0b11 << FINAL_DEF_SHIFT))
            | (((kd_def & 0b11) as u32) << FINAL_DEF_SHIFT);
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn final_kd_some(&self) -> u8 { ((self.final_entry.meta >> FINAL_KD_SOME_SHIFT) & 0b11) as u8 }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn set_final_kd_some(&mut self, kd_some: u8) {
        self.final_entry.meta = (self.final_entry.meta & !(0b11 << FINAL_KD_SOME_SHIFT))
            | (((kd_some & 0b11) as u32) << FINAL_KD_SOME_SHIFT);
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn m0_bucket(&self) -> usize {
        ((self.final_entry.meta >> M0_BUCKET_SHIFT) & 0xF) as usize
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn set_m0_bucket(&mut self, bucket: usize) {
        debug_assert!(bucket < CACHE_SIZE);
        self.final_entry.meta = (self.final_entry.meta & !M0_BUCKET_MASK)
            | (((bucket as u32) & 0xF) << M0_BUCKET_SHIFT);
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn overflow_index(bucket: usize, m0_b: usize) -> usize {
        debug_assert!(bucket < CACHE_SIZE && m0_b < CACHE_SIZE && bucket != m0_b);
        if bucket < m0_b { bucket } else { bucket - 1 }
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn overflow_measure_bits(&self) -> u32 {
        let m = self.final_entry.meta & MEASURE_MASK_BITS;
        if m == 0 { 0 } else { m & !(1u32 << self.m0_bucket()) }
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn mode(&self) -> u8 { ((self.final_entry.meta >> MODE_SHIFT) & 0x7) as u8 }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn set_mode(&mut self, mode: u8) {
        self.final_entry.meta =
            (self.final_entry.meta & !(0x7 << MODE_SHIFT)) | (((mode & 0x7) as u32) << MODE_SHIFT);
    }

    #[inline]
    pub fn get(
        &mut self,
        overflow: u32,
        pool: &CacheOverflowPool,
        input: &LayoutInput,
    ) -> Option<LayoutOutput> {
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
        match input.run_mode {
            RunMode::PerformLayout => {
                if (meta & FINAL_VALID_BIT) == 0 {
                    return None;
                }
                let key = CacheKey::from_input_masked(input, ignore_parent_w, ignore_parent_h)?;
                if self.final_entry.kd_available_space != key.kd_available_space
                    || self.final_entry.parent_size != key.parent_size
                    || self.final_kd_def() != key.kd_def
                    || self.final_kd_some() != key.kd_some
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
                let mut out = LayoutOutput::from_sizes_and_baselines(
                    self.final_entry.size,
                    Rect { left: lt.x, top: lt.y, right: br.width, bottom: br.height },
                    Baselines { first: (!by0.is_nan()).then_some(by0), last: baseline_last },
                );
                if let Some(c) = cold {
                    out.top_margin = c.top_margin;
                    out.bottom_margin = c.bottom_margin;
                    out.margins_can_collapse_through = c.margins_can_collapse_through;
                    out.oof_candidates = c.oof_candidates.clone();
                }
                Some(out)
            }
            RunMode::ComputeSize => {
                let bucket = compute_cache_slot(input.known_dimensions, input.available_space);
                if (meta & (1u32 << bucket)) == 0 {
                    return None;
                }
                let key = CacheKey::from_input_masked(input, ignore_parent_w, ignore_parent_h)?;
                let m0_b = self.m0_bucket();
                let (e, kd_def) = if bucket == m0_b {
                    (&self.m0, self.m0_kd_def())
                } else {
                    if overflow == NO_OVERFLOW {
                        return None;
                    }
                    let ov = &pool.entries[overflow as usize];
                    let ov_idx = Self::overflow_index(bucket, m0_b);
                    (&ov.measures[ov_idx], ((ov.kd_defs >> (ov_idx * 2)) & 0b11) as u8)
                };
                if e.kd_available_space == key.kd_available_space
                    && kd_def == key.kd_def
                    && CacheKey::parent_size_values(e.parent_size)
                        == CacheKey::parent_size_values(key.parent_size)
                    && CacheKey::size_is_valid_for(e.parent_size, key.parent_size)
                {
                    Some(LayoutOutput::from_outer_size(e.size))
                } else {
                    None
                }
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
        let Some(key) = CacheKey::from_input_masked(input, ignore_parent_w, ignore_parent_h) else {
            return;
        };
        let mode = cache_mode(input);
        if input.run_mode == RunMode::PerformLayout
            && layout_output.baselines.first.is_some_and(f32::is_nan)
        {
            // `baseline_first` uses `NaN` as the sentinel for `None`, so bypass caching `Some(NaN)`
            // to preserve cold-vs-warm parity and drop any stale same-mode final entry.
            if self.mode() == mode {
                self.clear_final(overflow, pool);
            }
            return;
        }
        if self.mode() != mode {
            self.clear(overflow, pool);
            self.set_mode(mode);
        }
        match input.run_mode {
            RunMode::PerformLayout => {
                self.final_entry.meta |= FINAL_VALID_BIT;
                self.set_final_kd_def(key.kd_def);
                self.set_final_kd_some(key.kd_some);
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
                        overflow_br: Size { width: r.right, height: r.bottom },
                        baseline_last: layout_output.baselines.last,
                        top_margin: layout_output.top_margin,
                        bottom_margin: layout_output.bottom_margin,
                        margins_can_collapse_through: layout_output.margins_can_collapse_through,
                        oof_candidates: layout_output.oof_candidates,
                    });
                } else if *overflow != NO_OVERFLOW {
                    pool.entries[*overflow as usize].cold_final = None;
                    if self.overflow_measure_bits() == 0 {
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
                let bucket = compute_cache_slot(input.known_dimensions, input.available_space);
                let new_entry = CompactMeasureEntry {
                    kd_available_space: key.kd_available_space,
                    parent_size: key.parent_size,
                    size: layout_output.size,
                };
                let measure_mask = self.final_entry.meta & MEASURE_MASK_BITS;
                if measure_mask == 0 || bucket == self.m0_bucket() {
                    self.set_m0_bucket(bucket);
                    self.set_m0_kd_def(key.kd_def);
                    self.m0 = new_entry;
                } else {
                    if *overflow == NO_OVERFLOW {
                        *overflow = pool.alloc();
                    }
                    let ov = &mut pool.entries[*overflow as usize];
                    let ov_idx = Self::overflow_index(bucket, self.m0_bucket());
                    let shift = ov_idx * 2;
                    ov.kd_defs = (ov.kd_defs & !(0b11u32 << shift))
                        | (((key.kd_def & 0b11) as u32) << shift);
                    ov.measures[ov_idx] = new_entry;
                }
                self.final_entry.meta |= 1u32 << bucket;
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
            debug_assert_eq!(self.m0_bucket(), 0);
            return ClearState::AlreadyEmpty;
        }
        self.final_entry.meta &= 0x7 << MODE_SHIFT;
        ClearState::Cleared
    }

    #[inline]
    fn clear_final(&mut self, overflow: &mut u32, pool: &mut CacheOverflowPool) {
        self.final_entry.meta &= !FINAL_VALID_BIT;
        if *overflow != NO_OVERFLOW {
            pool.entries[*overflow as usize].cold_final = None;
            if self.overflow_measure_bits() == 0 {
                pool.release(overflow);
            }
        }
    }

    #[inline]
    pub(crate) fn invalidate_for_style_restore(
        &mut self,
        overflow: &mut u32,
        pool: &mut CacheOverflowPool,
    ) {
        self.final_entry.meta &= !(MEASURE_MASK_BITS | M0_BUCKET_MASK);
        self.strip_overflow_measures(overflow, pool);
        self.final_entry.parent_size = 0;
    }

    #[inline]
    pub(crate) fn strip_overflow_measures(&mut self, overflow: &mut u32, pool: &mut CacheOverflowPool) {
        let idx = *overflow;
        if idx == NO_OVERFLOW {
            return;
        }
        let m = self.final_entry.meta & MEASURE_MASK_BITS;
        if m != 0 {
            let keep = 1u32 << self.m0_bucket();
            self.final_entry.meta = (self.final_entry.meta & !MEASURE_MASK_BITS) | (m & keep);
        } else {
            self.final_entry.meta &= !M0_BUCKET_MASK;
        }
        let ov = &mut pool.entries[idx as usize];
        ov.kd_defs = 0;
        if ov.cold_final.is_none() {
            pool.release(overflow);
        }
    }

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
        let Some(cold) = pool.entries[idx as usize].cold_final.as_mut() else { return };
        let mut all_valid = true;
        for cand in cold.oof_candidates.as_mut_slice() {
            let old_s = u64::from(cand.node) as usize;
            if let Some(&new_s) = remap_table.get(old_s) && new_s != unmounted {
                cand.node = NodeId::new(new_s as u64);
            } else {
                all_valid = false;
                break;
            }
        }
        if !all_valid {
            self.clear_final(overflow, pool);
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn is_empty(&self) -> bool {
        (self.final_entry.meta & VALID_BITS_MASK) == 0
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn final_first_baseline(&self) -> Option<f32> {
        if (self.final_entry.meta & FINAL_VALID_BIT) == 0 {
            return None;
        }
        let b = self.final_entry.baseline_first;
        (!b.is_nan()).then_some(b)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn set_final_first_baseline(&mut self, baseline: Option<f32>) {
        if (self.final_entry.meta & FINAL_VALID_BIT) != 0 {
            self.final_entry.baseline_first = baseline.filter(|b| !b.is_nan()).unwrap_or(f32::NAN);
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn final_overflow_rect(&self, overflow: u32, pool: &CacheOverflowPool) -> Rect<f32> {
        if (self.final_entry.meta & FINAL_VALID_BIT) == 0 {
            return Rect::ZERO;
        }
        if overflow != NO_OVERFLOW
            && let Some(c) = pool.entries[overflow as usize].cold_final.as_ref()
        {
            return Rect {
                left: c.overflow_lt.x,
                top: c.overflow_lt.y,
                right: c.overflow_br.width,
                bottom: c.overflow_br.height,
            };
        }
        if (self.final_entry.meta & FINAL_OVERFLOW_BR_EQ_SIZE_BIT) != 0 {
            Rect {
                left: 0.0,
                top: 0.0,
                right: self.final_entry.size.width,
                bottom: self.final_entry.size.height,
            }
        } else {
            Rect::ZERO
        }
    }
}