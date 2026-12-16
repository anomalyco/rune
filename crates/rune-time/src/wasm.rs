//! `wasm32-unknown-unknown` clock implementations backed by pluggable millisecond callbacks.
//!
//! Leaving hooks uninstalled avoids emitting any JS/host import symbols, so standalone `wasm32`
//! crates link cleanly under `wasm-ld` with zero unresolved imports while returning a constant
//! monotonic zero for [`Instant::now`] and [`UNIX_EPOCH`] for [`SystemTime::now`].

use core::error::Error;
use core::fmt;
use core::ops::{Add, AddAssign, Sub, SubAssign};
use core::time::Duration;
use std::sync::{Mutex, OnceLock, PoisonError};

const NANOS_PER_SEC: u32 = 1_000_000_000;
const NANOS_PER_MS: u32 = 1_000_000;
const TWO_POW_64: f64 = (1_u128 << 64) as f64;

#[derive(Clone, Copy, Debug)]
struct ClockHooks {
    monotonic_ms: fn() -> f64,
    system_ms: fn() -> f64,
}

static CLOCK_HOOKS: OnceLock<ClockHooks> = OnceLock::new();
static MONOTONIC: Mutex<MonotonicClock> = Mutex::new(MonotonicClock::new());

/// Installs the host monotonic and wall-clock millisecond callbacks used on
/// `wasm32-unknown-unknown`.
///
/// - `monotonic_ms` should read a monotonic clock in milliseconds (such as `performance.now()`).
///   It runs while holding the internal monotonicity lock and must not re-enter [`Instant::now`].
/// - `system_ms` should read Unix epoch wall-clock time in milliseconds (such as `Date.now()`).
///
/// Hooks may be registered at most once per instance; subsequent calls keep the initial hooks and
/// return `false`. When uninstalled, [`Instant::now`] returns a constant monotonic zero and
/// [`SystemTime::now`] returns [`UNIX_EPOCH`].
pub fn set_clock_hooks(monotonic_ms: fn() -> f64, system_ms: fn() -> f64) -> bool {
    CLOCK_HOOKS.set(ClockHooks { monotonic_ms, system_ms }).is_ok()
}

/// Converts a raw millisecond reading into a non-decreasing timeline by accumulating an offset
/// whenever the source jumps backward (for example when a browser test harness installs a fake
/// clock after startup). Non-finite readings hold the previous value.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MonotonicClock {
    last_ms: f64,
    offset_ms: f64,
}

impl MonotonicClock {
    pub(crate) const fn new() -> Self {
        Self { last_ms: 0.0, offset_ms: 0.0 }
    }

    pub(crate) fn read(&mut self, source_ms: f64) -> f64 {
        if !source_ms.is_finite() {
            return self.last_ms;
        }
        let adjusted = source_ms + self.offset_ms;
        if !adjusted.is_finite() {
            if adjusted.is_sign_positive() {
                self.last_ms = f64::MAX;
            }
            return self.last_ms;
        }
        if adjusted < self.last_ms {
            let new_offset = self.last_ms - source_ms;
            if new_offset.is_finite() {
                self.offset_ms = new_offset;
            }
        } else {
            self.last_ms = adjusted;
        }
        self.last_ms
    }
}

/// Converts a non-negative millisecond value into a [`Duration`] without `ms / 1_000.0`
/// floating-point rounding drift.
///
/// Below `2^64` ms, the integer and fractional millisecond parts are converted separately so both
/// integer-millisecond (`Date.now()`) and sub-millisecond (`performance.now()`) readings stay
/// exact. At or above `2^64` ms every finite `f64` is already an exact integer, so conversion uses
/// exact `u128` integer arithmetic and saturates to [`Duration::MAX`] when seconds exceed `u64::MAX`.
pub(crate) fn positive_ms_to_duration(ms: f64) -> Duration {
    if !ms.is_finite() || ms <= 0.0 {
        return Duration::ZERO;
    }
    if ms < TWO_POW_64 {
        let whole_ms = ms.trunc() as u64;
        let frac_ms = ms - (whole_ms as f64);
        let extra_ns = (frac_ms * 1_000_000.0).round().clamp(0.0, 1_000_000.0) as u32;
        let secs = whole_ms / 1_000;
        let sub_ns = ((whole_ms % 1_000) as u32) * NANOS_PER_MS + extra_ns;
        return Duration::new(secs, sub_ns);
    }
    let total_ms = ms as u128;
    let Ok(secs) = u64::try_from(total_ms / 1_000) else {
        return Duration::MAX;
    };
    let nanos = ((total_ms % 1_000) as u32) * NANOS_PER_MS;
    Duration::new(secs, nanos)
}

/// A measurement of a monotonically non-decreasing clock on `wasm32-unknown-unknown`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Instant(Duration);

impl Instant {
    /// Returns an instant corresponding to "now".
    #[inline]
    pub fn now() -> Self {
        // Lock before sampling so concurrent threaded-Wasm callers cannot observe readings out of
        // order and inject a spurious permanent offset.
        let mut clock = MONOTONIC.lock().unwrap_or_else(PoisonError::into_inner);
        let source_ms = CLOCK_HOOKS.get().map_or(0.0, |hooks| (hooks.monotonic_ms)());
        let ms = clock.read(source_ms);
        drop(clock);
        Self(positive_ms_to_duration(ms))
    }

    #[cfg(test)]
    pub(crate) const fn from_duration(duration: Duration) -> Self {
        Self(duration)
    }

    /// Returns the amount of time elapsed from another instant to this one, or zero if `earlier`
    /// is later than `self` (matching `std::time::Instant::duration_since`).
    #[inline]
    pub fn duration_since(&self, earlier: Instant) -> Duration {
        self.saturating_duration_since(earlier)
    }

    /// Returns the amount of time elapsed from another instant to this one, or `None` if `earlier`
    /// is later than `self`.
    #[inline]
    pub fn checked_duration_since(&self, earlier: Instant) -> Option<Duration> {
        self.0.checked_sub(earlier.0)
    }

    /// Returns the amount of time elapsed from another instant to this one, or zero if `earlier`
    /// is later than `self`.
    #[inline]
    pub fn saturating_duration_since(&self, earlier: Instant) -> Duration {
        self.0.saturating_sub(earlier.0)
    }

    /// Returns the amount of time elapsed since this instant was created.
    #[inline]
    pub fn elapsed(&self) -> Duration {
        Instant::now().saturating_duration_since(*self)
    }

    /// Returns `Some(t)` where `t` is `self + duration`, or `None` if it cannot be represented.
    #[inline]
    pub fn checked_add(&self, duration: Duration) -> Option<Instant> {
        self.0.checked_add(duration).map(Instant)
    }

    /// Returns `Some(t)` where `t` is `self - duration`, or `None` if it cannot be represented.
    #[inline]
    pub fn checked_sub(&self, duration: Duration) -> Option<Instant> {
        self.0.checked_sub(duration).map(Instant)
    }
}

impl Add<Duration> for Instant {
    type Output = Instant;

    #[inline]
    fn add(self, rhs: Duration) -> Instant {
        self.checked_add(rhs)
            .expect("overflow when adding duration to instant")
    }
}

impl AddAssign<Duration> for Instant {
    #[inline]
    fn add_assign(&mut self, rhs: Duration) {
        *self = *self + rhs;
    }
}

impl Sub<Duration> for Instant {
    type Output = Instant;

    #[inline]
    fn sub(self, rhs: Duration) -> Instant {
        self.checked_sub(rhs)
            .expect("overflow when subtracting duration from instant")
    }
}

impl SubAssign<Duration> for Instant {
    #[inline]
    fn sub_assign(&mut self, rhs: Duration) {
        *self = *self - rhs;
    }
}

impl Sub<Instant> for Instant {
    type Output = Duration;

    #[inline]
    fn sub(self, rhs: Instant) -> Duration {
        self.saturating_duration_since(rhs)
    }
}

/// An anchor in time corresponding to `1970-01-01T00:00:00Z`.
pub const UNIX_EPOCH: SystemTime = SystemTime { secs: 0, nanos: 0 };

/// A measurement of the system wall clock on `wasm32-unknown-unknown`.
///
/// Stored canonically as floored signed Unix seconds plus `0..1_000_000_000` nanoseconds, so the
/// difference between any two representable timestamps fits in [`Duration`] and derived `Ord`,
/// `Eq`, and `Hash` are exact across pre- and post-epoch values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SystemTime {
    secs: i64,
    nanos: u32,
}

impl SystemTime {
    /// An anchor in time corresponding to `1970-01-01T00:00:00Z`.
    pub const UNIX_EPOCH: SystemTime = UNIX_EPOCH;

    const MIN: SystemTime = SystemTime { secs: i64::MIN, nanos: 0 };
    const MAX: SystemTime = SystemTime { secs: i64::MAX, nanos: NANOS_PER_SEC - 1 };

    /// Returns the system time corresponding to "now".
    #[inline]
    pub fn now() -> Self {
        let ms = CLOCK_HOOKS.get().map_or(0.0, |hooks| (hooks.system_ms)());
        Self::from_unix_ms(ms)
    }

    pub(crate) fn from_unix_ms(ms: f64) -> Self {
        if !ms.is_finite() {
            return UNIX_EPOCH;
        }
        if ms >= 0.0 {
            UNIX_EPOCH
                .checked_add(positive_ms_to_duration(ms))
                .unwrap_or(Self::MAX)
        } else {
            UNIX_EPOCH
                .checked_sub(positive_ms_to_duration(-ms))
                .unwrap_or(Self::MIN)
        }
    }

    /// Returns the amount of time elapsed from `earlier` to `self`, or a [`SystemTimeError`]
    /// holding the magnitude by which `earlier` is later than `self`.
    #[inline]
    pub fn duration_since(&self, earlier: SystemTime) -> Result<Duration, SystemTimeError> {
        if *self >= earlier {
            Ok(sub_ordered(*self, earlier))
        } else {
            Err(SystemTimeError(sub_ordered(earlier, *self)))
        }
    }

    /// Returns the difference from `self` to the current system time.
    #[inline]
    pub fn elapsed(&self) -> Result<Duration, SystemTimeError> {
        SystemTime::now().duration_since(*self)
    }

    /// Returns `Some(t)` where `t` is `self + duration`, or `None` if it cannot be represented.
    #[inline]
    pub fn checked_add(&self, duration: Duration) -> Option<SystemTime> {
        let mut nanos = self.nanos + duration.subsec_nanos();
        let mut carry = 0_u64;
        if nanos >= NANOS_PER_SEC {
            nanos -= NANOS_PER_SEC;
            carry = 1;
        }
        let add_secs = duration.as_secs().checked_add(carry)?;
        let secs = i64::try_from(i128::from(self.secs) + i128::from(add_secs)).ok()?;
        Some(SystemTime { secs, nanos })
    }

    /// Returns `Some(t)` where `t` is `self - duration`, or `None` if it cannot be represented.
    #[inline]
    pub fn checked_sub(&self, duration: Duration) -> Option<SystemTime> {
        let (nanos, borrow) = if self.nanos >= duration.subsec_nanos() {
            (self.nanos - duration.subsec_nanos(), 0_u64)
        } else {
            (self.nanos + NANOS_PER_SEC - duration.subsec_nanos(), 1_u64)
        };
        let sub_secs = duration.as_secs().checked_add(borrow)?;
        let secs = i64::try_from(i128::from(self.secs) - i128::from(sub_secs)).ok()?;
        Some(SystemTime { secs, nanos })
    }
}

#[inline]
fn sub_ordered(later: SystemTime, earlier: SystemTime) -> Duration {
    let (nanos, borrow) = if later.nanos >= earlier.nanos {
        (later.nanos - earlier.nanos, 0_u64)
    } else {
        (later.nanos + NANOS_PER_SEC - earlier.nanos, 1_u64)
    };
    let secs = (i128::from(later.secs) - i128::from(earlier.secs)) as u64 - borrow;
    Duration::new(secs, nanos)
}

impl Add<Duration> for SystemTime {
    type Output = SystemTime;

    #[inline]
    fn add(self, rhs: Duration) -> SystemTime {
        self.checked_add(rhs)
            .expect("overflow when adding duration to system time")
    }
}

impl AddAssign<Duration> for SystemTime {
    #[inline]
    fn add_assign(&mut self, rhs: Duration) {
        *self = *self + rhs;
    }
}

impl Sub<Duration> for SystemTime {
    type Output = SystemTime;

    #[inline]
    fn sub(self, rhs: Duration) -> SystemTime {
        self.checked_sub(rhs)
            .expect("overflow when subtracting duration from system time")
    }
}

impl SubAssign<Duration> for SystemTime {
    #[inline]
    fn sub_assign(&mut self, rhs: Duration) {
        *self = *self - rhs;
    }
}

/// Error returned from [`SystemTime::duration_since`] and [`SystemTime::elapsed`] when the
/// compared timestamp is later than `self`.
#[derive(Clone, Debug)]
pub struct SystemTimeError(Duration);

impl SystemTimeError {
    /// Returns the positive duration expressing how far forward the compared timestamp was.
    #[inline]
    pub fn duration(&self) -> Duration {
        self.0
    }
}

impl fmt::Display for SystemTimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("second time provided was later than self")
    }
}

impl Error for SystemTimeError {}

#[cfg(test)]
#[path = "wasm_tests.rs"]
mod tests;
