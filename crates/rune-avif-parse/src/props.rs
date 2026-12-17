//! ISOBMFF/HEIF/AVIF item property types and parsers (`ipco` children).

use alloc::vec::Vec;

use crate::boxes::FourCc;
use crate::boxes::read_cstr;
use crate::boxes::read_fourcc;
use crate::boxes::read_i32;
use crate::boxes::read_u8;
use crate::boxes::read_u16;
use crate::boxes::read_u32;
use crate::boxes::split_fullbox;
use crate::error::AvifError;
use crate::error::ParseLimits;
use crate::error::Result;
use crate::error::try_copy_slice;

/// Auxiliary type URN identifying an AVIF alpha plane (`auxC`, ISO/IEC 23008-12).
pub const ALPHA_AUX_URN: &str = "urn:mpeg:mpegB:cicp:systems:auxiliary:alpha";

/// Image spatial extents (`ispe`, ISO/IEC 23008-12 §6.5.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImageSpatialExtents {
    /// Reconstructed image width in pixels.
    pub width: u32,
    /// Reconstructed image height in pixels.
    pub height: u32,
}

/// Pixel bit-depth metadata (`pixi`, ISO/IEC 23008-12 §6.5.6).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PixelInformation {
    /// Bit depth for each channel in order.
    pub bits_per_channel: Vec<u8>,
}

/// AV1 codec configuration record (`av1C`, AV1-ISOBMFF §2.3.3).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Av1Config {
    /// AV1 sequence profile (`0..=7`).
    pub seq_profile: u8,
    /// AV1 level index for operating point 0 (`0..=31`).
    pub seq_level_idx_0: u8,
    /// AV1 tier for operating point 0 (`0` = Main, `1` = High).
    pub seq_tier_0: u8,
    /// High bit-depth flag (`true` for 10-bit or 12-bit).
    pub high_bitdepth: bool,
    /// Twelve-bit flag (valid only when `seq_profile == 2` and `high_bitdepth`).
    pub twelve_bit: bool,
    /// Derived bit depth (`8`, `10`, or `12`).
    pub bit_depth: u8,
    /// Whether the bitstream is monochrome (single luma plane).
    pub monochrome: bool,
    /// Horizontal chroma subsampling (`true` when subsampled by 2).
    pub chroma_subsampling_x: bool,
    /// Vertical chroma subsampling (`true` when subsampled by 2).
    pub chroma_subsampling_y: bool,
    /// Chroma sample position (`0..=3`).
    pub chroma_sample_position: u8,
    /// Whether `initial_presentation_delay_minus_one` is present.
    pub initial_presentation_delay_present: bool,
    /// Initial presentation delay minus one (`0..=15`, `0` when absent).
    pub initial_presentation_delay_minus_one: u8,
    /// Optional configuration OBUs carried inside `av1C`.
    pub config_obus: Vec<u8>,
}

/// Coding-independent code points (`colr` with `colour_type == "nclx"`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NclxColor {
    /// CICP colour primaries (ISO/IEC 23091-4).
    pub color_primaries: u16,
    /// CICP transfer characteristics (ISO/IEC 23091-4).
    pub transfer_characteristics: u16,
    /// CICP matrix coefficients (ISO/IEC 23091-4).
    pub matrix_coefficients: u16,
    /// `true` for full-range (`0..=255` for 8-bit), `false` for limited range.
    pub full_range: bool,
}

/// Colour information property (`colr`, ISO/IEC 14496-12 §12.1.5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ColorInformation {
    /// On-screen CICP parameters (`nclx`).
    Nclx(NclxColor),
    /// Restricted ICC colour profile (`rICC`).
    RestrictedIcc(Vec<u8>),
    /// Unrestricted ICC colour profile (`prof`).
    UnrestrictedIcc(Vec<u8>),
}

impl ColorInformation {
    /// Returns the `nclx` parameters if this variant is [`Self::Nclx`].
    #[inline]
    #[must_use]
    pub const fn as_nclx(&self) -> Option<NclxColor> {
        match self {
            Self::Nclx(nclx) => Some(*nclx),
            Self::RestrictedIcc(_) | Self::UnrestrictedIcc(_) => None,
        }
    }

    /// Returns the raw ICC profile bytes if this variant is `rICC` or `prof`.
    #[inline]
    #[must_use]
    pub fn icc_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::RestrictedIcc(bytes) | Self::UnrestrictedIcc(bytes) => Some(bytes),
            Self::Nclx(_) => None,
        }
    }
}

/// Image rotation property (`irot`, ISO/IEC 23008-12 §6.5.10).
///
/// `angle` (2 LSBs, `0..=3`) encodes `angle * 90°` counter-clockwise.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImageRotation {
    /// Counter-clockwise 90-degree quarter-turns (`0..=3`).
    pub angle: u8,
}

impl ImageRotation {
    /// Returns the rotation angle in counter-clockwise degrees (`0`, `90`, `180`, or `270`).
    #[inline]
    #[must_use]
    pub const fn degrees_ccw(self) -> u16 {
        ((self.angle & 0x03) as u16) * 90
    }
}

/// Image mirror property (`imir`, ISO/IEC 23008-12 §6.5.12).
///
/// Per ISO/IEC 23008-12: `axis == 0` flips top-to-bottom (across a horizontal axis);
/// `axis == 1` flips left-to-right (across a vertical axis).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImageMirror {
    /// Mirror axis selector (`0` = vertical flip, `1` = horizontal flip).
    pub axis: u8,
}

impl ImageMirror {
    /// Returns `true` when mirroring flips top-to-bottom (`axis == 0`).
    #[inline]
    #[must_use]
    pub const fn is_vertical(self) -> bool {
        (self.axis & 0x01) == 0
    }

    /// Returns `true` when mirroring flips left-to-right (`axis == 1`).
    #[inline]
    #[must_use]
    pub const fn is_horizontal(self) -> bool {
        (self.axis & 0x01) == 1
    }
}

/// Ordered geometric transform property (`irot` or `imir`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transform {
    /// Counter-clockwise rotation (`irot`).
    Rotation(ImageRotation),
    /// Axis reflection (`imir`).
    Mirror(ImageMirror),
}

/// Clean aperture property (`clap`, ISO/IEC 14496-12 §12.1.4.2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CleanAperture {
    /// Clean aperture width numerator.
    pub width_n: u32,
    /// Clean aperture width denominator (always non-zero).
    pub width_d: u32,
    /// Clean aperture height numerator.
    pub height_n: u32,
    /// Clean aperture height denominator (always non-zero).
    pub height_d: u32,
    /// Horizontal offset numerator (signed rational, relative to image centre).
    pub horiz_off_n: i32,
    /// Horizontal offset denominator (always non-zero).
    pub horiz_off_d: u32,
    /// Vertical offset numerator (signed rational, relative to image centre).
    pub vert_off_n: i32,
    /// Vertical offset denominator (always non-zero).
    pub vert_off_d: u32,
}

/// Pixel aspect ratio property (`pasp`, ISO/IEC 14496-12 §12.1.4.2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PixelAspectRatio {
    /// Horizontal pixel spacing (always non-zero).
    pub h_spacing: u32,
    /// Vertical pixel spacing (always non-zero).
    pub v_spacing: u32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Av1ConfigRef<'a> {
    seq_profile: u8,
    seq_level_idx_0: u8,
    seq_tier_0: u8,
    high_bitdepth: bool,
    twelve_bit: bool,
    bit_depth: u8,
    monochrome: bool,
    chroma_subsampling_x: bool,
    chroma_subsampling_y: bool,
    chroma_sample_position: u8,
    initial_presentation_delay_present: bool,
    initial_presentation_delay_minus_one: u8,
    config_obus: &'a [u8],
}

impl Av1ConfigRef<'_> {
    pub(crate) fn into_owned(self) -> Result<Av1Config> {
        Ok(Av1Config {
            seq_profile: self.seq_profile,
            seq_level_idx_0: self.seq_level_idx_0,
            seq_tier_0: self.seq_tier_0,
            high_bitdepth: self.high_bitdepth,
            twelve_bit: self.twelve_bit,
            bit_depth: self.bit_depth,
            monochrome: self.monochrome,
            chroma_subsampling_x: self.chroma_subsampling_x,
            chroma_subsampling_y: self.chroma_subsampling_y,
            chroma_sample_position: self.chroma_sample_position,
            initial_presentation_delay_present: self.initial_presentation_delay_present,
            initial_presentation_delay_minus_one: self.initial_presentation_delay_minus_one,
            config_obus: try_copy_slice(self.config_obus)?,
        })
    }
}

/// Zero-copy parsed `ipco` entry; payloads are copied only when bound to the target item.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Property<'a> {
    Ispe(ImageSpatialExtents),
    Pixi(&'a [u8]),
    Av1C(Av1ConfigRef<'a>),
    ColrNclx(NclxColor),
    ColrRestrictedIcc(&'a [u8]),
    ColrUnrestrictedIcc(&'a [u8]),
    AuxAlpha,
    Irot(ImageRotation),
    Imir(ImageMirror),
    Clap(CleanAperture),
    Pasp(PixelAspectRatio),
    /// Recognized property FourCC (`colr`/`auxC`) whose content is ignored per spec.
    Ignored,
    /// Oversized `rICC`/`prof` ICC profile skipped when `ParseLimits::ignore_oversized_icc` is set;
    /// still rejected when marked `essential` on a selected item.
    OversizedIcc,
    /// Unrecognized property FourCC; rejected when marked `essential` on a selected item.
    Unknown,
}

pub(crate) fn parse_property<'a>(
    kind: FourCc,
    payload: &'a [u8],
    limits: &ParseLimits,
) -> Result<Property<'a>> {
    match kind {
        FourCc::ISPE => parse_ispe(payload),
        FourCc::PIXI => parse_pixi(payload),
        FourCc::AV1C => parse_av1c(payload, limits),
        FourCc::COLR => parse_colr(payload, limits),
        FourCc::AUXC => parse_auxc(payload),
        FourCc::IROT => parse_irot(payload),
        FourCc::IMIR => parse_imir(payload),
        FourCc::CLAP => parse_clap(payload),
        FourCc::PASP => parse_pasp(payload),
        _ => Ok(Property::Unknown),
    }
}

fn parse_ispe(payload: &[u8]) -> Result<Property<'_>> {
    let fb = split_fullbox(payload)?;
    if fb.version != 0 || fb.flags != 0 {
        return Err(AvifError::Unsupported("unsupported ispe header"));
    }
    let mut d = fb.body;
    let width = read_u32(&mut d)?;
    let height = read_u32(&mut d)?;
    if !d.is_empty() {
        return Err(AvifError::InvalidBox("trailing bytes in ispe box"));
    }
    Ok(Property::Ispe(ImageSpatialExtents { width, height }))
}

fn parse_pixi(payload: &[u8]) -> Result<Property<'_>> {
    let fb = split_fullbox(payload)?;
    if fb.version != 0 || fb.flags != 0 {
        return Err(AvifError::Unsupported("unsupported pixi header"));
    }
    let mut d = fb.body;
    let num_channels = usize::from(read_u8(&mut d)?);
    if d.len() != num_channels {
        return Err(AvifError::InvalidBox("pixi channel count does not match box size"));
    }
    Ok(Property::Pixi(d))
}

fn parse_av1c<'a>(payload: &'a [u8], limits: &ParseLimits) -> Result<Property<'a>> {
    let mut d = payload;
    let b0 = read_u8(&mut d)?;
    let b1 = read_u8(&mut d)?;
    let b2 = read_u8(&mut d)?;
    let b3 = read_u8(&mut d)?;
    if (b0 & 0x80) == 0 {
        return Err(AvifError::InvalidBox("av1C marker bit must be 1"));
    }
    if (b0 & 0x7f) != 1 {
        return Err(AvifError::Unsupported("unsupported av1C version"));
    }
    let seq_profile = (b1 >> 5) & 0x07;
    let seq_level_idx_0 = b1 & 0x1f;
    let seq_tier_0 = (b2 >> 7) & 0x01;
    let high_bitdepth = ((b2 >> 6) & 0x01) != 0;
    let twelve_bit = ((b2 >> 5) & 0x01) != 0;
    let monochrome = ((b2 >> 4) & 0x01) != 0;
    let chroma_subsampling_x = ((b2 >> 3) & 0x01) != 0;
    let chroma_subsampling_y = ((b2 >> 2) & 0x01) != 0;
    let chroma_sample_position = b2 & 0x03;

    let bit_depth = if high_bitdepth {
        if twelve_bit {
            if seq_profile != 2 {
                return Err(AvifError::InvalidBox("av1C twelve_bit requires profile 2"));
            }
            12
        } else {
            10
        }
    } else if twelve_bit {
        return Err(AvifError::InvalidBox("av1C twelve_bit requires high_bitdepth"));
    } else {
        8
    };

    let initial_presentation_delay_present = ((b3 >> 4) & 0x01) != 0;
    let initial_presentation_delay_minus_one = if initial_presentation_delay_present {
        b3 & 0x0f
    } else {
        0
    };
    if d.len() > limits.max_metadata_bytes {
        return Err(AvifError::LimitExceeded("av1C configOBUs exceed metadata limit"));
    }

    Ok(Property::Av1C(Av1ConfigRef {
        seq_profile,
        seq_level_idx_0,
        seq_tier_0,
        high_bitdepth,
        twelve_bit,
        bit_depth,
        monochrome,
        chroma_subsampling_x,
        chroma_subsampling_y,
        chroma_sample_position,
        initial_presentation_delay_present,
        initial_presentation_delay_minus_one,
        config_obus: d,
    }))
}

fn parse_colr<'a>(payload: &'a [u8], limits: &ParseLimits) -> Result<Property<'a>> {
    let mut d = payload;
    let color_type = read_fourcc(&mut d)?;
    match color_type {
        FourCc::NCLX => {
            if d.len() != 7 {
                return Err(AvifError::InvalidBox("invalid nclx colr payload length"));
            }
            let color_primaries = read_u16(&mut d)?;
            let transfer_characteristics = read_u16(&mut d)?;
            let matrix_coefficients = read_u16(&mut d)?;
            let full_range = (read_u8(&mut d)? & 0x80) != 0;
            Ok(Property::ColrNclx(NclxColor {
                color_primaries,
                transfer_characteristics,
                matrix_coefficients,
                full_range,
            }))
        }
        FourCc::RICC | FourCc::PROF => {
            if d.is_empty() {
                return Ok(Property::Ignored);
            }
            if d.len() > limits.max_metadata_bytes {
                if limits.ignore_oversized_icc {
                    return Ok(Property::OversizedIcc);
                }
                return Err(AvifError::LimitExceeded("ICC profile exceeds metadata limit"));
            }
            if color_type == FourCc::RICC {
                Ok(Property::ColrRestrictedIcc(d))
            } else {
                Ok(Property::ColrUnrestrictedIcc(d))
            }
        }
        _ => Ok(Property::Ignored),
    }
}

// Legacy HEIF alpha auxiliary type URN (ISO/IEC 23008-12).
const HEIF_ALPHA_AUX_URN: &[u8] = b"urn:mpeg:hevc:2015:auxid:1";

fn parse_auxc(payload: &[u8]) -> Result<Property<'_>> {
    let fb = split_fullbox(payload)?;
    if fb.version != 0 || fb.flags != 0 {
        return Err(AvifError::Unsupported("unsupported auxC header"));
    }
    let mut d = fb.body;
    let urn = read_cstr(&mut d)?;
    if urn == ALPHA_AUX_URN.as_bytes() || urn == HEIF_ALPHA_AUX_URN {
        Ok(Property::AuxAlpha)
    } else {
        Ok(Property::Ignored)
    }
}

fn parse_irot(payload: &[u8]) -> Result<Property<'_>> {
    if payload.len() != 1 {
        return Err(AvifError::InvalidBox("irot box must be 1 byte"));
    }
    if (payload[0] & 0xfc) != 0 {
        return Err(AvifError::InvalidBox("irot reserved bits must be zero"));
    }
    Ok(Property::Irot(ImageRotation { angle: payload[0] & 0x03 }))
}

fn parse_imir(payload: &[u8]) -> Result<Property<'_>> {
    if payload.len() != 1 {
        return Err(AvifError::InvalidBox("imir box must be 1 byte"));
    }
    if (payload[0] & 0xfe) != 0 {
        return Err(AvifError::InvalidBox("imir reserved bits must be zero"));
    }
    Ok(Property::Imir(ImageMirror { axis: payload[0] & 0x01 }))
}

fn parse_clap(payload: &[u8]) -> Result<Property<'_>> {
    if payload.len() != 32 {
        return Err(AvifError::InvalidBox("clap box must be 32 bytes"));
    }
    let mut d = payload;
    let width_n = read_u32(&mut d)?;
    let width_d = read_u32(&mut d)?;
    let height_n = read_u32(&mut d)?;
    let height_d = read_u32(&mut d)?;
    let horiz_off_n = read_i32(&mut d)?;
    let horiz_off_d = read_u32(&mut d)?;
    let vert_off_n = read_i32(&mut d)?;
    let vert_off_d = read_u32(&mut d)?;
    if width_d == 0 || height_d == 0 || horiz_off_d == 0 || vert_off_d == 0 {
        return Err(AvifError::InvalidBox("clap denominator must be non-zero"));
    }
    Ok(Property::Clap(CleanAperture {
        width_n,
        width_d,
        height_n,
        height_d,
        horiz_off_n,
        horiz_off_d,
        vert_off_n,
        vert_off_d,
    }))
}

fn parse_pasp(payload: &[u8]) -> Result<Property<'_>> {
    if payload.len() != 8 {
        return Err(AvifError::InvalidBox("pasp box must be 8 bytes"));
    }
    let mut d = payload;
    let h_spacing = read_u32(&mut d)?;
    let v_spacing = read_u32(&mut d)?;
    if h_spacing == 0 || v_spacing == 0 {
        return Err(AvifError::InvalidBox("pasp spacing must be non-zero"));
    }
    Ok(Property::Pasp(PixelAspectRatio { h_spacing, v_spacing }))
}
