//! Advances and settles the runtime, then renders and records a headless frame.

use std::time::Duration;

use crate::frame::host_step::prepare_gpu_resources;
use crate::frame::stage::{FrameStage, StageGuard};
use crate::render::surface_alpha::AlphaSurface;
#[cfg(not(target_arch = "wasm32"))]
use crate::tooling::headless::timings::GpuTimer;
use crate::tooling::headless::timings::{PassTimings, RenderPassTiming, sanitize_ms};
#[cfg(not(target_arch = "wasm32"))]
use crate::tooling::record::decode_readback_to_srgb_rgba8;

use super::HeadlessStepper;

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

    pub(in crate::tooling::headless) fn ensure_sinks_healthy(&self) -> Result<(), String> {
        if self.sink_failed {
            return Err("headless stepper sink previously failed; further stepping is aborted".into());
        }
        Ok(())
    }

    fn fail_pending_captures(
        &mut self,
        batch: Option<crate::frame::capture::GpuCaptureBatch>,
        reason: &str,
    ) {
        let err = crate::frame::capture::CaptureError::Failed(reason.to_owned());
        if let Some(batch) = batch {
            batch.fail(err.clone(), &mut |id, res| {
                self.rt.core_mut().answer_frame_capture(id, res);
            });
        }
        let (core, mut driver) = self.rt.split_mut();
        core.cancel_frame_captures(&mut driver, err);
        core.cancel_after_presented(&mut driver);
    }

    pub(in crate::tooling::headless) fn step_intermediate(&mut self, dt: f64, frame_index: u64, time_s: f64, is_first_frame: bool) -> Result<(), String> {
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

    fn sync_blend_mode_if_needed(&mut self) -> Result<(), String> {
        let plan = self.capture_plan();
        self.rt.set_srgb_blend(plan.srgb_blend);
        if self.target_format == plan.render_format && self.renderer.srgb_blend() == plan.srgb_blend {
            return Ok(());
        }
        if let Some(driver) = self.gpu_sink.as_mut()
            && let Err(err) = driver.finish_in_flight(&self.gpu.device)
        {
            self.sink_failed = true;
            return Err(err);
        }
        if self.target_format != plan.render_format {
            self.target_format = plan.render_format;
            crate::window::rebuild_renderer_core(&self.gpu.device, &mut self.renderer, plan.render_format, self.rt.core_mut());
            self.target = self.make_target(self.wp, self.hp);
            if self.alpha.is_some() {
                self.alpha = Some(AlphaSurface::new(&self.gpu.device, plan.render_format, (self.wp, self.hp)));
            }
        }
        self.renderer.set_srgb_blend(plan.srgb_blend);
        Ok(())
    }

    pub(in crate::tooling::headless) fn execute_rendered_frame(&mut self, dt: f64, frame_index: u64, time_s: f64, is_first_frame: bool) -> Result<PassTimings, String> {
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
        self.ensure_sinks_healthy()?;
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
        if let Err(err) = self.sync_blend_mode_if_needed() {
            self.fail_pending_captures(None, &err);
            frame_scope.end();
            self.reports.end_attempt(saved_attempt);
            return Err(err);
        }
        let update_ms = sanitize_ms(frame_start.elapsed().as_secs_f64() * 1000.0);

        let upload_start = crate::time::now();
        {
            let _upload = StageGuard::enter(FrameStage::Upload);
            prepare_gpu_resources(&mut self.renderer, &self.gpu, self.rt.core_mut(), (self.wp, self.hp), false);
            self.renderer.set_sync_element_shaders(true);
        }
        let upload_ms = sanitize_ms(upload_start.elapsed().as_secs_f64() * 1000.0);

        let hdr_encode = self.has_hdr_gpu_encode();
        let want_cpu_sink = deliver_sinks && self.frame_sink.is_some();
        let has_pending_captures = self.rt.core().has_pending_frame_captures();
        let sink_index = self.sink_frame_index;
        let acquired = if deliver_sinks && self.gpu_sink.is_some() {
            let encode = self.gpu_encode();
            let plan = self.capture_plan();
            let srgb_blend = self.renderer.srgb_blend();
            let mut required_usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
            if !hdr_encode && (want_cpu_sink || has_pending_captures) {
                required_usage |= wgpu::TextureUsages::COPY_SRC;
            }
            let request = crate::tooling::GpuFrameRequest {
                width: self.wp,
                height: self.hp,
                scale: self.config.scale,
                index: sink_index,
                time_s,
                format: plan.sink_format,
                color: encode.color_info(plan.sink_format, srgb_blend),
                required_usage,
            };
            match self
                .gpu_sink
                .as_mut()
                .expect("checked gpu_sink.is_some()")
                .acquire(&self.gpu.device, request)
            {
                Ok(frame) => Some(frame),
                Err(err) => {
                    self.sink_failed = true;
                    self.fail_pending_captures(None, &err);
                    frame_scope.end();
                    self.reports.end_attempt(saved_attempt);
                    return Err(err);
                }
            }
        } else {
            None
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
            {
                let _encode = StageGuard::enter(FrameStage::Encode);
                if let Some(comp) = self.comp.as_deref_mut() {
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
                    let rt_core = self.rt.core_mut();
                    let clear = rt_core.clear_color_for([self.wp as f32, self.hp as f32]);
                    self.renderer.set_fade_stops(rt_core.fade_stops());
                    self.renderer.set_element_shaders(rt_core.element_shaders());
                    self.renderer.set_layer_masks(rt_core.layer_masks());
                    self.renderer.set_layer_motion_blurs(rt_core.layer_motion_blurs());
                    self.renderer.set_layer_drop_shadows(rt_core.layer_drop_shadows());
                    self.renderer.set_presence_blur_cohort(rt_core.presence_blur_cohort());
                    self.renderer.set_backdrop_filters(rt_core.backdrop_filters());
                    self.renderer.prepare_ui(
                        &self.gpu.device,
                        &self.gpu.queue,
                        &mut rt_core.text.atlas,
                        &rt_core.instances,
                        (self.wp, self.hp),
                    );
                    #[cfg(not(target_arch = "wasm32"))]
                    let timestamps = self.gpu_timer.as_ref().map(GpuTimer::pass_writes);
                    #[cfg(target_arch = "wasm32")]
                    let timestamps = None;
                    #[cfg(not(target_arch = "wasm32"))]
                    { recorded_gpu_timestamps = timestamps.is_some(); }
                    self.renderer.draw_timed(&mut encoder, view, clear, timestamps);
                }
            }
            let draw_ms = sanitize_ms(draw_start.elapsed().as_secs_f64() * 1000.0);

            let alpha_ms = self.alpha.as_ref().map(|alpha| {
                let alpha_start = crate::time::now();
                alpha.draw(&mut encoder, out_view);
                sanitize_ms(alpha_start.elapsed().as_secs_f64() * 1000.0)
            });

            let captures = self.rt.core_mut().take_frame_captures();
            let capture_batch = if !captures.is_empty() {
                let src_texture = self.alpha.as_ref().map_or(out_texture, AlphaSurface::texture);
                let can_copy = src_texture.usage().contains(wgpu::TextureUsages::COPY_SRC);
                crate::frame::capture::encode_gpu_captures(
                    &self.gpu.device,
                    &mut encoder,
                    src_texture,
                    can_copy,
                    self.target_format,
                    self.rt.srgb_blend(),
                    (self.wp, self.hp),
                    self.config.scale,
                    captures,
                    &mut |id, res| self.rt.core_mut().answer_frame_capture(id, res),
                )
            } else {
                None
            };

            let copied_to_target = if acquired.is_some() && !hdr_encode {
                if want_cpu_sink {
                    encoder.copy_texture_to_texture(
                        out_texture.as_image_copy(),
                        self.target.texture().as_image_copy(),
                        wgpu::Extent3d { width: self.wp, height: self.hp, depth_or_array_layers: 1 },
                    );
                    self.target.copy(&mut encoder);
                    self.target.has_readback()
                } else {
                    false
                }
            } else {
                self.target.copy(&mut encoder);
                self.target.has_readback()
            };
            (draw_ms, alpha_ms, capture_batch, copied_to_target)
        };

        #[cfg(not(target_arch = "wasm32"))]
        if recorded_gpu_timestamps && let Some(timer) = self.gpu_timer.as_ref() {
            timer.resolve_into(&mut encoder);
        }

        if let (Some(gf), Some(driver)) = (acquired.as_ref(), self.gpu_sink.as_mut()) {
            driver.encode_hdr_frame(&self.gpu.device, &self.gpu.queue, &mut encoder, &self.target.view, gf);
            if let Err(err) = driver.before_submit(&mut encoder, &gf.request) {
                self.sink_failed = true;
                self.fail_pending_captures(capture_batch, &err);
                frame_scope.end();
                self.reports.end_attempt(saved_attempt);
                return Err(err);
            }
        }

        let submit_start = crate::time::now();
        {
            let _submit = StageGuard::enter(FrameStage::Submit);
            let _ = self.renderer.submit(&self.gpu.queue, encoder);
        }
        let submit_ms = sanitize_ms(submit_start.elapsed().as_secs_f64() * 1000.0);
        let encode_ms = sanitize_ms(upload_ms + encode_start.elapsed().as_secs_f64() * 1000.0);
        let encoded_stamp = self.reports.stamp();

        let gpu_sink_err = if let Some(gf) = acquired
            && let Some(driver) = self.gpu_sink.as_mut()
        {
            driver.submitted(&self.gpu.queue, gf);
            driver.finish_in_flight(&self.gpu.device).err()
        } else {
            None
        };

        if let Some(batch) = capture_batch {
            for (id, res) in batch.finish_blocking(&self.gpu.device) {
                self.rt.core_mut().answer_frame_capture(id, res);
            }
        }
        {
            let rt_core = self.rt.core_mut();
            for id in rt_core.take_after_presented() {
                rt_core.answer_after_presented(id, crate::PresentedOutcome::Presented(None));
            }
        }
        if let Some(err) = gpu_sink_err {
            self.sink_failed = true;
            self.fail_pending_captures(None, &err);
            frame_scope.end();
            self.reports.end_attempt(saved_attempt);
            return Err(err);
        }

        #[cfg(not(target_arch = "wasm32"))]
        let gpu_ms = if recorded_gpu_timestamps {
            self.gpu_timer.as_mut().and_then(|timer| timer.read_ms(&self.gpu.device))
        } else {
            None
        };
        #[cfg(target_arch = "wasm32")]
        let gpu_ms: Option<f64> = None;

        #[cfg(not(target_arch = "wasm32"))]
        { self.target_has_readback_frame = copied_to_target; }
        #[cfg(target_arch = "wasm32")]
        let _ = copied_to_target;
        if want_cpu_sink {
            #[cfg(target_arch = "wasm32")]
            {
                self.sink_failed = true;
                frame_scope.end();
                self.reports.end_attempt(saved_attempt);
                return Err("blocking GPU readback is unsupported on web".into());
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                let raw = self.target.read(&self.gpu.device);
                let rgba = decode_readback_to_srgb_rgba8(
                    raw.clone(),
                    self.target_format,
                    self.alpha.is_none(),
                );
                self.cached_raw_readback = Some(raw);
                let captured = crate::tooling::CapturedFrame {
                    width: self.wp,
                    height: self.hp,
                    scale: self.config.scale,
                    index: sink_index,
                    time_s,
                    rgba,
                };
                if let Some(sink) = self.frame_sink.as_mut()
                    && let Err(err) = sink.frame(captured)
                {
                    self.sink_failed = true;
                    self.fail_pending_captures(None, &err);
                    frame_scope.end();
                    self.reports.end_attempt(saved_attempt);
                    return Err(err);
                }
                self.frame_sink_used = true;
            }
        }
        if deliver_sinks && (self.gpu_sink.is_some() || self.frame_sink.is_some()) {
            self.sink_frame_index += 1;
        }

        frame_scope.end();
        let cache_counts = self.rt.core().cache_counts();
        self.reports.set_cache_counts(cache_counts);
        let _ = self.reports.drawn(encoded_stamp, None, frame_start, update_ms);
        self.reports.end_attempt(saved_attempt);

        let (layout_ms, paint_ms) = {
            let acc = self.stage_acc.borrow();
            (acc.layout_ms(), acc.paint_ms())
        };
        let layer_stats = self.renderer.layer_stats();
        let layer_allocations = layer_stats.allocations.saturating_sub(self.prev_layer_allocations);
        self.prev_layer_allocations = layer_stats.allocations;

        let extra_passes = u32::try_from(layer_stats.extra_passes).unwrap_or(u32::MAX);
        let mut passes = Vec::with_capacity(4);
        passes.push(RenderPassTiming::new("upload", upload_ms, None, 0));
        passes.push(RenderPassTiming::new(
            if has_comp { "compositor" } else { "frame" },
            draw_ms,
            gpu_ms,
            1u32.saturating_add(extra_passes),
        ));
        if let Some(alpha_ms) = alpha_ms {
            passes.push(RenderPassTiming::new("alpha", alpha_ms, None, 1));
        }
        passes.push(RenderPassTiming::new("submit", submit_ms, None, 0));

        let timings = PassTimings {
            frame_index,
            time_s,
            update_ms,
            layout_ms,
            paint_ms,
            encode_ms,
            gpu_ms,
            instance_count: u32::try_from(self.rt.core().instances.len()).unwrap_or(u32::MAX),
            extra_passes,
            layer_targets: u32::try_from(layer_stats.targets).unwrap_or(u32::MAX),
            layer_bytes: layer_stats.bytes,
            layer_allocations,
            cache_hits: cache_counts.memo_hits.saturating_add(cache_counts.paint_hits),
            cache_misses: cache_counts.memo_misses.saturating_add(cache_counts.paint_misses),
            cache_counts,
            settle_passes,
            settled,
            passes,
        };

        if record {
            self.frame_index = frame_index;
            self.time_s = time_s;
            self.virtual_clock_s += dt;
            self.rendered_any = true;
            self.last_timings = Some(timings.clone());
            if self.record_history {
                self.timings_history.push(timings.clone());
            }
        }
        Ok(timings)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::tooling::headless) fn deliver_shuttered_sinks(
        &mut self,
        time_s: f64,
    ) -> Result<(), String> {
        self.ensure_sinks_healthy()?;
        if self.frame_sink.is_none() && self.gpu_sink.is_none() {
            return Ok(());
        }
        let sink_index = self.sink_frame_index;
        if self.frame_sink.is_some() {
            let captured = crate::tooling::CapturedFrame {
                width: self.wp,
                height: self.hp,
                scale: self.config.scale,
                index: sink_index,
                time_s,
                rgba: self.shutter_accum.resolve_srgb_rgba8(),
            };
            if let Some(sink) = self.frame_sink.as_mut()
                && let Err(err) = sink.frame(captured)
            {
                self.sink_failed = true;
                return Err(err);
            }
            self.frame_sink_used = true;
        }
        if self.gpu_sink.is_some() {
            let hdr_encode = self.has_hdr_gpu_encode();
            let encode = self.gpu_encode();
            let plan = self.capture_plan();
            let srgb_blend = self.renderer.srgb_blend();
            let required_usage = if hdr_encode {
                wgpu::TextureUsages::RENDER_ATTACHMENT
            } else {
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_DST
            };
            let request = crate::tooling::GpuFrameRequest {
                width: self.wp,
                height: self.hp,
                scale: self.config.scale,
                index: sink_index,
                time_s,
                format: plan.sink_format,
                color: encode.color_info(plan.sink_format, srgb_blend),
                required_usage,
            };
            let acquired = match self
                .gpu_sink
                .as_mut()
                .expect("checked gpu_sink.is_some()")
                .acquire(&self.gpu.device, request)
            {
                Ok(frame) => frame,
                Err(err) => {
                    self.sink_failed = true;
                    return Err(err);
                }
            };
            let bytes = self.shutter_accum.resolve_target_bytes(
                self.target_format,
                self.alpha.is_none(),
                srgb_blend,
            );
            let bpp = self.target_format.block_copy_size(None).unwrap_or(4);
            let upload_dst = if hdr_encode { self.target.texture() } else { &acquired.texture };
            self.gpu.queue.write_texture(
                upload_dst.as_image_copy(),
                &bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.wp * bpp),
                    rows_per_image: None,
                },
                wgpu::Extent3d { width: self.wp, height: self.hp, depth_or_array_layers: 1 },
            );
            let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
            if let Some(driver) = self.gpu_sink.as_mut() {
                driver.encode_hdr_frame(
                    &self.gpu.device,
                    &self.gpu.queue,
                    &mut encoder,
                    &self.target.view,
                    &acquired,
                );
                if let Err(err) = driver.before_submit(&mut encoder, &acquired.request) {
                    self.sink_failed = true;
                    return Err(err);
                }
            }
            drop(self.gpu.queue.submit([encoder.finish()]));
            if let Some(driver) = self.gpu_sink.as_mut() {
                driver.submitted(&self.gpu.queue, acquired);
                if let Err(err) = driver.finish_in_flight(&self.gpu.device) {
                    self.sink_failed = true;
                    return Err(err);
                }
            }
        }
        self.sink_frame_index += 1;
        Ok(())
    }
}
