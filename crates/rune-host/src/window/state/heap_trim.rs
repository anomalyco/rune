//! Guarded Linux/glibc `malloc_trim(0)` and macOS `malloc_zone_pressure_relief(NULL, 0)`
//! off the UI thread after a window or overlay finishes resting.
//!
//! When a window or overlay settles at rest (after [`REST_AFTER`](super::rest::REST_AFTER) or
//! going out of sight), Rune frees off-screen text layouts, glyph runs, unused images, dormant
//! scene slots, and GPU caches:
//! - On **Linux with glibc** (`all(target_os = "linux", target_env = "gnu")`), fragmented free
//!   chunks in arenas stay resident in `VmRSS` until `malloc_trim(0)` runs (guarded by the
//!   runtime `ProbeCache` allocator probe unless opted in via `App::trim_c_heap_at_rest(true)`).
//! - On **macOS** (`target_os = "macos"`), `libmalloc` / `xzone_malloc` keeps freed pages in
//!   per-zone magazines charged to `ri_phys_footprint` until `malloc_zone_pressure_relief(NULL, 0)`
//!   scavenges them off the UI thread (single-flight `AtomicBool`-guarded).
//! - Both platforms share the explicit [`TrimState`] state machine (coalescing concurrent rests
//!   and enforcing the 30 s [`TRIM_MIN_GAP`] cooldown), off-UI-thread execution on Rune's shared
//!   task pool, and opt-outs via [`App::trim_heap_at_rest(false)`](crate::App::trim_heap_at_rest)
//!   and `RUNE_MALLOC_TRIM=0`. Windows, musl, Android, iOS, and `wasm32` compile to a no-op.

#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", target_env = "gnu"), target_os = "macos"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", target_env = "gnu"), target_os = "macos"))]
use std::time::Duration;

#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", target_env = "gnu"), target_os = "macos"))]
use crate::machine::Effects;
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", target_env = "gnu"), target_os = "macos"))]
use crate::time::Instant;

/// Minimum cooldown between completed heap trims across all windows and overlays.
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", target_env = "gnu"), target_os = "macos"))]
#[doc(hidden)] pub const TRIM_MIN_GAP: Duration = Duration::from_secs(30);

/// Minimum process-wide quiet period without active window rendering before macOS runs
/// `malloc_zone_pressure_relief(NULL, 0)` (aligned with [`super::rest::REST_AFTER`]).
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[doc(hidden)] pub const MACOS_QUIET_MIN_GAP: Duration = super::rest::REST_AFTER;

/// Whether enough quiet time has elapsed since `last_active` (the most recent active frame on any
/// window) to run process-wide heap pressure relief without contending on zone locks.
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[inline]
#[doc(hidden)] pub fn quiet_window_elapsed(
    now: Instant,
    last_active: Option<Instant>,
    min_gap: Duration,
) -> bool {
    last_active.is_none_or(|t| now.saturating_duration_since(t) >= min_gap)
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(unsafe_code)]
mod glibc;
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos;
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", target_env = "gnu")))]
mod probe;

#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", target_env = "gnu")))]
#[doc(hidden)] pub use probe::*;

/// Process-wide enable flag (default `true`; cleared by `App::trim_heap_at_rest(false)`).
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", target_env = "gnu"), target_os = "macos"))]
static TRIM_ENABLED: AtomicBool = AtomicBool::new(true);

/// Process-wide opt-in (default `false`; set by `App::trim_c_heap_at_rest(true)`) to trim
/// glibc's C-library arenas (Mesa/Vulkan, GLib/GIO, fontconfig) even when Rust's global
/// allocator is not glibc (e.g. mimalloc or jemalloc).
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", target_env = "gnu")))]
static TRIM_C_HEAP: AtomicBool = AtomicBool::new(false);

/// One-shot state machine for the startup post-compile background heap trim.
///
/// Intentionally independent of [`TrimState`]'s [`TRIM_MIN_GAP`] (30 s) rest cooldown so a
/// post-compile pass never blocks the first idle rest trim at `REST_AFTER`.
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", target_env = "gnu"), target_os = "macos"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum PostCompileTrim {
    #[default]
    Pending,
    Running,
    Done,
}

#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", target_env = "gnu"), target_os = "macos"))]
impl PostCompileTrim {
    /// Transitions `Pending -> Running` and returns `true` once; returns `false` when already
    /// running or completed.
    #[doc(hidden)] pub fn try_start(&mut self) -> bool {
        if *self == Self::Pending {
            *self = Self::Running;
            true
        } else {
            false
        }
    }

    /// Transitions `Running -> Done` after execution, or back to `Pending` if spawning the
    /// background task failed so a later compile may retry.
    #[doc(hidden)] pub fn finish(&mut self, completed: bool) {
        if *self == Self::Running {
            *self = if completed { Self::Done } else { Self::Pending };
        }
    }
}

/// Explicit state machine for the process-wide background heap trim.
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", target_env = "gnu"), target_os = "macos"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum TrimState {
    /// No trim in flight; `last_done` records when the most recent trim completed.
    Idle { last_done: Option<Instant> },
    /// A background trim task is currently scheduled or executing on the shared task pool.
    Running,
}

#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", target_env = "gnu"), target_os = "macos"))]
impl Default for TrimState {
    fn default() -> Self {
        Self::Idle { last_done: None }
    }
}

/// Inputs to [`step`].
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", target_env = "gnu"), target_os = "macos"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum TrimEvent {
    /// A window or overlay finished its rest releases at `now`.
    Rested { now: Instant },
    /// The background trim task finished at `now`.
    Finished { now: Instant },
}

/// Side effect requested by [`step`].
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", target_env = "gnu"), target_os = "macos"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum TrimEffect {
    /// Spawn one background heap-trim task on the shared task pool.
    Trim,
}

/// Single-mutex admission and in-flight state for macOS pressure relief: cooldown rejection never
/// sets `in_flight`, post-compile relief shares `in_flight` mutual exclusion without touching
/// `TrimState`'s 30 s cooldown, and `finish` always clears `in_flight` before `Condvar::notify_all`.
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct MacosCoordinatorState {
    #[doc(hidden)] pub trim: TrimState,
    #[doc(hidden)] pub in_flight: bool,
}

#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
impl MacosCoordinatorState {
    #[doc(hidden)] pub fn try_admit(&mut self, post_compile: bool, now: Instant) -> bool {
        if self.in_flight {
            return false;
        }
        if !post_compile {
            let ok = step(&mut self.trim, TrimEvent::Rested { now })
                .into_iter()
                .any(|e| matches!(e, TrimEffect::Trim));
            if !ok {
                return false;
            }
        }
        self.in_flight = true;
        true
    }

    #[doc(hidden)] pub fn finish(&mut self, post_compile: bool, now: Instant) {
        if !post_compile {
            let _ = step(&mut self.trim, TrimEvent::Finished { now });
        }
        self.in_flight = false;
    }

    #[inline]
    #[doc(hidden)] pub fn is_busy(&self) -> bool {
        self.in_flight || matches!(self.trim, TrimState::Running)
    }
}

/// Pure transition for [`TrimState`]:
/// - first rest trims immediately;
/// - concurrent rests while `Running` coalesce into the in-flight trim;
/// - subsequent rests within [`TRIM_MIN_GAP`] (30 s) of `last_done` skip;
/// - once `TRIM_MIN_GAP` has elapsed, the next rest trims once.
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", target_env = "gnu"), target_os = "macos"))]
#[doc(hidden)] pub fn step(state: &mut TrimState, event: TrimEvent) -> Effects<TrimEffect> {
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
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", target_env = "gnu"), target_os = "macos"))]
#[doc(hidden)] pub fn set_trim_enabled(enabled: bool) {
    TRIM_ENABLED.store(enabled, Ordering::Relaxed);
}

/// No-op on targets without rest-time heap trimming in non-test builds.
#[cfg(not(any(test, feature = "test-hooks", all(target_os = "linux", target_env = "gnu"), target_os = "macos")))]
#[inline]
#[doc(hidden)] pub fn set_trim_enabled(_enabled: bool) {}

/// Sets the process-wide opt-in flag behind [`App::trim_c_heap_at_rest`](crate::App::trim_c_heap_at_rest).
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", target_env = "gnu")))]
#[doc(hidden)] pub fn set_trim_c_heap(enabled: bool) {
    TRIM_C_HEAP.store(enabled, Ordering::Relaxed);
}

/// No-op off Linux/glibc in non-test builds.
#[cfg(not(any(test, feature = "test-hooks", all(target_os = "linux", target_env = "gnu"))))]
#[inline]
#[doc(hidden)] pub fn set_trim_c_heap(_enabled: bool) {}

/// Whether trimming glibc's C-library arenas is opted in even under a custom Rust global allocator.
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", target_env = "gnu")))]
#[doc(hidden)] pub fn trim_c_heap_enabled() -> bool {
    TRIM_C_HEAP.load(Ordering::Relaxed)
}

/// Parses `RUNE_MALLOC_TRIM`: `"0"`, `"false"`, `"off"`, or `"no"` (case-insensitive)
/// disables trimming; unset, empty, or other values leave it allowed.
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", target_env = "gnu"), target_os = "macos"))]
#[doc(hidden)] pub fn env_allows_trim(value: Option<&str>) -> bool {
    let Some(raw) = value else { return true };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return true;
    }
    !(trimmed == "0"
        || trimmed.eq_ignore_ascii_case("false")
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("no"))
}

/// Whether trimming is currently allowed by both the builder flag and `RUNE_MALLOC_TRIM`.
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", target_env = "gnu"), target_os = "macos"))]
#[doc(hidden)] pub fn trim_enabled() -> bool {
    TRIM_ENABLED.load(Ordering::Relaxed)
        && env_allows_trim(crate::env::var("RUNE_MALLOC_TRIM").as_deref())
}

/// Triggers the guarded background heap trim once after a window or overlay rests
/// (`malloc_trim(0)` on Linux/glibc, `malloc_zone_pressure_relief(NULL, 0)` on macOS).
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[doc(hidden)] pub fn maybe_trim_heap() {
    glibc::maybe_trim_heap();
}

/// Notes active-frame rendering at `now` so process-wide macOS pressure relief waits for
/// all windows to go quiet before running.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn note_active_frame_at(now: Instant) {
    macos::note_active_frame(now);
}

#[cfg(all(any(test, feature = "test-hooks"), target_os = "macos"))]
#[doc(hidden)] pub fn reset_macos_post_compile_for_test() {
    macos::reset_post_compile_for_test();
}

/// Triggers guarded background `malloc_zone_pressure_relief(NULL, 0)` on macOS at idle rest.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn maybe_trim_heap() {
    macos::maybe_trim_heap();
}

/// No-op on Windows, musl, Android, iOS, and `wasm32`.
#[cfg(not(any(all(target_os = "linux", target_env = "gnu"), target_os = "macos")))]
#[inline]
#[doc(hidden)] pub fn maybe_trim_heap() {}

/// One-shot guarded background heap trim after startup pipeline compilation.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[doc(hidden)] pub fn maybe_trim_heap_post_compile() {
    glibc::maybe_trim_heap_post_compile();
}

/// One-shot guarded background `malloc_zone_pressure_relief(NULL, 0)` after startup compilation.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn maybe_trim_heap_post_compile() {
    macos::maybe_trim_heap_post_compile();
}

/// No-op on Windows, musl, Android, iOS, and `wasm32`.
#[cfg(not(any(all(target_os = "linux", target_env = "gnu"), target_os = "macos")))]
#[inline]
#[doc(hidden)] pub fn maybe_trim_heap_post_compile() {}

/// Returns `true` only on Linux/glibc when the process-wide Rust global allocator is backed by
/// glibc `malloc`.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[doc(hidden)] pub fn uses_glibc_allocator() -> bool {
    glibc::uses_glibc_allocator()
}

/// Always `false` off Linux/glibc.
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
#[inline]
#[doc(hidden)] pub fn uses_glibc_allocator() -> bool {
    false
}

/// Hidden test hooks so integration tests in `rune` and `rune-kit` can exercise Rune's own
/// rest-trim path and verify guards without calling allocator FFI directly.
#[doc(hidden)]
pub mod test_support {
    use std::time::Duration;

    /// Invokes Rune's guarded rest-time heap trim entrypoint (same call as `Host::give_back`).
    pub fn on_rest() {
        super::maybe_trim_heap();
    }

    /// Blocks until any in-flight background heap-trim task finishes.
    pub fn wait_idle() {
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        super::glibc::wait_idle();
        #[cfg(target_os = "macos")]
        super::macos::wait_idle();
    }

    /// Returns whether the runtime allocator probe detected glibc's allocator.
    pub fn uses_glibc_allocator() -> bool {
        super::uses_glibc_allocator()
    }

    /// Number of completed glibc `malloc_trim(0)` calls made by Rune in this process.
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

    /// Number of completed macOS `malloc_zone_pressure_relief(NULL, 0)` calls in this process.
    pub fn macos_relief_calls() -> u64 {
        #[cfg(target_os = "macos")]
        {
            super::macos::relief_calls()
        }
        #[cfg(not(target_os = "macos"))]
        {
            0
        }
    }

    /// Duration of the most recent completed `malloc_trim(0)` or macOS pressure-relief call.
    pub fn last_trim_duration() -> Duration {
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        {
            super::glibc::last_trim_duration()
        }
        #[cfg(target_os = "macos")]
        {
            super::macos::last_relief_duration()
        }
        #[cfg(not(any(all(target_os = "linux", target_env = "gnu"), target_os = "macos")))]
        {
            Duration::ZERO
        }
    }

    /// Clears the 30 s cooldown when idle so multi-scenario tests can measure back-to-back trims.
    pub fn reset_cooldown() {
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        super::glibc::reset_cooldown_for_test();
        #[cfg(target_os = "macos")]
        super::macos::reset_cooldown_for_test();
    }
}
