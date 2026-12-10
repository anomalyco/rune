//! Detect the allocator by comparing arena and mmap counters across allocation probes.

use std::alloc::Layout;

/// Primary probe block size (32 KiB): above glibc's 1,032 B tcache limit and below its 128 KiB
/// `MMAP_THRESHOLD`, so a quiet glibc-backed Rust global allocator reflects it in `uordblks`
/// without making an `mmap` syscall.
pub(in crate::window::state) const PROBE_SIZE: usize = 32 * 1024;

const PROBE_MAX_DELTA: usize = 1 << 30;
const PROBE_ATTEMPTS: usize = 8;
/// Matching alloc+dealloc pairs required to confirm glibc (rejects single-attempt coincidental
/// C-library spikes under a foreign allocator).
const PROBE_REQUIRED_HITS: usize = 2;
/// Consecutive zero-movement attempts required to classify a tier as definitively non-glibc.
const PROBE_QUIET_MISS_LIMIT: usize = 2;

/// Split glibc accounting snapshot so arena churn (`uordblks`) cannot cancel mmap probes
/// (`hblkhd`) or vice versa.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window::state) struct HeapSample {
    /// Non-mmapped allocated arena bytes (`uordblks`).
    pub(in crate::window::state) arena_used: usize,
    /// Mmapped region bytes (`hblkhd`).
    pub(in crate::window::state) mmap_used: usize,
}

/// Classification returned by the runtime glibc allocator probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window::state) enum ProbeOutcome {
    /// The same counter rose on `alloc` and dropped on `dealloc` by at least `min_delta` within
    /// a single attempt, repeated [`PROBE_REQUIRED_HITS`] times.
    Confirmed,
    /// Consecutive completed attempts saw zero movement on both glibc counters.
    NotGlibc,
    /// Concurrent glibc traffic moved a counter without confirming the probe.
    Inconclusive,
    /// Every probe allocation returned null before completing a sample.
    AllocFailed,
}

/// Escalating probe sizes used by [`probe_glibc_tiers`].
#[derive(Clone, Copy, Debug)]
pub(in crate::window::state) struct ProbeSizes {
    pub(in crate::window::state) primary: usize,
    pub(in crate::window::state) mmap: usize,
    pub(in crate::window::state) low_mem: Option<usize>,
}

/// Process-wide cache for the runtime glibc probe that caches definitive results permanently
/// while letting noisy [`ProbeOutcome::Inconclusive`] turns retry on later calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window::state) enum ProbeCache<T> {
    /// Unprobed, or the previous probe saw concurrent noise and stayed inconclusive.
    Unknown,
    /// Confirmed glibc-backed Rust global allocator.
    Glibc(T),
    /// Confirmed non-glibc allocator (or required glibc symbols are unavailable).
    NotGlibc,
}

impl<T: Copy> ProbeCache<T> {
    /// Returns the cached result or runs `probe` (`None` means required glibc symbols are absent).
    pub(in crate::window::state) fn resolve(
        &mut self,
        probe: impl FnOnce() -> Option<(ProbeOutcome, T)>,
    ) -> Option<T> {
        match *self {
            Self::Glibc(value) => Some(value),
            Self::NotGlibc => None,
            Self::Unknown => match probe() {
                Some((ProbeOutcome::Confirmed, value)) => {
                    *self = Self::Glibc(value);
                    Some(value)
                }
                Some((ProbeOutcome::NotGlibc, _)) | None => {
                    *self = Self::NotGlibc;
                    None
                }
                Some((ProbeOutcome::Inconclusive | ProbeOutcome::AllocFailed, _)) => None,
            },
        }
    }
}

#[inline]
fn delta_matches(before: usize, during: usize, after: usize, min_delta: usize, mask: usize) -> bool {
    let grew = during.wrapping_sub(before) & mask;
    let shrank = during.wrapping_sub(after) & mask;
    (min_delta..PROBE_MAX_DELTA).contains(&grew) && (min_delta..PROBE_MAX_DELTA).contains(&shrank)
}

/// Single-counter convenience wrapper around [`probe_glibc_samples`] for unit tests.
#[cfg(test)]
pub(in crate::window::state) fn probe_glibc_used(
    mask: usize,
    sample_used: impl Fn() -> usize,
    alloc: impl Fn(Layout) -> *mut u8,
    dealloc: impl Fn(*mut u8, Layout),
) -> bool {
    let sample = || HeapSample { arena_used: sample_used(), mmap_used: 0 };
    let on_retry = |_, _| std::thread::yield_now();
    probe_glibc_samples(PROBE_SIZE, PROBE_SIZE, mask, &sample, &alloc, &dealloc, &on_retry)
        == ProbeOutcome::Confirmed
}

/// Core allocator probe shared by the Linux/glibc runtime check and cross-platform unit tests.
///
/// Allocates `size` bytes via `alloc`, touches only the first and last bytes with volatile writes
/// (faulting at most two pages even for multi-megabyte mmap allocations), and checks whether
/// `mmap_used` (`hblkhd`) or `arena_used` (`uordblks`) independently grows and drops by at least
/// `min_delta` (masked with `mask`) in the same attempt. Requires [`PROBE_REQUIRED_HITS`] matches
/// to confirm glibc, exits early as [`ProbeOutcome::NotGlibc`] after [`PROBE_QUIET_MISS_LIMIT`]
/// consecutive zero-movement attempts, and reports [`ProbeOutcome::Inconclusive`] when concurrent
/// glibc traffic hides the probe.
#[allow(unsafe_code)]
pub(in crate::window::state) fn probe_glibc_samples(
    size: usize,
    min_delta: usize,
    mask: usize,
    sample: &impl Fn() -> HeapSample,
    alloc: &impl Fn(Layout) -> *mut u8,
    dealloc: &impl Fn(*mut u8, Layout),
    on_retry: &impl Fn(usize, bool),
) -> ProbeOutcome {
    if size == 0 || min_delta == 0 || min_delta >= PROBE_MAX_DELTA {
        return ProbeOutcome::Inconclusive;
    }
    let Ok(layout) = Layout::from_size_align(size, 8) else {
        return ProbeOutcome::Inconclusive;
    };
    let mut hits = 0usize;
    let mut quiet_misses = 0usize;
    let mut completed = 0usize;
    let mut saw_noise = false;
    for attempt in 0..PROBE_ATTEMPTS {
        if attempt > 0 {
            on_retry(attempt, saw_noise);
        }
        let before = sample();
        let ptr = alloc(layout);
        if ptr.is_null() {
            continue;
        }
        // SAFETY: `ptr` is a non-null `size`-byte allocation from `alloc(layout)` and `size > 0`.
        unsafe {
            std::ptr::write_volatile(ptr, 0xA5);
            std::ptr::write_volatile(ptr.add(size - 1), 0x5A);
        }
        std::hint::black_box(ptr);
        let during = sample();
        dealloc(ptr, layout);
        let after = sample();
        completed += 1;

        let matched =
            delta_matches(before.mmap_used, during.mmap_used, after.mmap_used, min_delta, mask)
                || delta_matches(
                    before.arena_used,
                    during.arena_used,
                    after.arena_used,
                    min_delta,
                    mask,
                );
        if matched {
            hits += 1;
            if hits >= PROBE_REQUIRED_HITS {
                return ProbeOutcome::Confirmed;
            }
            quiet_misses = 0;
            continue;
        }

        let moved = ((during.arena_used ^ before.arena_used) & mask) != 0
            || ((after.arena_used ^ during.arena_used) & mask) != 0
            || ((during.mmap_used ^ before.mmap_used) & mask) != 0
            || ((after.mmap_used ^ during.mmap_used) & mask) != 0;
        if moved {
            saw_noise = true;
            quiet_misses = 0;
        } else {
            quiet_misses += 1;
            if !saw_noise && hits == 0 && quiet_misses >= PROBE_QUIET_MISS_LIMIT {
                return ProbeOutcome::NotGlibc;
            }
        }
    }
    if completed == 0 {
        ProbeOutcome::AllocFailed
    } else if saw_noise || hits > 0 || quiet_misses < PROBE_QUIET_MISS_LIMIT {
        ProbeOutcome::Inconclusive
    } else {
        ProbeOutcome::NotGlibc
    }
}

/// Runs the escalating allocator probe tiers: an exact `sizes.primary` check, followed by a large
/// `sizes.mmap` check with `size / 2` tolerance (plus `sizes.low_mem` only if `sizes.mmap` fails
/// to allocate).
pub(in crate::window::state) fn probe_glibc_tiers(
    sizes: ProbeSizes,
    mask: usize,
    sample: &impl Fn() -> HeapSample,
    alloc: &impl Fn(Layout) -> *mut u8,
    dealloc: &impl Fn(*mut u8, Layout),
    on_retry: &impl Fn(usize, bool),
) -> ProbeOutcome {
    let tier1 = probe_glibc_samples(
        sizes.primary,
        sizes.primary,
        mask,
        sample,
        alloc,
        dealloc,
        on_retry,
    );
    if tier1 == ProbeOutcome::Confirmed {
        return ProbeOutcome::Confirmed;
    }
    let tier2 = probe_glibc_samples(
        sizes.mmap,
        sizes.mmap / 2,
        mask,
        sample,
        alloc,
        dealloc,
        on_retry,
    );
    if tier2 != ProbeOutcome::AllocFailed {
        return tier2;
    }
    if let Some(low_mem) = sizes.low_mem {
        let tier3 =
            probe_glibc_samples(low_mem, low_mem / 2, mask, sample, alloc, dealloc, on_retry);
        if tier3 != ProbeOutcome::AllocFailed {
            return tier3;
        }
    }
    if tier1 == ProbeOutcome::NotGlibc {
        ProbeOutcome::NotGlibc
    } else {
        ProbeOutcome::Inconclusive
    }
}
