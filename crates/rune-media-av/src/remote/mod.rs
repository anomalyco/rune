//! HTTP `Range` remote media streaming with bounded chunk caching, seek coalescing, and
//! offline/reconnect resilience.
//!
//! [`HttpRangeStream`] implements [`crate::ByteStream`] over a pluggable [`RangeFetcher`]
//! transport trait so [`crate::Player`], [`crate::Thumbnails`], and [`crate::probe_media`] can
//! stream, scrub, and decode remote media with zero local file copy and without pulling a native
//! HTTP/TLS crate into `rune-media-av`.
//!
//! # Guarantees
//! - **Security:** strict `http`/`https` URL validation ([`ValidatedUrl`], [`UrlPolicy`]), SSRF
//!   blocking for loopback/private/link-local/metadata addresses (with opt-in local-dev policy),
//!   bounded redirect hops ([`RedirectGuard`]) with no `https -> http` downgrade and automatic
//!   cross-origin credential stripping, header CRLF/smuggling rejection, and redacted `Debug`.
//! - **Protocol safety:** RFC 9110 `Range` / `Content-Range` parsing and validation
//!   ([`ByteRange`], [`ContentRange`]), strong `ETag` / `Last-Modified` consistency checks
//!   ([`ResourceValidators`]), partial-read sub-range retry, and strict payload size ceilings on
//!   both `206 Partial Content` and `200 OK` responses.
//! - **Bounded caching & scrubbing:** fixed-size chunk LRU cache ([`ChunkCache`]) with strict
//!   in-memory byte and chunk ceilings, optional disk-backed spill with bounded disk budget, and
//!   seek/lookahead coalescing ([`SeekCoalescer`]).
//! - **Reconnect & offline resilience:** explicit transport state machine ([`TransportMachine`],
//!   [`TransportState`]) with bounded exponential backoff ([`ReconnectPolicy`]), cancellation
//!   without wedging decoder threads, stale-while-offline reads for cached byte ranges, and clean
//!   recovery back to [`TransportState::Connected`] after transient drops.

mod cache;
mod fetch;
mod prefetch;
mod probe;
mod protocol;
mod state;
mod stream;
mod url;

#[cfg(test)]
mod cache_tests;
#[cfg(test)]
mod protocol_tests;
#[cfg(test)]
mod stream_tests;
#[cfg(test)]
mod url_tests;

pub use cache::ChunkCache;
pub use cache::ChunkCacheConfig;
pub use cache::ChunkCacheStats;
pub use cache::ChunkInsertOutcome;
pub use cache::DEFAULT_CHUNK_SIZE;
pub use cache::DEFAULT_MAX_CHUNKS;
pub use cache::DEFAULT_MAX_DISK_BYTES;
pub use cache::DEFAULT_MAX_MEMORY_BYTES;
pub use cache::MAX_CHUNK_SIZE;
pub use cache::MIN_CHUNK_SIZE;
pub use prefetch::PrefetchConfig;
pub use prefetch::PrefetchPlan;
pub use prefetch::RangeSpan;
pub use prefetch::SeekCoalescer;
pub use prefetch::coalesce_spans;
pub use protocol::ByteRange;
pub use protocol::ContentRange;
pub use protocol::ResourceValidators;
pub use protocol::parse_retry_after_secs;
pub use state::ReconnectDecision;
pub use state::ReconnectPolicy;
pub use state::RemoteClock;
pub use state::SystemClock;
pub use state::TransportMachine;
pub use state::TransportSnapshot;
pub use state::TransportState;
pub use fetch::FetchError;
pub use fetch::FetchErrorKind;
pub use fetch::FetchMethod;
pub use fetch::FetchRequest;
pub use fetch::FetchResponse;
pub use fetch::HttpRangeConfig;
pub use fetch::RangeFetcher;
pub use probe::HttpRangeStreamBuilder;
pub use stream::HttpRangeStream;
pub use url::MAX_REDIRECTS_CAP;
pub use url::RedirectGuard;
pub use url::RedirectStep;
pub use url::UrlPolicy;
pub use url::UrlScheme;
pub use url::ValidatedUrl;

use std::fmt;
use std::io;

/// Error returned when validating, opening, or reading from a remote HTTP `Range` stream.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RemoteError {
    /// The URL was empty, malformed, too long, or used a forbidden scheme (anything other than
    /// `http` or `https`, or `http` when HTTPS-only policy is active).
    InvalidUrl(String),
    /// The URL target host or IP address is blocked by [`UrlPolicy`] SSRF / allowlist rules.
    BlockedHost(String),
    /// A redirect exceeded the hop ceiling, formed a loop, downgraded `https` to `http`, or
    /// pointed to a disallowed target.
    RedirectRejected(String),
    /// A caller-supplied HTTP header name or value was malformed or reserved.
    InvalidHeader(String),
    /// A configuration parameter (chunk size, cache budget, prefetch window, timeout) was out of
    /// bounds.
    InvalidConfig(String),
    /// A byte range or `Content-Range` header was malformed, empty, overflowed, or did not match
    /// the requested range.
    InvalidRange(String),
    /// The server returned a response exceeding the configured byte ceiling.
    PayloadTooLarge {
        /// Bytes observed or advertised by the server.
        actual: u64,
        /// Configured hard byte ceiling.
        limit: u64,
    },
    /// The remote resource changed mid-stream (`ETag` or `Last-Modified` mismatch, or `412`).
    ValidatorMismatch {
        /// Previously pinned validator value.
        expected: String,
        /// Conflicting validator value returned by the server.
        actual: String,
    },
    /// The total byte length advertised by the server changed across requests.
    SizeMismatch {
        /// Previously known total length in bytes.
        expected: u64,
        /// Newly reported total length in bytes.
        actual: u64,
    },
    /// The server refused byte-range requests (`Accept-Ranges: none` or unsupported `200 OK`
    /// fallback when range support is required).
    RangeUnsupported(String),
    /// Non-retryable HTTP status code returned by the origin server.
    HttpStatus {
        /// HTTP status code (for example `403`, `404`, `410`).
        status: u16,
    },
    /// Transient transport failure persisted past the configured reconnect window or attempt cap.
    Offline {
        /// Human-readable description of the last failure.
        reason: String,
        /// Elapsed milliseconds spent offline during this outage.
        offline_elapsed_ms: u64,
    },
    /// Underlying transport reported a non-retryable failure (such as TLS verification failure).
    Transport(String),
    /// The stream or active read was cancelled.
    Cancelled,
    /// Optional disk cache storage failed with a filesystem error.
    DiskCache(String),
}

impl RemoteError {
    /// Converts this error into an [`io::Error`] suitable for [`crate::ByteStream::read_at`].
    #[must_use]
    pub fn into_io_error(self) -> io::Error {
        let kind = match &self {
            Self::Cancelled => io::ErrorKind::Interrupted,
            Self::Offline { .. } => io::ErrorKind::TimedOut,
            Self::BlockedHost(_) | Self::RedirectRejected(_) => io::ErrorKind::PermissionDenied,
            Self::InvalidUrl(_) | Self::InvalidHeader(_) | Self::InvalidConfig(_) => {
                io::ErrorKind::InvalidInput
            }
            Self::InvalidRange(_)
            | Self::PayloadTooLarge { .. }
            | Self::ValidatorMismatch { .. }
            | Self::SizeMismatch { .. } => io::ErrorKind::InvalidData,
            Self::RangeUnsupported(_) => io::ErrorKind::Unsupported,
            Self::HttpStatus { status } if *status == 404 || *status == 410 => {
                io::ErrorKind::NotFound
            }
            Self::HttpStatus { status } if *status == 401 || *status == 403 => {
                io::ErrorKind::PermissionDenied
            }
            Self::HttpStatus { .. } | Self::Transport(_) | Self::DiskCache(_) => {
                io::ErrorKind::Other
            }
        };
        io::Error::new(kind, self)
    }
}

impl fmt::Display for RemoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(msg) => write!(f, "invalid remote media URL: {msg}"),
            Self::BlockedHost(msg) => write!(f, "remote host blocked by URL policy: {msg}"),
            Self::RedirectRejected(msg) => write!(f, "remote redirect rejected: {msg}"),
            Self::InvalidHeader(msg) => write!(f, "invalid HTTP header: {msg}"),
            Self::InvalidConfig(msg) => write!(f, "invalid remote stream configuration: {msg}"),
            Self::InvalidRange(msg) => write!(f, "invalid HTTP byte range: {msg}"),
            Self::PayloadTooLarge { actual, limit } => {
                write!(f, "remote response too large ({actual} bytes exceeds {limit}-byte limit)")
            }
            Self::ValidatorMismatch { expected, actual } => {
                write!(f, "remote resource changed mid-stream (expected {expected}, got {actual})")
            }
            Self::SizeMismatch { expected, actual } => {
                write!(f, "remote stream size changed (expected {expected} bytes, got {actual})")
            }
            Self::RangeUnsupported(msg) => write!(f, "HTTP byte ranges unsupported: {msg}"),
            Self::HttpStatus { status } => write!(f, "remote server returned HTTP {status}"),
            Self::Offline { reason, offline_elapsed_ms } => {
                write!(f, "remote stream offline after {offline_elapsed_ms}ms: {reason}")
            }
            Self::Transport(msg) => write!(f, "remote transport error: {msg}"),
            Self::Cancelled => f.write_str("remote media stream cancelled"),
            Self::DiskCache(msg) => write!(f, "remote disk cache error: {msg}"),
        }
    }
}

impl std::error::Error for RemoteError {}

impl From<RemoteError> for io::Error {
    fn from(err: RemoteError) -> Self {
        err.into_io_error()
    }
}
