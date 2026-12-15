//! Advances and settles the runtime, then renders and records a headless frame.

use std::time::Duration;

use crate::frame::stage::{FrameStage, StageGuard};
use crate::tooling::headless::timings::{PassTimings, sanitize_ms};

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
        for update in self.shared.take_updates() {
            let _ = self.rt.update_if(update);
        }
    }

    fn run_settle_layout(&mut self) -> u32 {
        if self.config.settle_passes == 0 {
            return 0;
        }
        let (passes, _) = {
            let (core, mut driver) = self.rt.split_mut();
            core.settle_layout_passes(&mut driver, self.config.settle_passes)
        };
        passes as u32
    }

    fn step_runtime_and_settle(&mut self, dt: f64, is_first_frame: bool) -> (u32, bool) {
        self.drain_shared_updates();
        let _ = self.rt.frame(dt);
        {
            let (core, mut driver) = self.rt.split_mut();
            core.open_popup_headless(&mut driver);
        }
        let mut settle_passes = self.run_settle_layout();
        let mut settled = true;
        if let Some((timeout, _)) = self.settle_ready.as_ref() {
            let timeout = *timeout;
            let start = crate::time::now();
            let deadline = start.checked_add(timeout);
            loop {
                let is_ready = self.settle_ready.as_mut().is_none_or(|(_, pred)| pred(&self.rt.state));
                if is_ready { break; }
                if deadline.is_some_and(|d| crate::time::now() >= d) {
                    settled = false;
                    break;
                }
                let wait = deadline.map_or(SETTLE_POLL_STEP, |d| {
                    d.saturating_duration_since(crate::time::now()).min(SETTLE_POLL_STEP)
                });
                let _ = self.wake.wait_timeout(wait);
                self.drain_shared_updates();
                let ready_before = self.settle_ready.as_mut().is_none_or(|(_, pred)| pred(&self.rt.state));
                let _ = self.rt.frame(0.0);
                settle_passes = settle_passes.saturating_add(self.run_settle_layout());
                if ready_before { break; }
                let ready_after = self.settle_ready.as_mut().is_none_or(|(_, pred)| pred(&self.rt.state));
                if ready_after {
                    self.drain_shared_updates();
                    let _ = self.rt.frame(0.0);
                    settle_passes = settle_passes.saturating_add(self.run_settle_layout());
                    break;
                }
            }
        }
        if is_first_frame && let Some(mut on_ready) = self.on_ready.take() {
            let handle = crate::WindowHandle::new(&self.window_key);
            on_ready(&handle);
        }
        (settle_passes, settled)
    }

    #[inline]
    pub(in crate::tooling::headless) fn ensure_sinks_healthy(&self) -> Result<(), String> {
        ensure_sinks_healthy_core(self.sink_failed)
    }

    fn fail_pending_captures(
        &mut self,
        batch: Option<crate::frame::capture::GpuCaptureBatch>,
        reason: &str,
    ) {
        let (core, mut driver) = self.rt.split_mut();
        fail_pending_captures_core(core, &mut driver, batch, reason);
    }

    pub(in crate::tooling::headless) fn step_intermediate(
        &mut self,
        dt: f64,
        frame_index: u64,
        time_s: f64,
        is_first_frame: bool,
    ) -> Result<(), String> {
        self.ensure_sinks_healthy()?;
        if self.comp.is_some()
            || self.rt.core().has_pending_frame_captures()
            || self.rt.core().has_pending_after_presented()
        {
            self.shutter_accum.clear();
            drop(self.execute_rendered_frame_inner(dt, frame_index, time_s, is_first_frame, true, false)?);
            return Ok(());
        }
        let _ = self.step_runtime_and_settle(dt, is_first_frame);
        self.frame_index = frame_index;
        self.time_s = time_s;
        self.virtual_clock_s += dt;
        self.shutter_accum.clear();
        self.rendered_any = true;
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.target_has_readback_frame = false;
            self.cached_raw_readback = None;
        }
        Ok(())
    }

    #[inline]
    pub(in crate::tooling::headless) fn execute_rendered_frame(
        &mut self,
        dt: f64,
        frame_index: u64,
        time_s: f64,
        is_first_frame: bool,
    ) -> Result<PassTimings, String> {
        self.shutter_accum.clear();
        self.execute_rendered_frame_inner(dt, frame_index, time_s, is_first_frame, true, true)
    }

    pub(in crate::tooling::headless) fn execute_rendered_frame_inner(
        &mut self,
        dt: f64,
        frame_index: u64,
        time_s: f64,
        is_first_frame: bool,
        record: bool,
        deliver_sinks: bool,
    ) -> Result<PassTimings, String> {
        ensure_sinks_healthy_core(self.sink_failed)?;
        if self.gpu.is_lost() {
            return Err("GPU device was lost during headless stepping".into());
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.cached_raw_readback = None;
            self.target_has_readback_frame = false;
        }
        self.stage_acc.borrow_mut().reset();
        let frame_start = crate::time::now();
        let mut frame_scope = self.observability.enter_frame(&mut self.reports);
        let saved_attempt = frame_scope.saved_attempt();

        let (settle_passes, settled) = {
            let _runtime = StageGuard::enter(FrameStage::Runtime);
            self.step_runtime_and_settle(dt, is_first_frame)
        };
        let shutter_active = self.active_shutter().is_some();
        if let Err(err) = sync_blend_mode_core(
            self.rt.core_mut(),
            &self.gpu,
            &mut self.renderer,
            &mut self.target,
            &mut self.alpha,
            &mut self.target_format,
            &mut self.gpu_sink,
            self.frame_sink.is_some(),
            &mut self.sink_failed,
            self.config.pixel_format,
            shutter_active,
            self.wp,
            self.hp,
        ) {
            self.fail_pending_captures(None, &err);
            frame_scope.end();
            self.reports.end_attempt(saved_attempt);
            return Err(err);
        }
        let update_ms = sanitize_ms(frame_start.elapsed().as_secs_f64() * 1000.0);

        let upload_ms = upload_gpu_resources_core(
            &mut self.renderer,
            &self.gpu,
            self.rt.core_mut(),
            (self.wp, self.hp),
        );

        let hdr_encode = self.has_hdr_gpu_encode();
        let want_cpu_sink = deliver_sinks && self.frame_sink.is_some();
        let sink_index = self.sink_frame_index;
        let acquired = match acquire_gpu_sink_frame_core(
            deliver_sinks,
            want_cpu_sink,
            self.rt.core().has_pending_frame_captures(),
            self.rt.srgb_blend(),
            self.renderer.srgb_blend(),
            self.config.pixel_format,
            self.config.scale,
            (self.wp, self.hp),
            sink_index,
            time_s,
            &self.gpu,
            &mut self.gpu_sink,
            &mut self.sink_failed,
        ) {
            Ok(frame) => frame,
            Err(err) => {
                self.fail_pending_captures(None, &err);
                frame_scope.end();
                self.reports.end_attempt(saved_attempt);
                return Err(err);
            }
        };

        let encode_start = crate::time::now();
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        let has_comp = self.comp.is_some();
        let draw_start = crate::time::now();
        #[cfg(not(target_arch = "wasm32"))]
        let mut recorded_gpu_timestamps = false;
        let (draw_ms, alpha_ms, capture_batch, copied_to_target) = {
            let (out_texture, out_view) = match acquired.as_ref() {
                Some(gf) if !hdr_encode => (&gf.texture, &gf.view),
                _ => (self.target.texture(), &self.target.view),
            };
            let view = self.alpha.as_ref().map_or(out_view, |a| &a.view);
            if let Some(comp) = self.comp.as_deref_mut() {
                let _encode = StageGuard::enter(FrameStage::Encode);
                #[cfg(not(target_arch = "wasm32"))]
                let bracketed = self
                    .gpu_timer
                    .as_ref()
                    .is_some_and(|timer| timer.write_begin(&mut encoder));
                let _ = crate::frame::compositor::render(
                    Some(comp),
                    &mut self.rt,
                    crate::frame::compositor::CompositorArgs {
                        device: &self.gpu.device,
                        queue: &self.gpu.queue,
                        encoder: &mut encoder,
                        target: view,
                        format: self.target_format,
                        size: (self.wp, self.hp),
                        dt,
                        update_ms,
                        ui: &mut self.renderer,
                    },
                );
                #[cfg(not(target_arch = "wasm32"))]
                if bracketed && let Some(timer) = self.gpu_timer.as_ref() {
                    timer.write_end(&mut encoder);
                    recorded_gpu_timestamps = true;
                }
            } else {
                let did_ts = encode_default_ui_pass_core(
                    self.rt.core_mut(),
                    &self.gpu,
                    &mut self.renderer,
                    &mut encoder,
                    view,
                    (self.wp, self.hp),
                    #[cfg(not(target_arch = "wasm32"))]
                    self.gpu_timer.as_ref(),
                );
                #[cfg(not(target_arch = "wasm32"))]
                { recorded_gpu_timestamps = did_ts; }
                #[cfg(target_arch = "wasm32")]
                let _ = did_ts;
            }
            let draw_ms = sanitize_ms(draw_start.elapsed().as_secs_f64() * 1000.0);
            let (alpha_ms, capture_batch, copied_to_target) = post_draw_encode_core(
                self.rt.core_mut(),
                &self.gpu,
                &mut encoder,
                self.alpha.as_ref(),
                &self.target,
                out_texture,
                out_view,
                self.target_format,
                (self.wp, self.hp),
                self.config.scale,
                acquired.is_some(),
                hdr_encode,
                want_cpu_sink,
            );
            (draw_ms, alpha_ms, capture_batch, copied_to_target)
        };

        let submit_out = match submit_and_deliver_core(
            self.rt.core_mut(),
            &self.gpu,
            &mut self.renderer,
            &self.target,
            self.alpha.as_ref(),
            #[cfg(not(target_arch = "wasm32"))]
            self.gpu_timer.as_mut(),
            #[cfg(not(target_arch = "wasm32"))]
            recorded_gpu_timestamps,
            &mut self.gpu_sink,
            &mut self.frame_sink,
            &mut self.frame_sink_used,
            &mut self.sink_failed,
            &mut self.sink_frame_index,
            &mut self.reports,
            #[cfg(not(target_arch = "wasm32"))]
            &mut self.target_has_readback_frame,
            #[cfg(not(target_arch = "wasm32"))]
            &mut self.cached_raw_readback,
            SubmitArgs {
                encoder,
                acquired,
                capture_batch,
                copied_to_target,
                deliver_sinks,
                want_cpu_sink,
                #[cfg(not(target_arch = "wasm32"))]
                target_format: self.target_format,
                #[cfg(not(target_arch = "wasm32"))]
                wp: self.wp,
                #[cfg(not(target_arch = "wasm32"))]
                hp: self.hp,
                #[cfg(not(target_arch = "wasm32"))]
                scale: self.config.scale,
                #[cfg(not(target_arch = "wasm32"))]
                sink_index,
                #[cfg(not(target_arch = "wasm32"))]
                time_s,
                encode_start,
                upload_ms,
            },
        ) {
            Ok(out) => out,
            Err(err) => {
                if err.fail_captures {
                    self.fail_pending_captures(err.batch, &err.message);
                }
                frame_scope.end();
                self.reports.end_attempt(saved_attempt);
                return Err(err.message);
            }
        };

        frame_scope.end();
        Ok(finish_timings_core(
            self.rt.core(),
            &self.renderer,
            &self.stage_acc,
            &mut self.reports,
            &mut self.prev_layer_allocations,
            &mut self.frame_index,
            &mut self.time_s,
            &mut self.virtual_clock_s,
            &mut self.rendered_any,
            &mut self.last_timings,
            &mut self.timings_history,
            self.record_history,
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
    pub(in crate::tooling::headless) fn deliver_shuttered_sinks(
        &mut self,
        time_s: f64,
    ) -> Result<(), String> {
        deliver_shuttered_sinks_core(
            self.rt.srgb_blend(),
            &self.gpu,
            &self.renderer,
            &self.target,
            self.alpha.is_none(),
            self.target_format,
            (self.wp, self.hp),
            &self.config,
            &self.shutter_accum,
            &mut self.frame_sink,
            &mut self.frame_sink_used,
            &mut self.gpu_sink,
            &mut self.sink_failed,
            &mut self.sink_frame_index,
            time_s,
        )
    }
}
