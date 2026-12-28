//! macOS frame work-interval scheduling (`os_workgroup_interval_t`).
//!
//! Short frames on an idle Apple Silicon Mac can finish before the scheduler promotes the main
//! thread to a performance core or raises its clock, so each subsequent frame starts slow again.
//! Bracketing frame-leading handlers and visible draws with [`begin`] and [`finish`] gives the
//! scheduler the work's start time and CPU deadline without stretching the interval across idle
//! waits or housekeeping.
//!
//! Uses only public Apple APIs (macOS 11+): `AudioWorkIntervalCreate` from `AudioToolbox` (loaded
//! lazily via `dlopen`/`dlsym` on a `QOS_CLASS_UTILITY` background thread so its initial CoreAudio
//! discovery never blocks the caller and `AudioToolbox` is not hard-linked) and `os_workgroup_*` /
//! `os_release` from `libSystem`. One interval is shared for the process; calling threads join it
//! lazily on [`begin`] and leave it automatically before thread exit.
//!
//! Calling [`warm`] or [`begin`] is the opt-in; nothing is loaded or spawned until one of them is
//! called. Set `RUNE_WORK_INTERVAL=0` (or `false`/`off`/`no`) to disable work intervals and skip
//! loading `AudioToolbox`. On non-macOS targets, or when the `macos` feature is disabled, all
//! three functions compile as no-ops.

use std::time::Duration;

/// Environment variable disabling macOS frame work intervals when set to `0`, `false`, `off`, or
/// `no` (ASCII case-insensitive).
#[doc(hidden)]
pub const WORK_INTERVAL_ENV: &str = "RUNE_WORK_INTERVAL";

/// Parses `RUNE_WORK_INTERVAL`; enabled by default unless explicitly set to a disabling token.
#[inline]
#[doc(hidden)]
pub fn parse_enabled(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| {
        let t = v.trim();
        t == "0"
            || t.eq_ignore_ascii_case("false")
            || t.eq_ignore_ascii_case("off")
            || t.eq_ignore_ascii_case("no")
    })
}

/// Converts a [`Duration`] into `mach_absolute_time` ticks using `mach_timebase_info`'s
/// `(numer, denom)` ratio (`nanos = ticks * numer / denom`). Always returns at least `1` tick.
#[inline]
#[doc(hidden)]
pub fn duration_to_ticks(duration: Duration, numer: u32, denom: u32) -> u64 {
    if numer == 0 || denom == 0 {
        return 1;
    }
    let ticks = duration.as_nanos().saturating_mul(u128::from(denom)) / u128::from(numer);
    u64::try_from(ticks).unwrap_or(u64::MAX).max(1)
}

/// Starts creating the process-shared macOS work interval on a background thread and returns
/// immediately.
///
/// Safe to call repeatedly and from any thread. Does nothing if creation has already started or
/// completed, if disabled via `RUNE_WORK_INTERVAL=0`, or when not built for macOS with the `macos`
/// feature enabled.
#[inline]
pub fn warm() {
    #[cfg(all(target_os = "macos", feature = "macos"))]
    crate::macos::work_interval::warm();
}

/// Begins a macOS work interval whose CPU deadline is `budget` from now.
///
/// Returns `true` if this call started a new interval on the current thread, or `false` when it
/// did nothing: while the interval is still initializing off-thread (triggering [`warm`] on the
/// first call), while an interval is already active, when disabled or unavailable, or when not
/// built for macOS with the `macos` feature enabled.
///
/// Safe to call from any thread, including threads that have never joined the workgroup; the
/// calling thread joins lazily on its first started interval and leaves automatically on exit.
#[inline]
pub fn begin(budget: Duration) -> bool {
    #[cfg(all(target_os = "macos", feature = "macos"))]
    {
        crate::macos::work_interval::begin(budget)
    }
    #[cfg(not(all(target_os = "macos", feature = "macos")))]
    {
        let _ = budget;
        false
    }
}

/// Finishes the macOS work interval currently active on the calling thread, if any.
///
/// Does nothing when no interval is running on this thread (including when called from a thread
/// that has never joined, or while a different thread owns the active interval), and is a no-op
/// when not built for macOS with the `macos` feature enabled.
#[inline]
pub fn finish() {
    #[cfg(all(target_os = "macos", feature = "macos"))]
    crate::macos::work_interval::finish();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_enabled_defaults_on_and_recognizes_disable_tokens() {
        assert!(parse_enabled(None));
        assert!(parse_enabled(Some("")));
        assert!(parse_enabled(Some("1")));
        assert!(parse_enabled(Some("true")));
        assert!(parse_enabled(Some("on")));
        assert!(parse_enabled(Some("yes")));
        for off in ["0", " 0 ", "false", "FALSE", "off", "Off", "no", "NO"] {
            assert!(!parse_enabled(Some(off)), "{off:?} should disable work intervals");
        }
    }

    #[test]
    fn duration_to_ticks_matches_apple_silicon_and_intel_timebases() {
        // Apple Silicon: 125/3 ns per tick (24 MHz -> 24 ticks per microsecond).
        assert_eq!(duration_to_ticks(Duration::from_millis(8), 125, 3), 192_000);
        // Intel: 1/1 ns per tick.
        assert_eq!(duration_to_ticks(Duration::from_millis(8), 1, 1), 8_000_000);
        // Zero duration or invalid timebase stays strictly positive.
        assert_eq!(duration_to_ticks(Duration::ZERO, 125, 3), 1);
        assert_eq!(duration_to_ticks(Duration::from_millis(8), 0, 3), 1);
        assert_eq!(duration_to_ticks(Duration::from_millis(8), 125, 0), 1);
        // Huge duration saturates instead of overflowing.
        assert_eq!(duration_to_ticks(Duration::MAX, 1, 1), u64::MAX);
    }

    #[cfg(not(all(target_os = "macos", feature = "macos")))]
    #[test]
    fn stub_is_a_safe_noop() {
        finish();
        warm();
        assert!(!begin(Duration::from_millis(8)));
        finish();
    }
}
