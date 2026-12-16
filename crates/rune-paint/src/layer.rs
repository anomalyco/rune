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

const _: () = {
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
