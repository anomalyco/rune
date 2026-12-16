//! Windows Schannel TLS 1.2/1.3 stream wrapper for [`super::NativeTlsConnector`].

#![forbid(unsafe_code)]

use std::io::{Read, Write};

use schannel::schannel_cred::{Direction, Protocol, SchannelCred};
use schannel::tls_stream::{self, HandshakeError, TlsStream};
use ureq::unversioned::transport::{NextTimeout, TransportAdapter};

use super::{is_ip_literal, map_io_or_tls, tls_error};

pub(super) struct NativeStream(TlsStream<TransportAdapter>);

pub(super) fn handshake(host: &str, sock: TransportAdapter) -> Result<NativeStream, ureq::Error> {
    let cred = SchannelCred::builder()
        .enabled_protocols(&[Protocol::Tls12, Protocol::Tls13])
        .acquire(Direction::Outbound)
        .map_err(|e| map_io_or_tls(e, "Schannel credentials"))?;
    let mut builder = tls_stream::Builder::new();
    builder.domain(host);
    // RFC 6066 forbids IP literals in SNI; `domain` is still passed for certificate IP SAN checks.
    if is_ip_literal(host) {
        builder.use_sni(false);
    }
    match builder.connect(cred, sock) {
        Ok(stream) => Ok(NativeStream(stream)),
        Err(HandshakeError::Failure(err)) => Err(map_io_or_tls(err, "TLS handshake failed")),
        Err(HandshakeError::Interrupted(_)) => {
            Err(tls_error("TLS handshake unexpectedly returned WouldBlock"))
        }
    }
}

impl NativeStream {
    pub(super) fn set_timeout(&mut self, timeout: NextTimeout) {
        self.0.get_mut().set_timeout(timeout);
    }

    pub(super) fn write_all(&mut self, buf: &[u8]) -> Result<(), ureq::Error> {
        self.0.write_all(buf).map_err(Into::into)
    }

    pub(super) fn read(&mut self, buf: &mut [u8]) -> Result<usize, ureq::Error> {
        self.0.read(buf).map_err(Into::into)
    }

    pub(super) fn is_open(&mut self) -> bool {
        self.0.get_mut().get_mut().is_open()
    }
}
