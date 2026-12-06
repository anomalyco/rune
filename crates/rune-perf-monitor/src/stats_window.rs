//! Fixed-capacity circular buffers and the rolling 1,000-frame stage/cache stats window.

use std::time::Duration;

use rune::{FrameCacheCounts, FrameStage};
use rune_perf::live::{CacheCounts, LATENCY_WINDOW, Quantile};

use crate::monitor::FrameCacheSummary;
use crate::stages::{ALL_STAGES, KNOWN_STAGES, StageTimes};

/// Heap-allocated fixed-capacity ring buffer with zero steady-state allocations and no large
/// stack temporary on construction.
pub(crate) struct Ring<T> {
    items: Box<[Option<T>]>,
    head: usize,
    len: usize,
}

impl<T: Copy> Ring<T> {
    pub(crate) fn new(capacity: usize) -> Self {
        Self { items: vec![None; capacity].into_boxed_slice(), head: 0, len: 0 }
    }

    pub(crate) fn push(&mut self, value: T) {
        let cap = self.items.len();
        if self.len == cap {
            self.items[self.head] = Some(value);
            self.head = (self.head + 1) % cap;
        } else {
            let idx = (self.head + self.len) % cap;
            self.items[idx] = Some(value);
            self.len += 1;
        }
    }

    pub(crate) fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    pub(crate) fn last(&self) -> Option<&T> {
        if self.len == 0 || self.items.is_empty() {
            return None;
        }
        let idx = (self.head + self.len - 1) % self.items.len();
        self.items[idx].as_ref()
    }

    pub(crate) fn iter(&self) -> RingIter<'_, T> {
        RingIter { ring: self, offset: 0 }
    }
}

pub(crate) struct RingIter<'a, T> {
    ring: &'a Ring<T>,
    offset: usize,
}

impl<'a, T> Iterator for RingIter<'a, T> {
    type Item = &'a T;

    fn next(&mut self) -> Option<Self::Item> {
        let cap = self.ring.items.len();
        while self.offset < self.ring.len {
            let idx = (self.ring.head + self.offset) % cap;
            self.offset += 1;
            if let Some(item) = self.ring.items[idx].as_ref() {
                return Some(item);
            }
        }
        None
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct StatsWindowSlot {
    stages: Option<StageTimes>,
    cache: Option<FrameCacheCounts>,
    input_to_frame: Option<Duration>,
    ui_alloc_bytes: Option<u64>,
    breached: bool,
}

/// Rolling 1,000-frame stage-attribution and cache-count window locked in step with
/// [`LatencyHistogram`]. Allocated directly on the heap via `Vec::into_boxed_slice`.
pub(crate) struct StatsWindow {
    slots: Box<[StatsWindowSlot]>,
    head: usize,
    len: usize,
    pub(crate) eligible_count: usize,
    sum_known_ns: [u128; KNOWN_STAGES],
    sum_other_ns: u128,
    breach_known_ns: [u128; KNOWN_STAGES],
    pub(crate) cache_summary: FrameCacheSummary,
    alloc_sum_bytes: u128,
    alloc_count: usize,
}

impl StatsWindow {
    pub(crate) fn new() -> Self {
        Self {
            slots: vec![StatsWindowSlot::default(); LATENCY_WINDOW].into_boxed_slice(),
            head: 0,
            len: 0,
            eligible_count: 0,
            sum_known_ns: [0; KNOWN_STAGES],
            sum_other_ns: 0,
            breach_known_ns: [0; KNOWN_STAGES],
            cache_summary: FrameCacheSummary::default(),
            alloc_sum_bytes: 0,
            alloc_count: 0,
        }
    }

    pub(crate) fn push(
        &mut self,
        stages: Option<StageTimes>,
        cache: Option<FrameCacheCounts>,
        input_to_frame: Option<Duration>,
        ui_alloc_bytes: Option<u64>,
        breached: bool,
    ) {
        let cap = self.slots.len();
        let next = StatsWindowSlot { stages, cache, input_to_frame, ui_alloc_bytes, breached };
        if self.len == cap {
            let old = self.slots[self.head];
            self.sub_slot(old);
            self.slots[self.head] = next;
            self.head = (self.head + 1) % cap;
        } else {
            let idx = (self.head + self.len) % cap;
            self.slots[idx] = next;
            self.len += 1;
        }
        self.add_slot(next);
    }

    fn add_slot(&mut self, slot: StatsWindowSlot) {
        if let Some(c) = slot.cache {
            self.cache_summary.memo = self
                .cache_summary
                .memo
                .saturating_add(CacheCounts::new(u64::from(c.memo_hits), u64::from(c.memo_misses)));
            self.cache_summary.paint = self
                .cache_summary
                .paint
                .saturating_add(CacheCounts::new(u64::from(c.paint_hits), u64::from(c.paint_misses)));
        }
        if let Some(bytes) = slot.ui_alloc_bytes {
            self.alloc_sum_bytes = self.alloc_sum_bytes.saturating_add(u128::from(bytes));
            self.alloc_count += 1;
        }
        let Some(times) = slot.stages else { return };
        self.eligible_count += 1;
        for (i, d) in times.known_slice().iter().enumerate() {
            let ns = d.as_nanos();
            self.sum_known_ns[i] = self.sum_known_ns[i].saturating_add(ns);
            if slot.breached {
                self.breach_known_ns[i] = self.breach_known_ns[i].saturating_add(ns);
            }
        }
        self.sum_other_ns = self.sum_other_ns.saturating_add(times.other().as_nanos());
    }

    fn sub_slot(&mut self, slot: StatsWindowSlot) {
        if let Some(c) = slot.cache {
            self.cache_summary.memo = self
                .cache_summary
                .memo
                .saturating_sub(CacheCounts::new(u64::from(c.memo_hits), u64::from(c.memo_misses)));
            self.cache_summary.paint = self
                .cache_summary
                .paint
                .saturating_sub(CacheCounts::new(u64::from(c.paint_hits), u64::from(c.paint_misses)));
        }
        if let Some(bytes) = slot.ui_alloc_bytes {
            self.alloc_sum_bytes = self.alloc_sum_bytes.saturating_sub(u128::from(bytes));
            self.alloc_count = self.alloc_count.saturating_sub(1);
        }
        let Some(times) = slot.stages else { return };
        self.eligible_count = self.eligible_count.saturating_sub(1);
        for (i, d) in times.known_slice().iter().enumerate() {
            let ns = d.as_nanos();
            self.sum_known_ns[i] = self.sum_known_ns[i].saturating_sub(ns);
            if slot.breached {
                self.breach_known_ns[i] = self.breach_known_ns[i].saturating_sub(ns);
            }
        }
        self.sum_other_ns = self.sum_other_ns.saturating_sub(times.other().as_nanos());
    }

    pub(crate) fn mean_alloc_bytes(&self) -> Option<f64> {
        (self.alloc_count > 0).then(|| self.alloc_sum_bytes as f64 / self.alloc_count as f64)
    }

    pub(crate) fn input_to_frame_p95(&self) -> Option<Duration> {
        let cap = self.slots.len();
        let mut vals: Vec<_> = (0..self.len)
            .filter_map(|o| self.slots[(self.head + o) % cap].input_to_frame)
            .collect();
        if vals.is_empty() { return None; }
        vals.sort_unstable();
        Some(vals[Quantile::P95.rank(vals.len()).saturating_sub(1).min(vals.len() - 1)])
    }

    pub(crate) fn mean_stages(&self) -> Option<StageTimes> {
        if self.eligible_count == 0 {
            return None;
        }
        Some(StageTimes::from_mean_nanos(
            &self.sum_known_ns,
            self.sum_other_ns,
            self.eligible_count,
        ))
    }

    pub(crate) fn dominant_breach_stage(&self) -> Option<FrameStage> {
        let mut best: Option<(FrameStage, u128)> = None;
        for (idx, &stage) in ALL_STAGES.iter().enumerate() {
            if matches!(
                stage,
                FrameStage::Redraw
                    | FrameStage::DisplayLink
                    | FrameStage::Acquire
                    | FrameStage::Present
            ) {
                continue;
            }
            let ns = self.breach_known_ns[idx];
            if ns == 0 {
                continue;
            }
            if best.is_none_or(|(_, prev)| ns > prev) {
                best = Some((stage, ns));
            }
        }
        best.map(|(s, _)| s)
    }

    pub(crate) fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
        self.eligible_count = 0;
        self.sum_known_ns = [0; KNOWN_STAGES];
        self.sum_other_ns = 0;
        self.breach_known_ns = [0; KNOWN_STAGES];
        self.cache_summary = FrameCacheSummary::default();
        self.alloc_sum_bytes = 0;
        self.alloc_count = 0;
    }
}
