//! Typed error reporting for base64 encoding and decoding.

use core::fmt;

/// Error returned when decoding base64 input fails.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecodeError {
    /// An invalid byte was encountered at the given zero-based input offset.
    InvalidByte(usize, u8),
    /// Input length is invalid for base64 decoding (for example `1 mod 4`).
    InvalidLength(usize),
    /// The final data symbol carries non-zero trailing bits (RFC 4648 §3.5).
    InvalidLastSymbol(usize, u8),
    /// Padding `=` bytes were missing, unexpected, or had an invalid count.
    InvalidPadding,
    /// The caller-provided output slice is shorter than the decoded byte length.
    OutputSliceTooSmall,
    /// Allocating or extending the output buffer failed (out of memory or overflow).
    OutOfMemory,
}

/// Error returned when encoding into a caller-provided slice fails.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EncodeSliceError {
    /// The caller-provided output slice is shorter than the encoded byte length,
    /// or the encoded length overflows `usize`.
    OutputSliceTooSmall,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::InvalidByte(offset, byte) => {
                write!(f, "invalid base64 byte 0x{byte:02x} at offset {offset}")
            }
            Self::InvalidLength(len) => write!(f, "invalid base64 input length {len}"),
            Self::InvalidLastSymbol(offset, byte) => write!(
                f,
                "non-zero trailing bits in base64 byte 0x{byte:02x} at offset {offset}"
            ),
            Self::InvalidPadding => f.write_str("invalid base64 padding"),
            Self::OutputSliceTooSmall => {
                f.write_str("output slice is too small for decoded base64 data")
            }
            Self::OutOfMemory => f.write_str("out of memory while allocating base64 output buffer"),
        }
    }
}

impl core::error::Error for DecodeError {}

impl fmt::Display for EncodeSliceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::OutputSliceTooSmall => {
                f.write_str("output slice is too small for encoded base64 data")
            }
        }
    }
}

impl core::error::Error for EncodeSliceError {}

#[cold]
#[inline(never)]
pub(crate) fn invalid_byte(offset: usize, byte: u8) -> DecodeError {
    DecodeError::InvalidByte(offset, byte)
}

#[cold]
#[inline(never)]
pub(crate) fn invalid_length(len: usize) -> DecodeError {
    DecodeError::InvalidLength(len)
}

#[cold]
#[inline(never)]
pub(crate) fn invalid_last_symbol(offset: usize, byte: u8) -> DecodeError {
    DecodeError::InvalidLastSymbol(offset, byte)
}

#[cold]
#[inline(never)]
pub(crate) fn invalid_padding() -> DecodeError {
    DecodeError::InvalidPadding
}

#[cold]
#[inline(never)]
pub(crate) fn output_too_small() -> DecodeError {
    DecodeError::OutputSliceTooSmall
}

#[cold]
#[inline(never)]
pub(crate) fn out_of_memory() -> DecodeError {
    DecodeError::OutOfMemory
}

#[cold]
#[inline(never)]
pub(crate) fn encode_too_small() -> EncodeSliceError {
    EncodeSliceError::OutputSliceTooSmall
}
