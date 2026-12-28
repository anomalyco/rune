//! HTTP transport abstraction, exact-size streaming [`VerifiedBodyReader`], and optional
//! `rune-http` + OS-native TLS backend (`feature = "net"` on desktop).

use std::fmt;
use std::io::{self, Read, Write};
use std::time::Duration;

pub use crate::crypto::{DigestHasher, DigestProvider, ShaDigestProvider};
use crate::crypto::{ct_eq, digest_err_to_io, for_checksum};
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

    /// Executes an HTTP GET request with an optional per-read body idle timeout.
    ///
    /// When `idle_timeout` is `Some(limit)`:
    /// - Failing to receive response body bytes for `limit` aborts the download with a timeout
    ///   error; any bytes received reset the timer.
    /// - `req.timeout` acts as an optional total transfer cap (`None` disables the total limit
    ///   rather than applying the transport's default timeout; `Some(total)` enforces both).
    ///
    /// When `idle_timeout` is `None`, behaves identically to [`Self::get`]. The default
    /// implementation delegates to [`Self::get`] so existing custom transports stay compatible.
    fn get_with_idle_timeout(
        &self,
        req: &HttpRequest,
        idle_timeout: Option<Duration>,
    ) -> Result<HttpResponse, TransportError> {
        let _ = idle_timeout;
        self.get(req)
    }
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
    on_progress: Option<F>,
    core: VerifiedBodyCore,
}

struct VerifiedBodyCore {
    expected_size: u64,
    expected_checksum: Checksum,
    bytes_read: u64,
    hasher: Option<io::Result<Box<dyn DigestHasher>>>,
    verified: bool,
    failed: bool,
}

impl VerifiedBodyCore {
    #[inline(never)]
    fn new(expected_size: u64, expected_checksum: Checksum, digest: &dyn DigestProvider) -> Self {
        Self {
            expected_size,
            expected_checksum,
            bytes_read: 0,
            hasher: Some(for_checksum(digest, &expected_checksum).map_err(digest_err_to_io)),
            verified: false,
            failed: false,
        }
    }

    #[inline(never)]
    fn finish(
        &mut self,
        inner: &mut dyn Read,
        mut on_progress: Option<&mut dyn FnMut(u64, u64)>,
    ) -> io::Result<()> {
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
            let n = self.read(inner, &mut drain)?;
            if n == 0 {
                break;
            }
            if let Some(cb) = on_progress.as_deref_mut() {
                cb(self.bytes_read, self.expected_size);
            }
        }
        self.verify_trailing_and_digest(inner)
    }

    fn verify_trailing_and_digest(&mut self, inner: &mut dyn Read) -> io::Result<()> {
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
            match inner.read(&mut probe) {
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
        let hasher = match self.hasher.take() {
            Some(Ok(h)) => h,
            Some(Err(e)) => {
                self.failed = true;
                return Err(e);
            }
            None => {
                self.failed = true;
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "verified body reader hasher already consumed",
                ));
            }
        };
        let actual = match hasher.finalize() {
            Ok(cs) => cs,
            Err(e) => {
                self.failed = true;
                return Err(digest_err_to_io(e));
            }
        };
        let matched = match (&actual, &self.expected_checksum) {
            (Checksum::Sha256(a), Checksum::Sha256(b)) => ct_eq(a, b),
            (Checksum::Sha512(a), Checksum::Sha512(b)) => ct_eq(a, b),
            _ => false,
        };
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

    #[inline(never)]
    fn read(&mut self, inner: &mut dyn Read, buf: &mut [u8]) -> io::Result<usize> {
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
            self.verify_trailing_and_digest(inner)?;
            return Ok(0);
        }
        // Read up to `remaining + 1` bytes when `buf` is large enough so an over-length payload
        // fails immediately on byte `size + 1` without waiting for another read call.
        let want = (remaining.saturating_add(1)).min(buf.len() as u64) as usize;
        let n = loop {
            match inner.read(&mut buf[..want]) {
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
        if let Some(Ok(hasher)) = self.hasher.as_mut() {
            hasher.update(&buf[..n]);
        }
        self.bytes_read += n as u64;
        Ok(n)
    }
}

impl<R: Read> VerifiedBodyReader<R> {
    pub fn new(inner: R, expected_size: u64, expected_checksum: Checksum) -> Self {
        Self::with_digest(inner, expected_size, expected_checksum, &ShaDigestProvider)
    }

    /// Creates a verified reader hashing the stream with `digest`.
    pub fn with_digest(
        inner: R,
        expected_size: u64,
        expected_checksum: Checksum,
        digest: &dyn DigestProvider,
    ) -> Self {
        Self {
            inner,
            on_progress: None,
            core: VerifiedBodyCore::new(expected_size, expected_checksum, digest),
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
        Self::with_progress_and_digest(
            inner,
            expected_size,
            expected_checksum,
            on_progress,
            &ShaDigestProvider,
        )
    }

    /// Creates a verified reader invoking `on_progress` and hashing the stream with `digest`.
    pub fn with_progress_and_digest(
        inner: R,
        expected_size: u64,
        expected_checksum: Checksum,
        on_progress: F,
        digest: &dyn DigestProvider,
    ) -> Self {
        Self {
            inner,
            on_progress: Some(on_progress),
            core: VerifiedBodyCore::new(expected_size, expected_checksum, digest),
        }
    }

    pub fn bytes_read(&self) -> u64 {
        self.core.bytes_read
    }

    pub fn expected_checksum(&self) -> Checksum {
        self.core.expected_checksum
    }

    pub fn is_verified(&self) -> bool {
        self.core.verified
    }

    /// Drains any remaining declared bytes (for consumers that stop at framing EOF markers before
    /// reading byte `expected_size`), probes for trailing bytes past `expected_size`, and verifies
    /// the exact cryptographic digest.
    pub fn finish(mut self) -> io::Result<()> {
        let on_progress = self
            .on_progress
            .as_mut()
            .map(|cb| cb as &mut dyn FnMut(u64, u64));
        self.core.finish(&mut self.inner, on_progress)
    }
}

impl<R: Read, F: FnMut(u64, u64)> Read for VerifiedBodyReader<R, F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.core.read(&mut self.inner, buf)?;
        if n > 0
            && let Some(cb) = self.on_progress.as_mut()
        {
            cb(self.core.bytes_read, self.core.expected_size);
        }
        Ok(n)
    }
}

/// Streams `reader` into `writer` through [`VerifiedBodyReader`], invoking `on_progress(read, total)`
/// as chunks arrive and verifying exact byte count + digest before returning `Ok(total)`.
pub fn copy_verified<R: Read, W: Write>(
    mut reader: R,
    writer: &mut W,
    expected_size: u64,
    expected_checksum: Checksum,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<u64, UpdateError> {
    copy_verified_inner(
        &mut reader,
        writer,
        expected_size,
        expected_checksum,
        &ShaDigestProvider,
        &mut on_progress,
    )
}

/// Like [`copy_verified`], hashing the stream with `digest`.
pub fn copy_verified_with_digest<R: Read, W: Write>(
    mut reader: R,
    writer: &mut W,
    expected_size: u64,
    expected_checksum: Checksum,
    digest: &dyn DigestProvider,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<u64, UpdateError> {
    copy_verified_inner(
        &mut reader,
        writer,
        expected_size,
        expected_checksum,
        digest,
        &mut on_progress,
    )
}

#[inline(never)]
fn copy_verified_inner(
    reader: &mut dyn Read,
    writer: &mut dyn Write,
    expected_size: u64,
    expected_checksum: Checksum,
    digest: &dyn DigestProvider,
    on_progress: &mut dyn FnMut(u64, u64),
) -> Result<u64, UpdateError> {
    let mut core = VerifiedBodyCore::new(expected_size, expected_checksum, digest);
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = core.read(reader, &mut buf).map_err(map_verified_io_err)?;
        if n == 0 {
            break;
        }
        writer
            .write_all(&buf[..n])
            .map_err(|e| UpdateError::io(format!("writing verified payload: {e}")))?;
        on_progress(core.bytes_read, expected_size);
    }
    let total = core.bytes_read;
    core.finish(reader, None).map_err(map_verified_io_err)?;
    Ok(total)
}

pub(crate) fn map_verified_io_err(e: io::Error) -> UpdateError {
    match e.kind() {
        io::ErrorKind::InvalidData => UpdateError::verification(e.to_string()),
        io::ErrorKind::Unsupported => UpdateError::unsupported(e.to_string()),
        _ => UpdateError::io(e.to_string()),
    }
}
