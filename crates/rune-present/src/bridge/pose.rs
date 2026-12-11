//! GPU pose-only fast-path state, latching, submission lifecycle, and telemetry methods on
//! [`PresentBridge`].

use rune_motion::Vec2;

use super::PresentBridge;
use crate::geom::PresentRect;
use crate::pose::{
    ArmedPoseLayer, POSE_MAX_ARMED_LAYERS, PoseFastPathEffect, PoseFastPathEvent,
    PoseFastPathState, PoseFrameInput, PosePlan, PoseRejectReason, PoseSubmit, PoseTelemetry,
    step_pose_fast_path,
};
use crate::types::{FrameId, sanitize_scale};
use crate::virtual_window::POSE_MAX_REARM_COMMITS;

mod chrome;
mod plan;
mod unpainted;

/// Explicit bounded lazy/same-gesture arming request state machine on [`PresentBridge`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum LazyPoseArmRequest {
    #[default]
    Idle,
    Pending {
        remaining_commits: u8,
        requested_at_rev: u64,
    },
}

impl PresentBridge {
    /// Current explicit pose fast-path state (`Full`, `Armed`, `PosePending`, or `Reconcile`).
    #[inline]
    pub fn pose_state(&self) -> &PoseFastPathState {
        &self.pose_state
    }

    /// Admission and exact rejection-reason telemetry counters for the GPU pose-only fast path.
    #[inline]
    pub fn pose_telemetry(&self) -> PoseTelemetry {
        self.pose_telemetry
    }

    /// Returns the armed layer metadata when currently in [`PoseFastPathState::Armed`].
    #[inline]
    pub fn armed_pose_layer(&self) -> Option<&ArmedPoseLayer> {
        self.pose_state.armed()
    }

    /// Returns the currently pending [`PosePlan`] latched for this frame, if any.
    #[inline]
    pub fn pending_pose_plan(&self) -> Option<PosePlan> {
        self.pose_state.pending_plan()
    }

    /// Monotonic counter incremented every time a normal commit replaces `base_instances`.
    #[inline]
    pub fn base_stream_rev(&self) -> u64 {
        self.base_stream_rev
    }

    /// Returns `true` when host arming was already attempted for the current `base_stream_rev`.
    #[inline]
    pub fn already_attempted_arm_for_current_rev(&self) -> bool {
        self.base_stream_rev == 0 || self.last_arm_attempted_rev == self.base_stream_rev
    }

    /// Requests lazy GPU pose arming on the next commit because an actual wheel/trackpad scroll
    /// gesture targeted an eligible unarmed retained viewport.
    #[inline]
    pub fn request_lazy_pose_arm(&mut self) {
        self.lazy_pose_arm = LazyPoseArmRequest::Pending {
            remaining_commits: POSE_MAX_REARM_COMMITS,
            requested_at_rev: self.base_stream_rev,
        };
    }

    /// Carries a bounded same-gesture re-arm request across up to [`POSE_MAX_REARM_COMMITS`]
    /// full/refill commits after an in-gesture painted-coverage or virtual-window handoff.
    #[inline]
    pub fn request_same_gesture_rearm(&mut self) {
        self.request_lazy_pose_arm();
    }

    /// Clears any pending lazy or same-gesture pose arming request.
    #[inline]
    pub fn clear_lazy_pose_arm(&mut self) {
        self.lazy_pose_arm = LazyPoseArmRequest::Idle;
    }

    /// Advances the bounded same-gesture re-arm budget by one committed base-stream revision.
    #[inline]
    pub(super) fn note_rearm_commit_advanced(&mut self) {
        if let LazyPoseArmRequest::Pending {
            remaining_commits,
            requested_at_rev,
        } = self.lazy_pose_arm
            && self.base_stream_rev != requested_at_rev.wrapping_add(1)
        {
            self.lazy_pose_arm = if remaining_commits > 1 {
                LazyPoseArmRequest::Pending {
                    remaining_commits: remaining_commits - 1,
                    requested_at_rev,
                }
            } else {
                LazyPoseArmRequest::Idle
            };
        }
    }

    /// Returns `true` when a wheel/trackpad scroll gesture has requested lazy GPU pose arming.
    #[inline]
    pub fn wants_lazy_pose_arm(&self) -> bool {
        matches!(
            self.lazy_pose_arm,
            LazyPoseArmRequest::Pending {
                remaining_commits,
                ..
            } if remaining_commits > 0
        )
    }

    /// Records that host arming succeeded/staged for the current `base_stream_rev`.
    #[inline]
    pub fn mark_arm_attempted_for_current_rev(&mut self) {
        self.last_arm_attempted_rev = self.base_stream_rev;
        self.lazy_pose_arm = LazyPoseArmRequest::Idle;
    }

    /// Records that `plan_arm_single_layer` deferred arming on the current `base_stream_rev`
    /// (e.g. while budgeted virtual overscan fill is still in flight) without dropping the
    /// bounded same-gesture re-arm request for subsequent refill commits.
    #[inline]
    pub fn note_arm_deferred_for_current_rev(&mut self) {
        self.last_arm_attempted_rev = self.base_stream_rev;
    }

    /// Consumes whether a completed pose-only scroll burst needs a trailing hover refresh.
    #[inline]
    pub fn take_pose_burst_hover_refresh(&mut self) -> bool {
        core::mem::take(&mut self.pose_burst_needs_hover_refresh)
    }

    /// Records one wheel frame evaluated against the pose-only fast path.
    #[inline]
    pub fn record_pose_wheel_frame(&mut self) {
        self.pose_telemetry.record_wheel_frame();
    }

    /// Records a pose-only rejection reason in telemetry.
    #[inline]
    pub fn record_pose_rejection(&mut self, reason: PoseRejectReason) {
        self.pose_telemetry.record_rejected(reason);
    }

    /// Marks whether a pose-eligible wheel delta arrived since the last frame.
    #[inline]
    pub fn set_pending_pose_wheel(&mut self, pending: bool) {
        self.pending_pose_wheel = pending;
    }

    /// Returns `true` when a direct wheel/pan delta was already staged for this frame.
    #[inline]
    pub fn has_pending_pose_wheel(&self) -> bool {
        self.pending_pose_wheel
    }

    /// Returns `true` when an armed layer is ready and either a pose-eligible wheel arrived or the
    /// presenter has a newer uncomposited/animating pose frame ready to draw.
    #[inline]
    pub fn can_take_pose_only_frame(&self) -> bool {
        matches!(self.pose_state, PoseFastPathState::Armed(_))
            && self.has_base_stream
            && self.contents.len() == POSE_MAX_ARMED_LAYERS
            && (self.pending_pose_wheel || self.has_uncomposited_frame() || self.is_animating())
    }

    /// Transitions the pose state machine into `Armed` once the GPU buffer has been populated with
    /// `[prefix, raw_retained_instances, suffix]`.
    pub fn commit_armed_pose(&mut self, armed: ArmedPoseLayer) -> PoseFastPathEffect {
        self.pending_pose_wheel = false;
        self.lazy_pose_arm = LazyPoseArmRequest::Idle;
        step_pose_fast_path(
            &mut self.pose_state,
            PoseFastPathEvent::Arm(armed),
            &mut self.pose_telemetry,
        )
    }

    /// Latches exactly one [`PresentedFrame`](crate::frame::PresentedFrame), validates generations/epochs/coverage, and produces
    /// a [`PosePlan`] without splicing any CPU instances.
    #[allow(clippy::too_many_arguments)]
    pub fn try_begin_pose_frame(
        &mut self,
        now_s: f64,
        viewport: PresentRect,
        dpi_scale: f32,
        target_size_px: [u32; 2],
        atlas_epoch: u64,
        binding_epoch: u64,
        overlay_hits: &mut Vec<[f32; 4]>,
    ) -> Result<PosePlan, PoseRejectReason> {
        self.pending_pose_wheel = false;
        if self.contents.len() != POSE_MAX_ARMED_LAYERS || !self.has_base_stream {
            let reason = if self.contents.is_empty() {
                PoseRejectReason::NoArmedLayer
            } else {
                PoseRejectReason::MultipleRetainedLayers
            };
            self.invalidate_pose(reason, None, Vec2::ZERO);
            return Err(reason);
        }
        let Some(frame) = self.sample_or_latest(now_s) else {
            self.invalidate_pose(PoseRejectReason::NoArmedLayer, None, Vec2::ZERO);
            return Err(PoseRejectReason::NoArmedLayer);
        };
        if frame.layers.len() != POSE_MAX_ARMED_LAYERS {
            let reason = if frame.layers.is_empty() {
                PoseRejectReason::EmptyOrClippedOut
            } else {
                PoseRejectReason::MultipleRetainedLayers
            };
            self.invalidate_pose(reason, None, Vec2::ZERO);
            return Err(reason);
        }
        let input = PoseFrameInput {
            frame_id: frame.frame_id,
            scene_gen: frame.scene_gen,
            surface_gen: frame.surface_gen,
            device_gen: frame.device_gen,
            viewport,
            dpi_scale: sanitize_scale(dpi_scale),
            target_size_px,
            atlas_epoch,
            binding_epoch,
            sample: frame.layers[0],
        };
        match step_pose_fast_path(
            &mut self.pose_state,
            PoseFastPathEvent::BeginPose(input),
            &mut self.pose_telemetry,
        ) {
            PoseFastPathEffect::DrawPose(plan) => {
                self.pose_burst_needs_hover_refresh = true;
                if self.contents[0].scroll_chrome.is_some() {
                    self.chrome_pose_dirty = true;
                }
                if !self.contents[0].overlay_local_rects.is_empty() {
                    crate::composite::splice_presented_overlay_hits(
                        &self.base_overlay_hits,
                        &frame,
                        &self.contents,
                        overlay_hits,
                    );
                }
                Ok(plan)
            }
            PoseFastPathEffect::RequestFullCommit { reason, .. } => {
                if reason == PoseRejectReason::OutsidePaintedCoverage {
                    self.request_same_gesture_rearm();
                }
                Err(reason)
            }
            PoseFastPathEffect::RetireEncodedPose {
                encoded_frame_id, ..
            } => {
                let _ = self.mark_discarded(encoded_frame_id);
                self.retire_gpu_frame(encoded_frame_id);
                Err(PoseRejectReason::SubmitFailed)
            }
            PoseFastPathEffect::None | PoseFastPathEffect::ReleaseGpuBindings => {
                Err(PoseRejectReason::NoArmedLayer)
            }
        }
    }

    /// Marks the pending pose frame `encoded_frame_id` as successfully submitted to the GPU,
    /// returning the state machine from `PosePending` to `Armed` without re-querying latest frame.
    pub fn note_pose_submit_succeeded(&mut self, encoded_frame_id: FrameId) {
        self.finish_pose_submit_event(
            PoseFastPathEvent::SubmitSucceeded { encoded_frame_id },
            encoded_frame_id,
        );
    }

    /// Like [`Self::note_pose_submit_succeeded`], recording exact GPU chrome vs 16-byte content
    /// payload bytes reported by the renderer.
    pub fn note_pose_submit_succeeded_with_stats(
        &mut self,
        encoded_frame_id: FrameId,
        submit: PoseSubmit,
    ) {
        self.finish_pose_submit_event(
            PoseFastPathEvent::SubmitSucceededWithStats {
                encoded_frame_id,
                submit,
            },
            encoded_frame_id,
        );
    }

    fn finish_pose_submit_event(&mut self, event: PoseFastPathEvent, encoded_frame_id: FrameId) {
        let effect = step_pose_fast_path(&mut self.pose_state, event, &mut self.pose_telemetry);
        match effect {
            PoseFastPathEffect::None => {
                self.last_composited_frame_id = Some(encoded_frame_id);
            }
            PoseFastPathEffect::RetireEncodedPose {
                encoded_frame_id: stale,
                ..
            } => {
                let _ = self.mark_discarded(stale);
                self.retire_gpu_frame(stale);
            }
            _ => {}
        }
    }

    /// Retires `encoded_frame_id` when GPU encoding, acquire, or submission failed so the failed
    /// pose frame is never correlated or settled.
    pub fn note_pose_submit_failed(&mut self, encoded_frame_id: FrameId, reason: PoseRejectReason) {
        let effect = step_pose_fast_path(
            &mut self.pose_state,
            PoseFastPathEvent::SubmitFailed {
                encoded_frame_id,
                reason,
            },
            &mut self.pose_telemetry,
        );
        let retire_id = match effect {
            PoseFastPathEffect::RetireEncodedPose {
                encoded_frame_id: id,
                ..
            } => id,
            _ => encoded_frame_id,
        };
        let _ = self.mark_discarded(retire_id);
        self.retire_gpu_frame(retire_id);
    }

    /// Invalidates any armed or pending GPU pose fast-path state and records `reason`.
    pub fn invalidate_pose(
        &mut self,
        reason: PoseRejectReason,
        authoritative_offset: Option<Vec2>,
        residual_delta: Vec2,
    ) -> PoseFastPathEffect {
        self.pending_pose_wheel = false;
        let effect = step_pose_fast_path(
            &mut self.pose_state,
            PoseFastPathEvent::Invalidate {
                reason,
                authoritative_offset,
                residual_delta,
            },
            &mut self.pose_telemetry,
        );
        if let PoseFastPathEffect::RetireEncodedPose {
            encoded_frame_id, ..
        } = effect
        {
            let _ = self.mark_discarded(encoded_frame_id);
            self.retire_gpu_frame(encoded_frame_id);
        }
        effect
    }

    /// Clears `Reconcile` / `Armed` back to `Full` on a normal full commit or rest/shutdown
    /// without double-counting rejection telemetry.
    pub(super) fn reset_pose_to_full_quiet(&mut self) {
        self.pending_pose_wheel = false;
        self.pose_burst_needs_hover_refresh = false;
        self.last_applied_chrome = None;
        if let PoseFastPathState::PosePending { plan, .. } = self.pose_state {
            let _ = self.mark_discarded(plan.encoded_frame_id);
            self.retire_gpu_frame(plan.encoded_frame_id);
        }
        let _ = step_pose_fast_path(
            &mut self.pose_state,
            PoseFastPathEvent::CommittedFull,
            &mut self.pose_telemetry,
        );
    }
}
