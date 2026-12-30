//! Fixed-capacity, lock-free atomic seqlock table for libraries loaded after crash capture is
//! installed.
//!
//! Every slot field is atomic (no `unsafe` or `UnsafeCell`), so reads from a POSIX signal handler
//! are free of data races and never block—even when a signal interrupts a writer on the same
//! thread.

use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering, fence};

use super::format::{MAX_BUILD_ID, MAX_MODULE_NAME, ModuleEntry};

struct DynamicSlot {
    /// Even when idle/consistent; odd while a writer holds this slot.
    seq: AtomicUsize,
    start: AtomicUsize,
    end: AtomicUsize,
    base: AtomicUsize,
    name_len: AtomicU8,
    build_id_len: AtomicU8,
    name: [AtomicU8; MAX_MODULE_NAME],
    build_id: [AtomicU8; MAX_BUILD_ID],
}

impl DynamicSlot {
    fn new() -> Self {
        Self {
            seq: AtomicUsize::new(0),
            start: AtomicUsize::new(0),
            end: AtomicUsize::new(0),
            base: AtomicUsize::new(0),
            name_len: AtomicU8::new(0),
            build_id_len: AtomicU8::new(0),
            name: [const { AtomicU8::new(0) }; MAX_MODULE_NAME],
            build_id: [const { AtomicU8::new(0) }; MAX_BUILD_ID],
        }
    }

    fn try_claim(&self) -> Option<usize> {
        let s = self.seq.load(Ordering::Relaxed);
        if s & 1 != 0 {
            return None;
        }
        let odd = s.wrapping_add(1);
        self.seq
            .compare_exchange(s, odd, Ordering::AcqRel, Ordering::Relaxed)
            .ok()?;
        // Prevent subsequent relaxed payload stores from floating ahead of the odd sequence mark.
        fence(Ordering::Release);
        Some(odd)
    }

    fn write_and_release(&self, odd: usize, entry: &ModuleEntry) {
        self.start.store(entry.start, Ordering::Relaxed);
        self.end.store(entry.end, Ordering::Relaxed);
        self.base.store(entry.base, Ordering::Relaxed);
        let nlen = usize::from(entry.name_len).min(MAX_MODULE_NAME);
        let blen = usize::from(entry.build_id_len).min(MAX_BUILD_ID);
        self.name_len.store(nlen as u8, Ordering::Relaxed);
        self.build_id_len.store(blen as u8, Ordering::Relaxed);
        for (dst, &src) in self.name[..nlen].iter().zip(&entry.name[..nlen]) {
            dst.store(src, Ordering::Relaxed);
        }
        for (dst, &src) in self.build_id[..blen].iter().zip(&entry.build_id[..blen]) {
            dst.store(src, Ordering::Relaxed);
        }
        self.seq.store(odd.wrapping_add(1), Ordering::Release);
    }

    fn clear_and_release(&self, odd: usize) {
        self.start.store(0, Ordering::Relaxed);
        self.end.store(0, Ordering::Relaxed);
        self.base.store(0, Ordering::Relaxed);
        self.name_len.store(0, Ordering::Relaxed);
        self.build_id_len.store(0, Ordering::Relaxed);
        self.seq.store(odd.wrapping_add(1), Ordering::Release);
    }

    fn read_if_contains(&self, addr: usize) -> Option<ModuleEntry> {
        let s1 = self.seq.load(Ordering::Acquire);
        if s1 & 1 != 0 {
            return None;
        }
        let start = self.start.load(Ordering::Relaxed);
        let end = self.end.load(Ordering::Relaxed);
        if end <= start || addr < start || addr >= end {
            return None;
        }
        let base = self.base.load(Ordering::Relaxed);
        let name_len = usize::from(self.name_len.load(Ordering::Relaxed)).min(MAX_MODULE_NAME);
        let build_id_len =
            usize::from(self.build_id_len.load(Ordering::Relaxed)).min(MAX_BUILD_ID);
        let mut name = [0u8; MAX_MODULE_NAME];
        for (dst, src) in name[..name_len].iter_mut().zip(&self.name[..name_len]) {
            *dst = src.load(Ordering::Relaxed);
        }
        let mut build_id = [0u8; MAX_BUILD_ID];
        for (dst, src) in build_id[..build_id_len]
            .iter_mut()
            .zip(&self.build_id[..build_id_len])
        {
            *dst = src.load(Ordering::Relaxed);
        }
        // Keep all relaxed payload loads ordered before the trailing sequence check.
        fence(Ordering::Acquire);
        if self.seq.load(Ordering::Relaxed) != s1 {
            return None;
        }
        Some(ModuleEntry {
            start,
            end,
            base,
            name,
            name_len: name_len as u8,
            build_id,
            build_id_len: build_id_len as u8,
        })
    }
}

/// Fixed-capacity, lock-free table of libraries loaded after crash capture was installed.
pub(super) struct DynamicTable {
    high_water: AtomicUsize,
    next_evict: AtomicUsize,
    slots: Box<[DynamicSlot]>,
}

impl DynamicTable {
    pub(super) fn with_capacity(cap: usize) -> Self {
        let slots: Vec<DynamicSlot> = (0..cap).map(|_| DynamicSlot::new()).collect();
        Self {
            high_water: AtomicUsize::new(0),
            next_evict: AtomicUsize::new(0),
            slots: slots.into_boxed_slice(),
        }
    }

    pub(super) fn insert(&self, entry: &ModuleEntry) {
        if self.slots.is_empty() || entry.end <= entry.start {
            return;
        }
        let used = self.high_water.load(Ordering::Acquire).min(self.slots.len());
        // Update an existing slot for the same load base first.
        for (idx, slot) in self.slots[..used].iter().enumerate() {
            if slot.end.load(Ordering::Relaxed) != 0
                && slot.base.load(Ordering::Relaxed) == entry.base
                && let Some(odd) = slot.try_claim()
            {
                if slot.end.load(Ordering::Relaxed) != 0
                    && slot.base.load(Ordering::Relaxed) == entry.base
                {
                    slot.write_and_release(odd, entry);
                    self.high_water.fetch_max(idx + 1, Ordering::Release);
                    return;
                }
                slot.seq.store(odd.wrapping_add(1), Ordering::Release);
            }
        }
        // Claim the first free slot.
        for (idx, slot) in self.slots.iter().enumerate() {
            if slot.end.load(Ordering::Relaxed) == 0
                && let Some(odd) = slot.try_claim()
            {
                if slot.end.load(Ordering::Relaxed) == 0 {
                    slot.write_and_release(odd, entry);
                    self.high_water.fetch_max(idx + 1, Ordering::Release);
                    return;
                }
                slot.seq.store(odd.wrapping_add(1), Ordering::Release);
            }
        }
        // Table is full: overwrite in ring order so recently loaded libraries stay resolvable.
        let len = self.slots.len();
        let start = self.next_evict.fetch_add(1, Ordering::Relaxed) % len;
        for step in 0..len {
            let idx = (start + step) % len;
            let slot = &self.slots[idx];
            if let Some(odd) = slot.try_claim() {
                slot.write_and_release(odd, entry);
                self.high_water.fetch_max(idx + 1, Ordering::Release);
                return;
            }
        }
    }

    pub(super) fn remove(&self, base: usize) {
        let used = self.high_water.load(Ordering::Acquire).min(self.slots.len());
        for slot in &self.slots[..used] {
            if slot.end.load(Ordering::Relaxed) != 0
                && slot.base.load(Ordering::Relaxed) == base
                && let Some(odd) = slot.try_claim()
            {
                if slot.base.load(Ordering::Relaxed) == base {
                    slot.clear_and_release(odd);
                } else {
                    slot.seq.store(odd.wrapping_add(1), Ordering::Release);
                }
            }
        }
    }

    /// Async-signal-safe, non-blocking lookup. Skips any slot currently being written.
    pub(super) fn find(&self, addr: usize) -> Option<ModuleEntry> {
        let used = self.high_water.load(Ordering::Acquire).min(self.slots.len());
        for slot in &self.slots[..used] {
            if let Some(entry) = slot.read_if_contains(addr) {
                return Some(entry);
            }
        }
        None
    }

    #[cfg(test)]
    pub(super) fn test_set_slot_busy(&self, idx: usize, busy: bool) {
        let cur = self.slots[idx].seq.load(Ordering::Relaxed);
        let is_busy = cur & 1 != 0;
        if is_busy != busy {
            self.slots[idx].seq.store(cur.wrapping_add(1), Ordering::Release);
        }
    }
}
