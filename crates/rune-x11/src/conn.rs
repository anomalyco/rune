//! Unified `XcbConn` over `libxcb.so.1`, extension opcode cache, and request cookies.

#![allow(unsafe_code)]

use core::ffi::{c_int, c_void};
use core::marker::PhantomData;
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicU32, Ordering};
use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::Mutex;

use super::errors::{
    ConnectError, ConnectionError, ErrorKind, ParseError, ReplyError, ReplyOrIdError, X11Error,
};
use super::events::{Event, parse_xcb_event};
use super::ffi::{
    XCB_REQUEST_CHECKED, XCB_REQUEST_REPLY_FDS, XcbGenericError, XcbLib, XcbMallocBuf,
    XcbVoidCookie, libxcb, send_slices, xcb_connection_t,
};
use super::props::{local_hostname, resource_manager};
use super::setup::Setup;
use super::xproto::{AtomEnum, GetPropertyReply, QueryExtensionReply};

/// Cached metadata for one queried X11 extension (`QueryExtension`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtensionInformation {
    pub major_opcode: u8,
    pub first_event: u8,
    pub first_error: u8,
}

/// Snapshot of known extension opcodes/event bases used to decode incoming events and errors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExtensionSet {
    pub randr: Option<ExtensionInformation>,
    pub xinput: Option<ExtensionInformation>,
    pub xfixes: Option<ExtensionInformation>,
    pub sync: Option<ExtensionInformation>,
    pub shape: Option<ExtensionInformation>,
    pub shm: Option<ExtensionInformation>,
    pub render: Option<ExtensionInformation>,
    pub xkb: Option<ExtensionInformation>,
    pub dri3: Option<ExtensionInformation>,
}

const KNOWN_EXT_COUNT: usize = 9;
const EXT_UNQUERIED: u32 = 0;
const EXT_ABSENT: u32 = 1;
const EXT_PRESENT_TAG: u32 = 2;

#[inline]
const fn ext_slot_index(name: &str) -> Option<usize> {
    match name.as_bytes() {
        b"RANDR" => Some(0),
        b"XInputExtension" => Some(1),
        b"XFIXES" => Some(2),
        b"SYNC" => Some(3),
        b"SHAPE" => Some(4),
        b"MIT-SHM" => Some(5),
        b"RENDER" => Some(6),
        b"XKEYBOARD" => Some(7),
        b"DRI3" => Some(8),
        _ => None,
    }
}

#[inline]
const fn pack_ext(info: Option<ExtensionInformation>) -> u32 {
    match info {
        None => EXT_ABSENT,
        Some(i) => {
            EXT_PRESENT_TAG
                | ((i.major_opcode as u32) << 8)
                | ((i.first_event as u32) << 16)
                | ((i.first_error as u32) << 24)
        }
    }
}

#[inline]
const fn unpack_ext(raw: u32) -> Option<Option<ExtensionInformation>> {
    match raw {
        EXT_UNQUERIED => None,
        EXT_ABSENT => Some(None),
        v => Some(Some(ExtensionInformation {
            major_opcode: (v >> 8) as u8,
            first_event: (v >> 16) as u8,
            first_error: (v >> 24) as u8,
        })),
    }
}

struct ExtensionCache {
    known: [AtomicU32; KNOWN_EXT_COUNT],
    other: Mutex<Vec<(&'static str, Option<ExtensionInformation>)>>,
}

impl Default for ExtensionCache {
    fn default() -> Self {
        Self {
            known: [const { AtomicU32::new(EXT_UNQUERIED) }; KNOWN_EXT_COUNT],
            other: Mutex::new(Vec::new()),
        }
    }
}

impl ExtensionCache {
    #[inline]
    fn get(&self, name: &str) -> Option<Option<ExtensionInformation>> {
        if let Some(idx) = ext_slot_index(name) {
            return unpack_ext(self.known[idx].load(Ordering::Acquire));
        }
        let other = self.other.lock().unwrap_or_else(|e| e.into_inner());
        other.iter().find(|&&(n, _)| n == name).map(|&(_, v)| v)
    }

    fn insert(&self, name: &'static str, info: Option<ExtensionInformation>) {
        if let Some(idx) = ext_slot_index(name) {
            self.known[idx].store(pack_ext(info), Ordering::Release);
            return;
        }
        let mut other = self.other.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, slot)) = other.iter_mut().find(|(n, _)| *n == name) {
            *slot = info;
        } else {
            other.push((name, info));
        }
    }

    #[inline]
    fn snapshot(&self) -> ExtensionSet {
        let slot = |idx: usize| unpack_ext(self.known[idx].load(Ordering::Acquire)).flatten();
        ExtensionSet {
            randr: slot(0),
            xinput: slot(1),
            xfixes: slot(2),
            sync: slot(3),
            shape: slot(4),
            shm: slot(5),
            render: slot(6),
            xkb: slot(7),
            dri3: slot(8),
        }
    }
}

/// Unified X11 connection backed by a real `xcb_connection_t*` from `libxcb.so.1`.
///
/// Supports both owned connections ([`XcbConn::connect`]) and non-owning borrows
/// ([`XcbConn::borrow_raw`]) while preserving a genuine `xcb_connection_t*` for Vulkan WSI
/// (`vkCreateXcbSurfaceKHR`) and `libxkbcommon-x11`.
pub struct XcbConn {
    lib: &'static XcbLib,
    ptr: NonNull<xcb_connection_t>,
    owning: bool,
    setup: Setup,
    max_req_bytes: usize,
    exts: ExtensionCache,
}

// SAFETY: `libxcb` internally synchronizes `xcb_connection_t` with pthread mutexes, and
// `self.exts` synchronizes known slots via atomics and overflow entries via a `Mutex`.
unsafe impl Send for XcbConn {}
// SAFETY: See above.
unsafe impl Sync for XcbConn {}

impl XcbConn {
    /// Connects to an X11 display (`None` uses `$DISPLAY`), returning `(conn, default_screen)`.
    pub fn connect(dpy_name: Option<&str>) -> Result<(Self, usize), ConnectError> {
        let lib = libxcb().ok_or(ConnectError::LibxcbNotFound)?;
        let c_name = match dpy_name {
            Some(s) => Some(CString::new(s).map_err(|_| ConnectError::InvalidDisplayName)?),
            None => None,
        };
        let mut screen: c_int = 0;
        let name_ptr = c_name.as_ref().map_or(ptr::null(), |s| s.as_ptr());
        // SAFETY: `name_ptr` is either NULL or valid NUL-terminated; `&mut screen` is writable.
        let raw = unsafe { (lib.xcb_connect)(name_ptr, &mut screen) };
        let Some(ptr) = NonNull::new(raw) else {
            return Err(ConnectError::ConnectionFailed(-1));
        };
        // SAFETY: `ptr` was just returned by `xcb_connect`.
        let err = unsafe { (lib.xcb_connection_has_error)(ptr.as_ptr()) };
        if err != 0 {
            // SAFETY: `xcb_connect` requires `xcb_disconnect` even on error connections.
            unsafe { (lib.xcb_disconnect)(ptr.as_ptr()) };
            return Err(ConnectError::ConnectionFailed(err));
        }
        let conn = Self::from_live_ptr(lib, ptr, true)?;
        let screen_idx = usize::try_from(screen).map_err(|_| ConnectError::InvalidScreen)?;
        if screen_idx >= conn.setup.roots.len() {
            return Err(ConnectError::InvalidScreen);
        }
        Ok((conn, screen_idx))
    }

    /// Borrows an existing live `xcb_connection_t*` without taking ownership (`Drop` does not
    /// call `xcb_disconnect`).
    ///
    /// # Safety
    /// `conn` must be a valid, live `xcb_connection_t*` that outlives the returned [`XcbConn`].
    pub unsafe fn borrow_raw(conn: *mut c_void) -> Result<Self, ConnectError> {
        let lib = libxcb().ok_or(ConnectError::LibxcbNotFound)?;
        let ptr = NonNull::new(conn.cast::<xcb_connection_t>())
            .ok_or(ConnectError::ConnectionFailed(-1))?;
        // SAFETY: Caller guarantees `conn` is a valid live `xcb_connection_t*`.
        let err = unsafe { (lib.xcb_connection_has_error)(ptr.as_ptr()) };
        if err != 0 {
            return Err(ConnectError::ConnectionFailed(err));
        }
        Self::from_live_ptr(lib, ptr, false)
    }

    fn from_live_ptr(
        lib: &'static XcbLib,
        ptr: NonNull<xcb_connection_t>,
        owning: bool,
    ) -> Result<Self, ConnectError> {
        // SAFETY: `ptr` is a live error-free `xcb_connection_t*`. `xcb_get_setup` returns a
        // pointer owned by the connection whose header starts with `(status, pad, maj, min, len)`.
        let setup_ptr = unsafe { (lib.xcb_get_setup)(ptr.as_ptr()) };
        if setup_ptr.is_null() {
            if owning {
                // SAFETY: We own `ptr`.
                unsafe { (lib.xcb_disconnect)(ptr.as_ptr()) };
            }
            return Err(ConnectError::SetupParseFailed(ParseError::InsufficientData));
        }
        // SAFETY: `xcb_get_setup` header is always at least 8 bytes, followed by `4 * length` bytes.
        let hdr = unsafe { core::slice::from_raw_parts(setup_ptr, 8) };
        let extra_words = usize::from(u16::from_ne_bytes([hdr[6], hdr[7]]));
        let total_len = 8usize.saturating_add(extra_words.saturating_mul(4));
        // SAFETY: `libxcb` allocates the full `8 + 4 * length` setup reply buffer.
        let setup_bytes = unsafe { core::slice::from_raw_parts(setup_ptr, total_len) };
        let setup = match Setup::parse(setup_bytes) {
            Ok(s) => s,
            Err(err) => {
                if owning {
                    // SAFETY: We own `ptr`.
                    unsafe { (lib.xcb_disconnect)(ptr.as_ptr()) };
                }
                return Err(ConnectError::SetupParseFailed(err));
            }
        };
        // SAFETY: `ptr` is live. Returns maximum request length in 4-byte units.
        let max_words = unsafe { (lib.xcb_get_maximum_request_length)(ptr.as_ptr()) };
        let max_req_bytes = if max_words > 0 {
            (max_words as usize).saturating_mul(4)
        } else {
            usize::from(setup.maximum_request_length).saturating_mul(4)
        };
        Ok(Self {
            lib,
            ptr,
            owning,
            setup,
            max_req_bytes,
            exts: ExtensionCache::default(),
        })
    }

    /// Returns the genuine underlying `xcb_connection_t*` for Vulkan WSI and `libxkbcommon-x11`.
    #[inline]
    pub fn get_raw_xcb_connection(&self) -> *mut c_void {
        self.ptr.as_ptr().cast()
    }

    /// Returns the parsed connection [`Setup`].
    #[inline]
    pub fn setup(&self) -> &Setup {
        &self.setup
    }

    /// Returns the server's maximum request size in bytes (including `BIG-REQUESTS` if supported).
    #[inline]
    pub fn maximum_request_bytes(&self) -> usize {
        self.max_req_bytes
    }

    /// Allocates a fresh X11 resource ID (XID).
    pub fn generate_id(&self) -> Result<u32, ReplyOrIdError> {
        // SAFETY: `self.ptr` is live.
        let id = unsafe { (self.lib.xcb_generate_id)(self.ptr.as_ptr()) };
        if id == u32::MAX {
            // SAFETY: `self.ptr` is live.
            if unsafe { (self.lib.xcb_connection_has_error)(self.ptr.as_ptr()) } != 0 {
                return Err(ReplyOrIdError::ConnectionError(ConnectionError::ConnectionClosed));
            }
            return Err(ReplyOrIdError::IdsExhausted);
        }
        Ok(id)
    }

    /// Flushes all buffered outgoing X11 requests to the server.
    pub fn flush(&self) -> Result<(), ConnectionError> {
        // SAFETY: `self.ptr` is live.
        let ok = unsafe { (self.lib.xcb_flush)(self.ptr.as_ptr()) };
        if ok <= 0 {
            return Err(ConnectionError::ConnectionClosed);
        }
        Ok(())
    }

    /// Runs a synchronous round-trip (`GetInputFocus`) to ensure all prior requests were processed.
    pub fn sync(&self) -> Result<(), ReplyError> {
        let _ = self.get_input_focus()?.reply()?;
        Ok(())
    }

    /// Queries and caches X11 extension metadata via `QueryExtension`.
    pub fn extension_information(
        &self,
        name: &'static str,
    ) -> Result<Option<ExtensionInformation>, ConnectionError> {
        if let Some(hit) = self.exts.get(name) {
            return Ok(hit);
        }
        let reply = self
            .query_extension(name.as_bytes())?
            .reply()
            .map_err(reply_err_to_connection)?;
        let info = extension_info_from_reply(reply);
        self.exts.insert(name, info);
        Ok(info)
    }

    /// Pipelined `QueryExtension` prefetch for every uncached entry in `names`.
    ///
    /// Deduplicates `names`, sends all uncached `QueryExtension` requests and calls
    /// [`Self::flush`] before awaiting any reply, and never holds the extension-cache mutex across
    /// socket I/O. Missing extensions are cached as `None` identically to
    /// [`Self::extension_information`]. Earlier unawaited cookies stay buffered in `libxcb` by
    /// sequence number, and any unawaited cookies dropped on early return are discarded via
    /// [`ReplyCookie`]'s `Drop` implementation.
    pub fn prefetch_extensions(&self, names: &[&'static str]) -> Result<(), ConnectionError> {
        if names.is_empty() {
            return Ok(());
        }
        let mut pending = Vec::new();
        for &name in names {
            if !pending.contains(&name) && self.exts.get(name).is_none() {
                pending.push(name);
            }
        }
        if pending.is_empty() {
            return Ok(());
        }
        let mut cookies = Vec::with_capacity(pending.len());
        for name in pending {
            cookies.push((name, self.query_extension(name.as_bytes())?));
        }
        self.flush()?;
        let mut resolved = Vec::with_capacity(cookies.len());
        let mut first_err = None;
        for (name, cookie) in cookies {
            match cookie.reply() {
                Ok(reply) => resolved.push((name, extension_info_from_reply(reply))),
                Err(err) => {
                    let conn_err = reply_err_to_connection(err);
                    let closed = matches!(conn_err, ConnectionError::ConnectionClosed);
                    if first_err.is_none() {
                        first_err = Some(conn_err);
                    }
                    if closed {
                        break;
                    }
                }
            }
        }
        for (name, info) in resolved {
            self.exts.insert(name, info);
        }
        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(())
    }

    /// Enqueues the root `RESOURCE_MANAGER` property fetch used by
    /// [`resource_manager::new_from_default`] so callers can pipeline it with other startup
    /// requests. Returns `Ok(None)` when the connection setup exposes no root screens.
    pub fn query_resource_manager(
        &self,
    ) -> Result<Option<ReplyCookie<'_, GetPropertyReply>>, ConnectionError> {
        let Some(screen) = self.setup.roots.first() else {
            return Ok(None);
        };
        self.get_property(
            false,
            screen.root,
            AtomEnum::RESOURCE_MANAGER,
            AtomEnum::STRING,
            0,
            1 << 20,
        )
        .map(Some)
    }

    /// Builds the default `RESOURCE_MANAGER` / `.Xresources` [`resource_manager::Database`] from a
    /// completed [`Self::query_resource_manager`] reply, preserving the Xlib fallback order of
    /// [`resource_manager::new_from_default`].
    pub fn resource_database_from_reply(
        reply: Option<&GetPropertyReply>,
    ) -> resource_manager::Database {
        let rm_bytes = match reply {
            Some(r) if r.format == 8 && r.type_ == u32::from(AtomEnum::STRING) => {
                r.value.as_slice()
            }
            _ => &[],
        };
        let home = std::env::var_os("HOME");
        let xenv = std::env::var_os("XENVIRONMENT");
        let host = if xenv.is_none() { local_hostname() } else { None };
        resource_manager::load_default_sources(
            rm_bytes,
            home.as_deref(),
            xenv.as_deref(),
            host.as_deref(),
            |p| std::fs::read(p).ok(),
        )
    }

    pub(crate) fn ext_opcode(&self, name: &'static str) -> Result<u8, ConnectionError> {
        self.extension_information(name)?
            .map(|info| info.major_opcode)
            .ok_or(ConnectionError::UnsupportedExtension)
    }

    pub(crate) fn extension_snapshot(&self) -> ExtensionSet {
        self.exts.snapshot()
    }

    /// Non-blockingly polls the next X11 event already queued in `libxcb` or readable on the socket.
    pub fn poll_for_event(&self) -> Result<Option<Event>, ConnectionError> {
        // SAFETY: `self.ptr` is live.
        let raw = unsafe { (self.lib.xcb_poll_for_event)(self.ptr.as_ptr()) };
        if raw.is_null() {
            // SAFETY: `self.ptr` is live.
            if unsafe { (self.lib.xcb_connection_has_error)(self.ptr.as_ptr()) } != 0 {
                return Err(ConnectionError::ConnectionClosed);
            }
            return Ok(None);
        }
        let buf = self.wrap_event_buf(raw)?;
        let exts = self.extension_snapshot();
        parse_xcb_event(buf.as_bytes(), &exts).map(Some).map_err(ConnectionError::ParseError)
    }

    /// Blocks until the next X11 event arrives on the connection.
    pub fn wait_for_event(&self) -> Result<Event, ConnectionError> {
        // SAFETY: `self.ptr` is live.
        let raw = unsafe { (self.lib.xcb_wait_for_event)(self.ptr.as_ptr()) };
        if raw.is_null() {
            return Err(ConnectionError::ConnectionClosed);
        }
        let buf = self.wrap_event_buf(raw)?;
        let exts = self.extension_snapshot();
        parse_xcb_event(buf.as_bytes(), &exts).map_err(ConnectionError::ParseError)
    }

    fn wrap_event_buf(&self, raw: *mut u8) -> Result<XcbMallocBuf, ConnectionError> {
        // SAFETY: Every `libxcb` event/error buffer is at least 32 bytes (`xcb_generic_event_t`).
        let hdr = unsafe { core::slice::from_raw_parts(raw, 32) };
        let rt = hdr[0] & 0x7f;
        let total_len = if rt == 0 {
            core::mem::size_of::<XcbGenericError>()
        } else if rt == 35 {
            // `xcb_ge_generic_event_t`: 32-byte header + 4-byte `full_sequence` + `4 * length`.
            let extra = u32::from_ne_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
            extra
                .checked_mul(4)
                .and_then(|n| n.checked_add(36))
                .ok_or(ConnectionError::ParseError(ParseError::InsufficientData))?
        } else {
            32
        };
        // SAFETY: `raw` is a `malloc` buffer returned by `xcb_poll_for_event`/`xcb_wait_for_event`
        // with at least `total_len` initialized bytes.
        unsafe { XcbMallocBuf::from_raw(raw, total_len) }
            .ok_or(ConnectionError::ConnectionClosed)
    }

    pub(crate) fn send_void_checked<'a>(
        &'a self,
        header: &[u8],
        payloads: &[&[u8]],
    ) -> Result<VoidCookie<'a>, ConnectionError> {
        // SAFETY: `self.ptr` is live.
        let seq = unsafe {
            send_slices(
                self.lib,
                self.ptr.as_ptr(),
                self.max_req_bytes,
                XCB_REQUEST_CHECKED,
                true,
                header,
                payloads,
            )
        }?;
        Ok(VoidCookie { conn: self, seq, checked: true, consumed: false })
    }

    pub(crate) fn send_void_unchecked<'a>(
        &'a self,
        header: &[u8],
        payloads: &[&[u8]],
    ) -> Result<VoidCookie<'a>, ConnectionError> {
        // SAFETY: `self.ptr` is live.
        let seq = unsafe {
            send_slices(self.lib, self.ptr.as_ptr(), self.max_req_bytes, 0, true, header, payloads)
        }?;
        Ok(VoidCookie { conn: self, seq, checked: false, consumed: false })
    }

    pub(crate) fn send_reply<'a, R>(
        &'a self,
        header: &[u8],
        payloads: &[&[u8]],
        parse: fn(&[u8]) -> Result<R, ParseError>,
    ) -> Result<ReplyCookie<'a, R>, ConnectionError> {
        // SAFETY: `self.ptr` is live.
        let seq = unsafe {
            send_slices(
                self.lib,
                self.ptr.as_ptr(),
                self.max_req_bytes,
                XCB_REQUEST_CHECKED,
                false,
                header,
                payloads,
            )
        }?;
        Ok(ReplyCookie { conn: self, seq, consumed: false, parse })
    }

    pub(crate) fn send_reply_fds<'a, R>(
        &'a self,
        header: &[u8],
        payloads: &[&[u8]],
        parse: fn(&[u8], Vec<OwnedFd>) -> Result<R, ParseError>,
    ) -> Result<FdReplyCookie<'a, R>, ConnectionError> {
        // SAFETY: `self.ptr` is live.
        let seq = unsafe {
            send_slices(
                self.lib,
                self.ptr.as_ptr(),
                self.max_req_bytes,
                XCB_REQUEST_CHECKED | XCB_REQUEST_REPLY_FDS,
                false,
                header,
                payloads,
            )
        }?;
        Ok(FdReplyCookie { conn: self, seq, consumed: false, parse })
    }

    pub(crate) fn decode_generic_error(&self, err: XcbGenericError) -> X11Error {
        let exts = self.extension_snapshot();
        let shm_base = exts.shm.map(|i| i.first_error);
        X11Error {
            error_kind: ErrorKind::from_wire(err.error_code, shm_base),
            error_code: err.error_code,
            sequence: err.sequence,
            bad_value: err.resource_id,
            minor_opcode: err.minor_code,
            major_opcode: err.major_code,
            extension_name: None,
            request_name: None,
        }
    }

    fn wait_reply_buf(&self, seq: u64) -> Result<XcbMallocBuf, ReplyError> {
        let mut raw_err: *mut XcbGenericError = ptr::null_mut();
        // SAFETY: `self.ptr` is live; `raw_err` receives an optional `malloc`'d `XcbGenericError`.
        let raw_reply = unsafe { (self.lib.xcb_wait_for_reply64)(self.ptr.as_ptr(), seq, &mut raw_err) };
        if !raw_err.is_null() {
            // SAFETY: `libxcb` allocated a complete `XcbGenericError` via `malloc`.
            let err = unsafe { ptr::read(raw_err) };
            // SAFETY: `raw_err` was allocated by `libxcb` with `malloc`.
            unsafe { libc::free(raw_err.cast()) };
            if !raw_reply.is_null() {
                // SAFETY: Defensive cleanup if both pointers were non-null.
                unsafe { libc::free(raw_reply.cast()) };
            }
            return Err(ReplyError::X11Error(self.decode_generic_error(err)));
        }
        if raw_reply.is_null() {
            return Err(ReplyError::ConnectionError(ConnectionError::ConnectionClosed));
        }
        // SAFETY: Every X11 reply is at least 32 bytes (`xcb_generic_reply_t`).
        let hdr = unsafe { core::slice::from_raw_parts(raw_reply, 8) };
        let extra = u32::from_ne_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
        let total = extra
            .checked_mul(4)
            .and_then(|n| n.checked_add(32))
            .ok_or(ReplyError::ConnectionError(ConnectionError::ParseError(
                ParseError::InsufficientData,
            )))?;
        // SAFETY: `raw_reply` is a `malloc` buffer of `total` bytes from `xcb_wait_for_reply64`.
        unsafe { XcbMallocBuf::from_raw(raw_reply, total) }
            .ok_or(ReplyError::ConnectionError(ConnectionError::ConnectionClosed))
    }
}

impl AsRawFd for XcbConn {
    fn as_raw_fd(&self) -> RawFd {
        // SAFETY: `self.ptr` is live.
        unsafe { (self.lib.xcb_get_file_descriptor)(self.ptr.as_ptr()) }
    }
}

impl Drop for XcbConn {
    fn drop(&mut self) {
        if self.owning {
            // SAFETY: `self` owns this `xcb_connection_t*`.
            unsafe { (self.lib.xcb_disconnect)(self.ptr.as_ptr()) };
        }
    }
}

/// Cookie for a void X11 request (no reply body).
pub struct VoidCookie<'a> {
    conn: &'a XcbConn,
    seq: u64,
    checked: bool,
    consumed: bool,
}

impl<'a> VoidCookie<'a> {
    /// Returns the 64-bit sequence number assigned by `libxcb`.
    #[inline]
    pub fn sequence_number(&self) -> u64 {
        self.seq
    }

    /// Synchronously checks whether the server returned an error for this request.
    pub fn check(mut self) -> Result<(), ReplyError> {
        debug_assert!(self.checked, "check() called on an unchecked VoidCookie");
        self.consumed = true;
        let cookie = XcbVoidCookie { sequence: self.seq as u32 };
        // SAFETY: `self.conn.ptr` is live; `xcb_request_check` returns NULL or a `malloc`'d error.
        let raw_err = unsafe { (self.conn.lib.xcb_request_check)(self.conn.ptr.as_ptr(), cookie) };
        if raw_err.is_null() {
            // SAFETY: `self.conn.ptr` is live.
            if unsafe { (self.conn.lib.xcb_connection_has_error)(self.conn.ptr.as_ptr()) } != 0 {
                return Err(ReplyError::ConnectionError(ConnectionError::ConnectionClosed));
            }
            return Ok(());
        }
        // SAFETY: `raw_err` is a `malloc`'d `XcbGenericError`.
        let err = unsafe { ptr::read(raw_err) };
        // SAFETY: `raw_err` came from `libxcb` (`malloc`).
        unsafe { libc::free(raw_err.cast()) };
        Err(ReplyError::X11Error(self.conn.decode_generic_error(err)))
    }

    /// Explicitly ignores any error from this request and releases `libxcb`'s pending slot.
    #[inline]
    pub fn ignore_error(mut self) {
        self.consumed = true;
        if self.checked {
            // SAFETY: `self.conn.ptr` is live.
            unsafe { (self.conn.lib.xcb_discard_reply64)(self.conn.ptr.as_ptr(), self.seq) };
        }
    }
}

impl Drop for VoidCookie<'_> {
    fn drop(&mut self) {
        if self.checked && !self.consumed {
            // SAFETY: Reclaims `libxcb`'s pending reply entry when caller drops cookie unchecked.
            unsafe { (self.conn.lib.xcb_discard_reply64)(self.conn.ptr.as_ptr(), self.seq) };
        }
    }
}

/// Cookie for an X11 request that returns a reply `R`.
pub struct ReplyCookie<'a, R> {
    conn: &'a XcbConn,
    seq: u64,
    consumed: bool,
    parse: fn(&[u8]) -> Result<R, ParseError>,
}

impl<'a, R> ReplyCookie<'a, R> {
    /// Blocks until the reply arrives and parses it into `R`.
    pub fn reply(mut self) -> Result<R, ReplyError> {
        self.consumed = true;
        let buf = self.conn.wait_reply_buf(self.seq)?;
        (self.parse)(buf.as_bytes()).map_err(ReplyError::from)
    }

    /// Discards the reply without waiting.
    #[inline]
    pub fn discard_reply_and_noop(mut self) {
        self.consumed = true;
        // SAFETY: `self.conn.ptr` is live.
        unsafe { (self.conn.lib.xcb_discard_reply64)(self.conn.ptr.as_ptr(), self.seq) };
    }
}

impl<R> Drop for ReplyCookie<'_, R> {
    fn drop(&mut self) {
        if !self.consumed {
            // SAFETY: Reclaims unawaited reply buffer in `libxcb`.
            unsafe { (self.conn.lib.xcb_discard_reply64)(self.conn.ptr.as_ptr(), self.seq) };
        }
    }
}

/// Cookie for an X11 request whose reply carries file descriptors (`XCB_REQUEST_REPLY_FDS`).
pub struct FdReplyCookie<'a, R> {
    conn: &'a XcbConn,
    seq: u64,
    consumed: bool,
    parse: fn(&[u8], Vec<OwnedFd>) -> Result<R, ParseError>,
}

impl<'a, R> FdReplyCookie<'a, R> {
    /// Blocks until the reply arrives, extracts its received FDs before freeing the reply buffer,
    /// and parses the reply into `R`.
    pub fn reply(mut self) -> Result<R, ReplyError> {
        self.consumed = true;
        let buf = self.conn.wait_reply_buf(self.seq)?;
        let bytes = buf.as_bytes();
        let nfd = usize::from(*bytes.get(1).ok_or(ParseError::InsufficientData)?);
        let mut fds = Vec::with_capacity(nfd);
        if nfd > 0 {
            // SAFETY: `buf` came from `xcb_wait_for_reply64` with `XCB_REQUEST_REPLY_FDS` and is
            // still alive; `xcb_get_reply_fds` returns a pointer to `nfd` `c_int` FDs stored at
            // the end of `buf` (before `buf` drops).
            let fds_ptr = unsafe {
                (self.conn.lib.xcb_get_reply_fds)(
                    self.conn.ptr.as_ptr(),
                    buf.as_mut_void(),
                    buf.len(),
                )
            };
            if fds_ptr.is_null() {
                return Err(ReplyError::ConnectionError(ConnectionError::FdPassingFailed));
            }
            for i in 0..nfd {
                // SAFETY: `fds_ptr` points to `nfd` valid received file descriptors.
                let raw_fd = unsafe { *fds_ptr.add(i) };
                if raw_fd < 0 {
                    return Err(ReplyError::ConnectionError(ConnectionError::FdPassingFailed));
                }
                // SAFETY: `libxcb` transfers ownership of each received FD to the caller.
                fds.push(unsafe { OwnedFd::from_raw_fd(raw_fd) });
            }
        }
        (self.parse)(bytes, fds).map_err(ReplyError::from)
    }
}

impl<R> Drop for FdReplyCookie<'_, R> {
    fn drop(&mut self) {
        if !self.consumed {
            // SAFETY: Reclaims unawaited reply buffer in `libxcb`.
            unsafe { (self.conn.lib.xcb_discard_reply64)(self.conn.ptr.as_ptr(), self.seq) };
        }
    }
}

fn reply_err_to_connection(err: ReplyError) -> ConnectionError {
    match err {
        ReplyError::ConnectionError(c) => c,
        ReplyError::X11Error(_) => ConnectionError::UnknownError,
    }
}

fn extension_info_from_reply(reply: QueryExtensionReply) -> Option<ExtensionInformation> {
    if reply.present {
        Some(ExtensionInformation {
            major_opcode: reply.major_opcode,
            first_event: reply.first_event,
            first_error: reply.first_error,
        })
    } else {
        None
    }
}

/// Marker helper for unused type parameters in internal wire adapters.
#[allow(dead_code)]
pub(crate) type _UnusedPhantom<T> = PhantomData<T>;

#[cfg(test)]
#[path = "conn_fast_tests.rs"]
mod conn_fast_tests;
