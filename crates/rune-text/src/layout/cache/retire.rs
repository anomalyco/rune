#![forbid(unsafe_code)]
//! Bounded, time-sliced retirement of evicted and superseded large [`ParagraphLayout`]s.
//!
//! Transfers unpinned large `ParagraphLayout`s (`> 256` shaped records) out of `Cache` or dying
//! nodes, warms [`BrokenParagraphPool`] from up to `512` tail records when recycling is enabled,
//! and slices the remaining `Paragraph` drops across subsequent frames with exact, zero-ABA
//! `LAYOUTS_GAUGE` accounting.

use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use super::pool::{BrokenParagraphPool, RECYCLE_POOL_MAX_BYTES, RECYCLE_POOL_MAX_SLOTS};
use super::tracker::{DetachedWeak, LayoutTracker, LayoutTrackerHandle, layout_heap_bytes};
use super::{Cache, CacheLease, LAYOUTS_GAUGE};
use crate::{
    BrokenParagraph, Paragraph, ParagraphLayout, ShapedParagraph, TextLayout, TextSystem,
};

/// Unpinned [`ParagraphLayout`]s with at most this many shaped records drop synchronously.
pub(crate) const RETIRE_SYNC_SHAPED_CAP: usize = 256;
/// Number of `Paragraph` drops between `rune_core::time::now()` elapsed checks.
pub(super) const RETIRE_CLOCK_STRIDE: usize = 16;
/// Maximum queued retired batches before oldest batches drain synchronously as backpressure.
pub(super) const RETIRE_MAX_BATCHES: usize = 4;
/// Maximum queued `Paragraph` records across all retired batches before oldest batches drain
/// synchronously as backpressure.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(super) const RETIRE_HARD_CAP_RECORDS: usize = 196_608;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(super) const RETIRE_HARD_CAP_RECORDS: usize = 24_576;
/// Per-frame retirement budget during active frames (when `build()` ran).
pub(crate) const RETIRE_ACTIVE_BUDGET: Duration = Duration::from_micros(500);
/// Minimum empty `Vec<Paragraph>` capacity whose final `munmap` / deallocation is deferred to the
/// next slice when at least half of the current slice budget has already been spent.
pub(super) const RETIRE_DEFER_UNMAP_CAP: usize = 16_384;
/// Maximum tail records popped synchronously on enqueue to warm `BrokenParagraphPool`.
const RETIRE_RECYCLE_WARM_SCAN: usize = 512;

/// Tracker transfer mode for a `ParagraphLayout` evicted directly from `Cache<Rc<ParagraphLayout>>`.
pub(super) enum RetiredEntryMode {
    ActivePerParagraph { released_meta: u32 },
    WholeLease { released_bytes: u32 },
}

/// Reusable staging `Vec`s shared across `Cache` eviction passes so `retain_broken` and
/// `evict_with_ghost_dyn` avoid per-commit alloc/free churn. Always cleared before restoration so
/// zero `Arc<ShapedParagraph>` or `Rc<ParagraphLayout>` stays retained past eviction, leased on
/// `rune.text.caches` (`CACHES_GAUGE`), and dropped on `clear()` / `IdleRest` / `ColdTrim`.
#[derive(Default)]
pub(super) struct EvictScratch {
    pub(super) shared_evicted: Vec<(Arc<ShapedParagraph>, u32, u64)>,
    pub(super) evicted: Vec<Rc<ParagraphLayout>>,
    pub(super) to_retire: Vec<(Rc<ParagraphLayout>, RetiredEntryMode)>,
    lease: CacheLease,
}

impl EvictScratch {
    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        size_of::<Self>()
            .saturating_add(
                self.shared_evicted
                    .capacity()
                    .saturating_mul(size_of::<(Arc<ShapedParagraph>, u32, u64)>()),
            )
            .saturating_add(
                self.evicted.capacity().saturating_mul(size_of::<Rc<ParagraphLayout>>()),
            )
            .saturating_add(
                self.to_retire
                    .capacity()
                    .saturating_mul(size_of::<(Rc<ParagraphLayout>, RetiredEntryMode)>()),
            )
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.lease.set(self.heap_bytes());
        }
    }

    #[inline]
    fn shrink_to(&mut self, cap: usize) {
        fn shrink<T>(v: &mut Vec<T>, cap: usize) {
            v.clear();
            if v.capacity() > cap {
                v.shrink_to(cap);
            }
        }
        shrink(&mut self.shared_evicted, cap);
        shrink(&mut self.evicted, cap);
        shrink(&mut self.to_retire, cap);
        self.sync_gauge();
    }
}

impl<T> Cache<T> {
    #[inline]
    pub(super) fn restore_evict_scratch(&mut self, mut s: Box<EvictScratch>) {
        s.shared_evicted.clear();
        s.evicted.clear();
        s.to_retire.clear();
        s.sync_gauge();
        self.evict_scratch = Some(s);
    }

    #[inline]
    pub(super) fn trim_evict_scratch(&mut self, cap: usize) {
        if cap == 0 {
            self.evict_scratch = None;
        } else if let Some(s) = self.evict_scratch.as_deref_mut() {
            s.shrink_to(cap);
        }
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn evict_scratch_bytes(&self) -> usize {
        self.evict_scratch.as_deref().map_or(0, EvictScratch::heap_bytes)
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn evict_scratch_gauge_bytes(&self) -> usize {
        self.evict_scratch.as_deref().map_or(0, |s| s.lease.bytes())
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn evict_scratch_len(&self) -> usize {
        self.evict_scratch.as_deref().map_or(0, |s| {
            s.shared_evicted.len() + s.evicted.len() + s.to_retire.len()
        })
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn evict_scratch_max_cap(&self) -> usize {
        self.evict_scratch.as_deref().map_or(0, |s| {
            s.shared_evicted.capacity().max(s.evicted.capacity()).max(s.to_retire.capacity())
        })
    }
}

enum RetireTrackerMode {
    ActivePerParagraph { vec_bytes: usize },
    WholeLease {
        vec_bytes: usize,
        payload_bytes: usize,
        total_shaped: usize,
        remaining_shaped: usize,
        prune_detached_on_finish: bool,
    },
}

struct RetiredBatch {
    paragraphs: Vec<Paragraph>,
    mode: RetireTrackerMode,
}

impl RetiredBatch {
    #[inline]
    fn is_active_per_paragraph(&self) -> bool {
        matches!(self.mode, RetireTrackerMode::ActivePerParagraph { .. })
    }

    #[inline]
    fn needs_prune_on_finish(&self) -> bool {
        matches!(self.mode, RetireTrackerMode::WholeLease { prune_detached_on_finish: true, .. })
    }

    #[inline]
    fn note_shaped_popped(&mut self) {
        if let RetireTrackerMode::WholeLease { remaining_shaped, .. } = &mut self.mode {
            *remaining_shaped = remaining_shaped.saturating_sub(1);
        }
    }

    #[inline]
    fn leased_bytes(&self) -> usize {
        match self.mode {
            RetireTrackerMode::ActivePerParagraph { vec_bytes } => vec_bytes,
            RetireTrackerMode::WholeLease {
                vec_bytes, payload_bytes, total_shaped, remaining_shaped, ..
            } => {
                let payload = if self.paragraphs.is_empty()
                    || total_shaped == 0
                    || remaining_shaped == 0
                    || payload_bytes == 0
                {
                    0
                } else {
                    ((payload_bytes as u64).saturating_mul(remaining_shaped as u64)
                        / (total_shaped as u64)) as usize
                };
                vec_bytes.saturating_add(payload)
            }
        }
    }
}

/// Queue of evicted/superseded `Vec<Paragraph>` batches awaiting time-sliced destruction.
pub(super) struct ParagraphRetireQueue {
    batches: VecDeque<RetiredBatch>,
    queued_records: usize,
    lease: procwatch::Lease,
    tracker: LayoutTrackerHandle,
    stepped_in_frame: bool,
    frame_slices: u32,
    fallback_slices: u32,
}

impl Drop for ParagraphRetireQueue {
    fn drop(&mut self) {
        self.flush_all(None);
    }
}

impl ParagraphRetireQueue {
    fn new(tracker: LayoutTrackerHandle) -> Self {
        Self {
            batches: VecDeque::new(),
            queued_records: 0,
            lease: procwatch::Lease::empty(&LAYOUTS_GAUGE),
            tracker,
            stepped_in_frame: false,
            frame_slices: 0,
            fallback_slices: 0,
        }
    }

    #[inline] pub(super) fn is_empty(&self) -> bool { self.batches.is_empty() }
    #[inline] pub(super) fn slice_counts(&self) -> (u32, u32) { (self.frame_slices, self.fallback_slices) }
    #[inline] pub(super) fn queued_records(&self) -> usize { self.queued_records }
    #[inline] pub(super) fn mark_stepped_in_frame(&mut self) { self.stepped_in_frame = true; }
    #[inline] pub(super) fn take_stepped_in_frame(&mut self) -> bool {
        std::mem::replace(&mut self.stepped_in_frame, false)
    }
    #[cfg(test)] #[inline] pub(super) fn batch_count(&self) -> usize { self.batches.len() }
    #[cfg(test)] #[inline] pub(super) fn gauge_bytes(&self) -> usize { self.lease.bytes() }
    #[cfg(test)] #[inline] pub(super) fn front_len_and_cap(&self) -> Option<(usize, usize)> {
        self.batches.front().map(|b| (b.paragraphs.len(), b.paragraphs.capacity()))
    }

    #[inline]
    fn sync_lease(&mut self) {
        let total: usize = self.batches.iter().map(RetiredBatch::leased_bytes).sum();
        self.lease.set(total);
    }

    #[inline]
    fn with_active_tracker(
        tracker: &LayoutTrackerHandle,
        is_active: bool,
        f: impl FnOnce(Option<&mut LayoutTracker>),
    ) {
        if is_active && procwatch::gauges_enabled() && tracker.0.is_some() {
            tracker.with_mut(|tr| f(Some(tr)));
        } else {
            f(None);
        }
    }

    #[inline]
    fn release_active_paragraph(tr: &mut LayoutTracker, p: &Paragraph) {
        let addr = Rc::as_ptr(&p.layout).addr();
        tr.release_ptr(addr, || {
            (Rc::strong_count(&p.layout) > 1).then(|| DetachedWeak::Layout(Rc::downgrade(&p.layout)))
        });
    }

    #[inline]
    fn clear_owned_cap(
        pool: &mut Option<Box<BrokenParagraphPool>>,
        has_owned_caps: &mut bool,
        rc: &Rc<BrokenParagraph>,
    ) {
        if *has_owned_caps && Rc::strong_count(rc) == 1 {
            let _ = BrokenParagraphPool::take_owned_cap(pool, rc);
            *has_owned_caps = pool.as_deref().is_some_and(BrokenParagraphPool::has_owned_caps);
        }
    }

    /// Computes deduplicated Stage-1 + Stage-2 heap bytes and shaped record count for an
    /// untracked `Vec<Paragraph>` (skipping layouts already accounted in `LayoutTracker`).
    fn untracked_payload_stats(
        tracker: &LayoutTrackerHandle,
        paragraphs: &[Paragraph],
    ) -> (usize, usize) {
        if !procwatch::gauges_enabled() {
            return (0, 0);
        }
        let (mut total_bytes, mut shaped_count) = (0usize, 0usize);
        let (mut seen_buf, mut seen_len) = ([0usize; 4], 0usize);
        let mut seen_overflow: Option<rune_core::fx::FxHashSet<usize>> = None;
        let mut scan = |tr: Option<&LayoutTracker>| {
            for p in paragraphs {
                if !p.is_shaped() {
                    continue;
                }
                shaped_count += 1;
                if Rc::strong_count(&p.layout) > 1 {
                    let addr = Rc::as_ptr(&p.layout).addr();
                    if tr.is_some_and(|t| t.is_tracked(addr)) || seen_buf[..seen_len].contains(&addr) {
                        continue;
                    }
                    if seen_len < seen_buf.len() {
                        seen_buf[seen_len] = addr;
                        seen_len += 1;
                    } else if !seen_overflow
                        .get_or_insert_with(rune_core::fx::FxHashSet::default)
                        .insert(addr)
                    {
                        continue;
                    }
                }
                total_bytes = total_bytes.saturating_add(layout_heap_bytes(&p.layout));
            }
        };
        if let Some(rc) = &tracker.0 { scan(Some(&rc.borrow())); } else { scan(None); }
        (total_bytes, shaped_count)
    }

    fn warm_recycle_tail(
        tracker: &LayoutTrackerHandle,
        batch: &mut RetiredBatch,
        pool: &mut Option<Box<BrokenParagraphPool>>,
    ) {
        let (pool_slots, pool_bytes) = pool.as_deref().map_or((0, 0), |p| (p.len_slots(), p.bytes()));
        let mut slots_left = RECYCLE_POOL_MAX_SLOTS.saturating_sub(pool_slots);
        let mut budget = RECYCLE_POOL_MAX_BYTES.saturating_sub(pool_bytes);
        if slots_left == 0 || budget == 0 || batch.paragraphs.is_empty() {
            return;
        }
        let mut has_owned_caps = pool.as_deref().is_some_and(BrokenParagraphPool::has_owned_caps);
        let (mut scanned, mut shaped_popped, mut recycled_bytes) = (0usize, 0usize, 0usize);
        Self::with_active_tracker(tracker, batch.is_active_per_paragraph(), |mut tr| {
            while scanned < RETIRE_RECYCLE_WARM_SCAN && slots_left > 0 && budget > 0 {
                let Some(p) = batch.paragraphs.pop() else { break };
                scanned += 1;
                if !p.is_shaped() { continue; }
                shaped_popped += 1;
                if let Some(tr) = tr.as_deref_mut() { Self::release_active_paragraph(tr, &p); }
                if Rc::strong_count(&p.layout) != 1 { continue; }
                Self::clear_owned_cap(pool, &mut has_owned_caps, &p.layout);
                let added = BrokenParagraphPool::push_rc_within_budget(pool, p.layout, budget);
                if added > 0 {
                    budget = budget.saturating_sub(added);
                    slots_left = RECYCLE_POOL_MAX_SLOTS
                        .saturating_sub(pool.as_deref().map_or(0, BrokenParagraphPool::len_slots));
                    recycled_bytes = recycled_bytes.saturating_add(added);
                }
            }
        });
        if let RetireTrackerMode::WholeLease {
            payload_bytes, total_shaped, remaining_shaped, ..
        } = &mut batch.mode
        {
            let after_rem = remaining_shaped.saturating_sub(shaped_popped);
            let prop_rem = if *total_shaped == 0 || after_rem == 0 {
                0
            } else {
                ((*payload_bytes as u64).saturating_mul(after_rem as u64) / (*total_shaped as u64))
                    as usize
            };
            *payload_bytes = prop_rem.min(payload_bytes.saturating_sub(recycled_bytes));
            *total_shaped = after_rem;
            *remaining_shaped = after_rem;
        }
    }

    fn drain_batch_sync(
        tracker: &LayoutTrackerHandle,
        mut batch: RetiredBatch,
        mut pool: Option<&mut Option<Box<BrokenParagraphPool>>>,
    ) -> bool {
        let prune = batch.needs_prune_on_finish();
        let mut has_owned_caps = pool
            .as_deref()
            .and_then(|p| p.as_deref())
            .is_some_and(BrokenParagraphPool::has_owned_caps);
        Self::with_active_tracker(tracker, batch.is_active_per_paragraph(), |mut tr| {
            while let Some(p) = batch.paragraphs.pop() {
                if !p.is_shaped() { continue; }
                if let Some(tr) = tr.as_deref_mut() { Self::release_active_paragraph(tr, &p); }
                if let Some(p_pool) = pool.as_deref_mut() {
                    Self::clear_owned_cap(p_pool, &mut has_owned_caps, &p.layout);
                }
            }
        });
        drop(batch);
        prune
    }

    fn enqueue_batch(
        &mut self,
        mut batch: RetiredBatch,
        pool: &mut Option<Box<BrokenParagraphPool>>,
        recycle: bool,
    ) {
        if recycle {
            Self::warm_recycle_tail(&self.tracker, &mut batch, pool);
        }
        if batch.paragraphs.is_empty() {
            let prune = batch.needs_prune_on_finish();
            drop(batch);
            if prune { self.tracker.with_mut(LayoutTracker::prune_detached); }
            self.sync_lease();
            if recycle && let Some(p) = pool.as_deref_mut() { p.sync_gauge(); }
            return;
        }
        self.queued_records = self.queued_records.saturating_add(batch.paragraphs.len());
        self.batches.push_back(batch);
        self.enforce_backpressure(pool);
        self.sync_lease();
        if recycle && let Some(p) = pool.as_deref_mut() { p.sync_gauge(); }
    }

    fn enforce_backpressure(&mut self, pool: &mut Option<Box<BrokenParagraphPool>>) {
        let mut needs_prune = false;
        while self.batches.len() > RETIRE_MAX_BATCHES {
            let Some(oldest) = self.batches.pop_front() else { break };
            self.queued_records = self.queued_records.saturating_sub(oldest.paragraphs.len());
            needs_prune |= Self::drain_batch_sync(&self.tracker, oldest, Some(pool));
        }
        while self.queued_records > RETIRE_HARD_CAP_RECORDS {
            let Some(front_len) = self.batches.front().map(|b| b.paragraphs.len()) else {
                self.queued_records = 0;
                break;
            };
            let excess = self.queued_records - RETIRE_HARD_CAP_RECORDS;
            if front_len <= excess {
                let oldest = self.batches.pop_front().expect("front batch present");
                self.queued_records = self.queued_records.saturating_sub(oldest.paragraphs.len());
                needs_prune |= Self::drain_batch_sync(&self.tracker, oldest, Some(pool));
                continue;
            }
            let mut has_owned_caps = pool.as_deref().is_some_and(BrokenParagraphPool::has_owned_caps);
            let mut popped = 0usize;
            let front_emptied = {
                let front = self.batches.front_mut().expect("front batch present");
                let is_active = front.is_active_per_paragraph();
                Self::with_active_tracker(&self.tracker, is_active, |mut tr| {
                    while popped < excess {
                        let Some(p) = front.paragraphs.pop() else { break };
                        popped += 1;
                        if !p.is_shaped() { continue; }
                        front.note_shaped_popped();
                        if let Some(tr) = tr.as_deref_mut() { Self::release_active_paragraph(tr, &p); }
                        Self::clear_owned_cap(pool, &mut has_owned_caps, &p.layout);
                    }
                });
                front.paragraphs.is_empty()
            };
            self.queued_records = self.queued_records.saturating_sub(popped);
            if front_emptied {
                let oldest = self.batches.pop_front().expect("front batch present");
                needs_prune |= oldest.needs_prune_on_finish();
                drop(oldest);
            }
        }
        if needs_prune { self.tracker.with_mut(LayoutTracker::prune_detached); }
    }

    /// Pops retired paragraphs within `max_shaped` and `budget`, always making bounded forward
    /// progress (at least 1 shaped record, `RETIRE_CLOCK_STRIDE` unshaped records, or completing
    /// a deferred large empty `Vec<Paragraph>` `munmap`) even when `budget == Duration::ZERO`.
    pub(super) fn drain_step(
        &mut self,
        pool: &mut Option<Box<BrokenParagraphPool>>,
        max_shaped: usize,
        budget: Duration,
    ) -> bool {
        if self.batches.is_empty() {
            self.sync_lease();
            return false;
        }
        let started = rune_core::time::now();
        let half_budget = budget / 2;
        let (mut shaped_dropped, mut drops_since_clock) = (0usize, 0usize);
        let mut has_owned_caps = pool.as_deref().is_some_and(BrokenParagraphPool::has_owned_caps);
        let (mut spent_over_half, mut hit_budget, mut needs_prune) = (false, false, false);

        while let Some(front_empty) = self.batches.front().map(|b| b.paragraphs.is_empty()) {
            if front_empty {
                let finished = self.batches.pop_front().expect("front batch present");
                needs_prune |= finished.needs_prune_on_finish();
                drop(finished);
                if budget.is_zero() || started.elapsed() >= budget { break; }
                continue;
            }
            let mut popped = 0usize;
            let empty_cap = {
                let front = self.batches.front_mut().expect("front batch present");
                let is_active = front.is_active_per_paragraph();
                Self::with_active_tracker(&self.tracker, is_active, |mut tr| {
                    while let Some(p) = front.paragraphs.pop() {
                        popped += 1;
                        if p.is_shaped() {
                            front.note_shaped_popped();
                            if let Some(tr) = tr.as_deref_mut() { Self::release_active_paragraph(tr, &p); }
                            Self::clear_owned_cap(pool, &mut has_owned_caps, &p.layout);
                            shaped_dropped += 1;
                        }
                        drop(p);
                        drops_since_clock += 1;
                        if shaped_dropped >= max_shaped {
                            hit_budget = true;
                            break;
                        }
                        if drops_since_clock >= RETIRE_CLOCK_STRIDE
                            || (budget.is_zero() && shaped_dropped >= 1)
                        {
                            drops_since_clock = 0;
                            let elapsed = started.elapsed();
                            if elapsed >= half_budget { spent_over_half = true; }
                            if elapsed >= budget {
                                hit_budget = true;
                                break;
                            }
                        }
                    }
                });
                if front.paragraphs.is_empty() { Some(front.paragraphs.capacity()) } else { None }
            };
            self.queued_records = self.queued_records.saturating_sub(popped);
            if let Some(cap) = empty_cap {
                if cap >= RETIRE_DEFER_UNMAP_CAP && (spent_over_half || started.elapsed() >= half_budget) {
                    break;
                }
                let finished = self.batches.pop_front().expect("front batch present");
                needs_prune |= finished.needs_prune_on_finish();
                drop(finished);
            }
            if hit_budget { break; }
        }
        if needs_prune { self.tracker.with_mut(LayoutTracker::prune_detached); }
        self.sync_lease();
        !self.batches.is_empty()
    }

    pub(super) fn flush_all(&mut self, mut pool: Option<&mut Option<Box<BrokenParagraphPool>>>) {
        if self.batches.is_empty() {
            self.queued_records = 0;
            self.lease.set(0);
            return;
        }
        let mut needs_prune = false;
        while let Some(batch) = self.batches.pop_front() {
            needs_prune |= Self::drain_batch_sync(&self.tracker, batch, pool.as_deref_mut());
        }
        self.queued_records = 0;
        if needs_prune { self.tracker.with_mut(LayoutTracker::prune_detached); }
        self.lease.set(0);
    }
}

impl Cache<Rc<BrokenParagraph>> {
    #[inline]
    pub(crate) fn begin_runtime_frame(&mut self) {
        self.in_runtime_frame = true;
        self.retired_stepped_in_frame = false;
    }

    #[inline]
    pub(crate) fn end_runtime_frame(&mut self) {
        self.in_runtime_frame = false;
        self.retired_stepped_in_frame = false;
    }

    #[inline]
    pub(crate) fn has_retired_paragraphs(&self) -> bool {
        self.retired.as_deref().is_some_and(|r| !r.is_empty())
    }

    #[inline]
    pub(crate) fn retired_paragraph_records(&self) -> usize {
        self.retired.as_deref().map_or(0, ParagraphRetireQueue::queued_records)
    }

    #[inline]
    pub(crate) fn retired_slice_counts(&self) -> (u32, u32) {
        self.retired.as_deref().map_or((0, 0), ParagraphRetireQueue::slice_counts)
    }

    #[cfg(test)] #[inline]
    pub(crate) fn retired_batch_count(&self) -> usize {
        self.retired.as_deref().map_or(0, ParagraphRetireQueue::batch_count)
    }

    #[cfg(test)] #[inline]
    pub(crate) fn retired_gauge_bytes(&self) -> usize {
        self.retired.as_deref().map_or(0, ParagraphRetireQueue::gauge_bytes)
    }

    #[cfg(test)] #[inline]
    pub(crate) fn retired_front_len_and_cap(&self) -> Option<(usize, usize)> {
        self.retired.as_deref().and_then(ParagraphRetireQueue::front_len_and_cap)
    }

    fn enqueue_retired_batch(&mut self, batch: RetiredBatch, recycle: bool) {
        let tracker = self.tracker.clone();
        let queue = self
            .retired
            .get_or_insert_with(|| Box::new(ParagraphRetireQueue::new(tracker)));
        queue.enqueue_batch(batch, &mut self.recycle, recycle);
        if queue.is_empty() { self.retired = None; }
    }

    /// Enqueues a cache-evicted unpinned `ParagraphLayout` whose `vec_addr` was already removed
    /// from `LayoutTracker.active` before unwrapping `Rc<Vec<Paragraph>>` (zero ABA).
    pub(super) fn enqueue_retired_entry(
        &mut self,
        para: Rc<ParagraphLayout>,
        entry_mode: RetiredEntryMode,
        recycle: bool,
    ) {
        let shaped_hint = para.shaped_record_hint();
        let Ok(pl) = Rc::try_unwrap(para) else { return };
        let Ok(paragraphs) = Rc::try_unwrap(pl.paragraphs) else { return };
        let raw_vec_bytes = paragraphs.capacity().saturating_mul(std::mem::size_of::<Paragraph>());
        let mode = match entry_mode {
            RetiredEntryMode::ActivePerParagraph { released_meta } => {
                RetireTrackerMode::ActivePerParagraph {
                    vec_bytes: raw_vec_bytes.min(released_meta as usize),
                }
            }
            RetiredEntryMode::WholeLease { released_bytes } => {
                let total = released_bytes as usize;
                let vec_bytes = raw_vec_bytes.min(total);
                let total_shaped = shaped_hint.min(paragraphs.len());
                RetireTrackerMode::WholeLease {
                    vec_bytes,
                    payload_bytes: total.saturating_sub(vec_bytes),
                    total_shaped,
                    remaining_shaped: total_shaped,
                    prune_detached_on_finish: false,
                }
            }
        };
        self.enqueue_retired_batch(RetiredBatch { paragraphs, mode }, recycle);
    }

    /// Enqueues a standalone unpinned `ParagraphLayout`, releasing `vec_addr` from
    /// `LayoutTracker.detached` / `active` BEFORE `Rc::try_unwrap(pl.paragraphs)` (zero ABA).
    pub(crate) fn retire_standalone_paragraph(&mut self, para: Rc<ParagraphLayout>, recycle: bool) {
        let shaped_hint = para.shaped_record_hint();
        if Rc::strong_count(&para) != 1
            || Rc::strong_count(&para.paragraphs) != 1
            || shaped_hint <= RETIRE_SYNC_SHAPED_CAP
        {
            return;
        }
        let vec_addr = Rc::as_ptr(&para.paragraphs).addr();
        let (mut released_bytes, mut was_detached) = (0u32, false);
        if procwatch::gauges_enabled() {
            self.tracker.with_mut(|tr| {
                if let Some(cost) = tr.take_detached_paragraph(vec_addr) {
                    released_bytes = cost;
                    was_detached = true;
                } else {
                    released_bytes = tr.release_active_for_retire(vec_addr);
                }
            });
        }
        let Ok(pl) = Rc::try_unwrap(para) else { return };
        let Ok(paragraphs) = Rc::try_unwrap(pl.paragraphs) else { return };
        let raw_vec_bytes = paragraphs.capacity().saturating_mul(std::mem::size_of::<Paragraph>());
        let (vec_bytes, payload_bytes, total_shaped) = if released_bytes > 0 {
            let total = released_bytes as usize;
            let vb = raw_vec_bytes.min(total);
            (vb, total.saturating_sub(vb), shaped_hint.min(paragraphs.len()))
        } else if procwatch::gauges_enabled() {
            let (pb, sc) = ParagraphRetireQueue::untracked_payload_stats(&self.tracker, &paragraphs);
            (raw_vec_bytes, pb, sc)
        } else {
            (0, 0, 0)
        };
        let mode = RetireTrackerMode::WholeLease {
            vec_bytes,
            payload_bytes,
            total_shaped,
            remaining_shaped: total_shaped,
            prune_detached_on_finish: was_detached,
        };
        self.enqueue_retired_batch(RetiredBatch { paragraphs, mode }, recycle);
    }

    /// Enqueues an untracked `Vec<Paragraph>` (from `RebreakSource::Owned` or a large in-place
    /// splice), charging both its `Vec<Paragraph>` buffer and its unique untracked shaped
    /// `BrokenParagraph` payload bytes onto `LAYOUTS_GAUGE`.
    pub(crate) fn enqueue_retired_vec(&mut self, paragraphs: Vec<Paragraph>, recycle: bool) {
        if paragraphs.is_empty() { return; }
        let (vec_bytes, payload_bytes, total_shaped) = if procwatch::gauges_enabled() {
            let vb = paragraphs.capacity().saturating_mul(std::mem::size_of::<Paragraph>());
            let (pb, sc) = ParagraphRetireQueue::untracked_payload_stats(&self.tracker, &paragraphs);
            (vb, pb, sc)
        } else {
            (0, 0, 0)
        };
        let mode = RetireTrackerMode::WholeLease {
            vec_bytes,
            payload_bytes,
            total_shaped,
            remaining_shaped: total_shaped,
            prune_detached_on_finish: false,
        };
        self.enqueue_retired_batch(RetiredBatch { paragraphs, mode }, recycle);
    }

    /// Drives one time-sliced retirement step, enforcing at most one slice per outer `Runtime::frame`.
    pub(crate) fn step_retired_paragraphs(&mut self, budget: Duration) -> bool {
        if self.in_runtime_frame && self.retired_stepped_in_frame {
            return self.has_retired_paragraphs();
        }
        if self.in_runtime_frame {
            self.retired_stepped_in_frame = true;
        }
        self.step_retired_paragraphs_capped(usize::MAX, budget)
    }

    #[cfg(test)]
    pub(crate) fn step_retired_paragraphs_max_shaped(
        &mut self,
        max_shaped: usize,
        budget: Duration,
    ) -> bool {
        self.step_retired_paragraphs_capped(max_shaped, budget)
    }

    fn step_retired_paragraphs_capped(&mut self, max_shaped: usize, budget: Duration) -> bool {
        let Some(queue) = self.retired.as_deref_mut() else { return false };
        queue.mark_stepped_in_frame();
        queue.frame_slices = queue.frame_slices.saturating_add(1);
        let more = queue.drain_step(&mut self.recycle, max_shaped, budget);
        if !more { self.retired = None; }
        more
    }

    /// Fallback slice inside `TextSystem::end_commit` for standalone callers; skipped during an
    /// active outer `Runtime::frame` or when the caller already stepped retirement.
    pub(super) fn step_retired_end_commit_fallback(&mut self) {
        if self.in_runtime_frame { return; }
        let Some(queue) = self.retired.as_deref_mut() else { return };
        if queue.take_stepped_in_frame() { return; }
        queue.fallback_slices = queue.fallback_slices.saturating_add(1);
        if !queue.drain_step(&mut self.recycle, usize::MAX, RETIRE_ACTIVE_BUDGET) {
            self.retired = None;
        }
    }

    pub(crate) fn flush_retired(&mut self) {
        if let Some(mut queue) = self.retired.take() {
            queue.flush_all(Some(&mut self.recycle));
        }
    }
}

impl TextSystem {
    /// Marks the start of an outer `Runtime::frame` so `end_commit` skips its standalone fallback
    /// slice and retirement runs at most once per outer frame.
    #[doc(hidden)] #[inline]
    pub fn begin_runtime_frame(&mut self) { self.layouts.begin_runtime_frame(); }

    /// Marks the end of an outer `Runtime::frame`.
    #[doc(hidden)] #[inline]
    pub fn end_runtime_frame(&mut self) {
        if self.font_state.fallbacks.async_load.has_unresolved_pending() {
            rune_core::marks::text_missed();
        }
        self.layouts.end_runtime_frame();
    }

    /// Whether large evicted or superseded [`ParagraphLayout`]s are awaiting time-sliced drop.
    #[doc(hidden)] #[inline]
    pub fn has_retired_paragraphs(&self) -> bool { self.layouts.has_retired_paragraphs() }

    /// Number of queued `Paragraph` records currently awaiting time-sliced retirement.
    #[doc(hidden)] #[inline]
    pub fn retired_paragraph_records(&self) -> usize { self.layouts.retired_paragraph_records() }

    /// Count of `(frame_slices, fallback_slices)` executed on the active retirement queue.
    #[doc(hidden)] #[inline]
    pub fn retired_slice_counts(&self) -> (u32, u32) { self.layouts.retired_slice_counts() }

    /// Recycled `BrokenParagraph` pool capacity currently held by this text system.
    #[doc(hidden)] #[inline]
    pub fn recycled_layout_bytes(&self) -> usize { self.layouts.recycled_bytes() }

    /// Retires a dying node's [`TextLayout`], deferring unpinned large [`ParagraphLayout`]s.
    #[doc(hidden)] #[inline]
    pub fn retire_text_layout(&mut self, layout: TextLayout) {
        if let TextLayout::Paragraphs(pl) = layout { self.retire_paragraph_layout(pl); }
    }

    #[inline]
    pub(crate) fn retire_paragraph_layout(&mut self, layout: Rc<ParagraphLayout>) {
        self.layouts.retire_standalone_paragraph(layout, true);
    }

    /// Steps incremental retirement of queued [`ParagraphLayout`]s for up to `budget`.
    #[doc(hidden)] #[inline]
    pub fn step_retired_paragraphs(&mut self, budget: Duration) -> bool {
        self.layouts.step_retired_paragraphs(budget)
    }

    /// Synchronously drains all queued retired [`ParagraphLayout`]s.
    #[doc(hidden)] #[inline]
    pub fn flush_retired_paragraphs(&mut self) { self.layouts.flush_retired(); }
}

#[cfg(test)]
#[path = "retire_tests.rs"]
mod tests;