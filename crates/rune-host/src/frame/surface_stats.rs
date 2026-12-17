//! Per-surface frame counts and spin-rate guard.
//!
//! Pure counters, rolling per-second rates, and spin state machine live in `rune-present`; this
//! module keeps the host `window::Missed -> SurfaceFailure` conversion and `winit::StartCause`
//! deadline-sleep check.

#[doc(hidden)] pub use rune_present::timing::surface_stats::read;
pub use rune_present::timing::surface_stats::{Pacing, SurfaceCounts, SurfaceStats};
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use rune_present::timing::surface_stats::{SurfaceFailure, SurfaceMeter};

/// Maps an internal surface-acquisition miss to `rune-present`'s failure category.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
#[doc(hidden)] pub const fn failure_from_missed(missed: crate::window::Missed) -> SurfaceFailure {
    match missed {
        crate::window::Missed::Occluded => SurfaceFailure::Occluded,
        crate::window::Missed::Timeout => SurfaceFailure::Timeout,
        crate::window::Missed::Outdated | crate::window::Missed::Unconfigured => {
            SurfaceFailure::Outdated
        }
    }
}

/// Whether the loop turned on a deadline that was still ahead when it slept: an overdue one
/// turns it at once, as a poll does.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn slept(cause: winit::event::StartCause) -> bool {
    matches!(
        cause,
        winit::event::StartCause::ResumeTimeReached { start, requested_resume }
            if requested_resume > start
    )
}
