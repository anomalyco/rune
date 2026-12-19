//! A counting global allocator: live and peak heap bytes, the largest single request, and the
//! bytes held in big blocks, plus net bytes per thread tag. A few relaxed atomics per call.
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
use std::sync::atomic::{AtomicI64, AtomicPtr, AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed, Release}};

/// A block at least this big counts as "big": a buffer worth naming in a warning.
pub const BIG: usize = 64 << 20;
/// Thread tags there's room for; more fall into tag 0, "untagged".
pub const TAGS: usize = 16;

static INSTALLED: AtomicU64 = AtomicU64::new(0);
static LIVE: AtomicI64 = AtomicI64::new(0);
static PEAK: AtomicI64 = AtomicI64::new(0);
static ALLOCS: AtomicU64 = AtomicU64::new(0);
static LARGEST: AtomicUsize = AtomicUsize::new(0);
static BIG_LIVE: AtomicI64 = AtomicI64::new(0);
static BIG_BLOCKS: AtomicI64 = AtomicI64::new(0);
static TAG_NET: [AtomicI64; TAGS] = [const { AtomicI64::new(0) }; TAGS];
static TAG_NAMES: [AtomicPtr<&'static str>; TAGS] = [const { AtomicPtr::new(std::ptr::null_mut()) }; TAGS];

struct ThreadCounters {
    tag: Cell<u8>,
    allocs: Cell<u64>,
    bytes: Cell<u64>,
    dealloc_bytes: Cell<u64>,
}

impl ThreadCounters {
    const fn new() -> Self {
        Self {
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

fn counted(size: usize) {
    ALLOCS.fetch_add(1, Relaxed);
    THREAD_COUNTERS
        .try_with(|c| {
            c.allocs.set(c.allocs.get().wrapping_add(1));
            c.bytes.set(c.bytes.get().wrapping_add(size as u64));
        })
        .ok();
}

fn counted_dealloc(size: usize) {
    THREAD_COUNTERS
        .try_with(|c| c.dealloc_bytes.set(c.dealloc_bytes.get().wrapping_add(size as u64)))
        .ok();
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
    if INSTALLED.load(Relaxed) == 0 {
        return None;
    }
    THREAD_COUNTERS.try_with(|c| c.bytes.get()).ok()
}

/// Bytes this thread has freed so far: every `dealloc` and the previous size of every successful
/// `realloc`. `None` until [`Counting`] has served a request or if thread-local storage is
/// unavailable. Never allocates.
pub fn thread_dealloc_bytes() -> Option<u64> {
    if INSTALLED.load(Relaxed) == 0 {
        return None;
    }
    THREAD_COUNTERS.try_with(|c| c.dealloc_bytes.get()).ok()
}

/// Non-resetting allocation traffic on this thread so far.
///
/// Returns `None` until [`Counting`] has served a request or if thread-local storage is
/// unavailable. Never allocates.
pub fn thread_traffic() -> Option<ThreadTraffic> {
    if INSTALLED.load(Relaxed) == 0 {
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
pub fn live_bytes() -> Option<i64> {
    if INSTALLED.load(Relaxed) == 0 {
        return None;
    }
    Some(LIVE.load(Relaxed))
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

fn grew(size: usize) {
    let live = LIVE.fetch_add(size as i64, Relaxed) + size as i64;
    // A plain read first: the peak and the largest rarely move, and `fetch_max` is a locked
    // compare-and-swap loop on every call.
    if live > PEAK.load(Relaxed) {
        PEAK.fetch_max(live, Relaxed);
    }
    if size > LARGEST.load(Relaxed) {
        LARGEST.fetch_max(size, Relaxed);
    }
    if size >= BIG {
        BIG_LIVE.fetch_add(size as i64, Relaxed);
        BIG_BLOCKS.fetch_add(1, Relaxed);
    }
    // `try_with`: a thread's last frees run after its locals are gone.
    let tag = THREAD_COUNTERS.try_with(|c| c.tag.get()).unwrap_or(0) as usize;
    TAG_NET[tag].fetch_add(size as i64, Relaxed);
}

/// Notes that [`Counting`] serves requests; after the first, a read that keeps the flag's cache
/// line shared rather than a store to it on every call.
fn installed() {
    if INSTALLED.load(Relaxed) == 0 {
        INSTALLED.store(1, Relaxed);
    }
}

fn shrank(size: usize) {
    LIVE.fetch_sub(size as i64, Relaxed);
    if size >= BIG {
        BIG_LIVE.fetch_sub(size as i64, Relaxed);
        BIG_BLOCKS.fetch_sub(1, Relaxed);
    }
    let tag = THREAD_COUNTERS.try_with(|c| c.tag.get()).unwrap_or(0) as usize;
    TAG_NET[tag].fetch_sub(size as i64, Relaxed);
}

// SAFETY: every call goes straight to `inner`; the counters never touch the heap.
#[allow(unsafe_code)]
unsafe impl<A: GlobalAlloc> GlobalAlloc for Counting<A> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        installed();
        // SAFETY: forwards the caller's `GlobalAlloc::alloc` contract and valid `layout` to `inner`.
        let p = unsafe { self.inner.alloc(layout) };
        if !p.is_null() {
            counted(layout.size());
            grew(layout.size());
            #[cfg(feature = "alloc-sites")]
            sites::allocated(p, layout.size());
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        installed();
        // SAFETY: forwards the caller's `GlobalAlloc::alloc_zeroed` contract and valid `layout` to `inner`.
        let p = unsafe { self.inner.alloc_zeroed(layout) };
        if !p.is_null() {
            counted(layout.size());
            grew(layout.size());
            #[cfg(feature = "alloc-sites")]
            sites::allocated(p, layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        #[cfg(feature = "alloc-sites")]
        sites::freed(ptr);
        // SAFETY: caller guarantees `ptr` was allocated by `inner` with `layout` and is no longer used.
        unsafe { self.inner.dealloc(ptr, layout) };
        counted_dealloc(layout.size());
        shrank(layout.size());
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        #[cfg(feature = "alloc-sites")]
        sites::freed(ptr);
        // SAFETY: caller guarantees `ptr` was allocated by `inner` with `layout` and `new_size` meets `GlobalAlloc::realloc`.
        let p = unsafe { self.inner.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            counted(new_size);
            counted_dealloc(layout.size());
            shrank(layout.size());
            grew(new_size);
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
#[allow(unsafe_code)]
pub fn heap() -> Option<Heap> {
    if INSTALLED.load(Relaxed) == 0 {
        return None;
    }
    let mut tags: Vec<(&'static str, i64)> = Vec::with_capacity(TAGS);
    tags.extend(
        (0..TAGS).filter_map(|i| {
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
            Some((name, TAG_NET[i].load(Relaxed)))
        }),
    );
    tags.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    Some(Heap {
        live: LIVE.load(Relaxed),
        peak: PEAK.load(Relaxed),
        allocations: ALLOCS.load(Relaxed),
        largest: LARGEST.load(Relaxed),
        big_live: BIG_LIVE.load(Relaxed),
        big_blocks: BIG_BLOCKS.load(Relaxed),
        tags,
    })
}
