//! Fixed-capacity circular buffers and the rolling 1,000-frame stage/cache stats window.

use std::time::Duration;

use rune::{FrameCacheCounts, FrameStage};
use rune_perf::live::{CacheCounts, LATENCY_WINDOW, Quantile};

use crate::monitor::FrameCacheSummary;
use crate::stages::{ALL_STAGES, KNOWN_STAGES, StageTimes};

/// Lazily grown bounded circular buffer: allocates zero heap bytes until the first element is
/// pushed, grows geometrically up to `cap`, and wraps in place with zero steady-state allocations
/// once full.
pub(crate) struct Ring<T> {
    items: Vec<T>,
    cap: usize,
    head: usize,
}

impl<T: Copy> Ring<T> {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            items: Vec::new(),
            cap: capacity,
            head: 0,
        }
    }

    pub(crate) fn push(&mut self, value: T) -> bool {
        if self.cap == 0 {
            return false;
        }
        let mut grew = false;
        if self.items.len() < self.cap {
            if self.items.len() == self.items.capacity() {
                let floor = self.cap.min(16);
                let target = self
                    .items
                    .capacity()
                    .saturating_mul(2)
                    .clamp(floor, self.cap);
                let before = self.items.capacity();
                self.items
                    .reserve_exact(target.saturating_sub(self.items.len()));
                grew = self.items.capacity() != before;
            }
            self.items.push(value);
        } else {
            self.items[self.head] = value;
            self.head = (self.head + 1) % self.cap;
        }
        grew
    }

    pub(crate) fn clear(&mut self) {
        self.items.clear();
        self.head = 0;
    }

    pub(crate) fn last(&self) -> Option<&T> {
        let len = self.items.len();
        if len == 0 {
            return None;
        }
        let idx = (self.head + len - 1) % len;
        self.items.get(idx)
    }

    pub(crate) fn last_mut(&mut self) -> Option<&mut T> {
        let len = self.items.len();
        if len == 0 {
            return None;
        }
        let idx = (self.head + len - 1) % len;
        self.items.get_mut(idx)
    }

    pub(crate) fn iter(&self) -> RingIter<'_, T> {
        RingIter {
            ring: self,
            offset: 0,
        }
    }

    /// Pre-reserves the full ring capacity so subsequent visible-frame observations perform zero
    /// heap allocations.
    pub(crate) fn reserve_full(&mut self) {
        if self.items.capacity() < self.cap {
            self.items
                .reserve_exact(self.cap.saturating_sub(self.items.len()));
        }
    }

    #[inline]
    pub(crate) fn retained_bytes(&self) -> usize {
        self.items
            .capacity()
            .saturating_mul(std::mem::size_of::<T>())
    }
}

pub(crate) struct RingIter<'a, T> {
    ring: &'a Ring<T>,
    offset: usize,
}

impl<'a, T> Iterator for RingIter<'a, T> {
    type Item = &'a T;

    fn next(&mut self) -> Option<Self::Item> {
        let len = self.ring.items.len();
        if self.offset >= len {
            return None;
        }
        let idx = (self.ring.head + self.offset) % len;
        self.offset += 1;
        self.ring.items.get(idx)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.ring.items.len().saturating_sub(self.offset);
        (rem, Some(rem))
    }
}

impl<T> ExactSizeIterator for RingIter<'_, T> {}

const NONE_NS: u32 = u32::MAX;
const SLOT_BREACHED: u8 = 1 << 0;
const SLOT_HAS_STAGES: u8 = 1 << 1;
const SLOT_HAS_CACHE: u8 = 1 << 2;
const SLOT_HAS_ALLOC: u8 = 1 << 3;

#[inline]
fn encode_opt_ns(d: Option<Duration>) -> u32 {
    match d {
        Some(d) => d.as_nanos().min(u128::from(NONE_NS - 1)) as u32,
        None => NONE_NS,
    }
}

#[derive(Clone, Copy, Debug)]
struct StatsWindowSlot {
    stages: StageTimes,
    cache: FrameCacheCounts,
    input_to_frame_ns: u32,
    ui_alloc_bytes: u32,
    flags: u8,
}
const _: () = assert!(std::mem::size_of::<StatsWindowSlot>() <= 128);

impl StatsWindowSlot {
    #[inline]
    fn breached(self) -> bool {
        (self.flags & SLOT_BREACHED) != 0
    }
    #[inline]
    fn stages(self) -> Option<StageTimes> {
        ((self.flags & SLOT_HAS_STAGES) != 0).then_some(self.stages)
    }
    #[inline]
    fn cache(self) -> Option<FrameCacheCounts> {
        ((self.flags & SLOT_HAS_CACHE) != 0).then_some(self.cache)
    }
    #[inline]
    fn ui_alloc_bytes(self) -> Option<u64> {
        ((self.flags & SLOT_HAS_ALLOC) != 0).then_some(u64::from(self.ui_alloc_bytes))
    }
}

/// Rolling 1,000-frame stage-attribution and cache-count window locked in step with
/// [`LatencyHistogram`]. Starts with zero heap allocation and grows on demand up to
/// [`LATENCY_WINDOW`] so monitors created while the performance panel is closed pay nothing until
/// frames are observed.
pub(crate) struct StatsWindow {
    slots: Vec<StatsWindowSlot>,
    head: usize,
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
            slots: Vec::new(),
            head: 0,
            eligible_count: 0,
            sum_known_ns: [0; KNOWN_STAGES],
            sum_other_ns: 0,
            breach_known_ns: [0; KNOWN_STAGES],
            cache_summary: FrameCacheSummary::default(),
            alloc_sum_bytes: 0,
            alloc_count: 0,
        }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.slots.len()
    }

    pub(crate) fn push(
        &mut self,
        stages: Option<StageTimes>,
        cache: Option<FrameCacheCounts>,
        input_to_frame: Option<Duration>,
        ui_alloc_bytes: Option<u64>,
        breached: bool,
    ) -> bool {
        let mut flags = 0u8;
        if breached {
            flags |= SLOT_BREACHED;
        }
        let stages = match stages {
            Some(s) => {
                flags |= SLOT_HAS_STAGES;
                s
            }
            None => StageTimes::default(),
        };
        let cache = match cache {
            Some(c) => {
                flags |= SLOT_HAS_CACHE;
                c
            }
            None => FrameCacheCounts::default(),
        };
        let ui_alloc_bytes = match ui_alloc_bytes {
            Some(b) => {
                flags |= SLOT_HAS_ALLOC;
                b.min(u64::from(u32::MAX)) as u32
            }
            None => 0,
        };
        let next = StatsWindowSlot {
            stages,
            cache,
            input_to_frame_ns: encode_opt_ns(input_to_frame),
            ui_alloc_bytes,
            flags,
        };
        let mut grew = false;
        if self.slots.len() < LATENCY_WINDOW {
            if self.slots.len() == self.slots.capacity() {
                let target = self
                    .slots
                    .capacity()
                    .saturating_mul(2)
                    .clamp(16, LATENCY_WINDOW);
                let before = self.slots.capacity();
                self.slots
                    .reserve_exact(target.saturating_sub(self.slots.len()));
                grew = self.slots.capacity() != before;
            }
            self.slots.push(next);
        } else {
            let old = self.slots[self.head];
            self.sub_slot(old);
            self.slots[self.head] = next;
            self.head = (self.head + 1) % LATENCY_WINDOW;
        }
        self.add_slot(next);
        grew
    }

    /// Pre-reserves the full rolling window so visible-frame observations perform zero heap
    /// allocations.
    pub(crate) fn reserve_full(&mut self) {
        if self.slots.capacity() < LATENCY_WINDOW {
            self.slots
                .reserve_exact(LATENCY_WINDOW.saturating_sub(self.slots.len()));
        }
    }

    #[inline]
    pub(crate) fn retained_bytes(&self) -> usize {
        self.slots
            .capacity()
            .saturating_mul(std::mem::size_of::<StatsWindowSlot>())
    }

    fn add_slot(&mut self, slot: StatsWindowSlot) {
        if let Some(c) = slot.cache() {
            self.cache_summary.memo = self.cache_summary.memo.saturating_add(CacheCounts::new(
                u64::from(c.memo_hits),
                u64::from(c.memo_misses),
            ));
            self.cache_summary.paint = self.cache_summary.paint.saturating_add(CacheCounts::new(
                u64::from(c.paint_hits),
                u64::from(c.paint_misses),
            ));
        }
        if let Some(bytes) = slot.ui_alloc_bytes() {
            self.alloc_sum_bytes = self.alloc_sum_bytes.saturating_add(u128::from(bytes));
            self.alloc_count += 1;
        }
        let Some(times) = slot.stages() else { return };
        self.eligible_count += 1;
        for (i, &ns) in times.known_ns().iter().enumerate() {
            let ns = u128::from(ns);
            self.sum_known_ns[i] = self.sum_known_ns[i].saturating_add(ns);
            if slot.breached() {
                self.breach_known_ns[i] = self.breach_known_ns[i].saturating_add(ns);
            }
        }
        self.sum_other_ns = self.sum_other_ns.saturating_add(u128::from(times.other_ns()));
    }

    fn sub_slot(&mut self, slot: StatsWindowSlot) {
        if let Some(c) = slot.cache() {
            self.cache_summary.memo = self.cache_summary.memo.saturating_sub(CacheCounts::new(
                u64::from(c.memo_hits),
                u64::from(c.memo_misses),
            ));
            self.cache_summary.paint = self.cache_summary.paint.saturating_sub(CacheCounts::new(
                u64::from(c.paint_hits),
                u64::from(c.paint_misses),
            ));
        }
        if let Some(bytes) = slot.ui_alloc_bytes() {
            self.alloc_sum_bytes = self.alloc_sum_bytes.saturating_sub(u128::from(bytes));
            self.alloc_count = self.alloc_count.saturating_sub(1);
        }
        let Some(times) = slot.stages() else { return };
        self.eligible_count = self.eligible_count.saturating_sub(1);
        for (i, &ns) in times.known_ns().iter().enumerate() {
            let ns = u128::from(ns);
            self.sum_known_ns[i] = self.sum_known_ns[i].saturating_sub(ns);
            if slot.breached() {
                self.breach_known_ns[i] = self.breach_known_ns[i].saturating_sub(ns);
            }
        }
        self.sum_other_ns = self.sum_other_ns.saturating_sub(u128::from(times.other_ns()));
    }

    pub(crate) fn mean_alloc_bytes(&self) -> Option<f64> {
        (self.alloc_count > 0).then(|| self.alloc_sum_bytes as f64 / self.alloc_count as f64)
    }

    pub(crate) fn input_to_frame_p95(&self) -> Option<Duration> {
        let mut vals = [0u32; LATENCY_WINDOW];
        let mut len = 0usize;
        for slot in &self.slots {
            if slot.input_to_frame_ns != NONE_NS && len < LATENCY_WINDOW {
                vals[len] = slot.input_to_frame_ns;
                len += 1;
            }
        }
        if len == 0 {
            return None;
        }
        let idx = Quantile::P95.rank(len).saturating_sub(1).min(len - 1);
        let (_, &mut p95, _) = vals[..len].select_nth_unstable(idx);
        Some(Duration::from_nanos(u64::from(p95)))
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

    pub(crate) fn add_latest_stage(
        &mut self,
        stage: FrameStage,
        dur: Duration,
        extra_alloc_bytes: Option<u64>,
        now_breached: bool,
    ) {
        let Some(idx) = crate::stages::stage_index(stage) else {
            return;
        };
        let len = self.slots.len();
        if len == 0 {
            return;
        }
        let slot_idx = (self.head + len - 1) % len;
        let slot = &mut self.slots[slot_idx];
        let was_breached = slot.breached();
        let had_stages = (slot.flags & SLOT_HAS_STAGES) != 0;
        let old_ns = if had_stages {
            slot.stages.known_ns()[idx]
        } else {
            slot.flags |= SLOT_HAS_STAGES;
            self.eligible_count += 1;
            0
        };
        slot.stages.add_stage(stage, dur);
        let new_ns = slot.stages.known_ns()[idx];
        let delta = u128::from(new_ns.saturating_sub(old_ns));
        self.sum_known_ns[idx] = self.sum_known_ns[idx].saturating_add(delta);
        if let Some(extra_bytes) = extra_alloc_bytes {
            let had_alloc = (slot.flags & SLOT_HAS_ALLOC) != 0;
            if had_alloc || extra_bytes > 0 {
                let old_bytes = if had_alloc {
                    u64::from(slot.ui_alloc_bytes)
                } else {
                    slot.flags |= SLOT_HAS_ALLOC;
                    self.alloc_count += 1;
                    0
                };
                let new_bytes = old_bytes.saturating_add(extra_bytes).min(u64::from(u32::MAX));
                slot.ui_alloc_bytes = new_bytes as u32;
                self.alloc_sum_bytes = self
                    .alloc_sum_bytes
                    .saturating_add(u128::from(new_bytes.saturating_sub(old_bytes)));
            }
        }
        if !was_breached && now_breached {
            slot.flags |= SLOT_BREACHED;
            for (i, &ns) in slot.stages.known_ns().iter().enumerate() {
                self.breach_known_ns[i] = self.breach_known_ns[i].saturating_add(u128::from(ns));
            }
        } else if was_breached {
            self.breach_known_ns[idx] = self.breach_known_ns[idx].saturating_add(delta);
        }
    }

    pub(crate) fn clear(&mut self) {
        self.slots.clear();
        self.head = 0;
        self.eligible_count = 0;
        self.sum_known_ns = [0; KNOWN_STAGES];
        self.sum_other_ns = 0;
        self.breach_known_ns = [0; KNOWN_STAGES];
        self.cache_summary = FrameCacheSummary::default();
        self.alloc_sum_bytes = 0;
        self.alloc_count = 0;
    }
}
