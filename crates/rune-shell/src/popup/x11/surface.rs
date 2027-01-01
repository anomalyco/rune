//! Rune-owned Vulkan `wgpu::Surface` attached to an X11 `override_redirect` popup window.
//!
//! Shares the parent window's live `Gpu` (`wgpu::Device` + `wgpu::Queue`) without creating a
//! second GPU device. Raw `XcbDisplayHandle` / `XcbWindowHandle` values stay confined inside
//! [`create_xcb_wgpu_surface`] and never escape this module. Every [`X11PopupSurface`] is torn
//! down via [`X11PopupSurface::teardown`] strictly BEFORE `xcb_destroy_window` runs.

use std::ffi::c_void;
use std::num::NonZeroU32;
use std::ptr::NonNull;

use raw_window_handle::{RawDisplayHandle, RawWindowHandle, XcbDisplayHandle, XcbWindowHandle};

#[cfg(target_os = "linux")]
use crate::platform::cpu_frames::{Frames, Put, x11::Frames as X11CpuFrames};
#[cfg(target_os = "linux")]
use crate::popup::cpu_surface::PopupCpuPainter;
#[doc(hidden)] pub use crate::popup::cpu_surface::has_surface_renderer;
use crate::popup::cpu_surface::{PopupSurfaceKind, current_surface_kind};
use crate::popup::gpu_surface::{PopupConfigOpts, PopupGpuSurface, live_gpu};
#[doc(hidden)] pub use crate::popup::gpu_surface::{has_live_gpu, live_max_texture_dim};
use crate::popup::{PopupFallbackReason, PresentOutcome};
use crate::runtime::RuntimeCore;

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
    instance: &rune_gpu::Instance,
    xcb_connection: NonNull<c_void>,
    screen: i32,
    xwindow: NonZeroU32,
) -> Option<rune_gpu::Surface<'static>> {
    let raw_display_handle =
        RawDisplayHandle::Xcb(XcbDisplayHandle::new(Some(xcb_connection), screen));
    let raw_window_handle = RawWindowHandle::Xcb(XcbWindowHandle::new(xwindow));
    // SAFETY: `xcb_connection` and `xwindow` are valid live X11 handles on the owning UI thread,
    // and `X11PopupBackend::teardown_popup` guarantees `X11PopupSurface::teardown` executes
    // strictly before `destroy_window` and before `XCBConnection` drops.
    unsafe {
        instance.create_surface_unsafe(rune_gpu::SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: Some(raw_display_handle),
            raw_window_handle,
        })
    }
    .ok()
}

#[cfg(target_os = "linux")]
struct X11CpuSurface {
    frames: Frames,
    painter: PopupCpuPainter,
}

enum X11SurfaceInner {
    Gpu(PopupGpuSurface),
    #[cfg(target_os = "linux")]
    Cpu(Option<Box<X11CpuSurface>>),
}

/// Owned GPU (or `CpuPainter` fallback) surface for a single X11 popup window.
#[doc(hidden)] pub struct X11PopupSurface(X11SurfaceInner);

impl X11PopupSurface {
    /// Attaches a new `wgpu::Surface<'static>` (sharing the parent's live `Gpu`) or, when no live
    /// GPU is attached on Linux, a CPU `Frames` presenter to X11 window `xwindow`. Does not
    /// configure the swapchain or present any frame until `configure_and_present`.
    ///
    /// # Safety
    /// Same preconditions as [`create_xcb_wgpu_surface`].
    #[allow(unsafe_code)]
    #[doc(hidden)] pub unsafe fn try_create(
        xcb_connection: *mut c_void,
        screen: usize,
        xwindow: u32,
        visual: u32,
        translucent: bool,
    ) -> Result<Self, PopupFallbackReason> {
        let conn_ptr = NonNull::new(xcb_connection).ok_or(PopupFallbackReason::BackendError)?;
        let screen_i32 = i32::try_from(screen).map_err(|_| PopupFallbackReason::BackendError)?;
        let xid = NonZeroU32::new(xwindow).ok_or(PopupFallbackReason::BackendError)?;
        match current_surface_kind()? {
            PopupSurfaceKind::Gpu => {
                let gpu = live_gpu()?;
                // SAFETY: caller upholds live XCB connection and window lifetime until `teardown`.
                let surface =
                    unsafe { create_xcb_wgpu_surface(&gpu.instance, conn_ptr, screen_i32, xid) }
                        .ok_or(PopupFallbackReason::SurfaceCreationFailed)?;
                Ok(Self(X11SurfaceInner::Gpu(PopupGpuSurface::new(
                    gpu,
                    surface,
                    translucent,
                )?)))
            }
            PopupSurfaceKind::Cpu => {
                #[cfg(target_os = "linux")]
                {
                    let frames = X11CpuFrames::new(xwindow, visual, translucent)
                        .ok_or(PopupFallbackReason::SurfaceCreationFailed)?;
                    Ok(Self(X11SurfaceInner::Cpu(Some(Box::new(X11CpuSurface {
                        frames: Frames::X11(frames),
                        painter: PopupCpuPainter::new(),
                    })))))
                }
                #[cfg(not(target_os = "linux"))]
                {
                    let _ = visual;
                    Err(PopupFallbackReason::NoSurfaceRenderer)
                }
            }
        }
    }

    #[doc(hidden)] pub fn max_texture_dim(&self) -> u32 {
        match &self.0 {
            X11SurfaceInner::Gpu(gpu) => gpu.max_texture_dim(),
            #[cfg(target_os = "linux")]
            X11SurfaceInner::Cpu(_) => PopupCpuPainter::max_texture_dim(),
        }
    }

    #[doc(hidden)] pub fn configure_and_present(
        &mut self,
        size: (u32, u32),
        translucent: bool,
        rt: &mut RuntimeCore,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        match &mut self.0 {
            X11SurfaceInner::Gpu(gpu) => {
                let opts = PopupConfigOpts::new(
                    "X11 popup",
                    "the GPU adapter can't present to this X11 popup",
                    translucent,
                    false,
                    false,
                );
                gpu.validate_and_configure(size, rt, opts)?;
                gpu.present_configured(size, [0.0; 4], rt, &mut || {})
            }
            #[cfg(target_os = "linux")]
            X11SurfaceInner::Cpu(slot) => {
                let cpu = slot
                    .as_deref_mut()
                    .ok_or(PopupFallbackReason::SurfaceCreationFailed)?;
                let exposed = cpu.frames.exposed(false);
                let clear = if cpu.frames.has_alpha() {
                    [0.0; 4]
                } else {
                    rt.clear_color_for([size.0 as f32, size.1 as f32])
                };
                cpu.painter
                    .present_frames(&mut cpu.frames, size, clear, rt, exposed, &mut || {})
            }
        }
    }

    /// Re-uploads the last painted CPU frame after an X11 `Expose` event (X11 discards `PutImage`
    /// issued while a window is still unmapped or covered).
    #[doc(hidden)] pub fn reblit_if_cpu(&mut self) {
        #[cfg(target_os = "linux")]
        if let X11SurfaceInner::Cpu(Some(cpu)) = &mut self.0
            && cpu.frames.painted_size().is_some()
        {
            let _ = cpu.frames.present(Put::All);
        }
    }

    #[doc(hidden)] pub fn teardown(&mut self, display_dead: bool) {
        match &mut self.0 {
            X11SurfaceInner::Gpu(gpu) => gpu.teardown(display_dead),
            #[cfg(target_os = "linux")]
            X11SurfaceInner::Cpu(slot) => drop(slot.take()),
        }
    }
}
