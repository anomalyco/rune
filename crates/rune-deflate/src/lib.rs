//! Zero-dependency, `#![forbid(unsafe_code)]`, `#![no_std]` + `alloc` implementation of:
//!
//! - **RFC 1951** raw DEFLATE decompression and compression (levels `0..=9`).
//! - **RFC 1950** zlib container wrapping and unwrapping (with `FCHECK` and Adler-32 checks).
//! - **RFC 1952** gzip container wrapping and unwrapping (including `FEXTRA`, `FNAME`, `FCOMMENT`,
//!   `FHCRC`, CRC-32, `ISIZE`, and concatenated multi-member streams).
//! - **IEEE 802.3 CRC-32** (slicing-by-16, or slicing-by-8 on `wasm32`; incremental hasher and GF(2) `combine`).
//! - **Adler-32** (deferred-modulo 4 KiB blocks and incremental hasher).
//! - Reusable [`InflateScratch`] / [`DeflateScratch`] buffers for zero-allocation steady-state
//!   calls, plus optional `std` [`Read`](std::io::Read) / [`Write`](std::io::Write) adapters.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

mod adler32;
mod crc32;
mod deflate;
mod error;
mod gzip;
mod huffman;
mod inflate;
mod inflate_stream;
mod stream;
mod tables;
mod zlib;

pub use adler32::{Adler32, adler32};
pub use crc32::{Crc32, crc32, crc32_combine};
pub use deflate::{
    DEFAULT_LEVEL, compress_raw, compress_raw_into, compress_raw_with_scratch,
};
pub use error::DeflateError;
pub use gzip::{
    GzipLimits, compress_gzip, compress_gzip_with_scratch, decompress_gzip, decompress_gzip_limit,
    decompress_gzip_stream_with_limits, decompress_gzip_stream_with_scratch,
    decompress_gzip_with_limits, decompress_gzip_with_scratch,
};
pub use inflate::{
    InflateLimits, decompress_raw, decompress_raw_into, decompress_raw_limit,
    decompress_raw_with_scratch, inflate_raw_stream, inflate_raw_stream_with_limits,
    inflate_raw_stream_with_scratch,
};
pub use inflate_stream::{InflateProgress, ZlibInflater};
pub use stream::{DeflateScratch, InflateScratch};
#[cfg(feature = "std")]
pub use stream::{Decoder, Encoder, Format};
#[doc(hidden)]
pub use zlib::{ZlibDeflater, decompress_zlib_with_retired};
pub use zlib::{
    compress_zlib, compress_zlib_with_scratch, decompress_zlib, decompress_zlib_limit,
    decompress_zlib_with_scratch,
};