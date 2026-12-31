//! Per-window X11 XIM input context (`XIC`) with persistent preedit style and preedit callbacks.

#![allow(unsafe_code)]

use std::ffi::{c_char, c_int, c_short, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{self, NonNull};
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

/// Owns a heap-allocated [`PreeditClientData`] behind a raw [`NonNull`] pointer created via
/// [`Box::into_raw`] and reclaimed via [`Box::from_raw`] on [`Drop`].
///
/// Storing a raw `NonNull` instead of `Box<PreeditClientData>` avoids asserting `Unique` / LLVM
/// `noalias` ownership when [`ImeContext`] is moved (into `Option`, `FxHashMap`, or
/// `destroy_context`) or borrowed while Xlib retains `client_data` pointers for preedit callbacks.
struct OwnedClientData(NonNull<PreeditClientData>);

impl OwnedClientData {
    fn new(data: PreeditClientData) -> Self {
        let raw = Box::into_raw(Box::new(data));
        // SAFETY: `Box::into_raw` always returns a non-null, properly aligned pointer.
        Self(unsafe { NonNull::new_unchecked(raw) })
    }

    #[inline]
    fn as_xpointer(&self) -> XPointer {
        self.0.as_ptr().cast()
    }
}

impl Drop for OwnedClientData {
    fn drop(&mut self) {
        // SAFETY: `self.0` was allocated by `Box::into_raw` in `OwnedClientData::new` and is
        // uniquely owned here; callers destroy the owning `XIC` via `XDestroyIC` (or observe IM
        // server teardown) before dropping `ImeContext`, so no Xlib callback can dereference it.
        unsafe { drop(Box::from_raw(self.0.as_ptr())) };
    }
}

unsafe extern "C" fn preedit_start_cb(_ic: XIC, client_data: XPointer, _call_data: XPointer) -> c_int {
    catch_unwind(AssertUnwindSafe(|| {
        if client_data.is_null() {
            return;
        }
        // SAFETY: `client_data` points to `PreeditClientData` owned via `OwnedClientData` by a live `ImeContext`.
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
        // SAFETY: `client_data` points to `PreeditClientData` owned via `OwnedClientData` by a live `ImeContext`.
        let data = unsafe { &mut *client_data.cast::<PreeditClientData>() };
        data.text.clear();
        data.sender.send((data.window, ImeEvent::End)).ok();
    })).ok();
    0
}

/// Decodes up to `max_chars` UTF-8 characters from a raw XIM multibyte string pointer, stopping
/// early at the first NUL byte (`0x00`) and never reading past the `max_chars`-th character or
/// past a NUL terminator.
///
/// Follows the WHATWG / Rust `String::from_utf8_lossy` maximal-subpart replacement rule for
/// ill-formed UTF-8 sequences.
///
/// # Safety
///
/// When `max_chars > 0` and `ptr` is non-null, `ptr` must be valid for reads up to the earlier of
/// the first NUL byte or the end of `max_chars` UTF-8 characters (at most
/// `usize::from(max_chars) * 4` bytes).
unsafe fn decode_xim_multibyte(ptr: *const c_char, max_chars: u16) -> Vec<char> {
    let limit = usize::from(max_chars);
    if ptr.is_null() || limit == 0 {
        return Vec::new();
    }
    let base = ptr.cast::<u8>();
    let mut out = Vec::with_capacity(limit.min(64));
    let mut offset = 0usize;

    while out.len() < limit {
        // SAFETY: Caller guarantees reads are valid up to the first NUL byte or `limit` chars.
        let b0 = unsafe { *base.add(offset) };
        if b0 == 0 {
            break;
        }
        if b0 < 0x80 {
            out.push(char::from(b0));
            offset += 1;
            continue;
        }
        match b0 {
            0xC2..=0xDF => {
                // SAFETY: `b0` is a 2-byte UTF-8 lead byte and `out.len() < limit`.
                let b1 = unsafe { *base.add(offset + 1) };
                if (b1 & 0xC0) == 0x80 {
                    let cp = (u32::from(b0 & 0x1F) << 6) | u32::from(b1 & 0x3F);
                    out.push(char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER));
                    offset += 2;
                } else {
                    out.push(char::REPLACEMENT_CHARACTER);
                    offset += 1;
                }
            }
            0xE0..=0xEF => {
                // SAFETY: `b0` is a 3-byte UTF-8 lead byte and `out.len() < limit`.
                let b1 = unsafe { *base.add(offset + 1) };
                let valid_b1 = match b0 {
                    0xE0 => (0xA0..=0xBF).contains(&b1),
                    0xED => (0x80..=0x9F).contains(&b1),
                    _ => (b1 & 0xC0) == 0x80,
                };
                if !valid_b1 {
                    out.push(char::REPLACEMENT_CHARACTER);
                    offset += 1;
                    continue;
                }
                // SAFETY: `b0, b1` form a valid 3-byte UTF-8 prefix and `out.len() < limit`.
                let b2 = unsafe { *base.add(offset + 2) };
                if (b2 & 0xC0) == 0x80 {
                    let cp = (u32::from(b0 & 0x0F) << 12)
                        | (u32::from(b1 & 0x3F) << 6)
                        | u32::from(b2 & 0x3F);
                    out.push(char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER));
                    offset += 3;
                } else {
                    out.push(char::REPLACEMENT_CHARACTER);
                    offset += 2;
                }
            }
            0xF0..=0xF4 => {
                // SAFETY: `b0` is a 4-byte UTF-8 lead byte and `out.len() < limit`.
                let b1 = unsafe { *base.add(offset + 1) };
                let valid_b1 = match b0 {
                    0xF0 => (0x90..=0xBF).contains(&b1),
                    0xF4 => (0x80..=0x8F).contains(&b1),
                    _ => (b1 & 0xC0) == 0x80,
                };
                if !valid_b1 {
                    out.push(char::REPLACEMENT_CHARACTER);
                    offset += 1;
                    continue;
                }
                // SAFETY: `b0, b1` form a valid 4-byte UTF-8 prefix and `out.len() < limit`.
                let b2 = unsafe { *base.add(offset + 2) };
                if (b2 & 0xC0) != 0x80 {
                    out.push(char::REPLACEMENT_CHARACTER);
                    offset += 2;
                    continue;
                }
                // SAFETY: `b0, b1, b2` form a valid 4-byte UTF-8 prefix and `out.len() < limit`.
                let b3 = unsafe { *base.add(offset + 3) };
                if (b3 & 0xC0) == 0x80 {
                    let cp = (u32::from(b0 & 0x07) << 18)
                        | (u32::from(b1 & 0x3F) << 12)
                        | (u32::from(b2 & 0x3F) << 6)
                        | u32::from(b3 & 0x3F);
                    out.push(char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER));
                    offset += 4;
                } else {
                    out.push(char::REPLACEMENT_CHARACTER);
                    offset += 3;
                }
            }
            _ => {
                out.push(char::REPLACEMENT_CHARACTER);
                offset += 1;
            }
        }
    }
    out
}

unsafe extern "C" fn preedit_draw_cb(_ic: XIC, client_data: XPointer, call_data: XPointer) -> c_int {
    catch_unwind(AssertUnwindSafe(|| {
        if client_data.is_null() || call_data.is_null() {
            return;
        }
        // SAFETY: `client_data` points to `PreeditClientData` owned via `OwnedClientData` by a live `ImeContext`.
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
            if text.length > 0 && !text.string.is_null() && text.encoding_is_wchar == 0 {
                // SAFETY: `text.string` is a multibyte/UTF-8 string from Xlib holding up to
                // `text.length` characters (or terminating earlier at NUL).
                unsafe { decode_xim_multibyte(text.string, text.length) }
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

/// Whether an [`ImeContext`]'s `XIC` can stay alive across `set_ime_allowed(false/true)` toggles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IcStyleKind {
    /// Created with `none_style` while IME was disabled and distinct from `preedit_style` (or
    /// missing `XIMPreeditCallbacks`); must be recreated when IME is enabled.
    DisabledOnly,
    /// Created with an IME-capable non-callback style (such as `XIMPreeditNothing |
    /// XIMStatusNothing` when the IM omits `XIMPreeditCallbacks`, or after callback-IC fallback).
    SimpleIme,
    /// Created with `XIMPreeditCallbacks` and owned `PreeditClientData`.
    PreeditCallbacks,
}

/// Action `XimManager::set_ime_allowed` takes for an existing live [`ImeContext`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AllowTransition {
    /// Permission already matches the context's current state.
    Unchanged,
    /// Keep the existing `XIC` alive (reset and unfocus on disable; refocus on enable).
    Reuse,
    /// Destroy the existing `XIC` and create a new one with `preedit_style`.
    Recreate,
}

#[inline]
const fn simple_ic_is_ime_capable(
    allowed: bool,
    preedit_style: XIMStyle,
    none_style: XIMStyle,
) -> bool {
    allowed || (none_style == preedit_style && (preedit_style & XIMPreeditCallbacks) == 0)
}

/// Owned per-window XIM input context (`XIC`).
pub(crate) struct ImeContext {
    pub(crate) ic: XIC,
    pub(crate) spot: XPoint,
    pub(crate) allowed: bool,
    style_kind: IcStyleKind,
    _client_data: Option<OwnedClientData>,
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
        let simple_style = if allowed { style } else { none_style };

        Self::new_with(
            window,
            allowed,
            style,
            none_style,
            sender,
            |client_ptr| {
                let mut start_cb =
                    XICCallback { client_data: client_ptr, callback: Some(preedit_start_cb) };
                let mut done_cb =
                    XICCallback { client_data: client_ptr, callback: Some(preedit_done_cb) };
                let mut draw_cb =
                    XICCallback { client_data: client_ptr, callback: Some(preedit_draw_cb) };
                let mut caret_cb =
                    XICCallback { client_data: client_ptr, callback: Some(preedit_caret_cb) };

                // SAFETY: Valid C strings, callback structs, and NULL terminator for `XVaCreateNestedList`.
                let preedit_attrs = unsafe {
                    (xlib.XVaCreateNestedList)(
                        0,
                        c"preeditStartCallback".as_ptr(),
                        ptr::from_mut(&mut start_cb),
                        c"preeditDoneCallback".as_ptr(),
                        ptr::from_mut(&mut done_cb),
                        c"preeditDrawCallback".as_ptr(),
                        ptr::from_mut(&mut draw_cb),
                        c"preeditCaretCallback".as_ptr(),
                        ptr::from_mut(&mut caret_cb),
                        ptr::null::<c_void>(),
                    )
                };
                if preedit_attrs.is_null() {
                    return ptr::null_mut();
                }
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
            },
            |is_fallback| {
                let target_style =
                    if is_fallback { XIMPreeditNothing | XIMStatusNothing } else { simple_style };
                // SAFETY: `im` is a live `XIM` handle passed by the caller.
                unsafe { create_simple_ic(xlib, im, window, target_style) }
            },
        )
    }

    fn new_with(
        window: u32,
        allowed: bool,
        preedit_style: XIMStyle,
        none_style: XIMStyle,
        sender: Sender<(u32, ImeEvent)>,
        create_preedit_ic: impl FnOnce(XPointer) -> XIC,
        create_simple: impl FnOnce(bool) -> XIC,
    ) -> Option<Self> {
        let want_preedit = allowed && (preedit_style & XIMPreeditCallbacks) != 0;
        let (ic, style_kind, client_data) = if want_preedit {
            let client_data =
                OwnedClientData::new(PreeditClientData { window, sender, text: Vec::new() });
            let preedit_ic = create_preedit_ic(client_data.as_xpointer());
            if !preedit_ic.is_null() {
                (preedit_ic, IcStyleKind::PreeditCallbacks, Some(client_data))
            } else {
                drop(client_data);
                let fallback_ic = create_simple(true);
                (fallback_ic, IcStyleKind::SimpleIme, None)
            }
        } else {
            let simple_ic = create_simple(false);
            let kind = if simple_ic_is_ime_capable(allowed, preedit_style, none_style) {
                IcStyleKind::SimpleIme
            } else {
                IcStyleKind::DisabledOnly
            };
            (simple_ic, kind, None)
        };

        if ic.is_null() {
            return None;
        }
        Some(Self {
            ic,
            spot: XPoint { x: 0, y: 0 },
            allowed,
            style_kind,
            _client_data: client_data,
        })
    }

    #[inline]
    pub(crate) fn is_allowed(&self) -> bool {
        self.allowed
    }

    /// Selects whether toggling IME permission to `allowed` is a no-op, can reuse this `XIC` in
    /// place (preserving per-IC input-method state in servers such as `fcitx5` even when
    /// `XIMPreeditCallbacks` is not advertised), or must recreate it from a disabled-only style.
    #[inline]
    pub(super) fn allow_transition(&self, allowed: bool) -> AllowTransition {
        if allowed == self.allowed {
            AllowTransition::Unchanged
        } else if matches!(self.style_kind, IcStyleKind::DisabledOnly) {
            AllowTransition::Recreate
        } else {
            AllowTransition::Reuse
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn has_preedit_style(&self) -> bool {
        matches!(self.style_kind, IcStyleKind::PreeditCallbacks)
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
        lookup_utf8_with(|buf| {
            let mut keysym: ffi::KeySym = 0;
            let mut status: ffi::Status = 0;
            // SAFETY: `self.ic` is live and `buf` is writable for `buf.len()` bytes (bounded by
            // `MAX_XIM_COMMIT_BYTES`, well within `c_int::MAX`).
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
            (len, status)
        })
    }
}

/// Upper bound on the retry buffer allocated when `Xutf8LookupString` reports `XBufferOverflow`.
const MAX_XIM_COMMIT_BYTES: usize = 1024 * 1024;

fn decode_lookup_result(buf: &[u8], len: c_int, status: ffi::Status) -> String {
    if len > 0 && (status == ffi::XLookupChars || status == ffi::XLookupBoth) {
        let n = (len as usize).min(buf.len());
        String::from_utf8_lossy(&buf[..n]).into_owned()
    } else {
        crate::diag_log!(
            warn,
            "X11 XIM: Xutf8LookupString returned no text (status={status}, len={len})"
        );
        String::new()
    }
}

/// Calls an `Xutf8LookupString`-shaped lookup into a 256-byte stack buffer, retrying once on
/// `XBufferOverflow` so commits larger than 256 bytes are neither dropped nor left stranded at
/// the head of libX11's `commit_info` list.
fn lookup_utf8_with(mut lookup: impl FnMut(&mut [u8]) -> (c_int, ffi::Status)) -> String {
    let mut buf = [0u8; 256];
    let (len, status) = lookup(&mut buf);
    if status == ffi::XBufferOverflow && len > 0 {
        let needed = len as usize;
        if needed <= MAX_XIM_COMMIT_BYTES {
            let mut heap = vec![0u8; needed];
            let (len2, status2) = lookup(&mut heap);
            return decode_lookup_result(&heap, len2, status2);
        }
    }
    decode_lookup_result(&buf, len, status)
}

#[cfg(test)]
#[path = "context_tests.rs"]
mod tests;