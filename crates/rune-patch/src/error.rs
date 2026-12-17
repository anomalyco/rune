//! Typed error reporting for binary diffing and patching.

use core::fmt;

/// Error returned when creating or applying a `bidiff` / `bipatch` stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PatchError {
    /// Patch stream ended before the header, varint, or record payload completed.
    UnexpectedEof,
    /// Patch header did not begin with the expected little-endian magic `0xB1DF`.
    WrongMagic {
        /// Expected magic value (`0xB1DF`).
        expected: u32,
        /// Actual little-endian magic read from the stream.
        actual: u32,
    },
    /// Patch header did not carry the expected little-endian version `0x1000`.
    WrongVersion {
        /// Expected version value (`0x1000`).
        expected: u32,
        /// Actual little-endian version read from the stream.
        actual: u32,
    },
    /// Encoded varint exceeded 64 bits or 10 bytes.
    VarintOverflow,
    /// An `add` record attempted to read past the end of the base input.
    OldOutOfBounds,
    /// A `seek` offset moved the base cursor below zero or past the end of the base input.
    SeekOutOfBounds,
    /// Output would exceed the configured byte cap (`needed: None` on `u64` overflow).
    OutputLimitExceeded {
        /// Required total output byte count, if representable in `u64`.
        needed: Option<u64>,
        /// Configured maximum output byte count.
        max: u64,
    },
    /// Streaming reader was polled again after a previous fatal error.
    ReaderFailed,
    /// Diff parameters were invalid (zero `sort_partitions` or zero `scan_chunk_size`).
    InvalidParams,
    /// Base input exceeded the maximum suffix-array length (`u32::MAX - 1` bytes).
    InputTooLarge,
    /// A [`Match`](crate::Match) passed to [`Translator`](crate::Translator) fell out of bounds.
    InvalidMatch,
    /// A fallible allocation (`try_reserve` / `try_reserve_exact`) failed.
    OutOfMemory,
}

impl fmt::Display for PatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => f.write_str("unexpected end of binary patch stream"),
            Self::WrongMagic { expected, actual } => {
                write!(
                    f,
                    "wrong patch magic: expected 0x{expected:X}, got 0x{actual:X}"
                )
            }
            Self::WrongVersion { expected, actual } => {
                write!(
                    f,
                    "wrong patch version: expected 0x{expected:X}, got 0x{actual:X}"
                )
            }
            Self::VarintOverflow => f.write_str("varint overflow in binary patch stream"),
            Self::OldOutOfBounds => f.write_str("patch add record exceeded base input bounds"),
            Self::SeekOutOfBounds => f.write_str("patch seek moved base cursor out of bounds"),
            Self::OutputLimitExceeded {
                needed: Some(needed),
                max,
            } => {
                write!(
                    f,
                    "patched output ({needed} bytes) exceeds limit ({max} bytes)"
                )
            }
            Self::OutputLimitExceeded { needed: None, max } => {
                write!(
                    f,
                    "patched output size overflowed u64 (limit {max} bytes)"
                )
            }
            Self::ReaderFailed => f.write_str("patch reader previously encountered a fatal error"),
            Self::InvalidParams => {
                f.write_str("sort_partitions and scan_chunk_size must be at least 1")
            }
            Self::InputTooLarge => {
                f.write_str("base input exceeds maximum suffix-array length (u32::MAX - 1 bytes)")
            }
            Self::InvalidMatch => f.write_str("diff match ranges fall outside input buffers"),
            Self::OutOfMemory => f.write_str("out of memory while allocating patch buffer"),
        }
    }
}

impl core::error::Error for PatchError {}

#[cfg(feature = "std")]
impl From<PatchError> for std::io::Error {
    fn from(err: PatchError) -> Self {
        let kind = match err {
            PatchError::UnexpectedEof => std::io::ErrorKind::UnexpectedEof,
            PatchError::OutOfMemory => std::io::ErrorKind::OutOfMemory,
            PatchError::InvalidParams | PatchError::InvalidMatch => {
                std::io::ErrorKind::InvalidInput
            }
            _ => std::io::ErrorKind::InvalidData,
        };
        Self::new(kind, err)
    }
}
