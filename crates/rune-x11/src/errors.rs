//! Error types for the direct `libxcb.so.1` X11 wire client.

use std::fmt;

/// Error returned when establishing or borrowing an X11 connection.
#[derive(Debug)]
pub enum ConnectError {
    /// `libxcb.so.1` could not be loaded via `dlopen`.
    LibxcbNotFound,
    /// The `DISPLAY` name contained an interior NUL byte.
    InvalidDisplayName,
    /// `xcb_connect` returned an error connection with the given `XCB_CONN_*` code.
    ConnectionFailed(i32),
    /// The reported default screen index is out of range of the connection setup.
    InvalidScreen,
    /// Failed to parse the X11 connection setup buffer.
    SetupParseFailed(ParseError),
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LibxcbNotFound => f.write_str("libxcb.so.1 not available"),
            Self::InvalidDisplayName => f.write_str("invalid X11 display name"),
            Self::ConnectionFailed(code) => write!(f, "xcb_connect failed (error {code})"),
            Self::InvalidScreen => f.write_str("X11 default screen missing"),
            Self::SetupParseFailed(err) => write!(f, "X11 setup parse failed: {err}"),
        }
    }
}

impl std::error::Error for ConnectError {}

/// Error returned when decoding an X11 wire buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// Input buffer ended before the expected wire structure finished.
    InsufficientData,
    /// Wire field contained an invalid or out-of-range value.
    InvalidValue,
    /// Integer conversion overflowed.
    ConversionFailed,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InsufficientData => f.write_str("insufficient X11 wire data"),
            Self::InvalidValue => f.write_str("invalid X11 wire value"),
            Self::ConversionFailed => f.write_str("X11 integer conversion failed"),
        }
    }
}

impl std::error::Error for ParseError {}

/// Transport-level error on an X11 connection.
#[derive(Debug)]
pub enum ConnectionError {
    /// Unclassified connection error.
    UnknownError,
    /// Requested X11 extension is not present on the server.
    UnsupportedExtension,
    /// Request exceeded the server's maximum request length.
    MaximumRequestLengthExceeded,
    /// File descriptor extraction failed on an FD-passing reply.
    FdPassingFailed,
    /// Wire decoding failed.
    ParseError(ParseError),
    /// Memory allocation failed.
    InsufficientMemory,
    /// Underlying I/O error.
    IoError(std::io::Error),
    /// X11 connection is closed or in an error state.
    ConnectionClosed,
}

impl From<ParseError> for ConnectionError {
    fn from(err: ParseError) -> Self {
        Self::ParseError(err)
    }
}

impl fmt::Display for ConnectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownError => f.write_str("unknown X11 connection error"),
            Self::UnsupportedExtension => f.write_str("unsupported X11 extension"),
            Self::MaximumRequestLengthExceeded => f.write_str("X11 request exceeds maximum length"),
            Self::FdPassingFailed => f.write_str("X11 reply FD passing failed"),
            Self::ParseError(err) => write!(f, "X11 parse error: {err}"),
            Self::InsufficientMemory => f.write_str("X11 insufficient memory"),
            Self::IoError(err) => write!(f, "X11 I/O error: {err}"),
            Self::ConnectionClosed => f.write_str("X11 connection closed"),
        }
    }
}

impl std::error::Error for ConnectionError {}

/// Decoded X11 protocol error kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    Request,
    Value,
    Window,
    Pixmap,
    Atom,
    Cursor,
    Font,
    Match,
    Drawable,
    Access,
    Alloc,
    Colormap,
    GContext,
    IDChoice,
    Name,
    Length,
    Implementation,
    ShmBadSeg,
    Unknown(u8),
}

impl ErrorKind {
    /// Maps a wire error code (plus optional MIT-SHM `first_error` base) to [`ErrorKind`].
    #[inline]
    pub const fn from_wire(error_code: u8, shm_first_error: Option<u8>) -> Self {
        if let Some(base) = shm_first_error
            && error_code == base
        {
            return Self::ShmBadSeg;
        }
        match error_code {
            1 => Self::Request,
            2 => Self::Value,
            3 => Self::Window,
            4 => Self::Pixmap,
            5 => Self::Atom,
            6 => Self::Cursor,
            7 => Self::Font,
            8 => Self::Match,
            9 => Self::Drawable,
            10 => Self::Access,
            11 => Self::Alloc,
            12 => Self::Colormap,
            13 => Self::GContext,
            14 => Self::IDChoice,
            15 => Self::Name,
            16 => Self::Length,
            17 => Self::Implementation,
            other => Self::Unknown(other),
        }
    }
}

/// Decoded X11 protocol error packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct X11Error {
    pub error_kind: ErrorKind,
    pub error_code: u8,
    pub sequence: u16,
    pub bad_value: u32,
    pub minor_opcode: u16,
    pub major_opcode: u8,
    pub extension_name: Option<String>,
    pub request_name: Option<&'static str>,
}

impl fmt::Display for X11Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "X11 error {:?} (code={}, major={}, minor={}, seq={}, resource={:#x})",
            self.error_kind,
            self.error_code,
            self.major_opcode,
            self.minor_opcode,
            self.sequence,
            self.bad_value,
        )
    }
}

impl std::error::Error for X11Error {}

/// Error returned while waiting for a reply or checking a void request.
#[derive(Debug)]
pub enum ReplyError {
    ConnectionError(ConnectionError),
    X11Error(X11Error),
}

impl From<ConnectionError> for ReplyError {
    fn from(err: ConnectionError) -> Self {
        Self::ConnectionError(err)
    }
}

impl From<ParseError> for ReplyError {
    fn from(err: ParseError) -> Self {
        Self::ConnectionError(ConnectionError::ParseError(err))
    }
}

impl fmt::Display for ReplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ConnectionError(err) => err.fmt(f),
            Self::X11Error(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for ReplyError {}

/// Error returned by operations that may both allocate an XID and wait for a reply/check.
#[derive(Debug)]
pub enum ReplyOrIdError {
    IdsExhausted,
    ConnectionError(ConnectionError),
    X11Error(X11Error),
}

impl From<ConnectionError> for ReplyOrIdError {
    fn from(err: ConnectionError) -> Self {
        Self::ConnectionError(err)
    }
}

impl From<ReplyError> for ReplyOrIdError {
    fn from(err: ReplyError) -> Self {
        match err {
            ReplyError::ConnectionError(e) => Self::ConnectionError(e),
            ReplyError::X11Error(e) => Self::X11Error(e),
        }
    }
}

impl fmt::Display for ReplyOrIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IdsExhausted => f.write_str("X11 XIDs exhausted"),
            Self::ConnectionError(err) => err.fmt(f),
            Self::X11Error(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for ReplyOrIdError {}