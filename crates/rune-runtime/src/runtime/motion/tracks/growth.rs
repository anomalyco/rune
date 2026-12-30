//! Growth-stack presented extent queries and per-frame growth stepping.
use super::*;

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static STEP_GROWTH_COLD_CALLS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub fn step_growth_cold_calls() -> u64 {
    STEP_GROWTH_COLD_CALLS.with(std::cell::Cell::get)
}

impl MotionState {
    /// Marks growth stacks as needing at least one `step_growth_cold` pass and invalidates all
    /// cached settled-prefix cursors so any external track/stack mutation is re-checked.
    #[inline]
    #[doc(hidden)] pub fn mark_growth_active(&mut self) {
        self.growth_active = !self.stacks.is_empty();
        for stack in self.stacks.values_mut() {
            stack.invalidate_prefixes();
        }
    }

    /// Arms `step_growth` after callers (`apply_growth_stack`) have already clamped each mutated
    /// stack's settled-prefix cursors.
    #[inline]
    pub(crate) fn mark_growth_active_preserving_prefixes(&mut self) {
        self.growth_active = !self.stacks.is_empty();
    }

    /// Whether `step_growth` will inspect growth stacks on the next frame.
    #[inline]
    #[doc(hidden)] pub fn growth_active(&self) -> bool {
        self.growth_active
    }

    /// Presented content extent of a growth stack from its `order` and `grows` (points).
    #[inline]
    #[doc(hidden)] pub fn stack_presented_h(
        stack: &Stack,
        order: &[NodeId],
        grows: &HashMap<NodeId, GrowTrack>,
    ) -> f64 {
        let p = stack.settled_prefix_h_len;
        let use_cached = p > 0
            && p == stack.settled_prefix
            && p <= order.len()
            && order.len() == stack.order.len()
            && std::ptr::eq(order.as_ptr(), stack.order.as_ptr())
            && stack.margins.is_empty()
            && stack.nested_deficits.is_empty()
            && stack.closing.is_empty()
            && stack.pending_heights.is_empty()
            && stack.runs.is_empty();
        let (mut count, mut rows, tail) = if use_cached {
            (p, stack.settled_prefix_h, &order[p..])
        } else {
            (0usize, 0.0_f64, order)
        };
        for id in tail {
            let Some(g) = grows.get(id) else {
                continue;
            };
            count += 1;
            let (mt, mb) = stack.row_margin(id, g.h);
            let nested = if stack.nested_deficits.is_empty() {
                0.0
            } else {
                stack.nested_deficits.get(id).copied().unwrap_or(0.0)
            };
            rows += f64::from(mt) + (f64::from(g.h) - nested).max(0.0) + f64::from(mb);
        }
        #[cfg(debug_assertions)]
        if use_cached {
            let mut ref_count = 0usize;
            let ref_rows: f64 = order
                .iter()
                .filter_map(|id| {
                    let g = grows.get(id)?;
                    ref_count += 1;
                    let (mt, mb) = stack.row_margin(id, g.h);
                    let nested = if stack.nested_deficits.is_empty() {
                        0.0
                    } else {
                        stack.nested_deficits.get(id).copied().unwrap_or(0.0)
                    };
                    Some(f64::from(mt) + (f64::from(g.h) - nested).max(0.0) + f64::from(mb))
                })
                .sum();
            debug_assert_eq!(count, ref_count, "settled_prefix_h count mismatch");
            debug_assert_eq!(rows.to_bits(), ref_rows.to_bits(), "settled_prefix_h sum mismatch");
        }
        let gaps = f64::from(stack.gap) * count.saturating_sub(1) as f64;
        f64::from(stack.pad_top) + rows + gaps + f64::from(stack.pad_bottom)
    }

    /// Presented content extent of node `n` if it is a growth stack (points).
    #[inline]
    #[doc(hidden)] pub fn stack_extent_node(&self, n: &Node) -> Option<f64> {
        n.growth.as_ref()?;
        let stack = self.stacks.get(&n.id)?;
        Some(Self::stack_presented_h(stack, &stack.order, &self.grows))
    }
}

impl RuntimeCore {
    #[inline]
    #[doc(hidden)] pub fn step_growth(&mut self, dt: f32) -> bool {
        if !self.motion.growth_active {
            return false;
        }
        if self.motion.stacks.is_empty() {
            self.motion.growth_active = false;
            return false;
        }
        self.step_growth_cold(dt)
    }

    #[inline(never)]
    fn step_growth_cold(&mut self, dt: f32) -> bool {
        #[cfg(any(test, feature = "test-helpers"))]
        STEP_GROWTH_COLD_CALLS.with(|c| c.set(c.get().wrapping_add(1)));
        // Frame time, stepped in whole substeps and the rest (`growth::substeps`).
        let steps = crate::growth::substeps(dt);
        let now = self.t;
        let time_scaled = self.motion.time_scaled();
        let win_scale = f64::from(self.time_scale.max(0.0));
        let mut moving = false;
        let mut placed = false;
        let mut stay_active = !(dt.is_finite() && dt > 0.0);
        let (mut restored, mut gave, mut landed_shut) = (Vec::new(), Vec::new(), Vec::new());
        // Step stacks bottom-up (deepest first) so inner stacks update their presented extents
        // before enclosing stacks refresh `nested_deficits`, even when sparse `SlotId`s are
        // recycled out of pre-order.
        let mut stack_order = std::mem::take(&mut self.motion.order_scratch);
        stack_order.clear();
        stack_order.extend(
            self.motion
                .stacks
                .keys()
                .filter_map(|&cid| self.tree.slot_of_id(cid).map(|ci| (ci, cid))),
        );
        crate::runtime::commit::apply::growth::sort_stacks_bottom_up(&self.tree, &mut stack_order);
        const IN_RUNS_INDEX_THRESHOLD: usize = 8;
        let mut in_runs = rune_core::SmallBuf::<growth_runs::RunRow, 16>::new();
        let mut in_runs_map: Option<std::collections::HashMap<NodeId, usize>> = None;
        for &(ci, cid) in &stack_order {
            let Some(spec) = self.tree.node(ci).growth.as_deref().copied() else {
                continue;
            };
            let Some(mut stack) = self.motion.stacks.remove(&cid) else {
                continue;
            };
            let n_rows = stack.order.len();
            let mut st_growing = false;
            // A row holding before its space closes or waiting out a width hold draws nothing
            // new, but the clock must stay awake through the hold: its own step starts once the
            // hold expires.
            let mut st_moving = !stack.closing.is_empty();
            in_runs.clear();
            let run_grown = if stack.runs.is_empty() {
                0.0
            } else {
                MotionState::step_growth_runs_into(&mut stack, &mut self.motion.grows, steps, spec, &mut in_runs)
            };
            let in_runs_index = if in_runs.len() > IN_RUNS_INDEX_THRESHOLD {
                let map = in_runs_map.get_or_insert_with(std::collections::HashMap::new);
                map.clear();
                map.reserve(in_runs.len());
                for (i, r) in in_runs.iter().enumerate() { map.entry(r.id).or_insert(i); }
                Some(&*map)
            } else {
                if let Some(map) = in_runs_map.as_mut() { map.clear(); }
                None
            };
            stack.grown += run_grown;
            let can_skip_prefix = in_runs.is_empty()
                && stack.runs.is_empty()
                && stack.pending_heights.is_empty()
                && stack.nested_deficits.is_empty()
                && stack.slides.is_empty()
                && (spec.edge.shrink >= 0.0 || spec.edge.shrink.is_nan());
            let prefix = if can_skip_prefix { stack.settled_prefix.min(n_rows) } else { 0 };
            #[cfg(debug_assertions)]
            for &rid in &stack.order[..prefix] {
                let g = self.motion.grows.get(&rid).expect("settled_prefix row missing from grows");
                debug_assert!(!stack.closing.contains_key(&rid), "settled_prefix row is closing");
                debug_assert!(!stack.pending_heights.contains_key(&rid), "settled_prefix row has pending height");
                debug_assert!(g.is_fully_idle(), "settled_prefix row not fully idle: {g:?}");
                debug_assert!(!g.was_moving && g.restore.to_bits() == 0 && g.give.is_none(), "settled_prefix row has pending edge state");
                debug_assert!(g.h > 1e-4 || g.target <= 0.0, "settled_prefix row waiting at zero");
                debug_assert!(
                    stack.margins.is_empty()
                        || (!stack.row_margin_unsettled(&rid, g.h)
                            && stack.margins.get(&rid).is_none_or(|m| m.scale_ref_h <= 1e-4)),
                    "settled_prefix row margin unsettled",
                );
            }
            let mut prefix_h_ok = can_skip_prefix && stack.margins.is_empty();
            let (mut prefix_h, mut prefix_h_len) = if prefix_h_ok && stack.settled_prefix_h_len <= prefix {
                (stack.settled_prefix_h, stack.settled_prefix_h_len)
            } else {
                (0.0_f64, 0usize)
            };
            if prefix_h_ok && prefix_h_len < prefix {
                for rid in &stack.order[prefix_h_len..prefix] {
                    if let Some(g) = self.motion.grows.get(rid) {
                        prefix_h += f64::from(g.h).max(0.0);
                        prefix_h_len += 1;
                    } else {
                        prefix_h_ok = false;
                        break;
                    }
                }
            }
            let mut next_prefix = prefix;
            // A signed spring coordinate can belong to an already visible
            // fold when a nested child is shrinking.
            let at_zero = |id: &NodeId, h: f32| {
                if stack.nested_deficits.is_empty() { return h <= 1e-4; }
                let nested = stack.nested_deficits.get(id).copied().unwrap_or_default();
                f64::from(h) - nested <= 1e-4
            };
            let has_closing = !stack.closing.is_empty();
            let last_waiting_zero = stack.order[prefix..]
                .iter()
                .rposition(|rid| {
                    (!has_closing || !stack.closing.contains_key(rid))
                        && self.motion.grows.get(rid).is_some_and(|g| {
                            at_zero(rid, g.h)
                                && (g.target > 0.0
                                    || (!stack.pending_heights.is_empty()
                                        && stack.pending_heights.get(rid).is_some_and(|&h| h > 0.0)))
                        })
                })
                .map(|pos| prefix + pos);
            let mut paced_unrevealed_above = false;
            let mut held_row_above = false;
            for (k, id) in stack.order.iter().enumerate().skip(prefix) {
                let is_closing = has_closing && stack.closing.contains_key(id);
                let has_waiting_successor = last_waiting_zero.is_some_and(|last| last > k);
                let Some(g) = self.motion.grows.get_mut(id) else {
                    continue;
                };
                let h0 = g.h;
                let (mt0, mb0) = stack.row_margin(id, h0);
                let run_row = if in_runs.is_empty() {
                    None
                } else if let Some(map) = in_runs_index {
                    map.get(id).and_then(|&i| in_runs.get(i)).copied()
                } else {
                    in_runs.iter().find(|r| r.id == *id).copied()
                };
                let in_run = run_row.is_some();
                let started_zero = run_row.map_or(at_zero(id, h0), |r| r.started_zero);
                let run_held = run_row.is_some_and(|r| r.held);
                if is_closing
                    && let Some(&at) = stack.closing.get(id)
                    && now >= at
                {
                    if self.reduced_motion {
                        *g = GrowTrack::settled(0.0);
                    } else if g.target > 0.0 {
                        let was_lifted = g.lift() > 0.0;
                        g.retarget(0.0);
                        if was_lifted {
                            g.hide_above(0.0);
                        }
                    }
                }
                // A newly mounted row starting from zero height waits behind any superseded
                // streaming row above it that is still revealing its lower lines, keeping one
                // causal top-to-bottom reveal front instead of opening below half-clipped text.
                // Any row below that held row (including a held grouped fold run) also holds
                // downward retargets (such as a live tail shrinking its bottom rhythm for the
                // incoming row) until the held row releases, preventing the stack from contracting
                // and reversing scroll ahead of the opening.
                let pending_target = if stack.pending_heights.is_empty() {
                    None
                } else {
                    stack.pending_heights.get(id).copied()
                };
                let mut held_zero = !is_closing
                    && (run_held
                        || (!in_run
                            && paced_unrevealed_above
                            && at_zero(id, h0)
                            && (g.target > 0.0 || pending_target.is_some_and(|h| h > 0.0))));
                let mut hold_behind_paced = !is_closing
                    && (run_held
                        || (!in_run
                            && (held_zero || (held_row_above && g.target < h0 - 1e-4))));
                // A row above the tail (the last row) carries it.
                let carrying = k + 2 == n_rows;
                let superseded = !g.streaming && has_waiting_successor;
                g.set_superseded(superseded);
                if !in_run
                    && !hold_behind_paced
                    && !g.moving()
                    && g.paced()
                    && let Some(prev) = g.rested_at
                {
                    let node_k = if time_scaled {
                        self.scene.store().node_time_scale(*id).max(0.0)
                    } else {
                        1.0
                    };
                    let k = win_scale * f64::from(node_k);
                    let unstepped = ((self.clock - prev).max(0.0) * k - f64::from(dt * node_k)).max(0.0) as f32;
                    g.advance_rest(unstepped);
                }
                let mut left = dt.min(1.0);
                if !in_run && (!hold_behind_paced || pending_target.is_some()) {
                    for step in steps {
                        if !stack.pending_heights.is_empty() {
                            let at = now - f64::from(left);
                            if !stack.width_hold.defers(at)
                                && let Some(height) = stack.pending_heights.remove(id)
                            {
                                g.retarget(height);
                            }
                        }
                        let step_held_zero = !is_closing
                            && paced_unrevealed_above
                            && at_zero(id, g.h)
                            && g.target > 0.0;
                        let step_hold = !is_closing
                            && (step_held_zero || (held_row_above && g.target < g.h - 1e-4));
                        held_zero |= step_held_zero;
                        hold_behind_paced = step_hold;
                        if step_hold {
                            if stack.pending_heights.is_empty() || !stack.pending_heights.contains_key(id) {
                                break;
                            }
                            left -= step;
                            continue;
                        }
                        g.step_by(step, spec.spring, &spec.edge, carrying, superseded);
                        left -= step;
                    }
                }
                // A row nobody saw last frame draws no feather: it has none to ease, and grows one
                // again as it comes into view. Skip rows just starting from zero height.
                if g.mask > 0.0
                    && !started_zero
                    && self.tree.built
                    && self.tree.slot_of_id(*id).is_some_and(|i| !self.paint.was_seen(i, true))
                {
                    g.mask = 0.0;
                }
                let r = std::mem::take(&mut g.restore);
                if r > 0.0 {
                    restored.push((ci, *id, r));
                }
                let now_moving = g.moving();
                if let Some(share) = g.give {
                    gave.push((*id, (h0 - g.h) * share, !now_moving));
                }
                g.rested_at = (!now_moving && g.paced()).then_some(self.clock);
                if !now_moving {
                    g.give = None;
                }
                if g.was_moving && !now_moving {
                    if g.shut() {
                        landed_shut.push(*id);
                    }
                    if let Some(ri) = self.tree.slot_of_id(*id)
                        && self.tree.node(ri).handlers.on_growth_settled.is_some()
                    {
                        self.frame
                            .queue
                            .push(Action::GrowthSettled(self.tree.node(ri).path.clone()));
                    }
                }
                g.was_moving = now_moving;
                if held_zero {
                    held_row_above = true;
                }
                if !is_closing && !g.streaming && g.paced() && g.h + 1.0 < g.target {
                    paced_unrevealed_above = true;
                }
                if !stack.margins.is_empty()
                    && let Some(m) = stack.margins.get_mut(id)
                    && m.scale_ref_h > 1e-4
                    && !is_closing
                    && (g.h >= m.scale_ref_h - 1e-4
                        || (!now_moving
                            && !hold_behind_paced
                            && (stack.pending_heights.is_empty() || !stack.pending_heights.contains_key(id))
                            && !(g.streaming && g.h <= 1e-4)))
                {
                    m.settle();
                }
                let (mt1, mb1) = stack.row_margin(id, g.h);
                let margin_delta = (mt1 + mb1) - (mt0 + mb0);
                stack.grown += ((g.h + mt1 + mb1) - (h0 + mt0 + mb0)).max(0.0);
                let row_growing = stack.row_growing(id, g);
                st_growing |= row_growing;
                st_moving |= now_moving
                    || hold_behind_paced
                    || (g.h - h0).abs() > 1e-5
                    || margin_delta.abs() > 1e-5;
                if !stack.slides.is_empty() {
                    st_moving |= stack.slides.step(*id, g, spec.spring, steps);
                }
                let margin_unsettled = stack.row_margin_unsettled(id, g.h);
                if can_skip_prefix
                    && k == next_prefix
                    && !is_closing
                    && !in_run
                    && !hold_behind_paced
                    && !held_zero
                    && !paced_unrevealed_above
                    && !held_row_above
                    && pending_target.is_none()
                    && (stack.pending_heights.is_empty() || !stack.pending_heights.contains_key(id))
                    && !row_growing
                    && !margin_unsettled
                    && (stack.margins.is_empty()
                        || stack.margins.get(id).is_none_or(|m| m.scale_ref_h <= 1e-4))
                    && g.is_fully_idle()
                    && !g.was_moving
                    && g.restore.to_bits() == 0
                    && g.give.is_none()
                    && (g.h > 1e-4 || g.target <= 0.0)
                {
                    if prefix_h_ok && k == prefix_h_len {
                        prefix_h += f64::from(g.h).max(0.0);
                        prefix_h_len += 1;
                    }
                    next_prefix += 1;
                }
                if !stay_active {
                    let (raw_rate, rate) = g.arrival_rates();
                    if now_moving
                        || g.mask > 0.0
                        || g.staged()
                        || g.give.is_some()
                        || g.restore > 0.0
                        || g.exact_h() != f64::from(g.target)
                        || g.v != 0.0
                        || (g.paced()
                            && (g.streaming
                                || g.rested_at.is_none()
                                || raw_rate.abs() > 1e-4
                                || rate.abs() > 1e-4))
                        || margin_unsettled
                    {
                        stay_active = true;
                    }
                }
            }
            st_moving |= !stack.pending_heights.is_empty();
            if !stack.closing.is_empty() {
                let closing = &stack.closing;
                let margins = &mut stack.margins;
                let nested_deficits = &mut stack.nested_deficits;
                let pinned_after = &mut stack.pinned_after;
                let pinned_lead = &mut stack.pinned_lead;
                let shut_exits = &mut stack.shut_exits;
                let mut last_kept: Option<NodeId> = None;
                let mut kept_idx = 0usize;
                stack.order.retain(|id| {
                    let keep = !closing.contains_key(id)
                        || self
                            .motion
                            .grows
                            .get(id)
                            .is_some_and(|g| g.h > 0.01 || g.target > 0.0);
                    if !keep {
                        next_prefix = next_prefix.min(kept_idx);
                        self.motion.grows.remove(id);
                        if !margins.is_empty() {
                            margins.remove(id);
                        }
                        if !nested_deficits.is_empty() {
                            nested_deficits.remove(id);
                        }
                        Stack::fold_retired_pinned_after(pinned_after, pinned_lead, *id, last_kept);
                        if scene_access::is_exiting_phase(&self.scene, *id)
                            && !shut_exits.contains(id)
                        {
                            shut_exits.push(*id);
                        }
                    } else {
                        last_kept = Some(*id);
                        kept_idx += 1;
                    }
                    keep
                });
                stack.closing.retain(|id, _| stack.order.contains(id));
            }
            if !stack.slides.is_empty() {
                stack.slides.keep(&stack.order);
            }
            if !self.motion.stacks.is_empty() || !stack.nested_deficits.is_empty() {
                let has_other_stacks = !self.motion.stacks.is_empty();
                for id in &stack.order {
                    if stack.closing.contains_key(id) {
                        continue;
                    }
                    let prev_d = if stack.nested_deficits.is_empty() {
                        0.0
                    } else {
                        stack.nested_deficits.get(id).copied().unwrap_or(0.0)
                    };
                    let (cur_d, nested_moving, nested_growing) = if has_other_stacks
                        && let Some(ri) = self.tree.slot_of_id(*id)
                    {
                        crate::runtime::commit::apply::compute_nested_growth_deficit_tree(
                            &self.tree,
                            self.tree.present_count(),
                            self.tree.geom(&self.commit.layout),
                            &self.commit.virtuals,
                            &self.motion,
                            |nid| self.is_exiting(nid),
                            ri,
                        )
                    } else {
                        (0.0, false, false)
                    };
                    let delta_presented = prev_d - cur_d;
                    if delta_presented > 0.0 {
                        stack.grown += delta_presented as f32;
                    }
                    if cur_d.abs() > 1e-6 {
                        stack.nested_deficits.insert(*id, cur_d);
                    } else if !stack.nested_deficits.is_empty() {
                        stack.nested_deficits.remove(id);
                    }
                    st_growing |= nested_growing;
                    st_moving |= nested_moving || delta_presented.abs() > 1e-5;
                }
            }
            stack.growing = st_growing;
            stack.moving = st_moving;
            if !stack.nested_deficits.is_empty() {
                next_prefix = 0;
                stack.invalidate_place_prefix();
            }
            if stack.handoff.place(
                &mut self.motion.grows,
                &mut self.scene,
                &mut self.tree,
                &self.commit.layout,
                &mut self.scroll.scrolls,
            ) {
                placed = true;
                next_prefix = 0;
                stack.invalidate_place_prefix();
            }
            let new_settled = next_prefix.min(stack.order.len());
            stack.settled_prefix = new_settled;
            if prefix_h_ok
                && new_settled > 0
                && prefix_h_len == new_settled
                && stack.margins.is_empty()
                && stack.nested_deficits.is_empty()
            {
                stack.settled_prefix_h = prefix_h;
                stack.settled_prefix_h_len = new_settled;
            } else {
                stack.invalidate_settled_prefix_h();
            }
            if stack.place_prefix > stack.settled_prefix {
                stack.invalidate_place_prefix();
            }
            stay_active |= st_moving
                || st_growing
                || !stack.closing.is_empty()
                || !stack.pending_heights.is_empty()
                || !stack.runs.is_empty()
                || !stack.nested_deficits.is_empty()
                || stack.handoff.row().is_some()
                || !stack.slides.is_empty();
            self.motion.stacks.insert(cid, stack);
            // Keep the shared clock awake through the hold. No timer thread or remeasurement.
            moving |= st_moving;
        }
        stack_order.clear();
        self.motion.order_scratch = stack_order;
        // Growth steps after Scene::frame. Scroll follow and painting must see this step's
        // shared edge, even in a viewport with no scroll-offset callback to present it.
        if placed {
            self.scene.present();
        }
        stay_active |= !restored.is_empty() || !gave.is_empty() || !landed_shut.is_empty();
        for (ci, id, r) in restored {
            self.restore_above(ci, id, r);
        }
        for (id, d, finished) in gave {
            self.lower_hold(id, d, finished);
        }
        for id in landed_shut {
            self.finish_shut_hold(id);
        }
        self.motion.growth_active = !self.motion.stacks.is_empty()
            && (stay_active
                || moving
                || placed
                || (self.motion.stacks.len() > 1 && !self.scene.exiting().is_empty()));
        moving
    }
}
