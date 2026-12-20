//! Recycled slab allocator for [`CompactCache`](super::CompactCache) overflow measure entries and
//! cold final-layout payloads.

use crate::geom::{Point, Size};
use crate::types::{CollapsibleMarginSet, OofCandidates};

use super::{NO_OVERFLOW, OVERFLOW_MEASURES};

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct CompactMeasureEntry {
    pub(super) kd_available_space: u64,
    pub(super) parent_size: u64,
    pub(super) size: Size<f32>,
}

impl CompactMeasureEntry {
    pub(super) const ZERO: Self =
        Self { kd_available_space: 0, parent_size: 0, size: Size::ZERO };
}

const COLD_ONLY_BIT: u32 = 1u32 << 31;
const COLD_IDX_MASK: u32 = !COLD_ONLY_BIT;

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn is_cold_only(handle: u32) -> bool {
    handle != NO_OVERFLOW && (handle & COLD_ONLY_BIT) != 0
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ColdFinalOutput {
    pub(super) overflow_lt: Point<f32>,
    pub(super) overflow_br: Size<f32>,
    pub(super) baseline_last: Option<f32>,
    pub(super) top_margin: CollapsibleMarginSet,
    pub(super) bottom_margin: CollapsibleMarginSet,
    pub(super) margins_can_collapse_through: bool,
    pub(super) oof_candidates: OofCandidates,
}

/// Self-contained detached cold final-layout payload for a parked slot (`Copy`, zero OOF handles).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ParkedColdFinal {
    pub(super) overflow_lt: Point<f32>,
    pub(super) overflow_br: Size<f32>,
    pub(super) baseline_last: Option<f32>,
    pub(super) top_margin: CollapsibleMarginSet,
    pub(super) bottom_margin: CollapsibleMarginSet,
    pub(super) margins_can_collapse_through: bool,
}

impl ParkedColdFinal {
    #[inline]
    pub(super) fn from_cold_final(c: &ColdFinalOutput) -> Option<Self> {
        c.oof_candidates.is_empty().then_some(Self {
            overflow_lt: c.overflow_lt,
            overflow_br: c.overflow_br,
            baseline_last: c.baseline_last,
            top_margin: c.top_margin,
            bottom_margin: c.bottom_margin,
            margins_can_collapse_through: c.margins_can_collapse_through,
        })
    }

    #[inline]
    pub(super) fn into_cold_final(self) -> ColdFinalOutput {
        ColdFinalOutput {
            overflow_lt: self.overflow_lt,
            overflow_br: self.overflow_br,
            baseline_last: self.baseline_last,
            top_margin: self.top_margin,
            bottom_margin: self.bottom_margin,
            margins_can_collapse_through: self.margins_can_collapse_through,
            oof_candidates: OofCandidates::NONE,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CacheOverflow {
    pub(super) measures: [CompactMeasureEntry; OVERFLOW_MEASURES],
    pub(super) kd_defs: u32,
    pub(super) cold_final: Option<ColdFinalOutput>,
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

const _: () = assert!(
    core::mem::size_of::<Option<ColdFinalOutput>>() * 3 < core::mem::size_of::<CacheOverflow>()
);

/// Owned snapshot of one full or cold-only overflow entry for partial-commit rollback.
#[derive(Debug, Clone)]
pub(crate) enum OverflowSnapshot {
    Full(Box<CacheOverflow>),
    Cold(Box<ColdFinalOutput>),
}

impl OverflowSnapshot {
    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        match self {
            Self::Full(_) => core::mem::size_of::<CacheOverflow>(),
            Self::Cold(_) => core::mem::size_of::<ColdFinalOutput>(),
        }
    }
}

fn compaction_target(live: usize, free: &mut Vec<u32>, cap: usize, idle_rest: bool) -> Option<usize> {
    if idle_rest {
        if free.is_empty() && cap == live {
            if free.capacity() > 0 {
                *free = Vec::new();
            }
            return None;
        }
        Some(live)
    } else {
        let limit = live.saturating_mul(2).max(16);
        if cap <= limit {
            let fcap = free.len().saturating_mul(2).max(16);
            if free.capacity() > fcap {
                free.shrink_to(fcap);
            }
            return None;
        }
        Some(live.saturating_add(live / 2).max(8))
    }
}

/// Recycled slab of [`CacheOverflow`] entries (and a compact slab for `cold_final`-only slots,
/// tagged with the high bit) shared across all slots in a [`crate::LayoutStore`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CacheOverflowPool {
    pub(crate) entries: Vec<CacheOverflow>,
    pub(crate) free: Vec<u32>,
    pub(crate) cold_finals: Vec<Option<ColdFinalOutput>>,
    pub(crate) cold_free: Vec<u32>,
}

impl CacheOverflowPool {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
            free: Vec::new(),
            cold_finals: Vec::new(),
            cold_free: Vec::new(),
        }
    }

    #[inline]
    pub fn live_count(&self) -> usize {
        self.entries.len().saturating_sub(self.free.len())
            + self.cold_finals.len().saturating_sub(self.cold_free.len())
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.entries.capacity() + self.cold_finals.capacity()
    }

    #[inline]
    pub(crate) fn alloc(&mut self) -> u32 {
        if let Some(idx) = self.free.pop() {
            self.entries[idx as usize] = CacheOverflow::default();
            idx
        } else {
            let len = self.entries.len();
            assert!(len < COLD_ONLY_BIT as usize);
            let idx = len as u32;
            self.entries.push(CacheOverflow::default());
            idx
        }
    }

    #[inline]
    fn alloc_cold(&mut self, cold: ColdFinalOutput) -> u32 {
        if let Some(idx) = self.cold_free.pop() {
            self.cold_finals[idx as usize] = Some(cold);
            idx | COLD_ONLY_BIT
        } else {
            let len = self.cold_finals.len();
            assert!(len < COLD_IDX_MASK as usize);
            let idx = len as u32;
            self.cold_finals.push(Some(cold));
            idx | COLD_ONLY_BIT
        }
    }

    #[inline]
    pub(crate) fn alloc_cold_final(&mut self, cold: ParkedColdFinal) -> u32 {
        self.alloc_cold(cold.into_cold_final())
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn get_full(&self, handle: u32) -> Option<&CacheOverflow> {
        if handle == NO_OVERFLOW || is_cold_only(handle) {
            None
        } else {
            Some(&self.entries[handle as usize])
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn cold_final(&self, handle: u32) -> Option<&ColdFinalOutput> {
        if handle == NO_OVERFLOW {
            None
        } else if is_cold_only(handle) {
            self.cold_finals[(handle & COLD_IDX_MASK) as usize].as_ref()
        } else {
            self.entries[handle as usize].cold_final.as_ref()
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn cold_final_mut(&mut self, handle: u32) -> Option<&mut ColdFinalOutput> {
        if handle == NO_OVERFLOW {
            None
        } else if is_cold_only(handle) {
            self.cold_finals[(handle & COLD_IDX_MASK) as usize].as_mut()
        } else {
            self.entries[handle as usize].cold_final.as_mut()
        }
    }

    #[inline]
    pub(super) fn set_cold_final(&mut self, handle: &mut u32, cold: ColdFinalOutput) {
        let h = *handle;
        if h == NO_OVERFLOW {
            *handle = self.alloc_cold(cold);
        } else if is_cold_only(h) {
            self.cold_finals[(h & COLD_IDX_MASK) as usize] = Some(cold);
        } else {
            self.entries[h as usize].cold_final = Some(cold);
        }
    }

    #[inline]
    pub(super) fn clear_cold_final(&mut self, handle: &mut u32, has_overflow_measures: bool) {
        let h = *handle;
        if h == NO_OVERFLOW {
            return;
        }
        if is_cold_only(h) {
            debug_assert!(!has_overflow_measures);
            self.release(handle);
        } else {
            self.entries[h as usize].cold_final = None;
            if !has_overflow_measures {
                self.release(handle);
            }
        }
    }

    #[inline]
    pub(super) fn ensure_full(&mut self, handle: &mut u32) -> &mut CacheOverflow {
        let h = *handle;
        if h == NO_OVERFLOW {
            let idx = self.alloc();
            *handle = idx;
            &mut self.entries[idx as usize]
        } else if is_cold_only(h) {
            let cold_idx = h & COLD_IDX_MASK;
            let cold = self.cold_finals[cold_idx as usize].take();
            self.cold_free.push(cold_idx);
            let idx = self.alloc();
            self.entries[idx as usize].cold_final = cold;
            *handle = idx;
            &mut self.entries[idx as usize]
        } else {
            &mut self.entries[h as usize]
        }
    }

    #[inline]
    pub(super) fn strip_measures(&mut self, handle: &mut u32) {
        let h = *handle;
        if h == NO_OVERFLOW || is_cold_only(h) {
            return;
        }
        let ov = &mut self.entries[h as usize];
        ov.kd_defs = 0;
        if let Some(cold) = ov.cold_final.take() {
            self.free.push(h);
            *handle = self.alloc_cold(cold);
        } else {
            self.release(handle);
        }
    }

    #[inline]
    pub(crate) fn parked_cold_final(&self, ov_idx: u32) -> Option<ParkedColdFinal> {
        self.cold_final(ov_idx).and_then(ParkedColdFinal::from_cold_final)
    }

    #[inline]
    pub(crate) fn snapshot(&self, handle: u32) -> Option<OverflowSnapshot> {
        if handle == NO_OVERFLOW {
            None
        } else if is_cold_only(handle) {
            self.cold_finals[(handle & COLD_IDX_MASK) as usize]
                .as_ref()
                .map(|c| OverflowSnapshot::Cold(Box::new(c.clone())))
        } else {
            Some(OverflowSnapshot::Full(Box::new(self.entries[handle as usize].clone())))
        }
    }

    #[inline]
    pub(crate) fn restore_snapshot(&mut self, handle: u32, snap: OverflowSnapshot) {
        match snap {
            OverflowSnapshot::Full(entry) => {
                debug_assert!(handle != NO_OVERFLOW && !is_cold_only(handle));
                self.entries[handle as usize] = *entry;
            }
            OverflowSnapshot::Cold(cold) => {
                debug_assert!(is_cold_only(handle));
                self.cold_finals[(handle & COLD_IDX_MASK) as usize] = Some(*cold);
            }
        }
    }

    #[inline]
    pub(crate) fn unrelease_top(&mut self, handle: u32) {
        debug_assert_ne!(handle, NO_OVERFLOW);
        if is_cold_only(handle) {
            let popped = self.cold_free.pop();
            debug_assert_eq!(popped, Some(handle & COLD_IDX_MASK));
        } else {
            let popped = self.free.pop();
            debug_assert_eq!(popped, Some(handle));
        }
    }

    #[inline]
    pub(crate) fn release(&mut self, handle: &mut u32) {
        let h = *handle;
        if h == NO_OVERFLOW {
            return;
        }
        *handle = NO_OVERFLOW;
        if is_cold_only(h) {
            let idx = h & COLD_IDX_MASK;
            self.cold_finals[idx as usize] = None;
            self.cold_free.push(idx);
        } else {
            let ov = &mut self.entries[h as usize];
            ov.kd_defs = 0;
            ov.cold_final = None;
            self.free.push(h);
        }
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.free.clear();
        self.cold_finals.clear();
        self.cold_free.clear();
    }

    #[inline]
    pub(crate) fn clear_and_release(&mut self) {
        self.entries = Vec::new();
        self.free = Vec::new();
        self.cold_finals = Vec::new();
        self.cold_free = Vec::new();
    }

    pub(crate) fn compact_handles<'a>(
        &mut self,
        idle_rest: bool,
        handles: impl Iterator<Item = &'a mut u32>,
    ) {
        let live_full = self.entries.len().saturating_sub(self.free.len());
        let live_cold = self.cold_finals.len().saturating_sub(self.cold_free.len());
        if live_full == 0 && (self.entries.capacity() > 0 || self.free.capacity() > 0) {
            self.entries = Vec::new();
            self.free = Vec::new();
        }
        if live_cold == 0 && (self.cold_finals.capacity() > 0 || self.cold_free.capacity() > 0) {
            self.cold_finals = Vec::new();
            self.cold_free = Vec::new();
        }
        let compact_full = (live_full > 0)
            .then(|| compaction_target(live_full, &mut self.free, self.entries.capacity(), idle_rest))
            .flatten();
        let compact_cold = (live_cold > 0)
            .then(|| {
                compaction_target(
                    live_cold,
                    &mut self.cold_free,
                    self.cold_finals.capacity(),
                    idle_rest,
                )
            })
            .flatten();
        if compact_full.is_none() && compact_cold.is_none() {
            return;
        }
        let mut next_full = compact_full.map(Vec::with_capacity);
        let mut next_cold = compact_cold.map(Vec::with_capacity);
        for handle in handles {
            let old = *handle;
            if old == NO_OVERFLOW {
                continue;
            }
            if is_cold_only(old) {
                if let Some(ref mut nc) = next_cold {
                    let new_idx = nc.len() as u32;
                    nc.push(self.cold_finals[(old & COLD_IDX_MASK) as usize].take());
                    *handle = new_idx | COLD_ONLY_BIT;
                }
            } else if let Some(ref mut nf) = next_full {
                let new_idx = nf.len() as u32;
                nf.push(core::mem::take(&mut self.entries[old as usize]));
                *handle = new_idx;
            }
        }
        if let Some(mut nf) = next_full {
            if idle_rest {
                nf.shrink_to_fit();
            }
            self.entries = nf;
            self.free = Vec::new();
        }
        if let Some(mut nc) = next_cold {
            if idle_rest {
                nc.shrink_to_fit();
            }
            self.cold_finals = nc;
            self.cold_free = Vec::new();
        }
    }

    pub fn heap_bytes(&self) -> usize {
        let entries_bytes = self.entries.capacity() * core::mem::size_of::<CacheOverflow>();
        let cold_bytes =
            self.cold_finals.capacity() * core::mem::size_of::<Option<ColdFinalOutput>>();
        let free_bytes =
            (self.free.capacity() + self.cold_free.capacity()) * core::mem::size_of::<u32>();
        let oof_bytes: usize = self
            .entries
            .iter()
            .filter_map(|ov| ov.cold_final.as_ref())
            .chain(self.cold_finals.iter().filter_map(Option::as_ref))
            .map(|c| c.oof_candidates.heap_bytes())
            .sum();
        entries_bytes + cold_bytes + free_bytes + oof_bytes
    }
}

#[cfg(test)]
mod tests {
    use super::super::key::compute_cache_slot;
    use super::super::{CACHE_SIZE, CompactCache};
    use super::*;
    use crate::geom::{AvailableSpace, Line, Rect};
    use crate::types::{
        AlignItems, AxisStaticPosition, Baselines, FlexDirection, LayoutInput, LayoutOutput,
        NodeId, OofCandidate, Position, RequestedAxis, RunMode, SizingMode,
    };

    fn axis_sample(code: usize, val: f32) -> (Option<f32>, AvailableSpace) {
        use AvailableSpace::{Definite, MaxContent, MinContent};
        match code {
            0 => (Some(val), Definite(val)),
            1 => (None, Definite(val)),
            2 => (None, MaxContent),
            3 => (None, MinContent),
            _ => unreachable!("axis code out of range"),
        }
    }

    fn bucket_input(bucket: usize) -> LayoutInput {
        assert!(bucket < CACHE_SIZE, "bucket out of range");
        let (kw, aw) = axis_sample(bucket >> 2, 100.0);
        let (kh, ah) = axis_sample(bucket & 0b11, 50.0);
        let (kd, avs) = (Size::new(kw, kh), Size::new(aw, ah));
        LayoutInput {
            run_mode: RunMode::ComputeSize,
            sizing_mode: SizingMode::ContentSize,
            axis: RequestedAxis::Both,
            known_dimensions: kd,
            known_dimensions_are_definite: Size::new(bucket % 2 == 1, bucket % 3 == 1),
            parent_size: Size::NONE,
            available_space: avs,
            vertical_margins_are_collapsible: Line::FALSE,
        }
    }

    fn final_input() -> LayoutInput {
        LayoutInput {
            run_mode: RunMode::PerformLayout,
            sizing_mode: SizingMode::ContentSize,
            axis: RequestedAxis::Both,
            known_dimensions: Size::new(Some(50.0), Some(20.0)),
            known_dimensions_are_definite: Size::new(true, true),
            parent_size: Size::NONE,
            available_space: Size::MAX_CONTENT,
            vertical_margins_are_collapsible: Line::FALSE,
        }
    }

    fn sample_oof(node: u64) -> OofCandidate {
        OofCandidate {
            node: NodeId::new(node),
            order: 0,
            position: Position::Absolute,
            static_position: Point::new(AxisStaticPosition::default(), AxisStaticPosition::default()),
        }
    }

    #[test]
    fn compute_cache_slot_partitions_all_inputs() {
        use AvailableSpace::{Definite, MaxContent, MinContent};
        let kds = [None, Some(10.0)];
        let avs = [Definite(10.0), MinContent, MaxContent];
        let mut counts = [0usize; CACHE_SIZE];
        for kw in kds {
            for kh in kds {
                for aw in avs {
                    for ah in avs {
                        let slot = compute_cache_slot(Size::new(kw, kh), Size::new(aw, ah));
                        counts[slot] += 1;
                    }
                }
            }
        }
        assert_eq!(counts, [9, 3, 3, 3, 3, 1, 1, 1, 3, 1, 1, 1, 3, 1, 1, 1]);
        for b in 0..CACHE_SIZE {
            let inp = bucket_input(b);
            assert_eq!(compute_cache_slot(inp.known_dimensions, inp.available_space), b);
        }
    }

    #[test]
    fn all_sixteen_buckets_coexist_and_strip_preserves_nonzero_m0() {
        for first in 0..CACHE_SIZE {
            let mut pool = CacheOverflowPool::new();
            let mut cache = CompactCache::new();
            let mut ov = NO_OVERFLOW;

            let first_in = bucket_input(first);
            let first_sz = Size::new(first as f32 + 1.0, 10.0);
            cache.store(&mut ov, &mut pool, &first_in, LayoutOutput::from_outer_size(first_sz));
            assert_eq!(ov, NO_OVERFLOW);
            assert_eq!(cache.m0_bucket(), first);

            for b in 0..CACHE_SIZE {
                if b == first {
                    continue;
                }
                let inp = bucket_input(b);
                cache.store(
                    &mut ov,
                    &mut pool,
                    &inp,
                    LayoutOutput::from_outer_size(Size::new(b as f32 + 1.0, 10.0)),
                );
            }
            assert_ne!(ov, NO_OVERFLOW);
            assert_eq!(pool.live_count(), 1);

            for b in 0..CACHE_SIZE {
                let mut inp = bucket_input(b);
                let hit = cache.get(ov, &pool, &inp).expect("bucket hit");
                assert_eq!(hit.size, Size::new(b as f32 + 1.0, 10.0));
                if inp.known_dimensions.width.is_some() {
                    inp.known_dimensions_are_definite.width =
                        !inp.known_dimensions_are_definite.width;
                    assert!(cache.get(ov, &pool, &inp).is_none());
                    inp.known_dimensions_are_definite.width =
                        !inp.known_dimensions_are_definite.width;
                }
                if inp.known_dimensions.height.is_some() {
                    inp.known_dimensions_are_definite.height =
                        !inp.known_dimensions_are_definite.height;
                    assert!(cache.get(ov, &pool, &inp).is_none());
                }
            }

            cache.strip_overflow_measures(&mut ov, &mut pool);
            assert_eq!(ov, NO_OVERFLOW);
            assert_eq!(pool.live_count(), 0);
            assert_eq!(cache.m0_bucket(), first);
            assert_eq!(cache.get(ov, &pool, &first_in).expect("m0 retained").size, first_sz);
            for b in 0..CACHE_SIZE {
                if b != first {
                    assert!(cache.get(ov, &pool, &bucket_input(b)).is_none());
                }
            }
        }
    }

    #[test]
    fn overflow_release_and_style_restore_respect_dynamic_m0() {
        let mut pool = CacheOverflowPool::new();
        let mut cache = CompactCache::new();
        let mut ov = NO_OVERFLOW;
        let b5 = bucket_input(5);
        let b0 = bucket_input(0);
        let fin = final_input();
        let cold_out = LayoutOutput::from_sizes_and_baselines(
            Size::new(50.0, 20.0),
            Rect { left: -4.0, top: 0.0, right: 50.0, bottom: 20.0 },
            Baselines::from_first(Some(12.0)),
        );
        let inline_out = LayoutOutput::from_sizes_and_baselines(
            Size::new(50.0, 20.0),
            Rect::ZERO,
            Baselines::from_first(Some(12.0)),
        );

        // m0 = bucket 5 + cold_final (no overflow measures): dropping cold_final must release ov.
        cache.store(&mut ov, &mut pool, &b5, LayoutOutput::from_outer_size(Size::new(6.0, 1.0)));
        cache.store(&mut ov, &mut pool, &fin, cold_out.clone());
        assert_ne!(ov, NO_OVERFLOW);
        cache.strip_overflow_measures(&mut ov, &mut pool);
        assert_ne!(ov, NO_OVERFLOW);
        assert!(cache.get(ov, &pool, &b5).is_some());
        cache.store(&mut ov, &mut pool, &fin, inline_out.clone());
        assert_eq!(ov, NO_OVERFLOW);

        // m0 = bucket 5 + bucket 0 in overflow: remap failure must keep ov for bucket 0.
        cache.store(&mut ov, &mut pool, &b0, LayoutOutput::from_outer_size(Size::new(1.0, 1.0)));
        let mut oof_out = inline_out.clone();
        oof_out.oof_candidates.push(sample_oof(1));
        cache.store(&mut ov, &mut pool, &fin, oof_out.clone());
        cache.remap_oof_candidates(&mut ov, &mut pool, &[0, u32::MAX], u32::MAX);
        assert_ne!(ov, NO_OVERFLOW);
        assert!(cache.get(ov, &pool, &fin).is_none());
        assert!(cache.get(ov, &pool, &b0).is_some());
        assert!(cache.get(ov, &pool, &b5).is_some());

        // invalidate_for_style_restore keeps FINAL_VALID_BIT, resets parent_size & m0_bucket, and
        // releases ov when no cold_final remains.
        cache.store(&mut ov, &mut pool, &fin, inline_out);
        cache.invalidate_for_style_restore(&mut ov, &mut pool);
        assert_eq!(ov, NO_OVERFLOW);
        assert!(!cache.is_empty());
        assert_eq!(cache.final_first_baseline(), Some(12.0));
        assert_eq!(cache.m0_bucket(), 0);
        assert!(cache.get(ov, &pool, &fin).is_none());
        assert!(cache.get(ov, &pool, &b5).is_none());
        assert!(cache.get(ov, &pool, &b0).is_none());

        // With cold_final present, invalidate_for_style_restore retains ov while dropping measures.
        cache.store(&mut ov, &mut pool, &b5, LayoutOutput::from_outer_size(Size::new(6.0, 1.0)));
        cache.store(&mut ov, &mut pool, &fin, cold_out);
        cache.invalidate_for_style_restore(&mut ov, &mut pool);
        assert!(is_cold_only(ov));
        assert_eq!(pool.entries.len().saturating_sub(pool.free.len()), 0);
        assert_eq!(cache.m0_bucket(), 0);
        assert!(!cache.is_empty());
        assert!(cache.get(ov, &pool, &b5).is_none());
        assert!(cache.get(ov, &pool, &fin).is_none());

        // Remap failure with only m0 = bucket 5 (no overflow measure) releases ov.
        cache.clear(&mut ov, &mut pool);
        cache.store(&mut ov, &mut pool, &b5, LayoutOutput::from_outer_size(Size::new(6.0, 1.0)));
        cache.store(&mut ov, &mut pool, &fin, oof_out);
        cache.remap_oof_candidates(&mut ov, &mut pool, &[0, u32::MAX], u32::MAX);
        assert_eq!(ov, NO_OVERFLOW);
        assert!(cache.get(ov, &pool, &b5).is_some());
    }

    #[test]
    fn overflow_pool_heap_bytes_counts_oof_vec_capacity_without_inline_header() {
        let mut pool = CacheOverflowPool::new();
        assert_eq!(pool.heap_bytes(), 0);

        let c1 = sample_oof(7);
        let c2 = sample_oof(8);
        let c3 = sample_oof(9);
        let mut oof = OofCandidates::new();
        assert_eq!(oof.heap_bytes(), 0);
        // 0 -> 1 stays inline (`One`) with zero heap allocation.
        oof.push(c1);
        assert_eq!(oof.len(), 1);
        assert_eq!(oof.heap_bytes(), 0);
        // 1 -> 2 spills to `Many`; `take()` returns `Many` and resets to empty inline (`0 B`).
        oof.push(c2);
        assert_eq!(oof.len(), 2);
        assert!(oof.heap_bytes() >= 2 * core::mem::size_of::<OofCandidate>());
        let taken = oof.take();
        assert_eq!(taken.as_slice(), &[c1, c2]);
        assert!(oof.is_empty());
        assert_eq!(oof.heap_bytes(), 0);
        // Re-pushing one candidate after `take()` stays inline (`0 B`).
        oof.push(c1);
        assert_eq!(oof.heap_bytes(), 0);

        let slab_bytes = |p: &CacheOverflowPool| {
            p.entries.capacity() * core::mem::size_of::<CacheOverflow>()
                + p.cold_finals.capacity() * core::mem::size_of::<Option<ColdFinalOutput>>()
                + (p.free.capacity() + p.cold_free.capacity()) * core::mem::size_of::<u32>()
        };

        // Single inline candidate cached in `CacheOverflowPool` stays in `cold_finals` with 0 extra B.
        let mut single_out = LayoutOutput::from_outer_size(Size::new(50.0, 20.0));
        single_out.oof_candidates = oof;
        let mut cache = CompactCache::new();
        let mut ov = NO_OVERFLOW;
        cache.store(&mut ov, &mut pool, &final_input(), single_out);
        assert!(is_cold_only(ov));
        assert_eq!(pool.entries.capacity(), 0);
        assert_eq!(pool.heap_bytes(), slab_bytes(&pool));

        let mut oof = OofCandidates::new();
        for cand in [c1, c2, c3] {
            oof.push(cand);
        }
        let mut out = LayoutOutput::from_outer_size(Size::new(50.0, 20.0));
        out.oof_candidates = oof;
        cache.store(&mut ov, &mut pool, &final_input(), out);
        assert!(is_cold_only(ov));

        let expected_slab = slab_bytes(&pool);
        // `store_masked` borrows `&LayoutOutput` and clones the 3-item `Vec` with exact capacity 3.
        let expected_oof = 3 * core::mem::size_of::<OofCandidate>();
        assert_eq!(
            pool.cold_final(ov)
                .expect("cold final")
                .oof_candidates
                .heap_bytes(),
            expected_oof,
        );
        assert_eq!(pool.heap_bytes(), expected_slab + expected_oof);
        let naive_with_header = expected_slab
            + core::mem::size_of::<Vec<OofCandidate>>()
            + 3 * core::mem::size_of::<OofCandidate>();
        assert_ne!(pool.heap_bytes(), naive_with_header);
    }

    #[test]
    fn cold_only_promote_demote_compact_park_and_partial_rollback() {
        let mut pool = CacheOverflowPool::new();
        let mut c0 = CompactCache::new();
        let mut ov0 = NO_OVERFLOW;
        let fin = final_input();
        let b1 = bucket_input(1);
        let b2 = bucket_input(2);
        let cold_out = LayoutOutput::from_sizes_and_baselines(
            Size::new(50.0, 20.0),
            Rect { left: -3.0, top: 1.0, right: 64.0, bottom: 28.0 },
            Baselines::from_first(Some(11.0)),
        );

        // Cold-only allocation does not touch `entries`.
        c0.store(&mut ov0, &mut pool, &b1, LayoutOutput::from_outer_size(Size::new(11.0, 2.0)));
        assert_eq!(ov0, NO_OVERFLOW);
        c0.store(&mut ov0, &mut pool, &fin, cold_out.clone());
        assert!(is_cold_only(ov0));
        assert_eq!(pool.entries.len(), 0);
        assert_eq!(pool.live_count(), 1);
        assert_eq!(c0.get(ov0, &pool, &fin).as_ref(), Some(&cold_out));
        assert_eq!(c0.final_overflow_rect(ov0, &pool), cold_out.scrollable_overflow_rect);

        // Snapshot + unrelease_top + restore_snapshot mirrors partial-commit rollback on ColdOnly.
        let saved_handle = ov0;
        let saved_cache = c0;
        let snap = pool.snapshot(saved_handle).expect("cold snapshot");
        assert_eq!(snap.heap_bytes(), core::mem::size_of::<ColdFinalOutput>());
        c0.clear_final(&mut ov0, &mut pool);
        assert_eq!(ov0, NO_OVERFLOW);
        pool.unrelease_top(saved_handle);
        let mut other_cache = CompactCache::new();
        let mut other_ov = NO_OVERFLOW;
        other_cache.store(&mut other_ov, &mut pool, &fin, cold_out.clone());
        assert_ne!(other_ov, saved_handle);
        pool.release(&mut other_ov);
        c0 = saved_cache;
        ov0 = saved_handle;
        pool.restore_snapshot(ov0, snap);
        assert_eq!(c0.get(ov0, &pool, &fin).as_ref(), Some(&cold_out));

        // Adding a second measure bucket promotes ColdOnly -> Full while preserving cold_final.
        c0.store(&mut ov0, &mut pool, &b2, LayoutOutput::from_outer_size(Size::new(22.0, 3.0)));
        assert_ne!(ov0, NO_OVERFLOW);
        assert!(!is_cold_only(ov0));
        assert_eq!(pool.live_count(), 1);
        assert_eq!(c0.get(ov0, &pool, &fin).as_ref(), Some(&cold_out));
        assert_eq!(c0.get(ov0, &pool, &b1).expect("b1").size, Size::new(11.0, 2.0));
        assert_eq!(c0.get(ov0, &pool, &b2).expect("b2").size, Size::new(22.0, 3.0));

        // Stripping overflow measures demotes Full -> ColdOnly and preserves parked_cold_final.
        c0.strip_overflow_measures(&mut ov0, &mut pool);
        assert!(is_cold_only(ov0));
        assert_eq!(pool.live_count(), 1);
        assert_eq!(c0.get(ov0, &pool, &fin).as_ref(), Some(&cold_out));
        assert!(c0.get(ov0, &pool, &b2).is_none());
        let parked = pool.parked_cold_final(ov0).expect("parked");
        let mut ov_parked = pool.alloc_cold_final(parked);
        assert!(is_cold_only(ov_parked));
        assert_eq!(c0.get(ov_parked, &pool, &fin).as_ref(), Some(&cold_out));

        // Compaction shrinks both cold and full slabs independently and updates handles.
        let mut dead_full = pool.alloc();
        let mut c_full = CompactCache::new();
        let mut ov_full = NO_OVERFLOW;
        c_full.store(&mut ov_full, &mut pool, &b1, LayoutOutput::from_outer_size(Size::new(7.0, 8.0)));
        c_full.store(&mut ov_full, &mut pool, &b2, LayoutOutput::from_outer_size(Size::new(9.0, 10.0)));
        pool.release(&mut dead_full);
        pool.release(&mut ov_parked);
        let mut handles = [NO_OVERFLOW, ov0, ov_full];
        pool.compact_handles(true, handles.iter_mut());
        assert_eq!(handles[0], NO_OVERFLOW);
        assert!(is_cold_only(handles[1]));
        assert!(!is_cold_only(handles[2]));
        assert_eq!(pool.entries.len(), 1);
        assert_eq!(pool.cold_finals.len(), 1);
        assert_eq!(pool.free.capacity(), 0);
        assert_eq!(pool.cold_free.capacity(), 0);
        assert_eq!(c0.get(handles[1], &pool, &fin).as_ref(), Some(&cold_out));
        assert_eq!(c_full.get(handles[2], &pool, &b2).expect("b2").size, Size::new(9.0, 10.0));
        c0.clear(&mut handles[1], &mut pool);
        c_full.clear(&mut handles[2], &mut pool);
        pool.compact_handles(false, core::iter::empty());
        assert_eq!(pool.heap_bytes(), 0);
        assert_eq!(pool.live_count(), 0);
    }

    fn count_alternating_flex_computes(
        depth: usize,
        avail: Size<AvailableSpace>,
        align: AlignItems,
    ) -> usize {
        let mut st = crate::store::LayoutStore::with_capacity(depth + 2);
        st.begin_commit();
        let m = st.begin_children();
        let mut leaf_s = crate::style::LayoutStyle::rune_base(FlexDirection::Row);
        leaf_s.set_size(Size::new(
            crate::length::Dimension::length(10.0),
            crate::length::Dimension::length(5.0),
        ));
        let (mut cur, _) = st.sync_node(0, 0, leaf_s, Some(1), false, m, false);
        for d in 1..=depth {
            let m = st.begin_children();
            st.push_child(cur);
            let dir = if d % 2 == 0 {
                FlexDirection::Row
            } else {
                FlexDirection::Column
            };
            let mut s = crate::style::LayoutStyle::rune_base(dir);
            s.set_align_items(align);
            if d == depth {
                s.set_padding_all(2.0);
            }
            cur = st.sync_node(d as u64, d as u32, s, None, false, m, false).0;
        }
        st.finish_flatten();
        let mut measure = |inp, _ctx, s: &crate::style::LayoutStyle| {
            crate::compute_leaf_layout(inp, s, |_, _| Size::new(10.0, 5.0))
        };
        let computed = crate::solver::solve_root(&mut st, cur, avail, &mut measure, false);
        let rl = st.box_layout(cur);
        assert_eq!((rl.w, rl.h), (14.0, 9.0));
        computed
    }

    #[test]
    fn deep_alternating_flex_chain_computes_linearly() {
        use AvailableSpace::{Definite, MaxContent, MinContent};
        let cases = [
            (Size::MAX_CONTENT, AlignItems::NORMAL),
            (Size::MAX_CONTENT, AlignItems::FLEX_START),
            (
                Size::new(Definite(800.0), MinContent),
                AlignItems::FLEX_START,
            ),
            (
                Size::new(MinContent, Definite(600.0)),
                AlignItems::FLEX_START,
            ),
            (
                Size::new(MaxContent, Definite(600.0)),
                AlignItems::FLEX_START,
            ),
        ];
        for (avail, align) in cases {
            let small = count_alternating_flex_computes(20, avail, align);
            let large = count_alternating_flex_computes(200, avail, align);
            assert!(
                large <= small * 12,
                "expected linear compute growth for avail={avail:?}, align={align:?}: d=20 -> {small}, d=200 -> {large}",
            );
        }
    }
}
