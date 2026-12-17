//! Per-node alpha-cast drop shadow layer emission (`El::drop_shadow`).

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use crate::render::{DropShadowEntry, Instance, LAYER_DROP_SHADOW_PARAM, LayerDropShadowDraw, MAX_DROP_SHADOWS, NO_CLIP};
use crate::runtime::RuntimeCore;
use crate::runtime::motion::props::P_SHADOWS;
use crate::runtime::motion::tracks as motion_tracks;
use crate::runtime::paint::blend::{apply_color_filters_premul, premul};
use crate::runtime::paint::inh::{Inh, InhCold};
use crate::runtime::paint::intersect;

impl PaintBuildLayersDropShadowCoreExt for RuntimeCore {
    /// Opens a `LAYER_DROP_SHADOW_PARAM` isolated scope around node `i` when it carries at least
    /// one visible alpha-cast shadow (authored or retreating). Consumes ancestor clips/fades and
    /// leaves `own_round` to apply inside the layer so the shadow extends outside the element's
    /// own rounded clip. Returns the opening marker's instance index when emitted.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn maybe_open_drop_shadow_layer(
        &mut self,
        i: usize,
        pinh: &Inh,
        pcold_buf: Option<&InhCold>,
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
        let n = &self.tree.nodes[i];
        if n.vis.alpha_cast == 0 && !self.motion.has_retreating_shadows(n.id) {
            return None;
        }
        self.open_drop_shadow_layer_cold(
            i,
            pinh,
            pcold_buf,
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
    fn open_drop_shadow_layer_cold(
        &mut self,
        i: usize,
        pinh: &Inh,
        pcold_buf: Option<&InhCold>,
        box_rect: [f32; 4],
        eff_scale: f32,
        clip: &mut [f32; 4],
        fade: &mut [f32; 4],
        fade_origin: &mut [f32; 4],
        rounded: &mut Option<([f32; 4], [f32; 4])>,
        layers: &mut Vec<(usize, usize, usize)>,
    ) -> Option<usize> {
        let n = &self.tree.nodes[i];
        let focus_flat = n.focus.flat_within && self.focus_within(i);
        if focus_flat {
            return None;
        }
        let eff_clip = match *rounded {
            Some((mask, _)) => intersect(*clip, mask),
            None => *clip,
        };
        if !(eff_clip[2] > eff_clip[0] && eff_clip[3] > eff_clip[1]) {
            return None;
        }
        let start_idx = self.instances.len();
        let pcold = pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh));
        let draw = self.resolve_drop_shadows(i, pcold, start_idx as u32, box_rect, eff_scale)?;
        let mut marker = Instance::begin_layer(box_rect, eff_clip, Default::default());
        marker.fade = crate::render::pack_fade(*fade, *fade_origin, eff_clip);
        if let Some((_, radii)) = *rounded {
            marker.round_clip_corners(radii);
        }
        marker.params[3] = LAYER_DROP_SHADOW_PARAM;
        marker.uv = crate::render::pack_u64_f32(draw.state_hash);
        layers.push((i, start_idx, self.surfaces.len()));
        self.instances.push(marker);
        self.paint.layer_drop_shadows.push(draw);
        *clip = NO_CLIP;
        *fade = [0.0; 4];
        *fade_origin = NO_CLIP;
        *rounded = None;
        Some(start_idx)
    }

    fn resolve_drop_shadows(
        &self,
        i: usize,
        pcold: &InhCold,
        layer_instance: u32,
        box_rect: [f32; 4],
        eff_scale: f32,
    ) -> Option<LayerDropShadowDraw> {
        let n = &self.tree.nodes[i];
        let srgb = self.paint.srgb_blend;
        let (eff_brightness, _, eff_color_matrix) = self.node_eff_color_filters(i, pcold);
        let mut entries = [DropShadowEntry::default(); MAX_DROP_SHADOWS];
        let mut len = 0usize;

        for (k, sh) in n.vis.shadows.iter().enumerate() {
            if len >= MAX_DROP_SHADOWS || sh.inset || !n.vis.shadow_is_alpha_cast(k) {
                continue;
            }
            let mut c = if k < P_SHADOWS.len() {
                motion_tracks::scene_color(&self.scene, n.id, P_SHADOWS[k], sh.color)
            } else {
                sh.color
            };
            let la = motion_tracks::shadow_loop_alpha_in(&self.scene, &self.motion, self.reduced_motion, n.id, k);
            if la != 1.0 {
                c = c.alpha(c.a * la);
            }
            if c.a <= 0.0 {
                continue;
            }
            let sh = motion_tracks::shadow_at_in(&self.scene, &self.motion, self.reduced_motion, n.id, k, sh);
            let mut color = premul(c, 1.0, srgb);
            apply_color_filters_premul(&mut color, eff_brightness, eff_color_matrix, srgb);
            entries[len] = DropShadowEntry {
                offset_px: [sh.x * eff_scale, sh.y * eff_scale],
                sigma_px: sh.blur.max(0.0) * eff_scale * 0.5,
                color,
            };
            len += 1;
        }

        for &rs in self.motion.retreating_shadows_of(n.id) {
            if len >= MAX_DROP_SHADOWS || !rs.alpha_cast || rs.shadow.inset {
                continue;
            }
            let c = motion_tracks::scene_color(&self.scene, n.id, P_SHADOWS[rs.slot as usize], rs.shadow.color);
            if c.a <= 0.0 {
                continue;
            }
            let mut color = premul(c, 1.0, srgb);
            apply_color_filters_premul(&mut color, eff_brightness, eff_color_matrix, srgb);
            entries[len] = DropShadowEntry {
                offset_px: [rs.shadow.x * eff_scale, rs.shadow.y * eff_scale],
                sigma_px: rs.shadow.blur.max(0.0) * eff_scale * 0.5,
                color,
            };
            len += 1;
        }

        if len == 0 {
            return None;
        }
        LayerDropShadowDraw::new(layer_instance, box_rect, &entries[..len])
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildLayersDropShadowCoreExt {
    fn maybe_open_drop_shadow_layer(&mut self, i: usize, pinh: &Inh, pcold_buf: Option<&InhCold>, box_rect: [f32; 4], eff_scale: f32, skip_paint: bool, paint_visible_alpha: bool, clip: &mut [f32; 4], fade: &mut [f32; 4], fade_origin: &mut [f32; 4], rounded: &mut Option<([f32; 4], [f32; 4])>, layers: &mut Vec<(usize, usize, usize)>) -> Option<usize>;
    fn open_drop_shadow_layer_cold(&mut self, i: usize, pinh: &Inh, pcold_buf: Option<&InhCold>, box_rect: [f32; 4], eff_scale: f32, clip: &mut [f32; 4], fade: &mut [f32; 4], fade_origin: &mut [f32; 4], rounded: &mut Option<([f32; 4], [f32; 4])>, layers: &mut Vec<(usize, usize, usize)>) -> Option<usize>;
    fn resolve_drop_shadows(&self, i: usize, pcold: &InhCold, layer_instance: u32, box_rect: [f32; 4], eff_scale: f32) -> Option<LayerDropShadowDraw>;
}