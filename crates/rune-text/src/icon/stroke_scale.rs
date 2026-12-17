#![forbid(unsafe_code)]
//! Per-element SVG `stroke-width` scaling (`El::icon_stroke_scale`) shared by monochrome,
//! animated monochrome, and multi-colour (`rune-svg`) icon paths, plus `icon/stub.rs`.
//!
//! Kept free of sibling `icon` and crate imports so it stays mounted unconditionally when `icon/`
//! is gated behind `#[cfg(feature = "icons")]`.

/// Fixed-point denominator for icon `stroke-width` scale quantization (1/256th steps).
pub(crate) const STROKE_SCALE_DENOM: f32 = 256.0;
/// Quantized key for the default `1.0` stroke-width scale.
pub(crate) const DEFAULT_STROKE_SCALE_Q: u16 = 256;
/// Upper bound on stroke-width scaling (64×), keeping caches bounded and stroker inputs safe.
const MAX_STROKE_SCALE: f32 = 64.0;
const MAX_STROKE_SCALE_Q: u16 = 64 * 256;

/// Sanitizes and quantizes `scale` into a bounded `u16` cache key and the exact dequantized
/// `f32` multiplier to rasterize with.
///
/// Non-finite and non-positive values fall back to `1.0` (`DEFAULT_STROKE_SCALE_Q`). Positive
/// values clamp to `[1/256, 64.0]` so tiny positive scales stay stroked and huge values stay
/// bounded.
#[inline]
pub(crate) fn quantize(scale: f32) -> (u16, f32) {
    if !scale.is_finite() || scale <= 0.0 || scale == 1.0 {
        return (DEFAULT_STROKE_SCALE_Q, 1.0);
    }
    let clamped = scale.min(MAX_STROKE_SCALE);
    let q = (clamped * STROKE_SCALE_DENOM).round().clamp(1.0, MAX_STROKE_SCALE_Q as f32) as u16;
    if q == DEFAULT_STROKE_SCALE_Q {
        (DEFAULT_STROKE_SCALE_Q, 1.0)
    } else {
        (q, q as f32 / STROKE_SCALE_DENOM)
    }
}