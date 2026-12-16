//! Direct native X11 backend (`rune_core::linux_x11` + optional `libloading` Xlib XIM, zero `x11-dl` / `calloop`).

pub(crate) mod atoms;
pub(crate) mod connection;
pub(crate) mod cursor;
pub(crate) mod dnd;
pub(crate) mod event_loop;
pub(crate) mod events;
pub(crate) mod hints;
pub(crate) mod input;
pub(crate) mod monitor;
pub(crate) mod ops;
pub(crate) mod sync_counter;
pub(crate) mod window;
pub(crate) mod xim;
pub(crate) mod xsettings;

pub use self::event_loop::X11EventLoop;
pub use self::window::X11Window;

use std::ptr::NonNull;
use std::sync::Arc;

use raw_window_handle::{DisplayHandle, HandleError, RawDisplayHandle, XcbDisplayHandle};

use crate::backend::DisplayBackend;
use crate::window::WindowId;

use self::connection::XConnection;

/// Converts an X11 window XID to [`WindowId`].
#[inline]
pub(crate) const fn make_window_id(xwindow: u32) -> WindowId {
    WindowId(xwindow as u64)
}

/// Reference-counted X11 display handle keeping [`XConnection`] alive.
#[derive(Clone)]
pub(crate) struct X11OwnedDisplay {
    pub(crate) xconn: Arc<XConnection>,
}

impl X11OwnedDisplay {
    pub(crate) fn new(xconn: Arc<XConnection>) -> Self {
        Self { xconn }
    }
}

impl DisplayBackend for X11OwnedDisplay {
    #[allow(unsafe_code)]
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        let ptr = NonNull::new(self.xconn.xcb().get_raw_xcb_connection());
        let handle = XcbDisplayHandle::new(ptr, self.xconn.default_screen_index() as i32);
        let raw = RawDisplayHandle::Xcb(handle);
        // SAFETY: `self.xconn` keeps the `xcb_connection_t*` alive for the lifetime of `&self`.
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }
}

#[cfg(test)]
mod tests;