//! Rune-owned Metal GPU surface attached to a macOS popup `NSPanel`'s content `NSView`.
//!
//! Shares the parent window's live [`Gpu`] (`wgpu::Device` + `wgpu::Queue`) and pipeline cache
//! without creating a second Metal device. Raw `AppKitWindowHandle` pointers stay strictly
//! confined inside [`create_appkit_wgpu_surface`] and never escape this module.
//!
//! Every [`MacPopupSurface`] is torn down via [`MacPopupSurface::teardown`] strictly BEFORE
//! `removeChildWindow` / `orderOut` / `close` runs on the owning `NSPanel`.

use std::ptr::NonNull;
use std::sync::Arc;
use std::time::Duration;

use objc2_app_kit::NSView;
use winit::raw_window_handle::{
    AppKitDisplayHandle, AppKitWindowHandle, RawDisplayHandle, RawWindowHandle,
};

use crate::frame::host_step::{create_frame_encoder, draw_ui, prepare_gpu_resources};
use crate::platform::macos::{PresumeShown, pin_contents_top_left, sync_contents_scale};
use crate::popup::{PopupFallbackReason, PresentOutcome};
use crate::render::surface_alpha::AlphaSurface;
use crate::render::{Gpu, Renderer};
use crate::runtime::RuntimeCore;

/// Fast-path retirement hint waited on the popup's last GPU submission before dropping its
/// `wgpu::Surface` so in-flight drawables settle before AppKit tears down the `NSPanel`.
const POPUP_TEARDOWN_WAIT: Duration = Duration::from_millis(50);

enum AcquireDrawable {
    Ready(wgpu::SurfaceTexture),
    Deferred,
}

/// Non-blocking check that a live, non-lost shared GPU device backs Rune's active window host.
pub(super) fn has_live_gpu() -> bool {
    crate::render::live_surface_gpu().is_some_and(|gpu| !gpu.is_lost())
}

/// Creates a `wgpu::Surface<'static>` backed by `view`'s `CAMetalLayer` (works on both Rune's
/// native Metal backend and `wgpu-hal`'s Metal backend).
///
/// # Safety
/// - `view` must be a live, layer-backed `NSView` accessed on the AppKit main thread.
/// - The returned `wgpu::Surface<'static>` MUST be dropped via [`MacPopupSurface::teardown`]
///   strictly before `view` or its owning `NSPanel` is ordered out, closed, or deallocated.
#[allow(unsafe_code)]
unsafe fn create_appkit_wgpu_surface(
    instance: &wgpu::Instance,
    view: &NSView,
) -> Option<wgpu::Surface<'static>> {
    let ns_view = NonNull::from(view).cast();
    let raw_display_handle = RawDisplayHandle::AppKit(AppKitDisplayHandle::new());
    let raw_window_handle = RawWindowHandle::AppKit(AppKitWindowHandle::new(ns_view));
    // SAFETY: `view` is a live AppKit `NSView` on the main thread, and `MacPopupBackend` +
    // `PanelLifecycle` guarantee `MacPopupSurface::teardown` drops the `wgpu::Surface` strictly
    // before `removeChildWindow` / `orderOut` / `close`.
    unsafe {
        instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: Some(raw_display_handle),
            raw_window_handle,
        })
    }
    .ok()
}

/// Owned Metal GPU surface for a single macOS popup `NSPanel`, sharing the parent window's
/// `Arc<Gpu>`.
pub(super) struct MacPopupSurface {
    // Field declaration order mirrors `teardown`: release submission handle, straight-alpha pass,
    // renderer, config, and `wgpu::Surface<'static>` before dropping `Arc<Gpu>` last.
    last_submission: Option<wgpu::SubmissionIndex>,
    alpha: Option<AlphaSurface>,
    renderer: Option<Renderer>,
    config: Option<wgpu::SurfaceConfiguration>,
    surface: Option<wgpu::Surface<'static>>,
    gpu: Arc<Gpu>,
}

impl MacPopupSurface {
    /// Attaches a new Metal `wgpu::Surface<'static>` to `view`, sharing the parent's live `Gpu`.
    ///
    /// # Safety
    /// Same preconditions as [`create_appkit_wgpu_surface`].
    #[allow(unsafe_code)]
    pub(super) unsafe fn try_create(view: &NSView) -> Result<Self, PopupFallbackReason> {
        let gpu = crate::render::live_surface_gpu()
            .filter(|g| !g.is_lost())
            .ok_or(PopupFallbackReason::NoSurfaceRenderer)?;
        // SAFETY: caller upholds live main-thread `NSView` ownership until `teardown`.
        let surface = unsafe { create_appkit_wgpu_surface(&gpu.instance, view) }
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

    pub(super) fn sync_scale(&self, scale_factor: f32) {
        if let Some(surface) = self.surface.as_ref() {
            sync_contents_scale(surface, scale_factor);
        }
    }

    fn ensure_configured(
        &mut self,
        size: (u32, u32),
        scale_factor: f32,
        rt: &mut RuntimeCore,
    ) -> Result<(), PopupFallbackReason> {
        let srgb_blend = rt.srgb_blend();
        let needs_reconfigure = match (&self.config, &self.renderer) {
            (Some(cfg), Some(renderer)) => {
                (cfg.width, cfg.height) != size || renderer.srgb_blend() != srgb_blend
            }
            _ => true,
        };
        let surface = self
            .surface
            .as_ref()
            .ok_or(PopupFallbackReason::SurfaceCreationFailed)?;
        sync_contents_scale(surface, scale_factor);
        if !needs_reconfigure {
            return Ok(());
        }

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
            "the GPU adapter can't present to this macOS popup",
            |config, translucent| {
                if let Some(mode) = translucent {
                    config.alpha_mode = mode;
                }
                Ok(translucent.is_none())
            },
            || {
                let info = self.gpu.adapter.get_info();
                format!(
                    "could not configure macOS popup GPU surface on {:?} {}",
                    info.backend, info.name
                )
            },
        )
        .map_err(|_| PopupFallbackReason::SurfaceCreationFailed)?;

        pin_contents_top_left(surface, crate::MacColorSpace::Srgb, None);
        sync_contents_scale(surface, scale_factor);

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

    /// Configures the Metal swapchain if needed, renders `rt`, submits to the shared queue,
    /// and presents the drawable. When `presume_shown` is `true` (initial frame before the panel
    /// is ordered on screen), temporarily installs [`PresumeShown`] so `nextDrawable` is not
    /// skipped as occluded before `orderFront`.
    pub(super) fn configure_and_present(
        &mut self,
        phys_size: (u32, u32),
        scale_factor: f32,
        rt: &mut RuntimeCore,
        presume_shown: bool,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        if self.gpu.is_lost() {
            return Err(PopupFallbackReason::SurfaceCreationFailed);
        }
        let max_dim = self.max_texture_dim();
        if phys_size.0 == 0 || phys_size.1 == 0 || phys_size.0 > max_dim || phys_size.1 > max_dim {
            return Err(PopupFallbackReason::InvalidPlacement);
        }

        self.ensure_configured(phys_size, scale_factor, rt)?;
        let _shown_guard = if presume_shown {
            self.surface.as_ref().and_then(PresumeShown::new)
        } else {
            None
        };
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
        prepare_gpu_resources(renderer, &self.gpu, rt, phys_size, false);
        renderer.next_instances(rt.paint_count(), None, &rt.instances);
        let mut encoder = create_frame_encoder(&self.gpu);
        let target = self.alpha.as_ref().map_or(&view, |a| &a.view);
        draw_ui(
            renderer,
            &self.gpu,
            &mut encoder,
            target,
            rt,
            phys_size,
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

    /// Waits briefly for the last submission to retire and explicitly drops the Metal
    /// `wgpu::Surface<'static>` strictly before the owning `NSPanel` detaches or closes.
    pub(super) fn teardown(&mut self) {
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

impl Drop for MacPopupSurface {
    fn drop(&mut self) {
        if self.surface.is_some() {
            self.teardown();
        }
    }
}
