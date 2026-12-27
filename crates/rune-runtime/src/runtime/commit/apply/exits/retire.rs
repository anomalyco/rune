//! Retire removed nodes while preserving their stacking slots and exit visuals.

use super::*;

#[inline]
fn sibling_rank_key(n: &Node, has_sticky: bool) -> (i16, u8) {
    let place = if !has_sticky { 0 }
        else if n.above.is_some() || n.handlers.get().is_some_and(|h| h.modal.is_some()) || n.portal_meta().is_some() { 2 }
        else if n.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.sticky.as_deref()).is_some_and(crate::el::Sticky::has_edge) { 1 }
        else { 0 };
    (n.vis.paint_order, place)
}

#[allow(clippy::too_many_arguments)]
fn plan_exit_slots(
    old: &types::OldTreeView<'_>,
    tree: &types::TreeState,
    scene: &Scene,
    candidates: &[usize],
    culled: &[bool],
    has_sticky: bool,
    had_slots: bool,
    live_slots: &mut HashMap<NodeId, NodeId>,
    parents: &mut Vec<(usize, usize)>,
    next_ranked: &mut Vec<((i16, u8), NodeId)>,
) {
    live_slots.clear();
    parents.clear();
    for &oi in candidates {
        if !old.old_is_present(oi) {
            continue;
        }
        let Some(old_n) = old.old_node(oi) else { continue };
        let old_implicit = old_n.is_implicit_static() && !culled.get(oi).copied().unwrap_or(false);
        if tree.index_of_id(old_n.id).is_some_and(|i| tree.is_present(i))
            || (!had_slots && !old_implicit && !scene.contains(old_n.id))
        {
            continue;
        }
        let Some(old_parent_idx) = old_n.parent() else { continue };
        let Some(parent_idx) = old
            .old_node(old_parent_idx)
            .and_then(|p| tree.index_of_id(p.id))
            .filter(|&p| tree.is_present(p))
        else {
            continue;
        };
        if parents.last().is_none_or(|&(p, _)| p != old_parent_idx) {
            parents.push((old_parent_idx, parent_idx));
        }
    }
    if parents.is_empty() {
        return;
    }
    rune_core::sort::small_sort_unstable_by(parents, |a, b| a.0 < b.0);
    parents.dedup_by_key(|p| p.0);
    for &(old_parent_idx, parent_idx) in parents.iter() {
        let mut next_default: Option<NodeId> = None;
        next_ranked.clear();
        for k in old.old_children_rev(old_parent_idx) {
            if !old.old_is_present(k) {
                continue;
            }
            let Some(s) = old.old_node(k) else { continue };
            if s.parent() != Some(old_parent_idx) {
                continue;
            }
            if let Some(new_idx) = tree.index_of_id(s.id).filter(|&idx| tree.is_present(idx)) {
                let nn = tree.node(new_idx);
                if nn.parent() != Some(parent_idx) {
                    continue;
                }
                let rk = sibling_rank_key(nn, has_sticky);
                if rk == (0, 0) {
                    next_default = Some(s.id);
                } else if let Some(slot) = next_ranked.iter_mut().find(|(r, _)| *r == rk) {
                    slot.1 = s.id;
                } else {
                    next_ranked.push((rk, s.id));
                }
            } else {
                let rk = sibling_rank_key(s, has_sticky);
                let before = if rk == (0, 0) {
                    next_default
                } else {
                    next_ranked.iter().find(|&&(r, _)| r == rk).map(|&(_, id)| id)
                };
                if let Some(before_id) = before {
                    live_slots.insert(s.id, before_id);
                }
            }
        }
        next_ranked.clear();
    }
    parents.clear();
}

#[inline]
fn finish_exit_slots(
    tree: &mut types::TreeState,
    prev_slots: &mut HashMap<NodeId, NodeId>,
    live_slots: &HashMap<NodeId, NodeId>,
) {
    if !tree.has_exiting() {
        tree.exit_slots.clear();
        return;
    }
    if live_slots.is_empty() && tree.exit_slots.is_empty() {
        return;
    }
    finish_exit_slots_cold(tree, prev_slots, live_slots);
}

#[cold] #[inline(never)]
fn finish_exit_slots_cold(
    tree: &mut types::TreeState,
    prev_slots: &mut HashMap<NodeId, NodeId>,
    live_slots: &HashMap<NodeId, NodeId>,
) {
    let mut exit_slots = std::mem::take(&mut tree.exit_slots);
    std::mem::swap(&mut exit_slots, prev_slots);
    exit_slots.clear();
    let limit = live_slots.len() + prev_slots.len();
    for ei in tree.exiting_slots() {
        let n = tree.node(ei);
        let Some(&first) = live_slots.get(&n.id).or_else(|| prev_slots.get(&n.id)) else { continue };
        let (mut target, mut steps) = (first, 0usize);
        while tree.index_of_id(target).is_none() {
            let Some(&next) = live_slots.get(&target).or_else(|| prev_slots.get(&target)) else { break };
            steps += 1;
            if next == n.id || steps > limit { target = n.id; break; }
            target = next;
        }
        if target != n.id && tree.index_of_id(target).is_some_and(|ti| tree.node(ti).parent() == n.parent()) {
            exit_slots.insert(n.id, target);
        }
    }
    prev_slots.clear();
    tree.exit_slots = exit_slots;
}

#[cold] #[inline(never)]
fn collect_cut_declared_cold(
    old: &types::OldTreeView<'_>,
    removed: &[usize],
    tree: &types::TreeState,
) -> HashSet<NodeId> {
    crate::runtime::motion::landed::collect_cut_declared(old, removed, tree)
}

#[cold] #[inline(never)]
fn note_cut_unmounted_cold(
    landed: &mut crate::runtime::motion::landed::Landed,
    cut_unmounted: &mut HashSet<NodeId>,
    old: &Node,
) {
    landed.note_gone(old.path.as_str(), rune_motion::Intent::TRANSITION | rune_motion::Intent::OPACITY);
    cut_unmounted.insert(old.id);
}

#[cold] #[inline(never)]
fn remove_retreating_shadow_cold(
    retreating_shadows: &mut HashMap<NodeId, Vec<crate::runtime::motion::tracks::RetreatingShadow>>,
    id: NodeId,
) {
    retreating_shadows.remove(&id);
}

#[cold] #[inline(never)]
fn prune_hovered_unmounted_cold(
    old: Node,
    hover_within: &[String],
    hover_delays: &crate::runtime::hover_delay::HoverDelays,
    hover_ids: (Option<NodeId>, Option<NodeId>),
    pruned: &mut Vec<Node>,
) {
    let (link_hover_id, text_hover_id) = hover_ids;
    if link_hover_id == Some(old.id) || text_hover_id == Some(old.id)
        || hover_within.iter().any(|p| *p == old.path)
        || hover_delays.paths().any(|p| p == old.path.as_str())
    {
        pruned.push(old);
    }
}

#[cold] #[inline(never)]
fn apply_child_exit_transition_cold(scene: &mut Scene, old: &Node, vis: &Visual, is_exiting: bool, default_transition: Option<Transition>) {
    if let Some(t) = vis.child_exit.as_deref().copied() { scene.set_transition(old.id, t); }
    if is_exiting { return; }
    let default_enter = || {
        let t = vis.child_exit.as_deref().copied().unwrap_or_else(|| super::effective_transition(old, default_transition));
        Anim::from(t.springs.enter)
    };
    if let Some(exit) = vis.child_exit_motion.as_deref().copied() {
        let enter = old.transition_motion.as_deref().map_or_else(default_enter, |&(enter, _)| enter);
        scene.set_transition_motion(old.id, enter, exit);
    }
    if let Some(exit) = vis.child_exit_opacity_motion.as_deref().copied() {
        let enter = old.transition_opacity_motion.as_deref()
            .or_else(|| old.transition_motion.as_deref())
            .map_or_else(default_enter, |&(enter, _)| enter);
        scene.set_transition_opacity_motion(old.id, enter, exit);
    }
}

#[cold] #[inline(never)]
fn apply_collapse_plan_cold(scene: &mut Scene, id: NodeId, plan: CollapsePlan) -> MRect {
    if plan.retarget { scene.set_frame(id, plan.scene, plan.anim); }
    plan.local
}

#[cold] #[inline(never)]
fn remove_lifted_flight_cold(
    scene: &mut Scene,
    old: &Node,
    declared_cut_old: &HashSet<NodeId>,
    cut_unmounted: &mut HashSet<NodeId>,
    landed: &mut Option<&mut crate::runtime::motion::landed::Landed>,
) -> bool {
    // A lifted flight paints outside its ancestors, so it can't fade with an exiting one.
    scene.remove(old.id);
    if scene.contains(old.id) { return false; }
    if let Some(l) = landed.as_mut() && declared_cut_old.contains(&old.id) {
        note_cut_unmounted_cold(l, cut_unmounted, old);
    }
    true
}

#[cold] #[inline(never)]
fn strip_retired_rare_cold(rare: &mut types::NodeRare) {
    for b in &rare.live {
        match b.property {
            crate::live::Property::WidthFrac => rare.retired_size_frac |= types::NodeRare::RETIRED_W_FRAC,
            crate::live::Property::HeightFrac => rare.retired_size_frac |= types::NodeRare::RETIRED_H_FRAC,
            _ => {}
        }
    }
    rare.live.clear();
    rare.native_view = None;
}

/// Clears captured input callbacks and conceals revealed secure text on a retiring node whose
/// exit visual outlives its model.
#[cold] #[inline(never)]
fn sanitize_retiring_secure_cold(old: &mut Node, text: &mut TextSystem, old_w: f32, old_ins: [f32; 4], scale: f32) {
    if old.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.input.is_some()) {
        if let Some(ex) = old.cold.extra_mut() {
            let cold = &mut *ex.cold;
            if let Some(input) = cold.rare.get_mut_if_some().and_then(|r| r.input.as_deref_mut()) {
                let was_revealed = input.edit.masking() == crate::edit::Masking::Shown;
                input.access = None;
                input.key = None;
                input.change = None;
                input.selection_change = None;
                input.adaptive_glyph = None;
                input.on_pill_press = None;
                input.on_pill_secondary = None;
                input.on_input_press = None;
                input.field_menu = None;
                if input.edit.focused { input.edit.focused = false; }
                if input.edit.is_composing() { if input.read_only { input.edit.cancel_composition(); } else { input.edit.finish_composition(); } }
                if input.edit.is_secure() { input.edit.conceal(); }
                if was_revealed && let Some(tn) = ex.text.as_mut() {
                    let spec = &mut tn.spec;
                    spec.replace_content(input.edit.display().0.into());
                    if input.edit.is_hidden_multiline() { spec.wrap = false; }
                    let w = (old_w - old_ins[0] - old_ins[2]).max(0.0);
                    let wrap = spec.wrap.then_some(w * scale);
                    tn.layout = Some(TextLayout::Single(text.layout_for_spec(&spec.as_text_input(scale, false), scale, wrap, line_alignment(spec))));
                    cold.elided = None;
                    tn.epoch = text.text_epoch();
                }
            }
        }
    } else if let Some(tn) = old.cold.text_mut() && tn.spec.redacted && tn.spec.cold.secure_revealed {
        let spec = &mut tn.spec;
        spec.conceal();
        let w = (old_w - old_ins[0] - old_ins[2]).max(0.0);
        let wrap = spec.wrap.then_some(w * scale);
        let mut layout = text.layout_for_spec(&spec.as_text_input(scale, false), scale, wrap, line_alignment(spec));
        let mut elided = None;
        if spec.truncate && layout.full_width() > w * scale + 0.5
            && let Some((cut, e)) = truncated(text, spec, spec.content_str(), scale, w * scale)
        {
            (layout, elided) = (cut, Some(e));
        }
        tn.layout = Some(TextLayout::Single(layout));
        tn.epoch = text.text_epoch();
        old.set_elided(elided);
    }
}

#[cold] #[inline(never)]
fn lay_out_retiring_text_cold(text: &mut TextSystem, old: &mut Node, tables: &types::NodeTables, geom: types::NodeGeom<'_>, scale: f32) {
    relayout::lay_out_text_in_place(text, old, tables, geom, scale);
}

#[derive(Clone, Copy)]
enum UndoRef {
    Updated(usize),
    Removed(usize),
    None,
}

enum RetireAction {
    Drop {
        oi: usize,
        was_removed: bool,
        was_parked: bool,
        undo_ref: UndoRef,
        park: bool,
        retire_text_only: bool,
    },
    Keep {
        oi: usize,
        id: NodeId,
        was_removed: bool,
        was_parked: bool,
        undo_ref: UndoRef,
        need_reinsert: bool,
        surviving_parent: Option<usize>,
        origin: [f32; 2],
        old_box: rune_layout::BoxLayout,
        collapse: Option<MRect>,
    },
}

fn build_undo_ref_map(undo: &types::CommitUndo) -> HashMap<usize, UndoRef> {
    let mut map: HashMap<usize, UndoRef> = HashMap::with_capacity_and_hasher(
        undo.updated_nodes.len() + undo.removed.len(),
        Default::default(),
    );
    for (idx, (s, _)) in undo.updated_nodes.iter().enumerate() {
        map.entry(*s).or_insert(UndoRef::Updated(idx));
    }
    for (idx, (s, _, _, _, _)) in undo.removed.iter().enumerate() {
        map.entry(*s).or_insert(UndoRef::Removed(idx));
    }
    map
}

#[inline]
fn find_undo_ref(undo: &types::CommitUndo, map: &Option<HashMap<usize, UndoRef>>, slot: usize) -> UndoRef {
    if let Some(m) = map {
        return m.get(&slot).copied().unwrap_or(UndoRef::None);
    }
    if let Some(idx) = undo.updated_nodes.iter().position(|(s, _)| *s == slot) {
        return UndoRef::Updated(idx);
    }
    if let Some(idx) = undo.removed.iter().position(|(s, _, _, _, _)| *s == slot) {
        return UndoRef::Removed(idx);
    }
    UndoRef::None
}

#[inline]
fn take_undo_node(undo: &mut types::CommitUndo, r: UndoRef) -> Node {
    match r {
        UndoRef::Updated(idx) => std::mem::replace(&mut undo.updated_nodes[idx].1, Node::tombstone()),
        UndoRef::Removed(idx) => std::mem::replace(&mut undo.removed[idx].1, Node::tombstone()),
        UndoRef::None => Node::tombstone(),
    }
}

#[inline]
fn prepare_retiring_node(old: &mut Node, text: &mut TextSystem, old_box: rune_layout::BoxLayout, scale: f32) {
    if let Some(rare) = old.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
        && (!rare.live.is_empty() || rare.native_view.is_some())
    {
        strip_retired_rare_cold(rare);
    }
    if old.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.input.is_some())
        || old.text().is_some_and(|t| t.redacted && t.cold.secure_revealed)
    {
        sanitize_retiring_secure_cold(old, text, old_box.w, old_box.inset, scale);
    }
    let zt = old.geom_flags.0 & types::NodeGeomFlags::ZERO_TARGET;
    old.geom_flags = types::NodeGeomFlags(types::NodeGeomFlags::EXITING | zt);
}

/// Retires removed slots from `delta.removed` and refreshes surviving previously-exiting slots in
/// `tree.exiting_slots()`. Populates `reinsert` after dropping the temporary `OldTreeView` borrow,
/// re-inserts surviving exiting slots via `TreeState::reinsert_exiting_slot`, marks them exiting
/// in `taffy`, prunes `tree.exiting_boxes`, and updates `tree.exit_slots`.
///
/// Expects `scratch.old_tree` to be populated for `undo` (left populated on return so the caller
/// can reset it via `scratch.old_tree.reset(&undo)`).
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn retire_removed_nodes(
    tree: &mut types::TreeState,
    undo: &mut types::CommitUndo,
    delta: &mut types::CommitDelta,
    scene: &mut Scene,
    taffy: &mut LayoutEngine,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    flying: &super::super::flying::FlyingIndex,
    text: &mut TextSystem,
    scale: f32,
    reduced_motion: bool,
    has_sticky: bool,
    tx: &Tx,
    instant: bool, default_transition: Option<Transition>,
    drew_nothing: &[bool],
    exit_parents: &HashSet<NodeId>,
    park_scene_roots: &[u32],
    scratch: &mut apply_scratch::ApplyScratch,
    retreating_shadows: &mut HashMap<NodeId, Vec<crate::runtime::motion::tracks::RetreatingShadow>>,
    hover_within: &[String],
    hover_delays: &crate::runtime::hover_delay::HoverDelays,
    link_hover_id: Option<NodeId>,
    text_hover_id: Option<NodeId>,
    pruned: &mut Vec<Node>,
    reinsert: &mut Vec<(usize, Node, Option<usize>, [f32; 2])>,
    mut landed: Option<&mut crate::runtime::motion::landed::Landed>,
) {
    reinsert.clear();
    scratch.exit_live_slots.clear();
    if delta.removed.is_empty() && delta.parked.is_empty() && !tree.has_exiting() {
        tree.exit_slots.clear();
        tree.exiting_boxes.clear();
        return;
    }

    let old_scratch = std::mem::take(&mut scratch.old_tree);
    let mut actions: Vec<RetireAction> =
        Vec::with_capacity(delta.removed.len() + delta.parked.len() + tree.exiting_count());
    let text_epoch = text.text_epoch();
    let mut materialized_present_out: Vec<usize> = Vec::new();

    // Phase 1: inspect pre-commit state under `OldTreeView` without mutating `tree` or `undo`.
    {
        let old = tree.old_tree_view(&old_scratch, undo);
        let mut removed_sorted: Vec<usize> =
            Vec::with_capacity(delta.removed.len() + delta.parked.len());
        removed_sorted.extend_from_slice(&delta.removed);
        removed_sorted.extend_from_slice(&delta.parked);
        if removed_sorted.len() > 1 {
            removed_sorted.sort_unstable();
            removed_sorted.dedup();
        }
        let in_removed = |s: usize| removed_sorted.binary_search(&s).is_ok();

        // Pre-commit DFS preorder (newly removed roots before previously exiting roots) keeps
        // `exiting_slots` in DFS preorder for `PaintKeep`. `(slot, was_exiting, seq, was_removed)`
        let cap_est = removed_sorted.len() + tree.exiting_count();
        let mut raw: Vec<(usize, bool, usize, bool)> = Vec::with_capacity(cap_est);
        let mut cand_idx: HashMap<usize, usize> = HashMap::with_capacity_and_hasher(cap_est, Default::default());
        for &s in &removed_sorted {
            if old.was_alive(s) {
                let idx = raw.len();
                cand_idx.insert(s, idx);
                raw.push((s, old.was_exiting(s), idx, true));
            }
        }
        for &s in tree.exiting_slots_slice() {
            if !in_removed(s) && old.was_alive(s) && !cand_idx.contains_key(&s) {
                let idx = raw.len();
                cand_idx.insert(s, idx);
                raw.push((s, true, idx, false));
            }
        }
        let mut roots: Vec<usize> = (0..raw.len())
            .filter(|&i| old.old_parent_of(raw[i].0).is_none_or(|p| !cand_idx.contains_key(&p)))
            .collect();
        if roots.len() > 1 {
            roots.sort_unstable_by_key(|&i| (raw[i].1, raw[i].2));
        }
        let mut ordered: Vec<(usize, bool)> = Vec::with_capacity(raw.len());
        let mut visited = vec![false; raw.len()];
        let mut stack: Vec<usize> = Vec::new();
        for start in roots.into_iter().chain(0..raw.len()) {
            if visited[start] { continue; }
            stack.push(start);
            while let Some(ci) = stack.pop() {
                if visited[ci] { continue; }
                visited[ci] = true;
                let (s, _, _, was_removed) = raw[ci];
                ordered.push((s, was_removed));
                for c in old.old_children_rev(s) {
                    if let Some(&child_ci) = cand_idx.get(&c) && !visited[child_ci] {
                        stack.push(child_ci);
                    }
                }
            }
        }
        let candidates: Vec<usize> = ordered.iter().map(|&(s, _)| s).collect();
        plan_exit_slots(
            &old,
            tree,
            scene,
            &candidates,
            &scratch.culled,
            has_sticky,
            !tree.exit_slots.is_empty(),
            &mut scratch.exit_live_slots,
            &mut scratch.exit_slot_parents,
            &mut scratch.exit_next_ranked,
        );
        let old_geom = tree.prev_geom(taffy);
        let new_geom = types::NodeGeom::curr(
            taffy,
            &tree.local_overrides,
            &tree.exiting_boxes,
            &[],
            &tree.root_origins,
        );
        let mut exits = take_exits_scratch();
        plan_hold_layout_collapses(
            &old, tree, &candidates, old_geom, new_geom, scene, taffy, virtuals, flying,
            reduced_motion, tx, instant, drew_nothing, &scratch.culled, exit_parents, default_transition, &mut exits,
        );
        let ExitsScratch { plans: collapses, retiring_boxes, cut_unmounted, .. } = &mut *exits;
        for &oi in &candidates {
            if let Some(old_n) = old.old_node(oi)
                && !old_n.geom_flags.is_exiting()
                && !tree.index_of_id(old_n.id).is_some_and(|i| tree.is_present(i))
                && (scene.contains(old_n.id) || (old_n.is_implicit_static() && !scratch.culled.get(oi).copied().unwrap_or(false)))
            {
                let r = old_geom.local_of_old(&old, old_n);
                let inset = old_geom.inset(old_n);
                retiring_boxes.insert(old_n.id, rune_layout::BoxLayout { x: r.x, y: r.y, w: r.w, h: r.h, inset });
            }
        }
        let declared_cut_old = if landed.is_some() {
            collect_cut_declared_cold(&old, &candidates, tree)
        } else {
            HashSet::default()
        };
        let undo_entries = undo.updated_nodes.len().saturating_add(undo.removed.len());
        let undo_map = (delta.removed.len().saturating_mul(undo_entries) > 4096)
            .then(|| build_undo_ref_map(undo));
        let mut pending_exiting: HashMap<NodeId, usize> = HashMap::default();
        let mut dropped_exiting: HashSet<NodeId> = HashSet::default();
        let mut reinserted_set: HashSet<usize> = HashSet::default();
        let mut parked_in_scene: HashSet<usize> = HashSet::default();
        let culled = &scratch.culled;

        for &(oi, was_removed) in &ordered {
            let Some(old_n) = old.old_node(oi) else { continue };
            let was_parked = was_removed && !tree.is_alive(oi) && tree.is_parked(oi);
            if was_parked
                && !parked_in_scene.is_empty()
                && (parked_in_scene.contains(&oi)
                    || old_n.parent().is_some_and(|p| parked_in_scene.contains(&p)))
            {
                parked_in_scene.insert(oi);
                actions.push(RetireAction::Drop {
                    oi,
                    was_removed,
                    was_parked: true,
                    undo_ref: UndoRef::None,
                    park: false,
                    retire_text_only: false,
                });
                continue;
            }
            let undo_ref = if was_removed && !was_parked {
                find_undo_ref(undo, &undo_map, oi)
            } else {
                UndoRef::None
            };
            if tree.index_of_id(old_n.id).is_some_and(|i| tree.is_present(i)) {
                actions.push(RetireAction::Drop {
                    oi,
                    was_removed,
                    was_parked,
                    undo_ref,
                    park: false,
                    retire_text_only: true,
                });
                continue;
            }
            let old_parent_slot = old_n.parent();
            let old_parent_id = old_parent_slot.and_then(|p| old.old_node(p)).map(|n| n.id);
            let old_in_scene = scene.contains(old_n.id);
            let old_implicit = !old_in_scene
                && old_n.is_implicit_static()
                && !culled.get(oi).copied().unwrap_or(false);
            if !old_in_scene && !old_implicit {
                if let Some(l) = landed.as_mut()
                    && old_parent_id.is_some_and(|pid| cut_unmounted.contains(&pid))
                {
                    note_cut_unmounted_cold(l, cut_unmounted, old_n);
                }
                let park = culled.get(oi).copied().unwrap_or(false) && old_n.text_epoch() == text_epoch;
                if !was_removed {
                    dropped_exiting.insert(old_n.id);
                }
                actions.push(RetireAction::Drop { oi, was_removed, was_parked, undo_ref, park, retire_text_only: false });
                continue;
            }
            let parent_remained_present = old_parent_id
                .is_none_or(|pid| tree.index_of_id(pid).is_some_and(|i| tree.is_present(i)));
            let mut collapse = None;
            if parent_remained_present {
                let parent_slot = old_parent_id.and_then(|pid| tree.index_of_id(pid));
                let parent_node = parent_slot.map(|p| tree.node(p));
                let parent_now_instant = parent_node.is_some_and(Node::instant_changes);
                let kept_its_exit = old_n.animated_changes() && !old_n.instant_changes();
                let instant_cut = parent_now_instant && !kept_its_exit;
                let node_instant = instant || instant_cut;
                let rides_parent = old_parent_id.is_some_and(|p| exit_parents.contains(&p));
                let is_exiting = !old_implicit && matches!(scene.phase(old_n.id), Some(PresencePhase::Exiting { .. }));
                let unseen_cut = drew_nothing.get(oi).copied().unwrap_or(false);
                if tx.commit.lands() || ((node_instant || tx.unprompted) && !rides_parent && !is_exiting) || unseen_cut {
                    if let Some(l) = landed.as_mut()
                        && ((instant_cut && !rides_parent && !is_exiting)
                            || unseen_cut
                            || declared_cut_old.contains(&old_n.id))
                    {
                        note_cut_unmounted_cold(l, cut_unmounted, old_n);
                    }
                    if old_in_scene {
                        if was_parked
                            && !is_exiting
                            && park_scene_roots.binary_search(&(oi as u32)).is_ok()
                            && scene.park_subtree(oi as u32)
                        {
                            parked_in_scene.insert(oi);
                        } else {
                            if !park_scene_roots.is_empty() {
                                for &r in park_scene_roots {
                                    let rs = r as usize;
                                    if parked_in_scene.contains(&rs)
                                        || !tree.is_parked(rs)
                                        || tree.is_alive(rs)
                                        || matches!(scene.phase_by_slot(r), Some(PresencePhase::Exiting { .. }))
                                        || old.old_node(rs).is_some_and(|rn| tree.index_of_id(rn.id).is_some_and(|i| tree.is_present(i)))
                                    {
                                        continue;
                                    }
                                    let mut anc = old.old_parent_of(rs);
                                    while let Some(a) = anc {
                                        if a == oi {
                                            if scene.park_subtree(r) {
                                                parked_in_scene.insert(rs);
                                            }
                                            break;
                                        }
                                        anc = old.old_parent_of(a);
                                    }
                                }
                            }
                            scene.unmount(old_n.id);
                        }
                    }
                    if !was_removed {
                        dropped_exiting.insert(old_n.id);
                    }
                    actions.push(RetireAction::Drop { oi, was_removed, was_parked, undo_ref, park: false, retire_text_only: false });
                    continue;
                }
                if old_implicit {
                    if let Some(ps) = parent_slot && tree.is_implicit_static(ps) {
                        scene_access::mount_implicit_present_in_retire(
                            tree, scene, taffy, &old, ps, &mut materialized_present_out,
                        );
                    }
                    let old_rect = old_geom.local_of_old(&old, old_n);
                    let was_unpres = tree.is_implicit_unpresented(oi, scene.present_gen());
                    let pslot = old_parent_id.and_then(|pid| scene.slot_of(pid));
                    scene.insert_implicit_resting(
                        None,
                        !was_unpres,
                        old_n.id,
                        old_parent_id,
                        pslot,
                        old_rect,
                        old_n.vis.opacity,
                        Corners(old_n.vis.radii()),
                        rune_motion::Color::TRANSPARENT,
                        default_transition,
                        false, 0.0,
                    );
                } else if !is_exiting { super::sync_default_exit_transition(scene, old_n, default_transition); }
                if let Some(vis) = parent_node.map(|p| &p.vis)
                    && (vis.child_exit.is_some()
                        || (!is_exiting && (vis.child_exit_motion.is_some() || vis.child_exit_opacity_motion.is_some())))
                {
                    apply_child_exit_transition_cold(scene, old_n, vis, is_exiting, default_transition);
                }
                scene.remove_delayed(old_n.id, old_n.vis.exit_delay);
                if !scene.contains(old_n.id) {
                    if let Some(l) = landed.as_mut() && declared_cut_old.contains(&old_n.id) {
                        note_cut_unmounted_cold(l, cut_unmounted, old_n);
                    }
                    if !was_removed {
                        dropped_exiting.insert(old_n.id);
                    }
                    actions.push(RetireAction::Drop { oi, was_removed, was_parked, undo_ref, park: false, retire_text_only: false });
                    continue;
                }
                if let Some(plan) = collapses.get(&oi).copied() {
                    collapse = Some(apply_collapse_plan_cold(scene, old_n.id, plan));
                }
            } else if old_implicit {
                // `ordered` is DFS preorder (parents before children): if our removed parent was
                // instant-cut or dropped, drop this implicit descendant in O(1); if our parent
                // entered an animated exit, materialize this descendant under it so it fades along.
                let parent_kept_in_scene = old_parent_id.is_some_and(|pid| scene.contains(pid));
                if !parent_kept_in_scene {
                    if let Some(l) = landed.as_mut()
                        && old_parent_id.is_some_and(|pid| cut_unmounted.contains(&pid))
                    {
                        note_cut_unmounted_cold(l, cut_unmounted, old_n);
                    }
                    if !was_removed {
                        dropped_exiting.insert(old_n.id);
                    }
                    actions.push(RetireAction::Drop { oi, was_removed, was_parked, undo_ref, park: false, retire_text_only: false });
                    continue;
                }
                let old_rect = old_geom.local_of_old(&old, old_n);
                let was_unpres = tree.is_implicit_unpresented(oi, scene.present_gen());
                let pslot = old_parent_id.and_then(|pid| scene.slot_of(pid));
                scene.insert_implicit_resting(
                    None,
                    !was_unpres,
                    old_n.id,
                    old_parent_id,
                    pslot,
                    old_rect,
                    old_n.vis.opacity,
                    Corners(old_n.vis.radii()),
                    rune_motion::Color::TRANSPARENT,
                    default_transition,
                    false,
                    0.0,
                );
            } else if !tx.commit.lands()
                && !old_n.vis.flight_in_place
                && flying.contains(old_n.id)
                && remove_lifted_flight_cold(scene, old_n, &declared_cut_old, cut_unmounted, &mut landed)
            {
                if !was_removed {
                    dropped_exiting.insert(old_n.id);
                }
                actions.push(RetireAction::Drop { oi, was_removed, was_parked, undo_ref, park: false, retire_text_only: false });
                continue;
            }
            let surviving_parent = old_parent_id.and_then(|pid| {
                if dropped_exiting.contains(&pid) {
                    return None;
                }
                tree.index_of_id(pid).or_else(|| pending_exiting.get(&pid).copied())
            });
            let origin = old.old_origin(oi);
            let old_box = if old_n.geom_flags.is_exiting() {
                tree.exiting_boxes.get(&old_n.id).copied().unwrap_or(rune_layout::BoxLayout::ZERO)
            } else {
                retiring_boxes.remove(&old_n.id).unwrap_or(rune_layout::BoxLayout::ZERO)
            };
            let need_reinsert = was_removed
                || surviving_parent != old_parent_slot
                || old_parent_slot.is_some_and(|op| in_removed(op) || reinserted_set.contains(&op));
            if was_removed {
                pending_exiting.insert(old_n.id, oi);
            }
            if need_reinsert && !was_removed {
                reinserted_set.insert(oi);
            }
            actions.push(RetireAction::Keep {
                oi,
                id: old_n.id,
                was_removed,
                was_parked,
                undo_ref,
                need_reinsert,
                surviving_parent,
                origin,
                old_box,
                collapse,
            });
        }
    }

    // Clear IMPLICIT_STATIC on any surviving present ancestors materialized during Phase 1.
    for s in materialized_present_out {
        if tree.is_present(s) && tree.is_implicit_static(s) {
            tree.set_implicit_static(s, false);
            tree.clear_implicit_unpresented(s);
        }
    }

    // Phase 2: apply drops, sanitize/layout retained exits, and collect `reinsert` entries.
    let has_hover_prune = !hover_within.is_empty()
        || !hover_delays.is_empty()
        || link_hover_id.is_some()
        || text_hover_id.is_some();
    let drop_unmounted = |mut old: Node, park: bool, text: &mut TextSystem, retreating_shadows: &mut HashMap<NodeId, Vec<crate::runtime::motion::tracks::RetreatingShadow>>, pruned: &mut Vec<Node>| {
        if let Some(tl) = old.take_text_layout() {
            if park && matches!(tl, TextLayout::Single(_) | TextLayout::Columns(_)) {
                text.park_culled_layout(tl);
            } else {
                text.retire_text_layout(tl);
            }
        }
        if !retreating_shadows.is_empty() {
            remove_retreating_shadow_cold(retreating_shadows, old.id);
        }
        if has_hover_prune {
            prune_hovered_unmounted_cold(old, hover_within, hover_delays, (link_hover_id, text_hover_id), pruned);
        }
    };
    let mut need_compact_exiting = false;
    for action in actions {
        match action {
            RetireAction::Drop { oi, was_removed, was_parked, undo_ref, park, retire_text_only } => {
                if was_removed && was_parked {
                    let (id, tl_opt, should_prune_hover) = {
                        let n = &mut tree.slots_slice_mut()[oi];
                        let id = n.id;
                        let tl_opt = if n.has_text() {
                            if crate::runtime::commit::memo_reuse::parked::text_layout_invalidates_epoch(n) {
                                n.epoch = 0;
                            }
                            n.take_text_layout()
                        } else {
                            None
                        };
                        let hover = !retire_text_only
                            && has_hover_prune
                            && (link_hover_id == Some(id)
                                || text_hover_id == Some(id)
                                || hover_within.iter().any(|p| *p == n.path)
                                || hover_delays.paths().any(|p| p == n.path.as_str()));
                        (id, tl_opt, hover)
                    };
                    if let Some(tl) = tl_opt {
                        if !retire_text_only
                            && park
                            && matches!(tl, TextLayout::Single(_) | TextLayout::Columns(_))
                        {
                            text.park_culled_layout(tl);
                        } else {
                            text.retire_text_layout(tl);
                        }
                    }
                    if !retire_text_only {
                        if !retreating_shadows.is_empty() {
                            remove_retreating_shadow_cold(retreating_shadows, id);
                        }
                        if should_prune_hover {
                            pruned.push(tree.slots_slice()[oi].clone());
                        }
                    }
                } else if was_removed {
                    let mut old = take_undo_node(undo, undo_ref);
                    if retire_text_only {
                        if let Some(tl) = old.take_text_layout() {
                            text.retire_text_layout(tl);
                        }
                    } else {
                        drop_unmounted(old, park, text, retreating_shadows, pruned);
                    }
                } else if tree.is_alive(oi) {
                    let old = tree.free_slot(oi);
                    tree.node_index.remove(&old.id);
                    delta.removed.push(oi);
                    taffy.release_exiting_slots(std::iter::once((old.id.0, rune_layout::SlotId(oi as u32))));
                    need_compact_exiting = true;
                    drop_unmounted(old, park, text, retreating_shadows, pruned);
                }
            }
            RetireAction::Keep {
                oi,
                id,
                was_removed,
                was_parked,
                undo_ref,
                need_reinsert,
                surviving_parent,
                origin,
                old_box,
                collapse,
            } => {
                if !need_reinsert {
                    if scene.slot_raw(oi as u32) == rune_motion::SCENE_NONE {
                        scene.set_external_slot(id, oi as u32);
                    }
                    prepare_retiring_node(tree.node_mut(oi), text, old_box, scale);
                    tree.exiting_boxes.insert(id, old_box);
                    if tree.node(oi).text_layout().is_none() {
                        let (node, tables, overrides, exiting_boxes, _, origins) = tree.split_node_mut(oi);
                        let ex_geom = types::NodeGeom::curr(taffy, overrides, exiting_boxes, &[], origins);
                        lay_out_retiring_text_cold(text, node, tables, ex_geom, scale);
                    }
                    if let Some(collapsed_local) = collapse {
                        if let Some(b) = tree.exiting_boxes.get_mut(&id) {
                            (b.x, b.y, b.w, b.h) = (collapsed_local.x, collapsed_local.y, collapsed_local.w, collapsed_local.h);
                        }
                        tree.node_mut(oi).set_collapsing(true);
                    }
                } else {
                    let mut old = if was_removed {
                        if was_parked {
                            let n = &mut tree.slots_slice_mut()[oi];
                            let cloned = n.clone();
                            if let Some(tl) =
                                crate::runtime::commit::memo_reuse::parked::strip_parked_node_in_place(n)
                            {
                                text.retire_text_layout(tl);
                            }
                            cloned
                        } else {
                            take_undo_node(undo, undo_ref)
                        }
                    } else {
                        let n = tree.free_slot(oi);
                        tree.node_index.remove(&n.id);
                        need_compact_exiting = true;
                        n
                    };
                    prepare_retiring_node(&mut old, text, old_box, scale);
                    tree.exiting_boxes.insert(old.id, old_box);
                    // A resize that laid the tree out again took the text layouts before the view ran.
                    if old.text_layout().is_none() {
                        let ex_geom = types::NodeGeom::curr(
                            taffy,
                            &tree.local_overrides,
                            &tree.exiting_boxes,
                            &[],
                            &tree.root_origins,
                        );
                        lay_out_retiring_text_cold(text, &mut old, &tree.tables, ex_geom, scale);
                    }
                    if let Some(collapsed_local) = collapse {
                        if let Some(b) = tree.exiting_boxes.get_mut(&old.id) {
                            (b.x, b.y, b.w, b.h) = (collapsed_local.x, collapsed_local.y, collapsed_local.w, collapsed_local.h);
                        }
                        old.set_collapsing(true);
                    }
                    reinsert.push((oi, old, surviving_parent, origin));
                }
            }
        }
    }
    if need_compact_exiting {
        let len = tree.exiting_slots_slice().len();
        let mut write = 0usize;
        for read in 0..len {
            let s = tree.exiting_slots_slice()[read];
            if tree.is_exiting(s) {
                tree.exiting_slots_mut()[write] = s;
                write += 1;
            }
        }
        tree.exiting_slots_mut().truncate(write);
    }

    // Phase 3: re-insert surviving exiting slots in parent-before-child order.
    for (slot, node, parent, origin) in reinsert.drain(..) {
        if !tree.local_overrides.is_empty() {
            tree.local_overrides.remove(&node.id);
        }
        let id = node.id;
        tree.reinsert_exiting_slot(slot, node, parent, origin, delta);
        scene.set_external_slot(id, slot as u32);
        taffy.mark_slot_exiting(rune_layout::SlotId(slot as u32));
    }

    // Retire any leftover text layouts on transient (inserted-then-removed) `undo.removed` nodes.
    for (_, old, _, _, _) in &mut undo.removed {
        if let Some(tl) = old.take_text_layout() {
            text.retire_text_layout(tl);
        }
    }

    if !tree.has_exiting() {
        tree.exiting_boxes.clear();
    } else if !tree.exiting_boxes.is_empty() {
        tree.prune_exiting_boxes();
    }
    finish_exit_slots(tree, &mut scratch.exit_slots_prev, &scratch.exit_live_slots);
    scratch.exit_live_slots.clear();
    scratch.old_tree = old_scratch;
}
