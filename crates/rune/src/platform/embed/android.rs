//! Android `ANativeWindow` surface attachment and Vulkan-to-GLES fallback for [`LayerHost`].

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr::NonNull;

use crate::platform::embed_frame::EmbedSurfaceEvent;
use crate::render::Renderer;
use crate::runtime::{Env, RuntimeCore, Waker};
use crate::time::Instant;
use crate::app::{AppSpec, runtime_for_configured};

use super::{AttachedSurface, EmbedError, LayerHost, LayerHostCore, LayerHostOptions};

pub(crate) unsafe fn create_android_surface(
    instance: &rune_gpu::Instance,
    native_window: *mut c_void,
) -> Result<rune_gpu::Surface<'static>, String> {
    use raw_window_handle::{
        AndroidDisplayHandle, AndroidNdkWindowHandle, RawDisplayHandle, RawWindowHandle,
    };
    let window = NonNull::new(native_window)
        .ok_or_else(|| "null ANativeWindow pointer".to_owned())?;
    let target = rune_gpu::SurfaceTargetUnsafe::RawHandle {
        raw_display_handle: Some(RawDisplayHandle::Android(AndroidDisplayHandle::new())),
        raw_window_handle: RawWindowHandle::AndroidNdk(AndroidNdkWindowHandle::new(window)),
    };
    // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*` that outlives
    // the returned surface until `LayerHost::detach_surface` or `LayerHost` drop.
    unsafe {
        instance
            .create_surface_unsafe(target)
            .map_err(|e| format!("create_surface_unsafe(AndroidNdk): {e}"))
    }
}

impl LayerHostCore {
    #[allow(clippy::too_many_arguments)]
    unsafe fn from_native_window_with(
        native_window: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
        wide_color: bool,
        wide_color_blend: crate::WideColorBlend,
        wide_color_depth: crate::WideColorDepth,
        transparent: bool,
        frame_latency: Option<u32>,
        features: rune_gpu::Features,
        initial_gpu: Option<std::sync::Arc<crate::render::Gpu>>,
    ) -> Result<(Box<Self>, (f32, f32), f32, Instant), EmbedError> {
        let explicit_gpu = initial_gpu.is_some();
        let mut last_embed_err: Option<EmbedError> = None;
        // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*` outliving this surface until detached.
        let acquired = unsafe {
            crate::platform::android::prewarm::gpu_and_surface_configured(
                native_window,
                transparent,
                features,
                initial_gpu,
                |gpu, surface| {
                    match Self::configure_embed_surface(
                        gpu,
                        surface,
                        viewport,
                        scale,
                        true,
                        wide_color,
                        wide_color_blend,
                        wide_color_depth,
                        transparent,
                        frame_latency,
                        "embedded native surface has no supported wgpu surface configuration",
                    ) {
                        Ok(configured) => {
                            last_embed_err = None;
                            Ok(configured)
                        }
                        Err(err) => {
                            let msg = err.to_string();
                            last_embed_err = Some(err);
                            Err(msg)
                        }
                    }
                },
            )
        }
        .map_err(|msg| last_embed_err.unwrap_or(EmbedError::Surface(msg)))?;
        let (config, vp, srgb_blend) = acquired.configured;
        let (mut core, size, scale, now) = Self::finish_from_configured(
            acquired.gpu,
            acquired.surface,
            config,
            vp,
            srgb_blend,
            wide_color,
            wide_color_blend,
            wide_color_depth,
            transparent,
            frame_latency,
            features,
        )?;
        core.explicit_gpu = explicit_gpu;
        Ok((core, size, scale, now))
    }

    pub(super) unsafe fn attach_native_window(
        &mut self,
        rt: &mut RuntimeCore,
        native_window: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<bool, String> {
        // Drop any previous swapchain before creating a new surface.
        self.detach_surface();
        let (srgb_blend, wide_color, wide_color_blend, wide_color_depth, transparent, frame_latency) = (
            rt.srgb_blend(),
            self.wide_color,
            self.wide_color_blend,
            rt.wide_color_depth(),
            self.transparent,
            self.frame_latency,
        );
        // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*` outliving this surface until detached.
        let acquired = unsafe {
            crate::platform::android::prewarm::reattach_gpu_and_surface_configured(
                &self.gpu,
                self.explicit_gpu,
                self.has_presented,
                native_window,
                transparent,
                self.requested_features,
                |gpu, surface| {
                    Self::configure_embed_surface(
                        gpu,
                        surface,
                        viewport,
                        scale,
                        srgb_blend,
                        wide_color,
                        wide_color_blend,
                        wide_color_depth,
                        transparent,
                        frame_latency,
                        "Android ANativeWindow has no supported wgpu surface configuration",
                    )
                    .map_err(String::from)
                },
            )
        }?;
        let (config, vp, effective_srgb_blend) = acquired.configured;
        let target_format = crate::window::blend_target(config.format, effective_srgb_blend);
        if acquired.replaced_gpu {
            let mut renderer = Renderer::try_new(&acquired.gpu.device, target_format)?;
            renderer.attach_gpu(&acquired.gpu);
            rt.set_outline_gliding(acquired.gpu.outline_gliding());
            renderer.set_srgb_blend(effective_srgb_blend);
            if effective_srgb_blend != srgb_blend {
                rt.set_srgb_blend(effective_srgb_blend);
            }
            crate::window::rebuild_renderer_core(&acquired.gpu.device, &mut renderer, target_format, rt);
            rt.invalidate_text_atlas();
            rt.images.invalidate();
            self.gpu = acquired.gpu;
            self.renderer = renderer;
            self.has_presented = false;
        } else {
            if effective_srgb_blend != srgb_blend {
                rt.set_srgb_blend(effective_srgb_blend);
            }
            rt.set_outline_gliding(self.gpu.outline_gliding());
            crate::window::rebuild_renderer_core(&self.gpu.device, &mut self.renderer, target_format, rt);
        }
        self.wide_color_depth = wide_color_depth;
        self.surface = Some(AttachedSurface { surface: acquired.surface, config, pending_resize_px: None });
        self.damage.reset();
        self.surface_health.step(EmbedSurfaceEvent::Resized);
        self.suspended = vp.suspended;
        rt.set_viewport(vp.logical, vp.scale);
        Ok(acquired.replaced_gpu)
    }
}

impl<S: 'static> LayerHost<S> {
    /// Attaches a new Rune runtime and GPU surface to an Android `ANativeWindow *`.
    ///
    /// # Safety
    /// `native_window` must be a valid `ANativeWindow` pointer that outlives the attached
    /// surface (call [`Self::detach_surface`] before `ANativeWindow_release` or returning from
    /// `SurfaceHolder.Callback.surfaceDestroyed`).
    pub unsafe fn from_native_window(
        native_window: *mut c_void,
        spec: &AppSpec<S>,
        state: S,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
    ) -> Result<Self, String> {
        // SAFETY: caller upholds `from_native_window`'s safety contract.
        unsafe { Self::from_native_window_configured(native_window, spec, Box::new(state), viewport, scale, dark, wake, None) }
    }

    /// Attaches a configured [`App`](crate::App) and GPU surface to an Android `ANativeWindow *`,
    /// forwarding runtime settings and hooks (`recover_panics`, `recover_panics_with`, `on_panic`,
    /// `capture_panic_location`, `srgb_blend`, input/visibility hooks, etc.), wide-color settings,
    /// transparency (`App::transparent`), color scheme, and any attached [`Compositor`](crate::compose::Compositor).
    ///
    /// Window-shell lifecycle hooks (`on_window`, `on_ready`, `on_close`, `on_quit`, etc.) stay
    /// host-owned and are not invoked by `LayerHost`. Use [`App::new_with`](crate::App::new_with)
    /// when passing prebuilt state.
    ///
    /// # Safety
    /// `native_window` must be a valid `ANativeWindow` pointer that outlives the attached
    /// surface (call [`Self::detach_surface`] before `ANativeWindow_release` or returning from
    /// `SurfaceHolder.Callback.surfaceDestroyed`).
    pub unsafe fn from_native_window_app(
        native_window: *mut c_void,
        app: crate::App<S>,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
    ) -> Result<Self, EmbedError> {
        // SAFETY: caller upholds `from_native_window_app`'s safety contract.
        unsafe {
            Self::from_native_window_app_with_options(
                native_window,
                app,
                viewport,
                scale,
                dark,
                wake,
                LayerHostOptions::default(),
            )
        }
    }

    /// Like [`Self::from_native_window_app`], also applying [`LayerHostOptions`] (transparency is
    /// enabled if either `options.transparent(true)` or `app.transparent(true)` was requested).
    ///
    /// # Safety
    /// `native_window` must be a valid `ANativeWindow` pointer that outlives the attached
    /// surface (call [`Self::detach_surface`] before `ANativeWindow_release` or returning from
    /// `SurfaceHolder.Callback.surfaceDestroyed`).
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn from_native_window_app_with_options(
        native_window: *mut c_void,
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
        let initial_gpu = app.gpu.take().map(std::sync::Arc::new);
        let compositor = app.compositor.take();
        let features = compositor.as_ref().map_or(rune_gpu::Features::empty(), |c| c.features());
        let observability = app.observability.take();
        // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*` until detached.
        let (core, size, scale, now) = unsafe {
            LayerHostCore::from_native_window_with(
                native_window,
                viewport,
                scale,
                wide_color,
                wide_color_blend,
                wide_color_depth,
                transparent,
                frame_latency,
                features,
                initial_gpu,
            )
        }?;
        let (spec, state, _shared, runtime_config) = app.into_parts(None);
        let eff_dark = color_scheme.effective_dark(crate::ColorScheme::System, dark);
        let mut host = Self::finish_android_host(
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
    pub(crate) unsafe fn from_native_window_configured(
        native_window: *mut c_void,
        spec: &AppSpec<S>,
        state: Box<S>,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
        config: Option<crate::app::RuntimeConfig<S>>,
    ) -> Result<Self, String> {
        // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*` until detached.
        let (core, size, scale, now) = unsafe {
            LayerHostCore::from_native_window_with(
                native_window,
                viewport,
                scale,
                false,
                crate::WideColorBlend::Linear,
                crate::WideColorDepth::Float16,
                false,
                None,
                rune_gpu::Features::empty(),
                None,
            )
        }
        .map_err(String::from)?;
        Ok(Self::finish_android_host(
            core,
            spec,
            state,
            size,
            scale,
            dark,
            wake,
            config,
            crate::WideColorDepth::Float16,
            now,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_android_host(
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
        let mut rt = runtime_for_configured(spec, state, size, Env::new(dark, scale), wake, config);
        rt.set_touch_controls(true);
        rt.core_mut().host.open_urls_natively = true;
        rt.core_mut().host.text_menus = true;
        rt.set_system_reduced_transparency(crate::platform::preferences::reduced_transparency());
        rt.set_system_accent(crate::system_accent());
        rt.set_wide_color_depth(wide_color_depth);
        core.configure_runtime(rt.core_mut(), now);
        let mut frame_capture = crate::frame::capture::CaptureClient::default();
        frame_capture.connect(host_wake.clone());
        Self { core, compositor: None, clipboard: None, frame_capture, observability: Default::default(), wake: host_wake, rt }
    }

    /// Reattaches a fresh Android `ANativeWindow *` after [`Self::detach_surface`], keeping
    /// the existing [`Runtime`](crate::Runtime) and app state intact.
    ///
    /// # Safety
    /// `native_window` must be a valid `ANativeWindow` pointer that outlives the attached
    /// surface until the next [`Self::detach_surface`] or drop.
    pub unsafe fn attach_native_window(
        &mut self,
        native_window: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<(), String> {
        // SAFETY: caller upholds `attach_native_window`'s safety contract.
        let gpu_replaced = unsafe {
            self.core.attach_native_window(self.rt.core_mut(), native_window, viewport, scale)
        }?;
        if gpu_replaced && let Some(c) = self.compositor.as_mut() {
            c.release_gpu();
        }
        Ok(())
    }
}