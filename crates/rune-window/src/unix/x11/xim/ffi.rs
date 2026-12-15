//! Optional `libloading 0.8` bindings for `libX11.so.6` XIM (zero `x11-dl` dependency).

#![allow(
    unsafe_code,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code,
    clippy::upper_case_acronyms
)]

use std::ffi::{c_char, c_int, c_long, c_short, c_uint, c_ulong, c_void};

use libloading::Library;

pub(crate) type Display = c_void;
pub(crate) type Window = c_ulong;
pub(crate) type XIM = *mut c_void;
pub(crate) type XIC = *mut c_void;
pub(crate) type XVaNestedList = *mut c_void;
pub(crate) type XPointer = *mut c_char;
pub(crate) type KeySym = c_ulong;
pub(crate) type Status = c_int;
pub(crate) type Bool = c_int;
pub(crate) type XIMStyle = c_ulong;

pub(crate) const XIMPreeditCallbacks: XIMStyle = 0x0002;
pub(crate) const XIMPreeditNothing: XIMStyle = 0x0008;
pub(crate) const XIMStatusNothing: XIMStyle = 0x0400;

pub(crate) const XLookupChars: Status = 2;
pub(crate) const XLookupBoth: Status = 4;

pub(crate) const KeyPress: c_int = 2;
pub(crate) const KeyRelease: c_int = 3;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct XPoint {
    pub(crate) x: c_short,
    pub(crate) y: c_short,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct XIMStyles {
    pub(crate) count_styles: u16,
    pub(crate) supported_styles: *mut XIMStyle,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct XIMCallback {
    pub(crate) client_data: XPointer,
    pub(crate) callback: Option<unsafe extern "C" fn(XIM, XPointer, XPointer)>,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct XICCallback {
    pub(crate) client_data: XPointer,
    pub(crate) callback: Option<unsafe extern "C" fn(XIC, XPointer, XPointer) -> c_int>,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct XIMText {
    pub(crate) length: u16,
    pub(crate) feedback: *mut c_ulong,
    pub(crate) encoding_is_wchar: Bool,
    pub(crate) string: *mut c_char,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct XIMPreeditDrawCallbackStruct {
    pub(crate) caret: c_int,
    pub(crate) chg_first: c_int,
    pub(crate) chg_length: c_int,
    pub(crate) text: *mut XIMText,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct XKeyEvent {
    pub(crate) type_: c_int,
    pub(crate) serial: c_ulong,
    pub(crate) send_event: Bool,
    pub(crate) display: *mut Display,
    pub(crate) window: Window,
    pub(crate) root: Window,
    pub(crate) subwindow: Window,
    pub(crate) time: c_ulong,
    pub(crate) x: c_int,
    pub(crate) y: c_int,
    pub(crate) x_root: c_int,
    pub(crate) y_root: c_int,
    pub(crate) state: c_uint,
    pub(crate) keycode: c_uint,
    pub(crate) same_screen: Bool,
}

/// Union matching Xlib's 192-byte (on 64-bit) `XEvent`.
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) union XEvent {
    pub(crate) type_: c_int,
    pub(crate) key: XKeyEvent,
    pub(crate) pad: [c_long; 24],
}

impl Default for XEvent {
    fn default() -> Self {
        Self { pad: [0; 24] }
    }
}

pub(crate) type XIDProc = unsafe extern "C" fn(*mut Display, XPointer, XPointer);
pub(crate) type XErrorHandler = Option<unsafe extern "C" fn(*mut Display, *mut c_void) -> c_int>;

/// Dynamically loaded `libX11.so.6` function pointers required for XIM.
pub(crate) struct XlibFfi {
    _lib: Library,
    pub(crate) XInitThreads: unsafe extern "C" fn() -> Status,
    pub(crate) XSetErrorHandler: unsafe extern "C" fn(XErrorHandler) -> XErrorHandler,
    pub(crate) XOpenDisplay: unsafe extern "C" fn(*const c_char) -> *mut Display,
    pub(crate) XCloseDisplay: unsafe extern "C" fn(*mut Display) -> c_int,
    pub(crate) XConnectionNumber: unsafe extern "C" fn(*mut Display) -> c_int,
    pub(crate) XPending: unsafe extern "C" fn(*mut Display) -> c_int,
    pub(crate) XNextEvent: unsafe extern "C" fn(*mut Display, *mut XEvent) -> c_int,
    pub(crate) XFlush: unsafe extern "C" fn(*mut Display) -> c_int,
    pub(crate) XFree: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub(crate) XSetLocaleModifiers: unsafe extern "C" fn(*const c_char) -> *mut c_char,
    pub(crate) XOpenIM:
        unsafe extern "C" fn(*mut Display, *mut c_void, *mut c_char, *mut c_char) -> XIM,
    pub(crate) XCloseIM: unsafe extern "C" fn(XIM) -> Status,
    pub(crate) XGetIMValues: unsafe extern "C" fn(XIM, ...) -> *mut c_char,
    pub(crate) XSetIMValues: unsafe extern "C" fn(XIM, ...) -> *mut c_char,
    pub(crate) XCreateIC: unsafe extern "C" fn(XIM, ...) -> XIC,
    pub(crate) XDestroyIC: unsafe extern "C" fn(XIC),
    pub(crate) XSetICFocus: unsafe extern "C" fn(XIC),
    pub(crate) XUnsetICFocus: unsafe extern "C" fn(XIC),
    pub(crate) XSetICValues: unsafe extern "C" fn(XIC, ...) -> *mut c_char,
    pub(crate) XVaCreateNestedList: unsafe extern "C" fn(c_int, ...) -> XVaNestedList,
    pub(crate) XFilterEvent: unsafe extern "C" fn(*mut XEvent, Window) -> Bool,
    pub(crate) Xutf8LookupString: unsafe extern "C" fn(
        XIC,
        *mut XKeyEvent,
        *mut c_char,
        c_int,
        *mut KeySym,
        *mut Status,
    ) -> c_int,
    pub(crate) Xutf8ResetIC: unsafe extern "C" fn(XIC) -> *mut c_char,
    pub(crate) XRegisterIMInstantiateCallback: unsafe extern "C" fn(
        *mut Display,
        *mut c_void,
        *mut c_char,
        *mut c_char,
        Option<XIDProc>,
        XPointer,
    ) -> Bool,
    pub(crate) XUnregisterIMInstantiateCallback: unsafe extern "C" fn(
        *mut Display,
        *mut c_void,
        *mut c_char,
        *mut c_char,
        Option<XIDProc>,
        XPointer,
    ) -> Bool,
}

// SAFETY: `libloading::Library` handle and static C function pointers are thread-safe to move/share.
unsafe impl Send for XlibFfi {}
// SAFETY: Function pointers are immutable once loaded.
unsafe impl Sync for XlibFfi {}

impl XlibFfi {
    /// Attempts to load `libX11.so.6` (or `libX11.so`) at runtime via `libloading`.
    pub(crate) fn load() -> Option<Self> {
        // SAFETY: Opening the standard system X11 shared library.
        let lib = unsafe {
            Library::new("libX11.so.6")
                .or_else(|_| Library::new("libX11.so"))
                .ok()?
        };
        macro_rules! sym {
            ($name:literal) => {{
                // SAFETY: Symbol name and C signature match standard Xlib headers.
                *unsafe { lib.get($name).ok()? }
            }};
        }
        Some(Self {
            XInitThreads: sym!(b"XInitThreads\0"),
            XSetErrorHandler: sym!(b"XSetErrorHandler\0"),
            XOpenDisplay: sym!(b"XOpenDisplay\0"),
            XCloseDisplay: sym!(b"XCloseDisplay\0"),
            XConnectionNumber: sym!(b"XConnectionNumber\0"),
            XPending: sym!(b"XPending\0"),
            XNextEvent: sym!(b"XNextEvent\0"),
            XFlush: sym!(b"XFlush\0"),
            XFree: sym!(b"XFree\0"),
            XSetLocaleModifiers: sym!(b"XSetLocaleModifiers\0"),
            XOpenIM: sym!(b"XOpenIM\0"),
            XCloseIM: sym!(b"XCloseIM\0"),
            XGetIMValues: sym!(b"XGetIMValues\0"),
            XSetIMValues: sym!(b"XSetIMValues\0"),
            XCreateIC: sym!(b"XCreateIC\0"),
            XDestroyIC: sym!(b"XDestroyIC\0"),
            XSetICFocus: sym!(b"XSetICFocus\0"),
            XUnsetICFocus: sym!(b"XUnsetICFocus\0"),
            XSetICValues: sym!(b"XSetICValues\0"),
            XVaCreateNestedList: sym!(b"XVaCreateNestedList\0"),
            XFilterEvent: sym!(b"XFilterEvent\0"),
            Xutf8LookupString: sym!(b"Xutf8LookupString\0"),
            Xutf8ResetIC: sym!(b"Xutf8ResetIC\0"),
            XRegisterIMInstantiateCallback: sym!(b"XRegisterIMInstantiateCallback\0"),
            XUnregisterIMInstantiateCallback: sym!(b"XUnregisterIMInstantiateCallback\0"),
            _lib: lib,
        })
    }
}