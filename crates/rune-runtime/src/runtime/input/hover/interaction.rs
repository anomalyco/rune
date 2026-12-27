//! Retargets the hover, press and press-scale tracks from the current pointer state.
use super::hold::{FlipKind, anim_acts_at_target, retain_active_track, track_active_id};
use super::*;

/// Restores cleared `HoverHold` scratch buffers on return or unwind without `catch_unwind`.
struct InteractionScratchGuard<'a> {
    rt: &'a mut RuntimeCore,
    candidates: Vec<u32>,
    shared: Vec<Rc<str>>,
    reuse_candidates: bool,
}

impl Drop for InteractionScratchGuard<'_> {
    fn drop(&mut self) {
        self.shared.clear();
        self.rt.pointer.hover_hold.shared_hovered = std::mem::take(&mut self.shared);
        if self.reuse_candidates {
            self.candidates.clear();
            self.rt.pointer.hover_hold.candidates = std::mem::take(&mut self.candidates);
        }
    }
}

impl RuntimeCore {
    /// Retargets node `i`'s press paint, scale, and offset tracks (`P_PRESS`, `P_PRESS_SCALE`,
    /// `P_PRESS_OX`, `P_PRESS_OY`) for pressed state `down`, registering its `NodeId` in
    /// `active_tracks` while any target is non-rest. Guarding `scene.animate` on a changed target
    /// keeps repeated calls across `land_carried_interaction` and `finish_paint_frame` idempotent.
    #[doc(hidden)] pub fn apply_node_press_tracks(
        &mut self,
        i: usize,
        down: bool,
        active_tracks: &mut Vec<NodeId>,
    ) -> bool {
        let n = self.tree.node(i);
        let tracks_press = n.vis.tracks_press();
        let press_scale = n.press_scale_opt(self.node_target(i));
        let press_offset = n.handlers.get().and_then(|h| h.press_offset);
        let snap_reduced = self.reduced_motion && n.press_snap_reduced();
        let id = n.id;
        let has_stale_scale = press_scale.is_none()
            && (self.scene.store().has(id, P_PRESS_SCALE)
                || self.scene.store().has(id, P_PRESS_SCALE_Y));
        if (!tracks_press && press_scale.is_none() && !has_stale_scale && press_offset.is_none())
            || self.subtree_exiting(i)
        {
            return false;
        }
        let press_motion = n.vis.cold.get().and_then(|c| c.press_motion.as_deref()).copied();
        // A touch press cancelled by a scroll pan drops its visual pressed state immediately
        // instead of playing a release spring while the list scrolls.
        if !down && self.is_cancelled_touch_press(n.path.as_str()) {
            let mut changed = snap_track_to_rest(&mut self.scene, id, P_PRESS, 0.0);
            if press_scale.is_some() {
                changed |= snap_track_to_rest(&mut self.scene, id, P_PRESS_SCALE, 1.0);
                changed |= snap_track_to_rest(&mut self.scene, id, P_PRESS_SCALE_Y, 1.0);
            }
            if press_offset.is_some() {
                changed |= snap_track_to_rest(&mut self.scene, id, P_PRESS_OX, 0.0);
                changed |= snap_track_to_rest(&mut self.scene, id, P_PRESS_OY, 0.0);
            }
            return changed;
        }
        let pick_anim = |m: Option<(Anim, Anim)>, active: bool, up: rune_motion::Spring| match m {
            Some((d, u)) => if active { d } else { u },
            None => if active { crate::tok::motion::INSTANT.into() } else { up.into() },
        };
        let mut changed = false;

        let pressed = down && tracks_press;
        let press_want = pressed as u8 as f32;
        if pressed {
            track_active_id(active_tracks, id);
        }
        if self.scene.store().target(id, P_PRESS).unwrap_or(0.0) != press_want {
            changed = true;
            if self.scene_ready_from_rest_at(i, id, P_PRESS, 0.0, press_want) {
                self.scene_animate_at(i,
                    id,
                    P_PRESS,
                    press_want,
                    pick_anim(press_motion, pressed, crate::tok::motion::SNAPPY),
                );
            }
        }
        if let Some([sx, sy]) = press_scale {
            let active = down && (!self.reduced_motion || snap_reduced);
            let non_uniform = sx != sy;
            let want_x = if active { sx } else { 1.0 };
            let want_y = if active && non_uniform { sy } else { 1.0 };
            let anim = pick_anim(press_motion, active, crate::tok::motion::POP);
            // Switching a held node from non-uniform to uniform clears `P_PRESS_SCALE_Y`
            // immediately so it returns cleanly to the zero-layer crisp uniform fast path.
            if active && !non_uniform && self.scene.store().has(id, P_PRESS_SCALE_Y) {
                self.scene_set_at(i, id, P_PRESS_SCALE_Y, 1.0);
                self.scene.store_mut().remove(id, P_PRESS_SCALE_Y);
                changed = true;
            }
            let y_active = non_uniform
                || self.scene.store().is_animating(id, P_PRESS_SCALE_Y)
                || self.scene.store().target(id, P_PRESS_SCALE_Y).unwrap_or(1.0) != 1.0
                || self.scene_get_at(i, id, P_PRESS_SCALE_Y).unwrap_or(1.0) != 1.0;
            if want_x != 1.0 || (y_active && want_y != 1.0) {
                track_active_id(active_tracks, id);
            }
            if self.scene.store().target(id, P_PRESS_SCALE).unwrap_or(1.0) != want_x {
                changed = true;
                if snap_reduced {
                    self.scene_set_at(i, id, P_PRESS_SCALE, want_x);
                } else if self.scene_ready_from_rest_at(i, id, P_PRESS_SCALE, 1.0, want_x) {
                    self.scene_animate_at(i, id, P_PRESS_SCALE, want_x, anim);
                }
            }
            if y_active && self.scene.store().target(id, P_PRESS_SCALE_Y).unwrap_or(1.0) != want_y {
                changed = true;
                if snap_reduced {
                    self.scene_set_at(i, id, P_PRESS_SCALE_Y, want_y);
                } else if self.scene_ready_from_rest_at(i, id, P_PRESS_SCALE_Y, 1.0, want_y) {
                    self.scene_animate_at(i, id, P_PRESS_SCALE_Y, want_y, anim);
                }
            }
        } else if has_stale_scale {
            for prop in [P_PRESS_SCALE, P_PRESS_SCALE_Y] {
                if self.scene.store().has(id, prop) {
                    self.scene_set_at(i, id, prop, 1.0);
                    self.scene.store_mut().remove(id, prop);
                    changed = true;
                }
            }
        }
        if let Some(off) = press_offset {
            let active = down && !self.reduced_motion;
            let want = if active { off } else { [0.0; 2] };
            if want != [0.0; 2] {
                track_active_id(active_tracks, id);
            }
            let anim = pick_anim(press_motion, active, crate::tok::motion::POP);
            for (prop, target) in [(P_PRESS_OX, want[0]), (P_PRESS_OY, want[1])] {
                if self.scene.store().target(id, prop).unwrap_or(0.0) != target {
                    changed = true;
                    if self.scene_ready_from_rest_at(i, id, prop, 0.0, target) {
                        self.scene_animate_at(i, id, prop, target, anim);
                    }
                }
            }
        }
        changed
    }

    fn is_cancelled_touch_press(&self, path: &str) -> bool {
        self.pointer.press_held().is_some_and(|h| {
            h.touch && h.hit == capture::Hit::Cancelled && h.path == path
        })
    }

    #[doc(hidden)] pub fn press_group_above(&self, i: usize) -> Option<usize> {
        std::iter::successors(self.tree.node(i).parent(), |&p| self.tree.node(p).parent())
            .find(|&p| self.tree.node(p).is_press_group())
    }

    fn press_down_node(&self, i: usize, captured: Option<&str>) -> bool {
        if !self.allowed(i) || (self.tree.has_disabled && self.node_disabled(i)) {
            return false;
        }
        let target = if self.tree.node(i).is_group_press()
            && let Some(g) = self.press_group_above(i)
        {
            if !self.allowed(g) || (self.tree.has_disabled && self.node_disabled(g)) {
                return false;
            }
            g
        } else {
            i
        };
        let n = self.tree.node(target);
        if self.kbd.armed_space.node() == Some(n.id) {
            return true;
        }
        let capture_inside = if self.pointer.pressing() {
            self.pointer.press_visual_active()
                && !self.pointer.press_held().is_some_and(|h| h.modified_press.is_some())
        } else if self.pointer.secondary_held() {
            !self.pointer.left() && self.pointer.pos.is_some_and(|(x, y)| self.node_contains(target, x, y))
        } else {
            false
        };
        let tinted = !self.pointer.left() && self.pointer.tint_path() == Some(n.path.as_str()) && self.pointer.pos.is_some_and(|(x, y)| self.node_contains(target, x, y));
        (captured == Some(n.path.as_str()) && capture_inside) || tinted
    }

    /// Whether `update_interaction` would retarget any hover, press or press-scale track from
    /// the current pointer state.
    #[doc(hidden)] pub fn interaction_changes(&mut self) -> bool {
        self.interaction_changes_with_top(None)
    }

    /// [`Self::interaction_changes`] reusing `HoverHold`'s scratch buffers and an optional
    /// precomputed `pos_top()` result for the current pointer position.
    #[doc(hidden)] pub fn interaction_changes_with_top(
        &mut self,
        known_top: Option<Option<usize>>,
    ) -> bool {
        if !self.tree.built_matches() || !self.tree.has_hover_or_press_visuals {
            return false;
        }
        let top = known_top.unwrap_or_else(|| self.pos_top());
        if let Some(prev) = self.pointer.last_interaction
            && top.is_some()
            && prev.top_pos() == top
            && !self.pointer.hover_hold.held()
            && !self.pointer.secondary_held()
            && self.pointer.tint_path().is_none()
            && prev == self.interaction_stamp_with_top(Some(top))
        {
            if !self.pointer.hover_hold.flips_ready {
                self.pointer.hover_hold.candidates.clear();
            }
            return false;
        }
        if self.tree.fresh_node_lists(self.commit.commit_gen()).is_none() {
            let _ = self.node_lists();
        }
        // Preserve pending precomputed `candidates` when `refresh_hover_for_build` has already
        // armed `flips_ready` for the upcoming `update_interaction` pass.
        let reuse_candidates = !self.pointer.hover_hold.flips_ready;
        let candidates = if reuse_candidates {
            std::mem::take(&mut self.pointer.hover_hold.candidates)
        } else {
            Vec::new()
        };
        let shared = std::mem::take(&mut self.pointer.hover_hold.shared_hovered);
        let mut guard = InteractionScratchGuard {
            rt: self,
            candidates,
            shared,
            reuse_candidates,
        };
        guard.rt.fill_candidates(top, None, &mut guard.candidates);
        guard
            .rt
            .fill_shared_hovered(top, &guard.candidates, &mut guard.shared);
        let changed = guard
            .rt
            .interaction_changes_in(top, &guard.candidates, &guard.shared);
        drop(guard);
        changed
    }

    fn interaction_changes_in(
        &self,
        top: Option<usize>,
        candidates: &[u32],
        shared: &[Rc<str>],
    ) -> bool {
        let (captured, hover_cap) = (self.pointer.captured_path(), self.hover_captured_path());
        let alone = self.hovered_alone_in(top, candidates);
        for &idx in candidates {
            let i = idx as usize;
            let n = self.tree.node(i);
            let (press_scale, press_offset) =
                (n.press_scale_opt(self.node_target(i)), n.handlers.get().and_then(|h| h.press_offset));
            if self.tree.has_group_motion
                && n.vis.cold.get().is_some_and(|c| c.group_motion.is_some())
                && self.member_flip(i, top, hover_cap, alone, shared).is_some_and(|f| f.changed)
            {
                return true;
            }
            if (self.tree.has_hover_scale || self.tree.has_group_scale)
                && self.scale_flips_changed(i, top, hover_cap, alone, shared)
            {
                return true;
            }
            if !n.vis.tracks_hover_paint()
                && !n.vis_flags.hover_group()
                && !n.vis.tracks_press()
                && press_scale.is_none()
                && press_offset.is_none()
            {
                continue;
            }
            if self.subtree_exiting(i) {
                continue;
            }
            if self.hover_flip(i, top, hover_cap, alone, shared).is_some_and(|f| f.changed) {
                return true;
            }
            let id = n.id;
            if press_scale.is_none()
                && (self.scene.store().target(id, P_PRESS_SCALE).unwrap_or(1.0) != 1.0
                    || self.scene.store().target(id, P_PRESS_SCALE_Y).unwrap_or(1.0) != 1.0
                    || self.scene_get_at(i, id, P_PRESS_SCALE).unwrap_or(1.0) != 1.0
                    || self.scene_get_at(i, id, P_PRESS_SCALE_Y).unwrap_or(1.0) != 1.0)
            {
                return true;
            }
            if !n.vis.tracks_press() && press_scale.is_none() && press_offset.is_none() {
                continue;
            }
            let down = self.press_down_node(i, captured);
            if n.vis.tracks_press()
                && self.scene.store().target(id, P_PRESS).unwrap_or(0.0) != down as u8 as f32
            {
                return true;
            }
            if let Some([sx, sy]) = press_scale {
                let active = down && (!self.reduced_motion || n.press_snap_reduced());
                let non_uniform = sx != sy;
                let want_x = if active { sx } else { 1.0 };
                if self.scene.store().target(id, P_PRESS_SCALE).unwrap_or(1.0) != want_x {
                    return true;
                }
                if active && !non_uniform && self.scene.store().has(id, P_PRESS_SCALE_Y) {
                    return true;
                }
                let y_active = non_uniform
                    || self.scene.store().is_animating(id, P_PRESS_SCALE_Y)
                    || self.scene.store().target(id, P_PRESS_SCALE_Y).unwrap_or(1.0) != 1.0
                    || self.scene_get_at(i, id, P_PRESS_SCALE_Y).unwrap_or(1.0) != 1.0;
                if y_active {
                    let want_y = if active && non_uniform { sy } else { 1.0 };
                    if self.scene.store().target(id, P_PRESS_SCALE_Y).unwrap_or(1.0) != want_y {
                        return true;
                    }
                }
            }
            if let Some(off) = press_offset {
                let want = if down && !self.reduced_motion { off } else { [0.0; 2] };
                if self.scene.store().target(id, P_PRESS_OX).unwrap_or(0.0) != want[0]
                    || self.scene.store().target(id, P_PRESS_OY).unwrap_or(0.0) != want[1]
                {
                    return true;
                }
            }
        }
        false
    }

    /// Retargets the hover, press and press-scale tracks. `held` is the hold `refresh_hover`
    /// just decided; without it (a commit's pass) this decides it.
    #[doc(hidden)] pub fn update_interaction(&mut self, held: Option<bool>) -> bool {
        self.pointer.hover_hold.carried.clear();
        let from_build = held.is_some();
        let was_held = self.pointer.hover_hold.held();
        let flips_ready = std::mem::replace(&mut self.pointer.hover_hold.flips_ready, false);
        if !self.tree.built_matches() {
            self.pointer.hover_hold.flips.clear();
            return false;
        }
        let mut changed = false;
        #[cfg(any(test, feature = "test-helpers"))]
        { self.pointer.hover_hold.interaction_passes += 1; }
        let mut flips = std::mem::take(&mut self.pointer.hover_hold.flips);
        let mut candidates = std::mem::take(&mut self.pointer.hover_hold.candidates);
        let mut top_cached: Option<Option<usize>> = None;
        let next_alone = if flips_ready {
            self.pointer.hover_hold.pending_alone
        } else if self.tree.has_hover_or_press_visuals {
            if self.tree.fresh_node_lists(self.commit.commit_gen()).is_none() {
                let _ = self.node_lists();
            }
            let top = self.pos_top();
            top_cached = Some(top);
            self.fill_candidates(top, None, &mut candidates);
            let mut shared = std::mem::take(&mut self.pointer.hover_hold.shared_hovered);
            let alone = self.collect_flips(top, &candidates, &mut flips, &mut shared);
            shared.clear();
            self.pointer.hover_hold.shared_hovered = shared;
            alone
        } else { candidates.clear(); flips.clear(); None };
        let mut active_tracks = std::mem::take(&mut self.pointer.hover_hold.active_tracks);
        if self.tree.has_hover_or_press_visuals {
            for &idx in &candidates {
                let i = idx as usize;
                let n = self.tree.node(i);
                let has_press_visual = n.vis.tracks_press()
                    || n.has_press_scale()
                    || n.handlers.get().is_some_and(|h| h.press_offset.is_some());
                if !has_press_visual || self.subtree_exiting(i) {
                    continue;
                }
                let down = self.press_down_node(i, self.pointer.captured_path());
                changed |= self.apply_node_press_tracks(i, down, &mut active_tracks);
            }
        }
        let held = held.unwrap_or_else(|| {
            if !self.pointer.hovers() || !self.pointer.hover_may_hold() || !self.layout_moving() { return false; }
            let top = top_cached.unwrap_or_else(|| self.pos_top());
            self.pointer.hover_hold.active_tracks = std::mem::take(&mut active_tracks);
            let mut within = std::mem::take(&mut self.pointer.hover_hold.within);
            let tracked = self.within_tracked();
            if tracked { self.within_next(top, &mut within); }
            let captured = self.hover_captured_path();
            let hovered = self.pointer.hovers().then_some(self.pointer.pos).flatten().filter(|_| self.pointer.hover_may_hold()).and_then(|(x, y)| self.hover_target(top, x, y)).filter(|&i| self.capture_allows_hovered(i, captured));
            let held = self.decide_hold(hovered, tracked.then_some(&within), Some(&flips), top);
            self.pointer.hover_hold.within = within;
            active_tracks = std::mem::take(&mut self.pointer.hover_hold.active_tracks);
            held
        });
        let mut unseen: Option<Vec<bool>> = None;
        for f in flips.drain(..) {
            if !f.changed {
                let target = f.on as u8 as f32;
                if f.on { track_active_id(&mut active_tracks, f.id); }
                let store = self.scene.store();
                if anim_acts_at_target(f.anim)
                    || store.is_animating(f.id, P_HOVER)
                    || store.target(f.id, P_HOVER).unwrap_or(0.0) != target
                {
                    if !self.scene.store().has(f.id, P_HOVER) {
                        self.scene_set_at(f.i, f.id, P_HOVER, 0.0);
                    }
                    self.scene_animate_at(f.i, f.id, P_HOVER, target, f.anim);
                }
                continue;
            }
            if held && !f.now && (f.on || !self.hand_carries(f.i)) { continue; }
            if f.on { track_active_id(&mut active_tracks, f.id); }
            let (prop, rest) = (f.kind.prop(), f.kind.rest());
            if self.scene_ready_from_rest_at(f.i, f.id, prop, rest, f.target) {
                if f.kind == FlipKind::Hover && unseen.get_or_insert_with(|| self.drew_nothing()).get(f.i).copied().unwrap_or(false) {
                    self.scene_set_at(f.i, f.id, prop, f.target);
                } else {
                    self.scene_animate_at(f.i, f.id, prop, f.target, f.anim);
                }
            }
            changed = true;
        }
        active_tracks.retain(|&id| self.tree.slot_of_id(id).is_some_and(|i| {
            let ex = self.subtree_exiting(i);
            { let geom = self.tree.geom(&self.commit.layout); let n = self.tree.node(i); retain_active_track(&mut self.scene, n, geom.target_of(n, geom.origin(i)), ex, id, &mut changed) }
        }));
        self.pointer.hover_hold.active_alone = if held {
            self.pointer.hover_hold.active_alone.filter(|&id| {
                self.tree.slot_of_id(id).is_some_and(|i| self.tree.node(i).vis.cold.get().is_some_and(|c| c.hover_alone) && !self.subtree_exiting(i) && self.allowed(i) && (next_alone == Some(id) || !self.hand_carries(i)))
            })
        } else if !self.pointer.hovers() { None } else { next_alone };
        self.pointer.hover_hold.active_tracks = active_tracks;
        self.pointer.hover_hold.flips = flips;
        self.pointer.hover_hold.candidates = candidates;
        self.pointer.hover_hold.set_held(held);
        // When pre-paint `update_interaction(None)` ends an expired scroll hold, keep
        // `hover_dirty` set so `finish_paint_frame` still runs `refresh_hover_for_build`
        // to emit hovered / hover_within / link transitions.
        self.pointer.hover_dirty = !from_build && was_held && !held;
        self.pointer.last_interaction = Some(self.interaction_stamp_with_top(top_cached));
        changed
    }

    /// Snaps every in-flight or delayed hover-family track (`P_HOVER`, `P_GROUP_LIT`,
    /// `P_HOVER_SCALE`, `P_GROUP_SCALE`) directly to its target value, returning `true` when any
    /// track was snapped.
    #[doc(hidden)]
    pub fn settle_hover_tracks(&mut self) -> bool {
        if self.scene.store().active_len() == 0 {
            return false;
        }
        let mut pending: Vec<(NodeId, Prop<f32>, f32)> = Vec::new();
        {
            let store = self.scene.store();
            for (id, pid) in store.active() {
                let prop = if pid == P_HOVER.id {
                    P_HOVER
                } else if pid == P_GROUP_LIT.id {
                    P_GROUP_LIT
                } else if pid == P_HOVER_SCALE.id {
                    P_HOVER_SCALE
                } else if pid == P_GROUP_SCALE.id {
                    P_GROUP_SCALE
                } else {
                    continue;
                };
                if let Some(target) = store.target(id, prop) {
                    pending.push((id, prop, target));
                }
            }
        }
        if pending.is_empty() {
            return false;
        }
        for (id, prop, target) in pending {
            scene_access::snap_mounted(&mut self.scene, id, prop, target);
        }
        true
    }
}

/// Snaps track `prop` of node `id` back to `rest` immediately when it is away from rest.
fn snap_track_to_rest(scene: &mut Scene, id: NodeId, prop: Prop<f32>, rest: f32) -> bool {
    if !scene.store().has(id, prop)
        || (scene.store().target(id, prop) == Some(rest) && scene_access::get_custom(scene, id, prop) == Some(rest))
    {
        return false;
    }
    scene_access::set_mounted(scene, id, prop, rest);
    true
}
