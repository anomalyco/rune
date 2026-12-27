#![forbid(unsafe_code)]
//! Pure-Rust RFC 9649 lossless WebP (`VP8L`) encoding of in-memory straight-alpha RGBA8 pixels.

#[cfg(feature = "webp")]
mod huffman;
#[cfg(feature = "webp")]
mod lz77;
#[cfg(feature = "webp")]
mod transform;

use crate::ImageError;

#[cfg(feature = "webp")]
use self::huffman::BitWriter;
#[cfg(feature = "webp")]
use self::lz77::EncodedStream;

/// Maximum image width or height allowed by the lossless WebP (`VP8L`) bitstream format
/// (14-bit dimension minus one).
#[cfg(feature = "webp")]
const MAX_WEBP_LOSSLESS_SIDE: u32 = 16_384;

/// Maximum input RGBA8 buffer length (`64 MiB`, up to `4096 × 4096` RGBA8 pixels).
///
/// Capping input bytes at `MAX_ALLOC / 4` keeps peak encoder allocations comfortably within
/// Rune's `256 MiB` [`crate::MAX_ALLOC`] ceiling.
#[cfg(feature = "webp")]
const MAX_WEBP_LOSSLESS_INPUT_BYTES: u64 = crate::MAX_ALLOC / 4;

/// Default VP8L color-cache bits (`64` entries) for non-palette images with `>= 256` pixels.
#[cfg(feature = "webp")]
const DEFAULT_COLOR_CACHE_BITS: u32 = 6;

#[cfg(not(feature = "webp"))]
#[cold]
#[inline(never)]
fn needs_webp_feature() -> ImageError {
    ImageError("WebP encoding needs rune's `webp` feature".into())
}

#[cfg(feature = "webp")]
fn validate_webp_lossless_dims(
    width: u32,
    height: u32,
    byte_len: usize,
) -> Result<(), ImageError> {
    if width == 0 || height == 0 {
        return Err(ImageError("WebP image dimensions must be non-zero".into()));
    }
    let expected = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)?.checked_mul(4)));
    if expected != Some(byte_len) {
        return Err(ImageError(
            "RGBA buffer length does not match width * height * 4".into(),
        ));
    }
    if width > MAX_WEBP_LOSSLESS_SIDE || height > MAX_WEBP_LOSSLESS_SIDE {
        return Err(ImageError(
            "WebP lossless dimensions exceed 16384 pixels a side".into(),
        ));
    }
    if (byte_len as u64) > MAX_WEBP_LOSSLESS_INPUT_BYTES {
        return Err(ImageError(
            "WebP image exceeds maximum 64 MiB input allocation budget".into(),
        ));
    }
    Ok(())
}

/// Per-channel VP8L prefix-code representation for the uncompressed/flat fast path
/// (RFC 9649 Section 3.4.2).
#[cfg(feature = "webp")]
#[derive(Clone, Copy)]
enum ChannelCode {
    /// One unique channel value (simple 1-symbol code, 0 bits/pixel).
    Single(u8),
    /// Two distinct channel values stored sorted `s0 < s1` (simple 2-symbol code, 1 bit/pixel).
    Two(u8, u8),
    /// Three or more distinct values: uniform 8-bit canonical code over all 256 literals.
    Full8Bit,
}

#[cfg(feature = "webp")]
impl ChannelCode {
    fn classify(rgba: &[u8], offset: usize) -> Self {
        let first = rgba[offset];
        let mut second: Option<u8> = None;
        for px in rgba.chunks_exact(4).skip(1) {
            let v = px[offset];
            if v == first {
                continue;
            }
            match second {
                None => second = Some(v),
                Some(s) if s == v => continue,
                Some(_) => return Self::Full8Bit,
            }
        }
        match second {
            None => Self::Single(first),
            Some(s) if first < s => Self::Two(first, s),
            Some(s) => Self::Two(s, first),
        }
    }

    #[inline]
    const fn bits_per_pixel(self) -> usize {
        match self {
            Self::Single(_) => 0,
            Self::Two(_, _) => 1,
            Self::Full8Bit => 8,
        }
    }

    #[inline]
    const fn header_bits(self, alphabet_size: usize) -> usize {
        match self {
            Self::Single(s0) => 2 + if s0 <= 1 { 2 } else { 9 },
            Self::Two(s0, _) => 2 + (if s0 <= 1 { 2 } else { 9 }) + 8,
            Self::Full8Bit => 1 + 4 + 12 * 3 + 1 + 256 + (alphabet_size - 256),
        }
    }

    fn write_first_simple(bw: &mut BitWriter<'_>, s0: u8) {
        if s0 <= 1 {
            bw.write_bits(0, 1);
            bw.write_bits(u32::from(s0), 1);
        } else {
            bw.write_bits(1, 1);
            bw.write_bits(u32::from(s0), 8);
        }
    }

    fn write_header(self, bw: &mut BitWriter<'_>, alphabet_size: usize) {
        match self {
            Self::Single(s0) => {
                bw.write_bits(1, 1); // simple code
                bw.write_bits(0, 1); // 1 symbol
                Self::write_first_simple(bw, s0);
            }
            Self::Two(s0, s1) => {
                bw.write_bits(1, 1); // simple code
                bw.write_bits(1, 1); // 2 symbols
                Self::write_first_simple(bw, s0);
                bw.write_bits(u32::from(s1), 8);
            }
            Self::Full8Bit => {
                bw.write_bits(0, 1); // normal canonical code
                bw.write_bits(8, 4); // num_code_lengths = 4 + 8 = 12
                // RFC 9649 code-length order prefix: [17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8].
                // Give length 1 to symbols 0 (index 2 -> bit 0) and 8 (index 11 -> bit 1).
                for i in 0..12u32 {
                    bw.write_bits(u32::from(i == 2 || i == 11), 3);
                }
                bw.write_bits(0, 1); // use_max_symbol = false
                for _ in 0..32 {
                    bw.write_bits(0xff, 8); // 256 literal symbols of length 8
                }
                let trailing_zeros = alphabet_size - 256;
                if trailing_zeros > 0 {
                    bw.write_bits(0, trailing_zeros as u32);
                }
            }
        }
    }

    #[inline]
    fn write_symbol(self, bw: &mut BitWriter<'_>, val: u8) {
        match self {
            Self::Single(_) => {}
            Self::Two(_, s1) => bw.write_bits(u32::from(val == s1), 1),
            Self::Full8Bit => bw.write_bits(u32::from(val.reverse_bits()), 8),
        }
    }
}

/// Allocates a RIFF/WEBP/VP8L output buffer pre-sized for `vp8l_bitstream_bytes` payload bytes
/// (after the 5-byte VP8L header) and writes the 20-byte RIFF header placeholder + 5-byte VP8L
/// signature/dimensions header.
#[cfg(feature = "webp")]
fn begin_vp8l_riff(
    width: u32,
    height: u32,
    alpha_is_used: bool,
    vp8l_bitstream_bytes: usize,
) -> Result<Vec<u8>, ImageError> {
    // 20-byte RIFF/WEBP/VP8L header + 5-byte VP8L header + payload + optional 1-byte RIFF pad.
    let reserve_len = vp8l_bitstream_bytes
        .checked_add(26)
        .ok_or_else(|| ImageError("WebP image exceeds available memory".into()))?;
    let mut out = Vec::new();
    out.try_reserve_exact(reserve_len)
        .map_err(|_| ImageError("WebP image exceeds available memory".into()))?;

    out.resize(20, 0);
    let header_bits = (width - 1) | ((height - 1) << 14) | (u32::from(alpha_is_used) << 28);
    out.push(0x2f);
    out.extend_from_slice(&header_bits.to_le_bytes());
    Ok(out)
}

/// Finalizes the RIFF/WEBP/VP8L chunk header lengths and odd-length padding byte.
#[cfg(feature = "webp")]
fn finish_vp8l_riff(mut out: Vec<u8>) -> Result<Vec<u8>, ImageError> {
    let payload_len = out.len() - 20;
    let payload_u32 = u32::try_from(payload_len)
        .map_err(|_| ImageError("WebP image exceeds maximum chunk size".into()))?;
    if (payload_len & 1) == 1 {
        out.push(0);
    }
    let riff_len = u32::try_from(out.len() - 8)
        .map_err(|_| ImageError("WebP image exceeds maximum RIFF size".into()))?;
    out[0..4].copy_from_slice(b"RIFF");
    out[4..8].copy_from_slice(&riff_len.to_le_bytes());
    out[8..12].copy_from_slice(b"WEBP");
    out[12..16].copy_from_slice(b"VP8L");
    out[16..20].copy_from_slice(&payload_u32.to_le_bytes());
    Ok(out)
}

/// Fast literal-only VP8L writer for single-color inputs (0 bpp) and incompressible noise fallback.
#[cfg(feature = "webp")]
#[allow(clippy::too_many_arguments)]
fn encode_uncompressed_vp8l(
    width: u32,
    height: u32,
    rgba: &[u8],
    alpha_is_used: bool,
    green: ChannelCode,
    red: ChannelCode,
    blue: ChannelCode,
    alpha: ChannelCode,
    bitstream_bytes: usize,
) -> Result<Vec<u8>, ImageError> {
    let mut out = begin_vp8l_riff(width, height, alpha_is_used, bitstream_bytes)?;
    let mut bw = BitWriter::new(&mut out);
    bw.write_bits(0, 1); // no transforms
    bw.write_bits(0, 1); // no color cache
    bw.write_bits(0, 1); // single prefix-code group (no meta-prefix image)
    green.write_header(&mut bw, 256 + 24);
    red.write_header(&mut bw, 256);
    blue.write_header(&mut bw, 256);
    alpha.write_header(&mut bw, 256);
    ChannelCode::Single(0).write_header(&mut bw, 40); // unused distance code

    for px in rgba.chunks_exact(4) {
        green.write_symbol(&mut bw, px[1]);
        red.write_symbol(&mut bw, px[0]);
        blue.write_symbol(&mut bw, px[2]);
        alpha.write_symbol(&mut bw, px[3]);
    }
    bw.finish();
    finish_vp8l_riff(out)
}

#[cfg(feature = "webp")]
fn encode_vp8l_riff(
    width: u32,
    height: u32,
    rgba: &[u8],
    alpha_is_used: bool,
) -> Result<Vec<u8>, ImageError> {
    validate_webp_lossless_dims(width, height, rgba.len())?;

    let green = ChannelCode::classify(rgba, 1);
    let red = ChannelCode::classify(rgba, 0);
    let blue = ChannelCode::classify(rgba, 2);
    let alpha = ChannelCode::classify(rgba, 3);

    let pixels = (width as usize) * (height as usize);
    let bits_per_px = green.bits_per_pixel()
        + red.bits_per_pixel()
        + blue.bits_per_pixel()
        + alpha.bits_per_pixel();
    let uncompressed_header_bits = 3
        + green.header_bits(256 + 24)
        + red.header_bits(256)
        + blue.header_bits(256)
        + alpha.header_bits(256)
        + ChannelCode::Single(0).header_bits(40);
    let uncompressed_bitstream_bytes = (uncompressed_header_bits + pixels * bits_per_px).div_ceil(8);

    // Fast path: flat single-color images (0 bpp, e.g. 28 bytes for all-zero 384x384) and tiny
    // images where transform/Huffman headers cannot pay for themselves.
    if bits_per_px == 0 || pixels <= 4 {
        return encode_uncompressed_vp8l(
            width,
            height,
            rgba,
            alpha_is_used,
            green,
            red,
            blue,
            alpha,
            uncompressed_bitstream_bytes,
        );
    }

    // Palette path: images with 2..=256 unique RGBA colors use VP8L ColorIndexing (with 1/2/4/8-bit
    // pixel bundling) + LZ77 + canonical Huffman coding.
    if pixels >= 16
        && let Some(pal) = transform::try_extract_palette(width, height, rgba)?
    {
        let table_size = pal.delta_palette.len() as u32;
        let palette_stream =
            EncodedStream::build(table_size, &pal.delta_palette, false, false, 0, 2)?;
        let main_stream =
            EncodedStream::build(pal.packed_width, &pal.packed_pixels, true, true, 0, 3)?;
        let total_bits = 1 + 2 + 8 + palette_stream.total_bits + 1 + main_stream.total_bits;
        let compressed_bytes = total_bits.div_ceil(8);
        if compressed_bytes < uncompressed_bitstream_bytes {
            let mut out = begin_vp8l_riff(width, height, alpha_is_used, compressed_bytes)?;
            let mut bw = BitWriter::new(&mut out);
            bw.write_bits(1, 1); // transform present
            bw.write_bits(3, 2); // ColorIndexing transform
            bw.write_bits(table_size - 1, 8);
            palette_stream.write(&mut bw, &pal.delta_palette, false)?;
            bw.write_bits(0, 1); // no more transforms
            main_stream.write(&mut bw, &pal.packed_pixels, true)?;
            bw.finish();
            debug_assert_eq!(out.len(), 25 + compressed_bytes);
            return finish_vp8l_riff(out);
        }
        return encode_uncompressed_vp8l(
            width,
            height,
            rgba,
            alpha_is_used,
            green,
            red,
            blue,
            alpha,
            uncompressed_bitstream_bytes,
        );
    }

    // General RGBA path: in-place per-tile Predictor + entropy-gated SubtractGreen + bounded LZ77
    // with 2D distance map + color cache + length-limited canonical Huffman coding.
    let mut argb = transform::rgba_to_argb(rgba)?;
    let pred = transform::apply_predictor_in_place(width, height, &mut argb)?;
    let use_subtract_green = transform::maybe_apply_subtract_green(&mut argb);

    let pred_stream =
        EncodedStream::build(pred.block_w, &pred.modes, false, pred.modes.len() >= 16, 0, 2)?;
    let cache_bits = if pixels >= 256 { DEFAULT_COLOR_CACHE_BITS } else { 0 };
    let main_stream = EncodedStream::build(width, &argb, true, true, cache_bits, 2)?;

    let mut total_bits = 1 + 2 + 3 + pred_stream.total_bits;
    if use_subtract_green {
        total_bits += 1 + 2;
    }
    total_bits += 1 + main_stream.total_bits;
    let compressed_bytes = total_bits.div_ceil(8);

    if compressed_bytes < uncompressed_bitstream_bytes {
        let mut out = begin_vp8l_riff(width, height, alpha_is_used, compressed_bytes)?;
        let mut bw = BitWriter::new(&mut out);
        bw.write_bits(1, 1); // transform present
        bw.write_bits(0, 2); // Predictor transform
        bw.write_bits(pred.size_bits - 2, 3);
        pred_stream.write(&mut bw, &pred.modes, false)?;
        if use_subtract_green {
            bw.write_bits(1, 1); // transform present
            bw.write_bits(2, 2); // SubtractGreen transform
        }
        bw.write_bits(0, 1); // no more transforms
        main_stream.write(&mut bw, &argb, true)?;
        bw.finish();
        debug_assert_eq!(out.len(), 25 + compressed_bytes);
        return finish_vp8l_riff(out);
    }

    // Incompressible inputs (such as uniform noise) fall back to the literal 8-bit stream so
    // encoded size never exceeds the uncompressed baseline.
    drop(main_stream);
    drop(pred_stream);
    drop(pred);
    drop(argb);
    encode_uncompressed_vp8l(
        width,
        height,
        rgba,
        alpha_is_used,
        green,
        red,
        blue,
        alpha,
        uncompressed_bitstream_bytes,
    )
}

#[cfg(all(test, feature = "webp"))]
#[allow(dead_code)]
pub(crate) fn encode_webp_lossless_with_alpha_flag(
    width: u32,
    height: u32,
    rgba: &[u8],
    alpha_is_used: bool,
) -> Result<Vec<u8>, ImageError> {
    encode_vp8l_riff(width, height, rgba, alpha_is_used)
}

/// Encodes in-memory straight-alpha sRGB RGBA8 pixels (`width * height * 4` bytes, rows top first)
/// into a lossless WebP (`VP8L`) image.
///
/// Validates dimensions and buffer length before encoding so malformed or oversized inputs return
/// [`ImageError`] instead of panicking:
/// - Rejects zero width or height.
/// - Rejects buffers whose byte length does not equal `width * height * 4` (checked for overflow).
/// - Rejects dimensions exceeding WebP lossless's 16,384 px-per-side limit.
/// - Rejects RGBA buffers exceeding `64 MiB` (`4096 × 4096` RGBA8 pixels; `MAX_ALLOC / 4`) so
///   peak encoder allocations stay comfortably within Rune's `256 MiB` allocation ceiling.
/// - Returns an [`ImageError`] naming `` `webp` `` when the `webp` Cargo feature is disabled.
pub fn encode_webp_lossless(
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<Vec<u8>, ImageError> {
    #[cfg(not(feature = "webp"))]
    {
        let _ = (width, height, rgba);
        Err(needs_webp_feature())
    }
    #[cfg(feature = "webp")]
    {
        encode_vp8l_riff(width, height, rgba, true)
    }
}

#[cfg(test)]
#[path = "webp_tests.rs"]
mod tests;
