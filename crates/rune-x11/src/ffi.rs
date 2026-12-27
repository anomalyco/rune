//! `dlopen("libxcb.so.1")` transport preserving genuine `xcb_connection_t*` for Vulkan and XKB.

#![allow(unsafe_code)]

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr::{self, NonNull};
use std::sync::OnceLock;

use super::errors::ConnectionError;

/// Opaque C `xcb_connection_t` handle owned or borrowed from `libxcb.so.1`.
#[repr(C)]
pub struct xcb_connection_t {
    _opaque: [u8; 0],
}

pub const XCB_REQUEST_CHECKED: c_int = 1 << 0;
pub const XCB_REQUEST_RAW: c_int = 1 << 1;
pub const XCB_REQUEST_DISCARD_REPLY: c_int = 1 << 2;
pub const XCB_REQUEST_REPLY_FDS: c_int = 1 << 3;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct XcbVoidCookie {
    pub sequence: u32,
}

#[repr(C)]
pub struct XcbProtocolRequest {
    pub count: usize,
    pub ext: *mut c_void,
    pub opcode: u8,
    pub isvoid: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct XcbGenericError {
    pub response_type: u8,
    pub error_code: u8,
    pub sequence: u16,
    pub resource_id: u32,
    pub minor_code: u16,
    pub major_code: u8,
    pub pad0: u8,
    pub pad: [u32; 5],
    pub full_sequence: u32,
}

/// Resolved C function pointers from `libxcb.so.1`.
pub(crate) struct XcbLib {
    _handle: *mut c_void,
    pub xcb_connect: unsafe extern "C" fn(*const c_char, *mut c_int) -> *mut xcb_connection_t,
    pub xcb_disconnect: unsafe extern "C" fn(*mut xcb_connection_t),
    pub xcb_connection_has_error: unsafe extern "C" fn(*mut xcb_connection_t) -> c_int,
    pub xcb_get_file_descriptor: unsafe extern "C" fn(*mut xcb_connection_t) -> c_int,
    pub xcb_get_setup: unsafe extern "C" fn(*mut xcb_connection_t) -> *const u8,
    pub xcb_generate_id: unsafe extern "C" fn(*mut xcb_connection_t) -> u32,
    pub xcb_get_maximum_request_length: unsafe extern "C" fn(*mut xcb_connection_t) -> u32,
    pub xcb_flush: unsafe extern "C" fn(*mut xcb_connection_t) -> c_int,
    pub xcb_send_request64: unsafe extern "C" fn(
        *mut xcb_connection_t,
        c_int,
        *mut libc::iovec,
        *const XcbProtocolRequest,
    ) -> u64,
    pub xcb_wait_for_reply64:
        unsafe extern "C" fn(*mut xcb_connection_t, u64, *mut *mut XcbGenericError) -> *mut u8,
    pub xcb_get_reply_fds:
        unsafe extern "C" fn(*mut xcb_connection_t, *mut c_void, usize) -> *mut c_int,
    pub xcb_request_check:
        unsafe extern "C" fn(*mut xcb_connection_t, XcbVoidCookie) -> *mut XcbGenericError,
    pub xcb_discard_reply64: unsafe extern "C" fn(*mut xcb_connection_t, u64),
    pub xcb_poll_for_event: unsafe extern "C" fn(*mut xcb_connection_t) -> *mut u8,
    pub xcb_wait_for_event: unsafe extern "C" fn(*mut xcb_connection_t) -> *mut u8,
}

// SAFETY: `XcbLib` stores immutable function pointers resolved from a process-lifetime `dlopen`
// handle; `libxcb.so.1` is thread-safe across concurrent calls except `xcb_connect`, which
// callers must serialize via `conn::with_connect_lock` (for `libXau`'s `XauFileName`).
unsafe impl Send for XcbLib {}
// SAFETY: See above.
unsafe impl Sync for XcbLib {}

unsafe fn load_sym<T>(handle: *mut c_void, name: &CStr) -> Option<T> {
    // SAFETY: `handle` is a valid `dlopen` handle and `name` is NUL-terminated.
    let sym = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if sym.is_null() {
        return None;
    }
    // SAFETY: Caller specifies the exact C ABI function pointer signature for `name`.
    Some(unsafe { core::mem::transmute_copy(&sym) })
}

fn load_libxcb() -> Option<XcbLib> {
    const CANDIDATES: &[&CStr] = &[c"libxcb.so.1", c"libxcb.so"];
    let mut handle = ptr::null_mut();
    for &soname in CANDIDATES {
        // SAFETY: `soname` is a static NUL-terminated string.
        handle = unsafe { libc::dlopen(soname.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if !handle.is_null() {
            break;
        }
    }
    if handle.is_null() {
        return None;
    }
    // SAFETY: Each symbol signature matches `<xcb/xcb.h>` and `<xcb/xcbext.h>`.
    let loaded = unsafe {
        (|| {
            Some(XcbLib {
                _handle: handle,
                xcb_connect: load_sym(handle, c"xcb_connect")?,
                xcb_disconnect: load_sym(handle, c"xcb_disconnect")?,
                xcb_connection_has_error: load_sym(handle, c"xcb_connection_has_error")?,
                xcb_get_file_descriptor: load_sym(handle, c"xcb_get_file_descriptor")?,
                xcb_get_setup: load_sym(handle, c"xcb_get_setup")?,
                xcb_generate_id: load_sym(handle, c"xcb_generate_id")?,
                xcb_get_maximum_request_length: load_sym(handle, c"xcb_get_maximum_request_length")?,
                xcb_flush: load_sym(handle, c"xcb_flush")?,
                xcb_send_request64: load_sym(handle, c"xcb_send_request64")?,
                xcb_wait_for_reply64: load_sym(handle, c"xcb_wait_for_reply64")?,
                xcb_get_reply_fds: load_sym(handle, c"xcb_get_reply_fds")?,
                xcb_request_check: load_sym(handle, c"xcb_request_check")?,
                xcb_discard_reply64: load_sym(handle, c"xcb_discard_reply64")?,
                xcb_poll_for_event: load_sym(handle, c"xcb_poll_for_event")?,
                xcb_wait_for_event: load_sym(handle, c"xcb_wait_for_event")?,
            })
        })()
    };
    if loaded.is_none() {
        // SAFETY: `handle` came from `dlopen` and failed symbol resolution.
        unsafe { libc::dlclose(handle) };
    }
    loaded
}

pub(crate) fn libxcb() -> Option<&'static XcbLib> {
    static LIB: OnceLock<Option<XcbLib>> = OnceLock::new();
    LIB.get_or_init(load_libxcb).as_ref()
}

/// RAII wrapper freeing `malloc`-allocated reply/event/error buffers returned by `libxcb.so.1`.
pub(crate) struct XcbMallocBuf {
    ptr: NonNull<u8>,
    len: usize,
}

impl XcbMallocBuf {
    /// Wraps a `malloc`-allocated buffer of `len` initialized bytes returned by `libxcb`.
    ///
    /// # Safety
    /// If `ptr` is non-null, it must be a C `malloc` allocation with at least `len` readable bytes.
    #[inline]
    pub unsafe fn from_raw(ptr: *mut u8, len: usize) -> Option<Self> {
        NonNull::new(ptr).map(|ptr| Self { ptr, len })
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        // SAFETY: Construction invariant guarantees `self.len` readable bytes at `self.ptr`.
        unsafe { core::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    #[inline]
    pub fn as_mut_void(&self) -> *mut c_void {
        self.ptr.as_ptr().cast()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }
}

impl Drop for XcbMallocBuf {
    fn drop(&mut self) {
        // SAFETY: `libxcb` allocates replies, events, and errors with C `malloc`.
        unsafe { libc::free(self.ptr.as_ptr().cast()) };
    }
}

/// Number of mandatory leading `iovec` scratch slots required by `xcb_send_request64`
/// (`vector[-2]` and `vector[-1]` in `<xcb/xcbext.h>` for `BIG-REQUESTS` rewriting).
pub(crate) const IOV_SCRATCH_SLOTS: usize = 2;

/// Maximum `iovec` array size: 2 scratch + 1 mutable 4-byte header word + 1 optional header tail
/// + 3 * (payload + 4-byte tail pad).
pub(crate) const IOV_ARRAY_LEN: usize = IOV_SCRATCH_SLOTS + 2 + 3 * 2;

/// Maximum request length in bytes encoded by the standard 16-bit X11 length field.
pub(crate) const STANDARD_MAX_REQUEST_BYTES: usize = (u16::MAX as usize) * 4;

static PAD_ZERO: [u8; 3] = [0; 3];

/// Computes the 4-byte-padded wire length of a request (including the extra 4-byte `BIG-REQUESTS`
/// extended length word when `padded_len > u16::MAX * 4`) and rejects requests exceeding
/// `max_req_bytes` so `libxcb` never terminates the connection with
/// `XCB_CONN_CLOSED_REQ_LEN_EXCEED`.
pub(crate) fn checked_request_wire_len(
    header_len: usize,
    payloads: &[&[u8]],
    max_req_bytes: usize,
) -> Result<usize, ConnectionError> {
    debug_assert!(header_len >= 4 && header_len % 4 == 0);
    let mut total = header_len;
    for slice in payloads {
        let rem = slice.len() & 3;
        let pad = if rem == 0 { 0 } else { 4 - rem };
        let padded = slice
            .len()
            .checked_add(pad)
            .ok_or(ConnectionError::MaximumRequestLengthExceeded)?;
        total = total.checked_add(padded).ok_or(ConnectionError::MaximumRequestLengthExceeded)?;
    }
    let wire_len = if total > STANDARD_MAX_REQUEST_BYTES {
        total.checked_add(4).ok_or(ConnectionError::MaximumRequestLengthExceeded)?
    } else {
        total
    };
    if wire_len > max_req_bytes {
        return Err(ConnectionError::MaximumRequestLengthExceeded);
    }
    Ok(wire_len)
}

/// Populates an `iovec` array with `IOV_SCRATCH_SLOTS` zeroed prefix slots at `0..2`, a mutable
/// 4-byte-aligned request header word (`hdr_word`) at index 2, any remaining `header[4..]` bytes
/// at index 3, and up to 3 payload slices with automatic 4-byte tail padding.
///
/// Without `XCB_REQUEST_RAW`, `libxcb` writes the 16-bit length (and opcode when `ext != NULL`)
/// into the first 4 bytes of `vector[0].iov_base`. Copying `header[..4]` into a caller-owned
/// mutable `[u32; 1]` ensures `libxcb` never writes through an immutable `&[u8]` pointer (such
/// as static `.rodata` headers).
///
/// Returns the number of populated request vectors (`total_len - IOV_SCRATCH_SLOTS`).
pub(crate) fn fill_iov(
    iov: &mut [libc::iovec; IOV_ARRAY_LEN],
    hdr_word: &mut [u32; 1],
    header: &[u8],
    payloads: &[&[u8]],
) -> usize {
    debug_assert!(header.len() >= 4 && header.len() % 4 == 0);
    debug_assert!(payloads.len() <= 3);

    *hdr_word = [u32::from_ne_bytes([header[0], header[1], header[2], header[3]])];
    iov[0] = libc::iovec { iov_base: ptr::null_mut(), iov_len: 0 };
    iov[1] = libc::iovec { iov_base: ptr::null_mut(), iov_len: 0 };
    let mut idx = IOV_SCRATCH_SLOTS;
    iov[idx] = libc::iovec {
        iov_base: hdr_word.as_mut_ptr().cast(),
        iov_len: 4,
    };
    idx += 1;

    if header.len() > 4 {
        iov[idx] = libc::iovec {
            iov_base: header[4..].as_ptr().cast_mut().cast(),
            iov_len: header.len() - 4,
        };
        idx += 1;
    }

    for slice in payloads {
        if !slice.is_empty() {
            iov[idx] = libc::iovec {
                iov_base: slice.as_ptr().cast_mut().cast(),
                iov_len: slice.len(),
            };
            idx += 1;
            let rem = slice.len() & 3;
            if rem != 0 {
                iov[idx] = libc::iovec {
                    iov_base: PAD_ZERO.as_ptr().cast_mut().cast(),
                    iov_len: 4 - rem,
                };
                idx += 1;
            }
        }
    }
    idx - IOV_SCRATCH_SLOTS
}

/// Sends an X11 request with up to 3 payload slices, enforcing `libxcb`'s mandatory `iov[-2..-1]`
/// scratch slots, mutable 4-byte-aligned header storage, maximum request length check, and 4-byte
/// tail padding.
///
/// # Safety
/// `conn` must be a live `xcb_connection_t*`.
pub(crate) unsafe fn send_slices(
    lib: &XcbLib,
    conn: *mut xcb_connection_t,
    max_req_bytes: usize,
    flags: c_int,
    is_void: bool,
    header: &[u8],
    payloads: &[&[u8]],
) -> Result<u64, ConnectionError> {
    checked_request_wire_len(header.len(), payloads, max_req_bytes)?;
    let mut hdr_word = [0u32; 1];
    let mut iov = [libc::iovec { iov_base: ptr::null_mut(), iov_len: 0 }; IOV_ARRAY_LEN];
    let count = fill_iov(&mut iov, &mut hdr_word, header, payloads);

    let req = XcbProtocolRequest {
        count,
        ext: ptr::null_mut(),
        opcode: header[0],
        isvoid: u8::from(is_void),
    };
    // SAFETY: `iov[2]` points to the stack-local mutable, 4-byte-aligned `hdr_word` (the only
    // bytes `libxcb` mutates when rewriting length without `XCB_REQUEST_RAW`), `iov[3..2 + count]`
    // borrows live caller slices for the duration of `xcb_send_request64`, and `iov[0..2]` provides
    // the two leading scratch slots required by `<xcb/xcbext.h>`.
    let seq = unsafe {
        (lib.xcb_send_request64)(conn, flags, iov.as_mut_ptr().add(IOV_SCRATCH_SLOTS), &req)
    };
    // SAFETY: `conn` is live.
    if seq == 0 || unsafe { (lib.xcb_connection_has_error)(conn) } != 0 {
        return Err(ConnectionError::ConnectionClosed);
    }
    Ok(seq)
}