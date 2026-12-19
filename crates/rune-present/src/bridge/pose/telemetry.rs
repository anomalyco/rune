//! Pose-only fast-path rejection and granular sub-reason telemetry helpers on [`PresentBridge`].

use super::super::PresentBridge;
use super::super::latch::used;
use crate::pose::{PoseDirtySubreason, PoseNoArmedReason, PoseRejectReason};

impl PresentBridge {
    /// Records one wheel frame evaluated against the pose-only fast path.
    #[inline]
    pub fn record_pose_wheel_frame(&mut self) {
        if !used() {
            return;
        }
        self.pose_telemetry.record_wheel_frame();
    }

    /// Records a pose-only rejection reason in telemetry.
    #[inline]
    pub fn record_pose_rejection(&mut self, reason: PoseRejectReason) {
        if !used() {
            return;
        }
        self.pose_telemetry.record_rejected(reason);
    }

    /// Atomically records a `PoseRejectReason::NoArmedLayer` rejection together with its exact
    /// granular [`PoseNoArmedReason`] sub-reason so rejection totals and sub-reasons never diverge.
    #[inline]
    pub fn record_pose_no_armed_rejection(&mut self, subreason: PoseNoArmedReason) {
        if !used() {
            return;
        }
        self.pose_telemetry
            .record_rejected(PoseRejectReason::NoArmedLayer);
        self.pose_telemetry.record_no_armed_subreason(subreason);
    }

    /// Records a granular [`PoseDirtySubreason`] (and optional blocking `AnimSource` bitmask)
    /// alongside a `PoseRejectReason::UnrelatedDirtyOrCommit` rejection.
    #[inline]
    pub fn record_pose_dirty_subreason(
        &mut self,
        subreason: PoseDirtySubreason,
        blocking_anim_sources: u16,
    ) {
        if !used() {
            return;
        }
        self.pose_telemetry.record_dirty_subreason(subreason);
        if blocking_anim_sources != 0 {
            self.pose_telemetry
                .record_blocking_anim_sources(blocking_anim_sources);
        }
    }
}
