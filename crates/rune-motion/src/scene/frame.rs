//! Per-frame stepping, presence retirement, screen-travel handoff, and [`Presented`] output.

use super::*;

impl Scene {
    /// `set_time(t)`, then [`frame`](Self::frame).
    pub fn frame_at(&mut self, t: f64) -> FrameOutput<'_> {
        self.set_time(t);
        self.frame()
    }

    /// Samples every active track at `now()`, finishes exits, and returns the presented values of
    /// every node that changed. Apply this frame's commits (insert/remove/set_frame/animate)
    /// between `set_time` and `frame`.
    pub fn frame(&mut self) -> FrameOutput<'_> {
        self.store.tick();
        // Keep removals made since the last frame (matched geometry), drop last frame's.
        self.exited.begin();
        for i in self.to_remove.drain(..) {
            if let Some(n) = self.nodes.get_mut(i as usize) {
                n.set_retiring(false);
            }
        }

        // Presence settles: finish entrances, retire an exit that is still the node's own (a
        // node that revived and left again is a different exit, and its settle retires it then).
        for ev in self.store.events() {
            if let MotionEvent::Settled { node, prop: p, .. } = *ev {
                if p != prop::PRESENCE.id && p != prop::PRESENCE_OPACITY.id {
                    continue;
                }
                let Some(SlotRef::Active(idx)) = self.index.get(&node.0).copied().and_then(decode_slot) else { continue };
                if self.parked_active_count > 0 && Self::is_active_in_parked_subtree_parts(&self.nodes, idx) {
                    continue;
                }
                let i = idx as u32;
                let spatial =
                    Self::node_track_parts(&self.nodes, &self.hot_tracks, &self.cold_tracks, idx, prop::PRESENCE.id)
                        .is_none_or(|t| self.store.is_settled(t));
                let fx = self.presence_opacity_tracks.is_empty()
                    || self
                        .presence_opacity_tracks
                        .get(&self.nodes[idx].id.0)
                        .copied()
                        .is_none_or(|t| self.store.is_settled(t));
                if !(spatial && fx) {
                    continue;
                }
                let acts = Self::phase_step_parts(
                    &mut self.nodes,
                    &mut self.presences,
                    &self.transitions,
                    &mut self.exiting,
                    &mut self.presence_gen,
                    idx,
                    PhaseEvent::Settle,
                );
                for act in acts {
                    if let Act::Retire = act && !self.nodes[idx].is_retiring() {
                        self.nodes[idx].set_retiring(true);
                        self.to_remove.push(i);
                    }
                }
            }
        }
        // An exit nobody can see is over. Presence settles at 1e-5, ~40 frames after the node
        // fades below one 8-bit step; retire it there so whatever waits on the unmount (focus,
        // hit-testing, the next layer) doesn't wait on an invisible tail. When a node runs a
        // separate effects track (`prop::PRESENCE_OPACITY`), only that track drives opacity.
        let mut retire = core::mem::take(&mut self.to_remove);
        for (t, node, p) in self.store.touched_tracks() {
            if p != prop::PRESENCE.id && p != prop::PRESENCE_OPACITY.id {
                continue;
            }
            let Some(SlotRef::Active(idx)) = self.index.get(&node.0).copied().and_then(decode_slot) else { continue };
            if self.parked_active_count > 0 && Self::is_active_in_parked_subtree_parts(&self.nodes, idx) {
                continue;
            }
            let i = idx as u32;
            if !Self::presence_exiting_parts(&self.nodes, &self.presences, idx) || self.nodes[idx].is_retiring() {
                continue;
            }
            if p == prop::PRESENCE.id
                && !self.presence_opacity_tracks.is_empty()
                && self.presence_opacity_tracks.contains_key(&self.nodes[idx].id.0)
            {
                continue;
            }
            let Some(&[presence, ..]) = self.store.values_of(t) else { continue };
            let acts = Self::phase_step_parts(
                &mut self.nodes,
                &mut self.presences,
                &self.transitions,
                &mut self.exiting,
                &mut self.presence_gen,
                idx,
                PhaseEvent::Faded { p: presence },
            );
            for act in acts {
                if let Act::Retire = act && !self.nodes[idx].is_retiring() {
                    self.nodes[idx].set_retiring(true);
                    retire.push(i);
                }
            }
        }
        self.to_remove = retire;
        // Promote any lazy resting node whose tracks were mutated directly via `store_mut()`.
        if self.resting.live_len() > 0 {
            let mut to_promote: Vec<NodeId> = Vec::new();
            for (_, node, _) in self.store.touched_tracks() {
                if let Some(SlotRef::Resting(r)) = self.index.get(&node.0).copied().and_then(decode_slot) {
                    if (self.parked_resting_count == 0 && self.parked_active_count == 0)
                        || !Self::is_resting_in_parked_subtree_parts(
                            &self.nodes,
                            &self.resting.nodes,
                            self.parked_active_count,
                            r,
                        )
                    {
                        to_promote.push(node);
                    }
                }
            }
            for id in to_promote {
                self.active_or_promote(id);
            }
        }
        // Mark what moved; refresh the track cache from the store.
        for (tid, node, p) in self.store.touched_tracks() {
            if let Some(SlotRef::Active(idx)) = self.index.get(&node.0).copied().and_then(decode_slot) {
                if self.parked_active_count > 0 && Self::is_active_in_parked_subtree_parts(&self.nodes, idx) {
                    continue;
                }
                if (p.0 as usize) < B {
                    Self::set_node_track_parts(
                        &mut self.nodes,
                        &mut self.hot_tracks,
                        &mut self.cold_tracks,
                        idx,
                        p,
                        tid,
                    );
                } else if p == prop::PRESENCE_OPACITY.id {
                    self.presence_opacity_tracks.insert(node.0, tid);
                }
                Self::push_changed(&mut self.nodes, &mut self.dirty_slots, self.dirty_all, idx, p);
            }
        }
        // Screen travel ends once it has arrived and no ancestor is still moving or transitioning.
        // `travelling` is the order the paths started in, not the tree's: a child whose path
        // started first is checked before its parent, as dev checked it.
        let mut k = 0;
        while k < self.travelling.len() {
            let i = self.travelling[k] as usize;
            if self.parked_active_count > 0 && Self::is_active_in_parked_subtree_parts(&self.nodes, i) {
                k += 1;
                continue;
            }
            let travel = self.node_track(i, prop::TRAVEL.id);
            let arrived = travel.is_none_or(|t| !self.store.is_active(t));
            if arrived && !self.ancestor_moving(i) {
                let end_local = self.node_path(i).map(|p| p.end_local).unwrap_or(self.nodes[i].frame);
                self.end_path(i);
                self.track_set(i, prop::FRAME, end_local);
                continue;
            }
            let po = self.parent_target_origin(i);
            if let Some(path) = self.node_path_mut(i) {
                path.origin = po;
            }
            k += 1;
        }
        if self.order_dirty {
            self.rebuild_order();
        }
        self.out.clear();
        self.changed_ids.clear();
        self.changed_snapshots_truncated = false;
        self.paint_changed.clear();
        self.origin_moved.clear();
        // Written first, so this frame's own values for the same nodes win.
        self.drain_late_into_out();
        self.present_dirty();
        for k in 0..self.to_remove.len() {
            let i = self.to_remove[k] as usize;
            if self.nodes[i].is_alive() {
                if self.parked_active_count == 0 || !Self::is_active_in_parked_subtree_parts(&self.nodes, i) {
                    self.remove_now(i);
                }
            } else {
                self.nodes[i].set_retiring(false);
            }
        }
        self.to_remove.clear();
        self.exited.end();
        self.store.seal_events();
        // A node still travelling waits on an active track of its own or an ancestor's, so this
        // covers it, and a frozen one doesn't keep the frames coming.
        let animating = self.store.running();
        if let Some(trace) = self.trace.as_mut() {
            trace.frame(self.store.now(), &self.out, self.exited.as_slice(), self.store.events(), &self.intents);
            self.intents.clear();
        }
        FrameOutput { changed: &self.out, exited: self.exited.as_slice(), events: self.store.events(), animating }
    }

    /// What [`frame`](Self::frame) and any [`present`](Self::present) since presented.
    pub fn changed(&self) -> &[Presented] {
        &self.out
    }

    /// Nodes from [`changed`](Self::changed) whose own state was marked dirty or whose
    /// paint-visible presented pose / exact rect / rest state actually changed. Pure ancestor
    /// resize cascades where a child's root-space rect and visuals are bit-identical are omitted.
    pub fn paint_changed(&self) -> &[NodeId] {
        &self.paint_changed
    }

    /// Nodes from [`Self::paint_changed`] whose root-space origin or moving state changed.
    #[inline]
    #[doc(hidden)]
    pub fn origin_moved(&self) -> &[NodeId] {
        &self.origin_moved
    }

    /// Presents what was set or animated since [`frame`](Self::frame), without stepping time,
    /// so a value worked out from something that frame moved afterwards (a scroll offset)
    /// shows in the same frame. The motion trace, already written for that frame, records them
    /// with the next.
    pub fn present(&mut self) {
        if self.order_dirty {
            self.rebuild_order();
        }
        let from = self.out.len();
        self.present_dirty();
        if self.trace.is_some() {
            self.late.extend_from_slice(&self.out[from..]);
        }
    }

    /// Recomputes the presented values of dirty nodes, into `out`, in one walk down the tree
    /// (`order` puts each parent before its children). A node `dirty` presents its subtree
    /// again; one only `paint_dirty` presents alone.
    fn present_dirty(&mut self) {
        let next_pg = self.present_gen.wrapping_add(1);
        self.present_gen = if next_pg == u64::MAX { 0 } else { next_pg };
        let scale = self.store.pixel_scale();
        let scale_changed = scale != self.presented_scale;
        if scale_changed {
            self.mark_all_dirty();
        }
        #[cfg(test)]
        let force_full = self.force_full_present;
        #[cfg(not(test))]
        let force_full = false;
        if !force_full && !self.dirty_all && self.dirty_slots.is_empty() {
            self.set_presented_scale(scale);
            if scale_changed && self.resting.live_len() > 0 {
                self.apply_pending_resting_frames_only();
                self.emit_resting_on_scale_change();
            } else if self.resting.has_pending_frames() {
                self.present_pending_resting(scale);
            }
            self.resting.mark_all_presented();
            return;
        }
        let reduced = self.store.reduced_motion();
        let cap = (self.order.len() / 2).max(8);
        if !force_full && !self.dirty_all && self.dirty_slots.len() <= cap {
            let mut k = 0;
            while k < self.dirty_slots.len() {
                let i = self.dirty_slots[k] as usize;
                k += 1;
                if !self.nodes[i].is_alive()
                    || (self.parked_active_count > 0 && self.order_pos.get(i).copied().unwrap_or(NONE) == NONE)
                {
                    continue;
                }
                if self.nodes[i].is_dirty() || self.nodes[i].cascades() {
                    let mut c = self.nodes[i].first_child;
                    while c != NONE {
                        let ci = c as usize;
                        if !self.nodes[ci].cascades() {
                            if !self.nodes[ci].is_dirty() && self.dirty_slots.len() >= cap {
                                self.dirty_all = true;
                                break;
                            }
                            self.nodes[ci].set_cascades(true);
                            if !self.nodes[ci].is_dirty() {
                                self.dirty_slots.push(c);
                            }
                        }
                        c = self.nodes[ci].next_sibling;
                    }
                    if self.dirty_all {
                        break;
                    }
                }
            }
        } else {
            self.dirty_all = true;
        }
        if !self.dirty_all {
            let order_pos = &self.order_pos;
            let nodes = &self.nodes;
            self.dirty_slots.retain(|&s| {
                let i = s as usize;
                nodes.get(i).is_some_and(|n| n.is_alive()) && order_pos.get(i).copied().unwrap_or(NONE) != NONE
            });
            super::sparse::sort_slots_by_order(&mut self.dirty_slots, &self.order_pos, &self.order);
            self.dirty_slots.dedup();
            self.reserve_changed(self.dirty_slots.len());
            if !scale_changed
                && (self.resting.has_pending_frames() || !self.resting.active_children.is_empty())
            {
                self.present_mixed_sparse(scale, reduced);
            } else {
                for k in 0..self.dirty_slots.len() {
                    let i = self.dirty_slots[k] as usize;
                    let n = &mut self.nodes[i];
                    let parent_dirty = n.cascades();
                    let own = n.is_dirty() || n.is_paint_dirty();
                    let cascades = n.is_dirty() || parent_dirty;
                    n.clear_present_dirty();
                    if own || parent_dirty {
                        self.present_node(i, scale, reduced, own, parent_dirty, cascades);
                    }
                }
                self.dirty_slots.clear();
            }
            if self.order_dirty {
                self.rebuild_order();
            }
            self.set_presented_scale(scale);
            if scale_changed && self.resting.live_len() > 0 {
                self.apply_pending_resting_frames_only();
                self.emit_resting_on_scale_change();
            }
            self.resting.mark_all_presented();
            return;
        }
        self.dirty_all = false;
        for &s in &self.dirty_slots {
            if let Some(n) = self.nodes.get_mut(s as usize) {
                n.set_cascades(false);
            }
        }
        self.dirty_slots.clear();
        if self.resting.live_len() > 0
            && (scale_changed
                || self.resting.has_pending_frames()
                || !self.resting.active_children.is_empty())
        {
            self.present_mixed_all(scale, reduced, scale_changed);
        } else {
            for k in 0..self.order.len() {
                let i = self.order[k] as usize;
                let parent = self.nodes[i].parent;
                let parent_dirty = parent != NONE && self.nodes[parent as usize].cascades();
                let n = &mut self.nodes[i];
                let own = n.is_dirty() || n.is_paint_dirty();
                let cascades = n.is_dirty() || parent_dirty;
                n.set_cascades(cascades);
                n.set_dirty(false);
                n.set_paint_dirty(false);
                if own || parent_dirty {
                    self.present_node(i, scale, reduced, own, parent_dirty, cascades);
                }
            }
        }
        for &slot in &self.order {
            self.nodes[slot as usize].set_cascades(false);
        }
        if self.order_dirty {
            self.rebuild_order();
        }
        self.set_presented_scale(scale);
        self.resting.mark_all_presented();
    }

    #[inline]
    fn present_node(
        &mut self,
        i: usize,
        scale: f32,
        reduced: bool,
        own: bool,
        parent_dirty: bool,
        cascades: bool,
    ) {
        self.present_node_inner(i, scale, reduced, own, parent_dirty, cascades, true);
    }

    #[inline]
    pub(super) fn present_node_capture_resting(
        &mut self,
        i: usize,
        scale: f32,
        reduced: bool,
        own: bool,
        parent_dirty: bool,
        cascades: bool,
        check_resting: bool,
    ) -> Option<(PrevActivePose, bool)> {
        let prev_orig = (!self.slot_to_scene.is_empty() && self.nodes[i].last.is_presented()).then(|| {
            let r = &self.rests[i];
            (r.origin_x.to_bits(), r.origin_y.to_bits(), r.moving)
        });
        let prev_active = if check_resting && self.nodes[i].has_resting_children() {
            let n = &self.nodes[i];
            let r = &self.rests[i];
            Some(PrevActivePose {
                presented: n.last.is_presented(),
                origin_x: r.origin_x,
                origin_y: r.origin_y,
                rest_x: r.rest_x,
                rest_y: r.rest_y,
                origin_moving: r.origin_x.to_bits() != r.rest_x.to_bits()
                    || r.origin_y.to_bits() != r.rest_y.to_bits(),
                parent_intent: n.last.cascaded_intent_bits(),
            })
        } else {
            None
        };
        let prev = (!own).then(|| self.capture_prev_paint_pose(i)).flatten();
        let emit_snapshot = self.wants_changed_snapshot();
        let plain = self.plain_active_frame(i);
        if !emit_snapshot
            && let Some(local) = plain
            && prev.as_ref().is_none_or(|pp| pp.extra.is_none() && pp.scale == scale)
        {
            let (id, _shown, opacity, fl) = self.update_plain_pose(i, local, own, parent_dirty);
            self.store_last_pose_plain(i, opacity, fl, cascades);
            self.record_changed_id_only(id);
            if !prev.as_ref().is_some_and(|pp| {
                let n = &self.nodes[i];
                storage::same_paint_pose_plain(pp, n.world, n.origin, self.rests[i], opacity, fl)
            }) {
                self.paint_changed.push(id);
            }
        } else {
            let (p, base_visual, node_anchor, cur_matches_base) = if let Some(local) = plain {
                let (p, base_visual) = self.compute_plain(i, local, scale, own, parent_dirty);
                self.store_last_pose_plain(i, p.opacity, p.flags, cascades);
                (p, base_visual, Vec2::new(0.5, 0.5), true)
            } else {
                let need_snap = emit_snapshot || prev.as_ref().is_some_and(|pp| pp.scale != scale);
                let (p, base_visual, node_anchor) =
                    self.compute(i, scale, reduced, own, parent_dirty, need_snap);
                self.store_last_pose(i, &p, cascades, base_visual);
                (p, base_visual, node_anchor, !self.nodes[i].last.has_extra())
            };
            let id = p.node;
            let unchanged = prev.as_ref().is_some_and(|prev_pose| {
                let n = &self.nodes[i];
                storage::same_paint_pose_compact(
                    prev_pose, &p, n.world, n.origin, self.rests[i], scale, base_visual,
                    node_anchor, n.generation, cur_matches_base,
                )
            });
            self.push_changed_snapshot(p);
            if !unchanged {
                self.paint_changed.push(id);
            }
        }
        if let Some((pox, poy, pmov)) = prev_orig {
            let r = &self.rests[i];
            if r.origin_x.to_bits() != pox || r.origin_y.to_bits() != poy || r.moving != pmov {
                self.origin_moved.push(self.nodes[i].id);
            }
        }
        prev_active.map(|prev_pose| {
            let r = &self.rests[i];
            let origin_moving = r.origin_x.to_bits() != r.rest_x.to_bits()
                || r.origin_y.to_bits() != r.rest_y.to_bits();
            let needs_promote = (prev_pose.presented && prev_pose.origin_moving)
                || origin_moving
                || !self.presence_resting(i);
            (prev_pose, needs_promote)
        })
    }

    #[inline]
    pub(super) fn present_node_inner(
        &mut self,
        i: usize,
        scale: f32,
        reduced: bool,
        own: bool,
        parent_dirty: bool,
        cascades: bool,
        check_resting: bool,
    ) {
        if let Some((prev_pose, true)) =
            self.present_node_capture_resting(i, scale, reduced, own, parent_dirty, cascades, check_resting)
        {
            self.promote_and_present_resting_subtree(i, prev_pose, scale, reduced);
        }
    }

    /// An ancestor still moving or changing how it draws its subtree: a node ending screen travel
    /// under it would jump onto its mid-transition offset, scale, opacity or blur.
    fn ancestor_moving(&self, i: usize) -> bool {
        const MOVING_MASK: u16 = (1 << prop::FRAME.id.0)
            | (1 << prop::TRAVEL.id.0)
            | (1 << prop::OFFSET.id.0)
            | (1 << prop::PRESENCE.id.0)
            | (1 << prop::SCALE.id.0)
            | (1 << prop::OPACITY.id.0)
            | (1 << prop::BLUR.id.0);
        let mut p = self.nodes[i].parent;
        while p != NONE {
            let pi = p as usize;
            let mut mask = self.nodes[pi].track_mask & MOVING_MASK;
            while mask != 0 {
                let k = mask.trailing_zeros() as u16;
                mask &= mask - 1;
                if self.node_track(pi, PropId(k)).is_some_and(|t| self.store.is_active(t)) {
                    return true;
                }
            }
            if self.presence_opacity_track(pi).is_some_and(|t| self.store.is_active(t)) {
                return true;
            }
            p = self.nodes[pi].parent;
        }
        false
    }

    pub(super) fn values(&self, i: usize, p: PropId) -> Option<&[f32]> {
        self.node_track(i, p).and_then(|t| self.store.values_of(t))
    }

    fn targets<const N: usize>(&self, i: usize, p: PropId) -> Option<[f32; N]> {
        let mut out = [0.0; N];
        let t = self.node_track(i, p)?;
        self.store.targets_of(t, &mut out).then_some(out)
    }

    /// Where `compute` would put node `i` with every track at its target. It repeats the same
    /// arithmetic so that, at rest, the two rects are bit-identical.
    fn rest_of(&self, i: usize, reduced: bool) -> (Rect, f64, f64) {
        let n = &self.nodes[i];
        let parent = n.parent;
        let own = self.targets::<2>(i, prop::OFFSET.id).map_or(Vec2::ZERO, |v| Vec2::read_lanes(&v));
        let node_path = self.node_path(i);
        let (world, world_x64, world_y64) = match node_path {
            Some(path) => {
                let p = self.targets::<2>(i, prop::TRAVEL.id).unwrap_or([1.0, 1.0]);
                let s = path.start.edges();
                let e = path.end_local.translated(self.parent_target_origin(i)).translated(own).edges();
                let ed: [f32; 4] = core::array::from_fn(|k| s[k] + (e[k] - s[k]) * p[k % 2]);
                let r = Rect::from_edges(ed[0], ed[1], ed[2], ed[3]);
                (r, f64::from(r.x), f64::from(r.y))
            }
            None => {
                let (origin_x64, origin_y64) = if parent == NONE {
                    (0.0, 0.0)
                } else {
                    let pr = &self.rests[parent as usize];
                    (pr.rest_x, pr.rest_y)
                };
                let local = self.targets::<4>(i, prop::FRAME.id).map_or_else(|| n.display_frame(), |v| Rect::read_lanes(&v));
                let wx64 = origin_x64 + f64::from(local.x);
                let wy64 = origin_y64 + f64::from(local.y);
                (Rect::new(wx64 as f32, wy64 as f32, local.w, local.h), wx64, wy64)
            }
        };
        let p = self.targets::<1>(i, prop::PRESENCE.id).map_or(1.0, |v| v[0]);
        let s = self.sample_presence_fx(i, p, p, reduced);
        let applied_own = if node_path.is_some() { Vec2::ZERO } else { own };
        let rest_x64 = world_x64 + f64::from(applied_own.x) + f64::from(s[2] + s[4] * world.w);
        let rest_y64 = world_y64 + f64::from(applied_own.y) + f64::from(s[3] + s[5] * world.h);
        (Rect::new(rest_x64 as f32, rest_y64 as f32, world.w, world.h), rest_x64, rest_y64)
    }

    #[inline]
    fn plain_active_frame(&self, i: usize) -> Option<Rect> {
        let n = &self.nodes[i];
        if n.track_mask != 0
            || n.has_path()
            || n.has_reveal()
            || n.has_anchor()
            || n.ride_trailing()
            || n.has_ride_vertical()
            || matches!(n.presence, PresenceSlot::Active(_))
            || !self.presence_opacity_tracks.is_empty()
        {
            return None;
        }
        let local = n.display_frame();
        (local.w.is_finite() && local.h.is_finite()).then_some(local)
    }

    #[inline]
    fn update_plain_pose(
        &mut self, i: usize, local: Rect, own_dirty: bool, parent_dirty: bool,
    ) -> (NodeId, Rect, f32, u32) {
        let n = &self.nodes[i];
        debug_assert_eq!(n.hot_slot, NONE);
        let id = n.id;
        let parent = n.parent;
        let opacity = n.opacity.clamp(0.0, 1.0);
        let (parent_ox64, parent_oy64, parent_rx64, parent_ry64) = if parent == NONE {
            (0.0, 0.0, 0.0, 0.0)
        } else {
            let pr = &self.rests[parent as usize];
            (pr.origin_x, pr.origin_y, pr.rest_x, pr.rest_y)
        };
        let wx64 = parent_ox64 + f64::from(local.x);
        let wy64 = parent_oy64 + f64::from(local.y);
        // Match `compute`'s `+ 0.0 + (0.0 + 0.0 * w)` normalization (`-0.0` -> `+0.0`).
        let shown_x64 = wx64 + 0.0;
        let shown_y64 = wy64 + 0.0;
        let shown = Rect::new(shown_x64 as f32, shown_y64 as f32, local.w, local.h);
        let mut fl = 0u32;
        if own_dirty && !parent_dirty {
            fl |= flags::ANIMATED;
        }
        if parent_dirty {
            fl |= flags::ANCESTOR_ANIMATED | (self.nodes[parent as usize].last.parent_intent_bits() << 16);
        }
        let still = parent_rx64.to_bits() == parent_ox64.to_bits()
            && parent_ry64.to_bits() == parent_oy64.to_bits();
        let (rest_x64, rest_y64, moving) = if still {
            (shown_x64, shown_y64, shown.x.is_nan() || shown.y.is_nan())
        } else {
            let rx64 = parent_rx64 + f64::from(local.x) + 0.0;
            let ry64 = parent_ry64 + f64::from(local.y) + 0.0;
            let rest = Rect::new(rx64 as f32, ry64 as f32, local.w, local.h);
            (rx64, ry64, rest != shown)
        };
        let n = &mut self.nodes[i];
        n.world = Rect::new(wx64 as f32, wy64 as f32, local.w, local.h);
        n.origin = Vec2::new(shown.x, shown.y);
        self.rests[i] = Rest {
            origin_x: shown_x64,
            origin_y: shown_y64,
            rest_x: rest_x64,
            rest_y: rest_y64,
            w: local.w,
            h: local.h,
            moving,
        };
        (id, shown, opacity, fl)
    }

    #[inline]
    fn compute_plain(
        &mut self, i: usize, local: Rect, scale: f32, own_dirty: bool, parent_dirty: bool,
    ) -> (Presented, (Corners, Color)) {
        let (id, shown, opacity, fl) = self.update_plain_pose(i, local, own_dirty, parent_dirty);
        let n = &self.nodes[i];
        let (radius, fill) = self.visuals.get(n.visual, id);
        let parent_id = (n.parent != NONE).then(|| self.nodes[n.parent as usize].id);
        let anchor = Vec2::new(shown.x + 0.5 * shown.w, shown.y + 0.5 * shown.h);
        let out = Presented {
            node: id,
            parent: parent_id,
            rect: snap_rect(shown, scale),
            opacity,
            transform: Transform { translate: Vec2::ZERO, scale: Vec2::new(1.0, 1.0), rotate: 0.0 },
            anchor,
            blur: 0.0,
            radius,
            fill,
            mask: Mask::default(),
            phase: Phase::Present,
            in_flow: true,
            flags: fl,
            draw: 1.0,
        };
        (out, (radius, fill))
    }

    fn compute(
        &mut self, i: usize, scale: f32, reduced: bool, own_dirty: bool, parent_dirty: bool, need_snap: bool,
    ) -> (Presented, (Corners, Color), Vec2) {
        let parent = self.nodes[i].parent;
        let (parent_origin_x64, parent_origin_y64) = if parent == NONE {
            (0.0, 0.0)
        } else {
            let pr = &self.rests[parent as usize];
            (pr.origin_x, pr.origin_y)
        };
        let n = &self.nodes[i];
        let node_path = self.node_path(i);
        let own_offset = self.values(i, prop::OFFSET.id).map_or(Vec2::ZERO, Vec2::read_lanes);
        let (world, world_x64, world_y64) = match node_path {
            Some(path) => {
                let p = self.values(i, prop::TRAVEL.id).map_or([1.0, 1.0], |v| [v[0], v[1]]);
                let s = path.start.edges();
                let e = path.end_local.translated(self.parent_target_origin(i)).translated(own_offset).edges();
                let ed: [f32; 4] = core::array::from_fn(|k| s[k] + (e[k] - s[k]) * p[k % 2]);
                let r = Rect::from_edges(ed[0], ed[1], ed[2], ed[3]);
                (r, f64::from(r.x), f64::from(r.y))
            }
            None => {
                let local = self.values(i, prop::FRAME.id).map_or_else(|| n.display_frame(), Rect::read_lanes);
                let mut wx64 = parent_origin_x64 + f64::from(local.x);
                let mut wy64 = parent_origin_y64 + f64::from(local.y);
                if n.ride_trailing() && parent != NONE {
                    let p = &self.nodes[parent as usize];
                    wx64 += f64::from(p.world.w) - f64::from(p.frame.w);
                }
                if n.has_ride_vertical() && parent != NONE {
                    let p = &self.nodes[parent as usize];
                    let rv = f64::from(self.node_ride_vertical(i));
                    wy64 = f64::from(local.y) + ((parent_origin_y64 + f64::from(p.world.h) * rv) - f64::from(p.frame.h) * rv);
                }
                (Rect::new(wx64 as f32, wy64 as f32, local.w, local.h), wx64, wy64)
            }
        };
        let p = self.values(i, prop::PRESENCE.id).map_or(1.0, |v| v[0]);
        let p_fx = self.presence_opacity_value(i, p);
        let s = self.sample_presence_fx(i, p, p_fx, reduced);
        let own_opacity = self.values(i, prop::OPACITY.id).map_or(n.opacity, |v| v[0]);
        let own_scale = self.values(i, prop::SCALE.id).map_or(1.0, |v| v[0]);
        let own_rotation = self.values(i, prop::ROTATION.id).map_or(0.0, |v| v[0]);
        let rotation = match node_path {
            Some(Path { start_rotation: Some(sr), .. }) => {
                let p = self.values(i, prop::TRAVEL.id).map_or([1.0, 1.0], |v| [v[0], v[1]]);
                travel::blend_rotation(sr, own_rotation, 0.5 * (p[0] + p[1]))
            }
            _ => own_rotation,
        };
        let own_blur = self.values(i, prop::BLUR.id).map_or(0.0, |v| v[0]);
        let (base_radius, base_fill) = self.node_visual(i);
        let radius = self.values(i, prop::RADIUS.id).map_or(base_radius, Corners::read_lanes);
        let fill = self.values(i, prop::FILL.id).map_or(base_fill, Color::read_lanes);
        let own_mask = self.values(i, prop::MASK.id).map_or(Sides::ZERO, Sides::read_lanes);

        let applied_own = if node_path.is_some() { Vec2::ZERO } else { own_offset };
        let shown_x64 = world_x64 + f64::from(applied_own.x) + f64::from(s[2] + s[4] * world.w);
        let shown_y64 = world_y64 + f64::from(applied_own.y) + f64::from(s[3] + s[5] * world.h);
        let shown = Rect::new(shown_x64 as f32, shown_y64 as f32, world.w, world.h);
        let sc = (own_scale * s[1]).max(0.0);
        let mut blur = (own_blur + s[6]).max(0.0);
        if blur < 1.0 / 64.0 {
            blur = 0.0;
        }
        let mut mask = Mask { inset: own_mask, feather: Sides::ZERO };
        if let Some(rv) = self.node_reveal(i) {
            let hidden = s[7].clamp(0.0, 1.0);
            if hidden > 0.0 {
                let (side, len) = match rv.edge {
                    crate::Edge::Leading => (0, shown.w),
                    crate::Edge::Top => (1, shown.h),
                    crate::Edge::Trailing => (2, shown.w),
                    crate::Edge::Bottom => (3, shown.h),
                };
                // The content is hidden behind `edge`: the opposite side's inset grows.
                let opposite = (side + 2) % 4;
                mask.inset.0[opposite] += hidden * len;
                // The ramp fades in with the wipe instead of popping (min(1, travel / feather)).
                mask.feather.0[opposite] = rv.feather * (hidden * len / rv.feather.max(1e-3)).min(1.0);
            }
        }
        let node_anchor = self.node_anchor(i);
        let anchor = Vec2::new(shown.x + node_anchor.x * shown.w, shown.y + node_anchor.y * shown.h);
        let mut fl = 0u32;
        let mut own_bits = 0u32;
        let mut mask_bits = n.track_mask;
        while mask_bits != 0 {
            let k = mask_bits.trailing_zeros() as u16;
            mask_bits &= mask_bits - 1;
            let prop_id = PropId(k);
            if self.node_track(i, prop_id).is_some_and(|t| self.store.is_active(t)) {
                own_bits |= Intent::for_prop(prop_id);
            }
        }
        if self.presence_opacity_track(i).is_some_and(|t| self.store.is_active(t)) {
            own_bits |= Intent::for_prop(prop::PRESENCE_OPACITY.id);
        }
        if node_path.is_some() {
            own_bits |= Intent::POSITION | Intent::SIZE;
        }
        if own_bits != 0 || (own_dirty && !parent_dirty) {
            fl |= flags::ANIMATED;
        }
        if parent_dirty {
            fl |= flags::ANCESTOR_ANIMATED;
            let pb = self.nodes[parent as usize].last.parent_intent_bits();
            fl |= pb << 16;
        }
        fl |= own_bits << 8;
        if !mask.is_none() {
            fl |= flags::CLIPPED;
        }
        if blur > 0.0 {
            fl |= flags::FILTERED;
        }
        let in_flow = !self.presence_exiting(i) || !self.node_transition(i).pop_layout;
        let out = Presented {
            node: n.id,
            parent: (need_snap && parent != NONE).then(|| self.nodes[parent as usize].id),
            rect: if need_snap { snap_rect(shown, scale) } else { shown },
            opacity: (own_opacity * s[0]).clamp(0.0, 1.0),
            transform: Transform { translate: Vec2::ZERO, scale: Vec2::new(sc, sc), rotate: rotation },
            anchor,
            blur,
            radius,
            fill,
            mask,
            phase: self.presence_public(i),
            in_flow,
            flags: fl,
            draw: s[8].clamp(0.0, 1.0),
        };
        // Where it is is where it rests while nothing that places it is in flight. A node riding
        // its parent's trailing edge also moves with the parent's width.
        let still = !self.nodes[i].ride_trailing()
            && !self.nodes[i].has_ride_vertical()
            && (parent == NONE
                || (self.rests[parent as usize].rest_x.to_bits() == self.rests[parent as usize].origin_x.to_bits()
                    && self.rests[parent as usize].rest_y.to_bits() == self.rests[parent as usize].origin_y.to_bits()))
            && [prop::TRAVEL.id, prop::FRAME.id, prop::PRESENCE.id, prop::OFFSET.id]
                .iter()
                .all(|&p| self.node_track(i, p).is_none_or(|t| self.store.is_settled(t)));
        let (rest, rest_x64, rest_y64) = if still { (shown, shown_x64, shown_y64) } else { self.rest_of(i, reduced) };
        let n = &mut self.nodes[i];
        // `(n.origin, n.world.w, n.world.h)` equals unquantized `shown` and backs `Scene::exact_rect`.
        n.world = world;
        n.origin = Vec2::new(shown.x, shown.y);
        self.rests[i] = Rest {
            origin_x: shown_x64,
            origin_y: shown_y64,
            rest_x: rest_x64,
            rest_y: rest_y64,
            w: rest.w,
            h: rest.h,
            moving: rest != shown,
        };
        (out, (base_radius, base_fill), node_anchor)
    }
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;
