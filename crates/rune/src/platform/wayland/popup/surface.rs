//! Rune-owned GPU surface attached to a Wayland `xdg_popup`'s `wl_surface`.
//!
//! Raw `Copy` display and window handles are constructed strictly inside the single private
//! `create_wayland_wgpu_surface` helper below and are never returned to callers. Every live
//! [`PopupSurface`] is stored as the first field of `PopupProxies` and torn down explicitly via
//! [`PopupSurfaceOps::teardown`] strictly before `xdg_popup.destroy` -> `xdg_surface.destroy` ->
//! `wl_surface.destroy` is sent.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::time::Duration;

use raw_window_handle::{
    RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle,
};

use super::positioner::PopupBufferLayout;
use crate::frame::host_step::{create_frame_encoder, draw_ui, prepare_gpu_resources};
use crate::popup::{PopupFallbackReason, PresentOutcome};
use crate::render::surface_alpha::AlphaSurface;
use crate::render::{Gpu, Renderer};
use crate::runtime::RuntimeCore;

/// Fast-path retirement hint waited on the popup's last submission before dropping its
/// `wgpu::Surface`. On a healthy GPU, small popup frames retire well under 50 ms; on a hung Vulkan
/// device, `wgpu::Surface::drop` still waits via `vkDeviceWaitIdle` so swapchain memory cannot be
/// freed while in use (safe against use-after-free).
const POPUP_TEARDOWN_WAIT: Duration = Duration::from_millis(50);

/// Result of acquiring the next popup swapchain drawable.
enum AcquireDrawable {
    Ready(wgpu::SurfaceTexture),
    Deferred,
}

/// Internal object-safe contract for a Wayland popup's owned GPU surface (implemented by
/// [`PopupSurface`] in production and spy doubles in mock-compositor wire tests).
pub(crate) trait PopupSurfaceOps {
    /// Maximum 2D surface dimension supported by the backing GPU device.
    fn max_texture_dim(&self) -> u32;

    /// Configures the swapchain (when unconfigured, resized, or blend-mode changed), renders `rt`
    /// into an acquired drawable, submits to the GPU queue, runs `before_present` (to queue and
    /// flush `ack_configure`, `set_window_geometry`, `set_buffer_scale`, and
    /// `wp_viewport.set_destination`), and presents the buffer to commit it atomically.
    fn configure_and_present(
        &mut self,
        layout: PopupBufferLayout,
        rt: &mut RuntimeCore,
        before_present: &mut dyn FnMut(),
    ) -> Result<PresentOutcome, PopupFallbackReason>;

    /// Releases or abandons the GPU surface strictly before any Wayland proxy destroy request runs.
    ///
    /// When `display_dead` is `true`, the foreign `wl_display` has failed or disconnected, so the
    /// implementation must abandon the WSI surface without touching `libwayland-client`.
    fn teardown(self: Box<Self>, display_dead: bool);
}

/// Internal factory creating an owned [`PopupSurfaceOps`] from `(display_ptr, wl_surface_ptr,
/// surface_protocol_id)`. Used so mock-compositor wire tests can verify exact drop ordering.
#[cfg(test)]
pub(crate) type PopupSurfaceFactory = Box<
    dyn FnOnce(
        usize,
        NonNull<c_void>,
        u32,
    ) -> Result<Box<dyn PopupSurfaceOps>, PopupFallbackReason>,
>;

/// Creates a `wgpu::Surface<'static>` bound to `(wl_display, wl_surface)`.
///
/// # Safety
/// - `wl_display` must point to a valid, live Wayland `wl_display` owned by the current UI thread.
/// - `wl_surface` must point to a valid, live Wayland `wl_surface` created on `wl_display`.
/// - The caller MUST keep `wgpu::Surface<'static>` owned exclusively inside the matching
///   `PopupProxies` entry and drop it (or abandon it via `std::mem::forget` when `wl_display` is
///   already dead/disconnected) strictly before sending `xdg_popup.destroy` ->
///   `xdg_surface.destroy` -> `wl_surface.destroy`.
#[allow(unsafe_code)]
unsafe fn create_wayland_wgpu_surface(
    instance: &wgpu::Instance,
    wl_display: NonNull<c_void>,
    wl_surface: NonNull<c_void>,
) -> Option<wgpu::Surface<'static>> {
    let raw_display_handle = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(wl_display));
    let raw_window_handle = RawWindowHandle::Wayland(WaylandWindowHandle::new(wl_surface));
    // SAFETY: `wl_display` and `wl_surface` are valid live pointers on the owning UI thread, and
    // `PopupProxies::destroy` + field drop order guarantee `wgpu::Surface` is dropped (or forgotten
    // on dead display) strictly before `wl_surface.destroy` executes.
    unsafe {
        instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: Some(raw_display_handle),
            raw_window_handle,
        })
    }
    .ok()
}

/// Non-blocking check that a live, non-lost shared GPU device currently backs Rune's window host.
pub(crate) fn has_live_gpu() -> bool {
    crate::render::live_surface_gpu().is_some_and(|gpu| !gpu.is_lost())
}

/// Rune-owned Wayland `xdg_popup` GPU surface sharing the parent window's live [`Gpu`].
///
/// Created before `xdg_popup.grab` and initial `wl_surface.commit()` so creation failures degrade
/// immediately to `PopupOutcome::FallbackInWindow` without ever mapping an unbuffered popup or
/// holding an invisible grab.
pub(crate) struct PopupSurface {
    // Field declaration order mirrors `teardown_inner`: release submission handle, straight-alpha
    // pass, renderer, config, and `wgpu::Surface<'static>` before dropping `Arc<Gpu>` last.
    last_submission: Option<wgpu::SubmissionIndex>,
    alpha: Option<AlphaSurface>,
    renderer: Option<Renderer>,
    config: Option<wgpu::SurfaceConfiguration>,
    surface: Option<wgpu::Surface<'static>>,
    gpu: Arc<Gpu>,
}

impl PopupSurface {
    /// Attaches a new `wgpu::Surface<'static>` for `wl_surface` on `display_ptr`, reusing Rune's
    /// active shared [`Gpu`]. Does NOT configure the swapchain or attach/commit any buffer (that
    /// happens strictly after the compositor's `xdg_surface.configure`).
    ///
    /// # Safety
    /// Same preconditions as `create_wayland_wgpu_surface`: `display_ptr` and `wl_surface` must be
    /// live on the current UI thread, and the returned [`PopupSurface`] must be torn down via
    /// [`PopupSurfaceOps::teardown`] strictly before `wl_surface.destroy` (with `display_dead =
    /// true` if `wl_display` has failed or disconnected).
    #[allow(unsafe_code)]
    pub(crate) unsafe fn try_create(
        display_ptr: usize,
        wl_surface: NonNull<c_void>,
    ) -> Result<Box<dyn PopupSurfaceOps>, PopupFallbackReason> {
        let wl_display =
            NonNull::new(display_ptr as *mut c_void).ok_or(PopupFallbackReason::BackendError)?;
        let gpu = crate::render::live_surface_gpu()
            .filter(|g| !g.is_lost())
            .ok_or(PopupFallbackReason::NoSurfaceRenderer)?;
        // SAFETY: caller upholds live UI-thread Wayland display and surface ownership until teardown.
        let surface = unsafe { create_wayland_wgpu_surface(&gpu.instance, wl_display, wl_surface) }
            .ok_or(PopupFallbackReason::SurfaceCreationFailed)?;
        let supported =
            crate::render::translucency::serves(&gpu, &surface, wgpu::Features::empty(), true)
                || crate::render::translucency::serves(
                    &gpu,
                    &surface,
                    wgpu::Features::empty(),
                    false,
                );
        if !supported {
            drop(surface);
            return Err(PopupFallbackReason::SurfaceCreationFailed);
        }
        Ok(Box::new(Self {
            last_submission: None,
            alpha: None,
            renderer: None,
            config: None,
            surface: Some(surface),
            gpu,
        }))
    }

    fn ensure_configured(
        &mut self,
        size: (u32, u32),
        rt: &mut RuntimeCore,
    ) -> Result<(), PopupFallbackReason> {
        let srgb_blend = rt.srgb_blend();
        let needs_reconfigure = match (&self.config, &self.renderer) {
            (Some(cfg), Some(renderer)) => {
                (cfg.width, cfg.height) != size || renderer.srgb_blend() != srgb_blend
            }
            _ => true,
        };
        if !needs_reconfigure {
            return Ok(());
        }
        let surface = self
            .surface
            .as_ref()
            .ok_or(PopupFallbackReason::SurfaceCreationFailed)?;
        // Popup commits request and gate on `wl_surface.frame` (`frame_callback_paced: true`),
        // preferring `PresentMode::Mailbox` when offered so Vulkan WSI does not stack a blocking
        // FIFO barrier on top of the frame callback on hidden or occluded surfaces.
        let params = crate::window::SurfaceParams {
            srgb_blend,
            frame_callback_paced: true,
            wide_color: false,
            wide_color_blend: crate::WideColorBlend::Linear,
            vsync: true,
            frame_latency: crate::window::frame_latency(None),
            prewarm_effects: crate::PrewarmEffects::NONE,
        };
        let (config, _opaque_fallback) = crate::window::configure_surface(
            &self.gpu,
            surface,
            size,
            &params,
            "the GPU adapter can't present to this popup",
            |config, translucent| {
                if let Some(mode) = translucent {
                    config.alpha_mode = mode;
                }
                Ok(translucent.is_none())
            },
            || {
                let info = self.gpu.adapter.get_info();
                format!(
                    "could not configure popup GPU surface on {:?} {}",
                    info.backend, info.name
                )
            },
        )
        .map_err(|_| PopupFallbackReason::SurfaceCreationFailed)?;

        let existing_renderer = self.renderer.take();
        let reused_renderer = existing_renderer.is_some();
        let mut renderer =
            crate::window::build_renderer(&self.gpu, &config, existing_renderer, &params, false)
                .map_err(|_| PopupFallbackReason::SurfaceCreationFailed)?;

        let effective_srgb = crate::window::effective_srgb_blend_for_config(&config, srgb_blend);
        if effective_srgb != rt.srgb_blend() {
            rt.set_srgb_blend(effective_srgb);
        }
        let target_format = crate::window::blend_target(config.format, effective_srgb);
        crate::window::rebuild_renderer_core(&self.gpu.device, &mut renderer, target_format, rt);
        if !reused_renderer {
            rt.invalidate_text_atlas();
            rt.images.invalidate();
        }
        let alpha = crate::window::alpha_pass(&self.gpu, true, &config, target_format);
        self.config = Some(config);
        self.renderer = Some(renderer);
        self.alpha = alpha;
        Ok(())
    }

    fn acquire_drawable(&self) -> Result<AcquireDrawable, PopupFallbackReason> {
        let surface = self
            .surface
            .as_ref()
            .ok_or(PopupFallbackReason::SurfaceCreationFailed)?;
        let config = self
            .config
            .as_ref()
            .ok_or(PopupFallbackReason::SurfaceCreationFailed)?;
        match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(tex)
            | wgpu::CurrentSurfaceTexture::Suboptimal(tex) => Ok(AcquireDrawable::Ready(tex)),
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                if self.gpu.is_lost() {
                    return Err(PopupFallbackReason::SurfaceCreationFailed);
                }
                // Fatal only if the driver refuses reconfiguration or the GPU device is lost.
                crate::window::configure(surface, &self.gpu, config)
                    .map_err(|_| PopupFallbackReason::SurfaceCreationFailed)?;
                match surface.get_current_texture() {
                    wgpu::CurrentSurfaceTexture::Success(tex)
                    | wgpu::CurrentSurfaceTexture::Suboptimal(tex) => {
                        Ok(AcquireDrawable::Ready(tex))
                    }
                    _ if self.gpu.is_lost() => Err(PopupFallbackReason::SurfaceCreationFailed),
                    wgpu::CurrentSurfaceTexture::Validation => {
                        Err(PopupFallbackReason::SurfaceCreationFailed)
                    }
                    wgpu::CurrentSurfaceTexture::Timeout
                    | wgpu::CurrentSurfaceTexture::Occluded
                    | wgpu::CurrentSurfaceTexture::Outdated
                    | wgpu::CurrentSurfaceTexture::Lost => Ok(AcquireDrawable::Deferred),
                }
            }
            _ if self.gpu.is_lost() => Err(PopupFallbackReason::SurfaceCreationFailed),
            wgpu::CurrentSurfaceTexture::Validation => {
                Err(PopupFallbackReason::SurfaceCreationFailed)
            }
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                Ok(AcquireDrawable::Deferred)
            }
        }
    }

    fn teardown_inner(&mut self, display_dead: bool) {
        if display_dead {
            // Abandon in-flight submission and leak only the WSI `wgpu::Surface` handle when the
            // foreign `wl_display` is already dead/disconnected so Vulkan/EGL teardown never
            // dereferences freed display memory (matching `event_loop.rs` error exit).
            self.last_submission = None;
            self.alpha = None;
            self.renderer = None;
            self.config = None;
            if let Some(surface) = self.surface.take() {
                std::mem::forget(surface);
            }
            return;
        }
        if let Some(idx) = self.last_submission.take()
            && !self.gpu.is_lost()
            && matches!(
                rune_gpu::health::poll(
                    &self.gpu.device,
                    wgpu::PollType::Wait {
                        submission_index: Some(idx),
                        timeout: Some(POPUP_TEARDOWN_WAIT),
                    },
                ),
                Err(rune_gpu::health::PollFailed::Lost)
            )
        {
            self.gpu.mark_lost();
        }
        self.alpha = None;
        self.renderer = None;
        self.config = None;
        // Explicitly drop `wgpu::Surface<'static>` strictly before the caller emits
        // `xdg_popup.destroy` -> `xdg_surface.destroy` -> `wl_surface.destroy`.
        drop(self.surface.take());
        if Arc::strong_count(&self.gpu) > 1
            && !self.gpu.is_lost()
            && matches!(
                rune_gpu::health::poll(&self.gpu.device, wgpu::PollType::Poll),
                Err(rune_gpu::health::PollFailed::Lost)
            )
        {
            self.gpu.mark_lost();
        }
    }
}

impl PopupSurfaceOps for PopupSurface {
    fn max_texture_dim(&self) -> u32 {
        crate::window::max_surface_dim(Some(&self.gpu))
    }

    fn configure_and_present(
        &mut self,
        layout: PopupBufferLayout,
        rt: &mut RuntimeCore,
        before_present: &mut dyn FnMut(),
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        if self.gpu.is_lost() {
            return Err(PopupFallbackReason::SurfaceCreationFailed);
        }
        let max_dim = self.max_texture_dim();
        let size = (layout.buffer_width, layout.buffer_height);
        if size.0 == 0 || size.1 == 0 || size.0 > max_dim || size.1 > max_dim {
            return Err(PopupFallbackReason::InvalidPlacement);
        }

        self.ensure_configured(size, rt)?;
        let frame = match self.acquire_drawable()? {
            AcquireDrawable::Ready(tex) => tex,
            AcquireDrawable::Deferred => return Ok(PresentOutcome::Deferred),
        };
        let config_format = self
            .config
            .as_ref()
            .ok_or(PopupFallbackReason::SurfaceCreationFailed)?
            .format;
        let target_format = crate::window::blend_target(config_format, rt.srgb_blend());
        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor {
            format: (target_format != config_format).then_some(target_format),
            ..Default::default()
        });

        let Some(renderer) = self.renderer.as_mut() else {
            drop((view, frame));
            return Err(PopupFallbackReason::SurfaceCreationFailed);
        };
        prepare_gpu_resources(renderer, &self.gpu, rt, size, false);
        renderer.next_instances(rt.paint_count(), None, &rt.instances);
        let mut encoder = create_frame_encoder(&self.gpu);
        let target = self.alpha.as_ref().map_or(&view, |a| &a.view);
        draw_ui(
            renderer,
            &self.gpu,
            &mut encoder,
            target,
            rt,
            size,
            [0.0; 4],
        );
        renderer.damage_drawn().ok();
        if let Some(alpha) = &self.alpha {
            alpha.draw(&mut encoder, &view);
        }
        drop(view);

        if self.gpu.is_lost() {
            drop((encoder, frame));
            return Err(PopupFallbackReason::SurfaceCreationFailed);
        }
        let submission = renderer.submit(&self.gpu.queue, encoder);
        self.last_submission = Some(submission);

        if self.gpu.is_lost() {
            drop(frame);
            return Err(PopupFallbackReason::SurfaceCreationFailed);
        }

        // Queue and flush `ack_configure`, `set_window_geometry`, `set_buffer_scale`, and
        // `wp_viewport.set_destination` on the shared `wl_display` strictly before
        // `queue.present(frame)` attaches the `wl_buffer` and calls `wl_surface.commit()`.
        before_present();
        self.gpu.queue.present(frame);

        if self.gpu.is_lost() {
            return Err(PopupFallbackReason::SurfaceCreationFailed);
        }
        Ok(PresentOutcome::Presented)
    }

    fn teardown(mut self: Box<Self>, display_dead: bool) {
        self.teardown_inner(display_dead);
    }
}

impl Drop for PopupSurface {
    fn drop(&mut self) {
        if self.surface.is_some() {
            self.teardown_inner(false);
        }
    }
}
