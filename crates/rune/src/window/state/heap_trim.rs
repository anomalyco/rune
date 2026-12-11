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

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(unsafe_code)]
mod glibc;
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
mod probe;

#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
pub(super) use probe::*;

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
    !(trimmed == "0"
        || trimmed.eq_ignore_ascii_case("false")
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("no"))
}

/// Whether trimming is currently allowed by both the builder flag and `RUNE_MALLOC_TRIM`.
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
pub(crate) fn trim_enabled() -> bool {
    TRIM_ENABLED.load(Ordering::Relaxed)
        && env_allows_trim(crate::env::var("RUNE_MALLOC_TRIM").as_deref())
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
