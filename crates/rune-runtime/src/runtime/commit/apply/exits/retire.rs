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
    node_index: &NodeIndex,
    scene: &Scene,
    nodes: &[Node],
    old_nodes: &[Node],
    old_ids: &[NodeId],
    old_present_len: usize,
    present_len: usize,
    has_sticky: bool,
    had_slots: bool,
    live_slots: &mut HashMap<NodeId, NodeId>,
    parents: &mut Vec<(usize, usize)>,
    next_ranked: &mut Vec<((i16, u8), NodeId)>,
    parent_map: &mut HashMap<usize, usize>,
    next_by_parent: &mut HashMap<(usize, (i16, u8)), NodeId>,
) {
    live_slots.clear();
    parents.clear();
    let live_end = old_present_len.min(old_nodes.len());
    for old in &old_nodes[..live_end] {
        if old.is_moved_stub() || node_index.contains_key(&old.id) || (!had_slots && !scene.contains(old.id)) { continue; }
        let Some(old_parent_idx) = old.parent() else { continue };
        let Some(&parent_idx) = old_ids.get(old_parent_idx).and_then(|pid| node_index.get(pid)).filter(|&&p| p < present_len) else { continue };
        if parents.last().is_none_or(|&(p, _)| p != old_parent_idx) { parents.push((old_parent_idx, parent_idx)); }
    }
    if parents.is_empty() { return; }
    rune_core::sort::small_sort_unstable_by(parents, |a, b| a.0 < b.0);
    parents.dedup_by_key(|p| p.0);
    if parents.len() == 1 {
        let (old_parent_idx, parent_idx) = parents[0];
        let start = old_parent_idx + 1;
        let mut end = start;
        while end < live_end && old_nodes[end].parent().is_some_and(|p| p >= old_parent_idx) { end += 1; }
        let mut next_default: Option<NodeId> = None;
        next_ranked.clear();
        for s in old_nodes[start..end].iter().rev() {
            if s.parent() != Some(old_parent_idx) { continue; }
            if let Some(&new_idx) = node_index.get(&s.id).filter(|&&idx| idx < present_len) {
                if nodes[new_idx].parent() != Some(parent_idx) { continue; }
                let rk = sibling_rank_key(&nodes[new_idx], has_sticky);
                if rk == (0, 0) { next_default = Some(s.id); }
                else if let Some(slot) = next_ranked.iter_mut().find(|(r, _)| *r == rk) { slot.1 = s.id; }
                else { next_ranked.push((rk, s.id)); }
            } else if !s.is_moved_stub() {
                let rk = sibling_rank_key(s, has_sticky);
                let before = if rk == (0, 0) { next_default } else { next_ranked.iter().find(|&&(r, _)| r == rk).map(|&(_, id)| id) };
                if let Some(before_id) = before { live_slots.insert(s.id, before_id); }
            }
        }
        next_ranked.clear();
    } else {
        plan_exit_slots_multi_cold(
            node_index, nodes, &old_nodes[..live_end], present_len, has_sticky, parents,
            (parent_map, next_by_parent, live_slots),
        );
    }
    parents.clear();
}

#[cold] #[inline(never)]
fn plan_exit_slots_multi_cold(
    node_index: &NodeIndex,
    nodes: &[Node],
    old_live: &[Node],
    present_len: usize,
    has_sticky: bool,
    parents: &[(usize, usize)],
    maps: (&mut HashMap<usize, usize>, &mut HashMap<(usize, (i16, u8)), NodeId>, &mut HashMap<NodeId, NodeId>),
) {
    let (parent_map, next_by_parent, live_slots) = maps;
    parent_map.clear();
    parent_map.extend(parents.iter().copied());
    next_by_parent.clear();
    for s in old_live.iter().rev() {
        let Some(old_parent_idx) = s.parent() else { continue };
        let Some(&parent_idx) = parent_map.get(&old_parent_idx) else { continue };
        if let Some(&new_idx) = node_index.get(&s.id).filter(|&&idx| idx < present_len) {
            if nodes[new_idx].parent() != Some(parent_idx) { continue; }
            next_by_parent.insert((old_parent_idx, sibling_rank_key(&nodes[new_idx], has_sticky)), s.id);
        } else if !s.is_moved_stub()
            && let Some(&before_id) = next_by_parent.get(&(old_parent_idx, sibling_rank_key(s, has_sticky)))
        {
            live_slots.insert(s.id, before_id);
        }
    }
    parent_map.clear();
    next_by_parent.clear();
}

#[inline]
fn finish_exit_slots(
    node_index: &NodeIndex,
    exit_slots: &mut HashMap<NodeId, NodeId>,
    prev_slots: &mut HashMap<NodeId, NodeId>,
    live_slots: &HashMap<NodeId, NodeId>,
    nodes: &[Node],
    present_len: usize,
) {
    if nodes.len() == present_len { exit_slots.clear(); return; }
    if live_slots.is_empty() && exit_slots.is_empty() { return; }
    finish_exit_slots_cold(node_index, exit_slots, prev_slots, live_slots, nodes, present_len);
}

#[cold] #[inline(never)]
fn finish_exit_slots_cold(
    node_index: &NodeIndex,
    exit_slots: &mut HashMap<NodeId, NodeId>,
    prev_slots: &mut HashMap<NodeId, NodeId>,
    live_slots: &HashMap<NodeId, NodeId>,
    nodes: &[Node],
    present_len: usize,
) {
    std::mem::swap(exit_slots, prev_slots);
    exit_slots.clear();
    let limit = live_slots.len() + prev_slots.len();
    for n in &nodes[present_len..] {
        let Some(&first) = live_slots.get(&n.id).or_else(|| prev_slots.get(&n.id)) else { continue };
        let (mut target, mut steps) = (first, 0usize);
        while !node_index.contains_key(&target) {
            let Some(&next) = live_slots.get(&target).or_else(|| prev_slots.get(&target)) else { break };
            steps += 1;
            if next == n.id || steps > limit { target = n.id; break; }
            target = next;
        }
        if target != n.id && node_index.get(&target).is_some_and(|&ti| nodes[ti].parent() == n.parent()) {
            exit_slots.insert(n.id, target);
        }
    }
    prev_slots.clear();
}

#[cold] #[inline(never)]
fn collect_cut_declared_cold(
    old_nodes: &[Node], old_ids: &[NodeId], nodes: &[Node], present_len: usize, node_index: &NodeIndex,
) -> HashSet<NodeId> {
    crate::runtime::motion::landed::collect_cut_declared(old_nodes, old_ids, nodes, present_len, node_index)
}

#[cold] #[inline(never)]
fn note_cut_unmounted_cold(
    landed: &mut crate::runtime::motion::landed::Landed, cut_unmounted: &mut HashSet<NodeId>, old: &Node,
) {
    landed.note_gone(old.path.as_str(), rune_motion::Intent::TRANSITION | rune_motion::Intent::OPACITY);
    cut_unmounted.insert(old.id);
}

#[cold] #[inline(never)]
fn remove_retreating_shadow_cold(
    retreating_shadows: &mut HashMap<NodeId, Vec<crate::runtime::motion::tracks::RetreatingShadow>>, id: NodeId,
) {
    retreating_shadows.remove(&id);
}

#[cold] #[inline(never)]
fn prune_hovered_unmounted_cold(
    old: Node, hover_within: &[String], hover_delays: &crate::runtime::hover_delay::HoverDelays,
    hover_ids: (Option<NodeId>, Option<NodeId>), pruned: &mut Vec<Node>,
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
fn apply_child_exit_transition_cold(scene: &mut Scene, old: &Node, vis: &Visual, is_exiting: bool) {
    if let Some(t) = vis.child_exit.as_deref().copied() { scene.set_transition(old.id, t); }
    if is_exiting { return; }
    let default_enter = || {
        let t = vis.child_exit.as_deref().copied().or_else(|| old.transition()).unwrap_or_else(Transition::opacity);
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
    scene: &mut Scene, old: &Node, declared_cut_old: &HashSet<NodeId>,
    cut_unmounted: &mut HashSet<NodeId>, landed: &mut Option<&mut crate::runtime::motion::landed::Landed>,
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
                if input.edit.is_composing() { input.edit.cancel_composition(); }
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

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn retire_removed_nodes(
    node_index: &mut NodeIndex,
    exit_slots: &mut HashMap<NodeId, NodeId>,
    exiting_boxes: &mut HashMap<NodeId, rune_layout::BoxLayout>,
    old_origins: &[[f32; 2]],
    next_origins: &mut Vec<[f32; 2]>,
    prev_overrides: &HashMap<NodeId, MRect>,
    next_overrides: &HashMap<NodeId, MRect>,
    hidden_boxes: &[(NodeId, rune_layout::BoxLayout)],
    tables: &types::NodeTables,
    scene: &mut Scene,
    taffy: &LayoutEngine,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    flying: &super::super::flying::FlyingIndex,
    text: &mut TextSystem,
    scale: f32,
    reduced_motion: bool,
    has_sticky: bool,
    nodes: &mut Vec<Node>,
    old_nodes: &mut Vec<Node>,
    old_present_len: usize,
    present_len: usize,
    tx: &Tx,
    instant: bool,
    drew_nothing: &[bool],
    exit_parents: &HashSet<NodeId>,
    scratch: &mut apply_scratch::ApplyScratch,
    retreating_shadows: &mut HashMap<NodeId, Vec<crate::runtime::motion::tracks::RetreatingShadow>>,
    hover_within: &[String],
    hover_delays: &crate::runtime::hover_delay::HoverDelays,
    link_hover_id: Option<NodeId>,
    text_hover_id: Option<NodeId>,
    pruned: &mut Vec<Node>,
    mut landed: Option<&mut crate::runtime::motion::landed::Landed>,
) {
    scratch.old_ids.clear();
    scratch.old_ids.extend(old_nodes.iter().map(|n| n.id));
    plan_exit_slots(
        node_index,
        scene,
        nodes,
        old_nodes,
        &scratch.old_ids,
        old_present_len,
        present_len,
        has_sticky,
        !exit_slots.is_empty(),
        &mut scratch.exit_live_slots,
        &mut scratch.exit_slot_parents,
        &mut scratch.exit_next_ranked,
        &mut scratch.exit_parent_map,
        &mut scratch.exit_next_by_parent,
    );
    let old_ids = &scratch.old_ids;
    let culled = &scratch.culled;
    let text_epoch = text.text_epoch();
    let old_geom = types::NodeGeom::prev(taffy, prev_overrides, exiting_boxes, hidden_boxes, old_origins);
    let new_geom = types::NodeGeom::curr(taffy, next_overrides, exiting_boxes, &[], next_origins);
    let mut exits = take_exits_scratch();
    plan_hold_layout_collapses(
        node_index, tables, scene, taffy, virtuals, flying, reduced_motion,
        nodes, old_nodes, old_geom, new_geom, old_ids, old_present_len, present_len, tx, instant, drew_nothing, exit_parents,
        &mut exits,
    );
    let ExitsScratch { plans: collapses, retiring_boxes, cut_unmounted, .. } = &mut *exits;
    for (oi, old) in old_nodes.iter().enumerate() {
        if !old.is_moved_stub() && !old.geom_flags.is_exiting() && !node_index.contains_key(&old.id) && scene.contains(old.id) {
            let r = old_geom.local(old_nodes, oi);
            let inset = old_geom.inset(old);
            retiring_boxes.insert(old.id, rune_layout::BoxLayout { x: r.x, y: r.y, w: r.w, h: r.h, inset });
        }
    }
    let declared_cut_old = if landed.is_some() {
        collect_cut_declared_cold(old_nodes, old_ids, nodes, present_len, node_index)
    } else { HashSet::default() };
    let has_hover_prune =
        !hover_within.is_empty() || !hover_delays.is_empty() || link_hover_id.is_some() || text_hover_id.is_some();
    let mut drop_unmounted = |mut old: Node, park: bool, text: &mut TextSystem| {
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
    // Only the nodes that left are moved out; the rest drop where they are.
    for (oi, mut old) in old_nodes.drain(..).enumerate() {
        if old.is_moved_stub() {
            std::mem::forget(old);
            continue;
        }
        if node_index.contains_key(&old.id) {
            if let Some(tl) = old.take_text_layout() {
                text.retire_text_layout(tl);
            }
            continue;
        }
        let old_parent_id = old.parent().and_then(|p| old_ids.get(p).copied());
        if !scene.contains(old.id) {
            if let Some(l) = landed.as_mut() && old_parent_id.is_some_and(|pid| cut_unmounted.contains(&pid)) {
                note_cut_unmounted_cold(l, cut_unmounted, &old);
            }
            let park = culled.get(oi).copied().unwrap_or(false) && old.text_epoch() == text_epoch;
            drop_unmounted(old, park, text);
            continue;
        }
        let parent_remained_present =
            old_parent_id.is_none_or(|pid| node_index.get(&pid).is_some_and(|&i| i < present_len));
        let mut collapse = None;
        if parent_remained_present {
            let parent_now_instant = old_parent_id.and_then(|pid| node_index.get(&pid)).is_some_and(|&p| nodes[p].instant_changes());
            let kept_its_exit = old.animated_changes() && !old.instant_changes();
            let instant_cut = parent_now_instant && !kept_its_exit;
            let instant = instant || instant_cut;
            let rides_parent = old_parent_id.is_some_and(|p| exit_parents.contains(&p));
            let is_exiting = matches!(scene.phase(old.id), Some(PresencePhase::Exiting { .. }));
            let unseen_cut = drew_nothing.get(oi).copied().unwrap_or(false);
            if tx.commit.lands() || ((instant || tx.unprompted) && !rides_parent && !is_exiting) || unseen_cut {
                if let Some(l) = landed.as_mut() && ((instant_cut && !rides_parent && !is_exiting) || unseen_cut || declared_cut_old.contains(&old.id)) {
                    note_cut_unmounted_cold(l, cut_unmounted, &old);
                }
                scene.unmount(old.id);
                drop_unmounted(old, false, text);
                continue;
            } else {
                if let Some(vis) = old_parent_id.and_then(|pid| node_index.get(&pid)).map(|&p| &nodes[p].vis)
                    && (vis.child_exit.is_some() || (!is_exiting && (vis.child_exit_motion.is_some() || vis.child_exit_opacity_motion.is_some())))
                {
                    apply_child_exit_transition_cold(scene, &old, vis, is_exiting);
                }
                scene.remove_delayed(old.id, old.vis.exit_delay);
                if !scene.contains(old.id) {
                    if let Some(l) = landed.as_mut() && declared_cut_old.contains(&old.id) {
                        note_cut_unmounted_cold(l, cut_unmounted, &old);
                    }
                    drop_unmounted(old, false, text);
                    continue;
                }
                if let Some(plan) = collapses.get(&oi).copied() {
                    collapse = Some(apply_collapse_plan_cold(scene, old.id, plan));
                }
            }
        } else if !tx.commit.lands() && !old.vis.flight_in_place && flying.contains(old.id)
            && remove_lifted_flight_cold(scene, &old, &declared_cut_old, cut_unmounted, &mut landed)
        {
            drop_unmounted(old, false, text);
            continue;
        }
        old.set_parent(old_parent_id.and_then(|pid| node_index.get(&pid).copied()));
        if let Some(rare) = old.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
            && (!rare.live.is_empty() || rare.native_view.is_some())
        {
            strip_retired_rare_cold(rare);
        }
        let old_box = if old.geom_flags.is_exiting() {
            exiting_boxes.get(&old.id).copied().unwrap_or(rune_layout::BoxLayout::ZERO)
        } else {
            retiring_boxes.remove(&old.id).unwrap_or(rune_layout::BoxLayout::ZERO)
        };
        if old.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.input.is_some())
            || old.text().is_some_and(|t| t.redacted && t.cold.secure_revealed)
        {
            sanitize_retiring_secure_cold(&mut old, text, old_box.w, old_box.inset, scale);
        }
        exiting_boxes.insert(old.id, old_box);
        let zt = old.geom_flags.0 & types::NodeGeomFlags::ZERO_TARGET;
        old.geom_flags = types::NodeGeomFlags(types::NodeGeomFlags::EXITING | zt);
        // A resize that laid the tree out again took the text layouts before the view ran.
        if old.text_layout().is_none() {
            let ex_geom = types::NodeGeom::curr(taffy, next_overrides, exiting_boxes, &[], next_origins);
            lay_out_retiring_text_cold(text, &mut old, tables, ex_geom, scale);
        }
        if let Some(collapsed_local) = collapse {
            if let Some(b) = exiting_boxes.get_mut(&old.id) {
                (b.x, b.y, b.w, b.h) = (collapsed_local.x, collapsed_local.y, collapsed_local.w, collapsed_local.h);
            }
            old.set_collapsing(true);
        }
        node_index.insert(old.id, nodes.len());
        nodes.push(old);
        next_origins.push(old_origins.get(oi).copied().unwrap_or([0.0, 0.0]));
    }
    if nodes.len() == present_len {
        exiting_boxes.clear();
    } else if !exiting_boxes.is_empty() {
        exiting_boxes.retain(|id, _| node_index.get(id).is_some_and(|&i| i >= present_len));
    }
    finish_exit_slots(
        node_index,
        exit_slots,
        &mut scratch.exit_slots_prev,
        &scratch.exit_live_slots,
        nodes,
        present_len,
    );
    scratch.exit_live_slots.clear();
}
