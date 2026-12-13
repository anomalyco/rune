//! Pure host-testable helpers for the iOS Large Content Viewer
//! (`UILargeContentViewerInteraction`): icon rasterization sizing, PNG template encoding,
//! point/title sanitization, viewer-enabled gating, and item cache-key derivation.
//!
//! Compiled on iOS and on every host test target so icon rasterization, scale clamping,
//! viewer-enabled gating, and cache-key invariants are verified without a device or simulator.

use crate::runtime::LargeContentItem;
#[cfg(not(target_arch = "wasm32"))]
use crate::text::IconSource;

/// Target HUD icon size in UIKit points (Apple HIG displays Large Content Viewer glyphs at ~72 pt).
pub(crate) const LARGE_CONTENT_ICON_PT: f32 = 72.0;
/// Minimum rasterized icon side in device pixels.
pub(crate) const MIN_ICON_PX: u32 = 24;
/// Maximum rasterized icon side in device pixels.
pub(crate) const MAX_ICON_PX: u32 = 256;
/// UIKit `UIImageRenderingModeAlwaysTemplate` (`2`) so monochrome icons adopt the HUD's tint.
#[cfg_attr(not(any(test, target_os = "ios")), allow(dead_code))]
pub(crate) const UI_IMAGE_RENDERING_MODE_ALWAYS_TEMPLATE: isize = 2;

/// Sanitizes a UIKit display scale factor for Large Content Viewer icon rasterization,
/// clamping finite positive scales to `1.0..=3.0` and falling back to `1.0`.
#[inline]
pub(crate) fn sanitize_icon_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(1.0, 3.0)
    } else {
        1.0
    }
}

/// Computes `(device_px, clean_scale)` for rendering a Large Content Viewer icon at `scale`.
#[inline]
pub(crate) fn icon_raster_size_px(scale: f32) -> (u32, f32) {
    let clean = sanitize_icon_scale(scale);
    let px = (LARGE_CONTENT_ICON_PT * clean).round() as u32;
    (px.clamp(MIN_ICON_PX, MAX_ICON_PX), clean)
}

/// Rejects non-finite UIKit touch points before querying Rune's layout tree.
#[inline]
pub(crate) fn sanitize_point(x: f32, y: f32) -> Option<(f32, f32)> {
    (x.is_finite() && y.is_finite()).then_some((x, y))
}

/// Gates a hit-tested [`LargeContentItem`] behind `UILargeContentViewerInteraction.isEnabled`,
/// returning `None` when the viewer is disabled or the item carries neither title nor icon.
#[inline]
pub(crate) fn resolve_viewer_item(
    viewer_enabled: bool,
    hit: Option<LargeContentItem>,
) -> Option<LargeContentItem> {
    if !viewer_enabled {
        return None;
    }
    hit.filter(|item| !item.spec().is_empty())
}

/// Cache key identifying an already-constructed `UILargeContentViewerItem` so jittering a finger
/// inside the same control reuses the exact same Objective-C object without re-rasterizing or
/// flickering the HUD.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LargeContentCacheKey {
    pub(crate) node_id: u64,
    pub(crate) title: Option<String>,
    pub(crate) icon: Option<crate::text::IconCacheKey>,
    pub(crate) px: u32,
}

impl LargeContentCacheKey {
    /// Derives a cache key from `item` and display `scale`.
    pub(crate) fn from_item(item: &LargeContentItem, scale: f32) -> Self {
        let (px, _) = icon_raster_size_px(scale);
        Self {
            node_id: item.node_id().0,
            title: item.title().map(str::to_owned),
            icon: item.icon().map(crate::text::IconSource::cache_key),
            px,
        }
    }
}

/// Rasterizes `icon` into a white-RGB + coverage-alpha RGBA8 PNG suitable for
/// `+[UIImage imageWithData:scale:]` with `UIImageRenderingModeAlwaysTemplate`.
///
/// Returns `Some((png_bytes, device_px, clean_scale))`, or `None` if the icon produces empty
/// coverage.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn encode_icon_png(icon: &IconSource, scale: f32) -> Option<(Vec<u8>, u32, f32)> {
    let (px, clean_scale) = icon_raster_size_px(scale);
    let coverage = crate::text::icon::icon_coverage_source(icon, px);
    let expected = (px as usize).checked_mul(px as usize)?;
    if coverage.len() != expected || !coverage.iter().any(|&a| a != 0) {
        return None;
    }
    let mut rgba = Vec::with_capacity(expected.saturating_mul(4));
    for alpha in coverage {
        rgba.extend_from_slice(&[255, 255, 255, alpha]);
    }
    #[cfg(feature = "png")]
    let out = {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, px, px);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fastest);
        let mut writer = enc.write_header().ok()?;
        writer.write_image_data(&rgba).ok()?;
        writer.finish().ok()?;
        out
    };
    #[cfg(not(feature = "png"))]
    let out = rune_transfer::drag_out::encode_png_stored(px, px, &rgba)?;
    Some((out, px, clean_scale))
}