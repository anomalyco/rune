//! Paint-time scope emission and sticky-subtree exemption tracking for
//! [`ScrollFade::blur`](crate::ScrollFade::blur).

use super::super::*;

impl RuntimeCore {
    /// When `own` (anchored at `inner_origin`) overlaps an active inherited `fade` (anchored at
    /// `fade_origin`) inside `next_clip` with a different ramp-curve tag (smoothstep, linear, or
    /// explicit stops), isolates the inherited fade onto an enclosing `KIND_LAYER` so both ramps
    /// evaluate independently (`alpha_outer * alpha_inner`) with zero discontinuity across
    /// `d_out == w` or `d_in == o`. Returns `true` when the layer was opened and the outer clip
    /// and fade were consumed onto it.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    pub(in crate::runtime::paint::build) fn maybe_isolate_mixed_fade_layer(
        &mut self,
        i: usize,
        bounds: [f32; 4],
        allow_layer: bool,
        next_clip: [f32; 4],
        inner_origin: [f32; 4],
        own: [f32; 4],
        (clip, fade, fade_origin, rounded): (
            &mut [f32; 4],
            &mut [f32; 4],
            &mut [f32; 4],
            &mut Option<([f32; 4], [f32; 4])>,
        ),
        layers: &mut Vec<(usize, usize, usize)>,
    ) -> bool {
        if !allow_layer
            || self.paint.is_snapshot()
            || !(next_clip[2] > next_clip[0] && next_clip[3] > next_clip[1])
            || !(clip[2] > clip[0] && clip[3] > clip[1])
            || !crate::runtime::paint::soft_edges::mixed_fade_overlap(*fade, *fade_origin, next_clip, inner_origin, own)
        {
            return false;
        }
        let start_idx = self.instances.len();
        let mut marker = Instance::begin_layer(bounds, *clip, Default::default());
        marker.fade = crate::render::pack_fade(*fade, *fade_origin, *clip);
        if let Some((mask, radii)) = *rounded && mask == *clip {
            marker.round_clip_corners(radii);
            *rounded = None;
        }
        layers.push((i, start_idx, self.surfaces.len()));
        self.instances.push(marker);
        *clip = NO_CLIP;
        *fade = [0.0; 4];
        *fade_origin = NO_CLIP;
        true
    }

    /// Intersects `clip` with child clip rect `rs`, opens an enclosing `KIND_LAYER` when an
    /// active inherited soft fade overlaps `own` with a different curve tag, opens any active
    /// `ScrollFade::blur` layer, and updates `(clip, fade, fade_origin, rounded)`. Returns the
    /// resolved `own` child fade widths.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    pub(in crate::runtime::paint::build) fn apply_child_clip_fade(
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
        (clip, fade, fade_origin, rounded): (
            &mut [f32; 4],
            &mut [f32; 4],
            &mut [f32; 4],
            &mut Option<([f32; 4], [f32; 4])>,
        ),
        layers: &mut Vec<(usize, usize, usize)>,
    ) -> [f32; 4] {
        let next_clip = if skip_clip { *clip } else { axes.intersect(*clip, rs) };
        let (mut own, mut origin, blur_spec) = if allow_sfb {
            self.scroll_edge_fade_with_blur(i, f, rs, k, bottom)
        } else {
            let (own, origin) = self.scroll_edge_fade(i, f, rs, k, bottom);
            (own, origin, None)
        };
        let mut isolated = self.maybe_isolate_mixed_fade_layer(
            i, bounds, allow_layer, next_clip, origin, own,
            (clip, fade, fade_origin, rounded), layers,
        );
        if let Some((blur_edges, blur_fade, blur_origin)) = blur_spec {
            let sfb_clip = if isolated {
                if skip_clip { NO_CLIP } else { axes.intersect(NO_CLIP, rs) }
            } else {
                next_clip
            };
            if !self.maybe_open_scroll_fade_blur_layer(i, sfb_clip, *rounded, blur_edges, blur_fade, blur_origin, layers) {
                for edge in 0..4 {
                    if blur_fade[edge] != 0.0 {
                        own[edge] = blur_fade[edge];
                        origin[edge] = blur_origin[edge];
                    }
                }
                if !isolated {
                    isolated = self.maybe_isolate_mixed_fade_layer(
                        i, bounds, allow_layer, next_clip, origin, own,
                        (clip, fade, fade_origin, rounded), layers,
                    );
                }
            }
        }
        if isolated {
            *clip = if skip_clip { NO_CLIP } else { axes.intersect(NO_CLIP, rs) };
            *fade = own;
            *fade_origin = origin;
        } else {
            *clip = next_clip;
            inherit_fade(fade, fade_origin, *clip, origin, own);
        }
        own
    }

    /// Applies `p.mask` and `row_mask` clip/fade ramps onto `(clip, fade, fade_origin)`, returning
    /// a deferred `MixedMaskFade` split when either ramp overlaps an active ancestor soft fade
    /// with a different curve tag. Also updates `growth_bottom` for streaming/paced growth rows.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime::paint::build) fn apply_node_mask_and_row_fade(
        &self,
        i: usize,
        p: &rune_motion::Presented,
        r: [f32; 4],
        k: f32,
        row_mask: f32,
        growth_card_clamped: bool,
        pcold_growth_bottom: Option<f32>,
        growth_bottom: &mut Option<f32>,
        (clip, fade, fade_origin): (&mut [f32; 4], &mut [f32; 4], &mut [f32; 4]),
    ) -> Option<super::MixedMaskFade> {
        let mut mixed = None;
        if !p.mask.is_none() {
            let ins = p.mask.inset.0.map(|v| v * k);
            let fea = p.mask.feather.0.map(|v| (v * k).clamp(-65504.0, 65504.0));
            let mask_rect = [r[0] + ins[0], r[1] + ins[1], r[2] - ins[2], r[3] - ins[3]];
            let next_clip = intersect(*clip, mask_rect);
            if crate::runtime::paint::soft_edges::mixed_fade_overlap(*fade, *fade_origin, next_clip, mask_rect, fea) {
                mixed = Some(super::MixedMaskFade {
                    outer_clip: *clip,
                    outer_fade: *fade,
                    outer_origin: *fade_origin,
                    inner_clip: mask_rect,
                    inner_fade: fea,
                    inner_origin: mask_rect,
                });
            }
            *clip = next_clip;
            inherit_fade(fade, fade_origin, *clip, mask_rect, fea);
        }
        if row_mask >= 0.0 {
            let mut next_clip = *clip;
            next_clip[3] = next_clip[3].min(r[3]);
            // A fold's lifted contents (`GrowTrack::hide_above`) never draw above its top.
            let lift_top = self.paint.row_lifts.iter().any(|&(ri, _)| ri == i);
            if lift_top {
                next_clip[1] = next_clip[1].max(r[1]);
            }
            let fea = [0.0, 0.0, 0.0, self.growth_feather(i)];
            if let Some(mf) = mixed.as_mut() {
                mf.inner_clip[3] = mf.inner_clip[3].min(r[3]);
                if lift_top {
                    mf.inner_clip[1] = mf.inner_clip[1].max(r[1]);
                }
                inherit_fade(&mut mf.inner_fade, &mut mf.inner_origin, mf.inner_clip, r, fea);
            } else if crate::runtime::paint::soft_edges::mixed_fade_overlap(*fade, *fade_origin, next_clip, r, fea) {
                mixed = Some(super::MixedMaskFade {
                    outer_clip: *clip,
                    outer_fade: *fade,
                    outer_origin: *fade_origin,
                    inner_clip: [NO_CLIP[0], if lift_top { r[1] } else { NO_CLIP[1] }, NO_CLIP[2], r[3]],
                    inner_fade: fea,
                    inner_origin: r,
                });
            }
            *clip = next_clip;
            inherit_fade(fade, fade_origin, *clip, r, fea);
            let id = self.tree.nodes[i].id;
            if self.motion.grows.get(&id).is_some_and(|g| g.streaming || g.paced()) {
                *growth_bottom = Some(r[3]);
            }
        }
        if growth_card_clamped {
            // Keep the bordered card's rounded bottom edge crisp and 100% opaque at `r[3]`
            // instead of fading its side borders off into space.
            fade[3] = 0.0;
            if let Some(mf) = mixed.as_mut() {
                mf.inner_fade[3] = 0.0;
                if mf.inner_fade == [0.0; 4] {
                    mixed = None;
                }
            }
            if let Some(gb) = pcold_growth_bottom && r[3] <= gb + 1.0 {
                clip[3] = clip[3].max(r[3] + 1.0);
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
    pub(in crate::runtime::paint::build) fn close_sfb_exempt_to_parent(&mut self, node_parent: Option<Option<usize>>) {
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
    pub(in crate::runtime::paint::build) fn close_layers_for_node(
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
    pub(in crate::runtime::paint::build) fn close_scroll_fade_blur_before_sticky(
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
    pub(in crate::runtime::paint::build) fn note_nested_sticky_sfb_exempt(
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