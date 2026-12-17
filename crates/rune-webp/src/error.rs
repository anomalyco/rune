//! Error types, decode budget enforcement, and fallible allocation helpers.

use alloc::vec::Vec;
use core::fmt;
use core::mem::size_of;

/// Default maximum image width or height accepted by [`DecodeLimits::default`].
pub const DEFAULT_MAX_DIMENSION: u32 = 16_384;
/// Default maximum pixel count (`8192 * 8192`, 64 MiPx) accepted by [`DecodeLimits::default`].
pub const DEFAULT_MAX_PIXELS: u64 = 8_192 * 8_192;
/// Default maximum byte budget (256 MiB) accepted by [`DecodeLimits::default`].
pub const DEFAULT_MAX_BYTES: usize = 256 * 1024 * 1024;
/// Default maximum number of RIFF chunks scanned in a single WebP container.
pub const DEFAULT_MAX_CHUNKS: u32 = 65_536;

/// Upper bound on a single extracted metadata chunk (`ICCP` or `EXIF`).
pub(crate) const MAX_METADATA_BYTES: usize = 16 * 1024 * 1024;

/// Error returned when parsing or decoding a WebP image or animation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebpError {
    /// Input ended before the RIFF container, chunk, header, or bitstream completed.
    UnexpectedEof,
    /// Input did not begin with a valid `RIFF` / `WEBP` container signature.
    InvalidSignature,
    /// RIFF chunk framing, length, ordering, or duplication violated RFC 9649.
    InvalidChunk,
    /// Image or frame header contained malformed or forbidden field values.
    InvalidHeader,
    /// Image or frame dimensions were zero, exceeded format bounds, or mismatched the container.
    InvalidDimensions,
    /// Stream used an unsupported WebP, VP8, VP8L, or `ALPH` feature (such as a VP8 interframe).
    UnsupportedFormat,
    /// Required chunk or bitstream payload (`VP8 `, `VP8L`, `ANIM`, or `ANMF`) was absent.
    MissingData,
    /// `ALPH` chunk flags, compression method, filter, or length were invalid.
    InvalidAlpha,
    /// `ANIM` or `ANMF` header, frame rectangle, or payload violated RFC 9649.
    InvalidAnimation,
    /// VP8L prefix-code table was empty, incomplete, oversubscribed, or out of range.
    InvalidHuffmanTable,
    /// VP8L prefix-code stream contained an invalid or out-of-range symbol or back-reference.
    InvalidBitstream,
    /// Caller-supplied output slice length did not match the required byte count.
    InvalidBufferLength {
        /// Exact required byte length.
        expected: usize,
        /// Actual supplied byte length.
        actual: usize,
    },
    /// Image or frame dimensions exceeded [`DecodeLimits::max_width`] or [`DecodeLimits::max_height`].
    DimensionsExceeded {
        /// Image or frame width in pixels.
        width: u32,
        /// Image or frame height in pixels.
        height: u32,
    },
    /// Total pixel count exceeded [`DecodeLimits::max_pixels`].
    PixelsExceeded {
        /// Computed pixel count (`width * height`).
        pixels: u64,
        /// Configured maximum pixel count.
        max: u64,
    },
    /// Number of RIFF chunks exceeded [`DecodeLimits::max_chunks`].
    TooManyChunks {
        /// Configured maximum chunk count.
        max: u32,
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
}

impl fmt::Display for WebpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => f.write_str("unexpected end of WebP data"),
            Self::InvalidSignature => f.write_str("invalid WebP signature (expected RIFF/WEBP)"),
            Self::InvalidChunk => f.write_str("invalid or malformed WebP RIFF chunk"),
            Self::InvalidHeader => f.write_str("invalid WebP image header"),
            Self::InvalidDimensions => f.write_str("invalid or mismatched WebP dimensions"),
            Self::UnsupportedFormat => f.write_str("unsupported WebP format or bitstream feature"),
            Self::MissingData => f.write_str("missing required WebP image chunk or payload"),
            Self::InvalidAlpha => f.write_str("invalid WebP ALPH chunk"),
            Self::InvalidAnimation => f.write_str("invalid WebP animation header or frame bounds"),
            Self::InvalidHuffmanTable => f.write_str("invalid or oversubscribed VP8L prefix table"),
            Self::InvalidBitstream => f.write_str("corrupt WebP compressed bitstream"),
            Self::InvalidBufferLength { expected, actual } => {
                write!(f, "output buffer length mismatch (expected {expected} bytes, got {actual})")
            }
            Self::DimensionsExceeded { width, height } => {
                write!(f, "WebP dimensions {width}x{height} exceed configured limit")
            }
            Self::PixelsExceeded { pixels, max } => {
                write!(f, "WebP pixel count {pixels} exceeds limit {max}")
            }
            Self::TooManyChunks { max } => {
                write!(f, "WebP RIFF chunk count exceeds configured limit of {max}")
            }
            Self::MemoryLimitExceeded { needed: Some(n), max } => {
                write!(f, "required allocation ({n} bytes) exceeds limit ({max} bytes)")
            }
            Self::MemoryLimitExceeded { needed: None, max } => {
                write!(f, "required allocation overflowed usize (limit {max} bytes)")
            }
            Self::OutOfMemory => f.write_str("out of memory while allocating WebP buffer"),
        }
    }
}

impl core::error::Error for WebpError {}

#[cfg(feature = "std")]
impl From<WebpError> for std::io::Error {
    fn from(err: WebpError) -> Self {
        let kind = match err {
            WebpError::UnexpectedEof => std::io::ErrorKind::UnexpectedEof,
            WebpError::OutOfMemory => std::io::ErrorKind::OutOfMemory,
            _ => std::io::ErrorKind::InvalidData,
        };
        Self::new(kind, err)
    }
}

/// Resource limits strictly enforced before allocating decode buffers or tables.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeLimits {
    /// Maximum allowed width in pixels (inclusive).
    pub max_width: u32,
    /// Maximum allowed height in pixels (inclusive).
    pub max_height: u32,
    /// Maximum allowed total pixel count `width * height` (inclusive).
    pub max_pixels: u64,
    /// Maximum allowed byte length of decode buffers or prefix-table allocations (inclusive).
    pub max_bytes: usize,
    /// Maximum allowed number of RIFF chunks scanned in a single container (inclusive).
    pub max_chunks: u32,
}

impl Default for DecodeLimits {
    #[inline]
    fn default() -> Self {
        Self {
            max_width: DEFAULT_MAX_DIMENSION,
            max_height: DEFAULT_MAX_DIMENSION,
            max_pixels: DEFAULT_MAX_PIXELS,
            max_bytes: DEFAULT_MAX_BYTES,
            max_chunks: DEFAULT_MAX_CHUNKS,
        }
    }
}

impl DecodeLimits {
    /// Creates a new [`DecodeLimits`] with explicit dimension, pixel, and byte ceilings, using
    /// [`DEFAULT_MAX_CHUNKS`] for [`Self::max_chunks`].
    #[inline]
    pub const fn new(max_width: u32, max_height: u32, max_pixels: u64, max_bytes: usize) -> Self {
        Self {
            max_width,
            max_height,
            max_pixels,
            max_bytes,
            max_chunks: DEFAULT_MAX_CHUNKS,
        }
    }

    /// Returns a copy of `self` with [`Self::max_chunks`] set to `max_chunks`.
    #[inline]
    pub const fn with_max_chunks(mut self, max_chunks: u32) -> Self {
        self.max_chunks = max_chunks;
        self
    }

    /// Creates limits with no explicit software ceiling beyond format bounds and `isize::MAX`.
    #[inline]
    pub const fn unlimited() -> Self {
        Self {
            max_width: u32::MAX,
            max_height: u32::MAX,
            max_pixels: u64::MAX,
            max_bytes: isize::MAX as usize,
            max_chunks: u32::MAX,
        }
    }

    /// Validates that `width` and `height` are non-zero and fit within the configured dimension
    /// and pixel ceilings, returning `width * height`.
    #[inline]
    pub const fn check_dimensions(&self, width: u32, height: u32) -> Result<u64, WebpError> {
        if width == 0 || height == 0 {
            return Err(WebpError::InvalidDimensions);
        }
        if width > self.max_width || height > self.max_height {
            return Err(WebpError::DimensionsExceeded { width, height });
        }
        let pixels = (width as u64) * (height as u64);
        if pixels > self.max_pixels {
            return Err(WebpError::PixelsExceeded { pixels, max: self.max_pixels });
        }
        Ok(pixels)
    }

    /// Validates that `bytes` fits in `usize`, `isize::MAX`, and [`Self::max_bytes`].
    #[inline]
    pub const fn check_bytes(&self, bytes: u64) -> Result<usize, WebpError> {
        if bytes > (isize::MAX as u64) {
            return Err(WebpError::MemoryLimitExceeded { needed: None, max: self.max_bytes });
        }
        let n = bytes as usize;
        if n > self.max_bytes {
            return Err(WebpError::MemoryLimitExceeded { needed: Some(n), max: self.max_bytes });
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
    ) -> Result<usize, WebpError> {
        let pixels = match self.check_dimensions(width, height) {
            Ok(p) => p,
            Err(e) => return Err(e),
        };
        let Some(total) = pixels.checked_mul(bytes_per_pixel as u64) else {
            return Err(WebpError::MemoryLimitExceeded { needed: None, max: self.max_bytes });
        };
        self.check_bytes(total)
    }

    /// Effective byte ceiling for a single extracted metadata chunk (`ICCP` or `EXIF`).
    #[inline]
    pub(crate) const fn max_metadata_bytes(&self) -> usize {
        if self.max_bytes < MAX_METADATA_BYTES {
            self.max_bytes
        } else {
            MAX_METADATA_BYTES
        }
    }
}

/// Allocates an empty `Vec<u8>` with exact capacity `cap`, checking `max_bytes` and `isize::MAX`.
#[inline]
pub(crate) fn try_alloc_vec(cap: usize, max_bytes: usize) -> Result<Vec<u8>, WebpError> {
    if cap > (isize::MAX as usize) {
        return Err(WebpError::MemoryLimitExceeded { needed: None, max: max_bytes });
    }
    if cap > max_bytes {
        return Err(WebpError::MemoryLimitExceeded { needed: Some(cap), max: max_bytes });
    }
    let mut v = Vec::new();
    if cap > 0 {
        v.try_reserve_exact(cap).map_err(|_| WebpError::OutOfMemory)?;
    }
    Ok(v)
}

/// Allocates a `Vec<T>` filled with `val` of length `len`, checking `len * size_of::<T>() <= max_bytes`.
#[inline]
pub(crate) fn try_alloc_filled<T: Clone>(
    len: usize,
    val: T,
    max_bytes: usize,
) -> Result<Vec<T>, WebpError> {
    let Some(bytes) = len.checked_mul(size_of::<T>()) else {
        return Err(WebpError::MemoryLimitExceeded { needed: None, max: max_bytes });
    };
    if bytes > (isize::MAX as usize) {
        return Err(WebpError::MemoryLimitExceeded { needed: None, max: max_bytes });
    }
    if bytes > max_bytes {
        return Err(WebpError::MemoryLimitExceeded { needed: Some(bytes), max: max_bytes });
    }
    let mut v = Vec::new();
    if len > 0 {
        v.try_reserve_exact(len).map_err(|_| WebpError::OutOfMemory)?;
        v.resize(len, val);
    }
    Ok(v)
}

/// Allocates an empty `Vec<T>` with exact capacity `cap`, checking `cap * size_of::<T>() <= max_bytes`.
#[inline]
pub(crate) fn try_reserve_typed<T>(cap: usize, max_bytes: usize) -> Result<Vec<T>, WebpError> {
    let Some(bytes) = cap.checked_mul(size_of::<T>()) else {
        return Err(WebpError::MemoryLimitExceeded { needed: None, max: max_bytes });
    };
    if bytes > (isize::MAX as usize) {
        return Err(WebpError::MemoryLimitExceeded { needed: None, max: max_bytes });
    }
    if bytes > max_bytes {
        return Err(WebpError::MemoryLimitExceeded { needed: Some(bytes), max: max_bytes });
    }
    let mut v = Vec::new();
    if cap > 0 {
        v.try_reserve_exact(cap).map_err(|_| WebpError::OutOfMemory)?;
    }
    Ok(v)
}

/// Tracks a running byte budget across many small allocations (such as VP8L meta-prefix tables).
#[derive(Clone, Copy, Debug)]
pub(crate) struct ByteBudget {
    remaining: usize,
    max: usize,
}

impl ByteBudget {
    #[inline]
    pub(crate) const fn new(max: usize) -> Self {
        Self { remaining: max, max }
    }

    #[inline]
    pub(crate) fn charge(&mut self, bytes: usize) -> Result<(), WebpError> {
        if bytes > self.remaining {
            return Err(WebpError::MemoryLimitExceeded {
                needed: (self.max - self.remaining).checked_add(bytes),
                max: self.max,
            });
        }
        self.remaining -= bytes;
        Ok(())
    }

    #[inline]
    pub(crate) const fn max(&self) -> usize {
        self.max
    }
}

/// Tracks a container-wide RIFF chunk budget shared across top-level chunks and `ANMF` sub-chunks.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ChunkBudget {
    remaining: u32,
    max: u32,
}

impl ChunkBudget {
    #[inline]
    pub(crate) const fn new(max: u32) -> Self {
        Self { remaining: max, max }
    }

    #[inline]
    pub(crate) fn take(&mut self) -> Result<(), WebpError> {
        if self.remaining == 0 {
            return Err(WebpError::TooManyChunks { max: self.max });
        }
        self.remaining -= 1;
        Ok(())
    }
}