#![forbid(unsafe_code)]
//! Pure-Rust RFC 9649 lossless WebP (`VP8L`) encoding of in-memory straight-alpha RGBA8 pixels.

use crate::ImageError;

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

#[cfg(feature = "webp")]
struct BitWriter<'a> {
    out: &'a mut Vec<u8>,
    buf: u64,
    bits: u32,
}

#[cfg(feature = "webp")]
impl<'a> BitWriter<'a> {
    #[inline]
    fn new(out: &'a mut Vec<u8>) -> Self {
        Self { out, buf: 0, bits: 0 }
    }

    #[inline]
    fn write_bits(&mut self, val: u32, n: u32) {
        debug_assert!(n <= 24);
        self.buf |= (u64::from(val) & ((1u64 << n) - 1)) << self.bits;
        self.bits += n;
        while self.bits >= 8 {
            self.out.push((self.buf & 0xff) as u8);
            self.buf >>= 8;
            self.bits -= 8;
        }
    }

    #[inline]
    fn finish(mut self) {
        if self.bits > 0 {
            self.out.push((self.buf & 0xff) as u8);
            self.buf = 0;
            self.bits = 0;
        }
    }
}

/// Per-channel VP8L prefix-code representation (RFC 9649 Section 3.4.2).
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
    let bits_per_px =
        green.bits_per_pixel() + red.bits_per_pixel() + blue.bits_per_pixel() + alpha.bits_per_pixel();
    let data_bytes = (pixels * bits_per_px).div_ceil(8);
    // 20-byte RIFF/WEBP/VP8L header + 5-byte VP8L signature/dims + <= 180-byte prefix headers + pad.
    let reserve_len = data_bytes
        .checked_add(206)
        .ok_or_else(|| ImageError("WebP image exceeds available memory".into()))?;
    let mut out = Vec::new();
    out.try_reserve_exact(reserve_len)
        .map_err(|_| ImageError("WebP image exceeds available memory".into()))?;

    out.resize(20, 0);
    let header_bits = (width - 1) | ((height - 1) << 14) | (u32::from(alpha_is_used) << 28);
    out.push(0x2f);
    out.extend_from_slice(&header_bits.to_le_bytes());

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
