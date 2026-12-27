//! Hardware-expressible compositing blend mode builder on [`El`]: [`El::blend_mode`].

use super::*;
use crate::blend_mode::BlendMode;

impl El {
    /// Set the hardware-expressible [`BlendMode`] used when this element composites onto its
    /// backdrop.
    ///
    /// [`BlendMode::Normal`] (the default) clears any previous blend mode without allocating cold
    /// visual storage when already unset, and emits zero isolated layer overhead. Any non-normal
    /// mode isolates the element's subtree into a bounded layer and composites it with the
    /// matching fixed-function `wgpu::BlendState` on GPU backends and matching premultiplied
    /// pixel blending on `cpu_boot`.
    ///
    /// Distinct from [`Self::dissolve`], which combines sibling children additively *inside* a
    /// scope while compositing the finished scope normally onto its parent.
    ///
    /// ```
    /// use rune::{BlendMode, el, oklch};
    ///
    /// let overlay = el()
    ///     .size(48.0, 48.0)
    ///     .fill(oklch(0.7, 0.16, 220.0))
    ///     .blend_mode(BlendMode::Multiply);
    /// drop(overlay);
    /// ```
    pub fn blend_mode(mut self, mode: BlendMode) -> Self {
        if mode.is_normal() {
            if self.vis.cold.get().is_some_and(|c| !c.blend_mode.is_normal())
                && let Some(cold) = self.vis.cold.get_mut_if_some()
            {
                cold.blend_mode = BlendMode::Normal;
            }
            return self;
        }
        if mode.reads_backdrop() {
            rune_core::render_used::mark_layer_effects();
        } else {
            rune_core::render_used::mark_layer_isolation();
        }
        self.vis.cold_mut().blend_mode = mode;
        self
    }
}