//! # Wayland
//!
//! **Note:** Windows don't appear on Wayland until you draw/present to them.
//!
//! By default, Winit loads system libraries using `dlopen`. This can be
//! disabled by disabling the `"wayland-dlopen"` cargo feature.
//!
//! ## Client-side decorations
//!
//! Winit provides client-side decorations by default, but the behaviour can
//! be controlled with the following feature flags:
//!
//! * `wayland-csd-adwaita` (default).
//! * `wayland-csd-adwaita-crossfont`.
//! * `wayland-csd-adwaita-notitle`.

use std::ffi::c_void;
use std::ptr::NonNull;

use crate::event_loop::{ActiveEventLoop, EventLoop, EventLoopBuilder};
use crate::monitor::MonitorHandle;
use crate::window::{Window, WindowAttributes};

pub use crate::window::Theme;

/// Additional methods on [`ActiveEventLoop`] that are specific to Wayland.
pub trait ActiveEventLoopExtWayland {
    /// True if the [`ActiveEventLoop`] uses Wayland.
    fn is_wayland(&self) -> bool;

    /// Rune: when `wake` is true, any successful Wayland display read marks the event loop as
    /// having dispatched events so `ControlFlow::Wait` runs a turn even when winit's own queues
    /// had no events. Foreign Wayland queues sharing the display (such as layer-shell overlays)
    /// dispatch on that turn without background reader threads. Off by default; no-op on X11.
    fn set_wake_on_wayland_read(&self, wake: bool);

    /// Rune: drops Wayland `WindowState` entries for every `Window` already dropped so their
    /// `xdg_toplevel`, `xdg_surface`, `wl_surface` and decoration subsurfaces queue destroy
    /// requests on the connection immediately, rather than waiting for the next event-loop
    /// iteration (which never runs once the loop is exiting). No-op on X11.
    fn reap_closed_wayland_windows(&self);
}

impl ActiveEventLoopExtWayland for ActiveEventLoop {
    #[inline]
    fn is_wayland(&self) -> bool {
        self.p.is_wayland()
    }

    #[inline]
    fn set_wake_on_wayland_read(&self, wake: bool) {
        self.p.set_wake_on_wayland_read(wake);
    }

    #[inline]
    fn reap_closed_wayland_windows(&self) {
        self.p.reap_closed_wayland_windows();
    }
}

/// Additional methods on [`EventLoop`] that are specific to Wayland.
pub trait EventLoopExtWayland {
    /// True if the [`EventLoop`] uses Wayland.
    fn is_wayland(&self) -> bool;
}

impl<T: 'static> EventLoopExtWayland for EventLoop<T> {
    #[inline]
    fn is_wayland(&self) -> bool {
        self.event_loop.is_wayland()
    }
}

/// Additional methods on [`EventLoopBuilder`] that are specific to Wayland.
pub trait EventLoopBuilderExtWayland {
    /// Force using Wayland.
    fn with_wayland(&mut self) -> &mut Self;

    /// Whether to allow the event loop to be created off of the main thread.
    ///
    /// By default, the window is only allowed to be created on the main
    /// thread, to make platform compatibility easier.
    fn with_any_thread(&mut self, any_thread: bool) -> &mut Self;
}

impl<T> EventLoopBuilderExtWayland for EventLoopBuilder<T> {
    #[inline]
    fn with_wayland(&mut self) -> &mut Self {
        self.platform_specific.forced_backend = Some(crate::platform_impl::Backend::Wayland);
        self
    }

    #[inline]
    fn with_any_thread(&mut self, any_thread: bool) -> &mut Self {
        self.platform_specific.any_thread = any_thread;
        self
    }
}

/// Additional methods on [`Window`] that are specific to Wayland.
///
/// [`Window`]: crate::window::Window
pub trait WindowExtWayland {
    /// Returns `xdg_toplevel` of the window or [`None`] if the window is X11 window.
    fn xdg_toplevel(&self) -> Option<NonNull<c_void>>;

    /// Rune: returns `xdg_surface` of the window or [`None`] if the window is an X11 window.
    ///
    /// Required by Wayland `xdg_surface.get_popup` so anchored `xdg_popup` surfaces can parent
    /// directly to this window's `xdg_surface` on the shared `wl_display`.
    fn xdg_surface(&self) -> Option<NonNull<c_void>>;

    /// Rune: logical `(x, y, width, height)` matching winit's `xdg_surface.set_window_geometry`
    /// call for this window, or [`None`] on X11.
    ///
    /// Under client-side decorations (such as `sctk-adwaita`), `(x, y)` is the frame's negative
    /// origin relative to the inner content `wl_surface` (for example `(0, -35)`). Needed to
    /// convert content-local anchor rects into window-geometry coordinates for `xdg_positioner`.
    fn wayland_window_geometry(&self) -> Option<(i32, i32, u32, u32)>;

    /// Rune: the radius, in logical points, of the arc the window's content takes at its bottom
    /// corners while floating under a Wayland client-side frame (`0.0` when maximized, tiled,
    /// full screen, server-decorated, borderless, or on X11).
    fn content_corner_radius(&self) -> f32;

    /// Rune: sets the floating bottom corner radius (in logical points) that Rune's own Wayland
    /// client-side frame clears, updating `wl_surface.set_opaque_region` so the compositor blends
    /// only the rounded bottom corner squares.
    fn set_content_corner_radius(&self, radius: f32);

    /// Rune: whether a client-side frame draws the window's decorations, true whatever state the
    /// frame is in: a maximized, tiled or fullscreen window keeps its frame, which hides parts of
    /// itself rather than going away.
    ///
    /// False when the compositor draws the decorations, when decorations are off, when no frame
    /// could be made, and on X11.
    fn has_client_side_frame(&self) -> bool;

    /// Rune: confirmed Wayland `xdg_toplevel` / `xdg-decoration` state from the latest configure:
    /// `(is_server_decoration, tiled_edges [top, right, bottom, left], wm_capabilities bits)`.
    ///
    /// Returns `None` before the initial configure and on X11. `tiled_edges` is `None` below
    /// `xdg_toplevel` v2 and `wm_capabilities` is `None` below v5.
    fn wayland_wm_state(&self) -> Option<(bool, Option<[bool; 4]>, Option<u16>)>;
}

impl WindowExtWayland for Window {
    #[inline]
    fn xdg_toplevel(&self) -> Option<NonNull<c_void>> {
        #[allow(clippy::single_match)]
        match &self.window {
            #[cfg(x11_platform)]
            crate::platform_impl::Window::X(_) => None,
            #[cfg(wayland_platform)]
            crate::platform_impl::Window::Wayland(window) => window.xdg_toplevel(),
        }
    }

    #[inline]
    fn xdg_surface(&self) -> Option<NonNull<c_void>> {
        #[allow(clippy::single_match)]
        match &self.window {
            #[cfg(x11_platform)]
            crate::platform_impl::Window::X(_) => None,
            #[cfg(wayland_platform)]
            crate::platform_impl::Window::Wayland(window) => window.xdg_surface(),
        }
    }

    #[inline]
    fn wayland_window_geometry(&self) -> Option<(i32, i32, u32, u32)> {
        #[allow(clippy::single_match)]
        match &self.window {
            #[cfg(x11_platform)]
            crate::platform_impl::Window::X(_) => None,
            #[cfg(wayland_platform)]
            crate::platform_impl::Window::Wayland(window) => Some(window.wayland_window_geometry()),
        }
    }

    #[inline]
    fn content_corner_radius(&self) -> f32 {
        #[allow(clippy::single_match)]
        match &self.window {
            #[cfg(x11_platform)]
            crate::platform_impl::Window::X(_) => 0.,
            #[cfg(wayland_platform)]
            crate::platform_impl::Window::Wayland(window) => window.content_corner_radius(),
        }
    }

    #[inline]
    fn set_content_corner_radius(&self, radius: f32) {
        #[allow(clippy::single_match)]
        match &self.window {
            #[cfg(x11_platform)]
            crate::platform_impl::Window::X(_) => {
                let _ = radius;
            },
            #[cfg(wayland_platform)]
            crate::platform_impl::Window::Wayland(window) => window.set_content_corner_radius(radius),
        }
    }

    #[inline]
    fn has_client_side_frame(&self) -> bool {
        #[allow(clippy::single_match)]
        match &self.window {
            #[cfg(x11_platform)]
            crate::platform_impl::Window::X(_) => false,
            #[cfg(wayland_platform)]
            crate::platform_impl::Window::Wayland(window) => window.has_client_side_frame(),
        }
    }

    #[inline]
    fn wayland_wm_state(&self) -> Option<(bool, Option<[bool; 4]>, Option<u16>)> {
        #[allow(clippy::single_match)]
        match &self.window {
            #[cfg(x11_platform)]
            crate::platform_impl::Window::X(_) => None,
            #[cfg(wayland_platform)]
            crate::platform_impl::Window::Wayland(window) => window.wayland_wm_state(),
        }
    }
}

/// Additional methods on [`WindowAttributes`] that are specific to Wayland.
pub trait WindowAttributesExtWayland {
    /// Build window with the given name.
    ///
    /// The `general` name sets an application ID, which should match the `.desktop`
    /// file distributed with your program. The `instance` is a `no-op`.
    ///
    /// For details about application ID conventions, see the
    /// [Desktop Entry Spec](https://specifications.freedesktop.org/desktop-entry-spec/desktop-entry-spec-latest.html#desktop-file-id)
    fn with_name(self, general: impl Into<String>, instance: impl Into<String>) -> Self;
}

impl WindowAttributesExtWayland for WindowAttributes {
    #[inline]
    fn with_name(mut self, general: impl Into<String>, instance: impl Into<String>) -> Self {
        self.platform_specific.name =
            Some(crate::platform_impl::ApplicationName::new(general.into(), instance.into()));
        self
    }
}

/// Additional methods on `MonitorHandle` that are specific to Wayland.
pub trait MonitorHandleExtWayland {
    /// Returns the inner identifier of the monitor.
    fn native_id(&self) -> u32;
}

impl MonitorHandleExtWayland for MonitorHandle {
    #[inline]
    fn native_id(&self) -> u32 {
        self.inner.native_identifier()
    }
}
