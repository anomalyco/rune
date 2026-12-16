//! Wall-clock timestamp conversion helpers between [`SystemTime`], signed Unix nanoseconds, and
//! signed Unix milliseconds, shared across `rune-core` and `rune`.

#![forbid(unsafe_code)]

use std::time::Duration;

use crate::time::{SystemTime, UNIX_EPOCH};

/// Nanoseconds in one millisecond.
pub const NS_PER_MS: i128 = 1_000_000;
/// Nanoseconds in one second.
pub const NS_PER_SEC: i128 = 1_000_000_000;

/// Converts a [`SystemTime`] into signed nanoseconds since [`UNIX_EPOCH`].
#[inline]
pub fn system_time_to_unix_ns(at: SystemTime) -> i128 {
    match at.duration_since(UNIX_EPOCH) {
        Ok(after) => i128::try_from(after.as_nanos()).unwrap_or(i128::MAX),
        Err(err) => {
            let before = i128::try_from(err.duration().as_nanos()).unwrap_or(i128::MAX);
            before.saturating_neg()
        }
    }
}

/// Converts signed nanoseconds since [`UNIX_EPOCH`] back into a [`SystemTime`], clamping to the
/// platform's representable range.
#[inline]
pub fn unix_ns_to_system_time(ns: i128) -> SystemTime {
    if ns >= 0 {
        let total = ns as u128;
        let secs = u64::try_from(total / 1_000_000_000).unwrap_or(u64::MAX);
        let sub_ns = (total % 1_000_000_000) as u32;
        UNIX_EPOCH
            .checked_add(Duration::new(secs, sub_ns))
            .unwrap_or(UNIX_EPOCH)
    } else {
        let total = ns.unsigned_abs();
        let secs = u64::try_from(total / 1_000_000_000).unwrap_or(u64::MAX);
        let sub_ns = (total % 1_000_000_000) as u32;
        UNIX_EPOCH
            .checked_sub(Duration::new(secs, sub_ns))
            .unwrap_or(UNIX_EPOCH)
    }
}

/// Converts signed milliseconds since [`UNIX_EPOCH`] into signed nanoseconds since [`UNIX_EPOCH`].
#[inline]
pub const fn unix_ms_to_unix_ns(epoch_ms: i64) -> i128 {
    (epoch_ms as i128).saturating_mul(NS_PER_MS)
}

/// Converts signed nanoseconds since [`UNIX_EPOCH`] into floored milliseconds since [`UNIX_EPOCH`].
#[inline]
pub fn unix_ns_to_unix_ms(ns: i128) -> i64 {
    i64::try_from(ns.div_euclid(NS_PER_MS)).unwrap_or(if ns < 0 { i64::MIN } else { i64::MAX })
}
