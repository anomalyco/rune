//! Zero-GPU, zero-windowing frame-timing, pose-telemetry, and pacing state machines for Rune.

#![forbid(unsafe_code)]

// Ignore closed-pipe stderr errors (EPIPE / ERROR_NO_DATA) so runtime diagnostics never panic.
#[allow(unused_macros)]
macro_rules! eprintln {
    ($($arg:tt)*) => { ::rune_core::eprintln_lossy!($($arg)*) };
}

#[doc(hidden)]
#[path = "pose/telemetry.rs"]
pub mod pose;
mod types;

pub mod pacing;
#[doc(hidden)]
pub mod spatial_motion;
#[doc(hidden)]
pub mod timing;

pub use pose::PoseDirtySubreason;
pub use pose::PoseNoArmedReason;
pub use pose::PoseRejectReason;
pub use pose::PoseTelemetry;
pub use timing::build::{
    FrameAcquireTiming, LayerTargetAllocEvent, ObservationSpan, PipelineBuildEvent,
    PresentWorkerTiming,
};
pub use timing::encoded::{
    CompletedPresentTime, FrameCacheCounts, FrameEncoded, FrameExecPath, FrameOutcome,
    FramePacingCode, FrameSkip, NativeSurfaceId, PresentMarginTiming, SampledSurfaceFrame,
};
pub use timing::fast_paths::CrossBoundaryCounts;
pub use timing::fast_paths::FrameFastPaths;
pub use timing::fast_paths::PacingFastPathSnapshot;
pub use timing::fast_paths::PaintKeepFastPathSnapshot;
pub use timing::fast_paths::PaintKeepMissReason;
pub use timing::fast_paths::PoseFastPathSnapshot;
pub use timing::fast_paths::RemountBlockerCounts;
pub use timing::fast_paths::RemountFastPathSnapshot;
pub use timing::fast_paths::SpatialFastPathSnapshot;
pub use timing::fast_paths::UploadFastPathSnapshot;
pub use timing::fast_paths::UploadRejectCounts;
pub use timing::gpu::{
    CompletedGpuTime, DamageFastPathSnapshot, DamageWholeReasons, FrameGpuStats, GpuMeta,
    damage_area_pct,
};
pub use timing::presented::{FramePresented, PresentedOutcome};
pub use timing::stage::{
    FrameGate, FrameObservation, FrameStage, FrameStageEvent, PointerHandled, StageBoundary,
    WindowFocusEvent, WindowKeyEvent, WindowPointerEvent, WindowPointerKind,
};
pub use timing::stall::ArmSummary;
pub use timing::stall::EncodedAttempt;
pub use timing::stall::FeedbackAvailability;
pub use timing::stall::PresentFeedback;
pub use timing::stall::StallTrialWindow;
pub use timing::stall::TrialStageSummary;
pub use timing::stall::WorkerSample;
pub use timing::stall::analyze_stall_trial;
pub use timing::stall::summarize_arm;
pub use timing::surface_stats::{Pacing, SurfaceCounts, SurfaceStats};
pub use timing::touch::{
    TouchEncodeSample, TouchEncodedTiming, TouchPresentStatus, TouchPresentTiming,
};
pub use types::FrameId;
