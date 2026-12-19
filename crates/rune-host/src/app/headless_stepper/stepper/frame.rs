//! Advances and settles the runtime, then renders and records a headless frame.

use std::time::Duration;

use crate::frame::stage::{FrameStage, FrameStageScope, StageGuard};
use crate::app::headless_stepper::timings::{PassTimings, sanitize_ms};

use super::HeadlessStepper;
use super::render::{
    FinishTimingsArgs, SubmitArgs, acquire_gpu_sink_frame_core, encode_default_ui_pass_core,
    ensure_sinks_healthy_core, fail_pending_captures_core, finish_timings_core,
    post_draw_encode_core, submit_and_deliver_core, sync_blend_mode_core,
    upload_gpu_resources_core,
};
#[cfg(not(target_arch = "wasm32"))]
use super::render::deliver_shuttered_sinks_core;

/// Maximum sleep interval between `App::settle_ready` checks when a background worker does not
/// signal the waker immediately.
const SETTLE_POLL_STEP: Duration = Duration::from_millis(2);

impl<S: 'static> HeadlessStepper<S> {
    fn drain_shared_updates(&mut self) {
        for update in self.inner.shared.take_updates() {
            let _ = self.inner.rt.update_if(update);
        }
    }

    fn run_settle_layout(&mut self) -> u32 {
        if self.inner.config.settle_passes == 0 {
            return 0;
        }
        let (passes, _) = {
            let (core, mut driver) = self.inner.rt.split_mut();
            core.settle_layout_passes(&mut driver, self.inner.config.settle_passes)
        };
        passes as u32
    }

    fn step_runtime_and_settle(&mut self, dt: f64, is_first_frame: bool) -> (u32, bool) {
        self.drain_shared_updates();
        let _ = self.inner.rt.frame(dt);
        {
            let (core, mut driver) = self.inner.rt.split_mut();
            core.open_popup_headless(&mut driver);
        }
        let mut settle_passes = self.run_settle_layout();
        let mut settled = true;
        if let Some((timeout, _)) = self.inner.settle_ready.as_ref() {
            let timeout = *timeout;
            let start = crate::time::now();
            let deadline = start.checked_add(timeout);
            loop {
                let is_ready = self.inner.settle_ready.as_mut().is_none_or(|(_, pred)| pred(&self.inner.rt.state));
                if is_ready { break; }
                if deadline.is_some_and(|d| crate::time::now() >= d) {
                    settled = false;
                    break;
                }
                let wait = deadline.map_or(SETTLE_POLL_STEP, |d| {
                    d.saturating_duration_since(crate::time::now()).min(SETTLE_POLL_STEP)
                });
                let _ = self.inner.wake.wait_timeout(wait);
                self.drain_shared_updates();
                let ready_before = self.inner.settle_ready.as_mut().is_none_or(|(_, pred)| pred(&self.inner.rt.state));
                let _ = self.inner.rt.frame(0.0);
                settle_passes = settle_passes.saturating_add(self.run_settle_layout());
                if ready_before { break; }
                let ready_after = self.inner.settle_ready.as_mut().is_none_or(|(_, pred)| pred(&self.inner.rt.state));
                if ready_after {
                    self.drain_shared_updates();
                    let _ = self.inner.rt.frame(0.0);
                    settle_passes = settle_passes.saturating_add(self.run_settle_layout());
                    break;
                }
            }
        }
        if is_first_frame && let Some(mut on_ready) = self.inner.on_ready.take() {
            let handle = crate::WindowHandle::new(&self.inner.window_key);
            on_ready(&handle);
        }
        (settle_passes, settled)
    }

    #[inline]
    #[doc(hidden)] pub fn ensure_sinks_healthy(&self) -> Result<(), String> {
        ensure_sinks_healthy_core(self.inner.sink_failed)
    }

    fn fail_pending_captures(
        &mut self,
        batch: Option<crate::frame::capture::GpuCaptureBatch>,
        reason: &str,
    ) {
        let (core, mut driver) = self.inner.rt.split_mut();
        fail_pending_captures_core(core, &mut driver, batch, reason);
    }

    #[doc(hidden)] pub fn step_intermediate(
        &mut self,
        dt: f64,
        frame_index: u64,
        time_s: f64,
        is_first_frame: bool,
    ) -> Result<(), String> {
        self.ensure_sinks_healthy()?;
        if self.inner.comp.is_some()
            || self.inner.rt.core().has_pending_frame_captures()
            || self.inner.rt.core().has_pending_after_presented()
        {
            self.inner.shutter_accum.clear();
            drop(self.execute_rendered_frame_inner(dt, frame_index, time_s, is_first_frame, true, false)?);
            return Ok(());
        }
        let _ = self.step_runtime_and_settle(dt, is_first_frame);
        self.inner.frame_index = frame_index;
        self.inner.time_s = time_s;
        self.inner.virtual_clock_s += dt;
        self.inner.shutter_accum.clear();
        self.inner.rendered_any = true;
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.inner.target_has_readback_frame = false;
            self.inner.cached_raw_readback = None;
        }
        Ok(())
    }

    #[inline]
    #[doc(hidden)] pub fn execute_rendered_frame(
        &mut self,
        dt: f64,
        frame_index: u64,
        time_s: f64,
        is_first_frame: bool,
    ) -> Result<PassTimings, String> {
        self.inner.shutter_accum.clear();
        self.execute_rendered_frame_inner(dt, frame_index, time_s, is_first_frame, true, true)
    }

    #[doc(hidden)] pub fn execute_rendered_frame_inner(
        &mut self,
        dt: f64,
        frame_index: u64,
        time_s: f64,
        is_first_frame: bool,
        record: bool,
        deliver_sinks: bool,
    ) -> Result<PassTimings, String> {
        ensure_sinks_healthy_core(self.inner.sink_failed)?;
        if self.inner.gpu.is_lost() {
            return Err("GPU device was lost during headless stepping".into());
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.inner.cached_raw_readback = None;
            self.inner.target_has_readback_frame = false;
        }
        self.inner.stage_acc.borrow_mut().reset();
        let frame_start = crate::time::now();
        let mut frame_scope = record.then(|| self.inner.observability.enter_frame(&mut self.inner.reports));
        let saved_attempt = frame_scope.as_ref().map(FrameStageScope::saved_attempt);

        let (settle_passes, settled) = {
            let _runtime = StageGuard::enter(FrameStage::Runtime);
            self.step_runtime_and_settle(dt, is_first_frame)
        };
        let shutter_active = self.active_shutter().is_some();
        if let Err(err) = sync_blend_mode_core(
            self.inner.rt.core_mut(),
            &self.inner.gpu,
            &mut self.inner.renderer,
            &mut self.inner.target,
            &mut self.inner.alpha,
            &mut self.inner.target_format,
            &mut self.inner.gpu_sink,
            self.inner.frame_sink.is_some(),
            &mut self.inner.sink_failed,
            self.inner.config.pixel_format,
            shutter_active,
            self.inner.wp,
            self.inner.hp,
        ) {
            self.fail_pending_captures(None, &err);
            end_frame_attempt(&mut self.inner.reports, &mut frame_scope, saved_attempt);
            return Err(err);
        }
        let update_ms = sanitize_ms(frame_start.elapsed().as_secs_f64() * 1000.0);

        crate::frame::encoded::begin_sampled_surfaces(&self.inner.reports, &mut self.inner.renderer);
        let upload_ms = upload_gpu_resources_core(
            &mut self.inner.renderer,
            &self.inner.gpu,
            self.inner.rt.core_mut(),
            (self.inner.wp, self.inner.hp),
        );

        let hdr_encode = self.has_hdr_gpu_encode();
        let want_cpu_sink = deliver_sinks && self.inner.frame_sink.is_some();
        let sink_index = self.inner.sink_frame_index;
        let acquired = match acquire_gpu_sink_frame_core(
            deliver_sinks,
            want_cpu_sink,
            self.inner.rt.core().has_pending_frame_captures(),
            self.inner.rt.srgb_blend(),
            self.inner.renderer.srgb_blend(),
            self.inner.config.pixel_format,
            self.inner.config.scale,
            (self.inner.wp, self.inner.hp),
            sink_index,
            time_s,
            &self.inner.gpu,
            &mut self.inner.gpu_sink,
            &mut self.inner.sink_failed,
        ) {
            Ok(frame) => frame,
            Err(err) => {
                self.fail_pending_captures(None, &err);
                end_frame_attempt(&mut self.inner.reports, &mut frame_scope, saved_attempt);
                return Err(err);
            }
        };

        let encode_start = crate::time::now();
        let mut encoder = self.inner.gpu.device.create_command_encoder(&Default::default());
        let has_comp = self.inner.comp.is_some();
        let draw_start = crate::time::now();
        #[cfg(not(target_arch = "wasm32"))]
        let mut recorded_gpu_timestamps = false;
        let (draw_ms, alpha_ms, capture_batch, copied_to_target) = {
            let (out_texture, out_view) = match acquired.as_ref() {
                Some(gf) if !hdr_encode => (&gf.texture, &gf.view),
                _ => (self.inner.target.texture(), &self.inner.target.view),
            };
            let view = self.inner.alpha.as_ref().map_or(out_view, |a| &a.view);
            if let Some(comp) = self.inner.comp.as_deref_mut() {
                let _encode = StageGuard::enter(FrameStage::Encode);
                #[cfg(not(target_arch = "wasm32"))]
                let bracketed = self.inner
                    .gpu_timer
                    .as_ref()
                    .is_some_and(|timer| timer.write_begin(&mut encoder));
                let _ = crate::frame::compositor::render(
                    Some(comp),
                    &mut self.inner.rt,
                    crate::frame::compositor::CompositorArgs {
                        device: &self.inner.gpu.device,
                        queue: &self.inner.gpu.queue,
                        encoder: &mut encoder,
                        target: view,
                        format: self.inner.target_format,
                        size: (self.inner.wp, self.inner.hp),
                        dt,
                        update_ms,
                        ui: &mut self.inner.renderer,
                    },
                );
                #[cfg(not(target_arch = "wasm32"))]
                if bracketed && let Some(timer) = self.inner.gpu_timer.as_ref() {
                    timer.write_end(&mut encoder);
                    recorded_gpu_timestamps = true;
                }
            } else {
                let did_ts = encode_default_ui_pass_core(
                    self.inner.rt.core_mut(),
                    &self.inner.gpu,
                    &mut self.inner.renderer,
                    &mut encoder,
                    view,
                    (self.inner.wp, self.inner.hp),
                    #[cfg(not(target_arch = "wasm32"))]
                    self.inner.gpu_timer.as_ref(),
                );
                #[cfg(not(target_arch = "wasm32"))]
                { recorded_gpu_timestamps = did_ts; }
                #[cfg(target_arch = "wasm32")]
                let _ = did_ts;
            }
            let draw_ms = sanitize_ms(draw_start.elapsed().as_secs_f64() * 1000.0);
            let (alpha_ms, capture_batch, copied_to_target) = post_draw_encode_core(
                self.inner.rt.core_mut(),
                &self.inner.gpu,
                &mut encoder,
                self.inner.alpha.as_ref(),
                &self.inner.target,
                out_texture,
                out_view,
                self.inner.target_format,
                (self.inner.wp, self.inner.hp),
                self.inner.config.scale,
                acquired.is_some(),
                hdr_encode,
                want_cpu_sink,
            );
            (draw_ms, alpha_ms, capture_batch, copied_to_target)
        };

        let submit_out = match submit_and_deliver_core(
            self.inner.rt.core_mut(),
            &self.inner.gpu,
            &mut self.inner.renderer,
            &self.inner.target,
            self.inner.alpha.as_ref(),
            #[cfg(not(target_arch = "wasm32"))]
            self.inner.gpu_timer.as_mut(),
            #[cfg(not(target_arch = "wasm32"))]
            recorded_gpu_timestamps,
            &mut self.inner.gpu_sink,
            &mut self.inner.frame_sink,
            &mut self.inner.frame_sink_used,
            &mut self.inner.sink_failed,
            &mut self.inner.sink_frame_index,
            &mut self.inner.reports,
            #[cfg(not(target_arch = "wasm32"))]
            &mut self.inner.target_has_readback_frame,
            #[cfg(not(target_arch = "wasm32"))]
            &mut self.inner.cached_raw_readback,
            SubmitArgs {
                encoder,
                acquired,
                capture_batch,
                copied_to_target,
                deliver_sinks,
                want_cpu_sink,
                #[cfg(not(target_arch = "wasm32"))]
                target_format: self.inner.target_format,
                #[cfg(not(target_arch = "wasm32"))]
                wp: self.inner.wp,
                #[cfg(not(target_arch = "wasm32"))]
                hp: self.inner.hp,
                #[cfg(not(target_arch = "wasm32"))]
                scale: self.inner.config.scale,
                #[cfg(not(target_arch = "wasm32"))]
                sink_index,
                #[cfg(not(target_arch = "wasm32"))]
                time_s,
                encode_start,
                upload_ms,
                merge_sampled_surfaces: !record,
            },
        ) {
            Ok(out) => out,
            Err(err) => {
                if err.fail_captures {
                    self.fail_pending_captures(err.batch, &err.message);
                }
                end_frame_attempt(&mut self.inner.reports, &mut frame_scope, saved_attempt);
                return Err(err.message);
            }
        };

        if let Some(scope) = frame_scope.as_mut() {
            scope.end();
        }
        Ok(finish_timings_core(
            self.inner.rt.core(),
            &self.inner.renderer,
            &self.inner.stage_acc,
            &mut self.inner.reports,
            &mut self.inner.prev_layer_allocations,
            &mut self.inner.frame_index,
            &mut self.inner.time_s,
            &mut self.inner.virtual_clock_s,
            &mut self.inner.rendered_any,
            &mut self.inner.last_timings,
            &mut self.inner.timings_history,
            self.inner.record_history,
            FinishTimingsArgs {
                saved_attempt,
                encoded_stamp: submit_out.encoded_stamp,
                frame_start,
                frame_index,
                time_s,
                dt,
                update_ms,
                upload_ms,
                draw_ms,
                alpha_ms,
                submit_ms: submit_out.submit_ms,
                encode_ms: submit_out.encode_ms,
                gpu_ms: submit_out.gpu_ms,
                has_comp,
                settle_passes,
                settled,
                record,
            },
        ))
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn deliver_shuttered_sinks(
        &mut self,
        time_s: f64,
    ) -> Result<(), String> {
        deliver_shuttered_sinks_core(
            self.inner.rt.srgb_blend(),
            &self.inner.gpu,
            &self.inner.renderer,
            &self.inner.target,
            self.inner.alpha.is_none(),
            self.inner.target_format,
            (self.inner.wp, self.inner.hp),
            &self.inner.config,
            &self.inner.shutter_accum,
            &mut self.inner.frame_sink,
            &mut self.inner.frame_sink_used,
            &mut self.inner.gpu_sink,
            &mut self.inner.sink_failed,
            &mut self.inner.sink_frame_index,
            time_s,
        )
    }
}

fn end_frame_attempt(
    reports: &mut crate::frame::encoded::FrameReports,
    frame_scope: &mut Option<FrameStageScope>,
    saved_attempt: Option<rune_present::timing::encoded::SavedAttempt>,
) {
    if let Some(scope) = frame_scope.as_mut() {
        scope.end();
    }
    if let Some(saved) = saved_attempt {
        reports.end_attempt(saved);
    }
}
