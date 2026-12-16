//! macOS `Security.framework` TLS 1.2+ stream wrapper for [`super::NativeTlsConnector`].

#![forbid(unsafe_code)]

use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex};

use security_framework::secure_transport::{
    ClientBuilder, ClientHandshakeError, SslProtocol, SslStream,
};
use ureq::unversioned::transport::{NextTimeout, TransportAdapter};

use super::{is_ip_literal, tls_error};

/// Captures the last underlying `io::Error` (such as a `ureq` timeout) because Secure Transport
/// collapses transport failures to `errSecIO` during the handshake.
struct CaptureIo {
    inner: TransportAdapter,
    last_err: Arc<Mutex<Option<io::Error>>>,
}

impl Read for CaptureIo {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.inner.read(buf) {
            Ok(n) => Ok(n),
            Err(err) => {
                if err.get_ref().is_some_and(|e| e.is::<ureq::Error>()) {
                    let kind = err.kind();
                    let msg = err.to_string();
                    if let Ok(mut slot) = self.last_err.lock() {
                        *slot = Some(err);
                    }
                    return Err(io::Error::new(kind, msg));
                }
                Err(err)
            }
        }
    }
}

impl Write for CaptureIo {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.inner.write(buf) {
            Ok(n) => Ok(n),
            Err(err) => {
                if err.get_ref().is_some_and(|e| e.is::<ureq::Error>()) {
                    let kind = err.kind();
                    let msg = err.to_string();
                    if let Ok(mut slot) = self.last_err.lock() {
                        *slot = Some(err);
                    }
                    return Err(io::Error::new(kind, msg));
                }
                Err(err)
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

fn take_captured(slot: &Arc<Mutex<Option<io::Error>>>) -> Option<ureq::Error> {
    let mut guard = slot.lock().ok()?;
    guard.take().map(Into::into)
}

pub(super) fn handshake(host: &str, sock: TransportAdapter) -> Result<NativeStream, ureq::Error> {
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
        Ok(stream) => Ok(NativeStream { stream, last_err }),
        Err(ClientHandshakeError::Failure(err)) => {
            if let Some(captured) = take_captured(&last_err) {
                return Err(captured);
            }
            Err(tls_error(format!("TLS handshake failed: {err}")))
        }
        Err(ClientHandshakeError::Interrupted(_)) => {
            if let Some(captured) = take_captured(&last_err) {
                return Err(captured);
            }
            Err(tls_error("TLS handshake unexpectedly returned WouldBlock"))
        }
    }
}

impl NativeStream {
    pub(super) fn set_timeout(&mut self, timeout: NextTimeout) {
        self.stream.get_mut().inner.set_timeout(timeout);
    }

    pub(super) fn write_all(&mut self, buf: &[u8]) -> Result<(), ureq::Error> {
        match self.stream.write_all(buf) {
            Ok(()) => Ok(()),
            Err(err) => Err(take_captured(&self.last_err).unwrap_or_else(|| err.into())),
        }
    }

    pub(super) fn read(&mut self, buf: &mut [u8]) -> Result<usize, ureq::Error> {
        match self.stream.read(buf) {
            Ok(n) => Ok(n),
            Err(err) => Err(take_captured(&self.last_err).unwrap_or_else(|| err.into())),
        }
    }

    pub(super) fn is_open(&mut self) -> bool {
        self.stream.get_mut().inner.get_mut().is_open()
    }
}
