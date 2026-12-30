//! Public JPEG metadata types, validated frame/scan geometry, and multi-chunk `APP2`
//! `ICC_PROFILE` state machine.

use alloc::vec::Vec;

use crate::error::{JpegError, try_alloc_vec};
use crate::scale::{IdctScale, supports_reduced_idct};

/// Maximum number of supported components in a JPEG frame.
pub(crate) const MAX_COMPONENTS: usize = 4;

/// Decoded native JPEG color space inferred from component count, component IDs, `APP0` JFIF, and
/// `APP14` Adobe transform markers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorSpace {
    /// Single-component grayscale (`Y`).
    Gray,
    /// Three-component RGB (`R`, `G`, `B`).
    Rgb,
    /// Three-component ITU-R BT.601 YCbCr (`Y`, `Cb`, `Cr`).
    YCbCr,
    /// Four-component CMYK (Adobe inverted convention: `255` = 0% ink, `0` = 100% ink).
    Cmyk,
    /// Four-component YCCK (`Y`, `Cb`, `Cr`, `K`; Adobe transform `2`).
    Ycck,
}

impl ColorSpace {
    /// Returns the number of channels per pixel in this color space (`1`, `3`, or `4`).
    #[inline]
    pub const fn channels(self) -> usize {
        match self {
            Self::Gray => 1,
            Self::Rgb | Self::YCbCr => 3,
            Self::Cmyk | Self::Ycck => 4,
        }
    }
}

/// JPEG DCT frame coding process from the `SOF` marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    /// `SOF0` baseline sequential DCT.
    Baseline,
    /// `SOF1` extended sequential DCT (Huffman).
    ExtendedSequential,
    /// `SOF2` progressive DCT (Huffman).
    Progressive,
}

/// Color transform code declared in an `APP14` `Adobe` marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdobeTransform {
    /// Code `0`: RGB for 3 components, CMYK for 4 components.
    Unknown,
    /// Code `1`: YCbCr (3 components).
    YCbCr,
    /// Code `2`: YCCK (4 components).
    Ycck,
}

/// Pixel-density units declared in an `APP0` `JFIF` marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DensityUnit {
    /// Unitless aspect ratio.
    None,
    /// Dots per inch.
    DotsPerInch,
    /// Dots per centimeter.
    DotsPerCm,
}

/// Parsed `APP0` `JFIF` header fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JfifInfo {
    /// JFIF major version (typically `1`).
    pub version_major: u8,
    /// JFIF minor version (typically `1` or `2`).
    pub version_minor: u8,
    /// Pixel density unit.
    pub units: DensityUnit,
    /// Horizontal pixel density.
    pub x_density: u16,
    /// Vertical pixel density.
    pub y_density: u16,
}

/// Per-component descriptor parsed from the `SOF` frame header.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ComponentInfo {
    /// Component identifier from `SOF` (e.g. `1`, `2`, `3` or `b'R'`, `b'G'`, `b'B'`).
    pub id: u8,
    /// Horizontal sampling factor (`1..=4`).
    pub h_samp: u8,
    /// Vertical sampling factor (`1..=4`).
    pub v_samp: u8,
    /// Quantization table slot selector (`0..=3`).
    pub quant_table: u8,
}

/// Parsed JPEG frame dimensions, color space, and extracted `APPn` metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JpegInfo {
    /// Image width in pixels (`1..=65535`).
    pub width: u32,
    /// Image height in pixels (`1..=65535`).
    pub height: u32,
    /// Sample bit precision (always `8`).
    pub precision: u8,
    /// Number of color components (`1`, `3`, or `4`).
    pub num_components: u8,
    /// Inferred native color space.
    pub color_space: ColorSpace,
    /// Frame DCT coding process (`Baseline`, `ExtendedSequential`, or `Progressive`).
    pub encoding: Encoding,
    pub(crate) components: [ComponentInfo; MAX_COMPONENTS],
    /// Reassembled `APP2` `ICC_PROFILE` payload, if all `1..=total` chunks were valid and within
    /// the metadata byte ceiling. Always `None` on `*_into` decode entrypoints.
    pub icc_profile: Option<Vec<u8>>,
    /// Raw TIFF bytes from the first `APP1` `Exif\0\0` segment (with the 6-byte `Exif\0\0` prefix
    /// stripped), if present and within the metadata byte ceiling. Always `None` on `*_into`
    /// decode entrypoints.
    pub exif: Option<Vec<u8>>,
    /// Color transform from `APP14` `Adobe`, if present.
    pub adobe_transform: Option<AdobeTransform>,
    /// Density metadata from `APP0` `JFIF`, if present.
    pub jfif: Option<JfifInfo>,
    /// Restart interval in MCUs from the most recent `DRI` marker (`0` disables restarts).
    pub restart_interval: u16,
}

impl JpegInfo {
    /// Returns the active component descriptors (length [`Self::num_components`], clamped to at
    /// most 4).
    #[inline]
    pub fn components(&self) -> &[ComponentInfo] {
        &self.components[..usize::from(self.num_components).min(MAX_COMPONENTS)]
    }

    #[inline]
    const fn byte_len(&self, channels: usize) -> Option<usize> {
        let Some(px) = (self.width as u64).checked_mul(self.height as u64) else {
            return None;
        };
        let Some(total) = px.checked_mul(channels as u64) else {
            return None;
        };
        if total > (isize::MAX as u64) {
            return None;
        }
        Some(total as usize)
    }

    /// Returns the exact byte length required for packed `RGBA8` output (`width * height * 4`).
    #[inline]
    pub const fn rgba8_byte_len(&self) -> Option<usize> {
        self.byte_len(4)
    }

    /// Returns the exact byte length required for packed `RGB8` output (`width * height * 3`).
    #[inline]
    pub const fn rgb8_byte_len(&self) -> Option<usize> {
        self.byte_len(3)
    }

    /// Returns the exact byte length required for raw output (`width * height * channels`).
    #[inline]
    pub const fn raw_byte_len(&self) -> Option<usize> {
        self.byte_len(self.color_space.channels())
    }

    /// Returns the [`IdctScale`] that scaled decode entrypoints will actually apply for
    /// `requested`, falling back to [`IdctScale::Full`] when the frame's subsampling ratios do
    /// not evenly divide the frame maximum (for example `3:2`).
    #[inline]
    pub fn effective_scale(&self, requested: IdctScale) -> IdctScale {
        if requested == IdctScale::Full || !supports_reduced_idct(self.components()) {
            IdctScale::Full
        } else {
            requested
        }
    }

    /// Returns the decoded output dimensions `(width, height)` produced for `requested`,
    /// accounting for any fallback to [`IdctScale::Full`].
    #[inline]
    pub fn scaled_dimensions(&self, requested: IdctScale) -> (u32, u32) {
        self.effective_scale(requested).dimensions(self.width, self.height)
    }
}

/// Validated `SOF` frame geometry.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FrameHeader {
    pub(crate) encoding: Encoding,
    pub(crate) precision: u8,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) num_components: usize,
    pub(crate) components: [ComponentInfo; MAX_COMPONENTS],
    pub(crate) max_h: usize,
    pub(crate) max_v: usize,
    pub(crate) mcus_x: usize,
    pub(crate) mcus_y: usize,
}

impl FrameHeader {
    /// Actual (unpadded) sample dimensions `(comp_w, comp_h)` for component `idx`.
    #[inline]
    pub(crate) fn comp_size(&self, idx: usize) -> (usize, usize) {
        let c = self.components[idx];
        let cw = (self.width as usize * usize::from(c.h_samp)).div_ceil(self.max_h);
        let ch = (self.height as usize * usize::from(c.v_samp)).div_ceil(self.max_v);
        (cw, ch)
    }

    /// Actual (unpadded) 8×8 block counts `(blocks_x, blocks_y)` coded by non-interleaved scans.
    #[inline]
    pub(crate) fn comp_blocks(&self, idx: usize) -> (usize, usize) {
        let (cw, ch) = self.comp_size(idx);
        (cw.div_ceil(8), ch.div_ceil(8))
    }

    /// MCU-padded 8×8 block dimensions `(padded_bx, padded_by)` for component `idx`.
    #[inline]
    pub(crate) fn padded_blocks(&self, idx: usize) -> (usize, usize) {
        let c = self.components[idx];
        (self.mcus_x * usize::from(c.h_samp), self.mcus_y * usize::from(c.v_samp))
    }

    /// `true` when every component's sampling factor evenly divides `(max_h, max_v)`.
    #[inline]
    pub(crate) fn has_uniform_divisors(&self) -> bool {
        for i in 0..self.num_components {
            let c = self.components[i];
            if self.max_h % usize::from(c.h_samp) != 0 || self.max_v % usize::from(c.v_samp) != 0 {
                return false;
            }
        }
        true
    }

    /// Resolves `requested` to [`IdctScale::Full`] when reduced IDCT is unsupported.
    #[inline]
    pub(crate) fn effective_scale(&self, requested: IdctScale) -> IdctScale {
        if requested == IdctScale::Full
            || !supports_reduced_idct(&self.components[..self.num_components])
        {
            IdctScale::Full
        } else {
            requested
        }
    }

    /// Returns a copy of `self` with `width` and `height` reduced by `scale`.
    #[inline]
    pub(crate) fn scaled(&self, scale: IdctScale) -> Self {
        let (width, height) = scale.dimensions(self.width, self.height);
        Self { width, height, ..*self }
    }
}

/// One component entry inside a `SOS` scan header.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ScanComponent {
    pub(crate) comp_idx: usize,
    pub(crate) dc_table: usize,
    pub(crate) ac_table: usize,
}

/// Validated `SOS` scan header.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ScanHeader {
    pub(crate) num_components: usize,
    pub(crate) components: [ScanComponent; MAX_COMPONENTS],
    pub(crate) ss: u8,
    pub(crate) se: u8,
    pub(crate) ah: u8,
    pub(crate) al: u8,
}

/// Explicit state machine for multi-chunk `APP2` `ICC_PROFILE` reassembly (ICC.1 Annex B.4).
///
/// Stores `(offset, end)` spans into the source slice so chunks are copied only once after all
/// `1..=total` pieces have been validated. Any malformed, duplicate, mismatched-total, or
/// oversized chunk transitions permanently to [`Self::Invalid`], matching browser/Skia tolerance
/// (the image still decodes, tagged without an ICC profile).
pub(crate) enum IccState {
    Empty,
    Collecting {
        total: u8,
        received: u8,
        total_bytes: usize,
        chunks: Vec<Option<(usize, usize)>>,
    },
    Invalid,
}

impl IccState {
    pub(crate) fn push(&mut self, seq: u8, total: u8, start: usize, end: usize, max_bytes: usize) {
        if seq == 0 || total == 0 || seq > total || end < start {
            *self = Self::Invalid;
            return;
        }
        let chunk_len = end - start;
        let idx = usize::from(seq - 1);
        match self {
            Self::Invalid => {}
            Self::Empty => {
                if chunk_len > max_bytes {
                    *self = Self::Invalid;
                    return;
                }
                let mut chunks = Vec::new();
                if chunks.try_reserve_exact(usize::from(total)).is_err() {
                    *self = Self::Invalid;
                    return;
                }
                chunks.resize(usize::from(total), None);
                chunks[idx] = Some((start, end));
                *self = Self::Collecting { total, received: 1, total_bytes: chunk_len, chunks };
            }
            Self::Collecting { total: exp, received, total_bytes, chunks } => {
                if *exp != total || chunks[idx].is_some() {
                    *self = Self::Invalid;
                    return;
                }
                let Some(next_total) = total_bytes.checked_add(chunk_len) else {
                    *self = Self::Invalid;
                    return;
                };
                if next_total > max_bytes {
                    *self = Self::Invalid;
                    return;
                }
                chunks[idx] = Some((start, end));
                *received += 1;
                *total_bytes = next_total;
            }
        }
    }

    pub(crate) fn assemble(&self, data: &[u8], max_bytes: usize) -> Result<Option<Vec<u8>>, JpegError> {
        let Self::Collecting { total, received, total_bytes, chunks } = self else {
            return Ok(None);
        };
        if received != total || *total_bytes == 0 || *total_bytes > max_bytes {
            return Ok(None);
        }
        let mut out = try_alloc_vec(*total_bytes, max_bytes)?;
        for slot in chunks {
            let Some(&(start, end)) = slot.as_ref() else {
                return Ok(None);
            };
            out.extend_from_slice(&data[start..end]);
        }
        Ok(Some(out))
    }
}

pub(crate) fn infer_color_space(
    frame: &FrameHeader,
    has_jfif: bool,
    adobe: Option<AdobeTransform>,
) -> ColorSpace {
    match frame.num_components {
        1 => ColorSpace::Gray,
        3 => match adobe {
            Some(AdobeTransform::Unknown) => ColorSpace::Rgb,
            Some(AdobeTransform::YCbCr) => ColorSpace::YCbCr,
            _ if has_jfif => ColorSpace::YCbCr,
            _ => {
                let ids = [frame.components[0].id, frame.components[1].id, frame.components[2].id];
                if ids == *b"RGB" { ColorSpace::Rgb } else { ColorSpace::YCbCr }
            }
        },
        4 => match adobe {
            Some(AdobeTransform::Ycck) => ColorSpace::Ycck,
            _ => ColorSpace::Cmyk,
        },
        _ => ColorSpace::YCbCr,
    }
}
