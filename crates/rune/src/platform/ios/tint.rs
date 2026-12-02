//! Pure UIKit `UIColor` tint conversion helpers for mapping `UIView.tintColor` into Rune's
//! linear sRGB [`Color`] and [`SystemAccent`].
//!
//! Compiled on every test target so light/dark tint resolution, sRGB-to-linear decoding,
//! grayscale fallbacks, and invalid-component rejection are verified without Xcode or a simulator.

use crate::{Color, SystemAccent};

/// Converts UIKit `UIColor` sRGB components (`getRed:green:blue:alpha:`) into a linear sRGB
/// Rune [`Color`]. Rejects non-finite values and clamps each channel to `[0.0, 1.0]`.
#[inline]
pub(crate) fn color_from_srgb_rgba(r: f64, g: f64, b: f64, a: f64) -> Option<Color> {
    if !(r.is_finite() && g.is_finite() && b.is_finite() && a.is_finite()) {
        return None;
    }
    let decode = |v: f64| crate::color::srgb_decode(v.clamp(0.0, 1.0) as f32);
    Some(Color {
        r: decode(r),
        g: decode(g),
        b: decode(b),
        a: a.clamp(0.0, 1.0) as f32,
    })
}

/// Converts UIKit grayscale `UIColor` components (`getWhite:alpha:`) into a linear sRGB Rune
/// [`Color`]. Used when `getRed:green:blue:alpha:` returns `NO` on monochrome color spaces.
#[inline]
#[cfg_attr(not(any(test, target_os = "ios")), allow(dead_code))]
pub(crate) fn color_from_white_alpha(white: f64, alpha: f64) -> Option<Color> {
    color_from_srgb_rgba(white, white, white, alpha)
}

/// Builds a [`SystemAccent`] from light- and dark-resolved `UIColor` variants.
///
/// When only one appearance variant resolves, both light and dark use that colour so a custom
/// static `tintColor` still applies across appearance switches. Returns `None` when neither
/// variant resolved so the host keeps [`SystemAccent::DEFAULT`] or its previous accent.
#[inline]
#[cfg_attr(not(any(test, target_os = "ios")), allow(dead_code))]
pub(crate) fn system_accent_from_pair(
    light: Option<Color>,
    dark: Option<Color>,
) -> Option<SystemAccent> {
    match (light, dark) {
        (Some(l), Some(d)) => Some(SystemAccent::new(l, d)),
        (Some(c), None) | (None, Some(c)) => Some(SystemAccent::new(c, c)),
        (None, None) => None,
    }
}