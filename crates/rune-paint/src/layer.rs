//! Isolated layer composition specification ([`LayerSpec`]) and rounded-clip corner curve
//! ([`ClipCurve`]).

#![forbid(unsafe_code)]

use std::mem::{align_of, size_of};

use rune_core::Blend;

/// Maximum Gaussian blur standard deviation (in device pixels) supported on isolated layers.
pub const MAX_LAYER_BLUR_SIGMA: f32 = 64.0;

/// Clamps a layer Gaussian blur standard deviation to `0.0..=MAX_LAYER_BLUR_SIGMA`, turning NaN
/// into `0.0` so an invalid blur radius disables filtering.
// Not `clamp`: that passes a NaN through, and a NaN blur radius must blur nothing.
#[allow(clippy::manual_clamp)]
#[inline]
pub fn layer_blur_sigma(value: f32) -> f32 {
    value.max(0.0).min(MAX_LAYER_BLUR_SIGMA)
}

/// Corner geometry used when rounding a clip rectangle ([`LayerSpec::clip_curve`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ClipCurve {
    /// Circular quarter-ellipse arcs meeting the straight clip edges at `clip_radius`.
    #[default]
    Circular,
    /// Apple's continuous corner curve (`El::continuous_corners`), easing smoothly into the
    /// straight clip edges over roughly `1.53 × clip_radius`.
    Continuous,
}

/// Composition properties of an isolated subtree. Filters can extend this contract without
/// changing painter-stream scopes or the target pool.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayerSpec {
    pub opacity: f32,
    pub blend: Blend,
    /// Gaussian standard deviation in device pixels, clamped to 64. Zero bypasses filtering.
    pub blur: f32,
    /// Non-negative radius of the rounded `clip` rectangle, in device pixels, capped to half the
    /// shorter clip side when packed. Zero, negative, and non-finite values produce a rectangular
    /// clip regardless of [`Self::clip_curve`]. Applied to the completed layer after filtering.
    /// The caller supplies finite clip edges.
    pub clip_radius: f32,
    /// Corner curve for [`Self::clip_radius`] when positive. Defaults to [`ClipCurve::Circular`].
    pub clip_curve: ClipCurve,
}

impl Default for LayerSpec {
    fn default() -> Self {
        Self {
            opacity: 1.0,
            blend: Blend::SourceOver,
            blur: 0.0,
            clip_radius: 0.0,
            clip_curve: ClipCurve::Circular,
        }
    }
}

/// Sampling filter used when compositing a transformed or isolated layer
/// ([`crate::Instance::with_layer_filter`], `El::layer_filter`).
///
/// Falls back to [`Self::Linear`] on native builds without a runtime WGSL compiler or when
/// filtered-composite shader compilation fails.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum LayerFilter {
    /// Bilinear interpolation between neighbouring texels (the default).
    ///
    /// When paired with `El::layer_mips(true)`, samples the layer's mip chain trilinearly
    /// (with anisotropy where supported) when minified.
    #[default]
    Linear = 0,
    /// Nearest-neighbour (point) sampling when magnified, preserving crisp hard texel edges.
    Nearest = 1,
    /// Anti-aliased sharp magnification: nearest inside each texel with a smooth one-output-pixel
    /// transition across texel boundaries derived from screen-space derivatives, keeping square
    /// texels crisp without shimmering as they move.
    Sharp = 2,
}

impl LayerFilter {
    /// Returns the compact 2-bit discriminant (`0` = `Linear`, `1` = `Nearest`, `2` = `Sharp`).
    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Decodes a 2-bit discriminant, returning `None` for unknown values.
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Linear),
            1 => Some(Self::Nearest),
            2 => Some(Self::Sharp),
            _ => None,
        }
    }

    /// Returns `true` when this filter is the default [`Self::Linear`].
    #[inline]
    pub const fn is_linear(self) -> bool {
        matches!(self, Self::Linear)
    }
}

/// Returns the full mip-chain level count for a `width × height` layer target
/// (`max_dim.ilog2() + 1`, clamped so `0` and `1×1` dimensions yield `1`).
#[inline]
pub const fn layer_mip_level_count(width: u32, height: u32) -> u32 {
    let max_dim = if width > height { width } else { height };
    if max_dim <= 1 {
        1
    } else {
        max_dim.ilog2() + 1
    }
}

const _: () = {
    assert!(size_of::<LayerFilter>() == 1);
    assert!(align_of::<LayerFilter>() == 1);
    assert!(size_of::<Option<LayerFilter>>() == 1);
    assert!(size_of::<ClipCurve>() == 1);
    assert!(align_of::<ClipCurve>() == 1);
    assert!(size_of::<Option<ClipCurve>>() == 1);
    assert!(size_of::<LayerSpec>() == 16);
    assert!(align_of::<LayerSpec>() == 4);
    assert!(size_of::<Option<LayerSpec>>() == 16);
};

/// Sanitizes a public non-negative clip radius and encodes `curve` into the internal signed-float
/// representation consumed by [`crate::pack_clip_radii`]: zero, negative, and non-finite inputs
/// produce `+0.0` (rectangular), positive [`ClipCurve::Circular`] stays positive, and positive
/// [`ClipCurve::Continuous`] is negated.
#[inline]
pub(crate) const fn encode_signed_clip_radius(radius: f32, curve: ClipCurve) -> f32 {
    if !radius.is_finite() || radius <= 0.0 {
        return 0.0;
    }
    match curve {
        ClipCurve::Circular => radius,
        ClipCurve::Continuous => -radius,
    }
}

#[cfg(test)]
#[path = "layer_tests.rs"]
mod layer_tests;
