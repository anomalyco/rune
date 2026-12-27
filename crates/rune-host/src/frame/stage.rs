//! Per-window input and frame-stage observability hooks.
//!
//! Pure stage-observability machinery lives in `rune-present`; this module wires Rune's text
//! profiling hook installation and `frame::profile::Phase -> FrameStage` emission.

#[allow(unused_imports)]
pub use rune_present::pose::{
    PoseDirtySubreason, PoseNoArmedReason, PoseRejectReason, PoseTelemetry,
};
pub use rune_present::timing::build::{
    FrameAcquireTiming, LayerTargetAllocEvent, ObservationSpan, PipelineBuildEvent,
    PresentWorkerTiming,
};
#[allow(unused_imports)]
#[doc(hidden)]
pub use rune_present::timing::build::{ObserverSession, push_background_present_worker};
#[allow(unused_imports)]
pub use rune_present::timing::encoded::{
    CompletedPresentTime, FrameExecPath, FramePacingCode, PresentMarginTiming,
};
pub use rune_present::timing::fast_paths::CrossBoundaryCounts;
pub use rune_present::timing::fast_paths::FrameFastPaths;
#[cfg(not(target_arch = "wasm32"))]
pub use rune_present::timing::fast_paths::PacingFastPathSnapshot;
pub use rune_present::timing::fast_paths::PaintKeepFastPathSnapshot;
#[cfg(any(feature = "retained-paint", test, feature = "test-hooks"))]
pub use rune_present::timing::fast_paths::PaintKeepMissReason;
pub use rune_present::timing::fast_paths::PoseFastPathSnapshot;
pub use rune_present::timing::fast_paths::RemountBlockerCounts;
pub use rune_present::timing::fast_paths::RemountFastPathSnapshot;
pub use rune_present::timing::fast_paths::SpatialFastPathSnapshot;
pub use rune_present::timing::fast_paths::UploadFastPathSnapshot;
pub use rune_present::timing::fast_paths::UploadRejectCounts;
pub use rune_present::timing::gpu::{
    CompletedGpuTime, DamageFastPathSnapshot, DamageWholeReasons, FrameGpuStats, GpuMeta,
    damage_area_pct,
};
pub use rune_present::timing::stage::{
    FrameGate, FrameObservation, FrameStage, FrameStageEvent, PointerHandled, StageBoundary,
    WindowFocusEvent, WindowKeyEvent, WindowPointerEvent, WindowPointerKind,
};
#[allow(unused_imports)]
#[doc(hidden)] pub use rune_present::timing::stage::{
    FrameStageScope, HostObservability, ObservationRegistration, ObservationSlot,
    OnFrameObservation, OnFrameStage, OnWindowFocus, OnWindowKey, OnWindowPointer, SharedWindowPointer, StageGuard, StageRegistration,
    StageScopeGuard, WindowObservability, active, emit, mask_outer_scope, obs_active,
};
pub use rune_present::timing::touch::{
    TouchEncodeSample, TouchEncodedTiming, TouchPresentStatus, TouchPresentTiming,
};
#[allow(unused_imports)]
#[doc(hidden)]
pub use rune_present::timing::touch::{
    DrawnTouchTiming, PendingTouchPresent, ResolvedTouchPresent, TouchLatencyTracker,
};

/// Installs Rune's text-stage and renderer pipeline/layer build-observation hooks, once per
/// process.
fn install_observability_hooks() {
    crate::frame::profile::install_text_hook();
    rune_render_core::build_obs::install_default();
}

/// Creates a `HostObservability` and installs Rune's text-stage and render build-observation
/// hooks whenever stage or observation callbacks are registered.
#[inline]
#[doc(hidden)] pub fn new_host_observability(
    obs: WindowObservability,
    window: Option<&str>,
) -> HostObservability {
    HostObservability::new_with_hook(obs, window, install_observability_hooks)
}

#[inline(always)]
#[doc(hidden)] pub fn emit_phase(phase: crate::frame::profile::Phase, boundary: StageBoundary) {
    if !active() {
        return;
    }
    let stage = match phase {
        crate::frame::profile::Phase::View => FrameStage::View,
        crate::frame::profile::Phase::Commit => FrameStage::Commit,
        crate::frame::profile::Phase::Layout => FrameStage::Layout,
        crate::frame::profile::Phase::Text => FrameStage::Text,
        crate::frame::profile::Phase::Paint => FrameStage::Paint,
        crate::frame::profile::Phase::Apply => FrameStage::Apply,
    };
    emit(stage, boundary);
}
