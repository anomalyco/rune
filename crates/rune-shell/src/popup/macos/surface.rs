//! Rune-owned Metal GPU surface attached to a macOS popup `NSPanel`'s content `NSView`.
//!
//! Shares the parent window's live `Gpu` (`wgpu::Device` + `wgpu::Queue`) and pipeline cache
//! without creating a second Metal device. Raw `AppKitWindowHandle` pointers stay strictly
//! confined inside [`create_appkit_wgpu_surface`] and never escape this module.
//!
//! Every [`MacPopupSurface`] is torn down via [`MacPopupSurface::teardown`] strictly BEFORE
//! `removeChildWindow` / `orderOut` / `close` runs on the owning `NSPanel`.

use std::ptr::NonNull;

use rune_objc::app_kit::NSView;
use winit::raw_window_handle::{
    AppKitDisplayHandle, AppKitWindowHandle, RawDisplayHandle, RawWindowHandle,
};

use crate::platform::cpu_frames::{Frames, macos::Frames as MacCpuFrames};
use crate::platform::macos::{PresumeShown, pin_contents_top_left, sync_contents_scale};
#[doc(hidden)] pub use crate::popup::cpu_surface::has_surface_renderer;
use crate::popup::cpu_surface::{PopupCpuPainter, PopupSurfaceKind, current_surface_kind};
#[doc(hidden)] pub use crate::popup::gpu_surface::has_live_gpu;
use crate::popup::gpu_surface::{PopupConfigOpts, PopupGpuSurface, live_gpu};
use crate::popup::{PopupFallbackReason, PresentOutcome};
use crate::runtime::RuntimeCore;

/// Creates a `wgpu::Surface<'static>` backed by `view`'s `CAMetalLayer` (works on both Rune's
/// native Metal backend and `wgpu-hal`'s Metal backend).
///
/// # Safety
/// - `view` must be a live, layer-backed `NSView` accessed on the AppKit main thread.
/// - The returned `wgpu::Surface<'static>` MUST be dropped via [`MacPopupSurface::teardown`]
///   strictly before `view` or its owning `NSPanel` is ordered out, closed, or deallocated.
#[allow(unsafe_code)]
unsafe fn create_appkit_wgpu_surface(
    instance: &rune_gpu::Instance,
    view: &NSView,
) -> Option<rune_gpu::Surface<'static>> {
    let ns_view = NonNull::from(view).cast();
    let raw_display_handle = RawDisplayHandle::AppKit(AppKitDisplayHandle::new());
    let raw_window_handle = RawWindowHandle::AppKit(AppKitWindowHandle::new(ns_view));
    // SAFETY: `view` is a live AppKit `NSView` on the main thread, and `MacPopupBackend` +
    // `PanelLifecycle` guarantee `MacPopupSurface::teardown` drops the `wgpu::Surface` strictly
    // before `removeChildWindow` / `orderOut` / `close`.
    unsafe {
        instance.create_surface_unsafe(rune_gpu::SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: Some(raw_display_handle),
            raw_window_handle,
        })
    }
    .ok()
}

struct MacCpuSurface {
    frames: Frames,
    painter: PopupCpuPainter,
}

enum MacSurfaceInner {
    Gpu(PopupGpuSurface),
    Cpu(Option<Box<MacCpuSurface>>),
}

/// Owned Metal GPU (or `CALayer` `CpuPainter` fallback) surface for a single macOS popup `NSPanel`.
#[doc(hidden)] pub struct MacPopupSurface(MacSurfaceInner);

impl MacPopupSurface {
    /// Attaches a new Metal `wgpu::Surface<'static>` (sharing the parent's live `Gpu`) or, when no
    /// live GPU is attached, a `CALayer`-backed CPU surface to `view`.
    ///
    /// # Safety
    /// Same preconditions as [`create_appkit_wgpu_surface`].
    #[allow(unsafe_code)]
    #[doc(hidden)] pub unsafe fn try_create(
        view: &NSView,
        scale_factor: f32,
    ) -> Result<Self, PopupFallbackReason> {
        match current_surface_kind()? {
            PopupSurfaceKind::Gpu => {
                let gpu = live_gpu()?;
                // SAFETY: caller upholds live main-thread `NSView` ownership until `teardown`.
                let surface = unsafe { create_appkit_wgpu_surface(&gpu.instance, view) }
                    .ok_or(PopupFallbackReason::SurfaceCreationFailed)?;
                Ok(Self(MacSurfaceInner::Gpu(PopupGpuSurface::new(
                    gpu, surface, true,
                )?)))
            }
            PopupSurfaceKind::Cpu => {
                let frames = MacCpuFrames::new_for_view(
                    view,
                    true,
                    f64::from(scale_factor),
                    crate::MacColorSpace::Srgb,
                    Default::default(),
                )
                .ok_or(PopupFallbackReason::SurfaceCreationFailed)?;
                Ok(Self(MacSurfaceInner::Cpu(Some(Box::new(MacCpuSurface {
                    frames: Frames::MacOs(frames),
                    painter: PopupCpuPainter::new(),
                })))))
            }
        }
    }

    #[doc(hidden)] pub fn max_texture_dim(&self) -> u32 {
        match &self.0 {
            MacSurfaceInner::Gpu(gpu) => gpu.max_texture_dim(),
            MacSurfaceInner::Cpu(_) => PopupCpuPainter::max_texture_dim(),
        }
    }

    #[doc(hidden)] pub fn sync_scale(&mut self, scale_factor: f32) {
        match &mut self.0 {
            MacSurfaceInner::Gpu(gpu) => {
                if let Some(surface) = gpu.raw_surface() {
                    sync_contents_scale(surface, scale_factor);
                }
            }
            MacSurfaceInner::Cpu(Some(cpu)) => cpu.frames.set_scale(f64::from(scale_factor)),
            MacSurfaceInner::Cpu(None) => {}
        }
    }

    /// Configures the surface if needed, renders `rt`, and presents the frame. On Metal, when
    /// `presume_shown` is `true` (initial frame before the panel is ordered on screen),
    /// temporarily installs [`PresumeShown`] so `nextDrawable` is not skipped as occluded before
    /// `orderFront`.
    #[doc(hidden)] pub fn configure_and_present(
        &mut self,
        phys_size: (u32, u32),
        scale_factor: f32,
        rt: &mut RuntimeCore,
        presume_shown: bool,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        match &mut self.0 {
            MacSurfaceInner::Gpu(gpu) => {
                let opts = PopupConfigOpts::new(
                    "macOS popup",
                    "the GPU adapter can't present to this macOS popup",
                    true,
                    false,
                    false,
                );
                gpu.validate_and_configure_with(
                    phys_size,
                    rt,
                    opts,
                    |surface| sync_contents_scale(surface, scale_factor),
                    |surface| {
                        pin_contents_top_left(surface, crate::MacColorSpace::Srgb, None);
                        sync_contents_scale(surface, scale_factor);
                    },
                )?;
                let _shown_guard = if presume_shown {
                    gpu.raw_surface().and_then(PresumeShown::new)
                } else {
                    None
                };
                gpu.present_configured(phys_size, [0.0; 4], rt, &mut || {})
            }
            MacSurfaceInner::Cpu(slot) => {
                let cpu = slot
                    .as_deref_mut()
                    .ok_or(PopupFallbackReason::SurfaceCreationFailed)?;
                cpu.frames.set_scale(f64::from(scale_factor));
                cpu.painter
                    .present_frames(&mut cpu.frames, phys_size, [0.0; 4], rt, false, &mut || {})
            }
        }
    }

    /// Releases the Metal `wgpu::Surface<'static>` (or detaches the CPU `CALayer` sublayer)
    /// strictly before the owning `NSPanel` detaches or closes.
    #[doc(hidden)] pub fn teardown(&mut self) {
        match &mut self.0 {
            MacSurfaceInner::Gpu(gpu) => gpu.teardown(false),
            MacSurfaceInner::Cpu(slot) => drop(slot.take()),
        }
    }
}
