//! GPU pose-only fast-path state, latching, submission lifecycle, and telemetry methods on
//! [`PresentBridge`].

use rune_motion::Vec2;

use super::PresentBridge;
use crate::geom::PresentRect;
use crate::pose::{
    ArmedPoseLayer, POSE_MAX_ARMED_LAYERS, PoseFastPathEffect, PoseFastPathEvent,
    PoseFastPathState, PoseFrameInput, PoseNoArmedReason, PosePlan, PoseRejectReason, PoseSubmit,
    PoseTelemetry, step_pose_fast_path,
};
use crate::types::{FrameId, sanitize_scale};
use crate::virtual_window::POSE_MAX_REARM_COMMITS;

mod chrome;
mod plan;
mod unpainted;

/// Explicit state machine tracking GPU pose-arming attempts against
/// [`PresentBridge::base_stream_rev`].
///
/// `Deferred { rev }` never blocks a subsequent settled arming attempt at the same
/// `base_stream_rev`, whereas `Failed { rev }` and `Armed { rev }` suppress redundant retries
/// on an unchanged static stream until `base_stream_rev` advances or the pose layer disarms.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArmAttemptState {
    #[default]
    Untried,
    Deferred {
        rev: u64,
    },
    Failed {
        rev: u64,
    },
    Armed {
        rev: u64,
    },
}

/// Events driving [`step_arm_attempt`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArmAttemptEvent {
    Armed { rev: u64 },
    Deferred { rev: u64 },
    Failed { rev: u64 },
    Reset,
}

/// Pure transition function for [`ArmAttemptState`].
#[inline]
pub fn step_arm_attempt(state: &mut ArmAttemptState, event: ArmAttemptEvent) {
    *state = match event {
        ArmAttemptEvent::Armed { rev } if rev > 0 => ArmAttemptState::Armed { rev },
        ArmAttemptEvent::Deferred { rev } if rev > 0 => ArmAttemptState::Deferred { rev },
        ArmAttemptEvent::Failed { rev } if rev > 0 => ArmAttemptState::Failed { rev },
        ArmAttemptEvent::Armed { .. }
        | ArmAttemptEvent::Deferred { .. }
        | ArmAttemptEvent::Failed { .. }
        | ArmAttemptEvent::Reset => ArmAttemptState::Untried,
    };
}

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

/// Explicit tracking of consecutive arm-then-reject cycles with zero admitted `PoseOnly` frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PoseArmYield {
    /// No unproven armed layer or at least one `PoseOnly` frame succeeded since the most recent arm.
    #[default]
    Healthy,
    /// Armed layer has not yet delivered a successful `PoseOnly` frame; carries prior consecutive
    /// zero-yield arm count and whether the single zero-yield transient-wake grace exemption in
    /// this gesture has already been spent.
    ArmedUnproven {
        prior_zero_yield_arms: u8,
        transient_wake_exempt_used: bool,
        large_step_exemptions: u8,
    },
    /// Disarmed after consecutive zero-yield arm cycles without an admitted `PoseOnly` frame
    /// (or after spending the single zero-yield transient-wake grace exemption).
    ZeroYieldStreak {
        consecutive_zero_pose_arms: u8,
        transient_wake_exempt_used: bool,
        large_step_exemptions: u8,
    },
}

impl PresentBridge {
    /// Cap on consecutive arm-then-reject cycles with zero admitted `PoseOnly` frames before
    /// suppressing same-gesture re-arming so persistent blockers never thrash `ArmAndDraw -> Disarm`.
    pub const MAX_ZERO_YIELD_REARMS: u8 = 2;
    /// Cap on consecutive large-step `OutsidePaintedCoverage` exemptions (`|dy| >= half_span` with
    /// `painted_span > viewport_h`) before zero-yield disarm accounting resumes.
    pub const MAX_CONSECUTIVE_LARGE_STEP_EXEMPTIONS: u8 = 3;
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

    /// Current explicit arm-attempt state for [`Self::base_stream_rev`].
    #[inline]
    pub fn arm_attempt_state(&self) -> ArmAttemptState {
        self.arm_attempt
    }

    /// Returns `true` when host arming already succeeded or structurally failed for the current
    /// `base_stream_rev`. Transient [`ArmAttemptState::Deferred`] never blocks a subsequent
    /// settled attempt at the same revision.
    #[inline]
    pub fn already_attempted_arm_for_current_rev(&self) -> bool {
        if self.base_stream_rev == 0 {
            return true;
        }
        match self.arm_attempt {
            ArmAttemptState::Armed { rev } | ArmAttemptState::Failed { rev } => {
                rev == self.base_stream_rev
            }
            ArmAttemptState::Untried | ArmAttemptState::Deferred { .. } => false,
        }
    }

    /// Slides the armed layer's certified [`VirtualWindowCertificate`] `observed_visible_*` range
    /// and `O(1)` bounds in-place after a verified read-only `on_visible_rows` callback.
    #[inline]
    pub fn slide_armed_visible_rows(&mut self, first_vis: usize, end_vis: usize) -> bool {
        self.pose_state
            .armed_mut()
            .and_then(|armed| armed.virtual_window.as_mut())
            .is_some_and(|cert| cert.slide_observed_visible(first_vis, end_vis))
    }

    /// Like [`Self::slide_armed_visible_rows`], anchoring guard bounds against the live raw and
    /// snapped list offsets.
    #[inline]
    pub fn slide_armed_visible_rows_at(
        &mut self,
        first_vis: usize,
        end_vis: usize,
        raw_list_offset: f64,
        snapped_list_offset: f64,
    ) -> bool {
        self.pose_state
            .armed_mut()
            .and_then(|armed| armed.virtual_window.as_mut())
            .is_some_and(|cert| {
                cert.slide_observed_visible_at(
                    first_vis,
                    end_vis,
                    raw_list_offset,
                    snapped_list_offset,
                )
            })
    }

    /// Consecutive arm-then-reject cycles in the current gesture that delivered zero `PoseOnly`
    /// frames. Resets to `0` on any successful `PoseOnly` frame or new lazy-arm gesture.
    #[inline]
    pub fn consecutive_zero_pose_arms(&self) -> u8 {
        match self.pose_arm_yield {
            PoseArmYield::Healthy => 0,
            PoseArmYield::ArmedUnproven {
                prior_zero_yield_arms,
                ..
            } => prior_zero_yield_arms,
            PoseArmYield::ZeroYieldStreak {
                consecutive_zero_pose_arms,
                ..
            } => consecutive_zero_pose_arms,
        }
    }

    #[inline]
    fn note_zero_yield_arm_disarmed(&mut self) {
        if let PoseArmYield::ArmedUnproven {
            prior_zero_yield_arms,
            transient_wake_exempt_used,
            large_step_exemptions,
        } = self.pose_arm_yield
        {
            let next = prior_zero_yield_arms.saturating_add(1);
            self.pose_arm_yield = PoseArmYield::ZeroYieldStreak {
                consecutive_zero_pose_arms: next,
                transient_wake_exempt_used,
                large_step_exemptions,
            };
            if next >= Self::MAX_ZERO_YIELD_REARMS {
                self.clear_lazy_pose_arm();
            }
        }
    }

    #[inline]
    fn note_transient_wake_arm_disarmed(&mut self) {
        if let PoseArmYield::ArmedUnproven {
            prior_zero_yield_arms,
            transient_wake_exempt_used,
            large_step_exemptions,
        } = self.pose_arm_yield
        {
            if !transient_wake_exempt_used {
                self.pose_arm_yield = PoseArmYield::ZeroYieldStreak {
                    consecutive_zero_pose_arms: prior_zero_yield_arms,
                    transient_wake_exempt_used: true,
                    large_step_exemptions,
                };
            } else {
                let next = prior_zero_yield_arms.saturating_add(1);
                self.pose_arm_yield = PoseArmYield::ZeroYieldStreak {
                    consecutive_zero_pose_arms: next,
                    transient_wake_exempt_used: true,
                    large_step_exemptions,
                };
                if next >= Self::MAX_ZERO_YIELD_REARMS {
                    self.clear_lazy_pose_arm();
                }
            }
        }
    }

    #[inline]
    fn note_large_step_arm_disarmed(&mut self) {
        if let PoseArmYield::ArmedUnproven {
            prior_zero_yield_arms,
            transient_wake_exempt_used,
            large_step_exemptions,
        } = self.pose_arm_yield
        {
            if large_step_exemptions < Self::MAX_CONSECUTIVE_LARGE_STEP_EXEMPTIONS {
                self.pose_arm_yield = PoseArmYield::ZeroYieldStreak {
                    consecutive_zero_pose_arms: prior_zero_yield_arms,
                    transient_wake_exempt_used,
                    large_step_exemptions: large_step_exemptions.saturating_add(1),
                };
            } else {
                self.note_zero_yield_arm_disarmed();
            }
        }
    }

    #[inline]
    fn on_pose_disarmed(&mut self, count_zero_yield: bool, large_coverage_step: bool) {
        if large_coverage_step {
            self.note_large_step_arm_disarmed();
        } else if count_zero_yield {
            self.note_zero_yield_arm_disarmed();
        } else {
            self.note_transient_wake_arm_disarmed();
        }
        if self.pose_state.armed_or_pending().is_none()
            && self.consecutive_zero_pose_arms() < Self::MAX_ZERO_YIELD_REARMS
        {
            step_arm_attempt(&mut self.arm_attempt, ArmAttemptEvent::Reset);
        }
    }

    /// Requests lazy GPU pose arming on the next commit because an actual wheel/trackpad scroll
    /// gesture targeted an eligible unarmed retained viewport.
    #[inline]
    pub fn request_lazy_pose_arm(&mut self) {
        self.pose_arm_yield = PoseArmYield::Healthy;
        self.lazy_pose_arm = LazyPoseArmRequest::Pending {
            remaining_commits: POSE_MAX_REARM_COMMITS,
            requested_at_rev: self.base_stream_rev,
        };
    }

    /// Carries a bounded same-gesture re-arm request across up to [`POSE_MAX_REARM_COMMITS`]
    /// full/refill commits after an in-gesture painted-coverage, virtual-window, transient gate,
    /// or post-submit handoff. Suppressed once [`Self::consecutive_zero_pose_arms`] reaches
    /// [`Self::MAX_ZERO_YIELD_REARMS`].
    #[inline]
    pub fn request_same_gesture_rearm(&mut self) {
        if self.consecutive_zero_pose_arms() >= Self::MAX_ZERO_YIELD_REARMS {
            self.clear_lazy_pose_arm();
            return;
        }
        self.lazy_pose_arm = LazyPoseArmRequest::Pending {
            remaining_commits: POSE_MAX_REARM_COMMITS,
            requested_at_rev: self.base_stream_rev,
        };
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
        step_arm_attempt(
            &mut self.arm_attempt,
            ArmAttemptEvent::Armed {
                rev: self.base_stream_rev,
            },
        );
        self.lazy_pose_arm = LazyPoseArmRequest::Idle;
    }

    /// Records that `plan_arm_single_layer` deferred arming transiently on the current
    /// `base_stream_rev` without blocking a subsequent settled attempt at the same revision or
    /// dropping the bounded same-gesture re-arm request.
    #[inline]
    pub fn note_arm_deferred_for_current_rev(&mut self) {
        step_arm_attempt(
            &mut self.arm_attempt,
            ArmAttemptEvent::Deferred {
                rev: self.base_stream_rev,
            },
        );
    }

    /// Records that host arming structurally failed on the current `base_stream_rev`, preventing
    /// redundant retries on an unchanged ineligible stream until `base_stream_rev` advances.
    #[inline]
    pub fn note_arm_failed_for_current_rev(&mut self) {
        step_arm_attempt(
            &mut self.arm_attempt,
            ArmAttemptEvent::Failed {
                rev: self.base_stream_rev,
            },
        );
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

    /// Atomically records a `PoseRejectReason::NoArmedLayer` rejection together with its exact
    /// granular [`PoseNoArmedReason`] sub-reason so rejection totals and sub-reasons never diverge.
    #[inline]
    pub fn record_pose_no_armed_rejection(&mut self, subreason: PoseNoArmedReason) {
        self.pose_telemetry
            .record_rejected(PoseRejectReason::NoArmedLayer);
        self.pose_telemetry.record_no_armed_subreason(subreason);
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
        let (prior, exempt_used, large_step_exemptions) = match self.pose_arm_yield {
            PoseArmYield::Healthy => (0, false, 0),
            PoseArmYield::ArmedUnproven {
                prior_zero_yield_arms,
                transient_wake_exempt_used,
                large_step_exemptions,
            } => (prior_zero_yield_arms, transient_wake_exempt_used, large_step_exemptions),
            PoseArmYield::ZeroYieldStreak {
                consecutive_zero_pose_arms,
                transient_wake_exempt_used,
                large_step_exemptions,
            } => (consecutive_zero_pose_arms, transient_wake_exempt_used, large_step_exemptions),
        };
        let effect = step_pose_fast_path(
            &mut self.pose_state,
            PoseFastPathEvent::Arm(armed),
            &mut self.pose_telemetry,
        );
        if matches!(self.pose_state, PoseFastPathState::Armed(_)) {
            self.pose_telemetry.record_arm_committed();
            self.pose_arm_yield = PoseArmYield::ArmedUnproven {
                prior_zero_yield_arms: prior,
                transient_wake_exempt_used: exempt_used,
                large_step_exemptions,
            };
        } else {
            self.pose_arm_yield = PoseArmYield::ZeroYieldStreak {
                consecutive_zero_pose_arms: prior.saturating_add(1),
                transient_wake_exempt_used: exempt_used,
                large_step_exemptions,
            };
        }
        effect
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
            let sub = if !self.has_base_stream {
                PoseNoArmedReason::NoDirectSurface
            } else {
                PoseNoArmedReason::NotCaptured
            };
            self.invalidate_pose(reason, None, Vec2::ZERO);
            if reason == PoseRejectReason::NoArmedLayer {
                self.pose_telemetry.record_no_armed_subreason(sub);
            }
            return Err(reason);
        }
        let Some(frame) = self.sample_or_latest(now_s) else {
            self.invalidate_pose(PoseRejectReason::NoArmedLayer, None, Vec2::ZERO);
            self.pose_telemetry
                .record_no_armed_subreason(PoseNoArmedReason::NotYetCommitted);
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
        let was_armed_or_pending = self.pose_state.armed_or_pending().is_some();
        match step_pose_fast_path(
            &mut self.pose_state,
            PoseFastPathEvent::BeginPose(input),
            &mut self.pose_telemetry,
        ) {
            PoseFastPathEffect::DrawPose(plan) => {
                // GPU-only pose draws advance on-screen pixels without updating CPU `instances`.
                self.saved_composited_valid = false;
                self.saved_composited_lens = None;
                self.pose_burst_needs_hover_refresh = true;
                if self.contents[0].scroll_chrome.is_some() {
                    self.chrome_pose_dirty = true;
                }
                if !self.contents[0].overlay_local_rects.is_empty() {
                    crate::composite::splice_presented_overlay_hits_with_scratch(
                        &self.base_overlay_hits,
                        &frame,
                        &self.contents,
                        overlay_hits,
                        &mut self.capture_pool.scratch_composite_plan,
                        &mut self.capture_pool.scratch_content_index,
                    );
                }
                Ok(plan)
            }
            PoseFastPathEffect::RequestFullCommit { reason, .. } => {
                if reason == PoseRejectReason::NoArmedLayer {
                    let sub = match self.pose_state {
                        PoseFastPathState::Reconcile { .. } => PoseNoArmedReason::Reconciling,
                        _ => PoseNoArmedReason::NotYetCommitted,
                    };
                    self.pose_telemetry.record_no_armed_subreason(sub);
                }
                if was_armed_or_pending {
                    self.on_pose_disarmed(true, false);
                }
                if reason == PoseRejectReason::OutsidePaintedCoverage {
                    self.request_same_gesture_rearm();
                }
                Err(reason)
            }
            PoseFastPathEffect::RetireEncodedPose {
                encoded_frame_id, ..
            } => {
                if was_armed_or_pending {
                    self.on_pose_disarmed(true, false);
                }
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
        let was_armed_or_pending = self.pose_state.armed_or_pending().is_some();
        let effect = step_pose_fast_path(&mut self.pose_state, event, &mut self.pose_telemetry);
        match effect {
            PoseFastPathEffect::None => {
                self.pose_arm_yield = PoseArmYield::Healthy;
                self.saved_composited_valid = false;
                self.saved_composited_lens = None;
                self.last_composited_frame_id = Some(encoded_frame_id);
            }
            PoseFastPathEffect::RetireEncodedPose {
                encoded_frame_id: stale,
                ..
            } => {
                if was_armed_or_pending {
                    self.on_pose_disarmed(true, false);
                }
                let _ = self.mark_discarded(stale);
                self.retire_gpu_frame(stale);
            }
            _ => {}
        }
    }

    /// Retires `encoded_frame_id` when GPU encoding, acquire, or submission failed so the failed
    /// pose frame is never correlated or settled.
    pub fn note_pose_submit_failed(&mut self, encoded_frame_id: FrameId, reason: PoseRejectReason) {
        self.saved_composited_valid = false;
        self.saved_composited_lens = None;
        let was_armed_or_pending = self.pose_state.armed_or_pending().is_some();
        let effect = step_pose_fast_path(
            &mut self.pose_state,
            PoseFastPathEvent::SubmitFailed {
                encoded_frame_id,
                reason,
            },
            &mut self.pose_telemetry,
        );
        if was_armed_or_pending {
            self.on_pose_disarmed(true, false);
        }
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
        self.invalidate_pose_inner(reason, authoritative_offset, residual_delta, true)
    }

    /// Like [`Self::invalidate_pose`], without incrementing [`Self::consecutive_zero_pose_arms`]
    /// or clearing `lazy_pose_arm` when a transient paced wake (such as a non-mutating 30 Hz
    /// `loop_wake` tick) legitimately preempted an armed frame.
    pub fn invalidate_pose_transient_wake(
        &mut self,
        reason: PoseRejectReason,
        authoritative_offset: Option<Vec2>,
        residual_delta: Vec2,
    ) -> PoseFastPathEffect {
        self.invalidate_pose_inner(reason, authoritative_offset, residual_delta, false)
    }

    fn invalidate_pose_inner(
        &mut self,
        reason: PoseRejectReason,
        authoritative_offset: Option<Vec2>,
        residual_delta: Vec2,
        count_zero_yield: bool,
    ) -> PoseFastPathEffect {
        self.pending_pose_wheel = false;
        let large_coverage_step = reason == PoseRejectReason::OutsidePaintedCoverage
            && authoritative_offset.is_some_and(|next_off| {
                self.pose_state.armed().is_some_and(|armed| {
                    let painted_span = (armed.painted_coverage.painted_interval.max_y
                        - armed.painted_coverage.painted_interval.min_y)
                        .max(0.0);
                    let vp_h = armed.base_bounds.h.max(0.0);
                    let half_span = (painted_span - vp_h) * 0.5;
                    let dy = (next_off.y - armed.last_scroll_offset.y).abs();
                    painted_span > vp_h && half_span > 0.0 && dy >= half_span
                })
            });
        let was_armed_or_pending = self.pose_state.armed_or_pending().is_some();
        let effect = step_pose_fast_path(
            &mut self.pose_state,
            PoseFastPathEvent::Invalidate {
                reason,
                authoritative_offset,
                residual_delta,
            },
            &mut self.pose_telemetry,
        );
        if was_armed_or_pending {
            self.on_pose_disarmed(count_zero_yield, large_coverage_step);
        }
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
        let was_armed_or_pending = self.pose_state.armed_or_pending().is_some();
        let under_cap = self.consecutive_zero_pose_arms() < Self::MAX_ZERO_YIELD_REARMS;
        self.pending_pose_wheel = false;
        self.pose_burst_needs_hover_refresh = false;
        self.last_applied_chrome = None;
        if !self.wants_lazy_pose_arm() {
            self.pose_arm_yield = PoseArmYield::Healthy;
        }
        if was_armed_or_pending && under_cap {
            step_arm_attempt(&mut self.arm_attempt, ArmAttemptEvent::Reset);
        }
        if let Some(plan) = self.pose_state.pending_plan() {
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
