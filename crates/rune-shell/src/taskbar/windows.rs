//! Pure Windows taskbar overlay badge mapping and premultiplied-BGRA disc rasterizer for
//! [`crate::platform::win32::taskbar`].
//!
//! Kept free of Win32 FFI (`#![forbid(unsafe_code)]`) so icon-kind normalization, glyph label
//! formatting, accessibility description mapping, and disc/glyph pixel compositing are covered by
//! deterministic unit tests on every platform.

#![forbid(unsafe_code)]

#[allow(unused_imports)]
#[doc(hidden)] pub use crate::window::taskbar_types::{
    BADGE_GLYPH_SUPERSAMPLE, DISC, OverlayBadgeKind, center_glyph_coverage, overlay_payload,
    rasterize_badge_bgra, rasterize_badge_bgra_styled, rasterize_overlay_icon_bgra,
};
