//! Front-to-back point hit testing for [`IosTreeState`] backing UIKit's public
//! `-[NSObject(UIAccessibilityHitTest) accessibilityHitTest:withEvent:]` (iOS 18+).

use rune_a11y::{FilterResult, NodeId, Point};

use super::super::{IosFrame, mul_affine};
use super::IosTreeState;
use crate::a11y::tree::{ANNOUNCER, element_id};
use crate::runtime::RuntimeCore;

#[inline]
fn frame_contains(frame: IosFrame, x: f64, y: f64) -> bool {
    !frame.is_empty()
        && x >= frame.x
        && x < frame.x + frame.width
        && y >= frame.y
        && y < frame.y + frame.height
}

impl IosTreeState {
    /// Returns the frontmost exposed iOS accessibility element containing `(x, y)` in `RuneView`'s
    /// logical point coordinate space (already scaled by `zoom`, excluding `window_scale`).
    ///
    /// Traverses the canonical [`rune_a11y::A11yTree`] in reverse child order (last-painted
    /// sibling and deepest descendant first), respecting `clips_children()` and inverse affine
    /// transforms. Only nodes currently exported in [`Self::elements`] (and not clipped empty) are
    /// returned so the result always reports `isAccessibilityElement == YES`.
    #[inline]
    #[doc(hidden)]
    pub fn hit_test(&self, x: f64, y: f64) -> Option<NodeId> {
        self.hit_test_in_runtime(x, y, None)
    }

    /// Like [`Self::hit_test`], but also honours `rt`'s non-empty `layer_paint_order()` when
    /// `El::paint_order`, `.raise()`, sticky headers, anchored overlays, or portals lift an
    /// earlier tree node above a later sibling.
    #[doc(hidden)]
    pub fn hit_test_in_runtime(
        &self,
        x: f64,
        y: f64,
        rt: Option<&RuntimeCore>,
    ) -> Option<NodeId> {
        if !x.is_finite() || !y.is_finite() || self.elements.is_empty() {
            return None;
        }
        let zoom = self.last_zoom.unwrap_or(1.0);
        let root_point = Point::new(x / zoom, y / zoom);
        if !root_point.is_finite() {
            return None;
        }
        let shared = self.shared.as_ref()?;
        let tree = shared.read();
        if tree.is_empty() {
            return None;
        }
        let filter = |n: &rune_a11y::NodeRef<'_>| {
            let id = n.id();
            if id == ANNOUNCER || (!n.is_root() && n.data().is_hidden()) {
                return FilterResult::ExcludeSubtree;
            }
            if let Some(&idx) = self.index_by_node.get(&id.0)
                && !self.element_ctx[idx].clipped_empty
            {
                return FilterResult::Include;
            }
            FilterResult::ExcludeNode
        };

        if let Some(rt) = rt {
            let order = rt.paint.layer_paint_order();
            if !order.is_empty() {
                let view_pt = Point::new(x, y);
                for &slot in order.iter().rev() {
                    let Some(rt_node) = rt.tree.get_node(slot as usize) else {
                        continue;
                    };
                    let ak_id = element_id(rt_node.id);
                    let Some(&idx) = self.index_by_node.get(&ak_id.0) else {
                        continue;
                    };
                    let ctx = self.element_ctx[idx];
                    if ctx.clipped_empty || !frame_contains(self.elements[idx].frame, x, y) {
                        continue;
                    }
                    let Some(node_ref) = tree.node_by_id(ak_id) else {
                        continue;
                    };
                    let full = mul_affine(ctx.parent_transform, node_ref.direct_transform());
                    let local_pt = full.inverse() * view_pt;
                    if let Some(hit) = node_ref.node_at_point(local_pt, &filter) {
                        return Some(hit.id());
                    }
                }
            }
        }

        tree.root().node_at_point(root_point, &filter).map(|n| n.id())
    }
}
