//! Zero-dependency, `#![forbid(unsafe_code)]`, `#![no_std]` + `alloc` implementation of
//! **RFC 8878** Zstandard compression, decompression, and **xxHash64**.
//!
//! # Capabilities
//!
//! - **Frames:** Standard Zstandard frames (`0xFD2F_B528`), skippable frames
//!   (`0x184D_2A50..=0x184D_2A5F`), concatenated multi-frame streams, single-segment and windowed
//!   headers (`Window_Descriptor`, `Frame_Content_Size`, `Single_Segment`, `Content_Checksum`,
//!   `Dictionary_ID` validation), and trailing 32-bit `xxHash64` checksum verification.
//! - **Blocks:** Raw, RLE, and compressed blocks with Raw, RLE, Huffman-compressed (direct 4-bit
//!   and FSE-compressed weights, 1-stream and 4-stream reverse bitstreams up to 11 bits), and
//!   treeless repeat-table literals; sequences with predefined RFC 8878 Appendix A, RLE, custom
//!   FSE, and repeat FSE tables; exact RFC 8878 section 3.1.1.5 repeat-offset updates
//!   (`[1, 4, 8]`).
//! - **Encoding:** Valid RFC 8878 frames emitting raw, RLE, and compressed blocks via
//!   level-scaled hash-chain LZ77 (with lazy matching and up to an 8 MiB search window at high
//!   levels), Huffman-compressed literals, predefined/RLE/custom FSE sequence tables, and optional
//!   32-bit `xxHash64` content checksums.
//! - **Checksums:** One-shot [`xxhash64`] and streaming [`XxHash64`] hashers.
//! - **Memory safety:** Every decode entrypoint enforces [`DecodeLimits`] (`max_output_bytes`,
//!   `max_window_bytes`, frame counts) using fallible `try_reserve_exact` allocations.
//! - **Streaming I/O (`feature = "std"`):** Optional `Decoder` (`std::io::Read`, bounded-window
//!   block-by-block with `single_frame` and `window_log_max`) and `Encoder` (`std::io::Write`,
//!   with `window_log`, `include_checksum`, and `finish`).

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

mod block;
mod decode;
mod encode;
mod entropy_enc;
mod error;
mod fse;
mod huffman;
#[cfg(feature = "std")]
mod reader;
#[cfg(feature = "std")]
mod writer;
mod xxhash64;

pub use decode::DecodeScratch;
pub use decode::FrameHeader;
pub use decode::SKIPPABLE_MAGIC_MAX;
pub use decode::SKIPPABLE_MAGIC_MIN;
pub use decode::ZSTD_MAGIC;
pub use decode::ZSTD_MAGIC_BYTES;
pub use decode::decompress;
pub use decode::decompress_into;
pub use decode::decompress_limit;
pub use decode::decompress_single_frame;
pub use decode::decompress_with_limits;
pub use decode::is_zstd;
pub use decode::parse_frame_header;
pub use encode::DEFAULT_LEVEL;
pub use encode::DEFAULT_WINDOW_LOG;
pub use encode::EncodeOptions;
pub use encode::EncodeScratch;
pub use encode::compress;
pub use encode::compress_into;
pub use encode::compress_with_options;
pub use encode::compress_with_scratch;
pub use error::DEFAULT_MAX_CONSECUTIVE_EMPTY_FRAMES;
pub use error::DEFAULT_MAX_WINDOW_BYTES;
pub use error::DEFAULT_MAX_WINDOW_LOG;
pub use error::DecodeLimits;
pub use error::MAX_BLOCK_SIZE;
pub use error::MAX_WINDOW_LOG;
pub use error::MIN_WINDOW_LOG;
pub use error::ZstdError;
#[cfg(feature = "std")]
pub use reader::Decoder;
#[cfg(feature = "std")]
pub use writer::Encoder;
pub use xxhash64::XxHash64;
pub use xxhash64::xxhash64;
