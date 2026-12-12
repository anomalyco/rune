//! Advances and settles the runtime, then renders and records a headless frame.

use std::time::Duration;

use crate::frame::host_step::prepare_gpu_resources;
use crate::frame::stage::{FrameStage, StageGuard};
use crate::render::surface_alpha::AlphaSurface;
use crate::render::{OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen};
use crate::tooling::headless::rgba::HeadlessPixelFormat;
#[cfg(not(target_arch = "wasm32"))]
use crate::tooling::headless::timings::GpuTimer;
use crate::tooling::headless::timings::{PassTimings, RenderPassTiming, sanitize_ms};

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
            let handle = crate::WindowHandle::new("main");
            on_ready(&handle);
        }
        (settle_passes, settled)
    }

    pub(in crate::tooling::headless) fn step_intermediate(&mut self, dt: f64, frame_index: u64, time_s: f64, is_first_frame: bool) -> Result<(), String> {
        if self.comp.is_some()
            || self.rt.core().has_pending_frame_captures()
            || self.rt.core().has_pending_after_presented()
        {
            drop(self.execute_rendered_frame(dt, frame_index, time_s, is_first_frame)?);
            return Ok(());
        }
        let _ = self.step_runtime_and_settle(dt, is_first_frame);
        self.frame_index = frame_index;
        self.time_s = time_s;
        self.virtual_clock_s += dt;
        self.shutter_accum.clear();
        self.rendered_any = true;
        #[cfg(not(target_arch = "wasm32"))]
        { self.cached_raw_readback = None; }
        Ok(())
    }

    fn sync_blend_mode_if_needed(&mut self) {
        if self.config.pixel_format == HeadlessPixelFormat::LinearRgba16F {
            return;
        }
        let rt_srgb = self.rt.srgb_blend();
        if self.renderer.srgb_blend() == rt_srgb {
            return;
        }
        let new_format = if rt_srgb { OFFSCREEN_FORMAT } else { OFFSCREEN_FORMAT_LINEAR };
        if self.target_format != new_format {
            self.target_format = new_format;
            crate::window::rebuild_renderer_core(&self.gpu.device, &mut self.renderer, new_format, self.rt.core_mut());
            self.target = Offscreen::with_format(&self.gpu.device, self.wp, self.hp, new_format);
            if self.alpha.is_some() {
                self.alpha = Some(AlphaSurface::new(&self.gpu.device, new_format, (self.wp, self.hp)));
            }
        }
        self.renderer.set_srgb_blend(rt_srgb);
    }

    pub(in crate::tooling::headless) fn execute_rendered_frame(&mut self, dt: f64, frame_index: u64, time_s: f64, is_first_frame: bool) -> Result<PassTimings, String> {
        self.shutter_accum.clear();
        self.execute_rendered_frame_inner(dt, frame_index, time_s, is_first_frame, true)
    }

    pub(in crate::tooling::headless) fn execute_rendered_frame_inner(&mut self, dt: f64, frame_index: u64, time_s: f64, is_first_frame: bool, record: bool) -> Result<PassTimings, String> {
        if self.gpu.is_lost() {
            return Err("GPU device was lost during headless stepping".into());
        }
        #[cfg(not(target_arch = "wasm32"))]
        { self.cached_raw_readback = None; }
        self.stage_acc.borrow_mut().reset();
        let frame_start = crate::time::now();
        let mut frame_scope = self.observability.enter_frame(&mut self.reports);
        let saved_attempt = frame_scope.saved_attempt();

        let (settle_passes, settled) = {
            let _runtime = StageGuard::enter(FrameStage::Runtime);
            self.step_runtime_and_settle(dt, is_first_frame)
        };
        self.sync_blend_mode_if_needed();
        let update_ms = sanitize_ms(frame_start.elapsed().as_secs_f64() * 1000.0);

        let upload_start = crate::time::now();
        {
            let _upload = StageGuard::enter(FrameStage::Upload);
            prepare_gpu_resources(&mut self.renderer, &self.gpu, self.rt.core_mut(), (self.wp, self.hp), false);
            self.renderer.set_sync_element_shaders(true);
        }
        let upload_ms = sanitize_ms(upload_start.elapsed().as_secs_f64() * 1000.0);

        let encode_start = crate::time::now();
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        let out_view = &self.target.view;
        let view = self.alpha.as_ref().map_or(out_view, |a| &a.view);
        let has_comp = self.comp.is_some();
        let draw_start = crate::time::now();
        #[cfg(not(target_arch = "wasm32"))]
        let mut recorded_gpu_timestamps = false;
        {
            let _encode = StageGuard::enter(FrameStage::Encode);
            if let Some(comp) = self.comp.as_deref_mut() {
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
            let src_texture = self.alpha.as_ref().map_or(self.target.texture(), AlphaSurface::texture);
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

        self.target.copy(&mut encoder);
        #[cfg(not(target_arch = "wasm32"))]
        if recorded_gpu_timestamps && let Some(timer) = self.gpu_timer.as_ref() {
            timer.resolve_into(&mut encoder);
        }

        let submit_start = crate::time::now();
        {
            let _submit = StageGuard::enter(FrameStage::Submit);
            let _ = self.renderer.submit(&self.gpu.queue, encoder);
        }
        let submit_ms = sanitize_ms(submit_start.elapsed().as_secs_f64() * 1000.0);
        let encode_ms = sanitize_ms(upload_ms + encode_start.elapsed().as_secs_f64() * 1000.0);
        let encoded_stamp = self.reports.stamp();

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

        #[cfg(not(target_arch = "wasm32"))]
        let gpu_ms = if recorded_gpu_timestamps {
            self.gpu_timer.as_ref().and_then(|timer| timer.read_ms(&self.gpu.device))
        } else {
            None
        };
        #[cfg(target_arch = "wasm32")]
        let gpu_ms: Option<f64> = None;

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
}
