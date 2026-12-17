//! `App::on_frame_presented`: actual screen presentation timestamps for drawn frames.
//!
//! Pure drawable-to-frame correlation and delivery live in `rune-present`.

pub use rune_present::timing::presented::FramePresented;
#[doc(hidden)] pub use rune_present::timing::presented::OnFramePresented;
#[cfg(any(test, feature = "test-hooks", not(target_arch = "wasm32")))]
#[allow(unused_imports)]
#[doc(hidden)] pub use rune_present::timing::presented::{FramePresentReports, MAX_PENDING, PresentSource};
