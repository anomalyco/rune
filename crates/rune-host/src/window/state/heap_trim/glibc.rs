//! Resolve glibc allocator symbols and run guarded trims on the shared task pool.

use std::ffi::{CStr, c_int};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use super::{
    HeapSample, PROBE_SIZE, PostCompileTrim, ProbeCache, ProbeOutcome, ProbeSizes, TrimEffect,
    TrimEvent, TrimState, probe_glibc_tiers, step, trim_c_heap_enabled, trim_enabled,
};

/// Large fallback probe size strictly above glibc's `DEFAULT_MMAP_THRESHOLD_MAX` (32 MiB on
/// 64-bit, 512 KiB on 32-bit): glibc always serves it via `mmap` directly into `hblkhd` without
/// raising `mp_.mmap_threshold` or bloating arenas, while touching only the first and last bytes
/// faults at most two pages (~8 KiB RSS).
#[cfg(target_pointer_width = "64")]
const PROBE_MMAP_SIZE: usize = 64 * 1024 * 1024;
#[cfg(not(target_pointer_width = "64"))]
const PROBE_MMAP_SIZE: usize = 4 * 1024 * 1024;
/// Last-resort 64-bit fallback used only when `PROBE_MMAP_SIZE` returns null (for example under a
/// tight `RLIMIT_AS`).
#[cfg(target_pointer_width = "64")]
const PROBE_LOW_MEM_FALLBACK_SIZE: Option<usize> = Some(4 * 1024 * 1024);
#[cfg(not(target_pointer_width = "64"))]
const PROBE_LOW_MEM_FALLBACK_SIZE: Option<usize> = None;

/// Attempt index after which noisy retries sleep 1 ms so transient parallel bursts drain.
const PROBE_SLEEP_AFTER: usize = 4;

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
    } else {
        // SAFETY: `mallinfo` matches glibc `<malloc.h>` ABI.
        let info1 = unsafe { dlsym_default::<MallinfoFn>(c"mallinfo") }?;
        let sample = || {
            // SAFETY: `mallinfo` takes no arguments and returns by value.
            let info = unsafe { info1() };
            HeapSample {
                arena_used: (info.uordblks as u32) as usize,
                mmap_used: (info.hblkhd as u32) as usize,
            }
        };
        probe_glibc_tiers(sizes, u32::MAX as usize, &sample, &alloc_fn, &dealloc_fn, &on_retry)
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

#[doc(hidden)] pub fn uses_glibc_allocator() -> bool {
    glibc_trim_fn().is_some()
}

fn active_trim_fn() -> Option<MallocTrimFn> {
    if trim_c_heap_enabled() {
        *GLIBC_C_TRIM.get_or_init(resolve_raw_glibc_trim)
    } else {
        glibc_trim_fn()
    }
}

#[doc(hidden)] pub fn maybe_trim_heap_post_compile() {
    if !trim_enabled()
        || !POST_COMPILE.lock().unwrap_or_else(PoisonError::into_inner).try_start()
    {
        return;
    }
    let spawned = rune_core::task::spawn("malloc-trim-startup", || {
        if trim_enabled()
            && let Some(trim_fn) = active_trim_fn()
        {
            // SAFETY: `trim_fn` is glibc's `malloc_trim(size_t)` resolved via
            // `dlsym(RTLD_DEFAULT)` after `active_trim_fn` confirmed either a glibc-backed
            // global allocator or explicit `App::trim_c_heap_at_rest(true)` opt-in;
            // `malloc_trim(0)` takes no pointers and releases free arena pages to the OS
            // without invalidating live allocations.
            let _ = unsafe { trim_fn(0) };
        }
        POST_COMPILE.lock().unwrap_or_else(PoisonError::into_inner).finish(true);
    });
    if spawned.is_err() {
        POST_COMPILE.lock().unwrap_or_else(PoisonError::into_inner).finish(false);
    }
}

#[doc(hidden)] pub fn maybe_trim_heap() {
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

#[doc(hidden)] pub fn wait_idle() {
    let c = coord();
    let mut g = c.state.lock().unwrap_or_else(PoisonError::into_inner);
    while matches!(*g, TrimState::Running) {
        g = c.done.wait(g).unwrap_or_else(PoisonError::into_inner);
    }
}

#[doc(hidden)] pub fn trim_calls() -> u64 {
    TRIM_CALLS.load(Ordering::Relaxed)
}

#[doc(hidden)] pub fn last_trim_duration() -> Duration {
    Duration::from_nanos(LAST_TRIM_NANOS.load(Ordering::Relaxed))
}

#[doc(hidden)] pub fn reset_cooldown_for_test() {
    let c = coord();
    let mut g = c.state.lock().unwrap_or_else(PoisonError::into_inner);
    if matches!(*g, TrimState::Idle { .. }) {
        *g = TrimState::Idle { last_done: None };
    }
}
