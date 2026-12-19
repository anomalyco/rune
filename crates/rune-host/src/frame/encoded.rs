//! `App::on_frame_encoded` and gated observation encoded delivery.
//!
//! Pure frame-encoding records and [FrameReports] live in `rune-present`; this module keeps
//! Rune's `Runtime<S>` drawn-callback alias and `window::Missed -> FrameSkip` conversion.

pub use rune_present::timing::encoded::{
    FrameCacheCounts, FrameEncoded, FrameOutcome, FrameSkip, NativeSurfaceId, SampledSurfaceFrame,
};
#[doc(hidden)] pub use rune_present::timing::encoded::{FrameReports, OnFrameEncoded};

/// Enables or disables per-draw native-surface sample recording on `renderer` for the upcoming
/// frame based on whether an encoded-frame hook or active gated observation consumer is
/// subscribed, clearing any previously recorded or uncommitted samples.
#[inline]
#[doc(hidden)]
pub fn begin_sampled_surfaces(reports: &FrameReports, renderer: &mut crate::render::Renderer) {
    renderer.core.set_collect_sampled_surfaces(reports.wanted());
}

/// Latches deduplicated sampled native-surface IDs from `renderer` into `reports` when an
/// encoded-frame hook or active gated observation consumer is subscribed.
#[inline]
#[doc(hidden)]
pub fn collect_sampled_surfaces(reports: &mut FrameReports, renderer: &crate::render::Renderer) {
    reports.collect_sampled_surfaces(|out| renderer.core.collect_sampled_surfaces(out));
}

/// Stamps encoding completion time and, when an encoded-frame hook or active gated observation
/// consumer is subscribed, latches deduplicated sampled native-surface IDs from `renderer`.
#[inline]
#[doc(hidden)]
pub fn stamp_encoded(
    reports: &mut FrameReports,
    renderer: &crate::render::Renderer,
) -> Option<crate::time::Instant> {
    let stamp = reports.stamp();
    if stamp.is_some() {
        collect_sampled_surfaces(reports, renderer);
    }
    stamp
}

/// Stamps encoding completion time and merges deduplicated sampled native-surface IDs from
/// `renderer` into `reports` without clearing earlier samples in the same frame.
#[inline]
#[doc(hidden)]
pub fn stamp_encoded_merged(
    reports: &mut FrameReports,
    renderer: &crate::render::Renderer,
) -> Option<crate::time::Instant> {
    let stamp = reports.stamp();
    if stamp.is_some() {
        reports.merge_sampled_surfaces(|out| renderer.core.collect_sampled_surfaces(out));
    }
    stamp
}

/// `App::on_frame_drawn`'s hook.
#[doc(hidden)] pub type OnFrameDrawn<S> = Box<dyn FnMut(&crate::Runtime<S>)>;

/// Maps an internal surface-acquisition miss to the public per-attempt skip reason.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
#[doc(hidden)] pub const fn skip_from_missed(missed: crate::window::Missed) -> FrameSkip {
    match missed {
        crate::window::Missed::Occluded => FrameSkip::Covered,
        crate::window::Missed::Timeout => FrameSkip::Timeout,
        crate::window::Missed::Outdated | crate::window::Missed::Unconfigured => FrameSkip::Surface,
    }
}
