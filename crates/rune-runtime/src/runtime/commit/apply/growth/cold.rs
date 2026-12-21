//! Outlined cold branches for [`RuntimeCore::apply_growth_stack`].
//!
//! Keeps rare growth-stack paths (reveal-request matching, concealing/scale resets, closing and
//! retiring rows, margin-map cloning, paced idle-rest catchup, fold retarget/cut/reopen handling,
//! scaling-margin interpolation, monomorphized reorder measurement, and live-tail row joining)
//! out of line so steady-state streaming commits stay compact.

use super::*;

pub(super) struct ClosingFields<'a> {
    pub(super) nested_deficits: &'a mut HashMap<NodeId, f64>,
    pub(super) layout_slots: &'a mut HashMap<NodeId, f64>,
    pub(super) margins: &'a mut HashMap<NodeId, RowMargin>,
}

pub(super) struct RetireFields<'a> {
    pub(super) closing: &'a mut HashMap<NodeId, f64>,
    pub(super) nested_deficits: &'a mut HashMap<NodeId, f64>,
    pub(super) layout_slots: &'a mut HashMap<NodeId, f64>,
    pub(super) margins: &'a mut HashMap<NodeId, RowMargin>,
    pub(super) shut_exits: &'a mut Vec<NodeId>,
    pub(super) pinned_after: &'a mut HashMap<NodeId, f64>,
    pub(super) pinned_lead: &'a mut f64,
}

pub(super) struct FoldRetarget<'a> {
    pub(super) nodes: &'a [Node], pub(super) geom: types::NodeGeom<'a>, pub(super) scene: &'a Scene,
    pub(super) id: NodeId, pub(super) j: usize, pub(super) sticky_viewport: Option<NodeId>,
    pub(super) before: f32, pub(super) prev_remaining: f32, pub(super) cur_d: f64,
    pub(super) retarget: bool, pub(super) is_new: bool, pub(super) shutting: bool, pub(super) has_glide: bool,
    pub(super) hidden: Option<(f32, String)>,
}

#[cold] #[inline(never)]
pub(super) fn is_revealed_now_cold(nodes: &[Node], tx: &Tx, scroll_path: &str) -> bool {
    tx.reveals_asked().iter().any(|r| {
        in_scope(scroll_path, r.scope.as_deref())
            && nodes.iter().enumerate()
                .find(|(_, n)| n.named(&r.key) && n.parent().is_none_or(|p| in_scope(&nodes[p].path, r.scope.as_deref())))
                .is_some_and(|(i, _)| {
                    std::iter::successors(nodes[i].parent(), |&p| nodes[p].parent())
                        .find(|&p| nodes[p].scroll.is_some() && nodes[p].scroll_axes.y())
                        .is_some_and(|p| nodes[p].path.as_str() == scroll_path)
                })
    })
}

#[cold] #[inline(never)]
pub(super) fn reset_stack_state_cold(stack: &mut Stack, clear_nested: bool, scale: f32) {
    if clear_nested { stack.nested_deficits.clear(); }
    stack.pinned_lead = 0.0;
    stack.pinned_after.clear();
    stack.layout_slots.clear();
    stack.prev_gap = 0.0;
    stack.pinned_scale = scale;
}

#[cold] #[inline(never)]
pub(super) fn begin_closing_row_cold(
    fields: ClosingFields<'_>, grows: &mut HashMap<NodeId, GrowTrack>, old: NodeId, eff_h: f32,
    causal_gap: Option<f32>, live_slot_count: &mut usize, causal_deltas: &mut Vec<(NodeId, f64)>,
) {
    if !fields.nested_deficits.is_empty()
        && let Some(d) = fields.nested_deficits.remove(&old)
        && d.abs() > 1e-6
        && let Some(gm) = grows.get_mut(&old)
    {
        let presented = (gm.exact_h() - d).max(0.0);
        gm.set_exact_h(presented);
        gm.target = presented as f32;
        gm.v = 0.0;
    }
    if let Some(prev_slot) = fields.layout_slots.remove(&old) {
        let had_sibling = *live_slot_count > 1;
        *live_slot_count = live_slot_count.saturating_sub(1);
        if let Some(pg) = causal_gap {
            let gap_term = if had_sibling { f64::from(pg) } else { 0.0 };
            causal_deltas.push((old, -(prev_slot + gap_term)));
        }
    }
    if !fields.margins.is_empty() && let Some(prev) = fields.margins.get(&old).copied() {
        let (eff_top, eff_bottom) = prev.effective(eff_h);
        if eff_top != 0.0 || eff_bottom != 0.0 {
            fields.margins.insert(old, RowMargin::scaling(eff_top, eff_bottom, 0.0, 0.0, 0.0, eff_h));
        } else {
            fields.margins.remove(&old);
        }
    }
}

#[cold] #[inline(never)]
pub(super) fn retire_growth_row_cold(
    fields: RetireFields<'_>, grows: &mut HashMap<NodeId, GrowTrack>, old: NodeId,
    prev_d: f64, prev_surviving: Option<NodeId>, live_slot_count: &mut usize,
) {
    if grows.remove(&old).is_some_and(|g| f64::from(g.h) - prev_d <= 0.01) && !fields.shut_exits.contains(&old) {
        fields.shut_exits.push(old);
    }
    fields.closing.remove(&old);
    if !fields.nested_deficits.is_empty() { fields.nested_deficits.remove(&old); }
    if fields.layout_slots.remove(&old).is_some() { *live_slot_count = live_slot_count.saturating_sub(1); }
    if !fields.margins.is_empty() { fields.margins.remove(&old); }
    Stack::fold_retired_pinned_after(fields.pinned_after, fields.pinned_lead, old, prev_surviving);
}

#[cold] #[inline(never)]
pub(super) fn clone_margins_cold(margins: &HashMap<NodeId, RowMargin>) -> HashMap<NodeId, RowMargin> {
    margins.clone()
}

#[cold] #[inline(never)]
pub(super) fn advance_paced_rest_cold(g: &mut GrowTrack, elapsed: f64, node_k: f64, eff_k: f64, loop_lead: f64) {
    let post_commit = (loop_lead * node_k).min(eff_k / 30.0);
    let idle_dt = (elapsed.max(0.0) * eff_k - post_commit).max(0.0) as f32;
    g.advance_rest(idle_dt);
}

#[cold] #[inline(never)]
pub(super) fn finish_fold_retarget_cold(
    ctx: FoldRetarget<'_>, g: &mut GrowTrack, scroll: &mut requests::ScrollTables,
    fold_headers: &mut HashMap<NodeId, String>, held_folds: &mut Vec<(NodeId, f32)>, hidden_cut: &mut f32,
) {
    if ctx.retarget && !ctx.is_new && g.glide().is_some() && ctx.hidden.is_none()
        && let Some(st) = ctx.sticky_viewport.and_then(|vp| scroll.scrolls.get_mut(&vp))
    {
        st.retarget_fold_range(ctx.id, g);
    }
    let shutting_fold = ctx.shutting && g.shutting_fold();
    let fold_hdr = if let Some((above, header)) = ctx.hidden.filter(|_| shutting_fold) {
        held_folds.push((ctx.id, ctx.before - g.h));
        *hidden_cut += g.hide_above(above);
        Some(header)
    } else { None };
    g.was_moving |= g.moving();
    if g.shutting_fold() || (ctx.has_glide && ctx.cur_d < -0.5) {
        scroll.capture_fold_sections(ctx.nodes, ctx.geom, ctx.j, ctx.prev_remaining, ctx.scene);
    }
    if let Some(header) = fold_hdr { fold_headers.insert(ctx.id, header); }
}

#[cold] #[inline(never)]
pub(super) fn update_scaling_row_margin_cold(
    id: NodeId, resolved: (f32, f32), prev_margin: Option<RowMargin>,
    row: (f32, bool, bool, bool), grows: &HashMap<NodeId, GrowTrack>, stack: &mut Stack,
) {
    let ((resolved_mt, resolved_mb), (layout_h, is_new, was_closing, streaming)) = (resolved, row);
    let (g_h, g_target, g_now_moving) = grows.get(&id).map_or((layout_h, layout_h, false), |g| (g.h, g.target, g.moving()));
    let row_margin = if is_new || was_closing {
        let raw_aim = stack.pending_heights.get(&id).copied().unwrap_or(g_target);
        let aim_h = if raw_aim > 1e-4 { raw_aim } else if streaming && g_h <= 1e-4 && layout_h > 1e-4 { layout_h } else { raw_aim };
        if g_h < aim_h - 1e-4 {
            if was_closing {
                let (st, sb) = prev_margin.map_or((0.0, 0.0), |m| m.effective(g_h));
                RowMargin::scaling(resolved_mt, resolved_mb, st, sb, g_h, aim_h)
            } else {
                RowMargin::scaling(resolved_mt, resolved_mb, 0.0, 0.0, 0.0, aim_h)
            }
        } else { RowMargin::settled(resolved_mt, resolved_mb) }
    } else if let Some(prev) = prev_margin
        && prev.scale_ref_h > 1e-4 && g_h < prev.scale_ref_h - 1e-4
        && (g_now_moving || stack.pending_heights.contains_key(&id) || (streaming && g_h <= 1e-4 && layout_h > 1e-4))
    {
        RowMargin::scaling(resolved_mt, resolved_mb, prev.start_top, prev.start_bottom, prev.start_h, prev.scale_ref_h)
    } else {
        RowMargin::settled(resolved_mt, resolved_mb)
    };
    stack.margins.insert(id, row_margin);
}

#[cold] #[inline(never)]
pub(super) fn measure_reorder_cold(stack: &mut Stack, order: &[NodeId], grows: &HashMap<NodeId, GrowTrack>, prev_margins: &HashMap<NodeId, RowMargin>) {
    let (new_margins, nested_deficits, old_order, gap) = (&stack.margins, &stack.nested_deficits, &stack.order, stack.gap);
    stack.reorder.measure(
        true, old_order, order, gap,
        |id| grows.get(&id).map(|g| (f64::from(g.h) - nested_deficits.get(&id).copied().unwrap_or(0.0)).max(0.0) as f32),
        |id| if prev_margins.is_empty() { (0.0, 0.0) } else { prev_margins.get(&id).map_or((0.0, 0.0), |m| m.effective(grows.get(&id).map_or(0.0, |g| g.h))) },
        |id| if new_margins.is_empty() { (0.0, 0.0) } else { new_margins.get(&id).map_or((0.0, 0.0), |m| m.effective(grows.get(&id).map_or(0.0, |g| g.h))) },
    );
}

impl RuntimeCore {
    #[cold] #[inline(never)]
    pub(super) fn finish_fold_cuts_cold(&mut self, stack: (&Stack, &[NodeId]), nodes: &[Node], new_geom: types::NodeGeom<'_>, c: usize, cuts: (f32, &[(NodeId, f32)], &mut Vec<(usize, bool, bool)>), old_finder: &mut paint_tracks::Finder) {
        let (stack, order) = stack;
        let (hidden_cut, held_folds, reopened) = cuts;
        let below: f32 = held_folds.iter().map(|&(_, cut)| cut).sum();
        self.cut_enclosing_shutting_folds(nodes, new_geom, c, hidden_cut + below);
        if hidden_cut > 0.0 { self.scroll_by_cut(nodes, c, hidden_cut); }
        if !held_folds.is_empty() { self.give_way(nodes, c, held_folds); }
        if !reopened.is_empty() {
            let stack_h = tracks::MotionState::stack_presented_h(stack, order, &self.motion.grows) as f32;
            let mut remaining_spare = self.viewport_spare(nodes, new_geom, c, stack_h);
            for (j, giving, lifted) in reopened.drain(..) {
                remaining_spare = (remaining_spare - self.ride_from_end(nodes, new_geom, c, j, (giving, lifted, remaining_spare), old_finder)).max(0.0);
            }
        }
    }

    #[cold] #[inline(never)]
    pub(super) fn collect_live_rows_cold(&self, stack: &mut Stack, nodes: &[Node], rows: &[usize], v: &crate::el::virtual_list::VirtualList, args: (types::NodeGeom<'_>, std::ops::Range<usize>, bool), live_by_id: &mut HashMap<NodeId, row_reorder::LiveRow>) {
        let (new_geom, range, ink) = args;
        self.join_live_rows(stack, nodes, new_geom, rows, v, &range);
        live_by_id.extend(rows.iter().enumerate().filter_map(|(k, &j)| {
            let id = nodes[j].id;
            let moves = |&n: &usize| stack.reorder.jump(nodes[n].id) != 0.0;
            let neighbor_changed = stack.order.iter().position(|&old_id| old_id == id).is_some_and(|ok| {
                ok.checked_sub(1).and_then(|p| stack.order.get(p)).copied() != k.checked_sub(1).and_then(|p| rows.get(p)).map(|&n| nodes[n].id)
                    || stack.order.get(ok + 1).copied() != rows.get(k + 1).map(|&n| nodes[n].id)
            });
            let joins = ink && (rows.get(k.wrapping_sub(1)).is_some_and(moves) || rows.get(k + 1).is_some_and(moves) || neighbor_changed || nodes[j].vis.row_face.is_some());
            self.live_row(&nodes[j], &stack.reorder, ink, joins, v, &range)
        }));
    }
}
