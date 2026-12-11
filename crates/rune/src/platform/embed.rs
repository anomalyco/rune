//! Embedded GPU surface host for native views that own their own window and frame loop:
//! `CAMetalLayer` on Apple, `ANativeWindow` on Android, and raw window handles (`HWND`, Xlib,
//! Xcb, or Wayland) on Windows, Linux, and the BSDs.

#![allow(unsafe_code)]

#[cfg(target_os = "android")]
use std::ffi::c_void;
use std::sync::Arc;

use crate::compose::Compositor;
use crate::frame::compositor::{self, CompositorArgs};
use crate::frame::clock::FrameClock;
use crate::frame::host_step::{self, Acquire};
use crate::platform::embed_frame::{self, EmbedDamage, EmbedDamageTarget, EmbedSurface, EmbedSurfaceEvent, EmbedSurfaceHealth, FrameSummary};
use crate::render::{Gpu, Renderer};
use crate::runtime::{AppDriver, Runtime, RuntimeCore, Waker};
#[cfg(any(target_os = "android", desktop_embed))]
use crate::runtime::Env;
use crate::time::Instant;
#[cfg(any(target_os = "android", desktop_embed))]
use crate::tooling::AppSpec;
#[cfg(desktop_embed)]
use crate::tooling::runtime_for;
#[cfg(target_os = "android")]
use crate::tooling::runtime_for_configured;
use crate::window::Missed;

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
    capture: Option<crate::frame::capture::GpuCaptureBatch>,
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
    transparent: bool,
    wide_color: bool,
    wide_color_blend: crate::WideColorBlend,
    wide_color_depth: crate::WideColorDepth,
    surface_health: EmbedSurfaceHealth,
    #[cfg(target_os = "android")]
    has_presented: bool,
    #[cfg(target_os = "ios")]
    last_system_text_scale: f32,
    #[cfg(target_os = "ios")]
    last_system_hour_cycle: crate::HourCycle,
    #[cfg(target_vendor = "apple")]
    had_pending_captures: bool,
}

impl LayerHostCore {
    #[allow(clippy::too_many_arguments)]
    fn configure_embed_surface(
        gpu: &Gpu,
        surface: &wgpu::Surface<'static>,
        viewport: (f32, f32),
        scale: f32,
        requested_srgb_blend: bool,
        wide_color: bool,
        wide_color_blend: crate::WideColorBlend,
        wide_color_depth: crate::WideColorDepth,
        transparent: bool,
        unsupported_msg: &'static str,
    ) -> Result<(wgpu::SurfaceConfiguration, embed_frame::EmbedViewport, bool), EmbedError> {
        let vp = embed_frame::sanitize_embed_viewport(viewport, scale, gpu.device.limits().max_texture_dimension_2d);
        let (mut config, _) = crate::window::surface_config_with_blend(
            surface, &gpu.adapter, vp.px, requested_srgb_blend, false, wide_color, wide_color_blend, true,
        )
        .ok_or_else(|| EmbedError::Surface(unsupported_msg.to_owned()))?;
        #[cfg(target_vendor = "apple")]
        {
            let caps = surface.get_capabilities(&gpu.adapter);
            config.alpha_mode = select_embed_alpha_mode(transparent, &caps.alpha_modes)?;
        }
        #[cfg(not(target_vendor = "apple"))]
        if transparent {
            let caps = surface.get_capabilities(&gpu.adapter);
            config.alpha_mode = select_embed_alpha_mode(true, &caps.alpha_modes)?;
        }
        crate::window::apply_wide_color_depth(surface, wide_color_depth);
        crate::window::configure(surface, gpu, &config).map_err(EmbedError::Surface)?;
        let srgb_blend = crate::window::effective_srgb_blend_for_config(&config, requested_srgb_blend);
        Ok((config, vp, srgb_blend))
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_from_configured(
        gpu: Arc<Gpu>,
        surface: wgpu::Surface<'static>,
        config: wgpu::SurfaceConfiguration,
        vp: embed_frame::EmbedViewport,
        srgb_blend: bool,
        wide_color: bool,
        wide_color_blend: crate::WideColorBlend,
        wide_color_depth: crate::WideColorDepth,
        transparent: bool,
    ) -> Result<(Self, (f32, f32), f32, Instant), EmbedError> {
        let target_format = crate::window::blend_target(config.format, srgb_blend);
        #[cfg(target_os = "android")]
        let mut renderer = match crate::platform::android::prewarm::take_renderer(&gpu, target_format) {
            Some(prewarmed) => prewarmed,
            None => Renderer::try_new(&gpu.device, target_format).map_err(EmbedError::Surface)?,
        };
        #[cfg(not(target_os = "android"))]
        let mut renderer = Renderer::try_new(&gpu.device, target_format).map_err(EmbedError::Surface)?;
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
            transparent,
            wide_color,
            wide_color_blend,
            wide_color_depth,
            surface_health: EmbedSurfaceHealth::default(),
            #[cfg(target_os = "android")]
            has_presented: false,
            #[cfg(target_os = "ios")]
            last_system_text_scale: crate::platform::text_scale::DEFAULT,
            #[cfg(target_os = "ios")]
            last_system_hour_cycle: crate::HourCycle::H24,
            #[cfg(target_vendor = "apple")]
            had_pending_captures: false,
        };
        Ok((core, vp.logical, vp.scale, now))
    }

    #[cfg(not(target_os = "android"))]
    #[allow(clippy::too_many_arguments)]
    fn from_gpu_and_surface(
        gpu: Arc<Gpu>,
        surface: wgpu::Surface<'static>,
        viewport: (f32, f32),
        scale: f32,
        wide_color: bool,
        wide_color_blend: crate::WideColorBlend,
        wide_color_depth: crate::WideColorDepth,
        transparent: bool,
    ) -> Result<(Self, (f32, f32), f32, Instant), EmbedError> {
        let (config, vp, srgb_blend) = Self::configure_embed_surface(
            &gpu,
            &surface,
            viewport,
            scale,
            true,
            wide_color,
            wide_color_blend,
            wide_color_depth,
            transparent,
            "embedded native surface has no supported wgpu surface configuration",
        )?;
        Self::finish_from_configured(
            gpu, surface, config, vp, srgb_blend, wide_color, wide_color_blend, wide_color_depth, transparent,
        )
    }

    /// Readies `rt` for this host. Its blend mode is the runtime's own (sRGB unless the app asked
    /// for `App::srgb_blend(false)`): a surface made for sRGB blending is reconfigured for linear
    /// here, before the first frame, rather than the runtime being switched to match it.
    fn configure_runtime(&mut self, rt: &mut RuntimeCore, now: Instant) {
        rt.set_os_drag(false);
        rt.set_pointer_lock_supported(false);
        rt.set_transparent(self.transparent);
        if self.transparent {
            rt.set_subpixel_order(crate::text::SubpixelOrder::Flat);
        }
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
            let msg = "embedded layer surface could not follow the runtime's blend mode";
            eprintln!("rune: {msg}");
            rune_core::diagnostic::emit(rune_core::diagnostic::DiagnosticSubsystem::Surface, rune_core::diagnostic::DiagnosticSeverity::Degraded, rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback, rt.window_key(), msg);
        }
    }

    fn detach_surface(&mut self) {
        self.surface = None;
        self.suspended = true;
        self.damage.reset();
        self.wide_color_depth = crate::WideColorDepth::Float16;
    }

    #[cfg(not(target_os = "android"))]
    fn attach_surface(
        &mut self,
        rt: &mut RuntimeCore,
        surface: wgpu::Surface<'static>,
        viewport: (f32, f32),
        scale: f32,
        unsupported_msg: &'static str,
    ) -> Result<(), String> {
        let srgb_blend = rt.srgb_blend();
        let wide_color_depth = rt.wide_color_depth();
        let (config, vp, effective_srgb_blend) = Self::configure_embed_surface(
            &self.gpu,
            &surface,
            viewport,
            scale,
            srgb_blend,
            self.wide_color,
            self.wide_color_blend,
            wide_color_depth,
            self.transparent,
            unsupported_msg,
        )
        .map_err(String::from)?;
        if effective_srgb_blend != srgb_blend { rt.set_srgb_blend(effective_srgb_blend); }
        rt.set_transparent(self.transparent);
        if self.transparent {
            rt.set_subpixel_order(crate::text::SubpixelOrder::Flat);
        }
        let target_format = crate::window::blend_target(config.format, effective_srgb_blend);
        crate::window::rebuild_renderer_core(&self.gpu.device, &mut self.renderer, target_format, rt);
        self.wide_color_depth = wide_color_depth;
        self.surface = Some(AttachedSurface { surface, config, #[cfg(target_vendor = "apple")] copy_src: Default::default() });
        self.damage.reset();
        self.surface_health.step(EmbedSurfaceEvent::Resized);
        self.suspended = vp.suspended;
        rt.set_viewport(vp.logical, vp.scale);
        Ok(())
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
                    let msg = format!("embedded layer surface refused its new size: {error}");
                    eprintln!("rune: {msg}");
                    rune_core::diagnostic::emit(rune_core::diagnostic::DiagnosticSubsystem::Surface, rune_core::diagnostic::DiagnosticSeverity::Error, rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed, rt.window_key(), &msg);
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
                        let msg = format!("embedded layer surface refused reconfiguration: {error}");
                        eprintln!("rune: {msg}");
                        rune_core::diagnostic::emit(rune_core::diagnostic::DiagnosticSubsystem::Surface, rune_core::diagnostic::DiagnosticSeverity::Error, rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed, None, &msg);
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
        let ok = crate::window::reblend_core(&attached.surface, &self.gpu, &mut attached.config, &mut self.renderer, &mut alpha, rt, &mut self.wide_color_depth, None);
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
        PreparedEmbedFrame { frame, target, encoder, size, format: target_format, capture: None }
    }

    fn draw_default(&mut self, rt: &mut RuntimeCore, prepared: &mut PreparedEmbedFrame) {
        let clear = rt.clear_color_for([prepared.size.0 as f32, prepared.size.1 as f32]);
        host_step::draw_ui(&mut self.renderer, &self.gpu, &mut prepared.encoder, &prepared.target, rt, prepared.size, clear);
    }

    fn submit_and_present(
        &mut self,
        prepared: PreparedEmbedFrame,
        capture_sink: crate::frame::capture::ReplySink,
    ) -> Instant {
        self.renderer.submit(&self.gpu.queue, prepared.encoder);
        if let Some(batch) = prepared.capture {
            batch.spawn_native(Arc::clone(&self.gpu), capture_sink);
        }
        self.gpu.queue.present(prepared.frame);
        crate::render::gpu_events::presented();
        if !self.gpu.is_lost() {
            #[cfg(target_os = "android")]
            { self.has_presented = true; }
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
    frame_capture: crate::frame::capture::CaptureClient,
    wake: Waker,
    rt: Runtime<S>,
}

impl<S: 'static> LayerHost<S> {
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
        let mut frame_capture = crate::frame::capture::CaptureClient::default();
        frame_capture.connect(host_wake.clone());
        Ok(Self { core, compositor: None, clipboard: None, frame_capture, wake: host_wake, rt })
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

    /// Whether this host was configured for a transparent swapchain surface.
    pub fn is_transparent(&self) -> bool {
        self.core.transparent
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
        let gpu_replaced = unsafe {
            self.core.attach_native_window(self.rt.core_mut(), native_window, viewport, scale)
        }?;
        if gpu_replaced && let Some(c) = self.compositor.as_mut() {
            c.release_gpu();
        }
        Ok(())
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

    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    pub(crate) fn receive_frame_captures(&mut self) -> bool {
        self.frame_capture.receive_core(self.rt.core_mut())
    }

    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    pub(crate) fn cancel_frame_captures(&mut self, error: crate::CaptureError) {
        let (rt, mut app) = self.rt.split_mut();
        rt.cancel_frame_captures(&mut app, error);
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
        self.core.renderer.core.sync_outline_used_rows(rt.text.atlas.outlines.rows());
        let released_damage = self.core.renderer.give_back(all, &mut rt.text.atlas.resident_caches, &rt.images);
        if all {
            self.core.damage.reset();
            rune_gpu::health::poll(&self.core.gpu.device, wgpu::PollType::Poll).ok();
            self.core.renderer.trim_uploads();
        } else if released_damage {
            rune_gpu::health::poll(&self.core.gpu.device, wgpu::PollType::Poll).ok();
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
            let hc = crate::platform::hour_cycle::cached();
            if hc != self.core.last_system_hour_cycle {
                self.core.last_system_hour_cycle = hc;
                self.rt.core_mut().sync_os_hour_cycle(hc);
            }
        }
        drop(self.receive_clipboard());
        drop(self.receive_frame_captures());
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
    fn needs_depth_reblend(&self) -> bool {
        self.core.wide_color_depth != self.rt.core().wide_color_depth()
            && self.core.surface.as_ref().is_some_and(|a| crate::window::is_wide_color_config(&a.config))
    }
    fn reblend(&mut self) -> bool { self.core.reblend(self.rt.core_mut()) }
    fn acquire(&mut self) -> Acquire<wgpu::SurfaceTexture> { self.core.acquire() }
    #[cfg(target_vendor = "apple")]
    fn sync_copy_src_before_acquire(&mut self) -> bool { embed_frame::sync_embed_copy_src(&self.core.gpu, self.core.surface.as_mut().map(|a| (&a.surface, &mut a.config, &mut a.copy_src)), &mut self.core.damage, &self.rt.core().instances, self.compositor.is_some(), self.rt.core().has_pending_frame_captures()) }
    #[cfg(target_vendor = "apple")]
    fn needs_copy_src_upgrade(&self) -> bool { embed_frame::embed_needs_copy_src_upgrade(&self.core.gpu, self.core.surface.as_ref().map(|a| (&a.config, a.copy_src)), &self.rt.core().instances, self.compositor.is_some(), self.rt.core().has_pending_frame_captures()) }
    #[cfg(target_vendor = "apple")]
    fn upgrade_copy_src(&mut self) -> bool { embed_frame::upgrade_embed_copy_src(&self.core.gpu, self.core.surface.as_mut().map(|a| (&a.surface, &mut a.config, &mut a.copy_src)), &mut self.core.damage) }
    #[cfg(target_vendor = "apple")]
    fn settle_copy_src(&mut self) { embed_frame::settle_embed_copy_src(self.core.surface.as_mut().map(|a| (&a.config, &mut a.copy_src)), &self.rt.core().instances, self.compositor.is_some(), self.core.had_pending_captures); }
    fn prepare(&mut self, drawable: wgpu::SurfaceTexture) -> PreparedEmbedFrame {
        #[cfg(target_vendor = "apple")]
        { self.core.had_pending_captures = self.rt.core().has_pending_frame_captures(); }
        self.core.prepare_draw(self.rt.core_mut(), drawable, self.compositor.is_some())
    }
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
        let captures = self.rt.core_mut().take_frame_captures();
        if !captures.is_empty() {
            let can_copy = self.core.surface.as_ref().is_some_and(|a| a.config.usage.contains(wgpu::TextureUsages::COPY_SRC));
            let scale = self.rt.core().env.scale;
            let srgb_blend = self.rt.core().srgb_blend();
            prepared.capture = crate::frame::capture::encode_gpu_captures(
                &self.core.gpu.device,
                &mut prepared.encoder,
                &prepared.frame.texture,
                can_copy,
                prepared.format,
                srgb_blend,
                prepared.size,
                scale,
                captures,
                &mut |id, res| self.frame_capture.send(id, res),
            );
        }
        self.core.damage.finish(&self.core.renderer);
        animating
    }

    fn submit_and_present(&mut self, prepared: PreparedEmbedFrame) -> Instant {
        self.core.submit_and_present(prepared, self.frame_capture.sink())
    }

    fn clock_and_rt_mut(&mut self) -> (&mut FrameClock, &mut RuntimeCore) {
        (&mut self.core.clock, self.rt.core_mut())
    }

    fn with_driver<R>(&mut self, f: impl FnOnce(&mut FrameClock, &mut RuntimeCore, &mut dyn AppDriver) -> R) -> R {
        let (rt, mut app) = self.rt.split_mut();
        f(&mut self.core.clock, rt, &mut app)
    }
}

mod options;
pub use options::{EmbedError, LayerHostOptions};
use options::select_embed_alpha_mode;

#[cfg(target_vendor = "apple")]
mod apple;
#[cfg(target_vendor = "apple")]
pub use apple::prewarm;

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
pub(crate) use android::create_android_surface;

#[cfg(desktop_embed)]
mod desktop;

#[cfg(all(test, target_os = "macos"))]
#[path = "embed_tests.rs"]
mod tests;
