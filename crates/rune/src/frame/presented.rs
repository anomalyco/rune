//! `App::on_frame_presented`: actual screen presentation timestamps for drawn frames.
//!
//! Pure drawable-to-frame correlation and delivery live in `rune-present`.

pub use rune_present::timing::presented::FramePresented;
pub(crate) use rune_present::timing::presented::OnFramePresented;
#[cfg(any(test, not(target_arch = "wasm32")))]
#[allow(unused_imports)]
pub(crate) use rune_present::timing::presented::{FramePresentReports, MAX_PENDING, PresentSource};

#[cfg(test)]
#[path = "presented_tests.rs"]
mod tests;
