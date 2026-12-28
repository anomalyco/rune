//! Configuring a window's or overlay's surface, and saying so when it can't.

use std::collections::VecDeque;
use std::fmt::Write;

use crate::render::Gpu;

/// Why `Surface::configure` failed, separating transient resource pressure and device loss from
/// a persistent driver/surface refusal so the adapter fallback chain knows whether to move on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ConfigureErrorKind {
    #[cfg(not(target_arch = "wasm32"))]
    DeviceLost,
    OutOfMemory,
    Refused,
}

impl From<ConfigureErrorKind> for rune_gpu::fallback::Failure {
    fn from(kind: ConfigureErrorKind) -> Self {
        match kind {
            #[cfg(not(target_arch = "wasm32"))]
            ConfigureErrorKind::DeviceLost => Self::DeviceLost,
            ConfigureErrorKind::OutOfMemory => Self::OutOfMemory,
            ConfigureErrorKind::Refused => Self::SurfaceRefused,
        }
    }
}

/// Structured error from [`configure_checked`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct ConfigureError {
    pub kind: ConfigureErrorKind,
    pub message: String,
}

/// Classifies the first captured wgpu error scope result, prioritizing out-of-memory over
/// internal/validation refusals.
#[doc(hidden)] pub fn classify_scope_error(
    memory: Option<rune_gpu::Error>,
    internal: Option<rune_gpu::Error>,
    validation: Option<rune_gpu::Error>,
) -> Option<(ConfigureErrorKind, rune_gpu::Error)> {
    if let Some(error) = memory {
        return Some((ConfigureErrorKind::OutOfMemory, error));
    }
    if let Some(error) = internal.or(validation) {
        let kind = match error {
            rune_gpu::Error::OutOfMemory { .. } => ConfigureErrorKind::OutOfMemory,
            rune_gpu::Error::Internal { .. } | rune_gpu::Error::Validation { .. } => {
                ConfigureErrorKind::Refused
            }
        };
        return Some((kind, error));
    }
    None
}

/// Rejects a zero-width or zero-height configuration before `Surface::configure`, which would
/// trigger a wgpu validation error (`Surface cannot be configured with zero width/height`).
#[doc(hidden)] pub fn validate_config_size(config: &rune_gpu::SurfaceConfiguration) -> Result<(), ConfigureError> {
    if config.width == 0 || config.height == 0 {
        return Err(ConfigureError {
            kind: ConfigureErrorKind::Refused,
            message: format_error(
                "surface cannot be configured with zero width or height",
                config.width,
                config.height,
                config.format,
                config.alpha_mode,
                config.present_mode,
            ),
        });
    }
    Ok(())
}

/// Turns captured error-scope results from `configure_checked` into `Result<(), ConfigureError>`.
fn finish_configure(errors: rune_gpu::health::ScopeErrors, config: &rune_gpu::SurfaceConfiguration) -> Result<(), ConfigureError> {
    match classify_scope_error(errors.memory, errors.internal, errors.validation) {
        None => Ok(()),
        Some((kind, error)) => Err(ConfigureError {
            kind,
            message: format_error(&error.to_string(), config.width, config.height, config.format, config.alpha_mode, config.present_mode),
        }),
    }
}

/// Whether a Windows DX12 surface should request `DXGI_SWAP_EFFECT_FLIP_DISCARD` instead of
/// `DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL`.
///
/// Opaque surfaces on discrete GPUs (`RetainedDamagePolicy::Disabled`) keep `FLIP_DISCARD`
/// because they redraw whole frames and never submit `Present1` dirty rectangles. Premultiplied
/// DirectComposition surfaces (such as transparent overlays) keep `FLIP_SEQUENTIAL` whenever
/// whole frames are not forced, because DWM always alpha-blends them and `FLIP_SEQUENTIAL` is
/// required for preserving `CopyRing` sub-rectangle restores and `Present1` dirty rectangles.
#[cfg(any(target_os = "windows", test))]
#[inline]
#[doc(hidden)] pub const fn should_prefer_dx12_flip_discard(
    policy: rune_render_core::damaged::RetainedDamagePolicy,
    alpha_mode: rune_gpu::CompositeAlphaMode,
    forces_whole_frames: bool,
) -> bool {
    policy.is_disabled()
        && (forces_whole_frames
            || !matches!(alpha_mode, rune_gpu::CompositeAlphaMode::PreMultiplied))
}

/// Configures `surface`, returning a classified [`ConfigureError`] instead of panicking in wgpu's
/// default handler, so a surface the driver refuses (a broken DirectComposition path in a VM, or
/// an overlay's XWayland window on NVIDIA) can trigger adapter fallback or cost only its owner.
/// The message names the configuration for logs.
///
/// A lost device fails here even when wgpu reports nothing: it drops the `DeviceLost` that
/// `Surface::configure` returns (wgpu-30.0.1 `handle_error_inner`, "will be surfaced via
/// callback") without recording the surface's error sink, so the surface has no presentation
/// and the next `get_current_texture` panics ("Surface is not configured for presentation").
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn configure_checked(surface: &rune_gpu::Surface, gpu: &Gpu, config: &rune_gpu::SurfaceConfiguration) -> Result<(), ConfigureError> {
    if gpu.is_lost() {
        return Err(ConfigureError { kind: ConfigureErrorKind::DeviceLost, message: lost_device(config) });
    }
    validate_config_size(config)?;
    #[cfg(target_os = "windows")]
    surface.set_prefer_flip_discard(should_prefer_dx12_flip_discard(
        rune_render_core::damaged::RetainedDamagePolicy::for_adapter(Some(&gpu.adapter)),
        config.alpha_mode,
        gpu.forces_whole_frames() || super::damage::whole_frames(),
    ));
    let ((), errors) = rune_gpu::health::with_error_scopes(&gpu.device, || {
        // No other thread of Rune's submits while wgpu waits for the queue to empty: a submission
        // that lands inside the wait makes it refuse the configuration (`rune_gpu::configure`).
        rune_gpu::configure::configuring(|| surface.configure(&gpu.device, config));
        // `Device::destroy` only marks the device invalid: its lost callback runs when the device
        // next maintains itself, at the soonest a poll. Without this, a device destroyed before it
        // reported itself configures nothing while `is_lost` still reads false, and the drawable
        // its surface is asked for panics.
        rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll).ok();
    });
    if gpu.is_lost() {
        return Err(ConfigureError { kind: ConfigureErrorKind::DeviceLost, message: lost_device(config) });
    }
    finish_configure(errors, config)?;
    configured(surface);
    Ok(())
}

/// Configures `surface`, returning the formatted error string on failure.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn configure(surface: &rune_gpu::Surface, gpu: &Gpu, config: &rune_gpu::SurfaceConfiguration) -> Result<(), String> {
    configure_checked(surface, gpu, config).map_err(|error| error.message)
}

/// Each surface's last successful configuration, numbered across all of them: a configure makes a
/// new swap chain (new back buffers), so a frame that drew partly into the last one must draw
/// whole into this one (`Damage`). Wherever the configure came from: a resize, a blend switch,
/// a frame-latency change, or `acquire` retrying an outdated surface inside a frame.
static CONFIGURED: std::sync::Mutex<VecDeque<(usize, u64)>> = std::sync::Mutex::new(VecDeque::new());
static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Allocates the next monotonic non-zero swap-chain configuration generation.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn next_generation() -> u64 {
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

#[doc(hidden)] pub fn configured_key(key: usize) -> u64 {
    let n = next_generation();
    let mut all = crate::sync::lock_unpoisoned(&CONFIGURED);
    match all.iter_mut().find(|(k, _)| *k == key) {
        Some(e) => e.1 = n,
        None => all.push_back((key, n)),
    }
    // Surfaces long gone: their numbers are never read again.
    if all.len() > 64 {
        all.pop_front();
    }
    n
}

fn configured(surface: &rune_gpu::Surface) {
    configured_key(std::ptr::from_ref(surface).addr());
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn generation_for_key(key: usize) -> u64 {
    crate::sync::lock_unpoisoned(&CONFIGURED).iter().find(|(k, _)| *k == key).map_or(0, |e| e.1)
}

/// The number of `surface`'s last successful configuration (0 before any). A surface dropped and
/// another made at its address configures before it draws, so it never reads the old number.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn generation(surface: &rune_gpu::Surface) -> u64 {
    let key = std::ptr::from_ref(surface).addr();
    crate::sync::lock_unpoisoned(&CONFIGURED).iter().find(|(k, _)| *k == key).map_or(0, |e| e.1)
}

/// A configuration that never reached the surface because its device is gone.
#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn lost_device(config: &rune_gpu::SurfaceConfiguration) -> String {
    format!("the GPU device was lost ({}x{}, {:?}, {:?}, {:?})", config.width, config.height, config.format, config.alpha_mode, config.present_mode)
}

/// wgpu's error text on one line, with the configuration it refused.
#[cold]
#[inline(never)]
fn format_error(text: &str, width: u32, height: u32, format: rune_gpu::TextureFormat, alpha: rune_gpu::CompositeAlphaMode, present: rune_gpu::PresentMode) -> String {
    let mut out = String::with_capacity(text.len() + 64);
    let mut first = true;
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty() && *line != "Caused by:") {
        if !first {
            out.push_str(": ");
        }
        first = false;
        out.push_str(line);
    }
    write!(out, " ({width}x{height}, {format:?}, {alpha:?}, {present:?})").ok();
    out
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn take_sync_configure_error(surface: &rune_gpu::Surface) -> Option<String> {
    surface.take_configure_error()
}

#[cfg(all(target_arch = "wasm32", not(target_os = "unknown")))]
fn take_sync_configure_error(_surface: &rune_gpu::Surface) -> Option<String> {
    None
}

/// Configures `surface` on WebGL2, whose `wgpu-core` error scopes answer at once. A WebGPU
/// surface goes through `configure_then`: wgpu's own scopes there panic on a `GPUInternalError`.
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub fn configure_checked(surface: &rune_gpu::Surface, gpu: &Gpu, config: &rune_gpu::SurfaceConfiguration) -> Result<(), ConfigureError> {
    validate_config_size(config)?;
    let ((), errors) = rune_gpu::health::with_error_scopes(&gpu.device, || {
        surface.configure(&gpu.device, config);
    });
    if let Some(err) = take_sync_configure_error(surface) {
        return Err(ConfigureError {
            kind: ConfigureErrorKind::Refused,
            message: format_error(&err, config.width, config.height, config.format, config.alpha_mode, config.present_mode),
        });
    }
    finish_configure(errors, config)?;
    configured(surface);
    Ok(())
}

#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub fn configure(surface: &rune_gpu::Surface, gpu: &Gpu, config: &rune_gpu::SurfaceConfiguration) -> Result<(), String> {
    configure_checked(surface, gpu, config).map_err(|error| error.message)
}

/// Configures `surface` on the web and delivers the outcome to `on_result`: asynchronously via
/// the JS `GPUDevice`'s error scopes on WebGPU, or synchronously through `wgpu-core`'s scopes on
/// WebGL2. Surface configuration generation is recorded only once the outcome is known.
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub fn configure_then(
    surface: &rune_gpu::Surface,
    gpu: &Gpu,
    config: &rune_gpu::SurfaceConfiguration,
    on_result: impl FnOnce(Result<(), String>) + 'static,
) {
    if let Err(error) = validate_config_size(config) {
        on_result(Err(error.message));
        return;
    }
    if let Some(scopes) = crate::platform::target_hooks::web_push_owned_scopes(&gpu.device) {
        let (w, h, fmt, alpha, present) = (config.width, config.height, config.format, config.alpha_mode, config.present_mode);
        let key = std::ptr::from_ref(surface).addr();
        surface.configure(&gpu.device, config);
        if let Some(err) = take_sync_configure_error(surface) {
            scopes.pop(|_| {});
            on_result(Err(format_error(&err, w, h, fmt, alpha, present)));
            return;
        }
        scopes.pop(move |error| {
            let res = match error {
                None => {
                    configured_key(key);
                    Ok(())
                }
                Some(err) => Err(format_error(&err, w, h, fmt, alpha, present)),
            };
            on_result(res);
        });
        return;
    }
    on_result(configure(surface, gpu, config));
}

/// Whether a resize event handler should stage the new size and defer `wgpu::Surface::configure`
/// (`vkCreateSwapchainKHR` on X11, `IDXGISwapChain::ResizeBuffers` on Windows) until
/// `WindowFrame::acquire` instead of reconfiguring synchronously inside every resize event.
///
/// Only live GPU-backed X11 and Windows windows defer here: CPU-first windows and windows between
/// surfaces during `Host::reattach` update `config` directly with zero GPU work, while Wayland and
/// macOS keep their existing immediate-configure paths.
#[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "windows", test, feature = "test-hooks"))]
#[inline]
#[doc(hidden)] pub const fn should_defer_surface_configure(
    defer: bool,
    has_surface: bool,
    has_gpu: bool,
) -> bool {
    defer && has_surface && has_gpu
}

/// Coalesced physical drawable extent waiting to configure an X11 or Windows window's GPU swap
/// chain right before `WindowFrame::acquire` instead of synchronously inside every
/// `WindowEvent::Resized`.
///
/// Because X11 drains every queued `ConfigureNotify` in a turn before emitting a single
/// `RedrawRequested`, and Windows paces modal `WM_SIZE` bursts onto the compositor/vblank clock,
/// staging validated sizes here coalesces multi-event resize bursts into one swap-chain
/// reconfigure per presented frame, cancels round-trip bursts (`A -> B -> A`) before paint with
/// zero reconfigurations, and skips synchronous swap-chain allocation while the window is hidden,
/// covered, minimized, or gated for the current tick.
#[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "windows", test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct PendingSurfaceResize {
    target: Option<(u32, u32)>,
}

#[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "windows", test, feature = "test-hooks"))]
impl PendingSurfaceResize {
    /// Returns the latest staged extent if one is pending, otherwise `configured`.
    #[inline]
    #[doc(hidden)] pub const fn effective(self, configured: (u32, u32)) -> (u32, u32) {
        match self.target {
            Some(size) => size,
            None => configured,
        }
    }

    /// Whether a staged size differs from the currently configured swap chain.
    #[inline]
    #[doc(hidden)] pub const fn is_pending(self) -> bool {
        self.target.is_some()
    }

    /// Records a validated non-zero physical size `next` (already clamped by `drawable_size`)
    /// relative to the currently configured swap-chain size `configured`.
    ///
    /// Returns `(changed, next)`, where `changed` is `true` whenever `next` differs from the
    /// previous effective size (`self.effective(configured)`). When `next == configured`, any
    /// pending resize is cleared so round-trip bursts (`A -> B -> A`) avoid reconfiguring while
    /// still reporting `changed == true` so the runtime viewport resets back to `A`.
    #[inline]
    #[doc(hidden)] pub fn stage(&mut self, configured: (u32, u32), next: (u32, u32)) -> (bool, (u32, u32)) {
        let prev = self.effective(configured);
        let changed = next != prev;
        self.target = (next != configured).then_some(next);
        (changed, next)
    }

    /// Consumes and returns any pending target size.
    #[inline]
    #[doc(hidden)] pub fn take(&mut self) -> Option<(u32, u32)> {
        self.target.take()
    }

    /// Discards any pending target size after a direct configure, surface replacement, or
    /// zero-sized minimize.
    #[inline]
    #[doc(hidden)] pub fn clear(&mut self) {
        self.target = None;
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl super::Win {
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    #[inline]
    fn pending_surface_resize(&self) -> &PendingSurfaceResize {
        &self.native.x11_pending_resize
    }

    #[cfg(target_os = "windows")]
    #[inline]
    fn pending_surface_resize(&self) -> &PendingSurfaceResize {
        &self.native.win32_pending_resize
    }

    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    #[inline]
    fn pending_surface_resize_mut(&mut self) -> &mut PendingSurfaceResize {
        &mut self.native.x11_pending_resize
    }

    #[cfg(target_os = "windows")]
    #[inline]
    fn pending_surface_resize_mut(&mut self) -> &mut PendingSurfaceResize {
        &mut self.native.win32_pending_resize
    }

    /// Updates the window's target drawable size, returning `(changed, (width, height))`.
    ///
    /// On GPU-backed X11 and Windows windows when `defer_configure` is `true`, validates and
    /// coalesces the size into the platform's [`PendingSurfaceResize`] slot so
    /// `wgpu::Surface::configure` runs once inside `WindowFrame::acquire` rather than per queued
    /// resize event. Elsewhere delegates directly to [`Self::resize_surface`].
    #[doc(hidden)] pub fn resize_or_stage_surface(
        &mut self,
        gpu: Option<&Gpu>,
        size: winit::dpi::PhysicalSize<u32>,
        defer_configure: bool,
        meter: &mut crate::frame::surface_stats::SurfaceMeter,
    ) -> (bool, (u32, u32)) {
        #[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "windows"))]
        if should_defer_surface_configure(defer_configure, self.surface.is_some(), gpu.is_some()) {
            let configured = (self.config.width, self.config.height);
            let prev = self.pending_surface_resize().effective(configured);
            let next = super::drawable_size(
                Some(prev),
                (size.width, size.height),
                super::max_surface_dim(gpu),
            );
            let (changed, target) = self.pending_surface_resize_mut().stage(configured, next);
            if changed {
                self.damage.reset();
                super::Presented::invalidate(&mut self.presented);
                self.timer_frame.no_longer_quiet();
                self.loop_frame.touched();
                self.arm_frame_cap_urgent();
            }
            return (changed, target);
        }
        #[cfg(not(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "windows")))]
        let _defer_configure = defer_configure;
        let changed = self.resize_surface(gpu, size, meter);
        (changed, (self.config.width, self.config.height))
    }

    /// Whether a resize has been staged and not yet applied to `self.config`.
    #[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "windows"))]
    #[inline]
    #[doc(hidden)] pub fn has_pending_surface_resize(&self) -> bool {
        self.pending_surface_resize().is_pending()
    }

    /// Consumes any staged resize extent once `WindowFrame::acquire` inspects live geometry.
    #[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "windows"))]
    #[inline]
    #[doc(hidden)] pub fn take_pending_surface_resize(&mut self) -> Option<(u32, u32)> {
        self.pending_surface_resize_mut().take()
    }

    /// Clears any staged resize after a direct configure, surface replacement, or zero-size
    /// minimize.
    #[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "windows"))]
    #[inline]
    #[doc(hidden)] pub fn clear_pending_surface_resize(&mut self) {
        self.pending_surface_resize_mut().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_key_and_generation_tolerate_poisoned_mutex() {
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = CONFIGURED.lock().unwrap();
            panic!("poison configured");
        })).is_err());
        assert!(CONFIGURED.is_poisoned());
        let key = 0x5EED_CAFE_usize;
        let g = configured_key(key);
        assert_eq!(generation_for_key(key), g);
        CONFIGURED.clear_poison();
    }
}
