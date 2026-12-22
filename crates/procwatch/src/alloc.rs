//! A counting global allocator: live and peak heap bytes, the largest single request, and the
//! bytes held in big blocks, plus net bytes per thread tag.
//!
//! Per-call counters (`allocs`, `largest`, `big_live`, `big_blocks`, `tag_net`, and a small
//! `pending_live` delta) are sharded across 128-byte-aligned slots assigned per thread via a
//! destructor-free `const` `thread_local!` (so first-touch never registers a TLS destructor inside
//! [`GlobalAlloc`]). Each shard flushes `pending_live` into a single global [`LIVE`] atomic once
//! its magnitude reaches [`FLUSH_STEP`] (`64 KiB`), and single requests `>= FLUSH_STEP` (plus
//! TLS-teardown fallbacks) update [`LIVE`] directly.
//!
//! **Snapshot semantics:** Because `LIVE + sum(pending_live)` conserves every byte across shards
//! (including after threads exit), [`live_bytes`] and [`heap`] are exact when the process is
//! quiescent. Under concurrent allocation/free activity across threads, they are best-effort
//! rather than a stop-the-world snapshot: because `LIVE`, each shard's `pending_live`, and the
//! `swap(0)` / `LIVE.fetch_add` transfer are separate atomic operations, concurrent reads can
//! overestimate or underestimate live memory (clamped non-negative), and `FLUSH_STEP` is a flush
//! trigger threshold rather than a strict error bound. `Heap::peak` is monotonically
//! non-decreasing, always `>= Heap::live`, and may permanently retain a concurrent overestimate
//! observed by [`heap`] or miss transient spikes below [`FLUSH_STEP`] between flushes and [`heap`]
//! calls.
//!
//! ```
//! #[cfg(debug_assertions)]
//! #[global_allocator]
//! static ALLOC: procwatch::alloc::Counting = procwatch::alloc::Counting::system();
//! # fn main() {}
//! ```
//!
//! Tags attribute heap to threads: `procwatch::alloc::tag_thread("audio")` at a thread's start
//! counts what that thread allocates minus what it frees. A producer whose buffer is freed
//! elsewhere still shows; that's the point.
//!
//! [`thread_allocations`] counts this thread's allocations, so a test can assert a hot path
//! allocates nothing while other tests run in parallel. [`thread_allocated_bytes`] counts the
//! bytes they asked for, for a per-frame allocation figure.

#[cfg(feature = "alloc-sites")]
pub mod sites;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{
    AtomicI64, AtomicPtr, AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};

/// A block at least this big counts as "big": a buffer worth naming in a warning.
pub const BIG: usize = 64 << 20;
/// Thread tags there's room for; more fall into tag 0, "untagged".
pub const TAGS: usize = 16;

/// Power-of-two shard count; 64 avoids collisions across common worker pools (~16 KiB BSS).
#[cfg(not(target_arch = "wasm32"))]
const SHARDS: usize = 64;
#[cfg(target_arch = "wasm32")]
const SHARDS: usize = 1;

const _: () = assert!(SHARDS.is_power_of_two() && SHARDS <= u8::MAX as usize);

/// Per-shard `pending_live` trigger threshold before flushing into [`LIVE`] and updating
/// [`PEAK`]. Requests with `|delta| >= FLUSH_STEP` update [`LIVE`] directly; this is a flush
/// trigger threshold, not a strict bound on concurrent read skew.
const FLUSH_STEP: i64 = 64 << 10;

/// Sentinel stored in [`ThreadCounters::shard`] before a thread claims its shard.
const UNASSIGNED_SHARD: u8 = u8::MAX;

#[repr(align(128))]
struct AlignedU64(AtomicU64);

#[repr(align(128))]
struct AlignedI64(AtomicI64);

#[repr(align(128))]
struct AlignedUsize(AtomicUsize);

/// One 128-byte-aligned counter shard (matches Apple Silicon L1/L2 lines and covers 64-byte
/// x86-64 lines) so concurrent threads do not false-share the hot counter words.
/// `#[repr(C)]` keeps `allocs`, `pending_live`, `largest`, `big_live`, `big_blocks`, and
/// `tag_net[0..11]` on the first 128-byte line.
#[repr(C, align(128))]
struct Shard {
    allocs: AtomicU64,
    pending_live: AtomicI64,
    largest: AtomicUsize,
    big_live: AtomicI64,
    big_blocks: AtomicI64,
    tag_net: [AtomicI64; TAGS],
}

impl Shard {
    const fn new() -> Self {
        Self {
            allocs: AtomicU64::new(0),
            pending_live: AtomicI64::new(0),
            largest: AtomicUsize::new(0),
            big_live: AtomicI64::new(0),
            big_blocks: AtomicI64::new(0),
            tag_net: [const { AtomicI64::new(0) }; TAGS],
        }
    }
}

static INSTALLED: AlignedU64 = AlignedU64(AtomicU64::new(0));
static NEXT_SHARD: AlignedU64 = AlignedU64(AtomicU64::new(0));
static LIVE: AlignedI64 = AlignedI64(AtomicI64::new(0));
static PEAK: AlignedI64 = AlignedI64(AtomicI64::new(0));
static ACTIVE_TAGS: AlignedUsize = AlignedUsize(AtomicUsize::new(1));
static TAG_NAMES: [AtomicPtr<&'static str>; TAGS] =
    [const { AtomicPtr::new(std::ptr::null_mut()) }; TAGS];
static SHARD_TABLE: [Shard; SHARDS] = [const { Shard::new() }; SHARDS];

struct ThreadCounters {
    shard: Cell<u8>,
    tag: Cell<u8>,
    allocs: Cell<u64>,
    bytes: Cell<u64>,
    dealloc_bytes: Cell<u64>,
}

impl ThreadCounters {
    const fn new() -> Self {
        Self {
            shard: Cell::new(UNASSIGNED_SHARD),
            tag: Cell::new(0),
            allocs: Cell::new(0),
            bytes: Cell::new(0),
            dealloc_bytes: Cell::new(0),
        }
    }
}

thread_local! {
    static THREAD_COUNTERS: ThreadCounters = const { ThreadCounters::new() };
}

/// Notes that [`Counting`] serves requests; after the first, a read that keeps the flag's cache
/// line shared rather than a store to it on every call.
#[cold]
#[inline(never)]
fn installed() {
    if INSTALLED.0.load(Relaxed) == 0 {
        INSTALLED.0.store(1, Release);
    }
}

#[cold]
#[inline(never)]
fn init_thread_shard(c: &ThreadCounters) -> usize {
    installed();
    let id = NEXT_SHARD.0.fetch_add(1, Release);
    let idx = (id as usize) & (SHARDS - 1);
    c.shard.set(idx as u8);
    idx
}

#[inline]
fn active_shards() -> usize {
    NEXT_SHARD.0.load(Acquire).clamp(1, SHARDS as u64) as usize
}

#[inline]
fn active_tags() -> usize {
    ACTIVE_TAGS.0.load(Acquire).clamp(1, TAGS)
}

#[inline]
fn refresh_peak(live: i64) -> i64 {
    let cur = PEAK.0.load(Relaxed);
    if live > cur {
        PEAK.0.fetch_max(live, Relaxed).max(live)
    } else {
        cur
    }
}

#[inline]
fn sum_live_clamped() -> i64 {
    let shards = active_shards();
    let mut total = LIVE.0.load(Relaxed);
    for shard in &SHARD_TABLE[..shards] {
        total = total.wrapping_add(shard.pending_live.load(Relaxed));
    }
    total.max(0)
}

#[cold]
#[inline(never)]
fn flush_shard_live(shard: &Shard) {
    let delta = shard.pending_live.swap(0, Relaxed);
    if delta != 0 {
        let live = LIVE.0.fetch_add(delta, Relaxed).wrapping_add(delta);
        if delta > 0 {
            refresh_peak(live);
        }
    }
}

#[cold]
#[inline(never)]
fn flush_direct_live(delta: i64) {
    let live = LIVE.0.fetch_add(delta, Relaxed).wrapping_add(delta);
    if delta > 0 {
        refresh_peak(live);
    }
}

#[inline]
fn record_live_delta(shard: &Shard, delta: i64) {
    if delta.unsigned_abs() >= FLUSH_STEP as u64 {
        flush_direct_live(delta);
        return;
    }
    let pending = shard.pending_live.fetch_add(delta, Relaxed).wrapping_add(delta);
    if pending.unsigned_abs() >= FLUSH_STEP as u64 {
        flush_shard_live(shard);
    }
}

#[inline]
fn note_largest_and_big_alloc(shard: &Shard, size: usize, delta: i64) {
    if size > shard.largest.load(Relaxed) {
        shard.largest.fetch_max(size, Relaxed);
    }
    if size >= BIG {
        shard.big_live.fetch_add(delta, Relaxed);
        shard.big_blocks.fetch_add(1, Relaxed);
    }
}

// Keep the three `GlobalAlloc` accounting hooks outlined (and not `#[cold]`) so ThinLTO does not
// duplicate TLS and shard updates into every allocation, reallocation, and `Drop` caller.
#[inline(never)]
fn on_alloc(size: usize) {
    let res = THREAD_COUNTERS.try_with(|c| {
        let raw = c.shard.get() as usize;
        let idx = if raw < SHARDS { raw } else { init_thread_shard(c) };
        let tag = c.tag.get() as usize;
        c.allocs.set(c.allocs.get().wrapping_add(1));
        c.bytes.set(c.bytes.get().wrapping_add(size as u64));
        let shard = &SHARD_TABLE[idx];
        let delta = size as i64;
        shard.allocs.fetch_add(1, Relaxed);
        shard.tag_net[tag].fetch_add(delta, Relaxed);
        record_live_delta(shard, delta);
        note_largest_and_big_alloc(shard, size, delta);
    });
    if res.is_err() {
        on_alloc_fallback(size);
    }
}

#[cold]
#[inline(never)]
fn on_alloc_fallback(size: usize) {
    installed();
    let shard = &SHARD_TABLE[0];
    let delta = size as i64;
    shard.allocs.fetch_add(1, Relaxed);
    shard.tag_net[0].fetch_add(delta, Relaxed);
    flush_direct_live(delta);
    note_largest_and_big_alloc(shard, size, delta);
}

#[inline(never)]
fn on_dealloc(size: usize) {
    let res = THREAD_COUNTERS.try_with(|c| {
        let raw = c.shard.get() as usize;
        let idx = if raw < SHARDS { raw } else { init_thread_shard(c) };
        let tag = c.tag.get() as usize;
        c.dealloc_bytes.set(c.dealloc_bytes.get().wrapping_add(size as u64));
        let shard = &SHARD_TABLE[idx];
        let delta = size as i64;
        shard.tag_net[tag].fetch_sub(delta, Relaxed);
        record_live_delta(shard, -delta);
        if size >= BIG {
            shard.big_live.fetch_sub(delta, Relaxed);
            shard.big_blocks.fetch_sub(1, Relaxed);
        }
    });
    if res.is_err() {
        on_dealloc_fallback(size);
    }
}

#[cold]
#[inline(never)]
fn on_dealloc_fallback(size: usize) {
    let shard = &SHARD_TABLE[0];
    let delta = size as i64;
    shard.tag_net[0].fetch_sub(delta, Relaxed);
    flush_direct_live(-delta);
    if size >= BIG {
        shard.big_live.fetch_sub(delta, Relaxed);
        shard.big_blocks.fetch_sub(1, Relaxed);
    }
}

#[inline(never)]
fn on_realloc(old_size: usize, new_size: usize) {
    let res = THREAD_COUNTERS.try_with(|c| {
        let raw = c.shard.get() as usize;
        let idx = if raw < SHARDS { raw } else { init_thread_shard(c) };
        let tag = c.tag.get() as usize;
        c.allocs.set(c.allocs.get().wrapping_add(1));
        c.bytes.set(c.bytes.get().wrapping_add(new_size as u64));
        c.dealloc_bytes.set(c.dealloc_bytes.get().wrapping_add(old_size as u64));
        let shard = &SHARD_TABLE[idx];
        shard.allocs.fetch_add(1, Relaxed);
        let delta = new_size as i64 - old_size as i64;
        if delta != 0 {
            shard.tag_net[tag].fetch_add(delta, Relaxed);
            record_live_delta(shard, delta);
        }
        if new_size > shard.largest.load(Relaxed) {
            shard.largest.fetch_max(new_size, Relaxed);
        }
        if (old_size | new_size) >= BIG {
            if old_size >= BIG {
                shard.big_live.fetch_sub(old_size as i64, Relaxed);
                shard.big_blocks.fetch_sub(1, Relaxed);
            }
            if new_size >= BIG {
                shard.big_live.fetch_add(new_size as i64, Relaxed);
                shard.big_blocks.fetch_add(1, Relaxed);
            }
        }
    });
    if res.is_err() {
        on_dealloc_fallback(old_size);
        on_alloc_fallback(new_size);
    }
}

/// Allocation requests, gross allocated bytes, and freed bytes observed on one thread.
///
/// Counts every successful `alloc`, `alloc_zeroed`, and `realloc` (a `realloc` counts as one
/// request for its full new size in `bytes` and its previous size in `dealloc_bytes`), plus
/// every `dealloc` in `dealloc_bytes`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ThreadTraffic {
    pub requests: u64,
    pub bytes: u64,
    pub dealloc_bytes: u64,
}

impl ThreadTraffic {
    /// Gross allocated bytes (`self.bytes`).
    #[inline]
    pub const fn alloc_bytes(self) -> u64 {
        self.bytes
    }

    /// Signed net retained bytes on this thread (`bytes - dealloc_bytes`), clamped to `i64`.
    #[inline]
    pub fn net_bytes(self) -> i64 {
        (i128::from(self.bytes) - i128::from(self.dealloc_bytes))
            .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
    }

    /// Wrapping delta between two monotonic snapshots taken on the same thread (`self - start`).
    #[inline]
    pub const fn delta_since(self, start: Self) -> Self {
        Self {
            requests: self.requests.wrapping_sub(start.requests),
            bytes: self.bytes.wrapping_sub(start.bytes),
            dealloc_bytes: self.dealloc_bytes.wrapping_sub(start.dealloc_bytes),
        }
    }

    /// Saturating sum of two traffic deltas.
    #[inline]
    pub const fn saturating_add(self, other: Self) -> Self {
        Self {
            requests: self.requests.saturating_add(other.requests),
            bytes: self.bytes.saturating_add(other.bytes),
            dealloc_bytes: self.dealloc_bytes.saturating_add(other.dealloc_bytes),
        }
    }
}

/// Allocations (and reallocations) made on this thread so far; 0 unless [`Counting`] is the
/// global allocator.
pub fn thread_allocations() -> u64 {
    THREAD_COUNTERS.try_with(|c| c.allocs.get()).unwrap_or(0)
}

/// Bytes this thread has asked for so far: every successful alloc, alloc_zeroed and realloc
/// (a realloc counts its whole new size), frees not subtracted. Traffic, not live heap.
/// `None` until [`Counting`] has served a request, so a missing allocator never reads as zero.
pub fn thread_allocated_bytes() -> Option<u64> {
    if INSTALLED.0.load(Acquire) == 0 {
        return None;
    }
    THREAD_COUNTERS.try_with(|c| c.bytes.get()).ok()
}

/// Bytes this thread has freed so far: every `dealloc` and the previous size of every successful
/// `realloc`. `None` until [`Counting`] has served a request or if thread-local storage is
/// unavailable. Never allocates.
pub fn thread_dealloc_bytes() -> Option<u64> {
    if INSTALLED.0.load(Acquire) == 0 {
        return None;
    }
    THREAD_COUNTERS.try_with(|c| c.dealloc_bytes.get()).ok()
}

/// Non-resetting allocation traffic on this thread so far.
///
/// Returns `None` until [`Counting`] has served a request or if thread-local storage is
/// unavailable. Never allocates.
pub fn thread_traffic() -> Option<ThreadTraffic> {
    if INSTALLED.0.load(Acquire) == 0 {
        return None;
    }
    THREAD_COUNTERS
        .try_with(|c| ThreadTraffic {
            requests: c.allocs.get(),
            bytes: c.bytes.get(),
            dealloc_bytes: c.dealloc_bytes.get(),
        })
        .ok()
}

/// Live heap bytes currently counted by [`Counting`] across the process, or `None` until
/// [`Counting`] has served a request. Unlike [`heap`], never allocates or enumerates tags.
///
/// Exact when quiescent; under concurrent allocation/free activity, best-effort (can
/// overestimate or underestimate live memory due to separate atomic reads/flushes) and clamped
/// non-negative.
pub fn live_bytes() -> Option<i64> {
    if INSTALLED.0.load(Acquire) == 0 {
        return None;
    }
    Some(sum_live_clamped())
}

pub struct Counting<A = System> {
    inner: A,
}

impl Counting<System> {
    pub const fn system() -> Self {
        Counting { inner: System }
    }
}

impl<A> Counting<A> {
    pub const fn new(inner: A) -> Self {
        Counting { inner }
    }
}

// SAFETY: every call goes straight to `inner`; the counters never touch the heap.
#[allow(unsafe_code)]
unsafe impl<A: GlobalAlloc> GlobalAlloc for Counting<A> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwards the caller's `GlobalAlloc::alloc` contract and valid `layout` to `inner`.
        let p = unsafe { self.inner.alloc(layout) };
        if !p.is_null() {
            on_alloc(layout.size());
            #[cfg(feature = "alloc-sites")]
            sites::allocated(p, layout.size());
        } else {
            installed();
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwards the caller's `GlobalAlloc::alloc_zeroed` contract and valid `layout` to `inner`.
        let p = unsafe { self.inner.alloc_zeroed(layout) };
        if !p.is_null() {
            on_alloc(layout.size());
            #[cfg(feature = "alloc-sites")]
            sites::allocated(p, layout.size());
        } else {
            installed();
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        #[cfg(feature = "alloc-sites")]
        sites::freed(ptr);
        // SAFETY: caller guarantees `ptr` was allocated by `inner` with `layout` and is no longer used.
        unsafe { self.inner.dealloc(ptr, layout) };
        on_dealloc(layout.size());
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        #[cfg(feature = "alloc-sites")]
        sites::freed(ptr);
        // SAFETY: caller guarantees `ptr` was allocated by `inner` with `layout` and `new_size` meets `GlobalAlloc::realloc`.
        let p = unsafe { self.inner.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            on_realloc(layout.size(), new_size);
            #[cfg(feature = "alloc-sites")]
            sites::allocated(p, new_size);
        }
        p
    }
}

/// Counts this thread's heap under `name` from now on (net bytes: allocated minus freed here).
#[allow(unsafe_code)]
pub fn tag_thread(name: &'static str) {
    let index = (1..TAGS)
        .find(|&i| {
            let seen = TAG_NAMES[i].load(Acquire);
            if !seen.is_null() {
                // SAFETY: only ever set from a leaked `&'static str` box below.
                return unsafe { *seen } == name;
            }
            let fresh = Box::into_raw(Box::new(name));
            match TAG_NAMES[i].compare_exchange(std::ptr::null_mut(), fresh, Release, Acquire) {
                Ok(_) => true,
                Err(other) => {
                    // SAFETY: `fresh` was never shared.
                    drop(unsafe { Box::from_raw(fresh) });
                    // SAFETY: `other` was loaded with Acquire from `TAG_NAMES[i]`, which only stores leaked `&'static str` boxes.
                    unsafe { *other == name }
                }
            }
        })
        .unwrap_or(0);
    if index > 0 {
        ACTIVE_TAGS.0.fetch_max(index + 1, Release);
    }
    THREAD_COUNTERS.with(|c| c.tag.set(index as u8));
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Heap {
    pub live: i64,
    pub peak: i64,
    pub allocations: u64,
    pub largest: usize,
    /// Bytes, and blocks, held in allocations of at least [`BIG`].
    pub big_live: i64,
    pub big_blocks: i64,
    /// Net bytes per thread tag, biggest first; "untagged" is everything else.
    pub tags: Vec<(&'static str, i64)>,
}

/// The counters, or `None` when [`Counting`] isn't the global allocator.
///
/// Exact when quiescent; under concurrent allocation/free activity across threads, `live`,
/// `allocations`, and per-tag sums are best-effort (not a stop-the-world snapshot and may
/// overestimate or underestimate), `live` is clamped non-negative, and `peak` is monotonically
/// non-decreasing with `peak >= live` (and may permanently retain a concurrent overestimate).
#[allow(unsafe_code)]
pub fn heap() -> Option<Heap> {
    if INSTALLED.0.load(Acquire) == 0 {
        return None;
    }
    let shards = active_shards();
    let tag_count = active_tags();
    let mut allocations = 0u64;
    let mut largest = 0usize;
    let mut big_live = 0i64;
    let mut big_blocks = 0i64;
    let mut tag_totals = [0i64; TAGS];
    for shard in &SHARD_TABLE[..shards] {
        allocations = allocations.wrapping_add(shard.allocs.load(Relaxed));
        largest = largest.max(shard.largest.load(Relaxed));
        big_live = big_live.wrapping_add(shard.big_live.load(Relaxed));
        big_blocks = big_blocks.wrapping_add(shard.big_blocks.load(Relaxed));
        for (dst, src) in tag_totals[..tag_count].iter_mut().zip(&shard.tag_net[..tag_count]) {
            *dst = dst.wrapping_add(src.load(Relaxed));
        }
    }
    let live = sum_live_clamped();
    let peak = refresh_peak(live);
    let mut tags: Vec<(&'static str, i64)> = Vec::with_capacity(tag_count);
    tags.extend((0..tag_count).filter_map(|i| {
        let name = match i {
            0 => "untagged",
            _ => {
                let p = TAG_NAMES[i].load(Acquire);
                if p.is_null() {
                    return None;
                }
                // SAFETY: as in `tag_thread`.
                unsafe { *p }
            }
        };
        Some((name, tag_totals[i]))
    }));
    tags.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    Some(Heap { live, peak, allocations, largest, big_live, big_blocks, tags })
}
