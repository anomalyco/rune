//! Gated `FrameObservation` delivery helpers on [`FrameReports`].

use crate::timing::build::{FrameAcquireTiming, PresentWorkerTiming};
use crate::timing::encoded::{CompletedPresentTime, FramePacingCode};
use crate::timing::fast_paths::FrameFastPaths;
use crate::timing::gpu::{CompletedGpuTime, GpuMeta};
use crate::timing::touch::{TouchEncodedTiming, TouchPresentTiming};

use super::FrameReports;

impl FrameReports {
    /// Delivers `FrameObservation::FastPaths(snapshot)` to the active gated observation consumer
    /// immediately before the corresponding `FrameObservation::Encoded` report.
    #[inline]
    pub fn deliver_fast_paths(&self, snapshot: &FrameFastPaths) {
        if let Some(r) = self.0.as_ref()
            && r.obs_wanted()
            && let Some(obs) = &r.obs
        {
            obs.deliver_fast_paths(snapshot);
        }
    }

    /// Delivers an asynchronously resolved GPU timestamp sample to the active gated observation
    /// consumer so it can backfill `gpu_us` on the matching `seq`.
    #[inline]
    pub fn deliver_gpu_time(&self, completed: CompletedGpuTime) {
        if let Some(r) = self.0.as_ref()
            && r.obs_wanted()
            && let Some(obs) = &r.obs
        {
            obs.deliver_gpu_time(completed);
        }
    }

    /// Delivers hardware GPU adapter, driver, and swapchain metadata to the active gated
    /// observation consumer.
    #[inline]
    pub fn deliver_gpu_meta(&self, meta: &GpuMeta) {
        if let Some(r) = self.0.as_ref()
            && r.obs_wanted()
            && let Some(obs) = &r.obs
        {
            obs.deliver_gpu_meta(meta);
        }
    }

    /// Delivers an asynchronously resolved scanout/present timing sample to the active gated
    /// observation consumer so it can backfill `present_dt_us` and `target_lag_us` on `seq`.
    #[inline]
    pub fn deliver_presented_time(&self, completed: CompletedPresentTime) {
        if let Some(r) = self.0.as_ref()
            && r.obs_wanted()
            && let Some(obs) = &r.obs
        {
            obs.deliver_presented_time(completed);
        }
    }

    /// Delivers a pacing gate-skip classification to the active gated observation consumer.
    #[inline]
    pub fn deliver_gate_skip(&self, code: FramePacingCode) {
        if let Some(r) = self.0.as_ref()
            && r.obs_wanted()
            && let Some(obs) = &r.obs
        {
            obs.deliver_gate_skip(code);
        }
    }

    /// Delivers a UI-thread surface-acquisition wait breakdown to the active gated observation
    /// consumer.
    #[inline]
    pub fn deliver_frame_acquire(&self, timing: &FrameAcquireTiming) {
        if let Some(r) = self.0.as_ref()
            && r.obs_wanted()
            && let Some(obs) = &r.obs
        {
            obs.deliver_frame_acquire(timing);
        }
    }

    /// Delivers an asynchronously completed off-thread present-worker timing sample to the active
    /// gated observation consumer.
    #[inline]
    pub fn deliver_present_worker(&self, timing: &PresentWorkerTiming) {
        if let Some(r) = self.0.as_ref()
            && r.obs_wanted()
            && let Some(obs) = &r.obs
        {
            obs.deliver_present_worker(timing);
        }
    }

    /// Delivers `FrameObservation::TouchEncoded(timing)` to the active gated observation consumer
    /// immediately before the corresponding `FrameObservation::Encoded` report.
    #[inline]
    pub fn deliver_touch_encoded(&self, timing: &TouchEncodedTiming) {
        if let Some(r) = self.0.as_ref()
            && r.obs_wanted()
            && let Some(obs) = &r.obs
        {
            obs.deliver_touch_encoded(timing);
        }
    }

    /// Delivers `FrameObservation::TouchPresented(timing)` only when the live `FrameGate` is
    /// still enabled at `expected_epoch`, preventing stale resolutions (including synchronous
    /// deliveries after `FrameObservation::Encoded`) from leaking across a disable/re-enable cycle.
    #[inline]
    pub fn deliver_touch_presented_for_epoch(
        &self,
        expected_epoch: u64,
        timing: &TouchPresentTiming,
    ) {
        if let Some(r) = self.0.as_ref()
            && let Some(obs) = &r.obs
        {
            obs.deliver_touch_presented_for_epoch(expected_epoch, timing);
        }
    }

    /// Returns a cloned handle to the registered gated observation slot, if any.
    #[inline]
    pub fn observation_slot(&self) -> Option<crate::timing::stage::ObservationSlot> {
        self.0.as_ref().and_then(|r| r.obs.clone())
    }
}
