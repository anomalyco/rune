//! macOS `Security.framework` TLS 1.2+ stream wrapper for [`super::NativeTlsConnector`].
//!
//! Calls Apple's `Security.framework` (Secure Transport + `SecTrust`) and `CoreFoundation` C APIs
//! directly instead of `security-framework` / `core-foundation`. Enforces TLS 1.2+, sends SNI for
//! DNS hostnames only (omitting IP literals per RFC 6066), and breaks on server authentication
//! (`kSSLSessionOptionBreakOnServerAuth`) to evaluate the peer's `SecTrustRef` via
//! `SecTrustEvaluateWithError` with an explicit `SecPolicyCreateSSL(true, host)` so both DNS
//! hostnames and IP SANs are verified strictly against the system trust store.

use std::any::Any;
use std::ffi::{c_char, c_void};
use std::io::{self, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::ptr::{self, NonNull};
use std::slice;
use std::time::Duration;

use rune_http::IoStream;

use super::{is_ip_literal, map_stream_io_err, tls_error, unauthenticated_eof_error};

/// Caps server-auth breaks per handshake or read so a peer cannot force unbounded renegotiation.
const MAX_AUTH_BREAKS: usize = 4;

/// Minimal `CoreFoundation` and `Security.framework` C ABI bindings verified against Apple's
/// `CFBase.h`, `CFString.h`, `CFError.h`, `SecBase.h`, `SecPolicy.h`, `SecTrust.h`, and
/// `SecureTransport.h` headers (`security-framework-sys` 2.17 / `core-foundation-sys` 0.8).
#[allow(unsafe_code, non_upper_case_globals, clippy::upper_case_acronyms)]
mod ffi {
    use std::ffi::{c_char, c_int, c_void};

    pub(super) type OSStatus = i32;
    pub(super) type Boolean = u8;
    pub(super) type CFIndex = isize;
    pub(super) type CFStringEncoding = u32;
    pub(super) type CFAllocatorRef = *const c_void;
    pub(super) type CFTypeRef = *const c_void;

    pub(super) enum CFString {}
    pub(super) enum CFError {}
    pub(super) enum SSLContext {}
    pub(super) enum SecTrust {}
    pub(super) enum SecPolicy {}

    pub(super) type CFStringRef = *const CFString;
    pub(super) type CFErrorRef = *mut CFError;
    pub(super) type SSLContextRef = *mut SSLContext;
    pub(super) type SecTrustRef = *mut SecTrust;
    pub(super) type SecPolicyRef = *mut SecPolicy;

    pub(super) type SSLConnectionRef = *const c_void;
    pub(super) type SSLProtocol = c_int;
    pub(super) type SSLProtocolSide = c_int;
    pub(super) type SSLConnectionType = c_int;
    pub(super) type SSLSessionOption = c_int;
    pub(super) type SSLSessionState = c_int;

    pub(super) type SSLReadFunc =
        unsafe extern "C" fn(SSLConnectionRef, *mut c_void, *mut usize) -> OSStatus;
    pub(super) type SSLWriteFunc =
        unsafe extern "C" fn(SSLConnectionRef, *const c_void, *mut usize) -> OSStatus;

    /// `kCFStringEncodingUTF8` from `CoreFoundation/CFString.h`.
    pub(super) const kCFStringEncodingUTF8: CFStringEncoding = 0x0800_0100;

    /// `SecBase.h` status codes.
    pub(super) const errSecSuccess: OSStatus = 0;
    pub(in super::super) const errSecIO: OSStatus = -36;
    pub(super) const errSecParam: OSStatus = -50;
    pub(super) const errSecBadReq: OSStatus = -909;

    /// `SecureTransport.h` status codes.
    pub(super) const errSSLWouldBlock: OSStatus = -9803;
    pub(in super::super) const errSSLClosedGraceful: OSStatus = -9805;
    pub(in super::super) const errSSLClosedAbort: OSStatus = -9806;
    pub(in super::super) const errSSLClosedNoNotify: OSStatus = -9816;
    /// Also aliased as `errSSLServerAuthCompleted` (`-9841`) in `SecureTransport.h`.
    pub(in super::super) const errSSLPeerAuthCompleted: OSStatus = -9841;

    /// `SecureTransport.h` enum constants.
    pub(super) const kSSLClientSide: SSLProtocolSide = 1;
    pub(super) const kSSLStreamType: SSLConnectionType = 0;
    pub(super) const kTLSProtocol12: SSLProtocol = 8;
    pub(super) const kSSLSessionOptionBreakOnServerAuth: SSLSessionOption = 0;
    pub(super) const kSSLIdle: SSLSessionState = 0;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        pub(super) fn CFRelease(cf: CFTypeRef);
        pub(super) fn CFStringCreateWithBytes(
            alloc: CFAllocatorRef,
            bytes: *const u8,
            len: CFIndex,
            enc: CFStringEncoding,
            ext: Boolean,
        ) -> CFStringRef;
        pub(super) fn CFStringGetLength(s: CFStringRef) -> CFIndex;
        pub(super) fn CFStringGetMaximumSizeForEncoding(n: CFIndex, e: CFStringEncoding)
        -> CFIndex;
        pub(super) fn CFStringGetCString(
            s: CFStringRef,
            buf: *mut c_char,
            size: CFIndex,
            enc: CFStringEncoding,
        ) -> Boolean;
        pub(super) fn CFErrorGetCode(err: CFErrorRef) -> CFIndex;
        pub(super) fn CFErrorCopyDescription(err: CFErrorRef) -> CFStringRef;
    }

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        pub(super) fn SSLCreateContext(
            a: CFAllocatorRef,
            side: SSLProtocolSide,
            kind: SSLConnectionType,
        ) -> SSLContextRef;
        pub(super) fn SSLSetIOFuncs(c: SSLContextRef, r: SSLReadFunc, w: SSLWriteFunc) -> OSStatus;
        pub(super) fn SSLSetConnection(c: SSLContextRef, conn: SSLConnectionRef) -> OSStatus;
        pub(super) fn SSLSetProtocolVersionMin(c: SSLContextRef, min: SSLProtocol) -> OSStatus;
        pub(super) fn SSLSetPeerDomainName(
            c: SSLContextRef,
            name: *const c_char,
            len: usize,
        ) -> OSStatus;
        pub(super) fn SSLSetSessionOption(
            c: SSLContextRef,
            opt: SSLSessionOption,
            val: Boolean,
        ) -> OSStatus;
        pub(super) fn SSLHandshake(c: SSLContextRef) -> OSStatus;
        pub(super) fn SSLGetSessionState(c: SSLContextRef, s: *mut SSLSessionState) -> OSStatus;
        pub(super) fn SSLCopyPeerTrust(c: SSLContextRef, t: *mut SecTrustRef) -> OSStatus;
        pub(super) fn SSLGetBufferedReadSize(c: SSLContextRef, n: *mut usize) -> OSStatus;
        pub(super) fn SSLRead(
            c: SSLContextRef,
            d: *mut c_void,
            n: usize,
            out: *mut usize,
        ) -> OSStatus;
        pub(super) fn SSLWrite(
            c: SSLContextRef,
            d: *const c_void,
            n: usize,
            out: *mut usize,
        ) -> OSStatus;
        pub(super) fn SSLClose(c: SSLContextRef) -> OSStatus;
        pub(super) fn SecPolicyCreateSSL(server: Boolean, host: CFStringRef) -> SecPolicyRef;
        pub(super) fn SecTrustSetPolicies(trust: SecTrustRef, policies: CFTypeRef) -> OSStatus;
        pub(super) fn SecTrustEvaluateWithError(t: SecTrustRef, err: *mut CFErrorRef) -> bool;
        pub(super) fn SecCopyErrorMessageString(s: OSStatus, reserved: *mut c_void) -> CFStringRef;
    }
}

#[cfg(test)]
pub(super) use ffi::{
    errSSLClosedAbort, errSSLClosedGraceful, errSSLClosedNoNotify, errSSLPeerAuthCompleted,
    errSecIO,
};

/// Owned +1 `CoreFoundation` / `Security.framework` object released via `CFRelease` on drop.
struct CfRef<T>(NonNull<T>);

impl<T> CfRef<T> {
    fn from_raw(ptr: *mut T) -> Option<Self> {
        NonNull::new(ptr).map(Self)
    }

    fn as_ptr(&self) -> *mut T {
        self.0.as_ptr()
    }

    fn as_const_ptr(&self) -> *const T {
        self.0.as_ptr().cast_const()
    }

    fn as_cf_type(&self) -> ffi::CFTypeRef {
        self.0.as_ptr().cast::<c_void>().cast_const()
    }
}

#[allow(unsafe_code)]
impl<T> Drop for CfRef<T> {
    fn drop(&mut self) {
        // SAFETY: `CfRef` exclusively owns a non-null +1 CoreFoundation or Security object.
        unsafe { ffi::CFRelease(self.as_cf_type()) };
    }
}

#[allow(unsafe_code)]
fn cf_string_from_str(text: &str) -> Option<CfRef<ffi::CFString>> {
    let len = ffi::CFIndex::try_from(text.len()).ok()?;
    let bytes_ptr = if text.is_empty() {
        ptr::null()
    } else {
        text.as_ptr()
    };
    // SAFETY: Null allocator selects `kCFAllocatorDefault`; `text` is valid UTF-8 with length `len`.
    let raw = unsafe {
        ffi::CFStringCreateWithBytes(ptr::null(), bytes_ptr, len, ffi::kCFStringEncodingUTF8, 0)
    };
    CfRef::from_raw(raw.cast_mut())
}

#[allow(unsafe_code)]
fn cf_string_to_rust(cf_str: &CfRef<ffi::CFString>) -> Option<String> {
    // SAFETY: `cf_str` wraps a live non-null `CFStringRef`.
    let len = unsafe { ffi::CFStringGetLength(cf_str.as_const_ptr()) };
    if len <= 0 {
        return (len == 0).then(String::new);
    }
    // SAFETY: Pure calculation returning `kCFNotFound` (`-1`) on overflow.
    let max_size =
        unsafe { ffi::CFStringGetMaximumSizeForEncoding(len, ffi::kCFStringEncodingUTF8) };
    if max_size < 0 {
        return None;
    }
    let buf_len = usize::try_from(max_size).ok()?.checked_add(1)?;
    let buf_size = ffi::CFIndex::try_from(buf_len).ok()?;
    let mut buf = vec![0u8; buf_len];
    // SAFETY: `cf_str` is live and `buf` is writable for `buf_size` bytes (including NUL).
    let ok = unsafe {
        ffi::CFStringGetCString(
            cf_str.as_const_ptr(),
            buf.as_mut_ptr().cast::<c_char>(),
            buf_size,
            ffi::kCFStringEncodingUTF8,
        )
    };
    if ok == 0 {
        return None;
    }
    let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    Some(String::from_utf8_lossy(&buf[..nul]).into_owned())
}

fn format_owned_cf_message(raw: ffi::CFStringRef, code: ffi::OSStatus) -> Option<String> {
    let cf_str = CfRef::from_raw(raw.cast_mut())?;
    let msg = cf_string_to_rust(&cf_str)?;
    (!msg.is_empty()).then(|| format!("{msg} (OSStatus {code})"))
}

#[allow(unsafe_code)]
fn format_os_status(status: ffi::OSStatus) -> String {
    // SAFETY: `SecCopyErrorMessageString` accepts any `OSStatus` with a null `reserved` pointer,
    // returning null or an owned +1 `CFStringRef`.
    let raw = unsafe { ffi::SecCopyErrorMessageString(status, ptr::null_mut()) };
    format_owned_cf_message(raw, status).unwrap_or_else(|| format!("OSStatus {status}"))
}

#[allow(unsafe_code)]
fn format_cf_error(err: &CfRef<ffi::CFError>) -> String {
    // SAFETY: `err` wraps a live non-null `CFErrorRef`.
    let code = unsafe { ffi::CFErrorGetCode(err.as_ptr()) } as ffi::OSStatus;
    // SAFETY: `err` wraps a live non-null `CFErrorRef`; returns null or an owned +1 `CFStringRef`.
    let desc_raw = unsafe { ffi::CFErrorCopyDescription(err.as_ptr()) };
    format_owned_cf_message(desc_raw, code).unwrap_or_else(|| format_os_status(code))
}

/// Heap-allocated callback state so moving [`NativeStream`] preserves the raw pointer registered
/// with `SSLSetConnection` and avoids `noalias` invalidation.
///
/// Captures the last underlying `io::Error` (such as a `rune-http` timeout) because Secure
/// Transport collapses transport failures to `errSecIO`, and traps any panic payload so unwinds
/// never cross `extern "C"`.
struct Connection {
    sock: Box<dyn IoStream>,
    err: Option<io::Error>,
    panic: Option<Box<dyn Any + Send>>,
}

struct OwnedConnection(NonNull<Connection>);

impl OwnedConnection {
    fn new(sock: Box<dyn IoStream>) -> Self {
        Self(Box::into_non_null(Box::new(Connection {
            sock,
            err: None,
            panic: None,
        })))
    }

    fn as_connection_ref(&self) -> ffi::SSLConnectionRef {
        self.0.as_ptr().cast::<c_void>().cast_const()
    }

    /// # Safety
    /// No `SSL*` call that may invoke `read_func` or `write_func` may be active while the
    /// returned reference is live.
    #[allow(unsafe_code)]
    unsafe fn as_mut(&mut self) -> &mut Connection {
        // SAFETY: `self.0` came from `Box::into_non_null` and is uniquely owned by `self`; caller
        // guarantees no re-entrant Secure Transport callback is executing.
        unsafe { self.0.as_mut() }
    }
}

#[allow(unsafe_code)]
impl Drop for OwnedConnection {
    fn drop(&mut self) {
        // SAFETY: `self.0` came from `Box::into_non_null`; `NativeStream` drops `ctx` before `conn`,
        // so `Security.framework` no longer references this allocation.
        unsafe { drop(Box::from_raw(self.0.as_ptr())) };
    }
}

/// Maps an `io::Error` kind to the `OSStatus` expected by Secure Transport. Never synthesizes
/// `errSSLClosedGraceful`, which is reserved for peer-authenticated TLS `close_notify` alerts.
#[cold]
pub(super) fn translate_err(err: &io::Error) -> ffi::OSStatus {
    match err.kind() {
        io::ErrorKind::ConnectionReset => ffi::errSSLClosedAbort,
        io::ErrorKind::WouldBlock | io::ErrorKind::NotConnected => ffi::errSSLWouldBlock,
        _ => ffi::errSecIO,
    }
}

fn record_io_err(conn: &mut Connection, err: io::Error) -> ffi::OSStatus {
    let code = translate_err(&err);
    conn.err = Some(err);
    code
}

/// Validates Secure Transport callback arguments and invokes `op` inside `catch_unwind`, storing
/// the exact byte count processed into `*data_length` before returning across `extern "C"`.
///
/// # Safety
/// `connection`, `data`, and `data_length` must satisfy Apple's `SSLReadFunc` / `SSLWriteFunc`
/// contract for a live, exclusively accessed [`Connection`] registered via `SSLSetConnection`.
#[allow(unsafe_code)]
unsafe fn run_ssl_io<P>(
    connection: ffi::SSLConnectionRef,
    data: P,
    is_null: bool,
    data_length: *mut usize,
    op: impl FnOnce(&mut Connection, P, usize, &mut usize) -> ffi::OSStatus,
) -> ffi::OSStatus {
    if connection.is_null() || data_length.is_null() {
        return ffi::errSecParam;
    }
    // SAFETY: Caller guarantees `data_length` is a valid aligned pointer.
    let requested = unsafe { *data_length };
    if requested == 0 {
        return ffi::errSecSuccess;
    }
    if is_null {
        // SAFETY: `data_length` is non-null and writable per `SSLReadFunc`/`SSLWriteFunc`.
        unsafe { *data_length = 0 };
        return ffi::errSecParam;
    }
    // SAFETY: `connection` is the live `OwnedConnection` pointer registered with
    // `SSLSetConnection`, uniquely accessed for the duration of the synchronous `SSL*` call.
    let conn = unsafe { &mut *connection.cast::<Connection>().cast_mut() };
    let mut total = 0usize;
    let status = catch_unwind(AssertUnwindSafe(|| op(conn, data, requested, &mut total)))
        .unwrap_or_else(|payload| {
            conn.panic = Some(payload);
            ffi::errSecIO
        });
    // SAFETY: `data_length` is non-null and writable; report exact bytes transferred.
    unsafe { *data_length = total };
    status
}

fn retry_interrupted<T>(mut f: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match f() {
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

fn read_all_cb(conn: &mut Connection, mut buf: &mut [u8], total: &mut usize) -> ffi::OSStatus {
    while !buf.is_empty() {
        match retry_interrupted(|| conn.sock.read(buf)) {
            Ok(0) => return ffi::errSSLClosedNoNotify,
            Ok(len) => {
                let Some(rest) = buf.get_mut(len..) else {
                    return ffi::errSecIO;
                };
                buf = rest;
                *total += len;
            }
            Err(err) => return record_io_err(conn, err),
        }
    }
    ffi::errSecSuccess
}

fn write_all_cb(conn: &mut Connection, mut buf: &[u8], total: &mut usize) -> ffi::OSStatus {
    while !buf.is_empty() {
        match retry_interrupted(|| conn.sock.write(buf)) {
            Ok(0) => return ffi::errSSLClosedNoNotify,
            Ok(len) => {
                let Some(rest) = buf.get(len..) else {
                    return ffi::errSecIO;
                };
                buf = rest;
                *total += len;
            }
            Err(err) => return record_io_err(conn, err),
        }
    }
    // Flush so buffered writers cannot stall a handshake turn.
    match retry_interrupted(|| conn.sock.flush()) {
        Ok(()) => ffi::errSecSuccess,
        Err(err) => record_io_err(conn, err),
    }
}

/// `SSLReadFunc` matching `security-framework`'s `read_func`: Secure Transport requests exact TLS
/// header/record lengths, so short reads loop until filled, `Interrupted` retries without recording
/// an error, `Ok(0)` returns `errSSLClosedNoNotify`, and any other error (including `WouldBlock`)
/// saves `conn.err`, updates `*len`, and returns the mapped `OSStatus`.
#[allow(unsafe_code)]
unsafe extern "C" fn read_func(
    c: ffi::SSLConnectionRef,
    data: *mut c_void,
    len: *mut usize,
) -> ffi::OSStatus {
    // SAFETY: Forwarded directly from Secure Transport with matching pointer lifetimes.
    // `run_ssl_io` rejects null pointers and `n == 0` before invoking the closure; `ptr::write_bytes`
    // zero-initializes all `n` writable bytes so `slice::from_raw_parts_mut` never sees uninit data.
    unsafe {
        run_ssl_io(c, data, data.is_null(), len, |conn, raw, n, total| {
            let dst = raw.cast::<u8>();
            ptr::write_bytes(dst, 0, n);
            let buf = slice::from_raw_parts_mut(dst, n);
            read_all_cb(conn, buf, total)
        })
    }
}

/// `SSLWriteFunc` matching `security-framework`'s `write_func`, flushing after writing.
#[allow(unsafe_code)]
unsafe extern "C" fn write_func(
    c: ffi::SSLConnectionRef,
    data: *const c_void,
    len: *mut usize,
) -> ffi::OSStatus {
    // SAFETY: Forwarded directly from Secure Transport with matching pointer lifetimes.
    // `run_ssl_io` rejects null pointers and `n == 0` before invoking the closure, and Secure
    // Transport guarantees `raw` points to `n` initialized readable bytes.
    unsafe {
        run_ssl_io(c, data, data.is_null(), len, |conn, raw, n, total| {
            let buf = slice::from_raw_parts(raw.cast::<u8>(), n);
            write_all_cb(conn, buf, total)
        })
    }
}

pub(super) struct NativeStream {
    /// Owned `SSLContextRef`; declared *before* `conn` so Rust's field drop order calls
    /// `CFRelease` before the callback state is freed.
    ctx: CfRef<ffi::SSLContext>,
    /// Owned heap-allocated callback state registered via `SSLSetConnection`.
    conn: OwnedConnection,
    /// Expected peer host (DNS name or bare IP literal) for trust evaluation on renegotiation.
    host: String,
    /// Whether the TLS handshake completed cleanly (guards best-effort `SSLClose` on drop).
    connected: bool,
}

// SAFETY: `ctx` is exclusively owned with no thread affinity when accessed sequentially, `conn`
// owns `Box<dyn IoStream>` (`Send`), `Option<io::Error>` (`Send`), and `Option<Box<dyn Any + Send>>`
// (`Send`), and `NativeStream` only accesses `ctx` and `conn` through `&mut self`.
#[allow(unsafe_code)]
unsafe impl Send for NativeStream {}

#[allow(unsafe_code)]
impl Drop for NativeStream {
    fn drop(&mut self) {
        let can_close = self.connected && {
            // SAFETY: `Drop` holds exclusive `&mut self` and no `SSL*` call is active.
            let conn = unsafe { self.conn.as_mut() };
            conn.panic.is_none() && conn.err.is_none()
        };
        if can_close {
            // Best-effort `close_notify` while both `ctx` and `conn` are live; ignore the status
            // because `Drop` must not panic and `write_func` catches any inner unwind.
            // SAFETY: `self.ctx` is a valid `SSLContextRef` and `self.conn` remains live until
            // after `self.ctx` drops (guaranteed by struct field declaration order).
            let _status = unsafe { ffi::SSLClose(self.ctx.as_ptr()) };
        }
    }
}

fn ok_or_status(status: ffi::OSStatus) -> Result<(), String> {
    if status == ffi::errSecSuccess {
        Ok(())
    } else {
        Err(format_os_status(status))
    }
}

fn check_status(status: ffi::OSStatus, call: &str) -> rune_http::Result<()> {
    ok_or_status(status).map_err(|msg| tls_error(format!("TLS handshake failed ({call}): {msg}")))
}

fn check_auth_break(
    ctx: &CfRef<ffi::SSLContext>,
    host: &str,
    auth_breaks: &mut usize,
) -> Result<(), String> {
    *auth_breaks += 1;
    if *auth_breaks > MAX_AUTH_BREAKS {
        return Err("too many server authentication rounds".to_owned());
    }
    verify_peer_trust(ctx, host)
}

/// Evaluates the peer's certificate chain via `SecTrustEvaluateWithError` with an explicit server
/// SSL policy bound to `host` (DNS name or bare IP literal), failing closed if absent.
#[allow(unsafe_code)]
fn verify_peer_trust(ctx: &CfRef<ffi::SSLContext>, host: &str) -> Result<(), String> {
    let mut state: ffi::SSLSessionState = 0;
    // SAFETY: `ctx` is a valid `SSLContextRef` and `state` is a valid out-pointer.
    let state_status = unsafe { ffi::SSLGetSessionState(ctx.as_ptr(), &mut state) };
    ok_or_status(state_status)?;
    if state == ffi::kSSLIdle {
        return Err(format_os_status(ffi::errSecBadReq));
    }

    let mut trust_raw: ffi::SecTrustRef = ptr::null_mut();
    // SAFETY: `ctx` is a valid non-idle `SSLContextRef`; returns null or an owned +1 `SecTrustRef`.
    let copy_status = unsafe { ffi::SSLCopyPeerTrust(ctx.as_ptr(), &mut trust_raw) };
    ok_or_status(copy_status)?;
    let Some(trust) = CfRef::from_raw(trust_raw) else {
        return Err("TLS server did not present a peer certificate".to_owned());
    };

    let cf_host = cf_string_from_str(host)
        .ok_or_else(|| "failed to encode TLS hostname as CFString".to_owned())?;
    // SAFETY: `server = 1` selects server-certificate evaluation; `cf_host` is a live `CFString`.
    let policy_raw = unsafe { ffi::SecPolicyCreateSSL(1, cf_host.as_const_ptr()) };
    let policy =
        CfRef::from_raw(policy_raw).ok_or_else(|| "SecPolicyCreateSSL returned null".to_owned())?;

    // SAFETY: `trust` and `policy` are live; `SecTrustSetPolicies` accepts a single `SecPolicyRef`.
    let policy_status = unsafe { ffi::SecTrustSetPolicies(trust.as_ptr(), policy.as_cf_type()) };
    ok_or_status(policy_status)?;

    let mut err_raw: ffi::CFErrorRef = ptr::null_mut();
    // SAFETY: `trust` is live and `err_raw` receives null or an owned +1 `CFErrorRef`.
    let trusted = unsafe { ffi::SecTrustEvaluateWithError(trust.as_ptr(), &mut err_raw) };
    let cf_err = CfRef::from_raw(err_raw);
    if trusted {
        Ok(())
    } else if let Some(err) = cf_err {
        Err(format_cf_error(&err))
    } else {
        Err("certificate trust evaluation failed".to_owned())
    }
}

#[allow(unsafe_code)]
fn create_stream(host: &str, sock: Box<dyn IoStream>) -> rune_http::Result<NativeStream> {
    if host.bytes().any(|b| b == 0) {
        return Err(tls_error("TLS host contains NUL byte"));
    }
    // SAFETY: Null allocator selects `kCFAllocatorDefault`; returns null or an owned +1 context.
    let ctx_raw =
        unsafe { ffi::SSLCreateContext(ptr::null(), ffi::kSSLClientSide, ffi::kSSLStreamType) };
    let ctx = CfRef::from_raw(ctx_raw)
        .ok_or_else(|| tls_error("TLS handshake failed: SSLCreateContext returned null"))?;

    // SAFETY: `ctx` is a freshly created, exclusively owned `SSLContextRef`.
    let min_status = unsafe { ffi::SSLSetProtocolVersionMin(ctx.as_ptr(), ffi::kTLSProtocol12) };
    check_status(min_status, "SSLSetProtocolVersionMin")?;

    // RFC 6066 forbids IP literals in SNI; `verify_peer_trust` still passes `host` to
    // `SecPolicyCreateSSL` so certificate IP SANs are verified strictly.
    if !is_ip_literal(host) {
        // SAFETY: `ctx` is valid; `SSLSetPeerDomainName` takes an explicit byte length (no NUL).
        let sni_status = unsafe {
            ffi::SSLSetPeerDomainName(ctx.as_ptr(), host.as_ptr().cast::<c_char>(), host.len())
        };
        check_status(sni_status, "SSLSetPeerDomainName")?;
    }

    // SAFETY: `ctx` is valid and exclusively owned.
    let opt_status = unsafe {
        ffi::SSLSetSessionOption(ctx.as_ptr(), ffi::kSSLSessionOptionBreakOnServerAuth, 1)
    };
    check_status(opt_status, "SSLSetSessionOption")?;

    // SAFETY: `ctx` is valid; `read_func` and `write_func` match Apple's C callback ABI.
    let io_status = unsafe { ffi::SSLSetIOFuncs(ctx.as_ptr(), read_func, write_func) };
    check_status(io_status, "SSLSetIOFuncs")?;

    let conn = OwnedConnection::new(sock);
    // SAFETY: `ctx` is valid. On success `conn` is stored after `ctx` in `NativeStream` so `ctx`
    // is released before `conn` is freed; on failure `conn` and `ctx` both drop before returning.
    let conn_status = unsafe { ffi::SSLSetConnection(ctx.as_ptr(), conn.as_connection_ref()) };
    check_status(conn_status, "SSLSetConnection")?;

    Ok(NativeStream {
        ctx,
        conn,
        host: host.to_owned(),
        connected: false,
    })
}

#[allow(unsafe_code)]
pub(super) fn handshake(host: &str, sock: Box<dyn IoStream>) -> rune_http::Result<NativeStream> {
    let mut stream = create_stream(host, sock)?;
    let mut auth_breaks = 0usize;
    loop {
        stream.clear_err();
        // SAFETY: `stream.ctx` and its registered `Connection` are valid and exclusively accessed.
        let status = unsafe { ffi::SSLHandshake(stream.ctx.as_ptr()) };
        stream.resume_if_panicked();
        match status {
            ffi::errSecSuccess => {
                stream.clear_err();
                stream.connected = true;
                return Ok(stream);
            }
            ffi::errSSLPeerAuthCompleted => {
                check_auth_break(&stream.ctx, host, &mut auth_breaks)
                    .map_err(|msg| tls_error(format!("TLS handshake failed: {msg}")))?;
            }
            ffi::errSSLWouldBlock => {
                if let Some(captured) = stream.take_err() {
                    return Err(rune_http::Error::from(captured));
                }
                return Err(tls_error("TLS handshake unexpectedly returned WouldBlock"));
            }
            err => {
                if let Some(captured) = stream.take_err() {
                    return Err(rune_http::Error::from(captured));
                }
                return Err(tls_error(format!(
                    "TLS handshake failed: {}",
                    format_os_status(err)
                )));
            }
        }
    }
}

impl NativeStream {
    #[allow(unsafe_code)]
    fn clear_err(&mut self) {
        // SAFETY: `&mut self` guarantees no `SSL*` call is currently executing.
        unsafe { self.conn.as_mut().err = None };
    }

    #[allow(unsafe_code)]
    fn take_err(&mut self) -> Option<io::Error> {
        // SAFETY: `&mut self` guarantees no `SSL*` call is currently executing.
        unsafe { self.conn.as_mut().err.take() }
    }

    #[allow(unsafe_code)]
    fn resume_if_panicked(&mut self) {
        // SAFETY: `&mut self` guarantees no `SSL*` call is active; the borrow ends before
        // `resume_unwind` runs so `Drop` sees no overlapping borrow.
        let payload = unsafe { self.conn.as_mut().panic.take() };
        if let Some(payload) = payload {
            resume_unwind(payload);
        }
    }

    fn finish_stream_err(&mut self, status: ffi::OSStatus, context: &str) -> io::Error {
        if let Some(captured) = self.take_err() {
            return captured;
        }
        map_stream_io_err(io::Error::other(format_os_status(status)), context)
    }
}

/// Maps Secure Transport close statuses on zero-byte reads per RFC 5246 §7.2.1 / RFC 8446 §6.1.
///
/// Only an authenticated TLS `close_notify` (`errSSLClosedGraceful`, with no captured I/O error)
/// returns `Ok(0)`. `errSSLClosedNoNotify` and `errSSLClosedAbort` return the captured I/O error
/// or `ErrorKind::UnexpectedEof` so unauthenticated transport closes cannot truncate bodies.
pub(super) fn map_read_close_status(
    status: ffi::OSStatus,
    take_err: impl FnOnce() -> Option<io::Error>,
) -> Option<io::Result<usize>> {
    match status {
        ffi::errSSLClosedGraceful => Some(match take_err() {
            Some(err) => Err(err),
            None => Ok(0),
        }),
        ffi::errSSLClosedAbort | ffi::errSSLClosedNoNotify => Some(Err(
            take_err().unwrap_or_else(|| unauthenticated_eof_error(false))
        )),
        _ => None,
    }
}

impl Read for NativeStream {
    #[allow(unsafe_code)]
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut auth_breaks = 0usize;
        loop {
            self.clear_err();
            // Cap reads to already-buffered decrypted bytes so `SSLRead` does not block waiting
            // for another record on an idle keep-alive socket (matching `security-framework`).
            let mut buffered = 0usize;
            // SAFETY: `self.ctx` is a valid `SSLContextRef` and `buffered` is a valid out-pointer.
            let buf_status =
                unsafe { ffi::SSLGetBufferedReadSize(self.ctx.as_ptr(), &mut buffered) };
            let to_read = if buf_status == ffi::errSecSuccess && buffered > 0 {
                buffered.min(buf.len())
            } else {
                buf.len()
            };

            let mut nread = 0usize;
            // SAFETY: `self.ctx` is valid, `buf` is writable for `to_read` bytes, and callbacks
            // run synchronously with exclusive access.
            let status = unsafe {
                ffi::SSLRead(
                    self.ctx.as_ptr(),
                    buf.as_mut_ptr().cast::<c_void>(),
                    to_read,
                    &mut nread,
                )
            };
            self.resume_if_panicked();
            // `SSLRead` can report a trailing status (such as `errSSLClosedGraceful` or
            // `errSSLWouldBlock`) alongside the last decrypted chunk.
            if nread > 0 {
                return Ok(nread);
            }
            if let Some(res) = map_read_close_status(status, || self.take_err()) {
                return res;
            }
            match status {
                ffi::errSSLPeerAuthCompleted => {
                    check_auth_break(&self.ctx, &self.host, &mut auth_breaks).map_err(|msg| {
                        map_stream_io_err(io::Error::other(msg), "TLS read failed")
                    })?;
                }
                err => return Err(self.finish_stream_err(err, "TLS read failed")),
            }
        }
    }
}

impl Write for NativeStream {
    #[allow(unsafe_code)]
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.clear_err();
        let mut nwritten = 0usize;
        // SAFETY: `self.ctx` is valid, `buf` is readable for `buf.len()` bytes, and callbacks
        // run synchronously with exclusive access.
        let status = unsafe {
            ffi::SSLWrite(
                self.ctx.as_ptr(),
                buf.as_ptr().cast::<c_void>(),
                buf.len(),
                &mut nwritten,
            )
        };
        self.resume_if_panicked();
        // Base success on `nwritten` rather than `status` because `SSLWrite` can report a trailing
        // status after accepting a prefix of `buf`.
        if nwritten > 0 {
            Ok(nwritten)
        } else {
            Err(self.finish_stream_err(status, "TLS write failed"))
        }
    }

    #[allow(unsafe_code)]
    fn flush(&mut self) -> io::Result<()> {
        self.clear_err();
        // SAFETY: `&mut self` guarantees no `SSL*` call is currently executing.
        unsafe { self.conn.as_mut().sock.flush() }
            .map_err(|err| map_stream_io_err(err, "TLS flush failed"))
    }
}

impl IoStream for NativeStream {
    #[allow(unsafe_code)]
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        // SAFETY: `&mut self` guarantees no `SSL*` call is currently executing.
        unsafe { self.conn.as_mut().sock.set_read_timeout(timeout) }
    }

    #[allow(unsafe_code)]
    fn set_write_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        // SAFETY: `&mut self` guarantees no `SSL*` call is currently executing.
        unsafe { self.conn.as_mut().sock.set_write_timeout(timeout) }
    }
}
