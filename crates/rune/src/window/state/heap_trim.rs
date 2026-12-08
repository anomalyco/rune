//! Guarded Linux/glibc heap trimming after a window or overlay finishes resting.
//!
//! When a window or overlay settles at rest (after [`REST_AFTER`](super::rest::REST_AFTER) or
//! going out of sight), Rune frees off-screen text layouts, glyph runs, unused images, dormant
//! scene slots, and GPU caches. On macOS (`libmalloc`), Windows (`HeapAlloc`), and Firefox's
//! `mozjemalloc`, freed pages return to the OS automatically. On Linux with glibc, fragmented
//! free chunks in arenas stay resident in `VmRSS` until `malloc_trim(0)` runs.
//!
//! This module calls `malloc_trim(0)` once off the UI thread on Rune's shared task pool after
//! rest releases finish, guarded by:
//! - target gate: `#[cfg(all(target_os = "linux", target_env = "gnu"))]` (compiles to nothing
//!   on macOS, Windows, musl, Android, iOS, and `wasm32`);
//! - runtime allocator probe (`ProbeCache`): resolves `mallinfo2` (falling back to `mallinfo` for
//!   glibc < 2.33) and `malloc_trim` via `dlsym(RTLD_DEFAULT, ...)`, inspects `uordblks` (arena)
//!   and `hblkhd` (mmap) separately to avoid cross-channel cancellation, and requires two matching
//!   `alloc` rise / `dealloc` drop pairs — first with a 32 KiB probe (`>= 32 KiB`), escalating on
//!   concurrent noise to an mmap probe strictly above glibc's dynamic `MMAP_THRESHOLD` ceiling
//!   (64 MiB on 64-bit, 4 MiB on 32-bit, touching only two pages / ~8 KiB RSS, matching
//!   `>= size / 2` to tolerate concurrent frees without bumping `mp_.mmap_threshold`). Definitive
//!   results cache permanently; noisy inconclusive probes skip trimming without poisoning the
//!   cache — automatically skipping custom `#[global_allocator]`s (mimalloc, jemalloc) and
//!   `LD_PRELOAD` allocators unless opted in via
//!   [`App::trim_c_heap_at_rest(true)`](crate::App::trim_c_heap_at_rest) (which resolves glibc's
//!   `malloc_trim` directly via `dlsym(RTLD_DEFAULT, ...)` to trim C-library arenas);
//! - explicit state machine (`TrimState`): coalesces concurrent multi-window/overlay rests and
//!   enforces a 30 s cooldown (`TRIM_MIN_GAP`), running once per rest and never on a periodic idle
//!   timer;
//! - opt-outs: [`App::trim_heap_at_rest(false)`](crate::App::trim_heap_at_rest) and
//!   `RUNE_MALLOC_TRIM=0`.

#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
use std::alloc::Layout;
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
use std::time::Duration;

#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
use crate::machine::Effects;
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
use crate::time::Instant;

/// Minimum cooldown between completed `malloc_trim(0)` runs across all windows and overlays.
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
pub(crate) const TRIM_MIN_GAP: Duration = Duration::from_secs(30);

/// Primary probe block size (32 KiB): above glibc's 1,032 B tcache limit and below its 128 KiB
/// `MMAP_THRESHOLD`, so a quiet glibc-backed Rust global allocator reflects it in `uordblks`
/// without making an `mmap` syscall.
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
pub(super) const PROBE_SIZE: usize = 32 * 1024;
/// Large fallback probe size strictly above glibc's `DEFAULT_MMAP_THRESHOLD_MAX` (32 MiB on
/// 64-bit, 512 KiB on 32-bit): glibc always serves it via `mmap` directly into `hblkhd` without
/// raising `mp_.mmap_threshold` or bloating arenas, while touching only the first and last bytes
/// faults at most two pages (~8 KiB RSS).
#[cfg(all(target_os = "linux", target_env = "gnu", target_pointer_width = "64"))]
const PROBE_MMAP_SIZE: usize = 64 * 1024 * 1024;
#[cfg(all(target_os = "linux", target_env = "gnu", not(target_pointer_width = "64")))]
const PROBE_MMAP_SIZE: usize = 4 * 1024 * 1024;
/// Last-resort 64-bit fallback used only when `PROBE_MMAP_SIZE` returns null (for example under a
/// tight `RLIMIT_AS`).
#[cfg(all(target_os = "linux", target_env = "gnu", target_pointer_width = "64"))]
const PROBE_LOW_MEM_FALLBACK_SIZE: Option<usize> = Some(4 * 1024 * 1024);
#[cfg(all(target_os = "linux", target_env = "gnu", not(target_pointer_width = "64")))]
const PROBE_LOW_MEM_FALLBACK_SIZE: Option<usize> = None;
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
const PROBE_MAX_DELTA: usize = 1 << 30;
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
const PROBE_ATTEMPTS: usize = 8;
/// Matching alloc+dealloc pairs required to confirm glibc (rejects single-attempt coincidental
/// C-library spikes under a foreign allocator).
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
const PROBE_REQUIRED_HITS: usize = 2;
/// Consecutive zero-movement attempts required to classify a tier as definitively non-glibc.
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
const PROBE_QUIET_MISS_LIMIT: usize = 2;
/// Attempt index after which noisy retries sleep 1 ms so transient parallel bursts drain.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const PROBE_SLEEP_AFTER: usize = 4;

/// Process-wide enable flag (default `true`; cleared by `App::trim_heap_at_rest(false)`).
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
static TRIM_ENABLED: AtomicBool = AtomicBool::new(true);

/// Process-wide opt-in (default `false`; set by `App::trim_c_heap_at_rest(true)`) to trim
/// glibc's C-library arenas (Mesa/Vulkan, GLib/GIO, fontconfig) even when Rust's global
/// allocator is not glibc (e.g. mimalloc or jemalloc).
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
static TRIM_C_HEAP: AtomicBool = AtomicBool::new(false);

/// One-shot state machine for the startup post-compile background glibc heap trim.
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PostCompileTrim {
    #[default]
    Pending,
    Running,
    Done,
}

#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
impl PostCompileTrim {
    /// Transitions `Pending -> Running` and returns `true` once; returns `false` when already
    /// running or completed.
    pub(super) fn try_start(&mut self) -> bool {
        if *self == Self::Pending {
            *self = Self::Running;
            true
        } else {
            false
        }
    }

    /// Transitions `Running -> Done` after execution, or back to `Pending` if spawning the
    /// background task failed so a later compile may retry.
    pub(super) fn finish(&mut self, completed: bool) {
        if *self == Self::Running {
            *self = if completed { Self::Done } else { Self::Pending };
        }
    }
}

/// Explicit state machine for the process-wide background heap trim.
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrimState {
    /// No trim in flight; `last_done` records when the most recent trim completed.
    Idle { last_done: Option<Instant> },
    /// A `malloc-trim` task is currently scheduled or executing on the shared task pool.
    Running,
}

#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
impl Default for TrimState {
    fn default() -> Self {
        Self::Idle { last_done: None }
    }
}

/// Inputs to [`step`].
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrimEvent {
    /// A window or overlay finished its rest releases at `now`.
    Rested { now: Instant },
    /// The background `malloc_trim(0)` task finished at `now`.
    Finished { now: Instant },
}

/// Side effect requested by [`step`].
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrimEffect {
    /// Spawn one background `malloc_trim(0)` task on the shared task pool.
    Trim,
}

/// Pure transition for [`TrimState`]:
/// - first rest trims immediately;
/// - concurrent rests while `Running` coalesce into the in-flight trim;
/// - subsequent rests within [`TRIM_MIN_GAP`] (30 s) of `last_done` skip;
/// - once `TRIM_MIN_GAP` has elapsed, the next rest trims once.
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
pub(crate) fn step(state: &mut TrimState, event: TrimEvent) -> Effects<TrimEffect> {
    match (*state, event) {
        (TrimState::Idle { last_done: None }, TrimEvent::Rested { .. }) => {
            *state = TrimState::Running;
            Effects::one(TrimEffect::Trim)
        }
        (TrimState::Idle { last_done: Some(prev) }, TrimEvent::Rested { now })
            if now.saturating_duration_since(prev) >= TRIM_MIN_GAP =>
        {
            *state = TrimState::Running;
            Effects::one(TrimEffect::Trim)
        }
        (TrimState::Running, TrimEvent::Finished { now }) => {
            *state = TrimState::Idle { last_done: Some(now) };
            Effects::none()
        }
        (TrimState::Idle { .. }, TrimEvent::Rested { .. })
        | (TrimState::Running, TrimEvent::Rested { .. })
        | (TrimState::Idle { .. }, TrimEvent::Finished { .. }) => Effects::none(),
    }
}

/// Sets the process-wide opt-out flag behind [`App::trim_heap_at_rest`](crate::App::trim_heap_at_rest).
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
pub(crate) fn set_trim_enabled(enabled: bool) {
    TRIM_ENABLED.store(enabled, Ordering::Relaxed);
}

/// No-op off Linux/glibc in non-test builds.
#[cfg(not(any(test, all(target_os = "linux", target_env = "gnu"))))]
#[inline]
pub(crate) fn set_trim_enabled(_enabled: bool) {}

/// Sets the process-wide opt-in flag behind [`App::trim_c_heap_at_rest`](crate::App::trim_c_heap_at_rest).
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
pub(crate) fn set_trim_c_heap(enabled: bool) {
    TRIM_C_HEAP.store(enabled, Ordering::Relaxed);
}

/// No-op off Linux/glibc in non-test builds.
#[cfg(not(any(test, all(target_os = "linux", target_env = "gnu"))))]
#[inline]
pub(crate) fn set_trim_c_heap(_enabled: bool) {}

/// Whether trimming glibc's C-library arenas is opted in even under a custom Rust global allocator.
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
pub(crate) fn trim_c_heap_enabled() -> bool {
    TRIM_C_HEAP.load(Ordering::Relaxed)
}

/// Parses `RUNE_MALLOC_TRIM`: `"0"`, `"false"`, `"off"`, or `"no"` (case-insensitive)
/// disables trimming; unset, empty, or other values leave it allowed.
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
pub(super) fn env_allows_trim(value: Option<&str>) -> bool {
    let Some(raw) = value else { return true };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return true;
    }
    !matches!(trimmed.to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no")
}

/// Whether trimming is currently allowed by both the builder flag and `RUNE_MALLOC_TRIM`.
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
pub(crate) fn trim_enabled() -> bool {
    TRIM_ENABLED.load(Ordering::Relaxed)
        && env_allows_trim(crate::env::var("RUNE_MALLOC_TRIM").as_deref())
}

/// Split glibc accounting snapshot so arena churn (`uordblks`) cannot cancel mmap probes
/// (`hblkhd`) or vice versa.
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct HeapSample {
    /// Non-mmapped allocated arena bytes (`uordblks`).
    pub(super) arena_used: usize,
    /// Mmapped region bytes (`hblkhd`).
    pub(super) mmap_used: usize,
}

/// Classification returned by the runtime glibc allocator probe.
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProbeOutcome {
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
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
#[derive(Clone, Copy, Debug)]
pub(super) struct ProbeSizes {
    pub(super) primary: usize,
    pub(super) mmap: usize,
    pub(super) low_mem: Option<usize>,
}

/// Process-wide cache for the runtime glibc probe that caches definitive results permanently
/// while letting noisy [`ProbeOutcome::Inconclusive`] turns retry on later calls.
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProbeCache<T> {
    /// Unprobed, or the previous probe saw concurrent noise and stayed inconclusive.
    Unknown,
    /// Confirmed glibc-backed Rust global allocator.
    Glibc(T),
    /// Confirmed non-glibc allocator (or required glibc symbols are unavailable).
    NotGlibc,
}

#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
impl<T: Copy> ProbeCache<T> {
    /// Returns the cached result or runs `probe` (`None` means required glibc symbols are absent).
    pub(super) fn resolve(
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

#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
#[inline]
fn delta_matches(before: usize, during: usize, after: usize, min_delta: usize, mask: usize) -> bool {
    let grew = during.wrapping_sub(before) & mask;
    let shrank = during.wrapping_sub(after) & mask;
    (min_delta..PROBE_MAX_DELTA).contains(&grew) && (min_delta..PROBE_MAX_DELTA).contains(&shrank)
}

/// Single-counter convenience wrapper around [`probe_glibc_samples`] for unit tests.
#[cfg(test)]
pub(super) fn probe_glibc_used(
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
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
#[allow(unsafe_code)]
pub(super) fn probe_glibc_samples(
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
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
pub(super) fn probe_glibc_tiers(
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

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(unsafe_code)]
mod glibc {
    use super::{
        HeapSample, PROBE_LOW_MEM_FALLBACK_SIZE, PROBE_MMAP_SIZE, PROBE_SIZE, PROBE_SLEEP_AFTER,
        PostCompileTrim, ProbeCache, ProbeOutcome, ProbeSizes, TrimEffect, TrimEvent, TrimState,
        probe_glibc_tiers, step, trim_c_heap_enabled, trim_enabled,
    };
    use std::ffi::{CStr, c_int};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
    use std::time::Duration;

    /// `struct mallinfo2` from glibc `<malloc.h>` (glibc >= 2.33).
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Mallinfo2 {
        arena: usize,
        ordblks: usize,
        smblks: usize,
        hblks: usize,
        hblkhd: usize,
        usmblks: usize,
        fsmblks: usize,
        uordblks: usize,
        fordblks: usize,
        keepcost: usize,
    }

    /// Legacy `struct mallinfo` from glibc `<malloc.h>` (glibc < 2.33 fallback).
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Mallinfo {
        arena: c_int,
        ordblks: c_int,
        smblks: c_int,
        hblks: c_int,
        hblkhd: c_int,
        usmblks: c_int,
        fsmblks: c_int,
        uordblks: c_int,
        fordblks: c_int,
        keepcost: c_int,
    }

    type Mallinfo2Fn = unsafe extern "C" fn() -> Mallinfo2;
    type MallinfoFn = unsafe extern "C" fn() -> Mallinfo;
    type MallocTrimFn = unsafe extern "C" fn(pad: libc::size_t) -> c_int;

    struct Coordinator {
        state: Mutex<TrimState>,
        done: Condvar,
    }

    static GLIBC_TRIM: Mutex<ProbeCache<MallocTrimFn>> = Mutex::new(ProbeCache::Unknown);
    static GLIBC_C_TRIM: OnceLock<Option<MallocTrimFn>> = OnceLock::new();
    static COORD: OnceLock<Coordinator> = OnceLock::new();
    static POST_COMPILE: Mutex<PostCompileTrim> = Mutex::new(PostCompileTrim::Pending);
    static TRIM_CALLS: AtomicU64 = AtomicU64::new(0);
    static LAST_TRIM_NANOS: AtomicU64 = AtomicU64::new(0);

    fn coord() -> &'static Coordinator {
        COORD.get_or_init(|| Coordinator {
            state: Mutex::new(TrimState::default()),
            done: Condvar::new(),
        })
    }

    unsafe fn dlsym_default<F: Copy>(symbol: &CStr) -> Option<F> {
        debug_assert_eq!(size_of::<F>(), size_of::<*mut libc::c_void>());
        // SAFETY: `RTLD_DEFAULT` searches the default loaded symbol scope; `symbol` is
        // NUL-terminated.
        let ptr = unsafe { libc::dlsym(libc::RTLD_DEFAULT, symbol.as_ptr()) };
        if ptr.is_null() {
            return None;
        }
        // SAFETY: caller guarantees `F` matches the C ABI of `symbol` and `ptr` is non-null.
        Some(unsafe { std::mem::transmute_copy(&ptr) })
    }

    fn resolve_glibc_trim() -> Option<(ProbeOutcome, MallocTrimFn)> {
        // SAFETY: `malloc_trim` matches glibc `<malloc.h>` ABI.
        let trim_fn: MallocTrimFn = unsafe { dlsym_default(c"malloc_trim")? };
        // SAFETY: `mallinfo2` matches glibc `<malloc.h>` ABI.
        let info2 = unsafe { dlsym_default::<Mallinfo2Fn>(c"mallinfo2") };
        let sizes = ProbeSizes {
            primary: PROBE_SIZE,
            mmap: PROBE_MMAP_SIZE,
            low_mem: PROBE_LOW_MEM_FALLBACK_SIZE,
        };
        let alloc_fn = |layout| {
            // SAFETY: `layout` has non-zero size (`ProbeSizes`) and alignment 8.
            unsafe { std::alloc::alloc(layout) }
        };
        let dealloc_fn = |ptr, layout| {
            // SAFETY: `ptr` was returned by `std::alloc::alloc(layout)`.
            unsafe { std::alloc::dealloc(ptr, layout) };
        };
        let on_retry = |attempt: usize, saw_noise: bool| {
            if saw_noise && attempt >= PROBE_SLEEP_AFTER {
                std::thread::sleep(Duration::from_millis(1));
            } else {
                std::thread::yield_now();
            }
        };
        let outcome = if let Some(info2) = info2 {
            let sample = || {
                // SAFETY: `mallinfo2` takes no arguments and returns by value.
                let info = unsafe { info2() };
                HeapSample { arena_used: info.uordblks, mmap_used: info.hblkhd }
            };
            probe_glibc_tiers(sizes, usize::MAX, &sample, &alloc_fn, &dealloc_fn, &on_retry)
        } else if let Some(info1) = {
            // SAFETY: `mallinfo` matches glibc `<malloc.h>` ABI.
            unsafe { dlsym_default::<MallinfoFn>(c"mallinfo") }
        } {
            let sample = || {
                // SAFETY: `mallinfo` takes no arguments and returns by value.
                let info = unsafe { info1() };
                HeapSample {
                    arena_used: (info.uordblks as u32) as usize,
                    mmap_used: (info.hblkhd as u32) as usize,
                }
            };
            probe_glibc_tiers(sizes, u32::MAX as usize, &sample, &alloc_fn, &dealloc_fn, &on_retry)
        } else {
            return None;
        };
        Some((outcome, trim_fn))
    }

    fn resolve_raw_glibc_trim() -> Option<MallocTrimFn> {
        // SAFETY: `malloc_trim` matches glibc `<malloc.h>` ABI (`int malloc_trim(size_t)`).
        unsafe { dlsym_default(c"malloc_trim") }
    }

    fn glibc_trim_fn() -> Option<MallocTrimFn> {
        let mut cache = GLIBC_TRIM.lock().unwrap_or_else(PoisonError::into_inner);
        cache.resolve(resolve_glibc_trim)
    }

    pub(super) fn uses_glibc_allocator() -> bool {
        glibc_trim_fn().is_some()
    }

    fn active_trim_fn() -> Option<MallocTrimFn> {
        if trim_c_heap_enabled() {
            *GLIBC_C_TRIM.get_or_init(resolve_raw_glibc_trim)
        } else {
            glibc_trim_fn()
        }
    }

    pub(super) fn maybe_trim_heap_post_compile() {
        if !trim_enabled()
            || *POST_COMPILE.lock().unwrap_or_else(PoisonError::into_inner) != PostCompileTrim::Pending
        {
            return;
        }
        let Some(trim_fn) = active_trim_fn() else { return };
        if !POST_COMPILE.lock().unwrap_or_else(PoisonError::into_inner).try_start() {
            return;
        }
        let spawned = rune_core::task::spawn("malloc-trim-startup", move || {
            // SAFETY: `trim_fn` is glibc's `malloc_trim(size_t)` resolved via `dlsym(RTLD_DEFAULT)`
            // after `active_trim_fn` confirmed either a glibc-backed global allocator or explicit
            // `App::trim_c_heap_at_rest(true)` opt-in; `malloc_trim(0)` takes no pointers and
            // releases free arena pages to the OS without invalidating live allocations.
            let _ = unsafe { trim_fn(0) };
            POST_COMPILE.lock().unwrap_or_else(PoisonError::into_inner).finish(true);
        });
        if spawned.is_err() {
            POST_COMPILE.lock().unwrap_or_else(PoisonError::into_inner).finish(false);
        }
    }

    pub(super) fn maybe_trim_heap() {
        if !trim_enabled() { return; }
        let Some(trim_fn) = active_trim_fn() else { return };
        let c = coord();
        let should_spawn = {
            let mut g = c.state.lock().unwrap_or_else(PoisonError::into_inner);
            step(&mut g, TrimEvent::Rested { now: crate::time::now() })
                .into_iter()
                .any(|e| matches!(e, TrimEffect::Trim))
        };
        if !should_spawn {
            return;
        }
        let spawned = rune_core::task::spawn("malloc-trim", move || {
            let t0 = crate::time::now();
            // SAFETY: glibc `malloc_trim(0)` takes no pointers and returns free arena pages to
            // the OS without invalidating any live allocations.
            let _ = unsafe { trim_fn(0) };
            let elapsed_ns = t0.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
            LAST_TRIM_NANOS.store(elapsed_ns, Ordering::Relaxed);
            TRIM_CALLS.fetch_add(1, Ordering::Relaxed);
            let c = coord();
            {
                let mut g = c.state.lock().unwrap_or_else(PoisonError::into_inner);
                let _ = step(&mut g, TrimEvent::Finished { now: crate::time::now() });
            }
            c.done.notify_all();
        });
        if spawned.is_err() {
            let mut g = c.state.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = step(&mut g, TrimEvent::Finished { now: crate::time::now() });
            c.done.notify_all();
        }
    }

    pub(super) fn wait_idle() {
        let c = coord();
        let mut g = c.state.lock().unwrap_or_else(PoisonError::into_inner);
        while matches!(*g, TrimState::Running) {
            g = c.done.wait(g).unwrap_or_else(PoisonError::into_inner);
        }
    }

    pub(super) fn trim_calls() -> u64 {
        TRIM_CALLS.load(Ordering::Relaxed)
    }

    pub(super) fn last_trim_duration() -> Duration {
        Duration::from_nanos(LAST_TRIM_NANOS.load(Ordering::Relaxed))
    }

    pub(super) fn reset_cooldown_for_test() {
        let c = coord();
        let mut g = c.state.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(*g, TrimState::Idle { .. }) {
            *g = TrimState::Idle { last_done: None };
        }
    }
}

/// Triggers the guarded background glibc `malloc_trim(0)` once after a window or overlay rests.
/// Compiles to nothing on every target other than Linux with glibc.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(crate) fn maybe_trim_heap() {
    glibc::maybe_trim_heap();
}

/// No-op off Linux/glibc (macOS, Windows, musl, Android, iOS).
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
#[inline]
pub(crate) fn maybe_trim_heap() {}

/// One-shot guarded background glibc `malloc_trim(0)` after startup pipeline compilation.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(crate) fn maybe_trim_heap_post_compile() { glibc::maybe_trim_heap_post_compile(); }

/// No-op off Linux/glibc (macOS, Windows, musl, Android, iOS).
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
#[inline]
pub(crate) fn maybe_trim_heap_post_compile() {}

/// Returns `true` only on Linux/glibc when the process-wide Rust global allocator is backed by
/// glibc `malloc`.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(crate) fn uses_glibc_allocator() -> bool {
    glibc::uses_glibc_allocator()
}

/// Always `false` off Linux/glibc.
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
#[inline]
pub(crate) fn uses_glibc_allocator() -> bool {
    false
}

/// Hidden test hooks so integration tests in `rune` and `rune-kit` can exercise Rune's own
/// rest-trim path and verify guards without calling `malloc_trim` directly.
#[doc(hidden)]
pub mod test_support {
    use std::time::Duration;

    /// Invokes Rune's guarded rest-time heap trim entrypoint (same call as `Host::give_back`).
    pub fn on_rest() {
        super::maybe_trim_heap();
    }

    /// Blocks until any in-flight background `malloc-trim` task finishes.
    pub fn wait_idle() {
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        super::glibc::wait_idle();
    }

    /// Returns whether the runtime allocator probe detected glibc's allocator.
    pub fn uses_glibc_allocator() -> bool {
        super::uses_glibc_allocator()
    }

    /// Number of completed `malloc_trim(0)` calls made by Rune in this process.
    pub fn trim_calls() -> u64 {
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        {
            super::glibc::trim_calls()
        }
        #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
        {
            0
        }
    }

    /// Duration of the most recent completed `malloc_trim(0)` call.
    pub fn last_trim_duration() -> Duration {
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        {
            super::glibc::last_trim_duration()
        }
        #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
        {
            Duration::ZERO
        }
    }

    /// Clears the 30 s cooldown when idle so multi-scenario tests can measure back-to-back trims.
    pub fn reset_cooldown() {
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        super::glibc::reset_cooldown_for_test();
    }
}
