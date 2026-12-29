//! Desktop raw-window-handle attachment for [`LayerHost`]: Win32 `HWND` on Windows, and Xlib,
//! Xcb, or Wayland surfaces on Linux and the BSDs.
//!
//! Designed for hosts that own both the native window and the OS event loop (such as CLAP and
//! VST3 audio plugin editors): Rune never starts or blocks on an event loop, shares a single
//! process-wide GPU device across concurrent open editors when compatible, and drops only its
//! own swapchain surface without destroying the host's native window.

use std::sync::{Arc, Mutex};

use crate::raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use crate::render::Gpu;
use crate::runtime::{Env, RuntimeCore, Waker};
use crate::time::Instant;
use crate::app::{AppSpec, runtime_for_configured};

use super::{EmbedError, LayerHost, LayerHostCore, LayerHostOptions};

/// Target desktop windowing family used to validate raw display/window handle pairs.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DesktopPlatform {
    Windows,
    Unix,
}

impl DesktopPlatform {
    #[inline]
    const fn current() -> Self {
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(not(target_os = "windows"))]
        {
            Self::Unix
        }
    }
}

/// Validated native handle family accepted by [`LayerHost::from_window_handle`].
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DesktopHandleKind {
    Win32,
    Xlib,
    Xcb,
    Wayland,
}

fn display_kind(display: RawDisplayHandle) -> &'static str {
    match display {
        RawDisplayHandle::Windows(_) => "Windows",
        RawDisplayHandle::Xlib(_) => "Xlib",
        RawDisplayHandle::Xcb(_) => "Xcb",
        RawDisplayHandle::Wayland(_) => "Wayland",
        RawDisplayHandle::AppKit(_) => "AppKit",
        RawDisplayHandle::UiKit(_) => "UiKit",
        RawDisplayHandle::Android(_) => "Android",
        RawDisplayHandle::Web(_) => "Web",
        RawDisplayHandle::Drm(_) => "Drm",
        RawDisplayHandle::Gbm(_) => "Gbm",
        _ => "unsupported",
    }
}

fn window_kind(window: RawWindowHandle) -> &'static str {
    match window {
        RawWindowHandle::Win32(_) => "Win32",
        RawWindowHandle::WinRt(_) => "WinRt",
        RawWindowHandle::Xlib(_) => "Xlib",
        RawWindowHandle::Xcb(_) => "Xcb",
        RawWindowHandle::Wayland(_) => "Wayland",
        RawWindowHandle::AppKit(_) => "AppKit",
        RawWindowHandle::UiKit(_) => "UiKit",
        RawWindowHandle::AndroidNdk(_) => "AndroidNdk",
        RawWindowHandle::Web(_) | RawWindowHandle::WebCanvas(_) | RawWindowHandle::WebOffscreenCanvas(_) => "Web",
        RawWindowHandle::Drm(_) => "Drm",
        RawWindowHandle::Gbm(_) => "Gbm",
        _ => "unsupported",
    }
}

/// Validates that `display` and `window` are a matched, non-null desktop handle pair for
/// `platform` before calling `wgpu::Instance::create_surface_unsafe`.
///
/// Crucially catches null Xlib `Display*` / Xcb `xcb_connection_t*` pointers (which `wgpu-hal`'s
/// Vulkan backend otherwise unwraps with `.expect(...)`) and zero Xlib `Window` IDs.
pub(super) fn validate_handles_for(
    platform: DesktopPlatform,
    display: RawDisplayHandle,
    window: RawWindowHandle,
) -> Result<DesktopHandleKind, String> {
    match (platform, display, window) {
        (DesktopPlatform::Windows, RawDisplayHandle::Windows(_), RawWindowHandle::Win32(_)) => {
            Ok(DesktopHandleKind::Win32)
        }
        (DesktopPlatform::Windows, d, w) => Err(unsupported_handles_err("Windows", "(Windows, Win32)", d, w)),
        (DesktopPlatform::Unix, RawDisplayHandle::Xlib(d), RawWindowHandle::Xlib(w)) => {
            if d.display.is_none() {
                return Err("invalid Xlib display handle: null Display pointer".to_owned());
            }
            if w.window == 0 {
                return Err("invalid Xlib window handle: window ID is 0".to_owned());
            }
            Ok(DesktopHandleKind::Xlib)
        }
        (DesktopPlatform::Unix, RawDisplayHandle::Xcb(d), RawWindowHandle::Xcb(_)) => {
            if d.connection.is_none() {
                return Err("invalid Xcb display handle: null xcb_connection_t pointer".to_owned());
            }
            Ok(DesktopHandleKind::Xcb)
        }
        (DesktopPlatform::Unix, RawDisplayHandle::Wayland(_), RawWindowHandle::Wayland(_)) => {
            Ok(DesktopHandleKind::Wayland)
        }
        (DesktopPlatform::Unix, d, w) => Err(unsupported_handles_err(
            "Unix",
            "matching Xlib, Xcb, or Wayland pair",
            d,
            w,
        )),
    }
}

/// The one message for a handle pair `validate_handles_for` can't use; outlined off the check.
#[cold]
#[inline(never)]
fn unsupported_handles_err(
    platform: &str,
    expected: &str,
    display: RawDisplayHandle,
    window: RawWindowHandle,
) -> String {
    format!(
        "unsupported desktop window handles for {platform}: expected {expected}, got ({}, {})",
        display_kind(display),
        window_kind(window),
    )
}

#[inline]
pub(super) fn validate_desktop_handles(
    display: RawDisplayHandle,
    window: RawWindowHandle,
) -> Result<DesktopHandleKind, String> {
    validate_handles_for(DesktopPlatform::current(), display, window)
}

/// Converts a physical pixel coordinate into logical coordinates using the sanitized display scale
/// (`>= 1.0`, falling back to `1.0` for non-finite values).
#[cfg(test)]
#[inline]
pub(super) fn physical_to_logical(px: (f32, f32), scale: f32) -> (f32, f32) {
    let s = if scale.is_finite() { scale.max(1.0) } else { 1.0 };
    (px.0 / s, px.1 / s)
}

static DESKTOP_SHARED_GPU: Mutex<Option<Arc<Gpu>>> = Mutex::new(None);

/// Generic process-wide shared-GPU acquisition helper (also exercised directly by unit tests).
///
/// Reuses the cached GPU when it is still live (`!is_lost`) and supports a surface created on its
/// instance. Evicts lost GPUs and falls back to probing a fresh instance + device when surface
/// creation fails or the cached adapter cannot present to the new surface. Drops any replaced GPU
/// outside the mutex lock so driver teardown cannot re-enter or stall under the lock.
pub(super) fn acquire_or_create_gpu<G, S>(
    cache: &Mutex<Option<Arc<G>>>,
    is_lost: impl Fn(&G) -> bool,
    try_reuse: impl Fn(&G) -> Result<S, String>,
    supports_surface: impl Fn(&G, &S) -> bool,
    create_fresh: impl FnOnce() -> Result<(Arc<G>, S), String>,
) -> Result<(Arc<G>, S), String> {
    let mut evicted: Option<Arc<G>> = None;
    let mut slot = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(gpu) = slot.as_ref() {
        if is_lost(gpu) {
            evicted = slot.take();
        } else if let Ok(surface) = try_reuse(gpu) {
            if supports_surface(gpu, &surface) {
                return Ok((Arc::clone(gpu), surface));
            }
            drop(surface);
        }
    }
    let fresh = create_fresh();
    let result = match fresh {
        Ok((gpu, surface)) => {
            let prev = slot.replace(Arc::clone(&gpu));
            if prev.is_some() {
                evicted = prev;
            }
            Ok((gpu, surface))
        }
        Err(err) => Err(err),
    };
    drop(slot);
    drop(evicted);
    result
}

/// Creates a `wgpu::Surface<'static>` from validated desktop raw handles.
///
/// # Safety
/// `display` and `window` must name a live native window that outlives the returned surface, and
/// must be called from a thread permitted by the windowing system (the window's UI thread).
unsafe fn create_desktop_surface(
    instance: &rune_gpu::Instance,
    display: RawDisplayHandle,
    window: RawWindowHandle,
) -> Result<rune_gpu::Surface<'static>, String> {
    validate_desktop_handles(display, window)?;
    let target = rune_gpu::SurfaceTargetUnsafe::RawHandle {
        raw_display_handle: Some(display),
        raw_window_handle: window,
    };
    // SAFETY: `validate_desktop_handles` checked the handle pair is matched and non-null, and the
    // caller guarantees the handles name a live native window outliving the returned surface.
    unsafe { instance.create_surface_unsafe(target) }
        .map_err(|e| format!("create_surface_unsafe(window handle): {e}"))
}

/// Acquires or creates the process-wide desktop `Gpu` and a compatible `wgpu::Surface<'static>` for
/// `(display, window)` so multiple open plugin editors share a single GPU device whenever
/// possible.
///
/// # Safety
/// `display` and `window` must name a live native window that outlives the returned surface, and
/// must be called from that window's UI thread.
unsafe fn desktop_gpu_and_surface(
    display: RawDisplayHandle,
    window: RawWindowHandle,
    features: rune_gpu::Features,
) -> Result<(Arc<Gpu>, rune_gpu::Surface<'static>), String> {
    validate_desktop_handles(display, window)?;
    acquire_or_create_gpu(
        &DESKTOP_SHARED_GPU,
        |gpu| gpu.is_lost(),
        |gpu| {
            // SAFETY: caller guarantees `(display, window)` name a live window outliving the surface.
            unsafe { create_desktop_surface(&gpu.instance, display, window) }
        },
        |gpu, surface| {
            gpu.adapter.is_surface_supported(surface)
                && crate::render::translucency::serves_features(gpu, features)
        },
        || {
            let instance = Gpu::instance();
            // SAFETY: caller guarantees `(display, window)` name a live window outliving the surface.
            let surface = unsafe { create_desktop_surface(&instance, display, window) }?;
            let gpu = Arc::new(Gpu::try_with_features(instance, Some(&surface), features)?);
            Ok((gpu, surface))
        },
    )
}

impl LayerHostCore {
    #[allow(clippy::too_many_arguments)]
    unsafe fn from_window_handle_with(
        display: RawDisplayHandle,
        window: RawWindowHandle,
        viewport: (f32, f32),
        scale: f32,
        wide_color: bool,
        wide_color_blend: crate::WideColorBlend,
        wide_color_depth: crate::WideColorDepth,
        transparent: bool,
        frame_latency: Option<u32>,
        features: rune_gpu::Features,
    ) -> Result<(Box<Self>, (f32, f32), f32, Instant), EmbedError> {
        // SAFETY: caller guarantees `(display, window)` name a live window outliving this surface.
        let (gpu, surface) = unsafe { desktop_gpu_and_surface(display, window, features) }.map_err(EmbedError::Surface)?;
        Self::from_gpu_and_surface(
            gpu, surface, viewport, scale, wide_color, wide_color_blend, wide_color_depth, transparent, frame_latency, features,
        )
    }

    unsafe fn attach_window_handle(
        &mut self,
        rt: &mut RuntimeCore,
        display: RawDisplayHandle,
        window: RawWindowHandle,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<(), String> {
        // Validate before dropping the existing swapchain so a bad handle leaves it untouched.
        validate_desktop_handles(display, window)?;
        if self.gpu.is_lost() {
            return Err("embedded desktop GPU device was lost; recreate LayerHost".to_owned());
        }
        // Drop any previous swapchain before creating a new surface on the same/new window.
        self.detach_surface();
        // SAFETY: caller guarantees `(display, window)` name a live window outliving this surface.
        let surface = unsafe { create_desktop_surface(&self.gpu.instance, display, window) }?;
        if !self.gpu.adapter.is_surface_supported(&surface) {
            return Err("cached desktop GPU adapter does not support this native window surface".to_owned());
        }
        self.attach_surface(
            rt,
            surface,
            viewport,
            scale,
            "desktop native window has no supported wgpu surface configuration",
        )
    }
}

impl<S: 'static> LayerHost<S> {
    /// Attaches a new Rune runtime and GPU surface to a native window the embedder owns and whose
    /// events it handles: a Win32 `HWND` on Windows, or an Xlib, Xcb, or Wayland surface on Linux
    /// and the BSDs (for example, a CLAP or VST3 audio plugin editor hosted inside a DAW window).
    ///
    /// Rune never starts or blocks on an event loop. Forward input in logical pixels through
    /// [`Self::runtime_mut`] (`pointer_move`, `pointer_down`, `pointer_up`, `wheel`, `key`, etc.),
    /// call [`Self::resize`] when the host window resizes or changes DPI scale, and drive rendering
    /// with [`Self::frame`] from your own timer (`SetTimer`, CLAP/VST3 host timer, etc.). For
    /// in-window dropdowns and context menus, enable
    /// [`Runtime::set_in_window_popup_menus`](crate::Runtime::set_in_window_popup_menus) and install
    /// [`Runtime::set_on_popup_menu`](crate::Runtime::set_on_popup_menu).
    ///
    /// Multiple open `LayerHost` instances share one process-wide GPU device whenever its adapter
    /// supports the new surface (re-probing if the cached device was lost or incompatible). Dropping
    /// `LayerHost` releases only Rune's swapchain surface and never destroys the host's native
    /// window.
    ///
    /// # Safety
    /// `display` and `window` must name a live native window that outlives this `LayerHost` (call
    /// [`Self::detach_surface`] or drop the host before destroying the window), and every call must
    /// run on that window's UI thread.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn from_window_handle(
        display: RawDisplayHandle,
        window: RawWindowHandle,
        spec: &AppSpec<S>,
        state: S,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
    ) -> Result<Self, String> {
        // SAFETY: caller upholds `from_window_handle`'s safety contract.
        let (mut core, size, scale, now) = unsafe {
            LayerHostCore::from_window_handle_with(
                display,
                window,
                viewport,
                scale,
                false,
                crate::WideColorBlend::Linear,
                crate::WideColorDepth::Float16,
                false,
                None,
                rune_gpu::Features::empty(),
            )
        }
        .map_err(String::from)?;
        let host_wake = wake.clone();
        let mut rt = runtime_for_configured(spec, Box::new(state), size, Env::new(dark, scale), wake, None);
        core.configure_runtime(rt.core_mut(), now);
        let mut frame_capture = crate::frame::capture::CaptureClient::default();
        frame_capture.connect(host_wake.clone());
        Ok(Self { core, compositor: None, clipboard: None, frame_capture, observability: Default::default(), wake: host_wake, rt })
    }

    /// Attaches a configured [`App`](crate::App) and GPU surface to a desktop native window handle
    /// (`HWND`, Xlib, Xcb, or Wayland), forwarding runtime settings and hooks (`recover_panics`,
    /// `recover_panics_with`, `on_panic`, `capture_panic_location`, `srgb_blend`, input/visibility
    /// hooks, etc.), wide-color settings, transparency (`App::transparent`), color scheme, and any
    /// attached [`Compositor`](crate::compose::Compositor).
    ///
    /// Window-shell lifecycle hooks (`on_window`, `on_ready`, `on_close`, `on_quit`, etc.) stay
    /// host-owned and are not invoked by `LayerHost`. Use [`App::new_with`](crate::App::new_with)
    /// when passing prebuilt state.
    ///
    /// # Safety
    /// `display` and `window` must name a live native window that outlives this `LayerHost` (call
    /// [`Self::detach_surface`] or drop the host before destroying the window), and every call must
    /// run on that window's UI thread.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn from_window_handle_app(
        display: RawDisplayHandle,
        window: RawWindowHandle,
        app: crate::App<S>,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
    ) -> Result<Self, EmbedError> {
        // SAFETY: caller upholds `from_window_handle_app`'s safety contract.
        unsafe {
            Self::from_window_handle_app_with_options(
                display,
                window,
                app,
                viewport,
                scale,
                dark,
                wake,
                LayerHostOptions::default(),
            )
        }
    }

    /// Like [`Self::from_window_handle_app`], also applying [`LayerHostOptions`] (transparency is
    /// enabled if either `options.transparent(true)` or `app.transparent(true)` was requested).
    ///
    /// # Safety
    /// `display` and `window` must name a live native window that outlives this `LayerHost` (call
    /// [`Self::detach_surface`] or drop the host before destroying the window), and every call must
    /// run on that window's UI thread.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn from_window_handle_app_with_options(
        display: RawDisplayHandle,
        window: RawWindowHandle,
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
        let features = compositor.as_ref().map_or(rune_gpu::Features::empty(), |c| c.features());
        let observability = app.observability.take();
        // Validate handles and build the surface before running `App::init` so invalid handles or
        // unsupported surface options fail fast without constructing app state.
        // SAFETY: caller guarantees `(display, window)` name a live window outliving this surface.
        let (mut core, size, scale, now) = unsafe {
            LayerHostCore::from_window_handle_with(
                display,
                window,
                viewport,
                scale,
                wide_color,
                wide_color_blend,
                wide_color_depth,
                transparent,
                frame_latency,
                features,
            )
        }?;
        let (spec, state, _shared, runtime_config) = app.into_parts(None);
        let eff_dark = color_scheme.effective_dark(crate::ColorScheme::System, dark);
        let host_wake = wake.clone();
        let mut rt = runtime_for_configured(
            &spec,
            state,
            size,
            Env::new(eff_dark, scale),
            wake,
            Some(runtime_config),
        );
        rt.core_mut().host.set_color_scheme(color_scheme);
        rt.set_wide_color_depth(wide_color_depth);
        core.configure_runtime(rt.core_mut(), now);
        let mut frame_capture = crate::frame::capture::CaptureClient::default();
        frame_capture.connect(host_wake.clone());
        let mut host = Self { core, compositor: None, clipboard: None, frame_capture, observability: Default::default(), wake: host_wake, rt };
        host.set_observability(observability, None);
        if let Some(compositor) = compositor {
            host.set_boxed_compositor(compositor);
        }
        Ok(host)
    }

    /// Reattaches a fresh native window handle after [`Self::detach_surface`], keeping the existing
    /// [`Runtime`](crate::Runtime) and app state intact (for example when a plugin editor closes
    /// and reopens in a new host window).
    ///
    /// Validates `display` and `window` (and checks the GPU is not lost) before dropping any
    /// currently attached swapchain surface.
    ///
    /// # Safety
    /// `display` and `window` must name a live native window that outlives the attached surface
    /// until the next [`Self::detach_surface`] or drop, and this call must run on that window's UI
    /// thread.
    pub unsafe fn attach_window_handle(
        &mut self,
        display: RawDisplayHandle,
        window: RawWindowHandle,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<(), String> {
        // SAFETY: caller upholds `attach_window_handle`'s safety contract.
        unsafe { self.core.attach_window_handle(self.rt.core_mut(), display, window, viewport, scale) }
    }
}

#[cfg(test)]
#[path = "desktop_tests.rs"]
mod tests;