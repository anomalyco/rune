//! Generational slot allocator and lock-free global version table for [`super::Tracked`].
//!
//! Slots are recycled on drop via a bounded thread-local free list backed by a global min-heap so
//! steady UI-thread create/drop churn avoids global locking while cross-thread producer/consumer
//! workloads and short-lived worker threads remain bounded. Every slot carries a monotonic
//! per-slot `AtomicU32` generation (`0` = never allocated, odd = live, even = dropped/free) paired
//! with an `AtomicU64` version counter so writes and drops on any thread are visible to readers on
//! every thread. Once a slot reaches [`RETIRED_GEN`] (~2.1 billion reuse cycles) it is permanently
//! retired so no `(slot, generation)` identity is ever reused for the lifetime of the process.

use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// High bit set on `SlotMeta::version` once the owning `Tracked` drops (and on dead recorded
/// snapshots) so a concurrent slot recycle resetting `version` to `0` before bumping `generation`
/// is never mistaken for a live or dropped counter.
pub(super) const DEAD: u64 = 1 << 63;

/// Even generation at which a slot is permanently retired instead of returned to the free list.
pub(super) const RETIRED_GEN: u32 = u32::MAX - 1;

/// Power-of-two bucket geometry for the lock-free segmented atomic slot table.
/// Bucket 0 holds `256` slots (`0..256`), bucket `b` holds `256 << b`, and `25` buckets cover
/// `0..=u32::MAX` without reallocation or `unsafe`.
const FIRST_BUCKET_SHIFT: u32 = 8;
const FIRST_BUCKET_LEN: u32 = 1 << FIRST_BUCKET_SHIFT;
const BUCKET_COUNT: usize = 25;

/// Per-thread free-list cache limits.
const LOCAL_FREE_CAP: usize = 64;
const LOCAL_FREE_FLUSH: usize = 32;

/// Minimum `SLOT_POOL.free` capacity (entries) before 4×/2× hysteresis shrinking activates.
const SLOT_POOL_SHRINK_MIN_CAP: usize = 4096;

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

struct SlotMeta {
    /// Monotonic generation (`0` = never allocated, odd = live, even = dropped/free).
    generation: AtomicU32,
    /// Sole thread tag that created/recorded this generation (`0` = shared across threads).
    /// Sits in the 4-byte alignment gap before `version`, keeping `size_of::<SlotMeta>() == 16`.
    owner_tag: AtomicU32,
    /// Bits `0..63` = write count for the current (or most recently dropped) generation;
    /// bit `63` = [`DEAD`], set exclusively by [`free_cell`] on drop.
    version: AtomicU64,
}

const _: () = assert!(std::mem::size_of::<SlotMeta>() == 16);

impl SlotMeta {
    fn new() -> Self {
        Self {
            generation: AtomicU32::new(0),
            owner_tag: AtomicU32::new(0),
            version: AtomicU64::new(0),
        }
    }
}

/// Strictly monotonic non-zero per-thread tag generator (`0` is reserved for shared/overflowed).
static NEXT_THREAD_TAG: AtomicU32 = AtomicU32::new(1);

/// Strictly monotonic, never-reused 64-bit public cell id counter for `Tracked::id` /
/// `TrackedToken::id`.
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// Monotonic cross-thread counter bumped on every `Tracked` write and drop for O(1) selector epoch
/// validation across threads.
static GLOBAL_EPOCH: AtomicU64 = AtomicU64::new(0);

#[inline]
pub(super) fn global_epoch() -> u64 {
    GLOBAL_EPOCH.load(Ordering::Acquire)
}

#[inline]
fn bump_global_epoch() {
    GLOBAL_EPOCH.fetch_add(1, Ordering::Release);
}

static SLOT_POOL: Mutex<SlotPool> = Mutex::new(SlotPool {
    next: 0,
    free: BinaryHeap::new(),
});

static SLOTS: [OnceLock<Box<[SlotMeta]>>; BUCKET_COUNT] =
    [const { OnceLock::new() }; BUCKET_COUNT];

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

crate::tls::thread_local! {
    static LOCAL_FREE: RefCell<LocalFree> = const { RefCell::new(LocalFree::new()) };
    /// Non-zero per-thread tag (`0` = uninitialized, TLS torn down, or >`u32::MAX` threads spawned).
    static THREAD_TAG: Cell<u32> = const { Cell::new(0) };
}

#[inline]
fn current_thread_tag() -> u32 {
    THREAD_TAG
        .try_with(|cell| {
            let tag = cell.get();
            if tag != 0 {
                return tag;
            }
            let next = NEXT_THREAD_TAG
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| cur.checked_add(1))
                .unwrap_or(0);
            cell.set(next);
            next
        })
        .unwrap_or(0)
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
fn get_slot_meta(slot: u32) -> Option<&'static SlotMeta> {
    let (bucket, offset) = bucket_of(slot);
    SLOTS.get(bucket).and_then(|b| b.get()).and_then(|slice| slice.get(offset))
}

fn ensure_slot_meta(slot: u32) -> &'static SlotMeta {
    let (bucket, offset) = bucket_of(slot);
    let slice = SLOTS[bucket].get_or_init(|| {
        let shift = FIRST_BUCKET_SHIFT + bucket as u32;
        let full = 1u64 << shift;
        let bucket_start = full - u64::from(FIRST_BUCKET_LEN);
        let remaining = (u64::from(u32::MAX) + 1).saturating_sub(bucket_start);
        let Ok(len) = usize::try_from(full.min(remaining)) else {
            panic_exhausted("Tracked slot bucket exceeds addressable memory");
        };
        let mut v = Vec::with_capacity(len);
        v.resize_with(len, SlotMeta::new);
        v.into_boxed_slice()
    });
    &slice[offset]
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

pub(super) fn alloc_id_from(counter: &AtomicU64) -> u64 {
    let Ok(id) = counter.try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| cur.checked_add(1)) else {
        panic_exhausted("Tracked cell id space exhausted");
    };
    id
}

/// Out of line so the allocators' hot paths stay a compare and a branch.
#[cold]
#[inline(never)]
fn panic_exhausted(what: &'static str) -> ! {
    panic!("{what}")
}

#[inline]
pub(super) fn alloc_id() -> u64 {
    alloc_id_from(&NEXT_ID)
}

#[inline]
fn maybe_shrink_free(free: &mut BinaryHeap<Reverse<u32>>) {
    let cap = free.capacity();
    let len = free.len();
    if cap >= SLOT_POOL_SHRINK_MIN_CAP && len.saturating_mul(4) <= cap {
        free.shrink_to(len.saturating_mul(2).max(SLOT_POOL_SHRINK_MIN_CAP / 2));
    }
}

fn alloc_slot_global() -> u32 {
    let mut pool = crate::sync::lock_unpoisoned(&SLOT_POOL);
    if let Some(Reverse(slot)) = pool.free.pop() {
        return slot;
    }
    if pool.next > u64::from(u32::MAX) {
        panic_exhausted("Tracked cell slot space exhausted");
    }
    let slot = pool.next as u32;
    pool.next += 1;
    slot
}

/// Shrinks `SLOT_POOL.free`'s heap capacity with 4×/2× hysteresis when oversized relative to its
/// current length. Invoked on rest / hidden-release sweeps rather than hot `Tracked` allocations
/// to avoid shrink/regrow thrash under burst churn.
pub fn shrink_tracked_slab() {
    let mut pool = crate::sync::lock_unpoisoned(&SLOT_POOL);
    maybe_shrink_free(&mut pool.free);
}

/// Approximate retained heap bytes of the global [`super::Tracked`] slab: all initialized
/// `SLOTS` buckets plus `SLOT_POOL.free`'s heap capacity.
pub fn tracked_slab_bytes() -> usize {
    let bucket_bytes: usize = SLOTS
        .iter()
        .filter_map(|b| b.get())
        .map(|slice| slice.len().saturating_mul(std::mem::size_of::<SlotMeta>()))
        .sum();
    let free_bytes = crate::sync::lock_unpoisoned(&SLOT_POOL)
        .free
        .capacity()
        .saturating_mul(std::mem::size_of::<Reverse<u32>>());
    bucket_bytes.saturating_add(free_bytes)
}

pub(super) fn alloc_cell() -> CellKey {
    let slot = LOCAL_FREE
        .try_with(|local| local.borrow_mut().slots.pop())
        .ok()
        .flatten()
        .unwrap_or_else(alloc_slot_global);
    let meta = ensure_slot_meta(slot);
    // Exclusive ownership of `slot` guarantees no concurrent writer modifies this entry.
    // Publish `version = 0` with `Release` before storing the new odd `generation` so concurrent
    // readers bracketing `version` with `Acquire` generation loads synchronize with the prior
    // drop's `dead_gen` store and cannot observe a stale version from an earlier generation.
    let prev = meta.generation.load(Ordering::Relaxed);
    meta.version.store(0, Ordering::Release);
    meta.owner_tag.store(current_thread_tag(), Ordering::Release);
    let generation = prev + 1;
    meta.generation.store(generation, Ordering::Release);
    CellKey { slot, generation }
}

#[inline]
pub(super) fn bump_version_atomic(version: &AtomicU64) {
    let prev = version.fetch_add(1, Ordering::SeqCst);
    if prev.wrapping_add(1) & DEAD != 0 {
        // Keep bit 63 (`DEAD`) reserved for `free_cell`; caller holds `&Tracked<T>`, so no
        // concurrent `free_cell` can race with this clear.
        version.fetch_and(!DEAD, Ordering::Release);
    }
}

/// Increments the cell's global atomic version. Returns `true` when this cell is still exclusive
/// to the calling thread (so only the caller's local selector epoch needs bumping); otherwise
/// advances [`GLOBAL_EPOCH`] so selectors on every thread revalidate.
fn bump_cell(key: CellKey) -> bool {
    let caller = current_thread_tag();
    let local_only = get_slot_meta(key.slot).is_some_and(|meta| {
        bump_version_atomic(&meta.version);
        // `SeqCst` pairs with `snapshot_version`'s `SeqCst` `owner_tag` clear + `version` load
        // (Dekker) so no writer can skip `GLOBAL_EPOCH` while a cross-thread reader misses the bump.
        caller != 0 && meta.owner_tag.load(Ordering::SeqCst) == caller
    });
    if !local_only {
        bump_global_epoch();
    }
    local_only
}

/// Marks `key` dropped, bumps its global version with `DEAD`, recycles the slot unless retired,
/// and returns `true` when only the caller's local selector epoch needs bumping.
fn free_cell(key: CellKey) -> bool {
    let (dead_gen, recycle) = next_dead_generation(key.generation);
    let caller = current_thread_tag();
    let local_only = get_slot_meta(key.slot).is_some_and(|meta| {
        // Exclusive `&mut self` in `Drop::drop` guarantees no concurrent `bump_cell`.
        // Store the incremented `DEAD`-tagged version before `dead_gen` (`SeqCst`) so lingering
        // token readers observing `dead_gen` see the post-drop version and Dekker-pair with
        // `snapshot_version` clearing `owner_tag` to `0`.
        let next_version = meta.version.load(Ordering::Relaxed).wrapping_add(1) & !DEAD;
        meta.version.store(next_version | DEAD, Ordering::SeqCst);
        meta.generation.store(dead_gen, Ordering::SeqCst);
        caller != 0 && meta.owner_tag.load(Ordering::SeqCst) == caller
    });
    if !local_only {
        bump_global_epoch();
    }
    if recycle {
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
    local_only
}

/// Increments `key`'s global atomic version and advances the calling thread's local selector epoch
/// when the cell remains thread-exclusive.
///
/// Kept out of line so monomorphized [`super::Tracked`] write sites share a single implementation.
#[inline(never)]
pub(super) fn bump_tracked_key(key: CellKey) {
    if bump_cell(key) {
        super::bump_epoch();
    }
}

/// Marks `key` dropped, recycles its slot unless retired, and advances the calling thread's local
/// selector epoch when the cell remained thread-exclusive.
///
/// Kept cold and out of line so monomorphized [`super::Tracked`] drop glue shares a single teardown
/// path without duplicating atomic updates, TLS free-list access, or mutex fallback logic.
#[cold]
#[inline(never)]
pub(super) fn drop_tracked_key(key: CellKey) {
    if free_cell(key) {
        super::bump_epoch();
    }
}

#[inline]
pub(super) fn read_live_version(key: CellKey) -> u64 {
    get_slot_meta(key.slot).map_or(0, |meta| meta.version.load(Ordering::Acquire) & !DEAD)
}

#[inline]
pub(super) fn read_token_version(key: CellKey) -> u64 {
    let Some(meta) = get_slot_meta(key.slot) else {
        return u64::MAX;
    };
    let (dead_gen, _) = next_dead_generation(key.generation);
    for _ in 0..2 {
        let g1 = meta.generation.load(Ordering::Acquire);
        let raw = meta.version.load(Ordering::Acquire);
        let g2 = meta.generation.load(Ordering::Acquire);
        if g1 == key.generation && g2 == key.generation {
            return raw & !DEAD;
        }
        if g1 == dead_gen && g2 == dead_gen && raw & DEAD != 0 {
            return raw & !DEAD;
        }
        if g2 > dead_gen {
            return u64::MAX;
        }
    }
    // Concurrent drop+recycle in flight; the cell is no longer live, so report the monotonic
    // post-recycle sentinel instead of risking aliasing an earlier live version.
    u64::MAX
}

#[inline]
pub(super) fn snapshot_version(key: CellKey) -> u64 {
    let Some(meta) = get_slot_meta(key.slot) else {
        return u64::MAX;
    };
    let reader = current_thread_tag();
    let owner = meta.owner_tag.load(Ordering::SeqCst);
    if owner != 0 && reader != 0 && owner == reader {
        let g1 = meta.generation.load(Ordering::Acquire);
        let raw = meta.version.load(Ordering::Acquire);
        let g2 = meta.generation.load(Ordering::Acquire);
        if g1 == key.generation && g2 == key.generation && raw & DEAD == 0 {
            return raw;
        }
        return read_token_version(key) | DEAD;
    }
    if owner != 0 {
        // First cross-thread read of this generation: clear `owner_tag` to `0` with `SeqCst`
        // before snapshotting `(generation, version)` so any subsequent or concurrent write/drop
        // on the creator thread observes `0` and bumps `GLOBAL_EPOCH`.
        meta.owner_tag
            .compare_exchange(owner, 0, Ordering::SeqCst, Ordering::SeqCst)
            .ok();
    }
    // Keep `SeqCst` loads on both first-promotion and already-shared (`owner == 0`) reads so a
    // third thread observing `owner == 0` stays ordered in `S` after the creator's `SeqCst`
    // version/owner_tag handshake under the Rust/C++20 weak memory model.
    let g1 = meta.generation.load(Ordering::SeqCst);
    let raw = meta.version.load(Ordering::SeqCst);
    let g2 = meta.generation.load(Ordering::SeqCst);
    if g1 == key.generation && g2 == key.generation && raw & DEAD == 0 {
        return raw;
    }
    read_token_version(key) | DEAD
}

#[inline]
pub(super) fn entry_holds(key: CellKey, recorded: u64) -> bool {
    if recorded & DEAD != 0 || key.generation & 1 == 0 {
        return false;
    }
    let Some(meta) = get_slot_meta(key.slot) else {
        return false;
    };
    let g1 = meta.generation.load(Ordering::Acquire);
    if g1 != key.generation {
        return false;
    }
    let raw = meta.version.load(Ordering::Acquire);
    let g2 = meta.generation.load(Ordering::Acquire);
    g2 == key.generation && raw == recorded
}

#[cfg(test)]
pub(super) fn allocated_slot_buckets() -> usize {
    SLOTS.iter().filter(|b| b.get().is_some()).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_pool_free_shrinks_with_hysteresis_and_reports_slab_bytes() {
        let mut free: BinaryHeap<Reverse<u32>> = BinaryHeap::with_capacity(8192);
        for i in 0..8192u32 {
            free.push(Reverse(i));
        }
        let peak_cap = free.capacity();
        assert!(peak_cap >= 8192);

        // Above 25% occupancy, capacity stays warm to avoid realloc churn.
        while free.len() > peak_cap / 4 + 1 {
            free.pop();
        }
        maybe_shrink_free(&mut free);
        assert_eq!(free.capacity(), peak_cap);

        // Dropping to <= 25% occupancy shrinks to ~2x live len (floored at SLOT_POOL_SHRINK_MIN_CAP / 2).
        while free.len() > 256 {
            free.pop();
        }
        maybe_shrink_free(&mut free);
        assert!(
            free.capacity() < peak_cap,
            "expected free heap capacity to shrink below peak {peak_cap}, got {}",
            free.capacity(),
        );
        assert!(free.capacity() >= SLOT_POOL_SHRINK_MIN_CAP / 2);

        // Ensure at least one slot bucket exists and tracked_slab_bytes / shrink_tracked_slab work
        // against the real global `SLOT_POOL` (including reclaiming an oversized free heap).
        let keys: Vec<_> = (0..5_000).map(|_| alloc_cell()).collect();
        for k in keys {
            let _ = free_cell(k);
        }
        // Drain most recycled slots out of `SLOT_POOL.free` via alloc, then run `shrink_tracked_slab`.
        let held: Vec<_> = (0..4_500).map(|_| alloc_cell()).collect();
        let before_bytes = tracked_slab_bytes();
        shrink_tracked_slab();
        let after_bytes = tracked_slab_bytes();
        assert!(
            after_bytes <= before_bytes,
            "shrink_tracked_slab must never increase slab bytes ({before_bytes} -> {after_bytes})",
        );
        assert!(
            after_bytes >= (FIRST_BUCKET_LEN as usize) * std::mem::size_of::<SlotMeta>(),
            "tracked_slab_bytes must include allocated SLOTS buckets (got {after_bytes})",
        );
        for k in held {
            let _ = free_cell(k);
        }
        shrink_tracked_slab();
    }
}
