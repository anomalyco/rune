//! Recycled slab allocator for [`CompactCache`](super::CompactCache) overflow measure entries and
//! cold final-layout payloads.

use crate::geom::{Point, Size};
use crate::types::{CollapsibleMarginSet, OofCandidate, OofCandidates};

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

#[derive(Debug, Clone, PartialEq)]
pub(super) struct ColdFinalOutput {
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
    pub(super) kd_defs: u16,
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

/// Recycled slab of [`CacheOverflow`] entries shared across all slots in a [`crate::LayoutStore`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CacheOverflowPool {
    pub(crate) entries: Vec<CacheOverflow>,
    pub(crate) free: Vec<u32>,
}

impl CacheOverflowPool {
    #[must_use]
    pub const fn new() -> Self {
        Self { entries: Vec::new(), free: Vec::new() }
    }

    #[inline]
    pub fn live_count(&self) -> usize {
        self.entries.len().saturating_sub(self.free.len())
    }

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
    pub(crate) fn alloc_cold_final(&mut self, cold: ParkedColdFinal) -> u32 {
        let idx = self.alloc();
        self.entries[idx as usize].cold_final = Some(cold.into_cold_final());
        idx
    }

    #[inline]
    pub(crate) fn parked_cold_final(&self, ov_idx: u32) -> Option<ParkedColdFinal> {
        self.entries[ov_idx as usize].cold_final.as_ref().and_then(ParkedColdFinal::from_cold_final)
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

    pub(crate) fn compact_handles<'a>(
        &mut self,
        idle_rest: bool,
        handles: impl Iterator<Item = &'a mut u32>,
    ) {
        let live = self.live_count();
        if live == 0 {
            if self.entries.capacity() > 0 || self.free.capacity() > 0 {
                self.clear_and_release();
            }
            return;
        }
        let target_cap = if idle_rest {
            if self.free.is_empty() && self.entries.capacity() == live {
                if self.free.capacity() > 0 {
                    self.free = Vec::new();
                }
                return;
            }
            live
        } else {
            let limit = live.saturating_mul(2).max(16);
            if self.entries.capacity() <= limit {
                let fcap = self.free.len().saturating_mul(2).max(16);
                if self.free.capacity() > fcap {
                    self.free.shrink_to(fcap);
                }
                return;
            }
            live.saturating_add(live / 2).max(8)
        };
        let mut next = Vec::with_capacity(target_cap);
        for handle in handles {
            let old = *handle;
            if old != NO_OVERFLOW {
                let new_idx = next.len() as u32;
                next.push(core::mem::take(&mut self.entries[old as usize]));
                *handle = new_idx;
            }
        }
        if idle_rest {
            next.shrink_to_fit();
        }
        self.entries = next;
        self.free = Vec::new();
    }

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
                    core::mem::size_of::<Vec<OofCandidate>>() + core::mem::size_of_val(slice)
                }
            })
            .sum();
        entries_bytes + free_bytes + oof_bytes
    }
}