//! Error types, decode budget enforcement, and fallible allocation helpers.

use alloc::vec::Vec;
use core::fmt;

use rune_deflate::DeflateError;

/// Default maximum image width or height accepted by [`DecodeLimits::default`].
pub const DEFAULT_MAX_DIMENSION: u32 = 16_384;
/// Default maximum pixel count (`8192 * 8192`, 64 MiPx) accepted by [`DecodeLimits::default`].
pub const DEFAULT_MAX_PIXELS: u64 = 8_192 * 8_192;
/// Default maximum single-buffer byte budget (256 MiB) accepted by [`DecodeLimits::default`].
pub const DEFAULT_MAX_BYTES: usize = 256 * 1024 * 1024;

/// Error returned when decoding or encoding a PNG, APNG, or GIF image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodecError {
    /// Input ended before the header, chunk, block, or image payload completed.
    UnexpectedEof,
    /// File magic bytes did not match the expected PNG or GIF signature.
    InvalidSignature,
    /// Image header contained malformed or forbidden field values.
    InvalidHeader,
    /// Image or frame dimensions were zero or exceeded the format's maximum.
    InvalidDimensions,
    /// Chunk framing, length, type, ordering, or duplication violated the format spec.
    InvalidChunk,
    /// Chunk CRC-32 did not match its computed IEEE 802.3 checksum.
    CrcMismatch {
        /// Four-byte ASCII chunk type.
        chunk: [u8; 4],
        /// CRC-32 stored in the chunk trailer.
        expected: u32,
        /// CRC-32 computed over the chunk type and data.
        actual: u32,
    },
    /// Stream used an unsupported compression, filter, interlace, or pixel format.
    UnsupportedFormat,
    /// PNG contained an unrecognized critical chunk (first byte uppercase).
    UnsupportedCriticalChunk([u8; 4]),
    /// Required chunk or image data (such as `IHDR`, `PLTE`, `IDAT`, or `IEND`) was absent.
    MissingData,
    /// Palette was missing, oversized, empty, forbidden for the color type, or indexed out of bounds.
    InvalidPalette,
    /// `tRNS` chunk was malformed, oversized, or forbidden for the color type.
    InvalidTransparency,
    /// PNG scanline used an unknown filter type (`> 4`).
    InvalidFilter(u8),
    /// APNG `acTL`, `fcTL`, or `fdAT` metadata or sequence numbering was invalid.
    InvalidAnimation,
    /// Ancillary metadata chunk (`iCCP`, `sRGB`, `cICP`, `gAMA`, `cHRM`, `pHYs`, `eXIf`) was malformed.
    InvalidMetadata,
    /// GIF LZW minimum code size was invalid or the bitstream emitted an out-of-range code.
    InvalidLzwCode,
    /// Caller-supplied buffer length did not match the required byte count.
    InvalidBufferLength {
        /// Exact required byte length.
        expected: usize,
        /// Actual supplied byte length.
        actual: usize,
    },
    /// Encoder option (such as an empty or NUL-containing `iCCP` profile name) was invalid.
    InvalidEncodeOptions,
    /// Underlying DEFLATE/zlib decompression failed.
    Deflate(DeflateError),
    /// Image or frame dimensions exceeded [`DecodeLimits::max_width`] or [`DecodeLimits::max_height`].
    DimensionsExceeded {
        /// Image or frame width.
        width: u32,
        /// Image or frame height.
        height: u32,
    },
    /// Total pixel count exceeded [`DecodeLimits::max_pixels`].
    PixelsExceeded {
        /// Computed pixel count (`width * height`).
        pixels: u64,
        /// Configured maximum pixel count.
        max: u64,
    },
    /// Required buffer size exceeded [`DecodeLimits::max_bytes`] (or overflowed `usize`).
    MemoryLimitExceeded {
        /// Required allocation size in bytes, if it fits in `usize`.
        needed: Option<usize>,
        /// Configured maximum byte budget.
        max: usize,
    },
    /// Global allocator failed to satisfy a fallible reservation.
    OutOfMemory,
    /// Unexpected trailing bytes appeared after the end of a compressed stream.
    TrailingData,
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => f.write_str("unexpected end of image data"),
            Self::InvalidSignature => f.write_str("invalid image signature"),
            Self::InvalidHeader => f.write_str("invalid image header"),
            Self::InvalidDimensions => f.write_str("invalid image dimensions"),
            Self::InvalidChunk => f.write_str("invalid or out-of-order PNG chunk"),
            Self::CrcMismatch { chunk, expected, actual } => write!(
                f,
                "PNG chunk {:02x?} CRC-32 mismatch (expected {expected:#010x}, got {actual:#010x})",
                chunk
            ),
            Self::UnsupportedFormat => f.write_str("unsupported image format or color conversion"),
            Self::UnsupportedCriticalChunk(chunk) => {
                write!(f, "unsupported critical PNG chunk {:02x?}", chunk)
            }
            Self::MissingData => f.write_str("missing required image chunk or payload"),
            Self::InvalidPalette => f.write_str("invalid or out-of-range color palette"),
            Self::InvalidTransparency => f.write_str("invalid PNG transparency chunk"),
            Self::InvalidFilter(b) => write!(f, "invalid PNG scanline filter type {b}"),
            Self::InvalidAnimation => f.write_str("invalid animation control or frame sequence"),
            Self::InvalidMetadata => f.write_str("invalid image metadata chunk"),
            Self::InvalidLzwCode => f.write_str("invalid GIF LZW code or code size"),
            Self::InvalidBufferLength { expected, actual } => {
                write!(f, "buffer length mismatch (expected {expected} bytes, got {actual})")
            }
            Self::InvalidEncodeOptions => f.write_str("invalid encoder options"),
            Self::Deflate(err) => write!(f, "zlib decompression failed: {err}"),
            Self::DimensionsExceeded { width, height } => {
                write!(f, "image dimensions {width}x{height} exceed configured limit")
            }
            Self::PixelsExceeded { pixels, max } => {
                write!(f, "image pixel count {pixels} exceeds limit {max}")
            }
            Self::MemoryLimitExceeded { needed: Some(n), max } => {
                write!(f, "required allocation ({n} bytes) exceeds limit ({max} bytes)")
            }
            Self::MemoryLimitExceeded { needed: None, max } => {
                write!(f, "required allocation overflowed usize (limit {max} bytes)")
            }
            Self::OutOfMemory => f.write_str("out of memory while allocating image buffer"),
            Self::TrailingData => f.write_str("unexpected trailing bytes after compressed data"),
        }
    }
}

impl core::error::Error for CodecError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Deflate(err) => Some(err),
            _ => None,
        }
    }
}

impl From<DeflateError> for CodecError {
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
impl From<CodecError> for std::io::Error {
    fn from(err: CodecError) -> Self {
        let kind = match err {
            CodecError::UnexpectedEof => std::io::ErrorKind::UnexpectedEof,
            CodecError::OutOfMemory => std::io::ErrorKind::OutOfMemory,
            _ => std::io::ErrorKind::InvalidData,
        };
        Self::new(kind, err)
    }
}

/// Resource limits strictly enforced before allocating decode buffers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeLimits {
    /// Maximum allowed width in pixels (inclusive).
    pub max_width: u32,
    /// Maximum allowed height in pixels (inclusive).
    pub max_height: u32,
    /// Maximum allowed total pixel count `width * height` (inclusive).
    pub max_pixels: u64,
    /// Maximum allowed byte length of any allocated buffer or inflated stream (inclusive).
    pub max_bytes: usize,
}

impl Default for DecodeLimits {
    #[inline]
    fn default() -> Self {
        Self {
            max_width: DEFAULT_MAX_DIMENSION,
            max_height: DEFAULT_MAX_DIMENSION,
            max_pixels: DEFAULT_MAX_PIXELS,
            max_bytes: DEFAULT_MAX_BYTES,
        }
    }
}

impl DecodeLimits {
    /// Creates a new [`DecodeLimits`] with explicit dimension, pixel, and byte ceilings.
    #[inline]
    pub const fn new(max_width: u32, max_height: u32, max_pixels: u64, max_bytes: usize) -> Self {
        Self { max_width, max_height, max_pixels, max_bytes }
    }

    /// Creates limits with no explicit software ceiling beyond format bounds and `isize::MAX`.
    #[inline]
    pub const fn unlimited() -> Self {
        Self {
            max_width: u32::MAX,
            max_height: u32::MAX,
            max_pixels: u64::MAX,
            max_bytes: isize::MAX as usize,
        }
    }

    /// Validates that `width` and `height` are non-zero and fit within the configured dimension
    /// and pixel ceilings, returning `width * height`.
    #[inline]
    pub const fn check_dimensions(&self, width: u32, height: u32) -> Result<u64, CodecError> {
        if width == 0 || height == 0 {
            return Err(CodecError::InvalidDimensions);
        }
        if width > self.max_width || height > self.max_height {
            return Err(CodecError::DimensionsExceeded { width, height });
        }
        let pixels = (width as u64) * (height as u64);
        if pixels > self.max_pixels {
            return Err(CodecError::PixelsExceeded { pixels, max: self.max_pixels });
        }
        Ok(pixels)
    }

    /// Validates that `bytes` fits in `usize`, `isize::MAX`, and [`Self::max_bytes`].
    #[inline]
    pub const fn check_bytes(&self, bytes: u64) -> Result<usize, CodecError> {
        if bytes > (isize::MAX as u64) {
            return Err(CodecError::MemoryLimitExceeded { needed: None, max: self.max_bytes });
        }
        let n = bytes as usize;
        if n > self.max_bytes {
            return Err(CodecError::MemoryLimitExceeded { needed: Some(n), max: self.max_bytes });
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
    ) -> Result<usize, CodecError> {
        let pixels = match self.check_dimensions(width, height) {
            Ok(p) => p,
            Err(e) => return Err(e),
        };
        let Some(total) = pixels.checked_mul(bytes_per_pixel as u64) else {
            return Err(CodecError::MemoryLimitExceeded { needed: None, max: self.max_bytes });
        };
        self.check_bytes(total)
    }
}

/// Allocates an empty `Vec<u8>` with exact capacity `cap`, checking `max_bytes` and `isize::MAX`.
#[inline]
pub(crate) fn try_alloc_vec(cap: usize, max_bytes: usize) -> Result<Vec<u8>, CodecError> {
    if cap > (isize::MAX as usize) {
        return Err(CodecError::MemoryLimitExceeded { needed: None, max: max_bytes });
    }
    if cap > max_bytes {
        return Err(CodecError::MemoryLimitExceeded { needed: Some(cap), max: max_bytes });
    }
    let mut v = Vec::new();
    if cap > 0 {
        v.try_reserve_exact(cap).map_err(|_| CodecError::OutOfMemory)?;
    }
    Ok(v)
}

/// Allocates a zero-filled `Vec<u8>` of length `len`, checking `max_bytes` and `isize::MAX`.
#[inline]
pub(crate) fn try_alloc_zeroed(len: usize, max_bytes: usize) -> Result<Vec<u8>, CodecError> {
    let mut v = try_alloc_vec(len, max_bytes)?;
    v.resize(len, 0);
    Ok(v)
}

/// Converts a `DeflateError` while mapping `OutputLimitExceeded` to `MemoryLimitExceeded`.
#[inline]
pub(crate) fn map_deflate_err(err: DeflateError, max_bytes: usize) -> CodecError {
    match err {
        DeflateError::OutputLimitExceeded { needed } => {
            CodecError::MemoryLimitExceeded { needed, max: max_bytes }
        }
        other => CodecError::from(other),
    }
}