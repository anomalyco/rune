//! Zero-external-dependency, `#![forbid(unsafe_code)]`, `#![no_std]` + `alloc` OpenEXR v2
//! image codec (single-part scanline, single-part `ONE_LEVEL` tiled, and multipart flat decode;
//! single-part scanline encode) built exclusively on [`rune_deflate`].
//!
//! - **IEEE 754 binary16 ([`f16`]):** Exact `const fn` conversions between `binary16` (`u16` bits)
//!   and `binary32` (`f32`), covering subnormals, `±0`, `±Inf`, round-to-nearest-even narrowing,
//!   and canonical quiet `NaN` output.
//! - **Header parsing ([`decode_info`]):** Validates the OpenEXR magic (`76 2f 31 01`), version 2
//!   single-part scanline flags (including the long-names flag), `channels` (`UINT`/`HALF`/`FLOAT`,
//!   alphabetically sorted, duplicate-checked), `compression`, `dataWindow`, `displayWindow`,
//!   `lineOrder`, `pixelAspectRatio`, `screenWindowCenter`, `screenWindowWidth`, and optional
//!   `chromaticities`, `adoptedNeutral`, and `whiteLuminance` attributes, skipping unknown
//!   attributes with checked bounds.
//! - **Compression:** Decodes `NONE`, `RLE` (OpenEXR signed-count run-length + predictor +
//!   byte reinterleave), `ZIPS` (1-scanline zlib), `ZIP` (16-scanline zlib), and `PIZ`
//!   (32-scanline bitmap LUT + 2D Haar wavelet + canonical Huffman). Encodes `NONE`, `RLE`,
//!   `ZIPS`, and `ZIP` with automatic uncompressed fallback when compression does not shrink a
//!   chunk.
//! - **Decode & encode:** [`decode_rgba_f32`], [`decode_rgba_f16`], and [`decode_display_f32`]
//!   (with reusable [`DecodeScratch`] variants) support `R`/`G`/`B`/`A` and grayscale `Y` channels
//!   (defaulting absent `A` to `1.0`), `HALF`/`FLOAT`/`UINT` samples, non-zero `dataWindow`
//!   origins, and `INCREASING_Y` / `DECREASING_Y` line orders. [`encode_rgba_f32`],
//!   [`encode_rgba_f16`], and `*_with_options` writers emit compliant single-part scanline files.
//! - **Memory safety:** Every decode entrypoint enforces [`ExrLimits`] before allocating output or
//!   chunk buffers, validates `Box2i` spans in `i64`, and uses fallible `try_reserve_exact`.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

mod compress;
mod decode;
mod encode;
mod error;
pub mod f16;
mod gather;
#[cfg(test)]
mod gather_tests;
mod header;
mod piz;
#[cfg(test)]
mod piz_tests;
mod tiled;
mod types;

pub use compress::DecodeScratch;
pub use decode::DecodedDisplayF32;
pub use decode::DecodedExrF16;
pub use decode::DecodedExrF32;
pub use decode::decode_display_f32;
pub use decode::decode_info;
pub use decode::decode_rgba_f16;
pub use decode::decode_rgba_f16_with_scratch;
pub use decode::decode_rgba_f32;
pub use decode::decode_rgba_f32_with_scratch;
pub use encode::EncodeOptions;
pub use encode::encode_gray_f16_with_options;
pub use encode::encode_gray_f32_with_options;
pub use encode::encode_rgb_f16_with_options;
pub use encode::encode_rgb_f32_with_options;
pub use encode::encode_rgba_f16;
pub use encode::encode_rgba_f16_with_options;
pub use encode::encode_rgba_f32;
pub use encode::encode_rgba_f32_with_options;
pub use error::DEFAULT_MAX_BYTES;
pub use error::DEFAULT_MAX_CHANNELS;
pub use error::DEFAULT_MAX_DIMENSION;
pub use error::DEFAULT_MAX_HEADER_BYTES;
pub use error::DEFAULT_MAX_PIXELS;
pub use error::ExrError;
pub use error::ExrLimits;
pub use f16::F16_NAN;
pub use f16::F16_ONE;
pub use f16::F16_ZERO;
pub use f16::f16_to_f32;
pub use f16::f32_to_f16;
pub use piz::PIZ_TABLE_BYTES;
pub use types::Box2i;
pub use types::Channel;
pub use types::Chromaticities;
pub use types::Compression;
pub use types::ExrInfo;
pub use types::LineOrder;
pub use types::PixelType;

/// OpenEXR 4-byte file magic (`0x0131_2f76` little-endian, decimal `20000630`).
pub const EXR_MAGIC: [u8; 4] = [0x76, 0x2f, 0x31, 0x01];

/// Supported OpenEXR file format version number.
pub const EXR_VERSION: u8 = 2;

/// Returns `true` if `bytes` begin with the 4-byte OpenEXR magic (`76 2f 31 01`).
#[inline]
pub fn is_exr(bytes: &[u8]) -> bool {
    bytes.starts_with(&EXR_MAGIC)
}
