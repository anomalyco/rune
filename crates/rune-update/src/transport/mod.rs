//! HTTP transport abstraction, exact-size streaming [`VerifiedBodyReader`], and optional
//! `rune-http` + OS-native TLS backend (`feature = "net"` on desktop).

use std::fmt;
use std::io::{self, Read, Write};
use std::time::Duration;

use crate::model::{Checksum, UpdateError};

#[cfg(all(
    debug_assertions,
    feature = "net",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod loopback;

#[cfg(all(
    feature = "net",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod tls;

#[cfg(all(
    feature = "net",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod ureq_net;

#[cfg(all(
    feature = "net",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
pub use ureq_net::UreqTransport;

#[cfg(all(
    test,
    feature = "net",
    feature = "ed25519-sign",
    feature = "electron-yaml",
    feature = "in-app",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
pub(crate) use ureq_net::resolve_https_redirect;

/// Outgoing HTTP GET request passed to [`Transport::get`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub timeout: Option<Duration>,
}

/// Incoming HTTP response returned by [`Transport::get`].
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Box<dyn Read + Send>,
}

impl HttpResponse {
    /// Looks up the first response header matching `name` (ASCII case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Failure from executing an HTTP request via [`Transport`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransportError {
    Policy(String),
    RedirectRefused(String),
    Tls(String),
    Network(String),
    Io(String),
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Policy(m)
            | Self::RedirectRefused(m)
            | Self::Tls(m)
            | Self::Network(m)
            | Self::Io(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for TransportError {}

impl From<TransportError> for UpdateError {
    fn from(err: TransportError) -> Self {
        match err {
            TransportError::Policy(m) | TransportError::RedirectRefused(m) => {
                UpdateError::verification(m)
            }
            TransportError::Tls(m) | TransportError::Network(m) | TransportError::Io(m) => {
                UpdateError::io(m)
            }
        }
    }
}

/// Pluggable HTTP GET transport. Apps with an existing TLS stack (such as `net-trust`) disable
/// `feature = "net"` and inject their own [`Transport`] with zero duplicate TLS roots.
pub trait Transport: Send + Sync {
    fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError>;
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
enum StreamingHasher {
    Sha256(rune_sha::Sha256),
    Sha512(rune_sha::Sha512),
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
impl StreamingHasher {
    fn for_checksum(expected: &Checksum) -> Self {
        match expected {
            Checksum::Sha256(_) => Self::Sha256(rune_sha::Sha256::new()),
            Checksum::Sha512(_) => Self::Sha512(rune_sha::Sha512::new()),
        }
    }

    fn update(&mut self, data: &[u8]) {
        match self {
            Self::Sha256(h) => h.update(data),
            Self::Sha512(h) => h.update(data),
        }
    }

    fn matches(self, expected: &Checksum) -> bool {
        match (self, expected) {
            (Self::Sha256(h), Checksum::Sha256(exp)) => ct_eq(&h.finalize(), exp),
            (Self::Sha512(h), Checksum::Sha512(exp)) => ct_eq(&h.finalize(), exp),
            _ => false,
        }
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Streaming reader wrapper that enforces exact byte length (`size`) and cryptographic checksum
/// (`SHA-256` or `SHA-512`) inline before EOF succeeds:
/// - Retries transient `EINTR` (`io::ErrorKind::Interrupted`) reads without poisoning state.
/// - Fails with `UnexpectedEof` if the stream ends at `size - 1` (or any byte count `< size`).
/// - Fails immediately with `InvalidData` on byte `size + 1` (trailing bytes past declared size).
/// - Verifies the streaming digest once exact `size` bytes and clean EOF are observed, failing
///   with `InvalidData` on any bitflip before the caller can mark a file executable or promote it.
pub struct VerifiedBodyReader<R, F = fn(u64, u64)> {
    inner: R,
    expected_size: u64,
    expected_checksum: Checksum,
    bytes_read: u64,
    #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
    hasher: Option<StreamingHasher>,
    on_progress: Option<F>,
    verified: bool,
    failed: bool,
}

impl<R: Read> VerifiedBodyReader<R> {
    pub fn new(inner: R, expected_size: u64, expected_checksum: Checksum) -> Self {
        Self {
            inner,
            expected_size,
            expected_checksum,
            bytes_read: 0,
            #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
            hasher: Some(StreamingHasher::for_checksum(&expected_checksum)),
            on_progress: None,
            verified: false,
            failed: false,
        }
    }
}

impl<R: Read, F: FnMut(u64, u64)> VerifiedBodyReader<R, F> {
    /// Creates a verified reader invoking `on_progress(bytes_read, expected_size)` as chunks arrive.
    pub fn with_progress(
        inner: R,
        expected_size: u64,
        expected_checksum: Checksum,
        on_progress: F,
    ) -> Self {
        Self {
            inner,
            expected_size,
            expected_checksum,
            bytes_read: 0,
            #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
            hasher: Some(StreamingHasher::for_checksum(&expected_checksum)),
            on_progress: Some(on_progress),
            verified: false,
            failed: false,
        }
    }

    pub fn bytes_read(&self) -> u64 {
        self.bytes_read
    }

    pub fn expected_checksum(&self) -> Checksum {
        self.expected_checksum
    }

    pub fn is_verified(&self) -> bool {
        self.verified
    }

    /// Drains any remaining declared bytes (for consumers that stop at framing EOF markers before
    /// reading byte `expected_size`), probes for trailing bytes past `expected_size`, and verifies
    /// the exact cryptographic digest.
    pub fn finish(mut self) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "verified body reader already failed",
            ));
        }
        if self.verified {
            return Ok(());
        }
        let mut drain = [0u8; 8 * 1024];
        while self.bytes_read < self.expected_size {
            let n = self.read(&mut drain)?;
            if n == 0 {
                break;
            }
        }
        self.verify_trailing_and_digest()
    }

    fn verify_trailing_and_digest(&mut self) -> io::Result<()> {
        if self.verified {
            return Ok(());
        }
        if self.bytes_read != self.expected_size {
            self.failed = true;
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "unexpected EOF after {} of {} declared bytes",
                    self.bytes_read, self.expected_size
                ),
            ));
        }
        // Probe for byte `size + 1`: any trailing byte is an immediate integrity violation.
        let mut probe = [0u8; 1];
        loop {
            match self.inner.read(&mut probe) {
                Ok(0) => break,
                Ok(_) => {
                    self.failed = true;
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "response body exceeded declared size ({} bytes)",
                            self.expected_size
                        ),
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    self.failed = true;
                    return Err(e);
                }
            }
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
        {
            let matched = self
                .hasher
                .take()
                .is_some_and(|h| h.matches(&self.expected_checksum));
            if !matched {
                self.failed = true;
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "checksum mismatch (expected {})",
                        self.expected_checksum.to_tagged_string()
                    ),
                ));
            }
            self.verified = true;
            Ok(())
        }
        #[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))]
        {
            self.failed = true;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "streaming digest verification is unavailable on this target",
            ))
        }
    }
}

impl<R: Read, F: FnMut(u64, u64)> Read for VerifiedBodyReader<R, F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.failed {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "verified body reader already failed",
            ));
        }
        if self.verified {
            return Ok(0);
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let remaining = self.expected_size.saturating_sub(self.bytes_read);
        if remaining == 0 {
            self.verify_trailing_and_digest()?;
            return Ok(0);
        }
        // Read up to `remaining + 1` bytes when `buf` is large enough so an over-length payload
        // fails immediately on byte `size + 1` without waiting for another read call.
        let want = (remaining.saturating_add(1)).min(buf.len() as u64) as usize;
        let n = loop {
            match self.inner.read(&mut buf[..want]) {
                Ok(n) => break n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    self.failed = true;
                    return Err(e);
                }
            }
        };
        if n == 0 {
            self.failed = true;
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "unexpected EOF after {} of {} declared bytes",
                    self.bytes_read, self.expected_size
                ),
            ));
        }
        if (n as u64) > remaining {
            self.failed = true;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "response body exceeded declared size ({} bytes)",
                    self.expected_size
                ),
            ));
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
        if let Some(ref mut hasher) = self.hasher {
            hasher.update(&buf[..n]);
        }
        self.bytes_read += n as u64;
        if let Some(ref mut cb) = self.on_progress {
            cb(self.bytes_read, self.expected_size);
        }
        Ok(n)
    }
}

/// Streams `reader` into `writer` through [`VerifiedBodyReader`], invoking `on_progress(read, total)`
/// as chunks arrive and verifying exact byte count + digest before returning `Ok(total)`.
pub fn copy_verified<R: Read, W: Write>(
    reader: R,
    writer: &mut W,
    expected_size: u64,
    expected_checksum: Checksum,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<u64, UpdateError> {
    let mut verified = VerifiedBodyReader::new(reader, expected_size, expected_checksum);
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = verified.read(&mut buf).map_err(map_verified_io_err)?;
        if n == 0 {
            break;
        }
        writer
            .write_all(&buf[..n])
            .map_err(|e| UpdateError::io(format!("writing verified payload: {e}")))?;
        on_progress(verified.bytes_read(), expected_size);
    }
    let total = verified.bytes_read();
    verified.finish().map_err(map_verified_io_err)?;
    Ok(total)
}

pub(crate) fn map_verified_io_err(e: io::Error) -> UpdateError {
    if e.kind() == io::ErrorKind::InvalidData {
        UpdateError::verification(e.to_string())
    } else {
        UpdateError::io(e.to_string())
    }
}
