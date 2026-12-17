//! The browser's [`Instant`]: `performance.now()` read off the page's current `performance`
//! object on every live call via a single wasm->JS crossing (`js_namespace = performance`). A
//! test harness that swaps in a fake clock after the app has started (Playwright's
//! `clock.install`) then drives Rune's frames too, instead of caching the first object found. A
//! clock that jumps back (a fake clock starting at 0) continues from the last reading instead, so
//! instants stay monotonic.
//!
//! Inside a browser event-loop turn, [`enter_turn`] caches one reading in `TURN_NOW` so hot
//! per-turn timestamp queries ([`turn_now`]) reuse it with zero JS crossings. Any live
//! [`Instant::now`] read (e.g. spin deadlines or stage profilers) still crosses to live
//! `performance.now()` and advances `TURN_NOW` monotonically so [`turn_now`] never steps backward
//! behind a live read in the same turn.

use std::cell::Cell;
use std::ops::{Add, AddAssign, Sub, SubAssign};
use std::time::Duration;

thread_local! {
    static CLOCK: Cell<Monotonic> = const { Cell::new(Monotonic::new()) };
    static TURN_NOW: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// A monotonic reading of the page clock, in the same terms as `std::time::Instant`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Instant(Duration);

/// Largest finite millisecond reading whose `ms / 1000.0` stays strictly below `Duration::MAX`.
const MAX_MONOTONIC_MS: f64 = 1.844_674_407_370_954e22;

#[inline]
fn ms_to_duration(ms: f64) -> Duration {
    if !ms.is_finite() || ms <= 0.0 {
        Duration::ZERO
    } else {
        Duration::try_from_secs_f64(ms / 1000.0).unwrap_or(Duration::MAX)
    }
}

#[inline]
fn read_source_ms(source_ms: f64) -> Instant {
    let ms = CLOCK.with(|clock| {
        let mut monotonic = clock.get();
        let ms = monotonic.read(source_ms);
        clock.set(monotonic);
        ms
    });
    Instant(ms_to_duration(ms))
}

/// Reads the live page clock through `CLOCK` and monotonically advances any active `TURN_NOW`
/// cache so [`turn_now`] never steps backward behind a live [`Instant::now`] read in the same
/// turn.
#[inline]
fn read_live_now() -> Instant {
    let live = read_source_ms(js::performance_now());
    TURN_NOW.with(|cell| {
        if let Some(cached) = cell.get() {
            cell.set(Some(live.max(cached)));
        }
    });
    live
}

impl Instant {
    pub fn now() -> Self {
        read_live_now()
    }

    /// Recovers the raw `performance.now()` millisecond reading corresponding to this monotonic
    /// instant (subtracting any offset added after a fake-clock jump), without crossing JS FFI.
    #[doc(hidden)]
    pub fn as_raw_page_ms(self) -> Option<f64> {
        CLOCK.with(|clock| clock.get().raw_ms(self.0.as_secs_f64() * 1000.0))
    }

    pub fn duration_since(&self, earlier: Instant) -> Duration { self.saturating_duration_since(earlier) }
    pub fn checked_duration_since(&self, earlier: Instant) -> Option<Duration> { self.0.checked_sub(earlier.0) }
    pub fn saturating_duration_since(&self, earlier: Instant) -> Duration { self.0.saturating_sub(earlier.0) }
    pub fn elapsed(&self) -> Duration { Instant::now().saturating_duration_since(*self) }
    pub fn checked_add(&self, duration: Duration) -> Option<Instant> { self.0.checked_add(duration).map(Instant) }
    pub fn checked_sub(&self, duration: Duration) -> Option<Instant> { self.0.checked_sub(duration).map(Instant) }
}

/// RAII guard for a single browser event-loop turn's cached clock reading. Dropping restores the
/// enclosing turn's cache (keeping monotonic progress across nested turns) or clears the cache
/// when the outermost turn finishes.
#[derive(Debug)]
#[must_use = "dropping the turn clock guard immediately ends the cached clock scope"]
pub struct TurnClockGuard {
    prev: Option<Instant>,
}

impl Drop for TurnClockGuard {
    #[inline]
    fn drop(&mut self) {
        TURN_NOW.with(|cell| {
            let restored = match (self.prev, cell.get()) {
                (Some(prev), Some(curr)) => Some(prev.max(curr)),
                (prev, _) => prev,
            };
            cell.set(restored);
        });
    }
}

/// Starts a cached turn-clock scope by reading the live clock once and storing it in `TURN_NOW`.
/// Nested calls save and restore the enclosing turn's state on drop.
#[inline]
pub(super) fn enter_turn() -> TurnClockGuard {
    let prev = TURN_NOW.with(Cell::get);
    let now = read_live_now();
    TURN_NOW.with(|cell| cell.set(Some(prev.map_or(now, |p| now.max(p)))));
    TurnClockGuard { prev }
}

/// Refreshes the active turn's cached instant from live `performance.now()`. Outside a turn,
/// behaves like a live [`Instant::now`] read without arming the cache.
#[inline]
pub(super) fn refresh_turn() -> Instant {
    let live = read_live_now();
    TURN_NOW.with(Cell::get).unwrap_or(live)
}

/// Returns the active turn's cached [`Instant`], falling back to a live [`Instant::now`] read
/// when called outside a turn.
#[inline]
pub(super) fn turn_now() -> Instant {
    TURN_NOW.with(Cell::get).unwrap_or_else(Instant::now)
}

impl Add<Duration> for Instant {
    type Output = Instant;
    fn add(self, rhs: Duration) -> Instant { self.checked_add(rhs).expect("overflow when adding duration to instant") }
}

impl AddAssign<Duration> for Instant {
    fn add_assign(&mut self, rhs: Duration) { *self = *self + rhs; }
}

impl Sub<Duration> for Instant {
    type Output = Instant;
    fn sub(self, rhs: Duration) -> Instant { self.checked_sub(rhs).expect("overflow when subtracting duration from instant") }
}

impl SubAssign<Duration> for Instant {
    fn sub_assign(&mut self, rhs: Duration) { *self = *self - rhs; }
}

impl Sub<Instant> for Instant {
    type Output = Duration;
    fn sub(self, rhs: Instant) -> Duration { self.saturating_duration_since(rhs) }
}

/// Turns a source that may jump back into one that never does: after a jump back, readings
/// continue from the last one and advance as the source does.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Monotonic {
    last: f64,
    offset: f64,
}

impl Monotonic {
    pub(crate) const fn new() -> Self { Monotonic { last: 0.0, offset: 0.0 } }

    pub(crate) fn read(&mut self, source: f64) -> f64 {
        if !source.is_finite() {
            return self.last;
        }
        let t = source + self.offset;
        if t.is_finite() {
            if t < self.last {
                let next_offset = self.last - source;
                if next_offset.is_finite() {
                    self.offset = next_offset;
                }
            } else {
                self.last = t.clamp(0.0, MAX_MONOTONIC_MS);
            }
        } else if t.is_infinite() && t.is_sign_positive() {
            self.last = MAX_MONOTONIC_MS;
        }
        self.last
    }

    pub(crate) fn raw_ms(&self, instant_ms: f64) -> Option<f64> {
        let raw = instant_ms - self.offset;
        (raw.is_finite() && raw > 0.0).then_some(raw)
    }
}

/// Shifts a worker's `performance.now()` sample onto the shared `base` `performance.timeOrigin`,
/// preserving non-finite `now` readings for `rune_time::MonotonicClock` and clamping finite
/// outputs to `0.0..=f64::MAX`.
#[cfg(any(test, target_feature = "atomics"))]
#[inline]
pub(crate) fn normalize_worker_ms(origin: f64, base: f64, now: f64) -> f64 {
    if !now.is_finite() || !origin.is_finite() || !base.is_finite() {
        return now;
    }
    let shifted = (origin - base) + now;
    if shifted.is_finite() {
        shifted.max(0.0)
    } else if shifted.is_infinite() && shifted.is_sign_positive() {
        f64::MAX
    } else {
        0.0
    }
}

/// Raw `performance.now()` reading in milliseconds for `rune_time::set_clock_hooks`.
///
/// Under threaded Wasm (`target_feature = "atomics"`), each worker has its own
/// `performance.timeOrigin`; shift each sample onto the first observed `timeOrigin` so
/// alternating reads across threads share one timeline inside `rune_time`'s `MonotonicClock`.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[inline]
pub(super) fn performance_now_ms() -> f64 {
    #[cfg(target_feature = "atomics")]
    {
        use std::sync::atomic::{AtomicU64, Ordering};
        // `u64::MAX` is a quiet NaN payload, never emitted by a finite `f64::to_bits`, so `0.0`
        // is stored cleanly without a lock or main-thread-blocking `OnceLock`.
        const UNSET: u64 = u64::MAX;
        static BASE_ORIGIN_BITS: AtomicU64 = AtomicU64::new(UNSET);

        let now = js::performance_now();
        let Some(origin) = js::performance_time_origin().filter(|v| v.is_finite()) else {
            return now;
        };
        let raw = BASE_ORIGIN_BITS.load(Ordering::Acquire);
        let base = if raw != UNSET {
            f64::from_bits(raw)
        } else {
            match BASE_ORIGIN_BITS.compare_exchange(
                UNSET,
                origin.to_bits(),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => origin,
                Err(prev) => f64::from_bits(prev),
            }
        };
        normalize_worker_ms(origin, base, now)
    }
    #[cfg(not(target_feature = "atomics"))]
    {
        js::performance_now()
    }
}

/// How long the page has existed: `performance.now()` counts from the start of its navigation
/// (`performance.timeOrigin`). Read raw, not kept monotonic as [`Instant`] is. `None` for a reading
/// that isn't a finite, non-negative time.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(super) fn page_age() -> Option<Duration> { Duration::try_from_secs_f64(js::performance_now() / 1000.0).ok() }

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod js {
    use wasm_bindgen::prelude::*;

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(js_namespace = performance, js_name = now)]
        fn performance_now_js() -> f64;
    }

    #[inline]
    pub(super) fn performance_now() -> f64 { performance_now_js() }

    #[cfg(target_feature = "atomics")]
    #[inline]
    pub(super) fn performance_time_origin() -> Option<f64> {
        let perf = js_sys::Reflect::get(&js_sys::global(), &JsValue::from_str("performance")).ok()?;
        js_sys::Reflect::get(&perf, &JsValue::from_str("timeOrigin")).ok()?.as_f64()
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod js {
    #[cfg(test)]
    use std::cell::RefCell;

    #[cfg(test)]
    type TestClockSource = Box<dyn FnMut() -> f64>;

    #[cfg(test)]
    thread_local! {
        static TEST_SOURCE: RefCell<Option<TestClockSource>> = const { RefCell::new(None) };
    }

    pub(super) fn performance_now() -> f64 {
        #[cfg(test)]
        {
            TEST_SOURCE.with(|src| src.borrow_mut().as_mut().map_or(0.0, |f| f()))
        }
        #[cfg(not(test))]
        {
            0.0
        }
    }

    #[cfg(test)]
    pub(super) fn with_test_source<R>(
        source: impl FnMut() -> f64 + 'static,
        f: impl FnOnce() -> R,
    ) -> R {
        struct Reset {
            prev_src: Option<TestClockSource>,
            prev_clock: super::Monotonic,
            prev_turn: Option<super::Instant>,
        }
        impl Drop for Reset {
            fn drop(&mut self) {
                TEST_SOURCE.with(|s| *s.borrow_mut() = self.prev_src.take());
                super::CLOCK.with(|c| c.set(self.prev_clock));
                super::TURN_NOW.with(|t| t.set(self.prev_turn));
            }
        }
        let _reset = Reset {
            prev_src: TEST_SOURCE.with(|s| s.borrow_mut().replace(Box::new(source))),
            prev_clock: super::CLOCK.with(|c| c.replace(super::Monotonic::new())),
            prev_turn: super::TURN_NOW.with(|t| t.replace(None)),
        };
        f()
    }
}

#[cfg(test)]
#[path = "page_clock_tests.rs"]
mod tests;
