//! Non-generic embedded `CAMetalLayer` host used by iOS's type-erased `BoxedApp`.

#![allow(unsafe_code)]

use std::ffi::c_void;

use crate::frame::clock::FrameClock;
use crate::frame::compositor::CompositorArgs;
use crate::frame::host_step::Acquire;
use crate::platform::embed_frame::{self, EmbedSurface, EmbedSurfaceHealth, FrameSummary};
use crate::platform::target_hooks::{IosAppState, IosRuntimeTarget};
use crate::runtime::{AppDriver, Env, RuntimeCore, Waker};
use crate::time::Instant;

use super::{LayerHostCore, LayerHostOptions, PreparedEmbedFrame, apple};

fn run_with_release<R>(
    rt: &mut dyn IosRuntimeTarget,
    f: impl FnOnce(&mut RuntimeCore, &mut dyn FnMut()) -> R,
) -> R {
    let mut f = Some(f);
    let mut out = None;
    rt.with_core_and_release_gpu(&mut |core, release| {
        if let Some(call) = f.take() {
            out = Some(call(core, release));
        }
    });
    out.expect("IosRuntimeTarget::with_core_and_release_gpu invokes closure once")
}

/// Non-generic counterpart of [`super::LayerHost`] pairing a [`LayerHostCore`] with a
/// caller-owned type-erased [`IosAppState`] runtime.
pub(crate) struct ErasedLayerHost {
    core: Box<LayerHostCore>,
    clipboard: Option<crate::clipboard::Client>,
    frame_capture: crate::frame::capture::CaptureClient,
    observability: embed_frame::EmbedObservability,
    wake: Waker,
}

impl ErasedLayerHost {
    /// Creates the Metal surface for `layer`, initializes `state`'s runtime, and applies iOS
    /// runtime defaults (matching `LayerHost::from_core_animation_layer_configured_with`).
    ///
    /// # Safety
    /// `layer` must be a valid `CAMetalLayer` pointer that outlives the attached surface until
    /// [`Self::detach_surface`] or drop, and this call must run on a thread allowed to touch it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn from_core_animation_layer(
        layer: *mut c_void,
        state: &mut dyn IosAppState,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
        wide_color: bool,
        wide_color_blend: crate::WideColorBlend,
        wide_color_depth: crate::WideColorDepth,
        frame_latency: Option<u32>,
        initial_gpu: Option<std::sync::Arc<crate::render::Gpu>>,
    ) -> Result<Self, String> {
        let options = match frame_latency {
            Some(frames) => LayerHostOptions::default().frame_latency(frames),
            None => LayerHostOptions::default(),
        };
        let features = state.compositor_features();
        // SAFETY: caller upholds `from_core_animation_layer`'s safety contract.
        let (mut core, size, scale, now) = unsafe {
            LayerHostCore::from_core_animation_layer_with(
                layer,
                viewport,
                scale,
                wide_color,
                wide_color_blend,
                wide_color_depth,
                options.is_transparent(),
                options.requested_frame_latency(),
                features,
                initial_gpu,
            )
        }
        .map_err(String::from)?;
        let host_wake = wake.clone();
        state.start_runtime(size, Env::new(dark, scale), wake)?;
        state.with_runtime_mut(&mut |rt| {
            let core_rt = rt.core_mut();
            apple::configure_ios_runtime(&mut core, core_rt, host_wake.clone());
            core_rt.set_wide_color_depth(wide_color_depth);
            core.configure_runtime(core_rt, now);
        });
        let mut frame_capture = crate::frame::capture::CaptureClient::default();
        frame_capture.connect(host_wake.clone());
        Ok(Self {
            core,
            clipboard: None,
            frame_capture,
            observability: Default::default(),
            wake: host_wake,
        })
    }

    pub(crate) fn has_surface(&self) -> bool {
        self.core.surface.is_some()
    }

    pub(crate) fn detach_surface(&mut self) {
        self.core.detach_surface();
    }

    pub(crate) fn set_prewarm(
        &mut self,
        effects: crate::PrewarmEffects,
        shaders: &[crate::ShaderSpec],
    ) {
        let resolved = if matches!(self.core.gpu.adapter.get_info().device_type, rune_gpu::DeviceType::Cpu) {
            crate::PrewarmEffects::NONE
        } else {
            effects
        };
        self.core.renderer.core.set_prewarm_effects_if_hooked(resolved);
        crate::render::runtime_hooks::set_prewarm_shaders(&mut self.core.renderer, shaders);
    }

    pub(crate) fn enable_system_clipboard(&mut self) {
        let mut client = crate::clipboard::Client::default();
        client.connect(self.wake.clone());
        self.clipboard = Some(client);
    }

    pub(crate) fn set_observability(
        &mut self,
        obs: crate::frame::stage::WindowObservability,
        window: Option<&str>,
    ) {
        self.observability.set(obs, window);
    }

    pub(crate) fn receive_clipboard(&self, rt: &mut RuntimeCore) -> bool {
        self.clipboard
            .as_ref()
            .is_some_and(|cb| cb.receive_core(rt))
    }

    pub(crate) fn flush_clipboard(&self, rt: &mut RuntimeCore) {
        if let Some(cb) = &self.clipboard {
            cb.flush_core(rt);
        }
    }

    pub(crate) fn receive_frame_captures(&self, rt: &mut RuntimeCore) -> bool {
        self.frame_capture.receive_core(rt)
    }

    /// Reattaches a fresh `CAMetalLayer *` after [`Self::detach_surface`].
    ///
    /// # Safety
    /// `layer` must be a valid `CAMetalLayer` pointer that outlives the attached surface until
    /// the next [`Self::detach_surface`] or drop.
    pub(crate) unsafe fn attach_core_animation_layer(
        &mut self,
        rt: &mut dyn IosRuntimeTarget,
        layer: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<(), String> {
        let core = &mut *self.core;
        run_with_release(rt, |core_rt, release| {
            // SAFETY: caller upholds `attach_core_animation_layer`'s safety contract.
            unsafe { core.attach_core_animation_layer(core_rt, layer, viewport, scale, release) }
        })
    }

    pub(crate) fn resize(
        &mut self,
        rt: &mut dyn IosRuntimeTarget,
        viewport: (f32, f32),
        scale: f32,
    ) {
        let core = &mut *self.core;
        run_with_release(rt, |core_rt, release| {
            core.resize(core_rt, viewport, scale, release);
        });
    }

    pub(crate) fn trim_memory(&mut self, rt: &mut RuntimeCore, all: bool, extra_dropped: bool) {
        if all {
            rt.drop_images();
            if !rt.live_visible() {
                rt.drop_hidden_masks();
            }
        }
        rt.rest();
        self.core
            .renderer
            .core
            .sync_outline_used_rows(rt.text.atlas.outlines.rows());
        let released_damage =
            self.core
                .renderer
                .give_back(all, &mut rt.text.atlas.resident_caches, &rt.images);
        if all {
            self.core.damage.reset();
            rune_gpu::health::poll(&self.core.gpu.device, rune_gpu::PollType::Poll).ok();
            self.core.renderer.trim_uploads();
        } else if released_damage || extra_dropped {
            rune_gpu::health::poll(&self.core.gpu.device, rune_gpu::PollType::Poll).ok();
        }
    }

    pub(crate) fn frame_summary_at(
        &mut self,
        rt: &mut dyn IosRuntimeTarget,
        at: Instant,
    ) -> FrameSummary {
        let core_rt = rt.core_mut();
        let cached = crate::platform::text_scale::cached();
        if cached.to_bits() != self.core.last_system_text_scale.to_bits() {
            self.core.last_system_text_scale = cached;
            core_rt.set_system_text_scale(cached);
        }
        let hc = crate::platform::hour_cycle::cached();
        if hc != self.core.last_system_hour_cycle {
            self.core.last_system_hour_cycle = hc;
            core_rt.sync_os_hour_cycle(hc);
        }
        _ = self.receive_clipboard(core_rt);
        _ = self.receive_frame_captures(core_rt);
        {
            let c = &mut *self.core;
            _ = embed_frame::subtree::poll(core_rt, &mut c.subtree_readbacks, Some(&c.gpu));
        }
        let suspended = self.core.suspended
            || self.core.surface.as_ref().is_none_or(|a| a.config.width == 0 || a.config.height == 0);
        let obs = self.observability.begin(suspended);
        let mut out = embed_frame::run_embed_frame_in_scope(
            &mut ErasedFrameSurface { host: self, rt },
            Some(at),
        );
        self.observability.finish(obs, &out, Some(at), rt.core());
        {
            let c = &mut *self.core;
            let can_submit = !c.suspended
                && c.surface.as_ref().is_some_and(|a| a.config.width > 0 && a.config.height > 0);
            embed_frame::subtree::after_frame(
                rt.core_mut(),
                &mut c.subtree_readbacks,
                &c.gpu,
                &mut c.renderer,
                &self.wake,
                can_submit,
                &mut out.animating,
            );
        }
        self.flush_clipboard(rt.core_mut());
        out
    }

    /// Flushes clipboard work while reading interactive pastes synchronously on the UIKit main
    /// thread so iOS 16+ honors active user-initiated paste authorization (`paste:` / Cmd+V) and
    /// suppresses the system "Allow Paste" alert.
    pub(crate) fn flush_clipboard_with_sync_paste(
        &self,
        rt: &mut RuntimeCore,
        reply_sender: &std::sync::mpsc::Sender<crate::clipboard::Reply>,
    ) {
        if rt.has_memory_clipboard() {
            self.flush_clipboard(rt);
            return;
        }
        if self.clipboard.is_none() {
            return;
        }
        let pastes = rt.take_paste_requests();
        // Flush any copy/clear/read work first so same-turn writes bump `in_flight_writes` and
        // preserve strict FIFO `Write -> Read` ordering.
        self.flush_clipboard(rt);
        if pastes.is_empty() {
            return;
        }
        let mut delivered_immediate = false;
        for paste in pastes {
            let forms = rt.paste_forms(paste.target.as_deref());
            let purpose = crate::clipboard::Purpose::PasteQueued {
                id: paste.id,
                forms,
            };
            match rune_transfer::clipboard::try_read_ios_paste_sync(
                purpose,
                reply_sender.clone(),
                self.wake.clone(),
            ) {
                rune_transfer::clipboard::IosSyncPaste::Immediate(content) => {
                    delivered_immediate |= rt.complete_paste(paste.id, content);
                }
                rune_transfer::clipboard::IosSyncPaste::Queued => {}
            }
        }
        if delivered_immediate {
            (self.wake)();
        }
    }

    /// Drains asynchronous replies queued by [`Self::flush_clipboard_with_sync_paste`].
    pub(crate) fn receive_ios_sync_paste(
        &self,
        rt: &mut RuntimeCore,
        replies: &std::sync::mpsc::Receiver<crate::clipboard::Reply>,
    ) -> bool {
        let mut received = false;
        for reply in replies.try_iter() {
            match reply {
                crate::clipboard::Reply::Content {
                    purpose: crate::clipboard::Purpose::PasteQueued { id, .. },
                    content,
                } => {
                    received |= rt.paste_result_queued(id, Some(content));
                }
                crate::clipboard::Reply::PasteEmpty { id } => {
                    received |= rt.paste_result_queued(id, None);
                }
                _ => {}
            }
        }
        received
    }
}

struct ErasedFrameSurface<'a> {
    host: &'a mut ErasedLayerHost,
    rt: &'a mut dyn IosRuntimeTarget,
}

impl EmbedSurface for ErasedFrameSurface<'_> {
    type Drawable = rune_gpu::SurfaceTexture;
    type Prepared = PreparedEmbedFrame;

    fn suspended(&self) -> bool {
        self.host.core.suspended
            || self
                .host
                .core
                .surface
                .as_ref()
                .is_none_or(|a| a.config.width == 0 || a.config.height == 0)
    }

    fn steps_before_acquire(&self) -> bool {
        self.host.core.gpu.backend() == rune_gpu::Backend::Metal && !self.host.core.gpu.is_lost()
    }

    fn surface_health_mut(&mut self) -> &mut EmbedSurfaceHealth {
        &mut self.host.core.surface_health
    }

    fn renderer_srgb_blend(&self) -> bool {
        self.host.core.renderer.srgb_blend()
    }

    fn rt_srgb_blend(&self) -> bool {
        self.rt.core().srgb_blend()
    }

    fn needs_depth_reblend(&self) -> bool {
        self.host.core.wide_color_depth != self.rt.core().wide_color_depth()
            && self
                .host
                .core
                .surface
                .as_ref()
                .is_some_and(|a| crate::window::is_wide_color_config(&a.config))
    }

    fn reblend(&mut self) -> bool {
        let core = &mut *self.host.core;
        run_with_release(self.rt, |rt, release| core.reblend(rt, release))
    }

    fn acquire(&mut self) -> Acquire<rune_gpu::SurfaceTexture> {
        let core = &mut *self.host.core;
        run_with_release(self.rt, |rt, release| core.acquire(rt, release))
    }

    fn take_post_present_redraw(&mut self) -> bool {
        std::mem::replace(&mut self.host.core.post_present_redraw, false)
    }

    fn sync_copy_src_before_acquire(&mut self) -> bool {
        let core = &mut *self.host.core;
        let has_comp = self.rt.has_compositor();
        run_with_release(self.rt, |rt, release| {
            if core.recover_if_lost(rt, None, "before acquire", release) == Some(false) {
                return false;
            }
            let ok = apple::sync_embed_copy_src(
                &core.gpu,
                core.surface
                    .as_mut()
                    .map(|a| (&a.surface, &mut a.config, &mut a.copy_src)),
                &mut core.damage,
                &rt.instances,
                has_comp,
                rt.has_pending_frame_captures(),
            );
            if !ok && core.recover_if_lost(rt, None, "during COPY_SRC sync", release) == Some(true)
            {
                return apple::sync_embed_copy_src(
                    &core.gpu,
                    core.surface
                        .as_mut()
                        .map(|a| (&a.surface, &mut a.config, &mut a.copy_src)),
                    &mut core.damage,
                    &rt.instances,
                    has_comp,
                    rt.has_pending_frame_captures(),
                );
            }
            ok
        })
    }

    fn needs_copy_src_upgrade(&self) -> bool {
        apple::embed_needs_copy_src_upgrade(
            &self.host.core.gpu,
            self.host
                .core
                .surface
                .as_ref()
                .map(|a| (&a.config, a.copy_src)),
            &self.rt.core().instances,
            self.rt.has_compositor(),
            self.rt.core().has_pending_frame_captures(),
        )
    }

    fn upgrade_copy_src(&mut self) -> bool {
        let core = &mut *self.host.core;
        run_with_release(self.rt, |rt, release| {
            if core.recover_if_lost(rt, None, "before COPY_SRC upgrade", release) == Some(false) {
                return false;
            }
            let ok = apple::upgrade_embed_copy_src(
                &core.gpu,
                core.surface
                    .as_mut()
                    .map(|a| (&a.surface, &mut a.config, &mut a.copy_src)),
                &mut core.damage,
            );
            if !ok
                && core.recover_if_lost(rt, None, "during COPY_SRC upgrade", release) == Some(true)
            {
                return apple::upgrade_embed_copy_src(
                    &core.gpu,
                    core.surface
                        .as_mut()
                        .map(|a| (&a.surface, &mut a.config, &mut a.copy_src)),
                    &mut core.damage,
                );
            }
            ok
        })
    }

    fn settle_copy_src(&mut self) {
        apple::settle_embed_copy_src(
            self.host
                .core
                .surface
                .as_mut()
                .map(|a| (&a.config, &mut a.copy_src)),
            &self.rt.core().instances,
            self.rt.has_compositor(),
            self.host.core.had_pending_captures,
        );
    }

    fn prepare(&mut self, drawable: rune_gpu::SurfaceTexture) -> PreparedEmbedFrame {
        self.host.core.had_pending_captures = self.rt.core().has_pending_frame_captures();
        let has_comp = self.rt.has_compositor();
        self.host
            .core
            .prepare_draw(self.rt.core_mut(), drawable, has_comp)
    }

    fn compositor_animating(&self) -> bool {
        self.rt.compositor_animating() || self.rt.core().frame.compositor_redraw_requested()
    }

    fn render(&mut self, prepared: &mut PreparedEmbedFrame, dt: f64, update_ms: f64) -> bool {
        let animating = if self.rt.has_compositor() {
            let args = CompositorArgs {
                device: &self.host.core.gpu.device,
                queue: &self.host.core.gpu.queue,
                encoder: &mut prepared.encoder,
                target: &prepared.target,
                format: prepared.format,
                size: prepared.size,
                dt,
                update_ms,
                ui: &mut self.host.core.renderer,
            };
            self.rt.render_compositor(args)
        } else {
            self.host.core.draw_default(self.rt.core_mut(), prepared);
            false
        };
        let captures = self.rt.core_mut().take_frame_captures();
        if !captures.is_empty() {
            let can_copy = self
                .host
                .core
                .surface
                .as_ref()
                .is_some_and(|a| a.config.usage.contains(rune_gpu::TextureUsages::COPY_SRC));
            let scale = self.rt.core().env.scale;
            let srgb_blend = self.rt.core().srgb_blend();
            prepared.capture = crate::frame::capture::encode_gpu_captures(
                &self.host.core.gpu.device,
                &mut prepared.encoder,
                &prepared.frame.texture,
                can_copy,
                prepared.format,
                srgb_blend,
                prepared.size,
                scale,
                captures,
                &mut |id, res| self.host.frame_capture.send(id, res),
            );
        }
        self.host.core.damage.finish(&self.host.core.renderer);
        animating
    }

    fn submit_and_present(&mut self, prepared: PreparedEmbedFrame) -> Instant {
        let core = &mut *self.host.core;
        let sink = self.host.frame_capture.sink();
        run_with_release(self.rt, |rt, release| {
            core.submit_and_present(rt, prepared, sink, release)
        })
    }

    fn clock_and_rt_mut(&mut self) -> (&mut FrameClock, &mut RuntimeCore) {
        (&mut self.host.core.clock, self.rt.core_mut())
    }

    fn with_driver<R>(
        &mut self,
        f: impl FnOnce(&mut FrameClock, &mut RuntimeCore, &mut dyn AppDriver) -> R,
    ) -> R {
        let clock = &mut self.host.core.clock;
        let mut f = Some(f);
        let mut out = None;
        self.rt.with_driver(&mut |core, app| {
            if let Some(call) = f.take() {
                out = Some(call(clock, core, app));
            }
        });
        out.expect("IosRuntimeTarget::with_driver invokes closure once")
    }
}
