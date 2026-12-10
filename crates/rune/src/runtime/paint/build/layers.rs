//! Paint layer scoping: dissolve pre-pass, tree-order check, layer stack closing, raised ancestor
//! reopening, `El::cache` eligibility/opening, rounded clips, backdrop blur, cutouts and isolation.
use super::*;

mod motion_blur;
mod scroll_fade_blur;

#[derive(Clone, Copy)]
pub(super) struct LayerScope {
    pub(super) o: f32,
    pub(super) skip_paint: bool,
    pub(super) in_cache: bool,
    pub(super) open_cache: bool,
    pub(super) blur_hole: Option<f32>,
    pub(super) effect_emitted: bool,
    pub(super) glyphs_clear: bool,
    pub(super) hit_clip: [f32; 4],
    pub(super) hit_fade: [f32; 4],
    pub(super) hit_origin: [f32; 4],
    pub(super) primitive_start: usize,
    pub(super) surface_start: usize,
    pub(super) layer_round: Option<([f32; 4], [f32; 4])>,
}

/// What closing a paint layer writes: the frame's instance, surface and mark streams, the text
/// system a cached layer rasterizes with, and the build loop's open layers and cache.
pub(super) struct LayerSink<'a> {
    pub(super) nodes: &'a [Node],
    pub(super) instances: &'a mut Vec<Instance>,
    pub(super) surfaces: &'a mut [crate::native_surface::SurfaceDraw],
    pub(super) marks: &'a mut Vec<u32>,
    pub(super) track_marks: bool,
    pub(super) text: &'a mut TextSystem,
    pub(super) commit_gen: u64,
    pub(super) layers: &'a mut Vec<(usize, usize, usize)>,
    pub(super) active_cache: &'a mut Option<ActiveCache>,
    pub(super) glyph_count: &'a mut usize,
}

/// Everything `RuntimeCore::open_node_layers` reads and updates when opening one node's paint
/// scopes: its pose, opacity, cache/clip state and the build loop's open layers and active cache.
pub(super) struct NodeLayers<'a> {
    pub(super) i: usize,
    pub(super) s: f32,
    pub(super) now: f64,
    pub(super) p: &'a rune_motion::Presented,
    pub(super) pinh: &'a Inh,
    pub(super) pcold: &'a InhCold,
    pub(super) r: [f32; 4],
    pub(super) r_exact: [f32; 4],
    pub(super) radii: [f32; 4],
    pub(super) w: f32,
    pub(super) h: f32,
    pub(super) sc: f32,
    pub(super) scale_target: Option<f32>,
    pub(super) m: f32,
    pub(super) base_own: f32,
    pub(super) base_opacity: f32,
    pub(super) effective_opacity: f32,
    pub(super) paint_own: f32,
    pub(super) loop_value: Option<f32>,
    pub(super) loop_vis: bool,
    pub(super) hairline_alpha: f32,
    pub(super) mark: u32,
    pub(super) visible: bool,
    pub(super) dissolve: bool,
    pub(super) additive_parent: bool,
    pub(super) is_flight: bool,
    pub(super) allow_cache: bool,
    pub(super) own_turn: Option<crate::render::LayerTransform>,
    pub(super) node_turn: Option<&'a Turn>,
    pub(super) next: Option<usize>,
    pub(super) scale_motion: ScaleMotion,
    pub(super) vp: [f32; 4],
    pub(super) paint_state_hash: u64,
    pub(super) glyph_count: usize,
    pub(super) clip: &'a mut [f32; 4],
    pub(super) fade: &'a mut [f32; 4],
    pub(super) fade_origin: &'a mut [f32; 4],
    pub(super) rounded: &'a mut Option<([f32; 4], [f32; 4])>,
    pub(super) isolate: &'a mut bool,
    pub(super) layers: &'a mut Vec<(usize, usize, usize)>,
    pub(super) active_cache: &'a mut Option<ActiveCache>,
}

use crate::runtime::paint::content::clip::{rounded_contains, trim_round_mask};

impl paint_state::PaintState {
    // Phases of `build`'s single paint loop; keep them inlined into it.
    #[inline(always)]
    pub(super) fn needs_tree_order(&self, tree: &types::TreeState, scene: &Scene, flying: bool) -> bool {
        // Exiting descendants are appended to storage. Bring them back into their subtree
        // only when isolation requires it; the ordinary painter stream stays byte-identical.
        // Matched flights paint last (see `update_layer_paint_order`).
        ((flying || tree.has_sticky || tree.has_raise || tree.has_paint_order || tree.has_retained_layer || !self.lifted_anchors.is_empty()) && !self.layer_paint_order.is_empty()) || self.layer_paint_order.windows(2).any(|pair| {
            let n = &tree.nodes[pair[0]];
            tree.nodes[pair[1]].parent() == Some(pair[0]) && ((tree.has_dissolve && self.dissolve_scratch[pair[0]]) || n.vis_flags.cache() || n.vis.clip_radius.is_some() || n.vis.group_opacity.is_some() || n.scroll_edges.fade_style.has_blur() || n.vis.cold.get().is_some_and(|vc| vc.shader.is_some() || vc.affine.is_some() || vc.mask.is_some() || vc.rotate_y != 0.0) || n.group_fade() || n.collapsing()
                || n.vis.layer_opacity < 1.0 || fades(n.looping.as_deref().copied())
                || presented_rotate_y(scene, n) != 0.0
                || scene.presented(n.id).is_some_and(|p| (p.opacity > 0.0 && p.opacity < 1.0) || p.blur > 0.0 || p.transform.rotate.abs() > 1e-6))
        })
    }

    #[inline]
    pub(super) fn close_all_layers(&mut self, sink: &mut LayerSink<'_>) {
        while let Some((_, start, surface_start)) = sink.layers.pop() {
            self.close_one_layer(sink, start, surface_start);
        }
    }

    #[inline(always)]
    pub(super) fn close_layers_to_parent(&mut self, sink: &mut LayerSink<'_>, node_parent: Option<usize>) {
        while let Some(&(ancestor, start, surface_start)) = sink.layers.last() {
            let mut parent = node_parent;
            while parent.is_some_and(|p| p != ancestor) { parent = sink.nodes[parent.unwrap()].parent(); }
            if parent == Some(ancestor) { break; }
            self.close_one_layer(sink, start, surface_start);
            sink.layers.pop();
        }
    }

    /// Ends the layer opened at instance `start`: rasterized into its `El::cache` when it is the
    /// open cache's, else closed in the stream.
    #[inline(always)]
    pub(super) fn close_one_layer(&mut self, sink: &mut LayerSink<'_>, start: usize, surface_start: usize) {
        if sink.active_cache.is_some_and(|ac| ac.instance_start == start) {
            let ac = sink.active_cache.take().unwrap();
            self.close_cached_layer(
                sink.nodes, sink.instances, sink.surfaces, sink.marks, sink.track_marks, sink.text,
                sink.commit_gen, ac, start, surface_start, sink.glyph_count,
            );
        } else if self.retained_drained_after(start) {
            sink.instances.push(Instance::end_layer());
            if let Some(&mark) = sink.marks.get(start) { sink.marks.push(mark); }
        } else {
            self.end_paint_layer(sink.nodes, sink.instances, sink.surfaces, sink.marks, start, surface_start);
        }
    }

}

impl RuntimeCore {
    // Phases of `build`'s single paint loop; keep them inlined into it.
    #[inline(always)]
    pub(super) fn clamp_to_scroll_viewport(&self, node_idx: usize, mut mask: [f32; 4], snap_disabled: bool, s: f32) -> [f32; 4] {
        let n = &self.tree.nodes[node_idx];
        if !n.vis.cold.get().is_some_and(|c| c.clip_in_scroll) {
            return mask;
        }
        let Some(v) = std::iter::successors(
            n.parent().filter(|_| n.above.is_none()),
            |&p| self.tree.nodes[p].parent().filter(|_| self.tree.nodes[p].above.is_none()),
        )
        .find(|&p| self.tree.nodes[p].scroll.is_some()) else {
            return mask;
        };
        let [dx, dy, dw, dh] = self.paint.unturned_drawn.get(v)
            .filter(|_| self.paint.inh_scratch[v].turn != 0)
            .map_or_else(|| self.paint.drawn[v], |&(b, _)| [b[0], b[1], b[2] - b[0], b[3] - b[1]]);
        let vr = if snap_disabled || self.tree.nodes[v].vis_flags.no_pixel_snap() {
            [dx * s, dy * s, (dx + dw) * s, (dy + dh) * s]
        } else {
            let snap_px = |pt: f32| grid(pt, s) * s;
            [snap_px(dx), snap_px(dy), snap_px(dx + dw), snap_px(dy + dh)]
        };
        let axes = self.tree.nodes[v].scroll_axes;
        if axes.x() {
            mask[0] = mask[0].max(vr[0]);
            mask[2] = mask[2].min(vr[2]);
        }
        if axes.y() {
            mask[1] = mask[1].max(vr[1]);
            mask[3] = mask[3].min(vr[3]);
        }
        mask
    }

    #[inline(always)]
    pub(super) fn prepare_dissolve(&mut self) {
        let n_nodes = self.tree.nodes.len();
        // One linear pass, including retained exits, Live opacity, presence and loops. Reuse
        // inherited scratch for hover groups so activation samples exactly the paint values.
        self.paint.dissolve_scratch.clear();
        if self.tree.has_dissolve { self.paint.dissolve_scratch.resize(n_nodes, false); }
        let focus_keyboard = self.kbd.focus.keyboard();
        let focus_path = self.kbd.focus.path();
        for index in 0..if self.tree.has_dissolve { n_nodes } else { 0 } {
            let i = self.paint.layer_paint_order.get(index).copied().unwrap_or(index);
            let n = &self.tree.nodes[i];
            let inherited_group = n.parent().map_or(0.0, |p| self.paint.inh_scratch[p].group);
            self.paint.inh_scratch[i].group = if n.vis.tracks_hover_paint() || n.vis_flags.hover_group() {
                self.scene.get(n.id, P_HOVER).unwrap_or(0.0).clamp(0.0, 1.0)
            } else { inherited_group };
            let Some(parent) = n.parent().filter(|&p| self.tree.nodes[p].vis_flags.blend() == crate::render::Blend::PlusLighter) else { continue };
            let Some(p) = self.scene.presented(n.id) else { continue };
            let mut opacity = p.opacity * n.vis.layer_opacity;
            opacity *= group_factor(&self.scene, focus_keyboard, focus_path, n, group_lit(&self.scene, n, inherited_group));
            if fades(n.looping.as_deref().copied()) && let Some(track) = self.motion.loop_track(n.id) {
                opacity *= track.sample_at(self.scene.store().node_time(n.id), self.clock, self.reduced_motion);
            }
            self.paint.dissolve_scratch[parent] |= opacity > 0.001 && opacity < 1.0;
        }
    }

    #[inline(always)]
    pub(super) fn reopen_raised_layers(
        &mut self,
        node_parent: Option<usize>,
        stop_at: Option<usize>,
        pinh: &mut Inh,
        pcold: &mut InhCold,
        layers: &mut Vec<(usize, usize, usize)>,
        s: f32,
    ) {
        if self.paint.is_snapshot() { self.snapshot_reopen_raised_layers(node_parent, stop_at, pinh, pcold); return; }
        // Out of its ancestors' layers: their opacity applies directly instead.
        pinh.paint_opacity = pinh.opacity;
        pinh.paint_clip = pinh.clip;
        pcold.paint_fade = pcold.fade;
        pcold.paint_fade_origin = pcold.fade_origin;
        pinh.set_in_cache(false);
        pinh.set_skip_paint(false);
        // Rounded clips and turns consumed by an ancestor's layer must be reapplied
        // outside that layer too. Reopen only the masks and turns, not opacity or blur.
        pcold.rounded = None;
        let surfaces_len = self.surfaces.len();
        // Reuse `order_above` scratch (only live inside `update_layer_paint_order`, cleared at entry there, and shrunk in `PaintState::rest`).
        let mut chain = std::mem::take(&mut self.paint.order_above);
        chain.clear();
        let mut parent = node_parent;
        while let Some(p) = parent {
            chain.push(p);
            if stop_at == Some(p) { break; }
            parent = self.tree.nodes[p].parent();
        }
        for &p in chain.iter().rev() {
            let ancestor = &self.tree.nodes[p];
            let k = self.paint.inh_scratch[p].turn;
            if k != 0 && ancestor.parent().map_or(0, |pp| self.paint.inh_scratch[pp].turn) != k {
                let t = self.paint.turn_scratch[k as usize - 1];
                let start = self.instances.len();
                let marker = Instance::begin_layer(t.rect, t.outer_clip, Default::default()).with_layer_transform(t.own);
                self.instances.push(marker);
                layers.push((p, start, surfaces_len));
            }
            if let Some(radius) = ancestor.vis.clip_radius {
                let [x, y, w, h] = self.paint.unturned_drawn.get(p).filter(|_| k != 0)
                    .map_or_else(|| self.paint.drawn[p].map(|v| v * s), |&(b, _)| [b[0] * s, b[1] * s, (b[2] - b[0]) * s, (b[3] - b[1]) * s]);
                let mask = self.clamp_to_scroll_viewport(p, [x, y, x + w, y + h], pinh.snap_off() || ancestor.vis_flags.no_pixel_snap(), s);
                let (mw, mh) = ((mask[2] - mask[0]).max(0.0), (mask[3] - mask[1]).max(0.0));
                let radii = ancestor.vis.clip_corners.unwrap_or_else(|| {
                    if ancestor.vis.radii() != [0.0; 4] {
                        self.scene.presented(ancestor.id).map_or(ancestor.vis.radii(), |p| p.radius.0)
                    } else { [radius; 4] }
                }).map(|radius| {
                    let radius = (radius.max(0.0) * self.paint.inh_scratch[p].scale * s).min(mw.min(mh) * 0.5);
                    if ancestor.vis_flags.continuous_corners() { -radius } else { radius }
                });
                let start = self.instances.len();
                let mut marker = Instance::begin_layer([mask[0], mask[1], mw, mh], mask, Default::default());
                marker.round_clip_corners(radii);
                self.instances.push(marker);
                layers.push((p, start, surfaces_len));
            }
        }
        chain.clear();
        self.paint.order_above = chain;
    }

    /// Closes every open paint layer (`to_parent: None`), or those outside node parent
    /// `Some(p)`'s ancestors.
    #[inline(always)]
    pub(super) fn close_layers(
        &mut self,
        to_parent: Option<Option<usize>>,
        layers: &mut Vec<(usize, usize, usize)>,
        active_cache: &mut Option<ActiveCache>,
        glyph_count: &mut usize,
    ) {
        if self.paint.is_snapshot() { self.snapshot_close_layers(to_parent); return; }
        if !self.paint.open_sfb_exempt.is_empty() { self.close_sfb_exempt_to_parent(to_parent); }
        if self.retained_capture_exits(to_parent) {
            let depth = self.retained_capture_layer_depth();
            let mut inner_sink = LayerSink {
                nodes: &self.tree.nodes, instances: &mut self.instances, surfaces: &mut self.surfaces,
                marks: &mut self.marks, track_marks: self.track_marks, text: &mut self.text,
                commit_gen: self.commit.commit_gen(), layers, active_cache, glyph_count,
            };
            while inner_sink.layers.len() > depth {
                let Some((_, start, surface_start)) = inner_sink.layers.pop() else { break; };
                self.paint.close_one_layer(&mut inner_sink, start, surface_start);
            }
            self.close_open_retained_capture();
        }
        let mut sink = LayerSink {
            nodes: &self.tree.nodes,
            instances: &mut self.instances,
            surfaces: &mut self.surfaces,
            marks: &mut self.marks,
            track_marks: self.track_marks,
            text: &mut self.text,
            commit_gen: self.commit.commit_gen(),
            layers,
            active_cache,
            glyph_count,
        };
        match to_parent {
            None => self.paint.close_all_layers(&mut sink),
            Some(node_parent) => self.paint.close_layers_to_parent(&mut sink, node_parent),
        }
    }

    pub(super) fn open_node_layers(&mut self, node: NodeLayers<'_>) -> LayerScope {
        if self.paint.is_snapshot() { return self.snapshot_open_node_layers(node); }
        let NodeLayers {
            i, s, now, p, pinh, pcold, r, r_exact, radii, w, h, sc, scale_target, m,
            base_own, base_opacity, effective_opacity, paint_own, loop_value, loop_vis, hairline_alpha, mark, visible, dissolve,
            additive_parent, is_flight, allow_cache, own_turn, node_turn, next, scale_motion, vp,
            paint_state_hash, glyph_count, clip, fade, fade_origin, rounded, isolate,
            layers, active_cache,
        } = node;
        let n = &self.tree.nodes[i];
        let screen_units = n.vis.resolve_screen_units(pcold.screen_units);
        if let Some(ac) = active_cache.as_mut() {
            ac.has_screen_units |= screen_units.any();
        }
        if allow_cache && n.vis_flags.cache() && self.paint.cache_live_scratch[i]
            && let Some(entry) = self.paint.node_caches.get_mut(&n.id)
        {
            entry.phase = RasterPhase::Live;
        }
        let mut skip_paint = pinh.skip_paint();
        let mut in_cache = pinh.in_cache();
        let mut open_cache = false;
        // A scale changed by view commits may accompany arbitrary content edits. Draw
        // live until it rests instead of trusting a partial content hash or allocating a
        // new raster on each commit. Live-only transforms still composite the old raster.
        let mut committed_scale_moving = false;
        if allow_cache && n.vis_flags.cache() && let Some(entry) = self.paint.node_caches.get_mut(&n.id)
            && entry.commit_gen != self.commit.commit_gen()
        {
            if let Some(target) = scale_target {
                entry.phase = RasterPhase::Live;
                entry.scale = ScaleSettle::Still(target * s);
                committed_scale_moving = true;
            } else if !entry.has_screen_units && !screen_units.any() && let Some(frame) = entry.committed_scale(sc * s, now) {
                committed_scale_moving = true;
                self.paint.scale_frame = Some(frame);
            }
        }
        let own_shader = n.vis.cold.get().and_then(|vc| vc.shader.as_ref()).cloned();
        if allow_cache && n.vis_flags.cache() && own_shader.is_none() && active_cache.is_none() && !is_flight && !skip_paint && !self.paint.cache_live_scratch[i]
            && !committed_scale_moving && own_turn.is_none()
            && (node_turn.is_none() || !self.host.renderer_kind.is_cpu())
            && effective_opacity > 0.001 && w > 0.0 && h > 0.0
        {
            let eff_scale = sc * s;
            let est_bounds = if let Some(entry) = self.paint.node_caches.get(&n.id) {
                let k = eff_scale / entry.raster_scale.max(1e-4);
                let mut eb = [
                    r[0] + entry.rel_bounds[0] * k,
                    r[1] + entry.rel_bounds[1] * k,
                    r[0] + entry.rel_bounds[2] * k,
                    r[1] + entry.rel_bounds[3] * k,
                ];
                if (entry.has_screen_units || screen_units.any()) && (eff_scale - entry.raster_scale).abs() > 1e-4 {
                    let px = (1.0 - k).max(0.0) * (entry.rel_bounds[2] - entry.rel_bounds[0]) * 0.5;
                    let py = (1.0 - k).max(0.0) * (entry.rel_bounds[3] - entry.rel_bounds[1]) * 0.5;
                    eb[0] = eb[0].min(r[0] + entry.rel_bounds[0]) - px;
                    eb[1] = eb[1].min(r[1] + entry.rel_bounds[1]) - py;
                    eb[2] = eb[2].max(r[0] + entry.rel_bounds[2]) + px;
                    eb[3] = eb[3].max(r[1] + entry.rel_bounds[3]) + py;
                }
                eb
            } else {
                let sh = n.vis.shadows.iter().enumerate().fold(0.0f32, |m, (k, sh)| {
                    let sh = self.shadow_at(n.id, k, sh);
                    m.max((sh.x.abs() + sh.y.abs() + sh.spread.max(0.0) + sh.blur * 3.0) * eff_scale)
                });
                [r[0] - sh, r[1] - sh, r[2] + sh, r[3] + sh]
            };
            let cache_vis = match node_turn {
                None => clip[2] > clip[0] && clip[3] > clip[1]
                    && est_bounds[2] >= clip[0].max(vp[0]) - m
                    && est_bounds[0] <= clip[2].min(vp[2]) + m
                    && est_bounds[3] >= clip[1].max(vp[1]) - m
                    && est_bounds[1] <= clip[3].min(vp[3]) + m,
                Some(t) => !t.is_singular() && {
                    let lc = intersect(pinh.clip, *clip);
                    let sb = t.bbox(est_bounds);
                    let oc = t.outer_clip;
                    lc[2] > lc[0] && lc[3] > lc[1] && oc[2] > oc[0] && oc[3] > oc[1]
                        && est_bounds[2] >= lc[0] - m && est_bounds[0] <= lc[2] + m
                        && est_bounds[3] >= lc[1] - m && est_bounds[1] <= lc[3] + m
                        && sb[2] >= oc[0].max(vp[0]) - m && sb[0] <= oc[2].min(vp[2]) + m
                        && sb[3] >= oc[1].max(vp[1]) - m && sb[1] <= oc[3].min(vp[3]) + m
                }
            };
            if !cache_vis {
                skip_paint = true;
            } else {
                let est_w = (est_bounds[2] - est_bounds[0]).ceil();
                let est_h = (est_bounds[3] - est_bounds[1]).ceil();
                let fits_mono = est_w <= crate::render::MAX_CACHE_DIM as f32 && est_h <= crate::render::MAX_CACHE_DIM as f32;
                let fits_tiled = !fits_mono && !self.host.renderer_kind.is_cpu() && node_turn.is_none()
                    && p.blur == 0.0 && !dissolve
                    && crate::render::can_tile_cache_bounds(est_bounds);
                if fits_mono || fits_tiled {
                    open_cache = true;
                }
            }
        }
        // A negative clip radius rounds with continuous corners (`render::corner_extent`).
        let mask_r = self.clamp_to_scroll_viewport(i, r, pinh.snap_off() || n.vis_flags.no_pixel_snap(), s);
        let (mw, mh) = ((mask_r[2] - mask_r[0]).max(0.0), (mask_r[3] - mask_r[1]).max(0.0));
        let mut own_round = n.vis.clip_corners.or_else(|| {
            n.vis.clip_radius.map(|radius| {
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
        let mut hit_clip = intersect(pinh.clip, *clip);
        if let Some((rect, _)) = own_round { hit_clip = intersect(hit_clip, rect); }
        let (mut hit_fade, mut hit_origin) = (pcold.fade, pcold.fade_origin);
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
        let mut blur_hole = (n.vis.backdrop_blur > 0.0 && !self.host.system_reduced_transparency
            && !skip_paint && visible && clip[2] > clip[0] && clip[3] > clip[1]
            && effective_opacity > 0.001 && paint_own * pinh.paint_opacity * n.vis.paint_alpha > 0.001)
            .then(|| paint_slots::push_backdrop_blur(&mut self.instances, n.vis.backdrop_blur, ([r[0], r[1], w, h], radii, n.vis_flags.continuous_corners()),
                (*clip, *fade, *fade_origin), *rounded, sc * s, (paint_own * pinh.paint_opacity * n.vis.paint_alpha).clamp(0.0, 1.0)));
        let paint_visible_alpha = (paint_own * pinh.paint_opacity) > 0.001;
        // Drop a redundant ancestor rounded mask when a nested rounded clip is geometrically
        // contained inside it (or disjoint from it) before checking rectangular cuts or opening
        // an isolating layer.
        if !open_cache && let (Some(outer), Some(inner)) = (*rounded, own_round) {
            let cut = intersect(outer.0, inner.0);
            if cut[2] <= cut[0] || cut[3] <= cut[1] {
                *clip = intersect(*clip, cut);
                *rounded = None;
                own_round = None;
            } else if rounded_contains(outer, inner) {
                *rounded = None;
            }
        }
        // The packed ABI carries one clip rectangle. Preserve a rectangular cut through
        // a rounded corner on a separate outer scope, never recenter the rounded mask.
        if let Some((mask, _)) = rounded.or(own_round) {
            let cut = intersect(*clip, mask);
            if !(cut[2] > cut[0] && cut[3] > cut[1]) {
                *clip = cut; *rounded = None; own_round = None;
            } else if !skip_paint && paint_visible_alpha && cut != mask {
                let mut marker = Instance::begin_layer([r[0], r[1], w, h], *clip, Default::default());
                marker.fade = crate::render::pack_fade(*fade, *fade_origin, *clip);
                layers.push((i, self.instances.len(), self.surfaces.len()));
                self.instances.push(marker);
                *clip = NO_CLIP; *fade = [0.0; 4]; *fade_origin = NO_CLIP;
            }
        }
        // Two rounded rectangles cannot generally be represented by one rounded rectangle.
        // Consume the ancestor on an outer composite, retaining both original corner centres.
        if !skip_paint && paint_visible_alpha && clip[2] > clip[0] && clip[3] > clip[1] && rounded.is_some() && own_round.is_some() && *rounded != own_round {
            let (mask, radii) = rounded.take().unwrap();
            let mut marker = Instance::begin_layer([r[0], r[1], w, h], mask, Default::default());
            marker.fade = crate::render::pack_fade(*fade, *fade_origin, mask);
            marker.round_clip_corners(radii);
            layers.push((i, self.instances.len(), self.surfaces.len()));
            self.instances.push(marker);
            *clip = NO_CLIP; *fade = [0.0; 4]; *fade_origin = NO_CLIP;
        }
        let had_outer_round = rounded.is_some();
        if let Some(mask) = own_round { *rounded = Some(mask); }
        if let Some((mask, _)) = *rounded { *clip = intersect(*clip, mask); }
        let clip_non_empty = clip[2] > clip[0] && clip[3] > clip[1];
        let mut layer_round = None;
        let round_layer = |marker: &mut Instance, clip: [f32; 4], r: Option<([f32; 4], [f32; 4])>, slot: &mut Option<([f32; 4], [f32; 4])>| {
            if let Some((_, radii)) = r {
                marker.round_clip_corners(radii);
                if marker.fade[3] != 0 { *slot = Some((clip, crate::render::unpack_clip_radii(marker.fade[3]))); }
            }
        };
        // `El::cutout_circle` / `El::cutout_circles`: the subtree draws in one layer per hole
        // whose composite cuts it. The outermost hole takes any clips from above; further holes
        // nest inside it with `NO_CLIP`, intersecting their alpha masks.
        if !skip_paint && paint_visible_alpha && clip_non_empty && !n.vis.cutouts.is_empty() {
            let k = sc * s;
            for &c in &n.vis.cutouts {
                let mut marker = Instance::begin_layer([r[0], r[1], w, h], *clip, Default::default());
                marker.fade = crate::render::pack_fade(*fade, *fade_origin, *clip);
                round_layer(&mut marker, *clip, *rounded, &mut layer_round);
                marker.radii = [r[0] + c[0] * k, r[1] + c[1] * k, c[2] * k, c[3] * k];
                layers.push((i, self.instances.len(), self.surfaces.len()));
                self.instances.push(marker);
                *clip = NO_CLIP; *fade = [0.0; 4]; *fade_origin = NO_CLIP; *rounded = None;
            }
        }
        // `El::mask_linear` / `mask_fade_x` / `mask_fade_y`: isolated layer whose composite multiplies
        // premultiplied RGBA by the evaluated gradient alpha over this element's laid-out box.
        if !skip_paint && paint_visible_alpha && clip_non_empty && w > 0.0 && h > 0.0
            && let Some(mask) = n.vis.cold.get().and_then(|vc| vc.mask.as_deref())
        {
            let start_idx = self.instances.len();
            if let Some(alpha) = mask.uniform_alpha() {
                let mut marker = Instance::begin_layer([r[0], r[1], w, h], *clip,
                    crate::render::LayerSpec { opacity: alpha, ..Default::default() });
                marker.fade = crate::render::pack_fade(*fade, *fade_origin, *clip);
                round_layer(&mut marker, *clip, *rounded, &mut layer_round);
                layers.push((i, start_idx, self.surfaces.len()));
                self.instances.push(marker);
            } else {
                let draw = crate::render::LayerMaskDraw::new(start_idx as u32, [r[0], r[1], w, h], mask.angle, &mask.stops);
                let mut marker = Instance::begin_layer([r[0], r[1], w, h], *clip, Default::default());
                marker.fade = crate::render::pack_fade(*fade, *fade_origin, *clip);
                round_layer(&mut marker, *clip, *rounded, &mut layer_round);
                marker.params[3] = crate::render::LAYER_MASK_PARAM;
                marker.uv = crate::render::pack_u64_f32(draw.state_hash);
                layers.push((i, start_idx, self.surfaces.len()));
                self.instances.push(marker);
                self.paint.layer_masks.push(draw);
            }
            *clip = NO_CLIP; *fade = [0.0; 4]; *fade_origin = NO_CLIP; *rounded = None;
        }
        // `El::motion_blur` / `live_motion_blur` / `live_motion_blur_affine`: isolated layer whose
        // composite smears along the resolved screen-space affine velocity field while the shutter
        // is open. Stationary elements (< 0.25 px) and Reduce Motion skip isolation completely.
        if !skip_paint && paint_visible_alpha && clip_non_empty && w > 0.0 && h > 0.0 {
            let start_idx = self.instances.len();
            if let Some(draw) = self.resolve_node_motion_blur(n, start_idx as u32, [r[0], r[1], w, h], sc * s) {
                let mut marker = Instance::begin_layer([r[0], r[1], w, h], *clip, Default::default());
                marker.fade = crate::render::pack_fade(*fade, *fade_origin, *clip);
                if let Some((_, radii)) = *rounded { marker.round_clip_corners(radii); }
                marker.params[3] = crate::render::LAYER_MOTION_BLUR_PARAM;
                marker.uv = crate::render::pack_u64_f32(draw.state_hash);
                layers.push((i, start_idx, self.surfaces.len()));
                self.instances.push(marker);
                self.paint.layer_motion_blurs.push(draw);
                *clip = NO_CLIP; *fade = [0.0; 4]; *fade_origin = NO_CLIP; *rounded = None;
                layer_round = None;
            }
        }
        // Live, truncated, or single-line text adds a glyph-only rectangle below when it overflows.
        // Consume the inherited rounded mask first so the text clip cannot move its corner centres,
        // unless the clip matches the mask or conservative ink bounds sit clear of every corner.
        let (glyphs_clear, rounded_isolate) = if let Some((mask, radii)) = *rounded {
            let single_line = n.input.as_ref().is_some_and(|inp| inp.single_line);
            let text_clip = (!single_line).then(|| self.text_clip(i, (r, r_exact), sc, *clip)).flatten();
            let trunc_clip = (!single_line && text_clip.is_none())
                .then(|| self.truncate_clip(i, (r, r_exact), sc, *clip))
                .flatten();
            let clear = if single_line {
                !is_flight && self.single_line_clear_of_rounded(i, (r, r_exact), sc, *clip, (mask, radii))
            } else if let Some(tc) = text_clip.map(|(tc, ..)| tc).or(trunc_clip) {
                tc == *clip || inside_rounded(self.text_ink_bounds(i, (r, r_exact), sc, tc), mask, radii)
            } else {
                false
            };
            let needs_text_clip = single_line || text_clip.is_some() || trunc_clip.is_some();
            let isolate = (needs_text_clip && !clear) || (n.collapsing() && !n.clips_both_axes());
            (clear, isolate)
        } else {
            (false, false)
        };
        let own_blend_mode = n.vis.blend_mode();
        let outer_node_layer = (!skip_paint && paint_visible_alpha && !own_blend_mode.is_normal())
            .then(|| layers.iter().find(|&&(ni, _, _)| ni == i).map(|&(_, idx, _)| idx))
            .flatten();
        if let Some(outer_idx) = outer_node_layer {
            self.instances[outer_idx] = self.instances[outer_idx].with_blend_mode(own_blend_mode);
        }
        let blend_mode_isolate = !own_blend_mode.is_normal() && outer_node_layer.is_none();
        let shader_isolate = own_shader.is_some() && effective_opacity > 0.001 && w > 0.0 && h > 0.0;
        *isolate |= open_cache || rounded_isolate || shader_isolate || blend_mode_isolate;
        // A soft clip fades each primitive on its own, so where one paints over another (an
        // image over its placeholder fill, a label over its bubble) the one beneath shows
        // through the fade, and the stack brightens or darkens towards the edge. A stack that
        // reaches into a soft edge composites as one layer, which takes the fade once.
        let soft_fade_isolate = visible && effective_opacity > 0.001 && fade.iter().any(|&f| f != 0.0)
            && in_fade([r[0], r[1], r[0] + w, r[1] + h], *clip, *fade, *fade_origin)
            && {
                let paints = own_paints(n);
                let parent = next.is_some_and(|j| self.tree.nodes[j].parent() == Some(i));
                paints >= 2 || (paints == 1 && parent)
            };
        *isolate |= soft_fade_isolate;
        // A backdrop effect slot whose compositor applies `EffectSite::opacity` itself emits ahead
        // of this element's own opacity-only layer (and ahead of its own fill, border and shadows),
        // matching `El::backdrop_blur`: self-fades keep seeing the real backdrop, while fading
        // ancestors still isolate as Backdrop Roots.
        let own_layer_is_non_opacity = p.blur > 0.0 || dissolve || additive_parent || open_cache || rounded_isolate || soft_fade_isolate || shader_isolate || blend_mode_isolate;
        let mut effect_emitted = false;
        if !own_layer_is_non_opacity
            && let Some(effect) = n.vis.effect
            && effect.backdrop
            && effect.applies_opacity
        {
            effect_emitted = true;
            let slot_o = (paint_own * pinh.paint_opacity * n.vis.paint_alpha * hairline_alpha).clamp(0.0, 1.0);
            if !skip_paint && visible && clip_non_empty && effective_opacity > 0.001 && slot_o > 0.001 {
                let hole = paint_slots::push_backdrop_effect(
                    &mut self.instances,
                    (effect, mark),
                    ([r[0], r[1], w, h], radii, n.vis_flags.continuous_corners()),
                    (*clip, *fade, *fade_origin),
                    *rounded,
                    (s, sc, slot_o, n.vis.slant),
                );
                self.paint.has_compositor_markers = true;
                if blur_hole.is_none() && n.vis.slant == 0.0 {
                    blur_hole = Some(hole);
                }
            }
        }
        if !paint_visible_alpha || !clip_non_empty { *isolate = false; open_cache = false; }
        let o = if *isolate { 1.0 } else { (paint_own * pinh.paint_opacity).clamp(0.0, 1.0) };
        if !skip_paint && *isolate {
            let start_idx = self.instances.len();
            layers.push((i, start_idx, self.surfaces.len()));
            let mut marker = Instance::begin_layer([r[0], r[1], w, h], *clip,
                crate::render::LayerSpec { opacity: paint_own * pinh.paint_opacity,
                    blend: if dissolve { crate::render::Blend::PlusLighter } else { crate::render::Blend::SourceOver },
                    blur: p.blur * sc * s, clip_radius: 0.0, clip_curve: crate::render::ClipCurve::Circular });
            if blend_mode_isolate { marker = marker.with_blend_mode(own_blend_mode); }
            let keep_border_round_inside = !had_outer_round && p.blur == 0.0 && !dissolve && !additive_parent
                && !rounded_isolate && !soft_fade_isolate && !shader_isolate && !blend_mode_isolate
                && *fade == [0.0; 4] && n.vis.border_width() > 0.0 && radii != [0.0; 4]
                && !n.vis.cold.get().is_some_and(|c| c.clip_in_scroll)
                && own_round.is_some_and(|(mr, _)| mr == r) && *rounded == own_round;
            marker.fade = crate::render::pack_fade(*fade, *fade_origin, *clip);
            if !keep_border_round_inside { round_layer(&mut marker, *clip, *rounded, &mut layer_round); }
            if p.blur > 0.0 || shader_isolate { layer_round = None; }
            if shader_isolate && let Some(shader) = own_shader.as_ref() {
                let eff_scale = (sc * s).max(1e-4);
                let (params, param_count) = shader.uniform_data().resolve();
                let time = if shader.uses_clock() { self.t as f32 } else { 0.0 };
                if shader.uses_clock() && visible {
                    self.paint.shader_clocks_active = true;
                }
                let draw = crate::render::ElementShaderDraw::new(
                    start_idx as u32,
                    shader.spec().clone(),
                    [w / eff_scale, h / eff_scale],
                    [r[0], r[1], w, h],
                    eff_scale,
                    time,
                    params,
                    param_count,
                );
                marker.params[3] = crate::render::LAYER_SHADER_PARAM;
                marker.uv = crate::render::pack_u64_f32(draw.state_hash);
                self.paint.element_shaders.push(draw);
            }
            let marker_rect = marker.rect;
            let node_id = n.id;
            self.instances.push(marker);
            self.maybe_open_cycle_layer(paint_keep::cycle::CycleLayerOpen {
                node: i,
                layer_start: start_idx,
                rect: marker_rect,
                base_own,
                base_opacity,
                pinh_opacity: pinh.opacity,
                pinh_paint_opacity: pinh.paint_opacity,
                loop_value,
                visible,
                loop_vis,
                blocked_layer: open_cache || in_cache || pinh.in_cache() || pinh.skip_paint()
                    || pinh.turn != 0 || own_turn.is_some() || p.blur > 0.0 || dissolve
                    || additive_parent || shader_isolate || blend_mode_isolate || is_flight,
            });
            // Clip the completed layer, never its inputs (including off-wall blur taps).
            (*fade, *fade_origin) = ([0.0; 4], NO_CLIP);
            if !keep_border_round_inside { (*clip, *rounded) = (NO_CLIP, None); }
            if open_cache {
                in_cache = true;
                let eff_scale = sc * s;
                let paint_hash = {
                    use std::hash::Hasher;
                    let mut h = rune_motion::Fx::default();
                    h.write_u64(paint_state_hash);
                    h.write_u64(self.paint.cache_paint_scratch[i]);
                    h.write_u32(pinh.group.to_bits());
                    h.write_u32(pcold.brightness.to_bits());
                    match pcold.color_matrix {
                        Some(cm) => { h.write_u8(1); std::hash::Hash::hash(&cm, &mut h); }
                        None => h.write_u8(0),
                    }
                    h.write_u32(pcold.pressed.to_bits());
                    h.write_u8(u8::from(screen_units.non_scaling_strokes) | (u8::from(screen_units.screen_text) << 1));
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
                    (hit_clip[0] - m).max(vp[0] - m).floor(),
                    (hit_clip[1] - m).max(vp[1] - m).floor(),
                    (hit_clip[2] + m).min(vp[2] + m).ceil(),
                    (hit_clip[3] + m).min(vp[3] + m).ceil(),
                ];
                let (scale, pass, frame) =
                    if let Some(entry) = self.paint.node_caches.get(&node_id) {
                        let est_edges = [
                            (r[0] + entry.rel_bounds[0]).floor(),
                            (r[1] + entry.rel_bounds[1]).floor(),
                            (r[0] + entry.rel_bounds[2]).ceil(),
                            (r[1] + entry.rel_bounds[3]).ceil(),
                        ];
                        let oversized = (est_edges[2] - est_edges[0]) > crate::render::MAX_CACHE_DIM as f32
                            || (est_edges[3] - est_edges[1]) > crate::render::MAX_CACHE_DIM as f32;
                        let is_tiled = oversized || self.text.atlas.resident_cache_tiles.contains_key(&node_id.0);
                        let is_resident = self.text.atlas.resident_caches.get(&node_id.0) == Some(&entry.signature)
                            && (!is_tiled || crate::render::tiled_cache_resident(
                                &self.text.atlas.resident_cache_tiles, node_id.0, entry.signature, est_edges, outer_vis));
                        let allow_scale_elide = !is_tiled && !entry.has_screen_units && !screen_units.any();
                        entry.open(eff_scale, s, self.settled, now, self.commit.commit_gen(), is_resident,
                            scale_motion, allow_scale_elide, paint_hash, || self.paint.cache_check_scratch[i], glyph_count)
                    } else {
                        (ScaleSettle::Still(eff_scale), RasterPass::Paint { glyph_start: glyph_count }, None)
                    };
                if frame.is_some() { self.paint.scale_frame = frame; }
                if matches!(pass, RasterPass::Elide { .. }) {
                    skip_paint = true;
                }
                *active_cache = Some(ActiveCache {
                    node_index: i,
                    node_id,
                    instance_start: start_idx,
                    origin: [r[0], r[1]],
                    size: [w, h],
                    outer_clip: hit_clip,
                    outer_vis,
                    allow_tiled: !self.host.renderer_kind.is_cpu(),
                    vp,
                    outer_turn: node_turn.copied(),
                    cur_scale: eff_scale,
                    scale,
                    env_scale: s,
                    effective_opacity,
                    material_start: self.paint.materials.len(),
                    #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
                    windows_material_start: self.paint.windows_material_draws.len(),
                    paint_hash,
                    pass,
                    has_screen_units: screen_units.any(),
                });
            }
        }
        let primitive_start = self.instances.len();
        let surface_start = self.surfaces.len();
        // Include native surface geometry, which lives beside the primitive stream.
        if !skip_paint && self.tree.nodes[i].vis.surface.is_some() {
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
            layer_round,
        }
    }
}

#[cfg(test)]
#[path = "layers_tests.rs"]
mod tests;
