//! Host-hit, feedback, teardown, and GPU pose-fast-path stubs for [`PresentBridge`] when
//! `retained-layers` is disabled outside `cfg(test)`.

use std::sync::Arc;

use rune_core::time::Instant;
use rune_motion::{NodeId, Vec2};
use rune_paint::Instance;

use super::super::latch::used;
use super::super::{FallbackPose, OpenRetainedCapture, SelectedTargets};
use super::PresentBridge;
use crate::content::{RetainedLayerContent, RetainedLayerSpec};
use crate::feedback::PresenterFeedback;
use crate::frame::{FrameStatus, FrameTiming, PresentCadenceStats, PresentedFrame};
use crate::pose::{
    ArmedPoseLayer, ArmedScrollChrome, EvaluatedScrollChrome, PoseDirtySubreason,
    PoseNoArmedReason, PosePlan, PoseRejectReason, PoseTelemetry,
};
use crate::query::{HitOutcome, HitQuery, HitRejectReason, HitTimestampTrust};
use crate::timing::encoded::FrameEncoded;
use crate::timing::presented::{FramePresented, PresentedOutcome};
use crate::types::{FrameId, ResourceFence, RetainedLayerId};

/// Explicit state machine tracking GPU pose-arming attempts against `base_stream_rev`.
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

impl OpenRetainedCapture {
    #[inline]
    pub fn note_unpainted_px(&mut self, _rect_px: [f32; 4]) {}

    #[inline]
    pub fn note_unpainted_local(&mut self, _local: [f32; 4]) {}
}

impl PresentBridge {
    /// Cap on consecutive arm-then-reject cycles with zero admitted `PoseOnly` frames.
    pub const MAX_ZERO_YIELD_REARMS: u8 = 2;
    /// Cap on consecutive large-step `OutsidePaintedCoverage` exemptions.
    pub const MAX_CONSECUTIVE_LARGE_STEP_EXEMPTIONS: u8 = 3;

    // --- host_hit.rs ---

    #[inline]
    pub fn fallback_pose_for(&self, _spec: &RetainedLayerSpec) -> FallbackPose {
        FallbackPose {
            translation: Vec2::ZERO,
            opacity: 1.0,
            scroll_delta: Vec2::ZERO,
            force_isolated: false,
            has_active_motion: false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub fn save_base_and_composite(
        &mut self,
        _frame: &PresentedFrame,
        _instances: &mut Vec<Instance>,
        _marks: &mut Vec<u32>,
        _overlay_hits: &mut Vec<[f32; 4]>,
        _track_marks: bool,
        _surface_offsets: impl Iterator<Item = u32>,
        _shader_offsets: impl Iterator<Item = u32>,
        _mask_offsets: impl Iterator<Item = u32>,
    ) {
    }

    #[inline]
    pub fn recomposite_from_base(
        &mut self,
        _frame: &PresentedFrame,
        _instances: &mut Vec<Instance>,
        _marks: &mut Vec<u32>,
        _overlay_hits: &mut Vec<[f32; 4]>,
        _track_marks: bool,
    ) -> bool {
        used()
    }

    #[inline]
    pub fn last_composited_frame_id(&self) -> Option<FrameId> {
        None
    }

    #[inline]
    pub fn effective_hit_query(&self, query: &HitQuery) -> HitQuery {
        *query
    }

    #[inline]
    pub fn select_frame_for_query(
        &self,
        _query: &HitQuery,
    ) -> Result<(Arc<PresentedFrame>, HitTimestampTrust, SelectedTargets<'_>), HitRejectReason>
    {
        Err(HitRejectReason::NoPresentedFrame)
    }

    #[inline]
    pub fn is_occluded_by_overlay(&self, _id: RetainedLayerId, _point: Vec2) -> bool {
        used()
    }

    #[inline]
    pub fn hit_test_presented(&self, _query: &HitQuery) -> HitOutcome {
        HitOutcome::Rejected(HitRejectReason::NoPresentedFrame)
    }

    #[inline]
    pub fn content_for(&self, _id: RetainedLayerId) -> Option<&RetainedLayerContent> {
        None
    }

    #[inline]
    pub fn content_for_node(&self, _node_id: NodeId) -> Option<&RetainedLayerContent> {
        None
    }

    #[inline]
    pub fn presented_content_pose(
        &self,
        _content: &RetainedLayerContent,
        _event_time_s: f64,
    ) -> Option<(Vec2, Vec2, [f32; 4])> {
        None
    }

    #[inline]
    pub fn presented_node_offset(&self, _node_id: NodeId, _event_time_s: f64) -> Option<Vec2> {
        None
    }

    #[inline]
    pub fn latest_frame(&self) -> Option<Arc<PresentedFrame>> {
        None
    }

    #[inline]
    pub fn frame(&self, _frame_id: FrameId) -> Option<Arc<PresentedFrame>> {
        None
    }

    #[inline]
    pub fn frame_status(&self, _frame_id: FrameId) -> Option<FrameStatus> {
        None
    }

    #[inline]
    pub fn frame_timing(&self, _frame_id: FrameId) -> Option<FrameTiming> {
        None
    }

    #[inline]
    pub fn history_evictions(&self) -> u64 {
        0
    }

    #[inline]
    pub fn stats(&self) -> PresentCadenceStats {
        PresentCadenceStats::default()
    }

    #[inline]
    pub fn has_fence_backpressure(&self) -> bool {
        used()
    }

    #[inline]
    pub fn drain_feedback(&mut self) -> Vec<PresenterFeedback> {
        Vec::new()
    }

    #[inline]
    pub fn drain_released_fences(&mut self) -> Vec<ResourceFence> {
        Vec::new()
    }

    #[inline]
    pub fn drain_released_fences_batch(&mut self, _max_count: usize) -> Vec<ResourceFence> {
        Vec::new()
    }

    // --- host_hit/feedback.rs ---

    #[inline]
    pub fn note_host_frame_encoded(
        &mut self,
        _frame_seq: Option<u64>,
        _drawable_seq: Option<u64>,
        _presents_at: Option<Instant>,
    ) {
    }

    #[inline]
    pub fn note_host_frame_encoded_for_id(
        &mut self,
        _present_frame_id: FrameId,
        _frame_seq: Option<u64>,
        _drawable_seq: Option<u64>,
        _presents_at: Option<Instant>,
    ) {
    }

    #[inline]
    pub fn record_frame_encoded(&mut self, _frame_id: FrameId, _encoded: &FrameEncoded) -> bool {
        used()
    }

    #[inline]
    pub fn record_frame_presented(
        &mut self,
        _frame_id: FrameId,
        _presented: &FramePresented,
    ) -> bool {
        used()
    }

    #[inline]
    pub fn record_frame_presented_by_seq(&mut self, _presented: &FramePresented) -> bool {
        used()
    }

    #[inline]
    pub fn apply_drawable_outcome(
        &mut self,
        _drawable_seq: u64,
        _outcome: PresentedOutcome,
    ) -> bool {
        used()
    }

    #[inline]
    pub fn set_frame_target_present(&mut self, _frame_id: FrameId, _target_present_s: f64) -> bool {
        used()
    }

    #[inline]
    pub fn confirm_presented(&mut self, _frame_id: FrameId, _actual_present_s: f64) -> bool {
        used()
    }

    #[inline]
    pub fn mark_discarded(&mut self, _frame_id: FrameId) -> bool {
        used()
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn mark_discarded_range(&mut self, _lo: FrameId, _hi: FrameId, _keep: &[FrameId]) {}

    #[inline]
    pub fn retire_gpu_frame(&mut self, _frame_id: FrameId) {}

    // --- host_hit/teardown.rs ---

    #[inline]
    pub fn trim_unused(&mut self) {}

    #[inline]
    pub fn rest(&mut self, _idle_rest: bool) -> bool {
        used()
    }

    #[inline]
    pub fn shutdown(&mut self) {}

    #[doc(hidden)]
    #[inline]
    pub fn gen_table_lens(&self) -> (usize, usize) {
        (0, 0)
    }

    #[inline]
    pub fn approx_heap_bytes(&self) -> usize {
        0
    }

    #[inline]
    pub fn wall_now_s(&self) -> f64 {
        0.0
    }

    // --- pose.rs ---

    #[inline]
    pub fn pose_telemetry(&self) -> PoseTelemetry {
        PoseTelemetry::default()
    }

    #[inline]
    pub fn armed_pose_layer(&self) -> Option<&ArmedPoseLayer> {
        None
    }

    #[inline]
    pub fn pending_pose_plan(&self) -> Option<PosePlan> {
        None
    }

    #[inline]
    pub fn base_stream_rev(&self) -> u64 {
        0
    }

    #[inline]
    pub fn arm_attempt_state(&self) -> ArmAttemptState {
        ArmAttemptState::Untried
    }

    #[inline]
    pub fn already_attempted_arm_for_current_rev(&self) -> bool {
        true
    }

    #[inline]
    pub fn consecutive_zero_pose_arms(&self) -> u8 {
        0
    }

    #[inline]
    pub fn request_lazy_pose_arm(&mut self) {}

    #[inline]
    pub fn request_same_gesture_rearm(&mut self) {}

    #[inline]
    pub fn clear_lazy_pose_arm(&mut self) {}

    #[inline]
    pub fn wants_lazy_pose_arm(&self) -> bool {
        used()
    }

    #[inline]
    pub fn mark_arm_attempted_for_current_rev(&mut self) {}

    #[inline]
    pub fn note_arm_deferred_for_current_rev(&mut self) {}

    #[inline]
    pub fn note_arm_failed_for_current_rev(&mut self) {}

    #[inline]
    pub fn take_pose_burst_hover_refresh(&mut self) -> bool {
        used()
    }

    #[inline]
    pub fn record_pose_wheel_frame(&mut self) {}

    #[inline]
    pub fn record_pose_rejection(&mut self, _reason: PoseRejectReason) {}

    #[inline]
    pub fn record_pose_no_armed_rejection(&mut self, _subreason: PoseNoArmedReason) {}

    #[inline]
    pub fn record_pose_dirty_subreason(
        &mut self,
        _subreason: PoseDirtySubreason,
        _blocking_anim_sources: u16,
    ) {
    }

    #[inline]
    pub fn set_pending_pose_wheel(&mut self, _pending: bool) {}

    #[inline]
    pub fn has_pending_pose_wheel(&self) -> bool {
        used()
    }

    // --- pose/chrome.rs ---

    #[inline]
    pub fn needs_input_chrome_sync(&self) -> bool {
        used()
    }

    #[inline]
    pub fn evaluate_presented_chrome_at(
        &self,
        _event_time_s: f64,
    ) -> Option<(NodeId, ArmedScrollChrome, EvaluatedScrollChrome)> {
        None
    }

    #[inline]
    pub fn sync_input_chrome_at(
        &mut self,
        _event_time_s: f64,
        _allow_occluder: bool,
    ) -> Option<(NodeId, ArmedScrollChrome, EvaluatedScrollChrome)> {
        None
    }

    #[inline]
    pub fn apply_pose_chrome_for_frame(
        &mut self,
        _frame_id: FrameId,
    ) -> Option<(NodeId, ArmedScrollChrome, EvaluatedScrollChrome, bool)> {
        None
    }

    // --- pose/plan.rs ---

    #[inline]
    pub fn plan_arm_single_layer(
        &self,
        _frame: &PresentedFrame,
        _target_size_px: [u32; 2],
        _atlas_epoch: u64,
        _binding_epoch: u64,
    ) -> Result<(ArmedPoseLayer, PosePlan), PoseRejectReason> {
        Err(PoseRejectReason::NoArmedLayer)
    }
}
