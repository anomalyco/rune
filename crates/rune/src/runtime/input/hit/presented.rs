//! Global painter-order hit-testing merging base non-retained `HitState::hits` with live
//! independently presented retained layers resolved from the exact `PresentedFrame` shown to the
//! user at `present_event_time_s()`, yielding to higher-z normal UI, popovers, portals, and modals.

use std::ops::ControlFlow;

use rune_motion::{NodeId, Vec2};

use crate::present::HitQuery;
use crate::runtime::RuntimeCore;

impl RuntimeCore {
    /// Shifts base node edges `[x0, y0, x1, y1]` by the active `PresentedFrame` offset when node
    /// `i` lives inside an eligible retained layer (single null check when unused).
    #[inline]
    pub(in crate::runtime) fn offset_rect_for_presented(&self, i: usize, r: [f32; 4]) -> [f32; 4] {
        let Some(bridge) = self.paint.present.as_deref() else {
            return r;
        };
        if !bridge.has_active_layers() {
            return r;
        }
        let Some(delta) =
            bridge.presented_node_offset(self.tree.nodes[i].id, self.present_event_time_s())
        else {
            return r;
        };
        [
            r[0] + delta.x,
            r[1] + delta.y,
            r[2] + delta.x,
            r[3] + delta.y,
        ]
    }

    /// Shifts base node origin `(x0, y0)` by the active `PresentedFrame` offset when node `i`
    /// lives inside an eligible retained layer (single null check when unused).
    #[inline]
    pub(in crate::runtime) fn presented_origin_for(&self, i: usize, x0: f32, y0: f32) -> [f32; 2] {
        let Some(bridge) = self.paint.present.as_deref() else {
            return [x0, y0];
        };
        if !bridge.has_active_layers() {
            return [x0, y0];
        }
        let Some(delta) =
            bridge.presented_node_offset(self.tree.nodes[i].id, self.present_event_time_s())
        else {
            return [x0, y0];
        };
        [x0 + delta.x, y0 + delta.y]
    }

    /// Walks merged normal UI hits and retained `PresentedFrame::hit_order` entries at `(x, y)` in
    /// exact reverse (front-to-back) global painter z-order, honoring `overlay_occluders` and
    /// validating live target/layer generations.
    pub(in crate::runtime::input::hit) fn find_hit_with_presented<T>(
        &self,
        x: f32,
        y: f32,
        mut f: impl FnMut(usize, NodeId, [f32; 4]) -> Option<T>,
    ) -> Option<T> {
        let slice = &self.hit.hits;
        let base_len = slice.len();
        let Some(bridge) = self.paint.present.as_deref() else {
            return slice
                .iter()
                .enumerate()
                .rev()
                .find_map(|(k, &(id, r))| f(k, id, r));
        };
        let point = Vec2::new(x, y);
        let query = HitQuery::hover(point, self.present_event_time_s());
        let selected = bridge.select_frame_for_query(&query).ok();

        for base_idx in (0..=base_len).rev() {
            if let Some((ref frame, _, ref targets)) = selected {
                let reg = targets.as_ref();
                for entry in &frame.hit_order {
                    if !entry.clipped_rect.contains(point) {
                        continue;
                    }
                    let Some(content) = bridge.content_for(entry.layer) else {
                        continue;
                    };
                    if content.hit_slot.min(base_len) != base_idx {
                        continue;
                    }
                    if content.is_occluded_at(point) {
                        continue;
                    }
                    if reg
                        .check_layer(entry.layer, entry.layer_generation)
                        .is_err()
                        || reg
                            .check_target(entry.target, entry.target_generation)
                            .is_err()
                    {
                        continue;
                    }
                    if let Some(out) =
                        f(base_idx, NodeId(entry.target.0), entry.clipped_rect.edges())
                    {
                        return Some(out);
                    }
                }
            }
            if base_idx > 0 {
                let k = base_idx - 1;
                let (id, r) = slice[k];
                if let Some(out) = f(k, id, r) {
                    return Some(out);
                }
            }
        }
        None
    }

    /// Visits merged normal UI hits and retained `PresentedFrame::hit_order` entries at `(x, y)`
    /// in exact reverse (front-to-back) global painter z-order until `Break`.
    pub(in crate::runtime::input::hit) fn for_each_hit_rev_with_presented(
        &self,
        x: f32,
        y: f32,
        mut f: impl FnMut(NodeId, [f32; 4]) -> ControlFlow<()>,
    ) {
        let _ = self.find_hit_with_presented(x, y, |_, id, r| match f(id, r) {
            ControlFlow::Continue(()) => None,
            ControlFlow::Break(()) => Some(()),
        });
    }

    /// Visits merged normal UI hits and retained `PresentedFrame::hit_order` entries at `(x, y)`
    /// in ascending (back-to-front) global painter z-order.
    pub(in crate::runtime::input::hit) fn for_each_hit_with_presented(
        &self,
        x: f32,
        y: f32,
        mut f: impl FnMut(NodeId, [f32; 4]),
    ) {
        let slice = &self.hit.hits;
        let base_len = slice.len();
        let Some(bridge) = self.paint.present.as_deref() else {
            for &(id, r) in slice {
                f(id, r);
            }
            return;
        };
        let point = Vec2::new(x, y);
        let query = HitQuery::hover(point, self.present_event_time_s());
        let selected = bridge.select_frame_for_query(&query).ok();

        for base_idx in 0..=base_len {
            if let Some((ref frame, _, ref targets)) = selected {
                let reg = targets.as_ref();
                for entry in frame.hit_order.iter().rev() {
                    if !entry.clipped_rect.contains(point) {
                        continue;
                    }
                    let Some(content) = bridge.content_for(entry.layer) else {
                        continue;
                    };
                    if content.hit_slot.min(base_len) != base_idx {
                        continue;
                    }
                    if content.is_occluded_at(point) {
                        continue;
                    }
                    if reg
                        .check_layer(entry.layer, entry.layer_generation)
                        .is_err()
                        || reg
                            .check_target(entry.target, entry.target_generation)
                            .is_err()
                    {
                        continue;
                    }
                    f(NodeId(entry.target.0), entry.clipped_rect.edges());
                }
            }
            if base_idx < base_len {
                let (id, r) = slice[base_idx];
                f(id, r);
            }
        }
    }

    /// Checks whether a retained layer target `id` is currently hit at `(x, y)` in the presented
    /// frame (returning `Some(true)` if hit and unoccluded, `Some(false)` if owned by a live
    /// retained layer but missed/occluded, or `None` if `id` is not a retained target).
    pub(in crate::runtime::input::hit) fn has_retained_node_hit_at(
        &self,
        id: NodeId,
        x: f32,
        y: f32,
    ) -> Option<bool> {
        let bridge = self.paint.present.as_deref()?;
        let content = bridge
            .contents
            .iter()
            .find(|c| c.targets.iter().any(|t| t.node_id == id))?;
        let point = Vec2::new(x, y);
        if content.is_occluded_at(point) {
            return Some(false);
        }
        let query = HitQuery::release(point, self.present_event_time_s());
        let Ok((frame, _, targets)) = bridge.select_frame_for_query(&query) else {
            return Some(false);
        };
        let reg = targets.as_ref();
        let hit = frame.hit_order.iter().any(|entry| {
            entry.target.0 == id.0
                && entry.layer == content.layer_id
                && entry.clipped_rect.contains(point)
                && reg.check_layer(entry.layer, entry.layer_generation).is_ok()
                && reg
                    .check_target(entry.target, entry.target_generation)
                    .is_ok()
        });
        Some(hit)
    }
}
