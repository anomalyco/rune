//! Core OpenEXR v2 header and pixel-layout types.

use alloc::string::String;
use alloc::vec::Vec;

use crate::error::ExrError;

/// Inclusive 2D integer rectangle (`box2i`) in OpenEXR pixel coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Box2i {
    /// Minimum inclusive X coordinate.
    pub x_min: i32,
    /// Minimum inclusive Y coordinate.
    pub y_min: i32,
    /// Maximum inclusive X coordinate.
    pub x_max: i32,
    /// Maximum inclusive Y coordinate.
    pub y_max: i32,
}

impl Box2i {
    /// Creates an inclusive rectangle `[x_min..=x_max] × [y_min..=y_max]`.
    #[inline]
    pub const fn new(x_min: i32, y_min: i32, x_max: i32, y_max: i32) -> Self {
        Self { x_min, y_min, x_max, y_max }
    }

    /// Creates a `Box2i` spanning `width × height` pixels anchored at `(x_min, y_min)`.
    #[inline]
    pub fn from_origin_and_size(
        x_min: i32,
        y_min: i32,
        width: u32,
        height: u32,
    ) -> Result<Self, ExrError> {
        if width == 0 || height == 0 {
            return Err(ExrError::InvalidDimensions);
        }
        let x_max = i32::try_from(i64::from(x_min) + i64::from(width) - 1)
            .map_err(|_| ExrError::InvalidDimensions)?;
        let y_max = i32::try_from(i64::from(y_min) + i64::from(height) - 1)
            .map_err(|_| ExrError::InvalidDimensions)?;
        Ok(Self { x_min, y_min, x_max, y_max })
    }

    /// Computes the inclusive `(width, height)` in `i64` arithmetic without overflow.
    #[inline]
    pub fn dimensions(self) -> Result<(u32, u32), ExrError> {
        if self.x_max < self.x_min || self.y_max < self.y_min {
            return Err(ExrError::InvalidDimensions);
        }
        let w = i64::from(self.x_max) - i64::from(self.x_min) + 1;
        let h = i64::from(self.y_max) - i64::from(self.y_min) + 1;
        let w = u32::try_from(w).map_err(|_| ExrError::InvalidDimensions)?;
        let h = u32::try_from(h).map_err(|_| ExrError::InvalidDimensions)?;
        Ok((w, h))
    }

    /// Returns the inclusive width, or `0` if inverted or overflowing `u32`.
    #[inline]
    pub const fn width(self) -> u32 {
        if self.x_max < self.x_min {
            return 0;
        }
        let span = (self.x_max as i64) - (self.x_min as i64) + 1;
        if span > (u32::MAX as i64) { 0 } else { span as u32 }
    }

    /// Returns the inclusive height, or `0` if inverted or overflowing `u32`.
    #[inline]
    pub const fn height(self) -> u32 {
        if self.y_max < self.y_min {
            return 0;
        }
        let span = (self.y_max as i64) - (self.y_min as i64) + 1;
        if span > (u32::MAX as i64) { 0 } else { span as u32 }
    }
}

/// CIE `(x, y)` chromaticity coordinates of the RGB primaries and white point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Chromaticities {
    /// Red primary `x`.
    pub red_x: f32,
    /// Red primary `y`.
    pub red_y: f32,
    /// Green primary `x`.
    pub green_x: f32,
    /// Green primary `y`.
    pub green_y: f32,
    /// Blue primary `x`.
    pub blue_x: f32,
    /// Blue primary `y`.
    pub blue_y: f32,
    /// White point `x`.
    pub white_x: f32,
    /// White point `y`.
    pub white_y: f32,
}

impl Chromaticities {
    /// Standard ITU-R BT.709 / sRGB primaries with D65 white point.
    pub const REC709: Self = Self {
        red_x: 0.64,
        red_y: 0.33,
        green_x: 0.30,
        green_y: 0.60,
        blue_x: 0.15,
        blue_y: 0.06,
        white_x: 0.3127,
        white_y: 0.3290,
    };

    /// Returns `true` if all eight coordinates are finite.
    #[inline]
    pub fn is_finite(self) -> bool {
        self.red_x.is_finite()
            && self.red_y.is_finite()
            && self.green_x.is_finite()
            && self.green_y.is_finite()
            && self.blue_x.is_finite()
            && self.blue_y.is_finite()
            && self.white_x.is_finite()
            && self.white_y.is_finite()
    }
}

/// Sample storage type of an OpenEXR channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PixelType {
    /// 32-bit unsigned little-endian integer (`UINT = 0`).
    Uint = 0,
    /// 16-bit IEEE 754 binary16 little-endian float (`HALF = 1`).
    Half = 1,
    /// 32-bit IEEE 754 binary32 little-endian float (`FLOAT = 2`).
    Float = 2,
}

impl PixelType {
    /// Converts a raw OpenEXR 32-bit `pixelType` discriminant.
    #[inline]
    pub const fn from_i32(raw: i32) -> Option<Self> {
        match raw {
            0 => Some(Self::Uint),
            1 => Some(Self::Half),
            2 => Some(Self::Float),
            _ => None,
        }
    }

    /// Size of a single sample in bytes (`2` for `Half`, `4` for `Uint` and `Float`).
    #[inline]
    pub const fn byte_size(self) -> usize {
        match self {
            Self::Half => 2,
            Self::Uint | Self::Float => 4,
        }
    }

    /// Number of 16-bit words per sample (`1` for `Half`, `2` for `Uint` and `Float`).
    #[inline]
    pub const fn u16_count(self) -> usize {
        match self {
            Self::Half => 1,
            Self::Uint | Self::Float => 2,
        }
    }
}

/// Single channel entry from an OpenEXR `chlist` attribute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Channel {
    /// Channel name (for example `"R"`, `"G"`, `"B"`, `"A"`, or `"Y"`).
    pub name: String,
    /// Sample storage type.
    pub pixel_type: PixelType,
    /// Perceptual linearity hint (`pLinear`, informational only).
    pub p_linear: bool,
    /// Horizontal sampling rate (`1` for full resolution).
    pub x_sampling: i32,
    /// Vertical sampling rate (`1` for full resolution).
    pub y_sampling: i32,
}

/// OpenEXR scanline compression method.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Compression {
    /// Uncompressed (`NO_COMPRESSION = 0`), 1 scanline per block.
    None = 0,
    /// Run-length encoding (`RLE_COMPRESSION = 1`), 1 scanline per block.
    Rle = 1,
    /// Single-scanline zlib (`ZIPS_COMPRESSION = 2`), 1 scanline per block.
    Zips = 2,
    /// 16-scanline zlib (`ZIP_COMPRESSION = 3`), 16 scanlines per block.
    #[default]
    Zip = 3,
    /// 32-scanline wavelet + Huffman (`PIZ_COMPRESSION = 4`), decode-only.
    Piz = 4,
    /// 16-scanline PXR24 (`PXR24_COMPRESSION = 5`), unsupported for pixel decode/encode.
    Pxr24 = 5,
    /// 32-scanline B44 (`B44_COMPRESSION = 6`), unsupported for pixel decode/encode.
    B44 = 6,
    /// 32-scanline B44A (`B44A_COMPRESSION = 7`), unsupported for pixel decode/encode.
    B44a = 7,
    /// 32-scanline DWAA (`DWAA_COMPRESSION = 8`), unsupported for pixel decode/encode.
    Dwaa = 8,
    /// 256-scanline DWAB (`DWAB_COMPRESSION = 9`), unsupported for pixel decode/encode.
    Dwab = 9,
}

impl Compression {
    /// Converts a raw OpenEXR 1-byte `compression` attribute value.
    #[inline]
    pub const fn from_byte(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::None),
            1 => Some(Self::Rle),
            2 => Some(Self::Zips),
            3 => Some(Self::Zip),
            4 => Some(Self::Piz),
            5 => Some(Self::Pxr24),
            6 => Some(Self::B44),
            7 => Some(Self::B44a),
            8 => Some(Self::Dwaa),
            9 => Some(Self::Dwab),
            _ => None,
        }
    }

    /// Returns the raw OpenEXR wire discriminant byte.
    #[inline]
    pub const fn to_byte(self) -> u8 {
        self as u8
    }

    /// Number of scanlines grouped into each scanline block for this compression mode.
    #[inline]
    pub const fn scanlines_per_block(self) -> usize {
        match self {
            Self::None | Self::Rle | Self::Zips => 1,
            Self::Zip | Self::Pxr24 => 16,
            Self::Piz | Self::B44 | Self::B44a | Self::Dwaa => 32,
            Self::Dwab => 256,
        }
    }
}

/// Physical order in which scanline blocks appear in the file.
///
/// The offset table itself is always ordered by ascending `y` coordinate regardless of `LineOrder`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum LineOrder {
    /// Blocks appear in ascending `y` order (`INCREASING_Y = 0`).
    #[default]
    IncreasingY = 0,
    /// Blocks appear in descending `y` order (`DECREASING_Y = 1`).
    DecreasingY = 1,
    /// Blocks appear in arbitrary order (`RANDOM_Y = 2`; valid only for tiled files in OpenEXR).
    RandomY = 2,
}

impl LineOrder {
    /// Converts a raw OpenEXR 1-byte `lineOrder` attribute value.
    #[inline]
    pub const fn from_byte(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::IncreasingY),
            1 => Some(Self::DecreasingY),
            2 => Some(Self::RandomY),
            _ => None,
        }
    }

    /// Returns the raw OpenEXR wire discriminant byte.
    #[inline]
    pub const fn to_byte(self) -> u8 {
        self as u8
    }
}

/// Parsed metadata for a single-part scanline OpenEXR v2 image.
#[derive(Clone, Debug, PartialEq)]
pub struct ExrInfo {
    /// File format version (`2`).
    pub version: u8,
    /// Whether the header sets the OpenEXR long-names flag (255-byte names).
    pub has_long_names: bool,
    /// Channel descriptions sorted in ascending lexicographical name order (matching wire order).
    pub channels: Vec<Channel>,
    /// Scanline compression mode.
    pub compression: Compression,
    /// Inclusive pixel rectangle covered by stored scanline data.
    pub data_window: Box2i,
    /// Inclusive pixel rectangle defining the intended display frame.
    pub display_window: Box2i,
    /// Physical storage order of scanline blocks.
    pub line_order: LineOrder,
    /// Pixel width-to-height ratio (`pixelAspectRatio`).
    pub pixel_aspect_ratio: f32,
    /// Perspective projection center (`screenWindowCenter`).
    pub screen_window_center: [f32; 2],
    /// Perspective projection width (`screenWindowWidth`).
    pub screen_window_width: f32,
    /// Optional CIE primary chromaticities (`chromaticities`).
    pub chromaticities: Option<Chromaticities>,
    /// Optional adopted neutral white point (`adoptedNeutral`).
    pub adopted_neutral: Option<[f32; 2]>,
    /// Optional white luminance in candelas per square meter (`whiteLuminance`).
    pub white_luminance: Option<f32>,
}

impl ExrInfo {
    /// Width of [`Self::data_window`] in pixels.
    #[inline]
    pub const fn width(&self) -> u32 {
        self.data_window.width()
    }

    /// Height of [`Self::data_window`] in pixels.
    #[inline]
    pub const fn height(&self) -> u32 {
        self.data_window.height()
    }

    /// Width of [`Self::display_window`] in pixels.
    #[inline]
    pub const fn display_width(&self) -> u32 {
        self.display_window.width()
    }

    /// Height of [`Self::display_window`] in pixels.
    #[inline]
    pub const fn display_height(&self) -> u32 {
        self.display_window.height()
    }

    /// Looks up a channel by exact name.
    #[inline]
    pub fn channel(&self, name: &str) -> Option<&Channel> {
        self.channels.iter().find(|c| c.name == name)
    }

    /// Returns `true` if the `R`, `G`, and `B` channels are all present.
    #[inline]
    pub fn has_rgb(&self) -> bool {
        self.channel("R").is_some() && self.channel("G").is_some() && self.channel("B").is_some()
    }

    /// Returns `true` if the `A` (alpha) channel is present.
    #[inline]
    pub fn has_alpha(&self) -> bool {
        self.channel("A").is_some()
    }

    /// Returns `true` if the `Y` (luminance) channel is present.
    #[inline]
    pub fn has_y(&self) -> bool {
        self.channel("Y").is_some()
    }
}
