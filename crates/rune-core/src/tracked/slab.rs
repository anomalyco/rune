//! Generational slot allocator and paged per-thread version table for [`super::Tracked`].
//!
//! Slots are recycled on drop via a bounded thread-local free list backed by a global min-heap so
//! steady UI-thread create/drop churn avoids global locking while cross-thread producer/consumer
//! workloads and short-lived worker threads remain bounded. Every slot carries a monotonic
//! per-slot `AtomicU32` generation (`0` = never allocated, odd = live, even = dropped/free); once
//! a slot reaches [`RETIRED_GEN`] (~2.1 billion reuse cycles) it is permanently retired so no
//! `(slot, generation)` identity is ever reused for the lifetime of the process.

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// High bit set in `VERSIONS` (and in dead recorded snapshots) once the owning `Tracked` drops.
pub(super) const DEAD: u64 = 1 << 63;

/// Even generation at which a slot is permanently retired instead of returned to the free list.
pub(super) const RETIRED_GEN: u32 = u32::MAX - 1;

/// Power-of-two bucket geometry for the lock-free segmented atomic generation table.
/// Bucket 0 holds `256` slots (`0..256`), bucket `b` holds `256 << b`, and `25` buckets cover
/// `0..=u32::MAX` without reallocation or `unsafe`.
const FIRST_BUCKET_SHIFT: u32 = 8;
const FIRST_BUCKET_LEN: u32 = 1 << FIRST_BUCKET_SHIFT;
const BUCKET_COUNT: usize = 25;

/// TLS `VERSIONS` page size (`64` slots per page) so sparse/high slots never allocate gap entries.
const PAGE_SHIFT: u32 = 6;
const PAGE_SIZE: usize = 1 << PAGE_SHIFT;
const PAGE_MASK: usize = PAGE_SIZE - 1;

/// Per-thread free-list cache limits.
const LOCAL_FREE_CAP: usize = 64;
const LOCAL_FREE_FLUSH: usize = 32;

/// Globally unique cell identity: reusable `slot` plus monotonic per-slot `generation`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct CellKey {
    pub(super) slot: u32,
    pub(super) generation: u32,
}

impl CellKey {
    #[inline]
    pub(super) fn pack(self) -> u64 {
        (u64::from(self.slot) << 32) | u64::from(self.generation)
    }

    #[inline]
    pub(super) fn unpack(packed: u64) -> Self {
        Self { slot: (packed >> 32) as u32, generation: packed as u32 }
    }
}

struct SlotPool {
    next: u64,
    free: BinaryHeap<Reverse<u32>>,
}

/// Strictly monotonic, never-reused public cell id counter for `Tracked::id` / `TrackedToken::id`.
static NEXT_ID: AtomicU32 = AtomicU32::new(0);

/// Monotonic cross-thread counter bumped on every `Tracked` drop for selector epoch validation.
static GLOBAL_DROP_EPOCH: AtomicU64 = AtomicU64::new(0);

#[inline]
pub(super) fn drop_epoch() -> u64 {
    GLOBAL_DROP_EPOCH.load(Ordering::Acquire)
}

static SLOT_POOL: Mutex<SlotPool> = Mutex::new(SlotPool {
    next: 0,
    free: BinaryHeap::new(),
});

static SLOT_GENS: [OnceLock<Box<[AtomicU32]>>; BUCKET_COUNT] =
    [const { OnceLock::new() }; BUCKET_COUNT];

#[derive(Clone, Copy, Default)]
pub(super) struct SlotEntry {
    /// Live generation of the cell this TLS entry last recorded a write/drop for (`0` = unused).
    pub(super) generation: u32,
    /// Bit 63 = `DEAD`; bits `0..63` = write count observed on this thread for `generation`.
    pub(super) raw: u64,
}

/// Paged per-thread version table indexed by slot.
pub(super) struct VersionTable {
    pages: Vec<Option<Box<[SlotEntry; PAGE_SIZE]>>>,
    #[cfg(test)]
    allocated_pages: usize,
}

impl VersionTable {
    pub(super) const fn new() -> Self {
        Self {
            pages: Vec::new(),
            #[cfg(test)]
            allocated_pages: 0,
        }
    }

    #[inline]
    pub(super) fn get(&self, slot: u32) -> SlotEntry {
        let page = (slot >> PAGE_SHIFT) as usize;
        let offset = (slot as usize) & PAGE_MASK;
        self.pages
            .get(page)
            .and_then(|p| p.as_deref())
            .map_or(SlotEntry::default(), |p| p[offset])
    }

    #[inline]
    pub(super) fn get_mut_existing(&mut self, slot: u32) -> Option<&mut SlotEntry> {
        let page = (slot >> PAGE_SHIFT) as usize;
        let offset = (slot as usize) & PAGE_MASK;
        self.pages.get_mut(page).and_then(|p| p.as_deref_mut()).map(|p| &mut p[offset])
    }

    pub(super) fn get_mut_or_alloc(&mut self, slot: u32) -> &mut SlotEntry {
        let page = (slot >> PAGE_SHIFT) as usize;
        let offset = (slot as usize) & PAGE_MASK;
        if self.pages.len() <= page {
            self.pages.resize_with(page + 1, || None);
        }
        let slot_page = self.pages[page].get_or_insert_with(|| {
            #[cfg(test)]
            {
                self.allocated_pages += 1;
            }
            Box::new([SlotEntry::default(); PAGE_SIZE])
        });
        &mut slot_page[offset]
    }

    #[cfg(test)]
    pub(super) fn allocated_pages(&self) -> usize {
        self.allocated_pages
    }
}

/// Thread-local free-slot cache; returns remaining slots to [`SLOT_POOL`] when the thread exits.
struct LocalFree {
    slots: Vec<u32>,
}

impl LocalFree {
    const fn new() -> Self {
        Self { slots: Vec::new() }
    }
}

impl Drop for LocalFree {
    fn drop(&mut self) {
        if !self.slots.is_empty() {
            // Non-blocking during thread/DLL teardown to avoid Windows loader-lock deadlock;
            // if contended, harmlessly drop at most LOCAL_FREE_CAP cached slot ids.
            try_return_to_global(self.slots.drain(..));
        }
    }
}

thread_local! {
    static LOCAL_FREE: RefCell<LocalFree> = const { RefCell::new(LocalFree::new()) };
}

#[inline]
pub(super) fn bucket_of(slot: u32) -> (usize, usize) {
    let shifted = u64::from(slot) + u64::from(FIRST_BUCKET_LEN);
    let msb = 63 - shifted.leading_zeros();
    let bucket = (msb - FIRST_BUCKET_SHIFT) as usize;
    let offset = (shifted - (1u64 << msb)) as usize;
    (bucket, offset)
}

#[inline]
fn get_slot_gen_atomic(slot: u32) -> Option<&'static AtomicU32> {
    let (bucket, offset) = bucket_of(slot);
    SLOT_GENS.get(bucket).and_then(|b| b.get()).and_then(|slice| slice.get(offset))
}

fn ensure_slot_gen_atomic(slot: u32) -> &'static AtomicU32 {
    let (bucket, offset) = bucket_of(slot);
    let slice = SLOT_GENS[bucket].get_or_init(|| {
        let shift = FIRST_BUCKET_SHIFT + bucket as u32;
        let full = 1u64 << shift;
        let bucket_start = full - u64::from(FIRST_BUCKET_LEN);
        let remaining = (u64::from(u32::MAX) + 1).saturating_sub(bucket_start);
        let Ok(len) = usize::try_from(full.min(remaining)) else {
            panic!("Tracked slot bucket exceeds addressable memory");
        };
        let mut v = Vec::with_capacity(len);
        v.resize_with(len, || AtomicU32::new(0));
        v.into_boxed_slice()
    });
    &slice[offset]
}

#[inline]
pub(super) fn slot_generation(slot: u32) -> u32 {
    get_slot_gen_atomic(slot).map_or(0, |a| a.load(Ordering::Acquire))
}

#[inline]
pub(super) fn next_dead_generation(live_gen: u32) -> (u32, bool) {
    let dead = live_gen.saturating_add(1);
    if dead >= RETIRED_GEN { (RETIRED_GEN, false) } else { (dead, true) }
}

fn return_to_global(slots: impl IntoIterator<Item = u32>) {
    let mut pool = crate::sync::lock_unpoisoned(&SLOT_POOL);
    for slot in slots {
        pool.free.push(Reverse(slot));
    }
}

fn try_return_to_global(slots: impl IntoIterator<Item = u32>) {
    let mut pool = match SLOT_POOL.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return,
    };
    for slot in slots {
        pool.free.push(Reverse(slot));
    }
}

pub(super) fn alloc_id() -> u32 {
    let Ok(id) = NEXT_ID.try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| cur.checked_add(1)) else {
        panic!("Tracked cell id space exhausted");
    };
    id
}

fn alloc_slot_global() -> u32 {
    let mut pool = crate::sync::lock_unpoisoned(&SLOT_POOL);
    if let Some(Reverse(slot)) = pool.free.pop() {
        return slot;
    }
    if pool.next > u64::from(u32::MAX) {
        panic!("Tracked cell slot space exhausted");
    }
    let slot = pool.next as u32;
    pool.next += 1;
    slot
}

pub(super) fn alloc_cell() -> CellKey {
    let slot = LOCAL_FREE
        .try_with(|local| local.borrow_mut().slots.pop())
        .ok()
        .flatten()
        .unwrap_or_else(alloc_slot_global);
    let atomic = ensure_slot_gen_atomic(slot);
    // Exclusive ownership of `slot` guarantees no concurrent writer modifies this atomic.
    let prev = atomic.load(Ordering::Relaxed);
    let generation = prev + 1;
    atomic.store(generation, Ordering::Release);
    CellKey { slot, generation }
}

pub(super) fn free_cell(key: CellKey) {
    let (dead_gen, recycle) = next_dead_generation(key.generation);
    if let Some(atomic) = get_slot_gen_atomic(key.slot) {
        atomic.store(dead_gen, Ordering::Release);
    }
    GLOBAL_DROP_EPOCH.fetch_add(1, Ordering::Release);
    if !recycle {
        return;
    }
    let returned_local = LOCAL_FREE
        .try_with(|local| {
            let mut local = local.borrow_mut();
            local.slots.push(key.slot);
            if local.slots.len() > LOCAL_FREE_CAP {
                return_to_global(local.slots.drain(..LOCAL_FREE_FLUSH));
            }
        })
        .is_ok();
    if !returned_local {
        // Non-blocking fallback when a Tracked drops during TLS teardown.
        try_return_to_global(std::iter::once(key.slot));
    }
}

#[inline]
pub(super) fn dead_entry_version(entry: SlotEntry, generation: u32) -> u64 {
    if entry.generation == generation {
        if entry.raw & DEAD != 0 {
            entry.raw & !DEAD
        } else {
            // Dropped on another thread after being written on this thread.
            entry.raw.wrapping_add(1) & !DEAD
        }
    } else {
        1
    }
}

#[inline]
pub(super) fn snapshot_version(v: &VersionTable, key: CellKey) -> u64 {
    let entry = v.get(key.slot);
    if slot_generation(key.slot) != key.generation {
        return dead_entry_version(entry, key.generation) | DEAD;
    }
    if entry.generation == key.generation { entry.raw & !DEAD } else { 0 }
}

#[inline]
pub(super) fn entry_holds(v: &VersionTable, key: CellKey, recorded: u64) -> bool {
    if recorded & DEAD != 0 || key.generation & 1 == 0 {
        return false;
    }
    if slot_generation(key.slot) != key.generation {
        return false;
    }
    let entry = v.get(key.slot);
    let current = if entry.generation == key.generation { entry.raw } else { 0 };
    current == recorded
}
