//! Per-window X11 XIM input context (`XIC`) with persistent preedit style and preedit callbacks.

#![allow(unsafe_code)]

use std::ffi::{CStr, c_char, c_int, c_short, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::mpsc::Sender;

use super::ImeEvent;
use super::ffi::{
    self, XIC, XICCallback, XIM, XIMPreeditCallbacks, XIMPreeditDrawCallbackStruct,
    XIMPreeditNothing, XIMStatusNothing, XIMStyle, XKeyEvent, XPoint, XPointer, XlibFfi,
};

struct PreeditClientData {
    window: u32,
    sender: Sender<(u32, ImeEvent)>,
    text: Vec<char>,
}

unsafe extern "C" fn preedit_start_cb(_ic: XIC, client_data: XPointer, _call_data: XPointer) -> c_int {
    catch_unwind(AssertUnwindSafe(|| {
        if client_data.is_null() {
            return;
        }
        // SAFETY: `client_data` is the boxed `PreeditClientData` owned by `ImeContext`.
        let data = unsafe { &mut *client_data.cast::<PreeditClientData>() };
        data.text.clear();
        data.sender.send((data.window, ImeEvent::Start)).ok();
    })).ok();
    -1
}

unsafe extern "C" fn preedit_done_cb(_ic: XIC, client_data: XPointer, _call_data: XPointer) -> c_int {
    catch_unwind(AssertUnwindSafe(|| {
        if client_data.is_null() {
            return;
        }
        // SAFETY: `client_data` is the boxed `PreeditClientData` owned by `ImeContext`.
        let data = unsafe { &mut *client_data.cast::<PreeditClientData>() };
        data.text.clear();
        data.sender.send((data.window, ImeEvent::End)).ok();
    })).ok();
    0
}

unsafe extern "C" fn preedit_draw_cb(_ic: XIC, client_data: XPointer, call_data: XPointer) -> c_int {
    catch_unwind(AssertUnwindSafe(|| {
        if client_data.is_null() || call_data.is_null() {
            return;
        }
        // SAFETY: `client_data` and `call_data` are valid XIM callback pointers.
        let data = unsafe { &mut *client_data.cast::<PreeditClientData>() };
        // SAFETY: `call_data` points to an `XIMPreeditDrawCallbackStruct` from Xlib.
        let draw = unsafe { &*call_data.cast::<XIMPreeditDrawCallbackStruct>() };
        let start = draw.chg_first.max(0) as usize;
        let len = draw.chg_length.max(0) as usize;
        let end = start.saturating_add(len);
        if start > data.text.len() || end > data.text.len() {
            return;
        }

        let inserted: Vec<char> = if !draw.text.is_null() {
            // SAFETY: `draw.text` is non-null and points to an `XIMText`.
            let text = unsafe { &*draw.text };
            if !text.string.is_null() && text.encoding_is_wchar == 0 {
                // SAFETY: `text.string` is a NUL-terminated multibyte/UTF-8 string from Xlib.
                let cstr = unsafe { CStr::from_ptr(text.string) };
                cstr.to_string_lossy().chars().collect()
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };

        data.text.splice(start..end, inserted);
        let rendered: String = data.text.iter().collect();
        let caret_chars = (draw.caret.max(0) as usize).min(data.text.len());
        let caret_byte = rendered
            .char_indices()
            .nth(caret_chars)
            .map_or(rendered.len(), |(idx, _)| idx);
        data.sender.send((data.window, ImeEvent::Update(rendered, caret_byte))).ok();
    })).ok();
    0
}

unsafe extern "C" fn preedit_caret_cb(_ic: XIC, _client_data: XPointer, _call_data: XPointer) -> c_int {
    0
}

/// Creates an `XIC` without preedit callbacks using the supplied `inputStyle`.
///
/// # Safety
///
/// `im` must be a live `XIM` handle belonging to the display behind `xlib`.
unsafe fn create_simple_ic(xlib: &XlibFfi, im: XIM, window: u32, style: XIMStyle) -> XIC {
    // SAFETY: Caller guarantees `im` is live; attribute names, window XIDs, and NULL terminator are valid.
    unsafe {
        (xlib.XCreateIC)(
            im,
            c"inputStyle".as_ptr(),
            style,
            c"clientWindow".as_ptr(),
            ffi::Window::from(window),
            c"focusWindow".as_ptr(),
            ffi::Window::from(window),
            ptr::null::<c_void>(),
        )
    }
}

/// Owned per-window XIM input context (`XIC`).
pub(crate) struct ImeContext {
    pub(crate) ic: XIC,
    pub(crate) spot: XPoint,
    pub(crate) allowed: bool,
    has_preedit_style: bool,
    _client_data: Box<PreeditClientData>,
}

impl ImeContext {
    pub(crate) fn new(
        xlib: &XlibFfi,
        im: XIM,
        window: u32,
        allowed: bool,
        style: XIMStyle,
        none_style: XIMStyle,
        sender: Sender<(u32, ImeEvent)>,
    ) -> Option<Self> {
        let mut client_data = Box::new(PreeditClientData { window, sender, text: Vec::new() });
        let client_ptr: XPointer = (&mut *client_data as *mut PreeditClientData).cast();
        let want_preedit = allowed && (style & XIMPreeditCallbacks) != 0;

        let (ic, has_preedit_style) = if want_preedit {
            let mut start_cb = XICCallback { client_data: client_ptr, callback: Some(preedit_start_cb) };
            let mut done_cb = XICCallback { client_data: client_ptr, callback: Some(preedit_done_cb) };
            let mut draw_cb = XICCallback { client_data: client_ptr, callback: Some(preedit_draw_cb) };
            let mut caret_cb = XICCallback { client_data: client_ptr, callback: Some(preedit_caret_cb) };

            // SAFETY: Valid C strings, callback structs, and NULL terminator for `XVaCreateNestedList`.
            let preedit_attrs = unsafe {
                (xlib.XVaCreateNestedList)(
                    0,
                    c"preeditStartCallback".as_ptr(),
                    &mut start_cb as *mut XICCallback,
                    c"preeditDoneCallback".as_ptr(),
                    &mut done_cb as *mut XICCallback,
                    c"preeditDrawCallback".as_ptr(),
                    &mut draw_cb as *mut XICCallback,
                    c"preeditCaretCallback".as_ptr(),
                    &mut caret_cb as *mut XICCallback,
                    ptr::null::<c_void>(),
                )
            };
            let preedit_ic = if !preedit_attrs.is_null() {
                // SAFETY: Valid `im`, attribute names, window XID, non-null `preedit_attrs`, and NULL terminator.
                let ic = unsafe {
                    (xlib.XCreateIC)(
                        im,
                        c"inputStyle".as_ptr(),
                        style,
                        c"clientWindow".as_ptr(),
                        ffi::Window::from(window),
                        c"focusWindow".as_ptr(),
                        ffi::Window::from(window),
                        c"preeditAttributes".as_ptr(),
                        preedit_attrs,
                        ptr::null::<c_void>(),
                    )
                };
                // SAFETY: `preedit_attrs` is non-null and was allocated by `XVaCreateNestedList`.
                unsafe { (xlib.XFree)(preedit_attrs) };
                ic
            } else {
                ptr::null_mut()
            };
            if !preedit_ic.is_null() {
                (preedit_ic, true)
            } else {
                let fallback_style = XIMPreeditNothing | XIMStatusNothing;
                // SAFETY: `im` is a live `XIM` handle passed by the caller.
                let fallback_ic = unsafe { create_simple_ic(xlib, im, window, fallback_style) };
                (fallback_ic, false)
            }
        } else {
            let simple_style = if allowed { style } else { none_style };
            // SAFETY: `im` is a live `XIM` handle passed by the caller.
            let simple_ic = unsafe { create_simple_ic(xlib, im, window, simple_style) };
            (simple_ic, false)
        };

        if ic.is_null() {
            return None;
        }
        Some(Self {
            ic,
            spot: XPoint { x: 0, y: 0 },
            allowed,
            has_preedit_style,
            _client_data: client_data,
        })
    }

    #[inline]
    pub(crate) fn is_allowed(&self) -> bool {
        self.allowed
    }

    #[inline]
    pub(crate) fn has_preedit_style(&self) -> bool {
        self.has_preedit_style
    }

    #[inline]
    pub(crate) fn set_allowed(&mut self, allowed: bool) {
        self.allowed = allowed;
    }

    pub(crate) fn focus(&self, xlib: &XlibFfi) {
        // SAFETY: `self.ic` is a live `XIC`.
        unsafe { (xlib.XSetICFocus)(self.ic) };
    }

    pub(crate) fn unfocus(&self, xlib: &XlibFfi) {
        // SAFETY: `self.ic` is a live `XIC`.
        unsafe { (xlib.XUnsetICFocus)(self.ic) };
    }

    pub(crate) fn reset(&self, xlib: &XlibFfi) {
        // SAFETY: `self.ic` is a live `XIC`; any returned string is freed via `XFree`.
        unsafe {
            let committed = (xlib.Xutf8ResetIC)(self.ic);
            if !committed.is_null() {
                (xlib.XFree)(committed.cast());
            }
        }
    }

    pub(crate) fn set_spot(&mut self, xlib: &XlibFfi, x: c_short, y: c_short) {
        if self.spot.x == x && self.spot.y == y {
            return;
        }
        self.spot = XPoint { x, y };
        // SAFETY: Valid spot location nested list and NULL terminator.
        unsafe {
            let preedit_attrs = (xlib.XVaCreateNestedList)(
                0,
                c"spotLocation".as_ptr(),
                &mut self.spot as *mut XPoint,
                ptr::null::<c_void>(),
            );
            if !preedit_attrs.is_null() {
                (xlib.XSetICValues)(
                    self.ic,
                    c"preeditAttributes".as_ptr(),
                    preedit_attrs,
                    ptr::null::<c_void>(),
                );
                (xlib.XFree)(preedit_attrs);
            }
        }
    }

    pub(crate) fn lookup_utf8(&self, xlib: &XlibFfi, key_ev: &mut XKeyEvent) -> String {
        let mut buf = [0u8; 256];
        let mut keysym: ffi::KeySym = 0;
        let mut status: ffi::Status = 0;
        // SAFETY: `self.ic` is live and `buf` has 256 writable bytes.
        let len = unsafe {
            (xlib.Xutf8LookupString)(
                self.ic,
                key_ev,
                buf.as_mut_ptr().cast::<c_char>(),
                buf.len() as c_int,
                &mut keysym,
                &mut status,
            )
        };
        if len > 0 && (status == ffi::XLookupChars || status == ffi::XLookupBoth) {
            let n = (len as usize).min(buf.len());
            String::from_utf8_lossy(&buf[..n]).into_owned()
        } else {
            String::new()
        }
    }
}