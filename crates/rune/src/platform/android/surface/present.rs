//! Android swapchain submit/present offload policy and `AndroidSurface::submit_and_present`.

#[cfg(target_os = "android")]
use std::sync::Arc;
#[cfg(target_os = "android")]
use std::sync::atomic::Ordering;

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

#[cfg(target_os = "android")]
impl AndroidSurface {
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
