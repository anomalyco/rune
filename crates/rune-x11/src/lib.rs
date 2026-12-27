//! Minimal first-party X11 wire client over `dlopen("libxcb.so.1")`.
//!
//! Replaces `x11rb` + `x11rb-protocol` (`139k` LOC), `as-raw-xcb-connection`, and `gethostname`
//! with a unified `XcbConn` preserving genuine `xcb_connection_t*` handles for Vulkan WSI
//! (`vkCreateXcbSurfaceKHR`) and `libxkbcommon-x11`.
//!
//! On non-desktop-Unix targets (Windows, Apple platforms, Android, Redox, and WebAssembly) this crate
//! compiles to an empty `#![no_std]` crate with zero dependencies.

#![cfg_attr(
    not(all(
        unix,
        not(any(
            target_vendor = "apple",
            target_os = "android",
            target_os = "redox",
            target_family = "wasm"
        ))
    )),
    no_std
)]

#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub mod conn;
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub mod errors;
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub mod events;
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub mod extensions;
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub mod ffi;
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub mod props;
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub mod setup;
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub mod wire;
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub mod xproto;

#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub use conn::{
    ExtensionInformation, ExtensionSet, FdReplyCookie, ReplyCookie, UncheckedVoidCookie,
    VoidCookie, XcbConn, with_connect_lock,
};
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub use errors::{
    ConnectError, ConnectionError, ErrorKind, ParseError, ReplyError, ReplyOrIdError, X11Error,
};
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub use events::{Event, parse_xcb_event};
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub use extensions::{dri3, randr, render, shape, shm, sync, xfixes, xinput, xkb};
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub use props::{local_hostname, properties, resource_manager};
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub use setup::{Depth, Format, ImageOrder, Screen, Setup, VisualClass, Visualtype};
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub use crate::x11_atom_manager as atom_manager;

/// Universal X11 `None` resource/atom/window sentinel (`0`).
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub const NONE: u32 = 0;

/// Universal X11 `CurrentTime` timestamp sentinel (`0`).
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub const CURRENT_TIME: u32 = 0;

/// Connects to an X11 display (`None` reads `$DISPLAY`), returning `(conn, default_screen)`.
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
#[inline]
pub fn connect(dpy_name: Option<&str>) -> Result<(XcbConn, usize), ConnectError> {
    XcbConn::connect(dpy_name)
}

#[cfg(all(test, unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
mod tests;
