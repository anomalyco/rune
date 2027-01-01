//! Outlined cold helpers for `prepare_dissolve` and `open_node_layers`.
//!
//! Keeps rare layer-opening paths (dissolve pre-pass, `El::cache` eligibility & opening, nested
//! rounded-clip layers, cutouts, linear masks, motion-blur layers, overflowing rounded text clip
//! checks, soft-fade isolation, backdrop effects, and isolating/element-shader layers) out of the
//! hot `open_node_layers` frame.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

#[inline]
fn round_layer(
    marker: &mut Instance,
    clip: [f32; 4],
    r: Option<([f32; 4], [f32; 4])>,
    slot: &mut Option<([f32; 4], [f32; 4])>,
) {
    if let Some((_, radii)) = r {
        marker.round_clip_corners(radii);
        if marker.fade[3] != 0 {
            *slot = Some((clip, crate::render::unpack_clip_radii(marker.fade[3])));
        }
    }
}

#[doc(hidden)] pub struct IsolatingLayerArgs<'a> {
    #[doc(hidden)] pub i: usize,
    #[doc(hidden)] pub s: f32,
    #[doc(hidden)] pub now: f64,
    #[doc(hidden)] pub p: &'a rune_motion::Presented,
    #[doc(hidden)] pub pinh: &'a Inh,
    #[doc(hidden)] pub pmod: inh::InhMod,
    #[doc(hidden)] pub pcold_buf: Option<&'a InhCold>,
    #[doc(hidden)] pub r: [f32; 4],
    #[doc(hidden)] pub r_exact: [f32; 4],
    #[doc(hidden)] pub radii: [f32; 4],
    #[doc(hidden)] pub w: f32,
    #[doc(hidden)] pub h: f32,
    #[doc(hidden)] pub sc: f32,
    #[doc(hidden)] pub m: f32,
    #[doc(hidden)] pub base_own: f32,
    #[doc(hidden)] pub base_opacity: f32,
    #[doc(hidden)] pub effective_opacity: f32,
    #[doc(hidden)] pub paint_own: f32,
    #[doc(hidden)] pub loop_value: Option<f32>,
    #[doc(hidden)] pub loop_vis: bool,
    #[doc(hidden)] pub visible: bool,
    #[doc(hidden)] pub dissolve: bool,
    #[doc(hidden)] pub additive_parent: bool,
    #[doc(hidden)] pub is_flight: bool,
    #[doc(hidden)] pub own_turn: Option<crate::render::LayerTransform>,
    #[doc(hidden)] pub node_turn: Option<&'a Turn>,
    #[doc(hidden)] pub scale_motion: ScaleMotion,
    #[doc(hidden)] pub vp: [f32; 4],
    #[doc(hidden)] pub paint_state_hash: u64,
    #[doc(hidden)] pub glyph_count: usize,
    #[doc(hidden)] pub screen_units: crate::el::ScreenScale,
    #[doc(hidden)] pub is_screen_box: bool,
    #[doc(hidden)] pub has_screen_units: bool,
    #[doc(hidden)] pub had_outer_round: bool,
    #[doc(hidden)] pub own_round: Option<([f32; 4], [f32; 4])>,
    #[doc(hidden)] pub hit_clip: [f32; 4],
    #[doc(hidden)] pub rounded_isolate: bool,
    #[doc(hidden)] pub soft_fade_isolate: bool,
    #[doc(hidden)] pub text_fade_isolate: bool,
    #[doc(hidden)] pub shader_isolate: bool,
    #[doc(hidden)] pub blend_mode_isolate: bool,
    #[doc(hidden)] pub own_blend_mode: crate::render::BlendMode,
    #[doc(hidden)] pub own_layer_filter: crate::render::LayerFilter,
    #[doc(hidden)] pub own_layer_mips: bool,
    #[doc(hidden)] pub own_layer_isolated: bool,
    #[doc(hidden)] pub ds_absorbs_opacity: bool,
    #[doc(hidden)] pub open_cache: bool,
}

impl PaintBuildLayersColdCoreExt for RuntimeCore {
    #[cold]
    #[inline(never)]
    fn prepare_dissolve_cold(&mut self) {
        let n_nodes = self.tree.slot_cap();
        self.paint.dissolve_scratch.resize(n_nodes, false);
        let focus_keyboard = self.kbd.focus.keyboard();
        let focus_path = self.kbd.focus.path();
        let mut topo_it = self.paint.layer_paint_order.is_empty().then(|| iter_all_slots(&self.tree));
        let mut index = 0usize;
        while let Some(i) = match &mut topo_it {
            Some(it) => it.next(),
            None => self.paint.layer_paint_order.get(index).map(|&idx| { index += 1; idx as usize }),
        } {
            let n = self.tree.node(i);
            let inherited_group = n.parent().map_or(0.0, |p| self.paint.inh_mod_of(&self.paint.inh_scratch[p]).group);
            let next_group = if n.vis.tracks_hover_paint() || n.vis_flags.hover_group() {
                self.scene_get(n.id, P_HOVER).unwrap_or(0.0).clamp(0.0, 1.0)
            } else {
                inherited_group
            };
            if next_group != 0.0 || self.paint.inh_scratch[i].mod_id != 0 {
                self.paint.update_inh_mod_at(i, |m| m.group = next_group);
            }
            let Some(parent) = n.parent().filter(|&p| self.tree.node(p).vis_flags.blend() == crate::render::Blend::PlusLighter) else {
                continue;
            };
            let Some(p) = self.scene_presented_at(i, n.id) else { continue };
            let mut opacity = p.opacity * n.vis.layer_opacity;
            opacity *= group_factor(&self.scene, focus_keyboard, focus_path, n, group_lit(&self.scene, n, inherited_group));
            if fades(n.looping.as_deref().copied())
                && let Some(track) = self.motion.loop_track(n.id)
            {
                opacity *= track.sample_at(self.scene.store().node_time(n.id), self.clock, self.reduced_motion);
            }
            self.paint.dissolve_scratch[parent] |= opacity > 0.001 && opacity < 1.0;
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn check_node_cache_cold(
        &mut self,
        i: usize,
        s: f32,
        now: f64,
        p_blur: f32,
        pinh_clips: ([f32; 4], [f32; 4]),
        r: [f32; 4],
        w: f32,
        h: f32,
        sc: f32,
        scale_target: Option<f32>,
        m: f32,
        effective_opacity: f32,
        dissolve: bool,
        is_flight: bool,
        has_own_shader: bool,
        has_screen_units: bool,
        own_turn_is_none: bool,
        node_turn: Option<&Turn>,
        vp: [f32; 4],
        clip: [f32; 4],
        active_cache_is_none: bool,
        skip_paint: &mut bool,
    ) -> bool {
        let node_id = self.tree.node(i).id;
        if self.paint.cache_live_scratch[i]
            && let Some(entry) = self.paint.node_caches.get_mut().and_then(|m| m.get_mut(&node_id))
        {
            entry.phase = RasterPhase::Live;
        }
        // A scale changed by view commits may accompany arbitrary content edits. Draw
        // live until it rests instead of trusting a partial content hash or allocating a
        // new raster on each commit. Live-only transforms still composite the old raster.
        let mut committed_scale_moving = false;
        if let Some(entry) = self.paint.node_caches.get_mut().and_then(|m| m.get_mut(&node_id))
            && entry.commit_gen != self.commit.commit_gen()
        {
            if let Some(target) = scale_target {
                entry.phase = RasterPhase::Live;
                entry.scale = ScaleSettle::Still(target * s);
                committed_scale_moving = true;
            } else if !entry.has_screen_units
                && !has_screen_units
                && let Some(frame) = entry.committed_scale(sc * s, now)
            {
                committed_scale_moving = true;
                self.paint.scale_frame = Some(frame);
            }
        }
        if !has_own_shader
            && active_cache_is_none
            && !is_flight
            && !*skip_paint
            && !self.paint.cache_live_scratch[i]
            && !committed_scale_moving
            && own_turn_is_none
            && (node_turn.is_none() || !self.host.renderer_kind.is_cpu())
            && effective_opacity > 0.001
            && w > 0.0
            && h > 0.0
        {
            let eff_scale = sc * s;
            let n = self.tree.node(i);
            let est_bounds = if let Some(entry) = self.paint.node_caches.get().and_then(|m| m.get(&node_id)) {
                let k = eff_scale / entry.raster_scale.max(1e-4);
                let mut eb = [
                    r[0] + entry.rel_bounds[0] * k,
                    r[1] + entry.rel_bounds[1] * k,
                    r[0] + entry.rel_bounds[2] * k,
                    r[1] + entry.rel_bounds[3] * k,
                ];
                if (entry.has_screen_units || has_screen_units) && (eff_scale - entry.raster_scale).abs() > 1e-4 {
                    let px = (1.0 - k).max(0.0) * (entry.rel_bounds[2] - entry.rel_bounds[0]) * 0.5;
                    let py = (1.0 - k).max(0.0) * (entry.rel_bounds[3] - entry.rel_bounds[1]) * 0.5;
                    eb[0] = eb[0].min(r[0] + entry.rel_bounds[0]) - px;
                    eb[1] = eb[1].min(r[1] + entry.rel_bounds[1]) - py;
                    eb[2] = eb[2].max(r[0] + entry.rel_bounds[2]) + px;
                    eb[3] = eb[3].max(r[1] + entry.rel_bounds[3]) + py;
                }
                eb
            } else {
                let sh = self.shadow_bleed_px(n.id, &n.vis.shadows, 3.0, true, eff_scale);
                [r[0] - sh, r[1] - sh, r[2] + sh, r[3] + sh]
            };
            let cache_vis = match node_turn {
                None => clip[2] > clip[0]
                    && clip[3] > clip[1]
                    && est_bounds[2] >= clip[0].max(vp[0]) - m
                    && est_bounds[0] <= clip[2].min(vp[2]) + m
                    && est_bounds[3] >= clip[1].max(vp[1]) - m
                    && est_bounds[1] <= clip[3].min(vp[3]) + m,
                Some(t) => !t.is_singular() && {
                    let lc = intersect(pinh_clips.0, clip);
                    let sb = t.bbox(est_bounds);
                    let oc = t.outer_clip;
                    lc[2] > lc[0]
                        && lc[3] > lc[1]
                        && oc[2] > oc[0]
                        && oc[3] > oc[1]
                        && est_bounds[2] >= lc[0] - m
                        && est_bounds[0] <= lc[2] + m
                        && est_bounds[3] >= lc[1] - m
                        && est_bounds[1] <= lc[3] + m
                        && sb[2] >= oc[0].max(vp[0]) - m
                        && sb[0] <= oc[2].min(vp[2]) + m
                        && sb[3] >= oc[1].max(vp[1]) - m
                        && sb[1] <= oc[3].min(vp[3]) + m
                },
            };
            if !cache_vis {
                *skip_paint = true;
            } else {
                let est_w = (est_bounds[2] - est_bounds[0]).ceil();
                let est_h = (est_bounds[3] - est_bounds[1]).ceil();
                let fits_mono = est_w <= crate::render::MAX_CACHE_DIM as f32 && est_h <= crate::render::MAX_CACHE_DIM as f32;
                let fits_tiled = !fits_mono
                    && !self.host.renderer_kind.is_cpu()
                    && node_turn.is_none()
                    && p_blur == 0.0
                    && !dissolve
                    && crate::render::can_tile_cache_bounds(est_bounds);
                if fits_mono || fits_tiled {
                    return true;
                }
            }
        }
        false
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn open_rounded_clip_layers_cold(
        &mut self,
        i: usize,
        bounds: [f32; 4],
        open_cache: bool,
        skip_paint: bool,
        paint_visible_alpha: bool,
        clip: &mut [f32; 4],
        fade: &mut [f32; 4],
        fade_origin: &mut [f32; 4],
        rounded: &mut Option<([f32; 4], [f32; 4])>,
        own_round: &mut Option<([f32; 4], [f32; 4])>,
        layers: &mut Vec<(usize, usize, usize)>,
    ) {
        if !open_cache
            && let (Some(outer), Some(inner)) = (*rounded, *own_round)
        {
            let cut = intersect(outer.0, inner.0);
            if cut[2] <= cut[0] || cut[3] <= cut[1] {
                *clip = intersect(*clip, cut);
                *rounded = None;
                *own_round = None;
            } else if rounded_contains(outer, inner) {
                *rounded = None;
            } else if self.tree.node(i).vis.alpha_cast == 0
                && self.tree.node(i).vis.border_width() == 0.0
                && !self.motion.has_retreating_shadows(self.tree.node(i).id)
            {
                let mut trimmed_clip = cut;
                let mut trimmed_outer = Some(outer);
                trim_round_mask(&mut trimmed_clip, &mut trimmed_outer, true);
                let inner_covers = match trimmed_outer {
                    Some(t) => rounded_contains(inner, t),
                    None => rounded_contains(inner, (trimmed_clip, [0.0; 4])),
                };
                if inner_covers {
                    *clip = intersect(*clip, trimmed_clip);
                    *rounded = None;
                    *own_round = trimmed_outer;
                }
            }
        }
        if let Some((mask, _)) = rounded.or(*own_round) {
            let cut = intersect(*clip, mask);
            if !(cut[2] > cut[0] && cut[3] > cut[1]) {
                *clip = cut;
                *rounded = None;
                *own_round = None;
            } else if !skip_paint && paint_visible_alpha && cut != mask {
                let mut marker = Instance::begin_layer(bounds, *clip, Default::default());
                marker.fade = crate::render::pack_fade(*fade, *fade_origin, *clip);
                layers.push((i, self.instances.len(), self.surfaces.len()));
                self.instances.push(marker);
                *clip = NO_CLIP;
                *fade = [0.0; 4];
                *fade_origin = NO_CLIP;
            }
        }
        if !skip_paint
            && paint_visible_alpha
            && clip[2] > clip[0]
            && clip[3] > clip[1]
            && rounded.is_some()
            && own_round.is_some()
            && *rounded != *own_round
        {
            let (mask, radii) = rounded.take().unwrap();
            let mut marker = Instance::begin_layer(bounds, mask, Default::default());
            marker.fade = crate::render::pack_fade(*fade, *fade_origin, mask);
            marker.round_clip_corners(radii);
            layers.push((i, self.instances.len(), self.surfaces.len()));
            self.instances.push(marker);
            *clip = NO_CLIP;
            *fade = [0.0; 4];
            *fade_origin = NO_CLIP;
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn open_cutout_layers_cold(
        &mut self,
        i: usize,
        r: [f32; 4],
        w: f32,
        h: f32,
        k: f32,
        clip: &mut [f32; 4],
        fade: &mut [f32; 4],
        fade_origin: &mut [f32; 4],
        rounded: &mut Option<([f32; 4], [f32; 4])>,
        layer_round: &mut Option<([f32; 4], [f32; 4])>,
        layers: &mut Vec<(usize, usize, usize)>,
    ) {
        let n = self.tree.node(i);
        for (idx, &c) in n.vis.cutouts.iter().enumerate() {
            let mut marker = Instance::begin_layer([r[0], r[1], w, h], *clip, Default::default());
            marker.fade = crate::render::pack_fade(*fade, *fade_origin, *clip);
            round_layer(&mut marker, *clip, *rounded, layer_round);
            marker.radii = crate::runtime::motion::props::resolve_cutout_radii(&self.scene, n.id, idx, c, r, k);
            layers.push((i, self.instances.len(), self.surfaces.len()));
            self.instances.push(marker);
            *clip = NO_CLIP;
            *fade = [0.0; 4];
            *fade_origin = NO_CLIP;
            *rounded = None;
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn open_linear_mask_layer_cold(
        &mut self,
        i: usize,
        bounds: [f32; 4],
        clip: &mut [f32; 4],
        fade: &mut [f32; 4],
        fade_origin: &mut [f32; 4],
        rounded: &mut Option<([f32; 4], [f32; 4])>,
        layer_round: &mut Option<([f32; 4], [f32; 4])>,
        layers: &mut Vec<(usize, usize, usize)>,
    ) {
        let Some(mask) = self.tree.node(i).vis.cold.get().and_then(|vc| vc.mask.as_deref()) else {
            return;
        };
        let start_idx = self.instances.len();
        if let Some(alpha) = mask.uniform_alpha() {
            let mut marker = Instance::begin_layer(
                bounds,
                *clip,
                crate::render::LayerSpec { opacity: alpha, ..Default::default() },
            );
            marker.fade = crate::render::pack_fade(*fade, *fade_origin, *clip);
            round_layer(&mut marker, *clip, *rounded, layer_round);
            layers.push((i, start_idx, self.surfaces.len()));
            self.instances.push(marker);
        } else {
            let draw = crate::render::LayerMaskDraw::new(start_idx as u32, bounds, mask.angle, &mask.stops);
            let mut marker = Instance::begin_layer(bounds, *clip, Default::default());
            marker.fade = crate::render::pack_fade(*fade, *fade_origin, *clip);
            round_layer(&mut marker, *clip, *rounded, layer_round);
            marker.params[3] = crate::render::LAYER_MASK_PARAM;
            marker.uv = crate::render::pack_u64_f32(draw.state_hash);
            layers.push((i, start_idx, self.surfaces.len()));
            self.instances.push(marker);
            self.paint.layer_masks.push(draw);
        }
        *clip = NO_CLIP;
        *fade = [0.0; 4];
        *fade_origin = NO_CLIP;
        *rounded = None;
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn open_motion_blur_layer_cold(
        &mut self,
        i: usize,
        bounds: [f32; 4],
        eff_scale: f32,
        clip: &mut [f32; 4],
        fade: &mut [f32; 4],
        fade_origin: &mut [f32; 4],
        rounded: &mut Option<([f32; 4], [f32; 4])>,
        layer_round: &mut Option<([f32; 4], [f32; 4])>,
        layers: &mut Vec<(usize, usize, usize)>,
    ) {
        let start_idx = self.instances.len();
        let draw = self.resolve_node_motion_blur(self.tree.node(i), start_idx as u32, bounds, eff_scale);
        if let Some(draw) = draw {
            let mut marker = Instance::begin_layer(bounds, *clip, Default::default());
            marker.fade = crate::render::pack_fade(*fade, *fade_origin, *clip);
            if let Some((_, radii)) = *rounded {
                marker.round_clip_corners(radii);
            }
            marker.params[3] = crate::render::LAYER_MOTION_BLUR_PARAM;
            marker.uv = crate::render::pack_u64_f32(draw.state_hash);
            layers.push((i, start_idx, self.surfaces.len()));
            self.instances.push(marker);
            self.paint.layer_motion_blurs.push(draw);
            *clip = NO_CLIP;
            *fade = [0.0; 4];
            *fade_origin = NO_CLIP;
            *rounded = None;
            *layer_round = None;
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn check_rounded_text_clip_cold(
        &self,
        i: usize,
        r: [f32; 4],
        r_exact: [f32; 4],
        sc: f32,
        is_flight: bool,
        clip: [f32; 4],
        mask: [f32; 4],
        radii: [f32; 4],
    ) -> (bool, bool) {
        let n = self.tree.node(i);
        let single_line = n.input.as_ref().is_some_and(|inp| inp.single_line);
        let text_clip = (!single_line).then(|| self.text_clip(i, (r, r_exact), sc, clip)).flatten();
        let trunc_clip = (!single_line && text_clip.is_none())
            .then(|| self.truncate_clip(i, (r, r_exact), sc, clip))
            .flatten();
        let clear = if single_line {
            !is_flight && self.single_line_clear_of_rounded(i, (r, r_exact), sc, clip, (mask, radii))
        } else if let Some(tc) = text_clip.map(|(tc, ..)| tc).or(trunc_clip) {
            tc == clip || inside_rounded(self.text_ink_bounds(i, (r, r_exact), sc, tc), mask, radii)
        } else {
            false
        };
        let needs_text_clip = single_line || text_clip.is_some() || trunc_clip.is_some();
        let isolate = (needs_text_clip && !clear) || (n.collapsing() && !n.clips_both_axes());
        (clear, isolate)
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn check_soft_fade_isolate_cold(
        &self,
        i: usize,
        r: [f32; 4],
        r_exact: [f32; 4],
        w: f32,
        h: f32,
        sc: f32,
        pmod_group: f32,
        next: Option<usize>,
        clip: [f32; 4],
        fade: [f32; 4],
        fade_origin: [f32; 4],
    ) -> (bool, bool) {
        let n = self.tree.node(i);
        // Keep soft fades on ancestors of stuck elements inside their own `below_sticky`
        // viewport so sticky fade exemption and `fade_beside_sticky` / `fade_below_header` run
        // instead of wrapping the stuck element in an isolated `marker.fade` layer.
        let defers_to_sticky =
            self.defers_soft_fade_to_sticky_x(i, fade) || self.defers_soft_fade_to_sticky_y(i, fade);
        let soft_fade_isolate = !defers_to_sticky
            && in_fade([r[0], r[1], r[0] + w, r[1] + h], clip, fade, fade_origin)
            && {
                let paints = self.live_own_paints(i, pmod_group)
                    + usize::from(n.vis.shadows.is_empty() && self.motion.has_retreating_shadows(n.id));
                let parent = next.is_some_and(|j| self.tree.node(j).parent() == Some(i));
                paints >= 2 || (paints == 1 && parent)
            };
        let text_fade_isolate = n.text().is_some_and(|t| t.truncate_fade)
            && fade.iter().any(|&f| f < 0.0 || f > crate::render::STOP_FADE_BIAS)
            && self.text_truncate_fade_mixed(i, (r, r_exact), sc, clip, fade, fade_origin);
        (soft_fade_isolate, text_fade_isolate)
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn emit_backdrop_effect_cold(
        &mut self,
        i: usize,
        mut effect: crate::el::effect::EffectSlot,
        mark: u32,
        bounds: [f32; 4],
        radii: [f32; 4],
        clip: [f32; 4],
        fade: [f32; 4],
        fade_origin: [f32; 4],
        rounded: Option<([f32; 4], [f32; 4])>,
        s: f32,
        sc: f32,
        slot_o: f32,
        blur_hole: &mut Option<f32>,
    ) {
        let n = self.tree.node(i);
        let (continuous, slant, id) = (n.vis_flags.continuous_corners(), n.vis.slant, n.id);
        effect.data = paint_slots::resolve_effect_data(&self.scene, id, effect.data);
        let hole = paint_slots::push_backdrop_effect(
            &mut self.instances,
            &mut self.paint.effect_backdrops,
            (effect, mark),
            (bounds, radii, continuous),
            (clip, fade, fade_origin),
            rounded,
            (s, sc, slot_o, slant),
        );
        self.paint.has_compositor_markers = true;
        if blur_hole.is_none() && slant == 0.0 {
            *blur_hole = Some(hole);
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn open_isolating_layer_cold(
        &mut self,
        a: IsolatingLayerArgs<'_>,
        clip: &mut [f32; 4],
        fade: &mut [f32; 4],
        fade_origin: &mut [f32; 4],
        rounded: &mut Option<([f32; 4], [f32; 4])>,
        layer_round: &mut Option<([f32; 4], [f32; 4])>,
        in_cache: &mut bool,
        skip_paint: &mut bool,
        layers: &mut Vec<(usize, usize, usize)>,
        active_cache: &mut Option<ActiveCache>,
    ) {
        let n = self.tree.node(a.i);
        let start_idx = self.instances.len();
        layers.push((a.i, start_idx, self.surfaces.len()));
        let mut marker = Instance::begin_layer(
            [a.r[0], a.r[1], a.w, a.h],
            *clip,
            crate::render::LayerSpec {
                opacity: if a.ds_absorbs_opacity { 1.0 } else { a.paint_own * a.pmod.paint_opacity },
                blend: if a.dissolve { crate::render::Blend::PlusLighter } else { crate::render::Blend::SourceOver },
                blur: a.p.blur * a.sc * a.s,
                clip_radius: 0.0,
                clip_curve: crate::render::ClipCurve::Circular,
            },
        );
        if a.blend_mode_isolate { marker = marker.with_blend_mode(a.own_blend_mode); }
        if a.own_layer_isolated { marker = marker.with_isolated(true); }
        if !a.own_layer_filter.is_linear() || a.own_layer_mips {
            marker = marker.with_layer_filter(a.own_layer_filter).with_layer_mips(a.own_layer_mips);
        }
        let keep_border_round_inside = !a.had_outer_round
            && a.p.blur == 0.0
            && !a.dissolve
            && !a.additive_parent
            && !a.rounded_isolate
            && !a.soft_fade_isolate
            && !a.text_fade_isolate
            && !a.shader_isolate
            && !a.blend_mode_isolate && !a.own_layer_isolated
            && *fade == [0.0; 4]
            && n.vis.border_width() > 0.0
            && a.radii != [0.0; 4]
            && !n.vis.cold.get().is_some_and(|c| c.clip_in_scroll)
            && a.own_round.is_some_and(|(mr, _)| mr == a.r)
            && *rounded == a.own_round;
        marker.fade = crate::render::pack_fade(*fade, *fade_origin, *clip);
        if !keep_border_round_inside {
            round_layer(&mut marker, *clip, *rounded, layer_round);
        }
        if a.p.blur > 0.0 || a.shader_isolate {
            *layer_round = None;
        }
        let node_id = n.id;
        let own_shader = if a.shader_isolate {
            n.vis.cold.get().and_then(|vc| vc.shader.as_ref()).cloned()
        } else {
            None
        };
        let shader_tex_ctx = own_shader
            .as_ref()
            .filter(|sh| sh.has_textures())
            .map(|_| {
                let snaps = !(a.pinh.snap_off() || n.vis_flags.no_pixel_snap());
                let snap_u = if snaps { (1.0 - (a.sc - 1.0).abs() * 32.0).clamp(0.0, 1.0) } else { 0.0 };
                (n.vis.surface_place, n.vis.image_filter, snap_u)
            });
        if let Some(shader) = own_shader.as_ref() {
            crate::runtime::paint::hooks::emit_element_shader_layer(
                self,
                shader,
                crate::runtime::paint::content::shader::ShaderLayerArgs {
                    node_id, start_idx,
                    rect: [a.r[0], a.r[1], a.w, a.h],
                    r_exact: a.r_exact,
                    eff_scale: (a.sc * a.s).max(1e-4),
                    visible: a.visible,
                    now: a.now,
                    tex_ctx: shader_tex_ctx,
                },
                &mut marker,
            );
        }
        let marker_rect = marker.rect;
        self.instances.push(marker);
        self.maybe_open_cycle_layer(paint_keep::cycle::CycleLayerOpen {
            node: a.i,
            layer_start: start_idx,
            rect: marker_rect,
            base_own: a.base_own,
            base_opacity: a.base_opacity,
            pinh_opacity: a.pinh.opacity,
            pinh_paint_opacity: a.pmod.paint_opacity,
            loop_value: a.loop_value,
            visible: a.visible,
            loop_vis: a.loop_vis,
            blocked_layer: a.open_cache
                || *in_cache
                || a.pinh.in_cache()
                || a.pinh.skip_paint()
                || a.pmod.turn != 0
                || a.own_turn.is_some()
                || a.p.blur > 0.0
                || a.dissolve
                || a.additive_parent
                || a.shader_isolate
                || a.blend_mode_isolate || a.own_layer_isolated
                || !a.own_layer_filter.is_linear()
                || a.own_layer_mips
                || a.is_flight
                || a.ds_absorbs_opacity,
        });
        // Clip the completed layer, never its inputs (including off-wall blur taps).
        (*fade, *fade_origin) = ([0.0; 4], NO_CLIP);
        if !keep_border_round_inside {
            (*clip, *rounded) = (NO_CLIP, None);
        }
        if a.open_cache {
            *in_cache = true;
            let eff_scale = a.sc * a.s;
            let paint_hash = {
                use std::hash::Hasher;
                let mut h = rune_motion::Fx::default();
                h.write_u64(a.paint_state_hash);
                h.write_u64(self.paint.cache_paint_scratch[a.i]);
                let pcold = a.pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(a.pinh));
                h.write_u32(a.pmod.group.to_bits());
                h.write_u32(pcold.brightness.to_bits());
                match pcold.color_matrix {
                    Some(cm) => {
                        h.write_u8(1);
                        std::hash::Hash::hash(&cm, &mut h);
                    }
                    None => h.write_u8(0),
                }
                h.write_u32(pcold.pressed.to_bits());
                h.write_u8(
                    u8::from(a.screen_units.non_scaling_strokes)
                        | (u8::from(a.screen_units.screen_text) << 1)
                        | (u8::from(a.is_screen_box) << 2)
                        | (u8::from(a.own_layer_mips) << 3),
                );
                if let Some(c) = pcold.press_to {
                    h.write_u8(1);
                    for ch in [c.r, c.g, c.b, c.a] {
                        h.write_u32(ch.to_bits());
                    }
                } else {
                    h.write_u8(0);
                }
                h.finish()
            };
            let outer_vis = [
                (a.hit_clip[0] - a.m).max(a.vp[0] - a.m).floor(),
                (a.hit_clip[1] - a.m).max(a.vp[1] - a.m).floor(),
                (a.hit_clip[2] + a.m).min(a.vp[2] + a.m).ceil(),
                (a.hit_clip[3] + a.m).min(a.vp[3] + a.m).ceil(),
            ];
            let in_scroll_fade_blur = layers.iter().any(|&(_, idx, _)| {
                self.instances
                    .get(idx)
                    .is_some_and(|inst| inst.params[3] == crate::render::LAYER_SCROLL_FADE_BLUR_PARAM)
            });
            let allow_tiled = !self.host.renderer_kind.is_cpu() && !in_scroll_fade_blur && a.own_layer_filter.is_linear() && !a.own_layer_mips;
            let (scale, pass, frame) = if let Some(entry) = self.paint.node_caches.get().and_then(|m| m.get(&node_id)) {
                let est_edges = [
                    (a.r[0] + entry.rel_bounds[0]).floor(),
                    (a.r[1] + entry.rel_bounds[1]).floor(),
                    (a.r[0] + entry.rel_bounds[2]).ceil(),
                    (a.r[1] + entry.rel_bounds[3]).ceil(),
                ];
                let oversized = (est_edges[2] - est_edges[0]) > crate::render::MAX_CACHE_DIM as f32
                    || (est_edges[3] - est_edges[1]) > crate::render::MAX_CACHE_DIM as f32;
                let is_tiled = oversized || self.text.atlas.resident_cache_tiles.contains_key(&node_id.0);
                let is_resident = self.text.atlas.resident_caches.get(&node_id.0) == Some(&entry.signature)
                    && (!is_tiled
                        || (allow_tiled
                            && crate::render::tiled_cache_resident(
                                &self.text.atlas.resident_cache_tiles,
                                node_id.0,
                                entry.signature,
                                est_edges,
                                outer_vis,
                            )));
                let allow_scale_elide = !is_tiled && !entry.has_screen_units && !a.has_screen_units;
                entry.open(
                    eff_scale,
                    a.s,
                    self.settled,
                    a.now,
                    self.commit.commit_gen(),
                    is_resident,
                    a.scale_motion,
                    allow_scale_elide,
                    paint_hash,
                    || self.paint.cache_check_scratch[a.i],
                    a.glyph_count,
                )
            } else {
                (ScaleSettle::Still(eff_scale), RasterPass::Paint { glyph_start: a.glyph_count }, None)
            };
            if frame.is_some() {
                self.paint.scale_frame = frame;
            }
            if matches!(pass, RasterPass::Elide { .. }) { *skip_paint = true; }
            else { self.paint.cache_pixels.begin(); }
            *active_cache = Some(ActiveCache {
                node_index: a.i,
                node_id,
                instance_start: start_idx,
                origin: [a.r[0], a.r[1]],
                size: [a.w, a.h],
                outer_clip: a.hit_clip,
                outer_vis,
                allow_tiled,
                vp: a.vp,
                outer_turn: a.node_turn.copied(),
                cur_scale: eff_scale,
                scale,
                env_scale: a.s,
                effective_opacity: a.effective_opacity,
                material_start: self.paint.materials.len(),
                #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
                windows_material_start: self.paint.windows_material_draws.len(),
                paint_hash,
                pass,
                has_screen_units: a.has_screen_units,
                atlas_missed: self.text.atlas.missed(),
            });
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildLayersColdCoreExt {
    fn prepare_dissolve_cold(&mut self);
    fn check_node_cache_cold(&mut self, i: usize, s: f32, now: f64, p_blur: f32, pinh_clips: ([f32; 4], [f32; 4]), r: [f32; 4], w: f32, h: f32, sc: f32, scale_target: Option<f32>, m: f32, effective_opacity: f32, dissolve: bool, is_flight: bool, has_own_shader: bool, has_screen_units: bool, own_turn_is_none: bool, node_turn: Option<&Turn>, vp: [f32; 4], clip: [f32; 4], active_cache_is_none: bool, skip_paint: &mut bool) -> bool;
    fn open_rounded_clip_layers_cold(&mut self, i: usize, bounds: [f32; 4], open_cache: bool, skip_paint: bool, paint_visible_alpha: bool, clip: &mut [f32; 4], fade: &mut [f32; 4], fade_origin: &mut [f32; 4], rounded: &mut Option<([f32; 4], [f32; 4])>, own_round: &mut Option<([f32; 4], [f32; 4])>, layers: &mut Vec<(usize, usize, usize)>);
    fn open_cutout_layers_cold(&mut self, i: usize, r: [f32; 4], w: f32, h: f32, k: f32, clip: &mut [f32; 4], fade: &mut [f32; 4], fade_origin: &mut [f32; 4], rounded: &mut Option<([f32; 4], [f32; 4])>, layer_round: &mut Option<([f32; 4], [f32; 4])>, layers: &mut Vec<(usize, usize, usize)>);
    fn open_linear_mask_layer_cold(&mut self, i: usize, bounds: [f32; 4], clip: &mut [f32; 4], fade: &mut [f32; 4], fade_origin: &mut [f32; 4], rounded: &mut Option<([f32; 4], [f32; 4])>, layer_round: &mut Option<([f32; 4], [f32; 4])>, layers: &mut Vec<(usize, usize, usize)>);
    fn open_motion_blur_layer_cold(&mut self, i: usize, bounds: [f32; 4], eff_scale: f32, clip: &mut [f32; 4], fade: &mut [f32; 4], fade_origin: &mut [f32; 4], rounded: &mut Option<([f32; 4], [f32; 4])>, layer_round: &mut Option<([f32; 4], [f32; 4])>, layers: &mut Vec<(usize, usize, usize)>);
    fn check_rounded_text_clip_cold(&self, i: usize, r: [f32; 4], r_exact: [f32; 4], sc: f32, is_flight: bool, clip: [f32; 4], mask: [f32; 4], radii: [f32; 4]) -> (bool, bool);
    fn check_soft_fade_isolate_cold(&self, i: usize, r: [f32; 4], r_exact: [f32; 4], w: f32, h: f32, sc: f32, pmod_group: f32, next: Option<usize>, clip: [f32; 4], fade: [f32; 4], fade_origin: [f32; 4]) -> (bool, bool);
    fn emit_backdrop_effect_cold(&mut self, i: usize, effect: crate::el::effect::EffectSlot, mark: u32, bounds: [f32; 4], radii: [f32; 4], clip: [f32; 4], fade: [f32; 4], fade_origin: [f32; 4], rounded: Option<([f32; 4], [f32; 4])>, s: f32, sc: f32, slot_o: f32, blur_hole: &mut Option<f32>);
    fn open_isolating_layer_cold(&mut self, a: IsolatingLayerArgs<'_>, clip: &mut [f32; 4], fade: &mut [f32; 4], fade_origin: &mut [f32; 4], rounded: &mut Option<([f32; 4], [f32; 4])>, layer_round: &mut Option<([f32; 4], [f32; 4])>, in_cache: &mut bool, skip_paint: &mut bool, layers: &mut Vec<(usize, usize, usize)>, active_cache: &mut Option<ActiveCache>);
}
