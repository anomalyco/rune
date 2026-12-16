//! Configuring a window's or overlay's surface, and saying so when it can't.

use std::collections::VecDeque;
use std::fmt::Write;

use crate::render::Gpu;

/// Why `Surface::configure` failed, separating transient resource pressure and device loss from
/// a persistent driver/surface refusal so the adapter fallback chain knows whether to move on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConfigureErrorKind {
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
pub(crate) struct ConfigureError {
    pub kind: ConfigureErrorKind,
    pub message: String,
}

/// Classifies the first captured wgpu error scope result, prioritizing out-of-memory over
/// internal/validation refusals.
pub(crate) fn classify_scope_error(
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
pub(crate) fn validate_config_size(config: &rune_gpu::SurfaceConfiguration) -> Result<(), ConfigureError> {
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
pub(crate) fn configure_checked(surface: &rune_gpu::Surface, gpu: &Gpu, config: &rune_gpu::SurfaceConfiguration) -> Result<(), ConfigureError> {
    if gpu.is_lost() {
        return Err(ConfigureError { kind: ConfigureErrorKind::DeviceLost, message: lost_device(config) });
    }
    validate_config_size(config)?;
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
pub(crate) fn configure(surface: &rune_gpu::Surface, gpu: &Gpu, config: &rune_gpu::SurfaceConfiguration) -> Result<(), String> {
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
pub(crate) fn next_generation() -> u64 {
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn configured_key(key: usize) -> u64 {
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

#[cfg(test)]
pub(crate) fn generation_for_key(key: usize) -> u64 {
    crate::sync::lock_unpoisoned(&CONFIGURED).iter().find(|(k, _)| *k == key).map_or(0, |e| e.1)
}

/// The number of `surface`'s last successful configuration (0 before any). A surface dropped and
/// another made at its address configures before it draws, so it never reads the old number.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn generation(surface: &rune_gpu::Surface) -> u64 {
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

/// Configures `surface` on WebGL2, whose `wgpu-core` error scopes answer at once. A WebGPU
/// surface goes through `configure_then`: wgpu's own scopes there panic on a `GPUInternalError`.
#[cfg(target_arch = "wasm32")]
pub(crate) fn configure_checked(surface: &rune_gpu::Surface, gpu: &Gpu, config: &rune_gpu::SurfaceConfiguration) -> Result<(), ConfigureError> {
    validate_config_size(config)?;
    let ((), errors) = rune_gpu::health::with_error_scopes(&gpu.device, || {
        surface.configure(&gpu.device, config);
    });
    finish_configure(errors, config)?;
    configured(surface);
    Ok(())
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn configure(surface: &rune_gpu::Surface, gpu: &Gpu, config: &rune_gpu::SurfaceConfiguration) -> Result<(), String> {
    configure_checked(surface, gpu, config).map_err(|error| error.message)
}

/// Configures `surface` on the web and delivers the outcome to `on_result`: asynchronously via
/// the JS `GPUDevice`'s error scopes on WebGPU, or synchronously through `wgpu-core`'s scopes on
/// WebGL2. Surface configuration generation is recorded only once the outcome is known.
#[cfg(target_arch = "wasm32")]
pub(crate) fn configure_then(
    surface: &rune_gpu::Surface,
    gpu: &Gpu,
    config: &rune_gpu::SurfaceConfiguration,
    on_result: impl FnOnce(Result<(), String>) + 'static,
) {
    if let Err(error) = validate_config_size(config) {
        on_result(Err(error.message));
        return;
    }
    if let Some(scopes) = crate::platform::web::health::Scopes::push(&gpu.device) {
        let (w, h, fmt, alpha, present) = (config.width, config.height, config.format, config.alpha_mode, config.present_mode);
        let key = std::ptr::from_ref(surface).addr();
        surface.configure(&gpu.device, config);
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

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl super::Win {
    /// Updates the window's target drawable size, returning `(changed, (width, height))`.
    ///
    /// On GPU-backed X11 windows when `defer_x11` is `true` (asynchronous resize handlers that
    /// call `request_redraw` instead of drawing synchronously), validates and coalesces the size
    /// into `x11_pending_resize` so `wgpu::Surface::configure` (`vkCreateSwapchainKHR`) runs once
    /// inside `WindowFrame::acquire` rather than per queued `ConfigureNotify`. Elsewhere delegates
    /// directly to [`Self::resize_surface`].
    pub(in crate::window) fn resize_or_stage_surface(
        &mut self,
        gpu: Option<&Gpu>,
        size: winit::dpi::PhysicalSize<u32>,
        defer_x11: bool,
        meter: &mut crate::frame::surface_stats::SurfaceMeter,
    ) -> (bool, (u32, u32)) {
        #[cfg(x11)]
        if crate::platform::x11::resize_sync::should_defer_surface_configure(
            defer_x11,
            self.surface.is_some(),
            gpu.is_some(),
        ) {
            let configured = (self.config.width, self.config.height);
            let prev = self.native.x11_pending_resize.effective(configured);
            let next = super::drawable_size(
                Some(prev),
                (size.width, size.height),
                super::max_surface_dim(gpu),
            );
            let (changed, target) = self.native.x11_pending_resize.stage(configured, next);
            if changed {
                self.damage.reset();
                super::Presented::invalidate(&mut self.presented);
                self.timer_frame.no_longer_quiet();
                self.loop_frame.touched();
                self.arm_frame_cap_urgent();
            }
            return (changed, target);
        }
        #[cfg(not(x11))]
        let _defer_x11 = defer_x11;
        let changed = self.resize_surface(gpu, size, meter);
        (changed, (self.config.width, self.config.height))
    }

    /// Whether an X11 resize has been staged and not yet applied to `self.config`.
    #[cfg(x11)]
    #[inline]
    pub(in crate::window) fn has_pending_surface_resize(&self) -> bool {
        self.native.x11_pending_resize.is_pending()
    }

    /// Consumes any staged X11 resize extent once `WindowFrame::acquire` inspects live geometry.
    #[cfg(x11)]
    #[inline]
    pub(in crate::window) fn take_pending_surface_resize(&mut self) -> Option<(u32, u32)> {
        self.native.x11_pending_resize.take()
    }

    /// Clears any staged X11 resize after a surface replacement or zero-size minimize.
    #[cfg(x11)]
    #[inline]
    pub(in crate::window) fn clear_pending_surface_resize(&mut self) {
        self.native.x11_pending_resize.clear();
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
