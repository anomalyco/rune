//! Android swapchain submit/present offload policy and `AndroidSurface::submit_and_present`.

#[cfg(target_os = "android")]
use std::sync::Arc;
#[cfg(target_os = "android")]
use std::sync::atomic::Ordering;
use std::time::Duration;

#[cfg(target_os = "android")]
use crate::frame::encoded::FrameReports;
#[cfg(target_os = "android")]
use crate::frame::stage::{FrameStage, StageGuard};
#[cfg(target_os = "android")]
use crate::render::Renderer;
#[cfg(target_os = "android")]
use crate::time::Instant;

#[cfg(target_os = "android")]
use super::AndroidSurface;
#[cfg(target_os = "android")]
use super::draw::PreparedPageFrame;
#[cfg(target_os = "android")]
use super::telemetry::{
    capture_worker_origin, record_offloaded_present_only_timing, record_offloaded_present_timing,
    store_submit_nanos,
};

/// How an Android frame splits `queue.submit()` and `queue.present()` between the UI thread and
/// the dedicated `PresentWorker` thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PresentOffload {
    /// Both submit and present run synchronously on the UI thread (first frame on a newly attached
    /// `ANativeWindow`, non-Vulkan backends, lost devices, captures, or `RUNE_SYNC_PRESENT=1`).
    Inline,
    /// `submit_tracked` runs inline on the UI thread (so pending native-video / `AHardwareBuffer`
    /// importer submits and waits complete in order), then `queue.present()` is offloaded to
    /// `PresentWorker` so a blocking `vkQueuePresentKHR` does not stall the UI thread.
    PresentOnly,
    /// Both `encoder.submit_on(&queue)` and `queue.present()` run on `PresentWorker`.
    SubmitAndPresent,
}

/// Selects the [`PresentOffload`] mode for an Android frame with an explicit `RUNE_SYNC_PRESENT`
/// flag for deterministic unit tests.
pub(super) fn select_present_offload_with(
    backend: rune_gpu::Backend,
    submits_plainly: bool,
    gpu_lost: bool,
    surface_presented: bool,
    sync_env_forced: bool,
) -> PresentOffload {
    if !surface_presented
        || sync_env_forced
        || backend != rune_gpu::Backend::Vulkan
        || gpu_lost
    {
        PresentOffload::Inline
    } else if submits_plainly {
        PresentOffload::SubmitAndPresent
    } else {
        PresentOffload::PresentOnly
    }
}

/// Selects the [`PresentOffload`] mode for the current Android surface frame, honoring
/// `RUNE_SYNC_PRESENT=1` on Android.
pub(super) fn select_present_offload(
    backend: rune_gpu::Backend,
    submits_plainly: bool,
    gpu_lost: bool,
    surface_presented: bool,
) -> PresentOffload {
    let sync_env_forced = {
        #[cfg(target_os = "android")]
        { crate::frame::present_worker::sync_present_forced() }
        #[cfg(not(target_os = "android"))]
        { false }
    };
    select_present_offload_with(
        backend,
        submits_plainly,
        gpu_lost,
        surface_presented,
        sync_env_forced,
    )
}

/// Lower bound for the UI-thread wait on the previous offloaded Android `PresentWorker` frame.
const PRESENT_WAIT_MIN_MS: f64 = 24.0;
/// Upper bound for the UI-thread wait on the previous offloaded Android `PresentWorker` frame.
const PRESENT_WAIT_MAX_MS: f64 = 50.0;
/// Fallback UI-thread present-wait budget (two 60 Hz refresh intervals) when refresh rate is unknown.
pub(super) const PRESENT_WAIT_DEFAULT: Duration = Duration::from_millis(33);
/// One-shot timeout applied to each Android `vkAcquireNextImageKHR` call so a stalled compositor or
/// driver cannot block the UI thread indefinitely.
pub(super) const ACQUIRE_TIMEOUT: Duration = Duration::from_millis(4);

/// Computes the bounded UI-thread wait budget for the previous offloaded `PresentWorker` job:
/// two display refresh intervals clamped to `24..=50 ms` (giving slower drivers that routinely
/// span one to two vsyncs room to finish without stalling input or lifecycle callbacks), or
/// `33 ms` when `refresh_hz` is missing, non-finite, or non-positive.
pub(super) fn present_wait_budget(refresh_hz: Option<f64>) -> Duration {
    match refresh_hz {
        Some(hz) if hz.is_finite() && hz > 0.0 => {
            let ms = (2000.0 / hz).clamp(PRESENT_WAIT_MIN_MS, PRESENT_WAIT_MAX_MS);
            Duration::from_millis(ms as u64)
        }
        _ => PRESENT_WAIT_DEFAULT,
    }
}

/// Outcome of a bounded UI-thread wait on the previous offloaded `PresentWorker` job.
#[cfg(target_os = "android")]
pub(super) enum PresentWait {
    /// No offloaded job remains in flight; the surface may be acquired or reconfigured.
    Done(Option<super::telemetry::PresentWaitRecord>),
    /// The previous job is still running and still owns its `SurfaceTexture`.
    Busy,
}

#[cfg(target_os = "android")]
impl AndroidSurface {
    /// Returns `true` while an offloaded `PresentWorker` job is still in flight.
    #[inline]
    pub(super) fn present_is_busy(&self) -> bool {
        self.present.as_ref().is_some_and(|w| w.is_busy())
    }

    /// Waits up to `timeout` for the previous offloaded `PresentWorker` job, keeping
    /// `in_flight_present` intact when it stays busy so a later frame still attributes the wait.
    pub(super) fn wait_present_bounded(&mut self, timeout: Duration) -> PresentWait {
        let Some(worker) = self.present.as_mut().filter(|w| w.is_busy()) else {
            self.in_flight_present = None;
            return PresentWait::Done(None);
        };
        let t0 = crate::time::now();
        let finished = worker.wait_timeout(timeout);
        let t1 = crate::time::now();
        let dur = t1.saturating_duration_since(t0);
        let elapsed = dur.as_nanos().min(u64::MAX as u128) as u64;
        self.last_wait_present_nanos = self.last_wait_present_nanos.saturating_add(elapsed);
        if !finished {
            return PresentWait::Busy;
        }
        let origin = self.in_flight_present.take();
        PresentWait::Done(Some(super::telemetry::PresentWaitRecord {
            span: super::telemetry::span_between(t0, t1),
            origin,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn submit_and_present(
        &mut self,
        renderer: &mut Renderer,
        prepared: PreparedPageFrame,
        capture_sink: crate::frame::capture::ReplySink,
        frame_reports: &FrameReports,
        encoded: &mut Option<Instant>,
        present_returned: &mut Option<Instant>,
        force_inline: bool,
    ) -> (Instant, bool) {
        let backend = if self.is_vulkan {
            rune_gpu::Backend::Vulkan
        } else {
            rune_gpu::Backend::Noop
        };
        let mode = if force_inline || prepared.capture.is_some() {
            PresentOffload::Inline
        } else {
            select_present_offload(
                backend,
                renderer.submits_plainly(),
                self.gpu.is_lost(),
                self.surface_presented,
            )
        };
        if mode != PresentOffload::Inline && self.present.is_none() {
            self.present = crate::frame::present_worker::PresentWorker::spawn();
        }
        let mut offloaded = false;
        if mode == PresentOffload::SubmitAndPresent
            && let Some(worker) = &mut self.present
        {
            offloaded = true;
            {
                let _submit = StageGuard::enter(FrameStage::Submit);
                let mut encoder = prepared.encoder;
                self.gpu.transition_for_present(encoder.encoder_mut(), &prepared.frame.texture);
                renderer.before_submit(&mut encoder);
                let submit_pins = renderer.note_plain_submit();
                let queue = self.gpu.queue.clone();
                let frame = prepared.frame;
                let submit_nanos = Arc::clone(&self.last_submit_nanos);
                let worker_origin = capture_worker_origin(worker.is_inline(), frame_reports);
                worker.run(move || {
                    let t0 = crate::time::now();
                    encoder.submit_on(&queue);
                    drop(submit_pins);
                    let t1 = crate::time::now();
                    store_submit_nanos(&submit_nanos, t0, t1);
                    queue.present(frame);
                    record_offloaded_present_timing(worker_origin, t0, t1);
                });
                self.in_flight_present = worker_origin.filter(|_| worker.is_busy()).map(|o| o.0);
            }
            // `queue.present(frame)` runs asynchronously on `PresentWorker`, so only `encoded`
            // is stamped on handoff; `present_returned` stays `None` rather than fabricating a
            // completion timestamp before presentation runs.
            *encoded = frame_reports.stamp();
            *present_returned = None;
        } else {
            self.last_submit_nanos.store(0, Ordering::Release);
            {
                let _submit = StageGuard::enter(FrameStage::Submit);
                let mut encoder = prepared.encoder;
                self.gpu.transition_for_present(encoder.encoder_mut(), &prepared.frame.texture);
                renderer.core.submit_tracked(&self.gpu.queue, encoder);
                renderer.finish_gpu_timer_submit(&self.gpu.queue);
            }
            if let Some(batch) = prepared.capture {
                batch.spawn_native(Arc::clone(&self.gpu), capture_sink);
            }
            if mode == PresentOffload::PresentOnly
                && let Some(worker) = &mut self.present
            {
                offloaded = true;
                let queue = self.gpu.queue.clone();
                let frame = prepared.frame;
                let worker_origin = capture_worker_origin(worker.is_inline(), frame_reports);
                worker.run(move || {
                    let t1 = crate::time::now();
                    queue.present(frame);
                    record_offloaded_present_only_timing(worker_origin, t1);
                });
                self.in_flight_present = worker_origin.filter(|_| worker.is_busy()).map(|o| o.0);
                *encoded = frame_reports.stamp();
                *present_returned = None;
            } else {
                self.in_flight_present = None;
                *encoded = frame_reports.stamp();
                {
                    let _present = StageGuard::enter(FrameStage::Present);
                    self.gpu.queue.present(prepared.frame);
                }
                *present_returned = frame_reports.stamp();
            }
        }
        crate::render::gpu_events::presented();
        if !self.gpu.is_lost() {
            self.has_presented = true;
            self.surface_presented = true;
            renderer.warm_effects(&self.gpu.device);
            crate::render::flush_pipeline_cache_async(&self.gpu.device);
        }
        (crate::time::now(), offloaded)
    }
}
