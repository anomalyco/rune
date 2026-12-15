//! Per-frame drawing of one stacked Android page onto the shared [`AndroidSurface`]: swapchain
//! acquisition, damage preparation, rendering, inline or `PresentWorker` submit and present, and
//! desktop-equivalent frame stage / encoded / GPU telemetry hook delivery.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::compose::{Compositor, Frame};
use crate::frame::clock::FrameClock;
use crate::frame::encoded::{FrameReports, OnFrameDrawn};
use crate::frame::host_step::{
    self, Acquire, FrameHost, Gate, PostStepCheck, ReacquireReason, RenderPrep, StepInfo,
};
use crate::frame::stage::{FrameStage, FrameStageScope, HostObservability, StageGuard};
use crate::platform::embed::EmbedFrame;
use crate::platform::embed_frame::{
    self, EmbedDamage, EmbedDamageTarget, EmbedSurfaceEvent, EmbedSurfaceHealth, FrameSummary,
};
use crate::render::Renderer;
use crate::runtime::{Runtime, RuntimeCore};
use crate::time::Instant;
use crate::window::{Missed, Presented, PresentedSurface};

use super::telemetry::{AndroidGpuTelemetry, compute_report_started};
use super::{
    AcquireOutcome, AndroidSurface, acquire_guarded, android_frame_is_unchanged,
    can_offload_surface_present, can_skip_unchanged_before_acquire,
};

struct PreparedPageFrame {
    frame: rune_gpu::SurfaceTexture,
    target: rune_gpu::TextureView,
    encoder: rune_render::draw::TrackedEncoder,
    size: (u32, u32),
    format: rune_gpu::TextureFormat,
    capture: Option<crate::frame::capture::GpuCaptureBatch>,
    #[cfg(feature = "media")]
    pre_surface_revs: Vec<u64>,
}

impl AndroidSurface {
    /// Draws one stacked Android page onto this shared swapchain, scoping all CPU frame stages
    /// and delivering `FrameReports`, `GpuMeta`, `CompletedGpuTime`, `FrameFastPaths`, and
    /// `on_frame_drawn` hooks matching desktop hosts.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_page<S: 'static>(
        &mut self,
        renderer: &mut Renderer,
        damage: &mut EmbedDamage,
        clock: &mut FrameClock,
        compositor: &mut Option<Box<dyn Compositor<S>>>,
        rt: &mut Runtime<S>,
        target: Option<Instant>,
        refresh_hz: Option<f64>,
        capture_sink: crate::frame::capture::ReplySink,
        frame_reports: &mut FrameReports,
        observability: &HostObservability,
        on_frame_drawn: &mut Option<OnFrameDrawn<S>>,
        gpu_telemetry: &mut Option<Box<AndroidGpuTelemetry>>,
    ) -> EmbedFrame {
        self.last_wait_present_nanos = 0;
        self.last_frame_skipped_unchanged = false;
        self.last_armed_gpu_seq = None;
        self.completed_gpu_len = 0;

        let frame_scope = observability.enter_frame(frame_reports);
        let saved_attempt = frame_scope.saved_attempt();
        if frame_reports.wanted() {
            frame_reports.set_refresh(refresh_hz);
        }

        let summary = {
            let mut draw = PageDraw {
                surface: self,
                renderer,
                damage,
                clock,
                compositor,
                rt,
                capture_sink,
                frame_reports,
                on_frame_drawn,
                gpu_telemetry,
                frame_scope,
                target,
                t0: None,
                acquire_dur: Duration::ZERO,
                encoded: None,
                present_returned: None,
                offloaded_present: false,
                summary: FrameSummary::default(),
            };
            host_step::run(&mut draw);
            draw.frame_scope.end();
            draw.summary
        };
        frame_reports.end_attempt(saved_attempt);
        summary.into()
    }

    fn acquire(&mut self) -> Acquire<rune_gpu::SurfaceTexture> {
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
                rune_gpu::CurrentSurfaceTexture::Success(f) | rune_gpu::CurrentSurfaceTexture::Suboptimal(f) => {
                    AcquireOutcome::Ready(f)
                }
                rune_gpu::CurrentSurfaceTexture::Outdated | rune_gpu::CurrentSurfaceTexture::Lost => {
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
        let ok = crate::window::reblend_core(
            &attached.surface,
            &self.gpu,
            &mut attached.config,
            renderer,
            &mut self.alpha,
            rt,
            &mut depth,
            None,
        );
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

    fn harvest_completed_gpu_times(
        &mut self,
        renderer: &mut Renderer,
        gpu_telemetry: &mut Option<Box<AndroidGpuTelemetry>>,
        mode: rune_render::gpu_timer::TimerPollMode,
    ) {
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
            if let Some(telemetry) = gpu_telemetry.as_deref_mut() {
                telemetry.on_completed_timer_sample(sample.frame_seq, sample.gpu_us);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_draw(
        &mut self,
        renderer: &mut Renderer,
        damage: &mut EmbedDamage,
        rt: &mut RuntimeCore,
        frame: rune_gpu::SurfaceTexture,
        has_compositor: bool,
        obs_seq: Option<u64>,
        gpu_telemetry: &mut Option<Box<AndroidGpuTelemetry>>,
    ) -> PreparedPageFrame {
        let (target_format, target, size, dmg_target) = {
            let attached = self.surface.as_ref().expect("surface attached when drawable was acquired");
            let target_format = crate::window::blend_target(attached.config.format, rt.srgb_blend());
            let target = frame.texture.create_view(&rune_gpu::TextureViewDescriptor {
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
        if obs_seq.is_some() {
            renderer.reset_frame_draw_stats();
        }
        let can_time_gpu = self.wants_gpu_timing
            && !has_compositor
            && self.alpha.is_none()
            && !self.gpu.is_lost()
            && self.gpu.device.features().contains(rune_gpu::Features::TIMESTAMP_QUERY);
        if can_time_gpu {
            // Complete any deferred offloaded GPU timestamp slot now that `wait_present()` ran
            // before `acquire()`, harvest ready durations non-blockingly, and arm this frame.
            renderer.finish_gpu_timer_submit(&self.gpu.queue);
            let mode = if renderer.gpu_timer_has_idle_slot() {
                rune_render::gpu_timer::TimerPollMode::HarvestSignalsOnly
            } else {
                rune_render::gpu_timer::TimerPollMode::PollDevice
            };
            self.harvest_completed_gpu_times(renderer, gpu_telemetry, mode);
            let timer_seq = self.gpu_timer_seq;
            self.gpu_timer_seq = timer_seq.wrapping_add(1);
            if renderer.begin_gpu_timer(&self.gpu.device, &self.gpu.queue, timer_seq, false) {
                self.last_armed_gpu_seq = Some(timer_seq);
                if let Some(frame_seq) = obs_seq {
                    let telemetry =
                        gpu_telemetry.get_or_insert_with(|| Box::new(AndroidGpuTelemetry::new()));
                    telemetry.record_armed(timer_seq, frame_seq);
                }
            }
        } else if !self.wants_gpu_timing && renderer.has_gpu_timer() {
            renderer.release_gpu_timer();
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
        frame_reports: &FrameReports,
        encoded: &mut Option<Instant>,
        present_returned: &mut Option<Instant>,
    ) -> (Instant, bool) {
        let offload = prepared.capture.is_none()
            && can_offload_surface_present(
                if self.is_vulkan { rune_gpu::Backend::Vulkan } else { rune_gpu::Backend::Noop },
                renderer.submits_plainly(),
                self.gpu.is_lost(),
                self.surface_presented,
            );
        if offload && self.present.is_none() {
            self.present = crate::frame::present_worker::PresentWorker::spawn();
        }
        let mut offloaded = false;
        if offload && let Some(worker) = &mut self.present {
            offloaded = true;
            {
                let _submit = StageGuard::enter(FrameStage::Submit);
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
                    submit_nanos.store(
                        t0.elapsed().as_nanos().min(u64::MAX as u128) as u64,
                        Ordering::Release,
                    );
                    queue.present(frame);
                });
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
                renderer.core.submit_tracked(&self.gpu.queue, prepared.encoder);
                renderer.finish_gpu_timer_submit(&self.gpu.queue);
            }
            if let Some(batch) = prepared.capture {
                batch.spawn_native(Arc::clone(&self.gpu), capture_sink);
            }
            *encoded = frame_reports.stamp();
            {
                let _present = StageGuard::enter(FrameStage::Present);
                self.gpu.queue.present(prepared.frame);
            }
            *present_returned = frame_reports.stamp();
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

struct PageDraw<'a, S: 'static> {
    surface: &'a mut AndroidSurface,
    renderer: &'a mut Renderer,
    damage: &'a mut EmbedDamage,
    clock: &'a mut FrameClock,
    compositor: &'a mut Option<Box<dyn Compositor<S>>>,
    rt: &'a mut Runtime<S>,
    capture_sink: crate::frame::capture::ReplySink,
    frame_reports: &'a mut FrameReports,
    on_frame_drawn: &'a mut Option<OnFrameDrawn<S>>,
    gpu_telemetry: &'a mut Option<Box<AndroidGpuTelemetry>>,
    frame_scope: FrameStageScope,
    target: Option<Instant>,
    t0: Option<Instant>,
    acquire_dur: Duration,
    encoded: Option<Instant>,
    present_returned: Option<Instant>,
    offloaded_present: bool,
    summary: FrameSummary,
}

impl<S: 'static> PageDraw<'_, S> {
    #[inline]
    fn compositor_animating(&self) -> bool {
        self.compositor.as_ref().is_some_and(|c| c.animating())
            || self.rt.core().frame.compositor_redraw_requested()
    }

    #[inline]
    fn renderer_srgb_blend(&self) -> bool {
        let want = self.rt.core().srgb_blend();
        if self.renderer.srgb_blend() == want && self.surface.surface_srgb_blend == want {
            want
        } else {
            !want
        }
    }
}

impl<S: 'static> FrameHost for PageDraw<'_, S> {
    type Drawable = rune_gpu::SurfaceTexture;
    type Prepared = PreparedPageFrame;

    #[inline]
    fn gate(&mut self) -> Gate {
        if self.surface.suspended || self.surface.surface.is_none() {
            self.frame_scope.end();
            let reason = if self.surface.surface.is_none() {
                crate::FrameSkip::Surface
            } else {
                crate::FrameSkip::Covered
            };
            self.frame_reports.skipped(reason);
            return Gate::Skip;
        }
        let _ = self.rt.core_mut().follow_font_families();
        if self.surface.surface_health != EmbedSurfaceHealth::GaveUp {
            let can_skip = can_skip_unchanged_before_acquire(
                self.surface.surface_presented,
                self.compositor.is_some(),
                self.surface.gpu.is_lost(),
            );
            if can_skip && !self.needs_reblend() {
                return Gate::QuietTimer;
            }
            if self.surface.surface_presented {
                return Gate::PreStepped(self.step_runtime());
            }
        }
        Gate::Draw
    }

    #[inline]
    fn step_quiet(&mut self) -> StepInfo {
        self.step_runtime()
    }

    #[inline]
    fn is_unchanged(&mut self, info: &StepInfo) -> bool {
        if self.needs_reblend() {
            return false;
        }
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

    #[inline]
    fn on_unchanged(&mut self, info: &StepInfo) {
        let t0 = self.t0.unwrap_or_else(crate::time::now);
        let comp_animating = self.compositor_animating();
        let rt = self.rt.core();
        let keep_ticking = info.animating
            || comp_animating
            || rt.tooltip_fading()
            || rt.stale()
            || rt.has_pending_input()
            || rt.has_pending_frame_captures()
            || rt.live_pending()
            || rt.text.async_fallbacks_ready();
        self.summary = FrameSummary { drew: false, animating: keep_ticking, wake_after_secs: embed_frame::wake_after_secs(rt), wake_from_clock_secs: embed_frame::wake_from_clock_secs(rt), cpu_us: t0.elapsed().as_micros() as u64 };
        self.frame_scope.end();
        self.frame_reports.unchanged(self.target);
    }

    #[inline]
    fn needs_reblend(&self) -> bool {
        self.renderer_srgb_blend() != self.rt.core().srgb_blend()
    }

    #[inline]
    fn reblend(&mut self) -> bool {
        let ok = self.surface.reblend(self.renderer, self.rt.core_mut());
        if ok {
            self.damage.reset();
        }
        ok
    }

    #[inline]
    fn acquire(&mut self) -> Acquire<rune_gpu::SurfaceTexture> {
        let _acquire = StageGuard::enter(FrameStage::Acquire);
        if self.t0.is_some() {
            let acquire_start = crate::time::now();
            let got = self.surface.acquire();
            self.acquire_dur = self.acquire_dur.saturating_add(acquire_start.elapsed());
            got
        } else {
            self.surface.acquire()
        }
    }

    #[inline]
    fn step_runtime(&mut self) -> StepInfo {
        let _runtime = StageGuard::enter(FrameStage::Runtime);
        self.frame_reports.latch_input();
        let started = crate::time::now();
        self.t0 = Some(started);
        let frame_time = self.target.unwrap_or(started);
        let compositing = self.compositor_animating();
        let (rt, mut app) = self.rt.split_mut();
        let (animating, dt, update_ms) = embed_frame::step_and_flush_at(
            self.clock,
            rt,
            &mut app,
            frame_time,
            started,
            compositing,
            true,
        );
        StepInfo {
            runtime_animating: animating,
            animating,
            dt,
            update_ms,
            presents_at: self.target,
        }
    }

    #[inline]
    fn post_step_check(&mut self, _info: &mut StepInfo) -> PostStepCheck {
        if self.needs_reblend() {
            return PostStepCheck::Reacquire(ReacquireReason::Reblend);
        }
        PostStepCheck::Keep
    }

    #[inline]
    fn prepare_reacquire(&mut self, reason: ReacquireReason, _info: &mut StepInfo) -> bool {
        match reason {
            ReacquireReason::Reblend => self.reblend(),
            #[cfg(test)]
            ReacquireReason::NativeMaterials => true,
            ReacquireReason::ContentResize => true,
            #[cfg(test)]
            ReacquireReason::SurfaceUsage => true,
        }
    }

    #[inline]
    fn on_missed(&mut self, missed: Missed, stepped: bool) {
        let t0 = self.t0.unwrap_or_else(crate::time::now);
        let retry_now = self.surface.surface_health.step(EmbedSurfaceEvent::Missed(missed));
        let comp_animating = self.compositor_animating();
        self.summary = if stepped {
            let mut summary = embed_frame::missed_after_step(self.rt.core(), t0, comp_animating, retry_now);
            summary.cpu_us = summary.cpu_us.saturating_sub(self.acquire_dur.as_micros() as u64);
            summary
        } else {
            let (rt, mut app) = self.rt.split_mut();
            embed_frame::missed_step_with(rt, &mut app, t0, comp_animating, retry_now, true)
        };
        self.renderer.abort_gpu_timer();
        self.frame_scope.end();
        self.frame_reports.skipped(crate::frame::encoded::skip_from_missed(missed));
    }

    #[inline]
    fn prepare_render(
        &mut self,
        drawable: rune_gpu::SurfaceTexture,
        _info: &mut StepInfo,
    ) -> RenderPrep<PreparedPageFrame> {
        let _upload = StageGuard::enter(FrameStage::Upload);
        let obs_seq = self.frame_reports.obs_fast_path_target().map(|(_, seq)| seq);
        RenderPrep::Ready(self.surface.prepare_draw(
            self.renderer,
            self.damage,
            self.rt.core_mut(),
            drawable,
            self.compositor.is_some(),
            obs_seq,
            self.gpu_telemetry,
        ))
    }

    fn render(&mut self, prepared: &mut PreparedPageFrame, info: &StepInfo) -> bool {
        let _encode = StageGuard::enter(FrameStage::Encode);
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
                dt: info.dt,
                update_ms: info.update_ms,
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
                        .is_some_and(|a| a.config.usage.contains(rune_gpu::TextureUsages::COPY_SRC)),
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
            if self.frame_reports.obs_fast_path_target().is_some() {
                self.renderer.note_extra_draw_pass(1, 1);
            }
            alpha.draw(&mut prepared.encoder, &prepared.target);
        }
        comp_animating
    }

    fn submit_and_present(&mut self, prepared: PreparedPageFrame, _info: &StepInfo) -> Instant {
        #[cfg(feature = "media")]
        let (prepared, pre_surface_revs) = {
            let mut prepared = prepared;
            let revs = std::mem::take(&mut prepared.pre_surface_revs);
            (prepared, revs)
        };
        let (submitted, offloaded) = self.surface.submit_and_present(
            self.renderer,
            prepared,
            self.capture_sink.clone(),
            self.frame_reports,
            &mut self.encoded,
            &mut self.present_returned,
        );
        self.offloaded_present = offloaded;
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

    #[inline]
    fn present_targets(&mut self) -> (Option<&mut FrameClock>, &mut RuntimeCore) {
        (Some(self.clock), self.rt.core_mut())
    }

    fn settle(&mut self, submitted: Instant, info: &StepInfo) {
        let t0 = self.t0.unwrap_or(submitted);
        self.surface.surface_health.step(EmbedSurfaceEvent::Presented);

        if let Some((gate_epoch, _current_seq)) = self.frame_reports.obs_fast_path_target() {
            AndroidGpuTelemetry::stage_presented_frame(
                self.gpu_telemetry,
                gate_epoch,
                self.renderer,
                &self.surface.gpu,
                self.surface.surface.as_ref().map(|a| &a.config),
                self.damage.last_report(),
            );
        }

        // Always close `FrameStage::Redraw` before delivering post-frame GPU telemetry,
        // `FrameFastPaths`, `FrameEncoded`, or `on_frame_drawn` (matching desktop `settle.rs`).
        self.frame_scope.end();

        if let Some((gate_epoch, current_seq)) = self.frame_reports.obs_fast_path_target() {
            if !self.offloaded_present && !self.surface.gpu.is_lost() {
                let mode = if self.renderer.gpu_timer_has_idle_slot() {
                    rune_render::gpu_timer::TimerPollMode::HarvestSignalsOnly
                } else {
                    rune_render::gpu_timer::TimerPollMode::PollDevice
                };
                self.surface
                    .harvest_completed_gpu_times(self.renderer, self.gpu_telemetry, mode);
            }
            AndroidGpuTelemetry::deliver_observed_frame(
                self.gpu_telemetry,
                self.frame_reports,
                gate_epoch,
                current_seq,
                self.rt.core(),
                self.renderer,
            );
        } else if let Some(telemetry) = self.gpu_telemetry.as_deref_mut() {
            telemetry.clear_pending();
        }

        self.frame_reports.set_cache_counts(self.rt.core().cache_counts());
        let report_started = compute_report_started(t0, self.acquire_dur, self.encoded);
        let _frame_seq = self.frame_reports.drawn_with_present(
            self.encoded,
            self.present_returned,
            info.presents_at,
            report_started,
            info.update_ms,
            false,
        );
        if let Some(hook) = self.on_frame_drawn.as_mut() {
            hook(self.rt);
        }

        let rt = self.rt.core();
        let cpu_us = submitted
            .saturating_duration_since(t0)
            .as_micros()
            .saturating_sub(self.acquire_dur.as_micros()) as u64;
        let keep_ticking = info.animating
            || rt.tooltip_fading()
            || rt.stale()
            || rt.has_pending_input()
            || rt.has_pending_frame_captures()
            || rt.live_pending()
            || rt.text.async_fallbacks_ready();
        self.summary = FrameSummary { drew: true, animating: keep_ticking, wake_after_secs: embed_frame::wake_after_secs(rt), wake_from_clock_secs: embed_frame::wake_from_clock_secs(rt), cpu_us };
    }
}
