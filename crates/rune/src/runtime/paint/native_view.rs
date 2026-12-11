//! Per-frame collection of visible `El::native_view` placements in physical device pixels.

use super::*;
use crate::native_view::NativeViewDraw;

/// Intersects two `[x0, y0, x1, y1]` edge boxes.
#[inline]
fn intersect_edges(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ]
}

impl RuntimeCore {
    /// Visible `El::native_view` elements of the last built frame, in paint order and physical pixels.
    #[inline]
    pub(crate) fn native_views(&self) -> &[NativeViewDraw] {
        self.paint.native_views()
    }

    /// Computes physical-pixel rect, effective rectangular clip (including scroll/ancestor clips
    /// and window viewport), corner radius, opacity, and `inert` flag for a painted
    /// `El::native_view` node, pushing a [`NativeViewDraw`] when visible and not covered by an
    /// active modal.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_native_view_draw(
        &mut self,
        i: usize,
        r: [f32; 4],
        radii: [f32; 4],
        effective_opacity: f32,
        pinh_clip: [f32; 4],
        content_clip: [f32; 4],
        vp: [f32; 4],
        turned: Option<([f32; 4], [f32; 4])>,
    ) {
        let Some(nv) = self.tree.nodes[i].native_view.as_ref() else {
            return;
        };
        // A native subview composites above CAMetalLayer, so omit draws for unmounting/exiting
        // subtrees (including dismissed modals) and nodes covered by an active modal.
        if self.tree.nodes[i].hidden() || self.subtree_exiting(i) || !self.modal_member(i) {
            return;
        }
        let n = &self.tree.nodes[i];
        let id = n.id;
        let view_id = nv.id();
        let weak = nv.downgrade();
        let continuous = n.vis_flags.continuous_corners();
        let inert = n.inert();
        let ignores_invert_colors = n.ignores_invert_colors();
        let paint_alpha = n.vis.paint_alpha;
        let opacity = (effective_opacity * self.tree.effective_layer_opacity(i) * paint_alpha)
            .clamp(0.0, 1.0);
        if opacity <= 0.001 {
            return;
        }
        let (w, h) = ((r[2] - r[0]).max(0.0), (r[3] - r[1]).max(0.0));
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let (box_edges, hard_clip) = match turned {
            Some((bbox, outer_clip)) => (bbox, intersect_edges(outer_clip, vp)),
            None => (
                r,
                intersect_edges(intersect_edges(pinh_clip, content_clip), vp),
            ),
        };
        let visible = intersect_edges(box_edges, hard_clip);
        if visible[2] <= visible[0] || visible[3] <= visible[1] {
            return;
        }
        let clip_cuts = visible[0] > box_edges[0] + 0.01
            || visible[1] > box_edges[1] + 0.01
            || visible[2] < box_edges[2] - 0.01
            || visible[3] < box_edges[3] - 0.01;
        let clip = clip_cuts.then_some([
            visible[0],
            visible[1],
            visible[2] - visible[0],
            visible[3] - visible[1],
        ]);
        let radius = crate::system_material::clamp_radius(radii.map(f32::abs), w, h);
        self.paint.push_native_view(NativeViewDraw {
            id,
            view_id,
            rect: [r[0], r[1], w, h],
            clip,
            radius,
            continuous,
            opacity,
            inert,
            ignores_invert_colors,
            occluders: Vec::new(),
            weak,
        });
    }

    /// Populates [`NativeViewDraw::occluders`] for every recorded native view once the frame's
    /// full paint order, `El::help` tooltips, and active in-app drag preview have finished.
    ///
    /// Returns immediately in O(1) when the frame contains no native views.
    pub(super) fn resolve_native_view_occluders(&mut self) {
        let len = self.paint.native_views().len();
        if len == 0 {
            return;
        }
        let s = self.env.scale;
        if !s.is_finite() || s <= 0.0 {
            return;
        }
        let mut resolved = Vec::with_capacity(len);
        for idx in 0..len {
            let draw = &self.paint.native_views()[idx];
            let occs = self
                .tree
                .node_index
                .get(&draw.id)
                .copied()
                .map(|node_idx| {
                    let vis = draw.clip.unwrap_or(draw.rect);
                    let target_vis = [
                        vis[0] / s,
                        vis[1] / s,
                        (vis[0] + vis[2]) / s,
                        (vis[1] + vis[3]) / s,
                    ];
                    let mut list = self.drawn_above_node(node_idx, target_vis);
                    for occ in &mut list {
                        occ.rect = occ.rect.map(|v| v * s);
                        occ.radii = occ.radii.map(|v| v * s);
                    }
                    list
                })
                .unwrap_or_default();
            resolved.push(occs);
        }
        for (draw, occs) in self.paint.native_views_mut().iter_mut().zip(resolved) {
            draw.occluders = occs;
        }
    }
}
