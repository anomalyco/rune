//! OS-native TLS connectors for [`super::ureq_net`] (`feature = "net"` on desktop).
//!
//! Avoids bundling `ring` (and its C/assembly `build.rs` plus `windows-sys 0.52`), `rustls`, or
//! duplicate static root-certificate stores by delegating TLS 1.2+ and system certificate-store
//! verification to each platform's native TLS stack:
//! - Windows: `schannel` (TLS 1.2/1.3, Windows root certificate store, SNI + hostname verification).
//! - macOS: direct `Security.framework` and `CoreFoundation` FFI (TLS 1.2+, Keychain root trust
//!   evaluation, SNI + hostname check).
//! - Linux / BSD: runtime `dlopen` of system `libssl.so.3` / `libssl.so.1.1` / `libssl.so`
//!   (TLS 1.2/1.3, `SSL_VERIFY_PEER`, default system verify paths, strict hostname/IP + SNI check).

use std::fmt;
#[cfg(any(windows, target_os = "macos", all(unix, not(target_vendor = "apple"))))]
use std::io;
#[cfg(any(windows, target_os = "macos", all(unix, not(target_vendor = "apple"))))]
use std::net::IpAddr;

use rune_http::{IoStream, TlsConnector};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(all(unix, not(target_vendor = "apple")))]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
use macos::{NativeStream, handshake};
#[cfg(all(unix, not(target_vendor = "apple")))]
use unix::{NativeStream, handshake};
#[cfg(windows)]
use windows::{NativeStream, handshake};

/// Error marker stored inside `io::Error` for post-handshake TLS-layer failures.
#[derive(Debug)]
pub(crate) struct TlsError(pub(super) String);

impl fmt::Display for TlsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TlsError {}

#[cfg(any(windows, target_os = "macos", all(unix, not(target_vendor = "apple"))))]
pub(super) fn tls_error(msg: impl Into<String>) -> rune_http::Error {
    rune_http::Error::Tls(msg.into())
}

/// Returns `true` when `err` originated from the TLS layer rather than raw TCP I/O or a timeout.
pub(crate) fn is_tls_error(err: &rune_http::Error) -> bool {
    match err {
        rune_http::Error::Tls(_) => true,
        rune_http::Error::Io(io_err) => io_err.get_ref().is_some_and(|e| e.is::<TlsError>()),
        _ => false,
    }
}

/// Converts a handshake `io::Error` into `rune_http::Error`, promoting [`TlsError`] markers to
/// `rune_http::Error::Tls` while preserving timeouts and raw socket errors.
#[cfg(all(unix, not(target_vendor = "apple")))]
pub(super) fn io_to_http_error(err: io::Error) -> rune_http::Error {
    if err.get_ref().is_some_and(|e| e.is::<TlsError>()) {
        return rune_http::Error::Tls(err.to_string());
    }
    rune_http::Error::from(err)
}

/// Converts a transport-level `io::Error` from Schannel without swallowing timeouts or
/// misclassifying raw socket I/O failures as TLS errors.
#[cfg(windows)]
pub(super) fn map_io_or_tls(err: io::Error, context: &str) -> rune_http::Error {
    if is_raw_network_io_kind(err.kind()) {
        return rune_http::Error::from(err);
    }
    tls_error(format!("{context}: {err}"))
}

/// Tags non-network post-handshake stream errors with [`TlsError`] while preserving raw socket I/O
/// and timeout errors unchanged.
#[cfg(any(windows, target_os = "macos"))]
pub(super) fn map_stream_io_err(err: io::Error, context: &str) -> io::Error {
    if is_raw_network_io_kind(err.kind()) {
        return err;
    }
    io::Error::other(TlsError(format!("{context}: {err}")))
}

#[cfg(any(windows, target_os = "macos"))]
fn is_raw_network_io_kind(kind: io::ErrorKind) -> bool {
    matches!(
        kind,
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::NotConnected
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::TimedOut
            | io::ErrorKind::UnexpectedEof
            | io::ErrorKind::Interrupted
            | io::ErrorKind::WouldBlock
            | io::ErrorKind::AddrInUse
            | io::ErrorKind::AddrNotAvailable
            | io::ErrorKind::NetworkUnreachable
            | io::ErrorKind::HostUnreachable
            | io::ErrorKind::NetworkDown
    )
}

/// Builds `UnexpectedEof` for transport closure before an authenticated TLS `close_notify` alert
/// (RFC 5246 §7.2.1 / RFC 8446 §6.1).
#[cfg(any(windows, target_os = "macos"))]
pub(super) fn unauthenticated_eof_error(mid_record: bool) -> io::Error {
    let msg = if mid_record {
        "EOF inside TLS record"
    } else {
        "TLS peer closed without close_notify"
    };
    io::Error::new(io::ErrorKind::UnexpectedEof, msg)
}

#[cfg(any(windows, target_os = "macos", all(unix, not(target_vendor = "apple"))))]
pub(super) fn is_ip_literal(host: &str) -> bool {
    host.parse::<IpAddr>().is_ok()
}

/// `rune-http` TLS connector wrapping HTTPS connections with the host OS's native TLS stack.
#[derive(Debug, Default)]
pub(crate) struct NativeTlsConnector;

#[cfg(any(windows, target_os = "macos", all(unix, not(target_vendor = "apple"))))]
impl TlsConnector for NativeTlsConnector {
    fn connect(&self, host: &str, stream: Box<dyn IoStream>) -> rune_http::Result<Box<dyn IoStream>> {
        let bare = host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(host);
        if bare.is_empty() {
            return Err(rune_http::Error::Tls("Empty host for TLS".to_owned()));
        }
        let upgraded: NativeStream = handshake(bare, stream)?;
        Ok(Box::new(upgraded))
    }
}

#[cfg(not(any(windows, target_os = "macos", all(unix, not(target_vendor = "apple")))))]
impl TlsConnector for NativeTlsConnector {
    fn connect(
        &self,
        _host: &str,
        _stream: Box<dyn IoStream>,
    ) -> rune_http::Result<Box<dyn IoStream>> {
        Err(rune_http::Error::Tls(
            "no native TLS backend is available on this target".to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests;
