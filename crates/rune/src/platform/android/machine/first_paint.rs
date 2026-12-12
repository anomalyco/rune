//! Bounded retry schedule when an attached Android surface has not yet presented its first frame.
//!
//! On slow software Vulkan emulators (or when `SurfaceView` / `BLASTBufferQueue` surface startup
//! races with swapchain acquisition), initial `get_current_texture()` attempts can miss while the
//! runtime remains dirty (`animating == true`) or after `EmbedSurfaceHealth` gives up. While
//! `presented == false` on the attached surface, [`next_first_frame_retry`] backs off through
//! [`FIRST_FRAME_RETRY_DELAYS_SECS`] regardless of `animating` so the first real frame presents
//! automatically without synthetic input and a permanently failing surface never spins every vsync.

/// Exponential-then-capped backoff delays (seconds) between missed first-frame attempts while the
/// attached surface has not yet presented a frame.
pub(crate) const FIRST_FRAME_RETRY_DELAYS_SECS: &[f64] = &[
    0.05, 0.1, 0.2, 0.4, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5,
];

/// Returns the next bounded retry delay in seconds and advances `misses`, or `None` once all
/// first-frame retries for the current surface attachment have been exhausted.
#[inline]
pub(super) fn next_first_frame_retry(misses: &mut u8) -> Option<f64> {
    let delay = *FIRST_FRAME_RETRY_DELAYS_SECS.get(usize::from(*misses))?;
    *misses = misses.saturating_add(1);
    Some(delay)
}