//! Growth stack reconciliation during `RuntimeCore::apply`: merging row order, retargeting
//! `GrowTrack`s, closing/reopening folds, reorder jumps and live-growth row tracking.
use super::*;

mod cold;
#[doc(hidden)] pub mod helpers;
#[doc(hidden)] pub mod nested;

#[doc(hidden)] pub use helpers::{resolve_margin_len, resolve_stack_margins};
use helpers::{apply_causal_pinned_deltas, merge_growth_order, rides_from_end};

#[inline]
pub(crate) fn slot_depth(tree: &types::TreeState, mut s: usize) -> usize {
    let mut d = 0usize;
    let limit = tree.live_len();
    while d < limit && let Some(p) = tree.parent_of(s).filter(|&p| p != s) {
        d += 1;
        s = p;
    }
    d
}

/// Orders `(slot, id)` growth stacks deepest-first (tie-breaking by descending slot) so inner
/// stacks step and place before enclosing stacks read `nested_deficits`, even when sparse
/// `SlotId`s are recycled out of pre-order.
#[inline]
pub(crate) fn sort_stacks_bottom_up(tree: &types::TreeState, order: &mut [(usize, NodeId)]) {
    if order.len() <= 1 {
        return;
    }
    let mut keyed: rune_core::SmallVec<(usize, usize, u64), 8> =
        rune_core::SmallVec::with_capacity(order.len());
    for &(ci, cid) in order.iter() {
        keyed.push((slot_depth(tree, ci), ci, cid.0));
    }
    keyed.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (dst, &(_, ci, raw_id)) in order.iter_mut().zip(keyed.as_slice().iter()) {
        *dst = (ci, NodeId(raw_id));
    }
}

impl RuntimeCore {
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn apply_growth_stacks(
        &mut self,
        growth_indices: &[usize],
        taffy: &LayoutEngine,
        old_scratch: &types::OldTreeScratch,
        undo: &types::CommitUndo,
        tx: &Tx,
        scratch: &mut apply_scratch::ApplyScratch,
        held: &[bool],
        drew_nothing: &[bool],
        first: bool,
        concealing: bool,
        instant: bool,
        cut: bool,
        now: f64,
        scale: f32,
        live_by_id: &mut HashMap<NodeId, row_reorder::LiveRow>,
        exit_parents: &mut HashSet<NodeId>,
    ) {
        // Process bottom-up (deepest first) so inner stacks publish their presented extents before
        // enclosing rows compute `nested_deficits`, even when sparse `SlotId`s are not in preorder.
        if growth_indices.len() <= 1 {
            for &c in growth_indices {
                if !self.tree.is_present(c) || self.tree.node(c).cold.get().is_none_or(|nd| nd.growth.is_none()) {
                    continue;
                }
                self.apply_growth_stack(
                    c, taffy, old_scratch, undo, tx, scratch, held, drew_nothing,
                    first, concealing, instant, cut, now, scale, live_by_id, exit_parents,
                );
            }
            return;
        }
        let mut ordered: rune_core::SmallVec<(usize, usize), 8> = rune_core::SmallVec::with_capacity(growth_indices.len());
        for &c in growth_indices {
            if self.tree.is_present(c) && self.tree.node(c).cold.get().is_some_and(|nd| nd.growth.is_some()) {
                ordered.push((slot_depth(&self.tree, c), c));
            }
        }
        ordered.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        for &(_, c) in ordered.as_slice() {
            self.apply_growth_stack(
                c, taffy, old_scratch, undo, tx, scratch, held, drew_nothing,
                first, concealing, instant, cut, now, scale, live_by_id, exit_parents,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_growth_stack(
        &mut self,
        c: usize,
        taffy: &LayoutEngine,
        old_scratch: &types::OldTreeScratch,
        undo: &types::CommitUndo,
        tx: &Tx,
        scratch: &mut apply_scratch::ApplyScratch,
        held: &[bool],
        drew_nothing: &[bool],
        first: bool,
        concealing: bool,
        instant: bool,
        cut: bool,
        now: f64,
        scale: f32,
        live_by_id: &mut HashMap<NodeId, row_reorder::LiveRow>,
        exit_parents: &mut HashSet<NodeId>,
    ) {
        let cid = self.tree.node(c).id;
        if self.commit.virtuals.get(self.tree.node(c).path.as_str()).is_some_and(|v| !v.uses_growth_rows()) {
            if self.motion.stacks.remove(&cid).is_some() {
                self.motion.mark_growth_active();
            }
            return;
        }
        let c_instant = self.tree.node(c).instant_changes();
        let instant = instant || c_instant;
        let cut = cut || c_instant;
        // A reader away from the tail is anchored using measured row heights. Land those
        // heights with the anchor correction, unless `keep_on_screen` or `scroll_into_view`
        // is driving this viewport across the commit. A reveal left from an earlier commit
        // keeps only rows already growing on their spring: new rows land, or under a parent
        // whose size springs too, the two springs carry them past their slots.
        // So does a reveal in this commit for rows new to the stack: rows inserted above an
        // anchored first row and revealed at once land whole instead of growing from zero.
        let revealing = self.commit.virtuals.get(self.tree.node(c).path.as_str())
            .is_some_and(|v| self.scroll.requests.reveals().any(|r| r.viewport == v.scroll_path));
        let revealed_now = !tx.reveals_asked().is_empty()
            && self.commit.virtuals.get(self.tree.node(c).path.as_str())
                .is_some_and(|v| cold::is_revealed_now_cold(&self.tree, tx, &v.scroll_path));
        let (reader, viewport_pinned, returning) = self.commit.virtuals.get(self.tree.node(c).path.as_str())
            .filter(|v| !self.scroll.requests.keeps().any(|k| k.viewport == v.scroll_path))
            .and_then(|v| {
                let scroll_idx = std::iter::successors(Some(c), |&p| self.tree.parent_of(p))
                    .find(|&p| self.tree.node(p).path == v.scroll_path)?;
                let s = self.scroll.scrolls.get(&self.tree.node(scroll_idx).id)?;
                let pinned = !v.horizontal && s.pinned();
                let (_, list_pinned) = virtual_list::enclosing_growth::at_in_tree_state(
                    &self.tree,
                    apply_geom(&self.tree, taffy),
                    c,
                    scroll_idx,
                    Some(&self.motion),
                    v,
                    if v.horizontal { s.x.offset } else { s.offset },
                    pinned,
                    virtual_list::enclosing_growth::TreeGrowthMode::Applied,
                );
                let tail_mounted = !v.passed()
                    && (v.viewport <= 0.0 || v.tail < f64::from(v.viewport))
                    && v.mounted_row_range().end >= v.row_count();
                let reader = !(list_pinned || (pinned && tail_mounted));
                // Once a programmatic return reaches the last window, the
                // stream is visible again, even before the spring pins.
                let returning = !v.horizontal && self.tree.node(scroll_idx).scroll.is_some_and(|sp| sp.stick_bottom)
                    && tail_mounted && s.mode.returning_to_end(s.max);
                Some((reader, pinned, returning))
            })
            .unwrap_or_default();
        let reading = reader && !revealed_now && !returning;
        let list = self.commit.virtuals.get(self.tree.node(c).path.as_str());
        let is_virtual = list.is_some();
        let mut out_of_flow_single: Option<NodeId> = None;
        let mut local_scratch = helpers::take_growth_local_scratch();
        let helpers::GrowthLocalScratch { out_of_flow_extra, causal_deltas } = &mut *local_scratch;
        scratch.rows.clear();
        for j in self.tree.children(c) {
            if !self.tree.is_present(j) { continue; }
            let node = self.tree.node(j);
            if !node.in_flow() {
                if out_of_flow_single.is_none() {
                    out_of_flow_single = Some(node.id);
                } else {
                    out_of_flow_extra.push(node.id);
                }
                continue;
            }
            scratch.rows.push(j);
        }
        let is_mounted_out_of_flow = |id: NodeId| {
            out_of_flow_single == Some(id) || out_of_flow_extra.contains(&id)
        };
        let rows = &scratch.rows;
        let existed = self.motion.stacks.contains_key(&cid) && !tx.commit.lands();
        let mut stack = self.motion.stacks.remove(&cid).unwrap_or_default();
        let scale_changed = stack.pinned_scale != scale;
        if first || !existed || concealing || scale_changed {
            cold::reset_stack_state_cold(&mut stack, first || !existed || concealing, scale);
            if (first || concealing || scale_changed || tx.commit.lands())
                && !self.motion.ride_phase_base.is_empty()
            {
                self.motion.ride_phase_base.clear();
            }
        }
        let sticky_viewport = std::iter::successors(self.tree.parent_of(c), |&p| self.tree.parent_of(p))
            .find(|&p| { let pn = self.tree.node(p); pn.scroll.is_some() && pn.scroll_axes.y() })
            .filter(|&p| self.tree.node(p).scroll.is_some_and(|sp| sp.stick_bottom))
            .map(|p| self.tree.node(p).id);
        let pinned_budget = sticky_viewport
            .and_then(|id| self.scroll.scrolls.get(&id))
            .filter(|st| st.pinned())
            .and_then(|st| st.prev_layout_overflow);
        let track_pinned_causal = pinned_budget.is_some()
            && existed && !first && !concealing && !scale_changed && !self.reduced_motion;
        let (mut local_spare, mut local_avail) = match pinned_budget {
            Some(ov) if track_pinned_causal => ((-ov).max(0.0), ov.max(0.0)),
            _ => (0.0, 0.0),
        };
        let prev_gap = stack.prev_gap;
        let mut live_slot_count = stack.layout_slots.len();
        scratch.new_ids.clear();
        scratch.new_ids.extend(rows.iter().map(|&j| self.tree.node(j).id));
        let new_ids = &scratch.new_ids;
        scratch.new_set.clear();
        scratch.new_set.extend(new_ids.iter().copied());
        let new_set = &scratch.new_set;
        let new_geom = apply_geom(&self.tree, taffy);
        let ctop = new_geom.target_tree(&self.tree, c)[1];
        let width = new_geom.w(self.tree.node(c));
        let revealing_moving = revealing && rows.iter().any(|&j| {
            let id = self.tree.node(j).id;
            self.motion.grows.get(&id).is_some_and(|g| g.moving()) || stack.pending_heights.contains_key(&id)
        });
        // A person resizing the window holds the content: rewrapped rows land in the frame,
        // so a pinned tail stays where it is instead of sliding back after the drag. A
        // streaming row still waits for the width to settle, then eases. A stack held at its
        // landing width (`El::hold_landing_width`) lands its rewrapped rows the same way.
        let resized = existed && (stack.window != self.viewport || held.get(c).copied().unwrap_or(false));
        stack.window = self.viewport;
        if first || !existed || tx.commit.lands() || self.reduced_motion || (reading && !revealing_moving) {
            stack.width_hold = WidthHold::Off;
            stack.pending_heights.clear();
        } else if (width - stack.width).abs() > 0.25 {
            stack.width_hold = WidthHold::rewrap(now);
        }
        // A handoff already under way keeps the `from` heights it started with: `place` blends
        // its rows from those, so resetting them on a later commit would snap the rows.
        let running_handoff = stack.handoff.row();
        let live_rows = if existed && !first && !resized && !concealing && !self.reduced_motion && !tx.growth_asked().is_empty() && !stack.width_hold.defers(now) {
            let old = self.tree.old_tree_view(old_scratch, undo);
            self.live_tail(&old, new_geom, self.tree.prev_geom(taffy), c, tx, &mut stack)
        } else { None };
        // Merge: keep leaving rows where they stood. In a virtual list, a row that drew
        // nothing, or any row when the change keeps none the reader could see (a filter),
        // leaves no space to close: the list's anchor already holds what shows (`set_keys`),
        // and the space would only push the rows the change brings in down, out of view. A
        // live tail (`live_rows`) closes the rows it loses even when no input caused the
        // commit, as it grows the ones it gains: a Retry row clearing glides shut.
        let replaced = list.is_some_and(crate::el::virtual_list::VirtualList::replaced_view);
        let (mut opened, mut shut) = (apply_scratch::take_cleared(&mut scratch.opened), apply_scratch::take_cleared(&mut scratch.shut));
        let ink = live_rows.is_some() && tx.growth_asked().iter().any(|(k, i)| *i && self.tree.node(c).named(k));
        let mut order = std::mem::take(&mut scratch.order);
        let mut order_seen = std::mem::take(&mut scratch.order_seen);
        let mut newly_closed: rune_core::SmallVec<(u64, bool), 4> = rune_core::SmallVec::new();
        merge_growth_order(&stack.order, new_ids, new_set, &mut order, &mut order_seen, |old, prev_surviving| {
            // A refresh may cut new removals, but an exit already owns its space through
            // the last closing sample, even when the remaining ink has faded out.
            if existed && !replaced && !concealing && !self.reduced_motion && !is_mounted_out_of_flow(old)
                && stack.closing.contains_key(&old) && self.motion.grows.contains_key(&old)
            {
                return true;
            }
            let prev_d = if stack.nested_deficits.is_empty() {
                0.0
            } else {
                stack.nested_deficits.get(&old).copied().unwrap_or(0.0)
            };
            let old_g = self.motion.grows.get(&old).map(|g| {
                ((f64::from(g.h) - prev_d).max(0.0) as f32, g.glide().is_some())
            });
            if let Some((eff_h, has_glide)) = old_g.filter(|&(h, _)| h > 0.01)
                && existed
                && (!cut || live_rows.is_some())
                && !replaced
                && !is_mounted_out_of_flow(old)
                && !(is_virtual
                    && !drew_nothing.is_empty()
                    && {
                        let old_view = self.tree.old_tree_view(old_scratch, undo);
                        old_view
                            .old_slot_by_id(old, self.tree.slot_of_id(old))
                            .is_some_and(|oi| drew_nothing.get(oi).copied().unwrap_or(false))
                    })
            {
                // A row fades in place before its space closes, except a fold, which shuts
                // at once on its own spring under its feather, as it would fold shut in place.
                // An inked live tail keeps the faded row's visual on its parent so the hold has
                // something to fade; without ink under an unprompted commit nothing would show
                // in the held space, so it starts closing at once.
                let hold = if has_glide || (cut && !ink) { 0.0 } else { 0.15 };
                if hold > 0.0 && cut { exit_parents.insert(cid); }
                let newly_closing = !stack.closing.contains_key(&old);
                if has_glide && newly_closing { shut.push(old); }
                stack.closing.entry(old).or_insert(now + hold);
                if newly_closing {
                    let fields = cold::ClosingFields { nested_deficits: &mut stack.nested_deficits, layout_slots: &mut stack.layout_slots, margins: &mut stack.margins };
                    cold::begin_closing_row_cold(fields, &mut self.motion.grows, old, eff_h, track_pinned_causal.then_some(prev_gap), &mut live_slot_count, causal_deltas);
                    newly_closed.push((old.0, hold > 0.0));
                }
                true
            } else {
                let fields = cold::RetireFields { closing: &mut stack.closing, nested_deficits: &mut stack.nested_deficits, layout_slots: &mut stack.layout_slots, margins: &mut stack.margins, shut_exits: &mut stack.shut_exits, pinned_after: &mut stack.pinned_after, pinned_lead: &mut stack.pinned_lead };
                cold::retire_growth_row_cold(fields, &mut self.motion.grows, old, prev_d, prev_surviving, &mut live_slot_count);
                false
            }
        });
        scratch.order_seen = order_seen;
        let mut closing_cut = 0.0_f32;
        if !newly_closed.is_empty() {
            let spec = self.tree.node(c).growth.as_deref().copied().unwrap_or_default();
            for &(raw_old, held_fade) in newly_closed.as_slice() {
                let old = NodeId(raw_old);
                let above = self.closing_hidden_above_tree(old_scratch, undo, c, old, closing_cut);
                closing_cut += cold::prepare_closing_row_cold(
                    &mut self.motion.grows, &mut stack.margins, old, spec, held_fade, above,
                );
            }
        }
        stack.viewport_height = list.map_or(0.0, |v| v.viewport);
        stack.width = width;
        stack.pending_heights.retain(|id, _| new_set.contains(id));
        let (prev_stack_gap, prev_pad_top, prev_pad_bottom) = (stack.gap, stack.pad_top, stack.pad_bottom);
        stack.gap = crate::el::virtual_list::gap_y(taffy.style(self.tree.node(c).taffy));
        let mut resolved_margins = apply_scratch::take_cleared(&mut scratch.resolved_margins);
        let (pad_top, pad_bottom) = resolve_stack_margins(
            c,
            rows,
            self.tree.slots_slice(),
            taffy,
            new_geom,
            stack.gap,
            stack.pad_top,
            existed,
            &mut resolved_margins,
        );
        stack.pad_top = pad_top;
        stack.pad_bottom = pad_bottom;
        let geom_changed = stack.gap != prev_stack_gap || pad_top != prev_pad_top || pad_bottom != prev_pad_bottom;
        let animates = existed && (!instant || live_rows.is_some()) && !tx.relayout && !self.reduced_motion;
        let prev_margins = if animates && stack.order != order && !stack.margins.is_empty() { cold::clone_margins_cold(&stack.margins) } else { HashMap::default() };
        let in_active_fold = std::iter::successors(self.tree.parent_of(c), |&p| self.tree.parent_of(p))
            .take_while(|&p| self.tree.node(p).scroll.is_none())
            .any(|p| self.motion.grows.get(&self.tree.node(p).id).is_some_and(|g| g.glide().is_some() && g.moving()));
        let explicit_instant = (tx.commit.snaps() && tx.commit != Commit::Unprompted)
            || first
            || concealing
            || c_instant;
        let (mut hidden_cut, mut reopened, mut held_folds) = (closing_cut, apply_scratch::take_cleared(&mut scratch.reopened), apply_scratch::take_cleared(&mut scratch.held_folds));
        let reset_prefixes = !existed || first || tx.commit.lands() || concealing || resized
            || scale_changed || self.reduced_motion || reading || live_rows.is_some()
            || running_handoff.is_some() || stack.handoff.row().is_some();
        let (mut first_touched, mut first_place_touched) = if reset_prefixes {
            (0, 0)
        } else {
            let common_order = stack.order.iter().zip(order.iter()).take_while(|(a, b)| a == b).count();
            let common = order[..common_order]
                .iter()
                .zip(rows.iter())
                .take_while(|(oid, rj)| **oid == self.tree.node(**rj).id)
                .count();
            let mut ft = stack.settled_prefix.min(common);
            let mut fpt = if geom_changed { 0 } else { stack.place_prefix.min(common) };
            if !stack.closing.is_empty() {
                let cap = ft.max(fpt);
                if let Some(ci_close) = order[..cap].iter().position(|id| stack.closing.contains_key(id)) {
                    ft = ft.min(ci_close);
                    fpt = fpt.min(ci_close);
                }
            }
            (ft, fpt)
        };
        let (mut any_nested_moving, mut any_nested_growing) = (false, false);
        let present_count = self.tree.present_count();
        for (k, &j) in rows.iter().enumerate() {
            let id = self.tree.node(j).id;
            let jt = new_geom.target_tree(&self.tree, j);
            let layout_h = jt[3] - jt[1];
            let mut h = layout_h;
            let was_closing = stack.closing.remove(&id).is_some();
            if !stack.shut_exits.is_empty() { stack.shut_exits.retain(|&s| s != id); }
            let prev_margin = if stack.margins.is_empty() { None } else { stack.margins.get(&id).copied() };
            let new_top = jt[1] - ctop;
            let prev_top = stack.tops.insert(id, new_top);
            let streaming = self.tree.node(j).streaming();
            let whole = self.tree.node(j).whole() && !streaming;
            let g_moving = self.motion.grows.get(&id).is_some_and(|g| g.moving()) || stack.pending_heights.contains_key(&id);
            let entering = revealed_now && reader && !self.motion.grows.contains_key(&id);
            let row_reading = (reading && !(revealing && g_moving)) || entering;
            let live = !row_reading && live_rows.as_ref().is_some_and(|range| {
                self.tree.node(j).key.as_deref().and_then(|key| list?.index_of(key)).is_some_and(|index| range.contains(&index))
            });
            let line_lag = self.tree.node(c).growth.as_deref().is_none_or(|g| g.edge.line_lag);
            if streaming && line_lag && existed && !tx.commit.lands() && !first && !self.reduced_motion && !row_reading {
                // Measure the final wrapped text before mutating the growth track. Targets
                // retain full layout height; only the presented stack extent lags the fill.
                // The lag holds back the trailing line of the text that *ends* the row. An
                // earlier paragraph's lag must not shorten a row that ends in an image, rule,
                // diagram, table or code card: only the row's last visible layout element can
                // lend its unfilled last line.
                let mut last_visible = None;
                let mut cur = Some(types::topo::rightmost_present_pub(self.tree.slots_slice(), self.tree.topo(), j));
                while let Some(vk) = cur {
                    let n = self.tree.node(vk);
                    if n.in_flow() {
                        let t = new_geom.target_tree(&self.tree, vk);
                        if t[3] - t[1] > 0.25 {
                            last_visible = Some(vk);
                            break;
                        }
                    }
                    cur = types::topo::prev_present_within_pub(self.tree.slots_slice(), self.tree.topo(), j, vk);
                }
                if let Some(vk) = last_visible
                    && (jt[3] - new_geom.target_tree(&self.tree, vk)[3]).abs() <= 8.0
                    && self.tree.node(vk).text().is_some_and(|t| t.wrap && !t.wrap_anywhere() && t.reveal >= 0.0)
                    // A cell's last line doesn't represent the bottom of its card.
                    // Withholding it here also clamps the card's paint clip at rest.
                    && !{
                        let mut anc = Some(vk);
                        let mut found = false;
                        while let Some(a) = anc {
                            if self.tree.node(a).vis.growth_card.is_some() { found = true; break; }
                            if a == j { break; }
                            anc = self.tree.parent_of(a);
                        }
                        found
                    }
                    && let Some(laid) = &self.tree.node(vk).text_layout()
                {
                    let n = self.tree.node(vk);
                    let ins = new_geom.inset(n);
                    let kt = new_geom.target_tree(&self.tree, vk);
                    let width = (kt[2] - kt[0] - ins[0] - ins[2]) * scale;
                    h = (h - laid.view().stream_height_lag(width, scale)).max(0.0);
                }
            }
            let duration = tx.motion.map_or(0.0, |m| m.spring().duration * 1.15);
            let j_glide = self.tree.node(j).glide;
            let hidden = j_glide.and_then(|_| self.fold_hidden_above_tree(old_scratch, undo, taffy, j, h));
            let j_virtual_mount = self.tree.node(j).virtual_mount();
            if existed && !cut && !j_virtual_mount && j_glide.is_some() && !self.motion.grows.contains_key(&id) { opened.push(id); }
            let node_k = if self.motion.time_scaled() { f64::from(self.scene.store().node_time_scale(id).max(0.0)) } else { 1.0 };
            let eff_k = f64::from(self.time_scale.max(0.0)) * node_k;
            let loop_lead = self.motion.loop_lead();
            let prev_d = if stack.nested_deficits.is_empty() {
                0.0
            } else {
                stack.nested_deficits.get(&id).copied().unwrap_or(0.0)
            };
            let glide = j_glide.map(|s| {
                let held_deficit = hidden.as_ref().map(|_| prev_d);
                let old = self.tree.old_tree_view(old_scratch, undo);
                (s, self.fold_limit_for(old, c, j, h, held_deficit))
            });
            let (cur_d, nested_moving, nested_growing) = if !self.motion.stacks.is_empty() {
                nested::compute_nested_growth_deficit_tree(
                    &self.tree,
                    present_count,
                    new_geom,
                    &self.commit.virtuals,
                    &self.motion,
                    |nid| self.is_exiting(nid),
                    j,
                )
            } else {
                (0.0, false, false)
            };
            let track_prefix = k < first_touched || k < first_place_touched;
            let old_track_key = if track_prefix {
                self.motion.grows.get(&id).map(|g| (
                    g.h.to_bits(),
                    g.target.to_bits(),
                    g.whole,
                    g.streaming,
                    g.glide().is_some(),
                    g.paced(),
                    g.was_moving,
                    g.restore.to_bits(),
                    g.give.is_some(),
                ))
            } else {
                None
            };
            let is_new = !self.motion.grows.contains_key(&id);
            let grow_new_in_fold = is_new && in_active_fold && !explicit_instant && !resized && !row_reading;
            let g = self.motion.grows.entry(id).or_insert_with(|| {
                if existed && (!cut || live || grow_new_in_fold) && !j_virtual_mount {
                    GrowTrack::settled(0.0).with_duration(duration)
                } else {
                    GrowTrack::settled(h)
                }
            });
            g.set_kind(streaming, whole, glide);
            // Keep an active fold (and newly appended/moving rows inside its nested stacks) gliding
            // across unprompted background updates and detached-scroll virtual remounts
            // (`row_reading`), while explicit `Commit::Instant`, `Commit::Settle`, window resizes
            // (even at unchanged target height), concealing, and `reduced_motion` snap immediately.
            let active_fold = g.glide().is_some() && g.moving();
            let nested_fold = !is_new && g.glide().is_some() && in_active_fold;
            let pinned_fold = viewport_pinned && !is_new && g.glide().is_some();
            let preserve_unprompted = active_fold
                || grow_new_in_fold
                || (in_active_fold && g.moving())
                || nested_moving
                || cur_d.abs() > 1e-4
                || prev_d.abs() > 1e-4
                || (self.commit.watch.cause == CommitWhy::VIRTUAL && g.moving());
            let row_instant = if preserve_unprompted { explicit_instant } else { instant };
            let snap_change = ((row_instant && !live) || resized) && !streaming && (h - g.target).abs() > 1e-4;
            let snap_resized_fold = resized && active_fold;
            let snapped = tx.commit.lands()
                || !existed
                || first
                || self.reduced_motion
                || snap_change
                || snap_resized_fold
                || (row_reading && !active_fold && !nested_fold && !pinned_fold);
            if snapped {
                *g = g.restarted(h);
                g.rested_at = (!g.moving() && g.paced()).then_some(self.clock);
                stack.pending_heights.remove(&id);
                stack.slides.land(id);
            } else {
                // Delegate descendant growth-stack height deltas to the inner stack before
                // retargeting `g`, so an enclosing row neither double-springs nor clips stationary
                // siblings below an inner fold.
                let delta_d = cur_d - prev_d;
                if !is_new && delta_d.abs() > 1e-6 {
                    g.shift_nested_height(delta_d);
                }
                // Only a width/scale rewrap may shrink an active streaming row, including
                // when fresh text arrives in the same frame as the resize.
                let t = if streaming && !self.commit.relayout && stack.width_hold.may_shrink(now) { h.max(g.h.min(g.target)) } else { h };
                if stack.width_hold.defers(now) {
                    stack.pending_heights.insert(id, t);
                } else {
                    stack.pending_heights.remove(&id);
                    let retarget = (t - g.target).abs() > 1e-4;
                    if retarget { g.duration = duration; g.linear_edge = live && !streaming; }
                    let shutting = t < g.target - 1e-4;
                    // A fold opening again while its contents draw lifted, or opening from
                    // rest (not one mounting): `ride_from_end` grows it from its bottom where
                    // its viewport follows its end, and leaves the rest alone.
                    let lifted = g.lift() > 0.0;
                    if rides_from_end(g) && t > g.target + 1e-4 { reopened.push((j, g.give.is_some(), lifted)); }
                    let before = g.h;
                    let prev_delegated = (-prev_d).max(0.0) as f32;
                    let prev_remaining = if g.shutting_fold() { (g.h - g.target).max(0.0) } else { 0.0 } + prev_delegated;
                    if retarget && !g.moving() && g.paced() && let Some(prev) = g.rested_at.take() {
                        cold::advance_paced_rest_cold(g, self.clock - prev, node_k, eff_k, loop_lead);
                    }
                    if g.paced() {
                        let clearance = self.tree.node(j).vis.adaptive_stream.filter(|_| {
                            !resized && !row_reading && self.tree.node(c).growth.as_deref()
                                .is_some_and(|s| s.edge.clip && !s.edge.overflow && s.edge.mask_max > 0.0)
                        });
                        let clock = if node_k != 1.0 { self.scene.store().node_time(id) } else { now };
                        g.observe_text(clock, t, clearance);
                    }
                    g.retarget(t);
                    if j_glide.is_some() || g.glide().is_some() || g.shutting_fold() || hidden.is_some() {
                        let old_view_fold = self.tree.old_tree_view(old_scratch, undo);
                        let ctx = cold::FoldRetarget {
                            tree: &self.tree, geom: new_geom, old: &old_view_fold, old_geom: self.tree.prev_geom(taffy), scene: &self.scene, id, j, sticky_viewport,
                            before, prev_remaining, cur_d, retarget, is_new, shutting, has_glide: j_glide.is_some(), hidden,
                        };
                        cold::finish_fold_retarget_cold(ctx, g, &mut self.scroll, &mut self.motion.fold_headers, &mut held_folds, &mut hidden_cut);
                    } else { g.was_moving |= g.moving(); }
                }
            }
            if cur_d.abs() > 1e-6 {
                stack.nested_deficits.insert(id, cur_d);
            } else if !stack.nested_deficits.is_empty() {
                stack.nested_deficits.remove(&id);
            }
            any_nested_moving |= nested_moving;
            any_nested_growing |= nested_growing;
            let (resolved_mt, resolved_mb) = resolved_margins.get(k).copied().unwrap_or((0.0, 0.0));
            let new_slot = f64::from(layout_h) + f64::from(resolved_mt) + f64::from(resolved_mb);
            let prev_slot = stack.layout_slots.insert(id, new_slot);
            if prev_slot.is_none() {
                live_slot_count += 1;
            }
            if track_pinned_causal && !snapped {
                let animated_new = is_new && !j_virtual_mount && (!cut || live || grow_new_in_fold);
                let dh = match prev_slot {
                    Some(ps) => new_slot - ps,
                    None if was_closing || animated_new => {
                        new_slot + if live_slot_count > 1 { f64::from(stack.gap) } else { 0.0 }
                    }
                    None => 0.0,
                };
                if dh.abs() > 1e-6 {
                    causal_deltas.push((id, dh));
                }
            }
            if resolved_mt == 0.0 && resolved_mb == 0.0 {
                if !stack.margins.is_empty() { stack.margins.remove(&id); }
            } else if snapped || (!is_new && !was_closing && prev_margin.is_none_or(|p| p.scale_ref_h <= 1e-4)) {
                stack.margins.insert(id, RowMargin::settled(resolved_mt, resolved_mb));
            } else {
                cold::update_scaling_row_margin_cold(id, (resolved_mt, resolved_mb), prev_margin, (layout_h, is_new, was_closing, streaming), &self.motion.grows, &mut stack);
            }
            if track_prefix {
                let cur_margin = if stack.margins.is_empty() { None } else { stack.margins.get(&id).copied() };
                let g_opt = self.motion.grows.get(&id);
                let step_ok = !was_closing
                    && !is_new
                    && !snapped
                    && !streaming
                    && glide.is_none()
                    && cur_d.abs() <= 1e-6
                    && prev_d.abs() <= 1e-6
                    && prev_margin == cur_margin
                    && cur_margin.is_none_or(|m| m.scale_ref_h <= 1e-4)
                    && (stack.pending_heights.is_empty() || !stack.pending_heights.contains_key(&id))
                    && g_opt.is_some_and(|g| {
                        old_track_key
                            == Some((g.h.to_bits(), g.target.to_bits(), whole, false, false, false, false, 0, false))
                            && g.whole == whole
                            && !g.streaming
                            && g.glide().is_none()
                            && g.is_fully_idle()
                            && !g.was_moving
                            && g.restore.to_bits() == 0
                            && g.give.is_none()
                            && (g.h > 1e-4 || g.target <= 0.0)
                    });
                if !step_ok {
                    first_touched = first_touched.min(k);
                    first_place_touched = first_place_touched.min(k);
                } else if prev_top.is_none_or(|ot| ot.to_bits() != new_top.to_bits())
                    || !stack.margins.is_empty()
                    || g_opt.is_none_or(|g| (g.h - layout_h).abs() > 1e-4)
                {
                    first_place_touched = first_place_touched.min(k);
                }
            }
        }
        // A handoff row's `from` was read before this commit retargeted or lifted it. Follow
        // the track's own height, or the row would jump to where it stood two commits ago.
        if stack.handoff.row() != running_handoff {
            stack.handoff.sync_row_heights(&self.motion.grows);
        }
        if !tx.commit.lands() && !first && !self.reduced_motion { self.motion.link_growth_runs(&mut stack, &order, &opened, &shut); } else { stack.runs.clear(); }
        // Below the viewport only extent changes. Above it both extent and offset
        // change. Propagate both to containing folds before computing the end slack.
        let had_reopened = !reopened.is_empty();
        if hidden_cut > 0.0 || !held_folds.is_empty() || had_reopened {
            self.finish_fold_cuts_cold((&stack, &order), taffy, old_scratch, undo, c, (hidden_cut, &held_folds, &mut reopened));
        }
        if let Some(&last) = rows.last() {
            let Self { tree, scene, scroll, .. } = self;
            if !scene_access::contains_at(tree, scene, last, tree.node(last).id)
                && let Some(s) = std::iter::successors(tree.parent_of(c), |&p| tree.parent_of(p))
                    .find(|&p| { let pn = tree.node(p); pn.scroll.is_some() && pn.scroll_axes.y() })
            {
                scroll.requests.step(requests::Event::NewTail { viewport: &tree.node(s).path, key: &tree.node(last).path });
            }
        }
        stack.growing = any_nested_growing
            || order.iter().any(|r| {
                self.motion.grows.get(r).is_some_and(|g| stack.row_growing(r, g))
            });
        stack.moving = stack.growing
            || any_nested_moving
            || !stack.pending_heights.is_empty()
            || !stack.closing.is_empty()
            || order.iter().any(|r| self.motion.grows.get(r).is_some_and(|g| g.moving()));
        // Order holds the rows this commit brought and the ones still closing; no others.
        stack.tops.retain(|id, _| new_set.contains(id) || stack.closing.contains_key(id));
        if !stack.nested_deficits.is_empty() {
            stack.nested_deficits.retain(|id, _| new_set.contains(id));
        }
        if !causal_deltas.is_empty() {
            apply_causal_pinned_deltas(&order, causal_deltas, &mut stack.pinned_after, &mut local_spare, &mut local_avail);
            if !stack.pinned_after.is_empty() {
                cold::seed_new_ride_phase_bases_cold(
                    &self.tree,
                    &self.scene,
                    causal_deltas,
                    &stack.pinned_after,
                    &mut self.motion.ride_phase_base,
                    scale,
                );
            }
        }
        stack.layout_slots.retain(|id, _| new_set.contains(id));
        stack.prev_gap = stack.gap;
        if !stack.margins.is_empty() {
            stack.margins.retain(|id, _| new_set.contains(id) || stack.closing.contains_key(id));
        }
        if animates && stack.order != order {
            cold::measure_reorder_cold(&mut stack, &order, &self.motion.grows, &prev_margins);
        } else if !stack.reorder.jumps.is_empty() {
            stack.reorder.jumps.clear();
        }
        if first || self.reduced_motion || concealing || resized || reader || c_instant || tx.commit.lands() || (stack.order != order && live_rows.is_none()) { stack.seams.clear(); }
        // A row that only resizes in place keeps its siblings' order but still carries its
        // contents' exits and paint as it moves.
        if let Some(range) = live_rows
            && self.commit.virtuals.contains_key(self.tree.node(c).path.as_str())
            && (stack.order != order || stack.moving || ink)
        {
            self.collect_live_rows_cold(&mut stack, taffy, old_scratch, undo, rows, c, (range, ink), live_by_id);
        }
        if !stack.runs.is_empty()
            || !stack.nested_deficits.is_empty()
            || !stack.pending_heights.is_empty()
            || !stack.slides.is_empty()
            || !held_folds.is_empty()
            || had_reopened
            || stack.handoff.row().is_some()
        {
            first_touched = 0;
            first_place_touched = 0;
        }
        if !stack.seams.is_empty()
            || stack.pinned_lead != 0.0
            || !stack.pinned_after.is_empty()
            || !stack.margins.is_empty()
        {
            first_place_touched = 0;
        }
        stack.settled_prefix = first_touched.min(order.len());
        if stack.settled_prefix_h_len > stack.settled_prefix
            || !stack.margins.is_empty()
            || !stack.nested_deficits.is_empty()
        {
            stack.invalidate_settled_prefix_h();
        }
        if first_place_touched < stack.place_prefix || stack.place_prefix > stack.settled_prefix {
            stack.invalidate_place_prefix();
        }
        opened.clear(); shut.clear(); reopened.clear(); held_folds.clear(); resolved_margins.clear();
        (scratch.opened, scratch.shut, scratch.reopened, scratch.held_folds, scratch.resolved_margins) = (opened, shut, reopened, held_folds, resolved_margins);
        scratch.order = std::mem::replace(&mut stack.order, order);
        self.motion.stacks.insert(cid, stack);
        self.motion.mark_growth_active_preserving_prefixes();
    }
}
