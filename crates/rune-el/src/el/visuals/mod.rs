//! Visual builders: fill, corners, borders, shadows, gradients, opacity, blur, transforms,
//! clips and hover groups.

use super::*;

mod blend_mode;
mod clip_path;
mod color_filter;
#[doc(hidden)] pub mod dot_cycle;
mod font_smoothing;
mod glyph_run;
mod image;
mod interaction;
mod layer_filter;
mod lottie;
mod motion;
mod paint;
mod render_effect;
mod screen_scale;
#[doc(hidden)] pub mod shape_builder;
pub mod slot;

pub use dot_cycle::{DotCycle, DotCycleDot};
pub use glyph_run::{GlyphRun, glyph_run};
pub use rune_paint::{
    BlurStyle, ColorFilter, LayerFilter, RenderEffect, RenderEffectChain, TileMode,
    radius_to_sigma, sigma_to_radius,
};
pub use lottie::{lottie, lottie_fit, lottie_static};
pub use screen_scale::{ScaleMode, ScreenScale};
#[doc(hidden)] pub use screen_scale::ScreenUnitOverride;

/// A CSS-style box shadow. Outer shadows draw behind the element; `inset` ones draw inside its
/// shape, over the fill. A zero-blur, zero-offset outer shadow with a spread is a ring outside
/// the border box (drawn as a ring, so translucent fills don't show it through).
///
/// `blur` is the CSS `box-shadow` blur radius (`blur = 2σ`, so Gaussian standard deviation
/// `σ = blur * 0.5`). `CALayer.shadowRadius` and Sketch / Figma shadow blur specify `r ≈ σ`,
/// so pass `blur = 2.0 * r` to match a `CALayer` shadow radius (whereas [`El::blur`] takes `σ` directly).
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Shadow {
    pub x: f32,
    pub y: f32,
    /// Twice the Gaussian's standard deviation, in points (CSS blur radius).
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
    pub inset: bool,
}

pub use rune_shape::RadialRadius;

/// CSS writes an eased fade as a list of stops: 16 holds the eased gradients Desktop draws.
#[doc(hidden)] pub const MAX_GRADIENT_STOPS: usize = 16;
const _: () = assert!(MAX_GRADIENT_STOPS == rune_paint::MAX_MASK_STOPS);

#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum GradientGeometry {
    Radial { center: [f32; 2], radius: [f32; 2] },
    Linear { angle: f32 },
    Conic { center: [f32; 2], from_angle: f32 },
}

/// A radial, angled linear or conic gradient painted over an element's fill.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct RadialGradient {
    pub geometry: GradientGeometry,
    /// Sorted `(t, color)` stops in `0.0..=1.0`, capped at [`MAX_GRADIENT_STOPS`].
    #[doc(hidden)] pub stops: Box<[(f32, Color)]>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<RadialGradient>() <= 40);

fn normalize_gradient_stops(geometry: GradientGeometry, raw: &[(f32, Color)]) -> Option<RadialGradient> {
    if raw.is_empty() {
        return None;
    }
    let mut stops: Vec<(f32, Color)> = Vec::with_capacity(raw.len().max(2));
    for &(t, c) in raw {
        if t.is_finite() {
            stops.push((t.clamp(0.0, 1.0), c));
        }
    }
    if stops.is_empty() {
        return None;
    }
    rune_core::sort::sort_by_u64_key_stable(&mut stops, |s| {
        u64::from(rune_core::sort::f32_sort_key(s.0))
    });
    stops.truncate(MAX_GRADIENT_STOPS);
    if stops.len() == 1 {
        let c = stops[0].1;
        stops[0].0 = 0.0;
        stops.push((1.0, c));
    }
    Some(RadialGradient { geometry, stops: stops.into_boxed_slice() })
}

/// A linear-gradient alpha mask over an element and its subtree (`El::mask_linear`,
/// `El::mask_fade_x`, `El::mask_fade_y`).
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct LinearMask {
    /// CSS gradient angle in radians (`0.0` bottom-to-top, `FRAC_PI_2` left-to-right, `PI` top-to-bottom).
    #[doc(hidden)] pub angle: f32,
    /// Sorted `(position, alpha)` stops in `0.0..=1.0`, `2..=MAX_GRADIENT_STOPS`.
    #[doc(hidden)] pub stops: Box<[(f32, f32)]>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<LinearMask>() <= 24);

impl LinearMask {
    /// Returns `Some(alpha)` when every stop carries the exact same alpha value.
    #[inline]
    #[doc(hidden)] pub fn uniform_alpha(&self) -> Option<f32> {
        let first = self.stops.first()?.1;
        self.stops.iter().all(|&(_, a)| a == first).then_some(first)
    }
}

#[inline]
fn clamp_unit_zero(v: f32) -> f32 {
    let c = v.clamp(0.0, 1.0);
    if c == 0.0 { 0.0 } else { c }
}

fn normalize_alpha_mask_stops(angle: f32, raw: &[(f32, f32)]) -> Option<LinearMask> {
    if !angle.is_finite() || raw.is_empty() {
        return None;
    }
    let angle = if angle == 0.0 { 0.0 } else { angle };
    let mut stops: Vec<(f32, f32)> = Vec::with_capacity(raw.len().max(2));
    for &(t, a) in raw {
        if !t.is_nan() && !a.is_nan() {
            stops.push((clamp_unit_zero(t), clamp_unit_zero(a)));
        }
    }
    if stops.is_empty() {
        return None;
    }
    rune_core::sort::sort_by_u64_key_stable(&mut stops, |s| {
        u64::from(rune_core::sort::f32_sort_key(s.0))
    });
    stops.truncate(MAX_GRADIENT_STOPS);
    if stops.iter().all(|&(_, a)| a >= 1.0) {
        return None;
    }
    if stops.len() == 1 {
        let a = stops[0].1;
        stops[0].0 = 0.0;
        stops.push((1.0, a));
    }
    Some(LinearMask { angle, stops: stops.into_boxed_slice() })
}

fn edge_fade_stops(start: f32, end: f32) -> Option<([(f32, f32); 4], usize)> {
    let s = if start.is_nan() { 0.0 } else { clamp_unit_zero(start) };
    let e = if end.is_nan() { 0.0 } else { clamp_unit_zero(end) };
    if s <= 0.0 && e <= 0.0 {
        return None;
    }
    let z = (0.0, 0.0);
    if e <= 0.0 {
        return Some(([(0.0, 0.0), (s, 1.0), z, z], 2));
    }
    if s <= 0.0 {
        return Some(([(1.0 - e, 1.0), (1.0, 0.0), z, z], 2));
    }
    let sum = s + e;
    if sum <= 1.0 {
        Some(([(0.0, 0.0), (s, 1.0), (1.0 - e, 1.0), (1.0, 0.0)], 4))
    } else {
        // Overlapping ramps intersect at min(t / s, (1 - t) / e).
        Some(([(0.0, 0.0), (s / sum, clamp_unit_zero(1.0 / sum)), (1.0, 0.0), z], 3))
    }
}

impl Shadow {
    /// A CALayer shadow: `shadowRadius` `radius`, `shadowOffset` (`x`, `y`) with y down as in a
    /// flipped view, and `shadowColor` at `shadowOpacity` folded into `color`. Core Animation's
    /// blur has a standard deviation of about `shadowRadius` (0.97 to 1.02 times it, measured
    /// from 1.5 to 32 pt), so `blur` is twice the radius. Corners stay circular, as with a
    /// `CGPath(roundedRect:)` shadow path. With `srgb_blend(true)` it also composites as one.
    pub fn core_animation(x: f32, y: f32, radius: f32, color: Color) -> Shadow {
        Shadow { x, y, blur: 2.0 * radius, color, ..Shadow::default() }
    }
}

/// A ring drawn `offset` points outside the border box, `width` points wide (CSS `outline`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Outline {
    pub width: f32,
    pub offset: f32,
    pub color: Color,
}
