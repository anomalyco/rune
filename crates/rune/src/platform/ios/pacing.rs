//! Re-exports pure iOS `CADisplayLink` pacing from `rune-present` and keeps the iOS
//! `CACurrentMediaTime` FFI host-side so `rune-present` stays `#![forbid(unsafe_code)]`.

#![cfg_attr(target_os = "ios", allow(unsafe_code))]

#[allow(unused_imports)]
pub(crate) use rune_present::pacing::ios::*;

#[cfg(target_os = "ios")]
#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    fn CACurrentMediaTime() -> f64;
}

/// Reads Apple's Core Animation monotonic media clock (`CACurrentMediaTime()`, in seconds), the
/// same clock domain as `CADisplayLink.targetTimestamp` and `UITouch.timestamp`.
#[cfg(target_os = "ios")]
#[inline]
pub(super) fn current_media_time() -> f64 {
    // SAFETY: `CACurrentMediaTime` is a thread-safe C function with no preconditions.
    unsafe { CACurrentMediaTime() }
}
