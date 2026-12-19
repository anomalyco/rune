//! Public opt-in independent presentation inspection, patch submission, scanout confirmation, and
//! `PresentedFrame` hit-test helpers on [`Runtime<S>`].

use std::sync::Arc;

use super::*;
use crate::present::{
    FrameId, FrameStatus, FrameTiming, HitOutcome, HitQuery, HitRejectReason, PatchApplyError,
    PresentCadenceStats, PresentedFrame, PresenterFeedback, PropertyUpdate, ResourceFence,
    RetainedLayerContent, RetainedLayerId, ScenePatch,
};

impl RuntimeCore {
    #[inline(never)]
    #[doc(hidden)] pub fn present_is_threaded(&self) -> bool {
        self.paint.present.as_deref().is_some_and(|p| p.is_threaded())
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_worker_wakeups(&self) -> u64 {
        self.paint
            .present
            .as_deref()
            .map_or(0, |p| p.worker_wakeups())
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_latest_frame(&self) -> Option<Arc<PresentedFrame>> {
        self.paint.present.as_deref().and_then(|p| p.latest_frame())
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_frame(&self, frame_id: FrameId) -> Option<Arc<PresentedFrame>> {
        self.paint
            .present
            .as_deref()
            .and_then(|p| p.frame(frame_id))
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_secs_for_instant(&self, at: crate::time::Instant) -> Option<f64> {
        self.paint
            .present
            .as_deref()
            .map(|p| p.secs_for_instant(at))
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_frame_status(&self, frame_id: FrameId) -> Option<FrameStatus> {
        self.paint
            .present
            .as_deref()
            .and_then(|p| p.frame_status(frame_id))
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_frame_timing(&self, frame_id: FrameId) -> Option<FrameTiming> {
        self.paint
            .present
            .as_deref()
            .and_then(|p| p.frame_timing(frame_id))
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_stats(&self) -> Option<PresentCadenceStats> {
        self.paint.present.as_deref().map(|p| p.stats())
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_layer_content(
        &self,
        id: RetainedLayerId,
    ) -> Option<&RetainedLayerContent> {
        self.paint
            .present
            .as_deref()
            .and_then(|p| p.content_for(id))
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_hit_test(&self, query: &HitQuery) -> HitOutcome {
        let Some(bridge) = self.paint.present.as_deref() else {
            return HitOutcome::Rejected(HitRejectReason::NoPresentedFrame);
        };
        if self
            .modal_blocking_point(query.point.x, query.point.y)
            .is_some()
        {
            return match bridge.select_frame_for_query(query) {
                Ok((frame, trust, _)) => HitOutcome::Miss {
                    frame_id: frame.frame_id,
                    trust,
                },
                Err(reason) => HitOutcome::Rejected(reason),
            };
        }
        bridge.hit_test_presented(query)
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_send_property(
        &mut self,
        update: PropertyUpdate,
    ) -> Option<Arc<PresentedFrame>> {
        if !crate::present::PresentBridge::ENABLED {
            return None;
        }
        let now_s = hooks::paint::present_clock_s(self);
        let frame = hooks::paint::ensure_present_bridge(self, false)
            .send_property(update, now_s);
        if !self.paint.host_dot_cycles().is_empty() || !self.paint.host_carets().is_empty() {
            hooks::paint::set_keep_off_once(&mut self.paint);
        }
        let _ = hooks::paint::sync_retained_present_for_upload(self);
        self.paint
            .present
            .as_deref()
            .and_then(|b| b.latest_frame())
            .or(frame)
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_apply_patch(
        &mut self,
        patch: ScenePatch,
    ) -> Result<Option<Arc<PresentedFrame>>, PatchApplyError> {
        if !crate::present::PresentBridge::ENABLED {
            return Err(PatchApplyError::Stopped);
        }
        let now_s = hooks::paint::present_clock_s(self);
        let res = hooks::paint::ensure_present_bridge(self, false)
            .apply_external_patch(patch, now_s);
        if res.is_ok() {
            if !self.paint.host_dot_cycles().is_empty() || !self.paint.host_carets().is_empty() {
                hooks::paint::set_keep_off_once(&mut self.paint);
            }
            let _ = hooks::paint::sync_retained_present_for_upload(self);
        }
        res
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_set_frame_target_present(
        &mut self,
        frame_id: FrameId,
        target_present_s: f64,
    ) -> bool {
        self.paint
            .present
            .as_deref_mut()
            .is_some_and(|p| p.set_frame_target_present(frame_id, target_present_s))
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_confirm_frame(
        &mut self,
        frame_id: FrameId,
        actual_present_s: f64,
    ) -> bool {
        self.paint
            .present
            .as_deref_mut()
            .is_some_and(|p| p.confirm_presented(frame_id, actual_present_s))
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_mark_discarded(&mut self, frame_id: FrameId) -> bool {
        self.paint
            .present
            .as_deref_mut()
            .is_some_and(|p| p.mark_discarded(frame_id))
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_record_frame_encoded(
        &mut self,
        frame_id: FrameId,
        encoded: &crate::FrameEncoded,
    ) -> bool {
        self.paint
            .present
            .as_deref_mut()
            .is_some_and(|p| p.record_frame_encoded(frame_id, encoded))
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_record_frame_presented(
        &mut self,
        frame_id: FrameId,
        presented: &crate::FramePresented,
    ) -> bool {
        self.paint
            .present
            .as_deref_mut()
            .is_some_and(|p| p.record_frame_presented(frame_id, presented))
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_record_frame_presented_by_seq(
        &mut self,
        presented: &crate::FramePresented,
    ) -> bool {
        self.paint
            .present
            .as_deref_mut()
            .is_some_and(|p| p.record_frame_presented_by_seq(presented))
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_has_fence_backpressure(&self) -> bool {
        self.paint
            .present
            .as_deref()
            .is_some_and(|p| p.has_fence_backpressure())
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_drain_feedback(&mut self) -> Vec<PresenterFeedback> {
        self.paint
            .present
            .as_deref_mut()
            .map_or_else(Vec::new, |p| p.drain_feedback())
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_drain_released_fences(&mut self) -> Vec<ResourceFence> {
        self.paint
            .present
            .as_deref_mut()
            .map_or_else(Vec::new, |p| p.drain_released_fences())
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_drain_released_fences_batch(
        &mut self,
        max_count: usize,
    ) -> Vec<ResourceFence> {
        self.paint
            .present
            .as_deref_mut()
            .map_or_else(Vec::new, |p| p.drain_released_fences_batch(max_count))
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_pose_state(&self) -> crate::present::PoseFastPathState {
        self.paint
            .present
            .as_deref()
            .map_or(crate::present::PoseFastPathState::Full, |p| p.pose_state().clone())
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_arm_pose_headless(
        &mut self,
        target_size_px: [u32; 2],
    ) -> Result<crate::present::PosePlan, crate::present::PoseRejectReason> {
        if !hooks::paint::retained_scroll_observers_settled(self) {
            return Err(crate::present::PoseRejectReason::UnsupportedSubtree);
        }
        let frame = self
            .present_latest_frame()
            .ok_or(crate::present::PoseRejectReason::NoArmedLayer)?;
        let (armed, plan) = self
            .paint
            .present
            .as_deref()
            .ok_or(crate::present::PoseRejectReason::NoArmedLayer)?
            .plan_arm_single_layer(&frame, target_size_px, 1, 1)?;
        match self
            .paint
            .present
            .as_deref_mut()
            .ok_or(crate::present::PoseRejectReason::NoArmedLayer)?
            .commit_armed_pose(armed)
        {
            crate::present::PoseFastPathEffect::None => Ok(plan),
            _ => Err(crate::present::PoseRejectReason::UnsupportedSubtree),
        }
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_step_pose_headless(
        &mut self,
        target_size_px: [u32; 2],
    ) -> Result<crate::present::PosePlan, crate::present::PoseRejectReason> {
        hooks::paint::can_pose_only_frame(self)?;
        let plan = match hooks::paint::step_retained_pose_only(self, target_size_px, 1, 1) {
            Ok(plan) => plan,
            Err(reason) => {
                for id in self.take_after_presented() {
                    self.answer_after_presented(id, crate::PresentedOutcome::Discarded);
                }
                return Err(reason);
            }
        };
        if let Some(bridge) = self.paint.present.as_deref_mut() {
            bridge.note_pose_submit_succeeded(plan.encoded_frame_id);
        }
        for id in self.take_after_presented() {
            self.answer_after_presented(id, crate::PresentedOutcome::Presented(None));
        }
        Ok(plan)
    }

    #[inline(never)]
    #[doc(hidden)] pub fn present_shutdown(&mut self) {
        if let Some(mut bridge) = self.paint.present.take() {
            bridge.shutdown();
        }
    }
}

impl<S: 'static> Runtime<S> {
    /// Returns `true` when the window has lazily instantiated an independent presentation bridge.
    /// Always `false` (zero allocations, zero threads, zero wakeups) for windows without retained layers.
    #[inline]
    pub fn present_has_active_executor(&self) -> bool {
        hooks::paint::has_presenter(&self.core().paint)
    }

    /// Returns `true` when the lazy presenter is backed by native `ThreadedPresenter`.
    #[inline]
    pub fn present_is_threaded(&self) -> bool {
        self.core().present_is_threaded()
    }

    /// Background presenter thread wakeup counter (`0` when unused or using `InlinePresenter`).
    #[inline]
    pub fn present_worker_wakeups(&self) -> u64 {
        self.core().present_worker_wakeups()
    }

    /// Latest sampled [`PresentedFrame`] if the lazy presenter is active.
    #[inline]
    pub fn present_latest_frame(&self) -> Option<Arc<PresentedFrame>> {
        self.core().present_latest_frame()
    }

    /// Retained [`PresentedFrame`] matching `frame_id`, if still inside the bounded history ring.
    #[inline]
    pub fn present_frame(&self, frame_id: FrameId) -> Option<Arc<PresentedFrame>> {
        self.core().present_frame(frame_id)
    }

    /// Converts a monotonic host [`Instant`](crate::time::Instant) to seconds since the active
    /// presenter's epoch, matching [`FrameTiming::sample_time_s`].
    #[inline]
    pub fn present_secs_for_instant(&self, at: crate::time::Instant) -> Option<f64> {
        self.core().present_secs_for_instant(at)
    }

    /// Current lifecycle status (`Submitted` / `Confirmed` / `Discarded`) of `frame_id`.
    #[inline]
    pub fn present_frame_status(&self, frame_id: FrameId) -> Option<FrameStatus> {
        self.core().present_frame_status(frame_id)
    }

    /// Timing metadata (`sample_time_s`, `target_present_s`, `confirmed_present_s`) of `frame_id`.
    #[inline]
    pub fn present_frame_timing(&self, frame_id: FrameId) -> Option<FrameTiming> {
        self.core().present_frame_timing(frame_id)
    }

    /// Cadence and CPU/GPU percentile statistics from the lazy presenter, if active.
    #[inline]
    pub fn present_stats(&self) -> Option<PresentCadenceStats> {
        self.core().present_stats()
    }

    /// Captured base instance slice and `overlay_occluders` metadata for live retained layer `id`.
    #[inline]
    pub fn present_layer_content(&self, id: RetainedLayerId) -> Option<&RetainedLayerContent> {
        self.core().present_layer_content(id)
    }

    /// Resolves `query` against the exact [`PresentedFrame`] shown at `query.event_time_s`,
    /// yielding whenever higher-z normal UI / popovers / modals occlude the layer at `query.point`.
    #[inline]
    pub fn present_hit_test(&self, query: &HitQuery) -> HitOutcome {
        self.core().present_hit_test(query)
    }

    /// Submits one imperative [`PropertyUpdate`] (e.g. `ScrollDelta`, `ScrollImpulse`,
    /// `SetTranslation`, `SetOpacity`) and re-composites `self.instances` immediately.
    #[inline]
    pub fn present_send_property(&mut self, update: PropertyUpdate) -> Option<Arc<PresentedFrame>> {
        self.core_mut().present_send_property(update)
    }

    /// Submits a caller-authored [`ScenePatch`] directly to the lazy presenter.
    #[inline]
    pub fn present_apply_patch(
        &mut self,
        patch: ScenePatch,
    ) -> Result<Option<Arc<PresentedFrame>>, PatchApplyError> {
        self.core_mut().present_apply_patch(patch)
    }

    /// Overrides the predicted scanout deadline (`target_present_s`) of `frame_id`.
    #[inline]
    pub fn present_set_frame_target_present(
        &mut self,
        frame_id: FrameId,
        target_present_s: f64,
    ) -> bool {
        self.core_mut()
            .present_set_frame_target_present(frame_id, target_present_s)
    }

    /// Confirms actual scanout timestamp `actual_present_s` for `frame_id`.
    #[inline]
    pub fn present_confirm_frame(&mut self, frame_id: FrameId, actual_present_s: f64) -> bool {
        self.core_mut()
            .present_confirm_frame(frame_id, actual_present_s)
    }

    /// Marks an unconfirmed submitted frame as explicitly discarded by the compositor.
    #[inline]
    pub fn present_mark_discarded(&mut self, frame_id: FrameId) -> bool {
        self.core_mut().present_mark_discarded(frame_id)
    }

    /// Stamps `frame_id`'s predicted scanout target from [`crate::FrameEncoded::presents_at`].
    #[inline]
    pub fn present_record_frame_encoded(
        &mut self,
        frame_id: FrameId,
        encoded: &crate::FrameEncoded,
    ) -> bool {
        self.core_mut()
            .present_record_frame_encoded(frame_id, encoded)
    }

    /// Feeds host [`crate::FramePresented`] confirmation for `frame_id`.
    #[inline]
    pub fn present_record_frame_presented(
        &mut self,
        frame_id: FrameId,
        presented: &crate::FramePresented,
    ) -> bool {
        self.core_mut()
            .present_record_frame_presented(frame_id, presented)
    }

    /// Feeds host [`crate::FramePresented`] confirmation matched by its correlated
    /// [`crate::FrameEncoded::seq`].
    #[inline]
    pub fn present_record_frame_presented_by_seq(
        &mut self,
        presented: &crate::FramePresented,
    ) -> bool {
        self.core_mut()
            .present_record_frame_presented_by_seq(presented)
    }

    /// Returns `true` when un-drained released GPU resource fences spilled past `4,096`.
    #[inline]
    pub fn present_has_fence_backpressure(&self) -> bool {
        self.core().present_has_fence_backpressure()
    }

    /// Drains advisory and lifecycle [`PresenterFeedback`] from the lazy presenter.
    #[inline]
    pub fn present_drain_feedback(&mut self) -> Vec<PresenterFeedback> {
        self.core_mut().present_drain_feedback()
    }

    /// Drains all unpinned released GPU resource fence tokens losslessly.
    #[inline]
    pub fn present_drain_released_fences(&mut self) -> Vec<ResourceFence> {
        self.core_mut().present_drain_released_fences()
    }

    /// Secondary bounded drain returning up to `max_count` released resource fence tokens.
    #[inline]
    pub fn present_drain_released_fences_batch(&mut self, max_count: usize) -> Vec<ResourceFence> {
        self.core_mut()
            .present_drain_released_fences_batch(max_count)
    }

    /// Admission and exact rejection-reason counters for the GPU pose-only retained scroll path.
    #[inline]
    pub fn present_pose_telemetry(&self) -> crate::present::PoseTelemetry {
        hooks::paint::present_pose_telemetry(self.core())
    }

    /// Current explicit GPU pose-only fast-path state (`Full` when no presenter exists).
    #[inline]
    pub fn present_pose_state(&self) -> crate::present::PoseFastPathState {
        self.core().present_pose_state()
    }

    /// Cumulative number of root `view()` rebuilds executed by this runtime.
    #[inline]
    pub fn present_view_commits(&self) -> u64 {
        self.core().commit.view_commits()
    }

    /// Headless helper arming the single-layer GPU pose state machine at `(atlas_epoch, binding_epoch) == (1, 1)`
    /// without a GPU device (for deterministic cross-platform hit-geometry & admission unit tests).
    #[doc(hidden)]
    #[inline]
    pub fn present_arm_pose_headless(
        &mut self,
        target_size_px: [u32; 2],
    ) -> Result<crate::present::PosePlan, crate::present::PoseRejectReason> {
        self.core_mut().present_arm_pose_headless(target_size_px)
    }

    /// Headless helper stepping and settling one `PoseOnly` frame at `(atlas_epoch, binding_epoch) == (1, 1)`
    /// without a GPU device.
    #[doc(hidden)]
    #[inline]
    pub fn present_step_pose_headless(
        &mut self,
        target_size_px: [u32; 2],
    ) -> Result<crate::present::PosePlan, crate::present::PoseRejectReason> {
        self.core_mut().present_step_pose_headless(target_size_px)
    }

    /// Shuts down and drops the lazy presenter (joining any native background thread cleanly).
    #[inline]
    pub fn present_shutdown(&mut self) {
        self.core_mut().present_shutdown();
    }
}
