//! Public opt-in independent presentation inspection, patch submission, scanout confirmation, and
//! `PresentedFrame` hit-test helpers on [`Runtime<S>`].

use std::sync::Arc;

use super::*;
use crate::present::{
    FrameId, FrameStatus, FrameTiming, HitOutcome, HitQuery, HitRejectReason, PatchApplyError,
    PresentCadenceStats, PresentedFrame, PresenterFeedback, PropertyUpdate, ResourceFence,
    RetainedLayerContent, RetainedLayerId, ScenePatch,
};

impl<S: 'static> Runtime<S> {
    /// Returns `true` when the window has lazily instantiated an independent presentation bridge.
    /// Always `false` (zero allocations, zero threads, zero wakeups) for windows without retained layers.
    #[inline]
    pub fn present_has_active_executor(&self) -> bool {
        self.core().paint.has_presenter()
    }

    /// Returns `true` when the lazy presenter is backed by native `ThreadedPresenter`.
    #[inline]
    pub fn present_is_threaded(&self) -> bool {
        self.core()
            .paint
            .present
            .as_deref()
            .is_some_and(|p| p.is_threaded())
    }

    /// Background presenter thread wakeup counter (`0` when unused or using `InlinePresenter`).
    #[inline]
    pub fn present_worker_wakeups(&self) -> u64 {
        self.core()
            .paint
            .present
            .as_deref()
            .map_or(0, |p| p.worker_wakeups())
    }

    /// Latest sampled [`PresentedFrame`] if the lazy presenter is active.
    #[inline]
    pub fn present_latest_frame(&self) -> Option<Arc<PresentedFrame>> {
        self.core()
            .paint
            .present
            .as_deref()
            .and_then(|p| p.latest_frame())
    }

    /// Current lifecycle status (`Submitted` / `Confirmed` / `Discarded`) of `frame_id`.
    #[inline]
    pub fn present_frame_status(&self, frame_id: FrameId) -> Option<FrameStatus> {
        self.core()
            .paint
            .present
            .as_deref()
            .and_then(|p| p.frame_status(frame_id))
    }

    /// Timing metadata (`sample_time_s`, `target_present_s`, `confirmed_present_s`) of `frame_id`.
    #[inline]
    pub fn present_frame_timing(&self, frame_id: FrameId) -> Option<FrameTiming> {
        self.core()
            .paint
            .present
            .as_deref()
            .and_then(|p| p.frame_timing(frame_id))
    }

    /// Cadence and CPU/GPU percentile statistics from the lazy presenter, if active.
    #[inline]
    pub fn present_stats(&self) -> Option<PresentCadenceStats> {
        self.core().paint.present.as_deref().map(|p| p.stats())
    }

    /// Captured base instance slice and `overlay_occluders` metadata for live retained layer `id`.
    #[inline]
    pub fn present_layer_content(&self, id: RetainedLayerId) -> Option<&RetainedLayerContent> {
        self.core()
            .paint
            .present
            .as_deref()
            .and_then(|p| p.content_for(id))
    }

    /// Resolves `query` against the exact [`PresentedFrame`] shown at `query.event_time_s`,
    /// yielding whenever higher-z normal UI / popovers / modals occlude the layer at `query.point`.
    pub fn present_hit_test(&self, query: &HitQuery) -> HitOutcome {
        let Some(bridge) = self.core().paint.present.as_deref() else {
            return HitOutcome::Rejected(HitRejectReason::NoPresentedFrame);
        };
        if self
            .core()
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

    /// Submits one imperative [`PropertyUpdate`] (e.g. `ScrollDelta`, `ScrollImpulse`,
    /// `SetTranslation`, `SetOpacity`) and re-composites `self.instances` immediately.
    pub fn present_send_property(&mut self, update: PropertyUpdate) -> Option<Arc<PresentedFrame>> {
        let core = self.core_mut();
        let is_scroll_update = matches!(
            update,
            PropertyUpdate::ScrollDelta { .. }
                | PropertyUpdate::ScrollImpulse { .. }
                | PropertyUpdate::StopScrollMomentum { .. }
                | PropertyUpdate::ScrollCommit { .. }
        );
        let now_s = core.present_clock_s();
        let mut frame = core
            .ensure_present_bridge(false)
            .send_property(update, now_s);
        if !core.paint.host_dot_cycles().is_empty() {
            core.paint.keep.off_once = true;
        }
        let saved_scrolls: Vec<(RetainedLayerId, rune_motion::Vec2)> = if !is_scroll_update {
            frame.as_deref().map_or_else(Vec::new, |f| {
                f.layers
                    .iter()
                    .filter(|l| l.populated_scroll.is_some())
                    .map(|l| (l.id, l.scroll_offset))
                    .collect()
            })
        } else {
            Vec::new()
        };
        let build_gen0 = core.tree.build_gen;
        let _ = core.sync_retained_present_for_upload();
        if core.tree.build_gen != build_gen0 && !saved_scrolls.is_empty() {
            let after = core.paint.present.as_deref().and_then(|b| b.latest_frame());
            for (id, prev_scroll) in saved_scrolls {
                if let Some(cur) = after.as_deref().and_then(|f| f.layer(id)) {
                    let delta = rune_motion::Vec2::new(
                        prev_scroll.x - cur.scroll_offset.x,
                        prev_scroll.y - cur.scroll_offset.y,
                    );
                    if (delta.x.abs() > 1e-4 || delta.y.abs() > 1e-4)
                        && let Some(updated) = core
                            .ensure_present_bridge(false)
                            .send_property(PropertyUpdate::ScrollDelta { id, delta }, now_s)
                    {
                        frame = Some(updated);
                    }
                }
            }
        }
        frame
    }

    /// Submits a caller-authored [`ScenePatch`] directly to the lazy presenter.
    pub fn present_apply_patch(
        &mut self,
        patch: ScenePatch,
    ) -> Result<Option<Arc<PresentedFrame>>, PatchApplyError> {
        let core = self.core_mut();
        let now_s = core.present_clock_s();
        let res = core
            .ensure_present_bridge(false)
            .apply_external_patch(patch, now_s);
        if res.is_ok() {
            if !core.paint.host_dot_cycles().is_empty() {
                core.paint.keep.off_once = true;
            }
            let _ = core.sync_retained_present_for_upload();
        }
        res
    }

    /// Overrides the predicted scanout deadline (`target_present_s`) of `frame_id`.
    pub fn present_set_frame_target_present(
        &mut self,
        frame_id: FrameId,
        target_present_s: f64,
    ) -> bool {
        self.core_mut()
            .paint
            .present
            .as_deref_mut()
            .is_some_and(|p| p.set_frame_target_present(frame_id, target_present_s))
    }

    /// Confirms actual scanout timestamp `actual_present_s` for `frame_id`.
    pub fn present_confirm_frame(&mut self, frame_id: FrameId, actual_present_s: f64) -> bool {
        self.core_mut()
            .paint
            .present
            .as_deref_mut()
            .is_some_and(|p| p.confirm_presented(frame_id, actual_present_s))
    }

    /// Marks an unconfirmed submitted frame as explicitly discarded by the compositor.
    pub fn present_mark_discarded(&mut self, frame_id: FrameId) -> bool {
        self.core_mut()
            .paint
            .present
            .as_deref_mut()
            .is_some_and(|p| p.mark_discarded(frame_id))
    }

    /// Stamps `frame_id`'s predicted scanout target from [`crate::FrameEncoded::presents_at`].
    pub fn present_record_frame_encoded(
        &mut self,
        frame_id: FrameId,
        encoded: &crate::FrameEncoded,
    ) -> bool {
        self.core_mut()
            .paint
            .present
            .as_deref_mut()
            .is_some_and(|p| p.record_frame_encoded(frame_id, encoded))
    }

    /// Feeds host [`crate::FramePresented`] confirmation for `frame_id`.
    pub fn present_record_frame_presented(
        &mut self,
        frame_id: FrameId,
        presented: &crate::FramePresented,
    ) -> bool {
        self.core_mut()
            .paint
            .present
            .as_deref_mut()
            .is_some_and(|p| p.record_frame_presented(frame_id, presented))
    }

    /// Feeds host [`crate::FramePresented`] confirmation matched by its correlated
    /// [`crate::FrameEncoded::seq`].
    pub fn present_record_frame_presented_by_seq(
        &mut self,
        presented: &crate::FramePresented,
    ) -> bool {
        self.core_mut()
            .paint
            .present
            .as_deref_mut()
            .is_some_and(|p| p.record_frame_presented_by_seq(presented))
    }

    /// Returns `true` when un-drained released GPU resource fences spilled past `4,096`.
    #[inline]
    pub fn present_has_fence_backpressure(&self) -> bool {
        self.core()
            .paint
            .present
            .as_deref()
            .is_some_and(|p| p.has_fence_backpressure())
    }

    /// Drains advisory and lifecycle [`PresenterFeedback`] from the lazy presenter.
    pub fn present_drain_feedback(&mut self) -> Vec<PresenterFeedback> {
        self.core_mut()
            .paint
            .present
            .as_deref_mut()
            .map_or_else(Vec::new, |p| p.drain_feedback())
    }

    /// Drains all unpinned released GPU resource fence tokens losslessly.
    pub fn present_drain_released_fences(&mut self) -> Vec<ResourceFence> {
        self.core_mut()
            .paint
            .present
            .as_deref_mut()
            .map_or_else(Vec::new, |p| p.drain_released_fences())
    }

    /// Secondary bounded drain returning up to `max_count` released resource fence tokens.
    pub fn present_drain_released_fences_batch(&mut self, max_count: usize) -> Vec<ResourceFence> {
        self.core_mut()
            .paint
            .present
            .as_deref_mut()
            .map_or_else(Vec::new, |p| p.drain_released_fences_batch(max_count))
    }

    /// Admission and exact rejection-reason counters for the GPU pose-only retained scroll path.
    #[inline]
    pub fn present_pose_telemetry(&self) -> crate::present::PoseTelemetry {
        self.core().present_pose_telemetry()
    }

    /// Current explicit GPU pose-only fast-path state (`Full` when no presenter exists).
    #[inline]
    pub fn present_pose_state(&self) -> crate::present::PoseFastPathState {
        self.core()
            .paint
            .present
            .as_deref()
            .map_or(crate::present::PoseFastPathState::Full, |p| *p.pose_state())
    }

    /// Cumulative number of root `view()` rebuilds executed by this runtime.
    #[inline]
    pub fn present_view_commits(&self) -> u64 {
        self.core().commit.view_commits()
    }

    /// Headless helper arming the single-layer GPU pose state machine at `(atlas_epoch, binding_epoch) == (1, 1)`
    /// without a GPU device (for deterministic cross-platform hit-geometry & admission unit tests).
    #[doc(hidden)]
    pub fn present_arm_pose_headless(
        &mut self,
        target_size_px: [u32; 2],
    ) -> Result<crate::present::PosePlan, crate::present::PoseRejectReason> {
        if !self.core().retained_scroll_observers_settled() {
            return Err(crate::present::PoseRejectReason::UnsupportedSubtree);
        }
        let frame = self
            .present_latest_frame()
            .ok_or(crate::present::PoseRejectReason::NoArmedLayer)?;
        let (armed, plan) = self
            .core()
            .paint
            .present
            .as_deref()
            .ok_or(crate::present::PoseRejectReason::NoArmedLayer)?
            .plan_arm_single_layer(&frame, target_size_px, 1, 1)?;
        match self
            .core_mut()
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

    /// Headless helper stepping and settling one `PoseOnly` frame at `(atlas_epoch, binding_epoch) == (1, 1)`
    /// without a GPU device.
    #[doc(hidden)]
    pub fn present_step_pose_headless(
        &mut self,
        target_size_px: [u32; 2],
    ) -> Result<crate::present::PosePlan, crate::present::PoseRejectReason> {
        self.core().can_pose_only_frame()?;
        let plan = self
            .core_mut()
            .step_retained_pose_only(target_size_px, 1, 1)?;
        if let Some(bridge) = self.core_mut().paint.present.as_deref_mut() {
            bridge.note_pose_submit_succeeded(plan.encoded_frame_id);
        }
        Ok(plan)
    }

    /// Shuts down and drops the lazy presenter (joining any native background thread cleanly).
    pub fn present_shutdown(&mut self) {
        if let Some(mut bridge) = self.core_mut().paint.present.take() {
            bridge.shutdown();
        }
    }
}
