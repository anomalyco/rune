//! Per-node composable `RenderEffectChain` layer emission (`El::render_effect`, `El::blur_mask`).

use crate::render::{Instance, LayerRenderEffectDraw, NO_CLIP};
use crate::runtime::RuntimeCore;
use crate::runtime::paint::caches::PaintSlotExt as _;
use crate::runtime::paint::intersect;

impl PaintBuildLayersRenderEffectCoreExt for RuntimeCore {
    /// Opens a `LAYER_RENDER_EFFECT_PARAM` isolated scope around node `i` when it carries a
    /// non-noop [`rune_paint::RenderEffectChain`]. Consumes ancestor clips/fades and leaves
    /// `own_round` to apply inside the layer so outward blur halos, offsets, and shadows are not
    /// clipped by the element's own rounded clip (while `RenderEffectChain::clip_rect` clips to
    /// the layer when requested).
    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn maybe_open_render_effect_layer(
        &mut self,
        i: usize,
        box_rect: [f32; 4],
        eff_scale: f32,
        skip_paint: bool,
        paint_visible_alpha: bool,
        clip: &mut [f32; 4],
        fade: &mut [f32; 4],
        fade_origin: &mut [f32; 4],
        rounded: &mut Option<([f32; 4], [f32; 4])>,
        layers: &mut Vec<(usize, usize, usize)>,
    ) -> Option<usize> {
        if skip_paint || !paint_visible_alpha {
            return None;
        }
        if !self
            .tree
            .node(i)
            .vis
            .cold
            .rare_extra_get()
            .is_some_and(|e| e.render_effect.is_some())
        {
            return None;
        }
        self.open_render_effect_layer_cold(
            i,
            box_rect,
            eff_scale,
            clip,
            fade,
            fade_origin,
            rounded,
            layers,
        )
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn open_render_effect_layer_cold(
        &mut self,
        i: usize,
        box_rect: [f32; 4],
        eff_scale: f32,
        clip: &mut [f32; 4],
        fade: &mut [f32; 4],
        fade_origin: &mut [f32; 4],
        rounded: &mut Option<([f32; 4], [f32; 4])>,
        layers: &mut Vec<(usize, usize, usize)>,
    ) -> Option<usize> {
        let eff_clip = match *rounded {
            Some((mask, _)) => intersect(*clip, mask),
            None => *clip,
        };
        if !(eff_clip[2] > eff_clip[0] && eff_clip[3] > eff_clip[1]) {
            return None;
        }
        let scaled = self
            .tree
            .node(i)
            .vis
            .cold
            .rare_extra_get()?
            .render_effect
            .as_deref()?
            .scaled(eff_scale);
        let start_idx = self.instances.len();
        let draw = LayerRenderEffectDraw::new(start_idx as u32, box_rect, scaled)?;
        let mut marker = Instance::begin_layer(box_rect, eff_clip, Default::default());
        marker.fade = crate::render::pack_fade(*fade, *fade_origin, eff_clip);
        if let Some((_, radii)) = *rounded {
            marker.round_clip_corners(radii);
        }
        draw.tag_marker(&mut marker);
        layers.push((i, start_idx, self.surfaces.len()));
        self.instances.push(marker);
        self.paint.layer_render_effects.push(draw);
        *clip = NO_CLIP;
        *fade = [0.0; 4];
        *fade_origin = NO_CLIP;
        *rounded = None;
        Some(start_idx)
    }

    /// Wraps any untinted `El::pixels*` `Kind::Image` emitted by node `i` in `first_instance..end`
    /// in an isolated `LAYER_RENDER_EFFECT_PARAM` scope carrying `matrix` so 5×4 sRGB colour
    /// matrices (`El::grayscale`, `El::saturate`, `El::color_matrix`, …) apply to raster photos on
    /// GPU, CPU, and web backends without altering the zero-layer fast path for other primitives.
    #[cold]
    #[inline(never)]
    fn wrap_untinted_image_color_matrix_cold(
        &mut self,
        i: usize,
        first_instance: usize,
        text_start: Option<usize>,
        matrix: crate::color_matrix::ColorMatrix,
        smart_invert_exempt: bool,
    ) {
        if self.paint.is_snapshot() || first_instance >= self.instances.len() {
            return;
        }
        let n = self.tree.node(i);
        if n.vis.pixels.is_none() || n.vis.pixels_tint.is_some() {
            return;
        }
        let mut base_matrix = matrix;
        if smart_invert_exempt {
            // `node_eff_color_filters` folds Smart Invert's `invert(1.0)` into `eff_color_matrix`
            // for colour-bearing primitives; untinted images carry `IMAGE_FLAG_INVERT` instead.
            base_matrix = base_matrix.then(crate::color_matrix::ColorMatrix::invert(1.0));
        }
        if !base_matrix.is_finite() || base_matrix.is_identity() {
            return;
        }
        let mut end = text_start.unwrap_or(self.instances.len()).min(self.instances.len());
        let mut idx = first_instance;
        let mut wrapped = false;
        while idx < end {
            let mut img = self.instances[idx];
            if img.kind() != Some(crate::render::Kind::Image) {
                idx += 1;
                continue;
            }
            let flags = (img.params[2].max(0.0) + 0.5) as u32;
            if (flags & crate::render::shader_consts::IMAGE_FLAG_TINT) != 0 {
                idx += 1;
                continue;
            }
            let eff_clip = img.clip;
            let rect = img.rect;
            let opacity = img.fill[3];
            if !(eff_clip[2] > eff_clip[0]
                && eff_clip[3] > eff_clip[1]
                && rect[2] > 0.0
                && rect[3] > 0.0
                && opacity > 0.0)
            {
                idx += 1;
                continue;
            }
            let mut img_matrix = base_matrix;
            if (flags & crate::render::shader_consts::IMAGE_FLAG_INVERT) != 0 {
                // Run the authored filter on the photo's true colours, then pre-invert for OS
                // Smart Invert so non-commuting filters (such as `sepia`) cancel cleanly.
                img.params[2] = (flags & !crate::render::shader_consts::IMAGE_FLAG_INVERT) as f32;
                img_matrix = img_matrix.then(crate::color_matrix::ColorMatrix::invert(1.0));
                if img_matrix.is_identity() {
                    self.instances[idx] = img;
                    if let Some(k) = self.paint.keep.get_mut() {
                        k.invalidate_clean_inst_spans_from(idx);
                    }
                    idx += 1;
                    continue;
                }
            }
            let chain = rune_paint::RenderEffectChain::new().then(
                rune_paint::RenderEffect::ColorFilter(rune_paint::ColorFilter::Matrix(
                    img_matrix.canonicalize(),
                )),
            );
            let Some(draw) = LayerRenderEffectDraw::new(idx as u32, rect, chain) else {
                idx += 1;
                continue;
            };
            let mut marker = Instance::begin_layer(
                rect,
                eff_clip,
                crate::render::LayerSpec { opacity, ..Default::default() },
            );
            marker.fade = img.fade;
            draw.tag_marker(&mut marker);
            img.fill[3] = 1.0;
            img.clip = NO_CLIP;
            img.fade = [0; 4];
            self.instances.splice(idx..=idx, [marker, img, Instance::end_layer()]);
            self.paint.layer_render_effects.push(draw);
            wrapped = true;
            idx += 3;
            end += 2;
        }
        if wrapped {
            rune_core::render_used::mark_layer_effects();
            self.paint.node_image = crate::runtime::paint::keep::NodeImage::Unkeepable;
            self.paint.spatial.pretagged = (0, 0..0);
            if let Some(k) = self.paint.keep.get_mut() {
                k.invalidate_clean_inst_spans_from(first_instance);
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)]
pub trait PaintBuildLayersRenderEffectCoreExt {
    fn maybe_open_render_effect_layer(
        &mut self,
        i: usize,
        box_rect: [f32; 4],
        eff_scale: f32,
        skip_paint: bool,
        paint_visible_alpha: bool,
        clip: &mut [f32; 4],
        fade: &mut [f32; 4],
        fade_origin: &mut [f32; 4],
        rounded: &mut Option<([f32; 4], [f32; 4])>,
        layers: &mut Vec<(usize, usize, usize)>,
    ) -> Option<usize>;
    fn open_render_effect_layer_cold(
        &mut self,
        i: usize,
        box_rect: [f32; 4],
        eff_scale: f32,
        clip: &mut [f32; 4],
        fade: &mut [f32; 4],
        fade_origin: &mut [f32; 4],
        rounded: &mut Option<([f32; 4], [f32; 4])>,
        layers: &mut Vec<(usize, usize, usize)>,
    ) -> Option<usize>;
    fn wrap_untinted_image_color_matrix_cold(
        &mut self,
        i: usize,
        first_instance: usize,
        text_start: Option<usize>,
        matrix: crate::color_matrix::ColorMatrix,
        smart_invert_exempt: bool,
    );
}
