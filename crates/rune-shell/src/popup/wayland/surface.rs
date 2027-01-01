//! Rune-owned GPU surface attached to a Wayland `xdg_popup`'s `wl_surface`.
//!
//! Raw `Copy` display and window handles are constructed strictly inside the single private
//! `create_wayland_wgpu_surface` helper below and are never returned to callers. Every live
//! [`PopupSurface`] is stored as the first field of `PopupProxies` and torn down explicitly via
//! [`PopupSurfaceOps::teardown`] strictly before `xdg_popup.destroy` -> `xdg_surface.destroy` ->
//! `wl_surface.destroy` is sent.

use std::ffi::c_void;
use std::ptr::NonNull;

use raw_window_handle::{
    RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle,
};

use super::positioner::PopupBufferLayout;
#[cfg(target_os = "linux")]
use crate::platform::cpu_frames::{Frames, wayland::Frames as WaylandCpuFrames};
#[cfg(target_os = "linux")]
use crate::popup::cpu_surface::PopupCpuPainter;
#[doc(hidden)] pub use crate::popup::cpu_surface::has_surface_renderer;
use crate::popup::cpu_surface::{PopupSurfaceKind, current_surface_kind};
#[doc(hidden)] pub use crate::popup::gpu_surface::has_live_gpu;
use crate::popup::gpu_surface::{PopupConfigOpts, PopupGpuSurface, live_gpu};
use crate::popup::{PopupFallbackReason, PresentOutcome};
use crate::runtime::RuntimeCore;

/// Internal object-safe contract for a Wayland popup's owned GPU surface (implemented by
/// [`PopupSurface`] in production and spy doubles in mock-compositor wire tests).
#[doc(hidden)] pub trait PopupSurfaceOps {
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
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub type PopupSurfaceFactory = Box<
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
    instance: &rune_gpu::Instance,
    wl_display: NonNull<c_void>,
    wl_surface: NonNull<c_void>,
) -> Option<rune_gpu::Surface<'static>> {
    let raw_display_handle = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(wl_display));
    let raw_window_handle = RawWindowHandle::Wayland(WaylandWindowHandle::new(wl_surface));
    // SAFETY: `wl_display` and `wl_surface` are valid live pointers on the owning UI thread, and
    // `PopupProxies::destroy` + field drop order guarantee `wgpu::Surface` is dropped (or forgotten
    // on dead display) strictly before `wl_surface.destroy` executes.
    unsafe {
        instance.create_surface_unsafe(rune_gpu::SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: Some(raw_display_handle),
            raw_window_handle,
        })
    }
    .ok()
}

/// Rune-owned Wayland `xdg_popup` GPU surface sharing the parent window's live `Gpu`.
#[doc(hidden)] pub struct PopupSurface(PopupGpuSurface);

impl PopupSurface {
    /// Attaches a new `wgpu::Surface<'static>` for `wl_surface` on `display_ptr`, reusing Rune's
    /// active shared `Gpu`. Does NOT configure the swapchain or attach/commit any buffer (that
    /// happens strictly after the compositor's `xdg_surface.configure`).
    ///
    /// # Safety
    /// Same preconditions as `create_wayland_wgpu_surface`: `display_ptr` and `wl_surface` must be
    /// live on the current UI thread, and the returned [`PopupSurface`] must be torn down via
    /// [`PopupSurfaceOps::teardown`] strictly before `wl_surface.destroy` (with `display_dead =
    /// true` if `wl_display` has failed or disconnected).
    #[allow(unsafe_code)]
    #[doc(hidden)] pub unsafe fn try_create(
        display_ptr: usize,
        wl_surface: NonNull<c_void>,
    ) -> Result<Box<dyn PopupSurfaceOps>, PopupFallbackReason> {
        let wl_display =
            NonNull::new(display_ptr as *mut c_void).ok_or(PopupFallbackReason::BackendError)?;
        match current_surface_kind()? {
            PopupSurfaceKind::Gpu => {
                let gpu = live_gpu()?;
                // SAFETY: caller upholds live UI-thread Wayland display and surface ownership until
                // teardown.
                let surface =
                    unsafe { create_wayland_wgpu_surface(&gpu.instance, wl_display, wl_surface) }
                        .ok_or(PopupFallbackReason::SurfaceCreationFailed)?;
                Ok(Box::new(Self(PopupGpuSurface::new(gpu, surface, true)?)))
            }
            PopupSurfaceKind::Cpu => {
                #[cfg(target_os = "linux")]
                {
                    let frames = WaylandCpuFrames::new(
                        wl_display.as_ptr(),
                        wl_surface.as_ptr(),
                        (1, 1),
                        true,
                    )
                    .ok_or(PopupFallbackReason::SurfaceCreationFailed)?;
                    Ok(Box::new(CpuPopupSurface {
                        frames: Frames::Wayland(frames),
                        painter: PopupCpuPainter::new(),
                    }))
                }
                #[cfg(not(target_os = "linux"))]
                {
                    Err(PopupFallbackReason::NoSurfaceRenderer)
                }
            }
        }
    }
}

/// Rune-owned Wayland `xdg_popup` `wl_shm` CPU surface used when no live shared GPU is attached.
#[cfg(target_os = "linux")]
struct CpuPopupSurface {
    frames: Frames,
    painter: PopupCpuPainter,
}

#[cfg(target_os = "linux")]
impl PopupSurfaceOps for CpuPopupSurface {
    fn max_texture_dim(&self) -> u32 {
        PopupCpuPainter::max_texture_dim()
    }

    fn configure_and_present(
        &mut self,
        layout: PopupBufferLayout,
        rt: &mut RuntimeCore,
        before_present: &mut dyn FnMut(),
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        let size = (layout.buffer_width, layout.buffer_height);
        self.painter
            .present_frames(&mut self.frames, size, [0.0; 4], rt, false, before_present)
    }

    fn teardown(mut self: Box<Self>, display_dead: bool) {
        if display_dead && let Frames::Wayland(wl) = &mut self.frames {
            wl.mark_dead();
        }
        drop(self.frames);
    }
}

impl PopupSurfaceOps for PopupSurface {
    fn max_texture_dim(&self) -> u32 {
        self.0.max_texture_dim()
    }

    fn configure_and_present(
        &mut self,
        layout: PopupBufferLayout,
        rt: &mut RuntimeCore,
        before_present: &mut dyn FnMut(),
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        let size = (layout.buffer_width, layout.buffer_height);
        // Popup commits request and gate on `wl_surface.frame` (`frame_callback_paced: true`),
        // preferring `PresentMode::Mailbox` when offered so Vulkan WSI does not stack a blocking
        // FIFO barrier on top of the frame callback on hidden or occluded surfaces.
        let opts = PopupConfigOpts::new(
            "popup",
            "the GPU adapter can't present to this popup",
            true,
            true,
            false,
        );
        self.0.validate_and_configure(size, rt, opts)?;
        self.0
            .present_configured(size, [0.0; 4], rt, before_present)
    }

    fn teardown(mut self: Box<Self>, display_dead: bool) {
        self.0.teardown(display_dead);
    }
}
