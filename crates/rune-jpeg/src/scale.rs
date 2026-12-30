//! Reduced-size IDCT scale selection (`1/1`, `1/2`, `1/4`, `1/8`) and additive scaled decode
//! entrypoints.

use crate::color::OutputFormat;
use crate::decode::{DecodeOptions, DecodedJpeg, decode_alloc_scaled, decode_rows_scaled};
use crate::error::JpegError;
use crate::huffman::{BitReader, HuffmanTable};
use crate::idct::{idct_1x1, idct_2x2, idct_4x4, idct_8x8, idct_dc_only, idct_dc_only_n};
use crate::info::{ComponentInfo, JpegInfo};
use crate::scan::{decode_block_sequential, decode_block_sequential_dc_only};

/// Power-of-two inverse-DCT output scale factor.
///
/// Each 8×8 DCT block is inverse-transformed directly to `block_size × block_size` samples using
/// exact box-averaged fixed-point kernels (matching `libjpeg`'s reduced-IDCT scaling), skipping
/// unused rows/columns and avoiding full-resolution upsampling and color conversion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum IdctScale {
    /// Full-resolution `1/1` (8×8 IDCT, bit-identical to unscaled decode).
    #[default]
    Full,
    /// Half-resolution `1/2` (4×4 IDCT, `ceil(w / 2) × ceil(h / 2)`).
    Half,
    /// Quarter-resolution `1/4` (2×2 IDCT, `ceil(w / 4) × ceil(h / 4)`).
    Quarter,
    /// Eighth-resolution `1/8` (1×1 DC-only IDCT, `ceil(w / 8) × ceil(h / 8)`).
    Eighth,
}

impl IdctScale {
    /// Returns the scale denominator (`1`, `2`, `4`, or `8`).
    #[inline]
    pub const fn denom(self) -> u32 {
        match self {
            Self::Full => 1,
            Self::Half => 2,
            Self::Quarter => 4,
            Self::Eighth => 8,
        }
    }

    /// Returns the output sample width and height of one 8×8 DCT block (`8`, `4`, `2`, or `1`).
    #[inline]
    pub const fn block_size(self) -> usize {
        match self {
            Self::Full => 8,
            Self::Half => 4,
            Self::Quarter => 2,
            Self::Eighth => 1,
        }
    }

    /// Returns the scaled output dimensions `(ceil(width / denom), ceil(height / denom))`.
    #[inline]
    pub const fn dimensions(self, width: u32, height: u32) -> (u32, u32) {
        let d = self.denom();
        (width.div_ceil(d), height.div_ceil(d))
    }

    /// Selects the smallest output scale (`1/8`, `1/4`, `1/2`, or `1/1`) where both
    /// `src_w / denom >= target_w` and `src_h / denom >= target_h`.
    ///
    /// Returns [`Self::Full`] when either target dimension is zero or when halving would shrink
    /// either axis below its target (including 1-pixel-thin strips).
    #[inline]
    pub const fn for_target(src_w: u32, src_h: u32, target_w: u32, target_h: u32) -> Self {
        if target_w == 0 || target_h == 0 {
            return Self::Full;
        }
        if src_w / 8 >= target_w && src_h / 8 >= target_h {
            Self::Eighth
        } else if src_w / 4 >= target_w && src_h / 4 >= target_h {
            Self::Quarter
        } else if src_w / 2 >= target_w && src_h / 2 >= target_h {
            Self::Half
        } else {
            Self::Full
        }
    }
}

/// Returns `true` when `components` supports reduced-size IDCT (single-component grayscale or any
/// frame whose component sampling factors evenly divide `(max_h, max_v)`, including 4:4:4, 4:2:2,
/// 4:4:0, and 4:2:0). Non-dividing ratios such as `3:2` return `false` and fall back to `1/1`.
#[inline]
pub(crate) fn supports_reduced_idct(components: &[ComponentInfo]) -> bool {
    if components.is_empty() {
        return false;
    }
    if components.len() == 1 {
        return true;
    }
    let mut max_h = 0usize;
    let mut max_v = 0usize;
    for c in components {
        if c.h_samp == 0 || c.v_samp == 0 {
            return false;
        }
        max_h = max_h.max(usize::from(c.h_samp));
        max_v = max_v.max(usize::from(c.v_samp));
    }
    components
        .iter()
        .all(|c| max_h % usize::from(c.h_samp) == 0 && max_v % usize::from(c.v_samp) == 0)
}

/// Entropy-decodes one sequential (`SOF0`/`SOF1`) block and writes its `scale`-sized IDCT output
/// into `dst` with row stride `stride`.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_and_idct_sequential(
    br: &mut BitReader<'_>,
    dc: &HuffmanTable,
    ac: &HuffmanTable,
    dc_pred: &mut i32,
    coeff: &mut [i16; 64],
    quant: &[u16; 64],
    dst: &mut [u8],
    stride: usize,
    scale: IdctScale,
) -> Result<(), JpegError> {
    if scale == IdctScale::Eighth {
        let dc_val = decode_block_sequential_dc_only(br, dc, ac, dc_pred)?;
        idct_1x1(dc_val, quant[0], dst);
        return Ok(());
    }
    let dc_only = decode_block_sequential(br, dc, ac, dc_pred, coeff)?;
    match scale {
        IdctScale::Full => {
            if dc_only {
                idct_dc_only(coeff[0], quant[0], dst, stride);
            } else {
                idct_8x8(coeff, quant, dst, stride);
            }
        }
        IdctScale::Half => {
            if dc_only {
                idct_dc_only_n(coeff[0], quant[0], dst, stride, 4);
            } else {
                idct_4x4(coeff, quant, dst, stride);
            }
        }
        IdctScale::Quarter => {
            if dc_only {
                idct_dc_only_n(coeff[0], quant[0], dst, stride, 2);
            } else {
                idct_2x2(coeff, quant, dst, stride);
            }
        }
        IdctScale::Eighth => unreachable!(),
    }
    Ok(())
}

/// Decodes a JPEG stream into opaque packed `RGBA8` at the requested [`IdctScale`].
///
/// Unsupported subsampling ratios (where a component's sampling factor does not evenly divide the
/// frame maximum, such as `3:2`) fall back to [`IdctScale::Full`]. The returned
/// [`DecodedJpeg::info`] reports the actual decoded `width` and `height` (matching
/// [`JpegInfo::scaled_dimensions`]), while [`DecodeOptions::limits`] still validates the full
/// source frame dimensions and pixel count.
pub fn decode_rgba8_scaled(
    bytes: &[u8],
    options: DecodeOptions,
    scale: IdctScale,
) -> Result<DecodedJpeg, JpegError> {
    decode_alloc_scaled(bytes, options, OutputFormat::Rgba8, true, scale)
}

/// Decodes a JPEG stream into packed `RGB8` at the requested [`IdctScale`].
///
/// Unsupported subsampling ratios fall back to [`IdctScale::Full`]. The returned
/// [`DecodedJpeg::info`] reports the actual decoded `width` and `height` (matching
/// [`JpegInfo::scaled_dimensions`]), while [`DecodeOptions::limits`] still validates the full
/// source frame dimensions and pixel count.
pub fn decode_rgb8_scaled(
    bytes: &[u8],
    options: DecodeOptions,
    scale: IdctScale,
) -> Result<DecodedJpeg, JpegError> {
    decode_alloc_scaled(bytes, options, OutputFormat::Rgb8, true, scale)
}

/// Decodes a JPEG stream into sequential packed `RGB8` rows at the requested [`IdctScale`],
/// invoking `on_row` with `out_w * 3` bytes per scanline without allocating a full-frame pixel
/// buffer.
///
/// Call [`crate::decode_info`] and [`JpegInfo::scaled_dimensions`] beforehand to obtain
/// `(out_w, out_h)` (including any `1/1` fallback for unsupported subsampling ratios). Stops
/// decoding immediately and returns the callback's error if `on_row` returns `Err`. Omits
/// `icc_profile` and `exif` allocations; the returned [`JpegInfo`] reports `(out_w, out_h)`.
pub fn decode_rgb8_rows_scaled<F>(
    bytes: &[u8],
    options: DecodeOptions,
    scale: IdctScale,
    on_row: F,
) -> Result<JpegInfo, JpegError>
where
    F: FnMut(&[u8]) -> Result<(), JpegError>,
{
    decode_rows_scaled(bytes, options, OutputFormat::Rgb8, scale, on_row)
}

#[cfg(test)]
#[path = "scale_tests.rs"]
mod tests;
