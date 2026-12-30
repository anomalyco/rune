//! Zero-dependency, `#![forbid(unsafe_code)]`, `#![no_std]` + `alloc` JPEG decoder.
//!
//! # Capabilities
//!
//! - **Frame modes:** Baseline DCT (`SOF0`), extended sequential DCT (`SOF1`), and progressive
//!   DCT (`SOF2`) with full spectral selection, successive approximation (DC first/refine and AC
//!   first/refine with `EOBn` band runs), and both interleaved and non-interleaved scans.
//!   Unsupported lossy/lossless variants (lossless `SOF3`, differential `SOF5..=SOF7`, arithmetic
//!   `SOF9..=SOF11`/`SOF13..=SOF15`, hierarchical `DHP`, and non-8-bit precision) return typed
//!   errors.
//! - **Markers & metadata:** 8-bit and 16-bit quantization tables (`DQT`), canonical Huffman
//!   tables (`DHT`, 9-bit primary lookup with 16-bit fallback and strict non-oversubscription
//!   validation), restart intervals (`DRI` / `RST0..=RST7`), `APP0` JFIF density, `APP1` Exif
//!   (with leading `Exif\0\0` stripped), multi-chunk `APP2` `ICC_PROFILE` reassembly with
//!   `seq`/`total` validation (including out-of-order chunks), `APP14` Adobe color transform, and
//!   deferred-height `DNL` resolution, strict `EOI` termination, and skipping of `COM` and
//!   unknown `APPn` segments.
//! - **Transform & color:** Exact 13-bit fixed-point Loeffler/LLM 8×8 integer IDCT (with DC-only
//!   fast path), triangle (libjpeg-compatible 3:1 / 9:3:3:1 fancy) and nearest-neighbor chroma
//!   upsampling for 4:4:4, 4:2:2, 4:4:0, 4:2:0, and arbitrary `1..=4` sampling factors, and
//!   fixed-point `YCbCr`, `Gray`, `Rgb`, `Cmyk`, and `Ycck` conversion to opaque `RGBA8`, `RGB8`,
//!   or native/CMYK raw buffers.
//! - **Memory safety:** Every decode entrypoint validates [`DecodeLimits`] (dimensions, pixels,
//!   byte budgets, and progressive scan count) before allocating output, strip, or coefficient
//!   buffers, using fallible `try_reserve_exact` reservations. Single-scan `1×1` interleaved
//!   baseline streams decode tile-by-tile on the stack directly into caller slices (or via a
//!   reusable `min(height, 8)`-row band buffer for owned and row-streamed outputs).

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

mod color;
mod decode;
mod error;
mod huffman;
mod idct;
#[cfg(test)]
mod idct_tests;
mod info;
mod markers;
mod render;
mod scale;
mod scan;

pub use color::UpsampleFilter;
pub use decode::DecodeOptions;
pub use decode::DecodedJpeg;
pub use decode::decode_info;
pub use decode::decode_raw;
pub use decode::decode_raw_into;
pub use decode::decode_raw_into_with_options;
pub use decode::decode_raw_with_options;
pub use decode::decode_rgb8;
pub use decode::decode_rgb8_into;
pub use decode::decode_rgb8_into_with_options;
pub use decode::decode_rgb8_rows;
pub use decode::decode_rgb8_with_options;
pub use decode::decode_rgba8;
pub use decode::decode_rgba8_into;
pub use decode::decode_rgba8_into_with_options;
pub use decode::decode_rgba8_pixels;
pub use decode::decode_rgba8_with_options;
pub use error::DEFAULT_MAX_BYTES;
pub use error::DEFAULT_MAX_DIMENSION;
pub use error::DEFAULT_MAX_PIXELS;
pub use error::DEFAULT_MAX_SCANS;
pub use error::DecodeLimits;
pub use error::JpegError;
pub use info::AdobeTransform;
pub use info::ColorSpace;
pub use info::ComponentInfo;
pub use info::DensityUnit;
pub use info::Encoding;
pub use info::JfifInfo;
pub use info::JpegInfo;
pub use scale::IdctScale;
pub use scale::decode_rgb8_rows_scaled;
pub use scale::decode_rgb8_scaled;
pub use scale::decode_rgba8_scaled;
