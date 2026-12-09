//! `App::on_frame_encoded` and gated observation encoded delivery.
//!
//! Pure frame-encoding records and [FrameReports] live in `rune-present`; this module keeps
//! Rune's `Runtime<S>` drawn-callback alias and `window::Missed -> FrameSkip` conversion.

pub use rune_present::timing::encoded::{FrameCacheCounts, FrameEncoded, FrameOutcome, FrameSkip};
pub(crate) use rune_present::timing::encoded::{FrameReports, OnFrameEncoded};

/// `App::on_frame_drawn`'s hook.
pub(crate) type OnFrameDrawn<S> = Box<dyn FnMut(&crate::Runtime<S>)>;

/// Maps an internal surface-acquisition miss to the public per-attempt skip reason.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) const fn skip_from_missed(missed: crate::window::Missed) -> FrameSkip {
    match missed {
        crate::window::Missed::Occluded => FrameSkip::Covered,
        crate::window::Missed::Timeout => FrameSkip::Timeout,
        crate::window::Missed::Outdated | crate::window::Missed::Unconfigured => FrameSkip::Surface,
    }
}

#[cfg(test)]
#[path = "encoded_tests.rs"]
mod tests;
