//! Bounded history of off-thread stall frames presented for the last committed main-thread frame,
//! used to hit-test queued pointer events against the spatial pose that was actually on screen.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(any(
        test,
        all(target_os = "macos", feature = "metal-backend", not(feature = "test-gpu-noop"))
    )),
    allow(dead_code)
)]

use std::sync::Arc;

use rune_paint::{Instance, SpatialNode};

use super::MAX_STALL_RECORDS;
use super::snapshot::CommittedSpatialSnapshot;
use crate::frame::present_time::slot::{PresentedTimeSlot, SlotState};
use crate::runtime::RuntimeCore;
use crate::runtime::paint::spatial::pose::{SavedSpatialPose, SpatialPoseStamp};
use crate::time::Instant;

/// One stall frame submitted and scheduled by the off-thread worker.
#[derive(Clone, Debug)]
pub(crate) struct StallPresentedPose {
    /// Analytic sample instant passed to [`CommittedSpatialSnapshot::flatten_with_quads_at`].
    pub sample_at: Instant,
    /// Estimated display instant used only while `presented_slot` is absent or still pending.
    pub fallback_visible_at: Instant,
    /// Optional lock-free `MTLDrawable.presentedTime` slot filled when Metal presents or skips it.
    pub presented_slot: Option<Arc<PresentedTimeSlot>>,
}

/// Presented stall-frame poses anchored to one committed main-thread [`SpatialPoseStamp`].
///
/// Retained across `revoke_stall_present` when the worker actually drew so pointer events queued
/// during the stall still hit-test against the shown pose before the next main-thread frame lands.
pub(crate) struct StallHitHistory {
    pub stamp: SpatialPoseStamp,
    snapshot: Arc<CommittedSpatialSnapshot>,
    frames: Vec<StallPresentedPose>,
    nodes_scratch: Vec<SpatialNode>,
    quads_scratch: Vec<Instance>,
    cached_sample_at: Option<Instant>,
}

impl StallHitHistory {
    pub(crate) fn new(stamp: SpatialPoseStamp, snapshot: Arc<CommittedSpatialSnapshot>) -> Self {
        Self {
            stamp,
            snapshot,
            frames: Vec::new(),
            nodes_scratch: Vec::new(),
            quads_scratch: Vec::new(),
            cached_sample_at: None,
        }
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.frames.len()
    }

    /// Appends one presented stall frame, capped at [`MAX_STALL_RECORDS`].
    pub(crate) fn push(&mut self, pose: StallPresentedPose) {
        if self.frames.len() < MAX_STALL_RECORDS {
            self.frames.push(pose);
        }
    }

    /// Picks the `sample_at` of the stall frame visible on screen at `event_time`.
    ///
    /// Returns `None` when no stall frame had been shown yet (so callers keep the main thread's
    /// committed pose) or when every recorded frame was discarded by Metal. When `event_time` is
    /// `None`, selects the latest non-discarded stall frame.
    pub(crate) fn sample_at_for(
        &self,
        event_time: Option<Instant>,
        mut clock: impl FnMut() -> (Instant, f64),
    ) -> Option<Instant> {
        if self.frames.is_empty() {
            return None;
        }
        let mut cached_clock: Option<(Instant, f64)> = None;
        let mut read_clock = || *cached_clock.get_or_insert_with(&mut clock);

        let Some(at) = event_time else {
            return self.frames.iter().rev().find_map(|frame| {
                let discarded = frame
                    .presented_slot
                    .as_ref()
                    .is_some_and(|slot| slot.read_with(&mut read_clock) == SlotState::Discarded);
                (!discarded).then_some(frame.sample_at)
            });
        };

        let mut best: Option<(Instant, Instant)> = None;
        for frame in &self.frames {
            let visible_at = match &frame.presented_slot {
                Some(slot) => match slot.read_with(&mut read_clock) {
                    SlotState::Presented(t) => t,
                    SlotState::Discarded => continue,
                    SlotState::Pending => frame.fallback_visible_at,
                },
                None => frame.fallback_visible_at,
            };
            if visible_at <= at && best.is_none_or(|(best_vis, _)| visible_at >= best_vis) {
                best = Some((visible_at, frame.sample_at));
            }
        }
        best.map(|(_, sample_at)| sample_at)
    }

    /// Flattens (with a 1-entry cache) the stall pose shown at `event_time` and temporarily applies
    /// it to `rt` when `rt` still matches [`Self::stamp`].
    pub(crate) fn apply_to(
        &mut self,
        rt: &mut RuntimeCore,
        event_time: Option<Instant>,
        clock: impl FnMut() -> (Instant, f64),
    ) -> Option<SavedSpatialPose> {
        if rt.spatial_pose_stamp() != Some(self.stamp) {
            return None;
        }
        let sample_at = self.sample_at_for(event_time, clock)?;
        if self.cached_sample_at != Some(sample_at) {
            self.snapshot.flatten_with_quads_at(
                sample_at,
                &mut self.nodes_scratch,
                &mut self.quads_scratch,
            )?;
            self.cached_sample_at = Some(sample_at);
        }
        rt.apply_temp_spatial_pose(self.stamp, &self.nodes_scratch)
    }
}
