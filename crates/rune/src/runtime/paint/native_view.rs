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
            weak,
        });
    }
}
