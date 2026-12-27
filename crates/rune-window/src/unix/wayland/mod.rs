//! Direct native Wayland backend (`wayland-client` + `wayland-protocols`).
//!
//! Zero `smithay-client-toolkit`, zero `calloop`, zero `wayland-cursor`, zero `xcursor`.

#[cfg(feature = "wayland-full")]
pub(crate) mod color;
pub(crate) mod cursor;
pub(crate) mod dispatch;
pub(crate) mod event_loop;
#[cfg(feature = "wayland-full")]
pub(crate) mod icon;
pub(crate) mod output;
pub(crate) mod seat;
pub(crate) mod shm;
pub(crate) mod state;
pub(crate) mod window;

pub use self::event_loop::WaylandEventLoop;
pub use self::window::WaylandWindow;

use std::ptr::NonNull;

use raw_window_handle::{DisplayHandle, HandleError, RawDisplayHandle, WaylandDisplayHandle};
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::{Connection, Proxy};

use crate::backend::DisplayBackend;
use crate::dpi::{LogicalSize, PhysicalSize};
use crate::event::DeviceId;
use crate::window::WindowId;

/// Dummy Wayland device ID matching winit's single-device convention.
pub(crate) const WAYLAND_DEVICE_ID: DeviceId = DeviceId(1);

/// Derives a unique [`WindowId`] from a `wl_surface` object pointer.
#[inline]
pub(crate) fn make_window_id(surface: &WlSurface) -> WindowId {
    WindowId(surface.id().as_ptr() as usize as u64)
}

/// Converts a logical size to non-zero rounded physical pixels at `scale_factor`.
#[inline]
pub(crate) fn logical_to_physical_rounded(
    size: LogicalSize<u32>,
    scale_factor: f64,
) -> PhysicalSize<u32> {
    let width = ((f64::from(size.width) * scale_factor).round() as u32).max(1);
    let height = ((f64::from(size.height) * scale_factor).round() as u32).max(1);
    PhysicalSize::new(width, height)
}

/// Reference-counted Wayland display handle keeping the [`Connection`] alive.
#[derive(Clone)]
pub(crate) struct WaylandOwnedDisplay {
    pub(crate) conn: Connection,
}

impl WaylandOwnedDisplay {
    pub(crate) fn new(conn: Connection) -> Self {
        Self { conn }
    }
}

impl DisplayBackend for WaylandOwnedDisplay {
    #[allow(unsafe_code)]
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        let ptr = NonNull::new(self.conn.backend().display_ptr().cast())
            .ok_or(HandleError::Unavailable)?;
        let raw = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(ptr));
        // SAFETY: `self.conn` keeps the `wl_display*` alive for the lifetime of `&self`.
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }
}

#[cfg(all(test, feature = "wayland-full"))]
mod color_tests;
#[cfg(test)]
mod event_loop_tests;
#[cfg(test)]
mod frame_callback_tests;
#[cfg(test)]
mod tests;
