//! Rune-owned DX12 / DirectComposition GPU surface attached to a native Win32 popup `HWND`.
//!
//! Shares the parent window's live [`Gpu`] device and queue (never creating a second D3D12
//! device per popup), never exposes raw handles to callers, and enforces strict teardown order:
//! `AlphaSurface` -> `Renderer` -> `wgpu::Surface` (DXGI swap chain) -> `Handover`
//! (DirectComposition target/visual) -> `DestroyWindow(hwnd)`.

use std::num::NonZeroIsize;
use std::sync::Arc;
use std::time::Duration;

use windows_sys::Win32::Foundation::HWND;
use winit::raw_window_handle::{
    RawDisplayHandle, RawWindowHandle, Win32WindowHandle, WindowsDisplayHandle,
};

use crate::frame::host_step::{create_frame_encoder, draw_ui, prepare_gpu_resources};
use crate::platform::win32::dcomp_handover::Handover;
use crate::popup::{PopupFallbackReason, PresentOutcome};
use crate::render::surface_alpha::AlphaSurface;
use crate::render::{Gpu, Renderer};
use crate::runtime::RuntimeCore;

/// Fast-path retirement wait for the popup's last GPU submission before dropping its DXGI swap
/// chain, matching Wayland's `PopupSurface`.
const POPUP_TEARDOWN_WAIT: Duration = Duration::from_millis(50);

/// Explicit DirectComposition commit phase for a popup backed by [`Handover`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DcompCommitState {
    /// Opaque `DxgiFromHwnd` surface; no DirectComposition visual tree is attached.
    NotUsed,
    /// Visual tree exists and needs `IDCompositionDevice::Commit()` right after the next present.
    Pending,
    /// Visual tree has already been committed with the active swap chain.
    Committed,
}

/// Result of acquiring the next swapchain drawable.
enum AcquireDrawable {
    Ready(wgpu::SurfaceTexture),
    Deferred,
}

/// Non-blocking check that a live, non-lost shared GPU device currently backs Rune's window host.
pub(crate) fn has_live_gpu() -> bool {
    crate::render::live_surface_gpu().is_some_and(|gpu| !gpu.is_lost())
}

/// True when the live shared GPU is on DX12 and uses DirectComposition (`DxgiFromVisual`) for
/// per-pixel alpha.
pub(crate) fn prefers_direct_composition() -> bool {
    matches!(
        Gpu::dx12_swapchain_kind(),
        wgpu::Dx12SwapchainKind::DxgiFromVisual
    ) && crate::render::live_surface_gpu()
        .is_some_and(|gpu| gpu.adapter.get_info().backend == wgpu::Backend::Dx12)
}

/// Maximum 2D texture dimension supported by the live shared GPU (falling back to 8192 when no GPU
/// is currently attached).
pub(crate) fn live_max_texture_dim() -> u32 {
    let gpu = crate::render::live_surface_gpu();
    crate::window::max_surface_dim(gpu.as_deref())
}

/// Rune-owned Win32 popup GPU surface sharing the parent window's live [`Gpu`].
///
/// Field declaration order guarantees that even on unwind, `surface` (DXGI swap chain) drops
/// strictly before `handover` (DirectComposition target/visual), and both drop strictly before the
/// caller invokes `DestroyWindow(hwnd)`.
pub(crate) struct Win32PopupSurface {
    last_submission: Option<wgpu::SubmissionIndex>,
    alpha: Option<AlphaSurface>,
    renderer: Option<Renderer>,
    config: Option<wgpu::SurfaceConfiguration>,
    surface: Option<wgpu::Surface<'static>>,
    handover: Option<Handover>,
    dcomp_commit: DcompCommitState,
    gpu: Arc<Gpu>,
}

impl Win32PopupSurface {
    /// Attaches a new `wgpu::Surface<'static>` to `hwnd` reusing Rune's active shared [`Gpu`].
    ///
    /// # Safety
    /// - `hwnd` must be a live Win32 `HWND` owned by the current UI thread.
    /// - The caller MUST drop this [`Win32PopupSurface`] (or call [`Self::teardown`]) strictly
    ///   before calling `DestroyWindow(hwnd)`.
    #[allow(unsafe_code)]
    pub(crate) unsafe fn try_create(
        hwnd: HWND,
        use_dcomp: bool,
    ) -> Result<Self, PopupFallbackReason> {
        let raw_hwnd = NonZeroIsize::new(hwnd as isize).ok_or(PopupFallbackReason::BackendError)?;
        let gpu = crate::render::live_surface_gpu()
            .filter(|g| !g.is_lost())
            .ok_or(PopupFallbackReason::NoSurfaceRenderer)?;

        let (surface, handover, dcomp_commit) = if use_dcomp {
            let handover = Handover::new(raw_hwnd.get())
                .map_err(|_| PopupFallbackReason::SurfaceCreationFailed)?;
            let visual = handover.visual();
            // SAFETY: `handover` is stored in `Self` after `surface` so `surface` (DXGI swap
            // chain) always drops strictly before `handover` (DirectComposition visual/target),
            // and the caller guarantees both drop strictly before `DestroyWindow(hwnd)`.
            let surface = unsafe {
                gpu.instance
                    .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CompositionVisual(visual))
            }
            .map_err(|_| PopupFallbackReason::SurfaceCreationFailed)?;
            (surface, Some(handover), DcompCommitState::Pending)
        } else {
            let raw_window_handle = RawWindowHandle::Win32(Win32WindowHandle::new(raw_hwnd));
            let raw_display_handle = RawDisplayHandle::Windows(WindowsDisplayHandle::new());
            // SAFETY: `hwnd` is a live UI-thread window and the caller drops `Self` strictly
            // before calling `DestroyWindow(hwnd)`.
            let surface = unsafe {
                gpu.instance
                    .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                        raw_display_handle: Some(raw_display_handle),
                        raw_window_handle,
                    })
            }
            .map_err(|_| PopupFallbackReason::SurfaceCreationFailed)?;
            (surface, None, DcompCommitState::NotUsed)
        };

        let supported =
            crate::render::translucency::serves(&gpu, &surface, wgpu::Features::empty(), use_dcomp)
                || crate::render::translucency::serves(
                    &gpu,
                    &surface,
                    wgpu::Features::empty(),
                    false,
                );
        if !supported {
            drop(surface);
            drop(handover);
            return Err(PopupFallbackReason::SurfaceCreationFailed);
        }

        Ok(Self {
            last_submission: None,
            alpha: None,
            renderer: None,
            config: None,
            surface: Some(surface),
            handover,
            dcomp_commit,
            gpu,
        })
    }

    pub(crate) fn max_texture_dim(&self) -> u32 {
        crate::window::max_surface_dim(Some(&self.gpu))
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
        let transparent = self.handover.is_some();
        let params = crate::window::SurfaceParams {
            srgb_blend,
            frame_callback_paced: false,
            wide_color: false,
            wide_color_blend: crate::WideColorBlend::Linear,
            vsync: true,
            frame_latency: crate::window::frame_latency(None),
            prewarm_effects: crate::PrewarmEffects::NONE,
        };
        let (config, opaque_fallback) = crate::window::configure_surface(
            &self.gpu,
            surface,
            size,
            &params,
            "the GPU adapter can't present to this Win32 popup",
            |config, translucent| {
                if transparent && let Some(mode) = translucent {
                    config.alpha_mode = mode;
                    Ok(false)
                } else {
                    Ok(true)
                }
            },
            || {
                let info = self.gpu.adapter.get_info();
                format!(
                    "could not configure Win32 popup GPU surface on {:?} {}",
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
        rt.transparent = transparent && !opaque_fallback;
        let target_format = crate::window::blend_target(config.format, effective_srgb);
        crate::window::rebuild_renderer_core(&self.gpu.device, &mut renderer, target_format, rt);
        if !reused_renderer {
            rt.invalidate_text_atlas();
            rt.images.invalidate();
        }
        let alpha = crate::window::alpha_pass(&self.gpu, rt.transparent, &config, target_format);
        if self.handover.is_some() {
            self.dcomp_commit = DcompCommitState::Pending;
        }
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

    /// Configures (or resizes) the DXGI swap chain to `size`, renders `rt`, submits, presents, and
    /// commits DirectComposition when pending.
    pub(crate) fn configure_and_present(
        &mut self,
        size: (u32, u32),
        rt: &mut RuntimeCore,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        if self.gpu.is_lost() {
            return Err(PopupFallbackReason::SurfaceCreationFailed);
        }
        let max_dim = self.max_texture_dim();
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
        let clear = if rt.transparent {
            [0.0; 4]
        } else {
            rt.clear_color()
        };
        draw_ui(renderer, &self.gpu, &mut encoder, target, rt, size, clear);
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

        if self.dcomp_commit == DcompCommitState::Pending
            && let Some(handover) = &self.handover
        {
            handover
                .commit()
                .map_err(|_| PopupFallbackReason::SurfaceCreationFailed)?;
            self.dcomp_commit = DcompCommitState::Committed;
        }

        if self.gpu.is_lost() {
            return Err(PopupFallbackReason::SurfaceCreationFailed);
        }
        Ok(PresentOutcome::Presented)
    }

    /// Explicitly retires the last submission and drops `AlphaSurface` -> `Renderer` ->
    /// `wgpu::Surface` -> `Handover` before the caller invokes `DestroyWindow(hwnd)`.
    pub(crate) fn teardown(&mut self) {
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
        // Drop DXGI swap chain strictly before DirectComposition Handover and DestroyWindow.
        drop(self.surface.take());
        drop(self.handover.take());
        self.dcomp_commit = DcompCommitState::NotUsed;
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

impl Drop for Win32PopupSurface {
    fn drop(&mut self) {
        if self.surface.is_some() || self.handover.is_some() {
            self.teardown();
        }
    }
}
