//! Hover and press track flips: which tracks the pointer and keyboard would retarget, and whether
//! moving layout holds them.
use super::hold::{Flip, FlipKind, Within, anim_acts_at_target};
use super::*;

impl RuntimeCore {
    /// Populates `out` with visible hover/press nodes (from `NodeLists::hover_or_press_nodes`
    /// when fresh, otherwise `paint.seen`) plus active/special node indices in ascending tree
    /// order, so offscreen nodes with active tracks or capture/focus paths are never skipped.
    #[doc(hidden)] pub fn fill_candidates(&self, top: Option<usize>, extra: Option<usize>, out: &mut Vec<u32>) {
        out.clear();
        let n_nodes = self.tree.slot_cap();
        if n_nodes == 0 { return; }
        let pointer_in_vp = self.pointer.pos.is_none_or(|(x, y)| self.in_viewport(x, y));
        let paint_seen = self.paint.seen();
        let fresh_lists = self.tree.fresh_node_lists(self.commit.commit_gen());
        if paint_seen.len() != n_nodes || !pointer_in_vp {
            if let Some(lists) = fresh_lists {
                out.extend(lists.hover_or_press_nodes.iter().map(|&i| i as u32));
            } else {
                out.extend(self.tree.walk_nodes().map(|(i, _)| i as u32));
            }
            return;
        }
        if let Some(lists) = fresh_lists {
            for &i in &lists.hover_or_press_nodes {
                if i < n_nodes && paint_seen[i] {
                    out.push(i as u32);
                }
            }
        } else {
            for i in paint_seen.iter_ones() {
                out.push(i as u32);
            }
        }
        let sorted_len = out.len();
        let mut add_chain = |mut cur: Option<usize>| {
            while let Some(k) = cur {
                if k < n_nodes && !paint_seen[k] { out.push(k as u32); }
                cur = self.tree.get_node(k).and_then(|n| n.parent());
            }
        };
        add_chain(top);
        if extra != top { add_chain(extra); }
        let ptr_paths = [self.pointer.hovered.as_deref(), self.pointer.hover_hit.as_deref(), self.pointer.captured_path(), self.pointer.press.path(), self.pointer.tint_path(), self.pointer.link_hover.as_deref().map(|l| l.path.as_str()), self.pointer.text_hover.active.as_deref().map(|t| t.path.as_str())];
        for p in ptr_paths.into_iter().flatten() { add_chain(self.tree.index_of_path(p)); }
        for p in &self.pointer.hover_within { add_chain(self.tree.index_of_path(p)); }
        if self.kbd.focus.keyboard() && let Some(p) = self.kbd.focus.path() {
            add_chain(self.tree.index_of_path(p));
        }
        if let Some(id) = self.kbd.armed_space.node() {
            add_chain(self.tree.slot_of_id(id));
        }
        for &id in &self.pointer.hover_hold.active_tracks {
            add_chain(self.tree.slot_of_id(id));
        }
        if self.scene.store().active_len() > 0 {
            for (id, p) in self.scene.store().active() {
                if p == prop::PRESENCE.id || p == prop::PRESENCE_OPACITY.id { add_chain(self.tree.slot_of_id(id)); }
            }
        }
        if self.tree.has_group_motion || self.tree.has_hover_share || self.tree.has_group_scale {
            if let Some(lists) = fresh_lists {
                for &i in &lists.hover_group_members {
                    if i < n_nodes && !paint_seen[i] && self.include_offscreen_group_candidate(i, paint_seen) {
                        add_chain(Some(i));
                    }
                }
            } else {
                for (i, _) in self.tree.walk_nodes() {
                    if !paint_seen[i] && self.include_offscreen_group_candidate(i, paint_seen) { add_chain(Some(i)); }
                }
            }
        }
        if out.len() > sorted_len {
            rune_core::sort::sort_u32(out);
            out.dedup();
        }
    }

    #[doc(hidden)] pub fn collect_flips(&self, top: Option<usize>, candidates: &[u32], flips: &mut Vec<Flip>, shared: &mut Vec<Rc<str>>) -> Option<NodeId> {
        flips.clear();
        if !self.tree.has_hover_or_press_visuals { return None; }
        let captured = self.hover_captured_path();
        let alone = self.hovered_alone_in(top, candidates);
        self.fill_shared_hovered(top, candidates, shared);
        for &idx in candidates {
            let i = idx as usize;
            let n = self.tree.node(i);
            if self.tree.has_group_motion && n.vis.cold.get().is_some_and(|c| c.group_motion.is_some()) && let Some(f) = self.member_flip(i, top, captured, alone, shared) && f.changed {
                flips.push(f);
            }
            if self.tree.has_hover_scale || self.tree.has_group_scale { self.push_scale_flips(i, top, captured, alone, shared, flips); }
            if !(n.vis.tracks_hover_paint() || n.vis_flags.hover_group()) || self.subtree_exiting(i) { continue; }
            if let Some(f) = self.hover_flip(i, top, captured, alone, shared)
                && (f.changed
                    || (n.hover_motion(&self.tree.tables).is_some()
                        && (f.on
                            || anim_acts_at_target(f.anim)
                            || self.scene.store().is_animating(n.id, P_HOVER))))
            {
                flips.push(f);
            }
        }
        alone.map(|i| self.tree.node(i).id)
    }

    /// Whether moving layout holds hover this pass, decided once before any of its three states
    /// change: the pointer may hold, and layout carries an element whose `hovered`,
    /// `hover_within` or hover track would change. `flips` are the track changes when known.
    #[doc(hidden)] pub fn decide_hold(&mut self, hovered: Option<usize>, within: Option<&Within>, flips: Option<&[Flip]>, top: Option<usize>) -> bool {
        if !self.pointer.hovers() || !self.pointer.hover_may_hold() || !self.layout_moving() { return false; }
        let carried = |this: &Self, i: usize| this.layout_carries(i);
        let was = |this: &Self, p: &str| this.hover_live(p).is_some_and(|i| carried(this, i));
        if hovered.map(|i| self.tree.node(i).path.as_str()) != self.pointer.hovered.as_deref()
            && (hovered.is_some_and(|i| carried(self, i)) || self.pointer.hovered.as_deref().is_some_and(|p| was(self, p)))
        {
            return true;
        }
        if let Some(w) = within
            && (w.entering.iter().any(|&i| carried(self, i)) || self.pointer.hover_within.iter().any(|p| !w.inside.iter().any(|&j| self.tree.node(j).path == *p) && was(self, p)))
        {
            return true;
        }
        match flips {
            Some(flips) => flips.iter().any(|f| f.changed && !f.now && carried(self, f.i)),
            None => {
                if !self.tree.has_hover_or_press_visuals { return false; }
                let (mut candidates, mut shared) = (std::mem::take(&mut self.pointer.hover_hold.candidates), std::mem::take(&mut self.pointer.hover_hold.shared_hovered));
                self.fill_candidates(top, hovered, &mut candidates);
                self.fill_shared_hovered(top, &candidates, &mut shared);
                let (captured, alone) = (self.hover_captured_path(), self.hovered_alone_in(top, &candidates));
                let res = candidates.iter().map(|&idx| idx as usize)
                    .flat_map(|i| [self.hover_flip(i, top, captured, alone, &shared), self.member_flip(i, top, captured, alone, &shared), self.hover_scale_flip(i, top, captured, alone, &shared), self.group_scale_flip(i, top, captured, alone, &shared)])
                    .flatten()
                    .any(|f| f.changed && !f.now && carried(self, f.i));
                shared.clear();
                self.pointer.hover_hold.shared_hovered = shared;
                self.pointer.hover_hold.candidates = candidates;
                res
            }
        }
    }

    #[doc(hidden)] pub fn pointer_hovers(&self, i: usize, top: Option<usize>) -> bool {
        if !self.pointer.hovers() { return false; }
        let Some((x, y)) = self.pointer.pos else { return false };
        match top {
            Some(t) if self.node_holds(i, t) => true,
            Some(t) => self.node_holds(t, i) && self.node_contains(i, x, y),
            None => self.node_contains(i, x, y),
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn hovered_alone(&self) -> Option<usize> {
        let top = self.pos_top();
        let mut candidates = Vec::new();
        self.fill_candidates(top, None, &mut candidates);
        self.hovered_alone_in(top, &candidates)
    }

    #[doc(hidden)] pub fn keyboard_within(&self, i: usize) -> bool {
        self.kbd.focus.keyboard() && self.focus_within(i)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn shared_hovered(&self) -> Vec<Rc<str>> {
        let top = self.pos_top();
        let (mut candidates, mut shared) = (Vec::new(), Vec::new());
        self.fill_candidates(top, None, &mut candidates);
        self.fill_shared_hovered(top, &candidates, &mut shared);
        shared
    }

    #[doc(hidden)] pub fn hover_flip(&self, i: usize, top: Option<usize>, captured: Option<&str>, alone: Option<usize>, shared: &[Rc<str>]) -> Option<Flip> {
        let n = self.tree.node(i);
        if !(n.vis.tracks_hover_paint() || n.vis_flags.hover_group()) || self.subtree_exiting(i) { return None; }
        let (vc, pointer_inside) = (n.vis.cold.get(), self.pointer_hovers(i, top));
        let shared_on = !shared.is_empty() && vc.and_then(|c| c.hover_share.as_ref()).is_some_and(|k| shared.contains(k));
        let inside = pointer_inside
            || shared_on
            || (n.vis_flags.hover_group() && !vc.is_some_and(|c| c.hover_pointer_only) && self.keyboard_within(i));
        let held = self.pointer.hovers() && captured == Some(n.path.as_str()) && if self.pointer.pressing() { self.pointer.press_inside() } else { inside };
        let allowed = self.allowed(i) && !(self.tree.has_disabled && self.node_disabled(i));
        let shadowed = alone.is_some_and(|a| a != i && holds(&n.path, &self.tree.node(a).path));
        let prev = self.scene.store().target(n.id, P_HOVER).unwrap_or(0.0);
        // `shared` is already capture-authorized by `fill_shared_hovered`; keep already-lit
        // descendants of an ancestor capture on while `pointer_hovers` stays true.
        let on = allowed && (inside || held) && !shadowed
            && captured.is_none_or(|p| {
                holds(&n.path, p) || shared_on || (prev > 0.0 && pointer_inside && holds(p, &n.path))
            });
        let anim = match n.hover_motion(&self.tree.tables) {
            Some((enter, exit)) => if on { enter } else { exit },
            None if on => Anim::INSTANT,
            None => rune_motion::Curve::tween(0.1, rune_motion::Easing::EASE_OUT).into(),
        };
        Some(Flip { i, id: n.id, on, target: on as u8 as f32, anim, changed: prev != on as u8 as f32, now: !on && !allowed, kind: FlipKind::Hover })
    }

    #[doc(hidden)] pub fn group_above(&self, i: usize) -> Option<usize> {
        std::iter::successors(self.tree.node(i).parent(), |&p| self.tree.node(p).parent()).find(|&p| {
            let g = self.tree.node(p);
            g.vis.tracks_hover_paint() || g.vis_flags.hover_group()
        })
    }

    #[doc(hidden)] pub fn member_flip(&self, i: usize, top: Option<usize>, captured: Option<&str>, alone: Option<usize>, shared: &[Rc<str>]) -> Option<Flip> {
        let n = self.tree.node(i);
        let (enter, exit) = n.vis.cold.get().and_then(|c| c.group_motion.as_deref()).copied()?;
        if self.subtree_exiting(i) { return None; }
        let allowed = self.allowed(i) && !(self.tree.has_disabled && self.node_disabled(i));
        let lit = self.group_above(i).and_then(|g| self.hover_flip(g, top, captured, alone, shared)).is_some_and(|f| f.on);
        let on = allowed && (lit || group_focused(self.kbd.focus.keyboard(), self.kbd.focus.path(), n));
        let changed = self.scene.store().target(n.id, P_GROUP_LIT).unwrap_or(0.0) != on as u8 as f32;
        Some(Flip { i, id: n.id, on, target: on as u8 as f32, anim: if on { enter } else { exit }, changed, now: !on && !allowed, kind: FlipKind::GroupLit })
    }
}
