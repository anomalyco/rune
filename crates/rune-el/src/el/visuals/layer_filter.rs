//! Sampling filter and opt-in mipmap builders on [`El`]: [`El::layer_filter`] and
//! [`El::layer_mips`].

use super::*;
use crate::LayerFilter;

impl El {
    /// Set the sampling [`LayerFilter`] used when this element's transformed or isolated layer
    /// composites onto its parent.
    ///
    /// [`LayerFilter::Linear`] (the default) uses bilinear interpolation and does not allocate
    /// cold visual storage when already unset. [`LayerFilter::Nearest`] uses point sampling for
    /// crisp magnified texels, and [`LayerFilter::Sharp`] keeps each texel crisp inside with a
    /// smooth one-output-pixel transition across texel edges.
    ///
    /// Non-default filters take effect whenever this element composites through an isolated or
    /// transformed layer (such as [`Self::scale_xy`], [`Self::skew_xy`],
    /// [`Self::transform_matrix`], [`Self::rotate`], [`Self::rotate_y`], [`Self::transform_4x4`],
    /// or [`Self::cache`]) and are routed through the lazy FX composite pipeline without altering
    /// the default uber shader.
    ///
    /// On native builds without the runtime WGSL compiler (`wgsl-compiler` / `metal-wgsl-compiler`)
    /// or if shader compilation fails, non-default filters fall back to [`LayerFilter::Linear`]
    /// through the built-in uber, blend-mode, or precompiled affine composite pipeline.
    ///
    /// ```
    /// use rune::{LayerFilter, el};
    ///
    /// let zoomed = el()
    ///     .size(32.0, 32.0)
    ///     .scale_xy(4.0, 6.0)
    ///     .layer_filter(LayerFilter::Sharp);
    /// drop(zoomed);
    /// ```
    pub fn layer_filter(mut self, filter: LayerFilter) -> Self {
        if filter.is_linear() {
            if self.vis.cold.rare_get().is_some_and(|r| !r.layer_filter.is_linear())
                && let Some(r) = self.vis.cold.rare_get_mut_if_some()
            {
                r.layer_filter = LayerFilter::Linear;
            }
            return self;
        }
        rune_core::render_used::mark_layer_effects();
        rune_core::render_used::mark_wgsl_compiler();
        self.vis.cold_mut().layer_filter = filter;
        self
    }

    /// Opt this element's transformed or isolated layer into full mip-chain generation and
    /// trilinear sampling (with anisotropy where supported) when minified (default `false`).
    ///
    /// Passing `false` leaves cold visual storage unallocated when unset and incurs zero extra
    /// GPU memory or pass work. Enabling mips allocates a full mip chain on the layer's offscreen
    /// target (~1.33× mip-0 bytes) and generates levels on demand via `rune_gpu::MipmapGenerator`
    /// whenever the layer renders.
    ///
    /// On native builds without the runtime WGSL compiler (`wgsl-compiler` / `metal-wgsl-compiler`)
    /// or if shader compilation fails, the layer falls back to unmipped linear compositing. If
    /// runtime mipmap generation fails for a rendered target, sampling falls back to mip 0 and the
    /// target is not cached with stale mip levels.
    ///
    /// ```
    /// use rune::el;
    ///
    /// let card = el()
    ///     .size(320.0, 200.0)
    ///     .scale_xy(0.25, 0.3)
    ///     .layer_mips(true);
    /// drop(card);
    /// ```
    pub fn layer_mips(mut self, enabled: bool) -> Self {
        if !enabled {
            if self.vis.cold.rare_get().is_some_and(|r| r.layer_mips)
                && let Some(r) = self.vis.cold.rare_get_mut_if_some()
            {
                r.layer_mips = false;
            }
            return self;
        }
        rune_core::render_used::mark_layer_effects();
        rune_core::render_used::mark_wgsl_compiler();
        self.vis.cold_mut().layer_mips = true;
        self
    }

    /// Group this element and its subtree into an isolated offscreen layer composited normally
    /// onto its parent (equivalent to CSS `isolation: isolate`, default `false`).
    ///
    /// Blend modes and Porter-Duff operations inside the subtree (such as
    /// [`BlendMode::DstOut`](crate::BlendMode::DstOut)) act only on this group's own pixels
    /// instead of reading or erasing the backdrop behind it, without changing opacity or adding
    /// a filter. Passing `false` leaves cold visual storage unallocated when unset.
    ///
    /// ```
    /// use rune::el;
    ///
    /// let group = el().size(120.0, 60.0).layer_isolated(true);
    /// drop(group);
    /// ```
    pub fn layer_isolated(mut self, isolated: bool) -> Self {
        if !isolated {
            if self.vis.cold.rare_get().is_some_and(|r| r.layer_isolated)
                && let Some(r) = self.vis.cold.rare_get_mut_if_some()
            {
                r.layer_isolated = false;
            }
            return self;
        }
        rune_core::render_used::mark_layer_isolation();
        self.vis.cold_mut().layer_isolated = true;
        self
    }
}