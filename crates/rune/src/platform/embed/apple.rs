//! Apple `CAMetalLayer` surface attachment and shared Metal GPU prewarming for [`LayerHost`].

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock};

use crate::platform::embed_frame::{EmbedDamage, EmbedSurfaceEvent};
use crate::render::{Gpu, Renderer};
use crate::runtime::{Env, RuntimeCore, Waker};
use crate::time::Instant;
use crate::app::{AppSpec, runtime_for_configured};

use super::{AttachedSurface, EmbedError, LayerHost, LayerHostCore, LayerHostOptions};

static SHARED_GPU: Mutex<Option<Arc<Gpu>>> = Mutex::new(None);

fn create_shared_gpu() -> Result<Arc<Gpu>, String> {
    #[cfg(all(target_vendor = "apple", not(feature = "metal-backend"), not(feature = "wgpu-metal-fallback")))]
    {
        return Err("no Apple GPU backend is enabled (enable Rune's `metal-backend` or `wgpu-metal-fallback` feature)".into());
    }
    #[cfg(all(target_vendor = "apple", feature = "metal-backend", not(feature = "wgpu-metal-fallback")))]
    if !crate::gpu::metal::enabled() {
        return Err("GpuBackend::Wgpu requires Rune's `wgpu-metal-fallback` feature on Apple targets".into());
    }
    #[cfg(any(not(target_vendor = "apple"), feature = "metal-backend", feature = "wgpu-metal-fallback"))]
    Gpu::try_for_display(Gpu::instance(), rune_gpu::Features::empty()).map(Arc::new)
}

fn shared_gpu() -> Result<Arc<Gpu>, String> {
    let mut evicted: Option<Arc<Gpu>> = None;
    let mut slot = SHARED_GPU.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(gpu) = slot.as_ref() {
        if gpu.is_lost() {
            evicted = slot.take();
        } else {
            return Ok(Arc::clone(gpu));
        }
    }
    let fresh = create_shared_gpu();
    let result = match fresh {
        Ok(gpu) => {
            let prev = slot.replace(Arc::clone(&gpu));
            if prev.is_some() {
                evicted = prev;
            }
            Ok(gpu)
        }
        Err(err) => Err(err),
    };
    drop(slot);
    drop(evicted);
    result
}

/// Warms the shared Metal device and compiles the default `Bgra8Unorm` uber pipeline on a
/// background thread so the first embedded `LayerHost` opens without shader-compile latency.
///
/// Safe and cheap to call multiple times (only the first call starts background work). On iOS,
/// `App::run` calls this automatically before `UIApplicationMain` unless skipped by
/// `CpuFirst::Only` / `RUNE_CPU_FIRST=only` or `App::with_gpu`.
pub fn prewarm() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        std::thread::Builder::new().name("rune-embed-prewarm".into()).spawn(|| {
            if let Ok(gpu) = shared_gpu() {
                Renderer::try_new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm).ok();
            }
        }).ok();
    });
}

impl LayerHostCore {
    #[cfg(all(test, target_os = "macos"))]
    pub(super) unsafe fn from_core_animation_layer(
        layer: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<(Box<Self>, (f32, f32), f32, Instant), String> {
        // SAFETY: caller upholds `from_core_animation_layer_with`'s safety contract.
        unsafe {
            Self::from_core_animation_layer_with(
                layer,
                viewport,
                scale,
                false,
                crate::WideColorBlend::Linear,
                crate::WideColorDepth::Float16,
                false,
                None,
            )
        }
        .map_err(String::from)
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn from_core_animation_layer_with(
        layer: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
        wide_color: bool,
        wide_color_blend: crate::WideColorBlend,
        wide_color_depth: crate::WideColorDepth,
        transparent: bool,
        frame_latency: Option<u32>,
    ) -> Result<(Box<Self>, (f32, f32), f32, Instant), EmbedError> {
        if layer.is_null() {
            return Err(EmbedError::Surface("null CAMetalLayer pointer".into()));
        }
        let gpu = shared_gpu().map_err(EmbedError::Surface)?;
        // SAFETY: caller guarantees non-null `layer` is a valid `CAMetalLayer` outliving this surface on an allowed thread.
        let surface = unsafe { crate::gpu::create_metal_surface_from_layer(&gpu.instance, layer) }
            .map_err(EmbedError::Surface)?;
        Self::from_gpu_and_surface(
            gpu, surface, layer, viewport, scale, wide_color, wide_color_blend, wide_color_depth, transparent, frame_latency,
        )
    }

    unsafe fn attach_core_animation_layer(
        &mut self,
        rt: &mut RuntimeCore,
        layer: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
        on_release_gpu: &mut dyn FnMut(),
    ) -> Result<(), String> {
        if layer.is_null() {
            return Err("null CAMetalLayer pointer".into());
        }
        // Drop any previous swapchain before creating a new surface.
        self.detach_surface();
        if self.gpu.is_lost() {
            // SAFETY: caller guarantees non-null `layer` is a valid `CAMetalLayer` outliving this surface.
            return unsafe { self.replace_lost_gpu_for_layer(rt, layer, viewport, scale, true, on_release_gpu) };
        }
        // SAFETY: caller guarantees non-null `layer` is a valid `CAMetalLayer` outliving this surface.
        let surface = unsafe { crate::gpu::create_metal_surface_from_layer(&self.gpu.instance, layer) }?;
        self.attach_surface(rt, surface, layer, viewport, scale, "CAMetalLayer has no supported wgpu surface configuration")
    }

    /// Acquires a fresh shared Metal GPU, recreates and configures a `wgpu::Surface` on `layer`,
    /// rebuilds `self.renderer`, releases compositor GPU resources via `on_release_gpu` before
    /// swapping devices, resets `self.damage`, invalidates GPU-resident text/image atlases, and
    /// syncs `rt.set_outline_gliding`.
    ///
    /// # Safety
    /// `layer` must be a valid, non-null `CAMetalLayer` pointer outliving the attached surface
    /// (until `detach_surface` or drop) on a thread allowed to touch that layer.
    unsafe fn replace_lost_gpu_for_layer(
        &mut self,
        rt: &mut RuntimeCore,
        layer: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
        update_viewport: bool,
        on_release_gpu: &mut dyn FnMut(),
    ) -> Result<(), String> {
        let gpu = shared_gpu()?;
        // SAFETY: caller guarantees non-null `layer` is a valid `CAMetalLayer` outliving this surface.
        let surface = unsafe { crate::gpu::create_metal_surface_from_layer(&gpu.instance, layer) }?;
        let srgb_blend = rt.srgb_blend();
        let wide_color_depth = rt.wide_color_depth();
        let (config, vp, effective_srgb_blend) = Self::configure_embed_surface(
            &gpu,
            &surface,
            viewport,
            scale,
            srgb_blend,
            self.wide_color,
            self.wide_color_blend,
            wide_color_depth,
            self.transparent,
            self.frame_latency,
            "CAMetalLayer has no supported wgpu surface configuration",
        )
        .map_err(String::from)?;
        let target_format = crate::window::blend_target(config.format, effective_srgb_blend);
        let mut renderer = Renderer::try_new(&gpu.device, target_format)?;
        renderer.attach_gpu(&gpu);
        renderer.set_srgb_blend(effective_srgb_blend);
        if effective_srgb_blend != srgb_blend {
            rt.set_srgb_blend(effective_srgb_blend);
        }
        rt.set_transparent(self.transparent);
        if self.transparent {
            rt.set_subpixel_order(crate::text::SubpixelOrder::Flat);
        }
        rt.set_outline_gliding(gpu.outline_gliding());
        crate::window::rebuild_renderer_core(&gpu.device, &mut renderer, target_format, rt);
        rt.invalidate_text_atlas();
        rt.images.invalidate();
        on_release_gpu();
        self.gpu = gpu;
        self.renderer = renderer;
        self.wide_color_depth = wide_color_depth;
        self.surface = Some(AttachedSurface { surface, config, pending_resize_px: None, copy_src: Default::default(), layer });
        self.damage.reset();
        self.surface_health.step(EmbedSurfaceEvent::Resized);
        self.suspended = vp.suspended;
        if update_viewport {
            rt.set_viewport(vp.logical, vp.scale);
        }
        Ok(())
    }

    pub(super) fn recover_lost_gpu(
        &mut self,
        rt: &mut RuntimeCore,
        target_px: Option<(u32, u32)>,
        on_release_gpu: &mut dyn FnMut(),
    ) -> Result<(), String> {
        let Some(attached) = self.surface.as_ref() else {
            return Err("cannot recover lost Apple GPU without an attached CAMetalLayer".into());
        };
        let layer = attached.layer;
        if layer.is_null() {
            return Err("null CAMetalLayer pointer".into());
        }
        let (px_w, px_h) = target_px
            .or(attached.pending_resize_px)
            .unwrap_or((attached.config.width, attached.config.height));
        if px_w == 0 || px_h == 0 {
            return Err("cannot recover lost Apple GPU for a zero-sized surface".into());
        }
        let scale = if rt.env.scale.is_finite() { rt.env.scale.max(1.0) } else { 1.0 };
        let viewport = (px_w as f32 / scale, px_h as f32 / scale);
        // SAFETY: `layer` is the non-owning `CAMetalLayer` pointer stored on `AttachedSurface`
        // under `from_core_animation_layer` / `attach_core_animation_layer`'s safety contract.
        unsafe { self.replace_lost_gpu_for_layer(rt, layer, viewport, scale, false, on_release_gpu) }
    }

    pub(super) fn try_recover_lost_gpu(
        &mut self,
        rt: &mut RuntimeCore,
        target_px: Option<(u32, u32)>,
        context: &str,
        on_release_gpu: &mut dyn FnMut(),
    ) -> bool {
        match self.recover_lost_gpu(rt, target_px, on_release_gpu) {
            Ok(()) => true,
            Err(error) => {
                Self::emit_configure_failed(rt, &format!("embedded layer failed to recover lost Apple GPU {context}: {error}"));
                false
            }
        }
    }
}

impl<S: 'static> LayerHost<S> {
    /// Attaches a new Rune runtime and opaque Metal surface to `layer` (`CAMetalLayer *`),
    /// blending in sRGB space (`srgb_blend = true`, matching Apple's native text compositing).
    ///
    /// Use [`Self::from_core_animation_layer_with_options`] to configure an opt-in transparent
    /// `CAMetalLayer`.
    ///
    /// # Safety
    /// `layer` must be a valid `CAMetalLayer` pointer that outlives this `LayerHost` (until
    /// [`Self::detach_surface`] or drop), and surface creation / presentation must run on a
    /// thread allowed to touch that layer (the UI thread).
    pub unsafe fn from_core_animation_layer(
        layer: *mut c_void,
        spec: &AppSpec<S>,
        state: S,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
    ) -> Result<Self, String> {
        // SAFETY: caller upholds `from_core_animation_layer`'s safety contract.
        unsafe {
            Self::from_core_animation_layer_inner(
                layer,
                spec,
                Box::new(state),
                viewport,
                scale,
                dark,
                wake,
                None,
                false,
                crate::WideColorBlend::Linear,
                crate::WideColorDepth::Float16,
                LayerHostOptions::default(),
            )
        }
        .map_err(String::from)
    }

    /// Attaches a new Rune runtime and Metal surface to `layer` (`CAMetalLayer *`) configured
    /// with `options` (for example `LayerHostOptions::default().transparent(true)`).
    ///
    /// # Safety
    /// `layer` must be a valid `CAMetalLayer` pointer that outlives this `LayerHost` (until
    /// [`Self::detach_surface`] or drop), and surface creation / presentation must run on a
    /// thread allowed to touch that layer (the UI thread).
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn from_core_animation_layer_with_options(
        layer: *mut c_void,
        spec: &AppSpec<S>,
        state: S,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
        options: LayerHostOptions,
    ) -> Result<Self, EmbedError> {
        // SAFETY: caller upholds `from_core_animation_layer_with_options`'s safety contract.
        unsafe {
            Self::from_core_animation_layer_inner(
                layer,
                spec,
                Box::new(state),
                viewport,
                scale,
                dark,
                wake,
                None,
                false,
                crate::WideColorBlend::Linear,
                crate::WideColorDepth::Float16,
                options,
            )
        }
    }

    #[cfg(all(test, target_os = "macos"))]
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn from_core_animation_layer_configured(
        layer: *mut c_void,
        spec: &AppSpec<S>,
        state: Box<S>,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
        config: Option<crate::app::RuntimeConfig<S>>,
    ) -> Result<Self, String> {
        // SAFETY: caller upholds `from_core_animation_layer_inner`'s safety contract.
        unsafe {
            Self::from_core_animation_layer_inner(
                layer,
                spec,
                state,
                viewport,
                scale,
                dark,
                wake,
                config,
                false,
                crate::WideColorBlend::Linear,
                crate::WideColorDepth::Float16,
                LayerHostOptions::default(),
            )
        }
        .map_err(String::from)
    }

    #[cfg(any(target_os = "ios", all(test, target_os = "macos")))]
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn from_core_animation_layer_configured_with(
        layer: *mut c_void,
        spec: &AppSpec<S>,
        state: Box<S>,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
        config: Option<crate::app::RuntimeConfig<S>>,
        wide_color: bool,
        wide_color_blend: crate::WideColorBlend,
        wide_color_depth: crate::WideColorDepth,
        frame_latency: Option<u32>,
    ) -> Result<Self, String> {
        let options = match frame_latency {
            Some(frames) => LayerHostOptions::default().frame_latency(frames),
            None => LayerHostOptions::default(),
        };
        // SAFETY: caller upholds `from_core_animation_layer_inner`'s safety contract.
        unsafe {
            Self::from_core_animation_layer_inner(
                layer,
                spec,
                state,
                viewport,
                scale,
                dark,
                wake,
                config,
                wide_color,
                wide_color_blend,
                wide_color_depth,
                options,
            )
        }
        .map_err(String::from)
    }

    /// Attaches a configured [`App`](crate::App) and Metal surface to `layer` (`CAMetalLayer *`),
    /// forwarding runtime settings and hooks (`recover_panics`, `recover_panics_with`, `on_panic`,
    /// `capture_panic_location`, `srgb_blend`, input/visibility hooks, etc.), wide-color settings,
    /// swap-chain frame latency (`App::frame_latency`), transparency (`App::transparent`), color
    /// scheme, and any attached [`Compositor`](crate::compose::Compositor).
    ///
    /// Window-shell lifecycle hooks (`on_window`, `on_ready`, `on_close`, `on_quit`, etc.) stay
    /// host-owned and are not invoked by `LayerHost`. Use [`App::new_with`](crate::App::new_with)
    /// when passing prebuilt state.
    ///
    /// # Safety
    /// `layer` must be a valid `CAMetalLayer` pointer that outlives this `LayerHost` (until
    /// [`Self::detach_surface`] or drop), and surface creation / presentation must run on a
    /// thread allowed to touch that layer (the UI thread).
    pub unsafe fn from_core_animation_layer_app(
        layer: *mut c_void,
        app: crate::App<S>,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
    ) -> Result<Self, EmbedError> {
        // SAFETY: caller upholds `from_core_animation_layer_app`'s safety contract.
        unsafe {
            Self::from_core_animation_layer_app_with_options(
                layer,
                app,
                viewport,
                scale,
                dark,
                wake,
                LayerHostOptions::default(),
            )
        }
    }

    /// Like [`Self::from_core_animation_layer_app`], also applying [`LayerHostOptions`]
    /// (transparency is enabled if either `options.transparent(true)` or `app.transparent(true)`
    /// was requested).
    ///
    /// # Safety
    /// `layer` must be a valid `CAMetalLayer` pointer that outlives this `LayerHost` (until
    /// [`Self::detach_surface`] or drop), and surface creation / presentation must run on a
    /// thread allowed to touch that layer (the UI thread).
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn from_core_animation_layer_app_with_options(
        layer: *mut c_void,
        mut app: crate::App<S>,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
        options: LayerHostOptions,
    ) -> Result<Self, EmbedError> {
        let transparent = options.is_transparent() || app.window_options.transparent;
        let frame_latency = options.requested_frame_latency().or(app.frame_latency);
        let wide_color = app.wide_color;
        let wide_color_blend = app.wide_color_blend;
        let wide_color_depth = app.wide_color_depth;
        let color_scheme = app.color_scheme;
        let compositor = app.compositor.take();
        let observability = app.observability.take();
        // Create the native surface before running `App::init` so invalid pointers or unsupported
        // surface options fail fast without constructing app state.
        // SAFETY: caller guarantees `layer` is a valid `CAMetalLayer` pointer until detached.
        let (core, size, scale, now) = unsafe {
            LayerHostCore::from_core_animation_layer_with(
                layer, viewport, scale, wide_color, wide_color_blend, wide_color_depth, transparent, frame_latency,
            )
        }?;
        let (spec, state, _shared, runtime_config) = app.into_parts(None);
        let eff_dark = color_scheme.effective_dark(crate::ColorScheme::System, dark);
        let mut host = Self::finish_apple_host(
            core,
            &spec,
            state,
            size,
            scale,
            eff_dark,
            wake,
            Some(runtime_config),
            wide_color_depth,
            now,
        );
        host.rt.core_mut().host.set_color_scheme(color_scheme);
        host.set_observability(observability, None);
        if let Some(compositor) = compositor {
            host.set_boxed_compositor(compositor);
        }
        Ok(host)
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn from_core_animation_layer_inner(
        layer: *mut c_void,
        spec: &AppSpec<S>,
        state: Box<S>,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
        config: Option<crate::app::RuntimeConfig<S>>,
        wide_color: bool,
        wide_color_blend: crate::WideColorBlend,
        wide_color_depth: crate::WideColorDepth,
        options: LayerHostOptions,
    ) -> Result<Self, EmbedError> {
        // SAFETY: caller guarantees `layer` is a valid `CAMetalLayer` pointer until detached.
        let (core, size, scale, now) = unsafe {
            LayerHostCore::from_core_animation_layer_with(
                layer,
                viewport,
                scale,
                wide_color,
                wide_color_blend,
                wide_color_depth,
                options.is_transparent(),
                options.requested_frame_latency(),
            )
        }?;
        Ok(Self::finish_apple_host(
            core, spec, state, size, scale, dark, wake, config, wide_color_depth, now,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_apple_host(
        mut core: Box<LayerHostCore>,
        spec: &AppSpec<S>,
        state: Box<S>,
        size: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
        config: Option<crate::app::RuntimeConfig<S>>,
        wide_color_depth: crate::WideColorDepth,
        now: Instant,
    ) -> Self {
        let host_wake = wake.clone();
        #[cfg(target_os = "ios")]
        let (text_scale_wake, hour_cycle_wake) = (wake.clone(), wake.clone());
        let mut rt = runtime_for_configured(spec, state, size, Env::new(dark, scale), wake, config);
        #[cfg(target_os = "ios")]
        {
            rt.set_touch_controls(true);
            rt.core_mut().host.open_urls_natively = true;
            rt.core_mut().host.text_menus = true;
            let text_scale = crate::platform::text_scale::current();
            core.last_system_text_scale = text_scale;
            rt.set_system_text_scale(text_scale);
            let hc = crate::platform::hour_cycle::current();
            core.last_system_hour_cycle = hc;
            rt.core_mut().sync_os_hour_cycle(hc);
            rt.set_system_reduced_motion(crate::platform::preferences::reduced_motion());
            rt.set_system_increased_contrast(crate::platform::preferences::increased_contrast_with(false));
            rt.set_system_reduced_transparency(crate::platform::preferences::reduced_transparency());
            rt.set_bold_text(crate::platform::preferences::bold_text());
            rt.set_button_shapes(crate::platform::preferences::button_shapes());
            rt.set_differentiate_without_color(crate::platform::preferences::differentiate_without_color());
            rt.set_invert_colors(crate::platform::preferences::invert_colors());
            rt.set_system_accent(crate::system_accent());
            crate::platform::text_scale::follow_waker(text_scale_wake);
            crate::platform::hour_cycle::follow_waker(hour_cycle_wake);
        }
        rt.set_wide_color_depth(wide_color_depth);
        core.configure_runtime(rt.core_mut(), now);
        let mut frame_capture = crate::frame::capture::CaptureClient::default();
        frame_capture.connect(host_wake.clone());
        Self { core, compositor: None, clipboard: None, frame_capture, observability: Default::default(), stage_seq: 0, wake: host_wake, rt }
    }

    /// Reattaches a fresh `CAMetalLayer *` after [`Self::detach_surface`], keeping the existing
    /// [`Runtime`](crate::Runtime), app state, transparency, and frame-latency options intact.
    ///
    /// # Safety
    /// `layer` must be a valid `CAMetalLayer` pointer that outlives the attached surface until
    /// the next [`Self::detach_surface`] or drop.
    pub unsafe fn attach_core_animation_layer(
        &mut self,
        layer: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<(), String> {
        let comp = &mut self.compositor;
        // SAFETY: caller upholds `attach_core_animation_layer`'s safety contract.
        unsafe {
            self.core.attach_core_animation_layer(
                self.rt.core_mut(),
                layer,
                viewport,
                scale,
                &mut || if let Some(c) = comp.as_mut() { c.release_gpu(); },
            )
        }
    }

    /// Flushes clipboard work while reading interactive pastes synchronously on the UIKit main
    /// thread so iOS 16+ honors active user-initiated paste authorization (`paste:` / Cmd+V) and
    /// suppresses the system "Allow Paste" alert. Routes through normal `flush_clipboard` when a
    /// `MemoryClipboard` is installed so headless tests never touch `UIPasteboard`.
    #[cfg(target_os = "ios")]
    pub(crate) fn flush_clipboard_with_sync_paste(
        &mut self,
        reply_sender: &std::sync::mpsc::Sender<crate::clipboard::Reply>,
    ) {
        if self.rt.core().has_memory_clipboard() {
            self.flush_clipboard();
            return;
        }
        if self.clipboard.is_none() {
            return;
        }
        let pastes = self.rt.core_mut().take_paste_requests();
        // Flush any copy/clear/read work first so same-turn writes bump `in_flight_writes` and
        // preserve strict FIFO `Write -> Read` ordering.
        self.flush_clipboard();
        if pastes.is_empty() {
            return;
        }
        let mut delivered_immediate = false;
        for paste in pastes {
            let forms = self.rt.core().paste_forms(paste.target.as_deref());
            let purpose = crate::clipboard::Purpose::PasteQueued { id: paste.id, forms };
            match rune_transfer::clipboard::try_read_ios_paste_sync(
                purpose,
                reply_sender.clone(),
                self.wake.clone(),
            ) {
                rune_transfer::clipboard::IosSyncPaste::Immediate(content) => {
                    delivered_immediate |= self.rt.core_mut().complete_paste(paste.id, content);
                }
                rune_transfer::clipboard::IosSyncPaste::Queued => {}
            }
        }
        if delivered_immediate {
            (self.wake)();
        }
    }

    /// Drains asynchronous replies queued by [`Self::flush_clipboard_with_sync_paste`] when the
    /// clipboard worker was running (for `own_pills` reconciliation or FIFO `Write -> Read`).
    #[cfg(target_os = "ios")]
    pub(crate) fn receive_ios_sync_paste(
        &mut self,
        replies: &std::sync::mpsc::Receiver<crate::clipboard::Reply>,
    ) -> bool {
        let mut received = false;
        for reply in replies.try_iter() {
            match reply {
                crate::clipboard::Reply::Content {
                    purpose: crate::clipboard::Purpose::PasteQueued { id, .. },
                    content,
                } => {
                    received |= self.rt.core_mut().paste_result_queued(id, Some(content));
                }
                crate::clipboard::Reply::PasteEmpty { id } => {
                    received |= self.rt.core_mut().paste_result_queued(id, None);
                }
                _ => {}
            }
        }
        received
    }
}

pub(super) fn sync_embed_copy_src(
    gpu: &Gpu,
    attached: Option<(&rune_gpu::Surface<'_>, &mut rune_gpu::SurfaceConfiguration, &mut crate::window::MetalCopySrc)>,
    damage: &mut EmbedDamage,
    instances: &[crate::render::Instance],
    has_compositor: bool,
    has_pending_captures: bool,
) -> bool {
    let Some((surface, config, copy_src)) = attached else { return true };
    let size = (config.width, config.height);
    match crate::window::sync_metal_copy_src_before_acquire(
        surface,
        gpu,
        config,
        copy_src,
        || crate::window::frame_needs_drawable_copy_src(instances, size, has_compositor, has_pending_captures, false),
        None,
    ) {
        Ok(reconfigured) => {
            if reconfigured {
                damage.reset();
            }
            true
        }
        Err(error) => {
            let msg = format!("embedded layer surface refused COPY_SRC reconfiguration: {error}");
            eprintln!("rune: {msg}");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Surface,
                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback,
                None,
                &msg,
            );
            false
        }
    }
}

pub(super) fn embed_needs_copy_src_upgrade(
    gpu: &Gpu,
    attached: Option<(&rune_gpu::SurfaceConfiguration, crate::window::MetalCopySrc)>,
    instances: &[crate::render::Instance],
    has_compositor: bool,
    has_pending_captures: bool,
) -> bool {
    let Some((config, copy_src)) = attached else { return false };
    gpu.backend() == rune_gpu::Backend::Metal
        && copy_src.needs_post_step_check()
        && crate::window::frame_needs_drawable_copy_src(
            instances,
            (config.width, config.height),
            has_compositor,
            has_pending_captures,
            false,
        )
}

pub(super) fn upgrade_embed_copy_src(
    gpu: &Gpu,
    attached: Option<(&rune_gpu::Surface<'_>, &mut rune_gpu::SurfaceConfiguration, &mut crate::window::MetalCopySrc)>,
    damage: &mut EmbedDamage,
) -> bool {
    let Some((surface, config, copy_src)) = attached else { return false };
    match crate::window::upgrade_metal_copy_src(surface, gpu, config, copy_src, None) {
        Ok(reconfigured) => {
            if reconfigured {
                damage.reset();
            }
            true
        }
        Err(error) => {
            let msg = format!("embedded layer surface refused COPY_SRC upgrade: {error}");
            eprintln!("rune: {msg}");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Surface,
                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback,
                None,
                &msg,
            );
            false
        }
    }
}

pub(super) fn settle_embed_copy_src(
    attached: Option<(&rune_gpu::SurfaceConfiguration, &mut crate::window::MetalCopySrc)>,
    instances: &[crate::render::Instance],
    has_compositor: bool,
    had_pending_captures: bool,
) {
    let Some((config, copy_src)) = attached else { return };
    if copy_src.tracks_presented() {
        let used = crate::window::frame_needs_drawable_copy_src(
            instances,
            (config.width, config.height),
            has_compositor,
            had_pending_captures,
            false,
        );
        copy_src.note_presented(used);
    }
}

#[cfg(all(test, target_os = "macos"))]
#[path = "apple_tests.rs"]
mod tests;
