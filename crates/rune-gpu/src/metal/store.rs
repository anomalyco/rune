//! A buffer's shared storage, written straight from the CPU. While a recorded or running
//! command buffer still uses the storage, a write swaps in a spare brought up to date, so what
//! was recorded reads the old bytes and what is recorded next reads the new: a small ring per
//! written buffer, as deep as the frames in flight.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[cfg(debug_assertions)]
use objc2_metal::MTLResource;
use parking_lot::Mutex;

use super::Shared;
use super::resource::BufferRaw;

/// Spares a written buffer keeps: one per frame the GPU may still be reading.
const SPARES: usize = 2;
/// Written ranges remembered, to bring a spare up to date by copying only what it misses.
const LOG: usize = 64;
/// Idle duration without a swap before idle spares are released back to Metal.
pub(super) const SPARE_IDLE_COOLDOWN: Duration = Duration::from_secs(2);

/// Swaps made in the process. A pass that sees it change rebinds its buffers' current storage.
pub(super) static SWAPS: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub(crate) struct Store {
    slots: Mutex<Slots>,
    /// The GPU writes this buffer (a copy into it, a writable storage binding, a staged queue
    /// write), so its storage is never swapped: a copy of the rest would miss what is in flight.
    pinned: AtomicBool,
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
    fn write(&mut self, offset: u64, data: &[u8]) {
        let Some(current) = &self.current else { return };
        current.write(offset, data);
        self.writes += 1;
        self.log.push_back((self.writes, offset..offset + data.len() as u64));
        if self.log.len() > LOG { self.log.pop_front(); }
    }

    /// The span written since a storage holding `held` writes: everything if the log has lost
    /// some of them.
    fn missed(&self, held: u64, size: u64) -> Range<u64> {
        if self.log.front().is_none_or(|(at, _)| *at > held + 1) && held < self.writes { return 0..size }
        self.log.iter().filter(|(at, _)| *at > held).fold(0..0, |hull, (_, r)| {
            if hull.is_empty() { r.clone() } else { hull.start.min(r.start)..hull.end.max(r.end) }
        })
    }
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
        Store { slots: Mutex::new(slots), pinned: AtomicBool::new(false), size }
    }

    /// An invalid store for a buffer whose Metal allocation returned `nil`.
    pub(super) fn invalid(size: u64) -> Self {
        let slots = Slots {
            current: None, writes: 0, log: VecDeque::new(), spares: VecDeque::new(),
            last_swap: None, registered: false, swaps: 0,
            #[cfg(test)]
            copied: 0,
        };
        Store { slots: Mutex::new(slots), pinned: AtomicBool::new(false), size }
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

    /// Writes `data` at `offset` now if no recorded or running command uses the storage, which
    /// is then exactly as if the write came ahead of every command recorded or submitted later.
    /// Never runs callbacks: the writer may hold a lock one takes.
    pub(super) fn write_idle(&self, shared: &Shared, offset: u64, data: &[u8]) -> bool {
        for retired in [false, true] {
            // Buffers that completed since the last submit still hold their keep lists.
            if retired { shared.reap(); }
            let mut slots = self.slots.lock();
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
        if self.pinned() { return false }
        if self.write_idle(shared, offset, data) { return true }
        let mut slots = self.slots.lock();
        if slots.current.is_none() || !may_swap() { return false }
        let size = self.size;
        let (next, held) = match slots.spares.iter().position(|(raw, _)| idle(raw)) {
            Some(i) => slots.spares.remove(i).expect("a spare"),
            None => {
                let Some(fresh) = BufferRaw::new(shared, size, None) else { return false };
                #[cfg(debug_assertions)]
                if let Some(current) = &slots.current
                    && let Some(label) = current.raw.label()
                {
                    fresh.raw.setLabel(Some(&label));
                }
                (Arc::new(fresh), u64::MAX)
            }
        };
        let missed = if held == u64::MAX { 0..size } else { slots.missed(held, size) };
        let end = offset + data.len() as u64; // in bounds, checked on entry
        // Only what the write leaves: a write over everything it missed copies nothing.
        let (before, after) = (missed.start..missed.end.min(offset), missed.start.max(end)..missed.end);
        #[cfg(test)] { slots.copied += before.end.saturating_sub(before.start) + after.end.saturating_sub(after.start); }
        if let Some(current) = &slots.current {
            next.copy_from(current, before);
            next.copy_from(current, after);
        }
        let held = slots.writes;
        let Some(old) = slots.current.replace(next) else { unreachable!("checked above") };
        slots.spares.push_back((old, held));
        if slots.spares.len() > SPARES { slots.spares.pop_front(); }
        slots.last_swap = Some(Instant::now());
        let register = !slots.registered;
        if register { slots.registered = true; }
        slots.write(offset, data);
        slots.swaps += 1;
        drop(slots);
        SWAPS.fetch_add(1, Ordering::Relaxed);
        if register { shared.register_spare_store(self); }
        true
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
        // Drop Metal buffer allocations outside the store lock.
        drop(dropped);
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

    /// Drops idle spares on tracked buffer stores once `SPARE_IDLE_COOLDOWN` has elapsed since
    /// their last swap, or immediately when `force_idle` is true. Fast-paths with one atomic load
    /// when no store holds spares.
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
