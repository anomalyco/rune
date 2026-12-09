//! Synchronous single-thread presenter executor (`InlinePresenter`).
//!
//! Runs the exact same [`crate::present::step_present`] transitions and [`crate::present::CommittedScene`]
//! contract as native `ThreadedPresenter` with zero background threads and zero shared WASM
//! memory requirements (works on Web/WASM without COOP/COEP `SharedArrayBuffer` and in
//! deterministic tests).

use super::engine::{PresenterEngine, PresenterFeedback};
use super::frame::{PresentCadenceStats, PresentedFrame, PresenterConfig};
use super::hit::{HitOutcome, HitQuery};
use super::machine::PresentState;
use super::patch::{PatchApplyError, ScenePatch, SceneSnapshot};
use super::geom::PresentRect;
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
        Self { engine: PresenterEngine::new(config, viewport, dpi_scale, false) }
    }

    /// Creates an inline presenter that also records per-frame CPU sample durations via
    /// [`crate::time::now`] (works natively and on `wasm32`).
    pub fn with_cpu_timing(config: PresenterConfig, viewport: PresentRect, dpi_scale: f32) -> Self {
        Self { engine: PresenterEngine::new(config, viewport, dpi_scale, true) }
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
    ) -> Option<PresentedFrame> {
        self.engine.apply_snapshot(snapshot, now_s)
    }

    /// Applies one generation-fenced, sequence-checked incremental [`ScenePatch`].
    pub fn apply_patch(
        &mut self,
        patch: ScenePatch,
        now_s: f64,
    ) -> Result<Option<PresentedFrame>, PatchApplyError> {
        self.engine.apply_patch(patch, now_s)
    }

    /// Emits a single tick frame if an animation or scroll momentum tick is due at `now_s`.
    pub fn step_if_due(&mut self, now_s: f64) -> Option<PresentedFrame> {
        let (attempt, due_s) = self.engine.next_wake()?;
        if now_s.is_finite() && now_s + 1e-9 >= due_s {
            self.engine.tick(attempt, now_s)
        } else {
            None
        }
    }

    /// Advances all scheduled ticks up to `now_s`, stopping immediately with zero idle work once
    /// all motion settles.
    pub fn advance_to(&mut self, now_s: f64) -> Vec<PresentedFrame> {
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

    /// Upgrades `frame_id` from predicted submission to host-confirmed scanout.
    pub fn confirm_presented(&mut self, frame_id: FrameId, actual_present_s: f64) -> bool {
        self.engine.confirm_presented(frame_id, actual_present_s)
    }

    /// Marks an unconfirmed submitted frame as discarded so hit-testing never selects it.
    pub fn mark_discarded(&mut self, frame_id: FrameId) -> bool {
        self.engine.mark_discarded(frame_id)
    }

    /// Opt-in bridge ingesting [`crate::FramePresented`] feedback relative to monotonic `epoch`.
    pub fn record_platform_present(
        &mut self,
        frame_id: FrameId,
        presented: &crate::FramePresented,
        epoch: crate::time::Instant,
    ) -> bool {
        match presented.presented_at() {
            Some(actual) => {
                let actual_s = actual.saturating_duration_since(epoch).as_secs_f64();
                self.confirm_presented(frame_id, actual_s)
            }
            None => self.mark_discarded(frame_id),
        }
    }

    /// Resolves a pointer query against the exact [`PresentedFrame`] shown at `query.event_time_s`.
    pub fn hit_test(&self, query: &HitQuery) -> HitOutcome {
        self.engine.hit_test(query)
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
    pub fn latest_frame(&self) -> Option<&PresentedFrame> {
        self.engine.history().latest()
    }

    #[inline]
    pub fn frame(&self, frame_id: FrameId) -> Option<&PresentedFrame> {
        self.engine.history().get(frame_id)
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

    pub fn drain_released_fences(&mut self) -> Vec<ResourceFence> {
        self.engine.drain_released_fences()
    }

    pub fn snapshot_at(&self, next_seq: u64, now_s: f64) -> SceneSnapshot {
        self.engine.snapshot_at(next_seq, now_s)
    }

    pub fn shutdown(&mut self) {
        self.engine.shutdown();
    }
}