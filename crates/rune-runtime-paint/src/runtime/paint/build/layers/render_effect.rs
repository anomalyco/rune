//! Per-node composable `RenderEffectChain` layer emission (`El::render_effect`, `El::blur_mask`).

use crate::render::{Instance, LayerRenderEffectDraw, NO_CLIP};
use crate::runtime::RuntimeCore;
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
}
