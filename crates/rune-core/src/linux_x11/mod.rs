//! Minimal first-party X11 wire client over `dlopen("libxcb.so.1")`.
//!
//! Replaces `x11rb` + `x11rb-protocol` (`139k` LOC), `as-raw-xcb-connection`, and `gethostname`
//! with a unified `XcbConn` preserving genuine `xcb_connection_t*` handles for Vulkan WSI
//! (`vkCreateXcbSurfaceKHR`) and `libxkbcommon-x11`.

pub mod conn;
pub mod errors;
pub mod events;
pub mod extensions;
pub mod ffi;
pub mod props;
pub mod setup;
pub mod wire;
pub mod xproto;

pub use conn::{ExtensionInformation, ExtensionSet, FdReplyCookie, ReplyCookie, VoidCookie, XcbConn};
pub use errors::{
    ConnectError, ConnectionError, ErrorKind, ParseError, ReplyError, ReplyOrIdError, X11Error,
};
pub use events::{Event, parse_xcb_event};
pub use extensions::{dri3, randr, render, shape, shm, sync, xfixes, xinput, xkb};
pub use props::{local_hostname, properties, resource_manager};
pub use setup::{Depth, Format, ImageOrder, Screen, Setup, VisualClass, Visualtype};
pub use crate::x11_atom_manager as atom_manager;

/// Universal X11 `None` resource/atom/window sentinel (`0`).
pub const NONE: u32 = 0;

/// Universal X11 `CurrentTime` timestamp sentinel (`0`).
pub const CURRENT_TIME: u32 = 0;

/// Connects to an X11 display (`None` reads `$DISPLAY`), returning `(conn, default_screen)`.
#[inline]
pub fn connect(dpy_name: Option<&str>) -> Result<(XcbConn, usize), ConnectError> {
    XcbConn::connect(dpy_name)
}

#[cfg(test)]
mod tests;