//! Phase 1 independent presentation of opt-in retained 2D subtrees.
//!
//! Separates committing new application content from sampling and presenting content already
//! available, using one versioned snapshot/patch contract and one explicit `rune::machine` state
//! machine ([`step_present`]) shared identically across two executors:
//!
//! - [`InlinePresenter`]: synchronous single-thread executor used on Web/WASM (no COOP/COEP
//!   `SharedArrayBuffer` required) and in deterministic tests.
//! - `ThreadedPresenter` (native only): dedicated display-paced `std::thread` executor consuming
//!   [`ScenePatch`] messages over a bounded channel with zero idle wakeups once settled.
//!
//! # Phase 1 scope and explicit exclusions
//!
//! Supported inside opt-in retained 2D layers:
//! - Fixed layout bounds, 2D spring/instant translation, device-scale snapping.
//! - Isolated group opacity ([`CompositingMode::IsolatedGroup`]) — never naive child-alpha multiply.
//! - Axis-aligned rectangular clips and incremental old+new ink damage calculation.
//! - Committed scroll momentum strictly clamped to the contiguous [`PopulatedRange`], with
//!   epoch-fenced cumulative delta reconciliation ([`ScrollCommitCorrection`]) preventing
//!   double-applied deltas.
//! - Exact [`PresentedFrame`] hit-testing over a bounded `Arc<PresentedFrame>` history ring
//!   (distinguishing confirmed vs predicted scanout deadlines, bounding stale-confirmation lag,
//!   rejecting explicitly discarded or future frames and stale target generations, never
//!   extrapolating press/release, and clamping extrapolation to already-captured continuous gestures).
//!
//! Excluded in Phase 1 (gracefully rejected via [`FallbackReason`] back to the standard paint path):
//! backdrop blur, active IME composition, external video/native surfaces, 3D/projective transforms,
//! sticky/overlapping clip effects, 4-edge live reflow, and non-rectangular clip intersections.
//! GPU indirect draws, Metal ICBs, and existing paint-cache retirement are intentionally out of
//! scope for Phase 1.

#![forbid(unsafe_code)]

mod bridge;
mod composite;
mod content;
mod engine;
mod feedback;
mod frame;
mod geom;
mod hit;
mod inline;
mod layer;
mod machine;
mod motion;
mod patch;
mod query;
mod registry;
mod scene;
#[cfg(not(target_arch = "wasm32"))]
mod threaded;
mod types;
#[cfg(not(target_arch = "wasm32"))]
mod worker;

#[cfg(test)]
mod blocker_regression_tests;
#[cfg(test)]
mod executor_tests;
#[cfg(test)]
mod hit_tests;
#[cfg(test)]
mod host_wiring_tests;
#[cfg(test)]
mod recovery_tests;
#[cfg(test)]
mod review_fixes_tests;
#[cfg(test)]
mod scene_tests;

pub(crate) use bridge::CapturedLayer;
pub(crate) use bridge::FallbackPose;
pub(crate) use bridge::OpenRetainedCapture;
pub(crate) use bridge::PresentBridge;
pub use composite::append_sampled_layer_instances;
pub(crate) use composite::intersect_instance_clip;
pub use composite::sample_translation_px;
pub use content::LayerContentKey;
pub(crate) use content::MAX_OVERLAY_OCCLUDERS;
pub use content::RetainedLayerContent;
pub use content::RetainedLayerSpec;
pub use content::RetainedTargetBinding;
pub(crate) use content::glyph_pages_mask;
pub(crate) use content::hash_retained_content;
pub(crate) use content::instances_bytes_eq;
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
