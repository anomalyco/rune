//! Unified D-Bus error types, FDO constants, and server-side [`MethodError`].

use std::borrow::Cow;
use std::fmt;

/// Result alias for `rune-dbus` wire, transport, and RPC operations.
pub type Result<T> = core::result::Result<T, Error>;

/// Standard `org.freedesktop.DBus` constants and handler result alias.
pub mod fdo {
    /// Result alias for D-Bus interface method and property handlers.
    pub type Result<T> = core::result::Result<T, crate::MethodError>;

    pub const REQUEST_NAME_ALLOW_REPLACEMENT: u32 = 1 << 0;
    pub const REQUEST_NAME_REPLACE_EXISTING: u32 = 1 << 1;
    pub const REQUEST_NAME_DO_NOT_QUEUE: u32 = 1 << 2;

    pub const REQUEST_NAME_REPLY_PRIMARY_OWNER: u32 = 1;
    pub const REQUEST_NAME_REPLY_IN_QUEUE: u32 = 2;
    pub const REQUEST_NAME_REPLY_EXISTS: u32 = 3;
    pub const REQUEST_NAME_REPLY_ALREADY_OWNER: u32 = 4;

    pub const RELEASE_NAME_REPLY_RELEASED: u32 = 1;
    pub const RELEASE_NAME_REPLY_NON_EXISTENT: u32 = 2;
    pub const RELEASE_NAME_REPLY_NOT_OWNER: u32 = 3;

    pub const ERR_FAILED: &str = "org.freedesktop.DBus.Error.Failed";
    pub const ERR_INVALID_ARGS: &str = "org.freedesktop.DBus.Error.InvalidArgs";
    pub const ERR_UNKNOWN_OBJECT: &str = "org.freedesktop.DBus.Error.UnknownObject";
    pub const ERR_UNKNOWN_INTERFACE: &str = "org.freedesktop.DBus.Error.UnknownInterface";
    pub const ERR_UNKNOWN_METHOD: &str = "org.freedesktop.DBus.Error.UnknownMethod";
    pub const ERR_UNKNOWN_PROPERTY: &str = "org.freedesktop.DBus.Error.UnknownProperty";
    pub const ERR_PROPERTY_READ_ONLY: &str = "org.freedesktop.DBus.Error.PropertyReadOnly";
    pub const ERR_NOT_SUPPORTED: &str = "org.freedesktop.DBus.Error.NotSupported";
    pub const ERR_SERVICE_UNKNOWN: &str = "org.freedesktop.DBus.Error.ServiceUnknown";
    pub const ERR_NAME_HAS_NO_OWNER: &str = "org.freedesktop.DBus.Error.NameHasNoOwner";
    pub const ERR_ACCESS_DENIED: &str = "org.freedesktop.DBus.Error.AccessDenied";
    pub const ERR_LIMITS_EXCEEDED: &str = "org.freedesktop.DBus.Error.LimitsExceeded";
}

/// Errors produced by D-Bus wire encoding/decoding, transport I/O, or remote peers.
#[derive(Debug)]
pub enum Error {
    /// I/O failure or peer disconnect (`EPIPE`, `ECONNRESET`, `UnexpectedEof`).
    Io(std::io::Error),
    /// Timed out waiting for connect, SASL handshake, RPC reply, or signal.
    TimedOut,
    /// Cancelled via an external wakeup FD while waiting.
    Cancelled,
    /// Invalid D-Bus address, SASL rejection, malformed wire frame, or type mismatch.
    Protocol(String),
    /// D-Bus `ERROR` reply message returned by the bus daemon or a remote peer.
    MethodError {
        name: String,
        message: Option<String>,
    },
}

impl Error {
    /// Returns the wire error name when this is [`Error::MethodError`].
    pub fn error_name(&self) -> Option<&str> {
        match self {
            Self::MethodError { name, .. } => Some(name.as_str()),
            _ => None,
        }
    }

    /// Returns `true` for I/O errors and unexpected disconnects.
    pub fn is_disconnect(&self) -> bool {
        matches!(self, Self::Io(_))
    }

    /// Returns `true` when a remote service, object, interface, or method is unavailable.
    pub fn is_service_unavailable(&self) -> bool {
        self.error_name().is_some_and(is_unavailable_error_name)
    }
}

/// Returns `true` for standard D-Bus and XDG portal error names indicating that a service,
/// object, interface, method, or property is unavailable.
pub fn is_unavailable_error_name(name: &str) -> bool {
    matches!(
        name,
        "org.freedesktop.DBus.Error.ServiceUnknown"
            | "org.freedesktop.DBus.Error.NameHasNoOwner"
            | "org.freedesktop.DBus.Error.UnknownObject"
            | "org.freedesktop.DBus.Error.UnknownInterface"
            | "org.freedesktop.DBus.Error.UnknownMethod"
            | "org.freedesktop.DBus.Error.UnknownProperty"
            | "org.freedesktop.DBus.Error.NotSupported"
            | "org.freedesktop.DBus.Error.Spawn.ServiceNotFound"
            | "org.freedesktop.DBus.Error.Spawn.ExecFailed"
            | "org.freedesktop.DBus.Error.AccessDenied"
            | "org.freedesktop.portal.Error.NotFound"
    )
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "D-Bus I/O error: {err}"),
            Self::TimedOut => f.write_str("D-Bus operation timed out"),
            Self::Cancelled => f.write_str("D-Bus operation cancelled"),
            Self::Protocol(msg) => write!(f, "D-Bus protocol error: {msg}"),
            Self::MethodError { name, message: Some(msg) } => write!(f, "{name}: {msg}"),
            Self::MethodError { name, message: None } => f.write_str(name),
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

impl From<std::io::Error> for Error {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

/// Error returned by object-server [`crate::Interface`] handlers to emit a D-Bus `ERROR` reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MethodError {
    pub name: Cow<'static, str>,
    pub message: String,
}

impl MethodError {
    pub fn custom(name: impl Into<Cow<'static, str>>, msg: impl Into<String>) -> Self {
        Self { name: name.into(), message: msg.into() }
    }

    pub fn failed(msg: impl Into<String>) -> Self {
        Self { name: Cow::Borrowed(fdo::ERR_FAILED), message: msg.into() }
    }

    pub fn invalid_args(msg: impl Into<String>) -> Self {
        Self { name: Cow::Borrowed(fdo::ERR_INVALID_ARGS), message: msg.into() }
    }

    pub fn unknown_object(msg: impl Into<String>) -> Self {
        Self { name: Cow::Borrowed(fdo::ERR_UNKNOWN_OBJECT), message: msg.into() }
    }

    pub fn unknown_interface(msg: impl Into<String>) -> Self {
        Self { name: Cow::Borrowed(fdo::ERR_UNKNOWN_INTERFACE), message: msg.into() }
    }

    pub fn unknown_method(msg: impl Into<String>) -> Self {
        Self { name: Cow::Borrowed(fdo::ERR_UNKNOWN_METHOD), message: msg.into() }
    }

    pub fn unknown_property(msg: impl Into<String>) -> Self {
        Self { name: Cow::Borrowed(fdo::ERR_UNKNOWN_PROPERTY), message: msg.into() }
    }

    pub fn property_read_only(msg: impl Into<String>) -> Self {
        Self { name: Cow::Borrowed(fdo::ERR_PROPERTY_READ_ONLY), message: msg.into() }
    }

    pub fn not_supported(msg: impl Into<String>) -> Self {
        Self { name: Cow::Borrowed(fdo::ERR_NOT_SUPPORTED), message: msg.into() }
    }

    pub fn limits_exceeded(msg: impl Into<String>) -> Self {
        Self { name: Cow::Borrowed(fdo::ERR_LIMITS_EXCEEDED), message: msg.into() }
    }
}

impl fmt::Display for MethodError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.message.is_empty() {
            f.write_str(&self.name)
        } else {
            write!(f, "{}: {}", self.name, self.message)
        }
    }
}

impl std::error::Error for MethodError {}

impl From<Error> for MethodError {
    fn from(err: Error) -> Self {
        match err {
            Error::MethodError { name, message } => Self {
                name: Cow::Owned(name),
                message: message.unwrap_or_default(),
            },
            Error::Protocol(msg) => Self::invalid_args(msg),
            other => Self::failed(other.to_string()),
        }
    }
}