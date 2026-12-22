//! Phase 1 independent presentation of opt-in retained 2D subtrees.
//!
//! All pure presentation engine types, executors ([InlinePresenter], native `ThreadedPresenter`),
//! retained-layer content/composition helpers, and the lazy [PresentBridge] live in
//! `rune-present` (`#![forbid(unsafe_code)]`) and are re-exported here identically.

#![forbid(unsafe_code)]

use rune_el::present as scroll_chrome;


pub use rune_present::ArmSummary;
pub use rune_present::CapturedGesture;
pub use rune_present::ClampedEdges;
pub use rune_present::CommittedScene;
pub use rune_present::CompositingMode;
pub use rune_present::DEFAULT_CHANNEL_CAPACITY;
pub use rune_present::DEFAULT_HISTORY_CAPACITY;
pub use rune_present::DEFAULT_MAX_CATCHUP_TICKS;
pub use rune_present::DEFAULT_MAX_CONFIRM_LAG_S;
pub use rune_present::DEFAULT_MAX_EXTRAPOLATION_S;
pub use rune_present::DEFAULT_MAX_IN_FLIGHT_GPU_FRAMES;
pub use rune_present::DamageReason;
pub use rune_present::DamageRect;
pub use rune_present::DeviceGeneration;
pub use rune_present::EncodedAttempt;
pub use rune_present::FallbackReason;
pub use rune_present::FallbackRejection;
pub use rune_present::FeedbackAvailability;
pub use rune_present::FenceTracker;
pub use rune_present::FrameId;
#[cfg(not(target_arch = "wasm32"))]
pub use rune_present::FrameObserver;
pub use rune_present::FrameStatus;
pub use rune_present::FrameTiming;
pub use rune_present::HARD_MAX_EXTRAPOLATION_S;
pub use rune_present::HitEntry;
pub use rune_present::HitOutcome;
pub use rune_present::HitQuery;
pub use rune_present::HitRegion;
pub use rune_present::HitRejectReason;
pub use rune_present::HitResult;
pub use rune_present::HitStalenessPolicy;
pub use rune_present::HitTimestampTrust;
pub use rune_present::InlinePresenter;
pub use rune_present::LayerContentKey;
pub use rune_present::LayerSample;
pub use rune_present::LayerTraits;
pub use rune_present::MAX_HISTORY_CAPACITY;
pub use rune_present::PatchApplyError;
pub use rune_present::PatchBatch;
pub use rune_present::PatchOp;
pub use rune_present::PointerQueryKind;
pub use rune_present::PopulatedRange;
pub use rune_present::PoseRejectReason;
pub use rune_present::PoseTelemetry;
pub use rune_present::PrefetchHint;
pub use rune_present::PresentCadenceStats;
pub use rune_present::PresentEffect;
pub use rune_present::PresentEvent;
pub use rune_present::PresentFeedback;
pub use rune_present::PresentRect;
pub use rune_present::PresentState;
pub use rune_present::PresentedFrame;
pub use rune_present::PresentedFrameRing;
pub use rune_present::PresenterConfig;
pub use rune_present::PresenterFeedback;
pub use rune_present::PropertyUpdate;
pub use rune_present::ResourceFence;
pub use rune_present::RetainedLayerContent;
pub use rune_present::RetainedLayerDesc;
pub use rune_present::RetainedLayerId;
pub use rune_present::RetainedLayerSpec;
pub use rune_present::RetainedTargetBinding;
pub use rune_present::SceneGeneration;
pub use rune_present::ScenePatch;
pub use rune_present::SceneSnapshot;
pub use rune_present::ScrollCommitCorrection;
pub use rune_present::ScrollCommitMode;
pub use rune_present::ScrollConfig;
pub use rune_present::ScrollReport;
pub use rune_present::SnapPolicy;
pub use rune_present::SnapshotReason;
pub use rune_present::StallTrialWindow;
pub use rune_present::StructuralOp;
#[cfg(not(target_arch = "wasm32"))]
pub use rune_present::SubmitError;
pub use rune_present::SurfaceGeneration;
pub use rune_present::TargetGeneration;
pub use rune_present::TargetId;
pub use rune_present::TargetRegistry;
#[cfg(not(target_arch = "wasm32"))]
pub use rune_present::ThreadedPacing;
#[cfg(not(target_arch = "wasm32"))]
pub use rune_present::ThreadedPresenter;
pub use rune_present::TimestampKind;
pub use rune_present::TrialStageSummary;
pub use rune_present::WorkerSample;
pub use rune_present::analyze_stall_trial;
pub use rune_present::append_sampled_layer_instances;
#[doc(hidden)] pub use rune_present::bridge::{CapturedLayer, FallbackPose, OpenRetainedCapture, PresentBridge};
#[doc(hidden)] pub use rune_present::composite::intersect_instance_clip;
pub use rune_present::composite_isolated_premul;
#[doc(hidden)] pub use rune_present::content::{MAX_OVERLAY_OCCLUDERS, instances_bytes_eq}; #[cfg(any(feature = "retained-paint", test, feature = "test-hooks"))] #[doc(hidden)] pub use rune_present::content::{glyph_pages_mask, hash_retained_content};
pub use rune_present::sample_translation_px;
pub use rune_present::step_present;
pub use rune_present::summarize_arm;

#[doc(hidden)]
pub use scroll_chrome::ScrollChromeDriver;
