//! Error types returned by OS entropy calls and UUID parsing.

#![forbid(unsafe_code)]

use core::fmt;

/// Error returned when filling a buffer from the operating system's entropy source fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntropyError {
    /// No OS entropy source is supported on this target (or no `wasm32` entropy hook is set).
    Unsupported,
    /// The operating system entropy call failed with the reported platform error code.
    ///
    /// On Unix this holds `errno`; on platforms that report failure without an error code this
    /// holds `0`.
    Os(i32),
    /// The OS entropy source returned an invalid or zero-length read.
    Unavailable,
}

impl fmt::Display for EntropyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => f.write_str("OS entropy source is unsupported on this target"),
            Self::Os(0) => f.write_str("OS entropy source reported failure"),
            Self::Os(code) => write!(f, "OS entropy call failed with error code {code}"),
            Self::Unavailable => {
                f.write_str("OS entropy source returned an invalid or empty read")
            }
        }
    }
}

impl core::error::Error for EntropyError {}

#[cfg(feature = "std")]
impl From<EntropyError> for std::io::Error {
    fn from(err: EntropyError) -> Self {
        match err {
            EntropyError::Unsupported => Self::new(std::io::ErrorKind::Unsupported, err),
            EntropyError::Os(code) if code != 0 => Self::from_raw_os_error(code),
            EntropyError::Os(_) | EntropyError::Unavailable => Self::other(err),
        }
    }
}

/// Error returned when parsing a canonical hyphenated UUID string fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UuidError {
    /// Input byte length was not 36 (`8-4-4-4-12` ASCII form).
    InvalidLength {
        /// Actual UTF-8 byte length of the input.
        found: usize,
    },
    /// Expected an ASCII `'-'` separator at byte offset `index`.
    InvalidHyphen {
        /// Byte offset where `'-'` was expected.
        index: usize,
    },
    /// Encountered a non-ASCII or non-hexadecimal byte at byte offset `index`.
    InvalidHexByte {
        /// Byte offset of the rejected byte.
        index: usize,
    },
}

impl fmt::Display for UuidError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLength { found } => {
                write!(f, "invalid UUID byte length: expected 36, found {found}")
            }
            Self::InvalidHyphen { index } => {
                write!(f, "expected ASCII '-' separator in UUID at byte offset {index}")
            }
            Self::InvalidHexByte { index } => {
                write!(f, "invalid ASCII hex byte in UUID at byte offset {index}")
            }
        }
    }
}

impl core::error::Error for UuidError {}
