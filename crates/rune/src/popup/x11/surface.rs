//! Rune-owned Vulkan `wgpu::Surface` attached to an X11 `override_redirect` popup window.
//!
//! Shares the parent window's live [`Gpu`] (`wgpu::Device` + `wgpu::Queue`) without creating a
//! second GPU device. Raw `XcbDisplayHandle` / `XcbWindowHandle` values stay confined inside
//! [`create_xcb_wgpu_surface`] and never escape this module. Every [`X11PopupSurface`] is torn
//! down via [`X11PopupSurface::teardown`] strictly BEFORE `xcb_destroy_window` runs.

use std::ffi::c_void;
use std::num::NonZeroU32;
use std::ptr::NonNull;
use std::sync::Arc;
use std::time::Duration;

use raw_window_handle::{RawDisplayHandle, RawWindowHandle, XcbDisplayHandle, XcbWindowHandle};

use crate::frame::host_step::{create_frame_encoder, draw_ui, prepare_gpu_resources};
use crate::popup::{PopupFallbackReason, PresentOutcome};
use crate::render::surface_alpha::AlphaSurface;
use crate::render::{Gpu, Renderer};
use crate::runtime::RuntimeCore;

/// Fast-path retirement hint waited on the popup's last submission before dropping its
/// `wgpu::Surface`.
const POPUP_TEARDOWN_WAIT: Duration = Duration::from_millis(50);

enum AcquireDrawable {
    Ready(wgpu::SurfaceTexture),
    Deferred,
}

/// Non-blocking check that a live, non-lost shared GPU device backs Rune's window host.
pub(super) fn has_live_gpu() -> bool {
    crate::render::live_surface_gpu().is_some_and(|gpu| !gpu.is_lost())
}

/// Maximum 2D surface dimension supported by the currently live shared GPU device.
pub(super) fn live_max_texture_dim() -> u32 {
    crate::window::max_surface_dim(crate::render::live_surface_gpu().as_deref())
}

/// Creates a `wgpu::Surface<'static>` bound to `(xcb_connection, screen, xwindow)`.
///
/// # Safety
/// - `xcb_connection` must point to a valid, live `xcb_connection_t` owned by `X11PopupBackend`.
/// - `xwindow` must be a live X11 window created on `xcb_connection` at `screen`.
/// - The caller MUST tear down the returned `wgpu::Surface<'static>` via
///   [`X11PopupSurface::teardown`] strictly BEFORE calling `destroy_window(xwindow)` or closing
///   `xcb_connection` (passing `display_dead = true` if the X server connection has already died).
#[allow(unsafe_code)]
unsafe fn create_xcb_wgpu_surface(
    instance: &wgpu::Instance,
    xcb_connection: NonNull<c_void>,
    screen: i32,
    xwindow: NonZeroU32,
) -> Option<wgpu::Surface<'static>> {
    let raw_display_handle = RawDisplayHandle::Xcb(XcbDisplayHandle::new(Some(xcb_connection), screen));
    let raw_window_handle = RawWindowHandle::Xcb(XcbWindowHandle::new(xwindow));
    // SAFETY: `xcb_connection` and `xwindow` are valid live X11 handles on the owning UI thread,
    // and `X11PopupBackend::teardown_popup` guarantees `X11PopupSurface::teardown` executes
    // strictly before `destroy_window` and before `XCBConnection` drops.
    unsafe {
        instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: Some(raw_display_handle),
            raw_window_handle,
        })
    }
    .ok()
}

/// Owned Vulkan GPU surface for a single X11 popup window, sharing the parent window's `Arc<Gpu>`.
pub(super) struct X11PopupSurface {
    // Field declaration order mirrors `teardown`: release submission handle, straight-alpha pass,
    // renderer, config, and `wgpu::Surface<'static>` before dropping `Arc<Gpu>` last.
    last_submission: Option<wgpu::SubmissionIndex>,
    alpha: Option<AlphaSurface>,
    renderer: Option<Renderer>,
    config: Option<wgpu::SurfaceConfiguration>,
    surface: Option<wgpu::Surface<'static>>,
    gpu: Arc<Gpu>,
}

impl X11PopupSurface {
    /// Attaches a new `wgpu::Surface<'static>` to X11 window `xwindow`, sharing the parent's live
    /// `Gpu`. Does not configure the swapchain or present any frame until `configure_and_present`.
    ///
    /// # Safety
    /// Same preconditions as [`create_xcb_wgpu_surface`].
    #[allow(unsafe_code)]
    pub(super) unsafe fn try_create(
        xcb_connection: *mut c_void,
        screen: usize,
        xwindow: u32,
        translucent: bool,
    ) -> Result<Self, PopupFallbackReason> {
        let conn_ptr = NonNull::new(xcb_connection).ok_or(PopupFallbackReason::BackendError)?;
        let screen_i32 = i32::try_from(screen).map_err(|_| PopupFallbackReason::BackendError)?;
        let xid = NonZeroU32::new(xwindow).ok_or(PopupFallbackReason::BackendError)?;
        let gpu = crate::render::live_surface_gpu()
            .filter(|g| !g.is_lost())
            .ok_or(PopupFallbackReason::NoSurfaceRenderer)?;
        // SAFETY: caller upholds live XCB connection and window lifetime until `teardown`.
        let surface = unsafe { create_xcb_wgpu_surface(&gpu.instance, conn_ptr, screen_i32, xid) }
            .ok_or(PopupFallbackReason::SurfaceCreationFailed)?;
        let supported = (translucent
            && crate::render::translucency::serves(&gpu, &surface, wgpu::Features::empty(), true))
            || crate::render::translucency::serves(&gpu, &surface, wgpu::Features::empty(), false);
        if !supported {
            drop(surface);
            return Err(PopupFallbackReason::SurfaceCreationFailed);
        }
        Ok(Self {
            last_submission: None,
            alpha: None,
            renderer: None,
            config: None,
            surface: Some(surface),
            gpu,
        })
    }

    pub(super) fn max_texture_dim(&self) -> u32 {
        crate::window::max_surface_dim(Some(&self.gpu))
    }

    fn ensure_configured(
        &mut self,
        size: (u32, u32),
        translucent: bool,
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
        let params = crate::window::SurfaceParams {
            srgb_blend,
            frame_callback_paced: false,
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
            "the GPU adapter can't present to this X11 popup",
            |config, alpha_mode| {
                if translucent && let Some(mode) = alpha_mode {
                    config.alpha_mode = mode;
                }
                Ok(!translucent || alpha_mode.is_none())
            },
            || {
                let info = self.gpu.adapter.get_info();
                format!(
                    "could not configure X11 popup GPU surface on {:?} {}",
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
        let alpha = crate::window::alpha_pass(&self.gpu, translucent, &config, target_format);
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

    pub(super) fn configure_and_present(
        &mut self,
        size: (u32, u32),
        translucent: bool,
        rt: &mut RuntimeCore,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        if self.gpu.is_lost() {
            return Err(PopupFallbackReason::SurfaceCreationFailed);
        }
        let max_dim = self.max_texture_dim();
        if size.0 == 0 || size.1 == 0 || size.0 > max_dim || size.1 > max_dim {
            return Err(PopupFallbackReason::InvalidPlacement);
        }

        self.ensure_configured(size, translucent, rt)?;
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
        self.gpu.queue.present(frame);

        if self.gpu.is_lost() {
            return Err(PopupFallbackReason::SurfaceCreationFailed);
        }
        Ok(PresentOutcome::Presented)
    }

    pub(super) fn teardown(&mut self, display_dead: bool) {
        if display_dead {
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

impl Drop for X11PopupSurface {
    fn drop(&mut self) {
        if self.surface.is_some() {
            self.teardown(false);
        }
    }
}