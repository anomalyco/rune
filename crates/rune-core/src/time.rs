//! Clocks. Native clock types remain unchanged; browsers read the page's `performance.now()`
//! (`page_clock`). [`LocalTime`] reads an instant off the user's wall clock.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub use std::time::Instant;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use page_clock::Instant;
/// The wall clock: the system's natively (and on WASI), the page's `Date.now()` in a browser
/// (where the standard library's has no clock and panics).
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub use std::time::{SystemTime, UNIX_EPOCH};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use wasm_system_time::{SystemTime, UNIX_EPOCH};

mod local;
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), allow(dead_code))]
mod page_clock;
#[doc(hidden)]
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub mod web_timers;

pub use local::LocalTime;

/// Current monotonic instant: `std::time::Instant::now()` natively, the page's
/// `performance.now()` in a browser.
#[inline]
#[allow(clippy::disallowed_methods)]
pub fn now() -> Instant { Instant::now() }

/// Installs the browser's live `performance.now()` and `Date.now()` callbacks into `rune_time`
/// once so `SystemTime::now()` and `rune_time::Instant::now()` read the page clocks instead of
/// `rune_time`'s standalone-Wasm zero fallback. Any previously registered hooks are preserved.
#[doc(hidden)]
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[inline]
pub fn install_browser_clock() {
    fn date_now() -> f64 { js_sys::Date::now() }
    let _ = rune_time::set_clock_hooks(page_clock::performance_now_ms, date_now);
}

/// Current wall-clock instant: `std::time::SystemTime::now()` natively, the page's `Date.now()`
/// in a browser.
#[inline]
#[allow(clippy::disallowed_methods)]
pub fn system_now() -> SystemTime { SystemTime::now() }

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod wasm_system_time {
    use std::ops::{Add, AddAssign, Sub, SubAssign};
    use std::time::Duration;

    /// An anchor in time corresponding to `1970-01-01T00:00:00Z`.
    pub const UNIX_EPOCH: SystemTime = SystemTime(rune_time::UNIX_EPOCH);

    /// A measurement of the browser wall clock (`Date.now()`), lazily installing `rune_time`'s
    /// browser clock hooks before reading so direct [`SystemTime::now`] and
    /// [`SystemTime::elapsed`] calls work even before browser startup or [`super::system_now`].
    #[repr(transparent)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct SystemTime(rune_time::SystemTime);

    impl SystemTime {
        /// An anchor in time corresponding to `1970-01-01T00:00:00Z`.
        pub const UNIX_EPOCH: SystemTime = UNIX_EPOCH;

        /// Returns the system time corresponding to "now".
        #[inline]
        pub fn now() -> Self {
            super::install_browser_clock();
            Self(rune_time::SystemTime::now())
        }

        /// Returns the amount of time elapsed from `earlier` to `self`, or an error holding how
        /// far `earlier` is ahead of `self`.
        #[inline]
        pub fn duration_since(&self, earlier: SystemTime) -> Result<Duration, rune_time::SystemTimeError> {
            self.0.duration_since(earlier.0)
        }

        /// Returns the difference from `self` to the current system time.
        #[inline]
        pub fn elapsed(&self) -> Result<Duration, rune_time::SystemTimeError> {
            Self::now().duration_since(*self)
        }

        /// Returns `Some(t)` where `t` is `self + duration`, or `None` if it cannot be represented.
        #[inline]
        pub fn checked_add(&self, duration: Duration) -> Option<SystemTime> {
            self.0.checked_add(duration).map(Self)
        }

        /// Returns `Some(t)` where `t` is `self - duration`, or `None` if it cannot be represented.
        #[inline]
        pub fn checked_sub(&self, duration: Duration) -> Option<SystemTime> {
            self.0.checked_sub(duration).map(Self)
        }
    }

    impl Add<Duration> for SystemTime {
        type Output = SystemTime;

        #[inline]
        fn add(self, rhs: Duration) -> SystemTime { Self(self.0 + rhs) }
    }

    impl AddAssign<Duration> for SystemTime {
        #[inline]
        fn add_assign(&mut self, rhs: Duration) { self.0 += rhs; }
    }

    impl Sub<Duration> for SystemTime {
        type Output = SystemTime;

        #[inline]
        fn sub(self, rhs: Duration) -> SystemTime { Self(self.0 - rhs) }
    }

    impl SubAssign<Duration> for SystemTime {
        #[inline]
        fn sub_assign(&mut self, rhs: Duration) { self.0 -= rhs; }
    }

    impl From<rune_time::SystemTime> for SystemTime {
        #[inline]
        fn from(time: rune_time::SystemTime) -> Self { Self(time) }
    }

    impl From<SystemTime> for rune_time::SystemTime {
        #[inline]
        fn from(time: SystemTime) -> Self { time.0 }
    }
}

/// RAII guard for a single browser event-loop turn's cached clock reading.
#[doc(hidden)]
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use page_clock::TurnClockGuard;

/// Zero-sized no-op turn-clock guard on native targets where [`turn_now`] reads [`now`] directly.
#[doc(hidden)]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[derive(Debug)]
#[must_use = "dropping the turn clock guard immediately ends the cached clock scope"]
pub struct TurnClockGuard {
    _private: (),
}

/// Starts a cached turn-clock scope on browsers by reading `performance.now()` once for
/// [`turn_now`] calls in this turn. Zero-cost no-op on native targets.
#[doc(hidden)]
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[inline]
pub fn enter_turn_clock() -> TurnClockGuard { page_clock::enter_turn() }

/// Starts a turn-clock scope (zero-cost no-op on native targets).
#[doc(hidden)]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[inline]
pub fn enter_turn_clock() -> TurnClockGuard { TurnClockGuard { _private: () } }

/// Refreshes the active turn clock from live `performance.now()` on browsers (for example before
/// and after `RedrawRequested`). Reads [`now`] directly on native targets.
#[doc(hidden)]
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[inline]
pub fn refresh_turn_clock() -> Instant { page_clock::refresh_turn() }

/// Refreshes the active turn clock (passthrough to [`now`] on native targets).
#[doc(hidden)]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[inline]
pub fn refresh_turn_clock() -> Instant { now() }

/// Current turn's cached monotonic instant on browsers (falling back to live [`now`] outside a
/// turn), or [`now`] directly on native targets.
#[doc(hidden)]
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[inline]
pub fn turn_now() -> Instant { page_clock::turn_now() }

/// Current monotonic instant (passthrough to [`now`] on native targets).
#[doc(hidden)]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[inline]
pub fn turn_now() -> Instant { now() }

/// How long the page has existed, from the start of its navigation: what a browser has for a
/// process's age (`rune::process_age` there).
#[doc(hidden)]
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub fn page_age() -> Option<std::time::Duration> { page_clock::page_age() }

/// The same moment on the event loop's clock, for `ControlFlow::WaitUntil`.
#[doc(hidden)]
pub fn for_winit(at: Instant) -> Instant { at }

/// Raw `performance.now()` millisecond reading for a browser [`Instant`], allowing callers that
/// already captured an `Instant` on the current event to avoid a redundant JS FFI crossing.
#[doc(hidden)]
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[inline]
pub fn instant_page_ms(at: Instant) -> Option<f64> { at.as_raw_page_ms() }
#[doc(hidden)]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[inline]
pub fn instant_page_ms(_at: Instant) -> Option<f64> { None }
