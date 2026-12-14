//! Guarded macOS `malloc_zone_pressure_relief(NULL, 0)` off the UI thread at idle rest.
//!
//! macOS `libmalloc` / `xzone_malloc` keeps freed pages in per-zone magazines that stay charged to
//! `ri_phys_footprint` until memory pressure or an explicit `malloc_zone_pressure_relief(NULL, 0)`
//! scavenges them. Running it once off the UI thread on Rune's shared task pool — coalesced via a
//! single-flight `AtomicBool` + [`TrimState`] and throttled by [`TRIM_MIN_GAP`] (30 s) — returns
//! dirty magazines to the OS at true idle rest without contending on zone locks during active
//! frames.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use super::{PostCompileTrim, TrimEffect, TrimEvent, TrimState, step, trim_enabled};

unsafe extern "C" {
    fn malloc_zone_pressure_relief(zone: *mut c_void, goal: usize) -> usize;
}

struct Coordinator {
    state: Mutex<TrimState>,
    done: Condvar,
}

static COORD: OnceLock<Coordinator> = OnceLock::new();
static IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static POST_COMPILE: Mutex<PostCompileTrim> = Mutex::new(PostCompileTrim::Pending);
static RELIEF_CALLS: AtomicU64 = AtomicU64::new(0);
static LAST_RELIEF_NANOS: AtomicU64 = AtomicU64::new(0);

fn coord() -> &'static Coordinator {
    COORD.get_or_init(|| Coordinator {
        state: Mutex::new(TrimState::default()),
        done: Condvar::new(),
    })
}

#[inline]
fn run_pressure_relief() {
    let t0 = crate::time::now();
    // SAFETY: `malloc_zone_pressure_relief(NULL, 0)` is macOS's public `<malloc/malloc.h>` API:
    // passing a null zone pointer relieves all registered malloc zones, and `goal == 0` asks
    // libmalloc to scavenge as many unused magazine pages as possible without touching live
    // allocations.
    let _ = unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
    let elapsed_ns = t0.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
    LAST_RELIEF_NANOS.store(elapsed_ns, Ordering::Relaxed);
    RELIEF_CALLS.fetch_add(1, Ordering::Relaxed);
}

pub(super) fn maybe_trim_heap_post_compile() {
    if !trim_enabled()
        || !POST_COMPILE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .try_start()
    {
        return;
    }
    if IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        POST_COMPILE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .finish(false);
        return;
    }
    let spawned = rune_core::task::spawn("malloc-relief-startup", || {
        if trim_enabled() {
            run_pressure_relief();
        }
        IN_FLIGHT.store(false, Ordering::Release);
        POST_COMPILE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .finish(true);
    });
    if spawned.is_err() {
        IN_FLIGHT.store(false, Ordering::Release);
        POST_COMPILE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .finish(false);
    }
}

pub(super) fn maybe_trim_heap() {
    if !trim_enabled() {
        return;
    }
    // Single-flight fast path: skip lock acquisition if a relief pass is already running.
    if IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let c = coord();
    let should_spawn = {
        let mut g = c.state.lock().unwrap_or_else(PoisonError::into_inner);
        step(&mut g, TrimEvent::Rested { now: crate::time::now() })
            .into_iter()
            .any(|e| matches!(e, TrimEffect::Trim))
    };
    if !should_spawn {
        IN_FLIGHT.store(false, Ordering::Release);
        return;
    }
    let spawned = rune_core::task::spawn("malloc-relief", || {
        run_pressure_relief();
        let c = coord();
        {
            let mut g = c.state.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = step(&mut g, TrimEvent::Finished { now: crate::time::now() });
        }
        IN_FLIGHT.store(false, Ordering::Release);
        c.done.notify_all();
    });
    if spawned.is_err() {
        let mut g = c.state.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = step(&mut g, TrimEvent::Finished { now: crate::time::now() });
        IN_FLIGHT.store(false, Ordering::Release);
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

pub(super) fn relief_calls() -> u64 {
    RELIEF_CALLS.load(Ordering::Relaxed)
}

pub(super) fn last_relief_duration() -> Duration {
    Duration::from_nanos(LAST_RELIEF_NANOS.load(Ordering::Relaxed))
}

pub(super) fn reset_cooldown_for_test() {
    let c = coord();
    let mut g = c.state.lock().unwrap_or_else(PoisonError::into_inner);
    if matches!(*g, TrimState::Idle { .. }) {
        *g = TrimState::Idle { last_done: None };
    }
}
