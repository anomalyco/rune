//! Embedded GPU surface host for native views that own their own window and frame loop:
//! `CAMetalLayer` on Apple, `ANativeWindow` on Android, and raw window handles (`HWND`, Xlib,
//! Xcb, or Wayland) on Windows, Linux, and the BSDs.

#![allow(unsafe_code)]

#[cfg(any(target_vendor = "apple", target_os = "android"))]
use std::ffi::c_void;
#[cfg(target_os = "android")]
use std::ptr::NonNull;
#[cfg(target_vendor = "apple")]
use std::sync::OnceLock;
use std::sync::Arc;

use crate::compose::Compositor;
use crate::frame::compositor::{self, CompositorArgs};
use crate::frame::clock::FrameClock;
use crate::frame::host_step::{self, Acquire};
use crate::platform::embed_frame::{self, EmbedDamage, EmbedDamageTarget, EmbedSurface, EmbedSurfaceEvent, EmbedSurfaceHealth, FrameSummary};
use crate::render::{Gpu, Renderer};
use crate::runtime::{AppDriver, Env, Runtime, RuntimeCore, Waker};
use crate::time::Instant;
use crate::tooling::AppSpec;
#[cfg(any(target_vendor = "apple", desktop_embed))]
use crate::tooling::runtime_for;
#[cfg(any(target_vendor = "apple", target_os = "android"))]
use crate::tooling::runtime_for_configured;
use crate::window::Missed;

#[cfg(target_vendor = "apple")]
static SHARED_GPU: OnceLock<Result<Arc<Gpu>, String>> = OnceLock::new();

#[cfg(target_vendor = "apple")]
fn shared_gpu() -> Result<Arc<Gpu>, String> {
    SHARED_GPU
        .get_or_init(|| Gpu::try_for_display(Gpu::instance(), wgpu::Features::empty()).map(Arc::new))
        .clone()
}

#[cfg(target_os = "android")]
pub(crate) unsafe fn create_android_surface(
    instance: &wgpu::Instance,
    native_window: *mut c_void,
) -> Result<wgpu::Surface<'static>, String> {
    use winit::raw_window_handle::{
        AndroidDisplayHandle, AndroidNdkWindowHandle, RawDisplayHandle, RawWindowHandle,
    };
    let window = NonNull::new(native_window)
        .ok_or_else(|| "null ANativeWindow pointer".to_owned())?;
    let target = wgpu::SurfaceTargetUnsafe::RawHandle {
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

#[cfg(target_os = "android")]
pub(crate) unsafe fn android_gpu_and_surface(
    native_window: *mut c_void,
    transparent: bool,
) -> Result<(Arc<Gpu>, wgpu::Surface<'static>), String> {
    // SAFETY: caller upholds `native_window` validity for the returned surface's lifetime.
    unsafe { crate::platform::android::prewarm::gpu_and_surface(native_window, transparent) }
}

/// Warms the shared Metal device and compiles the default `Bgra8Unorm` uber pipeline on a
/// background thread so the first embedded `LayerHost` opens without shader-compile latency.
///
/// Safe and cheap to call multiple times (only the first call starts background work). On iOS,
/// `App::run` calls this automatically before `UIApplicationMain` unless skipped by
/// `CpuFirst::Only` / `RUNE_CPU_FIRST=only` or `App::with_gpu`.
#[cfg(target_vendor = "apple")]
pub fn prewarm() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        std::thread::Builder::new().name("rune-embed-prewarm".into()).spawn(|| {
            if let Ok(gpu) = shared_gpu() {
                Renderer::try_new(&gpu.device, wgpu::TextureFormat::Bgra8Unorm).ok();
            }
        }).ok();
    });
}

/// Warms the shared Android GPU device (without a surface) and compiles the default `Rgba8Unorm`
/// renderer on a background thread so the first Android page or embedded `LayerHost` avoids
/// cold pipeline-compile latency when its `ANativeWindow` arrives.
///
/// Safe and cheap to call multiple times (only the first call starts background work) and
/// panic-safe. `App::run` and `run_windows` call this automatically inside `nativeInit` (after
/// Android's cache directory is captured) unless skipped by `CpuFirst::Only` /
/// `RUNE_CPU_FIRST=only` or `App::with_gpu`.
#[cfg(target_os = "android")]
pub fn prewarm() {
    crate::platform::android::prewarm::start();
}

/// Outcome of one [`LayerHost::frame`] pass.
#[derive(Clone, Copy, Debug, Default)]
pub struct EmbedFrame {
    /// Whether a drawable was acquired and presented.
    pub drew: bool,
    /// True while springs, reveals, pending input or live bindings need another display-link tick.
    pub animating: bool,
    /// Seconds until the next scheduled timer wake (`None` when none is pending).
    pub wake_after_secs: Option<f64>,
    /// CPU time spent stepping layout/motion and encoding GPU work, in microseconds.
    pub cpu_us: u64,
}

const _: fn() = || { fn assert_copy<T: Copy>() {} assert_copy::<EmbedFrame>(); };

impl From<FrameSummary> for EmbedFrame {
    fn from(s: FrameSummary) -> Self {
        Self { drew: s.drew, animating: s.animating, wake_after_secs: s.wake_after_secs, cpu_us: s.cpu_us }
    }
}

pub(crate) struct PreparedEmbedFrame {
    frame: wgpu::SurfaceTexture,
    target: wgpu::TextureView,
    encoder: wgpu::CommandEncoder,
    size: (u32, u32),
    format: wgpu::TextureFormat,
}

struct AttachedSurface {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    #[cfg(target_vendor = "apple")]
    copy_src: crate::window::MetalCopySrc,
}

struct LayerHostCore {
    gpu: Arc<Gpu>,
    surface: Option<AttachedSurface>,
    renderer: Renderer,
    damage: EmbedDamage,
    clock: FrameClock,
    suspended: bool,
    wide_color: bool,
    wide_color_blend: crate::WideColorBlend,
    surface_health: EmbedSurfaceHealth,
    #[cfg(target_os = "ios")]
    last_system_text_scale: f32,
}

impl LayerHostCore {
    fn from_gpu_and_surface(
        gpu: Arc<Gpu>,
        surface: wgpu::Surface<'static>,
        viewport: (f32, f32),
        scale: f32,
        wide_color: bool,
        wide_color_blend: crate::WideColorBlend,
    ) -> Result<(Self, (f32, f32), f32, Instant), String> {
        let vp = embed_frame::sanitize_embed_viewport(viewport, scale, gpu.device.limits().max_texture_dimension_2d);
        let ((px_w, px_h), scale) = (vp.px, vp.scale);
        let requested_srgb_blend = true;
        let (config, _) = crate::window::surface_config_with_blend(
            &surface, &gpu.adapter, (px_w, px_h), requested_srgb_blend, false, wide_color, wide_color_blend, true,
        )
        .ok_or_else(|| "embedded native surface has no supported wgpu surface configuration".to_owned())?;
        crate::window::configure(&surface, &gpu, &config)?;
        let srgb_blend = crate::window::effective_srgb_blend_for_config(&config, requested_srgb_blend);
        let target_format = crate::window::blend_target(config.format, srgb_blend);
        #[cfg(target_os = "android")]
        let mut renderer = match crate::platform::android::prewarm::take_renderer(&gpu, target_format) {
            Some(prewarmed) => prewarmed,
            None => Renderer::try_new(&gpu.device, target_format)?,
        };
        #[cfg(not(target_os = "android"))]
        let mut renderer = Renderer::try_new(&gpu.device, target_format)?;
        renderer.attach_gpu(&gpu);
        renderer.set_srgb_blend(srgb_blend);
        let now = crate::time::now();
        let core = Self {
            gpu,
            surface: Some(AttachedSurface { surface, config, #[cfg(target_vendor = "apple")] copy_src: Default::default() }),
            renderer,
            damage: EmbedDamage::default(),
            clock: FrameClock::new(now),
            suspended: vp.suspended,
            wide_color,
            wide_color_blend,
            surface_health: EmbedSurfaceHealth::default(),
            #[cfg(target_os = "ios")]
            last_system_text_scale: crate::platform::text_scale::DEFAULT,
        };
        Ok((core, vp.logical, scale, now))
    }

    #[cfg(all(test, target_os = "macos"))]
    unsafe fn from_core_animation_layer(
        layer: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<(Self, (f32, f32), f32, Instant), String> {
        // SAFETY: caller upholds `from_core_animation_layer_with`'s safety contract.
        unsafe { Self::from_core_animation_layer_with(layer, viewport, scale, false, crate::WideColorBlend::Linear) }
    }

    #[cfg(target_vendor = "apple")]
    unsafe fn from_core_animation_layer_with(
        layer: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
        wide_color: bool,
        wide_color_blend: crate::WideColorBlend,
    ) -> Result<(Self, (f32, f32), f32, Instant), String> {
        if layer.is_null() {
            return Err("null CAMetalLayer pointer".into());
        }
        let gpu = shared_gpu()?;
        // SAFETY: caller guarantees non-null `layer` is a valid `CAMetalLayer` outliving this surface on an allowed thread.
        let surface = unsafe {
            gpu.instance
                .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(layer))
                .map_err(|e| format!("create_surface_unsafe: {e}"))?
        };
        Self::from_gpu_and_surface(gpu, surface, viewport, scale, wide_color, wide_color_blend)
    }

    #[cfg(target_os = "android")]
    unsafe fn from_native_window(
        native_window: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<(Self, (f32, f32), f32, Instant), String> {
        // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*` outliving this surface until detached.
        let (gpu, surface) = unsafe { android_gpu_and_surface(native_window, false) }?;
        Self::from_gpu_and_surface(gpu, surface, viewport, scale, false, crate::WideColorBlend::Linear)
    }

    /// Readies `rt` for this host. Its blend mode is the runtime's own (sRGB unless the app asked
    /// for `App::srgb_blend(false)`): a surface made for sRGB blending is reconfigured for linear
    /// here, before the first frame, rather than the runtime being switched to match it.
    fn configure_runtime(&mut self, rt: &mut RuntimeCore, now: Instant) {
        rt.set_os_drag(false);
        rt.set_pointer_lock_supported(false);
        rt.wall_start = Some(now);
        rt.frame.set_record_events(false);
        let Some(attached) = &self.surface else { return };
        if crate::window::is_wide_color_config(&attached.config)
            && (self.wide_color_blend == crate::WideColorBlend::Linear
                || attached.config.color_space == wgpu::SurfaceColorSpace::ExtendedSrgbLinear)
        {
            rt.set_srgb_blend(false);
        }
        if rt.srgb_blend() == self.renderer.srgb_blend() {
            let target_format = crate::window::blend_target(attached.config.format, rt.srgb_blend());
            crate::window::rebuild_renderer_core(&self.gpu.device, &mut self.renderer, target_format, rt);
        } else if !self.reblend(rt) {
            eprintln!("rune: embedded layer surface could not follow the runtime's blend mode");
        }
    }

    fn detach_surface(&mut self) { self.surface = None; self.suspended = true; self.damage.reset(); }

    fn attach_surface(
        &mut self,
        rt: &mut RuntimeCore,
        surface: wgpu::Surface<'static>,
        viewport: (f32, f32),
        scale: f32,
        unsupported_msg: &'static str,
    ) -> Result<(), String> {
        let vp = embed_frame::sanitize_embed_viewport(viewport, scale, self.gpu.device.limits().max_texture_dimension_2d);
        let ((px_w, px_h), scale) = (vp.px, vp.scale);
        let srgb_blend = rt.srgb_blend();
        let (config, _) = crate::window::surface_config_with_blend(
            &surface, &self.gpu.adapter, (px_w, px_h), srgb_blend, false, self.wide_color, self.wide_color_blend, true,
        )
        .ok_or_else(|| unsupported_msg.to_owned())?;
        crate::window::configure(&surface, &self.gpu, &config)?;
        let effective_srgb_blend = crate::window::effective_srgb_blend_for_config(&config, srgb_blend);
        if effective_srgb_blend != srgb_blend { rt.set_srgb_blend(effective_srgb_blend); }
        let target_format = crate::window::blend_target(config.format, effective_srgb_blend);
        crate::window::rebuild_renderer_core(&self.gpu.device, &mut self.renderer, target_format, rt);
        self.surface = Some(AttachedSurface { surface, config, #[cfg(target_vendor = "apple")] copy_src: Default::default() });
        self.damage.reset();
        self.surface_health.step(EmbedSurfaceEvent::Resized);
        self.suspended = vp.suspended;
        rt.set_viewport(vp.logical, scale);
        Ok(())
    }

    #[cfg(target_vendor = "apple")]
    unsafe fn attach_core_animation_layer(
        &mut self,
        rt: &mut RuntimeCore,
        layer: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<(), String> {
        if layer.is_null() {
            return Err("null CAMetalLayer pointer".into());
        }
        // Drop any previous swapchain before creating a new surface.
        self.detach_surface();
        // SAFETY: caller guarantees non-null `layer` is a valid `CAMetalLayer` outliving this surface.
        let surface = unsafe {
            self.gpu
                .instance
                .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(layer))
                .map_err(|e| format!("create_surface_unsafe: {e}"))?
        };
        self.attach_surface(rt, surface, viewport, scale, "CAMetalLayer has no supported wgpu surface configuration")
    }

    #[cfg(target_os = "android")]
    unsafe fn attach_native_window(
        &mut self,
        rt: &mut RuntimeCore,
        native_window: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<(), String> {
        // Drop any previous swapchain before creating a new surface.
        self.detach_surface();
        // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*` outliving this surface until detached.
        let surface = unsafe { create_android_surface(&self.gpu.instance, native_window) }?;
        self.attach_surface(rt, surface, viewport, scale, "Android ANativeWindow has no supported wgpu surface configuration")
    }

    fn resize(&mut self, rt: &mut RuntimeCore, viewport: (f32, f32), scale: f32) {
        let vp = embed_frame::sanitize_embed_viewport(viewport, scale, self.gpu.device.limits().max_texture_dimension_2d);
        if vp.suspended { self.suspended = true; self.damage.reset(); return; }
        let ((px_w, px_h), scale) = (vp.px, vp.scale);
        let mut reset = rt.env.scale.to_bits() != scale.to_bits();
        if let Some(attached) = &mut self.surface {
            self.suspended = false;
            self.surface_health.step(EmbedSurfaceEvent::Resized);
            if attached.config.width != px_w || attached.config.height != px_h {
                (attached.config.width, attached.config.height, reset) = (px_w, px_h, true);
                if let Err(error) = crate::window::configure(&attached.surface, &self.gpu, &attached.config) {
                    eprintln!("rune: embedded layer surface refused its new size: {error}");
                }
            }
        }
        if reset { self.damage.reset(); }
        rt.set_viewport((px_w as f32 / scale, px_h as f32 / scale), scale);
    }

    /// Acquires the next drawable, reconfiguring and retrying once on `Outdated`/`Lost`.
    fn acquire(&mut self) -> Acquire<wgpu::SurfaceTexture> {
        let Some(attached) = &self.surface else {
            return Acquire::Missed(Missed::Unconfigured);
        };
        if attached.config.width == 0 || attached.config.height == 0 {
            return Acquire::Missed(Missed::Occluded);
        }
        let mut retries = 1u8;
        loop {
            match attached.surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => return Acquire::Ready(f),
                wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                    self.damage.reset();
                    if let Err(error) = crate::window::configure(&attached.surface, &self.gpu, &attached.config) {
                        eprintln!("rune: embedded layer surface refused reconfiguration: {error}");
                        return Acquire::Missed(Missed::Unconfigured);
                    }
                    if retries == 0 { return Acquire::Missed(Missed::Outdated); }
                    retries -= 1;
                }
                _ => return Acquire::Missed(Missed::Timeout),
            }
        }
    }

    fn reblend(&mut self, rt: &mut RuntimeCore) -> bool {
        let Some(attached) = &mut self.surface else { return false };
        let mut alpha = None;
        let ok = crate::window::reblend_core(&attached.surface, &self.gpu, &mut attached.config, &mut self.renderer, &mut alpha, rt, None);
        if ok && crate::window::is_wide_color_config(&attached.config) { self.wide_color_blend = if rt.srgb_blend() { crate::WideColorBlend::Srgb } else { crate::WideColorBlend::Linear }; }
        if ok { self.damage.reset(); }
        ok
    }

    fn prepare_draw(&mut self, rt: &mut RuntimeCore, frame: wgpu::SurfaceTexture, has_compositor: bool) -> PreparedEmbedFrame {
        let attached = self.surface.as_ref().expect("surface attached when drawable was acquired");
        let target_format = crate::window::blend_target(attached.config.format, rt.srgb_blend());
        let target = frame.texture.create_view(&wgpu::TextureViewDescriptor {
            format: (target_format != attached.config.format).then_some(target_format),
            ..Default::default()
        });
        let size = (attached.config.width, attached.config.height);
        let dmg_target = EmbedDamageTarget::for_surface(&attached.surface, &attached.config, has_compositor, false);
        self.damage.prepare(&mut self.renderer, &self.gpu, rt, dmg_target);
        let encoder = self.gpu.device.create_command_encoder(&Default::default());
        PreparedEmbedFrame { frame, target, encoder, size, format: target_format }
    }

    fn draw_default(&mut self, rt: &mut RuntimeCore, prepared: &mut PreparedEmbedFrame) {
        let clear = rt.clear_color();
        host_step::draw_ui(&mut self.renderer, &self.gpu, &mut prepared.encoder, &prepared.target, rt, prepared.size, clear);
    }

    fn submit_and_present(&mut self, prepared: PreparedEmbedFrame) -> Instant {
        self.renderer.submit(&self.gpu.queue, prepared.encoder);
        self.gpu.queue.present(prepared.frame);
        crate::render::gpu_events::presented();
        if !self.gpu.is_lost() {
            self.renderer.warm_effects(&self.gpu.device);
            #[cfg(target_os = "android")]
            crate::render::flush_pipeline_cache_async(&self.gpu.device);
        }
        crate::time::now()
    }
}

/// Drives one Rune [`Runtime`] and [`Renderer`] directly onto an embedded native surface
/// (`CAMetalLayer` on Apple, `ANativeWindow` on Android, raw window handle on Windows/Linux/BSD).
///
/// Pause frame ticks while the host app is backgrounded or after [`Self::detach_surface`]:
/// Metal forbids drawable acquisition after `didEnterBackground`, and Android destroys the
/// underlying `ANativeWindow` across `surfaceDestroyed` / `surfaceCreated`.
pub struct LayerHost<S: 'static> {
    core: LayerHostCore,
    compositor: Option<Box<dyn Compositor<S>>>,
    clipboard: Option<crate::clipboard::Client>,
    wake: Waker,
    rt: Runtime<S>,
}

impl<S: 'static> LayerHost<S> {
    /// Attaches a new Rune runtime and Metal surface to `layer` (`CAMetalLayer *`), blending in
    /// sRGB space (`srgb_blend = true`, matching Apple's native text compositing).
    ///
    /// # Safety
    /// `layer` must be a valid `CAMetalLayer` pointer that outlives this `LayerHost` (until
    /// [`Self::detach_surface`] or drop), and surface creation / presentation must run on a
    /// thread allowed to touch that layer (the UI thread).
    #[cfg(target_vendor = "apple")]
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
        unsafe { Self::from_core_animation_layer_configured(layer, spec, state, viewport, scale, dark, wake, None) }
    }

    #[cfg(target_vendor = "apple")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn from_core_animation_layer_configured(
        layer: *mut c_void,
        spec: &AppSpec<S>,
        state: S,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
        config: Option<crate::app::RuntimeConfig<S>>,
    ) -> Result<Self, String> {
        // SAFETY: caller upholds `from_core_animation_layer_configured_with`'s safety contract.
        unsafe {
            Self::from_core_animation_layer_configured_with(
                layer, spec, state, viewport, scale, dark, wake, config, false, crate::WideColorBlend::Linear,
            )
        }
    }

    #[cfg(target_vendor = "apple")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn from_core_animation_layer_configured_with(
        layer: *mut c_void,
        spec: &AppSpec<S>,
        state: S,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
        config: Option<crate::app::RuntimeConfig<S>>,
        wide_color: bool,
        wide_color_blend: crate::WideColorBlend,
    ) -> Result<Self, String> {
        // SAFETY: caller guarantees `layer` is a valid `CAMetalLayer` pointer until detached.
        let (mut core, size, scale, now) =
            unsafe { LayerHostCore::from_core_animation_layer_with(layer, viewport, scale, wide_color, wide_color_blend) }?;
        let host_wake = wake.clone();
        #[cfg(target_os = "ios")]
        let text_scale_wake = wake.clone();
        let mut rt = match config {
            None => runtime_for(spec, state, size, Env::new(dark, scale), wake),
            Some(cfg) => *runtime_for_configured(spec, Box::new(state), size, Env::new(dark, scale), wake, Some(cfg)),
        };
        #[cfg(target_os = "ios")]
        {
            rt.set_touch_controls(true);
            rt.core_mut().host.open_urls_natively = true;
            rt.core_mut().host.text_menus = true;
            let text_scale = crate::platform::text_scale::current();
            core.last_system_text_scale = text_scale;
            rt.set_system_text_scale(text_scale);
            rt.set_system_reduced_motion(crate::platform::preferences::reduced_motion());
            rt.set_system_increased_contrast(crate::platform::preferences::increased_contrast_with(false));
            rt.set_system_reduced_transparency(crate::platform::preferences::reduced_transparency());
            rt.set_system_accent(crate::system_accent());
            crate::platform::text_scale::follow_waker(text_scale_wake);
        }
        core.configure_runtime(rt.core_mut(), now);
        Ok(Self { core, compositor: None, clipboard: None, wake: host_wake, rt })
    }

    /// Reattaches a fresh `CAMetalLayer *` after [`Self::detach_surface`], keeping the existing
    /// [`Runtime`] and app state intact.
    ///
    /// # Safety
    /// `layer` must be a valid `CAMetalLayer` pointer that outlives the attached surface until
    /// the next [`Self::detach_surface`] or drop.
    #[cfg(target_vendor = "apple")]
    pub unsafe fn attach_core_animation_layer(
        &mut self,
        layer: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<(), String> {
        // SAFETY: caller upholds `attach_core_animation_layer`'s safety contract.
        unsafe { self.core.attach_core_animation_layer(self.rt.core_mut(), layer, viewport, scale) }
    }

    /// Attaches a new Rune runtime and GPU surface to an Android `ANativeWindow *`.
    ///
    /// # Safety
    /// `native_window` must be a valid `ANativeWindow` pointer that outlives the attached
    /// surface (call [`Self::detach_surface`] before `ANativeWindow_release` or returning from
    /// `SurfaceHolder.Callback.surfaceDestroyed`).
    #[cfg(target_os = "android")]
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
        unsafe { Self::from_native_window_configured(native_window, spec, state, viewport, scale, dark, wake, None) }
    }

    #[cfg(target_os = "android")]
    pub(crate) unsafe fn from_native_window_configured(
        native_window: *mut c_void,
        spec: &AppSpec<S>,
        state: S,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
        config: Option<crate::app::RuntimeConfig<S>>,
    ) -> Result<Self, String> {
        // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*` until detached.
        let (mut core, size, scale, now) = unsafe { LayerHostCore::from_native_window(native_window, viewport, scale) }?;
        let host_wake = wake.clone();
        let mut rt = *runtime_for_configured(spec, Box::new(state), size, Env::new(dark, scale), wake, config);
        rt.set_touch_controls(true);
        rt.core_mut().host.open_urls_natively = true;
        rt.core_mut().host.text_menus = true;
        rt.set_system_reduced_transparency(crate::platform::preferences::reduced_transparency());
        rt.set_system_accent(crate::system_accent());
        core.configure_runtime(rt.core_mut(), now);
        Ok(Self { core, compositor: None, clipboard: None, wake: host_wake, rt })
    }

    /// Detaches and drops the active GPU swapchain surface while keeping the Rune [`Runtime`],
    /// app state, GPU device, and renderer alive. Call this before the host destroys its native
    /// surface (for example, inside Android's `surfaceDestroyed` before `ANativeWindow_release`).
    pub fn detach_surface(&mut self) {
        self.core.detach_surface();
    }

    /// Whether a native GPU surface is currently attached.
    pub fn has_surface(&self) -> bool {
        self.core.surface.is_some()
    }

    /// Reattaches a fresh Android `ANativeWindow *` after [`Self::detach_surface`], keeping
    /// the existing [`Runtime`] and app state intact.
    ///
    /// # Safety
    /// `native_window` must be a valid `ANativeWindow` pointer that outlives the attached
    /// surface until the next [`Self::detach_surface`] or drop.
    #[cfg(target_os = "android")]
    pub unsafe fn attach_native_window(
        &mut self,
        native_window: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<(), String> {
        // SAFETY: caller upholds `attach_native_window`'s safety contract.
        unsafe { self.core.attach_native_window(self.rt.core_mut(), native_window, viewport, scale) }
    }

    /// Attaches a custom [`Compositor`] (e.g. for [`El::effect`](crate::El::effect) shader passes)
    /// and turns on `Runtime::track_marks` so `rt.marks` aligns with `rt.instances`.
    pub fn with_compositor(self, compositor: impl Compositor<S>) -> Self {
        self.with_boxed_compositor(Box::new(compositor))
    }

    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    pub(crate) fn with_boxed_compositor(mut self, compositor: Box<dyn Compositor<S>>) -> Self {
        self.rt.track_marks = true;
        self.compositor = Some(compositor);
        self
    }

    /// Connects this embedded host to the OS clipboard (`NSPasteboard` on macOS, `UIPasteboard`
    /// on iOS, `ClipboardManager` on Android) using the waker passed at construction, matching
    /// `rune::run`.
    ///
    /// Receives asynchronous clipboard replies before each [`Self::frame`] step and flushes
    /// copy/paste/read requests after stepping. Runtimes with a test
    /// [`MemoryClipboard`](crate::clipboard::MemoryClipboard) installed continue to route through
    /// that memory clipboard.
    pub fn with_system_clipboard(mut self) -> Self {
        let mut client = crate::clipboard::Client::default();
        client.connect(self.wake.clone());
        self.clipboard = Some(client);
        self
    }

    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    pub(crate) fn receive_clipboard(&mut self) -> bool {
        self.clipboard
            .as_ref()
            .is_some_and(|cb| cb.receive_core(self.rt.core_mut()))
    }

    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    pub(crate) fn flush_clipboard(&mut self) {
        if let Some(cb) = &self.clipboard {
            cb.flush_core(self.rt.core_mut());
        }
    }

    pub fn runtime(&self) -> &Runtime<S> {
        &self.rt
    }

    pub fn runtime_mut(&mut self) -> &mut Runtime<S> {
        &mut self.rt
    }

    /// Takes the haptics handlers asked for (`Tx::haptic`), oldest first, for the host to play:
    /// Rune does not link UIKit or call platform feedback generators from `LayerHost` because
    /// iOS 17.5+ `UIFeedbackGenerator(view:)` and Android `View.performHapticFeedback` require
    /// the host's native view on the main thread. Drain after each [`Self::frame`] (and after
    /// out-of-frame `Runtime::update` calls if desired). Identical haptics within 30 ms on the
    /// runtime clock are coalesced and at most 32 are retained (oldest dropped first).
    pub fn take_haptics(&mut self) -> Vec<crate::Haptic> {
        self.rt.take_haptics()
    }

    /// Updates the viewport in points and display scale, reconfiguring the swapchain only when
    /// a surface is attached and its clamped device-pixel dimensions change.
    pub fn resize(&mut self, viewport: (f32, f32), scale: f32) {
        self.core.resize(self.rt.core_mut(), viewport, scale);
    }

    /// Releases cached glyph layouts, dormant scene slots, spare buffers, image atlas pages
    /// (when `all` is true), and GPU scratch/staging allocations.
    ///
    /// Safe to call while backgrounded or in response to an OS memory warning
    /// (`UIApplicationDidReceiveMemoryWarningNotification` on iOS). Never acquires a swapchain
    /// drawable or blocks on the GPU.
    pub fn trim_memory(&mut self, all: bool) {
        let rt = self.rt.core_mut();
        if all {
            rt.drop_images();
            if !rt.live_visible() {
                rt.drop_hidden_masks();
            }
        }
        rt.rest();
        self.core.renderer.give_back(all, &mut rt.text.atlas.resident_caches, &rt.images);
        if all {
            self.core.damage.reset();
            rune_gpu::health::poll(&self.core.gpu.device, wgpu::PollType::Poll).ok();
            self.core.renderer.trim_uploads();
        }
    }

    fn frame_inner(&mut self, target: Option<Instant>) -> EmbedFrame {
        #[cfg(target_os = "ios")]
        {
            let cached = crate::platform::text_scale::cached();
            if cached.to_bits() != self.core.last_system_text_scale.to_bits() {
                self.core.last_system_text_scale = cached;
                self.rt.set_system_text_scale(cached);
            }
        }
        let _ = self.receive_clipboard();
        let out: EmbedFrame = embed_frame::run_embed_frame_at(self, target).into();
        self.flush_clipboard();
        out
    }

    /// Steps animations and layout to `Instant::now()` and presents one frame, following the
    /// shared `frame::host_step` order. Returns `drew: false` when suspended or detached.
    pub fn frame(&mut self) -> EmbedFrame { self.frame_inner(None) }

    /// Steps animations to display-link target `at` (`CADisplayLink.targetTimestamp`) and presents.
    pub fn frame_at(&mut self, at: Instant) -> EmbedFrame { self.frame_inner(Some(at)) }
}

impl<S: 'static> EmbedSurface for LayerHost<S> {
    type Drawable = wgpu::SurfaceTexture;
    type Prepared = PreparedEmbedFrame;

    fn suspended(&self) -> bool { self.core.suspended || self.core.surface.is_none() }
    fn surface_health_mut(&mut self) -> &mut EmbedSurfaceHealth { &mut self.core.surface_health }
    fn renderer_srgb_blend(&self) -> bool { self.core.renderer.srgb_blend() }
    fn rt_srgb_blend(&self) -> bool { self.rt.core().srgb_blend() }
    fn reblend(&mut self) -> bool { self.core.reblend(self.rt.core_mut()) }
    fn acquire(&mut self) -> Acquire<wgpu::SurfaceTexture> { self.core.acquire() }
    #[cfg(target_vendor = "apple")]
    fn sync_copy_src_before_acquire(&mut self) -> bool { embed_frame::sync_embed_copy_src(&self.core.gpu, self.core.surface.as_mut().map(|a| (&a.surface, &mut a.config, &mut a.copy_src)), &mut self.core.damage, &self.rt.core().instances, self.compositor.is_some()) }
    #[cfg(target_vendor = "apple")]
    fn needs_copy_src_upgrade(&self) -> bool { embed_frame::embed_needs_copy_src_upgrade(&self.core.gpu, self.core.surface.as_ref().map(|a| (&a.config, a.copy_src)), &self.rt.core().instances, self.compositor.is_some()) }
    #[cfg(target_vendor = "apple")]
    fn upgrade_copy_src(&mut self) -> bool { embed_frame::upgrade_embed_copy_src(&self.core.gpu, self.core.surface.as_mut().map(|a| (&a.surface, &mut a.config, &mut a.copy_src)), &mut self.core.damage) }
    #[cfg(target_vendor = "apple")]
    fn settle_copy_src(&mut self) { embed_frame::settle_embed_copy_src(self.core.surface.as_mut().map(|a| (&a.config, &mut a.copy_src)), &self.rt.core().instances, self.compositor.is_some()); }
    fn prepare(&mut self, drawable: wgpu::SurfaceTexture) -> PreparedEmbedFrame { self.core.prepare_draw(self.rt.core_mut(), drawable, self.compositor.is_some()) }
    fn compositor_animating(&self) -> bool { self.compositor.as_ref().is_some_and(|c| c.animating()) || self.rt.core().frame.compositor_redraw_requested() }

    fn render(&mut self, prepared: &mut PreparedEmbedFrame, dt: f64, update_ms: f64) -> bool {
        let animating = if self.compositor.is_some() {
            let args = CompositorArgs {
                device: &self.core.gpu.device, queue: &self.core.gpu.queue,
                encoder: &mut prepared.encoder, target: &prepared.target,
                format: prepared.format, size: prepared.size, dt, update_ms,
                ui: &mut self.core.renderer,
            };
            compositor::render(self.compositor.as_deref_mut(), &mut self.rt, args)
        } else {
            self.core.draw_default(self.rt.core_mut(), prepared);
            false
        };
        self.core.damage.finish(&self.core.renderer);
        animating
    }

    fn submit_and_present(&mut self, prepared: PreparedEmbedFrame) -> Instant {
        self.core.submit_and_present(prepared)
    }

    fn clock_and_rt_mut(&mut self) -> (&mut FrameClock, &mut RuntimeCore) {
        (&mut self.core.clock, self.rt.core_mut())
    }

    fn with_driver<R>(&mut self, f: impl FnOnce(&mut FrameClock, &mut RuntimeCore, &mut dyn AppDriver) -> R) -> R {
        let (rt, mut app) = self.rt.split_mut();
        f(&mut self.core.clock, rt, &mut app)
    }
}

#[cfg(desktop_embed)]
mod desktop;

#[cfg(all(test, target_os = "macos"))]
#[path = "embed_tests.rs"]
mod tests;
