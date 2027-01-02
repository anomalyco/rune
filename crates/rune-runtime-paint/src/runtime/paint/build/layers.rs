//! Paint layer scoping: dissolve pre-pass, tree-order check, layer stack closing, raised ancestor
//! reopening, `El::cache` eligibility/opening, rounded clips, backdrop blur, cutouts and isolation.
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

#[doc(hidden)] pub mod cold;
#[doc(hidden)] pub mod drop_shadow;
#[doc(hidden)] pub mod motion_blur;
#[doc(hidden)] pub mod presence_blur;
#[doc(hidden)] pub mod render_effect;
#[doc(hidden)] pub mod scroll_fade_blur;
pub(super) use presence_blur::record_presence_blur_cohort_tree;
#[doc(hidden)] pub use scroll_fade_blur::maybe_isolate_flight_fade_stops;

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct LayerScope {
    #[doc(hidden)] pub o: f32,
    #[doc(hidden)] pub skip_paint: bool,
    #[doc(hidden)] pub in_cache: bool,
    #[doc(hidden)] pub open_cache: bool,
    #[doc(hidden)] pub blur_hole: Option<f32>,
    #[doc(hidden)] pub effect_emitted: bool,
    #[doc(hidden)] pub glyphs_clear: bool,
    #[doc(hidden)] pub hit_clip: [f32; 4],
    #[doc(hidden)] pub hit_fade: [f32; 4],
    #[doc(hidden)] pub hit_origin: [f32; 4],
    #[doc(hidden)] pub primitive_start: usize,
    #[doc(hidden)] pub surface_start: usize,
    #[doc(hidden)] pub own_round: Option<([f32; 4], [f32; 4])>,
    #[doc(hidden)] pub layer_round: Option<([f32; 4], [f32; 4])>,
    /// Clip for this node's own focus ring/outline: ancestor rounded clips apply, but the
    /// element's own `clip_rounded` does not clip its own outline.
    #[doc(hidden)] pub ring_clip: [f32; 4],
}

/// What closing a paint layer writes: the frame's instance, surface and mark streams, the text
/// system a cached layer rasterizes with, and the build loop's open layers and cache.
#[doc(hidden)] pub struct LayerSink<'a> {
    #[doc(hidden)] pub tree: &'a crate::runtime::types::TreeState,
    #[doc(hidden)] pub instances: &'a mut Vec<Instance>,
    #[doc(hidden)] pub surfaces: &'a mut [crate::render::PaintSurfaceDraw],
    #[doc(hidden)] pub marks: &'a mut Vec<u32>,
    #[doc(hidden)] pub track_marks: bool,
    #[doc(hidden)] pub text: &'a mut TextSystem,
    #[doc(hidden)] pub images: &'a mut crate::pixels::ImageAtlas,
    #[doc(hidden)] pub commit_gen: u64,
    #[doc(hidden)] pub layers: &'a mut Vec<(usize, usize, usize)>,
    #[doc(hidden)] pub active_cache: &'a mut Option<ActiveCache>,
    #[doc(hidden)] pub glyph_count: &'a mut usize,
}

/// Outer/inner split deferred from `p.mask` or `row_mask` until `open_node_layers` emits any
/// `backdrop_blur` ahead of the isolating layer.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct MixedMaskFade {
    #[doc(hidden)] pub outer_clip: [f32; 4],
    #[doc(hidden)] pub outer_fade: [f32; 4],
    #[doc(hidden)] pub outer_origin: [f32; 4],
    #[doc(hidden)] pub inner_clip: [f32; 4],
    #[doc(hidden)] pub inner_fade: [f32; 4],
    #[doc(hidden)] pub inner_origin: [f32; 4],
}

/// Everything `RuntimeCore::open_node_layers` reads and updates when opening one node's paint
/// scopes: its pose, opacity, cache/clip state and the build loop's open layers and active cache.
#[doc(hidden)] pub struct NodeLayers<'a> {
    #[doc(hidden)] pub i: usize,
    #[doc(hidden)] pub s: f32,
    #[doc(hidden)] pub now: f64,
    #[doc(hidden)] pub p: &'a rune_motion::Presented,
    #[doc(hidden)] pub pinh: &'a Inh,
    #[doc(hidden)] pub pinh_clips: ([f32; 4], [f32; 4]),
    #[doc(hidden)] pub pcold_buf: Option<&'a InhCold>,
    #[doc(hidden)] pub r: [f32; 4],
    #[doc(hidden)] pub r_exact: [f32; 4],
    #[doc(hidden)] pub radii: [f32; 4],
    #[doc(hidden)] pub w: f32,
    #[doc(hidden)] pub h: f32,
    #[doc(hidden)] pub sc: f32,
    #[doc(hidden)] pub scale_target: Option<f32>,
    #[doc(hidden)] pub m: f32,
    #[doc(hidden)] pub base_own: f32,
    #[doc(hidden)] pub base_opacity: f32,
    #[doc(hidden)] pub effective_opacity: f32,
    #[doc(hidden)] pub paint_own: f32,
    #[doc(hidden)] pub loop_value: Option<f32>,
    #[doc(hidden)] pub loop_vis: bool,
    #[doc(hidden)] pub hairline_alpha: f32,
    #[doc(hidden)] pub mark: u32,
    #[doc(hidden)] pub visible: bool,
    #[doc(hidden)] pub dissolve: bool,
    #[doc(hidden)] pub additive_parent: bool,
    #[doc(hidden)] pub is_flight: bool,
    #[doc(hidden)] pub allow_cache: bool,
    #[doc(hidden)] pub own_turn: Option<crate::render::LayerTransform>,
    #[doc(hidden)] pub gpu_presence_k: Option<f32>,
    #[doc(hidden)] pub turned_layer_idx: Option<usize>,
    #[doc(hidden)] pub node_turn: Option<&'a Turn>,
    #[doc(hidden)] pub next: Option<usize>,
    #[doc(hidden)] pub scale_motion: ScaleMotion,
    #[doc(hidden)] pub vp: [f32; 4],
    #[doc(hidden)] pub paint_state_hash: u64,
    #[doc(hidden)] pub glyph_count: usize,
    #[doc(hidden)] pub clip: &'a mut [f32; 4],
    #[doc(hidden)] pub fade: &'a mut [f32; 4],
    #[doc(hidden)] pub fade_origin: &'a mut [f32; 4],
    #[doc(hidden)] pub rounded: &'a mut Option<([f32; 4], [f32; 4])>,
    #[doc(hidden)] pub isolate: &'a mut bool,
    #[doc(hidden)] pub mixed_mask_fade: Option<&'a MixedMaskFade>,
    #[doc(hidden)] pub layers: &'a mut Vec<(usize, usize, usize)>,
    #[doc(hidden)] pub active_cache: &'a mut Option<ActiveCache>,
}

use crate::runtime::paint::content::clip::{rounded_contains, trim_round_mask};

impl PaintStateBuildLayersExt for paint_state::PaintState {
    // Phases of `build`'s single paint loop; keep them inlined into it.
    #[inline(always)]
    fn needs_tree_order(&self) -> bool {
        // Non-empty only when paint order differs from storage order `0..n` (exiting nodes
        // placed in their subtree/sibling slot, sticky/paint_order siblings, raised/flying or
        // lifted-anchor passes). Steady-state trees keep `layer_paint_order` empty.
        !self.layer_paint_order.is_empty()
    }

    #[inline]
    fn close_all_layers(&mut self, sink: &mut LayerSink<'_>) {
        while let Some((owner, start, surface_start)) = sink.layers.pop() {
            self.close_one_layer(sink, owner, start, surface_start);
        }
    }

    #[inline(always)]
    fn close_layers_to_parent(&mut self, sink: &mut LayerSink<'_>, node_parent: Option<usize>) {
        while let Some(&(ancestor, start, surface_start)) = sink.layers.last() {
            if node_parent.is_some_and(|p| sink.tree.contains_descendant(ancestor, p)) { break; }
            self.close_one_layer(sink, ancestor, start, surface_start);
            sink.layers.pop();
        }
    }

    /// Ends the layer opened at instance `start`: rasterized into its `El::cache` when it is the
    /// open cache's, else closed in the stream.
    #[inline(always)]
    fn close_one_layer(&mut self, sink: &mut LayerSink<'_>, owner: usize, start: usize, surface_start: usize) {
        if sink.active_cache.is_some_and(|ac| ac.instance_start == start) {
            let before = sink.instances.len();
            let ac = sink.active_cache.take().unwrap();
            self.close_cached_layer(
                sink.tree, sink.instances, sink.surfaces, sink.marks, sink.track_marks, sink.text,
                sink.images, sink.commit_gen, ac, start, surface_start, sink.glyph_count,
            );
            if sink.instances.len() != before + 1 {
                if let Some(k) = self.keep.get_mut() { k.invalidate_clean_inst_spans_from(start); }
            }
        } else if self.end_paint_layer(sink.tree, sink.instances, sink.surfaces, sink.marks, start, surface_start) {
            if let Some(k) = self.keep.get_mut() { k.invalidate_clean_inst_spans_from(start); }
        } else if self.spatial.has_open() {
            #[cfg(debug_assertions)]
            {
                let n = sink.tree.node(owner);
                let reason = spatial::spill_warn::describe_layer_spill(n);
                self.spatial.mark_active_spilled_for(n.id, reason);
            }
            #[cfg(not(debug_assertions))]
            {
                let _ = owner;
                self.spatial.mark_active_spilled();
            }
            #[cfg(any(feature = "retained-paint", test, feature = "test-helpers"))]
            if self.spatial.needs_retry { self.keep.or_insert().recording = false; }
        }
    }

}

/// Maximum direct leaf primitives `render::end_layer` folds inline when pairwise disjoint.
const MAX_SPATIAL_FOLD_PRIMITIVES: usize = 8;

/// Returns `true` when every currently open paint layer is a plain `SourceOver` opacity or
/// hard-clip scope that `render::end_layer` can still fold away on close (empty, single primitive,
/// or up to 8 pairwise-disjoint non-LCD leaf primitives).
///
/// Deferring the spatial spill until close keeps scroll chunks alive for translucent wrappers whose
/// layer disappears; if a layer does not fold on close, `close_one_layer` / `keep_close` spills the
/// enclosing spatial scope and retries the frame on the flat (`sid = 0`) path.
#[inline]
pub(super) fn open_layers_spatial_foldable(
    spatial: &spatial::SpatialTree,
    instances: &[Instance],
    layers: &[(usize, usize, usize)],
    surfaces_len: usize,
) -> bool {
    if layers.is_empty() || spatial.needs_retry || !spatial.has_open() {
        return false;
    }
    let snap_all = spatial.active_stack.iter().all(|&(_, sid)| {
        spatial.entries.get(usize::from(sid)).is_some_and(|e| e.snap_int == [true, true])
    });
    let len = instances.len();
    let depth = layers.len();
    for (idx, &(_, start, surface_start)) in layers.iter().enumerate() {
        if surfaces_len != surface_start {
            return false;
        }
        let Some(scope) = instances.get(start) else {
            return false;
        };
        if scope.kind() != Some(crate::render::Kind::Layer)
            || scope.params[0] != 0.0
            || scope.params[2] != 0.0
            || scope.params[3] != 0.0
            || scope.border[1] != 0.0
            || scope.radii != [0.0; 4]
            || scope.fade != [0; 4]
            || (scope.clip != NO_CLIP && !(snap_all && scope.clip.iter().all(|v| v.is_finite())))
        {
            return false;
        }
        // Inner open markers sit inside `start + 1..len` and disappear if they fold.
        let inner_markers = depth - 1 - idx;
        if len.saturating_sub(start + 1) > MAX_SPATIAL_FOLD_PRIMITIVES + inner_markers {
            return false;
        }
    }
    true
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintStateBuildLayersExt {
    fn needs_tree_order(&self) -> bool;
    fn close_all_layers(&mut self, sink: &mut LayerSink<'_>);
    fn close_layers_to_parent(&mut self, sink: &mut LayerSink<'_>, node_parent: Option<usize>);
    fn close_one_layer(&mut self, sink: &mut LayerSink<'_>, owner: usize, start: usize, surface_start: usize);
}

impl PaintBuildLayersCoreExt for RuntimeCore {
    #[inline]
    fn clamp_to_scroll_viewport(&self, node_idx: usize, mask: [f32; 4], snap_disabled: bool, s: f32) -> [f32; 4] {
        if !self.tree.node(node_idx).vis.cold.get().is_some_and(|c| c.clip_in_scroll) {
            return mask;
        }
        self.clamp_to_scroll_viewport_cold(node_idx, mask, snap_disabled, s)
    }

    #[inline]
    fn prepare_dissolve(&mut self) {
        self.paint.dissolve_scratch.clear();
        if !self.tree.has_dissolve {
            return;
        }
        self.prepare_dissolve_cold();
    }

    /// Closes every open paint layer (`to_parent: None`), or those outside node parent
    /// `Some(p)`'s ancestors.
    #[inline]
    fn close_layers(
        &mut self,
        to_parent: Option<Option<usize>>,
        layers: &mut Vec<(usize, usize, usize)>,
        active_cache: &mut Option<ActiveCache>,
        glyph_count: &mut usize,
    ) {
        if layers.is_empty()
            && !self.paint.is_snapshot()
            && self.paint.open_sfb_exempt.is_empty()
        {
            return;
        }
        self.close_layers_slow(to_parent, layers, active_cache, glyph_count);
    }

    fn open_node_layers(&mut self, node: NodeLayers<'_>) -> LayerScope {
        if self.paint.is_snapshot() { return self.snapshot_open_node_layers(node); }
        let NodeLayers {
            i, s, now, p, pinh, pinh_clips, pcold_buf, r, r_exact, radii, w, h, sc, scale_target, m,
            base_own, base_opacity, effective_opacity, paint_own, loop_value, loop_vis, hairline_alpha, mark, visible, dissolve,
            additive_parent, is_flight, allow_cache, own_turn, gpu_presence_k, turned_layer_idx, node_turn, next, scale_motion, vp,
            paint_state_hash, glyph_count, clip, fade, fade_origin, rounded, isolate,
            mixed_mask_fade, layers, active_cache,
        } = node;
        let n = self.tree.node(i);
        let mut skip_paint = pinh.skip_paint();
        let mut in_cache = pinh.in_cache();
        let wants_cache = allow_cache && n.vis_flags.cache();
        if effective_opacity <= 0.001
            && !in_cache
            && !wants_cache
            && !is_flight
            && active_cache.is_none()
            && !(rounded.is_some() && !visible && self.paint.spatial.has_open())
            && n.vis.cold.get().is_none_or(|vc| {
                vc.clip_radius.is_none() && !vc.has_surface() && vc.rare.get().and_then(|r| r.extra.get()).is_none_or(|e| e.clip_corners.is_none())
            })
        {
            let o = (paint_own * self.paint.inh_mod_of(pinh).paint_opacity).clamp(0.0, 1.0);
            if o <= 0.001 {
                // Invisible nodes outside cache capture cannot emit layers, blurs, or primitives.
                // Keep `skip_paint` inherited from `pinh` (`false` outside skipped caches) so
                // `finish_node_paint`'s `keep_painted` gate and `Inh::flags` preserve `PaintKeep`,
                // `PaintBank`, and `ScrollSlot` reuse on enclosing hover rows.
                let hit_clip = intersect(pinh_clips.0, *clip);
                if let Some((mask, _)) = *rounded {
                    *clip = intersect(*clip, mask);
                    let clip_non_empty = clip[2] > clip[0] && clip[3] > clip[1];
                    if !clip_non_empty {
                        *rounded = None;
                    }
                }
                let (mut hit_fade, mut hit_origin) = {
                    let pc = pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh));
                    (pc.fade, pc.fade_origin)
                };
                inherit_fade(&mut hit_fade, &mut hit_origin, hit_clip, *fade_origin, *fade);
                *isolate = false;
                let ring_clip = if let Some((mask, _)) = *rounded { intersect(*clip, mask) } else { *clip };
                return LayerScope {
                    o,
                    skip_paint,
                    in_cache,
                    open_cache: false,
                    blur_hole: None,
                    effect_emitted: false,
                    glyphs_clear: false,
                    hit_clip,
                    hit_fade,
                    hit_origin,
                    primitive_start: self.instances.len(),
                    surface_start: self.surfaces.len(),
                    own_round: None,
                    layer_round: None,
                    ring_clip,
                };
            }
        }
        let screen_units = n.vis.resolve_screen_units(pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh)).screen_units);
        let is_screen_box = n.vis.screen_box();
        let has_screen_units = screen_units.any() || is_screen_box;
        if let Some(ac) = active_cache.as_mut() {
            ac.has_screen_units |= has_screen_units;
        }
        let has_own_shader = n.vis.cold.rare_extra_get().is_some_and(|e| e.shader.is_some());
        if wants_cache && self.paint.spatial.has_open() {
            #[cfg(debug_assertions)]
            {
                let id = self.tree.node(i).id;
                self.paint.spatial.mark_active_spilled_for(id, "`El::cache`");
            }
            self.spill_active_spatial();
        }
        let mut open_cache = if wants_cache && !self.paint.spatial.needs_retry {
            self.check_node_cache_cold(
                i, s, now, p.blur, pinh_clips, r, w, h, sc, scale_target, m, effective_opacity,
                dissolve, is_flight, has_own_shader, has_screen_units, own_turn.is_none(),
                node_turn, vp, *clip, active_cache.is_none(), &mut skip_paint,
            )
        } else {
            false
        };
        let n = self.tree.node(i);
        // A negative clip radius rounds with continuous corners (`render::corner_extent`).
        let mask_r = self.clamp_to_scroll_viewport(i, r, pinh.snap_off() || n.vis_flags.no_pixel_snap(), s);
        let (mw, mh) = ((mask_r[2] - mask_r[0]).max(0.0), (mask_r[3] - mask_r[1]).max(0.0));
        let vc = n.vis.cold.get();
        let vre = vc.and_then(|c| c.rare.get()).and_then(|r| r.extra.get());
        let mut own_round = vre.and_then(|e| e.clip_corners).or_else(|| {
            vc.and_then(|c| c.clip_radius).map(|radius| {
                if n.vis.radii() != [0.0; 4] {
                    p.radius.0
                } else {
                    [radius; 4]
                }
            })
        }).map(|radii| {
            let half = mw.min(mh) * 0.5;
            let radii = radii.map(|radius| {
                let r = (radius.max(0.0) * sc * s).min(half);
                if n.vis_flags.continuous_corners() && r > 0.0 { -r } else { r }
            });
            (mask_r, radii)
        });
        let own_round_raw = own_round;
        let mut hit_clip = intersect(pinh_clips.0, *clip);
        if let Some((rect, _)) = own_round { hit_clip = intersect(hit_clip, rect); }
        let (mut hit_fade, mut hit_origin) = { let pc = pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh)); (pc.fade, pc.fade_origin) };
        inherit_fade(&mut hit_fade, &mut hit_origin, hit_clip, *fade_origin, *fade);
        // Strip or trim rounded masks whose corners are cleared by the rectangular clip.
        trim_round_mask(clip, rounded, true);
        if !open_cache && trim_round_mask(clip, &mut own_round, false) {
            // `own_round` simplified to a plain rectangle; re-check the ancestor mask against it.
            trim_round_mask(clip, rounded, true);
        }
        // A backdrop blur samples what is drawn before it, so it goes ahead of any layer this
        // element opens (a fade still blurs the window) and of its shadows, which skip it.
        // Under Reduce Transparency, skip the blur record so the element draws only its fill.
        let pmod = *self.paint.inh_mod_of(pinh);
        let mut blur_hole = vre.filter(|e| {
            e.backdrop_blur > 0.0 && self.host.backdrop_blur_allowed()
                && !skip_paint && visible && clip[2] > clip[0] && clip[3] > clip[1]
                && effective_opacity > 0.001 && paint_own * pmod.paint_opacity * e.paint_alpha > 0.001
        }).map(|e| paint_slots::push_backdrop_blur(
            &mut self.instances, &mut self.paint.backdrop_filters, e.backdrop_blur,
            e.backdrop_color_matrix.as_deref().copied(), ([r[0], r[1], w, h], radii, n.vis_flags.continuous_corners()),
            (*clip, *fade, *fade_origin), *rounded, sc * s, (paint_own * pmod.paint_opacity * e.paint_alpha).clamp(0.0, 1.0),
        ));
        let paint_visible_alpha = (paint_own * pmod.paint_opacity) > 0.001;
        if mixed_mask_fade.is_some() || is_flight {
            let frame_stops = if is_flight { self.fade_stops() } else { [0.0; 2] };
            scroll_fade_blur::isolate_mixed_and_flight_fade(
                i, n.id, is_flight, skip_paint, paint_visible_alpha, self.paint.is_snapshot(),
                self.motion.flight_clips(), frame_stops, [r[0], r[1], w, h], mixed_mask_fade,
                (clip, fade, fade_origin), &mut self.instances, layers, self.surfaces.len(),
            );
        }
        if rounded.is_some() || own_round.is_some() {
            // Under `SpatialNode`, `clip == NO_CLIP` in content-local space, so `intersect(clip, mask)`
            // stays non-empty offscreen. Drop `rounded` (keeping the rectangular `cut`) when strictly
            // disjoint from the active bounded `cull_local_rect` so descendants inherit `rounded = None`.
            if !visible && self.paint.spatial.has_open()
                && !in_cache && !open_cache
                && node_turn.is_none() && own_turn.is_none() && pmod.turn == 0
                && !is_flight && layers.is_empty() && (sc - 1.0).abs() <= 1e-5
                && let Some(cull) = self.paint.spatial.active_cull_local_rect()
            {
                let n = self.tree.node(i);
                if n.above.is_none() && !n.vis_flags.raise()
                    && n.vis.cold.get().is_none_or(|vc| {
                        !vc.clip_in_scroll && !vc.has_surface() && vc.rare.get().is_none_or(|vr| {
                            vr.alpha_cast == 0 && vr.extra.get().is_none_or(|ve| {
                                ve.backdrop_blur <= 0.0 && ve.effect.is_none() && ve.cutouts.is_empty()
                                    && ve.mask.is_none() && ve.motion_blur.is_none() && ve.render_effect.is_none()
                            })
                        })
                    })
                    && !self.motion.has_retreating_shadows(n.id)
                {
                    let mut cut = *clip;
                    if let Some((mask, _)) = *rounded { cut = intersect(cut, mask); }
                    if let Some((mask, _)) = own_round { cut = intersect(cut, mask); }
                    if spatial::rect_disjoint_from_cull(cut, cull, m.max(2.0)) {
                        *clip = cut;
                        *rounded = None;
                        own_round = None;
                    }
                }
            }
            if rounded.is_some() || own_round.is_some() {
                self.open_rounded_clip_layers_cold(
                    i, [r[0], r[1], w, h], open_cache, skip_paint, paint_visible_alpha,
                    clip, fade, fade_origin, rounded, &mut own_round, layers,
                );
            }
        }
        let _render_effect_layer_idx = self.maybe_open_render_effect_layer(i, [r[0], r[1], w, h], sc * s, skip_paint, paint_visible_alpha, clip, fade, fade_origin, rounded, layers);
        let drop_shadow_layer_idx = self.maybe_open_drop_shadow_layer(i, pinh, pcold_buf, [r[0], r[1], w, h], sc * s, skip_paint, paint_visible_alpha, clip, fade, fade_origin, rounded, layers);
        let n = self.tree.node(i);
        let had_outer_round = rounded.is_some();
        let mut ring_clip = *clip;
        if let Some((mask, _)) = *rounded { ring_clip = intersect(ring_clip, mask); }
        if let Some(mask) = own_round { *rounded = Some(mask); }
        if let Some((mask, _)) = *rounded { *clip = intersect(*clip, mask); }
        let clip_non_empty = clip[2] > clip[0] && clip[3] > clip[1];
        let mut layer_round = None;
        if !skip_paint && paint_visible_alpha && clip_non_empty && n.vis.cold.rare_extra_get().is_some_and(|e| !e.cutouts.is_empty()) {
            self.open_cutout_layers_cold(i, r, w, h, sc * s, clip, fade, fade_origin, rounded, &mut layer_round, layers);
        }
        if !skip_paint && paint_visible_alpha && clip_non_empty && w > 0.0 && h > 0.0
            && self.tree.node(i).vis.cold.rare_extra_get().is_some_and(|e| e.mask.is_some())
        {
            self.open_linear_mask_layer_cold(i, [r[0], r[1], w, h], clip, fade, fade_origin, rounded, &mut layer_round, layers);
        }
        if !skip_paint && paint_visible_alpha && clip_non_empty && w > 0.0 && h > 0.0
            && !self.reduced_motion
            && (self.tree.node(i).vis.cold.rare_extra_get().is_some_and(|e| e.motion_blur.is_some())
                || self.tree.node(i).cold.get().is_some_and(|c| !c.live.is_empty()))
        {
            self.open_motion_blur_layer_cold(i, [r[0], r[1], w, h], sc * s, clip, fade, fade_origin, rounded, &mut layer_round, layers);
        }
        let (glyphs_clear, rounded_isolate) = if let Some((mask, radii)) = *rounded {
            self.check_rounded_text_clip_cold(i, r, r_exact, sc, is_flight, *clip, mask, radii)
        } else {
            (false, false)
        };
        let n = self.tree.node(i);
        let (own_blend_mode, own_layer_isolated, iso_layer_filter, iso_layer_mips) = match n.vis.cold.rare_extra_get() {
            Some(e) if turned_layer_idx.is_none() => (e.blend_mode, e.layer_isolated, e.layer_filter, e.layer_mips),
            Some(e) => (e.blend_mode, e.layer_isolated, crate::render::LayerFilter::Linear, false),
            None => (crate::render::BlendMode::Normal, false, crate::render::LayerFilter::Linear, false),
        };
        let outer_node_layer = (!skip_paint && paint_visible_alpha && (!own_blend_mode.is_normal() || own_layer_isolated))
            .then(|| layers.iter().find(|&&(ni, _, _)| ni == i).map(|&(_, idx, _)| idx))
            .flatten();
        if let Some(outer_idx) = outer_node_layer {
            if !own_blend_mode.is_normal() {
                self.instances[outer_idx] = self.instances[outer_idx].with_blend_mode(own_blend_mode);
            }
            if own_layer_isolated {
                self.instances[outer_idx] = self.instances[outer_idx].with_isolated(true);
            }
        }
        let blend_mode_isolate = !own_blend_mode.is_normal() && outer_node_layer.is_none();
        let explicit_isolate = own_layer_isolated && outer_node_layer.is_none();
        let shader_isolate = has_own_shader && effective_opacity > 0.001 && w > 0.0 && h > 0.0;
        *isolate |= open_cache || rounded_isolate || shader_isolate || blend_mode_isolate || explicit_isolate;
        let (soft_fade_isolate, text_fade_isolate) = if visible && effective_opacity > 0.001 {
            if spatial::has_nonzero_fade(*fade) {
                self.check_soft_fade_isolate_cold(i, r, r_exact, w, h, sc, pmod.group, next, *clip, *fade, *fade_origin)
            } else if !self.paint.spatial.needs_retry && self.paint.spatial.has_open() {
                let cur_sid = self.paint.spatial.cur_sid();
                if self.paint.spatial.has_soft_fade(cur_sid)
                    && let Some((off, sp_clip, sp_fade, sp_origin)) = self.paint.spatial.active_fade_window(cur_sid)
                {
                    let wr = [r[0] + off[0], r[1] + off[1], r[2] + off[0], r[3] + off[1]];
                    let wr_exact = [r_exact[0] + off[0], r_exact[1] + off[1], r_exact[2] + off[0], r_exact[3] + off[1]];
                    let wclip = intersect(sp_clip, spatial::translate_clip(*clip, off));
                    let (sf, tf) = self.check_soft_fade_isolate_cold(
                        i, wr, wr_exact, w, h, sc, pmod.group, next, wclip, sp_fade, sp_origin,
                    );
                    if sf || tf {
                        #[cfg(debug_assertions)]
                        {
                            let id = self.tree.node(i).id;
                            self.paint.spatial.mark_active_spilled_for(id, "a soft-edge fade layer");
                        }
                        self.spill_active_spatial();
                    }
                }
                (false, false)
            } else {
                (false, false)
            }
        } else {
            (false, false)
        };
        *isolate |= soft_fade_isolate || text_fade_isolate;
        let own_layer_is_non_opacity = p.blur > 0.0 || dissolve || additive_parent || open_cache || rounded_isolate || soft_fade_isolate || text_fade_isolate || shader_isolate || blend_mode_isolate || explicit_isolate;
        let mut effect_emitted = false;
        let n = self.tree.node(i);
        if !own_layer_is_non_opacity
            && let Some(ve) = n.vis.cold.rare_extra_get()
            && let Some(effect) = ve.effect
            && effect.backdrop
            && effect.applies_opacity
        {
            effect_emitted = true;
            let slot_o = (paint_own * pmod.paint_opacity * ve.paint_alpha * hairline_alpha).clamp(0.0, 1.0);
            if !skip_paint && visible && clip_non_empty && effective_opacity > 0.001 && slot_o > 0.001 {
                self.emit_backdrop_effect_cold(i, effect, mark, [r[0], r[1], w, h], radii, *clip, *fade, *fade_origin, *rounded, s, sc, slot_o, &mut blur_hole);
            }
        }
        if !paint_visible_alpha || !clip_non_empty { *isolate = false; open_cache = false; }
        let mut o = if *isolate { 1.0 } else { (paint_own * pmod.paint_opacity).clamp(0.0, 1.0) };
        let non_opacity_except_blur = dissolve || additive_parent || open_cache || rounded_isolate || soft_fade_isolate || text_fade_isolate || shader_isolate || blend_mode_isolate || explicit_isolate;
        let folded_turn = presence_blur::try_fold_turn_layer(
            &mut self.instances, layers, i, skip_paint, *isolate, gpu_presence_k, p.blur, p.blur * sc * s,
            paint_own * pmod.paint_opacity, non_opacity_except_blur, effect_emitted, blur_hole,
            rounded.is_some(), *fade != [0.0; 4], turned_layer_idx,
        );
        let ds_absorbs_opacity = !folded_turn && !skip_paint && paint_visible_alpha && clip_non_empty
            && !effect_emitted && drop_shadow_layer_idx.is_some();
        if ds_absorbs_opacity && let Some(ds_idx) = drop_shadow_layer_idx {
            self.instances[ds_idx].fill[3] = (paint_own * pmod.paint_opacity).clamp(0.0, 1.0);
            *isolate = true;
            o = 1.0;
        }
        if folded_turn && gpu_presence_k.is_some() && p.blur == 0.0 && layers.len() == 1
            && (p.flags & rune_motion::flags::ANIMATED) != 0
            && let Some(t_idx) = turned_layer_idx
        {
            presence_blur::maybe_record_motion_layer(self, i, t_idx, p, (paint_own * pmod.paint_opacity).clamp(0.0, 1.0), r, true, own_turn);
        }
        if !folded_turn && !skip_paint && if ds_absorbs_opacity { p.blur > 0.0 || non_opacity_except_blur } else { *isolate } {
            let iso_start = self.instances.len();
            self.open_isolating_layer_cold(
                cold::IsolatingLayerArgs {
                    i, s, now, p, pinh, pmod, pcold_buf, r, r_exact, radii, w, h, sc, m,
                    base_own, base_opacity, effective_opacity, paint_own, loop_value, loop_vis,
                    visible, dissolve, additive_parent, is_flight, own_turn, node_turn, scale_motion,
                    vp, paint_state_hash, glyph_count, screen_units, is_screen_box, has_screen_units,
                    had_outer_round, own_round, hit_clip, rounded_isolate, soft_fade_isolate,
                    text_fade_isolate, shader_isolate, blend_mode_isolate, own_blend_mode,
                    own_layer_filter: iso_layer_filter, own_layer_mips: iso_layer_mips,
                    own_layer_isolated: explicit_isolate,
                    ds_absorbs_opacity, open_cache,
                },
                clip, fade, fade_origin, rounded, &mut layer_round, &mut in_cache, &mut skip_paint,
                layers, active_cache,
            );
            if layers.len() == 1 && (p.flags & rune_motion::flags::ANIMATED) != 0
                && !open_cache && !in_cache && !dissolve && !additive_parent
                && !shader_isolate && !blend_mode_isolate && !ds_absorbs_opacity
                && p.blur == 0.0 && own_turn.is_none() && node_turn.is_none()
            {
                presence_blur::maybe_record_motion_layer(self, i, iso_start, p, (paint_own * pmod.paint_opacity).clamp(0.0, 1.0), r, false, None);
            }
        } else if !folded_turn && !skip_paint && (!iso_layer_filter.is_linear() || iso_layer_mips)
            && let Some(outer_idx) = layers.iter().find(|&&(ni, _, _)| ni == i).map(|&(_, idx, _)| idx)
        {
            self.instances[outer_idx] = self.instances[outer_idx].with_layer_filter(iso_layer_filter).with_layer_mips(iso_layer_mips);
        }
        let primitive_start = self.instances.len();
        let surface_start = self.surfaces.len();
        // Include native surface geometry, which lives beside the primitive stream.
        if !skip_paint && self.tree.node(i).vis.cold.get().is_some_and(|c| c.has_surface()) {
            if let Some(&(_, at, _)) = layers.first() && let Some(k) = self.paint.keep.get_mut() { k.invalidate_clean_inst_spans_from(at); }
            for &(_, at, _) in layers.iter() {
                let b = &mut self.instances[at].rect;
                let hi = [(b[0] + b[2]).max(r[2].min(clip[2])), (b[1] + b[3]).max(r[3].min(clip[3]))];
                b[0] = b[0].min(r[0].max(clip[0])); b[1] = b[1].min(r[1].max(clip[1]));
                b[2] = hi[0] - b[0]; b[3] = hi[1] - b[1];
            }
        }
        LayerScope {
            o,
            skip_paint,
            in_cache,
            open_cache,
            blur_hole,
            effect_emitted,
            glyphs_clear,
            hit_clip,
            hit_fade,
            hit_origin,
            primitive_start,
            surface_start,
            own_round: own_round.or_else(|| own_round_raw.map(|(mr, _)| (mr, [0.0; 4]))),
            layer_round,
            ring_clip,
        }
    }

}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildLayersCoreExt {
    fn clamp_to_scroll_viewport(&self, node_idx: usize, mask: [f32; 4], snap_disabled: bool, s: f32) -> [f32; 4];
    fn prepare_dissolve(&mut self);
    fn close_layers(&mut self, to_parent: Option<Option<usize>>, layers: &mut Vec<(usize, usize, usize)>, active_cache: &mut Option<ActiveCache>, glyph_count: &mut usize);
    fn open_node_layers(&mut self, node: NodeLayers<'_>) -> LayerScope;
}
