//! Snapshot and patch application, animation ticks, and catch-up stepping for [`PresenterEngine`].

use std::sync::Arc;

use rune_core::machine::Attempt;

use super::PresenterEngine;
use crate::frame::PresentedFrame;
use crate::machine::{PresentEvent, PresentState};
use crate::patch::{PatchApplyError, ScenePatch, SceneSnapshot};

impl PresenterEngine {
    /// Commits a full authoritative [`SceneSnapshot`], preserving live fences and carrying over
    /// active spring/scroll tracks on matching `(id, generation)` layers.
    pub(crate) fn apply_snapshot(
        &mut self,
        snapshot: SceneSnapshot,
        now_s: f64,
    ) -> Option<Arc<PresentedFrame>> {
        if !self
            .state
            .accepts_snapshot(snapshot.surface_gen, snapshot.device_gen)
        {
            return None;
        }
        let t = self.monotonic_time(now_s);
        let recovering = self.state.needs_snapshot();
        let interval_s = self.config.safe_interval_s();
        let snapshot_gen = snapshot.scene_gen;
        let surface_gen = snapshot.surface_gen;
        let device_gen = snapshot.device_gen;
        let next_seq = snapshot.next_seq;

        let mut released = Vec::new();
        let res =
            self.scene
                .install_snapshot_with_reports(snapshot, t, &mut self.fences, &mut released);
        self.stats.snapshots_applied = self.stats.snapshots_applied.saturating_add(1);
        if recovering {
            self.stats.snapshot_recoveries = self.stats.snapshot_recoveries.saturating_add(1);
        }
        self.record_scene_result(res, released);

        let has_motion = self.scene.has_active_motion(t);
        self.step_and_emit(
            PresentEvent::ApplySnapshot {
                snapshot_gen,
                surface_gen,
                device_gen,
                next_seq,
                has_motion,
                now_s: t,
                interval_s,
            },
            true,
            t,
            interval_s,
        )
    }

    /// Validates and applies one incremental [`ScenePatch`], emitting a frame immediately when
    /// `emit_now` is `true` (or deferring to [`Self::flush_deferred_frame`] for batch coalescing).
    pub(crate) fn apply_patch(
        &mut self,
        patch: ScenePatch,
        now_s: f64,
        emit_now: bool,
    ) -> Result<Option<Arc<PresentedFrame>>, PatchApplyError> {
        let t = self.monotonic_time(now_s);
        let interval_s = self.config.safe_interval_s();
        let (seq_start, seq_end, next_scene_gen, surface_gen, device_gen) = (
            patch.seq,
            patch.end_seq,
            patch.scene_gen,
            patch.surface_gen,
            patch.device_gen,
        );
        if let Err(err) = self
            .state
            .check_patch(seq_start, seq_end, surface_gen, device_gen)
        {
            self.step_and_run(PresentEvent::ApplyPatch {
                seq_start,
                seq_end,
                next_scene_gen,
                surface_gen,
                device_gen,
                has_motion: false,
                now_s: t,
                interval_s,
            });
            return Err(err);
        }

        let mut released = Vec::new();
        let res = self
            .scene
            .apply_patch(patch, t, &mut self.fences, &mut released);
        self.stats.patches_applied = self.stats.patches_applied.saturating_add(1);
        self.stats.coalesced_property_updates = self
            .stats
            .coalesced_property_updates
            .saturating_add(res.coalesced_updates);
        self.record_scene_result(res, released);

        let has_motion = self.scene.has_active_motion(t);
        Ok(self.step_and_emit(
            PresentEvent::ApplyPatch {
                seq_start,
                seq_end,
                next_scene_gen,
                surface_gen,
                device_gen,
                has_motion,
                now_s: t,
                interval_s,
            },
            emit_now,
            t,
            interval_s,
        ))
    }

    /// Emits a single coalesced [`PresentedFrame`] after applying a burst of deferred patches.
    pub(crate) fn flush_deferred_frame(&mut self, now_s: f64) -> Option<Arc<PresentedFrame>> {
        if !matches!(
            self.state,
            PresentState::Idle { .. } | PresentState::Animating { .. }
        ) {
            return None;
        }
        let t = self.monotonic_time(now_s);
        let interval_s = self.config.safe_interval_s();
        let frame = self.sample_and_record(t);
        self.state.record_emitted_frame(frame.frame_id);
        self.settle_if_frame_stationary(&frame, t, interval_s);
        Some(frame)
    }

    /// Executes one fenced animation/momentum tick. Stale attempts return `None`.
    pub(crate) fn tick(&mut self, attempt: Attempt, now_s: f64) -> Option<Arc<PresentedFrame>> {
        let PresentState::Animating {
            wake_attempt,
            next_tick_s,
            ..
        } = self.state
        else {
            return None;
        };
        if attempt != wake_attempt || !now_s.is_finite() {
            return None;
        }
        let t = self.monotonic_time(now_s);
        let interval_s = self.config.safe_interval_s();
        self.stats.wakeups = self.stats.wakeups.saturating_add(1);
        if t > next_tick_s + interval_s * 0.5 {
            self.stats.missed_deadlines = self.stats.missed_deadlines.saturating_add(1);
        }

        let frame = self.sample_and_record(t);
        self.step_and_run(PresentEvent::Tick {
            attempt,
            now_s: t,
            frame_id: frame.frame_id,
            still_moving: frame.has_active_motion,
            interval_s,
        });
        Some(frame)
    }

    /// Emits a single coalesced catch-up frame at `now_s` when an animation tick is due.
    pub(crate) fn sample_at(&mut self, now_s: f64) -> Option<Arc<PresentedFrame>> {
        let (attempt, due_s) = self.state.next_wake()?;
        if !now_s.is_finite() || now_s + 1e-9 < due_s {
            return None;
        }
        self.tick(attempt, now_s)
    }

    /// Steps scheduled ticks up to `now_s` deterministically, stopping immediately once idle.
    pub(crate) fn advance_to(&mut self, now_s: f64) -> Vec<Arc<PresentedFrame>> {
        if !now_s.is_finite() {
            return Vec::new();
        }
        let target_s = self.monotonic_time(now_s);
        let mut out = Vec::new();
        let mut prev_due_s: Option<f64> = None;
        let max_ticks = self.config.max_catchup_ticks.max(1);
        for _ in 0..max_ticks {
            let Some((attempt, due_s)) = self.state.next_wake() else {
                return out;
            };
            if due_s > target_s + 1e-9 {
                return out;
            }
            if prev_due_s.is_some_and(|prev| due_s <= prev) {
                break;
            }
            prev_due_s = Some(due_s);
            if let Some(frame) = self.tick(attempt, due_s) {
                out.push(frame);
            }
        }
        if let Some((attempt, due_s)) = self.state.next_wake() {
            let final_due = if prev_due_s.is_some_and(|prev| due_s <= prev) {
                target_s > due_s
            } else {
                due_s <= target_s + 1e-9
            };
            if final_due && let Some(frame) = self.tick(attempt, target_s) {
                out.push(frame);
            }
        }
        out
    }
}
