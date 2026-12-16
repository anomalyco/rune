//! Synchronous single-thread presenter executor (`InlinePresenter`).
//!
//! Runs the exact same [`crate::step_present`] transitions and [`crate::CommittedScene`]
//! contract as native `ThreadedPresenter` with zero background threads and zero shared WASM
//! memory requirements (works on Web/WASM without COOP/COEP `SharedArrayBuffer` and in
//! deterministic tests).

use std::sync::Arc;

use super::engine::PresenterEngine;
use super::feedback::PresenterFeedback;
use super::frame::{
    FrameStatus, FrameTiming, PresentCadenceStats, PresentedFrame, PresenterConfig,
};
use super::geom::PresentRect;
use super::machine::PresentState;
use super::patch::{PatchApplyError, ScenePatch, SceneSnapshot};
use super::query::{HitOutcome, HitQuery};
#[cfg(any(feature = "retained-layers", test))]
use super::query::{HitRejectReason, HitTimestampTrust};
#[cfg(any(feature = "retained-layers", test))]
use super::registry::TargetRegistry;
use super::types::{DeviceGeneration, FrameId, ResourceFence, SurfaceGeneration};

/// Generates [`InlinePresenter`] methods forwarding their arguments unchanged to `self.engine`.
macro_rules! forward {
    () => {};
    (
        $(#[$m:meta])*
        fn $name:ident(&self $(, $arg:ident: $ty:ty)*) $(-> $ret:ty)? => $target:ident;
        $($rest:tt)*
    ) => {
        $(#[$m])*
        pub fn $name(&self $(, $arg: $ty)*) $(-> $ret)? {
            self.engine.$target($($arg),*)
        }
        forward!($($rest)*);
    };
    (
        $(#[$m:meta])*
        fn $name:ident(&mut self $(, $arg:ident: $ty:ty)*) $(-> $ret:ty)? => $target:ident;
        $($rest:tt)*
    ) => {
        $(#[$m])*
        pub fn $name(&mut self $(, $arg: $ty)*) $(-> $ret)? {
            self.engine.$target($($arg),*)
        }
        forward!($($rest)*);
    };
}

/// Synchronous single-thread presenter sharing identical state transitions with native
/// `ThreadedPresenter`.
#[derive(Debug)]
pub struct InlinePresenter {
    engine: PresenterEngine,
}

impl InlinePresenter {
    /// Creates an inline presenter without wall-clock CPU sampling (deterministic timestamps).
    pub fn new(config: PresenterConfig, viewport: PresentRect, dpi_scale: f32) -> Self {
        Self {
            engine: PresenterEngine::new(config, viewport, dpi_scale, false),
        }
    }

    /// Creates an inline presenter that also records per-frame CPU sample durations via
    /// [`rune_core::time::now`] (works natively and on `wasm32`).
    pub fn with_cpu_timing(config: PresenterConfig, viewport: PresentRect, dpi_scale: f32) -> Self {
        Self {
            engine: PresenterEngine::new(config, viewport, dpi_scale, true),
        }
    }

    forward! {
        #[inline]
        fn config(&self) -> PresenterConfig => config;
        /// Commits a full authoritative [`SceneSnapshot`] and emits one initial [`PresentedFrame`].
        fn apply_snapshot(&mut self, snapshot: SceneSnapshot, now_s: f64)
            -> Option<Arc<PresentedFrame>> => apply_snapshot;
    }

    /// Applies one generation-fenced, sequence-checked incremental [`ScenePatch`].
    pub fn apply_patch(
        &mut self,
        patch: ScenePatch,
        now_s: f64,
    ) -> Result<Option<Arc<PresentedFrame>>, PatchApplyError> {
        self.engine.apply_patch(patch, now_s, true)
    }

    /// Applies a burst of incremental patches and emits **one** coalesced [`PresentedFrame`] at
    /// the final patch timestamp.
    pub fn apply_patch_batch(
        &mut self,
        patches: impl IntoIterator<Item = (ScenePatch, f64)>,
    ) -> Result<Option<Arc<PresentedFrame>>, PatchApplyError> {
        let mut last_t: Option<f64> = None;
        for (patch, t) in patches {
            let _ = self.engine.apply_patch(patch, t, false)?;
            last_t = Some(t);
        }
        Ok(last_t.and_then(|t| self.engine.flush_deferred_frame(t)))
    }

    forward! {
        /// Emits a single tick frame if an animation or scroll momentum tick is due at `now_s`.
        fn step_if_due(&mut self, now_s: f64) -> Option<Arc<PresentedFrame>> => sample_at;
        /// Emits a single coalesced catch-up frame at `now_s` without stepping intermediate ticks.
        fn sample_at(&mut self, now_s: f64) -> Option<Arc<PresentedFrame>> => sample_at;
        /// Advances all scheduled ticks up to `now_s`, stopping immediately with zero idle work
        /// once all motion settles.
        fn advance_to(&mut self, now_s: f64) -> Vec<Arc<PresentedFrame>> => advance_to;
        /// Triggers full-snapshot recovery matching a bounded channel overflow on the native
        /// executor.
        fn notify_channel_overflow(&mut self) => handle_channel_overflow;
        /// Signals a surface recreation/reconfiguration, invalidating stale-surface frames and
        /// requesting an authoritative snapshot.
        fn notify_surface_changed(&mut self, surface_gen: SurfaceGeneration)
            => notify_surface_changed;
        /// Signals graphics device loss, invalidating stale-device frames and requesting an
        /// authoritative snapshot.
        fn notify_device_lost(&mut self, device_gen: DeviceGeneration) => notify_device_lost;
        /// Supplies the host display-link target scanout timestamp for the next emitted frame.
        fn set_next_target_present_s(&mut self, target_present_s: f64) => set_next_target_present_s;
        /// Updates the predicted scanout deadline of an already-submitted frame.
        fn set_frame_target_present(&mut self, frame_id: FrameId, target_present_s: f64) -> bool
            => set_frame_target_present;
    }

    /// Opt-in bridge stamping `frame_id`'s predicted scanout target from
    /// [`crate::timing::encoded::FrameEncoded::presents_at`] relative to monotonic `epoch`.
    pub fn record_frame_encoded_target(
        &mut self,
        frame_id: FrameId,
        encoded: &crate::timing::encoded::FrameEncoded,
        epoch: rune_core::time::Instant,
    ) -> bool {
        match encoded.presents_at() {
            Some(target) => {
                let target_s = target.saturating_duration_since(epoch).as_secs_f64();
                self.set_frame_target_present(frame_id, target_s)
            }
            None => false,
        }
    }

    /// Opt-in bridge ingesting [`crate::timing::presented::FramePresented`] feedback relative to monotonic `epoch`.
    ///
    /// When `presented.presented_at()` is `None`, the frame remains [`FrameStatus::Submitted`]
    /// rather than being marked discarded, because swap-chain APIs (such as DXGI) can omit
    /// overwritten timestamps on frames that actually displayed. Call [`Self::mark_discarded`]
    /// only on an explicit compositor discard event.
    pub fn record_platform_present(
        &mut self,
        frame_id: FrameId,
        presented: &crate::timing::presented::FramePresented,
        epoch: rune_core::time::Instant,
    ) -> bool {
        match presented.presented_at() {
            Some(actual) => {
                let actual_s = actual.saturating_duration_since(epoch).as_secs_f64();
                self.confirm_presented(frame_id, actual_s)
            }
            None => false,
        }
    }

    forward! {
        /// Upgrades `frame_id` from predicted submission to host-confirmed scanout and retires GPU
        /// resource fences for strictly older frames while keeping hit-test history intact.
        fn confirm_presented(&mut self, frame_id: FrameId, actual_present_s: f64) -> bool
            => confirm_presented;
        /// Explicitly marks an unconfirmed submitted frame as discarded so hit-testing never
        /// selects it and immediately releases its GPU resource fences.
        fn mark_discarded(&mut self, frame_id: FrameId) -> bool => mark_discarded;
        /// Resizes the hit-test history ring (clamped to `1..=MAX_HISTORY_CAPACITY`).
        fn set_history_capacity(&mut self, capacity: usize) => set_history_capacity;
        /// Explicitly retires GPU in-flight resource fences for all frames `<= frame_id` without
        /// evicting them from the hit-test ring.
        fn retire_gpu_frame(&mut self, frame_id: FrameId) => retire_gpu_frame;
        /// Records a host-reported GPU execution duration in milliseconds.
        fn record_gpu_ms(&mut self, gpu_ms: f64) => record_gpu_ms;
        /// Resolves a pointer query against the exact [`PresentedFrame`] shown at
        /// `query.event_time_s`.
        fn hit_test(&self, query: &HitQuery) -> HitOutcome => hit_test;
    }

    #[cfg(any(feature = "retained-layers", test))]
    pub(crate) fn select_frame_for_query(
        &self,
        query: &HitQuery,
    ) -> Result<(Arc<PresentedFrame>, HitTimestampTrust, &TargetRegistry), HitRejectReason> {
        let (frame, trust) = self.engine.history().select_frame_for_query(query)?;
        Ok((frame, trust, self.engine.targets()))
    }

    /// Next required wake timestamp in seconds, or `None` when settled (zero idle wakeups).
    #[inline]
    pub fn next_wake_time(&self) -> Option<f64> {
        self.engine.next_wake().map(|(_, due_s)| due_s)
    }

    forward! {
        #[inline]
        fn is_idle(&self) -> bool => is_idle;
        #[inline]
        fn state(&self) -> &PresentState => state;
    }

    #[inline]
    pub fn latest_frame(&self) -> Option<Arc<PresentedFrame>> {
        self.engine.history().latest().cloned()
    }

    #[inline]
    pub fn frame(&self, frame_id: FrameId) -> Option<Arc<PresentedFrame>> {
        self.engine.history().get(frame_id).cloned()
    }

    #[inline]
    pub fn frame_status(&self, frame_id: FrameId) -> Option<FrameStatus> {
        self.engine.history().status_of(frame_id)
    }

    #[inline]
    pub fn frame_timing(&self, frame_id: FrameId) -> Option<FrameTiming> {
        self.engine.history().timing_of(frame_id)
    }

    #[inline]
    pub fn history_len(&self) -> usize {
        self.engine.history().len()
    }

    #[inline]
    pub fn history_evictions(&self) -> u64 {
        self.engine.history().evictions()
    }

    forward! {
        #[inline]
        fn active_fence_count(&self) -> usize => active_fence_count;
        #[inline]
        fn stats(&self) -> &PresentCadenceStats => stats;
        fn drain_feedback(&mut self) -> Vec<PresenterFeedback> => drain_feedback;
    }

    /// `true` when un-drained released GPU resource fences spilled past `4,096` into overflow.
    #[inline]
    pub fn has_fence_backpressure(&self) -> bool {
        self.engine.released_fences().has_backpressure()
    }

    /// Number of pending released GPU resource fence tokens across primary and overflow buffers.
    #[inline]
    pub fn pending_released_fence_count(&self) -> usize {
        self.engine.released_fences().pending_len()
    }

    forward! {
        /// Drains all unpinned released resource fences losslessly (primary + overflow).
        fn drain_released_fences(&mut self) -> Vec<ResourceFence> => drain_released_fences;
        /// Drains up to `max_count` unpinned released resource fences without discarding the rest.
        fn drain_released_fences_batch(&mut self, max_count: usize) -> Vec<ResourceFence>
            => drain_released_fences_batch;
        fn snapshot_at(&self, next_seq: u64, now_s: f64) -> SceneSnapshot => snapshot_at;
        fn shutdown(&mut self) => shutdown;
    }
}
