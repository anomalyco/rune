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

use crate::platform::macos::{PresumeShown, pin_contents_top_left, sync_contents_scale};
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

/// Owned Metal GPU surface for a single macOS popup `NSPanel`, sharing the parent window's
/// `Arc<Gpu>`.
#[doc(hidden)] pub struct MacPopupSurface(PopupGpuSurface);

impl MacPopupSurface {
    /// Attaches a new Metal `wgpu::Surface<'static>` to `view`, sharing the parent's live `Gpu`.
    ///
    /// # Safety
    /// Same preconditions as [`create_appkit_wgpu_surface`].
    #[allow(unsafe_code)]
    #[doc(hidden)] pub unsafe fn try_create(view: &NSView) -> Result<Self, PopupFallbackReason> {
        let gpu = live_gpu()?;
        // SAFETY: caller upholds live main-thread `NSView` ownership until `teardown`.
        let surface = unsafe { create_appkit_wgpu_surface(&gpu.instance, view) }
            .ok_or(PopupFallbackReason::SurfaceCreationFailed)?;
        Ok(Self(PopupGpuSurface::new(gpu, surface, true)?))
    }

    #[doc(hidden)] pub fn max_texture_dim(&self) -> u32 {
        self.0.max_texture_dim()
    }

    #[doc(hidden)] pub fn sync_scale(&self, scale_factor: f32) {
        if let Some(surface) = self.0.raw_surface() {
            sync_contents_scale(surface, scale_factor);
        }
    }

    /// Configures the Metal swapchain if needed, renders `rt`, submits to the shared queue,
    /// and presents the drawable. When `presume_shown` is `true` (initial frame before the panel
    /// is ordered on screen), temporarily installs [`PresumeShown`] so `nextDrawable` is not
    /// skipped as occluded before `orderFront`.
    #[doc(hidden)] pub fn configure_and_present(
        &mut self,
        phys_size: (u32, u32),
        scale_factor: f32,
        rt: &mut RuntimeCore,
        presume_shown: bool,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        let opts = PopupConfigOpts::new(
            "macOS popup",
            "the GPU adapter can't present to this macOS popup",
            true,
            false,
            false,
        );
        self.0.validate_and_configure_with(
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
            self.0.raw_surface().and_then(PresumeShown::new)
        } else {
            None
        };
        self.0
            .present_configured(phys_size, [0.0; 4], rt, &mut || {})
    }

    /// Waits briefly for the last submission to retire and explicitly drops the Metal
    /// `wgpu::Surface<'static>` strictly before the owning `NSPanel` detaches or closes.
    #[doc(hidden)] pub fn teardown(&mut self) {
        self.0.teardown(false);
    }
}
