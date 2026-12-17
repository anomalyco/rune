//! Windows Schannel TLS 1.2/1.3 stream wrapper for [`super::NativeTlsConnector`].

#![forbid(unsafe_code)]

use std::io::{self, Read, Write};
use std::time::Duration;

use rune_http::IoStream;
use schannel::schannel_cred::{Direction, Protocol, SchannelCred};
use schannel::tls_stream::{self, HandshakeError, TlsStream};

use super::{is_ip_literal, map_io_or_tls, map_stream_io_err, tls_error};

pub(super) struct NativeStream(TlsStream<Box<dyn IoStream>>);

pub(super) fn handshake(host: &str, sock: Box<dyn IoStream>) -> rune_http::Result<NativeStream> {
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

impl Read for NativeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0
            .read(buf)
            .map_err(|err| map_stream_io_err(err, "TLS read failed"))
    }
}

impl Write for NativeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0
            .write(buf)
            .map_err(|err| map_stream_io_err(err, "TLS write failed"))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0
            .flush()
            .map_err(|err| map_stream_io_err(err, "TLS flush failed"))
    }
}

impl IoStream for NativeStream {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.0.get_mut().set_read_timeout(timeout)
    }

    fn set_write_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.0.get_mut().set_write_timeout(timeout)
    }
}
