//! Error types, decode budget limits, and fallible allocation helpers.

use alloc::vec::Vec;
use core::fmt;
use core::mem::size_of;

use rune_deflate::DeflateError;

/// Default maximum width or height in pixels accepted by [`ExrLimits::default`].
pub const DEFAULT_MAX_DIMENSION: u32 = 16_384;
/// Default maximum pixel count (`8192 * 8192`, 64 MiPx) accepted by [`ExrLimits::default`].
pub const DEFAULT_MAX_PIXELS: u64 = 8_192 * 8_192;
/// Default maximum single-buffer byte budget (256 MiB) accepted by [`ExrLimits::default`].
pub const DEFAULT_MAX_BYTES: usize = 256 * 1024 * 1024;
/// Default maximum channel count in a `chlist` attribute accepted by [`ExrLimits::default`].
pub const DEFAULT_MAX_CHANNELS: usize = 256;
/// Default maximum OpenEXR header byte length (2 MiB) accepted by [`ExrLimits::default`].
pub const DEFAULT_MAX_HEADER_BYTES: usize = 2 * 1024 * 1024;

/// Error returned when parsing, decoding, or encoding an OpenEXR image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExrError {
    /// Input ended before the header, offset table, or scanline block completed.
    UnexpectedEof,
    /// Input did not begin with the OpenEXR magic (`76 2f 31 01`).
    InvalidSignature,
    /// OpenEXR file version was not `2`.
    UnsupportedVersion(u8),
    /// OpenEXR version/flags header word set unknown or reserved flag bits.
    UnsupportedFlags(u32),
    /// Single-part tiled OpenEXR images are not supported.
    UnsupportedTiled,
    /// Deep-data OpenEXR images are not supported.
    UnsupportedDeep,
    /// Multi-part OpenEXR images are not supported.
    UnsupportedMultipart,
    /// Compression identifier is unknown or unsupported for the requested operation.
    UnsupportedCompression(u8),
    /// One or more channels used chroma subsampling (`x_sampling != 1` or `y_sampling != 1`).
    UnsupportedSubsampling,
    /// Header flags, attribute layout, types, duplicates, or required fields were invalid.
    InvalidHeader,
    /// Image or `Box2i` window dimensions were zero, inverted, or overflowed integer bounds.
    InvalidDimensions,
    /// Image contained none of the required `R`, `G`, `B`, or `Y` channels.
    MissingChannels,
    /// Offset table entry, chunk header, `y` coordinate, or compressed payload was malformed.
    InvalidData,
    /// Unexpected trailing bytes remained after a compressed chunk payload.
    TrailingData,
    /// Underlying zlib decompression failed.
    Deflate(DeflateError),
    /// Caller-supplied encode slice length did not match the expected sample count.
    InvalidBufferLength {
        /// Exact required sample count.
        expected: usize,
        /// Actual supplied sample count.
        actual: usize,
    },
    /// Encoder configuration (such as `RandomY`, non-finite metadata, or overflowing origin) was
    /// invalid.
    InvalidEncodeOptions,
    /// Window dimensions exceeded [`ExrLimits::max_width`] or [`ExrLimits::max_height`].
    DimensionsExceeded {
        /// Window width in pixels.
        width: u32,
        /// Window height in pixels.
        height: u32,
    },
    /// Window pixel count exceeded [`ExrLimits::max_pixels`].
    PixelsExceeded {
        /// Computed pixel count (`width * height`).
        pixels: u64,
        /// Configured maximum pixel count.
        max: u64,
    },
    /// Required allocation exceeded [`ExrLimits::max_bytes`] (or overflowed `usize` / `isize::MAX`).
    MemoryLimitExceeded {
        /// Required allocation in bytes, if it fits in `usize`.
        needed: Option<usize>,
        /// Configured maximum byte budget.
        max: usize,
    },
    /// Channel count exceeded [`ExrLimits::max_channels`].
    ChannelsExceeded {
        /// Configured maximum channel count.
        max: usize,
    },
    /// Header exceeded [`ExrLimits::max_header_bytes`].
    HeaderTooLarge {
        /// Configured maximum header byte length.
        max: usize,
    },
    /// Global allocator failed to satisfy a fallible reservation.
    OutOfMemory,
}

impl fmt::Display for ExrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => f.write_str("unexpected end of OpenEXR data"),
            Self::InvalidSignature => f.write_str("invalid OpenEXR file signature"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported OpenEXR version {v}"),
            Self::UnsupportedFlags(flags) => {
                write!(f, "unsupported OpenEXR header flags {flags:#010x}")
            }
            Self::UnsupportedTiled => f.write_str("tiled OpenEXR images are not supported"),
            Self::UnsupportedDeep => f.write_str("deep OpenEXR images are not supported"),
            Self::UnsupportedMultipart => f.write_str("multi-part OpenEXR images are not supported"),
            Self::UnsupportedCompression(c) => {
                write!(f, "unsupported OpenEXR compression mode {c}")
            }
            Self::UnsupportedSubsampling => {
                f.write_str("subsampled OpenEXR channels are not supported")
            }
            Self::InvalidHeader => f.write_str("invalid OpenEXR header"),
            Self::InvalidDimensions => f.write_str("invalid OpenEXR window dimensions"),
            Self::MissingChannels => f.write_str("OpenEXR image has no RGB or Y channels"),
            Self::InvalidData => f.write_str("invalid OpenEXR chunk or compressed data"),
            Self::TrailingData => f.write_str("unexpected trailing bytes in compressed chunk"),
            Self::Deflate(err) => write!(f, "OpenEXR zlib decompression failed: {err}"),
            Self::InvalidBufferLength { expected, actual } => {
                write!(f, "buffer length mismatch (expected {expected} samples, got {actual})")
            }
            Self::InvalidEncodeOptions => f.write_str("invalid OpenEXR encode options"),
            Self::DimensionsExceeded { width, height } => {
                write!(f, "OpenEXR dimensions {width}x{height} exceed configured limit")
            }
            Self::PixelsExceeded { pixels, max } => {
                write!(f, "OpenEXR pixel count {pixels} exceeds limit {max}")
            }
            Self::MemoryLimitExceeded { needed: Some(n), max } => {
                write!(f, "OpenEXR allocation ({n} bytes) exceeds limit ({max} bytes)")
            }
            Self::MemoryLimitExceeded { needed: None, max } => {
                write!(f, "OpenEXR allocation overflowed usize (limit {max} bytes)")
            }
            Self::ChannelsExceeded { max } => {
                write!(f, "OpenEXR channel count exceeds limit {max}")
            }
            Self::HeaderTooLarge { max } => {
                write!(f, "OpenEXR header exceeds limit ({max} bytes)")
            }
            Self::OutOfMemory => f.write_str("out of memory while allocating OpenEXR buffer"),
        }
    }
}

impl core::error::Error for ExrError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Deflate(err) => Some(err),
            _ => None,
        }
    }
}

impl From<DeflateError> for ExrError {
    #[inline]
    fn from(err: DeflateError) -> Self {
        match err {
            DeflateError::UnexpectedEof => Self::UnexpectedEof,
            DeflateError::OutOfMemory => Self::OutOfMemory,
            DeflateError::TrailingData => Self::TrailingData,
            other => Self::Deflate(other),
        }
    }
}

#[cfg(feature = "std")]
impl From<ExrError> for std::io::Error {
    fn from(err: ExrError) -> Self {
        let kind = match err {
            ExrError::UnexpectedEof => std::io::ErrorKind::UnexpectedEof,
            ExrError::OutOfMemory => std::io::ErrorKind::OutOfMemory,
            _ => std::io::ErrorKind::InvalidData,
        };
        Self::new(kind, err)
    }
}

/// Resource limits enforced before allocating decode buffers or scanning untrusted headers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExrLimits {
    /// Maximum allowed window width in pixels (inclusive).
    pub max_width: u32,
    /// Maximum allowed window height in pixels (inclusive).
    pub max_height: u32,
    /// Maximum allowed total pixel count `width * height` (inclusive).
    pub max_pixels: u64,
    /// Maximum allowed byte length of any allocated buffer or inflated chunk (inclusive).
    pub max_bytes: usize,
    /// Maximum allowed number of channels in `chlist` (inclusive).
    pub max_channels: usize,
    /// Maximum allowed byte offset reached while parsing the header (inclusive).
    pub max_header_bytes: usize,
}

impl Default for ExrLimits {
    #[inline]
    fn default() -> Self {
        Self {
            max_width: DEFAULT_MAX_DIMENSION,
            max_height: DEFAULT_MAX_DIMENSION,
            max_pixels: DEFAULT_MAX_PIXELS,
            max_bytes: DEFAULT_MAX_BYTES,
            max_channels: DEFAULT_MAX_CHANNELS,
            max_header_bytes: DEFAULT_MAX_HEADER_BYTES,
        }
    }
}

impl ExrLimits {
    /// Creates an [`ExrLimits`] with explicit dimension, pixel, byte, channel, and header caps.
    #[inline]
    pub const fn new(
        max_width: u32,
        max_height: u32,
        max_pixels: u64,
        max_bytes: usize,
        max_channels: usize,
        max_header_bytes: usize,
    ) -> Self {
        Self {
            max_width,
            max_height,
            max_pixels,
            max_bytes,
            max_channels,
            max_header_bytes,
        }
    }

    /// Creates limits with no explicit software ceiling beyond format bounds and `isize::MAX`.
    #[inline]
    pub const fn unlimited() -> Self {
        Self {
            max_width: u32::MAX,
            max_height: u32::MAX,
            max_pixels: u64::MAX,
            max_bytes: isize::MAX as usize,
            max_channels: usize::MAX,
            max_header_bytes: isize::MAX as usize,
        }
    }

    /// Validates that `width` and `height` are non-zero and fit within the configured dimension
    /// and pixel ceilings, returning `width * height`.
    #[inline]
    pub const fn check_dimensions(&self, width: u32, height: u32) -> Result<u64, ExrError> {
        if width == 0 || height == 0 {
            return Err(ExrError::InvalidDimensions);
        }
        if width > self.max_width || height > self.max_height {
            return Err(ExrError::DimensionsExceeded { width, height });
        }
        let pixels = (width as u64) * (height as u64);
        if pixels > self.max_pixels {
            return Err(ExrError::PixelsExceeded { pixels, max: self.max_pixels });
        }
        Ok(pixels)
    }

    /// Validates that `bytes` fits in `usize`, `isize::MAX`, and [`Self::max_bytes`].
    #[inline]
    pub const fn check_bytes(&self, bytes: u64) -> Result<usize, ExrError> {
        if bytes > (isize::MAX as u64) {
            return Err(ExrError::MemoryLimitExceeded { needed: None, max: self.max_bytes });
        }
        let n = bytes as usize;
        if n > self.max_bytes {
            return Err(ExrError::MemoryLimitExceeded { needed: Some(n), max: self.max_bytes });
        }
        Ok(n)
    }

    /// Validates dimensions and computes `width * height * bytes_per_pixel` under `self.max_bytes`.
    #[inline]
    pub const fn check_image_bytes(
        &self,
        width: u32,
        height: u32,
        bytes_per_pixel: usize,
    ) -> Result<usize, ExrError> {
        let pixels = match self.check_dimensions(width, height) {
            Ok(p) => p,
            Err(e) => return Err(e),
        };
        let Some(total) = pixels.checked_mul(bytes_per_pixel as u64) else {
            return Err(ExrError::MemoryLimitExceeded { needed: None, max: self.max_bytes });
        };
        self.check_bytes(total)
    }
}

/// Allocates a `Vec<T>` of `count` copies of `fill`, verifying the byte footprint fits in
/// `isize::MAX` and `max_bytes` before calling `try_reserve_exact`.
#[inline]
pub(crate) fn try_alloc_filled<T: Copy>(
    count: usize,
    fill: T,
    max_bytes: usize,
) -> Result<Vec<T>, ExrError> {
    let bytes = count.checked_mul(size_of::<T>()).ok_or(ExrError::MemoryLimitExceeded {
        needed: None,
        max: max_bytes,
    })?;
    if bytes > (isize::MAX as usize) {
        return Err(ExrError::MemoryLimitExceeded { needed: None, max: max_bytes });
    }
    if bytes > max_bytes {
        return Err(ExrError::MemoryLimitExceeded { needed: Some(bytes), max: max_bytes });
    }
    let mut v = Vec::new();
    if count > 0 {
        v.try_reserve_exact(count).map_err(|_| oom())?;
        v.resize(count, fill);
    }
    Ok(v)
}

/// Ensures `buf` holds at least `len` initialized bytes without exceeding `max_bytes`, returning
/// `&mut buf[..len]`.
///
/// Existing length is never shrunk, avoiding repeated zero-fills when alternating between full and
/// partial edge chunks on a reused scratch buffer.
#[inline]
pub(crate) fn grow_scratch(
    buf: &mut Vec<u8>,
    len: usize,
    max_bytes: usize,
) -> Result<&mut [u8], ExrError> {
    if len > (isize::MAX as usize) {
        return Err(ExrError::MemoryLimitExceeded { needed: None, max: max_bytes });
    }
    if len > max_bytes {
        return Err(ExrError::MemoryLimitExceeded { needed: Some(len), max: max_bytes });
    }
    if len > buf.len() {
        buf.try_reserve_exact(len - buf.len()).map_err(|_| oom())?;
        buf.resize(len, 0);
    }
    Ok(&mut buf[..len])
}

/// Clears `buf` and ensures capacity for at least `cap` bytes without exceeding `max_bytes`,
/// skipping zero-initialization when the caller immediately appends decoded bytes.
#[inline]
pub(crate) fn reserve_scratch_clear(
    buf: &mut Vec<u8>,
    cap: usize,
    max_bytes: usize,
) -> Result<(), ExrError> {
    if cap > (isize::MAX as usize) {
        return Err(ExrError::MemoryLimitExceeded { needed: None, max: max_bytes });
    }
    if cap > max_bytes {
        return Err(ExrError::MemoryLimitExceeded { needed: Some(cap), max: max_bytes });
    }
    buf.clear();
    if cap > buf.capacity() {
        buf.try_reserve_exact(cap).map_err(|_| oom())?;
    }
    Ok(())
}

/// Allocates an empty `Vec<T>` with exact capacity `cap`, checking `isize::MAX` and `max_bytes`.
#[inline]
pub(crate) fn try_alloc_cap<T>(cap: usize, max_bytes: usize) -> Result<Vec<T>, ExrError> {
    let bytes = cap.checked_mul(size_of::<T>()).ok_or(ExrError::MemoryLimitExceeded {
        needed: None,
        max: max_bytes,
    })?;
    if bytes > (isize::MAX as usize) {
        return Err(ExrError::MemoryLimitExceeded { needed: None, max: max_bytes });
    }
    if bytes > max_bytes {
        return Err(ExrError::MemoryLimitExceeded { needed: Some(bytes), max: max_bytes });
    }
    let mut v = Vec::new();
    if cap > 0 {
        v.try_reserve_exact(cap).map_err(|_| oom())?;
    }
    Ok(v)
}

/// Maps a `DeflateError` into [`ExrError`], preserving `max_bytes` on overflow.
#[cold]
#[inline(never)]
pub(crate) fn map_deflate_err(err: DeflateError, max_bytes: usize) -> ExrError {
    match err {
        DeflateError::OutputLimitExceeded { needed } => {
            ExrError::MemoryLimitExceeded { needed, max: max_bytes }
        }
        other => ExrError::from(other),
    }
}

#[cold]
#[inline(never)]
pub(crate) fn oom() -> ExrError {
    ExrError::OutOfMemory
}
