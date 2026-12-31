//! Shared safe `wgpu` swapchain configuration, drawable acquisition, frame presentation, and
//! ordered GPU teardown engine for native OS popup surfaces (`Wayland`, `X11`, `macOS`, `Win32`).
//!
//! Raw OS handle creation stays strictly isolated inside each platform's own `surface.rs` module;
//! once a `wgpu::Surface<'static>` is constructed, [`PopupGpuSurface`] owns its lifecycle and
//! guarantees deterministic field drop order (`last_submission` -> `alpha` -> `renderer` ->
//! `config` -> `surface` -> `gpu`).

#![forbid(unsafe_code)]

use std::sync::Arc;
use std::time::Duration;

use crate::frame::host_step::{create_frame_encoder, draw_ui, prepare_gpu_resources};
use crate::popup::{PopupFallbackReason, PresentOutcome};
use crate::render::surface_alpha::AlphaSurface;
use crate::render::{Gpu, Renderer};
use crate::runtime::RuntimeCore;

/// Fast-path retirement hint waited on a popup's last submission before dropping its
/// `wgpu::Surface`.
const POPUP_TEARDOWN_WAIT: Duration = Duration::from_millis(50);

enum AcquireDrawable {
    Ready(rune_gpu::SurfaceTexture),
    Deferred,
}

/// Non-blocking check that a live, non-lost shared GPU device currently backs Rune's window host.
#[doc(hidden)] pub fn has_live_gpu() -> bool {
    crate::render::live_surface_gpu().is_some_and(|gpu| !gpu.is_lost())
}

/// Resolves the active, non-lost shared [`Gpu`] backing Rune's window host.
#[doc(hidden)] pub fn live_gpu() -> Result<Arc<Gpu>, PopupFallbackReason> {
    crate::render::live_surface_gpu()
        .filter(|g| !g.is_lost())
        .ok_or(PopupFallbackReason::NoSurfaceRenderer)
}

/// Maximum 2D surface dimension supported by the currently live shared GPU device (falling back to
/// 8192 when no GPU is currently attached).
#[cfg(any(target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
#[doc(hidden)] pub fn live_max_texture_dim() -> u32 {
    let gpu = crate::render::live_surface_gpu();
    crate::window::max_surface_dim(gpu.as_deref())
}

/// Per-platform swapchain configuration policy passed to [`PopupGpuSurface`].
#[doc(hidden)] pub struct PopupConfigOpts {
    pub unsupported_msg: &'static str,
    pub surface_label: &'static str,
    pub frame_callback_paced: bool,
    pub translucent: bool,
    pub sync_runtime_transparent: bool,
}

impl PopupConfigOpts {
    #[doc(hidden)] pub const fn new(
        surface_label: &'static str,
        unsupported_msg: &'static str,
        translucent: bool,
        frame_callback_paced: bool,
        sync_runtime_transparent: bool,
    ) -> Self {
        Self {
            unsupported_msg,
            surface_label,
            frame_callback_paced,
            translucent,
            sync_runtime_transparent,
        }
    }
}

/// Shared Rune-owned popup GPU surface lifecycle sharing the parent window's `Arc<Gpu>`.
#[doc(hidden)] pub struct PopupGpuSurface {
    // Field declaration order mirrors `teardown`: release submission handle, straight-alpha pass,
    // renderer, config, and `wgpu::Surface<'static>` before dropping `Arc<Gpu>` last.
    last_submission: Option<rune_gpu::SubmissionIndex>,
    alpha: Option<AlphaSurface>,
    renderer: Option<Renderer>,
    config: Option<rune_gpu::SurfaceConfiguration>,
    surface: Option<rune_gpu::Surface<'static>>,
    gpu: Arc<Gpu>,
}

impl PopupGpuSurface {
    /// Validates adapter presentation compatibility for `surface` (either translucent when
    /// `translucent` is requested, or opaque fallback) and wraps it in a [`PopupGpuSurface`].
    #[doc(hidden)] pub fn new(
        gpu: Arc<Gpu>,
        surface: rune_gpu::Surface<'static>,
        translucent: bool,
    ) -> Result<Self, PopupFallbackReason> {
        let supported = (translucent
            && crate::render::translucency::serves(&gpu, &surface, rune_gpu::Features::empty(), true))
            || crate::render::translucency::serves(&gpu, &surface, rune_gpu::Features::empty(), false);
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

    #[doc(hidden)] pub fn max_texture_dim(&self) -> u32 {
        crate::window::max_surface_dim(Some(&self.gpu))
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn raw_surface(&self) -> Option<&rune_gpu::Surface<'static>> {
        self.surface.as_ref()
    }

    #[cfg(not(target_os = "macos"))]
    #[doc(hidden)] pub fn validate_and_configure(
        &mut self,
        size: (u32, u32),
        rt: &mut RuntimeCore,
        opts: PopupConfigOpts,
    ) -> Result<bool, PopupFallbackReason> {
        self.validate_and_configure_with(size, rt, opts, |_| {}, |_| {})
    }

    /// Validates device health and `size` bounds, then configures (or reconfigures) the swapchain
    /// and renderer if dimensions or sRGB blend state changed. Returns `Ok(true)` when a swapchain
    /// `(re)configure` occurred.
    #[doc(hidden)] pub fn validate_and_configure_with(
        &mut self,
        size: (u32, u32),
        rt: &mut RuntimeCore,
        opts: PopupConfigOpts,
        on_surface: impl FnOnce(&rune_gpu::Surface<'static>),
        after_configure: impl FnOnce(&rune_gpu::Surface<'static>),
    ) -> Result<bool, PopupFallbackReason> {
        if self.gpu.is_lost() {
            return Err(PopupFallbackReason::SurfaceCreationFailed);
        }
        let max_dim = self.max_texture_dim();
        if size.0 == 0 || size.1 == 0 || size.0 > max_dim || size.1 > max_dim {
            return Err(PopupFallbackReason::InvalidPlacement);
        }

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
        on_surface(surface);
        if !needs_reconfigure {
            return Ok(false);
        }

        let params = crate::window::SurfaceParams {
            srgb_blend,
            frame_callback_paced: opts.frame_callback_paced,
            wide_color: false,
            wide_color_blend: crate::WideColorBlend::Linear,
            wide_color_depth: crate::WideColorDepth::Float16,
            vsync: true,
            present_mode: None,
            retain_large_damage: false,
            layer_cache_budget: None,
            frame_latency: crate::window::frame_latency(None),
            prewarm_effects: crate::PrewarmEffects::NONE,
            prewarm_shaders: &[],
        };
        let wants_translucent = opts.translucent;
        let label = opts.surface_label;
        let (config, opaque_fallback) = crate::window::configure_surface(
            &self.gpu,
            surface,
            size,
            &params,
            opts.unsupported_msg,
            |config, alpha_mode| {
                if wants_translucent && let Some(mode) = alpha_mode {
                    config.alpha_mode = mode;
                    Ok(false)
                } else {
                    Ok(true)
                }
            },
            || {
                let info = self.gpu.adapter.get_info();
                format!(
                    "could not configure {label} GPU surface on {:?} {}",
                    info.backend, info.name
                )
            },
        )
        .map_err(|_| PopupFallbackReason::SurfaceCreationFailed)?;

        after_configure(surface);

        let existing_renderer = self.renderer.take();
        let reused_renderer = existing_renderer.is_some();
        let mut renderer =
            crate::window::build_renderer(&self.gpu, &config, existing_renderer, &params, false)
                .map_err(|_| PopupFallbackReason::SurfaceCreationFailed)?;

        let effective_srgb = crate::window::effective_srgb_blend_for_config(&config, srgb_blend);
        if effective_srgb != rt.srgb_blend() {
            rt.set_srgb_blend(effective_srgb);
        }
        let alpha_translucent = if opts.sync_runtime_transparent {
            rt.transparent = wants_translucent && !opaque_fallback;
            rt.transparent
        } else {
            wants_translucent
        };
        let target_format = crate::window::blend_target(config.format, effective_srgb);
        crate::window::rebuild_renderer_core(&self.gpu.device, &mut renderer, target_format, rt);
        if !reused_renderer {
            rt.invalidate_text_atlas();
            rt.images.invalidate();
        }
        let alpha = crate::window::alpha_pass(&self.gpu, alpha_translucent, &config, target_format);
        self.config = Some(config);
        self.renderer = Some(renderer);
        self.alpha = alpha;
        Ok(true)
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
            rune_gpu::CurrentSurfaceTexture::Success(tex)
            | rune_gpu::CurrentSurfaceTexture::Suboptimal(tex) => Ok(AcquireDrawable::Ready(tex)),
            rune_gpu::CurrentSurfaceTexture::Outdated | rune_gpu::CurrentSurfaceTexture::Lost => {
                if self.gpu.is_lost() {
                    return Err(PopupFallbackReason::SurfaceCreationFailed);
                }
                crate::window::configure(surface, &self.gpu, config)
                    .map_err(|_| PopupFallbackReason::SurfaceCreationFailed)?;
                match surface.get_current_texture() {
                    rune_gpu::CurrentSurfaceTexture::Success(tex)
                    | rune_gpu::CurrentSurfaceTexture::Suboptimal(tex) => {
                        Ok(AcquireDrawable::Ready(tex))
                    }
                    _ if self.gpu.is_lost() => Err(PopupFallbackReason::SurfaceCreationFailed),
                    rune_gpu::CurrentSurfaceTexture::Validation => {
                        Err(PopupFallbackReason::SurfaceCreationFailed)
                    }
                    rune_gpu::CurrentSurfaceTexture::Timeout
                    | rune_gpu::CurrentSurfaceTexture::Occluded
                    | rune_gpu::CurrentSurfaceTexture::Outdated
                    | rune_gpu::CurrentSurfaceTexture::Lost => Ok(AcquireDrawable::Deferred),
                }
            }
            _ if self.gpu.is_lost() => Err(PopupFallbackReason::SurfaceCreationFailed),
            rune_gpu::CurrentSurfaceTexture::Validation => {
                Err(PopupFallbackReason::SurfaceCreationFailed)
            }
            rune_gpu::CurrentSurfaceTexture::Timeout | rune_gpu::CurrentSurfaceTexture::Occluded => {
                Ok(AcquireDrawable::Deferred)
            }
        }
    }

    /// Acquires a drawable from an already-configured swapchain, encodes and submits `rt`, runs
    /// `before_present` strictly before `queue.present`, and presents the frame.
    #[doc(hidden)] pub fn present_configured(
        &mut self,
        size: (u32, u32),
        clear_color: [f32; 4],
        rt: &mut RuntimeCore,
        before_present: &mut dyn FnMut(),
    ) -> Result<PresentOutcome, PopupFallbackReason> {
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
        let view = frame.texture.create_view(&rune_gpu::TextureViewDescriptor {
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
            clear_color,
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

        before_present();
        self.gpu.queue.present(frame);

        if self.gpu.is_lost() {
            return Err(PopupFallbackReason::SurfaceCreationFailed);
        }
        Ok(PresentOutcome::Presented)
    }

    /// Waits briefly for the last GPU submission to retire (or leaks only the WSI `wgpu::Surface`
    /// handle when `display_dead` is `true`) and releases GPU resources in deterministic order.
    #[doc(hidden)] pub fn teardown(&mut self, display_dead: bool) {
        if self.surface.is_none() {
            return;
        }
        if display_dead {
            // Abandon in-flight submission and leak only the WSI `wgpu::Surface` handle when a
            // foreign Wayland/X11 display is already dead/disconnected so WSI teardown never
            // dereferences freed display memory.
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
                    rune_gpu::PollType::Wait {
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
        // Explicitly drop `wgpu::Surface<'static>` strictly before the caller destroys OS popup
        // handles (e.g. `xdg_popup.destroy` -> `xdg_surface.destroy` -> `wl_surface.destroy`).
        drop(self.surface.take());
        if Arc::strong_count(&self.gpu) > 1
            && !self.gpu.is_lost()
            && matches!(
                rune_gpu::health::poll(&self.gpu.device, rune_gpu::PollType::Poll),
                Err(rune_gpu::health::PollFailed::Lost)
            )
        {
            self.gpu.mark_lost();
        }
    }
}

impl Drop for PopupGpuSurface {
    fn drop(&mut self) {
        self.teardown(false);
    }
}
