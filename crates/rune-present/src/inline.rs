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
use super::query::{HitOutcome, HitQuery, HitRejectReason, HitTimestampTrust};
use super::registry::TargetRegistry;
use super::types::{DeviceGeneration, FrameId, ResourceFence, SurfaceGeneration};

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

    #[inline]
    pub fn config(&self) -> PresenterConfig {
        self.engine.config()
    }

    /// Commits a full authoritative [`SceneSnapshot`] and emits one initial [`PresentedFrame`].
    pub fn apply_snapshot(
        &mut self,
        snapshot: SceneSnapshot,
        now_s: f64,
    ) -> Option<Arc<PresentedFrame>> {
        self.engine.apply_snapshot(snapshot, now_s)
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

    /// Emits a single tick frame if an animation or scroll momentum tick is due at `now_s`.
    pub fn step_if_due(&mut self, now_s: f64) -> Option<Arc<PresentedFrame>> {
        self.engine.sample_at(now_s)
    }

    /// Emits a single coalesced catch-up frame at `now_s` without stepping intermediate ticks.
    pub fn sample_at(&mut self, now_s: f64) -> Option<Arc<PresentedFrame>> {
        self.engine.sample_at(now_s)
    }

    /// Advances all scheduled ticks up to `now_s`, stopping immediately with zero idle work once
    /// all motion settles.
    pub fn advance_to(&mut self, now_s: f64) -> Vec<Arc<PresentedFrame>> {
        self.engine.advance_to(now_s)
    }

    /// Triggers full-snapshot recovery matching a bounded channel overflow on the native executor.
    pub fn notify_channel_overflow(&mut self) {
        self.engine.handle_channel_overflow();
    }

    /// Signals a surface recreation/reconfiguration, invalidating stale-surface frames and
    /// requesting an authoritative snapshot.
    pub fn notify_surface_changed(&mut self, surface_gen: SurfaceGeneration) {
        self.engine.notify_surface_changed(surface_gen);
    }

    /// Signals graphics device loss, invalidating stale-device frames and requesting an
    /// authoritative snapshot.
    pub fn notify_device_lost(&mut self, device_gen: DeviceGeneration) {
        self.engine.notify_device_lost(device_gen);
    }

    /// Supplies the host display-link target scanout timestamp for the next emitted frame.
    pub fn set_next_target_present_s(&mut self, target_present_s: f64) {
        self.engine.set_next_target_present_s(target_present_s);
    }

    /// Updates the predicted scanout deadline of an already-submitted frame.
    pub fn set_frame_target_present(&mut self, frame_id: FrameId, target_present_s: f64) -> bool {
        self.engine
            .set_frame_target_present(frame_id, target_present_s)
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

    /// Upgrades `frame_id` from predicted submission to host-confirmed scanout and retires GPU
    /// resource fences for strictly older frames while keeping hit-test history intact.
    pub fn confirm_presented(&mut self, frame_id: FrameId, actual_present_s: f64) -> bool {
        self.engine.confirm_presented(frame_id, actual_present_s)
    }

    /// Explicitly marks an unconfirmed submitted frame as discarded so hit-testing never selects
    /// it and immediately releases its GPU resource fences.
    pub fn mark_discarded(&mut self, frame_id: FrameId) -> bool {
        self.engine.mark_discarded(frame_id)
    }

    /// Explicitly retires GPU in-flight resource fences for all frames `<= frame_id` without
    /// evicting them from the hit-test ring.
    pub fn retire_gpu_frame(&mut self, frame_id: FrameId) {
        self.engine.retire_gpu_frame(frame_id);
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

    /// Records a host-reported GPU execution duration in milliseconds.
    pub fn record_gpu_ms(&mut self, gpu_ms: f64) {
        self.engine.record_gpu_ms(gpu_ms);
    }

    /// Resolves a pointer query against the exact [`PresentedFrame`] shown at `query.event_time_s`.
    pub fn hit_test(&self, query: &HitQuery) -> HitOutcome {
        self.engine.hit_test(query)
    }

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

    #[inline]
    pub fn is_idle(&self) -> bool {
        self.engine.is_idle()
    }

    #[inline]
    pub fn state(&self) -> &PresentState {
        self.engine.state()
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
    pub fn active_fence_count(&self) -> usize {
        self.engine.active_fence_count()
    }

    #[inline]
    pub fn stats(&self) -> &PresentCadenceStats {
        self.engine.stats()
    }

    pub fn drain_feedback(&mut self) -> Vec<PresenterFeedback> {
        self.engine.drain_feedback()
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

    /// Drains all unpinned released resource fences losslessly (primary + overflow).
    pub fn drain_released_fences(&mut self) -> Vec<ResourceFence> {
        self.engine.drain_released_fences()
    }

    /// Drains up to `max_count` unpinned released resource fences without discarding the rest.
    pub fn drain_released_fences_batch(&mut self, max_count: usize) -> Vec<ResourceFence> {
        self.engine.drain_released_fences_batch(max_count)
    }

    pub fn snapshot_at(&self, next_seq: u64, now_s: f64) -> SceneSnapshot {
        self.engine.snapshot_at(next_seq, now_s)
    }

    pub fn shutdown(&mut self) {
        self.engine.shutdown();
    }
}
