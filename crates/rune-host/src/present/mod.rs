//! Frame-presentation telemetry, frame identifiers, stall-trial reducers, and scroll-chrome
//! driver re-exports backed by `rune-present` and `rune-el`.

#![forbid(unsafe_code)]

use rune_el::present as scroll_chrome;

pub use rune_present::ArmSummary;
pub use rune_present::EncodedAttempt;
pub use rune_present::FeedbackAvailability;
pub use rune_present::FrameId;
pub use rune_present::PoseRejectReason;
pub use rune_present::PoseTelemetry;
pub use rune_present::PresentFeedback;
pub use rune_present::StallTrialWindow;
pub use rune_present::TrialStageSummary;
pub use rune_present::WorkerSample;
pub use rune_present::analyze_stall_trial;
pub use rune_present::summarize_arm;

#[doc(hidden)]
pub use scroll_chrome::ScrollChromeDriver;
