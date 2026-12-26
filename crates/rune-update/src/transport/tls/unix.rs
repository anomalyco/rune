//! Runtime-`dlopen` OpenSSL TLS 1.2/1.3 stream wrapper for Linux and BSD desktop targets.
//!
//! Loads the host's `libssl.so.3` (falling back to `libssl.so.1.1` / `libssl.so`) on first HTTPS
//! connection so builds require neither `libssl-dev` nor a C/assembly `build.rs`, while using the
//! host OS's compiled-in CA trust store (`SSL_CTX_set_default_verify_paths`, honoring
//! `SSL_CERT_FILE` / `SSL_CERT_DIR`).

#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::io::{self, Read, Write};
use std::mem::transmute_copy;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::slice;
use std::sync::OnceLock;
use std::time::Duration;

use rune_http::IoStream;

use super::{TlsError, io_to_http_error, is_ip_literal, tls_error};

const SSL_VERIFY_PEER: c_int = 1;
const SSL_CTRL_MODE: c_int = 33;
const SSL_CTRL_SET_TLSEXT_HOSTNAME: c_int = 55;
const SSL_CTRL_SET_MIN_PROTO_VERSION: c_int = 123;
const SSL_MODE_AUTO_RETRY: c_long = 0x4;
const TLSEXT_NAMETYPE_HOST_NAME: c_long = 0;
const TLS1_2_VERSION: c_long = 0x0303;
const X509_V_OK: c_long = 0;
const X509_CHECK_FLAG_NO_PARTIAL_WILDCARDS: c_uint = 0x4;

const SSL_ERROR_SYSCALL: c_int = 5;
const SSL_ERROR_ZERO_RETURN: c_int = 6;
const SSL_ERROR_WANT_READ: c_int = 2;
const SSL_ERROR_WANT_WRITE: c_int = 3;

const BIO_TYPE_SOURCE_SINK: c_int = 0x0400;
const BIO_TYPE_RUNE: c_int = BIO_TYPE_SOURCE_SINK | 0x70;
const BIO_CTRL_GET_CLOSE: c_int = 8;
const BIO_CTRL_SET_CLOSE: c_int = 9;
const BIO_CTRL_FLUSH: c_int = 11;
const BIO_CTRL_DUP: c_int = 12;
const BIO_NOCLOSE: c_int = 0;
const BIO_FLAGS_READ: c_int = 0x1;
const BIO_FLAGS_WRITE: c_int = 0x2;
const BIO_FLAGS_RWS: c_int = 0x7;
const BIO_FLAGS_SHOULD_RETRY: c_int = 0x8;

enum SslMethod {}
enum SslCtx {}
enum Ssl {}
enum BioMethod {}
enum Bio {}
enum X509 {}
enum X509VerifyParam {}

type BioWriteFn = unsafe extern "C" fn(*mut Bio, *const c_char, c_int) -> c_int;
type BioReadFn = unsafe extern "C" fn(*mut Bio, *mut c_char, c_int) -> c_int;
type BioCtrlFn = unsafe extern "C" fn(*mut Bio, c_int, c_long, *mut c_void) -> c_long;
type VerifyCb = Option<unsafe extern "C" fn(c_int, *mut c_void) -> c_int>;

struct OpenSslApi {
    tls_client_method: unsafe extern "C" fn() -> *const SslMethod,
    ssl_ctx_new: unsafe extern "C" fn(*const SslMethod) -> *mut SslCtx,
    ssl_ctx_free: unsafe extern "C" fn(*mut SslCtx),
    ssl_ctx_set_default_verify_paths: unsafe extern "C" fn(*mut SslCtx) -> c_int,
    ssl_ctx_set_verify: unsafe extern "C" fn(*mut SslCtx, c_int, VerifyCb),
    ssl_ctx_ctrl: unsafe extern "C" fn(*mut SslCtx, c_int, c_long, *mut c_void) -> c_long,
    ssl_new: unsafe extern "C" fn(*mut SslCtx) -> *mut Ssl,
    ssl_free: unsafe extern "C" fn(*mut Ssl),
    ssl_set_bio: unsafe extern "C" fn(*mut Ssl, *mut Bio, *mut Bio),
    ssl_set1_host: unsafe extern "C" fn(*mut Ssl, *const c_char) -> c_int,
    ssl_ctrl: unsafe extern "C" fn(*mut Ssl, c_int, c_long, *mut c_void) -> c_long,
    ssl_connect: unsafe extern "C" fn(*mut Ssl) -> c_int,
    ssl_read: unsafe extern "C" fn(*mut Ssl, *mut c_void, c_int) -> c_int,
    ssl_write: unsafe extern "C" fn(*mut Ssl, *const c_void, c_int) -> c_int,
    ssl_get_error: unsafe extern "C" fn(*const Ssl, c_int) -> c_int,
    ssl_get_peer_certificate: unsafe extern "C" fn(*const Ssl) -> *mut X509,
    x509_free: unsafe extern "C" fn(*mut X509),
    ssl_get_verify_result: unsafe extern "C" fn(*const Ssl) -> c_long,
    ssl_get0_param: unsafe extern "C" fn(*mut Ssl) -> *mut X509VerifyParam,
    x509_verify_param_set_hostflags: unsafe extern "C" fn(*mut X509VerifyParam, c_uint),
    x509_verify_param_set1_ip_asc:
        unsafe extern "C" fn(*mut X509VerifyParam, *const c_char) -> c_int,
    bio_meth_new: unsafe extern "C" fn(c_int, *const c_char) -> *mut BioMethod,
    bio_meth_free: unsafe extern "C" fn(*mut BioMethod),
    bio_meth_set_write: unsafe extern "C" fn(*mut BioMethod, BioWriteFn) -> c_int,
    bio_meth_set_read: unsafe extern "C" fn(*mut BioMethod, BioReadFn) -> c_int,
    bio_meth_set_ctrl: unsafe extern "C" fn(*mut BioMethod, BioCtrlFn) -> c_int,
    bio_new: unsafe extern "C" fn(*const BioMethod) -> *mut Bio,
    bio_set_data: unsafe extern "C" fn(*mut Bio, *mut c_void),
    bio_get_data: unsafe extern "C" fn(*mut Bio) -> *mut c_void,
    bio_set_init: unsafe extern "C" fn(*mut Bio, c_int),
    bio_set_shutdown: unsafe extern "C" fn(*mut Bio, c_int),
    bio_get_shutdown: unsafe extern "C" fn(*mut Bio) -> c_int,
    bio_clear_flags: unsafe extern "C" fn(*mut Bio, c_int),
    bio_set_flags: unsafe extern "C" fn(*mut Bio, c_int),
    err_get_error: unsafe extern "C" fn() -> c_ulong,
    err_error_string_n: unsafe extern "C" fn(c_ulong, *mut c_char, usize),
}

struct OpenSslClient {
    api: OpenSslApi,
    ctx: *mut SslCtx,
    bio_method: *mut BioMethod,
}

// SAFETY: `SSL_CTX` and `BIO_METHOD` are configured once before publication in `OnceLock` and are
// immutable thereafter; OpenSSL 1.1+ and 3.x permit concurrent shared `SSL_new`/`BIO_new` calls.
unsafe impl Send for OpenSslClient {}
// SAFETY: See `Send` invariant above.
unsafe impl Sync for OpenSslClient {}

static CLIENT: OnceLock<Result<OpenSslClient, String>> = OnceLock::new();

/// Loads symbol `name` from `primary` (falling back to `secondary` when non-null).
///
/// # Safety
/// Handles must be live handles from `libc::dlopen` (or null for `secondary`), and `T` must be a
/// `Copy` function pointer matching the exported C ABI signature.
unsafe fn load_sym<T: Copy>(
    primary: *mut c_void,
    secondary: *mut c_void,
    name: &CStr,
) -> Option<T> {
    // SAFETY: Caller guarantees `primary` is a valid `dlopen` handle and `name` is NUL-terminated.
    let mut ptr = unsafe { libc::dlsym(primary, name.as_ptr()) };
    if ptr.is_null() && !secondary.is_null() {
        // SAFETY: Caller guarantees non-null `secondary` is a valid `dlopen` handle.
        ptr = unsafe { libc::dlsym(secondary, name.as_ptr()) };
    }
    if ptr.is_null() {
        return None;
    }
    // SAFETY: POSIX `dlsym` returns a function pointer encoded as `*mut c_void` and `T` matches.
    Some(unsafe { transmute_copy::<*mut c_void, T>(&ptr) })
}

unsafe fn load_api(ssl: *mut c_void, crypto: *mut c_void) -> Result<OpenSslApi, &'static str> {
    macro_rules! sym {
        ($name:literal) => {
            // SAFETY: Every signature matches the OpenSSL 1.1/3.x public C ABI.
            unsafe { load_sym(ssl, crypto, $name) }.ok_or("missing OpenSSL symbol")?
        };
    }
    // OpenSSL 3.0+ renamed `SSL_get_peer_certificate` to `SSL_get1_peer_certificate`; both return
    // an owned `X509*` released via `X509_free`.
    // SAFETY: Both symbols match the C ABI signature `X509 *(*)(const SSL *)`.
    let ssl_get_peer_certificate = unsafe { load_sym(ssl, crypto, c"SSL_get1_peer_certificate") }
        .or_else(|| {
            // SAFETY: OpenSSL 1.1.1 fallback sharing the same C ABI signature.
            unsafe { load_sym(ssl, crypto, c"SSL_get_peer_certificate") }
        })
        .ok_or("missing OpenSSL peer certificate symbol")?;
    Ok(OpenSslApi {
        tls_client_method: sym!(c"TLS_client_method"),
        ssl_ctx_new: sym!(c"SSL_CTX_new"),
        ssl_ctx_free: sym!(c"SSL_CTX_free"),
        ssl_ctx_set_default_verify_paths: sym!(c"SSL_CTX_set_default_verify_paths"),
        ssl_ctx_set_verify: sym!(c"SSL_CTX_set_verify"),
        ssl_ctx_ctrl: sym!(c"SSL_CTX_ctrl"),
        ssl_new: sym!(c"SSL_new"),
        ssl_free: sym!(c"SSL_free"),
        ssl_set_bio: sym!(c"SSL_set_bio"),
        ssl_set1_host: sym!(c"SSL_set1_host"),
        ssl_ctrl: sym!(c"SSL_ctrl"),
        ssl_connect: sym!(c"SSL_connect"),
        ssl_read: sym!(c"SSL_read"),
        ssl_write: sym!(c"SSL_write"),
        ssl_get_error: sym!(c"SSL_get_error"),
        ssl_get_peer_certificate,
        x509_free: sym!(c"X509_free"),
        ssl_get_verify_result: sym!(c"SSL_get_verify_result"),
        ssl_get0_param: sym!(c"SSL_get0_param"),
        x509_verify_param_set_hostflags: sym!(c"X509_VERIFY_PARAM_set_hostflags"),
        x509_verify_param_set1_ip_asc: sym!(c"X509_VERIFY_PARAM_set1_ip_asc"),
        bio_meth_new: sym!(c"BIO_meth_new"),
        bio_meth_free: sym!(c"BIO_meth_free"),
        bio_meth_set_write: sym!(c"BIO_meth_set_write"),
        bio_meth_set_read: sym!(c"BIO_meth_set_read"),
        bio_meth_set_ctrl: sym!(c"BIO_meth_set_ctrl"),
        bio_new: sym!(c"BIO_new"),
        bio_set_data: sym!(c"BIO_set_data"),
        bio_get_data: sym!(c"BIO_get_data"),
        bio_set_init: sym!(c"BIO_set_init"),
        bio_set_shutdown: sym!(c"BIO_set_shutdown"),
        bio_get_shutdown: sym!(c"BIO_get_shutdown"),
        bio_clear_flags: sym!(c"BIO_clear_flags"),
        bio_set_flags: sym!(c"BIO_set_flags"),
        err_get_error: sym!(c"ERR_get_error"),
        err_error_string_n: sym!(c"ERR_error_string_n"),
    })
}

fn try_init_pair(ssl_name: &CStr, crypto_name: &CStr) -> Result<OpenSslClient, String> {
    let flags = libc::RTLD_LAZY | libc::RTLD_LOCAL;
    // SAFETY: `ssl_name` is a static NUL-terminated string.
    let ssl_handle = unsafe { libc::dlopen(ssl_name.as_ptr(), flags) };
    if ssl_handle.is_null() {
        return Err(format!("could not dlopen {}", ssl_name.to_string_lossy()));
    }
    // SAFETY: `crypto_name` is a static NUL-terminated string; may be null if absent.
    let crypto_handle = unsafe { libc::dlopen(crypto_name.as_ptr(), flags) };
    let close_handles = || {
        if !crypto_handle.is_null() {
            // SAFETY: Opened above and never retained on error.
            unsafe { libc::dlclose(crypto_handle) };
        }
        // SAFETY: Opened above and never retained on error.
        unsafe { libc::dlclose(ssl_handle) };
    };

    // SAFETY: `ssl_handle` is valid and `crypto_handle` is valid or null.
    let api = match unsafe { load_api(ssl_handle, crypto_handle) } {
        Ok(api) => api,
        Err(msg) => {
            close_handles();
            return Err(format!("{}: {msg}", ssl_name.to_string_lossy()));
        }
    };

    // SAFETY: `tls_client_method` returns a static `SSL_METHOD*` for `SSL_CTX_new`.
    let ctx = unsafe { (api.ssl_ctx_new)((api.tls_client_method)()) };
    if ctx.is_null() {
        close_handles();
        return Err("SSL_CTX_new failed".to_owned());
    }
    // SAFETY: `ctx` is newly created and exclusively owned here.
    let configured = unsafe {
        (api.ssl_ctx_set_verify)(ctx, SSL_VERIFY_PEER, None);
        let paths_ok = (api.ssl_ctx_set_default_verify_paths)(ctx) == 1;
        let proto_ok = (api.ssl_ctx_ctrl)(
            ctx,
            SSL_CTRL_SET_MIN_PROTO_VERSION,
            TLS1_2_VERSION,
            ptr::null_mut(),
        ) == 1;
        let _mode = (api.ssl_ctx_ctrl)(ctx, SSL_CTRL_MODE, SSL_MODE_AUTO_RETRY, ptr::null_mut());
        paths_ok && proto_ok
    };
    if !configured {
        let msg = drain_openssl_errors(&api);
        // SAFETY: `ctx` is exclusively owned here and being discarded.
        unsafe { (api.ssl_ctx_free)(ctx) };
        close_handles();
        return Err(format!("failed to configure OpenSSL context: {msg}"));
    }

    // SAFETY: Static NUL-terminated BIO method name; callbacks have matching C ABI.
    let bio_method = unsafe { (api.bio_meth_new)(BIO_TYPE_RUNE, c"rune-update-tls".as_ptr()) };
    let bio_ok = !bio_method.is_null()
        // SAFETY: `bio_method` is non-null and exclusively owned here.
        && unsafe {
            (api.bio_meth_set_write)(bio_method, bio_write) == 1
                && (api.bio_meth_set_read)(bio_method, bio_read) == 1
                && (api.bio_meth_set_ctrl)(bio_method, bio_ctrl) == 1
        };
    if !bio_ok {
        if !bio_method.is_null() {
            // SAFETY: `bio_method` is non-null and being discarded.
            unsafe { (api.bio_meth_free)(bio_method) };
        }
        // SAFETY: `ctx` is exclusively owned here and being discarded.
        unsafe { (api.ssl_ctx_free)(ctx) };
        close_handles();
        return Err("failed to initialize OpenSSL custom BIO method".to_owned());
    }

    // Intentionally leak `ssl_handle`/`crypto_handle` for the process lifetime because `CLIENT`
    // retains function pointers, `ctx`, and `bio_method` until process exit.
    Ok(OpenSslClient {
        api,
        ctx,
        bio_method,
    })
}

fn client() -> rune_http::Result<&'static OpenSslClient> {
    let entry = CLIENT.get_or_init(|| {
        const PAIRS: &[(&CStr, &CStr)] = &[
            (c"libssl.so.3", c"libcrypto.so.3"),
            (c"libssl.so.1.1", c"libcrypto.so.1.1"),
            (c"libssl.so", c"libcrypto.so"),
        ];
        let mut last = String::new();
        for &(ssl, crypto) in PAIRS {
            match try_init_pair(ssl, crypto) {
                Ok(c) => return Ok(c),
                Err(e) => last = e,
            }
        }
        Err(format!("system OpenSSL unavailable ({last})"))
    });
    match entry {
        Ok(c) => Ok(c),
        Err(msg) => Err(tls_error(msg.clone())),
    }
}

struct BioState {
    sock: Box<dyn IoStream>,
    last_err: Option<io::Error>,
}

fn clear_openssl_errors(api: &OpenSslApi) {
    // SAFETY: `ERR_get_error` operates on OpenSSL's thread-local error queue.
    while unsafe { (api.err_get_error)() } != 0 {}
}

fn drain_openssl_errors(api: &OpenSslApi) -> String {
    let mut parts = Vec::new();
    let mut buf = [0u8; 256];
    loop {
        // SAFETY: `ERR_get_error` pops from the thread-local error queue.
        let code = unsafe { (api.err_get_error)() };
        if code == 0 {
            break;
        }
        // SAFETY: `buf` is a writable 256-byte buffer; OpenSSL always NUL-terminates it.
        unsafe { (api.err_error_string_n)(code, buf.as_mut_ptr().cast::<c_char>(), buf.len()) };
        let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        parts.push(String::from_utf8_lossy(&buf[..len]).into_owned());
    }
    if parts.is_empty() {
        "unknown OpenSSL error".to_owned()
    } else {
        parts.join("; ")
    }
}

unsafe extern "C" fn bio_read(bio: *mut Bio, out: *mut c_char, len: c_int) -> c_int {
    let Some(Ok(client)) = CLIENT.get() else {
        return -1;
    };
    let api = &client.api;
    if bio.is_null() || out.is_null() || len <= 0 {
        return 0;
    }
    // SAFETY: `bio` was created by `handshake` and points to a valid `BioState` exclusively
    // borrowed for the duration of the enclosing `SSL_*` call on `&mut NativeStream`.
    let data = unsafe { (api.bio_get_data)(bio) }.cast::<BioState>();
    if data.is_null() {
        return -1;
    }
    // SAFETY: `bio` is valid for this callback.
    unsafe { (api.bio_clear_flags)(bio, BIO_FLAGS_RWS | BIO_FLAGS_SHOULD_RETRY) };
    // SAFETY: `data` points to an initialized `BioState` with unique access during `SSL_*`.
    let state = unsafe { &mut *data };
    let cap = len as usize;
    let dst = out.cast::<u8>();
    // SAFETY: OpenSSL supplies `out` writable for `cap` bytes (`len > 0` guarantees
    // `cap <= isize::MAX as usize`); zero-initializing `dst` before forming `&mut [u8]`
    // satisfies Rust's `u8` validity invariant even when OpenSSL passes an uninitialized
    // output buffer (matching `macos.rs::read_func`).
    let buf = unsafe {
        ptr::write_bytes(dst, 0, cap);
        slice::from_raw_parts_mut(dst, cap)
    };
    let res = catch_unwind(AssertUnwindSafe(|| {
        loop {
            match state.sock.read(buf) {
                Ok(n) => break Ok(n),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => break Err(e),
            }
        }
    }));
    match res {
        Ok(Ok(n)) if n <= cap => n as c_int,
        Ok(Ok(_)) => {
            state.last_err = Some(io::Error::new(
                io::ErrorKind::InvalidData,
                "TLS transport read exceeded buffer length",
            ));
            -1
        }
        Ok(Err(e)) if e.kind() == io::ErrorKind::WouldBlock => {
            // SAFETY: `bio` is valid for this callback.
            unsafe { (api.bio_set_flags)(bio, BIO_FLAGS_READ | BIO_FLAGS_SHOULD_RETRY) };
            -1
        }
        Ok(Err(e)) => {
            state.last_err = Some(e);
            -1
        }
        Err(_) => {
            state.last_err = Some(io::Error::other("TLS read callback panicked"));
            -1
        }
    }
}

unsafe extern "C" fn bio_write(bio: *mut Bio, input: *const c_char, len: c_int) -> c_int {
    let Some(Ok(client)) = CLIENT.get() else {
        return -1;
    };
    let api = &client.api;
    if bio.is_null() || input.is_null() || len <= 0 {
        return 0;
    }
    // SAFETY: `bio` points to `BioState` owned by `NativeStream` with unique access during `SSL_*`.
    let data = unsafe { (api.bio_get_data)(bio) }.cast::<BioState>();
    if data.is_null() {
        return -1;
    }
    // SAFETY: `bio` is valid for this callback.
    unsafe { (api.bio_clear_flags)(bio, BIO_FLAGS_RWS | BIO_FLAGS_SHOULD_RETRY) };
    // SAFETY: `data` points to an initialized `BioState` with unique access during `SSL_*`.
    let state = unsafe { &mut *data };
    let cap = len as usize;
    // SAFETY: OpenSSL supplies `input` readable and initialized for `cap` bytes (`len > 0`).
    let buf = unsafe { slice::from_raw_parts(input.cast::<u8>(), cap) };
    let res = catch_unwind(AssertUnwindSafe(|| {
        loop {
            match state.sock.write(buf) {
                Ok(n) => break Ok(n),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => break Err(e),
            }
        }
    }));
    match res {
        Ok(Ok(n)) if n <= cap => n as c_int,
        Ok(Ok(_)) => {
            state.last_err = Some(io::Error::new(
                io::ErrorKind::InvalidData,
                "TLS transport write exceeded buffer length",
            ));
            -1
        }
        Ok(Err(e)) if e.kind() == io::ErrorKind::WouldBlock => {
            // SAFETY: `bio` is valid for this callback.
            unsafe { (api.bio_set_flags)(bio, BIO_FLAGS_WRITE | BIO_FLAGS_SHOULD_RETRY) };
            -1
        }
        Ok(Err(e)) => {
            state.last_err = Some(e);
            -1
        }
        Err(_) => {
            state.last_err = Some(io::Error::other("TLS write callback panicked"));
            -1
        }
    }
}

unsafe extern "C" fn bio_ctrl(bio: *mut Bio, cmd: c_int, num: c_long, _ptr: *mut c_void) -> c_long {
    let Some(Ok(client)) = CLIENT.get() else {
        return 0;
    };
    let api = &client.api;
    if bio.is_null() {
        return 0;
    }
    match cmd {
        BIO_CTRL_FLUSH => {
            // SAFETY: `bio` is valid and points to `BioState` owned by `NativeStream`.
            let data = unsafe { (api.bio_get_data)(bio) }.cast::<BioState>();
            if data.is_null() {
                return 0;
            }
            // SAFETY: Unique access during `SSL_*`.
            let state = unsafe { &mut *data };
            match catch_unwind(AssertUnwindSafe(|| state.sock.flush())) {
                Ok(Ok(())) => 1,
                Ok(Err(e)) => {
                    state.last_err = Some(e);
                    0
                }
                Err(_) => {
                    state.last_err = Some(io::Error::other("TLS flush callback panicked"));
                    0
                }
            }
        }
        BIO_CTRL_DUP => 1,
        // SAFETY: `bio` is valid for this callback.
        BIO_CTRL_GET_CLOSE => unsafe { (api.bio_get_shutdown)(bio) as c_long },
        BIO_CTRL_SET_CLOSE => {
            // SAFETY: `bio` is valid for this callback.
            unsafe { (api.bio_set_shutdown)(bio, num as c_int) };
            1
        }
        _ => 0,
    }
}

pub(super) struct NativeStream {
    api: &'static OpenSslApi,
    ssl: *mut Ssl,
    /// Owned heap allocation freed *after* `SSL_free` in `Drop` (`BIO_NOCLOSE`).
    state: *mut BioState,
}

// SAFETY: `SSL*` has no thread affinity when not accessed concurrently, `Box<dyn IoStream>` is
// `Send`, and `NativeStream` only touches `ssl`/`state` through `&mut self`.
unsafe impl Send for NativeStream {}
// SAFETY: `NativeStream` exposes no interior mutability or `&self` access to `ssl` or `state`;
// every operation requires exclusive `&mut self`, matching `SyncWrapper` semantics.
unsafe impl Sync for NativeStream {}

impl Drop for NativeStream {
    fn drop(&mut self) {
        // SAFETY: `SSL_free` releases `ssl` and its owned `BIO` before `state` is reclaimed.
        unsafe { (self.api.ssl_free)(self.ssl) };
        // SAFETY: `state` came from `Box::into_raw` and is no longer referenced after `SSL_free`.
        unsafe { drop(Box::from_raw(self.state)) };
    }
}

pub(super) fn handshake(host: &str, sock: Box<dyn IoStream>) -> rune_http::Result<NativeStream> {
    let client = client()?;
    let api = &client.api;
    let c_host = CString::new(host).map_err(|_| tls_error("TLS host contains NUL byte"))?;

    clear_openssl_errors(api);
    // SAFETY: `client.ctx` is a valid shared `SSL_CTX`.
    let ssl = unsafe { (api.ssl_new)(client.ctx) };
    if ssl.is_null() {
        return Err(tls_error(format!(
            "SSL_new failed: {}",
            drain_openssl_errors(api)
        )));
    }
    // SAFETY: `client.bio_method` is a valid shared `BIO_METHOD`.
    let bio = unsafe { (api.bio_new)(client.bio_method) };
    if bio.is_null() {
        let msg = drain_openssl_errors(api);
        // SAFETY: `ssl` is newly allocated and not yet wrapped in `NativeStream`.
        unsafe { (api.ssl_free)(ssl) };
        return Err(tls_error(format!("BIO_new failed: {msg}")));
    }

    let state = Box::into_raw(Box::new(BioState {
        sock,
        last_err: None,
    }));
    // SAFETY: `bio` and `ssl` are freshly allocated; `SSL_set_bio` takes ownership of `bio` (one
    // reference when `rbio == wbio`), and `NativeStream::drop` frees `ssl` before `state`.
    unsafe {
        (api.bio_set_data)(bio, state.cast::<c_void>());
        (api.bio_set_shutdown)(bio, BIO_NOCLOSE);
        (api.bio_set_init)(bio, 1);
        (api.ssl_set_bio)(ssl, bio, bio);
    }
    let mut stream = NativeStream { api, ssl, state };

    // Configure strict peer identity verification (and SNI for DNS names only, per RFC 6066).
    let identity_ok = if is_ip_literal(host) {
        // SAFETY: `ssl` is valid and `c_host` is NUL-terminated.
        unsafe {
            let param = (api.ssl_get0_param)(ssl);
            !param.is_null() && (api.x509_verify_param_set1_ip_asc)(param, c_host.as_ptr()) == 1
        }
    } else {
        // SAFETY: `ssl` is valid and `c_host` is NUL-terminated; `SSL_ctrl` copies the SNI string.
        unsafe {
            let param = (api.ssl_get0_param)(ssl);
            if param.is_null() {
                false
            } else {
                (api.x509_verify_param_set_hostflags)(param, X509_CHECK_FLAG_NO_PARTIAL_WILDCARDS);
                (api.ssl_set1_host)(ssl, c_host.as_ptr()) == 1
                    && (api.ssl_ctrl)(
                        ssl,
                        SSL_CTRL_SET_TLSEXT_HOSTNAME,
                        TLSEXT_NAMETYPE_HOST_NAME,
                        c_host.as_ptr().cast_mut().cast::<c_void>(),
                    ) == 1
            }
        }
    };
    if !identity_ok {
        return Err(tls_error(format!(
            "failed to configure TLS hostname verification: {}",
            drain_openssl_errors(api)
        )));
    }

    // SAFETY: `stream` uniquely owns `ssl` and `state`; callbacks run synchronously on this thread.
    let rc = unsafe { (api.ssl_connect)(stream.ssl) };
    if rc == 1 {
        // Reject handshakes without a peer certificate even if `SSL_get_verify_result` reports
        // `X509_V_OK` (defense-in-depth against anonymous ciphersuites).
        // SAFETY: `stream.ssl` completed the handshake; returns an owned `X509*` or null.
        let peer_cert = unsafe { (api.ssl_get_peer_certificate)(stream.ssl) };
        if peer_cert.is_null() {
            return Err(tls_error("TLS server did not present a peer certificate"));
        }
        // SAFETY: `peer_cert` is non-null and owned by this call.
        unsafe { (api.x509_free)(peer_cert) };
        // SAFETY: `stream.ssl` completed the handshake.
        let verify = unsafe { (api.ssl_get_verify_result)(stream.ssl) };
        if verify != X509_V_OK {
            return Err(tls_error(format!(
                "TLS certificate verification failed (code {verify})"
            )));
        }
        return Ok(stream);
    }
    Err(io_to_http_error(stream.finish_io_error(rc, "TLS handshake failed")))
}

impl NativeStream {
    fn finish_io_error(&mut self, rc: c_int, context: &str) -> io::Error {
        // SAFETY: No `SSL_*` call is active while `&mut self` is held.
        let captured = unsafe { (&mut *self.state).last_err.take() };
        // SAFETY: `self.ssl` is valid.
        let code = unsafe { (self.api.ssl_get_error)(self.ssl, rc) };
        let detail = drain_openssl_errors(self.api);
        if let Some(io_err) = captured {
            return io_err;
        }
        if code == SSL_ERROR_WANT_READ || code == SSL_ERROR_WANT_WRITE {
            return io::Error::new(io::ErrorKind::WouldBlock, format!("{context}: would block"));
        }
        if code == SSL_ERROR_SYSCALL && rc == 0 {
            return io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("{context}: unexpected EOF"),
            );
        }
        io::Error::other(TlsError(format!("{context} (ssl_err={code}): {detail}")))
    }
}

impl Read for NativeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        clear_openssl_errors(self.api);
        let len = buf.len().min(c_int::MAX as usize) as c_int;
        // SAFETY: `self.ssl` is valid and `buf` is writable for `len` bytes.
        let rc = unsafe { (self.api.ssl_read)(self.ssl, buf.as_mut_ptr().cast::<c_void>(), len) };
        if rc > 0 {
            return Ok(rc as usize);
        }
        // SAFETY: `self.ssl` is valid.
        let code = unsafe { (self.api.ssl_get_error)(self.ssl, rc) };
        if code == SSL_ERROR_ZERO_RETURN {
            clear_openssl_errors(self.api);
            return Ok(0);
        }
        Err(self.finish_io_error(rc, "TLS read failed"))
    }
}

impl Write for NativeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        clear_openssl_errors(self.api);
        let len = buf.len().min(c_int::MAX as usize) as c_int;
        // SAFETY: `self.ssl` is valid and `buf` is readable for `len` bytes.
        let rc = unsafe { (self.api.ssl_write)(self.ssl, buf.as_ptr().cast::<c_void>(), len) };
        if rc > 0 {
            Ok(rc as usize)
        } else {
            Err(self.finish_io_error(rc, "TLS write failed"))
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        // SAFETY: No `SSL_*` call is active while `&mut self` is held.
        unsafe { (&mut *self.state).sock.flush() }
    }
}

impl IoStream for NativeStream {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        // SAFETY: No `SSL_*` call is active while `&mut self` is held.
        unsafe { (&mut *self.state).sock.set_read_timeout(timeout) }
    }

    fn set_write_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        // SAFETY: No `SSL_*` call is active while `&mut self` is held.
        unsafe { (&mut *self.state).sock.set_write_timeout(timeout) }
    }
}

#[cfg(test)]
#[path = "unix_tests.rs"]
mod tests;
