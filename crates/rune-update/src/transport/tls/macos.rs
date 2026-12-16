//! macOS `Security.framework` TLS 1.2+ stream wrapper for [`super::NativeTlsConnector`].

#![forbid(unsafe_code)]

use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_http::IoStream;
use security_framework::secure_transport::{
    ClientBuilder, ClientHandshakeError, SslProtocol, SslStream,
};

use super::{is_ip_literal, map_stream_io_err, tls_error};

/// Captures the last underlying `io::Error` (such as a `rune-http` timeout) because Secure
/// Transport collapses transport failures to `errSecIO` during the handshake.
struct CaptureIo {
    inner: Box<dyn IoStream>,
    last_err: Arc<Mutex<Option<io::Error>>>,
}

fn record_err(slot: &Arc<Mutex<Option<io::Error>>>, err: &io::Error) {
    if err.kind() == io::ErrorKind::Interrupted {
        return;
    }
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(io::Error::new(err.kind(), err.to_string()));
    }
}

fn clear_captured(slot: &Arc<Mutex<Option<io::Error>>>) {
    if let Ok(mut guard) = slot.lock() {
        *guard = None;
    }
}

fn take_captured(slot: &Arc<Mutex<Option<io::Error>>>) -> Option<io::Error> {
    let mut guard = slot.lock().ok()?;
    guard.take()
}

impl Read for CaptureIo {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.inner.read(buf) {
                Ok(n) => return Ok(n),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    record_err(&self.last_err, &err);
                    return Err(err);
                }
            }
        }
    }
}

impl Write for CaptureIo {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        loop {
            match self.inner.write(buf) {
                Ok(n) => return Ok(n),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    record_err(&self.last_err, &err);
                    return Err(err);
                }
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

pub(super) struct NativeStream {
    stream: SslStream<CaptureIo>,
    last_err: Arc<Mutex<Option<io::Error>>>,
}

pub(super) fn handshake(host: &str, sock: Box<dyn IoStream>) -> rune_http::Result<NativeStream> {
    let last_err = Arc::new(Mutex::new(None));
    let capture = CaptureIo {
        inner: sock,
        last_err: Arc::clone(&last_err),
    };
    let mut builder = ClientBuilder::new();
    builder.protocol_min(SslProtocol::TLS12);
    if is_ip_literal(host) {
        builder.use_sni(false);
    }
    match builder.handshake(host, capture) {
        Ok(stream) => {
            clear_captured(&last_err);
            Ok(NativeStream { stream, last_err })
        }
        Err(ClientHandshakeError::Failure(err)) => {
            if let Some(captured) = take_captured(&last_err) {
                return Err(rune_http::Error::from(captured));
            }
            Err(tls_error(format!("TLS handshake failed: {err}")))
        }
        Err(ClientHandshakeError::Interrupted(_)) => {
            if let Some(captured) = take_captured(&last_err) {
                return Err(rune_http::Error::from(captured));
            }
            Err(tls_error("TLS handshake unexpectedly returned WouldBlock"))
        }
    }
}

fn finish_stream_err(
    slot: &Arc<Mutex<Option<io::Error>>>,
    err: io::Error,
    context: &str,
) -> io::Error {
    if let Some(captured) = take_captured(slot) {
        return captured;
    }
    map_stream_io_err(err, context)
}

impl Read for NativeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        clear_captured(&self.last_err);
        self.stream
            .read(buf)
            .map_err(|err| finish_stream_err(&self.last_err, err, "TLS read failed"))
    }
}

impl Write for NativeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        clear_captured(&self.last_err);
        self.stream
            .write(buf)
            .map_err(|err| finish_stream_err(&self.last_err, err, "TLS write failed"))
    }

    fn flush(&mut self) -> io::Result<()> {
        clear_captured(&self.last_err);
        self.stream
            .flush()
            .map_err(|err| finish_stream_err(&self.last_err, err, "TLS flush failed"))
    }
}

impl IoStream for NativeStream {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.stream.get_mut().inner.set_read_timeout(timeout)
    }

    fn set_write_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.stream.get_mut().inner.set_write_timeout(timeout)
    }
}
