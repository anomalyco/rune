//! Optional `rune-unix` bindings for `libX11.so.6` XIM (zero `x11-dl` dependency).

#![allow(
    unsafe_code,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code,
    clippy::upper_case_acronyms
)]

use std::ffi::{c_char, c_int, c_long, c_short, c_uint, c_ulong, c_void};

use rune_unix::Library;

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
pub(crate) const XIMPreeditNone: XIMStyle = 0x0010;
pub(crate) const XIMStatusNothing: XIMStyle = 0x0400;
pub(crate) const XIMStatusNone: XIMStyle = 0x0800;

pub(crate) const QUEUED_ALREADY: c_int = 0;

pub(crate) const XBufferOverflow: Status = -1;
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
    pub(crate) XEventsQueued: unsafe extern "C" fn(*mut Display, c_int) -> c_int,
    pub(crate) XNextEvent: unsafe extern "C" fn(*mut Display, *mut XEvent) -> c_int,
    pub(crate) XFlush: unsafe extern "C" fn(*mut Display) -> c_int,
    pub(crate) XFree: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub(crate) XSupportsLocale: unsafe extern "C" fn() -> Bool,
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

// SAFETY: `rune_unix::Library` handle and static C function pointers are thread-safe to move/share.
unsafe impl Send for XlibFfi {}
// SAFETY: Function pointers are immutable once loaded.
unsafe impl Sync for XlibFfi {}

impl XlibFfi {
    /// Attempts to load `libX11.so.6` (or `libX11.so`) at runtime via `rune-unix`.
    pub(crate) fn load() -> Option<Self> {
        // SAFETY: Opening the standard system X11 shared library.
        let lib = unsafe {
            Library::open_cstr(c"libX11.so.6")
                .or_else(|_| Library::open_cstr(c"libX11.so"))
                .ok()?
        };
        macro_rules! sym {
            ($name:literal) => {{
                // SAFETY: Symbol name and C signature match standard Xlib headers.
                *unsafe { lib.get($name).ok()? }
            }};
        }
        Some(Self {
            XInitThreads: sym!(c"XInitThreads"),
            XSetErrorHandler: sym!(c"XSetErrorHandler"),
            XOpenDisplay: sym!(c"XOpenDisplay"),
            XCloseDisplay: sym!(c"XCloseDisplay"),
            XConnectionNumber: sym!(c"XConnectionNumber"),
            XPending: sym!(c"XPending"),
            XEventsQueued: sym!(c"XEventsQueued"),
            XNextEvent: sym!(c"XNextEvent"),
            XFlush: sym!(c"XFlush"),
            XFree: sym!(c"XFree"),
            XSupportsLocale: sym!(c"XSupportsLocale"),
            XSetLocaleModifiers: sym!(c"XSetLocaleModifiers"),
            XOpenIM: sym!(c"XOpenIM"),
            XCloseIM: sym!(c"XCloseIM"),
            XGetIMValues: sym!(c"XGetIMValues"),
            XSetIMValues: sym!(c"XSetIMValues"),
            XCreateIC: sym!(c"XCreateIC"),
            XDestroyIC: sym!(c"XDestroyIC"),
            XSetICFocus: sym!(c"XSetICFocus"),
            XUnsetICFocus: sym!(c"XUnsetICFocus"),
            XSetICValues: sym!(c"XSetICValues"),
            XVaCreateNestedList: sym!(c"XVaCreateNestedList"),
            XFilterEvent: sym!(c"XFilterEvent"),
            Xutf8LookupString: sym!(c"Xutf8LookupString"),
            Xutf8ResetIC: sym!(c"Xutf8ResetIC"),
            XRegisterIMInstantiateCallback: sym!(c"XRegisterIMInstantiateCallback"),
            XUnregisterIMInstantiateCallback: sym!(c"XUnregisterIMInstantiateCallback"),
            _lib: lib,
        })
    }
}

/// Applies the environment's `LC_CTYPE` locale for XIM, restoring the prior locale when
/// `XSupportsLocale` rejects it and logging under `RUNE_WINDOW_LOG` when setup fails.
///
/// # Safety
///
/// Must be called after `XInitThreads` and before `XOpenDisplay` / `XOpenIM` while no concurrent
/// thread reads or mutates the process-global C locale.
pub(super) unsafe fn configure_locale(xlib: &XlibFfi) {
    // SAFETY: Caller ensures `setlocale` is not raced; returned pointers are copied before later
    // `setlocale` / `XSupportsLocale` calls can overwrite libc's static buffer.
    unsafe {
        let prev_ptr = libc::setlocale(libc::LC_CTYPE, std::ptr::null());
        let prev_locale =
            (!prev_ptr.is_null()).then(|| std::ffi::CStr::from_ptr(prev_ptr).to_owned());
        let applied_ptr = libc::setlocale(libc::LC_CTYPE, c"".as_ptr());
        if applied_ptr.is_null() {
            crate::diag_log!(
                warn,
                "X11 XIM: setlocale(LC_CTYPE, \"\") failed; keeping {:?}",
                prev_locale
            );
            return;
        }
        let applied = std::ffi::CStr::from_ptr(applied_ptr).to_owned();
        if (xlib.XSupportsLocale)() == 0 {
            crate::diag_log!(
                warn,
                "X11 XIM: LC_CTYPE {:?} is unsupported by libX11; restoring {:?}",
                applied,
                prev_locale
            );
            if let Some(ref prev) = prev_locale {
                libc::setlocale(libc::LC_CTYPE, prev.as_ptr());
            }
        } else {
            crate::diag_log!(info, "X11 XIM: using LC_CTYPE {:?}", applied);
        }
    }
}