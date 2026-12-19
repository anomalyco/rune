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

    /// Delivers `FrameObservation::TouchPresented(timing)` when the gated observation consumer is
    /// still active at `expected_epoch`, preventing stale resolutions from leaking across a
    /// `FrameGate` disable/re-enable cycle.
    #[inline]
    pub fn deliver_touch_presented_for_epoch(
        &self,
        expected_epoch: u64,
        timing: &TouchPresentTiming,
    ) {
        if let Some(r) = self.0.as_ref()
            && r.obs_active_epoch() == Some(expected_epoch)
            && let Some(obs) = &r.obs
        {
            obs.deliver_touch_presented(timing);
        }
    }

    /// Delivers a synchronous `FrameObservation::TouchPresented(timing)` immediately after the
    /// corresponding `FrameObservation::Encoded` report for a frame attempt whose `FrameGate` was
    /// already verified active before `drawn_with_present` cleared the latched attempt demand.
    #[inline]
    pub fn deliver_touch_presented_for_attempt(&self, timing: &TouchPresentTiming) {
        if let Some(r) = self.0.as_ref()
            && let Some(obs) = &r.obs
        {
            obs.deliver_touch_presented(timing);
        }
    }
}
