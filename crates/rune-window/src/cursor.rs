//! Standard CSS/OS pointer cursor icons and validated custom RGBA cursor images.

use std::error::Error;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// Maximum width or height accepted by [`CustomCursor::from_rgba`].
pub const MAX_CURSOR_SIZE: u16 = 2048;

const PIXEL_SIZE: usize = 4;

/// Standard system pointer shapes corresponding to the CSS UI cursor values.
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CursorIcon {
    /// Platform-dependent default arrow cursor.
    #[default]
    Default,
    /// A context menu is available.
    ContextMenu,
    /// Help information is available.
    Help,
    /// Pointing hand (typically links and interactive controls).
    Pointer,
    /// Program is busy in the background, but interaction is still possible.
    Progress,
    /// Program is busy and cannot accept interaction.
    Wait,
    /// Table cell or spreadsheet selection.
    Cell,
    /// Precision selection crosshair.
    Crosshair,
    /// Horizontal text I-beam cursor.
    Text,
    /// Vertical text I-beam cursor.
    VerticalText,
    /// Alias or shortcut will be created.
    Alias,
    /// Item will be copied.
    Copy,
    /// Item can be moved.
    Move,
    /// Drop is not allowed at the current target.
    NoDrop,
    /// Requested action will not be carried out.
    NotAllowed,
    /// Grabbable content.
    Grab,
    /// Currently grabbing content.
    Grabbing,
    /// East edge resize.
    EResize,
    /// North edge resize.
    NResize,
    /// Northeast corner resize.
    NeResize,
    /// Northwest corner resize.
    NwResize,
    /// South edge resize.
    SResize,
    /// Southeast corner resize.
    SeResize,
    /// Southwest corner resize.
    SwResize,
    /// West edge resize.
    WResize,
    /// Bidirectional horizontal resize.
    EwResize,
    /// Bidirectional vertical resize.
    NsResize,
    /// Bidirectional northeast-southwest resize.
    NeswResize,
    /// Bidirectional northwest-southeast resize.
    NwseResize,
    /// Column separator resize.
    ColResize,
    /// Row separator resize.
    RowResize,
    /// Omnidirectional panning/scrolling.
    AllScroll,
    /// Zoom in magnifying glass.
    ZoomIn,
    /// Zoom out magnifying glass.
    ZoomOut,
}

impl CursorIcon {
    /// Returns the CSS cursor keyword for this icon.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::ContextMenu => "context-menu",
            Self::Help => "help",
            Self::Pointer => "pointer",
            Self::Progress => "progress",
            Self::Wait => "wait",
            Self::Cell => "cell",
            Self::Crosshair => "crosshair",
            Self::Text => "text",
            Self::VerticalText => "vertical-text",
            Self::Alias => "alias",
            Self::Copy => "copy",
            Self::Move => "move",
            Self::NoDrop => "no-drop",
            Self::NotAllowed => "not-allowed",
            Self::Grab => "grab",
            Self::Grabbing => "grabbing",
            Self::EResize => "e-resize",
            Self::NResize => "n-resize",
            Self::NeResize => "ne-resize",
            Self::NwResize => "nw-resize",
            Self::SResize => "s-resize",
            Self::SeResize => "se-resize",
            Self::SwResize => "sw-resize",
            Self::WResize => "w-resize",
            Self::EwResize => "ew-resize",
            Self::NsResize => "ns-resize",
            Self::NeswResize => "nesw-resize",
            Self::NwseResize => "nwse-resize",
            Self::ColResize => "col-resize",
            Self::RowResize => "row-resize",
            Self::AllScroll => "all-scroll",
            Self::ZoomIn => "zoom-in",
            Self::ZoomOut => "zoom-out",
        }
    }
}

/// Pointer cursor applied to a window: either a named OS icon or a custom image.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum Cursor {
    Icon(CursorIcon),
    Custom(CustomCursor),
}

impl Default for Cursor {
    fn default() -> Self {
        Self::Icon(CursorIcon::default())
    }
}

impl From<CursorIcon> for Cursor {
    fn from(icon: CursorIcon) -> Self {
        Self::Icon(icon)
    }
}

impl From<CustomCursor> for Cursor {
    fn from(custom: CustomCursor) -> Self {
        Self::Custom(custom)
    }
}

/// Validated RGBA image data used to construct a [`CustomCursor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomCursorSource {
    rgba: Vec<u8>,
    width: u16,
    height: u16,
    hotspot_x: u16,
    hotspot_y: u16,
}

impl CustomCursorSource {
    /// Validates an unpremultiplied 32bpp RGBA cursor image and hotspot.
    pub fn from_rgba(
        rgba: impl Into<Vec<u8>>,
        width: u16,
        height: u16,
        hotspot_x: u16,
        hotspot_y: u16,
    ) -> Result<Self, BadImage> {
        let rgba = rgba.into();
        if width > MAX_CURSOR_SIZE || height > MAX_CURSOR_SIZE {
            return Err(BadImage::TooLarge { width, height });
        }
        if rgba.len() % PIXEL_SIZE != 0 {
            return Err(BadImage::ByteCountNotDivisibleBy4 { byte_count: rgba.len() });
        }
        let pixel_count = (rgba.len() / PIXEL_SIZE) as u64;
        let width_x_height = u64::from(width) * u64::from(height);
        if pixel_count != width_x_height {
            return Err(BadImage::DimensionsVsPixelCount {
                width,
                height,
                width_x_height,
                pixel_count,
            });
        }
        if hotspot_x >= width || hotspot_y >= height {
            return Err(BadImage::HotspotOutOfBounds { width, height, hotspot_x, hotspot_y });
        }
        Ok(Self { rgba, width, height, hotspot_x, hotspot_y })
    }

    /// Returns the validated RGBA pixel buffer.
    #[inline]
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    /// Consumes the source and returns its RGBA pixel buffer.
    #[inline]
    pub fn into_rgba(self) -> Vec<u8> {
        self.rgba
    }

    /// Returns the image width in pixels.
    #[inline]
    pub const fn width(&self) -> u16 {
        self.width
    }

    /// Returns the image height in pixels.
    #[inline]
    pub const fn height(&self) -> u16 {
        self.height
    }

    /// Returns the hotspot X coordinate in pixels.
    #[inline]
    pub const fn hotspot_x(&self) -> u16 {
        self.hotspot_x
    }

    /// Returns the hotspot Y coordinate in pixels.
    #[inline]
    pub const fn hotspot_y(&self) -> u16 {
        self.hotspot_y
    }
}

/// Cheaply cloneable handle to a platform custom cursor created from a [`CustomCursorSource`].
#[derive(Debug, Clone)]
pub struct CustomCursor {
    source: Arc<CustomCursorSource>,
}

impl CustomCursor {
    /// Validates RGBA bytes and returns a [`CustomCursorSource`] ready for backend upload.
    pub fn from_rgba(
        rgba: impl Into<Vec<u8>>,
        width: u16,
        height: u16,
        hotspot_x: u16,
        hotspot_y: u16,
    ) -> Result<CustomCursorSource, BadImage> {
        CustomCursorSource::from_rgba(rgba, width, height, hotspot_x, hotspot_y)
    }

    /// Wraps a validated [`CustomCursorSource`] into a shared handle.
    #[inline]
    pub fn from_source(source: CustomCursorSource) -> Self {
        Self { source: Arc::new(source) }
    }

    /// Returns the underlying validated cursor image source.
    #[inline]
    pub fn source(&self) -> &CustomCursorSource {
        &self.source
    }
}

impl PartialEq for CustomCursor {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.source, &other.source)
    }
}

impl Eq for CustomCursor {}

impl Hash for CustomCursor {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.source).hash(state);
    }
}

/// Error returned when constructing a [`CustomCursorSource`] from invalid RGBA inputs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BadImage {
    /// Dimensions exceed [`MAX_CURSOR_SIZE`].
    TooLarge { width: u16, height: u16 },
    /// Byte length is not divisible by 4 (32bpp RGBA).
    ByteCountNotDivisibleBy4 { byte_count: usize },
    /// Pixel count (`rgba.len() / 4`) does not equal `width * height`.
    DimensionsVsPixelCount { width: u16, height: u16, width_x_height: u64, pixel_count: u64 },
    /// Hotspot lies outside `0..width` or `0..height`.
    HotspotOutOfBounds { width: u16, height: u16, hotspot_x: u16, hotspot_y: u16 },
}

impl fmt::Display for BadImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { width, height } => write!(
                f,
                "cursor dimensions ({width}x{height}) exceed maximum {MAX_CURSOR_SIZE}x{MAX_CURSOR_SIZE}"
            ),
            Self::ByteCountNotDivisibleBy4 { byte_count } => write!(
                f,
                "cursor RGBA byte count ({byte_count}) is not divisible by 4"
            ),
            Self::DimensionsVsPixelCount { width, height, width_x_height, pixel_count } => write!(
                f,
                "cursor dimensions ({width}x{height}) expect {width_x_height} pixels, got {pixel_count}"
            ),
            Self::HotspotOutOfBounds { width, height, hotspot_x, hotspot_y } => write!(
                f,
                "cursor hotspot ({hotspot_x}, {hotspot_y}) is outside image bounds ({width}x{height})"
            ),
        }
    }
}

impl Error for BadImage {}