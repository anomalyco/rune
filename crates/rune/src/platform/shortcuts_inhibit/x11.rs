//! X11 per-window system shortcut inhibition via `XGrabKeyboard` / `XUngrabKeyboard`.
//!
//! Grabs the keyboard directly on winit's X11 connection with `owner_events = true` so key
//! events continue reaching the focused Rune window normally while bypassing window-manager
//! passive shortcut grabs. `Drop` ungrabs immediately on blur, hide, minimize, close, or
//! disable (strictly before `Host::win` drops).

#![allow(unsafe_code)]

use std::ffi::{c_int, c_ulong, c_void};
use std::sync::OnceLock;

use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};

use super::{AcquireError, ShortcutsInhibitStatus};

const GRAB_SUCCESS: c_int = 0;
const GRAB_MODE_ASYNC: c_int = 1;
const CURRENT_TIME: c_ulong = 0;

type XGrabKeyboardFn =
    unsafe extern "C" fn(*mut c_void, c_ulong, c_int, c_int, c_int, c_ulong) -> c_int;
type XUngrabKeyboardFn = unsafe extern "C" fn(*mut c_void, c_ulong) -> c_int;
type XFlushFn = unsafe extern "C" fn(*mut c_void) -> c_int;

struct XlibFns {
    grab: XGrabKeyboardFn,
    ungrab: XUngrabKeyboardFn,
    flush: XFlushFn,
}

fn xlib_fns() -> Option<&'static XlibFns> {
    static FNS: OnceLock<Option<XlibFns>> = OnceLock::new();
    FNS.get_or_init(|| {
        // SAFETY: Looks up standard Xlib symbols already loaded by winit (or loads libX11.so.6)
        // and transmutes non-null function pointers to their exact C ABI signatures.
        unsafe {
        let mut grab = libc::dlsym(libc::RTLD_DEFAULT, c"XGrabKeyboard".as_ptr());
        let mut ungrab = libc::dlsym(libc::RTLD_DEFAULT, c"XUngrabKeyboard".as_ptr());
        let mut flush = libc::dlsym(libc::RTLD_DEFAULT, c"XFlush".as_ptr());
        if grab.is_null() || ungrab.is_null() || flush.is_null() {
            let lib = libc::dlopen(c"libX11.so.6".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
            if !lib.is_null() {
                grab = libc::dlsym(lib, c"XGrabKeyboard".as_ptr());
                ungrab = libc::dlsym(lib, c"XUngrabKeyboard".as_ptr());
                flush = libc::dlsym(lib, c"XFlush".as_ptr());
            }
        }
        if grab.is_null() || ungrab.is_null() || flush.is_null() {
            return None;
        }
        Some(XlibFns {
            grab: std::mem::transmute::<*mut c_void, XGrabKeyboardFn>(grab),
            ungrab: std::mem::transmute::<*mut c_void, XUngrabKeyboardFn>(ungrab),
            flush: std::mem::transmute::<*mut c_void, XFlushFn>(flush),
        })
        }
    })
    .as_ref()
}

enum NativeConnection {
    Xlib(*mut c_void),
    Xcb(*mut c_void),
}

/// RAII keyboard grab on winit's live X11 connection.
///
/// Owned by `Host::shortcuts_inhibit`, which is declared strictly before `Host::win` and
/// explicitly released before window teardown so the borrowed display pointer is always live.
pub(crate) struct X11Guard {
    conn: NativeConnection,
}

impl X11Guard {
    pub(crate) fn acquire(
        window: &winit::window::Window,
    ) -> Result<(Self, ShortcutsInhibitStatus), AcquireError> {
        let (xwindow, _) =
            crate::platform::x11::window_ids(window).ok_or(AcquireError::Unsupported)?;
        let display = window
            .display_handle()
            .map_err(|_| AcquireError::Unsupported)?
            .as_raw();
        match display {
            RawDisplayHandle::Xlib(handle) => {
                let dpy = handle.display.ok_or(AcquireError::Unsupported)?.as_ptr();
                let fns = xlib_fns().ok_or(AcquireError::Unsupported)?;
                // SAFETY: called on the UI thread with winit's live Xlib Display* and window ID.
                let status = unsafe {
                    let res = (fns.grab)(
                        dpy,
                        c_ulong::from(xwindow),
                        1, // owner_events = True so winit receives keyboard events
                        GRAB_MODE_ASYNC,
                        GRAB_MODE_ASYNC,
                        CURRENT_TIME,
                    );
                    (fns.flush)(dpy);
                    res
                };
                if status == GRAB_SUCCESS {
                    Ok((Self { conn: NativeConnection::Xlib(dpy) }, ShortcutsInhibitStatus::Active))
                } else {
                    Err(AcquireError::Inactive)
                }
            }
            RawDisplayHandle::Xcb(handle) => {
                use x11rb::connection::Connection as _;
                use x11rb::protocol::xproto::{ConnectionExt as _, GrabMode, GrabStatus};

                let conn_ptr = handle.connection.ok_or(AcquireError::Unsupported)?.as_ptr();
                // SAFETY: non-owning borrow of winit's live xcb_connection_t on the UI thread;
                // `should_drop == false` prevents libxcb from disconnecting it.
                let xcb = unsafe {
                    x11rb::xcb_ffi::XCBConnection::from_raw_xcb_connection(conn_ptr, false)
                }
                .map_err(|_| AcquireError::Unsupported)?;
                let reply = xcb
                    .grab_keyboard(
                        true,
                        xwindow,
                        x11rb::CURRENT_TIME,
                        GrabMode::ASYNC,
                        GrabMode::ASYNC,
                    )
                    .map_err(|_| AcquireError::Unsupported)?
                    .reply()
                    .map_err(|_| AcquireError::Unsupported)?;
                xcb.flush().ok();
                if reply.status == GrabStatus::SUCCESS {
                    Ok((Self { conn: NativeConnection::Xcb(conn_ptr) }, ShortcutsInhibitStatus::Active))
                } else {
                    Err(AcquireError::Inactive)
                }
            }
            _ => Err(AcquireError::Unsupported),
        }
    }
}

impl Drop for X11Guard {
    fn drop(&mut self) {
        match self.conn {
            NativeConnection::Xlib(dpy) => {
                if let Some(fns) = xlib_fns() {
                    // SAFETY: `Host` drops/releases `ShortcutsInhibit` strictly before `Host::win`.
                    unsafe {
                        (fns.ungrab)(dpy, CURRENT_TIME);
                        (fns.flush)(dpy);
                    }
                }
            }
            NativeConnection::Xcb(conn_ptr) => {
                use x11rb::connection::Connection as _;
                use x11rb::protocol::xproto::ConnectionExt as _;
                // SAFETY: non-owning borrow of winit's still-live xcb_connection_t.
                if let Ok(xcb) = unsafe {
                    x11rb::xcb_ffi::XCBConnection::from_raw_xcb_connection(conn_ptr, false)
                } {
                    xcb.ungrab_keyboard(x11rb::CURRENT_TIME).ok();
                    xcb.flush().ok();
                }
            }
        }
    }
}