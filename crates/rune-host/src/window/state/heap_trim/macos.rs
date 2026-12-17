//! Guarded macOS `malloc_zone_pressure_relief(NULL, 0)` off the UI thread at idle rest.
//!
//! macOS `libmalloc` / `xzone_malloc` keeps freed pages in per-zone magazines that stay charged to
//! `ri_phys_footprint` until memory pressure or an explicit `malloc_zone_pressure_relief(NULL, 0)`
//! scavenges them. Running it once off the UI thread on Rune's shared task pool — coalesced via a
//! single-flight `AtomicBool` + RAII unwind guard, unified [`TrimState`] cooldown ([`TRIM_MIN_GAP`]
//! = 30 s), and process-wide quiet-window check — returns dirty magazines to the OS at true idle
//! rest without contending on zone locks during active frames.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use super::{
    MACOS_QUIET_MIN_GAP, MacosCoordinatorState, PostCompileTrim, TrimState, quiet_window_elapsed,
    trim_enabled,
};

unsafe extern "C" {
    fn malloc_zone_pressure_relief(zone: *mut c_void, goal: usize) -> usize;
}

struct Coordinator {
    state: Mutex<MacosCoordinatorState>,
    last_active: Mutex<Option<crate::time::Instant>>,
    done: Condvar,
}

static COORD: OnceLock<Coordinator> = OnceLock::new();
static POST_COMPILE: Mutex<PostCompileTrim> = Mutex::new(PostCompileTrim::Pending);
static RELIEF_CALLS: AtomicU64 = AtomicU64::new(0);
static LAST_RELIEF_NANOS: AtomicU64 = AtomicU64::new(0);

fn coord() -> &'static Coordinator {
    COORD.get_or_init(|| Coordinator {
        state: Mutex::new(MacosCoordinatorState::default()),
        last_active: Mutex::new(None),
        done: Condvar::new(),
    })
}

/// RAII unwind-safe guard ensuring `TrimState::Running -> Idle`, `in_flight = false`,
/// `POST_COMPILE` completion, and `Condvar::notify_all()` always run even if spawning fails or
/// the background task panics.
struct InFlightGuard {
    post_compile: bool,
    completed: bool,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let c = coord();
        {
            let mut g = c.state.lock().unwrap_or_else(PoisonError::into_inner);
            g.finish(self.post_compile, crate::time::now());
        }
        if self.post_compile {
            POST_COMPILE
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .finish(self.completed);
        }
        c.done.notify_all();
    }
}

/// Records active-frame rendering on any window so an overlay hide or single-window focus change
/// skips process-wide `malloc_zone_pressure_relief(NULL, 0)` while another window is animating.
#[doc(hidden)] pub fn note_active_frame(now: crate::time::Instant) {
    let c = coord();
    let mut g = c.last_active.lock().unwrap_or_else(PoisonError::into_inner);
    if g.is_none_or(|prev| now > prev) {
        *g = Some(now);
    }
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

fn spawn_relief(task_name: &'static str, post_compile: bool, enforce_quiet: bool) {
    if !trim_enabled() {
        return;
    }
    let c = coord();
    let now = crate::time::now();
    if enforce_quiet {
        let last_active = *c.last_active.lock().unwrap_or_else(PoisonError::into_inner);
        if !quiet_window_elapsed(now, last_active, MACOS_QUIET_MIN_GAP) {
            return;
        }
    }
    if post_compile
        && !POST_COMPILE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .try_start()
    {
        return;
    }
    let admitted = {
        let mut g = c.state.lock().unwrap_or_else(PoisonError::into_inner);
        g.try_admit(post_compile, now)
    };
    if !admitted {
        if post_compile {
            POST_COMPILE
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .finish(false);
        }
        return;
    }
    // Move RAII guard into worker closure: both spawn failure and worker unwind drop it cleanly.
    let mut guard = InFlightGuard { post_compile, completed: false };
    let _ = rune_core::task::spawn(task_name, move || {
        if trim_enabled() {
            run_pressure_relief();
        }
        guard.completed = true;
        drop(guard);
    });
}

#[doc(hidden)] pub fn maybe_trim_heap_post_compile() {
    spawn_relief("malloc-relief-startup", true, false);
}

#[doc(hidden)] pub fn maybe_trim_heap() {
    spawn_relief("malloc-relief", false, true);
}

#[doc(hidden)] pub fn wait_idle() {
    let c = coord();
    let mut g = c.state.lock().unwrap_or_else(PoisonError::into_inner);
    while g.is_busy() {
        g = c.done.wait(g).unwrap_or_else(PoisonError::into_inner);
    }
}

#[doc(hidden)] pub fn relief_calls() -> u64 {
    RELIEF_CALLS.load(Ordering::Relaxed)
}

#[doc(hidden)] pub fn last_relief_duration() -> Duration {
    Duration::from_nanos(LAST_RELIEF_NANOS.load(Ordering::Relaxed))
}

#[doc(hidden)] pub fn reset_cooldown_for_test() {
    let c = coord();
    {
        let mut g = c.state.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(g.trim, TrimState::Idle { .. }) {
            g.trim = TrimState::Idle { last_done: None };
        }
    }
    *c.last_active.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn reset_post_compile_for_test() {
    *POST_COMPILE.lock().unwrap_or_else(PoisonError::into_inner) = PostCompileTrim::Pending;
}
