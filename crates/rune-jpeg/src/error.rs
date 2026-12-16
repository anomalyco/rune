//! Error types, decode budget enforcement, and fallible allocation helpers.

use alloc::vec::Vec;
use core::fmt;

/// Default maximum image width or height accepted by [`DecodeLimits::default`].
pub const DEFAULT_MAX_DIMENSION: u32 = 16_384;
/// Default maximum pixel count (`8192 * 8192`, 64 MiPx) accepted by [`DecodeLimits::default`].
pub const DEFAULT_MAX_PIXELS: u64 = 8_192 * 8_192;
/// Default maximum byte budget (256 MiB) accepted by [`DecodeLimits::default`].
pub const DEFAULT_MAX_BYTES: usize = 256 * 1024 * 1024;
/// Default maximum number of `SOS` scans accepted by [`DecodeLimits::default`].
///
/// Typical progressive JPEGs contain 3–64 scans; capping at 256 prevents scan-flood DoS while
/// allowing deeply split successive-approximation streams.
pub const DEFAULT_MAX_SCANS: u32 = 256;

/// Upper bound on an individual embedded metadata payload (EXIF or reassembled ICC profile).
pub(crate) const MAX_METADATA_BYTES: usize = 16 * 1024 * 1024;

/// Error returned when parsing or decoding a JPEG stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JpegError {
    /// Input ended before the marker, segment, or entropy-coded scan completed.
    UnexpectedEof,
    /// Stream did not start with the JPEG `SOI` (`0xFF 0xD8`) marker.
    InvalidSignature,
    /// Encountered a malformed, unexpected, or truncated marker segment.
    InvalidMarker,
    /// Frame header (`SOF0`/`SOF1`/`SOF2`) was malformed or contained duplicate component IDs.
    InvalidFrameHeader,
    /// Stream contained more than one `SOF` frame header.
    DuplicateFrameHeader,
    /// Stream reached `SOS` or `EOI` without a preceding `SOF` frame header.
    MissingFrameHeader,
    /// Stream ended without any `SOS` scan data.
    MissingScanData,
    /// Image width or height was zero.
    InvalidDimensions,
    /// Component sampling factor was outside `1..=4` or interleaved MCU block count exceeded 10.
    InvalidSamplingFactor,
    /// Quantization table precision, index, or length was invalid.
    InvalidQuantTable,
    /// Scan referenced a quantization table that was never defined.
    MissingQuantTable(u8),
    /// Huffman table class, index, symbol count (`> 256`), length, or code tree was invalid
    /// (including oversubscribed trees).
    InvalidHuffmanTable,
    /// Scan referenced a Huffman table that was never defined.
    MissingHuffmanTable {
        /// `true` for AC table, `false` for DC table.
        is_ac: bool,
        /// Table slot index (`0..=3`).
        index: u8,
    },
    /// Entropy bitstream contained a bit sequence with no matching canonical Huffman code.
    InvalidHuffmanCode,
    /// Scan header (`SOS`) was malformed or violated spectral/approximation constraints.
    InvalidScanHeader,
    /// Entropy-coded scan payload contained an out-of-range run or invalid refinement symbol.
    InvalidScanData,
    /// Expected a `RST0..=RST7` restart marker at a restart interval boundary.
    InvalidRestartMarker {
        /// Expected marker byte (`0xD0..=0xD7`).
        expected: u8,
        /// Actual marker byte encountered, if any.
        found: Option<u8>,
    },
    /// Stream used an unsupported `SOF` encoding marker (e.g. lossless `0xC3`, arithmetic `0xC9`).
    UnsupportedEncoding(u8),
    /// Stream used a sample precision other than 8 bits.
    UnsupportedPrecision(u8),
    /// Stream used an unsupported number of components (only 1, 3, and 4 are supported).
    UnsupportedComponentCount(u8),
    /// Number of `SOS` scans exceeded [`DecodeLimits::max_scans`].
    TooManyScans {
        /// Configured maximum scan count.
        max: u32,
    },
    /// Caller-supplied output slice length did not match the required byte count.
    InvalidBufferLength {
        /// Exact required byte length.
        expected: usize,
        /// Actual supplied byte length.
        actual: usize,
    },
    /// Image dimensions exceeded [`DecodeLimits::max_width`] or [`DecodeLimits::max_height`].
    DimensionsExceeded {
        /// Image width in pixels.
        width: u32,
        /// Image height in pixels.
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
}

impl fmt::Display for JpegError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => f.write_str("unexpected end of JPEG data"),
            Self::InvalidSignature => f.write_str("invalid JPEG signature (missing SOI)"),
            Self::InvalidMarker => f.write_str("invalid or malformed JPEG marker segment"),
            Self::InvalidFrameHeader => f.write_str("invalid JPEG frame header"),
            Self::DuplicateFrameHeader => f.write_str("duplicate JPEG frame header"),
            Self::MissingFrameHeader => f.write_str("missing JPEG frame header before scan or EOI"),
            Self::MissingScanData => f.write_str("JPEG stream contains no scan data"),
            Self::InvalidDimensions => f.write_str("JPEG image dimensions must be non-zero"),
            Self::InvalidSamplingFactor => f.write_str("invalid JPEG component sampling factor"),
            Self::InvalidQuantTable => f.write_str("invalid JPEG quantization table"),
            Self::MissingQuantTable(id) => {
                write!(f, "JPEG scan references undefined quantization table {id}")
            }
            Self::InvalidHuffmanTable => f.write_str("invalid or oversubscribed Huffman table"),
            Self::MissingHuffmanTable { is_ac, index } => {
                let kind = if *is_ac { "AC" } else { "DC" };
                write!(f, "JPEG scan references undefined {kind} Huffman table {index}")
            }
            Self::InvalidHuffmanCode => f.write_str("invalid Huffman code in JPEG scan data"),
            Self::InvalidScanHeader => f.write_str("invalid JPEG scan header"),
            Self::InvalidScanData => f.write_str("corrupt JPEG entropy-coded scan data"),
            Self::InvalidRestartMarker { expected, found: Some(got) } => write!(
                f,
                "expected JPEG restart marker 0xFF{expected:02X}, found 0xFF{got:02X}"
            ),
            Self::InvalidRestartMarker { expected, found: None } => {
                write!(f, "missing JPEG restart marker 0xFF{expected:02X}")
            }
            Self::UnsupportedEncoding(m) => {
                write!(f, "unsupported JPEG frame encoding marker 0xFF{m:02X}")
            }
            Self::UnsupportedPrecision(p) => {
                write!(f, "unsupported JPEG sample precision {p} (only 8-bit is supported)")
            }
            Self::UnsupportedComponentCount(n) => {
                write!(f, "unsupported JPEG component count {n} (only 1, 3, or 4 supported)")
            }
            Self::TooManyScans { max } => {
                write!(f, "JPEG scan count exceeds configured limit of {max}")
            }
            Self::InvalidBufferLength { expected, actual } => {
                write!(f, "output buffer length mismatch (expected {expected} bytes, got {actual})")
            }
            Self::DimensionsExceeded { width, height } => {
                write!(f, "JPEG dimensions {width}x{height} exceed configured limit")
            }
            Self::PixelsExceeded { pixels, max } => {
                write!(f, "JPEG pixel count {pixels} exceeds limit {max}")
            }
            Self::MemoryLimitExceeded { needed: Some(n), max } => {
                write!(f, "required allocation ({n} bytes) exceeds limit ({max} bytes)")
            }
            Self::MemoryLimitExceeded { needed: None, max } => {
                write!(f, "required allocation overflowed usize (limit {max} bytes)")
            }
            Self::OutOfMemory => f.write_str("out of memory while allocating JPEG buffer"),
        }
    }
}

impl core::error::Error for JpegError {}

#[cfg(feature = "std")]
impl From<JpegError> for std::io::Error {
    fn from(err: JpegError) -> Self {
        let kind = match err {
            JpegError::UnexpectedEof => std::io::ErrorKind::UnexpectedEof,
            JpegError::OutOfMemory => std::io::ErrorKind::OutOfMemory,
            _ => std::io::ErrorKind::InvalidData,
        };
        Self::new(kind, err)
    }
}

/// Resource limits strictly enforced before allocating decode buffers or coefficient pools.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeLimits {
    /// Maximum allowed width in pixels (inclusive).
    pub max_width: u32,
    /// Maximum allowed height in pixels (inclusive).
    pub max_height: u32,
    /// Maximum allowed total pixel count `width * height` (inclusive).
    pub max_pixels: u64,
    /// Maximum allowed byte length of any allocated output buffer or coefficient/strip pool
    /// (inclusive).
    pub max_bytes: usize,
    /// Maximum allowed number of `SOS` scans in a single image (inclusive).
    pub max_scans: u32,
}

impl Default for DecodeLimits {
    #[inline]
    fn default() -> Self {
        Self {
            max_width: DEFAULT_MAX_DIMENSION,
            max_height: DEFAULT_MAX_DIMENSION,
            max_pixels: DEFAULT_MAX_PIXELS,
            max_bytes: DEFAULT_MAX_BYTES,
            max_scans: DEFAULT_MAX_SCANS,
        }
    }
}

impl DecodeLimits {
    /// Creates a new [`DecodeLimits`] with explicit dimension, pixel, and byte ceilings, using
    /// [`DEFAULT_MAX_SCANS`] for [`Self::max_scans`].
    #[inline]
    pub const fn new(max_width: u32, max_height: u32, max_pixels: u64, max_bytes: usize) -> Self {
        Self {
            max_width,
            max_height,
            max_pixels,
            max_bytes,
            max_scans: DEFAULT_MAX_SCANS,
        }
    }

    /// Returns a copy of `self` with [`Self::max_scans`] set to `max_scans`.
    #[inline]
    pub const fn with_max_scans(mut self, max_scans: u32) -> Self {
        self.max_scans = max_scans;
        self
    }

    /// Creates limits with no explicit software ceiling beyond JPEG format bounds and
    /// `isize::MAX`.
    #[inline]
    pub const fn unlimited() -> Self {
        Self {
            max_width: u32::MAX,
            max_height: u32::MAX,
            max_pixels: u64::MAX,
            max_bytes: isize::MAX as usize,
            max_scans: u32::MAX,
        }
    }

    /// Validates that `width` and `height` are non-zero and fit within the configured dimension
    /// and pixel ceilings, returning `width * height`.
    #[inline]
    pub const fn check_dimensions(&self, width: u32, height: u32) -> Result<u64, JpegError> {
        if width == 0 || height == 0 {
            return Err(JpegError::InvalidDimensions);
        }
        if width > self.max_width || height > self.max_height {
            return Err(JpegError::DimensionsExceeded { width, height });
        }
        let pixels = (width as u64) * (height as u64);
        if pixels > self.max_pixels {
            return Err(JpegError::PixelsExceeded { pixels, max: self.max_pixels });
        }
        Ok(pixels)
    }

    /// Validates that `bytes` fits in `usize`, `isize::MAX`, and [`Self::max_bytes`].
    #[inline]
    pub const fn check_bytes(&self, bytes: u64) -> Result<usize, JpegError> {
        if bytes > (isize::MAX as u64) {
            return Err(JpegError::MemoryLimitExceeded { needed: None, max: self.max_bytes });
        }
        let n = bytes as usize;
        if n > self.max_bytes {
            return Err(JpegError::MemoryLimitExceeded { needed: Some(n), max: self.max_bytes });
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
    ) -> Result<usize, JpegError> {
        let pixels = match self.check_dimensions(width, height) {
            Ok(p) => p,
            Err(e) => return Err(e),
        };
        let Some(total) = pixels.checked_mul(bytes_per_pixel as u64) else {
            return Err(JpegError::MemoryLimitExceeded { needed: None, max: self.max_bytes });
        };
        self.check_bytes(total)
    }

    /// Effective byte ceiling for a single metadata blob (EXIF or reassembled ICC profile).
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
pub(crate) fn try_alloc_vec(cap: usize, max_bytes: usize) -> Result<Vec<u8>, JpegError> {
    if cap > (isize::MAX as usize) {
        return Err(JpegError::MemoryLimitExceeded { needed: None, max: max_bytes });
    }
    if cap > max_bytes {
        return Err(JpegError::MemoryLimitExceeded { needed: Some(cap), max: max_bytes });
    }
    let mut v = Vec::new();
    if cap > 0 {
        v.try_reserve_exact(cap).map_err(|_| JpegError::OutOfMemory)?;
    }
    Ok(v)
}

/// Allocates a zero-filled `Vec<u8>` of length `len`, checking `max_bytes` and `isize::MAX`.
#[inline]
pub(crate) fn try_alloc_zeroed(len: usize, max_bytes: usize) -> Result<Vec<u8>, JpegError> {
    let mut v = try_alloc_vec(len, max_bytes)?;
    v.resize(len, 0);
    Ok(v)
}

/// Allocates a zero-filled `Vec<i16>` of length `len`, enforcing `len * 2 <= max_bytes`.
#[inline]
pub(crate) fn try_alloc_zeroed_i16(len: usize, max_bytes: usize) -> Result<Vec<i16>, JpegError> {
    let Some(bytes) = len.checked_mul(size_of::<i16>()) else {
        return Err(JpegError::MemoryLimitExceeded { needed: None, max: max_bytes });
    };
    if bytes > (isize::MAX as usize) {
        return Err(JpegError::MemoryLimitExceeded { needed: None, max: max_bytes });
    }
    if bytes > max_bytes {
        return Err(JpegError::MemoryLimitExceeded { needed: Some(bytes), max: max_bytes });
    }
    let mut v = Vec::new();
    if len > 0 {
        v.try_reserve_exact(len).map_err(|_| JpegError::OutOfMemory)?;
        v.resize(len, 0);
    }
    Ok(v)
}
