//! Wayland idle-inhibit backend using `zwp_idle_inhibit_manager_v1` on the window's
//! `wl_surface`, reusing `SharedGlobals` from `platform::layer_shell`.
//!
//! Both `create_inhibitor` and `zwp_idle_inhibitor_v1.destroy` take effect immediately without a
//! `wl_surface.commit`; flushing the Wayland connection is sufficient. The guard must be dropped
//! strictly before the owning `winit::window::Window` (and its `wl_surface`) drops.

use std::sync::Arc;

use rune_core::linux_wayland::Proxy;
use rune_core::linux_wayland::protocol::wl_surface::WlSurface;
use rune_core::linux_wayland::wp::idle_inhibit::zv1::client::zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1;
use winit::platform::wayland::WindowExtWayland;
use winit::raw_window_handle::WaylandDisplayHandle;

use crate::platform::layer_shell::SharedGlobals;

/// RAII wrapper around one window surface's `zwp_idle_inhibitor_v1`.
pub(crate) struct WaylandGuard {
    globals: Arc<SharedGlobals>,
    /// Kept alive strictly after `inhibitor` is destroyed in `Drop`.
    _surface: WlSurface,
    inhibitor: Option<ZwpIdleInhibitorV1>,
}

impl WaylandGuard {
    pub(crate) fn acquire(window: &winit::window::Window) -> Result<Self, &'static str> {
        let Some(display_ptr) = window.wayland_display_ptr() else {
            return Err("not a Wayland window");
        };
        let Some(wl_surface) = window.wayland_surface() else {
            return Err("invalid Wayland wl_surface handle");
        };
        let globals = SharedGlobals::acquire_display(WaylandDisplayHandle::new(display_ptr))
            .ok_or("could not acquire shared Wayland globals")?;
        let surface = WlSurface::from_id(globals.conn(), wl_surface.id())
            .map_err(|_| "could not borrow Wayland wl_surface")?;
        let inhibitor = globals
            .create_idle_inhibitor(&surface)
            .ok_or("compositor does not advertise zwp_idle_inhibit_manager_v1")?;
        // Neither create_inhibitor nor destroy is double-buffered surface state; flush now.
        globals.conn().flush().ok();
        Ok(Self { globals, _surface: surface, inhibitor: Some(inhibitor) })
    }
}

impl Drop for WaylandGuard {
    fn drop(&mut self) {
        if let Some(inhibitor) = self.inhibitor.take() {
            if self.globals.is_dead() {
                std::mem::forget(inhibitor);
                return;
            }
            inhibitor.destroy();
            self.globals.conn().flush().ok();
        }
    }
}
