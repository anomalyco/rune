//! Zero-layer 5×4 sRGB colour-matrix filter builders on [`El`]: [`El::color_matrix`],
//! [`El::grayscale`], [`El::saturate`], [`El::contrast`], [`El::sepia`], [`El::invert`], and
//! [`El::hue_rotate`].

use super::*;
use crate::color_matrix::ColorMatrix;

impl El {
    fn set_color_matrix_inner(mut self, next: Option<ColorMatrix>) -> Self {
        let Some(m) = next.filter(|m| m.is_finite() && !m.is_identity()).map(ColorMatrix::canonicalize) else {
            if self.vis.cold.get().is_some_and(|c| c.color_matrix.is_some())
                && let Some(cold) = self.vis.cold.get_mut_if_some()
            {
                cold.color_matrix = None;
            }
            return self;
        };
        let cold = self.vis.cold_mut();
        match cold.color_matrix.as_deref_mut() {
            Some(slot) => *slot = m,
            None => cold.color_matrix = Some(Box::new(m)),
        }
        self
    }

    fn push_color_matrix(self, step: ColorMatrix) -> Self {
        if !step.is_finite() || step.is_identity() {
            return self;
        }
        let existing = self.vis.cold.get().and_then(|c| c.color_matrix.as_deref().copied());
        let combined = match existing {
            Some(prev) => prev.then(step),
            None => step,
        };
        self.set_color_matrix_inner(Some(combined))
    }

    /// Set (replace) the 5×4 sRGB [`ColorMatrix`] filter for this element and its subtree.
    ///
    /// Passing [`ColorMatrix::IDENTITY`] or a matrix with any non-finite entry clears this
    /// element's matrix without allocating cold visual storage when already unset. Across
    /// ancestor/descendant nesting, a child's matrix runs first and its ancestor's matrix runs on
    /// the result (`child.then(ancestor)`). When combined with [`Self::brightness`], brightness
    /// scales first and the colour matrix runs second.
    ///
    /// Applies on the same zero-layer CPU fast path as [`Self::brightness`] across fills, borders,
    /// gradients, shadows, text, monochrome icons, vector shapes, outlines, and tinted images
    /// (both GPU and `cpu_boot` backends). Untinted raster images ([`Self::pixels`],
    /// [`Self::pixels_fit`], [`Self::pixels_wrap`], [`Self::pixels_tile`] without
    /// [`Self::pixels_tint`]) are wrapped in an isolated colour-filter layer pass so the same
    /// matrix applies on GPU, CPU, and web backends; colour emoji and native video surfaces pass
    /// through unchanged.
    ///
    /// ```
    /// use rune::{ColorMatrix, el, oklch};
    ///
    /// let styled = el()
    ///     .fill(oklch(0.6, 0.15, 240.0))
    ///     .color_matrix(ColorMatrix::saturate(1.5).then(ColorMatrix::contrast(1.1)));
    /// drop(styled);
    /// ```
    pub fn color_matrix(self, matrix: ColorMatrix) -> Self {
        self.set_color_matrix_inner(Some(matrix))
    }

    /// Append a CSS `grayscale(amount)` sRGB filter (`amount` clamped to `0.0..=1.0`; `0.0` or
    /// non-finite is a no-op) to this element's [`ColorMatrix`] chain.
    ///
    /// Convenience filter methods (`grayscale`, `saturate`, `contrast`, `sepia`, `invert`,
    /// `hue_rotate`) compose left-to-right on the element in call order.
    pub fn grayscale(self, amount: f32) -> Self {
        self.push_color_matrix(ColorMatrix::grayscale(amount))
    }

    /// Append a CSS `saturate(amount)` sRGB filter (`amount >= 0.0`, negative clamps to `0.0`;
    /// `1.0` or non-finite is a no-op) to this element's [`ColorMatrix`] chain.
    pub fn saturate(self, amount: f32) -> Self {
        self.push_color_matrix(ColorMatrix::saturate(amount))
    }

    /// Append a CSS `contrast(amount)` sRGB filter (`amount >= 0.0`, negative clamps to `0.0`;
    /// `1.0` or non-finite is a no-op) to this element's [`ColorMatrix`] chain.
    pub fn contrast(self, amount: f32) -> Self {
        self.push_color_matrix(ColorMatrix::contrast(amount))
    }

    /// Append a CSS `sepia(amount)` sRGB filter (`amount` clamped to `0.0..=1.0`; `0.0` or
    /// non-finite is a no-op) to this element's [`ColorMatrix`] chain.
    pub fn sepia(self, amount: f32) -> Self {
        self.push_color_matrix(ColorMatrix::sepia(amount))
    }

    /// Append a CSS `invert(amount)` sRGB filter (`amount` clamped to `0.0..=1.0`; `0.0` or
    /// non-finite is a no-op) to this element's [`ColorMatrix`] chain.
    pub fn invert(self, amount: f32) -> Self {
        self.push_color_matrix(ColorMatrix::invert(amount))
    }

    /// Append a CSS/SVG `hue-rotate(radians)` sRGB filter (`0.0` or non-finite is a no-op) to this
    /// element's [`ColorMatrix`] chain.
    pub fn hue_rotate(self, radians: f32) -> Self {
        self.push_color_matrix(ColorMatrix::hue_rotate(radians))
    }

    /// Opt this element into (`true`) or out of (`false`) system Smart Invert exemption
    /// ([`Cx::invert_colors`](crate::Cx::invert_colors)).
    ///
    /// By default (when unset), untinted raster images ([`Self::pixels`], [`Self::pixels_fit`],
    /// [`Self::pixels_wrap`], [`Self::pixels_tile`] without [`Self::pixels_tint`]), video /
    /// native surfaces ([`Self::video`], [`Self::native_surface`]), and hosted native views
    /// ([`Self::native_view`]) are automatically exempted so photos, avatars, and media keep true
    /// colours under iOS Smart Invert while UI chrome inverts. Pass `true` to exempt a custom
    /// container or artwork, or `false` to let an image or native view invert with the UI.
    ///
    /// While `Cx::invert_colors()` is `true`, Rune pre-inverts exempted elements so system Smart
    /// Invert cancels out, and sets `UIView.accessibilityIgnoresInvertColors` on iOS hosted
    /// [`Self::native_view`] containers.
    pub fn ignores_invert_colors(mut self, ignore: bool) -> Self {
        self.vis.cold_mut().ignores_invert_colors = Some(ignore);
        self
    }

    /// The explicit Smart Invert exemption override set by [`El::ignores_invert_colors`], or
    /// `None` when automatic.
    #[inline]
    pub fn ignores_invert_colors_value(&self) -> Option<bool> {
        self.vis.cold.get().and_then(|c| c.ignores_invert_colors)
    }
}