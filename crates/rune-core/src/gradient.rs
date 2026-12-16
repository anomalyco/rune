//! Linear gradients for painting text fills and future vector fills.

use std::hash::{Hash, Hasher};

use crate::color::{Color, hash_bits};

/// Maximum number of stops a [`Gradient`] retains (matching `El::linear_gradient`).
pub const MAX_GRADIENT_STOPS: usize = 16;

/// A multi-stop linear gradient (up to [`MAX_GRADIENT_STOPS`] stops in `0.0..=1.0`) using CSS
/// angle conventions: `0.0` radians is bottom-to-top (`to top`, CSS `0deg`), `FRAC_PI_2` is
/// left-to-right (`to right`, CSS `90deg`), and `PI` is top-to-bottom (`to bottom`, CSS `180deg`).
///
/// Stops interpolate in premultiplied colour space (matching CSS Images Level 4 and Rune's box
/// gradients). Pass to `El::text_gradient` to clip the gradient to a text element's glyphs.
#[derive(Clone, Debug, PartialEq)]
pub struct Gradient {
    angle: f32,
    stops: Vec<(f32, Color)>,
}

impl Hash for Gradient {
    fn hash<H: Hasher>(&self, state: &mut H) {
        hash_bits(self.angle).hash(state);
        self.stops.len().hash(state);
        for &(t, c) in &self.stops {
            hash_bits(t).hash(state);
            c.hash(state);
        }
    }
}

#[inline]
fn norm_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

impl Gradient {
    /// A linear gradient at `angle` radians (CSS convention: `0.0` is bottom-to-top,
    /// `FRAC_PI_2` is left-to-right, `PI` is top-to-bottom) with up to [`MAX_GRADIENT_STOPS`]
    /// `(position, color)` stops in `0.0..=1.0`.
    ///
    /// Non-finite stop positions are ignored, remaining positions are clamped to `0.0..=1.0` and
    /// sorted ascending, and a single stop produces a flat gradient across `0.0..=1.0`. A
    /// non-finite `angle` or empty stop list produces an empty gradient ([`Self::is_empty`]).
    #[inline]
    pub fn linear(angle: f32, stops: impl AsRef<[(f32, Color)]>) -> Self {
        Self::linear_slice(angle, stops.as_ref())
    }

    /// Non-generic body of [`Self::linear`], so each `stops` container type only instantiates
    /// the thin shell above.
    fn linear_slice(angle: f32, raw: &[(f32, Color)]) -> Self {
        if !angle.is_finite() {
            return Self { angle: 0.0, stops: Vec::new() };
        }
        let mut normalized = Vec::with_capacity(raw.len());
        for &(t, c) in raw {
            if t.is_finite() {
                normalized.push((norm_zero(t.clamp(0.0, 1.0)), c));
            }
        }
        if normalized.is_empty() {
            return Self { angle: 0.0, stops: Vec::new() };
        }
        // Keep stable sort: CSS hard stops sharing an equal position must preserve input order.
        crate::sort::sort_by_u64_key_stable(&mut normalized, |s| {
            u64::from(crate::sort::f32_sort_key(s.0))
        });
        normalized.truncate(MAX_GRADIENT_STOPS);
        if normalized.len() == 1 {
            let c = normalized[0].1;
            normalized[0].0 = 0.0;
            normalized.push((1.0, c));
        }
        Self { angle: norm_zero(angle), stops: normalized }
    }

    /// Shorthand for [`Self::linear`] with `degrees` in CSS degrees (`0.0` = `to top`,
    /// `90.0` = `to right`, `180.0` = `to bottom`).
    pub fn linear_deg(degrees: f32, stops: impl AsRef<[(f32, Color)]>) -> Self {
        Self::linear(degrees.to_radians(), stops)
    }

    /// A two-stop vertical gradient from `top` at the top edge to `bottom` at the bottom edge
    /// (CSS `linear-gradient(180deg, top, bottom)`, matching `El::gradient`).
    pub fn vertical(top: Color, bottom: Color) -> Self {
        Self::linear(std::f32::consts::PI, [(0.0, top), (1.0, bottom)])
    }

    /// A two-stop horizontal gradient from `left` at the left edge to `right` at the right edge
    /// (CSS `linear-gradient(90deg, left, right)`).
    pub fn horizontal(left: Color, right: Color) -> Self {
        Self::linear(std::f32::consts::FRAC_PI_2, [(0.0, left), (1.0, right)])
    }

    /// Whether this gradient has no drawable stops.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.stops.is_empty()
    }

    /// Direction angle in radians (CSS convention: `0.0` is bottom-to-top, clockwise positive).
    #[inline]
    pub fn angle(&self) -> f32 {
        self.angle
    }

    /// Normalized, sorted `(position, color)` stops in `0.0..=1.0`.
    #[inline]
    pub fn stops(&self) -> &[(f32, Color)] {
        &self.stops
    }

    /// Mirrors this gradient horizontally for right-to-left layout (negating its CSS angle).
    #[inline]
    pub fn mirror_x(&mut self) {
        self.angle = norm_zero(-self.angle);
    }

    /// Evaluates the premultiplied colour at normalized position `t` in `0.0..=1.0`, in
    /// sRGB-encoded space when `srgb` is `true` or linear light when `false`.
    pub fn sample(&self, t: f32, srgb: bool) -> [f32; 4] {
        let Some(&(first_t, first_c)) = self.stops.first() else {
            return [0.0; 4];
        };
        let premul = |c: Color| if srgb { c.premul_srgb(1.0) } else { c.premul(1.0) };
        let t = t.clamp(0.0, 1.0);
        if t <= first_t {
            return premul(first_c);
        }
        for w in self.stops.windows(2) {
            let (t0, c0) = w[0];
            let (t1, c1) = w[1];
            if t <= t1 {
                if t1 <= t0 + 1e-6 {
                    return premul(c1);
                }
                let u = ((t - t0) / (t1 - t0)).clamp(0.0, 1.0);
                let a = premul(c0);
                let b = premul(c1);
                return std::array::from_fn(|k| a[k] + (b[k] - a[k]) * u);
            }
        }
        premul(self.stops[self.stops.len() - 1].1)
    }

    /// Evaluates the premultiplied colour at point `pos` inside `bounds` (`[x, y, w, h]`), using
    /// the CSS linear-gradient line length `|w * sin(angle)| + |h * cos(angle)|`.
    pub fn sample_box(&self, pos: [f32; 2], bounds: [f32; 4], srgb: bool) -> [f32; 4] {
        if self.stops.is_empty() {
            return [0.0; 4];
        }
        let (sin, cos) = self.angle.sin_cos();
        let (dx, dy) = (sin, -cos);
        let span = (dx.abs() * bounds[2] + dy.abs() * bounds[3]).max(1e-3);
        let cx = bounds[0] + bounds[2] * 0.5;
        let cy = bounds[1] + bounds[3] * 0.5;
        let t = 0.5 + ((pos[0] - cx) * dx + (pos[1] - cy) * dy) / span;
        self.sample(t, srgb)
    }
}

#[cfg(test)]
#[path = "gradient_tests.rs"]
mod tests;
