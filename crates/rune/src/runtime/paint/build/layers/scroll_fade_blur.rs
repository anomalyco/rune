//! Paint-time scope emission and sticky-subtree exemption tracking for
//! [`ScrollFade::blur`](crate::ScrollFade::blur).

use super::super::*;

impl RuntimeCore {
    /// Resolves viewport `i`'s scroll-edge fade and, when `allow_layer` is true and progressive
    /// blur is active, opens its `LAYER_SCROLL_FADE_BLUR_PARAM` scope.
    ///
    /// Whenever the blur layer is not opened (inside `El::cache`, frame snapshots, skipped/hidden
    /// subtrees, empty clips, or `LayerScrollFadeBlurDraw::new` returning `None`), restores the
    /// alpha fade ramps onto `(own, origin)` so blurred edges never drop to a hard clip.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime::paint::build) fn resolve_scroll_fade_with_blur(
        &mut self,
        i: usize,
        f: [f32; 4],
        r: [f32; 4],
        k: f32,
        bottom: f32,
        clip: [f32; 4],
        rounded: Option<([f32; 4], [f32; 4])>,
        allow_layer: bool,
        layers: &mut Vec<(usize, usize, usize)>,
    ) -> ([f32; 4], [f32; 4]) {
        if !allow_layer {
            return self.scroll_edge_fade(i, f, r, k, bottom);
        }
        let (mut own, mut origin, blur_spec) = self.scroll_edge_fade_with_blur(i, f, r, k, bottom);
        if let Some((blur_edges, blur_fade, blur_origin)) = blur_spec
            && !self.maybe_open_scroll_fade_blur_layer(i, clip, rounded, blur_edges, blur_fade, blur_origin, layers)
        {
            for edge in 0..4 {
                if blur_fade[edge] != 0.0 {
                    own[edge] = blur_fade[edge];
                    origin[edge] = blur_origin[edge];
                }
            }
        }
        (own, origin)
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