//! Frame sampling, state-machine effect execution, and fence release bookkeeping for
//! [`PresenterEngine`].

use std::sync::Arc;

use super::PresenterEngine;
use crate::feedback::{MAX_RELEASED_FENCES, PresenterFeedback};
use crate::frame::PresentedFrame;
#[cfg(not(target_arch = "wasm32"))]
use crate::hit::RingDelta;
use crate::machine::{PresentEffect, PresentEvent, step_present};
use crate::types::{FrameId, ResourceFence};

impl PresenterEngine {
    pub(super) fn step_and_emit(
        &mut self,
        event: PresentEvent,
        emit_now: bool,
        now_s: f64,
        interval_s: f64,
    ) -> Option<Arc<PresentedFrame>> {
        let mut emitted = None;
        for effect in step_present(&mut self.seq, &mut self.state, event) {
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
            self.settle_if_frame_stationary(frame, now_s, interval_s);
        }
        emitted
    }

    pub(super) fn settle_if_frame_stationary(
        &mut self,
        frame: &PresentedFrame,
        now_s: f64,
        interval_s: f64,
    ) {
        if !frame.has_active_motion
            && let Some((attempt, _)) = self.state.next_wake()
        {
            self.step_and_run(PresentEvent::Tick {
                attempt,
                now_s,
                frame_id: frame.frame_id,
                still_moving: false,
                interval_s,
            });
        }
    }

    pub(super) fn sample_and_record(&mut self, now_s: f64) -> Arc<PresentedFrame> {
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
            self.push_feedback(PresenterFeedback::ScrollUpdated(report));
        }
        for hint in &outcome.frame.prefetch_hints {
            self.push_feedback(PresenterFeedback::PrefetchRequested(*hint));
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
        if self.history.push(Arc::clone(&frame)).is_some() {
            self.stats.history_evictions = self.history.evictions();
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(deltas) = &mut self.ring_deltas {
            deltas.push(RingDelta::Push(Arc::clone(&frame)));
        }
        frame
    }

    pub(super) fn run_common_effect(&mut self, effect: PresentEffect) {
        match effect {
            PresentEffect::RequestSnapshot { reason } => {
                self.push_feedback(PresenterFeedback::SnapshotRequested { reason });
            }
            PresentEffect::NotifySettled { frame_id, at_s } => {
                self.push_feedback(PresenterFeedback::Settled { frame_id, at_s });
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
                self.unpin_all_in_flight(&mut released);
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

    fn unpin_all_in_flight(&mut self, released: &mut Vec<ResourceFence>) {
        while let Some((_, fences)) = self.in_flight_gpu_fences.pop_front() {
            self.fences.unpin_many(&fences, released);
        }
    }

    fn drain_in_flight_gpu_fences(&mut self) {
        let mut released = Vec::new();
        self.unpin_all_in_flight(&mut released);
        self.record_released_fences(released);
    }

    pub(super) fn record_released_fences(&mut self, released: Vec<ResourceFence>) {
        let fences_ref = &self.fences;
        self.released_fences
            .push_filtering(released, MAX_RELEASED_FENCES, |f| {
                fences_ref.ref_count(f) == 0
            });
    }
}
