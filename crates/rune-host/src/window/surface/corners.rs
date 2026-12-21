//! A Wayland client-side frame's rounded corners: whether this window has any, at what radius,
//! and the pass that clears the content outside them (`render::csd_corners`).
//!
//! On Wayland compositors where Rune draws its own client-side frame (both default system CSD
//! and custom `App::titlebar` own-frame windows), floating windows round all four corners at
//! `titlebar::linux::SYSTEM_CORNER_RADIUS` and square them when maximized, tiled, or full screen.

use super::Win;
use crate::window::host::Host;

impl Host {
    /// Whether a client-side frame draws this window's decorations, whatever state the frame is in
    /// (a maximized, tiled or fullscreen window keeps its frame), asked of winit after the window's
    /// first configure: a compositor that draws the decorations itself (server side, the default on
    /// KDE, sway and Hyprland) never has one, and its windows keep exactly the surface they had.
    ///
    /// A frame's window keeps its surface's pixels' alpha for the corner arcs the content clears
    /// (`window/host/create.rs`), and is still opaque to Rune: its clear colour, its root fill and its
    /// device are an opaque window's, and only those corner pixels are transparent (`winit` keeps
    /// the rest of the window an opaque region).
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(unused_variables))]
    #[doc(hidden)] pub fn client_frame(&self, window: &winit::window::Window) -> bool {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland {
            let uses_csd = crate::titlebar::linux::wayland_uses_csd_corners(
                window,
                self.titlebar,
                self.options.borderless,
            );
            winit::platform::wayland::WindowExtWayland::set_content_corner_radius(
                window,
                if uses_csd { crate::titlebar::linux::SYSTEM_CORNER_RADIUS } else { 0.0 },
            );
            return uses_csd;
        }
        false
    }

    /// Whether this window is decorated at all on Wayland, and so may have a client-side frame:
    /// what the surface is asked for, without asking winit which decorations the compositor
    /// settled on (`client_frame`).
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn rounds_corners(&self) -> bool {
        self.wayland && !self.options.borderless
    }

    /// Computes and synchronizes the live logical 4-corner radius (in window points) for a Wayland
    /// client-side frame: `SYSTEM_CORNER_RADIUS` while floating, `0.0` when maximized, tiled, full
    /// screen, non-CSD, or opaque. Updates `WindowExtWayland::set_content_corner_radius` before
    /// returning so opaque-region and behind-window blur updates never observe a stale `0.0`
    /// radius across maximize -> restore transitions prior to the next draw.
    #[cfg_attr(
        not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))),
        allow(dead_code, unused_variables)
    )]
    #[doc(hidden)] pub fn sync_corner_radius_points(&self, window: &Win) -> f32 {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            let wm = self.app.rt().window_manager_state();
            let tiled = wm.tiled_edges.unwrap_or_default();
            let tiled = crate::titlebar::linux::Sides {
                top: tiled.top,
                right: tiled.right,
                bottom: tiled.bottom,
                left: tiled.left,
            };
            let own_frame = crate::titlebar::linux::effective_own_frame(
                window.native.own_frame,
                window.native.forced_native_frame,
                self.wayland,
                wm.decoration_mode,
            );
            let radius = live_csd_corner_radius_points(
                self.rounds_corners(),
                surface_has_csd_alpha(window.config.alpha_mode),
                own_frame,
                window.is_maximized(),
                window.is_full_screen(),
                tiled,
            );
            if self.wayland {
                winit::platform::wayland::WindowExtWayland::set_content_corner_radius(&*window.window, radius);
            }
            radius
        }
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        0.
    }

    /// The radius, in device pixels, the window's client-side frame leaves all four corners at.
    /// Zero when it leaves them square (the window is maximized, tiled, or full screen), when no
    /// such frame draws it, and when its surface can't composite translucent pixels: the content
    /// then paints as it always did, square to its edges.
    #[cfg_attr(
        not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))),
        allow(unused_variables)
    )]
    #[doc(hidden)] pub fn corner_radius(&self, window: &Win) -> f32 {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            let radius = self.sync_corner_radius_points(window);
            if radius > 0. {
                return radius_in_device_pixels(radius, self.app.rt());
            }
        }
        0.
    }
}

/// Whether `alpha_mode` explicitly composites translucent pixels for Wayland CSD corner
/// rounding. Treats [`rune_gpu::CompositeAlphaMode::Auto`] as opaque too, because Vulkan's
/// `Auto` resolves to `OPAQUE` when a window opened before its initial configure assuming server
/// decorations.
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub const fn surface_has_csd_alpha(alpha_mode: rune_gpu::CompositeAlphaMode) -> bool {
    !matches!(alpha_mode, rune_gpu::CompositeAlphaMode::Opaque | rune_gpu::CompositeAlphaMode::Auto)
}

/// Computes the live logical Wayland CSD 4-corner radius (in window points) from current window
/// state without reading any previously stored value on `winit`.
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub fn live_csd_corner_radius_points(
    rounds_corners: bool,
    has_alpha: bool,
    own_frame: bool,
    maximized: bool,
    full_screen: bool,
    tiled: crate::titlebar::linux::Sides,
) -> f32 {
    crate::titlebar::linux::system_csd_corner_radius(
        rounds_corners && has_alpha && own_frame,
        maximized,
        full_screen,
        tiled,
    )
}

/// Converts a Wayland client-side frame's bottom corner radius (in logical window points) to
/// device pixels. The frame draws at the window's backing scale, unaffected by `Cx::zoom`.
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub fn radius_in_device_pixels(radius_points: f32, rt: &crate::runtime::RuntimeCore) -> f32 {
    radius_points * rt.window_scale()
}

/// Prepares `pass` to clear `size` at `radius` device pixels, making it (or another for a surface
/// that changed its format) when it must.
#[doc(hidden)] pub fn prepare(
    pass: &mut Option<crate::render::csd_corners::CsdCorners>,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    size: (u32, u32),
    format: rune_gpu::TextureFormat,
    radius: f32,
) {
    let stale = pass.as_ref().is_some_and(|pass| pass.format() != format);
    if stale {
        *pass = None;
    }
    let pass = pass.get_or_insert_with(|| crate::render::csd_corners::CsdCorners::new(device, format));
    pass.prepare(queue, size, radius);
}

/// Clears outside a window's rounded bottom corners, after everything else that drew into
/// `target`.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn draw(
    pass: Option<&crate::render::csd_corners::CsdCorners>,
    encoder: &mut rune_gpu::CommandEncoder,
    target: &rune_gpu::TextureView,
    radius: f32,
) {
    draw_timed(pass, encoder, target, radius, None);
}

/// Clears outside a window's rounded bottom corners with optional GPU render-pass timestamps.
#[doc(hidden)] pub fn draw_timed(
    pass: Option<&crate::render::csd_corners::CsdCorners>,
    encoder: &mut rune_gpu::CommandEncoder,
    target: &rune_gpu::TextureView,
    radius: f32,
    timestamp_writes: Option<rune_gpu::RenderPassTimestampWrites<'_>>,
) {
    if radius <= 0. {
        return;
    }
    if let Some(pass) = pass {
        pass.draw_timed(encoder, target, timestamp_writes);
    }
}
