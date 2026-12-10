//! Hover and press state: which elements the pointer is over, `on_hover_change` and its
//! delays, and the hover and press tracks hover styles and press scales animate.
use super::*;

mod hold;
pub(in crate::runtime) use hold::HoverHold;
use hold::{Flip, FlipKind, Within, retain_active_track, scroll_carries, track_active_id};

/// `inner` is `outer` or inside it.
pub(in crate::runtime) fn holds(outer: &str, inner: &str) -> bool {
    inner == outer || inner.len() > outer.len() && inner.starts_with(outer) && inner.as_bytes()[outer.len()] == b'/'
}

impl capture::PointerState {
    #[inline]
    pub(in crate::runtime) fn active_tracks_empty(&self) -> bool { self.hover_hold.active_tracks.is_empty() }

    /// Hover may wait on moving layout: the pointer is in the window, holds no press, and
    /// hasn't moved since the motion started.
    #[inline]
    pub(super) fn hover_may_hold(&self) -> bool {
        self.pos.is_some() && !self.press.is_held() && !self.long_press.has_active_drag() && !self.hover_hold.released()
    }

    /// The pointer moved or pressed, or a hand scrolled: hover follows the pointer through the
    /// layout moving now, until it settles.
    #[inline]
    pub(super) fn release_hover_hold(&mut self, layout_moving: impl FnOnce() -> bool) {
        let before = self.hover_hold.hold;
        let moving = !self.hover_hold.released() && layout_moving();
        self.hover_hold.release(moving);
        if self.hover_hold.hold != before { self.hover_dirty = true; }
    }

    /// Removes a pruned node from hover tracking; returns true if its leave must still be queued.
    pub(super) fn prune_hover(&mut self, n: &Node) -> bool {
        let inside = self.hover_within.iter().position(|p| *p == n.path).map(|at| self.hover_within.remove(at)).is_some();
        if inside { self.hover_dirty = true; }
        let shown = self.hover_delays.forget(&n.path);
        let heard = if n.handlers.hover_delay == [0.0; 2] { inside } else { shown };
        let Some(f) = n.handlers.on_hover_change.clone().filter(|_| heard) else { return false };
        self.push_hover_gone(n.path.to_string(), f);
        true
    }

    /// Removes a pruned node from link-hover tracking; returns the hovered link if a leave must
    /// still be queued.
    pub(super) fn prune_link_hover(&mut self, n: &Node) -> Option<capture::HoveredLink> {
        self.link_hover.take_if(|h| h.node_id == n.id).map(|h| *h)
    }
}

impl RuntimeCore {
    /// Hover under the pointer at (x, y): what's hovered and what it's inside. Returns whether
    /// moving layout holds hover this pass, for the `update_interaction` that follows.
    pub(in crate::runtime) fn refresh_hover(&mut self, x: f32, y: f32) -> bool {
        self.refresh_hover_inner(x, y, false)
    }

    /// [`Self::refresh_hover`] called from `paint/build.rs`, precomputing `flips` and
    /// `candidates` once so `decide_hold` and `update_interaction` share one scan.
    pub(in crate::runtime) fn refresh_hover_for_build(&mut self, x: f32, y: f32) -> bool {
        self.refresh_hover_inner(x, y, true)
    }

    /// Whether the held primary press gates hover: false for pure `El::press_on_down` triggers
    /// (such as non-modal menubar triggers) whose press already fired on down and carry no drag,
    /// drag-out, pending in-app payload drag, or text-selection drag.
    #[inline]
    fn press_retains_hover_capture(&self) -> bool {
        self.pointer.press.held().is_some_and(|h| {
            !(h.pressed_on_down
                && h.drag_handler.is_none()
                && h.drag_out.is_none()
                && !self.pointer.app_drag.is_pending()
                && !self.edit.selectable.phase.dragging())
        })
    }

    /// Primary press or active `on_long_press_drag` path that retains `hover_within`.
    #[inline]
    fn within_captured_path(&self) -> Option<&str> {
        if self.press_retains_hover_capture() { self.pointer.press.path() } else { self.pointer.long_press.active_drag_path() }
    }

    /// Captured path that gates hover (exempts pure `El::press_on_down` triggers).
    #[inline]
    pub(in crate::runtime) fn hover_captured_path(&self) -> Option<&str> {
        self.within_captured_path().or_else(|| self.pointer.secondary().path())
    }

    /// Whether node `i` may enter or remain in `hover_hit` / `hover_within` / `hover_alone`
    /// while `captured` holds the pointer.
    #[inline]
    fn capture_allows_within(&self, i: usize, captured: Option<&str>, already: bool) -> bool {
        already || captured.is_none_or(|cap| holds(&self.tree.nodes[i].path, cap))
    }

    /// Whether node `i` may become the primary `hovered` target while `captured` holds the pointer.
    #[inline]
    fn capture_allows_hovered(&self, i: usize, captured: Option<&str>) -> bool {
        let Some(cap) = captured else { return true };
        let path = self.tree.nodes[i].path.as_str();
        path == cap || self.pointer.hovered.as_deref() == Some(path)
    }

    /// Whether link `k` of node `path` may show hover state or fire `on_link_hover` under capture.
    #[inline]
    pub(in crate::runtime) fn capture_allows_link(&self, path: &str, k: usize) -> bool {
        let Some(cap) = self.hover_captured_path() else { return true };
        cap == path || self.pointer.link_hover.as_deref().is_some_and(|cur| cur.path == path && cur.link_index == k)
    }

    fn refresh_hover_inner(&mut self, x: f32, y: f32, for_build: bool) -> bool {
        self.pointer.hover_hold.flips_ready = false;
        if self.pointer.hover_hold.released() && !self.layout_moving() { self.pointer.hover_hold.settled(); }
        let touch = self.pointer.is_touch_input();
        let captured = self.hover_captured_path();
        let top = (!self.pointer.left()).then(|| self.top_hover_hit(x, y)).flatten();
        let hover_top = (!touch).then_some(top).flatten()
            .filter(|&i| self.capture_allows_within(i, captured, self.pointer.hover_hit.as_deref() == Some(self.tree.nodes[i].path.as_str())));
        let hovered = (!touch && !self.pointer.left()).then(|| self.hover_target(top, x, y)).flatten()
            .filter(|&i| self.capture_allows_hovered(i, captured));
        // What `within_next` and `decide_hold` read under the pointer's own position.
        let tracked = self.within_tracked();
        let pos_top = if self.pointer.pos == Some((x, y)) { top }
            else if tracked || self.pointer.hover_may_hold() { self.pos_top() }
            else { None };
        let within_top = (!touch).then_some(pos_top).flatten();
        let mut within = std::mem::take(&mut self.pointer.hover_hold.within);
        if tracked { self.within_next(within_top, &mut within); }
        if self.tree.has_group_motion || self.tree.has_hover_share || self.tree.has_group_scale {
            let _ = self.node_lists();
        }
        let held = if for_build {
            let (mut candidates, mut flips, mut shared) = (
                std::mem::take(&mut self.pointer.hover_hold.candidates),
                std::mem::take(&mut self.pointer.hover_hold.flips),
                std::mem::take(&mut self.pointer.hover_hold.shared_hovered),
            );
            let pending_alone = if self.tree.has_hover_or_press_visuals { self.fill_candidates(pos_top, hovered, &mut candidates); self.collect_flips(pos_top, &candidates, &mut flips, &mut shared) }
            else { candidates.clear(); flips.clear(); None };
            shared.clear();
            self.pointer.hover_hold.shared_hovered = shared;
            let h = self.decide_hold(hovered, tracked.then_some(&within), Some(&flips), pos_top);
            (self.pointer.hover_hold.candidates, self.pointer.hover_hold.flips, self.pointer.hover_hold.pending_alone, self.pointer.hover_hold.flips_ready) = (candidates, flips, pending_alone, true);
            h
        } else {
            let h = self.decide_hold(hovered, tracked.then_some(&within), None, pos_top);
            if self.tree.has_hover_alone && !h && self.tree.built_matches() {
                let mut candidates = std::mem::take(&mut self.pointer.hover_hold.candidates);
                self.fill_candidates(pos_top, hovered, &mut candidates);
                let next_alone = (!touch).then(|| self.hovered_alone_in(pos_top, &candidates).map(|i| self.tree.nodes[i].id)).flatten();
                self.pointer.hover_hold.candidates = candidates;
                self.pointer.hover_hold.active_alone = next_alone;
            }
            h
        };
        self.pointer.hover_hold.set_held(held);
        if tracked { self.apply_within(&within.inside, held); }
        self.pointer.hover_hold.within = within;
        self.apply_hovered(hovered, held);
        self.apply_hover_hit(hover_top, held);
        self.refresh_link_hover(held);
        self.pointer.hover_dirty = true;
        held
    }

    fn apply_hover_hit(&mut self, mut top: Option<usize>, held: bool) {
        if held { top = self.pointer.hover_hit.as_deref().and_then(|p| self.hover_live(p)); }
        if top.map(|i| self.tree.nodes[i].path.as_str()) == self.pointer.hover_hit.as_deref() { return; }
        self.pointer.hover_hit = top.map(|i| self.tree.nodes[i].path.to_string());
    }

    /// Queue `on_hover_change` for elements the pointer entered or left.
    pub(in crate::runtime) fn refresh_hover_within(&mut self) {
        self.pointer.hover_hold.flips_ready = false;
        if self.pointer.left() || self.pointer.pos.is_none() { self.pointer.hover_hold.active_alone = None; }
        if !self.within_tracked() { return; }
        let touch = self.pointer.is_touch_input();
        let top = (!touch).then(|| self.pos_top()).flatten();
        let had_none = self.pointer.hover_within.is_empty() && self.pointer.hover_delays.is_empty();
        if had_none && top.is_none() { return; }
        let mut within = std::mem::take(&mut self.pointer.hover_hold.within);
        self.within_next(top, &mut within);
        if had_none && within.inside.is_empty() { self.pointer.hover_hold.within = within; return; }
        let captured = self.hover_captured_path();
        let hovered = (!touch && !self.pointer.left()).then_some(self.pointer.pos).flatten().filter(|_| self.pointer.hover_may_hold()).and_then(|(x, y)| self.hover_target(top, x, y)).filter(|&i| self.capture_allows_hovered(i, captured));
        let held = self.decide_hold(hovered, Some(&within), None, top);
        self.pointer.hover_hold.set_held(held);
        self.apply_within(&within.inside, held);
        self.pointer.hover_hold.within = within;
        self.pointer.hover_dirty = true;
    }

    /// The topmost hover hit under the pointer, while it's in the window.
    fn pos_top(&self) -> Option<usize> {
        (!self.pointer.left()).then_some(self.pointer.pos).flatten().and_then(|(x, y)| self.top_hover_hit(x, y))
    }

    fn apply_hovered(&mut self, mut hovered: Option<usize>, held: bool) {
        // What's hovered stays; one that left the tree or turned inert lets go now.
        if held { hovered = self.pointer.hovered.as_deref().and_then(|p| self.hover_live(p)); }
        if hovered.map(|i| self.tree.nodes[i].path.as_str()) == self.pointer.hovered.as_deref() { return; }
        self.pointer.hovered = hovered.map(|i| self.tree.nodes[i].path.to_string());
        self.pointer.hover_dirty = true;
        if let Some(i) = hovered && self.tree.nodes[i].handlers.get().is_some_and(|h| h.on_hover.is_some()) {
            self.frame.queue.push(Action::Hover(self.tree.nodes[i].path.to_string()));
        }
        // A row never takes focus from a text field (a search field above its results).
        let row = hovered.and_then(|i| self.highlight_row(i)).filter(|_| self.focused_input().is_none());
        match row {
            Some(i) if self.kbd.focus.path() != Some(&self.tree.nodes[i].path) || !self.kbd.focus.hovered() =>
                self.frame.queue.push(Action::HoverFocus(Some(self.tree.nodes[i].path.to_string()))),
            None if self.kbd.focus.hovered() => self.frame.queue.push(Action::HoverFocus(None)),
            _ => {}
        }
    }

    /// Whether `hover_within` can change: an element tracks `on_hover_change` or waits on a delay.
    #[inline]
    fn within_tracked(&self) -> bool {
        !self.pointer.hover_within.is_empty()
            || !self.pointer.hover_delays.is_empty()
            || self.tree.has_hover_change
    }

    /// Fills `w` with what `hover_within` would become, once `within_tracked`. `top`: the
    /// topmost hover hit under the pointer (`pos_top`).
    fn within_next(&self, top: Option<usize>, w: &mut Within) {
        w.inside.clear();
        w.entering.clear();
        let captured = self.hover_captured_path();
        let has = |inside: &[usize], path: &str| inside.iter().any(|&j| self.tree.nodes[j].path == path);
        if self.tree.has_hover_change && let Some(top) = top {
            let mut cur = Some(top);
            while let Some(i) = cur {
                let n = &self.tree.nodes[i];
                if n.handlers.get().is_some_and(|h| h.on_hover_change.is_some())
                    && self.allowed(i)
                    && self.tree.node_index.get(&n.id) == Some(&i)
                {
                    w.inside.push(i);
                }
                cur = n.parent();
            }
            if !w.inside.is_empty() {
                w.inside.reverse();
                self.retain_live_hit_nodes(&mut w.inside);
                let mut write = 0;
                for read in 0..w.inside.len() {
                    let i = w.inside[read];
                    let path = self.tree.nodes[i].path.as_str();
                    if has(&w.inside[..write], path) { continue; }
                    let already = self.pointer.hover_within.iter().any(|p| p == path);
                    if !self.capture_allows_within(i, captured, already) { continue; }
                    if !already { w.entering.push(i); }
                    w.inside[write] = i;
                    write += 1;
                }
                w.inside.truncate(write);
            }
        }
        // A held press or active `on_long_press_drag` stays inside what holds it until it
        // releases, unless that element opted into tracking bounds (`El::hover_tracks_bounds`) or
        // is a pure `press_on_down` trigger.
        if !self.pointer.is_touch_input() && let Some(captured) = self.within_captured_path() {
            for path in &self.pointer.hover_within {
                if !has(&w.inside, path) && holds(path, captured)
                    && let Some(i) = self.tree.find_path(path, |i| self.allowed(i) && !self.tree.nodes[i].handlers.hover_tracks_bounds)
                {
                    w.inside.push(i);
                }
            }
        }
    }

    fn apply_within(&mut self, inside: &[usize], held: bool) {
        // Inside what it was, in the same order: nothing enters or leaves.
        if !held && inside.len() == self.pointer.hover_within.len()
            && inside.iter().zip(&self.pointer.hover_within).all(|(&i, p)| self.tree.nodes[i].path == *p)
        {
            self.settle_hover_delays();
            return;
        }
        // Held, the pointer stays inside what it was until that leaves the tree or turns inert.
        let inside: Vec<String> = if held { self.pointer.hover_within.iter().filter(|p| self.hover_live(p).is_some()).cloned().collect() }
            else { inside.iter().map(|&i| self.tree.nodes[i].path.to_string()).collect() };
        // An element on its way out keeps its delays: only a shown hover hears its leave.
        let delayed = |this: &Self, path: &str| this.tree.find_path(path, |_| true).map(|i| this.tree.nodes[i].handlers.hover_delay).filter(|d| *d != [0.0; 2]);
        for path in &self.pointer.hover_within {
            if !inside.contains(path) && delayed(self, path).is_none() { self.frame.queue.push(Action::HoverChange(path.clone(), false)); }
        }
        for path in &inside {
            if !self.pointer.hover_within.contains(path) && delayed(self, path).is_none() { self.frame.queue.push(Action::HoverChange(path.clone(), true)); }
        }
        self.pointer.hover_within = inside;
        self.pointer.hover_dirty = true;
        self.settle_hover_delays();
    }

    /// Populates `out` with visible (`paint.seen`) plus active/special node indices in ascending
    /// tree order, so offscreen nodes with active tracks or capture/focus paths are never skipped.
    fn fill_candidates(&self, top: Option<usize>, extra: Option<usize>, out: &mut Vec<u32>) {
        out.clear();
        let n_nodes = self.tree.nodes.len();
        if n_nodes == 0 { return; }
        let pointer_in_vp = self.pointer.pos.is_none_or(|(x, y)| self.in_viewport(x, y));
        let paint_seen = self.paint.seen();
        if paint_seen.len() != n_nodes || !pointer_in_vp {
            out.extend(0..n_nodes as u32);
            return;
        }
        for (i, &seen) in paint_seen.iter().enumerate() {
            if seen { out.push(i as u32); }
        }
        let sorted_len = out.len();
        let mut add_chain = |mut cur: Option<usize>| {
            while let Some(k) = cur {
                if k < n_nodes && !paint_seen[k] { out.push(k as u32); }
                cur = self.tree.nodes.get(k).and_then(|n| n.parent());
            }
        };
        add_chain(top);
        if extra != top { add_chain(extra); }
        let ptr_paths = [self.pointer.hovered.as_deref(), self.pointer.hover_hit.as_deref(), self.pointer.captured_path(), self.pointer.press.path(), self.pointer.tint_path(), self.pointer.link_hover.as_deref().map(|l| l.path.as_str())];
        for p in ptr_paths.into_iter().flatten() { add_chain(self.tree.index_of_path(p)); }
        for p in &self.pointer.hover_within { add_chain(self.tree.index_of_path(p)); }
        if self.kbd.focus.keyboard() && let Some(p) = self.kbd.focus.path() {
            add_chain(self.tree.index_of_path(p));
        }
        for &id in &self.pointer.hover_hold.active_tracks {
            add_chain(self.tree.node_index.get(&id).copied());
        }
        if self.scene.store().active_len() > 0 {
            for (id, p) in self.scene.store().active() {
                if p == prop::PRESENCE.id || p == prop::PRESENCE_OPACITY.id { add_chain(self.tree.node_index.get(&id).copied()); }
            }
        }
        if self.tree.has_group_motion || self.tree.has_hover_share || self.tree.has_group_scale {
            if let Some(lists) = self.tree.fresh_node_lists(self.commit.commit_gen()) {
                for &i in &lists.hover_group_members {
                    if i < n_nodes && !paint_seen[i] && self.include_offscreen_group_candidate(i, paint_seen) {
                        add_chain(Some(i));
                    }
                }
            } else {
                for i in 0..n_nodes {
                    if !paint_seen[i] && self.include_offscreen_group_candidate(i, paint_seen) { add_chain(Some(i)); }
                }
            }
        }
        if out.len() > sorted_len {
            out.sort_unstable();
            out.dedup();
        }
    }

    fn collect_flips(&self, top: Option<usize>, candidates: &[u32], flips: &mut Vec<Flip>, shared: &mut Vec<Rc<str>>) -> Option<NodeId> {
        flips.clear();
        if !self.tree.has_hover_or_press_visuals { return None; }
        let captured = self.hover_captured_path();
        let alone = self.hovered_alone_in(top, candidates);
        self.fill_shared_hovered(top, candidates, shared);
        for &idx in candidates {
            let i = idx as usize;
            let n = &self.tree.nodes[i];
            if self.tree.has_group_motion && n.vis.cold.get().is_some_and(|c| c.group_motion.is_some()) && let Some(f) = self.member_flip(i, top, captured, alone, shared) && f.changed {
                flips.push(f);
            }
            if self.tree.has_hover_scale || self.tree.has_group_scale { self.push_scale_flips(i, top, captured, alone, shared, flips); }
            if !(n.vis.tracks_hover_paint() || n.vis_flags.hover_group()) || self.subtree_exiting(i) { continue; }
            if let Some(f) = self.hover_flip(i, top, captured, alone, shared)
                && (f.changed || n.hover_motion().is_some())
            {
                flips.push(f);
            }
        }
        alone.map(|i| self.tree.nodes[i].id)
    }

    /// Whether moving layout holds hover this pass, decided once before any of its three states
    /// change: the pointer may hold, and layout carries an element whose `hovered`,
    /// `hover_within` or hover track would change. `flips` are the track changes when known.
    fn decide_hold(&mut self, hovered: Option<usize>, within: Option<&Within>, flips: Option<&[Flip]>, top: Option<usize>) -> bool {
        if self.pointer.is_touch_input() || !self.pointer.hover_may_hold() || !self.layout_moving() { return false; }
        let carried = |this: &Self, i: usize| this.layout_carries(i);
        let was = |this: &Self, p: &str| this.hover_live(p).is_some_and(|i| carried(this, i));
        if hovered.map(|i| self.tree.nodes[i].path.as_str()) != self.pointer.hovered.as_deref()
            && (hovered.is_some_and(|i| carried(self, i)) || self.pointer.hovered.as_deref().is_some_and(|p| was(self, p)))
        {
            return true;
        }
        if let Some(w) = within
            && (w.entering.iter().any(|&i| carried(self, i)) || self.pointer.hover_within.iter().any(|p| !w.inside.iter().any(|&j| self.tree.nodes[j].path == *p) && was(self, p)))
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

    /// Updates `El::on_link_hover` state against the current hovered link and queues
    /// `Action::LinkHover` only on transitions.
    pub(in crate::runtime) fn refresh_link_hover(&mut self, held: bool) {
        if !self.tree.has_link_hover && self.pointer.link_hover.is_none() {
            return;
        }
        let pressing = self.pointer.any_button_down();
        // Touch has no hover: an active finger never starts a link hover and ends any
        // mouse-driven link hover that was open before the touch landed.
        let next = if self.pointer.is_touch_input() || self.pointer.left() {
            None
        } else if held {
            self.pointer.link_hover.as_deref().and_then(|cur| {
                let i = self.hover_live(&cur.path)?;
                if self.node_disabled(i) { return None; }
                let n = &self.tree.nodes[i];
                if n.id != cur.node_id { return None; }
                let cold = n.text_spec()?.cold.get()?;
                let handler = cold.on_link_hover.clone()?;
                let link = cold.links.get(cur.link_index)?;
                (link.id == cur.link_id).then_some((i, cur.link_index, link.id.clone(), handler, None))
            })
        } else {
            self.pointer.pos.and_then(|(x, y)| {
                let path = self.pointer.hovered.as_deref()?;
                let i = self.live_index(path)?;
                if !self.allowed(i) || self.node_disabled(i) { return None; }
                let cold = self.tree.nodes[i].text_spec()?.cold.get()?;
                let handler = cold.on_link_hover.clone()?;
                if cold.links.is_empty() { return None; }
                let k = self.link_at(i, x, y).filter(|&k| self.capture_allows_link(path, k))?;
                let id = self.tree.nodes[i].text_spec()?.cold.links.get(k)?.id.clone();
                Some((i, k, id, handler, Some((x, y))))
            })
        };

        let same = match (&self.pointer.link_hover, &next) {
            (Some(cur), Some((i, k, id, _, _))) => {
                cur.path == self.tree.nodes[*i].path
                    && cur.node_id == self.tree.nodes[*i].id
                    && cur.link_index == *k
                    && cur.link_id == *id
            }
            (None, None) => true,
            _ => false,
        };
        if same {
            if let (Some(cur), Some((_, _, _, handler, _))) = (&mut self.pointer.link_hover, next) {
                cur.handler = handler;
            }
            return;
        }

        let prev = self.pointer.link_hover.take();
        if let Some(old) = prev
            && next.as_ref().is_none_or(|(i, _, _, _, _)| old.path != self.tree.nodes[*i].path)
        {
            self.pointer.push_link_hover_gone(old.path.clone(), old.handler);
            self.frame.queue.push(Action::LinkHover(old.path, None, None, pressing));
        }
        if let Some((i, k, id, handler, at)) = next {
            let (new_path, new_node_id) = (self.tree.nodes[i].path.clone(), self.tree.nodes[i].id);
            let rect = self.link_drawn_rect(i, k, at);
            self.frame.queue.push(Action::LinkHover(new_path.to_string(), Some(id.clone()), rect, pressing));
            self.pointer.link_hover = Some(Box::new(capture::HoveredLink { path: new_path.to_string(), node_id: new_node_id, link_index: k, link_id: id, handler }));
        }
    }

    pub(in crate::runtime) fn hover_pruned(&mut self, n: &Node) {
        if self.pointer.prune_hover(n) {
            let queued = self.frame.queue.len();
            self.frame.queue.push(Action::HoverChange(n.path.to_string(), false));
            self.frame.queue.observe_since(queued);
        }
        if let Some(old) = self.pointer.prune_link_hover(n) {
            let queued = self.frame.queue.len();
            let pressing = self.pointer.any_button_down();
            self.pointer.push_link_hover_gone(old.path.clone(), old.handler);
            self.frame.queue.push(Action::LinkHover(old.path, None, None, pressing));
            self.frame.queue.observe_since(queued);
        }
    }

    /// The pointer moved or pressed, or a hand scrolled: hover follows the pointer through the
    /// layout moving now, until it settles.
    pub(in crate::runtime) fn release_hover_hold(&mut self) {
        let moving = !self.pointer.hover_hold.released() && self.layout_moving();
        self.pointer.release_hover_hold(|| moving);
    }

    /// Whether `k`'s `prop::FRAME` spring moves `child` (or `k` itself, when `child` is `None`).
    fn frame_carries(&self, k: usize, child: Option<usize>) -> bool {
        let store = self.scene.store();
        let n = &self.tree.nodes[k];
        let id = n.id;
        if !store.is_animating(id, prop::FRAME) { return false; }
        let Some(c) = child else { return true };
        let scaled_or_turned = (n.static_scale - 1.0).abs() > 1e-5
            || (n.scale_track() && self.scene.get(id, P_SCALE).is_some_and(|s| (s - 1.0).abs() > 1e-5))
            || (crate::runtime::paint::build::pose::interaction_scale(&self.scene, n) - 1.0).abs() > 1e-5
            || n.vis.has_affine() || presented_rotate_y(&self.scene, n) != 0.0 || self.scene.presented(id).is_some_and(|p| (p.transform.scale.x - 1.0).abs() > 1e-5 || (p.transform.scale.y - 1.0).abs() > 1e-5 || p.transform.rotate != 0.0);
        if scaled_or_turned { return true; }
        let x_lane = if self.tree.nodes[c].vis_flags.ride_trailing() { 2 } else { 0 };
        let ride_y = self.scene.ride_vertical(self.tree.nodes[c].id);
        let y_moves = if ride_y >= 1.0 {
            store.is_lane_animating(id, prop::FRAME, 3)
        } else if ride_y > 0.0 {
            store.is_lane_animating(id, prop::FRAME, 1) || store.is_lane_animating(id, prop::FRAME, 3)
        } else {
            store.is_lane_animating(id, prop::FRAME, 1)
        };
        store.is_lane_animating(id, prop::FRAME, x_lane) || y_moves
    }

    /// Element `i` is carried by moving layout.
    fn layout_carries(&self, i: usize) -> bool {
        let store = self.scene.store();
        let mut at = Some(i);
        let mut child = None;
        while let Some(k) = at {
            let id = self.tree.nodes[k].id;
            if self.frame_carries(k, child) || store.is_animating(id, prop::OFFSET) || store.is_animating(id, prop::TRAVEL)
                || (!self.motion.stacks.is_empty() && self.motion.stacks.get(&id).is_some_and(|s| s.moving))
                || (!self.motion.grows.is_empty() && self.motion.grows.get(&id).is_some_and(|g| g.moving()))
                || (!self.scroll.scrolls.is_empty()
                    && self.scroll.scrolls.get(&id).is_some_and(|s| {
                        scroll_carries(s, self.clock) || self.scroll.wheel_phased_carries(id, self.clock)
                    }))
            {
                return true;
            }
            child = Some(k);
            at = self.tree.nodes[k].parent();
        }
        false
    }

    /// Any layout moving at all: the running stacks, growths, glides, flights and spring tracks.
    pub(super) fn layout_moving(&self) -> bool {
        let layout = [prop::FRAME.id, prop::OFFSET.id, prop::TRAVEL.id];
        !self.motion.flying.is_empty()
            || self.motion.stacks.values().any(|s| s.moving)
            || self.motion.grows.values().any(|g| g.moving())
            || self.scroll.scrolls.values().any(|s| scroll_carries(s, self.clock))
            || self.scroll.wheel_phased_carrying(self.clock)
            || (self.scene.store().active_len() > 0 && self.scene.store().active().any(|(_, p)| layout.contains(&p)))
    }

    /// While moving layout holds hover, the hovered element, as the cursor and tooltips see it.
    pub(crate) fn held_hover(&self) -> Option<Option<usize>> {
        (self.pointer.hover_hold.held() && !self.pointer.captured())
            .then(|| self.pointer.hovered.as_deref().and_then(|p| self.hover_live(p)))
    }

    /// The element at `path`, while it's in the tree, not leaving it, and not inert.
    pub(crate) fn hover_live(&self, path: &str) -> Option<usize> {
        self.tree.find_path(path, |i| !self.subtree_exiting(i) && !self.subtree_unmounted(i)).filter(|&i| self.allowed(i))
    }

    fn pointer_hovers(&self, i: usize, top: Option<usize>) -> bool {
        if self.pointer.left() { return false; }
        let Some((x, y)) = self.pointer.pos else { return false };
        match top {
            Some(t) if self.node_holds(i, t) => true,
            Some(t) => self.node_contains(i, x, y) && self.node_holds(t, i),
            None => self.node_contains(i, x, y),
        }
    }

    #[cfg(test)]
    fn hovered_alone(&self) -> Option<usize> {
        let top = self.pointer.pos.and_then(|(x, y)| self.top_hover_hit(x, y));
        let mut candidates = Vec::new();
        self.fill_candidates(top, None, &mut candidates);
        self.hovered_alone_in(top, &candidates)
    }

    fn keyboard_within(&self, i: usize) -> bool {
        self.kbd.focus.keyboard() && self.focus_within(i)
    }

    #[cfg(test)]
    fn shared_hovered(&self) -> Vec<Rc<str>> {
        let top = self.pointer.pos.and_then(|(x, y)| self.top_hover_hit(x, y));
        let (mut candidates, mut shared) = (Vec::new(), Vec::new());
        self.fill_candidates(top, None, &mut candidates);
        self.fill_shared_hovered(top, &candidates, &mut shared);
        shared
    }

    fn hover_flip(&self, i: usize, top: Option<usize>, captured: Option<&str>, alone: Option<usize>, shared: &[Rc<str>]) -> Option<Flip> {
        let n = &self.tree.nodes[i];
        if !(n.vis.tracks_hover_paint() || n.vis_flags.hover_group()) || self.subtree_exiting(i) { return None; }
        let (vc, pointer_inside) = (n.vis.cold.get(), self.pointer_hovers(i, top));
        let inside = pointer_inside
            || (!shared.is_empty() && vc.and_then(|c| c.hover_share.as_ref()).is_some_and(|k| shared.contains(k)))
            || (n.vis_flags.hover_group() && !vc.is_some_and(|c| c.hover_pointer_only) && self.keyboard_within(i));
        let held = captured == Some(n.path.as_str()) && if self.pointer.pressing() { self.pointer.press_inside() } else { inside };
        let allowed = self.allowed(i);
        let shadowed = alone.is_some_and(|a| a != i && holds(&n.path, &self.tree.nodes[a].path));
        let prev = self.scene.store().target(n.id, P_HOVER).unwrap_or(0.0);
        // Keep an already-lit element on while pointer_hovers stays true; capture still gates new entries and shared/keyboard hover.
        let on = allowed && (inside || held) && !shadowed
            && (captured.is_none_or(|p| holds(&n.path, p)) || (prev > 0.0 && pointer_inside));
        let anim = match n.hover_motion() {
            Some((enter, exit)) => if on { enter } else { exit },
            None if on => Anim::INSTANT,
            None => rune_motion::Curve::tween(0.1, rune_motion::Easing::EASE_OUT).into(),
        };
        Some(Flip { i, id: n.id, on, target: on as u8 as f32, anim, changed: prev != on as u8 as f32, now: !on && !allowed, kind: FlipKind::Hover })
    }

    fn group_above(&self, i: usize) -> Option<usize> {
        std::iter::successors(self.tree.nodes[i].parent(), |&p| self.tree.nodes[p].parent()).find(|&p| {
            let g = &self.tree.nodes[p];
            g.vis.tracks_hover_paint() || g.vis_flags.hover_group()
        })
    }

    fn member_flip(&self, i: usize, top: Option<usize>, captured: Option<&str>, alone: Option<usize>, shared: &[Rc<str>]) -> Option<Flip> {
        let n = &self.tree.nodes[i];
        let (enter, exit) = n.vis.cold.get().and_then(|c| c.group_motion.as_deref()).copied()?;
        if self.subtree_exiting(i) { return None; }
        let allowed = self.allowed(i);
        let lit = self.group_above(i).and_then(|g| self.hover_flip(g, top, captured, alone, shared)).is_some_and(|f| f.on);
        let on = allowed && (lit || group_focused(self.kbd.focus.keyboard(), self.kbd.focus.path(), n));
        let changed = self.scene.store().target(n.id, P_GROUP_LIT).unwrap_or(0.0) != on as u8 as f32;
        Some(Flip { i, id: n.id, on, target: on as u8 as f32, anim: if on { enter } else { exit }, changed, now: !on && !allowed, kind: FlipKind::GroupLit })
    }

    fn press_down_node(&self, i: usize, captured: Option<&str>) -> bool {
        let n = &self.tree.nodes[i];
        let capture_inside = if self.pointer.pressing() {
            self.pointer.press_inside()
        } else if self.pointer.secondary_held() {
            !self.pointer.left() && self.pointer.pos.is_some_and(|(x, y)| self.node_contains(i, x, y))
        } else {
            false
        };
        let tinted = !self.pointer.left() && self.pointer.tint_path() == Some(n.path.as_str()) && self.pointer.pos.is_some_and(|(x, y)| self.node_contains(i, x, y));
        self.allowed(i) && ((captured == Some(n.path.as_str()) && capture_inside) || tinted)
    }

    /// Whether `update_interaction` would retarget any hover, press or press-scale track from
    /// the current pointer state.
    pub(in crate::runtime) fn interaction_changes(&self) -> bool {
        if !self.tree.built_matches() || !self.tree.has_hover_or_press_visuals {
            return false;
        }
        let top = self.pos_top();
        let mut candidates = Vec::new();
        self.fill_candidates(top, None, &mut candidates);
        let (captured, hover_cap) = (self.pointer.captured_path(), self.hover_captured_path());
        let alone = self.hovered_alone_in(top, &candidates);
        let mut shared = Vec::new();
        self.fill_shared_hovered(top, &candidates, &mut shared);
        for &idx in &candidates {
            let i = idx as usize;
            let n = &self.tree.nodes[i];
            let (press_scale, press_offset) = n.handlers.get().map_or((None, None), |h| (h.press_scale, h.press_offset));
            if self.tree.has_group_motion && n.vis.cold.get().is_some_and(|c| c.group_motion.is_some()) && self.member_flip(i, top, hover_cap, alone, &shared).is_some_and(|f| f.changed) { return true; }
            if (self.tree.has_hover_scale || self.tree.has_group_scale) && self.scale_flips_changed(i, top, hover_cap, alone, &shared) { return true; }
            if !n.vis.tracks_hover_paint() && !n.vis_flags.hover_group() && !n.vis.tracks_press() && press_scale.is_none() && press_offset.is_none() { continue; }
            if self.subtree_exiting(i) { continue; }
            if self.hover_flip(i, top, hover_cap, alone, &shared).is_some_and(|f| f.changed) { return true; }
            if !n.vis.tracks_press() && press_scale.is_none() && press_offset.is_none() { continue; }
            let down = self.press_down_node(i, captured);
            let id = n.id;
            if n.vis.tracks_press() && self.scene.store().target(id, P_PRESS).unwrap_or(0.0) != down as u8 as f32 {
                return true;
            }
            if let Some(k) = press_scale {
                let want = if down && !self.reduced_motion { k } else { 1.0 };
                if self.scene.store().target(id, P_PRESS_SCALE).unwrap_or(1.0) != want { return true; }
            }
            if let Some(off) = press_offset {
                let want = if down && !self.reduced_motion { off } else { [0.0; 2] };
                if self.scene.store().target(id, P_PRESS_OX).unwrap_or(0.0) != want[0] || self.scene.store().target(id, P_PRESS_OY).unwrap_or(0.0) != want[1] { return true; }
            }
        }
        false
    }

    /// Retargets the hover, press and press-scale tracks. `held` is the hold `refresh_hover`
    /// just decided; without it (a commit's pass) this decides it.
    pub(in crate::runtime) fn update_interaction(&mut self, held: Option<bool>) -> bool {
        let from_build = held.is_some();
        let was_held = self.pointer.hover_hold.held();
        let flips_ready = std::mem::replace(&mut self.pointer.hover_hold.flips_ready, false);
        if !self.tree.built_matches() {
            self.pointer.hover_hold.flips.clear();
            return false;
        }
        let mut changed = false;
        #[cfg(test)]
        { self.pointer.hover_hold.interaction_passes += 1; }
        let mut flips = std::mem::take(&mut self.pointer.hover_hold.flips);
        let mut candidates = std::mem::take(&mut self.pointer.hover_hold.candidates);
        let mut top_cached: Option<Option<usize>> = None;
        let next_alone = if flips_ready {
            self.pointer.hover_hold.pending_alone
        } else if self.tree.has_hover_or_press_visuals {
            if self.tree.has_group_motion || self.tree.has_hover_share || self.tree.has_group_scale {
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
            let captured = self.pointer.captured_path();
            let pick_anim = |m: Option<(Anim, Anim)>, active: bool, up: rune_motion::Spring| match m {
                Some((d, u)) => if active { d } else { u },
                None => if active { crate::tok::motion::INSTANT.into() } else { up.into() },
            };
            for &idx in &candidates {
                let i = idx as usize;
                let n = &self.tree.nodes[i];
                let (press_scale, press_offset) = n.handlers.get().map_or((None, None), |h| (h.press_scale, h.press_offset));
                if (!n.vis.tracks_press() && press_scale.is_none() && press_offset.is_none()) || self.subtree_exiting(i) {
                    continue;
                }
                let down = self.press_down_node(i, captured);
                let pressed = down && n.vis.tracks_press();
                let press_motion = n.vis.cold.get().and_then(|c| c.press_motion.as_deref()).copied();
                let id = n.id;
                if pressed { track_active_id(&mut active_tracks, id); }
                changed |= self.scene.store().target(id, P_PRESS).unwrap_or(0.0) != pressed as u8 as f32;
                if paint_tracks::ready_from_rest(&mut self.scene, id, P_PRESS, 0.0, pressed as u8 as f32) {
                    self.scene.animate(id, P_PRESS, pressed as u8 as f32, pick_anim(press_motion, pressed, crate::tok::motion::SNAPPY));
                }
                if let Some(k) = press_scale {
                    let active = down && !self.reduced_motion;
                    let want = if active { k } else { 1.0 };
                    if want != 1.0 { track_active_id(&mut active_tracks, id); }
                    changed |= self.scene.store().target(id, P_PRESS_SCALE).unwrap_or(1.0) != want;
                    if paint_tracks::ready_from_rest(&mut self.scene, id, P_PRESS_SCALE, 1.0, want) {
                        self.scene.animate(id, P_PRESS_SCALE, want, pick_anim(press_motion, active, crate::tok::motion::POP));
                    }
                }
                if let Some(off) = press_offset {
                    let active = down && !self.reduced_motion;
                    let want = if active { off } else { [0.0; 2] };
                    if want != [0.0; 2] { track_active_id(&mut active_tracks, id); }
                    let anim = pick_anim(press_motion, active, crate::tok::motion::POP);
                    for (prop, target) in [(P_PRESS_OX, want[0]), (P_PRESS_OY, want[1])] {
                        changed |= self.scene.store().target(id, prop).unwrap_or(0.0) != target;
                        if paint_tracks::ready_from_rest(&mut self.scene, id, prop, 0.0, target) {
                            self.scene.animate(id, prop, target, anim);
                        }
                    }
                }
            }
        }
        let held = held.unwrap_or_else(|| {
            let top = top_cached.unwrap_or_else(|| self.pos_top());
            self.pointer.hover_hold.active_tracks = std::mem::take(&mut active_tracks);
            let mut within = std::mem::take(&mut self.pointer.hover_hold.within);
            let tracked = self.within_tracked();
            if tracked { self.within_next(top, &mut within); }
            let captured = self.hover_captured_path();
            let hovered = (!self.pointer.left()).then_some(self.pointer.pos).flatten().filter(|_| self.pointer.hover_may_hold()).and_then(|(x, y)| self.hover_target(top, x, y)).filter(|&i| self.capture_allows_hovered(i, captured));
            let held = self.decide_hold(hovered, tracked.then_some(&within), Some(&flips), top);
            self.pointer.hover_hold.within = within;
            active_tracks = std::mem::take(&mut self.pointer.hover_hold.active_tracks);
            held
        });
        let mut unseen: Option<Vec<bool>> = None;
        for f in flips.drain(..) {
            if !f.changed {
                if f.on { track_active_id(&mut active_tracks, f.id); }
                if !self.scene.store().has(f.id, P_HOVER) { self.scene.set(f.id, P_HOVER, 0.0); }
                self.scene.animate(f.id, P_HOVER, f.on as u8 as f32, f.anim);
                continue;
            }
            if held && !f.now { continue; }
            if f.on { track_active_id(&mut active_tracks, f.id); }
            let (prop, rest) = (f.kind.prop(), f.kind.rest());
            if paint_tracks::ready_from_rest(&mut self.scene, f.id, prop, rest, f.target) {
                if f.kind == FlipKind::Hover && unseen.get_or_insert_with(|| self.drew_nothing()).get(f.i).copied().unwrap_or(false) {
                    self.scene.set(f.id, prop, f.target);
                } else {
                    self.scene.animate(f.id, prop, f.target, f.anim);
                }
            }
            changed = true;
        }
        active_tracks.retain(|&id| self.tree.node_index.get(&id).copied().is_some_and(|i| {
            let ex = self.subtree_exiting(i);
            retain_active_track(&mut self.scene, &self.tree.nodes[i], ex, id, &mut changed)
        }));
        self.pointer.hover_hold.active_alone = if held {
            self.pointer.hover_hold.active_alone.filter(|&id| {
                self.tree.node_index.get(&id).copied().is_some_and(|i| self.tree.nodes[i].vis.cold.get().is_some_and(|c| c.hover_alone) && !self.subtree_exiting(i) && self.allowed(i))
            })
        } else if self.pointer.is_touch_input() { None } else { next_alone };
        self.pointer.hover_hold.active_tracks = active_tracks;
        self.pointer.hover_hold.flips = flips;
        self.pointer.hover_hold.candidates = candidates;
        self.pointer.hover_hold.set_held(held);
        // When pre-paint `update_interaction(None)` ends an expired scroll hold, keep
        // `hover_dirty` set so `finish_paint_frame` still runs `refresh_hover_for_build`
        // to emit hovered / hover_within / link transitions.
        self.pointer.hover_dirty = !from_build && was_held && !held;
        self.pointer.last_interaction = Some(self.interaction_stamp());
        changed
    }
}

#[cfg(test)]
#[path = "../hover_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "../hover_within_tests.rs"]
mod within_tests;
#[cfg(test)]
#[path = "../hover_capture_tests.rs"]
mod capture_tests;
