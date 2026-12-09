//! Shared [`PresenterEngine`] coupling [`step_present`], [`CommittedScene`],
//! [`PresentedFrameRing`], [`FenceTracker`], and bounded [`PresenterFeedback`].
//!
//! Both [`crate::present::InlinePresenter`] and native `ThreadedPresenter` execute every
//! transition through this engine so single-thread and dedicated-thread behavior stay identical.

use std::collections::VecDeque;

use crate::machine::{Attempt, Seq};

use super::frame::{PresentCadenceStats, PresentedFrame, PresenterConfig};
use super::hit::{HitOutcome, HitQuery, PresentedFrameRing};
use super::machine::{PresentEffect, PresentEvent, PresentState, step_present};
use super::patch::{
    FallbackRejection, PatchApplyError, ScenePatch, SceneSnapshot, ScrollReport, SnapshotReason,
};
use super::registry::FenceTracker;
#[cfg(not(target_arch = "wasm32"))]
use super::registry::TargetRegistry;
use super::scene::CommittedScene;
use super::geom::{PrefetchHint, PresentRect};
use super::types::{DeviceGeneration, FrameId, ResourceFence, SurfaceGeneration};

/// Upper bound on buffered non-fence feedback notifications so a stalled app cannot grow unbounded.
const MAX_FEEDBACK_QUEUE: usize = 1024;

/// Advisory and lifecycle feedback produced by a presenter for the app thread.
#[derive(Clone, Debug, PartialEq)]
pub enum PresenterFeedback {
    /// Incremental stream invalidated; app should submit a fresh authoritative [`SceneSnapshot`].
    SnapshotRequested { reason: SnapshotReason },
    /// GPU/atlas resource tokens no longer pinned by the committed scene or any retained frame.
    ResourcesReleased { fences: Vec<ResourceFence> },
    /// Cumulative presenter scroll state used by the app to build [`crate::present::ScrollCommitCorrection`].
    ScrollUpdated(ScrollReport),
    /// Velocity-projected advisory asking the app to expand a layer's [`crate::present::PopulatedRange`].
    PrefetchRequested(PrefetchHint),
    /// Opt-in layer carried an excluded Phase 1 trait and remained on the standard paint path.
    LayerFallback(FallbackRejection),
    /// Active spring and scroll momentum settled; presenter transitioned to [`PresentState::Idle`].
    Settled { frame_id: FrameId, at_s: f64 },
}

/// Pure single-owner presentation core driven by either executor.
#[derive(Debug)]
pub(crate) struct PresenterEngine {
    config: PresenterConfig,
    measure_cpu: bool,
    seq: Seq,
    state: PresentState,
    scene: CommittedScene,
    history: PresentedFrameRing,
    fences: FenceTracker,
    next_frame_id: u64,
    stats: PresentCadenceStats,
    feedback: VecDeque<PresenterFeedback>,
    released_fences: Vec<ResourceFence>,
}

impl PresenterEngine {
    pub(crate) fn new(
        config: PresenterConfig,
        viewport: PresentRect,
        dpi_scale: f32,
        measure_cpu: bool,
    ) -> Self {
        Self {
            history: PresentedFrameRing::new(
                config.safe_history_capacity(),
                config.safe_max_extrapolation_s(),
                true,
            ),
            scene: CommittedScene::new(
                viewport,
                dpi_scale,
                config.snap_policy,
                config.prefetch_refill_s,
            ),
            config,
            measure_cpu,
            seq: Seq::default(),
            state: PresentState::Uninitialized,
            fences: FenceTracker::default(),
            next_frame_id: 1,
            stats: PresentCadenceStats::default(),
            feedback: VecDeque::new(),
            released_fences: Vec::new(),
        }
    }

    #[inline]
    pub(crate) fn config(&self) -> PresenterConfig {
        self.config
    }

    #[inline]
    pub(crate) fn state(&self) -> &PresentState {
        &self.state
    }

    #[inline]
    pub(crate) fn next_wake(&self) -> Option<(Attempt, f64)> {
        self.state.next_wake()
    }

    #[inline]
    pub(crate) fn is_idle(&self) -> bool {
        self.state.is_idle()
    }

    #[inline]
    pub(crate) fn history(&self) -> &PresentedFrameRing {
        &self.history
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn targets(&self) -> &TargetRegistry {
        self.scene.targets()
    }

    #[inline]
    pub(crate) fn stats(&self) -> &PresentCadenceStats {
        &self.stats
    }

    #[inline]
    pub(crate) fn active_fence_count(&self) -> usize {
        self.fences.active_count()
    }

    pub(crate) fn snapshot_at(&self, next_seq: u64, now_s: f64) -> SceneSnapshot {
        self.scene.snapshot_at(next_seq, now_s)
    }

    pub(crate) fn hit_test(&self, query: &HitQuery) -> HitOutcome {
        self.history.hit_test(query, self.scene.targets())
    }

    /// Commits a full authoritative [`SceneSnapshot`], recovering from `Uninitialized` or
    /// `NeedsSnapshot` and emitting one immediate [`PresentedFrame`].
    pub(crate) fn apply_snapshot(
        &mut self,
        snapshot: SceneSnapshot,
        now_s: f64,
    ) -> Option<PresentedFrame> {
        let recovering = self.state.needs_snapshot();
        let interval_s = self.config.safe_interval_s();
        let event = PresentEvent::ApplySnapshot {
            snapshot_gen: snapshot.scene_gen,
            surface_gen: snapshot.surface_gen,
            device_gen: snapshot.device_gen,
            next_seq: snapshot.next_seq,
            has_motion: false,
            now_s,
            interval_s,
        };
        let effects = step_present(&mut self.seq, &mut self.state, event);
        let mut pending_snapshot = Some(snapshot);
        let mut emitted = None;

        for effect in effects {
            match effect {
                PresentEffect::CommitSnapshot => {
                    if let Some(snap) = pending_snapshot.take() {
                        let mut released = Vec::new();
                        let fallbacks =
                            self.scene.install_snapshot(snap, &mut self.fences, &mut released);
                        self.record_released_fences(released);
                        self.stats.snapshots_applied =
                            self.stats.snapshots_applied.saturating_add(1);
                        if recovering {
                            self.stats.snapshot_recoveries =
                                self.stats.snapshot_recoveries.saturating_add(1);
                        }
                        for fb in fallbacks {
                            self.stats.fallback_layers =
                                self.stats.fallback_layers.saturating_add(1);
                            self.push_feedback(PresenterFeedback::LayerFallback(fb));
                        }
                    }
                }
                PresentEffect::EmitFrame { now_s: t } => {
                    let frame = self.sample_and_record(t);
                    self.state.record_emitted_frame(frame.frame_id);
                    emitted = Some(frame);
                }
                other => self.run_common_effect(other),
            }
        }
        emitted
    }

    /// Validates and applies one incremental [`ScenePatch`].
    pub(crate) fn apply_patch(
        &mut self,
        patch: ScenePatch,
        now_s: f64,
    ) -> Result<Option<PresentedFrame>, PatchApplyError> {
        let interval_s = self.config.safe_interval_s();
        if let Err(err) =
            self.state.check_patch(patch.seq, patch.end_seq, patch.surface_gen, patch.device_gen)
        {
            let effects = step_present(
                &mut self.seq,
                &mut self.state,
                PresentEvent::ApplyPatch {
                    seq_start: patch.seq,
                    seq_end: patch.end_seq,
                    next_scene_gen: patch.scene_gen,
                    surface_gen: patch.surface_gen,
                    device_gen: patch.device_gen,
                    has_motion: false,
                    now_s,
                    interval_s,
                },
            );
            for effect in effects {
                self.run_common_effect(effect);
            }
            return Err(err);
        }

        let seq_start = patch.seq;
        let seq_end = patch.end_seq;
        let next_scene_gen = patch.scene_gen;
        let surface_gen = patch.surface_gen;
        let device_gen = patch.device_gen;

        let mut released = Vec::new();
        let res = self.scene.apply_patch(patch, now_s, &mut self.fences, &mut released);
        self.record_released_fences(released);
        self.stats.patches_applied = self.stats.patches_applied.saturating_add(1);
        self.stats.coalesced_property_updates =
            self.stats.coalesced_property_updates.saturating_add(res.coalesced_updates);
        self.stats.scroll_clamps = self.stats.scroll_clamps.saturating_add(res.scroll_clamps);
        for fb in res.fallbacks {
            self.stats.fallback_layers = self.stats.fallback_layers.saturating_add(1);
            self.push_feedback(PresenterFeedback::LayerFallback(fb));
        }
        for report in res.scroll_reports {
            self.push_feedback(PresenterFeedback::ScrollUpdated(report));
        }

        let has_motion = self.scene.has_active_motion(now_s);
        let effects = step_present(
            &mut self.seq,
            &mut self.state,
            PresentEvent::ApplyPatch {
                seq_start,
                seq_end,
                next_scene_gen,
                surface_gen,
                device_gen,
                has_motion,
                now_s,
                interval_s,
            },
        );

        let mut emitted: Option<PresentedFrame> = None;
        for effect in effects {
            match effect {
                PresentEffect::EmitFrame { now_s: t } => {
                    let frame = self.sample_and_record(t);
                    self.state.record_emitted_frame(frame.frame_id);
                    emitted = Some(frame);
                }
                other => self.run_common_effect(other),
            }
        }

        // Guard zero-idle-wakeup invariant if sampling at `now_s` immediately clamped motion to rest.
        if let Some(frame) = &emitted
            && !frame.has_active_motion
            && let Some((attempt, _)) = self.state.next_wake()
        {
            let settle_effects = step_present(
                &mut self.seq,
                &mut self.state,
                PresentEvent::Tick {
                    attempt,
                    now_s,
                    frame_id: frame.frame_id,
                    still_moving: false,
                    interval_s,
                },
            );
            for effect in settle_effects {
                self.run_common_effect(effect);
            }
        }

        Ok(emitted)
    }

    /// Executes one fenced animation/momentum tick. Stale attempts return `None`.
    pub(crate) fn tick(&mut self, attempt: Attempt, now_s: f64) -> Option<PresentedFrame> {
        let PresentState::Animating { wake_attempt, next_tick_s, .. } = self.state else {
            return None;
        };
        if attempt != wake_attempt || !now_s.is_finite() {
            return None;
        }
        let interval_s = self.config.safe_interval_s();
        self.stats.wakeups = self.stats.wakeups.saturating_add(1);
        if now_s > next_tick_s + interval_s * 0.5 {
            self.stats.missed_deadlines = self.stats.missed_deadlines.saturating_add(1);
        }

        let frame = self.sample_and_record(now_s);
        let effects = step_present(
            &mut self.seq,
            &mut self.state,
            PresentEvent::Tick {
                attempt,
                now_s,
                frame_id: frame.frame_id,
                still_moving: frame.has_active_motion,
                interval_s,
            },
        );
        for effect in effects {
            self.run_common_effect(effect);
        }
        Some(frame)
    }

    /// Steps every due tick up to `now_s` deterministically, stopping immediately once idle.
    pub(crate) fn advance_to(&mut self, now_s: f64) -> Vec<PresentedFrame> {
        if !now_s.is_finite() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let max_ticks = self.config.max_catchup_ticks.max(1);
        for _ in 0..max_ticks {
            let Some((attempt, due_s)) = self.state.next_wake() else {
                return out;
            };
            if due_s > now_s + 1e-9 {
                return out;
            }
            if let Some(frame) = self.tick(attempt, due_s) {
                out.push(frame);
            }
        }
        // Jump the final catch-up frame straight to `now_s` when the caller leaped far ahead.
        if let Some((attempt, due_s)) = self.state.next_wake()
            && due_s <= now_s + 1e-9
            && let Some(frame) = self.tick(attempt, now_s)
        {
            out.push(frame);
        }
        out
    }

    pub(crate) fn handle_channel_overflow(&mut self) {
        let effects = step_present(&mut self.seq, &mut self.state, PresentEvent::ChannelOverflow);
        for effect in effects {
            self.run_common_effect(effect);
        }
    }

    pub(crate) fn notify_surface_changed(&mut self, surface_gen: SurfaceGeneration) {
        let effects = step_present(
            &mut self.seq,
            &mut self.state,
            PresentEvent::SurfaceChanged { surface_gen },
        );
        for effect in effects {
            self.run_common_effect(effect);
        }
    }

    pub(crate) fn notify_device_lost(&mut self, device_gen: DeviceGeneration) {
        let effects = step_present(
            &mut self.seq,
            &mut self.state,
            PresentEvent::DeviceLost { device_gen },
        );
        for effect in effects {
            self.run_common_effect(effect);
        }
    }

    pub(crate) fn confirm_presented(&mut self, frame_id: FrameId, actual_present_s: f64) -> bool {
        let effects = step_present(
            &mut self.seq,
            &mut self.state,
            PresentEvent::PresentConfirmed { frame_id, actual_present_s },
        );
        let mut confirmed = false;
        for effect in effects {
            if let PresentEffect::RecordConfirmed { frame_id: id, actual_present_s: t } = effect {
                if self.history.confirm(id, t) {
                    self.stats.confirmed_frames = self.stats.confirmed_frames.saturating_add(1);
                    confirmed = true;
                }
            } else {
                self.run_common_effect(effect);
            }
        }
        confirmed
    }

    pub(crate) fn mark_discarded(&mut self, frame_id: FrameId) -> bool {
        let effects = step_present(
            &mut self.seq,
            &mut self.state,
            PresentEvent::PresentDiscarded { frame_id },
        );
        let mut discarded = false;
        for effect in effects {
            if let PresentEffect::RecordDiscarded { frame_id: id } = effect {
                if self.history.discard(id) {
                    self.stats.discarded_frames = self.stats.discarded_frames.saturating_add(1);
                    discarded = true;
                }
            } else {
                self.run_common_effect(effect);
            }
        }
        discarded
    }

    pub(crate) fn shutdown(&mut self) {
        let effects = step_present(&mut self.seq, &mut self.state, PresentEvent::Shutdown);
        for effect in effects {
            self.run_common_effect(effect);
        }
    }

    pub(crate) fn drain_feedback(&mut self) -> Vec<PresenterFeedback> {
        let mut out: Vec<PresenterFeedback> = self.feedback.drain(..).collect();
        if !self.released_fences.is_empty() {
            let fences = self.drain_released_fences();
            out.push(PresenterFeedback::ResourcesReleased { fences });
        }
        out
    }

    pub(crate) fn drain_released_fences(&mut self) -> Vec<ResourceFence> {
        let mut out = core::mem::take(&mut self.released_fences);
        out.sort_unstable();
        out.dedup();
        out
    }

    fn sample_and_record(&mut self, now_s: f64) -> PresentedFrame {
        let frame_id = FrameId(self.next_frame_id);
        self.next_frame_id = self.next_frame_id.wrapping_add(1);
        let t = if now_s.is_finite() { now_s } else { 0.0 };

        let start = self.measure_cpu.then(crate::time::now);
        let outcome = self.scene.sample_frame(frame_id, t, t, &mut self.fences);
        let cpu_ms = start.map(|s| crate::time::now().saturating_duration_since(s).as_secs_f64() * 1000.0);

        let dirty_area = outcome.frame.total_damage_area();
        self.stats.record_frame(t, dirty_area, cpu_ms);
        self.stats.scroll_clamps = self.stats.scroll_clamps.saturating_add(outcome.scroll_clamps);

        for report in outcome.scroll_reports {
            self.push_feedback(PresenterFeedback::ScrollUpdated(report));
        }
        for hint in &outcome.frame.prefetch_hints {
            self.push_feedback(PresenterFeedback::PrefetchRequested(*hint));
        }

        let returned = outcome.frame.clone();
        if let Some(evicted) = self.history.push(outcome.frame) {
            let mut released = Vec::new();
            self.fences.unpin_many(&evicted.resource_fences, &mut released);
            self.record_released_fences(released);
        }
        returned
    }

    fn run_common_effect(&mut self, effect: PresentEffect) {
        match effect {
            PresentEffect::RequestSnapshot { reason } => {
                self.push_feedback(PresenterFeedback::SnapshotRequested { reason });
            }
            PresentEffect::NotifySettled { frame_id, at_s } => {
                self.push_feedback(PresenterFeedback::Settled { frame_id, at_s });
            }
            PresentEffect::InvalidateSurface { surface_gen } => {
                self.scene.set_surface_gen(surface_gen);
                let mut evicted = Vec::new();
                self.history.invalidate_surface(surface_gen, &mut evicted);
                self.release_evicted_frames(evicted);
            }
            PresentEffect::InvalidateDevice { device_gen } => {
                self.scene.set_device_gen(device_gen);
                let mut evicted = Vec::new();
                self.history.invalidate_device(device_gen, &mut evicted);
                self.release_evicted_frames(evicted);
            }
            PresentEffect::ReleaseAllResources => {
                let mut evicted = Vec::new();
                self.history.drain_all(&mut evicted);
                let mut released = Vec::new();
                self.scene.clear(&mut self.fences, &mut released);
                for frame in evicted {
                    self.fences.unpin_many(&frame.resource_fences, &mut released);
                }
                self.fences.clear(&mut released);
                self.record_released_fences(released);
            }
            PresentEffect::CommitSnapshot
            | PresentEffect::EmitFrame { .. }
            | PresentEffect::ScheduleTick { .. }
            | PresentEffect::CancelTick
            | PresentEffect::RecordConfirmed { .. }
            | PresentEffect::RecordDiscarded { .. } => {}
        }
    }

    fn release_evicted_frames(&mut self, evicted: Vec<PresentedFrame>) {
        if evicted.is_empty() {
            return;
        }
        let mut released = Vec::new();
        for frame in evicted {
            self.fences.unpin_many(&frame.resource_fences, &mut released);
        }
        self.record_released_fences(released);
    }

    fn record_released_fences(&mut self, mut released: Vec<ResourceFence>) {
        if !released.is_empty() {
            self.released_fences.append(&mut released);
        }
    }

    fn push_feedback(&mut self, item: PresenterFeedback) {
        if self.feedback.len() >= MAX_FEEDBACK_QUEUE {
            // Evict the oldest coalesced advisory first; never drop snapshot requests.
            if let Some(pos) = self.feedback.iter().position(|f| {
                matches!(
                    f,
                    PresenterFeedback::ScrollUpdated(_) | PresenterFeedback::PrefetchRequested(_)
                )
            }) {
                self.feedback.remove(pos);
            } else {
                self.feedback.pop_front();
            }
        }
        self.feedback.push_back(item);
    }
}