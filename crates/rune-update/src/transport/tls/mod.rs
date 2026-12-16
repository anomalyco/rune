//! OS-native TLS connectors for [`super::ureq_net`] (`feature = "net"` on desktop).
//!
//! Avoids bundling `ring` (and its C/assembly `build.rs` plus `windows-sys 0.52`), `rustls`, or
//! duplicate static root-certificate stores by delegating TLS 1.2+ and system certificate-store
//! verification to each platform's native TLS stack:
//! - Windows: `schannel` (TLS 1.2/1.3, Windows root certificate store, SNI + hostname verification).
//! - macOS: `security-framework` (TLS 1.2+, Keychain root trust evaluation, SNI + hostname check).
//! - Linux / BSD: runtime `dlopen` of system `libssl.so.3` / `libssl.so.1.1` / `libssl.so`
//!   (TLS 1.2/1.3, `SSL_VERIFY_PEER`, default system verify paths, strict hostname/IP + SNI check).

use std::fmt;
#[cfg(windows)]
use std::io;
#[cfg(any(windows, target_os = "macos", all(unix, not(target_vendor = "apple"))))]
use std::net::IpAddr;

use ureq::unversioned::transport::{
    Buffers as _, ConnectionDetails, Connector, Either, LazyBuffers, NextTimeout, Transport,
    TransportAdapter,
};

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

/// Error marker stored inside `ureq::Error::Other` for TLS-layer failures.
#[derive(Debug)]
pub(crate) struct TlsError(String);

impl fmt::Display for TlsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TlsError {}

#[cfg(any(windows, target_os = "macos", all(unix, not(target_vendor = "apple"))))]
pub(super) fn tls_error(msg: impl Into<String>) -> ureq::Error {
    ureq::Error::Other(Box::new(TlsError(msg.into())))
}

/// Returns `true` when `err` originated from the TLS layer rather than raw TCP I/O or a timeout.
pub(crate) fn is_tls_error(err: &ureq::Error) -> bool {
    match err {
        ureq::Error::Tls(_) | ureq::Error::TlsRequired => true,
        ureq::Error::Other(inner) => inner.is::<TlsError>(),
        ureq::Error::Io(io_err) => io_err.get_ref().is_some_and(|e| e.is::<TlsError>()),
        _ => false,
    }
}

/// Converts a transport-level `io::Error` from Schannel without swallowing a wrapped
/// `ureq::Error` (such as a connect or header timeout from [`TransportAdapter`]) or
/// misclassifying raw socket I/O failures as TLS errors.
#[cfg(windows)]
pub(super) fn map_io_or_tls(err: io::Error, context: &str) -> ureq::Error {
    if err.get_ref().is_some_and(|e| e.is::<ureq::Error>()) {
        return err.into();
    }
    if is_raw_network_io_kind(err.kind()) {
        return ureq::Error::Io(err);
    }
    tls_error(format!("{context}: {err}"))
}

#[cfg(windows)]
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

#[cfg(any(windows, target_os = "macos", all(unix, not(target_vendor = "apple"))))]
pub(super) fn is_ip_literal(host: &str) -> bool {
    host.parse::<IpAddr>().is_ok()
}

/// `ureq` connector wrapping HTTPS connections with the host OS's native TLS stack.
#[derive(Debug, Default)]
pub(crate) struct NativeTlsConnector;

#[cfg(any(windows, target_os = "macos", all(unix, not(target_vendor = "apple"))))]
impl<In: Transport> Connector<In> for NativeTlsConnector {
    type Out = Either<In, NativeTlsTransport>;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        let Some(transport) = chained else {
            return Err(ureq::Error::Tls(
                "NativeTlsConnector requires a chained transport",
            ));
        };
        if !details.needs_tls() || transport.is_tls() {
            return Ok(Some(Either::A(transport)));
        }
        let authority = details
            .uri
            .authority()
            .ok_or(ureq::Error::Tls("Missing URI authority for TLS"))?;
        let host = authority.host();
        let bare = host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(host);
        if bare.is_empty() {
            return Err(ureq::Error::Tls("Empty host for TLS"));
        }
        let mut sock = TransportAdapter::new(
            Box::new(transport) as Box<dyn Transport>,
            details.current_time.clone(),
        );
        sock.set_timeout(details.timeout);
        let stream = handshake(bare, sock)?;
        let buffers = LazyBuffers::new(
            details.config.input_buffer_size(),
            details.config.output_buffer_size(),
        );
        Ok(Some(Either::B(NativeTlsTransport { buffers, stream })))
    }
}

#[cfg(not(any(windows, target_os = "macos", all(unix, not(target_vendor = "apple")))))]
impl<In: Transport> Connector<In> for NativeTlsConnector {
    type Out = In;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        let Some(transport) = chained else {
            return Err(ureq::Error::Tls(
                "NativeTlsConnector requires a chained transport",
            ));
        };
        if !details.needs_tls() || transport.is_tls() {
            return Ok(Some(transport));
        }
        Err(ureq::Error::Tls(
            "no native TLS backend is available on this target",
        ))
    }
}

#[cfg(any(windows, target_os = "macos", all(unix, not(target_vendor = "apple"))))]
pub(crate) struct NativeTlsTransport {
    buffers: LazyBuffers,
    stream: NativeStream,
}

#[cfg(any(windows, target_os = "macos", all(unix, not(target_vendor = "apple"))))]
impl fmt::Debug for NativeTlsTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeTlsTransport").finish()
    }
}

#[cfg(any(windows, target_os = "macos", all(unix, not(target_vendor = "apple"))))]
impl Transport for NativeTlsTransport {
    fn buffers(&mut self) -> &mut dyn ureq::unversioned::transport::Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.stream.set_timeout(timeout);
        self.stream.write_all(&self.buffers.output()[..amount])
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        self.stream.set_timeout(timeout);
        let input = self.buffers.input_append_buf();
        let amount = self.stream.read(input)?;
        self.buffers.input_appended(amount);
        Ok(amount > 0)
    }

    fn is_open(&mut self) -> bool {
        self.stream.is_open()
    }

    fn is_tls(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests;
