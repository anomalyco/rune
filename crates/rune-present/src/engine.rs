//! Shared [`PresenterEngine`] coupling [`step_present`], [`CommittedScene`],
//! [`PresentedFrameRing`], decoupled GPU in-flight [`FenceTracker`], and priority-bounded
//! [`PresenterFeedback`].
//!
//! Both [`crate::InlinePresenter`] and native `ThreadedPresenter` execute every
//! transition through this engine so single-thread and dedicated-thread behavior stay identical.

use std::collections::VecDeque;
use std::sync::Arc;

use rune_core::machine::{Attempt, Seq};

use super::feedback::{
    MAX_FEEDBACK_QUEUE, MAX_RELEASED_FENCES, PresenterFeedback, ReleasedFenceQueue,
    push_feedback_bounded,
};
use super::frame::{PresentCadenceStats, PresentedFrame, PresenterConfig};
use super::geom::PresentRect;
use super::hit::PresentedFrameRing;
#[cfg(not(target_arch = "wasm32"))]
use super::hit::RingDelta;
use super::machine::{PresentEffect, PresentEvent, PresentState, step_present};
use super::patch::{PatchApplyError, ScenePatch, SceneSnapshot};
use super::query::{HitOutcome, HitQuery};
use super::registry::FenceTracker;
use super::registry::TargetRegistry;
use super::scene::CommittedScene;
use super::types::{DeviceGeneration, FrameId, ResourceFence, SurfaceGeneration};

/// Pure single-owner presentation core driven by either executor.
#[derive(Debug)]
pub(crate) struct PresenterEngine {
    config: PresenterConfig,
    measure_cpu: bool,
    seq: Seq,
    state: PresentState,
    scene: CommittedScene,
    history: PresentedFrameRing,
    #[cfg(not(target_arch = "wasm32"))]
    ring_deltas: Option<Vec<RingDelta>>,
    /// Separate GPU in-flight fence tracker decoupled from `history` so idle hit-test frames
    /// never pin removed textures indefinitely.
    in_flight_gpu_fences: VecDeque<(FrameId, Box<[ResourceFence]>)>,
    fences: FenceTracker,
    next_frame_id: u64,
    next_target_present_s: Option<f64>,
    stats: PresentCadenceStats,
    feedback: VecDeque<PresenterFeedback>,
    released_fences: ReleasedFenceQueue,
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
                config.safe_max_confirm_lag_s(),
                true,
            ),
            #[cfg(not(target_arch = "wasm32"))]
            ring_deltas: None,
            in_flight_gpu_fences: VecDeque::with_capacity(config.safe_max_in_flight_gpu_frames()),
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
            next_target_present_s: None,
            stats: PresentCadenceStats::default(),
            feedback: VecDeque::new(),
            released_fences: ReleasedFenceQueue::default(),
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
    pub(crate) fn enable_ring_deltas(&mut self) {
        if self.ring_deltas.is_none() {
            self.ring_deltas = Some(Vec::new());
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    fn push_ring_delta(&mut self, delta: RingDelta) {
        if let Some(deltas) = &mut self.ring_deltas {
            deltas.push(delta);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn drain_ring_deltas(&mut self) -> impl Iterator<Item = RingDelta> + '_ {
        self.ring_deltas.iter_mut().flat_map(|v| v.drain(..))
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn targets_arc(&self) -> &Arc<TargetRegistry> {
        self.scene.targets_arc()
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn targets_gen(&self) -> u64 {
        self.scene.targets_gen()
    }

    #[inline]
    pub(crate) fn stats(&self) -> &PresentCadenceStats {
        &self.stats
    }

    #[inline]
    pub(crate) fn active_fence_count(&self) -> usize {
        self.fences.active_count()
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn fence_ref_count(&self, fence: ResourceFence) -> u32 {
        self.fences.ref_count(fence)
    }

    pub(crate) fn record_gpu_ms(&mut self, gpu_ms: f64) {
        self.stats.record_gpu_ms(gpu_ms);
    }

    pub(crate) fn set_next_target_present_s(&mut self, target_present_s: f64) {
        if target_present_s.is_finite() {
            self.next_target_present_s = Some(target_present_s);
        }
    }

    pub(crate) fn set_frame_target_present(
        &mut self,
        frame_id: FrameId,
        target_present_s: f64,
    ) -> bool {
        let updated = self.history.set_target_present(frame_id, target_present_s);
        #[cfg(not(target_arch = "wasm32"))]
        if updated {
            self.push_ring_delta(RingDelta::SetTargetPresent {
                frame_id,
                target_present_s,
            });
        }
        updated
    }

    /// Explicitly retires GPU in-flight resource fences for all frames `<= frame_id` without
    /// evicting those frames from the hit-test history ring.
    pub(crate) fn retire_gpu_frame(&mut self, frame_id: FrameId) {
        let mut released = Vec::new();
        while let Some((id, _)) = self.in_flight_gpu_fences.front() {
            if *id <= frame_id {
                if let Some((_, fences)) = self.in_flight_gpu_fences.pop_front() {
                    self.fences.unpin_many(&fences, &mut released);
                }
            } else {
                break;
            }
        }
        self.record_released_fences(released);
    }

    pub(crate) fn snapshot_at(&self, next_seq: u64, now_s: f64) -> SceneSnapshot {
        self.scene.snapshot_at(next_seq, now_s)
    }

    pub(crate) fn hit_test(&self, query: &HitQuery) -> HitOutcome {
        self.history.hit_test(query, self.scene.targets())
    }

    pub(crate) fn targets(&self) -> &TargetRegistry {
        self.scene.targets()
    }

    /// Clamps incoming timestamps monotonically to `>= last_sample_time_s`.
    #[inline]
    fn monotonic_time(&self, now_s: f64) -> f64 {
        let fallback = self.stats.last_sample_time_s.unwrap_or(0.0);
        let t = if now_s.is_finite() { now_s } else { fallback };
        match self.stats.last_sample_time_s {
            Some(prev) => t.max(prev),
            None => t,
        }
    }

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
        self.record_released_fences(released);
        self.stats.snapshots_applied = self.stats.snapshots_applied.saturating_add(1);
        if recovering {
            self.stats.snapshot_recoveries = self.stats.snapshot_recoveries.saturating_add(1);
        }
        self.stats.scroll_clamps = self.stats.scroll_clamps.saturating_add(res.scroll_clamps);
        for fb in res.fallbacks {
            self.stats.fallback_layers = self.stats.fallback_layers.saturating_add(1);
            push_feedback_bounded(
                &mut self.feedback,
                PresenterFeedback::LayerFallback(fb),
                MAX_FEEDBACK_QUEUE,
            );
        }
        for report in res.scroll_reports {
            push_feedback_bounded(
                &mut self.feedback,
                PresenterFeedback::ScrollUpdated(report),
                MAX_FEEDBACK_QUEUE,
            );
        }

        let has_motion = self.scene.has_active_motion(t);
        let effects = step_present(
            &mut self.seq,
            &mut self.state,
            PresentEvent::ApplySnapshot {
                snapshot_gen,
                surface_gen,
                device_gen,
                next_seq,
                has_motion,
                now_s: t,
                interval_s,
            },
        );
        let mut emitted: Option<Arc<PresentedFrame>> = None;
        for effect in effects {
            match effect {
                PresentEffect::CommitSnapshot => {}
                PresentEffect::EmitFrame { now_s: ft } => {
                    let frame = self.sample_and_record(ft);
                    self.state.record_emitted_frame(frame.frame_id);
                    emitted = Some(frame);
                }
                other => self.run_common_effect(other),
            }
        }
        if let Some(frame) = &emitted {
            self.settle_if_frame_stationary(frame, t, interval_s);
        }
        emitted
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
        if let Err(err) = self.state.check_patch(
            patch.seq,
            patch.end_seq,
            patch.surface_gen,
            patch.device_gen,
        ) {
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
                    now_s: t,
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
        let res = self
            .scene
            .apply_patch(patch, t, &mut self.fences, &mut released);
        self.record_released_fences(released);
        self.stats.patches_applied = self.stats.patches_applied.saturating_add(1);
        self.stats.coalesced_property_updates = self
            .stats
            .coalesced_property_updates
            .saturating_add(res.coalesced_updates);
        self.stats.scroll_clamps = self.stats.scroll_clamps.saturating_add(res.scroll_clamps);
        for fb in res.fallbacks {
            self.stats.fallback_layers = self.stats.fallback_layers.saturating_add(1);
            push_feedback_bounded(
                &mut self.feedback,
                PresenterFeedback::LayerFallback(fb),
                MAX_FEEDBACK_QUEUE,
            );
        }
        for report in res.scroll_reports {
            push_feedback_bounded(
                &mut self.feedback,
                PresenterFeedback::ScrollUpdated(report),
                MAX_FEEDBACK_QUEUE,
            );
        }

        let has_motion = self.scene.has_active_motion(t);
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
                now_s: t,
                interval_s,
            },
        );

        let mut emitted: Option<Arc<PresentedFrame>> = None;
        for effect in effects {
            match effect {
                PresentEffect::EmitFrame { now_s: ft } if emit_now => {
                    let frame = self.sample_and_record(ft);
                    self.state.record_emitted_frame(frame.frame_id);
                    emitted = Some(frame);
                }
                PresentEffect::EmitFrame { .. } => {}
                other => self.run_common_effect(other),
            }
        }
        if let Some(frame) = &emitted {
            self.settle_if_frame_stationary(frame, t, interval_s);
        }
        Ok(emitted)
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
        let effects = step_present(
            &mut self.seq,
            &mut self.state,
            PresentEvent::Tick {
                attempt,
                now_s: t,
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
        let max_ticks = self.config.max_catchup_ticks.max(1);
        for _ in 0..max_ticks {
            let Some((attempt, due_s)) = self.state.next_wake() else {
                return out;
            };
            if due_s > target_s + 1e-9 {
                return out;
            }
            if let Some(frame) = self.tick(attempt, due_s) {
                out.push(frame);
            }
        }
        if let Some((attempt, due_s)) = self.state.next_wake()
            && due_s <= target_s + 1e-9
            && let Some(frame) = self.tick(attempt, target_s)
        {
            out.push(frame);
        }
        out
    }

    pub(crate) fn handle_channel_overflow(&mut self) {
        let effects = step_present(
            &mut self.seq,
            &mut self.state,
            PresentEvent::ChannelOverflow,
        );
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

    /// Confirms actual scanout of `frame_id` and immediately retires GPU fences for all strictly
    /// older frames (`id < frame_id`) while keeping them queryable in the hit-test ring.
    pub(crate) fn confirm_presented(&mut self, frame_id: FrameId, actual_present_s: f64) -> bool {
        let effects = step_present(
            &mut self.seq,
            &mut self.state,
            PresentEvent::PresentConfirmed {
                frame_id,
                actual_present_s,
            },
        );
        let mut confirmed = false;
        for effect in effects {
            if let PresentEffect::RecordConfirmed {
                frame_id: id,
                actual_present_s: t,
            } = effect
            {
                if self.history.confirm(id, t) {
                    #[cfg(not(target_arch = "wasm32"))]
                    self.push_ring_delta(RingDelta::Confirm {
                        frame_id: id,
                        actual_present_s: t,
                    });
                    self.stats.confirmed_frames = self.stats.confirmed_frames.saturating_add(1);
                    if id.0 > 0 {
                        self.retire_gpu_frame(FrameId(id.0 - 1));
                    }
                    confirmed = true;
                }
            } else {
                self.run_common_effect(effect);
            }
        }
        confirmed
    }

    /// Explicitly marks an unconfirmed frame discarded and immediately unpins its GPU fences.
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
                    #[cfg(not(target_arch = "wasm32"))]
                    self.push_ring_delta(RingDelta::Discard { frame_id: id });
                    self.stats.discarded_frames = self.stats.discarded_frames.saturating_add(1);
                    let mut released = Vec::new();
                    if let Some(pos) = self
                        .in_flight_gpu_fences
                        .iter()
                        .position(|(fid, _)| *fid == id)
                        && let Some((_, fences)) = self.in_flight_gpu_fences.remove(pos)
                    {
                        self.fences.unpin_many(&fences, &mut released);
                    }
                    self.record_released_fences(released);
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
        if self.feedback.capacity() > 256 {
            self.feedback.shrink_to(64);
        }
        let fences = self.drain_released_fences();
        if !fences.is_empty() {
            out.push(PresenterFeedback::ResourcesReleased { fences });
        }
        out
    }

    #[inline]
    pub(crate) fn released_fences(&self) -> &ReleasedFenceQueue {
        &self.released_fences
    }

    /// Returns all released fences whose current reference count is strictly `0` without loss.
    pub(crate) fn drain_released_fences(&mut self) -> Vec<ResourceFence> {
        let fences_ref = &self.fences;
        self.released_fences
            .drain_all(|f| fences_ref.ref_count(f) == 0)
    }

    /// Secondary bounded drain returning up to `max_count` unpinned released fence tokens.
    pub(crate) fn drain_released_fences_batch(&mut self, max_count: usize) -> Vec<ResourceFence> {
        let fences_ref = &self.fences;
        self.released_fences.drain_batch(
            max_count,
            |f| fences_ref.ref_count(f) == 0,
            MAX_RELEASED_FENCES,
        )
    }

    fn settle_if_frame_stationary(&mut self, frame: &PresentedFrame, now_s: f64, interval_s: f64) {
        if !frame.has_active_motion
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
    }

    fn sample_and_record(&mut self, now_s: f64) -> Arc<PresentedFrame> {
        let frame_id = FrameId(self.next_frame_id);
        self.next_frame_id = self.next_frame_id.wrapping_add(1);
        let t = self.monotonic_time(now_s);
        let target_present_s = self
            .next_target_present_s
            .take()
            .filter(|&tp| tp.is_finite() && tp >= t)
            .unwrap_or_else(|| t + self.config.safe_present_lead_s());

        let start = self.measure_cpu.then(rune_core::time::now);
        let outcome = self.scene.sample_frame(frame_id, t, target_present_s);
        let cpu_ms = start.map(|s| {
            rune_core::time::now()
                .saturating_duration_since(s)
                .as_secs_f64()
                * 1000.0
        });

        let dirty_area = outcome.frame.total_damage_area();
        self.stats.record_frame(t, dirty_area, cpu_ms);
        self.stats.scroll_clamps = self
            .stats
            .scroll_clamps
            .saturating_add(outcome.scroll_clamps);

        for report in outcome.scroll_reports {
            push_feedback_bounded(
                &mut self.feedback,
                PresenterFeedback::ScrollUpdated(report),
                MAX_FEEDBACK_QUEUE,
            );
        }
        for hint in &outcome.frame.prefetch_hints {
            push_feedback_bounded(
                &mut self.feedback,
                PresenterFeedback::PrefetchRequested(*hint),
                MAX_FEEDBACK_QUEUE,
            );
        }

        // Pin GPU resource fences in the bounded in-flight queue, decoupled from hit-test history.
        let mut released = Vec::new();
        if !outcome.frame.resource_fences.is_empty() {
            self.fences.pin_many(&outcome.frame.resource_fences);
        }
        self.in_flight_gpu_fences
            .push_back((frame_id, outcome.frame.resource_fences.as_slice().into()));
        let max_gpu = self.config.safe_max_in_flight_gpu_frames();
        while self.in_flight_gpu_fences.len() > max_gpu {
            if let Some((_, old_fences)) = self.in_flight_gpu_fences.pop_front() {
                self.fences.unpin_many(&old_fences, &mut released);
            }
        }
        self.record_released_fences(released);

        let frame = Arc::new(outcome.frame);
        let _ = self.history.push(Arc::clone(&frame));
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(deltas) = &mut self.ring_deltas {
            deltas.push(RingDelta::Push(Arc::clone(&frame)));
        }
        frame
    }

    fn run_common_effect(&mut self, effect: PresentEffect) {
        match effect {
            PresentEffect::RequestSnapshot { reason } => {
                push_feedback_bounded(
                    &mut self.feedback,
                    PresenterFeedback::SnapshotRequested { reason },
                    MAX_FEEDBACK_QUEUE,
                );
            }
            PresentEffect::NotifySettled { frame_id, at_s } => {
                push_feedback_bounded(
                    &mut self.feedback,
                    PresenterFeedback::Settled { frame_id, at_s },
                    MAX_FEEDBACK_QUEUE,
                );
            }
            PresentEffect::InvalidateSurface { surface_gen } => {
                self.scene.set_surface_gen(surface_gen);
                self.history.invalidate_surface(surface_gen);
                #[cfg(not(target_arch = "wasm32"))]
                self.push_ring_delta(RingDelta::InvalidateSurface(surface_gen));
                self.drain_in_flight_gpu_fences();
            }
            PresentEffect::InvalidateDevice { device_gen } => {
                self.scene.set_device_gen(device_gen);
                self.history.invalidate_device(device_gen);
                #[cfg(not(target_arch = "wasm32"))]
                self.push_ring_delta(RingDelta::InvalidateDevice(device_gen));
                self.drain_in_flight_gpu_fences();
            }
            PresentEffect::ReleaseAllResources => {
                self.history.clear();
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(deltas) = &mut self.ring_deltas {
                    deltas.clear();
                    deltas.push(RingDelta::DrainAll);
                }
                let mut released = Vec::new();
                while let Some((_, fences)) = self.in_flight_gpu_fences.pop_front() {
                    self.fences.unpin_many(&fences, &mut released);
                }
                self.scene.clear(&mut self.fences, &mut released);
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

    fn drain_in_flight_gpu_fences(&mut self) {
        let mut released = Vec::new();
        while let Some((_, fences)) = self.in_flight_gpu_fences.pop_front() {
            self.fences.unpin_many(&fences, &mut released);
        }
        self.record_released_fences(released);
    }

    fn record_released_fences(&mut self, released: Vec<ResourceFence>) {
        let fences_ref = &self.fences;
        self.released_fences
            .push_filtering(released, MAX_RELEASED_FENCES, |f| {
                fences_ref.ref_count(f) == 0
            });
    }
}
