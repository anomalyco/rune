//! Zero-external-dependency, `#![forbid(unsafe_code)]`, `#![no_std]` + `alloc` PNG/APNG and GIF
//! image codecs built exclusively on [`rune_deflate`].
//!
//! - **PNG / APNG ([`png`]):** Full PNG decoder across all 5 color types (Grayscale 1/2/4/8/16,
//!   RGB 8/16, Indexed 1/2/4/8, Grayscale+Alpha 8/16, RGBA 8/16), `tRNS`, all 5 row filters,
//!   Adam7 interlacing, CRC-32 validation, zlib decompression with reusable scratch, metadata
//!   (`iCCP`, `sRGB`, `cICP`, `gAMA`, `cHRM`, `pHYs`, pre- and post-`IDAT` `eXIf`), APNG
//!   (`acTL`/`fcTL`/`fdAT`), row-by-row streaming, fused single-pass straight or premultiplied
//!   RGBA8 conversion (in-place when `raw_row_bytes + 1 >= 4 * width`), and a fast PNG encoder
//!   with adaptive row filtering.
//! - **GIF ([`gif`]):** GIF87a/89a streaming frame-by-frame decoder with variable-width LZW
//!   (2..=12 bits, clear/EOI/deferred-clear), global and local color tables, Graphic Control
//!   Extension (delay, transparent index, disposal), Netscape/ANIMEXTS loop count, ICC profile
//!   (`ICCRGBG1012`), and 4-pass interlacing.
//! - **Memory safety:** Every decode entrypoint enforces [`DecodeLimits`] before allocating
//!   output or intermediate buffers, using fallible `try_reserve_exact` reservations.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

mod error;
pub mod gif;
pub mod png;

pub use error::{CodecError, DecodeLimits};

/// Alpha channel representation requested from RGBA8 decode entrypoints.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AlphaMode {
    /// Unassociated (straight) alpha: RGB channels are independent of alpha.
    #[default]
    Straight,
    /// Associated (premultiplied) alpha: each RGB channel is rounded via
    /// `(c * a + 128 + ((c * a + 128) >> 8)) >> 8`.
    Premultiplied,
}

/// Premultiplies one 8-bit color channel `c` by 8-bit alpha `a`, matching `round(c * a / 255.0)`
/// exactly for all `256 * 256` input pairs.
#[inline]
pub const fn premultiply_channel(c: u8, a: u8) -> u8 {
    let t = (c as u32) * (a as u32) + 128;
    ((t + (t >> 8)) >> 8) as u8
}

/// Premultiplies a packed RGBA8 buffer in place using [`premultiply_channel`].
///
/// Any trailing bytes past a multiple of 4 are ignored.
#[inline]
pub fn premultiply_rgba8(rgba: &mut [u8]) {
    for px in rgba.chunks_exact_mut(4) {
        let a = px[3];
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else if a != 255 {
            px[0] = premultiply_channel(px[0], a);
            px[1] = premultiply_channel(px[1], a);
            px[2] = premultiply_channel(px[2], a);
        }
    }
}