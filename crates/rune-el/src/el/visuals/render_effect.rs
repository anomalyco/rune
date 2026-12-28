//! Composable layer/image effect builders on [`El`]: [`El::render_effect`],
//! [`El::clear_render_effect`], [`El::blur_mask`], and [`El::blur_mask_radius`].

use rune_paint::{BlurStyle, RenderEffect, RenderEffectChain};

use super::*;

impl El {
    /// Applies a composable [`RenderEffectChain`] (blur, blur mask filter, drop shadow, colour
    /// filter, offset, compose, and blend, plus optional layer-local `clip_rect` and `alpha`) to
    /// this element and its subtree in an isolated offscreen layer.
    ///
    /// Spatial parameters (`sigma_x`, `sigma_y`, `dx`, `dy`, and `clip_rect`) are specified in
    /// logical points and scaled to device pixels at paint time; `clip_rect` is relative to this
    /// element's top-left corner. Passing a no-op chain clears any existing render effect without
    /// allocating cold visual storage when unset.
    pub fn render_effect(mut self, effect: RenderEffectChain) -> Self {
        if effect.is_noop() {
            return self.clear_render_effect();
        }
        rune_core::render_used::mark_layer_effects();
        self.vis.cold_mut().render_effect = Some(Box::new(effect));
        self
    }

    /// Removes any [`Self::render_effect`] without allocating cold visual storage when unset.
    pub fn clear_render_effect(mut self) -> Self {
        if let Some(extra) = self.vis.cold.rare_extra_get_mut_if(|ex| ex.render_effect.is_some()) {
            extra.render_effect = None;
        }
        self
    }

    /// Applies an isotropic Skia-style blur mask filter (`Normal`, `Solid`, `Outer`, or `Inner`)
    /// with Gaussian standard deviation `sigma` (in logical points) to this element and its
    /// subtree, replacing any prior [`Self::render_effect`].
    pub fn blur_mask(self, style: BlurStyle, sigma: f32) -> Self {
        self.render_effect(RenderEffectChain::new().then(RenderEffect::blur_mask(style, sigma)))
    }

    /// Applies an isotropic Skia-style blur mask filter (`Normal`, `Solid`, `Outer`, or `Inner`)
    /// using Skia's `radius_to_sigma` conversion (`0.57735 * radius + 0.5` for `radius > 0`, in
    /// logical points), replacing any prior [`Self::render_effect`].
    pub fn blur_mask_radius(self, style: BlurStyle, radius: f32) -> Self {
        self.render_effect(
            RenderEffectChain::new().then(RenderEffect::blur_mask_radius(style, radius)),
        )
    }
}
