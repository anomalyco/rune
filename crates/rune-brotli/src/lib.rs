//! Zero-dependency, `#![forbid(unsafe_code)]`, `#![no_std]` + `alloc` RFC 7932 Brotli
//! decompressor.
//!
//! # Capabilities
//!
//! - **Full RFC 7932 stream decoding:** Standard window sizes `WBITS` `10..=24` (rejecting the
//!   reserved `0x11` code), empty, metadata, uncompressed, and compressed meta-blocks, exuberant
//!   nibble validation, and strict zero-padding checks at every byte-alignment boundary.
//! - **Prefix codes:** Simple (1–4 symbol, including both 4-symbol tree shapes) and complex
//!   canonical Huffman codes up to 15 bits, built into two-level lookup tables (8-bit root LUT
//!   plus second-level subtables) with strict incomplete and oversubscribed checks.
//! - **Context modeling & block switching:** `LSB6`, `MSB6`, `UTF8`, and `SIGNED` literal context
//!   modes, run-length-encoded and inverse-move-to-front context maps, independent literal,
//!   insert-and-copy, and distance block-type/block-length switching, 704-entry insert-and-copy
//!   table, `NPOSTFIX`/`NDIRECT` distance parameterization, and 16 distance short codes backed by
//!   the `[16, 15, 11, 4]` distance ring buffer.
//! - **Static dictionary:** Exact 122,784-byte RFC 7932 Appendix A static dictionary (embedded
//!   compressed via `include_bytes!("dict_nodict.br")` without static-dictionary references and
//!   inflated lazily on first dictionary lookup) and all 121 Appendix B word transforms (`Identity`,
//!   `FermentFirst`/`UppercaseFirst`, `FermentAll`/`UppercaseAll`, `OmitFirst1..=9`,
//!   `OmitLast1..=9`, and prefix/suffix affixes).
//! - **Bounded allocation:** [`decompress_limit`] and [`decompress_into`] enforce an explicit
//!   output byte limit before allocating or expanding each meta-block, using fallible
//!   `try_reserve_exact` reservations with progressive growth.
//! - **Optional `std` adapter:** With the default `std` feature enabled, `Decompressor<R>`
//!   implements `std::io::Read` with a `(reader, buffer_size)` constructor compatible with WOFF2
//!   and buffers finite streams up to bounded defaults ([`DEFAULT_MAX_COMPRESSED_BYTES`] and
//!   [`DEFAULT_MAX_OUTPUT_BYTES`], 64 MiB each), customizable via `Decompressor::with_limit` and
//!   `Decompressor::with_limits`.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

mod bit;
mod context;
mod decode;
mod dict;
mod error;
mod huffman;
#[cfg(feature = "std")]
mod reader;
mod tables;

pub use decode::decompress;
pub use decode::decompress_into;
pub use decode::decompress_limit;
pub use error::BrotliError;
pub use error::DEFAULT_MAX_COMPRESSED_BYTES;
pub use error::DEFAULT_MAX_OUTPUT_BYTES;
#[cfg(feature = "std")]
pub use reader::Decompressor;
