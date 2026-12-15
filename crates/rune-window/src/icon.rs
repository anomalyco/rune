//! Window icon representation (32bpp unpremultiplied RGBA or Win32 executable resource).

use std::error::Error;
use std::{fmt, io};

use crate::dpi::PhysicalSize;

const PIXEL_SIZE: usize = 4;

/// Error returned when creating an [`Icon`] from invalid RGBA data or an OS resource.
#[derive(Debug)]
pub enum BadIcon {
    /// Width or height was zero.
    ZeroDimensions { width: u32, height: u32 },
    /// Byte length is not divisible by 4 (32bpp RGBA).
    ByteCountNotDivisibleBy4 { byte_count: usize },
    /// Pixel count (`rgba.len() / 4`) does not equal `width * height`.
    DimensionsVsPixelCount { width: u32, height: u32, width_x_height: u64, pixel_count: u64 },
    /// Underlying OS call failed to instantiate the icon.
    OsError(io::Error),
}

impl fmt::Display for BadIcon {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroDimensions { width, height } => {
                write!(f, "icon dimensions ({width}x{height}) must be non-zero")
            }
            Self::ByteCountNotDivisibleBy4 { byte_count } => {
                write!(f, "icon RGBA byte count ({byte_count}) is not divisible by 4")
            }
            Self::DimensionsVsPixelCount { width, height, width_x_height, pixel_count } => write!(
                f,
                "icon dimensions ({width}x{height}) expect {width_x_height} pixels, got {pixel_count}"
            ),
            Self::OsError(err) => write!(f, "OS error instantiating icon: {err}"),
        }
    }
}

impl Error for BadIcon {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::OsError(err) => Some(err),
            _ => None,
        }
    }
}

/// Backing representation carried by an [`Icon`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IconData {
    /// Validated 32bpp unpremultiplied RGBA pixels.
    Rgba { rgba: Vec<u8>, width: u32, height: u32 },
    /// Win32 executable icon resource identified by numeric ordinal (`MAKEINTRESOURCEW`).
    WindowsResource { resource_id: u16, size: Option<PhysicalSize<u32>> },
    /// Win32 executable icon resource identified by string name.
    WindowsResourceName { name: String, size: Option<PhysicalSize<u32>> },
}

/// Validated window/taskbar icon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Icon {
    data: IconData,
}

impl Icon {
    /// Creates a window icon from 32bpp RGBA bytes.
    ///
    /// Returns [`BadIcon`] if `width == 0 || height == 0`, if `rgba.len()` is not divisible by 4,
    /// or if `rgba.len() / 4 != width * height`.
    pub fn from_rgba(rgba: Vec<u8>, width: u32, height: u32) -> Result<Self, BadIcon> {
        if width == 0 || height == 0 {
            return Err(BadIcon::ZeroDimensions { width, height });
        }
        if rgba.len() % PIXEL_SIZE != 0 {
            return Err(BadIcon::ByteCountNotDivisibleBy4 { byte_count: rgba.len() });
        }
        let pixel_count = (rgba.len() / PIXEL_SIZE) as u64;
        let width_x_height = u64::from(width) * u64::from(height);
        if pixel_count != width_x_height {
            return Err(BadIcon::DimensionsVsPixelCount {
                width,
                height,
                width_x_height,
                pixel_count,
            });
        }
        Ok(Self { data: IconData::Rgba { rgba, width, height } })
    }

    /// Creates an [`Icon`] from a pre-validated [`IconData`] payload.
    pub(crate) fn from_data(data: IconData) -> Self {
        Self { data }
    }

    /// Returns the underlying [`IconData`] representation.
    #[inline]
    pub fn data(&self) -> &IconData {
        &self.data
    }

    /// Returns the icon width in pixels (or requested resource width, or `0` for OS default size).
    #[inline]
    pub const fn width(&self) -> u32 {
        match &self.data {
            IconData::Rgba { width, .. } => *width,
            IconData::WindowsResource { size: Some(s), .. }
            | IconData::WindowsResourceName { size: Some(s), .. } => s.width,
            IconData::WindowsResource { size: None, .. }
            | IconData::WindowsResourceName { size: None, .. } => 0,
        }
    }

    /// Returns the icon height in pixels (or requested resource height, or `0` for OS default size).
    #[inline]
    pub const fn height(&self) -> u32 {
        match &self.data {
            IconData::Rgba { height, .. } => *height,
            IconData::WindowsResource { size: Some(s), .. }
            | IconData::WindowsResourceName { size: Some(s), .. } => s.height,
            IconData::WindowsResource { size: None, .. }
            | IconData::WindowsResourceName { size: None, .. } => 0,
        }
    }

    /// Returns the validated RGBA pixel bytes (empty slice for OS resource-backed icons).
    #[inline]
    pub fn rgba(&self) -> &[u8] {
        match &self.data {
            IconData::Rgba { rgba, .. } => rgba,
            IconData::WindowsResource { .. } | IconData::WindowsResourceName { .. } => &[],
        }
    }

    /// Consumes the icon and returns its RGBA pixel bytes (empty for OS resource-backed icons).
    #[inline]
    pub fn into_rgba(self) -> Vec<u8> {
        match self.data {
            IconData::Rgba { rgba, .. } => rgba,
            IconData::WindowsResource { .. } | IconData::WindowsResourceName { .. } => Vec::new(),
        }
    }
}