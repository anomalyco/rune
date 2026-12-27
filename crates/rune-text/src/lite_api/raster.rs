//! Rasterization mode, subpixel order, glyph effect, and Apple pipeline metadata types.

pub use rune_paint::atlas::{note_dual_source, with_dual_source_for_test};
pub use rune_text_types::raster::{
    ApplePipeline, GlyphEffect, MaskPlacement, SmoothingInk, SmoothingSupport, TextTuning,
};

/// Inert stub when `text-full` is disabled; always returns `None`.
#[inline]
pub fn smoothed_glyph(
    _font_data: &[u8],
    _font_index: u32,
    _coords: &[i16],
    _glyph: u16,
    _ppem: f32,
    _phase_x: f32,
    _ink: SmoothingInk,
) -> Option<(Vec<u8>, MaskPlacement)> {
    None
}

#[doc(hidden)]
pub mod coretext_match {
    pub use rune_text_types::raster::{FontSmoothing, TextTuning, user_font_smoothing_queried};
}

pub use coretext_match::FontSmoothing;

#[doc(hidden)]
pub mod subpixel {
    pub use rune_text_types::raster::SubpixelOrder;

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

    #[inline]
    pub fn system_font_smoothing() -> super::FontSmoothing {
        super::FontSmoothing::Off
    }

    #[inline]
    pub fn refresh_system_font_smoothing() -> super::FontSmoothing {
        super::FontSmoothing::Off
    }

    #[inline]
    pub fn notify_system_font_smoothing_change() {}

    #[inline]
    pub fn system_font_smoothing_gen() -> u64 {
        0
    }

    #[inline]
    pub const fn from_windows_font_smoothing(enabled: bool, smoothing_type: u32) -> super::FontSmoothing {
        if enabled && smoothing_type == WINDOWS_SMOOTHING_CLEARTYPE {
            super::FontSmoothing::ClearType
        } else {
            super::FontSmoothing::DirectWrite
        }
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
