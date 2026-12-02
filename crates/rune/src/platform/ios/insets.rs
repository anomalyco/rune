//! Pure UIKit geometry, scale, safe-area inset, and appearance conversion helpers.
//!
//! Compiled on every target so host unit tests verify iOS coordinate, inset, and trait-collection
//! conversions without Xcode or an iOS Simulator.

/// Lower bound for a sanitized UIKit backing scale factor.
pub(crate) const MIN_SCALE: f32 = 0.5;
/// Upper bound for a sanitized UIKit backing scale factor.
pub(crate) const MAX_SCALE: f32 = 8.0;

/// `UIUserInterfaceStyleUnspecified` (0).
pub(crate) const UI_USER_INTERFACE_STYLE_UNSPECIFIED: isize = 0;
/// `UIUserInterfaceStyleLight` (1).
pub(crate) const UI_USER_INTERFACE_STYLE_LIGHT: isize = 1;
/// `UIUserInterfaceStyleDark` (2).
pub(crate) const UI_USER_INTERFACE_STYLE_DARK: isize = 2;

/// Sanitizes a UIKit `contentScaleFactor` / `UIScreen.scale`, falling back to `1.0` for
/// non-finite or non-positive values and clamping to `MIN_SCALE..=MAX_SCALE`.
#[inline]
pub(crate) fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(MIN_SCALE, MAX_SCALE)
    } else {
        1.0
    }
}

/// Sanitizes a UIKit bounds size in points. Returns `None` when either axis is non-finite or
/// non-positive (such as an unlaid-out `CGRectZero` view).
#[inline]
pub(crate) fn sanitize_viewport(width_pt: f32, height_pt: f32) -> Option<(f32, f32)> {
    (width_pt.is_finite() && height_pt.is_finite() && width_pt > 0.0 && height_pt > 0.0)
        .then_some((width_pt, height_pt))
}

/// Sanitizes one non-negative inset in points; negative, NaN, or infinite values become `0.0`.
#[inline]
pub(crate) fn sanitize_inset(points: f32) -> f32 {
    if points.is_finite() && points > 0.0 {
        points
    } else {
        0.0
    }
}

/// Converts UIKit's `UIEdgeInsets` field order (`top, left, bottom, right` in points) into Rune's
/// `Cx::safe_area()` CSS order (`[top, right, bottom, left]` in points).
#[inline]
pub(crate) fn ui_edge_insets_to_safe_area(top: f32, left: f32, bottom: f32, right: f32) -> [f32; 4] {
    [
        sanitize_inset(top),
        sanitize_inset(right),
        sanitize_inset(bottom),
        sanitize_inset(left),
    ]
}

/// Sanitizes a bottom software-keyboard overlap height in points for `Runtime::set_keyboard_inset`.
#[inline]
pub(crate) fn sanitize_keyboard_inset(points: f32) -> f32 {
    sanitize_inset(points)
}

/// Maps UIKit's `UIUserInterfaceStyle` raw integer to Rune's dark-mode flag.
/// `UIUserInterfaceStyleUnspecified` (and unknown values) return `None` so the host keeps its
/// current appearance instead of flashing on transient unattached views.
#[inline]
pub(crate) fn user_interface_style_to_dark(style: isize) -> Option<bool> {
    match style {
        UI_USER_INTERFACE_STYLE_LIGHT => Some(false),
        UI_USER_INTERFACE_STYLE_DARK => Some(true),
        UI_USER_INTERFACE_STYLE_UNSPECIFIED => None,
        _ => None,
    }
}

/// Converts a logical viewport in points and backing scale factor into clamped physical drawable
/// pixel dimensions (`>= 1`) for `CAMetalLayer.drawableSize`.
#[inline]
#[cfg_attr(not(any(test, target_os = "ios")), allow(dead_code))]
pub(crate) fn drawable_size_px(viewport_pt: (f32, f32), scale: f32) -> (u32, u32) {
    let s = sanitize_scale(scale);
    let w = (viewport_pt.0.max(0.0) * s).round().max(1.0) as u32;
    let h = (viewport_pt.1.max(0.0) * s).round().max(1.0) as u32;
    (w, h)
}
