//! Error types and fallible `alloc` helpers for Brotli decompression.

use alloc::vec::Vec;
use core::fmt;

/// Default maximum decompressed output size (64 MiB) used by `Decompressor::new`.
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 64 * 1024 * 1024;

/// Default maximum buffered compressed input size (64 MiB) used by `Decompressor::new`.
pub const DEFAULT_MAX_COMPRESSED_BYTES: usize = 64 * 1024 * 1024;

/// Error returned while validating or decompressing an RFC 7932 Brotli stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrotliError {
    /// Input ended before the stream header, meta-block, or symbol completed.
    UnexpectedEof,
    /// Stream header encoded the reserved window-bits pattern (`0x11`).
    InvalidWindowBits,
    /// Non-zero padding bits appeared before an uncompressed/metadata block or at stream end.
    InvalidPadding,
    /// Meta-block header set a reserved bit or used a redundant (exuberant) zero nibble.
    InvalidHeader,
    /// Simple or complex prefix code was out of range, duplicated, incomplete, or oversubscribed.
    InvalidHuffmanTree,
    /// Context map zero-run length exceeded the declared context map size.
    InvalidContextMap,
    /// Decoded output exceeded the meta-block length or attempted an invalid block switch.
    InvalidBlockLength,
    /// Back-reference distance was non-positive, exceeded the format cap, or had an invalid
    /// static-dictionary word length.
    InvalidDistance,
    /// Static-dictionary reference selected a transform index outside `0..121`.
    InvalidTransform,
    /// Buffered compressed input exceeded the configured byte limit.
    InputLimitExceeded {
        /// Configured maximum compressed input length in bytes.
        limit: usize,
    },
    /// Decompressed output would exceed the configured byte cap (`needed: None` on `usize`
    /// overflow).
    OutputLimitExceeded {
        /// Total output length required, if it fits in `usize`.
        needed: Option<usize>,
    },
    /// Allocator could not reserve the memory required for decoding tables or output.
    OutOfMemory,
}

impl fmt::Display for BrotliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => f.write_str("unexpected end of Brotli input"),
            Self::InvalidWindowBits => f.write_str("invalid or reserved Brotli window bits"),
            Self::InvalidPadding => f.write_str("non-zero padding bits in Brotli stream"),
            Self::InvalidHeader => f.write_str("invalid Brotli meta-block header"),
            Self::InvalidHuffmanTree => {
                f.write_str("invalid, incomplete, or oversubscribed Brotli prefix code")
            }
            Self::InvalidContextMap => f.write_str("invalid Brotli context map run length"),
            Self::InvalidBlockLength => f.write_str("invalid Brotli block or meta-block length"),
            Self::InvalidDistance => f.write_str("invalid Brotli back-reference distance"),
            Self::InvalidTransform => f.write_str("invalid Brotli static-dictionary transform"),
            Self::InputLimitExceeded { limit } => {
                write!(f, "compressed Brotli input exceeded configured limit ({limit} bytes)")
            }
            Self::OutputLimitExceeded { needed: Some(n) } => {
                write!(f, "decompressed output ({n} bytes) exceeded configured limit")
            }
            Self::OutputLimitExceeded { needed: None } => {
                f.write_str("decompressed output size overflowed usize")
            }
            Self::OutOfMemory => f.write_str("out of memory while decoding Brotli stream"),
        }
    }
}

impl core::error::Error for BrotliError {}

#[cfg(feature = "std")]
impl From<BrotliError> for std::io::Error {
    fn from(err: BrotliError) -> Self {
        let kind = match err {
            BrotliError::UnexpectedEof => std::io::ErrorKind::UnexpectedEof,
            BrotliError::OutOfMemory => std::io::ErrorKind::OutOfMemory,
            _ => std::io::ErrorKind::InvalidData,
        };
        Self::new(kind, err)
    }
}

#[inline]
pub(crate) fn try_vec_zeroed<T: Copy + Default>(len: usize) -> Result<Vec<T>, BrotliError> {
    let mut vec = Vec::new();
    vec.try_reserve_exact(len)
        .map_err(|_| BrotliError::OutOfMemory)?;
    vec.resize(len, T::default());
    Ok(vec)
}

#[inline]
pub(crate) fn try_vec_with_capacity<T>(cap: usize) -> Result<Vec<T>, BrotliError> {
    let mut vec = Vec::new();
    vec.try_reserve_exact(cap)
        .map_err(|_| BrotliError::OutOfMemory)?;
    Ok(vec)
}
