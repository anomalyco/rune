//! Paint-time scope emission and sticky-subtree exemption tracking for
//! [`ScrollFade::blur`](crate::ScrollFade::blur).

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::super::*;

/// If `is_flight` is true and `flight_clips` retains a stop curve for `node_id` that differs from
/// `frame_stops` while `fade` still carries stop-tagged edges, isolates `(clip, fade, fade_origin)`
/// onto an enclosing `Kind::Layer` (`LAYER_FADE_STOPS_PARAM`) carrying the flight's own curve.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn maybe_isolate_flight_fade_stops(
    i: usize,
    node_id: NodeId,
    is_flight: bool,
    skip_paint: bool,
    is_snapshot: bool,
    flight_clips: &crate::runtime::motion::flight_clip::FlightClips,
    frame_stops: [f32; 2],
    bounds: [f32; 4],
    (clip, fade, fade_origin): (&mut [f32; 4], &mut [f32; 4], &mut [f32; 4]),
    instances: &mut Vec<Instance>,
    layers: &mut Vec<(usize, usize, usize)>,
    surfaces_len: usize,
) {
    if !is_flight
        || skip_paint
        || is_snapshot
        || !(clip[2] > clip[0] && clip[3] > clip[1])
    {
        return;
    }
    let Some(stops) = flight_clips.isolated_fade_stops(node_id, *fade, frame_stops) else {
        return;
    };
    let mut marker = Instance::begin_layer(bounds, *clip, Default::default()).with_fade_stops(stops);
    marker.fade = crate::render::pack_fade(*fade, *fade_origin, *clip);
    layers.push((i, instances.len(), surfaces_len));
    instances.push(marker);
    *clip = NO_CLIP;
    *fade = [0.0; 4];
    *fade_origin = NO_CLIP;
}

/// Applies a deferred `MixedMaskFade` split and/or per-flight stop-curve isolation onto enclosing
/// `Kind::Layer` marker(s) before nested rounded clips and own-node isolation run.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn isolate_mixed_and_flight_fade(
    i: usize,
    node_id: NodeId,
    is_flight: bool,
    skip_paint: bool,
    paint_visible_alpha: bool,
    is_snapshot: bool,
    flight_clips: &crate::runtime::motion::flight_clip::FlightClips,
    frame_stops: [f32; 2],
    bounds: [f32; 4],
    mixed_mask_fade: Option<&super::MixedMaskFade>,
    (clip, fade, fade_origin): (&mut [f32; 4], &mut [f32; 4], &mut [f32; 4]),
    instances: &mut Vec<Instance>,
    layers: &mut Vec<(usize, usize, usize)>,
    surfaces_len: usize,
) {
    if skip_paint || !paint_visible_alpha {
        return;
    }
    if let Some(mf) = mixed_mask_fade
        && clip[2] > clip[0]
        && clip[3] > clip[1]
        && mf.outer_clip[2] > mf.outer_clip[0]
        && mf.outer_clip[3] > mf.outer_clip[1]
    {
        let mut marker = Instance::begin_layer(bounds, mf.outer_clip, Default::default());
        if is_flight
            && !is_snapshot
            && let Some(stops) = flight_clips.isolated_fade_stops(node_id, mf.outer_fade, frame_stops)
        {
            marker = marker.with_fade_stops(stops);
        }
        marker.fade = crate::render::pack_fade(mf.outer_fade, mf.outer_origin, mf.outer_clip);
        layers.push((i, instances.len(), surfaces_len));
        instances.push(marker);
        *clip = mf.inner_clip;
        *fade = mf.inner_fade;
        *fade_origin = mf.inner_origin;
    }
    maybe_isolate_flight_fade_stops(
        i,
        node_id,
        is_flight,
        false,
        is_snapshot,
        flight_clips,
        frame_stops,
        bounds,
        (clip, fade, fade_origin),
        instances,
        layers,
        surfaces_len,
    );
}

impl PaintBuildLayersScrollFadeBlurCoreExt for RuntimeCore {
    /// When `own` (anchored at `inner_origin`) overlaps an active inherited `fade` (anchored at
    /// `fade_origin`) inside `next_clip` with a different ramp-curve tag (smoothstep, linear, or
    /// explicit stops), isolates only the conflicting edge(s)'s inherited clip and fade onto an
    /// enclosing `KIND_LAYER` so both ramps evaluate independently (`alpha_outer * alpha_inner`)
    /// with zero discontinuity across `d_out == w` or `d_in == o`. Non-conflicting edges stay in
    /// `(clip, fade, fade_origin)` so same-curve edges compose once inside the layer via
    /// `inherit_fade` instead of applying twice. For scroll viewports, edges where the outer fade
    /// starts co-located with `next_clip` (`d_out.abs() <= 0.5` px) also compose directly via
    /// `inherit_fade` so a co-located outer fade never wraps the entire scrollport in an
    /// `Rgba16Float` `KIND_LAYER`. Returns the bitmask of isolated edges (`0` when no layer was
    /// opened).
    #[allow(clippy::too_many_arguments)]
    fn maybe_isolate_mixed_fade_layer(
        &mut self,
        i: usize,
        bounds: [f32; 4],
        allow_layer: bool,
        next_clip: [f32; 4],
        inner_origin: [f32; 4],
        own: [f32; 4],
        (clip, fade, fade_origin): (&mut [f32; 4], &mut [f32; 4], &mut [f32; 4]),
        layers: &mut Vec<(usize, usize, usize)>,
    ) -> u8 {
        if !allow_layer
            || *fade == [0.0; 4]
            || own == [0.0; 4]
            || self.paint.is_snapshot()
            || !(next_clip[2] > next_clip[0] && next_clip[3] > next_clip[1])
            || !(clip[2] > clip[0] && clip[3] > clip[1])
        {
            return 0;
        }
        let n = &self.tree.nodes[i];
        let mask = if n.scroll.is_some() || n.scroll_axes.x() {
            crate::runtime::paint::soft_edges::scroll_mixed_fade_overlap_mask(
                *fade, *fade_origin, next_clip, inner_origin, own,
            )
        } else {
            crate::runtime::paint::soft_edges::mixed_fade_overlap_mask(
                *fade, *fade_origin, next_clip, inner_origin, own,
            )
        };
        if mask == 0 {
            return 0;
        }
        let (mut layer_clip, mut layer_fade, mut layer_origin) = (NO_CLIP, [0.0; 4], NO_CLIP);
        for edge in 0..4 {
            if (mask & (1u8 << edge)) != 0 {
                layer_clip[edge] = clip[edge];
                layer_fade[edge] = fade[edge];
                layer_origin[edge] = fade_origin[edge];
                clip[edge] = NO_CLIP[edge];
                fade[edge] = 0.0;
                fade_origin[edge] = NO_CLIP[edge];
            }
        }
        let start_idx = self.instances.len();
        let mut marker = Instance::begin_layer(bounds, layer_clip, Default::default());
        marker.fade = crate::render::pack_fade(layer_fade, layer_origin, layer_clip);
        layers.push((i, start_idx, self.surfaces.len()));
        self.instances.push(marker);
        mask
    }

    /// Intersects `clip` with child clip rect `rs`, opens an enclosing `KIND_LAYER` for any
    /// edge(s) where an active inherited soft fade overlaps `own` with a different curve tag,
    /// opens any active `ScrollFade::blur` layer, and updates `(clip, fade, fade_origin)`.
    /// Returns the resolved `own` child fade widths.
    #[allow(clippy::too_many_arguments)]
    fn apply_child_clip_fade(
        &mut self,
        i: usize,
        bounds: [f32; 4],
        axes: crate::el::ClipAxes,
        f: [f32; 4],
        rs: [f32; 4],
        k: f32,
        bottom: f32,
        skip_clip: bool,
        allow_layer: bool,
        allow_sfb: bool,
        rounded: Option<([f32; 4], [f32; 4])>,
        (clip, fade, fade_origin): (&mut [f32; 4], &mut [f32; 4], &mut [f32; 4]),
        layers: &mut Vec<(usize, usize, usize)>,
    ) -> [f32; 4] {
        let next_clip = if skip_clip { *clip } else { axes.intersect(*clip, rs) };
        let (mut own, mut origin, blur_spec) = if allow_sfb && self.host.blur_allowed() {
            self.scroll_edge_fade_with_blur(i, f, rs, k, bottom)
        } else {
            let (own, origin) = self.scroll_edge_fade(i, f, rs, k, bottom);
            (own, origin, None)
        };
        if own == [0.0; 4] && blur_spec.is_none() {
            *clip = next_clip;
            return own;
        }
        let mut isolated_mask = self.maybe_isolate_mixed_fade_layer(
            i, bounds, allow_layer, next_clip, origin, own,
            (clip, fade, fade_origin), layers,
        );
        let resolve_clip = |cur_clip: [f32; 4], mask: u8| {
            let mut c = if skip_clip { cur_clip } else { axes.intersect(cur_clip, rs) };
            for edge in 0..4 {
                if (mask & (1u8 << edge)) != 0 && c[edge] == NO_CLIP[edge] {
                    c[edge] = next_clip[edge];
                }
            }
            c
        };
        if let Some((blur_edges, blur_fade, blur_origin)) = blur_spec {
            let sfb_clip = resolve_clip(*clip, isolated_mask);
            if !self.maybe_open_scroll_fade_blur_layer(i, sfb_clip, rounded, blur_edges, blur_fade, blur_origin, layers) {
                for edge in 0..4 {
                    if blur_fade[edge] != 0.0 {
                        own[edge] = blur_fade[edge];
                        origin[edge] = blur_origin[edge];
                    }
                }
                isolated_mask |= self.maybe_isolate_mixed_fade_layer(
                    i, bounds, allow_layer, next_clip, origin, own,
                    (clip, fade, fade_origin), layers,
                );
            }
        }
        *clip = resolve_clip(*clip, isolated_mask);
        inherit_fade(fade, fade_origin, *clip, origin, own);
        own
    }

    /// Applies `p.mask` and `row_mask` clip/fade ramps onto `(clip, fade, fade_origin)`, returning
    /// a deferred `MixedMaskFade` split when either ramp overlaps an active ancestor soft fade
    /// with a different curve tag. Only conflicting edges are placed on `MixedMaskFade::outer_*`;
    /// non-conflicting edges stay composed once in `inner_*` via `inherit_fade`. Also updates
    /// `growth_bottom` for streaming and folding rows.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn apply_node_mask_and_row_fade(
        &self,
        i: usize,
        p: &rune_motion::Presented,
        r: [f32; 4],
        k: f32,
        row_mask: f32,
        growth_bottom: &mut Option<f32>,
        (clip, fade, fade_origin): (&mut [f32; 4], &mut [f32; 4], &mut [f32; 4]),
    ) -> Option<super::MixedMaskFade> {
        let split_edges = |outer_clip: [f32; 4],
                           outer_fade: [f32; 4],
                           outer_origin: [f32; 4],
                           next_clip: [f32; 4],
                           own_clip: [f32; 4],
                           own_origin: [f32; 4],
                           own: [f32; 4]|
         -> Option<super::MixedMaskFade> {
            let mask = crate::runtime::paint::soft_edges::mixed_fade_overlap_mask(
                outer_fade, outer_origin, next_clip, own_origin, own,
            );
            if mask == 0 {
                return None;
            }
            let (mut layer_clip, mut layer_fade, mut layer_origin) = (NO_CLIP, [0.0; 4], NO_CLIP);
            let (mut inner_clip, mut inner_fade, mut inner_origin) = (next_clip, outer_fade, outer_origin);
            for edge in 0..4 {
                if (mask & (1u8 << edge)) != 0 {
                    layer_clip[edge] = outer_clip[edge];
                    layer_fade[edge] = outer_fade[edge];
                    layer_origin[edge] = outer_origin[edge];
                    if own_clip[edge] != NO_CLIP[edge] {
                        inner_clip[edge] = own_clip[edge];
                    }
                    inner_fade[edge] = 0.0;
                    inner_origin[edge] = NO_CLIP[edge];
                }
            }
            inherit_fade(&mut inner_fade, &mut inner_origin, inner_clip, own_origin, own);
            Some(super::MixedMaskFade {
                outer_clip: layer_clip,
                outer_fade: layer_fade,
                outer_origin: layer_origin,
                inner_clip,
                inner_fade,
                inner_origin,
            })
        };
        let mut mixed = None;
        let mut mask_fea_bottom = 0.0_f32;
        if !p.mask.is_none() {
            let ins = p.mask.inset.0.map(|v| v * k);
            let fea = p.mask.feather.0.map(|v| (v * k).clamp(-65504.0, 65504.0));
            mask_fea_bottom = fea[3];
            let mask_rect = [r[0] + ins[0], r[1] + ins[1], r[2] - ins[2], r[3] - ins[3]];
            let next_clip = intersect(*clip, mask_rect);
            mixed = split_edges(*clip, *fade, *fade_origin, next_clip, mask_rect, mask_rect, fea);
            *clip = next_clip;
            inherit_fade(fade, fade_origin, *clip, mask_rect, fea);
        }
        if row_mask >= 0.0 {
            let row = &self.tree.nodes[i];
            let track = self.motion.grows.get(&row.id);
            let mut r = r;
            if let Some(g) = track { r[3] += g.text_lead() * k; }
            let mut next_clip = *clip;
            next_clip[3] = next_clip[3].min(r[3]);
            // A fold's lifted contents (`GrowTrack::hide_above`) never draw above its held header.
            let lift_top = self.paint.row_lifts.iter().any(|&(ri, _)| ri == i)
                .then(|| self.fold_lift_clip_top_px(i, r, k));
            if let Some(top) = lift_top {
                next_clip[1] = next_clip[1].max(top);
            }
            let fea = [0.0, 0.0, 0.0, self.growth_feather(i)];
            if let Some(mf) = mixed.as_mut() {
                if let Some(top) = lift_top {
                    mf.inner_clip[1] = mf.inner_clip[1].max(top);
                }
                let inner_next_bottom = mf.inner_clip[3].min(r[3]);
                let mut check_clip = mf.inner_clip;
                check_clip[3] = inner_next_bottom;
                if mf.outer_fade[3] == 0.0
                    && mask_fea_bottom == 0.0
                    && (crate::runtime::paint::soft_edges::mixed_fade_overlap_mask(
                        mf.inner_fade, mf.inner_origin, check_clip, r, fea,
                    ) & (1u8 << 3))
                        != 0
                {
                    mf.outer_clip[3] = clip[3];
                    mf.outer_fade[3] = mf.inner_fade[3];
                    mf.outer_origin[3] = mf.inner_origin[3];
                    mf.inner_clip[3] = r[3];
                    mf.inner_fade[3] = 0.0;
                    mf.inner_origin[3] = NO_CLIP[3];
                } else {
                    mf.inner_clip[3] = inner_next_bottom;
                }
                inherit_fade(&mut mf.inner_fade, &mut mf.inner_origin, mf.inner_clip, r, fea);
            } else {
                let own_clip = [NO_CLIP[0], lift_top.unwrap_or(NO_CLIP[1]), NO_CLIP[2], r[3]];
                mixed = split_edges(*clip, *fade, *fade_origin, next_clip, own_clip, r, fea);
            }
            *clip = next_clip;
            inherit_fade(fade, fade_origin, *clip, r, fea);
            if track.is_some_and(|g| g.streaming || g.paced() || g.glide().is_some()) {
                *growth_bottom = Some(growth_bottom.map_or(r[3], |outer| outer.min(r[3])));
            }
        }
        mixed
    }

    /// Opens a `LAYER_SCROLL_FADE_BLUR_PARAM` scope around viewport `i`'s scrolled children when
    /// at least one edge has active progressive blur this frame. Returns `true` if opened.
    #[allow(clippy::too_many_arguments)]
    fn maybe_open_scroll_fade_blur_layer(
        &mut self,
        i: usize,
        clip: [f32; 4],
        rounded: Option<([f32; 4], [f32; 4])>,
        blur_edges: [crate::render::ScrollFadeBlurEdge; 4],
        blur_fade: [f32; 4],
        blur_origin: [f32; 4],
        layers: &mut Vec<(usize, usize, usize)>,
    ) -> bool {
        if !(clip[2] > clip[0] && clip[3] > clip[1]) {
            return false;
        }
        let start_idx = self.instances.len();
        let Some(draw) = crate::render::LayerScrollFadeBlurDraw::new(start_idx as u32, clip, blur_edges) else {
            return false;
        };
        let rect = [clip[0], clip[1], clip[2] - clip[0], clip[3] - clip[1]];
        let mut marker = Instance::begin_layer(rect, clip, Default::default());
        marker.fade = crate::render::pack_fade(blur_fade, blur_origin, clip);
        if let Some((mask, radii)) = rounded && mask == clip {
            marker.round_clip_corners(radii);
        }
        marker.params[3] = crate::render::LAYER_SCROLL_FADE_BLUR_PARAM;
        marker.uv = crate::render::pack_u64_f32(draw.state_hash);
        layers.push((i, start_idx, self.surfaces.len()));
        self.instances.push(marker);
        self.paint.layer_scroll_fade_blurs.push(draw);
        true
    }

    /// Closes any open nested sticky exemption ranges whose owning sticky node is no longer an
    /// ancestor of `node_parent` (or all of them when `node_parent` is `None`).
    fn close_sfb_exempt_to_parent(&mut self, node_parent: Option<Option<usize>>) {
        while let Some(&(sticky_node, sfb_draw_idx, start, edge_mask)) = self.paint.open_sfb_exempt.last() {
            if let Some(target_parent) = node_parent {
                let mut parent = target_parent;
                while let Some(p) = parent && p != sticky_node {
                    parent = self.tree.nodes[p].parent();
                }
                if parent == Some(sticky_node) {
                    break;
                }
            }
            self.paint.open_sfb_exempt.pop();
            let end = self.instances.len() as u32;
            if end > start && let Some(draw) = self.paint.layer_scroll_fade_blurs.get_mut(sfb_draw_idx) {
                draw.exempt_ranges.push(crate::render::ScrollFadeExemptRange { start, end, edge_mask });
            }
        }
    }

    /// Closes layers outside `node_parent`, then closes any open scroll-fade-blur scope owned by
    /// `node_parent` before painting a sticky/overlay direct child `i`.
    #[inline(always)]
    fn close_layers_for_node(
        &mut self,
        i: usize,
        node_parent: Option<usize>,
        layers: &mut Vec<(usize, usize, usize)>,
        active_cache: &mut Option<ActiveCache>,
        glyph_count: &mut usize,
    ) {
        self.close_layers(Some(node_parent), layers, active_cache, glyph_count);
        self.close_scroll_fade_blur_before_sticky(i, node_parent, layers, active_cache, glyph_count);
    }

    /// When about to paint a sticky or overlay/modal/portal direct child of viewport `v`, closes
    /// `v`'s open scroll-fade-blur layer first so direct sticky children paint sharp outside the
    /// scope (matching both GPU and CPU degraded paths cleanly).
    fn close_scroll_fade_blur_before_sticky(
        &mut self,
        i: usize,
        node_parent: Option<usize>,
        layers: &mut Vec<(usize, usize, usize)>,
        active_cache: &mut Option<ActiveCache>,
        glyph_count: &mut usize,
    ) {
        let Some(v) = node_parent else { return };
        let Some(&(owner, start, surface_start)) = layers.last() else { return };
        if owner != v {
            return;
        }
        if self.instances.get(start).is_none_or(|inst| inst.params[3] != crate::render::LAYER_SCROLL_FADE_BLUR_PARAM) {
            return;
        }
        let n = &self.tree.nodes[i];
        let exempt_sibling = (self.tree.has_sticky && (self.sticky_y_of(i).is_some() || self.sticky_x_of(i).is_some()))
            || (self.tree.has_above && n.above.is_some())
            || n.handlers.get().is_some_and(|h| h.modal.is_some())
            || (self.tree.has_portal && n.portal_meta().is_some());
        if !exempt_sibling {
            return;
        }
        layers.pop();
        let mut sink = super::LayerSink {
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
        self.paint.close_one_layer(&mut sink, start, surface_start);
    }

    /// Records a nested sticky descendant (inside a non-sticky wrapper under viewport `v`) as an
    /// exempt sharp range on `v`'s open scroll-fade-blur layer when no isolating layer sits
    /// between `v` and `i`.
    fn note_nested_sticky_sfb_exempt(
        &mut self,
        i: usize,
        viewport: Option<usize>,
        slot: usize,
        layers: &[(usize, usize, usize)],
    ) {
        let Some(v) = viewport else { return };
        let Some(&(owner, start, _)) = layers.last() else { return };
        if owner != v {
            return;
        }
        if self.instances.get(start).is_none_or(|inst| inst.params[3] != crate::render::LAYER_SCROLL_FADE_BLUR_PARAM) {
            return;
        }
        let Some(draw_idx) = self.paint.layer_scroll_fade_blurs.iter().rposition(|d| d.layer_instance as usize == start) else {
            return;
        };
        let bit = 1u8 << slot;
        if let Some(last) = self.paint.open_sfb_exempt.last_mut() && last.0 == i && last.1 == draw_idx {
            last.3 |= bit;
        } else {
            self.paint.open_sfb_exempt.push((i, draw_idx, self.instances.len() as u32, bit));
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildLayersScrollFadeBlurCoreExt {
    fn maybe_isolate_mixed_fade_layer(&mut self, i: usize, bounds: [f32; 4], allow_layer: bool, next_clip: [f32; 4], inner_origin: [f32; 4], own: [f32; 4], arg0: (&mut [f32; 4], &mut [f32; 4], &mut [f32; 4]), layers: &mut Vec<(usize, usize, usize)>) -> u8;
    fn apply_child_clip_fade(&mut self, i: usize, bounds: [f32; 4], axes: crate::el::ClipAxes, f: [f32; 4], rs: [f32; 4], k: f32, bottom: f32, skip_clip: bool, allow_layer: bool, allow_sfb: bool, rounded: Option<([f32; 4], [f32; 4])>, arg0: (&mut [f32; 4], &mut [f32; 4], &mut [f32; 4]), layers: &mut Vec<(usize, usize, usize)>) -> [f32; 4];
    fn apply_node_mask_and_row_fade(&self, i: usize, p: &rune_motion::Presented, r: [f32; 4], k: f32, row_mask: f32, growth_bottom: &mut Option<f32>, arg0: (&mut [f32; 4], &mut [f32; 4], &mut [f32; 4])) -> Option<super::MixedMaskFade>;
    fn maybe_open_scroll_fade_blur_layer(&mut self, i: usize, clip: [f32; 4], rounded: Option<([f32; 4], [f32; 4])>, blur_edges: [crate::render::ScrollFadeBlurEdge; 4], blur_fade: [f32; 4], blur_origin: [f32; 4], layers: &mut Vec<(usize, usize, usize)>) -> bool;
    fn close_sfb_exempt_to_parent(&mut self, node_parent: Option<Option<usize>>);
    fn close_layers_for_node(&mut self, i: usize, node_parent: Option<usize>, layers: &mut Vec<(usize, usize, usize)>, active_cache: &mut Option<ActiveCache>, glyph_count: &mut usize);
    fn close_scroll_fade_blur_before_sticky(&mut self, i: usize, node_parent: Option<usize>, layers: &mut Vec<(usize, usize, usize)>, active_cache: &mut Option<ActiveCache>, glyph_count: &mut usize);
    fn note_nested_sticky_sfb_exempt(&mut self, i: usize, viewport: Option<usize>, slot: usize, layers: &[(usize, usize, usize)]);
}