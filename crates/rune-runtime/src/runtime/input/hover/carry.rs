//! Carries pre-commit hover flips and press state across a tree-mutating commit so surviving and
//! newly mounted elements start their hover and press visuals on the input frame instead of
//! waiting for `finish_paint_frame`.
use super::hold::{FlipKind, hover_scale_anim, retain_active_track, track_active_id};
use super::*;

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct CarriedFlip {
    #[doc(hidden)] pub id: NodeId,
    #[doc(hidden)] pub on: bool,
    #[doc(hidden)] pub target: f32,
    #[doc(hidden)] pub anim: Anim,
    #[doc(hidden)] pub kind: FlipKind,
    #[doc(hidden)] pub snap_unseen: bool,
}

#[derive(Default)]
#[doc(hidden)] pub struct CarriedInteraction {
    #[doc(hidden)] pub flips: Vec<CarriedFlip>,
    #[doc(hidden)] pub ready: bool,
    /// Pre-commit `node_contains` snapshot for the secondary-held node (`(id, inside)`).
    #[doc(hidden)] pub secondary_check: Option<(NodeId, bool)>,
    /// Pre-commit `node_contains` snapshot for the tinted node (`(id, inside)`).
    #[doc(hidden)] pub tint_check: Option<(NodeId, bool)>,
}

impl CarriedInteraction {
    #[inline]
    #[doc(hidden)] pub fn clear(&mut self) {
        self.flips.clear();
        self.ready = false;
        self.secondary_check = None;
        self.tint_check = None;
    }
}

impl RuntimeCore {
    /// Snapshots exact pre-commit `node_contains` results for secondary-held and tinted press
    /// targets while `self.tree.built_matches()` is true. Primary presses need no geometry
    /// snapshot because `press_down_node` depends only on `captured_path`, `press_inside`,
    /// `modified_press`, and `allowed`.
    fn snapshot_carried_press_contains(&mut self) {
        let pos = (!self.pointer.left()).then_some(self.pointer.pos).flatten();
        let secondary_check = pos.filter(|_| self.pointer.secondary_held()).and_then(|(x, y)| {
            let i = self.pointer.captured_path().and_then(|p| self.tree.index_of_path(p))?;
            Some((self.tree.node(i).id, self.node_contains(i, x, y)))
        });
        let tint_check = pos.and_then(|(x, y)| {
            let i = self.pointer.tint_path().and_then(|p| self.tree.index_of_path(p))?;
            Some((self.tree.node(i).id, self.node_contains(i, x, y)))
        });
        self.pointer.hover_hold.carried.secondary_check = secondary_check;
        self.pointer.hover_hold.carried.tint_check = tint_check;
    }

    /// Snapshots pending hover track flips and secondary/tint hit containment against the last
    /// built tree before a commit mutates `self.tree.nodes`. If the commit adds or removes
    /// elements (`!self.tree.built_matches()`), [`Self::land_carried_interaction`] applies
    /// surviving hover flips and press tracks before motion steps and paint samples the frame.
    #[doc(hidden)] pub fn carry_interaction(&mut self) {
        if !self.tree.built_matches() {
            return;
        }
        self.snapshot_carried_press_contains();
        if self.pointer.hover_hold.carried.ready
            || !self.tree.has_hover_or_press_visuals
            || !self.needs_frame_interaction()
        {
            return;
        }
        let top = self.pos_top();
        let mut candidates = std::mem::take(&mut self.pointer.hover_hold.candidates);
        self.fill_candidates(top, None, &mut candidates);
        let mut flips = std::mem::take(&mut self.pointer.hover_hold.flips);
        let mut shared = std::mem::take(&mut self.pointer.hover_hold.shared_hovered);
        self.collect_flips(top, &candidates, &mut flips, &mut shared);
        shared.clear();
        self.pointer.hover_hold.shared_hovered = shared;
        self.pointer.hover_hold.candidates = candidates;

        if !flips.iter().any(|f| f.changed) {
            flips.clear();
            self.pointer.hover_hold.flips = flips;
            return;
        }
        let held = if !self.pointer.hovers() || !self.pointer.hover_may_hold() || !self.layout_moving() {
            false
        } else {
            let mut within = std::mem::take(&mut self.pointer.hover_hold.within);
            let tracked = self.within_tracked();
            if tracked {
                self.within_next(top, &mut within);
            }
            let captured = self.hover_captured_path();
            let hovered = self.pointer.hovers()
                .then_some(self.pointer.pos)
                .flatten()
                .filter(|_| self.pointer.hover_may_hold())
                .and_then(|(x, y)| self.hover_target(top, x, y))
                .filter(|&i| self.capture_allows_hovered(i, captured));
            let h = self.decide_hold(hovered, tracked.then_some(&within), Some(&flips), top);
            self.pointer.hover_hold.within = within;
            h
        };

        let mut unseen: Option<Vec<bool>> = None;
        let mut carried = std::mem::take(&mut self.pointer.hover_hold.carried.flips);
        carried.clear();
        for f in flips.drain(..) {
            if !f.changed {
                continue;
            }
            if held && !f.now && (f.on || !self.hand_carries(f.i)) {
                continue;
            }
            let snap_unseen = f.kind == FlipKind::Hover
                && unseen
                    .get_or_insert_with(|| self.drew_nothing())
                    .get(f.i)
                    .copied()
                    .unwrap_or(false);
            carried.push(CarriedFlip {
                id: f.id,
                on: f.on,
                target: f.target,
                anim: f.anim,
                kind: f.kind,
                snap_unseen,
            });
        }
        self.pointer.hover_hold.flips = flips;
        let ready = !carried.is_empty();
        self.pointer.hover_hold.carried.flips = carried;
        self.pointer.hover_hold.carried.ready = ready;
    }

    /// Applies hover flips and press track updates carried across a tree-mutating commit before
    /// motion steps and paint samples the frame.
    #[inline]
    #[doc(hidden)] pub fn land_carried_interaction(&mut self) {
        if self.tree.built_matches() {
            if self.pointer.hover_hold.carried.ready
                || !self.pointer.hover_hold.carried.flips.is_empty()
                || self.pointer.hover_hold.carried.secondary_check.is_some()
                || self.pointer.hover_hold.carried.tint_check.is_some()
            {
                self.pointer.hover_hold.carried.clear();
            }
            return;
        }
        self.land_carried_interaction_cold();
    }

    #[cold]
    #[inline(never)]
    fn land_carried_interaction_cold(&mut self) {
        if self.pointer.hover_hold.carried.ready {
            self.pointer.hover_hold.carried.ready = false;
            let mut carried = std::mem::take(&mut self.pointer.hover_hold.carried.flips);
            let mut active_tracks = std::mem::take(&mut self.pointer.hover_hold.active_tracks);
            let pointer_away = !self.pointer.hovers() && !self.kbd.focus.keyboard();
            for f in carried.drain(..) {
                let Some(i) = self.tree.slot_of_id(f.id) else {
                    continue;
                };
                if self.subtree_exiting(i) || (f.on && pointer_away) {
                    continue;
                }
                let n = self.tree.node(i);
                let (target, anim) = match f.kind {
                    FlipKind::Hover => {
                        if f.on
                            && (!self.allowed(i)
                                || !(n.vis.tracks_hover_paint() || n.vis_flags.hover_group()))
                        {
                            continue;
                        }
                        let anim = match n.hover_motion(&self.tree.tables) {
                            Some((enter, exit)) => if f.on { enter } else { exit },
                            None if f.on => Anim::INSTANT,
                            None => rune_motion::Curve::tween(0.1, rune_motion::Easing::EASE_OUT).into(),
                        };
                        (f.on as u8 as f32, anim)
                    }
                    FlipKind::GroupLit => {
                        let gm = n.vis.cold.get().and_then(|c| c.group_motion.as_deref()).copied();
                        let lit_ok = self.group_above(i).is_some()
                            || group_focused(self.kbd.focus.keyboard(), self.kbd.focus.path(), n);
                        if f.on && (!self.allowed(i) || gm.is_none() || !lit_ok) {
                            continue;
                        }
                        let anim = match gm {
                            Some((enter, exit)) => if f.on { enter } else { exit },
                            None => f.anim,
                        };
                        (f.on as u8 as f32, anim)
                    }
                    FlipKind::HoverScale => {
                        let scale = n.vis.cold.get().and_then(|c| c.hover_scale);
                        if f.on && (!self.hover_scale_enabled(i) || self.reduced_motion || scale.is_none()) {
                            continue;
                        }
                        let target = if f.on { scale.unwrap_or(f.target) } else { 1.0 };
                        let anim = hover_scale_anim(n.hover_motion(&self.tree.tables), f.on);
                        (target, anim)
                    }
                    FlipKind::GroupScale => {
                        let vc = n.vis.cold.get();
                        let scale = vc.and_then(|c| c.group_scale);
                        let group_idx = self.group_above(i);
                        let lit_ok = group_idx.is_some()
                            || group_focused(self.kbd.focus.keyboard(), self.kbd.focus.path(), n);
                        if f.on
                            && (!self.hover_scale_enabled(i)
                                || self.reduced_motion
                                || scale.is_none()
                                || !lit_ok)
                        {
                            continue;
                        }
                        let target = if f.on { scale.unwrap_or(f.target) } else { 1.0 };
                        let curves = vc
                            .and_then(|c| c.group_motion.as_deref())
                            .copied()
                            .or_else(|| group_idx.and_then(|g| self.tree.node(g).hover_motion(&self.tree.tables)))
                            .or_else(|| n.hover_motion(&self.tree.tables));
                        let anim = hover_scale_anim(curves, f.on);
                        (target, anim)
                    }
                };
                if f.on {
                    track_active_id(&mut active_tracks, f.id);
                }
                let (prop, rest) = (f.kind.prop(), f.kind.rest());
                if paint_tracks::ready_from_rest(&mut self.scene, f.id, prop, rest, target) {
                    if f.snap_unseen {
                        self.scene_set_at(i, f.id, prop, target);
                    } else {
                        self.scene_animate_at(i, f.id, prop, target, anim);
                    }
                }
            }
            self.pointer.hover_hold.active_tracks = active_tracks;
            self.pointer.hover_hold.carried.flips = carried;
        }
        self.seed_mounted_group_motion();
        self.land_carried_press();
    }

    fn carried_press_contains(&self, i: usize, snap: Option<(NodeId, bool)>) -> bool {
        let id = self.tree.node(i).id;
        if let Some((snap_id, inside)) = snap && snap_id == id {
            return inside;
        }
        self.pointer.pos.is_some_and(|(x, y)| contains(self.target_box_in_window(i), x, y))
    }

    fn carried_press_down(&self, i: usize) -> bool {
        if self.subtree_exiting(i)
            || !self.allowed(i)
            || (self.tree.has_disabled && self.node_disabled(i))
        {
            return false;
        }
        let target = if self.tree.node(i).is_group_press()
            && let Some(g) = self.press_group_above(i)
        {
            if self.subtree_exiting(g)
                || !self.allowed(g)
                || (self.tree.has_disabled && self.node_disabled(g))
            {
                return false;
            }
            g
        } else {
            i
        };
        let n = self.tree.node(target);
        let path = n.path.as_str();
        let captured = self.pointer.captured_path() == Some(path);
        let capture_inside = if !captured {
            false
        } else if self.pointer.pressing() {
            self.pointer.press_visual_active()
                && !self.pointer.press_held().is_some_and(|h| h.modified_press.is_some())
        } else if self.pointer.secondary_held() {
            !self.pointer.left()
                && self.carried_press_contains(target, self.pointer.hover_hold.carried.secondary_check)
        } else {
            false
        };
        let tinted = !self.pointer.left()
            && self.pointer.tint_path() == Some(path)
            && self.carried_press_contains(target, self.pointer.hover_hold.carried.tint_check);
        capture_inside || tinted
    }

    /// Retargets press tracks (`P_PRESS`, `P_PRESS_SCALE`, `P_PRESS_OX`, `P_PRESS_OY`) across a
    /// tree-mutating commit in `O(1 + |active_tracks|)` before `step_motion` advances `self.t`
    /// and paint samples the frame.
    fn land_carried_press(&mut self) {
        if !self.tree.has_hover_or_press_visuals && self.pointer.active_tracks_empty() {
            return;
        }
        let mut active_tracks = std::mem::take(&mut self.pointer.hover_hold.active_tracks);
        let prev_len = active_tracks.len();
        for k in 0..prev_len {
            let id = active_tracks[k];
            let Some(i) = self.tree.slot_of_id(id) else {
                continue;
            };
            if self.subtree_exiting(i) {
                continue;
            }
            let down = self.carried_press_down(i);
            self.apply_node_press_tracks(i, down, &mut active_tracks);
        }
        let captured_idx = self.pointer.captured_path().and_then(|p| self.tree.index_of_path(p));
        let tint_idx = self.pointer.tint_path().and_then(|p| self.tree.index_of_path(p));
        let targets = [captured_idx, tint_idx.filter(|&t| Some(t) != captured_idx)];
        for i in targets.into_iter().flatten() {
            let id = self.tree.node(i).id;
            if active_tracks[..prev_len].contains(&id) || self.subtree_exiting(i) {
                continue;
            }
            let down = self.carried_press_down(i);
            self.apply_node_press_tracks(i, down, &mut active_tracks);
            if self.tree.node(i).is_press_group() {
                let i_present = self.tree.is_present(i);
                let mut next = crate::runtime::input::next_preorder_descendant(&self.tree, i, i_present, i);
                while let Some(j) = next {
                    next = crate::runtime::input::next_preorder_descendant(&self.tree, i, i_present, j);
                    let cid = self.tree.node(j).id;
                    let is_member = self.tree.node(j).is_group_press();
                    if is_member && !active_tracks[..prev_len].contains(&cid) && !self.subtree_exiting(j) {
                        let cdown = self.carried_press_down(j);
                        self.apply_node_press_tracks(j, cdown, &mut active_tracks);
                    }
                }
            }
        }
        let mut changed = false;
        active_tracks.retain(|&id| {
            self.tree.slot_of_id(id).is_some_and(|i| {
                let ex = self.subtree_exiting(i);
                { let geom = self.tree.geom(&self.commit.layout); let n = self.tree.node(i); retain_active_track(&mut self.scene, n, geom.target_of(n, geom.origin(i)), ex, id, &mut changed) }
            })
        });
        let _ = changed;
        self.pointer.hover_hold.active_tracks = active_tracks;
    }

    /// Seeds `P_GROUP_LIT` before motion steps and paint for newly mounted `El::group_motion`
    /// elements whose enclosing hover group is already lit (or just lit by carried interaction)
    /// or whose `group_focus` target holds keyboard focus, so `group_motion(Anim::INSTANT, _)`
    /// reveals on the mount frame instead of painting unlit for one frame.
    fn seed_mounted_group_motion(&mut self) {
        if !self.tree.has_group_motion
            || self.tree.has_hover_alone
            || (self.pointer.active_tracks_empty() && !self.kbd.focus.keyboard())
        {
            return;
        }
        let pointer_away = !self.pointer.hovers() && !self.kbd.focus.keyboard();
        let mut active_tracks = std::mem::take(&mut self.pointer.hover_hold.active_tracks);
        if self.tree.fresh_node_lists(self.commit.commit_gen()).is_some() {
            let lists = self.node_lists();
            for &i in &lists.hover_group_members {
                self.seed_mounted_group_motion_node(i, pointer_away, &mut active_tracks);
            }
        } else {
            for i in 0..self.tree.slot_cap() {
                if self.tree.is_alive(i) {
                    self.seed_mounted_group_motion_node(i, pointer_away, &mut active_tracks);
                }
            }
        }
        self.pointer.hover_hold.active_tracks = active_tracks;
    }

    fn seed_mounted_group_motion_node(
        &mut self,
        i: usize,
        pointer_away: bool,
        active_tracks: &mut Vec<NodeId>,
    ) {
        let Some((enter, _)) = self
            .tree
            .node(i)
            .vis
            .cold
            .get()
            .and_then(|c| c.group_motion.as_deref())
            .copied()
        else {
            return;
        };
        let id = self.tree.node(i).id;
        if self.scene.store().has(id, P_GROUP_LIT)
            || self.subtree_exiting(i)
            || !self.allowed(i)
        {
            return;
        }
        let focused = group_focused(
            self.kbd.focus.keyboard(),
            self.kbd.focus.path(),
            self.tree.node(i),
        );
        let lit = !pointer_away
            && self.group_above(i).is_some_and(|g| {
                self.scene
                    .store()
                    .target(self.tree.node(g).id, P_HOVER)
                    .unwrap_or(0.0)
                    > 0.0
            });
        if !(focused || lit) {
            return;
        }
        track_active_id(active_tracks, id);
        if paint_tracks::ready_from_rest(&mut self.scene, id, P_GROUP_LIT, 0.0, 1.0) {
            self.scene_animate_at(i, id, P_GROUP_LIT, 1.0, enter);
        }
    }
}
