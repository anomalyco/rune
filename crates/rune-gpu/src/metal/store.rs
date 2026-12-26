//! A buffer's shared storage, written straight from the CPU. While a recorded or running
//! command buffer still uses the storage, a write swaps in a spare brought up to date, so what
//! was recorded reads the old bytes and what is recorded next reads the new: a small ring per
//! written buffer, as deep as the frames in flight.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rune_core::sync::{Mutex, MutexGuard};

use super::Shared;
use super::resource::BufferRaw;

/// Spares a written buffer keeps: one per frame the GPU may still be reading.
const SPARES: usize = 2;
/// Written ranges remembered, to bring a spare up to date by copying only what it misses.
pub(super) const LOG: usize = 256;
/// Idle duration without a swap before idle spares are released back to Metal.
pub(super) const SPARE_IDLE_COOLDOWN: Duration = Duration::from_millis(500);

/// Swaps made in the process. A pass that sees it change rebinds its buffers' current storage.
pub(super) static SWAPS: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub(crate) struct Store {
    slots: Mutex<Slots>,
    /// The GPU writes this buffer (a copy into it, a writable storage binding, a staged queue
    /// write), so its storage is never swapped: a copy of the rest would miss what is in flight.
    pinned: AtomicBool,
    destroyed: AtomicBool,
    /// Every storage's size, which never changes.
    size: u64,
}

#[derive(Debug)]
struct Slots {
    /// `None` when the initial Metal buffer allocation failed inside an error scope.
    current: Option<Arc<BufferRaw>>,
    /// Writes made so far, which numbers them.
    writes: u64,
    /// The latest writes' numbers and ranges.
    log: VecDeque<(u64, Range<u64>)>,
    /// Earlier storage, and how many writes it holds.
    spares: VecDeque<(Arc<BufferRaw>, u64)>,
    /// Last time a storage swap pushed into `spares`, for idle cooldown trimming.
    last_swap: Option<Instant>,
    /// Whether this store is currently registered in `Shared::spare_stores`.
    registered: bool,
    swaps: u64,
    /// Bytes swaps copied forward, for tests.
    #[cfg(test)]
    copied: u64,
}

/// Whether anything besides the store holds `raw`: a command buffer's keep list, recorded or
/// running, holds what it uses until it completes.
fn idle(raw: &Arc<BufferRaw>) -> bool { Arc::strong_count(raw) == 1 }

impl Slots {
    fn record_write(&mut self, range: Range<u64>) {
        self.writes += 1;
        if self.log.len() == LOG { self.log.pop_front(); }
        self.log.push_back((self.writes, range));
    }

    fn write(&mut self, offset: u64, data: &[u8]) {
        let Some(current) = &self.current else { return };
        current.write(offset, data);
        self.record_write(offset..offset + data.len() as u64);
    }

    /// The disjoint, coalesced byte spans written since a storage holding `held` writes, with
    /// `write_range` already clipped out. Falls back to `0..size` (clipped) if the log wrapped
    /// past `held + 1` or `held == u64::MAX` (a freshly allocated spare).
    fn missed_plan(&self, held: u64, size: u64, write_range: Range<u64>) -> CopyPlan {
        plan_missed_copies(&self.log, self.writes, held, size, write_range)
    }
}

/// Disjoint, sorted, non-empty `(start, end)` byte spans to copy forward into a spare buffer.
/// Sized `LOG + 1` because clipping one incoming write out of `LOG` disjoint missed spans can
/// split at most one span into two.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CopyPlan {
    spans: [(u64, u64); LOG + 1],
    len: usize,
}

impl CopyPlan {
    const fn empty() -> Self {
        Self {
            spans: [(0, 0); LOG + 1],
            len: 0,
        }
    }

    fn push(&mut self, start: u64, end: u64) {
        debug_assert!(start < end);
        self.spans[self.len] = (start, end);
        self.len += 1;
    }

    #[cfg(test)]
    pub(super) fn as_slice(&self) -> &[(u64, u64)] {
        &self.spans[..self.len]
    }

    fn iter(&self) -> impl Iterator<Item = Range<u64>> + '_ {
        self.spans[..self.len].iter().map(|&(start, end)| start..end)
    }

    /// Sorts `self.spans[..self.len]` by start offset and coalesces overlapping or directly
    /// adjacent spans in place.
    fn sort_and_coalesce(&mut self) {
        if self.len <= 1 {
            return;
        }
        rune_core::sort::small_sort_unstable_by(&mut self.spans[..self.len], |a, b| a.0 < b.0);
        let mut merged = 0usize;
        for i in 0..self.len {
            let (start, end) = self.spans[i];
            if merged > 0 && start <= self.spans[merged - 1].1 {
                if end > self.spans[merged - 1].1 {
                    self.spans[merged - 1].1 = end;
                }
            } else {
                self.spans[merged] = (start, end);
                merged += 1;
            }
        }
        self.len = merged;
    }

    /// Subtracts the incoming write `[w_start, w_end)` from a sorted, pairwise-disjoint plan
    /// in place so no byte is copied and immediately overwritten.
    fn clip_write(&mut self, w_start: u64, w_end: u64) {
        if w_start >= w_end || self.len == 0 {
            return;
        }
        let mut out = 0usize;
        for i in 0..self.len {
            let (s, e) = self.spans[i];
            if e <= w_start || s >= w_end {
                self.spans[out] = (s, e);
                out += 1;
            } else if s < w_start && w_end < e {
                // This single span strictly contains `[w_start, w_end)`, so no later disjoint
                // span (all have `start > e > w_end`) can overlap the incoming write.
                let tail = self.len - (i + 1);
                self.spans.copy_within(i + 1..self.len, out + 2);
                self.spans[out] = (s, w_start);
                self.spans[out + 1] = (w_end, e);
                self.len = out + 2 + tail;
                return;
            } else if s < w_start {
                self.spans[out] = (s, w_start);
                out += 1;
            } else if w_end < e {
                self.spans[out] = (w_end, e);
                out += 1;
            }
        }
        self.len = out;
    }
}

/// Builds the disjoint, coalesced copy spans needed to bring a spare holding `held` writes up
/// to date with `writes` before applying the incoming write `write_range` on a buffer of
/// `size` bytes.
///
/// Pass `held == u64::MAX` for a freshly allocated spare (forces a full `0..size` baseline).
/// Falls back fail-closed to `0..size` (clipped by `write_range`) whenever `log` has wrapped
/// past `held + 1`.
pub(super) fn plan_missed_copies(
    log: &VecDeque<(u64, Range<u64>)>,
    writes: u64,
    held: u64,
    size: u64,
    write_range: Range<u64>,
) -> CopyPlan {
    let mut plan = CopyPlan::empty();
    if size == 0 {
        return plan;
    }
    let overflow = held < writes && log.front().is_none_or(|(at, _)| *at > held.saturating_add(1));
    if held == u64::MAX || overflow {
        plan.push(0, size);
        plan.clip_write(write_range.start, write_range.end);
        return plan;
    }
    if held >= writes {
        return plan;
    }
    for (at, r) in log.iter().rev() {
        if *at <= held {
            break;
        }
        if r.start < r.end {
            debug_assert!(r.end <= size);
            if plan.len == LOG {
                plan.len = 0;
                plan.push(0, size);
                plan.clip_write(write_range.start, write_range.end);
                return plan;
            }
            plan.push(r.start, r.end);
        }
    }
    plan.sort_and_coalesce();
    plan.clip_write(write_range.start, write_range.end);
    plan
}

impl Store {
    pub(super) fn new(raw: BufferRaw) -> Self {
        let size = raw.size;
        let slots = Slots {
            current: Some(Arc::new(raw)), writes: 0, log: VecDeque::new(), spares: VecDeque::new(),
            last_swap: None, registered: false, swaps: 0,
            #[cfg(test)]
            copied: 0,
        };
        Store {
            slots: Mutex::new(slots),
            pinned: AtomicBool::new(false),
            destroyed: AtomicBool::new(false),
            size,
        }
    }

    /// An invalid store for a buffer whose Metal allocation returned `nil`.
    pub(super) fn invalid(size: u64) -> Self {
        let slots = Slots {
            current: None, writes: 0, log: VecDeque::new(), spares: VecDeque::new(),
            last_swap: None, registered: false, swaps: 0,
            #[cfg(test)]
            copied: 0,
        };
        Store {
            slots: Mutex::new(slots),
            pinned: AtomicBool::new(false),
            destroyed: AtomicBool::new(false),
            size,
        }
    }

    /// Whether this store holds a live Metal buffer.
    pub(super) fn is_valid(&self) -> bool { self.slots.lock().current.is_some() }

    /// The storage commands recorded now read and write, or `None` if allocation failed.
    pub(super) fn current(&self) -> Option<Arc<BufferRaw>> { self.slots.lock().current.clone() }

    /// Every storage's size in bytes.
    pub(super) fn size(&self) -> u64 { self.size }

    /// Notes that the GPU writes this buffer, which pins its storage.
    pub(super) fn gpu_write(&self) -> Option<Arc<BufferRaw>> {
        self.pinned.store(true, Ordering::Relaxed);
        self.current()
    }

    pub(super) fn pinned(&self) -> bool { self.pinned.load(Ordering::Relaxed) }

    #[inline]
    pub(super) fn mark_destroyed(&self) { self.destroyed.store(true, Ordering::Release); }

    #[inline]
    pub(super) fn is_destroyed(&self) -> bool { self.destroyed.load(Ordering::Acquire) }

    /// Writes `data` at `offset` now if no recorded or running command uses the storage, which
    /// is then exactly as if the write came ahead of every command recorded or submitted later.
    /// Never runs callbacks: the writer may hold a lock one takes.
    pub(super) fn write_idle(&self, shared: &Shared, offset: u64, data: &[u8]) -> bool {
        if self.is_destroyed() {
            return false;
        }
        for retired in [false, true] {
            // Buffers that completed since the last submit still hold their keep lists.
            if retired { shared.reap(); }
            let mut slots = self.slots.lock();
            if self.is_destroyed() {
                return false;
            }
            if slots.current.as_ref().is_some_and(idle) {
                slots.write(offset, data);
                return true;
            }
        }
        false
    }

    /// Writes `data` at `offset` for the commands recorded from now on; those recorded before
    /// keep reading the old bytes. False if the buffer is invalid, pinned, spare allocation
    /// returns `nil`, or `may_swap`, asked under the store's lock, says the old storage must take
    /// the write too, so it must be staged.
    pub(super) fn write_ahead(self: &Arc<Self>, shared: &Shared, offset: u64, data: &[u8], may_swap: impl FnOnce() -> bool) -> bool {
        assert!(offset.checked_add(data.len() as u64).is_some_and(|end| end <= self.size), "a write past the end of a buffer");
        if self.pinned() || self.is_destroyed() { return false }
        if self.write_idle(shared, offset, data) { return true }
        let mut slots = self.slots.lock();
        if self.is_destroyed() || slots.current.is_none() || !may_swap() { return false }
        let size = self.size;
        let (next, held) = match slots.spares.iter().position(|(raw, _)| idle(raw)) {
            Some(i) => slots.spares.remove(i).expect("a spare"),
            None => {
                let Some(fresh) = BufferRaw::new(shared, size, None) else { return false };
                #[cfg(debug_assertions)]
                if let Some(current) = &slots.current
                    && let Some(label) = current.raw.label()
                {
                    fresh.raw.set_label(Some(&label));
                }
                (Arc::new(fresh), u64::MAX)
            }
        };
        let end = offset + data.len() as u64; // in bounds, checked on entry
        // Only what the spare missed and this write leaves: replaying coalesced disjoint spans
        // avoids copying unchanged middle bytes when small writes sit at opposite ends of a buffer.
        let plan = slots.missed_plan(held, size, offset..end);
        #[cfg(test)]
        let mut copied_bytes = 0u64;
        if let Some(current) = &slots.current {
            for range in plan.iter() {
                #[cfg(test)]
                {
                    copied_bytes += range.end - range.start;
                }
                next.copy_from(current, range);
            }
        }
        #[cfg(test)]
        {
            slots.copied += copied_bytes;
        }
        self.finish_swap(shared, slots, next, Some((offset, data)));
        true
    }

    /// Installs a caller-filled full-size `staging` buffer directly as this store's current
    /// storage (replacing an idle slot in place or swapping past an in-use slot when `may_swap`
    /// allows) with zero copy and no blit encoder. Returns `Err(staging)` when the store is
    /// invalid, pinned, size-mismatched, or in use while `may_swap` forbids swapping.
    pub(super) fn try_replace_full(
        self: &Arc<Self>,
        shared: &Shared,
        staging: Arc<BufferRaw>,
        may_swap: impl FnOnce() -> bool,
    ) -> Result<(), Arc<BufferRaw>> {
        if self.pinned() || self.is_destroyed() || staging.size != self.size {
            return Err(staging);
        }
        let size = self.size;
        let mut slots = self.slots.lock();
        if self.pinned() || self.is_destroyed() || slots.current.is_none() {
            return Err(staging);
        }
        if !slots.current.as_ref().is_some_and(idle) {
            drop(slots);
            shared.reap();
            slots = self.slots.lock();
            if self.pinned() || self.is_destroyed() || slots.current.is_none() {
                return Err(staging);
            }
        }
        let is_idle = slots.current.as_ref().is_some_and(idle);
        if !is_idle && !may_swap() {
            return Err(staging);
        }
        #[cfg(debug_assertions)]
        if let Some(current) = &slots.current
            && let Some(label) = current.raw.label()
        {
            staging.raw.set_label(Some(&label));
        }
        if is_idle {
            let old = slots.current.replace(staging);
            slots.record_write(0..size);
            // Publish with Release before unlocking `slots` so a pass observing `SWAPS` with Acquire
            // cannot resolve the replaced storage under the prior counter.
            SWAPS.fetch_add(1, Ordering::Release);
            drop(slots);
            drop(old);
            return Ok(());
        }
        self.finish_swap(shared, slots, staging, None);
        Ok(())
    }

    fn finish_swap(
        self: &Arc<Self>,
        shared: &Shared,
        mut slots: MutexGuard<'_, Slots>,
        next: Arc<BufferRaw>,
        write: Option<(u64, &[u8])>,
    ) {
        let held = slots.writes;
        let Some(old) = slots.current.replace(next) else { unreachable!("checked above") };
        slots.spares.push_back((old, held));
        let evicted = if slots.spares.len() > SPARES { slots.spares.pop_front() } else { None };
        #[allow(clippy::disallowed_methods)]
        { slots.last_swap = Some(Instant::now()); }
        let register = !slots.registered;
        if register { slots.registered = true; }
        if let Some((offset, data)) = write {
            slots.write(offset, data);
        } else {
            slots.record_write(0..self.size);
        }
        slots.swaps += 1;
        // Publish with Release before unlocking `slots` so a pass observing `SWAPS` with Acquire
        // cannot resolve the old storage under the new counter or miss the new allocation.
        SWAPS.fetch_add(1, Ordering::Release);
        drop(slots);
        drop(evicted);
        if register { shared.register_spare_store(self); }
    }

    /// Releases idle spare allocations (`Arc::strong_count == 1`) once `SPARE_IDLE_COOLDOWN`
    /// has elapsed since the last swap, or immediately when `force_idle` is set (such as a full
    /// `PollType::Wait` drain). Returns `true` while spares remain and this store stays tracked.
    pub(super) fn trim_idle_spares(&self, now: Instant, force_idle: bool) -> bool {
        let mut dropped = Vec::new();
        let keep_registered = {
            let mut slots = self.slots.lock();
            if slots.spares.is_empty() {
                slots.last_swap = None;
                slots.registered = false;
                return false;
            }
            let expired = force_idle
                || slots
                    .last_swap
                    .is_none_or(|t| now.saturating_duration_since(t) >= SPARE_IDLE_COOLDOWN);
            if expired {
                let mut i = 0;
                while i < slots.spares.len() {
                    if idle(&slots.spares[i].0) {
                        if let Some((raw, _)) = slots.spares.remove(i) {
                            dropped.push(raw);
                        }
                    } else {
                        i += 1;
                    }
                }
            }
            if slots.spares.is_empty() {
                slots.last_swap = None;
                slots.registered = false;
                false
            } else {
                true
            }
        };
        // Drop idle Metal buffer allocations outside the store lock inside an autoreleasepool;
        // each spare had `Arc::strong_count == 1` (zero in-flight command buffers), so
        // `BufferRaw::drop` marks it `MTLPurgeableState::Empty` right before `objc_release`.
        if !dropped.is_empty() {
            rune_objc::autoreleasepool(|| drop(dropped));
        }
        keep_registered
    }

    /// Spares held and swaps made, for tests.
    #[cfg(test)]
    pub(super) fn swaps(&self) -> (usize, u64) {
        let slots = self.slots.lock();
        (slots.spares.len(), slots.swaps)
    }

    /// Bytes swaps copied forward, for tests.
    #[cfg(test)]
    pub(super) fn copied(&self) -> u64 { self.slots.lock().copied }
}

impl Shared {
    pub(super) fn register_spare_store(&self, store: &Arc<Store>) {
        let mut stores = self.spare_stores.lock();
        stores.push(Arc::downgrade(store));
        self.has_spares.store(true, Ordering::Release);
    }

    /// Non-blockingly reaps completed command buffers and immediately releases all idle spare
    /// `MTLBuffer`s across tracked stores without waiting for `SPARE_IDLE_COOLDOWN`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn trim_spare_stores(&self) {
        if !self.has_spares.load(Ordering::Acquire) {
            return;
        }
        self.reap();
        self.trim_spares(true);
    }

    /// Drops idle spares on tracked buffer stores once `SPARE_IDLE_COOLDOWN` has elapsed since
    /// their last swap, or immediately when `force_idle` is true. Fast-paths with one atomic load
    /// when no store holds spares.
    #[allow(clippy::disallowed_methods)]
    pub(super) fn trim_spares(&self, force_idle: bool) {
        self.trim_spares_at(Instant::now(), force_idle);
    }

    pub(super) fn trim_spares_at(&self, now: Instant, force_idle: bool) {
        if !self.has_spares.load(Ordering::Acquire) {
            return;
        }
        let batch = {
            let mut stores = self.spare_stores.lock();
            if stores.is_empty() {
                self.has_spares.store(false, Ordering::Release);
                return;
            }
            std::mem::take(&mut *stores)
        };
        let mut keep = Vec::with_capacity(batch.len());
        for weak in batch {
            if let Some(store) = weak.upgrade()
                && store.trim_idle_spares(now, force_idle)
            {
                keep.push(weak);
            }
        }
        let mut stores = self.spare_stores.lock();
        stores.extend(keep);
        self.has_spares.store(!stores.is_empty(), Ordering::Release);
    }
}
