//! Bounded, time-sliced retirement of evicted and superseded large [`ParagraphLayout`]s.
//!
//! Dropping a settled multi-thousand-paragraph document synchronously inside `end_commit` or
//! `Node::drop` frees thousands of `Rc<BrokenParagraph>` trees (and `munmap`s a large
//! `Vec<Paragraph>`) in one frame. This queue transfers ownership of unpinned large layouts out
//! of the cache or dying node, warms [`BrokenParagraphPool`] from up to `512` tail records when
//! recycling is enabled, and slices the remaining `Paragraph` drops across subsequent frames
//! while maintaining exact, zero-ABA `LAYOUTS_GAUGE` accounting.

use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

use super::pool::{BrokenParagraphPool, RECYCLE_POOL_MAX_BYTES, RECYCLE_POOL_MAX_SLOTS};
use super::tracker::{DetachedWeak, LayoutTracker, LayoutTrackerHandle};
use super::{Cache, LAYOUTS_GAUGE};
use crate::{BrokenParagraph, Paragraph, ParagraphLayout, TextLayout, TextSystem};

/// Unpinned [`ParagraphLayout`]s with at most this many shaped records drop synchronously.
pub(crate) const RETIRE_SYNC_SHAPED_CAP: usize = 256;
/// Number of `Paragraph` drops between `rune_core::time::now()` elapsed checks.
const RETIRE_CLOCK_STRIDE: usize = 16;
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
    /// Container `vec_addr` was already released from `LayoutTracker.active`; inner shaped
    /// `p.layout` pointers remain active-tracked and release incrementally per popped tail record.
    ActivePerParagraph { released_meta: u32 },
    /// Container + inner layouts were tracked as a single `TRACKED_WHOLE_BIT` charge already
    /// removed from `LayoutTracker.active`.
    WholeLease { released_bytes: u32 },
}

enum RetireTrackerMode {
    ActivePerParagraph {
        vec_bytes: usize,
    },
    WholeLease {
        vec_bytes: usize,
        payload_bytes: usize,
        total_records: usize,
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
        matches!(
            self.mode,
            RetireTrackerMode::WholeLease { prune_detached_on_finish: true, .. }
        )
    }

    #[inline]
    fn leased_bytes(&self) -> usize {
        match self.mode {
            RetireTrackerMode::ActivePerParagraph { vec_bytes } => vec_bytes,
            RetireTrackerMode::WholeLease { vec_bytes, payload_bytes, total_records, .. } => {
                let rem = self.paragraphs.len();
                let payload = if rem == 0 || total_records == 0 || payload_bytes == 0 {
                    0
                } else {
                    ((payload_bytes as u64).saturating_mul(rem as u64) / (total_records as u64))
                        as usize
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
        }
    }

    #[inline] pub(super) fn is_empty(&self) -> bool { self.batches.is_empty() }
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
            (Rc::strong_count(&p.layout) > 1)
                .then(|| DetachedWeak::Layout(Rc::downgrade(&p.layout)))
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
        let rem_before = batch.paragraphs.len();
        let mut has_owned_caps = pool.as_deref().is_some_and(BrokenParagraphPool::has_owned_caps);
        let mut scanned = 0usize;
        let mut recycled_bytes = 0usize;
        Self::with_active_tracker(tracker, batch.is_active_per_paragraph(), |mut tr| {
            while scanned < RETIRE_RECYCLE_WARM_SCAN && slots_left > 0 && budget > 0 {
                let Some(p) = batch.paragraphs.pop() else { break };
                scanned += 1;
                if !p.is_shaped() {
                    continue;
                }
                if let Some(tr) = tr.as_deref_mut() {
                    Self::release_active_paragraph(tr, &p);
                }
                if Rc::strong_count(&p.layout) != 1 {
                    continue;
                }
                Self::clear_owned_cap(pool, &mut has_owned_caps, &p.layout);
                let added = BrokenParagraphPool::push_rc_within_budget(pool, p.layout, budget);
                if added > 0 {
                    budget = budget.saturating_sub(added);
                    slots_left -= 1;
                    recycled_bytes = recycled_bytes.saturating_add(added);
                }
            }
        });
        if let RetireTrackerMode::WholeLease { payload_bytes, total_records, .. } = &mut batch.mode {
            let rem_after = batch.paragraphs.len();
            let prop_rem = if rem_before == 0 {
                0
            } else {
                ((*payload_bytes as u64).saturating_mul(rem_after as u64) / (rem_before as u64))
                    as usize
            };
            *payload_bytes = prop_rem.min(payload_bytes.saturating_sub(recycled_bytes));
            *total_records = rem_after;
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
                if !p.is_shaped() {
                    continue;
                }
                if let Some(tr) = tr.as_deref_mut() {
                    Self::release_active_paragraph(tr, &p);
                }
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
            if prune {
                self.tracker.with_mut(LayoutTracker::prune_detached);
            }
            self.sync_lease();
            if recycle && let Some(p) = pool.as_deref_mut() {
                p.sync_gauge();
            }
            return;
        }
        self.queued_records = self.queued_records.saturating_add(batch.paragraphs.len());
        self.batches.push_back(batch);
        self.enforce_backpressure(pool);
        self.sync_lease();
        if recycle && let Some(p) = pool.as_deref_mut() {
            p.sync_gauge();
        }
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
                Self::with_active_tracker(&self.tracker, front.is_active_per_paragraph(), |mut tr| {
                    while popped < excess {
                        let Some(p) = front.paragraphs.pop() else { break };
                        popped += 1;
                        if !p.is_shaped() {
                            continue;
                        }
                        if let Some(tr) = tr.as_deref_mut() {
                            Self::release_active_paragraph(tr, &p);
                        }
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
        if needs_prune {
            self.tracker.with_mut(LayoutTracker::prune_detached);
        }
    }

    /// Pops retired paragraphs within `max_shaped` and `budget`, always making forward progress
    /// (`>= 1` shaped record or completing a deferred large empty `Vec<Paragraph>` `munmap`) even
    /// when `budget == Duration::ZERO`. Returns `true` while retired batches remain queued.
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
        let mut shaped_dropped = 0usize;
        let mut drops_since_clock = 0usize;
        let mut has_owned_caps = pool.as_deref().is_some_and(BrokenParagraphPool::has_owned_caps);
        let mut spent_over_half = false;
        let mut hit_budget = false;
        let mut needs_prune = false;

        loop {
            let Some(front_empty) = self.batches.front().map(|b| b.paragraphs.is_empty()) else {
                break;
            };
            if front_empty {
                let finished = self.batches.pop_front().expect("front batch present");
                needs_prune |= finished.needs_prune_on_finish();
                drop(finished);
                if budget.is_zero() || started.elapsed() >= budget {
                    break;
                }
                continue;
            }
            let mut popped = 0usize;
            let empty_cap = {
                let front = self.batches.front_mut().expect("front batch present");
                Self::with_active_tracker(&self.tracker, front.is_active_per_paragraph(), |mut tr| {
                    while let Some(p) = front.paragraphs.pop() {
                        popped += 1;
                        if p.is_shaped() {
                            if let Some(tr) = tr.as_deref_mut() {
                                Self::release_active_paragraph(tr, &p);
                            }
                            Self::clear_owned_cap(pool, &mut has_owned_caps, &p.layout);
                            shaped_dropped += 1;
                        }
                        drop(p);
                        drops_since_clock += 1;
                        if shaped_dropped >= max_shaped {
                            hit_budget = true;
                            break;
                        }
                        let check_clock = (shaped_dropped >= 1
                            && (budget.is_zero() || drops_since_clock >= RETIRE_CLOCK_STRIDE))
                            || (!budget.is_zero() && drops_since_clock >= RETIRE_CLOCK_STRIDE * 16);
                        if check_clock {
                            drops_since_clock = 0;
                            let elapsed = started.elapsed();
                            if elapsed >= half_budget {
                                spent_over_half = true;
                            }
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
                let defer_unmap = cap >= RETIRE_DEFER_UNMAP_CAP
                    && (spent_over_half || started.elapsed() >= half_budget);
                if defer_unmap {
                    break;
                }
                let finished = self.batches.pop_front().expect("front batch present");
                needs_prune |= finished.needs_prune_on_finish();
                drop(finished);
            }
            if hit_budget {
                break;
            }
        }
        if needs_prune {
            self.tracker.with_mut(LayoutTracker::prune_detached);
        }
        self.sync_lease();
        !self.batches.is_empty()
    }

    /// Synchronously drains all queued retired batches and releases their gauge accounting.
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
        if needs_prune {
            self.tracker.with_mut(LayoutTracker::prune_detached);
        }
        self.lease.set(0);
    }
}

impl Cache<Rc<BrokenParagraph>> {
    #[inline]
    pub(crate) fn has_retired_paragraphs(&self) -> bool {
        self.retired.as_deref().is_some_and(|r| !r.is_empty())
    }

    #[inline]
    pub(crate) fn retired_paragraph_records(&self) -> usize {
        self.retired.as_deref().map_or(0, ParagraphRetireQueue::queued_records)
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
        if queue.is_empty() {
            self.retired = None;
        }
    }

    /// Enqueues a cache-evicted unpinned `ParagraphLayout` whose `vec_addr` was already removed
    /// from `LayoutTracker.active` before unwrapping `Rc<Vec<Paragraph>>` (zero ABA).
    pub(super) fn enqueue_retired_entry(
        &mut self,
        para: Rc<ParagraphLayout>,
        entry_mode: RetiredEntryMode,
        recycle: bool,
    ) {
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
                RetireTrackerMode::WholeLease {
                    vec_bytes,
                    payload_bytes: total.saturating_sub(vec_bytes),
                    total_records: paragraphs.len(),
                    prune_detached_on_finish: false,
                }
            }
        };
        self.enqueue_retired_batch(RetiredBatch { paragraphs, mode }, recycle);
    }

    /// Enqueues a standalone unpinned `ParagraphLayout` (e.g. from `Node::drop`, `last_paragraphs`,
    /// or `exits/retire.rs`), releasing `vec_addr` from `LayoutTracker.detached` / `active` BEFORE
    /// `Rc::try_unwrap(pl.paragraphs)` so address reuse cannot ABA-collide.
    pub(crate) fn retire_standalone_paragraph(&mut self, para: Rc<ParagraphLayout>, recycle: bool) {
        if Rc::strong_count(&para) != 1
            || Rc::strong_count(&para.paragraphs) != 1
            || para.shaped_record_hint() <= RETIRE_SYNC_SHAPED_CAP
        {
            return;
        }
        let vec_addr = Rc::as_ptr(&para.paragraphs).addr();
        let mut released_bytes = 0u32;
        let mut was_detached = false;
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
        let (vec_bytes, payload_bytes) = if released_bytes > 0 {
            let total = released_bytes as usize;
            let vb = raw_vec_bytes.min(total);
            (vb, total.saturating_sub(vb))
        } else if procwatch::gauges_enabled() {
            (raw_vec_bytes, 0)
        } else {
            (0, 0)
        };
        let mode = RetireTrackerMode::WholeLease {
            vec_bytes,
            payload_bytes,
            total_records: paragraphs.len(),
            prune_detached_on_finish: was_detached,
        };
        self.enqueue_retired_batch(RetiredBatch { paragraphs, mode }, recycle);
    }

    /// Enqueues an already-untracked `Vec<Paragraph>` (from `RebreakSource::Owned` or a large
    /// in-place splice) for time-sliced destruction.
    pub(crate) fn enqueue_retired_vec(&mut self, paragraphs: Vec<Paragraph>, recycle: bool) {
        if paragraphs.is_empty() {
            return;
        }
        let vec_bytes = if procwatch::gauges_enabled() {
            paragraphs.capacity().saturating_mul(std::mem::size_of::<Paragraph>())
        } else {
            0
        };
        let mode = RetireTrackerMode::WholeLease {
            vec_bytes,
            payload_bytes: 0,
            total_records: paragraphs.len(),
            prune_detached_on_finish: false,
        };
        self.enqueue_retired_batch(RetiredBatch { paragraphs, mode }, recycle);
    }

    /// Drives one time-sliced retirement step from the host/runtime frame loop.
    pub(crate) fn step_retired_paragraphs(&mut self, budget: Duration) -> bool {
        self.step_retired_paragraphs_capped(usize::MAX, budget)
    }

    /// Deterministic test/internal driver capping the number of shaped records dropped per slice.
    #[cfg(test)]
    pub(crate) fn step_retired_paragraphs_max_shaped(
        &mut self,
        max_shaped: usize,
        budget: Duration,
    ) -> bool {
        self.step_retired_paragraphs_capped(max_shaped, budget)
    }

    fn step_retired_paragraphs_capped(&mut self, max_shaped: usize, budget: Duration) -> bool {
        let Some(queue) = self.retired.as_deref_mut() else {
            return false;
        };
        queue.mark_stepped_in_frame();
        let more = queue.drain_step(&mut self.recycle, max_shaped, budget);
        if !more {
            self.retired = None;
        }
        more
    }

    /// Fallback slice inside `TextSystem::end_commit` for standalone callers that do not drive
    /// `step_retired_paragraphs`; skipped when the frame loop already stepped retirement.
    pub(super) fn step_retired_end_commit_fallback(&mut self) {
        let Some(queue) = self.retired.as_deref_mut() else {
            return;
        };
        if queue.take_stepped_in_frame() {
            return;
        }
        if !queue.drain_step(&mut self.recycle, usize::MAX, RETIRE_ACTIVE_BUDGET) {
            self.retired = None;
        }
    }

    /// Synchronously drains all queued retired batches and releases the queue box (`0 B` heap).
    pub(crate) fn flush_retired(&mut self) {
        if let Some(mut queue) = self.retired.take() {
            queue.flush_all(Some(&mut self.recycle));
        }
    }
}

impl TextSystem {
    /// Whether large evicted or superseded [`ParagraphLayout`]s are awaiting time-sliced drop.
    #[doc(hidden)]
    #[inline]
    pub fn has_retired_paragraphs(&self) -> bool {
        self.layouts.has_retired_paragraphs()
    }

    /// Number of queued `Paragraph` records currently awaiting time-sliced retirement.
    #[doc(hidden)]
    #[inline]
    pub fn retired_paragraph_records(&self) -> usize {
        self.layouts.retired_paragraph_records()
    }

    /// Recycled `BrokenParagraph` pool capacity currently held by this text system.
    #[doc(hidden)]
    #[inline]
    pub fn recycled_layout_bytes(&self) -> usize {
        self.layouts.recycled_bytes()
    }

    /// Retires a dying node's [`TextLayout`], deferring unpinned large [`ParagraphLayout`]s into
    /// the incremental retirement queue instead of stalling `Node::drop`.
    #[doc(hidden)]
    #[inline]
    pub fn retire_text_layout(&mut self, layout: TextLayout) {
        if let TextLayout::Paragraphs(pl) = layout {
            self.retire_paragraph_layout(pl);
        }
    }

    /// Retires a standalone [`Rc<ParagraphLayout>`] incrementally when unpinned and large.
    #[inline]
    pub(crate) fn retire_paragraph_layout(&mut self, layout: Rc<ParagraphLayout>) {
        self.layouts.retire_standalone_paragraph(layout, true);
    }

    /// Steps incremental retirement of queued [`ParagraphLayout`]s for up to `budget`.
    /// Returns `true` while retired batches remain queued.
    #[doc(hidden)]
    #[inline]
    pub fn step_retired_paragraphs(&mut self, budget: Duration) -> bool {
        self.layouts.step_retired_paragraphs(budget)
    }

    /// Synchronously drains all queued retired [`ParagraphLayout`]s (used on idle rest and
    /// critical/unseen memory pressure).
    #[doc(hidden)]
    #[inline]
    pub fn flush_retired_paragraphs(&mut self) {
        self.layouts.flush_retired();
    }
}

#[cfg(test)]
#[path = "retire_tests.rs"]
mod tests;