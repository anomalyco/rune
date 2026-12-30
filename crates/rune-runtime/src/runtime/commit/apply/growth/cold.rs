//! Outlined cold branches for [`RuntimeCore::apply_growth_stack`].
//!
//! Keeps rare growth-stack paths (reveal-request matching, concealing/scale resets, closing and
//! retiring rows, margin-map cloning, paced idle-rest catchup, fold retarget/cut/reopen handling,
//! scaling-margin interpolation, monomorphized reorder measurement, and live-tail row joining)
//! out of line so steady-state streaming commits stay compact.

use super::*;
use crate::runtime::motion::fold_hold::fold_leading_top_header_tree;
use crate::runtime::scroll::sticky;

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
    pub(super) tree: &'a types::TreeState, pub(super) geom: types::NodeGeom<'a>, pub(super) old: &'a types::OldTreeView<'a>, pub(super) old_geom: types::NodeGeom<'a>, pub(super) scene: &'a Scene,
    pub(super) id: NodeId, pub(super) j: usize, pub(super) sticky_viewport: Option<NodeId>,
    pub(super) before: f32, pub(super) prev_remaining: f32, pub(super) cur_d: f64,
    pub(super) retarget: bool, pub(super) is_new: bool, pub(super) shutting: bool, pub(super) has_glide: bool,
    pub(super) hidden: Option<(f32, String)>,
}

#[inline]
fn find_present_by_path(tree: &types::TreeState, path: &str) -> Option<usize> {
    if tree.node_index.len() == tree.live_len() {
        tree.index_of_path(path).filter(|&i| tree.is_present(i))
    } else {
        tree.find_present_slot(|n| n.path == path)
    }
}

#[inline]
fn is_preorder_le(tree: &types::TreeState, a: usize, b: usize) -> bool {
    if a == b { return true; }
    if !tree.topo_is_synced() { return a <= b; }
    let n = tree.live_len();
    let depth = |mut s: usize| -> usize {
        let mut d = 0usize;
        while d < n && let Some(p) = tree.parent_of(s).filter(|&p| p != s) { d += 1; s = p; }
        d
    };
    let (da0, db0) = (depth(a), depth(b));
    let (mut da, mut db, mut ca, mut cb) = (da0, db0, a, b);
    while da > db { let Some(p) = tree.parent_of(ca) else { return ca <= cb }; ca = p; da -= 1; }
    while db > da { let Some(p) = tree.parent_of(cb) else { return ca <= cb }; cb = p; db -= 1; }
    if ca == cb { return da0 <= db0; }
    for _ in 0..da {
        let (Some(pa), Some(pb)) = (tree.parent_of(ca), tree.parent_of(cb)) else { break };
        if pa == pb {
            let (mut fa, mut fb) = (tree.next_sibling(ca), tree.next_sibling(cb));
            while let (Some(na), Some(nb)) = (fa, fb) {
                if na == cb { return true; }
                if nb == ca { return false; }
                fa = tree.next_sibling(na);
                fb = tree.next_sibling(nb);
            }
            return fa.is_some();
        }
        ca = pa; cb = pb;
    }
    ca <= cb
}

#[cold] #[inline(never)]
#[allow(clippy::too_many_arguments)]
fn capture_fold_sections_tree(
    scroll: &mut requests::ScrollTables,
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    old: &types::OldTreeView<'_>,
    old_geom: types::NodeGeom<'_>,
    row: usize,
    prev_remaining: f32,
    scene: &Scene,
) {
    let mut captured = HashSet::default();
    let row_id = tree.node(row).id;
    let mut iter = tree.walk_present_from(row);
    iter.next();
    for i in iter {
        let n = tree.node(i);
        if n.sticky.as_ref().is_none_or(|s| !s.is_top()) { continue; }
        let Some(p) = n.parent() else { continue };
        let pn = tree.node(p);
        if !captured.insert(pn.id) { continue; }
        let key = (row_id, pn.id);
        let prev = if prev_remaining > 0.0 {
            scroll.fold_sections.get(&key).copied().unwrap_or(0.0).min(prev_remaining)
        } else { 0.0 };
        let ph = geom.h(pn);
        let old_h = scene.store().target(pn.id, prop::FRAME)
            .or_else(|| scene_access::frame_or_old_at(tree, old, old_geom, scene, p, pn.id)).map_or(ph, |r| r.h);
        let lost = (old_h + prev - ph).max(0.0);
        if lost > 0.5 {
            scroll.fold_sections.insert(key, lost);
        } else {
            scroll.fold_sections.remove(&key);
        }
    }
}

#[cold] #[inline(never)]
pub(super) fn is_revealed_now_cold(tree: &types::TreeState, tx: &Tx, scroll_path: &str) -> bool {
    tx.reveals_asked().iter().any(|r| {
        in_scope(scroll_path, r.scope.as_deref())
            && tree
                .walk_present_nodes()
                .find(|(_, n)| {
                    n.named(&r.key)
                        && n.parent().and_then(|p| tree.get_node(p)).is_none_or(|pn| in_scope(&pn.path, r.scope.as_deref()))
                })
                .is_some_and(|(i, _)| {
                    std::iter::successors(tree.parent_of(i), |&p| tree.parent_of(p))
                        .find(|&p| {
                            let pn = tree.node(p);
                            pn.scroll.is_some() && pn.scroll_axes.y()
                        })
                        .is_some_and(|p| tree.node(p).path.as_str() == scroll_path)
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
pub(super) fn prepare_closing_row_cold(
    grows: &mut HashMap<NodeId, GrowTrack>,
    margins: &mut HashMap<NodeId, RowMargin>,
    old: NodeId,
    spec: crate::el::GrowthSpec,
    hold: bool,
    above: f32,
) -> f32 {
    let Some(gm) = grows.get_mut(&old) else { return 0.0 };
    let close_spring = if spec.spring == rune_motion::Spring::NONE {
        rune_motion::Spring::NONE
    } else {
        let base = if gm.duration.is_finite() {
            spec.spring.duration.max(gm.duration)
        } else {
            spec.spring.duration
        };
        let mul = if spec.edge.duration.is_finite() {
            spec.edge.duration.max(0.05)
        } else {
            1.0
        };
        rune_motion::Spring::try_new(base * mul, 0.0).unwrap_or(spec.spring)
    };
    let cut = gm.prepare_close(close_spring, hold, above);
    if cut > 0.0 && !margins.is_empty() && let Some(prev) = margins.get(&old).copied() {
        if gm.h > 1e-4 {
            margins.insert(old, RowMargin::scaling(prev.top, prev.bottom, 0.0, 0.0, 0.0, gm.h));
        } else {
            margins.remove(&old);
        }
    }
    cut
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
        capture_fold_sections_tree(scroll, ctx.tree, ctx.geom, ctx.old, ctx.old_geom, ctx.j, ctx.prev_remaining, ctx.scene);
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

#[cold] #[inline(never)]
fn cut_enclosing_shutting_folds_tree(
    tree: &types::TreeState,
    motion: &mut tracks::MotionState,
    geom: types::NodeGeom<'_>,
    c: usize,
    cut: f32,
) {
    if cut <= 0.0 { return; }
    let mut changed = false;
    for anc in std::iter::successors(tree.parent_of(c), |&p| tree.parent_of(p)) {
        let an = tree.node(anc);
        if an.scroll.is_some() && an.scroll_axes.y() { break; }
        if let Some(g_anc) = motion.grows.get_mut(&an.id) {
            if g_anc.shutting_fold() {
                g_anc.cut_nested_above(cut);
                changed = true;
            } else if an.parent().is_some_and(|p| tree.node(p).growth.is_some()) {
                let at = geom.target_tree(tree, anc);
                let new_h = (at[3] - at[1]).max(0.0);
                let take = cut.min((g_anc.h - new_h).max(0.0));
                if take > 0.0 {
                    g_anc.set_exact_h((g_anc.exact_h() - f64::from(take)).max(0.0));
                    g_anc.target = (f64::from(g_anc.target) - f64::from(take)).max(f64::from(new_h)) as f32;
                    changed = true;
                }
            }
        }
    }
    if changed { motion.mark_growth_active(); }
}

#[cold] #[inline(never)]
fn scroll_by_cut_tree(tree: &types::TreeState, scroll: &mut requests::ScrollTables, c: usize, cut: f32) {
    let Some(s) = std::iter::successors(tree.parent_of(c), |&p| tree.parent_of(p))
        .find(|&p| { let pn = tree.node(p); pn.scroll.is_some() && pn.scroll_axes.y() }) else { return };
    let Some(st) = scroll.scrolls.get_mut(&tree.node(s).id) else { return };
    let cut = f64::from(cut);
    let before = st.offset;
    st.offset = (st.offset - cut).max(0.0);
    let actual = st.offset - before;
    if actual.abs() > 1e-6 {
        st.note_anchor_shift(actual);
        st.note_source(crate::ScrollSource::Programmatic);
    }
    st.max = (st.max - cut).max(0.0);
    if let ScrollMode::Glide {
        to: GlideTo::Offset(to) | GlideTo::OffsetDetached(to) | GlideTo::ShrunkEnd(to) | GlideTo::Snap(to),
        ..
    } = &mut st.mode {
        *to = (*to - cut).max(0.0);
    }
}

#[cold] #[inline(never)]
fn give_way_tree(
    tree: &types::TreeState,
    scroll: &requests::ScrollTables,
    motion: &mut tracks::MotionState,
    c: usize,
    held: &[(NodeId, f32)],
) {
    let Some(s) = std::iter::successors(tree.parent_of(c), |&p| tree.parent_of(p))
        .find(|&p| { let pn = tree.node(p); pn.scroll.is_some() && pn.scroll_axes.y() }) else { return };
    let Some(st) = scroll.scrolls.get(&tree.node(s).id) else { return };
    let slack = (st.max - st.offset) as f32 - held.iter().map(|&(_, below)| below).sum::<f32>();
    let travel: f32 = held.iter().filter_map(|(id, _)| motion.grows.get(id)).map(|g| g.h - g.target).sum();
    if travel <= 1.0 || slack >= travel { return; }
    let share = 1.0 - slack.max(0.0) / travel;
    let mut changed = false;
    for (id, _) in held {
        if let Some(g) = motion.grows.get_mut(id) { g.give = Some(share); changed = true; }
    }
    if changed { motion.mark_growth_active(); }
}

impl RuntimeCore {
    /// Off-screen points of a newly closing row `old_id` hidden above its pinned `stick_bottom`
    /// viewport's top edge, so removing a multi-thousand-point row does not animate an empty void
    /// before content above enters.
    #[cold] #[inline(never)]
    pub(super) fn closing_hidden_above_tree(
        &self,
        old_scratch: &types::OldTreeScratch,
        undo: &types::CommitUndo,
        c: usize,
        old_id: NodeId,
        already_cut: f32,
    ) -> f32 {
        if !self.tree.built { return 0.0; }
        let mut s = None;
        for p in std::iter::successors(self.tree.parent_of(c), |&p| self.tree.parent_of(p)) {
            let pn = self.tree.node(p);
            if pn.scroll.is_some() && pn.scroll_axes.y() {
                s = Some(p);
                break;
            }
            // Only a top-level stack under the viewport owns an atomic offset cut.
            if pn.growth.is_some() { return 0.0; }
        }
        let Some(s) = s else { return 0.0 };
        let sn = self.tree.node(s);
        if !sn.scroll.is_some_and(|sp| sp.stick_bottom) { return 0.0; }
        let s_id = sn.id;
        let Some(st) = self.scroll.scrolls.get(&s_id) else { return 0.0 };
        if !st.pinned() || st.slack.height() != 0.0 { return 0.0; }
        if self.scroll.requests.keeps().any(|k| k.viewport == sn.path) { return 0.0; }
        let old = self.tree.old_tree_view(old_scratch, undo);
        if self.paint.drawn.len() != old.saved_slot_len() { return 0.0; }
        let Some(row) = old.old_slot_by_id(old_id, self.tree.slot_of_id(old_id)) else { return 0.0 };
        let Some(view) = old.old_slot_by_id(s_id, Some(s)) else { return 0.0 };
        let scale = self.paint.drawn_scale_at(view);
        if !scale.is_finite() || scale <= 1e-4 { return 0.0; }
        let dr = self.spatial_offset_xywh_old(&old, row, self.paint.drawn[row]);
        let dv = self.spatial_offset_xywh_old(&old, view, self.paint.drawn[view]);
        if dr[3] <= 0.5 || dv[3] <= 0.5 { return 0.0; }
        let above = (dv[1] - dr[1]) / scale;
        if !above.is_finite() || above <= 0.5 { return 0.0; }
        let avail = (st.offset - f64::from(already_cut)).max(0.0) as f32;
        above.min(avail)
    }

    #[cold] #[inline(never)]
    pub(super) fn fold_hidden_above_tree(
        &self,
        old_scratch: &types::OldTreeScratch,
        undo: &types::CommitUndo,
        taffy: &LayoutEngine,
        j: usize,
        to: f32,
    ) -> Option<(f32, String)> {
        let old = self.tree.old_tree_view(old_scratch, undo);
        let old_cap = old.saved_slot_len();
        let stuck_matches_nodes = self.tree.built && self.scroll.stuck.len() == old_cap;
        let stuck_matches_built = !self.tree.built
            && !self.scroll.stuck.is_empty()
            && !self.tree.built_compacted()
            && self.tree.built_slot_cap() == self.scroll.stuck.len();
        if !self.scroll.requests.has_keeps() || (!stuck_matches_nodes && !stuck_matches_built) { return None; }
        let row = &self.tree.node(j).path;
        let within = |path: &str| path.starts_with(row.as_str()) && path.as_bytes().get(row.len()) == Some(&b'/');
        let hold = self.scroll.requests.keeps().filter_map(|k| k.hold.as_ref()).find(|h| within(&h.path))?;
        let mut iter = self.tree.walk_present_from(j);
        iter.next();
        let header = iter.find(|&i| self.tree.node(i).path == hold.path)?;
        let geom = apply_geom(&self.tree, taffy);
        let hdr_bot = geom.target_tree(&self.tree, header)[3];
        if to > hdr_bot - geom.target_tree(&self.tree, j)[1] + 0.5 { return None; }
        let inner_fold_owns_header = std::iter::successors(self.tree.parent_of(header), |&p| self.tree.parent_of(p))
            .take_while(|&p| p != j)
            .any(|anc| {
                let an = self.tree.node(anc);
                an.glide.is_some()
                    && an.parent().is_some_and(|stack| {
                        let sn = self.tree.node(stack);
                        stack != j
                            && sn.growth.is_some()
                            && !sn.instant_changes()
                            && self.commit.virtuals.get(sn.path.as_str()).is_none_or(|v| v.uses_growth_rows())
                    })
                    && {
                        let at = geom.target_tree(&self.tree, anc);
                        let anc_to = at[3] - at[1];
                        anc_to <= hdr_bot - at[1] + 0.5
                            && self.motion.grows.get(&an.id).is_some_and(|g| anc_to < g.target - 1e-4 && g.h > anc_to + 0.01)
                    }
            });
        if inner_fold_owns_header { return None; }
        let header_id = self.tree.node(header).id;
        let was = if stuck_matches_nodes {
            old.old_slot_by_id(header_id, Some(header)).or_else(|| {
                (!self.tree.built_compacted()
                    && self.tree.built_slot_cap() == self.scroll.stuck.len())
                    .then(|| self.tree.built_slot_of_id(header, header_id))
                    .flatten()
            })?
        } else {
            self.tree.built_slot_of_id(header, header_id)?
        };
        let s = self.scroll.stuck[was][1];
        (s > 0.5).then(|| (s, hold.path.as_str().to_owned()))
    }

    fn viewport_spare_tree(&self, geom: types::NodeGeom<'_>, c: usize, stack_h: f32) -> f32 {
        let Some(s) = std::iter::successors(self.tree.parent_of(c), |&p| self.tree.parent_of(p))
            .find(|&p| { let pn = self.tree.node(p); pn.scroll.is_some() && pn.scroll_axes.y() }) else { return 0.0 };
        let content_bottom = self.tree
            .children(s)
            .filter(|&k| self.tree.is_present(k) && {
                let kn = self.tree.node(k);
                kn.in_flow() && !self.is_exiting(kn.id)
            })
            .map(|k| {
                if k == c {
                    geom.target_tree(&self.tree, c)[1] + stack_h
                } else if let Some(ext) = self.motion.stack_extent_node(self.tree.node(k)) {
                    geom.target_tree(&self.tree, k)[1] + ext as f32
                } else {
                    geom.target_tree(&self.tree, k)[3]
                }
            })
            .reduce(f32::max)
            .unwrap_or(geom.target_tree(&self.tree, c)[1] + stack_h);
        (geom.target_tree(&self.tree, s)[3] - geom.inset(self.tree.node(s))[3].max(0.0) - content_bottom).max(0.0)
    }

    #[allow(clippy::too_many_arguments)]
    fn ride_from_end_tree(
        &mut self,
        taffy: &LayoutEngine,
        old_scratch: &types::OldTreeScratch,
        undo: &types::CommitUndo,
        c: usize,
        j: usize,
        ride: (bool, bool, f32),
    ) -> f32 {
        let (giving, lifted, spare) = ride;
        let Some(s) = std::iter::successors(self.tree.parent_of(c), |&p| self.tree.parent_of(p))
            .find(|&p| { let pn = self.tree.node(p); pn.scroll.is_some() && pn.scroll_axes.y() }) else { return 0.0 };
        let s_id = self.tree.node(s).id;
        let pinned = self.scroll.scrolls.get(&s_id).is_some_and(|st| st.pinned());
        if !pinned && !giving { return 0.0; }
        let last_in_j = types::topo::rightmost_present_pub(self.tree.slots_slice(), self.tree.topo(), j);
        let held_above = !giving && !lifted && self.scroll.requests.keeps().any(|k| {
            k.viewport == self.tree.node(s).path
                && (find_present_by_path(&self.tree, &k.path).is_some_and(|i| is_preorder_le(&self.tree, i, last_in_j))
                    || k.virtual_row.as_ref().is_some_and(|(vp, key, _)| {
                        *vp == self.tree.node(c).path
                            && self.commit.virtuals.get(vp.as_str()).is_some_and(|v| {
                                match (v.index_of(key), self.tree.node(j).key.as_deref().and_then(|rk| v.index_of(rk))) {
                                    (Some(ki), Some(ji)) => ki <= ji,
                                    _ => false,
                                }
                            })
                    }))
        });
        if held_above {
            if let Some(st) = self.scroll.scrolls.get_mut(&s_id) { st.unpin(); }
            return 0.0;
        }
        let (anchor_keep, raw_row_y) = {
            let old = self.tree.old_tree_view(old_scratch, undo);
            let drawn_matches = self.paint.drawn.len() == old.saved_slot_len();
            let mut cached_view: Option<Option<usize>> = None;
            let root = self.tree.root_slot().unwrap_or(0);
            let below_slot = next_present_skip_subtree(&self.tree, root, j);
            let anchor_keep = if !pinned && drawn_matches
                && let Some(bs) = below_slot
                && self.tree.node(bs).path.starts_with(self.tree.node(s).path.as_str())
                && let Some(i) = old.old_slot_by_id(self.tree.node(bs).id, Some(bs))
            {
                let view = old.old_slot_by_id(s_id, Some(s));
                cached_view = Some(view);
                view.map(|v| sticky::Keep {
                    path: self.tree.node(bs).path.clone(),
                    viewport: self.tree.node(s).path.clone(),
                    was: sticky::keeps::keep_y_at(&self.paint, self.env.scale, i, v),
                    virtual_row: None, hold: None, fallbacks: Vec::new(), explicit: false, viewport_was: None,
                })
            } else { None };
            let raw_row_y = drawn_matches.then(|| {
                let row = old.old_slot_by_id(self.tree.node(j).id, Some(j))?;
                let view = cached_view.unwrap_or_else(|| old.old_slot_by_id(s_id, Some(s)))?;
                let scale = self.paint.drawn_scale_at(view);
                if scale <= 1e-4 { return None; }
                let dr = self.spatial_offset_xywh_old(&old, row, self.paint.drawn[row]);
                let dv = self.spatial_offset_xywh_old(&old, view, self.paint.drawn[view]);
                Some((dr[1] - dv[1]) / scale)
            }).flatten();
            (anchor_keep, raw_row_y)
        };
        let Self { tree, scroll, motion, .. } = self;
        let tree: &types::TreeState = tree;
        scroll.requests.step(requests::FoldOpens {
            viewport: &tree.node(s).path,
            end: 1,
            index: |path: &str| find_present_by_path(tree, path).map(|i| usize::from(!is_preorder_le(tree, i, last_in_j))),
        });
        if let Some(keep) = anchor_keep {
            scroll.requests.step(requests::Event::Arrive(requests::Request::FoldAnchor(keep)));
        }
        let geom = apply_geom(tree, taffy);
        let shown = raw_row_y.unwrap_or(0.0).max(0.0);
        let leading_hdr = fold_leading_top_header_tree(tree, geom, j);
        let hdr_shown = match (raw_row_y, leading_hdr) {
            (Some(ry), Some((h, inset))) => {
                (ry + (geom.target_tree(tree, h)[1] - geom.target_tree(tree, j)[1]).max(0.0) - inset).max(shown)
            }
            _ => shown,
        };
        let j_id = tree.node(j).id;
        let Some(g) = motion.grows.get_mut(&j_id) else { return 0.0 };
        let below = (g.target - g.h - g.lift()).max(0.0);
        let already_lifted = g.lift() > 1.0 / 64.0;
        let mut desc = tree.walk_present_from(j);
        desc.next();
        let nested = desc.any(|k| tree.node(k).growth.is_some())
            || std::iter::successors(tree.parent_of(c), |&p| tree.parent_of(p))
                .take_while(|&p| p != s)
                .any(|p| tree.node(p).growth.is_some());
        let sweep = if already_lifted || nested {
            f32::INFINITY
        } else {
            let st = geom.target_tree(tree, s);
            hdr_shown.max(((st[3] - st[1]) * 0.55).min(320.0))
        };
        let consumed = if already_lifted { 0.0 } else { (g.target - g.h).max(0.0).min(spare) };
        g.ride_up_within(hdr_shown + below, sweep, spare);
        let lifts = g.has_lift();
        motion.mark_growth_active();
        if lifts && !motion.fold_headers.contains_key(&j_id) && let Some((h, _)) = leading_hdr {
            motion.insert_fold_header(j_id, tree.node(h).path.to_string());
        }
        consumed
    }

    #[cold] #[inline(never)]
    pub(super) fn finish_fold_cuts_cold(
        &mut self,
        stack: (&Stack, &[NodeId]),
        taffy: &LayoutEngine,
        old_scratch: &types::OldTreeScratch,
        undo: &types::CommitUndo,
        c: usize,
        cuts: (f32, &[(NodeId, f32)], &mut Vec<(usize, bool, bool)>),
    ) {
        let (stack, order) = stack;
        let (hidden_cut, held_folds, reopened) = cuts;
        let below: f32 = held_folds.iter().map(|&(_, cut)| cut).sum();
        {
            let Self { tree, motion, scroll, .. } = self;
            let ng = apply_geom(tree, taffy);
            cut_enclosing_shutting_folds_tree(tree, motion, ng, c, hidden_cut + below);
            if hidden_cut > 0.0 { scroll_by_cut_tree(tree, scroll, c, hidden_cut); }
            if !held_folds.is_empty() { give_way_tree(tree, scroll, motion, c, held_folds); }
        }
        if !reopened.is_empty() {
            let stack_h = tracks::MotionState::stack_presented_h(stack, order, &self.motion.grows) as f32;
            let mut remaining_spare = self.viewport_spare_tree(apply_geom(&self.tree, taffy), c, stack_h);
            for (j, giving, lifted) in reopened.drain(..) {
                remaining_spare = (remaining_spare
                    - self.ride_from_end_tree(taffy, old_scratch, undo, c, j, (giving, lifted, remaining_spare)))
                    .max(0.0);
            }
        }
    }

    #[cold] #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn collect_live_rows_cold(
        &self,
        stack: &mut Stack,
        taffy: &LayoutEngine,
        old_scratch: &types::OldTreeScratch,
        undo: &types::CommitUndo,
        rows: &[usize],
        c: usize,
        args: (std::ops::Range<usize>, bool),
        live_by_id: &mut HashMap<NodeId, row_reorder::LiveRow>,
    ) {
        let Some(v) = self.commit.virtuals.get(self.tree.node(c).path.as_str()) else { return };
        let (range, ink) = args;
        let old = self.tree.old_tree_view(old_scratch, undo);
        let new_geom = apply_geom(&self.tree, taffy);
        self.join_live_rows(stack, &old, new_geom, rows, v, &range);
        live_by_id.extend(rows.iter().enumerate().filter_map(|(k, &j)| {
            let node = self.tree.node(j);
            let id = node.id;
            let moves = |&n: &usize| stack.reorder.jump(self.tree.node(n).id) != 0.0;
            let neighbor_changed = stack.order.iter().position(|&old_id| old_id == id).is_some_and(|ok| {
                ok.checked_sub(1).and_then(|p| stack.order.get(p)).copied() != k.checked_sub(1).and_then(|p| rows.get(p)).map(|&n| self.tree.node(n).id)
                    || stack.order.get(ok + 1).copied() != rows.get(k + 1).map(|&n| self.tree.node(n).id)
            });
            let joins = ink && (rows.get(k.wrapping_sub(1)).is_some_and(moves) || rows.get(k + 1).is_some_and(moves) || neighbor_changed || node.vis.row_face.is_some());
            self.live_row(node, &stack.reorder, ink, joins, v, &range)
        }));
    }
}

/// Seeds `ride_phase_base` for newly mounted `El::ride_bottom` (`RowBottom::Move`) descendants of
/// rows whose `pinned_after` just changed, stopping at nested scrollports and growth stacks.
///
/// A freshly mounted bottom-rider (such as a staged opening-tail body) has no prior painted pixel
/// to preserve against the enclosing row's initial `pinned_after` delta; recording that delta as
/// its baseline keeps it in its final resting pixel-snap phase throughout the rise so dropping
/// `ride_bottom` at settle never snaps glyphs by ±1 device pixel at fractional scales, while still
/// absorbing any subsequent `pinned_after` growth that occurs while it remains mounted.
#[cold]
#[inline(never)]
pub(super) fn seed_new_ride_phase_bases_cold(
    tree: &types::TreeState,
    scene: &Scene,
    deltas: &[(NodeId, f64)],
    pinned_after: &HashMap<NodeId, f64>,
    bases: &mut HashMap<NodeId, (f32, f64)>,
    scale: f32,
) {
    let mut stack: rune_core::SmallVec<usize, 16> = rune_core::SmallVec::new();
    for &(row_id, _) in deltas {
        let Some(&after) = pinned_after.get(&row_id) else { continue };
        if after.abs() <= 1e-9 {
            continue;
        }
        let Some(ri) = tree.slot_of_id(row_id) else { continue };
        if !tree.is_present(ri) {
            continue;
        }
        stack.clear();
        for ch in tree.children(ri) {
            if tree.is_present(ch) {
                stack.push(ch);
            }
        }
        while let Some(k) = stack.pop() {
            let n = tree.node(k);
            if matches!(
                n.cold.get().and_then(|c| c.ride_bottom),
                Some(crate::el::RowBottom::Move { .. })
            ) && !scene_access::contains_at(tree, scene, k, n.id)
            {
                bases.insert(n.id, (scale, after));
            }
            if n.scroll.is_some() || n.growth.is_some() {
                continue;
            }
            for ch in tree.children(k) {
                if tree.is_present(ch) {
                    stack.push(ch);
                }
            }
        }
    }
}
