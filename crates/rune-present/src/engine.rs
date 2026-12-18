//! Shared [`PresenterEngine`] coupling [`step_present`], [`CommittedScene`],
//! [`PresentedFrameRing`], decoupled GPU in-flight [`FenceTracker`], and priority-bounded
//! [`PresenterFeedback`].
//!
//! Both [`crate::InlinePresenter`] and native `ThreadedPresenter` execute every
//! transition through this engine so single-thread and dedicated-thread behavior stay identical.

use std::collections::VecDeque;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

use rune_core::machine::{Attempt, Seq};

use super::feedback::{
    MAX_FEEDBACK_QUEUE, MAX_RELEASED_FENCES, PresenterFeedback, ReleasedFenceQueue,
    push_feedback_bounded,
};
use super::frame::{PresentCadenceStats, PresenterConfig};
use super::geom::PresentRect;
use super::hit::PresentedFrameRing;
#[cfg(not(target_arch = "wasm32"))]
use super::hit::RingDelta;
use super::machine::{PresentEffect, PresentEvent, PresentState, step_present};
use super::patch::SceneSnapshot;
use super::query::{HitOutcome, HitQuery};
use super::registry::FenceTracker;
#[cfg(any(not(target_arch = "wasm32"), feature = "retained-layers", test))]
use super::registry::TargetRegistry;
use super::scene::{CommittedScene, PatchSceneResult};
use super::types::{DeviceGeneration, FrameId, ResourceFence, SurfaceGeneration};

mod drive;
mod effects;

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

    #[cfg(any(feature = "retained-layers", test))]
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

    pub(crate) fn handle_channel_overflow(&mut self) {
        self.step_and_run(PresentEvent::ChannelOverflow);
    }

    pub(crate) fn notify_surface_changed(&mut self, surface_gen: SurfaceGeneration) {
        self.step_and_run(PresentEvent::SurfaceChanged { surface_gen });
    }

    pub(crate) fn notify_device_lost(&mut self, device_gen: DeviceGeneration) {
        self.step_and_run(PresentEvent::DeviceLost { device_gen });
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

    pub(crate) fn set_history_capacity(&mut self, capacity: usize) {
        let cap = capacity.clamp(1, crate::types::MAX_HISTORY_CAPACITY);
        self.config.history_capacity = cap;
        self.history.set_capacity(cap);
        #[cfg(not(target_arch = "wasm32"))]
        self.push_ring_delta(RingDelta::SetCapacity(cap));
        self.stats.history_evictions = self.history.evictions();
    }

    pub(crate) fn shutdown(&mut self) {
        self.step_and_run(PresentEvent::Shutdown);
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

    /// Drains queued feedback and currently unpinned released fences into caller-owned scratch
    /// buffers, splitting any [`PresenterFeedback::ResourcesReleased`] payloads into `fences_out`
    /// so `worker::publish_state` avoids wrapping and immediately stripping them.
    #[cfg(any(not(target_arch = "wasm32"), test))]
    pub(crate) fn drain_feedback_and_fences_into(
        &mut self,
        feedback_out: &mut Vec<PresenterFeedback>,
        fences_out: &mut Vec<ResourceFence>,
    ) {
        #[inline]
        fn push_fences(out: &mut Vec<ResourceFence>, fences: Vec<ResourceFence>) {
            if fences.is_empty() {
                return;
            }
            if out.is_empty() && fences.capacity() > out.capacity() {
                *out = fences;
            } else {
                out.extend_from_slice(&fences);
            }
        }

        feedback_out.clear();
        fences_out.clear();
        for item in self.feedback.drain(..) {
            match item {
                PresenterFeedback::ResourcesReleased { fences } => push_fences(fences_out, fences),
                other => feedback_out.push(other),
            }
        }
        if self.feedback.capacity() > 256 {
            self.feedback.shrink_to(64);
        }
        let fences = self.drain_released_fences();
        push_fences(fences_out, fences);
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

    #[inline]
    fn push_feedback(&mut self, item: PresenterFeedback) {
        push_feedback_bounded(&mut self.feedback, item, MAX_FEEDBACK_QUEUE);
    }

    fn step_and_run(&mut self, event: PresentEvent) {
        for effect in step_present(&mut self.seq, &mut self.state, event) {
            self.run_common_effect(effect);
        }
    }

    fn record_scene_result(&mut self, res: PatchSceneResult, released: Vec<ResourceFence>) {
        self.record_released_fences(released);
        self.stats.scroll_clamps = self.stats.scroll_clamps.saturating_add(res.scroll_clamps);
        for fb in res.fallbacks {
            self.stats.fallback_layers = self.stats.fallback_layers.saturating_add(1);
            self.push_feedback(PresenterFeedback::LayerFallback(fb));
        }
        for report in res.scroll_reports {
            self.push_feedback(PresenterFeedback::ScrollUpdated(report));
        }
    }
}
