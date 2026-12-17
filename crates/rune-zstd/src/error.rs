//! Error types, decode safety limits, and fallible buffer reservation helpers.

use alloc::vec::Vec;
use core::fmt;

/// Minimum RFC 8878 `window_log` exponent (`2^10 = 1 KiB`).
pub const MIN_WINDOW_LOG: u32 = 10;

/// Maximum supported `window_log` exponent (`2^31 = 2 GiB`).
pub const MAX_WINDOW_LOG: u32 = 31;

/// Default maximum `window_log` accepted when decoding (`2^27 = 128 MiB`).
pub const DEFAULT_MAX_WINDOW_LOG: u32 = 27;

/// Default maximum declared frame window size in bytes (`128 MiB`).
pub const DEFAULT_MAX_WINDOW_BYTES: u64 = 1u64 << DEFAULT_MAX_WINDOW_LOG;

/// Maximum uncompressed or compressed size of a single RFC 8878 block (`128 KiB`).
pub const MAX_BLOCK_SIZE: usize = 128 * 1024;

/// Default maximum number of consecutive zero-output frames (empty Zstd or skippable frames).
pub const DEFAULT_MAX_CONSECUTIVE_EMPTY_FRAMES: usize = 64;

/// Resource bounds enforced while decoding single or concatenated RFC 8878 Zstandard streams.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeLimits {
    /// Maximum cumulative output length in bytes (inclusive).
    pub max_output_bytes: usize,
    /// Maximum declared frame window size in bytes (inclusive).
    pub max_window_bytes: u64,
    /// Optional cap on total frames (Zstandard + skippable) processed in one stream.
    pub max_frames: Option<usize>,
    /// Optional cap on consecutive zero-output frames (default `Some(64)`).
    /// Resets to `0` whenever a frame emits at least one output byte.
    pub max_consecutive_empty_frames: Option<usize>,
}

impl DecodeLimits {
    /// Creates default limits capped at `max_output_bytes`, a `128 MiB` window, no total-frame
    /// cap, and `Some(64)` consecutive empty frames.
    #[inline]
    pub const fn new(max_output_bytes: usize) -> Self {
        Self {
            max_output_bytes,
            max_window_bytes: DEFAULT_MAX_WINDOW_BYTES,
            max_frames: None,
            max_consecutive_empty_frames: Some(DEFAULT_MAX_CONSECUTIVE_EMPTY_FRAMES),
        }
    }

    /// Sets the maximum declared window size in bytes.
    #[inline]
    pub const fn with_max_window_bytes(mut self, max_window_bytes: u64) -> Self {
        self.max_window_bytes = max_window_bytes;
        self
    }

    /// Sets the maximum declared window size to `1 << window_log` bytes.
    ///
    /// Passing `0` resets to [`DEFAULT_MAX_WINDOW_BYTES`]. Values outside
    /// [`MIN_WINDOW_LOG`]`..=`[`MAX_WINDOW_LOG`] return [`ZstdError::InvalidParameter`].
    #[inline]
    pub const fn with_window_log_max(mut self, window_log: u32) -> Result<Self, ZstdError> {
        if window_log == 0 {
            self.max_window_bytes = DEFAULT_MAX_WINDOW_BYTES;
            return Ok(self);
        }
        if window_log < MIN_WINDOW_LOG || window_log > MAX_WINDOW_LOG {
            return Err(ZstdError::InvalidParameter);
        }
        self.max_window_bytes = 1u64 << window_log;
        Ok(self)
    }
}

impl Default for DecodeLimits {
    #[inline]
    fn default() -> Self {
        Self::new(usize::MAX)
    }
}

/// Error returned when validating, decompressing, or configuring a Zstandard stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZstdError {
    /// Input ended before the header, block, bitstream, or trailer completed.
    UnexpectedEof,
    /// Frame did not begin with the Zstandard magic (`0xFD2F_B528`) or a skippable magic.
    InvalidMagic(u32),
    /// Frame header descriptor set the reserved bit (bit 3).
    ReservedHeaderBit,
    /// Frame requested a non-zero external dictionary ID, which is not supported.
    UnsupportedDictionary,
    /// Declared frame window size exceeded `DecodeLimits::max_window_bytes`.
    WindowSizeTooLarge {
        /// Window size declared by the frame header (or `Frame_Content_Size` in single-segment).
        window_size: u64,
        /// Configured maximum window size in bytes.
        max_window_bytes: u64,
    },
    /// Block header used reserved block type `3`.
    InvalidBlockType,
    /// Block size or decompressed block expansion exceeded `min(128 KiB, window_size)`.
    BlockSizeTooLarge {
        /// Observed block size in bytes.
        block_size: usize,
        /// Maximum permitted block size for this frame.
        max_block_size: usize,
    },
    /// Literals section header, length, or 4-stream jump table was malformed.
    InvalidLiterals,
    /// Treeless literals block appeared without a prior Huffman table in the same frame.
    MissingHuffmanTable,
    /// Huffman weight description, canonical tree, or literal stream was invalid.
    InvalidHuffmanTable,
    /// FSE normalized-count header or decoding table was invalid.
    InvalidFseTable,
    /// Sequences section header, reserved mode bits, symbol code, or literal length was invalid.
    InvalidSequences,
    /// Repeat sequence compression mode appeared without a prior table in the same frame.
    MissingSequenceTable,
    /// Match offset was zero, exceeded emitted frame bytes, or exceeded `window_size`.
    InvalidOffset,
    /// Reverse bitstream was missing its sentinel `1` bit.
    MalformedBitstream,
    /// Sequence bitstream contained unconsumed trailing bits after the last sequence.
    TrailingBitstream,
    /// Decompressed frame length did not match the declared `Frame_Content_Size`.
    ContentSizeMismatch {
        /// `Frame_Content_Size` declared in the frame header.
        expected: u64,
        /// Actual decompressed byte count observed.
        actual: u64,
    },
    /// Trailing 32-bit `xxHash64` content checksum did not match the decompressed frame.
    ChecksumMismatch {
        /// Checksum read from the frame trailer.
        expected: u32,
        /// Checksum computed over the decompressed frame payload.
        actual: u32,
    },
    /// Decompressed output would exceed `DecodeLimits::max_output_bytes`.
    OutputLimitExceeded {
        /// Total required output length, or `None` on `usize` overflow.
        needed: Option<usize>,
    },
    /// Stream exceeded the configured total or consecutive empty frame limit.
    TooManyFrames,
    /// Caller supplied an out-of-range encoder or decoder parameter, or mutated it after start.
    InvalidParameter,
    /// Allocator could not satisfy a fallible buffer reservation.
    OutOfMemory,
}

impl fmt::Display for ZstdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::UnexpectedEof => f.write_str("unexpected end of Zstandard input"),
            Self::InvalidMagic(magic) => write!(f, "invalid Zstandard frame magic 0x{magic:08x}"),
            Self::ReservedHeaderBit => f.write_str("Zstandard frame header reserved bit is set"),
            Self::UnsupportedDictionary => {
                f.write_str("external Zstandard dictionaries are unsupported")
            }
            Self::WindowSizeTooLarge {
                window_size,
                max_window_bytes,
            } => write!(
                f,
                "Zstandard window size {window_size} exceeds limit {max_window_bytes}"
            ),
            Self::InvalidBlockType => f.write_str("invalid Zstandard block type (reserved 3)"),
            Self::BlockSizeTooLarge {
                block_size,
                max_block_size,
            } => write!(
                f,
                "Zstandard block size {block_size} exceeds limit {max_block_size}"
            ),
            Self::InvalidLiterals => f.write_str("malformed Zstandard literals section"),
            Self::MissingHuffmanTable => {
                f.write_str("treeless literals block without a previous Huffman table")
            }
            Self::InvalidHuffmanTable => f.write_str("invalid Zstandard Huffman table or stream"),
            Self::InvalidFseTable => f.write_str("invalid Zstandard FSE distribution table"),
            Self::InvalidSequences => f.write_str("malformed Zstandard sequences section"),
            Self::MissingSequenceTable => {
                f.write_str("repeat sequence table without a previous table in this frame")
            }
            Self::InvalidOffset => f.write_str("Zstandard match offset out of frame window"),
            Self::MalformedBitstream => {
                f.write_str("Zstandard reverse bitstream missing sentinel bit")
            }
            Self::TrailingBitstream => {
                f.write_str("unconsumed trailing bits in Zstandard sequence bitstream")
            }
            Self::ContentSizeMismatch { expected, actual } => write!(
                f,
                "Zstandard frame size mismatch: expected {expected} bytes, decoded {actual}"
            ),
            Self::ChecksumMismatch { expected, actual } => write!(
                f,
                "Zstandard content checksum mismatch: expected 0x{expected:08x}, got 0x{actual:08x}"
            ),
            Self::OutputLimitExceeded { needed: Some(n) } => {
                write!(f, "decompressed output ({n} bytes) exceeded configured limit")
            }
            Self::OutputLimitExceeded { needed: None } => {
                f.write_str("decompressed output size overflowed usize")
            }
            Self::TooManyFrames => f.write_str("Zstandard stream exceeded configured frame limit"),
            Self::InvalidParameter => f.write_str("invalid Zstandard codec parameter"),
            Self::OutOfMemory => f.write_str("out of memory allocating Zstandard buffer"),
        }
    }
}

impl core::error::Error for ZstdError {}

#[cfg(feature = "std")]
impl From<ZstdError> for std::io::Error {
    fn from(err: ZstdError) -> Self {
        let kind = match err {
            ZstdError::UnexpectedEof => std::io::ErrorKind::UnexpectedEof,
            ZstdError::OutOfMemory => std::io::ErrorKind::OutOfMemory,
            ZstdError::InvalidParameter => std::io::ErrorKind::InvalidInput,
            _ => std::io::ErrorKind::InvalidData,
        };
        Self::new(kind, err)
    }
}

/// Ensures `buf` can hold `additional` more bytes without exceeding `cap` total length or
/// capacity, using amortized doubling bounded by `cap` and fallible `try_reserve_exact`.
#[inline]
pub(crate) fn try_reserve_exact_cap(
    buf: &mut Vec<u8>,
    additional: usize,
    cap: usize,
) -> Result<(), ZstdError> {
    let needed = buf
        .len()
        .checked_add(additional)
        .ok_or(ZstdError::OutputLimitExceeded { needed: None })?;
    if needed > cap {
        return Err(ZstdError::OutputLimitExceeded {
            needed: Some(needed),
        });
    }
    if buf.capacity() >= needed {
        return Ok(());
    }
    let grow = buf.capacity().saturating_mul(2).max(needed).min(cap);
    if buf.try_reserve_exact(grow - buf.len()).is_err() {
        buf.try_reserve_exact(additional)
            .map_err(|_| ZstdError::OutOfMemory)?;
    }
    Ok(())
}

/// Ensures a freshly cleared `Vec<u8>` has capacity for at least `len` bytes using
/// `try_reserve_exact`.
#[inline]
pub(crate) fn try_reserve_exact_len(buf: &mut Vec<u8>, len: usize) -> Result<(), ZstdError> {
    if buf.capacity() >= len {
        return Ok(());
    }
    buf.try_reserve_exact(len - buf.len())
        .map_err(|_| ZstdError::OutOfMemory)
}

/// Fallibly allocates a `Vec<T>` filled with `len` copies of `elem`.
#[inline]
pub(crate) fn try_vec_elem<T: Clone>(elem: T, len: usize) -> Result<Vec<T>, ZstdError> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(|_| ZstdError::OutOfMemory)?;
    v.resize(len, elem);
    Ok(v)
}
