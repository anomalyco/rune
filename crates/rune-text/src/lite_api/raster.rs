//! Rasterization mode, subpixel order, glyph effect, and Apple pipeline metadata types.

pub use rune_paint::atlas::{note_dual_source, with_dual_source_for_test};

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ApplePipeline {
    pub dilate: bool,
    pub flatten: bool,
    pub hint: bool,
}

impl ApplePipeline {
    pub const SMOOTHED: Self = Self { dilate: true, flatten: false, hint: false };
    pub const UNSMOOTHED: Self = Self { dilate: false, flatten: false, hint: false };
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GlyphEffect {
    Stroke { width_px: f32 },
    Shadow { stroke_px: f32, blur_px: f32 },
}

#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmoothingSupport {
    Yes,
    Fallback(&'static str),
    No(&'static str),
}

#[doc(hidden)]
pub mod coretext_match {
    use super::{ApplePipeline, SmoothingSupport};

    #[non_exhaustive]
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum FontSmoothing {
        On,
        Off,
        DirectWrite,
        Windfoil,
        WindfoilChromium,
        Slug,
        HintedGpu,
        Hinted,
        WindfoilRgb,
        ClearType,
    }

    impl Default for FontSmoothing {
        #[inline]
        fn default() -> Self {
            Self::Off
        }
    }

    impl FontSmoothing {
        pub const ALL: [FontSmoothing; 10] = [
            Self::Windfoil,
            Self::WindfoilChromium,
            Self::Slug,
            Self::WindfoilRgb,
            Self::HintedGpu,
            Self::Hinted,
            Self::DirectWrite,
            Self::ClearType,
            Self::On,
            Self::Off,
        ];

        #[inline]
        pub fn classic() -> Self {
            Self::Off
        }

        #[inline]
        pub fn pipeline(self) -> ApplePipeline {
            if matches!(self, Self::On) { ApplePipeline::SMOOTHED } else { ApplePipeline::UNSMOOTHED }
        }

        #[inline]
        pub fn support(self) -> SmoothingSupport {
            if matches!(self, Self::Off | Self::On) {
                SmoothingSupport::Yes
            } else {
                SmoothingSupport::No("requires text-full")
            }
        }
    }

    #[inline]
    pub fn user_font_smoothing_queried() -> bool {
        false
    }
}

pub use coretext_match::FontSmoothing;

#[doc(hidden)]
pub mod subpixel {
    #[non_exhaustive]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub enum SubpixelOrder {
        #[default]
        Rgb,
        Bgr,
        Flat,
    }

    impl SubpixelOrder {
        #[inline]
        pub const fn is_bgr(self) -> bool {
            matches!(self, Self::Bgr)
        }

        #[inline]
        pub const fn allows_lcd(self) -> bool {
            !matches!(self, Self::Flat)
        }
    }

    pub const DWRITE_GEOMETRY_FLAT: i32 = 0;
    pub const DWRITE_GEOMETRY_RGB: i32 = 1;
    pub const DWRITE_GEOMETRY_BGR: i32 = 2;
    pub const WINDOWS_ORIENTATION_BGR: u32 = 0;
    pub const WINDOWS_ORIENTATION_RGB: u32 = 1;
    pub const WINDOWS_SMOOTHING_CLEARTYPE: u32 = 2;
    pub const FC_RGBA_UNKNOWN: i32 = 0;
    pub const FC_RGBA_RGB: i32 = 1;
    pub const FC_RGBA_BGR: i32 = 2;
    pub const FC_RGBA_VRGB: i32 = 3;
    pub const FC_RGBA_VBGR: i32 = 4;
    pub const FC_RGBA_NONE: i32 = 5;

    #[inline]
    pub fn cached_system_order() -> Option<SubpixelOrder> {
        Some(SubpixelOrder::Flat)
    }

    #[inline]
    pub fn system_order() -> SubpixelOrder {
        SubpixelOrder::Flat
    }

    #[inline]
    pub fn refresh_system_order() -> SubpixelOrder {
        SubpixelOrder::Flat
    }

    pub fn swap_lcd_bgr(mask: &mut [u8]) {
        for px in mask.chunks_exact_mut(3) {
            px.swap(0, 2);
        }
    }

    #[inline]
    pub const fn from_dwrite_pixel_geometry(geometry: i32) -> SubpixelOrder {
        match geometry {
            DWRITE_GEOMETRY_RGB => SubpixelOrder::Rgb,
            DWRITE_GEOMETRY_BGR => SubpixelOrder::Bgr,
            _ => SubpixelOrder::Flat,
        }
    }

    #[inline]
    pub const fn from_windows_orientation(orientation: u32) -> Option<SubpixelOrder> {
        match orientation {
            WINDOWS_ORIENTATION_BGR => Some(SubpixelOrder::Bgr),
            WINDOWS_ORIENTATION_RGB => Some(SubpixelOrder::Rgb),
            _ => None,
        }
    }

    #[inline]
    pub const fn from_windows_smoothing(enabled: bool, smoothing_type: u32, orientation: u32) -> SubpixelOrder {
        if !enabled || smoothing_type != WINDOWS_SMOOTHING_CLEARTYPE {
            return SubpixelOrder::Flat;
        }
        match from_windows_orientation(orientation) {
            Some(order) => order,
            None => SubpixelOrder::Rgb,
        }
    }

    #[inline]
    pub const fn from_fontconfig_rgba(fc_rgba: i32) -> Option<SubpixelOrder> {
        match fc_rgba {
            FC_RGBA_RGB => Some(SubpixelOrder::Rgb),
            FC_RGBA_BGR => Some(SubpixelOrder::Bgr),
            FC_RGBA_NONE | FC_RGBA_VRGB | FC_RGBA_VBGR => Some(SubpixelOrder::Flat),
            _ => None,
        }
    }

    pub fn parse_rgba_name(value: &str) -> Option<SubpixelOrder> {
        match value.trim().to_ascii_lowercase().as_str() {
            "rgb" => Some(SubpixelOrder::Rgb),
            "bgr" => Some(SubpixelOrder::Bgr),
            "none" | "vrgb" | "vbgr" | "flat" => Some(SubpixelOrder::Flat),
            _ => None,
        }
    }

    #[inline]
    pub fn parse_xft_rgba(_resources: &str) -> Option<SubpixelOrder> {
        None
    }

    #[inline]
    pub fn parse_xsettings_rgba(_bytes: &[u8]) -> Option<SubpixelOrder> {
        None
    }

    #[inline]
    pub fn detect_system() -> SubpixelOrder {
        SubpixelOrder::Flat
    }

    #[cfg(target_os = "windows")]
    #[inline]
    pub fn detect_windows_monitor(_hmonitor: isize) -> Option<SubpixelOrder> {
        None
    }
}

pub use subpixel::SubpixelOrder;
