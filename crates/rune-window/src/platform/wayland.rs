//! Linux Wayland window and event-loop configuration and extension traits.

use std::ffi::c_void;
use std::ptr::NonNull;

use crate::event_loop::{ActiveEventLoop, EventLoop, EventLoopBuilder};
use crate::monitor::{MonitorHandle, MonitorNativeId};
use crate::platform::UnixBackendPreference;
use crate::window::{Window, WindowAttributes};

pub use crate::window::{Theme, WaylandTiledEdges, WaylandWmCapabilities, WaylandWmState};

/// Wayland-specific window creation options stored in [`WindowAttributes::wayland`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct WaylandWindowAttributes {
    /// XDG desktop application ID (`xdg_toplevel.set_app_id`).
    pub app_id: Option<String>,
    /// Optional instance identifier kept alongside `app_id`.
    pub instance_name: Option<String>,
}

/// Wayland-specific builders on [`WindowAttributes`].
pub trait WindowAttributesExtWayland {
    /// Sets the Wayland application ID (`general`) and optional instance name.
    fn with_name(self, general: impl Into<String>, instance: impl Into<String>) -> Self;
}

impl WindowAttributesExtWayland for WindowAttributes {
    fn with_name(mut self, general: impl Into<String>, instance: impl Into<String>) -> Self {
        self.wayland.app_id = Some(general.into());
        self.wayland.instance_name = Some(instance.into());
        self
    }
}

/// Wayland-specific methods on [`Window`].
pub trait WindowExtWayland {
    /// Returns the raw `xdg_toplevel` pointer on Wayland, or `None` on other backends.
    fn xdg_toplevel(&self) -> Option<NonNull<c_void>>;

    /// Returns the raw `xdg_surface` pointer on Wayland, or `None` on other backends.
    fn xdg_surface(&self) -> Option<NonNull<c_void>>;

    /// Returns logical `(x, y, width, height)` matching `xdg_surface.set_window_geometry`.
    fn wayland_window_geometry(&self) -> Option<(i32, i32, u32, u32)>;

    /// Returns the floating bottom corner radius in logical points (`0.0` off Wayland CSD).
    fn content_corner_radius(&self) -> f32;

    /// Sets the floating bottom corner radius in logical points for opaque-region updates.
    fn set_content_corner_radius(&self, radius: f32);

    /// Returns `true` when a client-side frame draws the window's decorations.
    fn has_client_side_frame(&self) -> bool;

    /// Returns confirmed Wayland `xdg_toplevel` / `xdg-decoration` configure state as
    /// `(is_server_decoration, tiled_edges [top, right, bottom, left], wm_capabilities bits)`.
    fn wayland_wm_state(&self) -> Option<(bool, Option<[bool; 4]>, Option<u16>)>;

    /// Returns the structured [`WaylandWmState`] configure snapshot, if configured.
    fn wayland_wm_state_info(&self) -> Option<WaylandWmState>;
}

impl WindowExtWayland for Window {
    fn xdg_toplevel(&self) -> Option<NonNull<c_void>> { self.platform().wayland_xdg_toplevel() }
    fn xdg_surface(&self) -> Option<NonNull<c_void>> { self.platform().wayland_xdg_surface() }
    fn wayland_window_geometry(&self) -> Option<(i32, i32, u32, u32)> { self.platform().wayland_window_geometry() }
    fn content_corner_radius(&self) -> f32 { self.platform().wayland_content_corner_radius() }
    fn set_content_corner_radius(&self, radius: f32) { self.platform().wayland_set_content_corner_radius(radius); }
    fn has_client_side_frame(&self) -> bool { self.platform().wayland_has_client_side_frame() }
    fn wayland_wm_state(&self) -> Option<(bool, Option<[bool; 4]>, Option<u16>)> {
        self.platform().wayland_wm_state().map(WaylandWmState::to_tuple)
    }
    fn wayland_wm_state_info(&self) -> Option<WaylandWmState> { self.platform().wayland_wm_state() }
}

/// Wayland-specific methods on [`ActiveEventLoop`].
pub trait ActiveEventLoopExtWayland {
    /// Returns `true` when this event loop is running on Wayland.
    fn is_wayland(&self) -> bool;

    /// Controls whether successful Wayland display reads wake `ControlFlow::Wait` for foreign queues.
    fn set_wake_on_wayland_read(&self, wake: bool);

    /// Immediately flushes destruction of already-dropped Wayland windows onto the connection.
    fn reap_closed_wayland_windows(&self);
}

impl ActiveEventLoopExtWayland for ActiveEventLoop {
    fn is_wayland(&self) -> bool { self.platform().is_wayland() }
    fn set_wake_on_wayland_read(&self, wake: bool) { self.platform().set_wake_on_wayland_read(wake); }
    fn reap_closed_wayland_windows(&self) { self.platform().reap_closed_wayland_windows(); }
}

/// Wayland-specific methods on [`EventLoop`].
pub trait EventLoopExtWayland {
    /// Returns `true` when this event loop uses Wayland.
    fn is_wayland(&self) -> bool;
}

impl<T: Send + 'static> EventLoopExtWayland for EventLoop<T> {
    #[inline]
    fn is_wayland(&self) -> bool {
        self.platform().is_wayland()
    }
}

/// Wayland-specific builders on [`EventLoopBuilder`].
pub trait EventLoopBuilderExtWayland {
    /// Selects Wayland as the preferred Unix display backend (last call wins).
    fn with_wayland(&mut self) -> &mut Self;
    /// Allows creating the event loop off the main thread.
    fn with_any_thread(&mut self, any_thread: bool) -> &mut Self;
}

impl<T: Send + 'static> EventLoopBuilderExtWayland for EventLoopBuilder<T> {
    fn with_wayland(&mut self) -> &mut Self {
        self.unix.backend = UnixBackendPreference::Wayland;
        self
    }
    fn with_any_thread(&mut self, any_thread: bool) -> &mut Self {
        self.unix.any_thread = any_thread;
        self
    }
}

/// Wayland-specific monitor identifier accessors on [`MonitorHandle`].
pub trait MonitorHandleExtWayland {
    /// Returns the Wayland `wl_output` global registry name (or `0` off Wayland).
    fn native_id(&self) -> u32;
}

impl MonitorHandleExtWayland for MonitorHandle {
    fn native_id(&self) -> u32 {
        match *self.native_id_info() {
            MonitorNativeId::Wayland(id) => id,
            _ => 0,
        }
    }
}