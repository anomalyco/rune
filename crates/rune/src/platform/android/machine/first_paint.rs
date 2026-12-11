//! Bounded retry schedule when an attached Android surface has not yet presented its first frame.
//!
//! On slow software Vulkan emulators (or when `SurfaceView` / `BLASTBufferQueue` surface startup
//! races with swapchain acquisition), initial `get_current_texture()` attempts can miss beyond
//! `EmbedSurfaceHealth`'s immediate retry burst. While `presented == false` on the attached
//! surface, [`next_first_frame_retry`] backs off through [`FIRST_FRAME_RETRY_DELAYS_SECS`] so the
//! first real frame presents automatically without requiring synthetic touch input, while still
//! bounding retries so a permanently broken surface never busy-spins.

/// Exponential-then-capped backoff delays (seconds) between missed first-frame attempts once
/// immediate retries (`animating == true`) stop without presenting a frame.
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

/// Picks the earliest finite wake delay between an app timer (`wake_after_secs`) and a bounded
/// first-frame retry (`retry_secs`).
#[inline]
pub(super) fn pick_wake_delay(wake_after_secs: Option<f64>, retry_secs: Option<f64>) -> Option<f64> {
    let app = wake_after_secs.filter(|s| s.is_finite());
    match (app, retry_secs) {
        (Some(a), Some(r)) => Some(a.min(r)),
        (Some(a), None) => Some(a),
        (None, Some(r)) => Some(r),
        (None, None) => None,
    }
}