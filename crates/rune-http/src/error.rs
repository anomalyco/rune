//! Error types returned by `rune-http`.

use std::fmt;
use std::io;

/// Convenience alias for `std::result::Result<T, Error>`.
pub type Result<T> = std::result::Result<T, Error>;

/// Failure encountered while building, sending, or parsing an HTTP/1.1 request or response.
#[derive(Debug)]
pub enum Error {
    /// Hostname resolution failed or returned no socket addresses.
    Dns(String),
    /// Establishing a TCP connection to the origin host failed.
    Connect(String),
    /// A connect, header, or global request deadline expired.
    Timeout(String),
    /// A TLS connector was missing or reported a handshake/transport failure.
    Tls(String),
    /// An underlying I/O error other than a timeout occurred.
    Io(io::Error),
    /// The request URL was malformed, used an unsupported scheme, or contained disallowed bytes.
    InvalidUrl(String),
    /// An outgoing header name, value, or managed framing header was invalid.
    InvalidHeader(String),
    /// The peer returned a malformed, unsupported, or ambiguous HTTP/1.1 response.
    InvalidResponse(String),
    /// The number of headers exceeded the configured maximum.
    TooManyHeaders { count: usize, max: usize },
    /// The serialized header block exceeded the configured byte maximum.
    HeaderTooLarge { size: usize, max: usize },
    /// Proxy configuration was invalid or the proxy failed or rejected `CONNECT`.
    ProxyFailed(String),
    /// A redirect was rejected or could not be followed by caller policy.
    Redirect {
        status: u16,
        location: Option<String>,
    },
}

impl Error {
    /// Returns `true` when this error represents an expired timeout or `io::ErrorKind::TimedOut`.
    pub fn is_timeout(&self) -> bool {
        match self {
            Self::Timeout(_) => true,
            Self::Io(err) => err.kind() == io::ErrorKind::TimedOut,
            _ => false,
        }
    }

    /// Returns `true` when this error originated from the TLS layer.
    pub fn is_tls(&self) -> bool {
        matches!(self, Self::Tls(_))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dns(msg) => write!(f, "DNS resolution failed: {msg}"),
            Self::Connect(msg) => write!(f, "TCP connect failed: {msg}"),
            Self::Timeout(msg) => write!(f, "HTTP timeout: {msg}"),
            Self::Tls(msg) => write!(f, "TLS error: {msg}"),
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::InvalidUrl(msg) => write!(f, "invalid URL: {msg}"),
            Self::InvalidHeader(msg) => write!(f, "invalid header: {msg}"),
            Self::InvalidResponse(msg) => write!(f, "invalid HTTP response: {msg}"),
            Self::TooManyHeaders { count, max } => {
                write!(f, "too many headers ({count}, limit {max})")
            }
            Self::HeaderTooLarge { size, max } => {
                write!(f, "header block too large ({size} bytes, limit {max} bytes)")
            }
            Self::ProxyFailed(msg) => write!(f, "HTTP proxy failed: {msg}"),
            Self::Redirect { status, location } => match location {
                Some(loc) => write!(f, "HTTP redirect {status} to {loc}"),
                None => write!(f, "HTTP redirect {status}"),
            },
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        if err.kind() == io::ErrorKind::TimedOut {
            Self::Timeout(err.to_string())
        } else {
            Self::Io(err)
        }
    }
}
