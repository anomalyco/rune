//! Per-frame drawing of one stacked Android page onto the shared [`AndroidSurface`]: swapchain
//! acquisition, damage preparation, rendering, and inline or `PresentWorker` submit and present.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::compose::{Compositor, Frame};
use crate::frame::clock::FrameClock;
use crate::frame::host_step::{self, Acquire, StepInfo};
use crate::platform::embed::EmbedFrame;
use crate::platform::embed_frame::{self, EmbedDamage, EmbedDamageTarget, EmbedSurface, EmbedSurfaceHealth};
use crate::render::Renderer;
use crate::runtime::{AppDriver, Runtime, RuntimeCore};
use crate::time::Instant;
use crate::window::{Missed, Presented, PresentedSurface};

use super::{
    AcquireOutcome, AndroidSurface, acquire_guarded, android_frame_is_unchanged,
    can_offload_surface_present, can_skip_unchanged_before_acquire,
};

struct PreparedPageFrame {
    frame: wgpu::SurfaceTexture,
    target: wgpu::TextureView,
    encoder: rune_render::draw::TrackedEncoder,
    size: (u32, u32),
    format: wgpu::TextureFormat,
    capture: Option<crate::frame::capture::GpuCaptureBatch>,
    #[cfg(feature = "media")]
    pre_surface_revs: Vec<u64>,
}

impl AndroidSurface {
    /// Draws one stacked Android page onto this shared swapchain.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_page<S: 'static>(
        &mut self,
        renderer: &mut Renderer,
        damage: &mut EmbedDamage,
        clock: &mut FrameClock,
        compositor: &mut Option<Box<dyn Compositor<S>>>,
        rt: &mut Runtime<S>,
        target: Option<Instant>,
        capture_sink: crate::frame::capture::ReplySink,
    ) -> EmbedFrame {
        self.last_wait_present_nanos = 0;
        self.last_frame_skipped_unchanged = false;
        self.last_armed_gpu_seq = None;
        self.completed_gpu_len = 0;
        let mut draw = PageDraw { surface: self, renderer, damage, clock, compositor, rt, capture_sink };
        embed_frame::run_embed_frame_at(&mut draw, target).into()
    }

    fn acquire(&mut self) -> Acquire<wgpu::SurfaceTexture> {
        self.wait_present();
        if self.gpu.is_lost() {
            return Acquire::Missed(Missed::Unconfigured);
        }
        let Some(attached) = &self.surface else {
            return Acquire::Missed(Missed::Unconfigured);
        };
        if attached.config.width == 0 || attached.config.height == 0 {
            return Acquire::Missed(Missed::Occluded);
        }
        let gpu = &self.gpu;
        acquire_guarded(
            || gpu.is_lost(),
            true,
            || match attached.surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => {
                    AcquireOutcome::Ready(f)
                }
                wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                    AcquireOutcome::OutdatedOrLost
                }
                _ => AcquireOutcome::Other,
            },
            || crate::window::configure(&attached.surface, gpu, &attached.config),
        )
    }

    fn reblend(&mut self, renderer: &mut Renderer, rt: &mut RuntimeCore) -> bool {
        self.wait_present();
        let Some(attached) = &mut self.surface else {
            return false;
        };
        let mut depth = rt.wide_color_depth();
        let ok = crate::window::reblend_core(&attached.surface, &self.gpu, &mut attached.config, renderer, &mut self.alpha, rt, &mut depth, None);
        if ok {
            self.surface_srgb_blend = rt.srgb_blend();
            Presented::invalidate(&mut self.presented);
        }
        ok
    }

    /// Drains queued runtime `Tx::prewarm_shader` / `Tx::prewarm_shaders` requests from `rt`,
    /// merges them into the renderer (and optional page-persisted list), schedules off-thread
    /// compiles on the shared device cache, and watches status notifications.
    pub(crate) fn apply_prewarm_shaders(
        &self,
        renderer: &mut Renderer,
        rt: &mut RuntimeCore,
        persisted: Option<&mut Vec<crate::ShaderSpec>>,
    ) {
        let prewarm = rt.take_prewarm_shaders();
        if prewarm.is_empty() {
            return;
        }
        renderer.set_frame_wake(rt.live_wake());
        if let Some(list) = persisted {
            if rune_render::element_shader::merge_prewarm_specs(list, prewarm.iter().cloned()) {
                renderer.set_prewarm_shaders(list.iter().cloned());
            }
        } else {
            let mut merged = renderer.prewarm_shaders().to_vec();
            if rune_render::element_shader::merge_prewarm_specs(
                &mut merged,
                prewarm.iter().cloned(),
            ) {
                renderer.set_prewarm_shaders(merged);
            }
        }
        for spec in &prewarm {
            renderer.prewarm_shader(&self.gpu.device, spec);
        }
        host_step::watch_element_shaders(renderer, &self.gpu, rt);
    }

    fn prepare_draw(
        &mut self,
        renderer: &mut Renderer,
        damage: &mut EmbedDamage,
        rt: &mut RuntimeCore,
        frame: wgpu::SurfaceTexture,
        has_compositor: bool,
    ) -> PreparedPageFrame {
        let (target_format, target, size, dmg_target) = {
            let attached = self.surface.as_ref().expect("surface attached when drawable was acquired");
            let target_format = crate::window::blend_target(attached.config.format, rt.srgb_blend());
            let target = frame.texture.create_view(&wgpu::TextureViewDescriptor {
                format: (target_format != attached.config.format).then_some(target_format),
                ..Default::default()
            });
            let size = (attached.config.width, attached.config.height);
            let dmg_target = EmbedDamageTarget::for_surface(
                &attached.surface,
                &attached.config,
                has_compositor,
                self.alpha.is_some(),
            );
            (target_format, target, size, dmg_target)
        };
        if self.wants_gpu_timing
            && !has_compositor
            && self.alpha.is_none()
            && !self.gpu.is_lost()
            && self.gpu.device.features().contains(wgpu::Features::TIMESTAMP_QUERY)
        {
            // Complete any deferred offloaded GPU timestamp slot now that `wait_present()` ran
            // before `acquire()`, harvest ready durations non-blockingly, and arm this frame.
            renderer.finish_gpu_timer_submit(&self.gpu.queue);
            let mode = if renderer.gpu_timer_has_idle_slot() {
                rune_render::gpu_timer::TimerPollMode::HarvestSignalsOnly
            } else {
                rune_render::gpu_timer::TimerPollMode::PollDevice
            };
            let completed = renderer.poll_gpu_timer_with_mode(
                &self.gpu.device,
                &self.gpu.queue,
                self.gpu.is_lost(),
                mode,
            );
            for sample in completed.iter() {
                if self.completed_gpu_len < self.completed_gpu_samples.len() {
                    let gpu_ns = u64::from(sample.gpu_us).saturating_mul(1_000);
                    self.completed_gpu_samples[self.completed_gpu_len] = (sample.frame_seq, gpu_ns);
                    self.completed_gpu_len += 1;
                }
            }
            let seq = self.gpu_timer_seq;
            self.gpu_timer_seq = seq.wrapping_add(1);
            if renderer.begin_gpu_timer(&self.gpu.device, &self.gpu.queue, seq, false) {
                self.last_armed_gpu_seq = Some(seq);
            }
        }
        #[cfg(feature = "media")]
        let mut pre_surface_revs = Vec::new();
        #[cfg(feature = "media")]
        Presented::capture_surface_revisions(rt, &mut pre_surface_revs);
        self.apply_prewarm_shaders(renderer, rt, None);
        damage.prepare(renderer, &self.gpu, rt, dmg_target);
        let encoder = renderer.core.track_command_encoder(host_step::create_frame_encoder(&self.gpu));
        PreparedPageFrame {
            frame,
            target,
            encoder,
            size,
            format: target_format,
            capture: None,
            #[cfg(feature = "media")]
            pre_surface_revs,
        }
    }

    fn submit_and_present(
        &mut self,
        renderer: &mut Renderer,
        prepared: PreparedPageFrame,
        capture_sink: crate::frame::capture::ReplySink,
    ) -> Instant {
        let offload = prepared.capture.is_none()
            && can_offload_surface_present(
                if self.is_vulkan { wgpu::Backend::Vulkan } else { wgpu::Backend::Noop },
                renderer.submits_plainly(),
                self.gpu.is_lost(),
                self.surface_presented,
            );
        if offload && self.present.is_none() {
            self.present = crate::frame::present_worker::PresentWorker::spawn();
        }
        if offload && let Some(worker) = &mut self.present {
            let mut encoder = prepared.encoder;
            renderer.before_submit(&mut encoder);
            let submit_pins = renderer.note_plain_submit();
            let queue = self.gpu.queue.clone();
            let frame = prepared.frame;
            let submit_nanos = Arc::clone(&self.last_submit_nanos);
            worker.run(move || {
                let t0 = crate::time::now();
                encoder.submit_on(&queue);
                drop(submit_pins);
                submit_nanos.store(t0.elapsed().as_nanos().min(u64::MAX as u128) as u64, Ordering::Release);
                queue.present(frame);
            });
        } else {
            self.last_submit_nanos.store(0, Ordering::Release);
            renderer.core.submit_tracked(&self.gpu.queue, prepared.encoder);
            renderer.finish_gpu_timer_submit(&self.gpu.queue);
            if let Some(batch) = prepared.capture {
                batch.spawn_native(Arc::clone(&self.gpu), capture_sink);
            }
            self.gpu.queue.present(prepared.frame);
        }
        crate::render::gpu_events::presented();
        if !self.gpu.is_lost() {
            self.has_presented = true;
            self.surface_presented = true;
            renderer.warm_effects(&self.gpu.device);
            crate::render::flush_pipeline_cache_async(&self.gpu.device);
        }
        crate::time::now()
    }
}

struct PageDraw<'a, S: 'static> {
    surface: &'a mut AndroidSurface,
    renderer: &'a mut Renderer,
    damage: &'a mut EmbedDamage,
    clock: &'a mut FrameClock,
    compositor: &'a mut Option<Box<dyn Compositor<S>>>,
    rt: &'a mut Runtime<S>,
    capture_sink: crate::frame::capture::ReplySink,
}

impl<S: 'static> EmbedSurface for PageDraw<'_, S> {
    type Drawable = wgpu::SurfaceTexture;
    type Prepared = PreparedPageFrame;

    fn suspended(&self) -> bool { self.surface.suspended || self.surface.surface.is_none() }
    fn steps_before_acquire(&self) -> bool { self.surface.surface_presented }
    fn skips_unchanged_before_acquire(&self) -> bool {
        can_skip_unchanged_before_acquire(
            self.surface.surface_presented,
            self.compositor.is_some(),
            self.surface.gpu.is_lost(),
        )
    }
    fn is_unchanged(&mut self, info: &StepInfo) -> bool {
        let shader_statuses_changed = host_step::flush_element_shader_statuses(
            self.renderer,
            &self.surface.gpu,
            self.rt.core_mut(),
        );
        let async_pipelines_pending = self.renderer.async_pipelines_pending();
        let unchanged = match &self.surface.surface {
            Some(attached) => {
                let ps = PresentedSurface {
                    swap: crate::window::surface_generation(&attached.surface),
                    has_alpha: self.surface.alpha.is_some(),
                    corners: 0.0,
                };
                android_frame_is_unchanged(
                    self.surface.surface_presented,
                    self.compositor.is_some(),
                    self.surface.gpu.is_lost(),
                    info.animating,
                    async_pipelines_pending,
                    shader_statuses_changed,
                    self.surface.presented.as_ref(),
                    self.rt.core(),
                    &attached.config,
                    ps,
                )
            }
            None => false,
        };
        if unchanged {
            self.surface.last_frame_skipped_unchanged = true;
        }
        unchanged
    }
    fn surface_health_mut(&mut self) -> &mut EmbedSurfaceHealth { &mut self.surface.surface_health }
    fn renderer_srgb_blend(&self) -> bool {
        let want = self.rt.core().srgb_blend();
        if self.renderer.srgb_blend() == want && self.surface.surface_srgb_blend == want {
            want
        } else {
            !want
        }
    }
    fn rt_srgb_blend(&self) -> bool { self.rt.core().srgb_blend() }
    fn reblend(&mut self) -> bool {
        let ok = self.surface.reblend(self.renderer, self.rt.core_mut());
        if ok { self.damage.reset(); }
        ok
    }
    fn acquire(&mut self) -> Acquire<wgpu::SurfaceTexture> { self.surface.acquire() }
    fn prepare(&mut self, drawable: wgpu::SurfaceTexture) -> PreparedPageFrame {
        self.surface.prepare_draw(self.renderer, self.damage, self.rt.core_mut(), drawable, self.compositor.is_some())
    }
    fn compositor_animating(&self) -> bool { self.compositor.as_ref().is_some_and(|c| c.animating()) || self.rt.core().frame.compositor_redraw_requested() }

    fn render(&mut self, prepared: &mut PreparedPageFrame, dt: f64, update_ms: f64) -> bool {
        let render_target = self.surface.alpha.as_ref().map_or(&prepared.target, |a| &a.view);
        let comp_animating = if let Some(comp) = self.compositor {
            self.rt.core_mut().frame.take_compositor_redraw();
            let mut f = Frame {
                device: &self.surface.gpu.device,
                queue: &self.surface.gpu.queue,
                encoder: &mut prepared.encoder,
                target: render_target,
                format: prepared.format,
                size: prepared.size,
                dt,
                update_ms,
                rt: self.rt,
                ui: self.renderer,
            };
            comp.render(&mut f);
            comp.animating() || f.rt.core().frame.compositor_redraw_requested()
        } else {
            let clear = self.rt.core().clear_color_for([prepared.size.0 as f32, prepared.size.1 as f32]);
            host_step::draw_ui(
                self.renderer,
                &self.surface.gpu,
                &mut prepared.encoder,
                render_target,
                self.rt.core_mut(),
                prepared.size,
                clear,
            );
            false
        };
        let captures = self.rt.core_mut().take_frame_captures();
        if !captures.is_empty() {
            let (src_texture, can_copy) = match &self.surface.alpha {
                Some(alpha) => (alpha.texture(), true),
                None => (
                    &prepared.frame.texture,
                    self.surface
                        .surface
                        .as_ref()
                        .is_some_and(|a| a.config.usage.contains(wgpu::TextureUsages::COPY_SRC)),
                ),
            };
            let scale = self.rt.core().env.scale;
            let srgb_blend = self.rt.core().srgb_blend();
            prepared.capture = crate::frame::capture::encode_gpu_captures(
                &self.surface.gpu.device,
                &mut prepared.encoder,
                src_texture,
                can_copy,
                prepared.format,
                srgb_blend,
                prepared.size,
                scale,
                captures,
                &mut |id, res| self.capture_sink.send(id, res),
            );
        }
        if self.compositor.is_none() && self.surface.alpha.is_none() {
            self.renderer.resolve_gpu_timer(&mut prepared.encoder);
        }
        self.damage.finish(self.renderer);
        if let Some(alpha) = &self.surface.alpha {
            alpha.draw(&mut prepared.encoder, &prepared.target);
        }
        comp_animating
    }

    fn submit_and_present(&mut self, prepared: PreparedPageFrame) -> Instant {
        #[cfg(feature = "media")]
        let (prepared, pre_surface_revs) = {
            let mut prepared = prepared;
            let revs = std::mem::take(&mut prepared.pre_surface_revs);
            (prepared, revs)
        };
        let submitted = self.surface.submit_and_present(self.renderer, prepared, self.capture_sink.clone());
        #[cfg(feature = "media")]
        let revs_advanced = Presented::surface_revisions_advanced(self.rt.core(), &pre_surface_revs);
        #[cfg(not(feature = "media"))]
        let revs_advanced = false;
        if self.surface.surface_presented
            && !self.surface.gpu.is_lost()
            && self.compositor.is_none()
            && !revs_advanced
        {
            if let Some(attached) = &self.surface.surface {
                let ps = PresentedSurface {
                    swap: crate::window::surface_generation(&attached.surface),
                    has_alpha: self.surface.alpha.is_some(),
                    corners: 0.0,
                };
                Presented::record_surface(
                    &mut self.surface.presented,
                    self.rt.core(),
                    &attached.config,
                    ps,
                    false,
                );
            }
        } else {
            self.surface.invalidate_presented();
        }
        submitted
    }

    fn clock_and_rt_mut(&mut self) -> (&mut FrameClock, &mut RuntimeCore) {
        (self.clock, self.rt.core_mut())
    }

    fn with_driver<R>(&mut self, f: impl FnOnce(&mut FrameClock, &mut RuntimeCore, &mut dyn AppDriver) -> R) -> R {
        let (rt, mut app) = self.rt.split_mut();
        f(self.clock, rt, &mut app)
    }

    fn preserve_shell_requests(&self) -> bool { true }
}
