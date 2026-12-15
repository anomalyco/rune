//! Font variation settings (`style.variations`, optical size, hidden axes) for a shaping call.

use rune_core::tok::TextStyle;
use crate::engine::Variation;

/// Resolves `style.variations`, `style.optical_size`, and hidden-axis `axes` without allocating
/// on the common plain-style path (`style.variations.is_empty() && axes.is_empty()`).
pub(in crate::layout) fn resolve_variations(
    style: TextStyle,
    size: f32,
    axes: &[Variation],
) -> (Option<Variation>, Vec<Variation>) {
    const OPSZ: [u8; 4] = *b"opsz";
    if style.variations.is_empty() && axes.is_empty() {
        let value = match style.optical_size {
            rune_core::tok::OpticalSize::Auto => Some(size),
            rune_core::tok::OpticalSize::Fixed(v) => Some(v),
            _ => None,
        };
        return (value.filter(|v| v.is_finite() && *v > 0.0).map(|v| Variation::new(OPSZ, v)), Vec::new());
    }
    let mut settings: Vec<_> = crate::fonts::css::parse_css_variation_list(style.variations).flatten().collect();
    let value = match style.optical_size {
        rune_core::tok::OpticalSize::Auto if !settings.iter().any(|v| v.tag == OPSZ) => Some(size),
        rune_core::tok::OpticalSize::Fixed(value) => { settings.retain(|v| v.tag != OPSZ); Some(value) }
        _ => None,
    };
    if let Some(value) = value.filter(|v| v.is_finite() && *v > 0.0) {
        settings.push(Variation::new(OPSZ, value));
    }
    let base_len = settings.len();
    for &a in axes {
        if !settings[..base_len].iter().any(|v| v.tag == a.tag) {
            settings.push(a);
        }
    }
    (None, settings)
}
