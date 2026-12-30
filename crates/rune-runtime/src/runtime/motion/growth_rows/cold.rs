//! Outlined cold passes for [`RuntimeCore::place_growth_rows_cold`] and fold-header clipping.
//!
//! Keeps virtual-fold header clipping, streaming edge-mask updates, fold-section /
//! fold-header pruning, nested non-growth deficit propagation, pinned-after subtree delta
//! recursion, `El::ride_bottom` placement, and frozen-ride offset restoration out of line.

use super::*;
use crate::el::RowBottom;

/// Total vertical shift of a live `RowBottom::Move` element relative to its enclosing growth
/// row's presented top, clamped at `min_top` below the row's top. Shared by
/// `apply_ride_bottom_cold` and `enclosing_growth` viewport projection.
#[inline]
pub(crate) fn ride_bottom_total_shift(
    row_h: f32,
    layout_h: f32,
    deficit: f32,
    local_y: f32,
    min_top_bits: u32,
) -> f64 {
    let min_top = f32::from_bits(min_top_bits);
    let effective_layout_h = if deficit > 0.0 {
        (layout_h - deficit).max(row_h.min(layout_h)).max(0.0)
    } else {
        (layout_h - deficit).max(0.0)
    };
    (f64::from(row_h) - f64::from(effective_layout_h))
        .max(f64::from((min_top - local_y).min(0.0)))
}

#[inline]
fn is_growth_row_stop(tree: &types::TreeState, paint: &paint_state::PaintState, anc: usize) -> bool {
    paint.row_h[anc] >= 0.0
        && tree.node(anc).growth.is_none()
        && !tree.node(anc).cold.get().is_some_and(|c| c.ride_bottom == Some(RowBottom::Stretch))
}

#[inline]
fn node_row_dy(paint: &paint_state::PaintState, i: usize) -> f64 {
    if !paint.row_dy_exact.is_empty() { paint.row_dy_exact_at(i) } else { f64::from(paint.row_dy_at(i)) }
}

#[inline]
fn add_row_dy_if_exact(paint: &mut paint_state::PaintState, i: usize, dy: f32, dy64: f64) {
    paint.row_dy[i] += dy;
    paint.mark_growth_dirty(i);
    if !paint.row_dy_exact.is_empty() { paint.row_dy_exact[i] += dy64; }
}

#[cold] #[inline(never)]
pub(super) fn apply_row_clip_mask(
    tree: &types::TreeState, scene: &Scene, motion: &tracks::MotionState,
    paint: &mut paint_state::PaintState, row: (usize, NodeId, GrowTrack),
    spec: GrowthSpec, state: (f32, f32, bool),
) {
    let (ri, id, g) = row;
    let (time_scale, withheld, rewrap) = state;
    let grow_k = if g.moving() {
        ((g.target - g.h).max(0.0) * 0.25).max(g.mask / spec.edge.mask_max.max(1.0)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let reveal_k = if withheld > 0.01 && grow_k < 1.0 {
        motion.subtree_reveal_remaining(tree, scene, time_scale, ri)
    } else {
        0.0
    };
    let motion_k = grow_k.max(reveal_k);
    let withheld_floor = spec.edge.floor + (spec.edge.mask_max * 0.5 - spec.edge.floor).max(0.0) * motion_k;
    let mut want = g.mask.max(withheld.min(withheld_floor)).max(if rewrap { spec.edge.floor } else { 0.0 });
    if (g.streaming || g.paced()) && g.target >= g.h - 1e-3 {
        let lead = g.text_lead();
        let bottom = g.h + lead;
        if tree.node(ri).vis.adaptive_stream.is_some() {
            want = want.min(g.text_feather(spec.edge.mask_max));
        }
        want += 1.55 * lead;
        if !paint.edge_top.is_empty() && let Some(&top) = paint.edge_top.get(&id) {
            want = want.min((bottom - top).max(0.0));
        }
        let top = paint.edge_top.entry(id).or_insert(f32::NEG_INFINITY);
        *top = (*top).max(bottom - want);
    } else if !paint.edge_top.is_empty() {
        paint.edge_top.remove(&id);
    }
    paint.row_mask[ri] = want;
    paint.mark_growth_dirty(ri);
}

impl RuntimeCore {
    #[cold] #[inline(never)]
    pub(super) fn fold_lift_clip_top_px_cold(&self, i: usize, r: [f32; 4], k: f32) -> f32 {
        let Some(path) = self.motion.fold_headers.get(&self.tree.node(i).id) else { return r[1] };
        let Some(h) = self.tree.path_ids.get(path.as_str()).and_then(|&id| self.tree.slot_of_id(id)) else {
            return r[1];
        };
        if h == i || !self.tree.contains_descendant(i, h) { return r[1]; }
        let (ht, it) = (self.node_target(h), self.node_target(i));
        let mut top = r[1] + (ht[1] - it[1]).max(0.0) * k;
        // When the header is stuck or held below the viewport's top edge (unscaled viewport),
        // align the top clip to the header's stuck top (never past its bottom-clamped stop
        // inside `r`) so lifted body text never leaks above a stuck nested header.
        if (k - self.env.scale).abs() <= 1e-4
            && self.tree.has_sticky
            && let Some(sf) = self.scroll.sticky_frame.get(i)
            && sf[0].is_finite()
            && let Some((crate::el::StickyEdge::Top, st_inset, tail)) = self.sticky_y_of(h)
        {
            let hdr_h = (ht[3] - ht[1]).max(0.0);
            let stuck_top = (sf[0] + if tail { st_inset - hdr_h } else { st_inset }) * k;
            let max_top = r[3] - (hdr_h + (it[3] - ht[3]).max(0.0)) * k;
            if stuck_top > top { top = stuck_top.min(max_top).max(top); }
        }
        top
    }

    #[cold] #[inline(never)]
    pub(super) fn prune_empty_stacks_cold(&mut self, n_nodes: usize) {
        if !self.scroll.fold_sections.is_empty() { self.retain_fold_sections_cold(); }
        if !self.motion.fold_headers.is_empty() { self.retain_fold_headers_cold(false); }
        if !self.motion.ride_dy.is_empty() { self.apply_frozen_ride_dy_cold(n_nodes, false); }
        if !self.motion.ride_phase_base.is_empty() { self.motion.ride_phase_base.clear(); }
    }

    #[cold] #[inline(never)]
    pub(super) fn retain_fold_sections_cold(&mut self) {
        self.scroll.fold_sections.retain(|(row, section), _| {
            self.tree.slot_of_id(*row).is_some_and(|ri| {
                self.tree.slot_of_id(*section).is_some()
                    && (self.motion.grows.get(row).is_some_and(|g| g.shutting_fold()) || {
                        let geom = self.tree.geom(&self.commit.layout);
                        let t = geom.target_of(self.tree.node(ri), geom.origin(ri));
                        self.paint.row_h_at(ri) > (t[3] - t[1]) + 0.5
                    })
            })
        });
    }

    #[cold] #[inline(never)]
    pub(super) fn retain_fold_headers_cold(&mut self, check_lifts: bool) {
        let lifted: Vec<NodeId> = if check_lifts {
            self.paint.row_lifts().iter().map(|&(ri, _)| self.tree.node(ri).id).collect()
        } else {
            Vec::new()
        };
        self.motion.fold_headers.retain(|id, _| {
            self.tree.slot_of_id(*id).is_some()
                && (lifted.contains(id) || self.motion.grows.get(id).is_some_and(GrowTrack::has_lift))
        });
    }

    #[cold] #[inline(never)]
    pub(super) fn propagate_nested_deficits_cold(&mut self, stack_order: &mut Vec<(usize, NodeId)>, n_nodes: usize) {
        let stack_count = stack_order.len();
        for idx in 0..stack_count {
            let mut cur = self.tree.node(stack_order[idx].0).parent();
            while let Some(p) = cur {
                let pn = self.tree.node(p);
                if pn.scroll.is_some() || pn.growth.is_some() { break; }
                if !pn.virtual_list() {
                    let vertical = crate::runtime::commit::apply::node_stacks_forward_vertically(&self.commit.layout, pn);
                    if vertical && !stack_order[stack_count..].iter().any(|&(existing, _)| existing == p) {
                        stack_order.push((p, pn.id));
                    }
                }
                cur = pn.parent();
            }
        }
        for idx in stack_count..stack_order.len() {
            let p = stack_order[idx].0;
            let (mut cum_dy, mut cum_phase) = (0.0f64, 0.0f64);
            for ch in self.tree.children(p) {
                let cn = self.tree.node(ch);
                if cn.in_flow() && !self.is_exiting(cn.id) {
                    if cum_dy.abs() > 1e-6 || cum_phase != 0.0 {
                        self.paint.ensure_growth_rows_tracked(n_nodes);
                        self.paint.row_dy[ch] += cum_dy as f32;
                        self.paint.mark_growth_dirty(ch);
                        self.paint.ensure_row_phases(n_nodes);
                        self.paint.row_dy_exact[ch] += cum_dy;
                        self.paint.row_phase_pt[ch] += cum_phase;
                        self.paint.row_after_phase_pt[ch] += cum_phase;
                    }
                    cum_dy -= crate::runtime::commit::apply::compute_nested_growth_deficit_tree(
                        &self.tree, self.tree.present_count(),
                        self.tree.geom(&self.commit.layout), &self.commit.virtuals,
                        &self.motion, |nid| self.is_exiting(nid), ch,
                    ).0;
                    cum_phase += self.subtree_pinned_after_delta(ch);
                }
            }
        }
    }

    /// A fold's lifted contents (`GrowTrack::hide_above`) draw that far up inside it, all but the
    /// header it shuts under.
    #[cold] #[inline(never)]
    pub(super) fn apply_row_lifts_cold(&mut self) {
        for idx in 0..self.paint.row_lifts().len() {
            let (ri, lift) = self.paint.row_lifts()[idx];
            let ri_exiting = self.tree.is_exiting(ri);
            for k in self.tree.children(ri).filter(|&k| self.tree.is_present(k) || ri_exiting) {
                add_row_dy_if_exact(&mut self.paint, k, -lift, -f64::from(lift));
            }
            let header = self.motion.fold_headers.get(&self.tree.node(ri).id)
                .and_then(|p| self.tree.path_ids.get(p.as_str()))
                .and_then(|&id| self.tree.slot_of_id(id));
            if let Some(h) = header.filter(|&h| h != ri && (self.tree.is_present(h) || ri_exiting) && self.tree.contains_descendant(ri, h)) {
                add_row_dy_if_exact(&mut self.paint, h, lift, f64::from(lift));
            }
        }
    }

    /// `El::ride_bottom`: an element rides its growth row's presented bottom, never above
    /// `min_top` (unless its layout already puts it there). Live rows at their layout move
    /// nothing; exiting elements preserve the `ride_bottom` offset they held before exit start
    /// so removing them mid-ride neither snaps them back nor pushes them with a shrinking row.
    #[cold] #[inline(never)]
    pub(super) fn apply_ride_bottom_cold(&mut self, n_nodes: usize, any_row_unsettled: bool) {
        if self.paint.row_h.is_empty() { return; }
        for i in 0..n_nodes {
            let Some(ride) = self.tree.get_node(i).and_then(|n| n.cold.get()).and_then(|c| c.ride_bottom) else { continue };
            let id = self.tree.node(i).id;
            if self.subtree_exiting(i) {
                if any_row_unsettled && let Some(&frozen) = self.motion.ride_dy.get(&id) {
                    let mut anc_dy = 0.0f64;
                    let mut cur = self.tree.node(i).parent();
                    while let Some(anc) = cur {
                        if self.tree.node(anc).scroll.is_some() || is_growth_row_stop(&self.tree, &self.paint, anc) { break; }
                        anc_dy += node_row_dy(&self.paint, anc);
                        cur = self.tree.node(anc).parent();
                    }
                    let rem64 = f64::from(frozen) - anc_dy;
                    let rem = rem64 as f32;
                    if rem.abs() > 1e-4 { add_row_dy_if_exact(&mut self.paint, i, rem, rem64); }
                }
                continue;
            }
            let mut cur = self.tree.node(i).parent();
            let mut applied: Option<f32> = None;
            let mut carried_dy = node_row_dy(&self.paint, i);
            let mut carried_phase = self.paint.row_phase_pt_at(i);
            while let Some(anc) = cur {
                if self.tree.node(anc).scroll.is_some() { break; }
                if is_growth_row_stop(&self.tree, &self.paint, anc) {
                    let geom = self.tree.geom(&self.commit.layout);
                    let anct = geom.target_of(self.tree.node(anc), geom.origin(anc));
                    let layout_h = anct[3] - anct[1];
                    let delta = self.paint.row_h[anc] - layout_h;
                    let RowBottom::Move { min_top_bits } = ride else {
                        // Apply the row's actual displacement to the painted frame only.
                        // Its own children (including bottom riders) still use the row.
                        if any_row_unsettled && delta.abs() > 1e-4 && self.paint.row_h[i] < 0.0 {
                            self.paint.row_h[i] = (self.tree.geom(&self.commit.layout).h(self.tree.node(i)) + delta).max(0.0);
                            self.paint.mark_growth_dirty(i);
                        }
                        break;
                    };
                    let anc_delta = self.paint.row_after_phase_pt_at(anc) - self.paint.row_phase_pt_at(anc);
                    let base = if self.motion.ride_phase_base.is_empty() {
                        0.0
                    } else {
                        self.motion.ride_phase_base.get(&id).copied()
                            .filter(|&(bs, _)| bs == self.env.scale)
                            .map_or(0.0, |(_, b)| b)
                    };
                    let phase_delta = (anc_delta - base) - carried_phase;
                    if phase_delta.abs() > 1e-9 {
                        self.paint.ensure_row_phases(n_nodes);
                        self.paint.row_phase_pt[i] += phase_delta;
                        self.paint.mark_growth_dirty(i);
                    }
                    if any_row_unsettled {
                        let local_y = geom.target_of(self.tree.node(i), geom.origin(i))[1] - anct[1];
                        let deficit = self.nested_growth_height_delta(i);
                        let total_shift64 = ride_bottom_total_shift(
                            self.paint.row_h[anc], layout_h, deficit, local_y, min_top_bits,
                        );
                        let shift64 = total_shift64 - carried_dy;
                        let shift = shift64 as f32;
                        if shift.abs() > 1e-4 {
                            self.paint.row_dy[i] += shift;
                            self.paint.mark_growth_dirty(i);
                            if shift64 != 0.0 || !self.paint.row_dy_exact.is_empty() || phase_delta.abs() > 1e-9 {
                                self.paint.ensure_row_phases(n_nodes);
                                self.paint.row_dy_exact[i] += shift64;
                            }
                        }
                        if total_shift64.abs() > 1e-4 || carried_dy.abs() > 1e-4 { applied = Some(total_shift64 as f32); }
                    }
                    break;
                }
                carried_dy += node_row_dy(&self.paint, anc);
                carried_phase += self.paint.row_phase_pt_at(anc);
                cur = self.tree.node(anc).parent();
            }
            if let Some(total) = applied { self.motion.ride_dy.insert(id, total); } else { self.motion.ride_dy.remove(&id); }
        }
    }

    /// Drops `ride_phase_base` entries whose node unmounted, changed display scale, or no longer
    /// carries `El::ride_bottom` (`RowBottom::Move`).
    #[cold] #[inline(never)]
    pub(super) fn retain_ride_phase_bases_cold(&mut self) {
        let scale = self.env.scale;
        let tree = &self.tree;
        self.motion.ride_phase_base.retain(|&id, &mut (bs, _)| {
            bs == scale
                && tree.slot_of_id(id).is_some_and(|i| {
                    matches!(
                        tree.node(i).cold.get().and_then(|c| c.ride_bottom),
                        Some(RowBottom::Move { .. })
                    )
                })
        });
    }

    /// Restores frozen `El::ride_bottom` offsets for exiting nodes (even once stacks settle or
    /// disappear) and drops stale entries for unmounted or settled live nodes.
    #[cold] #[inline(never)]
    pub(super) fn apply_frozen_ride_dy_cold(&mut self, n_nodes: usize, keep_live: bool) {
        if self.motion.ride_dy.is_empty() { return; }
        let mut ride_dy = std::mem::take(&mut self.motion.ride_dy);
        ride_dy.retain(|&id, &mut dy| {
            let Some(i) = self.tree.slot_of_id(id) else { return false };
            if self.subtree_exiting(i) {
                if !keep_live {
                    self.paint.ensure_growth_rows(n_nodes);
                    self.paint.row_dy[i] += dy;
                    if !self.paint.row_dy_exact.is_empty() { self.paint.row_dy_exact[i] += f64::from(dy); }
                }
                return true;
            }
            keep_live && self.tree.node(i).cold.get().and_then(|c| c.ride_bottom).is_some()
        });
        self.motion.ride_dy = ride_dy;
    }

    /// Signed height deficit (`layout_h - presented_h`) of nested growth stacks (including
    /// vertical growth-row virtual lists) inside node `root`'s live in-flow subtree.
    fn nested_growth_height_delta(&self, root: usize) -> f32 {
        crate::runtime::commit::apply::compute_nested_growth_deficit_tree(
            &self.tree, self.tree.present_count(), self.geom(),
            &self.commit.virtuals, &self.motion, |nid| self.is_exiting(nid), root,
        ).0 as f32
    }

    /// Aggregate causal pinned-growth phase (`pinned_lead + sum(pinned_after)`) across top-most
    /// live in-flow vertical growth stacks at or under `root`, stopping at nested scrollports,
    /// non-growth virtual lists, and exiting subtrees. Vertical containers sum child phases while
    /// horizontal/parallel containers compare `max(cur_h) - max(prev_h)` across live in-flow
    /// children so neither overtaking nor side-by-side stacks overcount.
    #[cold] #[inline(never)]
    fn subtree_pinned_after_delta(&self, root: usize) -> f64 {
        fn visit(core: &RuntimeCore, idx: usize) -> f64 {
            let node = core.tree.node(idx);
            let non_growth_virtual = node.virtual_list()
                && (node.growth.is_none()
                    || !core.commit.virtuals.get(node.path.as_str())
                        .is_some_and(crate::el::virtual_list::VirtualList::uses_growth_rows));
            if !node.in_flow() || node.scroll.is_some() || non_growth_virtual || core.is_exiting(node.id) {
                return 0.0;
            }
            if node.growth.is_some() && let Some(stack) = core.motion.stacks.get(&node.id) {
                return stack.pinned_lead + stack.pinned_after.values().copied().sum::<f64>();
            }
            let vertical = crate::runtime::commit::apply::node_stacks_vertically(&core.commit.layout, node);
            let (mut sum, mut max_cur_h, mut max_prev_h) = (0.0f64, 0.0f64, 0.0f64);
            for k in core.tree.children(idx) {
                let child = core.tree.node(k);
                let in_flow_live = child.in_flow() && !core.is_exiting(child.id);
                let cur_h = if !vertical && in_flow_live { f64::from(core.node_h(child).max(0.0)) } else { 0.0 };
                let phase = visit(core, k);
                if vertical {
                    sum += phase;
                } else if in_flow_live {
                    max_cur_h = max_cur_h.max(cur_h);
                    max_prev_h = max_prev_h.max((cur_h - phase).max(0.0));
                }
            }
            let combined = if vertical { sum } else { max_cur_h - max_prev_h };
            if combined.abs() <= 1e-9 { 0.0 } else { combined }
        }
        if self.motion.stacks.is_empty() || !self.tree.is_alive(root) { return 0.0; }
        visit(self, root)
    }
}
