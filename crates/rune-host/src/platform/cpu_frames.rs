//! Linux and macOS: where a window's CPU-drawn frames (`render::cpu_boot`) go and how they reach
//! the screen: `wl_shm` buffers attached to winit's `wl_surface` on Wayland (`wayland`), an image
//! put to the window on X11 (`x11`), or a `CGImage` assigned to a dedicated `CALayer` sublayer on
//! macOS (`macos`).
//!
//! On Linux, one side at a time sends a window's pixels to the display: these frames until the
//! window goes to the GPU, the driver's swap chain after. The switch is `Frames::retire`, made
//! before the window's Vulkan surface exists: it takes the frames and gives back a `Retired`,
//! which keeps their buffers alive (the display shows the last one until the GPU's first frame)
//! and can send nothing. That order is a rule of the display's on Wayland, not a preference: a
//! compositor with explicit synchronization (`wp_linux_drm_syncobj_manager_v1`: GNOME 47, KDE 6.1)
//! ends a client that commits a `wl_shm` buffer to a surface while a driver's synchronization
//! object for it exists (`unsupported_buffer`), and Mesa makes that object with the surface's
//! first swap chain, not with its first present (`wsi_common_wayland.c`: `wsi_wl_surface_init` in
//! 24.1 to 25.2, kept until the Vulkan surface is destroyed; `wsi_wl_surface_create_swapchain` in
//! 26, kept until the swap chain is).

use crate::render::cpu_boot::{ScrollBlit, UploadPlan};
#[cfg(target_os = "linux")]
use winit::platform::wayland::WindowExtWayland;
#[cfg(all(target_os = "linux", feature = "x11"))]
use winit::platform::x11::WindowExtX11;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use winit::window::Window;

#[cfg(all(any(test, feature = "test-hooks"), target_os = "linux"))]
#[doc(hidden)] pub mod fake;
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub mod macos;
#[cfg(target_os = "linux")]
#[doc(hidden)] pub mod wayland;
#[cfg(all(target_os = "linux", feature = "x11"))]
#[doc(hidden)] pub mod x11;

/// The buffer a frame is painted into: B, G, R, A bytes, `stride` from one row to the next,
/// the top row first. `kept`: it holds the frame painted last, so only what changed needs
/// painting; otherwise its pixels are unknown and every one is painted.
#[doc(hidden)] pub struct Canvas<'a> {
    #[doc(hidden)] pub bytes: &'a mut [u8],
    #[doc(hidden)] pub stride: usize,
    #[doc(hidden)] pub kept: bool,
}

/// Validated scroll-copy presentation plan passed to a desktop CPU frame presenter.
///
/// The CPU buffer already holds the moved rows and repainted dirty strips (`CpuPainter::paint`
/// moved them once; never re-move the CPU buffer). Presenters that maintain a separate retained
/// surface can self-copy `blit` on that surface and upload only `uploads`, while presenters that
/// copy directly from the CPU buffer (or track missed-slot damage) use `present_rects`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct ScrollPut<'a> {
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub blit: ScrollBlit,
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub uploads: &'a [[u32; 4]],
    #[doc(hidden)] pub present_rects: &'a [[u32; 4]],
}

/// What of a painted frame goes to the screen.
#[derive(Clone, Copy)]
#[doc(hidden)] pub enum Put<'a> {
    /// Only these rectangles changed, `[x0, y0, x1, y1)`; none: nothing goes.
    Rects(&'a [[u32; 4]]),
    /// Validated integer scroll-copy plan carrying the self-copy blit, dirty upload strips, and
    /// conservative full changed footprint.
    Scroll(ScrollPut<'a>),
    /// The whole frame.
    All,
}

impl<'a> Put<'a> {
    /// Builds a [`Put`] from a validated [`UploadPlan`], falling back to [`Put::All`] when a
    /// full present is owed (resize, exposure, or unretained buffer).
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn from_plan(plan: UploadPlan<'a>, owed: bool) -> Self {
        if owed {
            return Self::All;
        }
        match plan.blit {
            Some(blit) => Self::Scroll(ScrollPut {
                blit,
                uploads: plan.uploads,
                present_rects: plan.present_rects,
            }),
            None => Self::Rects(plan.present_rects),
        }
    }

    /// Conservative changed rectangles covering the full moved footprint plus dirty strips, or
    /// `None` when [`Put::All`] requests the entire frame.
    #[doc(hidden)] pub fn present_rects(&self) -> Option<&'a [[u32; 4]]> {
        match self {
            Self::Rects(rects) => Some(rects),
            Self::Scroll(scroll) => Some(scroll.present_rects),
            Self::All => None,
        }
    }

    /// Validated scroll-copy plan (`blit` + dirty `uploads`), when this frame scrolled cleanly
    /// and a full present is not owed.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn scroll_copy(&self) -> Option<(ScrollBlit, &'a [[u32; 4]])> {
        match self {
            Self::Scroll(scroll) => Some((scroll.blit, scroll.uploads)),
            Self::Rects(_) | Self::All => None,
        }
    }

    /// Whether this update carries zero changed rectangles.
    #[cfg_attr(not(any(target_os = "linux", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        matches!(self.present_rects(), Some([]))
    }
}

/// A window's CPU frames on their way to the screen.
// Without the `x11` feature a test build's only other variant is the small `Fake`; one `Frames`
// per window, so the size difference costs nothing worth a box.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[cfg_attr(all(any(test, feature = "test-hooks"), unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), not(feature = "x11")), allow(clippy::large_enum_variant))]
#[doc(hidden)] pub enum Frames {
    #[cfg(target_os = "linux")]
    Wayland(wayland::Frames),
    #[cfg(all(target_os = "linux", feature = "x11"))]
    X11(x11::Frames),
    #[cfg(target_os = "macos")]
    MacOs(macos::Frames),
    /// Frames that go nowhere and count what a display would have had.
    #[cfg(all(any(test, feature = "test-hooks"), target_os = "linux"))]
    Fake(fake::Frames),
}

/// A window's CPU frames after the window went to the GPU (`Frames::retire`): their buffers
/// live on, and nothing here can send the display a frame.
#[cfg(target_os = "linux")]
#[doc(hidden)] pub struct Retired(Frames);

#[cfg(target_os = "linux")]
impl Retired {
    /// The frame the window showed last, as `Frames::last`.
    #[doc(hidden)] pub fn last(&self) -> Option<(Vec<u8>, (u32, u32))> { self.0.last() }

    /// The frames back, for a window whose GPU surface couldn't be made and is gone again, where
    /// a surface that came and went is known to leave nothing behind on the window: X11, and a
    /// Wayland compositor without explicit synchronization. With it, whether the driver's
    /// synchronization object went with its surface is the driver's own business (Mesa's does;
    /// other drivers' can't be read), and one CPU frame committed beside it would end the app:
    /// these stay retired (`Err`).
    // Returns `Err(self)` by value to preserve ownership without heap-allocating.
    #[allow(clippy::result_large_err)]
    #[doc(hidden)] pub fn revive(self) -> Result<Frames, Retired> {
        if self.0.explicit_sync() { Err(self) } else { Ok(self.0) }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Frames {
    /// Linux: for `window`, whose frames are `size` device pixels at first. `alpha`: request
    /// buffers that composite premultiplied alpha (`wl_shm::Format::Argb8888` on Wayland; 32-bit
    /// ARGB TrueColor visual on X11, falling back to 24-bit opaque if the server gave no 32-bit
    /// visual). Check [`Frames::has_alpha`] to see whether the created buffers actually carry
    /// alpha. Returns `None` when the display has no matching CPU buffer path.
    #[cfg(target_os = "linux")]
    #[doc(hidden)] pub fn new(window: &Window, size: (u32, u32), alpha: bool) -> Option<Frames> {
        if let (Some(display), Some(surface)) =
            (window.wayland_display_ptr(), window.wayland_surface_ptr())
        {
            return wayland::Frames::new(
                display.as_ptr().cast(),
                surface.as_ptr().cast(),
                size,
                alpha,
            )
            .map(Frames::Wayland);
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if let (Some(xwin), Some(visual)) = (window.x11_window_id(), window.x11_visual_id()) {
            return x11::Frames::new(xwin, visual, alpha).map(Frames::X11);
        }
        None
    }

    #[cfg(all(any(test, feature = "test-hooks"), target_os = "linux"))]
    #[doc(hidden)] pub fn new_wayland_for_test(
        display: *mut std::ffi::c_void,
        surface: *mut std::ffi::c_void,
        size: (u32, u32),
        alpha: bool,
    ) -> Option<Frames> {
        wayland::Frames::new(display, surface, size, alpha).map(Frames::Wayland)
    }

    /// macOS: attaches a dedicated `CALayer` sublayer to `window`'s content view for presenting
    /// BGRA8 `CGImage` frames at `scale` with `color_space` and `anchor`.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn new_macos(
        window: &Window,
        alpha: bool,
        scale: f64,
        color_space: crate::MacColorSpace,
        anchor: crate::ResizeAnchor,
    ) -> Option<Frames> {
        macos::Frames::new(window, alpha, scale, color_space, anchor).map(Frames::MacOs)
    }

    /// Updates `CALayer.contentsScale` on macOS CPU frames.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn set_scale(&mut self, scale: f64) {
        let Frames::MacOs(frames) = self;
        frames.set_scale(scale);
    }

    /// Current backing scale configured on the macOS CPU `CALayer`.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn scale(&self) -> f64 {
        let Frames::MacOs(frames) = self;
        frames.scale()
    }

    /// Updates `CALayer.contentsGravity` on macOS CPU frames.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn set_anchor(&mut self, anchor: crate::ResizeAnchor) {
        let Frames::MacOs(frames) = self;
        frames.set_anchor(anchor);
    }

    /// The macOS `CALayer` sublayer displaying CPU frames, kept above native material views.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn macos_layer(&self) -> &rune_objc::Retained<rune_objc::AnyObject> {
        let Frames::MacOs(frames) = self;
        frames.layer()
    }

    /// Whether these buffers composite premultiplied alpha (`wl_shm::Format::Argb8888` on
    /// Wayland; a 32-bit ARGB TrueColor visual on X11; premultiplied-first `CGImage` on macOS).
    /// False means opaque presentation.
    #[doc(hidden)] pub fn has_alpha(&self) -> bool {
        match self {
            #[cfg(target_os = "linux")]
            Frames::Wayland(frames) => frames.has_alpha(),
            #[cfg(all(target_os = "linux", feature = "x11"))]
            Frames::X11(frames) => frames.has_alpha(),
            #[cfg(target_os = "macos")]
            Frames::MacOs(frames) => frames.has_alpha(),
            #[cfg(all(any(test, feature = "test-hooks"), target_os = "linux"))]
            Frames::Fake(frames) => frames.alpha,
        }
    }

    /// The buffer for a frame of `size`. None when there's none to paint into now (a Wayland
    /// compositor still holds every buffer; no memory): the frame is tried again later.
    #[doc(hidden)] pub fn begin(&mut self, size: (u32, u32)) -> Option<Canvas<'_>> {
        match self {
            #[cfg(target_os = "linux")]
            Frames::Wayland(frames) => frames.begin(size),
            #[cfg(all(target_os = "linux", feature = "x11"))]
            Frames::X11(frames) => frames.begin(size),
            #[cfg(target_os = "macos")]
            Frames::MacOs(frames) => frames.begin(size),
            #[cfg(all(any(test, feature = "test-hooks"), target_os = "linux"))]
            Frames::Fake(frames) => frames.begin(size),
        }
    }

    /// Current row stride in bytes of the buffer acquired by [`Self::begin`], or `0` if none.
    #[doc(hidden)] pub fn stride(&self) -> usize {
        match self {
            #[cfg(target_os = "linux")]
            Frames::Wayland(frames) => frames.stride(),
            #[cfg(all(target_os = "linux", feature = "x11"))]
            Frames::X11(frames) => frames.stride(),
            #[cfg(target_os = "macos")]
            Frames::MacOs(frames) => frames.stride(),
            #[cfg(all(any(test, feature = "test-hooks"), target_os = "linux"))]
            Frames::Fake(frames) => frames.stride(),
        }
    }

    /// Physical pixel dimensions of the last painted backing buffer, or `None` when unpainted,
    /// forgotten, or awaiting reallocation after a resize.
    #[doc(hidden)] pub fn painted_size(&self) -> Option<(u32, u32)> {
        match self {
            #[cfg(target_os = "linux")]
            Frames::Wayland(frames) => frames.painted_size(),
            #[cfg(all(target_os = "linux", feature = "x11"))]
            Frames::X11(frames) => frames.painted_size(),
            #[cfg(target_os = "macos")]
            Frames::MacOs(frames) => frames.painted_size(),
            #[cfg(all(any(test, feature = "test-hooks"), target_os = "linux"))]
            Frames::Fake(frames) => frames.painted_size(),
        }
    }

    /// Sends what `put` says of the frame `begin`'s buffer now holds. True when something went.
    #[doc(hidden)] pub fn present(&mut self, put: Put<'_>) -> bool {
        match self {
            #[cfg(target_os = "linux")]
            Frames::Wayland(frames) => frames.present(put),
            #[cfg(all(target_os = "linux", feature = "x11"))]
            Frames::X11(frames) => frames.present(put),
            #[cfg(target_os = "macos")]
            Frames::MacOs(frames) => frames.present(put),
            #[cfg(all(any(test, feature = "test-hooks"), target_os = "linux"))]
            Frames::Fake(frames) => frames.present(put),
        }
    }

    /// Whether the display asked for the window's pixels again since the last call (X11: an
    /// Expose; the server keeps nothing of a window that was covered or not yet mapped).
    /// `wait`: every request the display has had so far is answered first (a round trip).
    #[cfg(target_os = "linux")]
    #[cfg_attr(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")), allow(unused_variables))]
    #[doc(hidden)] pub fn exposed(&mut self, wait: bool) -> bool {
        match self {
            Frames::Wayland(_) => false,
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            Frames::X11(frames) => frames.exposed(wait),
            #[cfg(any(test, feature = "test-hooks"))]
            Frames::Fake(_) => false,
        }
    }

    /// Commits pending double-buffered surface state (such as `xdg_toplevel` size limits)
    /// without attaching a new buffer (Wayland); no-op elsewhere.
    #[cfg(target_os = "linux")]
    #[doc(hidden)] pub fn commit(&self) {
        match self {
            Frames::Wayland(frames) => frames.commit(),
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            Frames::X11(_) => {}
            #[cfg(any(test, feature = "test-hooks"))]
            Frames::Fake(_) => {}
        }
    }

    /// The buffers' pixels no longer count as any frame's: the next `begin` isn't `kept`.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    #[doc(hidden)] pub fn forget(&mut self) {
        match self {
            #[cfg(target_os = "linux")]
            Frames::Wayland(frames) => frames.forget(),
            #[cfg(all(target_os = "linux", feature = "x11"))]
            Frames::X11(frames) => frames.forget(),
            #[cfg(target_os = "macos")]
            Frames::MacOs(frames) => frames.forget(),
            #[cfg(all(any(test, feature = "test-hooks"), target_os = "linux"))]
            Frames::Fake(frames) => frames.forget(),
        }
    }

    /// The window goes to the GPU: from here these frames can send the display nothing (the
    /// module's rule). Called before the window's Vulkan surface is made. X11: returns once the
    /// server has every frame sent so far, so what the driver's connection draws lands after
    /// them. Wayland: one connection, nothing to wait for.
    #[cfg(target_os = "linux")]
    #[cfg_attr(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")), allow(unused_mut))]
    #[doc(hidden)] pub fn retire(mut self) -> Retired {
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if let Frames::X11(frames) = &mut self { frames.exposed(true); }
        Retired(self)
    }

    /// Whether the display ends a client that sends it a CPU frame while a GPU driver's
    /// synchronization object for the window exists (`Retired::revive`).
    #[cfg(target_os = "linux")]
    fn explicit_sync(&self) -> bool {
        match self {
            Frames::Wayland(frames) => frames.explicit_sync(),
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            Frames::X11(_) => false,
            #[cfg(all(any(test, feature = "test-hooks"), target_os = "linux"))]
            Frames::Fake(frames) => frames.explicit_sync,
        }
    }

    /// Whether the compositor paces frames itself (a Wayland frame callback, through winit's
    /// `pre_present_notify`); otherwise the window does, by the clock.
    #[cfg(target_os = "linux")]
    #[doc(hidden)] pub fn paced(&self) -> bool { matches!(self, Frames::Wayland(_)) }

    /// The frame the window shows, tightly packed B, G, R, A rows, for comparing with the GPU's.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    #[doc(hidden)] pub fn last(&self) -> Option<(Vec<u8>, (u32, u32))> {
        match self {
            #[cfg(target_os = "linux")]
            Frames::Wayland(frames) => frames.last(),
            #[cfg(all(target_os = "linux", feature = "x11"))]
            Frames::X11(frames) => frames.last(),
            #[cfg(target_os = "macos")]
            Frames::MacOs(frames) => frames.last(),
            #[cfg(all(any(test, feature = "test-hooks"), target_os = "linux"))]
            Frames::Fake(frames) => frames.last(),
        }
    }
}

/// The smallest rectangle around `rects`, cut to `size`; None when it's empty.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub fn bounds(rects: &[[u32; 4]], size: (u32, u32)) -> Option<[u32; 4]> {
    let all = rects.iter().fold([u32::MAX, u32::MAX, 0, 0], |u, r| [u[0].min(r[0]), u[1].min(r[1]), u[2].max(r[2]), u[3].max(r[3])]);
    let cut = [all[0].min(size.0), all[1].min(size.1), all[2].min(size.0), all[3].min(size.1)];
    (cut[2] > cut[0] && cut[3] > cut[1]).then_some(cut)
}
