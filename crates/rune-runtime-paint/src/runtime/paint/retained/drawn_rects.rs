//! Quiet `El::drawn_rect_into` synchronization, `O(1)` IEEE-754 `f64` scroll-threshold interval
//! computation, and observer report-state verification for [`crate::El::retained_layer`].

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use rune_motion::{NodeId, Vec2};

use crate::present::{
    OpenRetainedCapture, PosePlan, PoseRejectReason, PresentBridge, PropertyUpdate,
};
use crate::runtime::RuntimeCore;

#[inline]
fn f64_to_ordered_u64(x: f64) -> u64 {
    let bits = x.to_bits();
    if (bits >> 63) == 0 {
        bits | (1u64 << 63)
    } else {
        !bits
    }
}

#[inline]
fn ordered_u64_to_f64(u: u64) -> f64 {
    let bits = if (u >> 63) != 0 {
        u & !(1u64 << 63)
    } else {
        !u
    };
    f64::from_bits(bits)
}

/// Computes the exact IEEE-754 `f64` threshold boundary `cut` in `O(1)` (`<= 64` fixed binary
/// search steps over ordered finite `f64` bit patterns — never walking ULPs linearly) such that
/// for every finite `y: f64`, `(scroll_max_y - y > thresh) == (y < cut)`.
#[inline]
#[doc(hidden)] pub fn far_from_bottom_offset_cut(scroll_max_y: f64, thresh: f64) -> f64 {
    let is_far = |y: f64| scroll_max_y - y > thresh;
    if !is_far(-f64::MAX) {
        return f64::NEG_INFINITY;
    }
    if is_far(f64::MAX) {
        return f64::INFINITY;
    }
    let mut lo = f64_to_ordered_u64(-f64::MAX);
    let mut hi = f64_to_ordered_u64(f64::MAX);
    while hi - lo > 1 {
        let mid = lo + ((hi - lo) >> 1);
        if is_far(ordered_u64_to_f64(mid)) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    ordered_u64_to_f64(hi)
}

#[inline]
fn visit_preorder_sticky_descendants<E>(
    indices: &[usize],
    viewport_idx: usize,
    is_descendant: impl Fn(usize) -> bool,
    mut visit: impl FnMut(usize) -> Result<(), E>,
) -> Result<(), E> {
    // `InputIndices::preorder` (`F_NON_PREORDER` clear) guarantees topological order
    // (`parent < node_idx`), so all descendants have `j > viewport_idx`, but subtrees are not
    // guaranteed contiguous because exiting nodes append to the tail. Filter instead of breaking.
    let start = indices.partition_point(|&j| j <= viewport_idx);
    for &j in &indices[start..] {
        if is_descendant(j) {
            visit(j)?;
        }
    }
    Ok(())
}

/// Visits sticky descendant node indices (`n.sticky.is_some()`) strictly below `viewport_idx`.
///
/// Uses `StickyIndex` when the cached index matches `(nodes_gen, len, ptr)`: when `preorder` is
/// set (`F_NON_PREORDER` clear, meaning `parent < node_idx` topological order), binary-searches
/// past `viewport_idx` and filters the remaining indexed slots with
/// `rt.is_descendant_of(j, viewport_idx)` without breaking so exiting tail descendants are kept;
/// otherwise scans all indexed sticky slots and filters with
/// `j != viewport_idx && rt.tree.contains_descendant(viewport_idx, j)`. Falls back to the
/// `(viewport_idx + 1)..nodes.len()` prefix scan when `indices_for` returns `None`.
#[inline]
pub(super) fn for_each_sticky_descendant<E>(
    rt: &RuntimeCore,
    viewport_idx: usize,
    mut visit: impl FnMut(usize) -> Result<(), E>,
) -> Result<(), E> {
    let nodes = &rt.tree.nodes;
    if let Some(indices) = rt.scroll.sticky_nodes.indices_for(rt.tree.nodes_gen(), nodes) {
        if rt.tree.fresh_input_indices().is_some_and(|idx| idx.preorder) {
            return visit_preorder_sticky_descendants(
                indices,
                viewport_idx,
                |j| rt.is_descendant_of(j, viewport_idx),
                visit,
            );
        }
        for &j in indices {
            if j != viewport_idx && rt.tree.contains_descendant(viewport_idx, j) {
                visit(j)?;
            }
        }
        return Ok(());
    }
    for j in (viewport_idx + 1)..nodes.len() {
        if !rt.is_descendant_of(j, viewport_idx) {
            break;
        }
        if nodes[j].sticky.is_none() {
            continue;
        }
        visit(j)?;
    }
    Ok(())
}

impl PaintRetainedDrawnRectsCoreExt for RuntimeCore {
    /// Returns the baked scroll offset at capture time for node `root_node`: if `root_node` is a
    /// real scroll viewport, aligns each axis with the actual scroll pose baked into child
    /// instances at `self.env.scale`; otherwise uses `spec.scroll.initial_offset` (or `Vec2::ZERO`).
    #[inline]
    fn baked_scroll_offset_for_capture(
        &self,
        root_node: NodeId,
        spec: &crate::present::RetainedLayerSpec,
    ) -> Vec2 {
        if let Some(st) = self.scroll.scrolls.get(&root_node) {
            // Match the exact drawn scroll pose baked into child instances in `finish.rs:249-302`.
            let raw_y = match st.drawn {
                crate::runtime::PixelHold::Unseen => st.offset as f32,
                _ => st.drawn.y() as f32,
            };
            let raw_x = if st.drawn_x != 0.0 || st.x.offset == 0.0 {
                st.drawn_x
            } else {
                st.x.offset as f32
            };
            let s = self.env.scale;
            if !(s.is_finite() && s > 0.0) {
                return Vec2::new(raw_x, raw_y);
            }
            let (rigid_corr, rigid_gliding) = self
                .tree
                .node_index
                .get(&root_node)
                .and_then(|&idx| self.paint.inh_scratch.get(idx))
                .map_or(([0.0; 2], [false; 2]), |inh| {
                    let c = self.paint.inh_cold_of(inh);
                    (c.rigid_corr, c.rigid_gliding)
                });
            let rigid = [
                crate::runtime::paint::pixel_snap::quantize_px(-raw_x * s),
                crate::runtime::paint::pixel_snap::quantize_px(-raw_y * s),
            ];
            let eff_shift = crate::runtime::paint::pixel_snap::rigid_shift_px(
                rigid,
                rigid_corr,
                rigid_gliding,
            );
            Vec2::new(-eff_shift[0] / s + 0.0, -eff_shift[1] / s + 0.0)
        } else {
            spec.scroll.map_or(Vec2::ZERO, |sc| sc.initial_offset)
        }
    }

    /// Updates every captured descendant read-only `El::drawn_rect_into` target inside active
    /// retained layers to match `frame` (and optional `plan` projection) at effective device scale
    /// via `Live::store_quiet` (zero `live_pending` wakes).
    fn sync_captured_drawn_rects_for_frame(
        &self,
        frame: &crate::present::PresentedFrame,
        plan: Option<&PosePlan>,
    ) {
        let Some(keep) = self.paint.keep.get() else {
            return;
        };
        let s = if self.env.scale.is_finite() && self.env.scale > 0.0 {
            self.env.scale
        } else {
            frame.dpi_scale.max(1e-3)
        };
        for group in keep.retained.drawn_rect_groups() {
            let Some(sample) = frame.layer(group.layer_id) else {
                continue;
            };
            let (dx, dy) = if let Some(p) = plan.filter(|p| p.layer_id == group.layer_id) {
                (-p.projection[0] / s, -p.projection[1] / s)
            } else {
                let dx_pt = sample.snapped_translation.x
                    - (sample.snapped_scroll_offset.x - group.base_scroll_offset.x);
                let dy_pt = sample.snapped_translation.y
                    - (sample.snapped_scroll_offset.y - group.base_scroll_offset.y);
                if !sample.has_active_motion {
                    ((dx_pt * s + 0.5).floor() / s, (dy_pt * s + 0.5).floor() / s)
                } else {
                    (dx_pt, dy_pt)
                }
            };
            for (base, live) in keep.retained.drawn_rect_slice(group) {
                if !live.source.has_active_subscribers() {
                    live.store_quiet([base[0] + dx, base[1] + dy, base[2], base[3]]);
                }
            }
        }
    }

    /// Synchronizes captured read-only `El::drawn_rect_into` targets against the latest
    /// `PresentedFrame` after `Full` `build()` passes, `write_drawn_rects()`, and
    /// `reconcile_retired_pose_frame()`.
    #[inline]
    fn sync_captured_drawn_rects_latest(&self) {
        if !super::latch::used()
            || self
                .paint
                .keep
                .get()
                .is_none_or(|keep| keep.retained.drawn_rect_groups().is_empty())
        {
            return;
        }
        if let Some(frame) = self
            .paint
            .present
            .as_deref()
            .and_then(PresentBridge::latest_frame)
        {
            self.sync_captured_drawn_rects_for_frame(&frame, None);
        }
    }

    /// Returns `true` when every captured descendant `El::drawn_rect_into` target on the active
    /// retained layer still has zero visual `El::live_*` subscribers across all windows.
    #[inline]
    fn captured_drawn_rects_unsubscribed(&self) -> bool {
        self.paint
            .keep
            .get()
            .is_none_or(|keep| keep.retained.all_drawn_rects_unsubscribed())
    }

    fn capture_retained_drawn_rects(
        &mut self,
        cap: &OpenRetainedCapture,
        base_scroll_offset: Vec2,
    ) {
        let lists = self.node_lists();
        if lists.drawn_rect.is_empty() {
            return;
        }
        let skip_root = cap.fixed_viewport_box || self.tree.nodes[cap.node_index].scroll.is_some();
        // `self.paint.drawn[j]` is recorded at the unsnapped `st.drawn`/`st.drawn_x` scroll pose,
        // while `base_scroll_offset` (and pose projections) use the pixel-snapped baked pose;
        // rebase captured rects into `base_scroll_offset` coordinates to avoid fractional-DPI bias.
        let drawn_scroll_offset = if let Some(st) = self.scroll.scrolls.get(&cap.root_node) {
            let raw_y = match st.drawn {
                crate::runtime::PixelHold::Unseen => st.offset as f32,
                _ => st.drawn.y() as f32,
            };
            let raw_x = if st.drawn_x != 0.0 || st.x.offset == 0.0 {
                st.drawn_x
            } else {
                st.x.offset as f32
            };
            Vec2::new(raw_x, raw_y)
        } else {
            base_scroll_offset
        };
        let align_x = drawn_scroll_offset.x - base_scroll_offset.x;
        let align_y = drawn_scroll_offset.y - base_scroll_offset.y;
        let mut entries = self
            .paint
            .keep
            .get_mut()
            .map_or_else(Vec::new, |k| k.retained.take_drawn_rect_entries());
        let start = entries.len();
        for &j in &lists.drawn_rect {
            let in_posed = if j == cap.node_index {
                !skip_root
            } else {
                j > cap.node_index && self.is_descendant_of(j, cap.node_index)
            };
            if !in_posed
                || self.tree.nodes[j].hidden()
                || self.subtree_exiting(j)
                || (cap.stationary.count > 0
                    && self.node_in_stationary_capture(j, cap.node_index, &cap.stationary))
            {
                continue;
            }
            let Some(&base_rect) = self.paint.drawn.get(j) else {
                continue;
            };
            if base_rect == [0.0; 4] {
                continue;
            }
            let Some(live) = self.tree.nodes[j]
                .handlers
                .get()
                .and_then(|h| h.drawn_rect.as_ref())
            else {
                continue;
            };
            if !live.source.has_active_subscribers() {
                entries.push((
                    [
                        base_rect[0] + align_x,
                        base_rect[1] + align_y,
                        base_rect[2],
                        base_rect[3],
                    ],
                    live.clone(),
                ));
            }
        }
        if entries.len() > start || entries.capacity() > 0 {
            self.paint
                .keep
                .or_insert()
                .retained
                .finish_drawn_rect_entries(cap.spec.id, base_scroll_offset, start, entries);
        }
    }

    /// Computes the admissible vertical scroll-offset interval `(min, min_inc, max, max_inc)`
    /// around `ref_y` for scroll viewport `viewport_idx` in `O(1)`, intersecting detached
    /// `stick_bottom` (`y < st.max - 1.0`) and declarative root threshold observers
    /// (`on_at_bottom`, `on_far_from_bottom`, `on_near_top`).
    fn compute_viewport_threshold_bounds_at(
        &self,
        viewport_idx: usize,
        scroll_max_y: f64,
        ref_y: f64,
        require_unpinned: Option<&crate::runtime::ScrollState>,
    ) -> Result<(f64, bool, f64, bool), ()> {
        let Some(node) = self.tree.nodes.get(viewport_idx) else {
            return Err(());
        };
        let Some(sc) = node.scroll else {
            return Ok((f64::NEG_INFINITY, true, f64::INFINITY, true));
        };
        if !ref_y.is_finite() || !scroll_max_y.is_finite() {
            return Err(());
        }
        if let Some(st) = require_unpinned
            && (st.laid().is_some() || st.slack.height() != 0.0 || st.slack.moving())
        {
            return Err(());
        }
        let mut lo = f64::NEG_INFINITY;
        let mut lo_inc = true;
        let mut hi = f64::INFINITY;
        let mut hi_inc = true;
        let mut intersect_lo = |bound: f64, inc: bool| {
            if bound > lo {
                lo = bound;
                lo_inc = inc;
            } else if bound == lo {
                lo_inc &= inc;
            }
        };
        let mut intersect_hi = |bound: f64, inc: bool| {
            if bound < hi {
                hi = bound;
                hi_inc = inc;
            } else if bound == hi {
                hi_inc &= inc;
            }
        };

        let at_cut = scroll_max_y - crate::runtime::scroll::bottom::AT_BOTTOM;
        if sc.stick_bottom {
            if require_unpinned.is_some_and(crate::runtime::ScrollState::pinned) || ref_y >= at_cut
            {
                return Err(());
            }
            intersect_hi(at_cut, false);
        }

        if let Some(h) = node.handlers.get() {
            if h.on_at_bottom.is_some() {
                if ref_y >= at_cut {
                    intersect_lo(at_cut, true);
                } else {
                    intersect_hi(at_cut, false);
                }
            }
            if let Some((min, basis, _)) = &h.on_far_from_bottom {
                let thresh = f64::from(self.far_from_bottom_threshold(viewport_idx, *min, basis));
                if !thresh.is_finite() {
                    return Err(());
                }
                let cut = far_from_bottom_offset_cut(scroll_max_y, thresh);
                if scroll_max_y - ref_y > thresh {
                    intersect_hi(cut, false);
                } else {
                    intersect_lo(cut, true);
                }
            }
            if let Some((threshold, _)) = &h.on_near_top {
                let thresh = f64::from(threshold.max(0.0));
                if !thresh.is_finite() {
                    return Err(());
                }
                if ref_y < thresh {
                    intersect_hi(thresh, false);
                } else {
                    intersect_lo(thresh, true);
                }
            }
        }

        if self.tree.has_sticky {
            let drawn_y = require_unpinned.and_then(|st| match st.drawn {
                crate::runtime::PixelHold::Unseen => None,
                _ => Some(st.drawn.y()),
            });
            let mut clamped_count = 0usize;
            for_each_sticky_descendant(self, viewport_idx, |j| {
                let dn = &self.tree.nodes[j];
                if dn.sticky.is_none() || dn.hidden() {
                    return Ok(());
                }
                match self.sticky_top_phase_for_node(viewport_idx, j, ref_y, drawn_y) {
                    Ok(crate::runtime::scroll::sticky::StickyTopPhase::Unstuck { y_stick }) => {
                        intersect_hi(y_stick, false);
                    }
                    Ok(crate::runtime::scroll::sticky::StickyTopPhase::Clamped {
                        y_min,
                        min_inclusive,
                        y_max,
                        max_inclusive,
                        ..
                    }) => {
                        clamped_count += 1;
                        if clamped_count > crate::present::POSE_MAX_STATIONARY_SPANS {
                            return Err(());
                        }
                        intersect_lo(y_min, min_inclusive);
                        intersect_hi(y_max, max_inclusive);
                    }
                    Ok(crate::runtime::scroll::sticky::StickyTopPhase::Pushed { y_push }) => {
                        intersect_lo(y_push, false);
                    }
                    Ok(crate::runtime::scroll::sticky::StickyTopPhase::ClampedBoundary)
                    | Err(()) => {
                        return Err(());
                    }
                }
                Ok(())
            })?;
        }

        if lo > hi || (lo == hi && !(lo_inc && hi_inc)) {
            return Err(());
        }
        Ok((lo, lo_inc, hi, hi_inc))
    }

    #[inline]
    fn compute_viewport_threshold_bounds(
        &self,
        viewport_idx: usize,
        st: &crate::runtime::ScrollState,
    ) -> Result<(f64, bool, f64, bool), ()> {
        self.compute_viewport_threshold_bounds_at(viewport_idx, st.max, st.offset, Some(st))
    }

    /// Verifies that every attached root scroll-threshold observer (`on_at_bottom`,
    /// `on_far_from_bottom`, `on_near_top`) on `viewport_idx` has already delivered its `Some(_)`
    /// state matching `ref_y` (failing closed on `None` or pending un-reported flips).
    fn verify_viewport_observers_reported_at(
        &self,
        viewport_idx: usize,
        st: &crate::runtime::ScrollState,
        ref_y: f64,
    ) -> bool {
        let Some(node) = self.tree.nodes.get(viewport_idx) else {
            return false;
        };
        if node.scroll.is_none() {
            return true;
        }
        if st.laid().is_some() || !ref_y.is_finite() || !st.max.is_finite() {
            return false;
        }
        let Some(h) = node.handlers.get() else {
            return true;
        };
        if h.on_at_bottom.is_some() {
            let expected = ref_y >= st.max - crate::runtime::scroll::bottom::AT_BOTTOM;
            if st.at_bottom != Some(expected) {
                return false;
            }
        }
        if let Some((min, basis, _)) = &h.on_far_from_bottom {
            let thresh = f64::from(self.far_from_bottom_threshold(viewport_idx, *min, basis));
            if !thresh.is_finite() {
                return false;
            }
            let expected = st.max - ref_y > thresh;
            if st.far_from_bottom != Some(expected) {
                return false;
            }
        }
        if let Some((threshold, _)) = &h.on_near_top {
            let thresh = f64::from(threshold.max(0.0));
            if !thresh.is_finite() {
                return false;
            }
            let expected = ref_y < thresh;
            if st.near_top != Some(expected) {
                return false;
            }
        }
        true
    }

    /// Returns `true` when the single captured retained layer's root scroll viewport has settled
    /// `Some(reported)` observer states matching its current logical `st.offset` and captured
    /// `ScrollThresholdBounds`.
    #[cold]
    #[inline(never)]
    fn retained_scroll_observers_settled_impl(&self) -> bool {
        let Some(bridge) = self.paint.present.as_deref() else {
            return true;
        };
        let Some(content) = bridge.contents.first() else {
            return true;
        };
        let Some(&vi) = self.tree.node_index.get(&content.root_node) else {
            return false;
        };
        if self.tree.nodes[vi].scroll.is_none() {
            return true;
        }
        let Some(st) = self.scroll.scrolls.get(&content.root_node) else {
            return false;
        };
        content.painted_coverage.threshold_bounds.admits(st.offset)
            && self.verify_viewport_observers_reported_at(vi, st, st.offset)
    }

    /// Returns `true` when a lazy/same-gesture pose arming request is waiting on the current
    /// `base_stream_rev` with all input and observer actions drained, preventing unchanged-frame
    /// host short-circuits from skipping `maybe_stage_arm_retained_pose`.
    #[inline]
    fn wants_pending_pose_arm(&self) -> bool {
        super::latch::used()
            && !self.has_pending_input()
            && !self.stale()
            && !self.has_continuous_pose_blocker()
            && self.paint.present.as_deref().is_some_and(|b| {
                b.wants_lazy_pose_arm() && !b.already_attempted_arm_for_current_rev()
            })
    }

    /// Disarms `bridge.pose_state` when host GPU preflight fails (`!gpu_ok`, alpha pass, or
    /// compositor draw), preserving or re-requesting same-gesture re-arm when a scroll gesture is
    /// currently active.
    #[cold]
    #[inline(never)]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn invalidate_armed_pose_from_host_impl(&mut self, reason: PoseRejectReason) {
        let active_gesture = self.wheel_ease_pose_active() || self.touch_coast_animating();
        if let Some(bridge) = self.paint.present.as_deref_mut() {
            let keep_rearm =
                bridge.wants_lazy_pose_arm() || bridge.has_pending_pose_wheel() || active_gesture;
            if !matches!(bridge.pose_state(), crate::present::PoseFastPathState::Full) {
                let _ = bridge.invalidate_pose(reason, None, Vec2::ZERO);
            } else {
                bridge.record_pose_rejection(reason);
            }
            if keep_rearm {
                bridge.request_same_gesture_rearm();
            }
        }
    }

    /// Synchronizes presenter scroll tracks for retained layers rooted on real scroll viewports
    /// whenever a full commit re-captured at a newer `ScrollState` offset, preserving exact logical
    /// `st.offset as f32` whenever its snapped visual pose matches `content.base_scroll_offset`.
    fn sync_viewport_scroll_offsets_after_commit(
        &self,
        bridge: &mut PresentBridge,
        frame: &mut std::sync::Arc<crate::present::PresentedFrame>,
        now_s: f64,
    ) {
        let s = self.env.scale.max(1e-3);
        let mut updates: Vec<(crate::present::RetainedLayerId, Vec2)> = Vec::new();
        for content in &bridge.contents {
            let Some(st) = self.scroll.scrolls.get(&content.root_node) else {
                continue;
            };
            if let Some(sample) = frame.layer(content.layer_id) {
                let log_x = st.x.offset as f32;
                let log_y = st.offset as f32;
                let snapped = crate::present::SnapPolicy::WholeDevicePixelWhenSettled
                    .snap_scroll_offset(Vec2::new(log_x, log_y), s, false);
                let target_x = if (snapped.x - content.base_scroll_offset.x).abs() <= 1e-4 {
                    log_x
                } else {
                    content.base_scroll_offset.x
                };
                let target_y = if (snapped.y - content.base_scroll_offset.y).abs() <= 1e-4 {
                    log_y
                } else {
                    content.base_scroll_offset.y
                };
                let delta = Vec2::new(
                    target_x - sample.scroll_offset.x,
                    target_y - sample.scroll_offset.y,
                );
                if delta.x.abs() > 1e-4 || delta.y.abs() > 1e-4 {
                    updates.push((content.layer_id, delta));
                }
            }
        }
        for (id, delta) in updates {
            if let Some(updated) =
                bridge.send_property(PropertyUpdate::ScrollDelta { id, delta }, now_s)
            {
                *frame = updated;
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintRetainedDrawnRectsCoreExt {
    fn baked_scroll_offset_for_capture(&self, root_node: NodeId, spec: &crate::present::RetainedLayerSpec) -> Vec2;
    fn sync_captured_drawn_rects_for_frame(&self, frame: &crate::present::PresentedFrame, plan: Option<&PosePlan>);
    fn sync_captured_drawn_rects_latest(&self);
    fn captured_drawn_rects_unsubscribed(&self) -> bool;
    fn capture_retained_drawn_rects(&mut self, cap: &OpenRetainedCapture, base_scroll_offset: Vec2);
    fn compute_viewport_threshold_bounds_at(&self, viewport_idx: usize, scroll_max_y: f64, ref_y: f64, require_unpinned: Option<&crate::runtime::ScrollState>) -> Result<(f64, bool, f64, bool), ()>;
    fn compute_viewport_threshold_bounds(&self, viewport_idx: usize, st: &crate::runtime::ScrollState) -> Result<(f64, bool, f64, bool), ()>;
    fn verify_viewport_observers_reported_at(&self, viewport_idx: usize, st: &crate::runtime::ScrollState, ref_y: f64) -> bool;
    fn retained_scroll_observers_settled_impl(&self) -> bool;
    fn wants_pending_pose_arm(&self) -> bool;
    fn invalidate_armed_pose_from_host_impl(&mut self, reason: PoseRejectReason);
    fn sync_viewport_scroll_offsets_after_commit(&self, bridge: &mut PresentBridge, frame: &mut std::sync::Arc<crate::present::PresentedFrame>, now_s: f64);
}

#[cfg(test)]
mod tests {
    use super::visit_preorder_sticky_descendants;

    #[test]
    fn preorder_sticky_scan_visits_exiting_tail_descendant_past_unrelated_sticky() {
        // Topological (`parent < node_idx`) but non-contiguous due to an exiting tail node:
        // 0: root, 1: viewport (p=0), 2: unrelated sticky (p=0), 3: exiting sticky (p=1).
        let parents = [None, Some(0), Some(0), Some(1)];
        let is_descendant = |mut idx: usize| {
            assert!(idx > 1, "partition_point must skip indices <= viewport_idx");
            while let Some(p) = parents[idx] {
                if p == 1 {
                    return true;
                }
                if p < 1 {
                    return false;
                }
                idx = p;
            }
            false
        };

        let mut visited = Vec::new();
        let res: Result<(), ()> =
            visit_preorder_sticky_descendants(&[2, 3], 1, is_descendant, |j| {
                visited.push(j);
                Ok(())
            });
        assert!(res.is_ok());
        assert_eq!(visited, [3]);

        // Leading indices `<= viewport_idx` are skipped without calling `is_descendant`.
        visited.clear();
        let res: Result<(), ()> =
            visit_preorder_sticky_descendants(&[0, 1, 2, 3], 1, is_descendant, |j| {
                visited.push(j);
                Ok(())
            });
        assert!(res.is_ok());
        assert_eq!(visited, [3]);

        // Visitor errors stop iteration immediately and propagate.
        let mut seen = Vec::new();
        let err = visit_preorder_sticky_descendants(
            &[2, 3, 4],
            1,
            |j| j == 2 || j == 4,
            |j| {
                seen.push(j);
                Err(j)
            },
        );
        assert_eq!(err, Err(2));
        assert_eq!(seen, [2]);
    }
}
