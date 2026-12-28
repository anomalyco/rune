//! Transport stream traits, pluggable TLS connector, deadline wrapper, and response body reader.

use std::fmt;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::chunked::ChunkedReader;
use crate::error::{Error, Result};

const NO_DEADLINE: u64 = u64::MAX;
const EXPIRED: u64 = 0;
const MIN_SOCKET_TIMEOUT: Duration = Duration::from_millis(1);
const MAX_EARLY_WOULDBLOCK: u8 = 8;

#[allow(clippy::disallowed_methods)] // zero-dependency leaf crate with no rune-core dependency
pub(crate) fn monotonic_now() -> Instant {
    Instant::now()
}

/// Blocking byte stream used underneath HTTP/1.1 requests and pluggable TLS wrappers.
///
/// Implemented for [`TcpStream`] and `Box<T>`. Timeout setters take `&mut self` so wrappers that
/// guard foreign TLS handles behind exclusive ownership can forward timeouts without interior
/// mutability.
pub trait IoStream: Read + Write + Send {
    /// Sets the read timeout on the underlying socket (`None` clears the timeout).
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()>;

    /// Sets the write timeout on the underlying socket (`None` clears the timeout).
    fn set_write_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()>;
}

impl IoStream for TcpStream {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        TcpStream::set_read_timeout(self, timeout)
    }

    fn set_write_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        TcpStream::set_write_timeout(self, timeout)
    }
}

impl<T: IoStream + ?Sized> IoStream for Box<T> {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        (**self).set_read_timeout(timeout)
    }

    fn set_write_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        (**self).set_write_timeout(timeout)
    }
}

/// Pluggable TLS client connector used for `https://` requests.
///
/// Callers plug in their platform's TLS stack (for example Schannel, `Security.framework`, or
/// runtime-loaded OpenSSL) without `rune-http` depending on any TLS crate.
pub trait TlsConnector: Send + Sync {
    /// Upgrades `stream` (either direct TCP or an established HTTP `CONNECT` tunnel) to TLS for
    /// `host`.
    ///
    /// `host` is the lowercase bare target host without IPv6 brackets (for example `example.com`,
    /// `127.0.0.1`, or `::1`).
    fn connect(&self, host: &str, stream: Box<dyn IoStream>) -> Result<Box<dyn IoStream>>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Remaining {
    None,
    Expired,
    Left(Duration),
}

struct DeadlineInner {
    origin: Instant,
    nanos: AtomicU64,
}

/// Lock-free monotonic deadline shared between `Client` phase transitions (connect/TLS -> headers
/// -> streaming body) and the underlying [`DeadlineStream`].
#[derive(Clone)]
pub(crate) struct SharedDeadline(Arc<DeadlineInner>);

impl SharedDeadline {
    pub(crate) fn new(deadline: Option<Instant>) -> Self {
        let origin = monotonic_now();
        let inner = Arc::new(DeadlineInner {
            origin,
            nanos: AtomicU64::new(NO_DEADLINE),
        });
        let shared = Self(inner);
        shared.set(deadline);
        shared
    }

    pub(crate) fn set(&self, deadline: Option<Instant>) {
        let encoded = match deadline {
            None => NO_DEADLINE,
            Some(target) => match target.checked_duration_since(self.0.origin) {
                None => EXPIRED,
                Some(dur) => {
                    let ns = dur.as_nanos();
                    if ns == 0 {
                        EXPIRED
                    } else if ns >= u128::from(NO_DEADLINE) {
                        NO_DEADLINE - 1
                    } else {
                        ns as u64
                    }
                }
            },
        };
        self.0.nanos.store(encoded, Ordering::Release);
    }

    fn remaining(&self) -> Remaining {
        let raw = self.0.nanos.load(Ordering::Acquire);
        if raw == NO_DEADLINE {
            return Remaining::None;
        }
        if raw == EXPIRED {
            return Remaining::Expired;
        }
        let elapsed = monotonic_now()
            .saturating_duration_since(self.0.origin)
            .as_nanos();
        let limit = u128::from(raw);
        if elapsed >= limit {
            Remaining::Expired
        } else {
            Remaining::Left(Duration::from_nanos((limit - elapsed) as u64))
        }
    }

    fn is_expired(&self) -> bool {
        self.remaining() == Remaining::Expired
    }
}

/// `TcpStream` wrapper that updates socket read/write timeouts before each blocking call so
/// multi-round-trip `CONNECT` and TLS handshakes and slow-loris reads honor the active deadline.
pub(crate) struct DeadlineStream {
    inner: TcpStream,
    deadline: SharedDeadline,
    read_override: Option<Duration>,
    write_override: Option<Duration>,
    last_read: Option<Option<Duration>>,
    last_write: Option<Option<Duration>>,
}

impl DeadlineStream {
    pub(crate) fn new(inner: TcpStream, deadline: SharedDeadline) -> Self {
        Self {
            inner,
            deadline,
            read_override: None,
            write_override: None,
            last_read: None,
            last_write: None,
        }
    }

    fn effective_timeout(&self, override_dur: Option<Duration>) -> io::Result<Option<Duration>> {
        match self.deadline.remaining() {
            Remaining::Expired => Err(timeout_io_error("request timeout")),
            Remaining::None => Ok(override_dur.map(|d| d.max(MIN_SOCKET_TIMEOUT))),
            Remaining::Left(rem) => {
                let clamped = rem.max(MIN_SOCKET_TIMEOUT);
                let chosen = match override_dur {
                    Some(ov) => ov.min(clamped).max(MIN_SOCKET_TIMEOUT),
                    None => clamped,
                };
                Ok(Some(chosen))
            }
        }
    }

    fn apply_read_timeout(&mut self) -> io::Result<Option<Duration>> {
        let timeout = self.effective_timeout(self.read_override)?;
        if self.last_read != Some(timeout) {
            self.inner.set_read_timeout(timeout)?;
            self.last_read = Some(timeout);
        }
        Ok(timeout)
    }

    fn apply_write_timeout(&mut self) -> io::Result<Option<Duration>> {
        let timeout = self.effective_timeout(self.write_override)?;
        if self.last_write != Some(timeout) {
            self.inner.set_write_timeout(timeout)?;
            self.last_write = Some(timeout);
        }
        Ok(timeout)
    }
}

impl Read for DeadlineStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            self.effective_timeout(self.read_override)?;
            return Ok(0);
        }
        let mut early = 0u8;
        loop {
            let timeout = self.apply_read_timeout()?;
            match self.inner.read(buf) {
                Ok(n) => return Ok(n),
                Err(err) if err.kind() == io::ErrorKind::TimedOut => {
                    return Err(timeout_io_error("request read timeout"));
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock && timeout.is_some() => {
                    if self.deadline.is_expired()
                        || self.read_override.is_some()
                        || early >= MAX_EARLY_WOULDBLOCK
                    {
                        return Err(timeout_io_error("request read timeout"));
                    }
                    early += 1;
                }
                Err(err) => return Err(err),
            }
        }
    }
}

impl Write for DeadlineStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            self.effective_timeout(self.write_override)?;
            return Ok(0);
        }
        let mut early = 0u8;
        loop {
            let timeout = self.apply_write_timeout()?;
            match self.inner.write(buf) {
                Ok(n) => return Ok(n),
                Err(err) if err.kind() == io::ErrorKind::TimedOut => {
                    return Err(timeout_io_error("request write timeout"));
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock && timeout.is_some() => {
                    if self.deadline.is_expired()
                        || self.write_override.is_some()
                        || early >= MAX_EARLY_WOULDBLOCK
                    {
                        return Err(timeout_io_error("request write timeout"));
                    }
                    early += 1;
                }
                Err(err) => return Err(err),
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl IoStream for DeadlineStream {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        if timeout == Some(Duration::ZERO) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot set a zero read timeout",
            ));
        }
        self.read_override = timeout;
        self.last_read = None;
        Ok(())
    }

    fn set_write_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        if timeout == Some(Duration::ZERO) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot set a zero write timeout",
            ));
        }
        self.write_override = timeout;
        self.last_write = None;
        Ok(())
    }
}

/// Yields already-buffered prefix bytes before delegating reads to `inner`.
pub(crate) struct PrefixedStream<S> {
    prefix: Vec<u8>,
    pos: usize,
    inner: S,
}

impl<S> PrefixedStream<S> {
    pub(crate) fn new(prefix: Vec<u8>, inner: S) -> Self {
        Self {
            prefix,
            pos: 0,
            inner,
        }
    }
}

impl<S: Read> Read for PrefixedStream<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos < self.prefix.len() {
            let take = buf.len().min(self.prefix.len() - self.pos);
            buf[..take].copy_from_slice(&self.prefix[self.pos..self.pos + take]);
            self.pos += take;
            if self.pos == self.prefix.len() {
                self.prefix = Vec::new();
                self.pos = 0;
            }
            return Ok(take);
        }
        self.inner.read(buf)
    }
}

impl<S: Write> Write for PrefixedStream<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<S: IoStream> IoStream for PrefixedStream<S> {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.inner.set_read_timeout(timeout)
    }

    fn set_write_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.inner.set_write_timeout(timeout)
    }
}

enum BodyInner {
    Empty,
    Fixed {
        stream: PrefixedStream<Box<dyn IoStream>>,
        remaining: u64,
        failed: bool,
    },
    Chunked(Box<ChunkedReader<PrefixedStream<Box<dyn IoStream>>>>),
    UntilEof(PrefixedStream<Box<dyn IoStream>>),
}

/// Streaming reader over an HTTP/1.1 response body.
pub struct BodyReader {
    inner: BodyInner,
}

impl fmt::Debug for BodyReader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.inner {
            BodyInner::Empty => f.write_str("BodyReader::Empty"),
            BodyInner::Fixed { remaining, .. } => f
                .debug_struct("BodyReader::Fixed")
                .field("remaining", remaining)
                .finish(),
            BodyInner::Chunked(reader) => {
                f.debug_tuple("BodyReader::Chunked").field(reader).finish()
            }
            BodyInner::UntilEof(_) => f.write_str("BodyReader::UntilEof"),
        }
    }
}

impl BodyReader {
    pub(crate) fn empty() -> Self {
        Self {
            inner: BodyInner::Empty,
        }
    }

    pub(crate) fn fixed(stream: PrefixedStream<Box<dyn IoStream>>, len: u64) -> Self {
        if len == 0 {
            return Self::empty();
        }
        Self {
            inner: BodyInner::Fixed {
                stream,
                remaining: len,
                failed: false,
            },
        }
    }

    pub(crate) fn chunked(
        stream: PrefixedStream<Box<dyn IoStream>>,
        max_chunk_line_bytes: usize,
        max_trailer_bytes: usize,
    ) -> Self {
        Self {
            inner: BodyInner::Chunked(Box::new(ChunkedReader::with_limits(
                stream,
                max_chunk_line_bytes,
                max_trailer_bytes,
            ))),
        }
    }

    pub(crate) fn until_eof(stream: PrefixedStream<Box<dyn IoStream>>) -> Self {
        Self {
            inner: BodyInner::UntilEof(stream),
        }
    }

    /// Sets a per-read idle timeout on the underlying stream (`None` clears it).
    ///
    /// Each read that yields bytes resets the timer. Any active global request deadline still
    /// applies as an upper bound.
    pub fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        if timeout == Some(Duration::ZERO) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot set a zero read timeout",
            ));
        }
        match &mut self.inner {
            BodyInner::Empty => Ok(()),
            BodyInner::Fixed { stream, .. } | BodyInner::UntilEof(stream) => {
                stream.set_read_timeout(timeout)
            }
            BodyInner::Chunked(reader) => reader.get_mut().set_read_timeout(timeout),
        }
    }
}

impl Read for BodyReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match &mut self.inner {
            BodyInner::Empty => Ok(0),
            BodyInner::Fixed {
                stream,
                remaining,
                failed,
            } => {
                if *failed {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "fixed-length response body already ended prematurely",
                    ));
                }
                if *remaining == 0 || buf.is_empty() {
                    return Ok(0);
                }
                let want = (*remaining).min(buf.len() as u64) as usize;
                match stream.read(&mut buf[..want]) {
                    Ok(0) => {
                        *failed = true;
                        Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            format!(
                                "unexpected EOF with {} bytes remaining in response body",
                                *remaining
                            ),
                        ))
                    }
                    Ok(n) if n > want => {
                        *failed = true;
                        Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("reader reported {n} bytes for a {want}-byte body buffer"),
                        ))
                    }
                    Ok(n) => {
                        *remaining -= n as u64;
                        Ok(n)
                    }
                    Err(err) => Err(err),
                }
            }
            BodyInner::Chunked(reader) => reader.read(buf),
            BodyInner::UntilEof(stream) => stream.read(buf),
        }
    }
}

pub(crate) fn write_all_retry(stream: &mut dyn Write, mut buf: &[u8]) -> Result<()> {
    while !buf.is_empty() {
        match stream.write(buf) {
            Ok(0) => {
                return Err(Error::Io(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "failed to write request bytes to stream",
                )));
            }
            Ok(n) if n > buf.len() => {
                return Err(Error::Io(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "writer reported {n} bytes for a {}-byte request buffer",
                        buf.len()
                    ),
                )));
            }
            Ok(n) => buf = &buf[n..],
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(Error::from(err)),
        }
    }
    loop {
        match stream.flush() {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(Error::from(err)),
        }
    }
}

fn timeout_io_error(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, msg)
}
