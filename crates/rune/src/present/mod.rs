//! Phase 1 independent presentation of opt-in retained 2D subtrees.
//!
//! All pure presentation engine types, executors ([InlinePresenter], native `ThreadedPresenter`),
//! retained-layer content/composition helpers, and the lazy [PresentBridge] live in
//! `rune-present` (`#![forbid(unsafe_code)]`) and are re-exported here identically.

#![forbid(unsafe_code)]

mod scroll_chrome;

#[cfg(test)]
mod blocker_regression_tests;
#[cfg(test)]
mod host_wiring_tests;
#[cfg(test)]
mod idle_fast_paths_tests;
#[cfg(test)]
mod pose_gpu_tests;

pub use rune_present::ArmedPoseLayer;
pub use rune_present::ArmedScrollChrome;
pub use rune_present::CapturedGesture;
pub use rune_present::ClampedEdges;
pub use rune_present::ClipProvenance;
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
pub use rune_present::EvaluatedScrollChrome;
pub use rune_present::FallbackReason;
pub use rune_present::FallbackRejection;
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
pub use rune_present::POSE_CHROME_QUAD_BYTES;
pub use rune_present::POSE_MAX_ARMED_LAYERS;
pub use rune_present::POSE_MAX_CHROME_QUADS;
pub use rune_present::POSE_MAX_REARM_COMMITS;
pub use rune_present::POSE_MAX_RETAINED_INSTANCES;
pub use rune_present::POSE_PROJECTION_UNIFORM_BYTES;
pub use rune_present::POSE_VIRTUAL_REBASE_LIMIT_PT;
pub use rune_present::PaintedCoverage;
pub use rune_present::PatchApplyError;
pub use rune_present::PatchBatch;
pub use rune_present::PatchOp;
pub use rune_present::PointerQueryKind;
pub use rune_present::PopulatedRange;
pub use rune_present::PoseChromeQuad;
pub use rune_present::PoseFastPathEffect;
pub use rune_present::PoseFastPathEvent;
pub use rune_present::PoseFastPathState;
pub use rune_present::PoseFrameInput;
pub use rune_present::PosePlan;
pub use rune_present::PoseRejectReason;
pub use rune_present::PoseSubmit;
pub use rune_present::PoseTelemetry;
pub use rune_present::PrefetchHint;
pub use rune_present::PresentCadenceStats;
pub use rune_present::PresentEffect;
pub use rune_present::PresentEvent;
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
pub use rune_present::ScrollThresholdBounds;
pub use rune_present::SnapPolicy;
pub use rune_present::SnapshotReason;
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
pub use rune_present::VerticalNativeChromeSpec;
pub use rune_present::VirtualWindowCertificate;
pub use rune_present::append_sampled_layer_instances;
pub(crate) use rune_present::bridge::CapturedLayer;
pub(crate) use rune_present::bridge::FallbackPose;
pub(crate) use rune_present::bridge::OpenRetainedCapture;
pub(crate) use rune_present::bridge::PresentBridge;
pub(crate) use rune_present::composite::intersect_instance_clip;
pub use rune_present::composite_isolated_premul;
pub use rune_present::compute_pose_projection;
pub use rune_present::compute_pose_projection_from_base;
pub(crate) use rune_present::content::MAX_OVERLAY_OCCLUDERS;
pub(crate) use rune_present::content::glyph_pages_mask;
pub(crate) use rune_present::content::hash_retained_content;
pub(crate) use rune_present::content::instances_bytes_eq;
pub use rune_present::normalize_outer_clip_checked;
pub use rune_present::outer_clip_to_integer_scissor;
pub use rune_present::sample_translation_px;
pub use rune_present::slice_has_layers_or_effects;
pub use rune_present::step_pose_fast_path;
pub use rune_present::step_present;

#[doc(hidden)]
pub use scroll_chrome::ScrollChromeDriver;
#[doc(hidden)]
pub use scroll_chrome::VerticalNativeBarSnapshot;

impl crate::El {
    /// Marks this element's subtree as an opt-in Phase 1 independently presented retained 2D layer.
    ///
    /// Eligible subtrees capture their base GPU `Instance` buffer (`Arc<Vec<Instance>>`) at zero
    /// presenter translation and full authored child opacity (`1.0`), commit versioned
    /// [SceneSnapshot] / [ScenePatch] updates to the window's lazy presenter ([InlinePresenter] or
    /// native `ThreadedPresenter`), composite sampled translations, rectangular clips, and isolated
    /// group opacity back into the window's painter stream at this element's exact z-order slot,
    /// and hit-test pointer events against the exact [PresentedFrame] shown to the user while
    /// yielding to higher-z normal UI, portals, popovers, and modals.
    ///
    /// Subtrees with unsupported Phase 1 features (backdrop blur, active IME composition, external
    /// surfaces, turned/projective transforms, sticky/raised overlap, or non-rectangular clips)
    /// fall back automatically to the standard paint path without double-drawing.
    pub fn retained_layer(mut self, spec: RetainedLayerSpec) -> Self {
        self.cold_mut().retained_layer = Some(Box::new(spec));
        self
    }
}

#[cfg(test)]
mod stall_check_tests;

pub use rune_present::ArmSummary;
pub use rune_present::EncodedAttempt;
pub use rune_present::FeedbackAvailability;
pub use rune_present::PresentFeedback;
pub use rune_present::StallTrialWindow;
pub use rune_present::TrialStageSummary;
pub use rune_present::WorkerSample;
pub use rune_present::analyze_stall_trial;
pub use rune_present::summarize_arm;
