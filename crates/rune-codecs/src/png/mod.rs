//! PNG and APNG decoder and encoder built on [`rune_deflate`].

mod adam7;
mod apng;
mod chunks;
mod decode;
mod encode;
mod filter;
mod pixel;
mod stream;

use alloc::string::String;
use alloc::vec::Vec;

pub use apng::{ApngDecoder, OwnedApngDecoder};
pub use decode::{
    PngRowReader, decode_premultiplied_rgba8, decode_raw, decode_rgb8, decode_rgba8,
    decode_with_alpha, decode_with_scratch, read_header, read_info,
};
pub use stream::PngStreamReader;
pub use encode::{
    EncodeOptions, FilterStrategy, MAX_TEXT_BYTES, MAX_TEXT_ENTRIES, encode_gray8,
    encode_gray8_with_options, encode_raw, encode_rgb8, encode_rgb8_with_options, encode_rgba8,
    encode_rgba8_with_options, encode_rgba16_with_options,
};

/// Standard 8-byte PNG file signature.
pub const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

/// Maximum width, height, or chunk payload length permitted by the PNG 31-bit unsigned format.
pub const MAX_PNG_U31: u32 = i32::MAX as u32;

/// PNG `IHDR` color type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ColorType {
    /// Single luminance channel (bit depths 1, 2, 4, 8, 16).
    Grayscale = 0,
    /// Red, green, blue triplet (bit depths 8, 16).
    Rgb = 2,
    /// Palette index referencing `PLTE` (bit depths 1, 2, 4, 8).
    Indexed = 3,
    /// Luminance plus alpha (bit depths 8, 16).
    GrayscaleAlpha = 4,
    /// Red, green, blue plus alpha (bit depths 8, 16).
    Rgba = 6,
}

impl ColorType {
    /// Parses a raw PNG `IHDR` color type byte.
    #[inline]
    pub const fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Grayscale),
            2 => Some(Self::Rgb),
            3 => Some(Self::Indexed),
            4 => Some(Self::GrayscaleAlpha),
            6 => Some(Self::Rgba),
            _ => None,
        }
    }

    /// Returns the number of samples per pixel stored in a raw PNG scanline.
    #[inline]
    pub const fn channels(self) -> usize {
        match self {
            Self::Grayscale | Self::Indexed => 1,
            Self::GrayscaleAlpha => 2,
            Self::Rgb => 3,
            Self::Rgba => 4,
        }
    }

    /// Returns `true` if this color type directly carries an alpha channel.
    #[inline]
    pub const fn has_alpha(self) -> bool {
        matches!(self, Self::GrayscaleAlpha | Self::Rgba)
    }

    /// Returns `true` if `(self, depth)` is permitted by PNG Table 11.1.
    #[inline]
    pub const fn valid_bit_depth(self, depth: BitDepth) -> bool {
        match self {
            Self::Grayscale => true,
            Self::Indexed => !matches!(depth, BitDepth::Sixteen),
            Self::Rgb | Self::GrayscaleAlpha | Self::Rgba => {
                matches!(depth, BitDepth::Eight | BitDepth::Sixteen)
            }
        }
    }
}

/// PNG `IHDR` sample bit depth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum BitDepth {
    /// 1 bit per sample.
    One = 1,
    /// 2 bits per sample.
    Two = 2,
    /// 4 bits per sample.
    Four = 4,
    /// 8 bits per sample.
    Eight = 8,
    /// 16 bits per sample (big-endian).
    Sixteen = 16,
}

impl BitDepth {
    /// Parses a raw PNG `IHDR` bit depth byte.
    #[inline]
    pub const fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(Self::One),
            2 => Some(Self::Two),
            4 => Some(Self::Four),
            8 => Some(Self::Eight),
            16 => Some(Self::Sixteen),
            _ => None,
        }
    }

    /// Returns the numeric bit depth (`1`, `2`, `4`, `8`, or `16`).
    #[inline]
    pub const fn bits(self) -> u8 {
        self as u8
    }
}

/// PNG `IHDR` interlacing method.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum InterlaceMethod {
    /// No interlacing (progressive top-to-bottom scanlines).
    None = 0,
    /// Standard 7-pass Adam7 interlacing.
    Adam7 = 1,
}

/// Rendering intent stored in an `sRGB` chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum SrgbIntent {
    /// Perceptual (0).
    Perceptual = 0,
    /// Relative colorimetric (1).
    RelativeColorimetric = 1,
    /// Saturation (2).
    Saturation = 2,
    /// Absolute colorimetric (3).
    AbsoluteColorimetric = 3,
}

/// Coding-independent code points stored in a PNG Third Edition `cICP` chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cicp {
    /// ITU-T H.273 colour primaries identifier.
    pub color_primaries: u8,
    /// ITU-T H.273 transfer characteristics identifier.
    pub transfer_characteristics: u8,
    /// ITU-T H.273 matrix coefficients identifier.
    pub matrix_coefficients: u8,
    /// `true` for full-range (`1`), `false` for narrow-range (`0`).
    pub video_full_range: bool,
}

/// Primary chromaticities and white point from a `cHRM` chunk (scaled by `100_000`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chromaticities {
    /// White point x * 100,000.
    pub white_x: u32,
    /// White point y * 100,000.
    pub white_y: u32,
    /// Red primary x * 100,000.
    pub red_x: u32,
    /// Red primary y * 100,000.
    pub red_y: u32,
    /// Green primary x * 100,000.
    pub green_x: u32,
    /// Green primary y * 100,000.
    pub green_y: u32,
    /// Blue primary x * 100,000.
    pub blue_x: u32,
    /// Blue primary y * 100,000.
    pub blue_y: u32,
}

/// Unit specifier for a `pHYs` physical pixel dimensions chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Unit {
    /// Unknown unit (defines pixel aspect ratio only).
    Unspecified = 0,
    /// Pixels per meter.
    Meter = 1,
}

/// Physical pixel dimensions parsed from a `pHYs` chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelDimensions {
    /// Pixels per unit along the X axis.
    pub x_per_unit: u32,
    /// Pixels per unit along the Y axis.
    pub y_per_unit: u32,
    /// Physical unit specifier.
    pub unit: Unit,
}

/// Simple transparency information parsed from a `tRNS` chunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Transparency {
    /// Transparent gray sample value (raw sample at the image's bit depth).
    Gray(u16),
    /// Transparent RGB sample triplet (raw samples at the image's bit depth).
    Rgb(u16, u16, u16),
    /// Per-palette-entry alpha values (omitted entries default to `255`).
    Indexed(Vec<u8>),
}

/// Decompressed ICC profile parsed from an `iCCP` chunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IccProfile {
    /// Profile name decoded from Latin-1.
    pub name: String,
    /// Raw decompressed ICC profile bytes.
    pub data: Vec<u8>,
}

/// APNG animation control metadata parsed from an `acTL` chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnimationControl {
    /// Total number of animation frames (always `>= 1`).
    pub num_frames: u32,
    /// Number of times to loop (`0` indicates infinite looping).
    pub num_plays: u32,
}

/// APNG frame disposal operation from an `fcTL` chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum DisposeOp {
    /// Leave the output buffer unchanged before rendering the next frame.
    None = 0,
    /// Clear the frame's region to transparent black before rendering the next frame.
    Background = 1,
    /// Restore the frame's region to the canvas contents prior to rendering this frame.
    Previous = 2,
}

/// APNG frame blending operation from an `fcTL` chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum BlendOp {
    /// Overwrite the destination region with the frame's pixels (including alpha).
    Source = 0,
    /// Composite the frame over the destination region using Porter-Duff `OVER`.
    Over = 1,
}

/// APNG frame control metadata parsed from an `fcTL` chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameControl {
    /// Zero-based sequence number shared across `fcTL` and `fdAT` chunks.
    pub sequence_number: u32,
    /// Frame width in pixels (`>= 1`).
    pub width: u32,
    /// Frame height in pixels (`>= 1`).
    pub height: u32,
    /// Horizontal offset into the canvas in pixels.
    pub x_offset: u32,
    /// Vertical offset into the canvas in pixels.
    pub y_offset: u32,
    /// Frame delay numerator in seconds.
    pub delay_num: u16,
    /// Frame delay denominator in seconds (`0` is treated as `100` per APNG spec).
    pub delay_den: u16,
    /// Canvas disposal operation applied after displaying this frame.
    pub dispose_op: DisposeOp,
    /// Blending operation applied when compositing this frame.
    pub blend_op: BlendOp,
}

impl FrameControl {
    /// Returns the frame delay in milliseconds (`delay_den == 0` maps to `100`).
    #[inline]
    pub fn delay_ms(&self) -> f64 {
        let den = if self.delay_den == 0 { 100.0 } else { f64::from(self.delay_den) };
        f64::from(self.delay_num) * 1_000.0 / den
    }
}

/// Minimal `IHDR` header parsed without scanning or decompressing the rest of the PNG.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PngHeader {
    /// Canvas width in pixels.
    pub width: u32,
    /// Canvas height in pixels.
    pub height: u32,
    /// Sample bit depth.
    pub bit_depth: BitDepth,
    /// Pixel color type.
    pub color_type: ColorType,
    /// Interlacing method.
    pub interlace: InterlaceMethod,
}

impl PngHeader {
    /// Returns the number of bytes per unfiltered scanline for a row of `width` pixels.
    #[inline]
    pub fn row_bytes(&self, width: u32) -> Option<u64> {
        let bits = u64::from(width)
            .checked_mul(self.color_type.channels() as u64)?
            .checked_mul(u64::from(self.bit_depth.bits()))?;
        Some(bits.div_ceil(8))
    }

    /// Returns the byte distance `bpp` used by PNG scanline filters (at least 1).
    #[inline]
    pub const fn filter_bpp(&self) -> usize {
        (self.color_type.channels() * (self.bit_depth.bits() as usize)).div_ceil(8)
    }

    /// Returns `true` if the image uses Adam7 interlacing.
    #[inline]
    pub const fn interlaced(&self) -> bool {
        matches!(self.interlace, InterlaceMethod::Adam7)
    }

    /// Returns the exact inflated byte length (including filter bytes) for a `width x height` frame.
    #[inline]
    pub(crate) fn filtered_bytes(&self, width: u32, height: u32) -> Option<u64> {
        match self.interlace {
            InterlaceMethod::None => {
                let row = self.row_bytes(width)?.checked_add(1)?;
                row.checked_mul(u64::from(height))
            }
            InterlaceMethod::Adam7 => adam7::total_filtered_bytes(self, width, height),
        }
    }
}

/// Parsed PNG header and ancillary metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PngInfo {
    /// Canvas width in pixels.
    pub width: u32,
    /// Canvas height in pixels.
    pub height: u32,
    /// Sample bit depth.
    pub bit_depth: BitDepth,
    /// Pixel color type.
    pub color_type: ColorType,
    /// Interlacing method.
    pub interlace: InterlaceMethod,
    /// Palette RGB triplets from `PLTE`, if present.
    pub palette: Option<Vec<[u8; 3]>>,
    /// Transparency information from `tRNS`, if present.
    pub trns: Option<Transparency>,
    /// Decompressed ICC profile from `iCCP`, if present.
    pub iccp: Option<IccProfile>,
    /// sRGB rendering intent from `sRGB`, if present.
    pub srgb: Option<SrgbIntent>,
    /// Coding-independent code points from `cICP`, if present.
    pub cicp: Option<Cicp>,
    /// Image gamma * 100,000 from `gAMA`, if present.
    pub gamma: Option<u32>,
    /// Chromaticities from `cHRM`, if present.
    pub chrm: Option<Chromaticities>,
    /// Physical pixel dimensions from `pHYs`, if present.
    pub phys: Option<PixelDimensions>,
    /// Raw EXIF bytes from a pre- or post-`IDAT` `eXIf` chunk, if present.
    pub exif: Option<Vec<u8>>,
    /// APNG animation control chunk `acTL`, if present.
    pub actl: Option<AnimationControl>,
    /// First `fcTL` appearing before `IDAT` (when the default image is also frame 0).
    pub default_frame_control: Option<FrameControl>,
}

impl PngInfo {
    /// Constructs a blank [`PngInfo`] from a validated [`PngHeader`].
    pub(crate) const fn from_header(h: PngHeader) -> Self {
        Self {
            width: h.width,
            height: h.height,
            bit_depth: h.bit_depth,
            color_type: h.color_type,
            interlace: h.interlace,
            palette: None,
            trns: None,
            iccp: None,
            srgb: None,
            cicp: None,
            gamma: None,
            chrm: None,
            phys: None,
            exif: None,
            actl: None,
            default_frame_control: None,
        }
    }

    /// Returns the compact [`PngHeader`] fields.
    #[inline]
    pub const fn header(&self) -> PngHeader {
        PngHeader {
            width: self.width,
            height: self.height,
            bit_depth: self.bit_depth,
            color_type: self.color_type,
            interlace: self.interlace,
        }
    }

    /// Returns `true` if the image has neither an alpha channel nor a `tRNS` chunk.
    #[inline]
    pub const fn is_opaque(&self) -> bool {
        !self.color_type.has_alpha() && self.trns.is_none()
    }

    /// Returns `true` if the image uses Adam7 interlacing.
    #[inline]
    pub const fn interlaced(&self) -> bool {
        matches!(self.interlace, InterlaceMethod::Adam7)
    }

    /// Returns `true` if an `acTL` animation control chunk is present.
    #[inline]
    pub const fn is_animated(&self) -> bool {
        self.actl.is_some()
    }

    /// Returns the raw decompressed ICC profile bytes, if an `iCCP` chunk was present.
    #[inline]
    pub fn icc_profile(&self) -> Option<&[u8]> {
        self.iccp.as_ref().map(|p| p.data.as_slice())
    }
}

/// Decoded PNG pixels (packed RGBA8 or RGB8 depending on the entrypoint) plus metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedPng {
    /// Parsed PNG header and metadata.
    pub info: PngInfo,
    /// Packed top-to-bottom pixel bytes.
    pub pixels: Vec<u8>,
}

/// Decoded PNG pixels in the image's native color type and bit depth (unfiltered, de-interlaced).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedPngRaw {
    /// Parsed PNG header and metadata.
    pub info: PngInfo,
    /// Unfiltered, de-interlaced native scanline bytes (16-bit samples are big-endian).
    pub pixels: Vec<u8>,
}

/// One decoded APNG animation frame (sub-rectangle pixels, not composited onto a canvas).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApngFrame {
    /// Frame rectangle, delay, blend, and disposal control metadata.
    pub control: FrameControl,
    /// Packed RGBA8 pixels of length `control.width * control.height * 4`.
    pub pixels: Vec<u8>,
}