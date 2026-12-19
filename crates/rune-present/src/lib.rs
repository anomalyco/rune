//! Zero-GPU, zero-windowing independent presentation engine, retained-layer composition bridge,
//! and frame-timing/pacing state machines for Rune.
//!
//! Separates committing new application content from sampling and presenting content already
//! available, using one versioned snapshot/patch contract and one explicit `rune_core::machine`
//! state machine ([step_present]) shared identically across two executors:
//!
//! - [InlinePresenter]: synchronous single-thread executor used on Web/WASM (no COOP/COEP
//!   `SharedArrayBuffer` required) and in deterministic tests.
//! - `ThreadedPresenter` (native only): dedicated display-paced `std::thread` executor consuming
//!   [ScenePatch] messages over a bounded channel with zero idle wakeups once settled.

#![forbid(unsafe_code)]

#[doc(hidden)]
pub mod bridge;
#[doc(hidden)]
pub mod composite;
#[doc(hidden)]
pub mod content;
mod engine;
#[doc(hidden)]
pub mod feedback;
mod frame;
mod geom;
mod hit;
mod inline;
mod layer;
mod machine;
mod motion;
mod patch;
#[doc(hidden)]
pub mod pose;
mod query;
mod registry;
mod scene;
#[cfg(not(target_arch = "wasm32"))]
mod threaded;
mod types;
#[doc(hidden)]
pub mod virtual_window;
#[cfg(not(target_arch = "wasm32"))]
mod worker;

pub mod pacing;
#[doc(hidden)]
pub mod timing;

#[cfg(test)]
mod executor_tests;
#[cfg(test)]
mod hit_tests;
#[cfg(test)]
mod hot_loop_tests;
#[cfg(test)]
mod pose_tests;
#[cfg(test)]
mod recovery_tests;
#[cfg(test)]
mod review_fixes_tests;
#[cfg(test)]
mod scene_tests;
#[cfg(test)]
mod virtual_window_tests;

pub use composite::append_sampled_layer_instances;
pub use composite::normalize_outer_clip_checked;
pub use composite::sample_translation_px;
pub use content::LayerContentKey;
pub use content::RetainedLayerContent;
pub use content::RetainedLayerSpec;
pub use content::RetainedTargetBinding;
pub use feedback::PresenterFeedback;
pub use frame::DamageReason;
pub use frame::DamageRect;
pub use frame::FrameStatus;
pub use frame::FrameTiming;
pub use frame::HitEntry;
pub use frame::LayerSample;
pub use frame::PresentCadenceStats;
pub use frame::PresentedFrame;
pub use frame::PresenterConfig;
pub use frame::TimestampKind;
pub use geom::ClampedEdges;
pub use geom::PopulatedRange;
pub use geom::PrefetchHint;
pub use geom::PresentRect;
pub use hit::PresentedFrameRing;
pub use inline::InlinePresenter;
pub use machine::PresentEffect;
pub use machine::PresentEvent;
pub use machine::PresentState;
pub use machine::step_present;
pub use patch::FallbackRejection;
pub use patch::PatchApplyError;
pub use patch::PatchBatch;
pub use patch::PatchOp;
pub use patch::PropertyUpdate;
pub use patch::ScenePatch;
pub use patch::SceneSnapshot;
pub use patch::ScrollCommitCorrection;
pub use patch::ScrollCommitMode;
pub use patch::ScrollReport;
pub use patch::SnapshotReason;
pub use patch::StructuralOp;
pub use pose::ArmedPoseLayer;
pub use pose::ArmedScrollChrome;
pub use pose::ClipProvenance;
pub use pose::EvaluatedScrollChrome;
pub use pose::POSE_AXIS_X;
pub use pose::POSE_AXIS_Y;
pub use pose::POSE_CHROME_QUAD_BYTES;
pub use pose::POSE_MAX_ARMED_LAYERS;
pub use pose::POSE_MAX_CAPTURE_OVERSCAN_VP;
pub use pose::POSE_MAX_CHROME_QUADS;
pub use pose::POSE_MAX_FADE_QUADS;
pub use pose::POSE_MAX_RETAINED_INSTANCES;
pub use pose::POSE_MAX_STATIONARY_SPANS;
pub use pose::POSE_MIN_CAPTURE_OVERSCAN_PT;
pub use pose::POSE_PROJECTION_UNIFORM_BYTES;
pub use pose::PaintedCoverage;
pub use pose::PoseChromeQuad;
pub use pose::PoseFastPathEffect;
pub use pose::PoseFastPathEvent;
pub use pose::PoseFastPathState;
pub use pose::PoseFrameInput;
pub use pose::PosePlan;
pub use pose::PoseDirtySubreason;
pub use pose::PoseNoArmedReason;
pub use pose::PoseRejectReason;
pub use pose::PoseSubmit;
pub use pose::PoseTelemetry;
pub use pose::RetainedScrollFadeEdge;
pub use pose::RetainedScrollFadeSpec;
pub use pose::ScrollFadeCapture;
pub use pose::StationaryCapture;
pub use pose::StationaryTargetSpans;
pub use pose::VerticalNativeChromeSpec;
pub use pose::compute_pose_projection;
pub use pose::compute_pose_projection_from_base;
pub use pose::outer_clip_to_integer_scissor;
pub use pose::slice_has_layers_or_effects;
pub use pose::stationary_spans_valid;
pub use pose::step_pose_fast_path;
pub use query::CapturedGesture;
pub use query::HitOutcome;
pub use query::HitQuery;
pub use query::HitRejectReason;
pub use query::HitResult;
pub use query::HitStalenessPolicy;
pub use query::HitTimestampTrust;
pub use query::PointerQueryKind;
pub use registry::FenceTracker;
pub use registry::TargetRegistry;
pub use scene::CommittedScene;
#[cfg(not(target_arch = "wasm32"))]
pub use threaded::FrameObserver;
#[cfg(not(target_arch = "wasm32"))]
pub use threaded::SubmitError;
#[cfg(not(target_arch = "wasm32"))]
pub use threaded::ThreadedPacing;
#[cfg(not(target_arch = "wasm32"))]
pub use threaded::ThreadedPresenter;
pub use timing::build::{
    FrameAcquireTiming, LayerTargetAllocEvent, ObservationSpan, PipelineBuildEvent,
    PresentWorkerTiming,
};
pub use timing::encoded::{
    CompletedPresentTime, FrameCacheCounts, FrameEncoded, FrameExecPath, FrameOutcome,
    FramePacingCode, FrameSkip, NativeSurfaceId, SampledSurfaceFrame,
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
pub use types::CompositingMode;
pub use types::DEFAULT_CHANNEL_CAPACITY;
pub use types::DEFAULT_HISTORY_CAPACITY;
pub use types::DEFAULT_MAX_CATCHUP_TICKS;
pub use types::DEFAULT_MAX_CONFIRM_LAG_S;
pub use types::DEFAULT_MAX_EXTRAPOLATION_S;
pub use types::DEFAULT_MAX_IN_FLIGHT_GPU_FRAMES;
pub use types::DeviceGeneration;
pub use types::FallbackReason;
pub use types::FrameId;
pub use types::HARD_MAX_EXTRAPOLATION_S;
pub use types::HitRegion;
pub use types::LayerTraits;
pub use types::MAX_HISTORY_CAPACITY;
pub use types::ResourceFence;
pub use types::RetainedLayerDesc;
pub use types::RetainedLayerId;
pub use types::SceneGeneration;
pub use types::ScrollConfig;
pub use types::SnapPolicy;
pub use types::SurfaceGeneration;
pub use types::TargetGeneration;
pub use types::TargetId;
pub use types::composite_isolated_premul;
pub use virtual_window::POSE_MAX_REARM_COMMITS;
pub use virtual_window::POSE_VIRTUAL_REBASE_LIMIT_PT;
pub use virtual_window::ScrollThresholdBounds;
pub use virtual_window::VirtualWindowCertificate;
