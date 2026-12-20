//! Growth stack reconciliation during `RuntimeCore::apply`: merging row order, retargeting
//! `GrowTrack`s, closing/reopening folds, reorder jumps and live-growth row tracking.
use super::*;

#[doc(hidden)] pub mod helpers;
#[doc(hidden)] pub mod nested;

#[doc(hidden)] pub use helpers::{resolve_margin_len, resolve_stack_margins};
use helpers::{apply_causal_pinned_deltas, merge_growth_order, rides_from_end};

impl RuntimeCore {
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn apply_growth_stacks(
        &mut self,
        growth_indices: &[usize],
        nodes: &[Node],
        taffy: &LayoutEngine,
        next_overrides: &HashMap<NodeId, MRect>,
        next_origins: &[[f32; 2]],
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
        // Process bottom-up so inner stacks publish their presented extents before enclosing rows
        // compute `nested_deficits` and delegate nested motion to inner stacks.
        for &c in growth_indices.iter().rev() {
            if nodes[c].cold.get().is_none_or(|nd| nd.growth.is_none()) { continue }
            self.apply_growth_stack(
                c, nodes, taffy, next_overrides, next_origins, tx, scratch, held, drew_nothing,
                first, concealing, instant, cut, now, scale, live_by_id, exit_parents,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_growth_stack(
        &mut self,
        c: usize,
        nodes: &[Node],
        taffy: &LayoutEngine,
        next_overrides: &HashMap<NodeId, MRect>,
        next_origins: &[[f32; 2]],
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
        let cid = nodes[c].id;
        if self.commit.virtuals.get(nodes[c].path.as_str()).is_some_and(|v| !v.uses_growth_rows()) {
            if self.motion.stacks.remove(&cid).is_some() {
                self.motion.mark_growth_active();
            }
            return;
        }
        let instant = instant || nodes[c].instant_changes();
        let cut = cut || nodes[c].instant_changes();
        // A reader away from the tail is anchored using measured row heights. Land those
        // heights with the anchor correction, unless `keep_on_screen` or `scroll_into_view`
        // is driving this viewport across the commit. A reveal left from an earlier commit
        // keeps only rows already growing on their spring: new rows land, or under a parent
        // whose size springs too, the two springs carry them past their slots.
        // So does a reveal in this commit for rows new to the stack: rows inserted above an
        // anchored first row and revealed at once land whole instead of growing from zero.
        let revealing = self.commit.virtuals.get(nodes[c].path.as_str())
            .is_some_and(|v| self.scroll.requests.reveals().any(|r| r.viewport == v.scroll_path));
        let revealed_now = self.commit.virtuals.get(nodes[c].path.as_str()).is_some_and(|v| {
            tx.reveals_asked().iter().any(|r| {
                in_scope(&v.scroll_path, r.scope.as_deref())
                    && nodes.iter().enumerate().find(|(_, n)| n.named(&r.key)
                    && n.parent().is_none_or(|p| in_scope(&nodes[p].path, r.scope.as_deref())))
                    .is_some_and(|(i, _)| {
                        std::iter::successors(nodes[i].parent(), |&p| nodes[p].parent())
                            .find(|&p| nodes[p].scroll.is_some() && nodes[p].scroll_axes.y())
                            .is_some_and(|p| nodes[p].path == v.scroll_path)
                    })
            })
        });
        let (reader, viewport_pinned, returning) = self.commit.virtuals.get(nodes[c].path.as_str())
            .filter(|v| !self.scroll.requests.keeps().any(|k| k.viewport == v.scroll_path))
            .and_then(|v| {
                let scroll_idx = std::iter::successors(Some(c), |&p| nodes[p].parent())
                    .find(|&p| nodes[p].path == v.scroll_path)?;
                let s = self.scroll.scrolls.get(&nodes[scroll_idx].id)?;
                let pinned = !v.horizontal && s.pinned();
                let (_, list_pinned) = virtual_list::enclosing_growth::at_in_tree(
                    nodes,
                    types::NodeGeom::curr(taffy, next_overrides, &self.tree.exiting_boxes, &[], next_origins),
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
                let returning = !v.horizontal && nodes[scroll_idx].scroll.is_some_and(|sp| sp.stick_bottom)
                    && tail_mounted && s.mode.returning_to_end(s.max);
                Some((reader, pinned, returning))
            })
            .unwrap_or_default();
        let reading = reader && !revealed_now && !returning;
        let list = self.commit.virtuals.get(nodes[c].path.as_str());
        let is_virtual = list.is_some();
        let mut out_of_flow_single: Option<NodeId> = None;
        let mut local_scratch = helpers::take_growth_local_scratch(); let helpers::GrowthLocalScratch { out_of_flow_extra, causal_deltas } = &mut *local_scratch;
        scratch.rows.clear();
        for (j, node) in nodes.iter().enumerate().skip(c + 1) {
            if node.parent().is_none_or(|p| p < c) { break; }
            if node.parent() != Some(c) { continue; }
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
        if first || !existed || concealing {
            stack.nested_deficits.clear();
        }
        if first || !existed || concealing || scale_changed {
            stack.pinned_lead = 0.0;
            stack.pinned_after.clear();
            stack.layout_slots.clear();
            stack.prev_gap = 0.0;
            stack.pinned_scale = scale;
        }
        let sticky_viewport = std::iter::successors(nodes[c].parent(), |&p| nodes[p].parent())
            .find(|&p| nodes[p].scroll.is_some() && nodes[p].scroll_axes.y())
            .filter(|&p| nodes[p].scroll.is_some_and(|sp| sp.stick_bottom))
            .map(|p| nodes[p].id);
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
        scratch.new_ids.extend(rows.iter().map(|&j| nodes[j].id));
        let new_ids = &scratch.new_ids;
        scratch.new_set.clear();
        scratch.new_set.extend(new_ids.iter().copied());
        let new_set = &scratch.new_set;
        let new_geom = types::NodeGeom::with_overrides(taffy, next_overrides).with_origins(next_origins);
        let ctop = new_geom.target(nodes, c)[1];
        let width = new_geom.w(&nodes[c]);
        let revealing_moving = revealing && rows.iter().any(|&j| {
            let id = nodes[j].id;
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
            self.live_tail(nodes, new_geom, self.tree.prev_geom(taffy), c, tx, &mut stack)
        } else { None };
        // Merge: keep leaving rows where they stood. In a virtual list, a row that drew
        // nothing, or any row when the change keeps none the reader could see (a filter),
        // leaves no space to close: the list's anchor already holds what shows (`set_keys`),
        // and the space would only push the rows the change brings in down, out of view. A
        // live tail (`live_rows`) closes the rows it loses even when no input caused the
        // commit, as it grows the ones it gains: a Retry row clearing glides shut.
        let replaced = list.is_some_and(crate::el::virtual_list::VirtualList::replaced_view);
        let (mut opened, mut shut) = (apply_scratch::take_cleared(&mut scratch.opened), apply_scratch::take_cleared(&mut scratch.shut));
        let ink = live_rows.is_some() && tx.growth_asked().iter().any(|(k, i)| *i && nodes[c].named(k));
        let mut order = std::mem::take(&mut scratch.order);
        let mut order_seen = std::mem::take(&mut scratch.order_seen);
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
                    && scratch
                        .old_finder
                        .find(&self.tree.nodes, old)
                        .is_some_and(|oi| drew_nothing.get(oi).copied().unwrap_or(false)))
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
                    if !stack.nested_deficits.is_empty()
                        && let Some(d) = stack.nested_deficits.remove(&old)
                        && d.abs() > 1e-6
                        && let Some(gm) = self.motion.grows.get_mut(&old)
                    {
                        let presented = (gm.exact_h() - d).max(0.0);
                        gm.set_exact_h(presented);
                        gm.target = presented as f32;
                        gm.v = 0.0;
                    }
                    if let Some(prev_slot) = stack.layout_slots.remove(&old) {
                        let gap_term = if live_slot_count > 1 { f64::from(prev_gap) } else { 0.0 };
                        live_slot_count = live_slot_count.saturating_sub(1);
                        if track_pinned_causal {
                            causal_deltas.push((old, -(prev_slot + gap_term)));
                        }
                    }
                    if !stack.margins.is_empty() && let Some(prev) = stack.margins.get(&old).copied() {
                        let (eff_top, eff_bottom) = prev.effective(eff_h);
                        if eff_top != 0.0 || eff_bottom != 0.0 {
                            stack.margins.insert(old, RowMargin::scaling(eff_top, eff_bottom, 0.0, 0.0, 0.0, eff_h));
                        } else {
                            stack.margins.remove(&old);
                        }
                    }
                }
                true
            } else {
                if self.motion.grows.remove(&old).is_some_and(|g| f64::from(g.h) - prev_d <= 0.01)
                    && !stack.shut_exits.contains(&old)
                {
                    stack.shut_exits.push(old);
                }
                stack.closing.remove(&old);
                if !stack.nested_deficits.is_empty() {
                    stack.nested_deficits.remove(&old);
                }
                if stack.layout_slots.remove(&old).is_some() {
                    live_slot_count = live_slot_count.saturating_sub(1);
                }
                if !stack.margins.is_empty() {
                    stack.margins.remove(&old);
                }
                Stack::fold_retired_pinned_after(&mut stack.pinned_after, &mut stack.pinned_lead, old, prev_surviving);
                false
            }
        });
        scratch.order_seen = order_seen;
        stack.viewport_height = list.map_or(0.0, |v| v.viewport);
        stack.width = width;
        stack.pending_heights.retain(|id, _| new_set.contains(id));
        let (prev_stack_gap, prev_pad_top, prev_pad_bottom) = (stack.gap, stack.pad_top, stack.pad_bottom);
        stack.gap = crate::el::virtual_list::gap_y(taffy.style(nodes[c].taffy));
        let mut resolved_margins = apply_scratch::take_cleared(&mut scratch.resolved_margins);
        let (pad_top, pad_bottom) = resolve_stack_margins(
            c,
            rows,
            nodes,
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
        let prev_margins = if animates && stack.order != order && !stack.margins.is_empty() {
            stack.margins.clone()
        } else {
            HashMap::default()
        };
        let in_active_fold = std::iter::successors(nodes[c].parent(), |&p| nodes[p].parent())
            .take_while(|&p| nodes[p].scroll.is_none())
            .any(|p| self.motion.grows.get(&nodes[p].id).is_some_and(|g| g.glide().is_some() && g.moving()));
        let explicit_instant = (tx.commit.snaps() && tx.commit != Commit::Unprompted)
            || first
            || concealing
            || nodes[c].instant_changes();
        let (mut hidden_cut, mut reopened, mut held_folds) = (0.0, apply_scratch::take_cleared(&mut scratch.reopened), apply_scratch::take_cleared(&mut scratch.held_folds));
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
                .take_while(|(oid, rj)| **oid == nodes[**rj].id)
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
        for (k, &j) in rows.iter().enumerate() {
            let id = nodes[j].id;
            let jt = new_geom.target(nodes, j);
            let layout_h = jt[3] - jt[1];
            let mut h = layout_h;
            let was_closing = stack.closing.remove(&id).is_some();
            if !stack.shut_exits.is_empty() { stack.shut_exits.retain(|&s| s != id); }
            let prev_margin = if stack.margins.is_empty() { None } else { stack.margins.get(&id).copied() };
            let new_top = jt[1] - ctop;
            let prev_top = stack.tops.insert(id, new_top);
            let streaming = nodes[j].streaming();
            let whole = nodes[j].whole() && !streaming;
            let g_moving = self.motion.grows.get(&id).is_some_and(|g| g.moving()) || stack.pending_heights.contains_key(&id);
            let entering = revealed_now && reader && !self.motion.grows.contains_key(&id);
            let row_reading = (reading && !(revealing && g_moving)) || entering;
            let live = !row_reading && live_rows.as_ref().is_some_and(|range| {
                nodes[j].key.as_deref().and_then(|key| list?.index_of(key)).is_some_and(|index| range.contains(&index))
            });
            let line_lag = nodes[c].growth.as_deref().is_none_or(|g| g.edge.line_lag);
            if streaming && line_lag && existed && !tx.commit.lands() && !first && !self.reduced_motion && !row_reading {
                // Measure the final wrapped text before mutating the growth track. Targets
                // retain full layout height; only the presented stack extent lags the fill.
                let mut end = j + 1;
                while end < nodes.len() && nodes[end].parent().is_some_and(|p| p >= j) { end += 1; }
                // The lag holds back the trailing line of the text that *ends* the row. An
                // earlier paragraph's lag must not shorten a row that ends in an image, rule,
                // diagram, table or code card: only the row's last visible layout element can
                // lend its unfilled last line.
                let last_visible = (j..end).rev().find(|&k| {
                    let n = &nodes[k];
                    n.in_flow() && !n.is_moved_stub() && { let t = new_geom.target(nodes, k); t[3] - t[1] > 0.25 }
                });
                if let Some(k) = last_visible
                    && (jt[3] - new_geom.target(nodes, k)[3]).abs() <= 8.0
                    && nodes[k].text().is_some_and(|t| t.wrap && !t.wrap_anywhere() && t.reveal >= 0.0)
                    // A cell's last line doesn't represent the bottom of its card.
                    // Withholding it here also clamps the card's paint clip at rest.
                    && !std::iter::successors(Some(k), |&i| nodes[i].parent())
                        .take_while(|&i| i >= j).any(|i| nodes[i].vis.growth_card.is_some())
                    && let Some(laid) = &nodes[k].text_layout()
                {
                    let n = &nodes[k];
                    let ins = new_geom.inset(n);
                    let kt = new_geom.target(nodes, k);
                    let width = (kt[2] - kt[0] - ins[0] - ins[2]) * scale;
                    h = (h - laid.view().stream_height_lag(width, scale)).max(0.0);
                }
            }
            let duration = tx.motion.map_or(0.0, |m| m.spring().duration * 1.15);
            let hidden = nodes[j].glide.and_then(|_| self.fold_hidden_above(nodes, new_geom, j, h));
            if existed && !cut && !nodes[j].virtual_mount() && nodes[j].glide.is_some() && !self.motion.grows.contains_key(&id) { opened.push(id); }
            let node_k = if self.motion.time_scaled() { f64::from(self.scene.store().node_time_scale(id).max(0.0)) } else { 1.0 };
            let eff_k = f64::from(self.time_scale.max(0.0)) * node_k;
            let loop_lead = self.motion.loop_lead();
            let prev_d = if stack.nested_deficits.is_empty() {
                0.0
            } else {
                stack.nested_deficits.get(&id).copied().unwrap_or(0.0)
            };
            let glide = nodes[j].glide.map(|s| {
                let held_deficit = hidden.as_ref().map(|_| prev_d);
                (s, self.fold_limit_for(nodes, c, j, h, held_deficit, &mut scratch.old_finder))
            });
            let (cur_d, nested_moving, nested_growing) = if !self.motion.stacks.is_empty() {
                nested::compute_nested_growth_deficit(
                    nodes,
                    nodes.len(),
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
                if existed && (!cut || live || grow_new_in_fold) && !nodes[j].virtual_mount() {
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
                    if (t - g.target).abs() > 1e-4
                        && !g.moving()
                        && g.paced()
                        && let Some(prev) = g.rested_at.take()
                    {
                        let post_commit = (loop_lead * node_k).min(eff_k / 30.0);
                        let idle_dt = ((self.clock - prev).max(0.0) * eff_k - post_commit).max(0.0) as f32;
                        g.advance_rest(idle_dt);
                    }
                    if g.paced() {
                        let clearance = nodes[j].vis.adaptive_stream.filter(|_| {
                            !resized && !row_reading && nodes[c].growth.as_deref()
                                .is_some_and(|s| s.edge.clip && !s.edge.overflow && s.edge.mask_max > 0.0)
                        });
                        let clock = if node_k != 1.0 { self.scene.store().node_time(id) } else { now };
                        g.observe_text(clock, t, clearance);
                    }
                    g.retarget(t);
                    if retarget && !is_new && g.glide().is_some() && hidden.is_none()
                        && let Some(st) = sticky_viewport.and_then(|vp| self.scroll.scrolls.get_mut(&vp))
                    {
                        st.retarget_fold_range(id, g);
                    }
                    let shutting_fold = shutting && g.shutting_fold();
                    let fold_hdr = if let Some((above, header)) = hidden.filter(|_| shutting_fold) {
                        held_folds.push((id, before - g.h));
                        hidden_cut += g.hide_above(above);
                        Some(header)
                    } else {
                        None
                    };
                    g.was_moving |= g.moving();
                    if g.shutting_fold() || (nodes[j].glide.is_some() && cur_d < -0.5) {
                        self.scroll.capture_fold_sections(nodes, new_geom, j, prev_remaining, &self.scene);
                    }
                    if let Some(header) = fold_hdr {
                        self.motion.insert_fold_header(id, header);
                    }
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
                let animated_new = is_new && !nodes[j].virtual_mount() && (!cut || live || grow_new_in_fold);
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
                if !stack.margins.is_empty() {
                    stack.margins.remove(&id);
                }
            } else {
                let (g_h, g_target, g_now_moving) = self
                    .motion
                    .grows
                    .get(&id)
                    .map_or((layout_h, layout_h, false), |g| (g.h, g.target, g.moving()));
                let row_margin = if snapped {
                    RowMargin::settled(resolved_mt, resolved_mb)
                } else if is_new || was_closing {
                    let raw_aim = stack.pending_heights.get(&id).copied().unwrap_or(g_target);
                    let aim_h = if raw_aim > 1e-4 {
                        raw_aim
                    } else if streaming && g_h <= 1e-4 && layout_h > 1e-4 {
                        layout_h
                    } else {
                        raw_aim
                    };
                    if g_h < aim_h - 1e-4 {
                        if was_closing {
                            let (start_top, start_bottom) =
                                prev_margin.map_or((0.0, 0.0), |m| m.effective(g_h));
                            RowMargin::scaling(
                                resolved_mt,
                                resolved_mb,
                                start_top,
                                start_bottom,
                                g_h,
                                aim_h,
                            )
                        } else {
                            RowMargin::scaling(resolved_mt, resolved_mb, 0.0, 0.0, 0.0, aim_h)
                        }
                    } else {
                        RowMargin::settled(resolved_mt, resolved_mb)
                    }
                } else if let Some(prev) = prev_margin
                    && prev.scale_ref_h > 1e-4
                    && g_h < prev.scale_ref_h - 1e-4
                    && (g_now_moving
                        || stack.pending_heights.contains_key(&id)
                        || (streaming && g_h <= 1e-4 && layout_h > 1e-4))
                {
                    RowMargin::scaling(
                        resolved_mt,
                        resolved_mb,
                        prev.start_top,
                        prev.start_bottom,
                        prev.start_h,
                        prev.scale_ref_h,
                    )
                } else {
                    RowMargin::settled(resolved_mt, resolved_mb)
                };
                stack.margins.insert(id, row_margin);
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
        let below: f32 = held_folds.iter().map(|&(_, cut)| cut).sum();
        self.cut_enclosing_shutting_folds(nodes, new_geom, c, hidden_cut + below);
        if hidden_cut > 0.0 {
            self.scroll_by_cut(nodes, c, hidden_cut);
        }
        if !held_folds.is_empty() { self.give_way(nodes, c, &held_folds); }
        let had_reopened = !reopened.is_empty();
        if had_reopened {
            let stack_h = tracks::MotionState::stack_presented_h(&stack, &order, &self.motion.grows) as f32;
            let ng = new_geom;
            let mut remaining_spare = self.viewport_spare(nodes, ng, c, stack_h);
            for (j, giving, lifted) in reopened.drain(..) {
                let consumed = self.ride_from_end(nodes, ng, c, j, giving, lifted, remaining_spare);
                remaining_spare = (remaining_spare - consumed).max(0.0);
            }
        }
        if let Some(&last) = rows.last()
            && !self.scene.contains(nodes[last].id)
            && let Some(s) = std::iter::successors(nodes[c].parent(), |&p| nodes[p].parent())
                .find(|&p| nodes[p].scroll.is_some() && nodes[p].scroll_axes.y())
        {
            self.scroll.requests.step(requests::Event::NewTail { viewport: &nodes[s].path, key: &nodes[last].path });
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
        }
        stack.layout_slots.retain(|id, _| new_set.contains(id));
        stack.prev_gap = stack.gap;
        if !stack.margins.is_empty() {
            stack.margins.retain(|id, _| new_set.contains(id) || stack.closing.contains_key(id));
        }
        let new_margins = &stack.margins;
        let nested_deficits = &stack.nested_deficits;
        let old_order = &stack.order;
        let gap = stack.gap;
        stack.reorder.measure(
            animates,
            old_order,
            &order,
            gap,
            |id| {
                self.motion.grows.get(&id).map(|g| {
                    let nested_d = nested_deficits.get(&id).copied().unwrap_or(0.0);
                    (f64::from(g.h) - nested_d).max(0.0) as f32
                })
            },
            |id| {
                if prev_margins.is_empty() {
                    return (0.0, 0.0);
                }
                let h = self.motion.grows.get(&id).map_or(0.0, |g| g.h);
                prev_margins.get(&id).map_or((0.0, 0.0), |m| m.effective(h))
            },
            |id| {
                if new_margins.is_empty() {
                    return (0.0, 0.0);
                }
                let h = self.motion.grows.get(&id).map_or(0.0, |g| g.h);
                new_margins.get(&id).map_or((0.0, 0.0), |m| m.effective(h))
            },
        );
        if first || self.reduced_motion || concealing || resized || reader || nodes[c].instant_changes() || tx.commit.lands() || (stack.order != order && live_rows.is_none()) { stack.seams.clear(); }
        // A row that only resizes in place keeps its siblings' order but still carries its
        // contents' exits and paint as it moves.
        if let Some(range) = live_rows && let Some(v) = self.commit.virtuals.get(nodes[c].path.as_str()) && (stack.order != order || stack.moving || ink) {
            self.join_live_rows(&mut stack, nodes, new_geom, rows, v, &range);
            live_by_id.extend(rows.iter().enumerate().filter_map(|(k, &j)| {
                let id = nodes[j].id;
                let moves = |&n: &usize| stack.reorder.jump(nodes[n].id) != 0.0;
                let neighbor_changed = stack.order.iter().position(|&old_id| old_id == id).is_some_and(|ok| {
                    let prev_old = ok.checked_sub(1).and_then(|p| stack.order.get(p)).copied();
                    let next_old = stack.order.get(ok + 1).copied();
                    let prev_new = k.checked_sub(1).and_then(|p| rows.get(p)).map(|&n| nodes[n].id);
                    let next_new = rows.get(k + 1).map(|&n| nodes[n].id);
                    prev_old != prev_new || next_old != next_new
                });
                let joins = ink && (
                    rows.get(k.wrapping_sub(1)).is_some_and(moves)
                    || rows.get(k + 1).is_some_and(moves)
                    || neighbor_changed
                    || nodes[j].vis.row_face.is_some()
                );
                self.live_row(&nodes[j], &stack.reorder, ink, joins, v, &range)
            }));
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
