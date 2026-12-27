//! Windows Schannel (SSPI) TLS 1.2/1.3 stream wrapper for [`super::NativeTlsConnector`].
//!
//! Calls `secur32.dll` directly for credentials, handshake, record framing, and `close_notify`
//! shutdown, plus `crypt32.dll` for explicit SSL certificate-chain and server-name validation
//! (including IP SAN checks when SNI is omitted for IP literals per RFC 6066 §3).

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::io::{self, ErrorKind, Read, Write};
use std::time::Duration;
use std::{mem, ptr, slice};

use rune_http::IoStream;

use self::ffi::*;
use super::{is_ip_literal, map_io_or_tls, map_stream_io_err, tls_error};

/// Cap on buffered ciphertext between SSPI calls (1 MiB) against unbounded incomplete records.
const MAX_ENC_IN: usize = 1024 * 1024;
/// Cap on consecutive `SEC_I_RENEGOTIATE` transitions per `Read::read` (e.g. TLS 1.3 tickets).
const MAX_RENEG_PER_READ: u8 = 8;

/// Direct Win32 SSPI (`secur32`) and CryptoAPI (`crypt32`) ABI declarations.
#[rustfmt::skip]
#[allow(dead_code)]
mod ffi {
    use std::{ffi::c_void, ptr};

    // `SCH_CRED_NO_DEFAULT_CREDS | SCH_CRED_AUTO_CRED_VALIDATION | SCH_USE_STRONG_CRYPTO`.
    // Never sets `SCH_CRED_MANUAL_CRED_VALIDATION`, `SCH_CRED_NO_SERVERNAME_CHECK`, or
    // `SCH_CRED_IGNORE_*`. `SCH_CRED_REVOCATION_CHECK_CHAIN` is omitted because enabling it
    // without `SCH_CRED_IGNORE_NO_REVOCATION_CHECK` rejects trusted self-signed roots lacking
    // CRL/OCSP URLs; cached non-root revocation is enforced via `crypt32` in `verify_peer_cert`.
    pub const CRED_FLAGS: u32 = 0x10 | 0x20 | 0x0040_0000;
    pub const TLS1_2_CLIENT: u32 = 0x0800; pub const TLS1_3_CLIENT: u32 = 0x2000;
    // `REPLAY | SEQUENCE | CONFIDENTIALITY | USE_SUPPLIED_CREDS | ALLOCATE_MEMORY | STREAM |
    // INTEGRITY` (excludes `ISC_REQ_MANUAL_CRED_VALIDATION`).
    pub const INIT_REQ: u32 = 0x04 | 0x08 | 0x10 | 0x80 | 0x100 | 0x8000 | 0x1_0000;
    pub const SECBUFFER_DATA: u32 = 1; pub const SECBUFFER_TOKEN: u32 = 2;
    pub const SECBUFFER_MISSING: u32 = 4; pub const SECBUFFER_EXTRA: u32 = 5;
    pub const SECBUFFER_TRAILER: u32 = 6; pub const SECBUFFER_HEADER: u32 = 7;
    pub const SECBUFFER_ALERT: u32 = 17; pub const SEC_E_OK: i32 = 0;
    pub const SEC_I_CONTINUE: i32 = 0x0009_0312;     // SEC_I_CONTINUE_NEEDED
    pub const SEC_I_EXPIRED: i32 = 0x0009_0317;      // SEC_I_CONTEXT_EXPIRED
    pub const SEC_I_INCOMP_CREDS: i32 = 0x0009_0320; // SEC_I_INCOMPLETE_CREDENTIALS
    pub const SEC_I_RENEGOTIATE: i32 = 0x0009_0321;
    const fn hr(v: u32) -> i32 { v as i32 }
    pub const SEC_E_UNSUP: i32 = hr(0x8009_0302); pub const SEC_E_INT: i32 = hr(0x8009_0304);
    pub const SEC_E_UNK: i32 = hr(0x8009_030D); pub const SEC_E_EXPIRED: i32 = hr(0x8009_0317);
    pub const SEC_E_INCOMP: i32 = hr(0x8009_0318);
    // `CACHE_END_CERT | REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT | REVOCATION_CHECK_CACHE_ONLY`.
    pub const CERT_CHAIN_FLAGS: u32 = 0x1 | 0x4000_0000 | 0x8000_0000;
    pub const CERT_CHAIN_POLICY_SSL: *const u8 = ptr::without_provenance(4);
    pub const UNISP_NAME: &str = "Microsoft Unified Security Protocol Provider";
    pub const SERVER_OIDS: [*const u8; 3] = [ // ServerAuth, MS SGC, Netscape SGC
        b"1.3.6.1.5.5.7.3.1\0".as_ptr(), b"1.3.6.1.4.1.311.10.3.3\0".as_ptr(),
        b"2.16.840.1.113730.4.1\0".as_ptr(),
    ];
    pub const fn empty(kind: u32) -> SecBuffer { SecBuffer { cb: 0, kind, pv: ptr::null_mut() } }
    pub fn desc(b: &mut [SecBuffer]) -> SecBufferDesc {
        SecBufferDesc { version: 0, count: b.len() as u32, bufs: b.as_mut_ptr() }
    }
    pub unsafe fn isc(
        cr: *mut SecHandle, cx: *mut SecHandle, t: *const u16, i: *mut SecBufferDesc,
        nc: *mut SecHandle, o: *mut SecBufferDesc, a: *mut u32) -> i32 {
        // SAFETY: Caller upholds `InitializeSecurityContextW` handle and pointer preconditions.
        unsafe {
            InitializeSecurityContextW(cr, cx, t, INIT_REQ, 0, 0, i, 0, nc, o, a, ptr::null_mut())
        }
    }
    pub unsafe fn acq(pkg: *const u16, auth: *const c_void, h: *mut SecHandle) -> i32 {
        let n = ptr::null();
        // SAFETY: Caller supplies NUL-terminated `pkg`, valid cred struct `auth`, and out `h`.
        unsafe { AcquireCredentialsHandleW(ptr::null(), pkg, 2, n, auth, n, n, h, ptr::null_mut()) }
    }
    pub unsafe fn get_chain(
        cert: *const CertContext, para: *mut CertChainPara, out: *mut *const CertChainContext,
    ) -> i32 {
        let n = ptr::null_mut();
        // SAFETY: Caller passes a valid non-null `cert` pointing to a live `CERT_CONTEXT`.
        let st = unsafe { (*cert).h_cert_store };
        // SAFETY: Caller keeps `cert`, `st`, `para`, and `out` live for the call.
        unsafe { CertGetCertificateChain(n, cert, n, st, para, CERT_CHAIN_FLAGS, n, out) }
    }
    pub enum CertChainContext {}
    #[repr(C)] #[derive(Clone, Copy, Default)]
    pub struct SecHandle { pub lower: usize, pub upper: usize }
    #[repr(C)] #[derive(Clone, Copy)]
    pub struct SecBuffer { pub cb: u32, pub kind: u32, pub pv: *mut c_void }
    #[repr(C)] pub struct SecBufferDesc {
        pub version: u32, pub count: u32, pub bufs: *mut SecBuffer,
    }
    #[repr(C)] #[derive(Clone, Copy, Default)]
    pub struct StreamSizes {
        pub header: u32, pub trailer: u32, pub max_msg: u32, pub count: u32, pub block: u32,
    }
    #[repr(C)]
    pub struct SchannelCred {
        pub version: u32, pub creds: u32, pub pa_cred: *mut *const CertContext,
        pub root_store: *mut c_void, pub mappers: u32, pub aph_mappers: *mut *mut c_void,
        pub supported_algs: u32, pub palg: *mut u32, pub enabled_protocols: u32,
        pub min_str: u32, pub max_str: u32, pub lifespan: u32, pub flags: u32, pub format: u32,
    }
    #[repr(C)]
    pub struct SchCredentials {
        pub version: u32, pub format: u32, pub creds: u32,
        pub pa_cred: *mut *const CertContext, pub root_store: *mut c_void, pub mappers: u32,
        pub aph_mappers: *mut *mut c_void, pub lifespan: u32, pub flags: u32,
        pub tls_param_count: u32, pub tls_params: *mut TlsParameters,
    }
    #[repr(C)]
    pub struct TlsParameters {
        pub alpn_count: u32, pub alpn_ids: *mut c_void, pub disabled_protocols: u32,
        pub disabled_crypto_count: u32, pub disabled_crypto: *mut c_void, pub flags: u32,
    }
    #[repr(C)]
    pub struct CertContext {
        pub encoding: u32, pub encoded: *mut u8, pub encoded_len: u32,
        pub cert_info: *mut c_void, pub h_cert_store: *mut c_void,
    }
    #[repr(C)] pub struct CtlUsage { pub count: u32, pub oids: *const *const u8 }
    #[repr(C)] pub struct CertUsageMatch { pub dw_type: u32, pub usage: CtlUsage }
    #[repr(C)] pub struct CertChainPara { pub size: u32, pub usage: CertUsageMatch }
    #[repr(C)] pub struct HttpsPolicyData {
        pub size: u32, pub auth_type: u32, pub checks: u32, pub server_name: *mut u16,
    }
    #[repr(C)] pub struct CertChainPolicyPara {
        pub size: u32, pub flags: u32, pub extra: *mut c_void,
    }
    #[repr(C)] pub struct CertChainPolicyStatus {
        pub size: u32, pub error: u32, pub chain: i32, pub elem: i32, pub extra: *mut c_void,
    }

    #[link(name = "secur32")]
    unsafe extern "system" {
        pub fn AcquireCredentialsHandleW(
            p: *const u16, pkg: *const u16, use_f: u32, logon: *const c_void, auth: *const c_void,
            gk: *const c_void, gka: *const c_void, cred: *mut SecHandle, exp: *mut i64,
        ) -> i32;
        pub fn FreeCredentialsHandle(cred: *mut SecHandle) -> i32;
        pub fn InitializeSecurityContextW(
            cred: *mut SecHandle, ctx: *mut SecHandle, target: *const u16, req: u32, r1: u32,
            drep: u32, input: *mut SecBufferDesc, r2: u32, new_ctx: *mut SecHandle,
            output: *mut SecBufferDesc, attr: *mut u32, exp: *mut i64,
        ) -> i32;
        pub fn DeleteSecurityContext(ctx: *mut SecHandle) -> i32;
        pub fn FreeContextBuffer(buf: *mut c_void) -> i32;
        pub fn QueryContextAttributesW(c: *mut SecHandle, a: u32, o: *mut c_void) -> i32;
        pub fn EncryptMessage(c: *mut SecHandle, q: u32, m: *mut SecBufferDesc, s: u32) -> i32;
        pub fn DecryptMessage(c: *mut SecHandle, m: *mut SecBufferDesc, s: u32, q: *mut u32) -> i32;
        pub fn ApplyControlToken(c: *mut SecHandle, i: *mut SecBufferDesc) -> i32;
    }

    #[link(name = "crypt32")]
    unsafe extern "system" {
        pub fn CertGetCertificateChain(
            eng: *mut c_void, cert: *const CertContext, time: *mut c_void, store: *mut c_void,
            para: *mut CertChainPara, flags: u32, res: *mut c_void,
            chain: *mut *const CertChainContext,
        ) -> i32;
        pub fn CertVerifyCertificateChainPolicy(
            oid: *const u8, chain: *const CertChainContext, para: *mut CertChainPolicyPara,
            status: *mut CertChainPolicyStatus,
        ) -> i32;
        pub fn CertFreeCertificateChain(c: *const CertChainContext);
        pub fn CertFreeCertificateContext(c: *const CertContext) -> i32;
    }
}

struct ContextBuffer(SecBuffer);
impl ContextBuffer {
    fn as_bytes(&self) -> &[u8] {
        if self.0.pv.is_null() || self.0.cb == 0 {
            return &[];
        }
        // SAFETY: SSPI allocated `pv` (`ISC_REQ_ALLOCATE_MEMORY`) with `cb` initialized bytes.
        unsafe { slice::from_raw_parts(self.0.pv.cast::<u8>(), self.0.cb as usize) }
    }
}
impl Drop for ContextBuffer {
    fn drop(&mut self) {
        if !self.0.pv.is_null() {
            // SAFETY: `pv` was allocated by SSPI (`ISC_REQ_ALLOCATE_MEMORY`).
            unsafe { _ = FreeContextBuffer(self.0.pv) };
        }
    }
}
struct CertGuard(*const CertContext);
impl Drop for CertGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` was returned by `QueryContextAttributesW(REMOTE_CERT_CONTEXT)`.
        unsafe { _ = CertFreeCertificateContext(self.0) };
    }
}
struct ChainGuard(*const CertChainContext);
impl Drop for ChainGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` was returned by `CertGetCertificateChain`.
        unsafe { CertFreeCertificateChain(self.0) };
    }
}
struct Credentials(SecHandle);
impl Drop for Credentials {
    fn drop(&mut self) {
        // SAFETY: `self.0` was acquired by `AcquireCredentialsHandleW` and is freed once.
        unsafe { _ = FreeCredentialsHandle(&raw mut self.0) };
    }
}
struct SecurityContext(SecHandle);
impl Drop for SecurityContext {
    fn drop(&mut self) {
        // SAFETY: `self.0` was created by `InitializeSecurityContextW` and is deleted once.
        unsafe { _ = DeleteSecurityContext(&raw mut self.0) };
    }
}

fn other(msg: &'static str) -> io::Error {
    io::Error::other(msg)
}
fn os_err(rc: i32) -> io::Error {
    io::Error::from_raw_os_error(rc)
}
fn io_err(kind: ErrorKind, msg: &'static str) -> io::Error {
    io::Error::new(kind, msg)
}
fn sbuf(kind: u32, b: &mut [u8]) -> io::Result<SecBuffer> {
    let cb = u32::try_from(b.len()).map_err(|_| other("TLS buffer exceeds u32::MAX"))?;
    Ok(SecBuffer {
        cb,
        kind,
        pv: (cb != 0)
            .then_some(b.as_mut_ptr().cast::<c_void>())
            .unwrap_or(ptr::null_mut()),
    })
}
fn missing_len(b: &[SecBuffer]) -> usize {
    b.iter()
        .find(|x| x.kind == SECBUFFER_MISSING)
        .map_or(1, |x| (x.cb as usize).max(1))
}
fn consumed_len(total: usize, bufs: &[SecBuffer]) -> io::Result<usize> {
    match bufs.iter().find(|b| b.kind == SECBUFFER_EXTRA) {
        Some(e) => total
            .checked_sub(e.cb as usize)
            .ok_or_else(|| other("bad EXTRA length")),
        None => Ok(total),
    }
}

fn acquire_credentials() -> io::Result<Credentials> {
    let pkg: Vec<u16> = UNISP_NAME.encode_utf16().chain(Some(0)).collect();
    let call = |auth: *const c_void| -> Result<Credentials, i32> {
        let mut h = SecHandle::default();
        // SAFETY: `pkg` is NUL-terminated UTF-16; `auth` points to a live cred struct.
        let rc = unsafe { acq(pkg.as_ptr(), auth, &raw mut h) };
        if rc == SEC_E_OK {
            Ok(Credentials(h))
        } else {
            Err(rc)
        }
    };
    // SAFETY: All-zero bit patterns are valid for `TLS_PARAMETERS` and `SCH_CREDENTIALS`.
    let (mut tls, mut v5): (TlsParameters, SchCredentials) = unsafe { mem::zeroed() };
    tls.disabled_protocols = !(TLS1_2_CLIENT | TLS1_3_CLIENT);
    (v5.version, v5.flags, v5.tls_param_count, v5.tls_params) = (5, CRED_FLAGS, 1, &raw mut tls);
    call((&raw const v5).cast())
        .or_else(|rc| match rc {
            SEC_E_UNSUP | SEC_E_UNK | SEC_E_INT => {
                // SAFETY: All-zero bit pattern is valid for `SCHANNEL_CRED` (v4, pre-Win10 1809).
                let mut v4: SchannelCred = unsafe { mem::zeroed() };
                (v4.version, v4.enabled_protocols, v4.flags) = (4, TLS1_2_CLIENT, CRED_FLAGS);
                call((&raw const v4).cast())
            }
            _ => Err(rc),
        })
        .map_err(os_err)
}

fn call_isc(
    cred: &mut Credentials,
    ctx: *mut SecHandle,
    target: *const u16,
    input: *mut SecBufferDesc,
    new_ctx: *mut SecHandle,
) -> (i32, ContextBuffer) {
    let (mut out, mut attr) = (
        [empty(SECBUFFER_TOKEN), empty(SECBUFFER_ALERT), empty(0)],
        0u32,
    );
    let mut out_d = desc(&mut out);
    // SAFETY: Callers pass valid SSPI handles, null or NUL-terminated `target`, and live ptrs.
    let rc = unsafe {
        isc(
            &raw mut cred.0,
            ctx,
            target,
            input,
            new_ctx,
            &raw mut out_d,
            &raw mut attr,
        )
    };
    let [tok, _alert, _extra] = out.map(ContextBuffer);
    (rc, tok)
}

fn query_attr<T>(ctx: &mut SecurityContext, attr: u32, mut out: T) -> io::Result<T> {
    // SAFETY: `ctx.0` is valid and `out` matches `attr`'s Win32 ABI layout.
    let rc = unsafe { QueryContextAttributesW(&raw mut ctx.0, attr, (&raw mut out).cast()) };
    if rc == SEC_E_OK {
        Ok(out)
    } else {
        Err(os_err(rc))
    }
}

/// Explicit TLS handshake phase (tuple payload is minimum ciphertext bytes to read before SSPI).
#[derive(Clone, Copy)]
enum HandshakePhase {
    AwaitingServer(usize),
    RetriedAnon(usize),
    CertVerified(usize),
    CertVerifiedAnon(usize),
    AwaitingCertCheck,
    Complete,
}

#[derive(Clone, Copy)]
enum State {
    Handshaking(HandshakePhase),
    /// Active TLS stream: `(stream_sizes, min_bytes_to_read)`.
    Streaming(StreamSizes, usize),
    /// Peer sent authenticated `close_notify` (`SEC_I_CONTEXT_EXPIRED`); reads return `Ok(0)`.
    PeerEof(StreamSizes),
    Closed,
}

/// Rejects transport EOF in `State::Streaming` before Schannel observes `SEC_I_CONTEXT_EXPIRED`.
pub(super) fn on_streaming_eof(enc_in_empty: bool) -> io::Result<usize> {
    Err(super::unauthenticated_eof_error(!enc_in_empty))
}

fn step_phase(phase: HandshakePhase, rc: i32, need: usize) -> Result<HandshakePhase, i32> {
    use HandshakePhase as P;
    match (phase, rc) {
        (P::AwaitingServer(_) | P::RetriedAnon(_), SEC_E_OK) => Ok(P::AwaitingCertCheck),
        (P::CertVerified(_) | P::CertVerifiedAnon(_), SEC_E_OK) => Ok(P::Complete),
        (P::AwaitingServer(_), SEC_I_CONTINUE | SEC_E_INCOMP) => Ok(P::AwaitingServer(need)),
        (P::RetriedAnon(_), SEC_I_CONTINUE | SEC_E_INCOMP) => Ok(P::RetriedAnon(need)),
        (P::CertVerified(_), SEC_I_CONTINUE | SEC_E_INCOMP) => Ok(P::CertVerified(need)),
        (P::CertVerifiedAnon(_), SEC_I_CONTINUE | SEC_E_INCOMP) => Ok(P::CertVerifiedAnon(need)),
        (P::AwaitingServer(_), SEC_I_INCOMP_CREDS) => Ok(P::RetriedAnon(0)),
        (P::CertVerified(_), SEC_I_INCOMP_CREDS) => Ok(P::CertVerifiedAnon(0)),
        (_, err) => Err(err),
    }
}

/// Blocking Windows Schannel TLS stream implementing [`IoStream`].
///
/// Drop order matters: `context` is deleted before `cred` is freed, and `stream` stays open until
/// `Drop::drop` writes a best-effort `close_notify` alert.
pub(super) struct NativeStream {
    context: SecurityContext,
    cred: Credentials,
    stream: Box<dyn IoStream>,
    domain: Vec<u16>,
    use_sni: bool,
    state: State,
    enc_in: Vec<u8>,
    dec_in: Vec<u8>,
    out_buf: Vec<u8>,
}

pub(super) fn handshake(host: &str, sock: Box<dyn IoStream>) -> rune_http::Result<NativeStream> {
    if host.contains('\0') {
        return Err(tls_error("TLS host contains NUL byte"));
    }
    let mut cred = acquire_credentials().map_err(|e| map_io_or_tls(e, "Schannel credentials"))?;
    let domain: Vec<u16> = host.encode_utf16().chain(Some(0)).collect();
    let use_sni = !is_ip_literal(host);
    // RFC 6066 forbids IP literals in SNI; `domain` is still verified against certificate IP SANs.
    let target = use_sni.then_some(domain.as_ptr()).unwrap_or(ptr::null());
    let mut raw_ctx = SecHandle::default();
    let (rc, hello) = call_isc(
        &mut cred,
        ptr::null_mut(),
        target,
        ptr::null_mut(),
        &raw mut raw_ctx,
    );
    if rc != SEC_I_CONTINUE {
        return Err(map_io_or_tls(os_err(rc), "TLS handshake failed"));
    }
    let out_buf = hello.as_bytes().to_vec();
    drop(hello);
    let (enc_in, dec_in) = (Vec::new(), Vec::new());
    let mut stream = NativeStream {
        context: SecurityContext(raw_ctx),
        cred,
        stream: sock,
        domain,
        use_sni,
        state: State::Handshaking(HandshakePhase::AwaitingServer(1)),
        enc_in,
        dec_in,
        out_buf,
    };
    match stream.drive_handshake() {
        Ok(_) => Ok(stream),
        Err(e) if e.kind() == ErrorKind::WouldBlock => {
            Err(tls_error("TLS handshake unexpectedly returned WouldBlock"))
        }
        Err(e) => Err(map_io_or_tls(e, "TLS handshake failed")),
    }
}

impl NativeStream {
    /// Drains `out_buf`; fatal errors (anything except `Interrupted`/`WouldBlock`) clear
    /// `out_buf` and mark the stream `Closed` so a partial record can never be retried.
    fn flush_out(&mut self) -> io::Result<()> {
        while !self.out_buf.is_empty() {
            let err = match self.stream.write(&self.out_buf) {
                Ok(0) => io_err(ErrorKind::WriteZero, "TLS write zero"),
                Ok(n) if n > self.out_buf.len() => io_err(ErrorKind::InvalidData, "over-write"),
                Ok(n) => {
                    self.out_buf.drain(..n);
                    continue;
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => return Err(e),
                Err(e) => e,
            };
            self.out_buf.clear();
            self.state = State::Closed;
            return Err(err);
        }
        Ok(())
    }

    fn read_encrypted(&mut self, min_bytes: usize) -> io::Result<usize> {
        let cap = MAX_ENC_IN.saturating_sub(self.enc_in.len());
        if cap == 0 {
            return Err(other("TLS input buffer exceeded maximum allowed size"));
        }
        let (old, want) = (self.enc_in.len(), min_bytes.clamp(4096, 16 * 1024).min(cap));
        self.enc_in.resize(old + want, 0);
        let res = loop {
            match self.stream.read(&mut self.enc_in[old..]) {
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                r => break r,
            }
        };
        let n = res.and_then(|n| {
            (n <= want)
                .then_some(n)
                .ok_or_else(|| io_err(ErrorKind::InvalidData, "over-read"))
        });
        self.enc_in.truncate(old + n.as_ref().copied().unwrap_or(0));
        n
    }

    fn drive_handshake(&mut self) -> io::Result<StreamSizes> {
        loop {
            let phase = match self.state {
                State::Streaming(sizes, _) | State::PeerEof(sizes) => return Ok(sizes),
                State::Closed => return Err(os_err(SEC_E_EXPIRED)),
                State::Handshaking(phase) => phase,
            };
            let need_read = match phase {
                HandshakePhase::AwaitingCertCheck => {
                    self.verify_peer_cert(true)?;
                    self.state = State::Handshaking(HandshakePhase::Complete);
                    continue;
                }
                HandshakePhase::AwaitingServer(n) if self.verify_peer_cert(false)? => {
                    self.state = State::Handshaking(HandshakePhase::CertVerified(n));
                    continue;
                }
                HandshakePhase::RetriedAnon(n) if self.verify_peer_cert(false)? => {
                    self.state = State::Handshaking(HandshakePhase::CertVerifiedAnon(n));
                    continue;
                }
                HandshakePhase::Complete => None,
                HandshakePhase::AwaitingServer(n)
                | HandshakePhase::RetriedAnon(n)
                | HandshakePhase::CertVerified(n)
                | HandshakePhase::CertVerifiedAnon(n) => Some(n),
            };
            if !self.out_buf.is_empty() {
                self.flush_out()?;
                self.stream.flush()?;
            }
            let Some(need_read) = need_read else {
                // SECPKG_ATTR_STREAM_SIZES = 4.
                let sizes = query_attr(&mut self.context, 4, StreamSizes::default())?;
                self.state = State::Streaming(sizes, usize::from(self.enc_in.is_empty()));
                return Ok(sizes);
            };
            if need_read > 0 && self.read_encrypted(need_read)? == 0 {
                return Err(io_err(ErrorKind::UnexpectedEof, "EOF during TLS handshake"));
            }
            let in_len = self.enc_in.len();
            let mut in_b = [sbuf(SECBUFFER_TOKEN, &mut self.enc_in)?, empty(0)];
            let (mut in_d, target) = (
                desc(&mut in_b),
                self.use_sni
                    .then_some(self.domain.as_ptr())
                    .unwrap_or(ptr::null()),
            );
            let (rc, tok) = call_isc(
                &mut self.cred,
                &raw mut self.context.0,
                target,
                &raw mut in_d,
                ptr::null_mut(),
            );
            let next = if rc == SEC_E_INCOMP {
                step_phase(phase, rc, missing_len(&in_b)).map_err(os_err)?
            } else {
                let _valid = step_phase(phase, rc, 0).map_err(os_err)?;
                self.enc_in.drain(..consumed_len(in_len, &in_b)?);
                self.out_buf.extend_from_slice(tok.as_bytes());
                step_phase(phase, rc, usize::from(self.enc_in.is_empty())).map_err(os_err)?
            };
            self.state = State::Handshaking(next);
        }
    }

    fn verify_peer_cert(&mut self, require: bool) -> io::Result<bool> {
        // SECPKG_ATTR_REMOTE_CERT_CONTEXT = 83.
        let raw_cert = match query_attr(&mut self.context, 83, ptr::null::<CertContext>()) {
            Ok(p) if p.is_null() => return Err(other("TLS server sent no certificate")),
            Ok(p) => p,
            Err(_) if !require => return Ok(false),
            Err(e) => return Err(e),
        };
        let cert = CertGuard(raw_cert);
        let usage = CtlUsage {
            count: SERVER_OIDS.len() as u32,
            oids: SERVER_OIDS.as_ptr(),
        };
        let mut para = CertChainPara {
            size: size_of::<CertChainPara>() as u32,
            usage: CertUsageMatch { dw_type: 1, usage },
        };
        let mut raw_chain = ptr::null::<CertChainContext>();
        // SAFETY: `cert.0` and its borrowed `h_cert_store` stay live; `para` is initialized.
        let ok = unsafe { get_chain(cert.0, &raw mut para, &raw mut raw_chain) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if raw_chain.is_null() {
            return Err(other("CertGetCertificateChain returned null"));
        }
        let chain = ChainGuard(raw_chain);
        let mut extra = HttpsPolicyData {
            size: size_of::<HttpsPolicyData>() as u32,
            auth_type: 2, // AUTHTYPE_SERVER
            checks: 0,
            server_name: self.domain.as_mut_ptr(),
        };
        let mut p_para = CertChainPolicyPara {
            size: size_of::<CertChainPolicyPara>() as u32,
            flags: 0x0F00, // CERT_CHAIN_POLICY_IGNORE_ALL_REV_UNKNOWN_FLAGS
            extra: (&raw mut extra).cast(),
        };
        // SAFETY: All-zero bit pattern is valid for `CERT_CHAIN_POLICY_STATUS`.
        let mut status: CertChainPolicyStatus = unsafe { mem::zeroed() };
        status.size = size_of::<CertChainPolicyStatus>() as u32;
        // SAFETY: `chain.0`, `p_para`, `extra`, NUL-terminated `domain`, and `status` are live.
        let ok = unsafe {
            CertVerifyCertificateChainPolicy(
                CERT_CHAIN_POLICY_SSL,
                chain.0,
                &raw mut p_para,
                &raw mut status,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if status.error != 0 {
            return Err(os_err(status.error as i32));
        }
        Ok(true)
    }

    fn encrypt_chunk(&mut self, plain: &[u8], sizes: &StreamSizes) -> io::Result<()> {
        let hdr_len = sizes.header as usize;
        let total = hdr_len
            .checked_add(plain.len())
            .and_then(|n| n.checked_add(sizes.trailer as usize))
            .ok_or_else(|| other("TLS record size overflow"))?;
        self.out_buf.resize(total, 0);
        let (hdr, rest) = self.out_buf.split_at_mut(hdr_len);
        let (data, trl) = rest.split_at_mut(plain.len());
        data.copy_from_slice(plain);
        let mut bufs = [
            sbuf(SECBUFFER_HEADER, hdr)?,
            sbuf(SECBUFFER_DATA, data)?,
            sbuf(SECBUFFER_TRAILER, trl)?,
            empty(0),
        ];
        let mut d = desc(&mut bufs);
        // SAFETY: `context` is valid; `bufs` holds three disjoint slices inside `self.out_buf`.
        let rc = unsafe { EncryptMessage(&raw mut self.context.0, 0, &raw mut d, 0) };
        if rc != SEC_E_OK {
            self.out_buf.fill(0);
            self.out_buf.clear();
            return Err(os_err(rc));
        }
        let out_len = (bufs[0].cb as usize)
            .checked_add(bufs[1].cb as usize)
            .and_then(|n| n.checked_add(bufs[2].cb as usize))
            .filter(|&n| n <= total)
            .ok_or_else(|| {
                self.out_buf.clear();
                other("SSPI EncryptMessage output exceeds buffer")
            })?;
        self.out_buf.truncate(out_len);
        Ok(())
    }

    fn read_inner(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut reneg = 0u8;
        while self.dec_in.is_empty() {
            let (sizes, needs_read) = match self.state {
                State::Handshaking(_) => {
                    let _s = self.drive_handshake()?;
                    continue;
                }
                State::PeerEof(_) => return Ok(0),
                State::Closed => return Err(os_err(SEC_E_EXPIRED)),
                State::Streaming(sizes, needs_read) => (sizes, needs_read),
            };
            if (needs_read > 0 || self.enc_in.is_empty())
                && self.read_encrypted(needs_read.max(1))? == 0
            {
                return on_streaming_eof(self.enc_in.is_empty());
            }
            let in_len = self.enc_in.len();
            let mut bufs = [
                sbuf(SECBUFFER_DATA, &mut self.enc_in)?,
                empty(0),
                empty(0),
                empty(0),
            ];
            let mut d = desc(&mut bufs);
            // SAFETY: `context` is valid; `DecryptMessage` decrypts `self.enc_in` in place.
            let rc =
                unsafe { DecryptMessage(&raw mut self.context.0, &raw mut d, 0, ptr::null_mut()) };
            match rc {
                SEC_E_OK => {
                    let base = self.enc_in.as_ptr().addr();
                    if let Some(b) = bufs.iter().find(|b| b.kind == SECBUFFER_DATA && b.cb > 0) {
                        let s =
                            b.pv.addr()
                                .checked_sub(base)
                                .ok_or_else(|| other("bad ptr"))?;
                        let e = s
                            .checked_add(b.cb as usize)
                            .filter(|&e| e <= in_len)
                            .ok_or_else(|| other("bad decrypt len"))?;
                        self.dec_in.extend_from_slice(&self.enc_in[s..e]);
                    }
                    let consumed = consumed_len(in_len, &bufs)?;
                    if consumed == 0 {
                        return Err(other("SSPI DecryptMessage made no progress"));
                    }
                    self.enc_in.drain(..consumed);
                    self.state = State::Streaming(sizes, usize::from(self.enc_in.is_empty()));
                }
                SEC_E_INCOMP => {
                    self.state = State::Streaming(sizes, missing_len(&bufs));
                }
                SEC_I_EXPIRED => {
                    self.enc_in.clear();
                    self.state = State::PeerEof(sizes);
                    return Ok(0);
                }
                SEC_I_RENEGOTIATE => {
                    if !self.out_buf.is_empty() {
                        return Err(other("TLS renegotiation with pending output"));
                    }
                    reneg += 1;
                    if reneg > MAX_RENEG_PER_READ {
                        return Err(other("too many TLS renegotiations"));
                    }
                    self.enc_in.drain(..consumed_len(in_len, &bufs)?);
                    self.state = State::Handshaking(HandshakePhase::AwaitingServer(0));
                }
                err => return Err(os_err(err)),
            }
        }
        let take = self.dec_in.len().min(buf.len());
        buf[..take].copy_from_slice(&self.dec_in[..take]);
        self.dec_in.drain(..take);
        Ok(take)
    }

    fn write_inner(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let sizes = match self.state {
            State::Handshaking(_) => self.drive_handshake()?,
            State::Streaming(sizes, _) | State::PeerEof(sizes) => sizes,
            State::Closed => return Err(os_err(SEC_E_EXPIRED)),
        };
        if !self.out_buf.is_empty() {
            self.flush_out()?;
        }
        if sizes.max_msg == 0 {
            return Err(other("SSPI reported zero max TLS message size"));
        }
        let len = buf.len().min(sizes.max_msg as usize);
        self.encrypt_chunk(&buf[..len], &sizes)?;
        match self.flush_out() {
            Ok(()) => Ok(len),
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(len),
            Err(e) => Err(e),
        }
    }
}

impl Drop for NativeStream {
    fn drop(&mut self) {
        if !matches!(self.state, State::Streaming(..) | State::PeerEof(_))
            || !self.out_buf.is_empty()
        {
            return;
        }
        self.state = State::Closed;
        let mut token = 1u32.to_ne_bytes(); // SCHANNEL_SHUTDOWN
        let mut ctrl = [SecBuffer {
            cb: 4,
            kind: SECBUFFER_TOKEN,
            pv: token.as_mut_ptr().cast(),
        }];
        let mut d = desc(&mut ctrl);
        // SAFETY: `context` is valid and `d` points to the 4-byte `SCHANNEL_SHUTDOWN` token.
        let rc = unsafe { ApplyControlToken(&raw mut self.context.0, &raw mut d) };
        if rc != SEC_E_OK {
            return;
        }
        let target = self
            .use_sni
            .then_some(self.domain.as_ptr())
            .unwrap_or(ptr::null());
        let (rc, tok) = call_isc(
            &mut self.cred,
            &raw mut self.context.0,
            target,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        if matches!(rc, SEC_E_OK | SEC_I_EXPIRED | SEC_I_CONTINUE) && !tok.as_bytes().is_empty() {
            self.out_buf.extend_from_slice(tok.as_bytes());
            let _sent = self.flush_out();
            let _flushed = self.stream.flush();
        }
    }
}

impl Read for NativeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.read_inner(buf)
            .map_err(|e| map_stream_io_err(e, "TLS read failed"))
    }
}

impl Write for NativeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.write_inner(buf)
            .map_err(|e| map_stream_io_err(e, "TLS write failed"))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_out()
            .map_err(|e| map_stream_io_err(e, "TLS flush failed"))?;
        self.stream
            .flush()
            .map_err(|e| map_stream_io_err(e, "TLS flush failed"))
    }
}

impl IoStream for NativeStream {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.stream.set_read_timeout(timeout)
    }

    fn set_write_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.stream.set_write_timeout(timeout)
    }
}
