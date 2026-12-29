//! Hover and press state: which elements the pointer is over, `on_hover_change` and its
//! delays, and the hover and press tracks hover styles and press scales animate.
use super::*;

#[doc(hidden)] pub mod carry;
#[doc(hidden)] pub mod flips;
#[doc(hidden)] pub mod hold;
#[doc(hidden)] pub mod interaction;
#[doc(hidden)] pub use hold::{HoverHold, TextHoverState};
use hold::{Within, sync_within_paths_tree};

/// Whether `focus_highlight` hover transitions may move focus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum HoverFocusGate {
    /// Pointer hover transitions emit `Action::HoverFocus` normally.
    #[default]
    Active,
    /// A non-modifier key arrived and the pointer has not moved since, so layout or scroll motion
    /// under the stationary pointer must not steal focus. `deferred` records that a
    /// `focus_highlight` row passed under the pointer while suppressed.
    StillAfterKey { deferred: bool },
    /// The pointer moved after a suppressed `focus_highlight` change; the next unheld
    /// `apply_hovered` pass re-evaluates `Action::HoverFocus` even when `hovered` is unchanged.
    Pending,
}

impl HoverFocusGate {
    /// Suppresses `Action::HoverFocus(Some(_))` until the pointer moves again, preserving any
    /// already-deferred hover-focus update across consecutive key presses.
    #[inline]
    #[doc(hidden)] pub fn note_key(&mut self) {
        let deferred = matches!(self, Self::StillAfterKey { deferred: true } | Self::Pending);
        *self = Self::StillAfterKey { deferred };
    }

    /// Calls [`Self::note_key`] for non-modifier logical keys.
    #[inline]
    #[doc(hidden)] pub fn note_logical_key(&mut self, key: &crate::Key) {
        if !matches!(key, crate::Key::Modifier { .. }) {
            self.note_key();
        }
    }

    /// Releases keyboard suppression after real pointer motion, re-entry, or touch input.
    #[inline]
    #[doc(hidden)] pub fn note_pointer_move(&mut self) {
        *self = match *self {
            Self::StillAfterKey { deferred: true } | Self::Pending => Self::Pending,
            Self::Active | Self::StillAfterKey { deferred: false } => Self::Active,
        };
    }

    #[inline]
    fn is_still_after_key(self) -> bool {
        matches!(self, Self::StillAfterKey { .. })
    }

    #[inline]
    fn defer(&mut self) {
        *self = Self::StillAfterKey { deferred: true };
    }

    #[inline]
    fn take_pending(&mut self) -> bool {
        if *self == Self::Pending {
            *self = Self::Active;
            true
        } else {
            false
        }
    }
}

/// `inner` is `outer` or inside it.
#[doc(hidden)] pub fn holds(outer: &str, inner: &str) -> bool {
    inner == outer || inner.len() > outer.len() && inner.starts_with(outer) && inner.as_bytes()[outer.len()] == b'/'
}

impl RuntimeCore {
    /// Hover under the pointer at (x, y): what's hovered and what it's inside. Returns whether
    /// moving layout holds hover this pass, for the `update_interaction` that follows.
    #[doc(hidden)] pub fn refresh_hover(&mut self, x: f32, y: f32) -> bool {
        self.refresh_hover_inner(x, y, false, None)
    }

    /// [`Self::refresh_hover`] reusing a `top_hit(x, y)` result already computed by `move_pointer`.
    #[doc(hidden)] pub fn refresh_hover_with_top(&mut self, x: f32, y: f32, known_top: Option<Option<usize>>) -> bool {
        self.refresh_hover_inner(x, y, false, known_top)
    }

    /// [`Self::refresh_hover`] called from `paint/build.rs`, precomputing `flips` and
    /// `candidates` once so `decide_hold` and `update_interaction` share one scan.
    #[doc(hidden)] pub fn refresh_hover_for_build(&mut self, x: f32, y: f32) -> bool {
        self.refresh_hover_inner(x, y, true, None)
    }

    /// Whether the held primary press gates hover: false for pure `El::press_on_down` triggers
    /// (such as non-modal menubar triggers) whose press already fired on down and carry no drag,
    /// drag-out, pending in-app payload drag, or text-selection drag.
    #[inline]
    #[doc(hidden)] pub fn press_retains_hover_capture(&self) -> bool {
        self.pointer.press.held().is_some_and(|h| {
            h.modified_press.is_none()
                && !(h.pressed_on_down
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
    #[doc(hidden)] pub fn hover_captured_path(&self) -> Option<&str> {
        self.within_captured_path().or_else(|| self.pointer.secondary().path())
    }

    /// Whether node `i` may enter or remain in `hover_hit` / `hover_within` / `hover_alone`
    /// while `captured` holds the pointer.
    #[inline]
    #[doc(hidden)] pub fn capture_allows_within(&self, i: usize, captured: Option<&str>, already: bool) -> bool {
        already || captured.is_none_or(|cap| holds(&self.tree.node(i).path, cap))
    }

    /// Whether node `i` may become the primary `hovered` target while `captured` holds the pointer.
    #[inline]
    fn capture_allows_hovered(&self, i: usize, captured: Option<&str>) -> bool {
        let Some(cap) = captured else { return true };
        let path = self.tree.node(i).path.as_str();
        path == cap || self.pointer.hovered.as_deref() == Some(path)
    }

    /// Whether link `k` of node `path` may show hover state or fire `on_link_hover` under capture.
    #[inline]
    #[doc(hidden)] pub fn capture_allows_link(&self, path: &str, k: usize) -> bool {
        let Some(cap) = self.hover_captured_path() else { return true };
        cap == path || self.pointer.link_hover.as_deref().is_some_and(|cur| cur.path == path && cur.link_index == k)
    }

    fn refresh_hover_inner(&mut self, x: f32, y: f32, for_build: bool, known_top: Option<Option<usize>>) -> bool {
        self.pointer.hover_hold.flips_ready = false;
        let prev_hold = self.pointer.hover_hold.hold;
        let prev_active_alone = self.pointer.hover_hold.active_alone;
        if self.pointer.hover_hold.released() && !self.layout_moving() { self.pointer.hover_hold.settled(); }
        let hovers = self.pointer.hovers();
        let captured = self.hover_captured_path();
        let top = if !hovers { None } else {
            match known_top {
                Some(None) => None,
                Some(Some(i)) if !self.tree.node(i).focus.hover_below => Some(i),
                _ => self.top_hover_hit(x, y),
            }
        };
        let hover_top = hovers.then_some(top).flatten()
            .filter(|&i| self.capture_allows_within(i, captured, self.pointer.hover_hit.as_ref() == Some(&self.tree.node(i).path)));
        let hovered = hovers.then(|| self.hover_target(top, x, y)).flatten()
            .filter(|&i| self.capture_allows_hovered(i, captured));
        // What `within_next` and `decide_hold` read under the pointer's own position.
        let tracked = self.within_tracked();
        let pos_top = if !hovers { None }
            else if self.pointer.pos == Some((x, y)) { top }
            else if tracked || self.pointer.hover_may_hold() { self.pos_top() }
            else { None };
        let within_top = hovers.then_some(pos_top).flatten();
        let mut within = std::mem::take(&mut self.pointer.hover_hold.within);
        if tracked { self.within_next(within_top, &mut within); }
        if (self.tree.has_hover_or_press_visuals
            || self.tree.has_hover_alone
            || self.tree.has_hover_share)
            && self.tree.fresh_node_lists(self.commit.commit_gen()).is_none()
        {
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
                let next_alone = hovers.then(|| self.hovered_alone_in(pos_top, &candidates).map(|i| self.tree.node(i).id)).flatten();
                self.pointer.hover_hold.candidates = candidates;
                self.pointer.hover_hold.active_alone = next_alone;
            }
            h
        };
        self.pointer.hover_hold.set_held(held);
        let top_changed =
            self.pointer.last_interaction.and_then(|s| s.top_pos()) != top || pos_top != top;
        let mut changed = for_build
            || top_changed
            || self.pointer.hover_hold.hold != prev_hold
            || self.pointer.hover_hold.active_alone != prev_active_alone;
        if tracked { changed |= self.apply_within(&within.inside, held); }
        self.pointer.hover_hold.within = within;
        changed |= self.apply_hovered(hovered, held);
        changed |= self.apply_hover_hit(hover_top, held);
        changed |= self.refresh_link_hover_inner(held);
        changed |= self.refresh_text_hover_inner(held);
        if changed { self.pointer.hover_dirty = true; }
        held
    }

    fn apply_hover_hit(&mut self, mut top: Option<usize>, held: bool) -> bool {
        if held { top = self.pointer.hover_hit.as_deref().and_then(|p| self.held_stays(p, top)); }
        let next = top.map(|i| &self.tree.node(i).path);
        if next == self.pointer.hover_hit.as_ref() { return false; }
        self.pointer.hover_hit = next.cloned();
        true
    }

    /// Queue `on_hover_change` for elements the pointer entered or left.
    #[doc(hidden)] pub fn refresh_hover_within(&mut self) {
        self.pointer.hover_hold.flips_ready = false;
        let hovers = self.pointer.hovers();
        if !hovers || self.pointer.pos.is_none() { self.pointer.hover_hold.active_alone = None; }
        if !self.within_tracked() { return; }
        let top = self.pos_top();
        let had_none = self.pointer.hover_within.is_empty() && self.pointer.hover_delays.is_empty();
        if had_none && top.is_none() { return; }
        let mut within = std::mem::take(&mut self.pointer.hover_hold.within);
        self.within_next(top, &mut within);
        if had_none && within.inside.is_empty() { self.pointer.hover_hold.within = within; return; }
        let captured = self.hover_captured_path();
        let hovered = hovers.then_some(self.pointer.pos).flatten().filter(|_| self.pointer.hover_may_hold()).and_then(|(x, y)| self.hover_target(top, x, y)).filter(|&i| self.capture_allows_hovered(i, captured));
        let held = self.decide_hold(hovered, Some(&within), None, top);
        self.pointer.hover_hold.set_held(held);
        self.apply_within(&within.inside, held);
        self.pointer.hover_hold.within = within;
        self.pointer.hover_dirty = true;
    }

    /// The topmost hover hit under the pointer, while it's in the window.
    #[doc(hidden)] pub fn pos_top(&self) -> Option<usize> {
        self.pointer.hovers().then_some(self.pointer.pos).flatten().and_then(|(x, y)| self.top_hover_hit(x, y))
    }

    fn apply_hovered(&mut self, mut hovered: Option<usize>, held: bool) -> bool {
        // What's hovered stays; what left the tree, turned inert, or scrolled off by hand lets go now.
        if held { hovered = self.pointer.hovered.as_deref().and_then(|p| self.held_stays(p, hovered)); }
        let next = hovered.map(|i| &self.tree.node(i).path);
        let hovered_changed = next != self.pointer.hovered.as_ref();
        let pending_focus = !held && self.pointer.hover_hold.hover_focus.take_pending();
        if !hovered_changed && !pending_focus { return false; }
        if hovered_changed {
            self.pointer.hovered = next.cloned();
            self.pointer.hover_dirty = true;
            if let Some(i) = hovered && self.tree.node(i).handlers.get().is_some_and(|h| h.on_hover.is_some()) {
                self.frame.queue.push(Action::Hover(self.tree.node(i).path.clone()));
            }
        }
        // A row never takes focus from a text field (a search field above its results).
        let row = hovered.and_then(|i| self.highlight_row(i)).filter(|_| self.focused_input().is_none());
        let mut focus_queued = false;
        match row {
            Some(_) if self.pointer.hover_hold.hover_focus.is_still_after_key() => {
                self.pointer.hover_hold.hover_focus.defer();
            }
            Some(i) if self.kbd.focus.path() != Some(&self.tree.node(i).path) || !self.kbd.focus.hovered() => {
                self.frame.queue.push(Action::HoverFocus(Some(self.tree.node(i).path.clone())));
                focus_queued = true;
            }
            None if self.kbd.focus.hovered() => {
                self.frame.queue.push(Action::HoverFocus(None));
                focus_queued = true;
            }
            _ => {}
        }
        hovered_changed || focus_queued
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
    #[doc(hidden)] pub fn within_next(&self, top: Option<usize>, w: &mut Within) {
        w.inside.clear();
        w.entering.clear();
        let captured = self.hover_captured_path();
        let has = |inside: &[usize], path: &str| inside.iter().any(|&j| self.tree.node(j).path == path);
        if self.tree.has_hover_change && let Some(top) = top {
            let mut cur = Some(top);
            while let Some(i) = cur {
                let n = self.tree.node(i);
                if n.handlers.get().is_some_and(|h| h.on_hover_change.is_some())
                    && self.allowed(i)
                    && self.tree.slot_of_id(n.id) == Some(i)
                {
                    w.inside.push(i);
                }
                cur = n.parent();
            }
            if !w.inside.is_empty() {
                w.inside.reverse();
                if w.inside.len() > 1 || w.inside[0] != top { self.retain_live_hit_nodes(&mut w.inside); }
                let mut write = 0;
                for read in 0..w.inside.len() {
                    let i = w.inside[read];
                    let path = self.tree.node(i).path.as_str();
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
        if !self.pointer.is_touch_input() && !self.pointer.is_touch_coasting() && let Some(captured) = self.within_captured_path() {
            for path in &self.pointer.hover_within {
                if !has(&w.inside, path) && holds(path, captured)
                    && let Some(i) = self.tree.find_path(path, |i| self.allowed(i) && !self.tree.node(i).handlers.hover_tracks_bounds)
                {
                    w.inside.push(i);
                }
            }
        }
    }

    fn apply_within(&mut self, inside: &[usize], held: bool) -> bool {
        // Inside what it was, in the same order: nothing enters or leaves.
        if !held && inside.len() == self.pointer.hover_within.len()
            && inside.iter().zip(&self.pointer.hover_within).all(|(&i, p)| self.tree.node(i).path == *p)
        {
            self.settle_hover_delays();
            return false;
        }
        // An element on its way out keeps its delays: only a shown hover hears its leave.
        let delayed = |this: &Self, path: &str| this.tree.find_path(path, |_| true).is_some_and(|i| this.tree.node(i).handlers.hover_delay != [0.0; 2]);
        let share_path = |path_ids: &HashMap<types::NodePath, NodeId>, path: &str| path_ids.get_key_value(path).map_or_else(|| types::NodePath::from(path), |(k, _)| k.clone());
        if !held {
            for path in &self.pointer.hover_within {
                if !inside.iter().any(|&i| self.tree.node(i).path == *path) && !delayed(self, path) { self.frame.queue.push(Action::HoverChange(share_path(&self.tree.path_ids, path), false)); }
            }
            for &i in inside {
                let path = self.tree.node(i).path.as_str();
                if !self.pointer.hover_within.iter().any(|p| p == path) && self.tree.node(i).handlers.hover_delay == [0.0; 2] { self.frame.queue.push(Action::HoverChange(self.tree.node(i).path.clone(), true)); }
            }
            sync_within_paths_tree(&mut self.pointer.hover_within, &self.tree, inside);
        } else {
            let kept: Vec<String> = self.pointer.hover_within.iter().filter(|p| self.within_stays(p, inside)).cloned().collect();
            for path in &self.pointer.hover_within {
                if !kept.contains(path) && !delayed(self, path) { self.frame.queue.push(Action::HoverChange(share_path(&self.tree.path_ids, path), false)); }
            }
            self.pointer.hover_within = kept;
        }
        self.pointer.hover_dirty = true;
        self.settle_hover_delays();
        true
    }

    /// Updates `El::on_link_hover` state against the current hovered link and queues
    /// `Action::LinkHover` only on transitions.
    #[doc(hidden)] pub fn refresh_link_hover(&mut self, held: bool) {
        let _ = self.refresh_link_hover_inner(held);
    }

    fn refresh_link_hover_inner(&mut self, held: bool) -> bool {
        if !self.tree.has_link_hover && self.pointer.link_hover.is_none() {
            return false;
        }
        let pressing = self.pointer.any_button_down();
        // Touch has no hover: an active finger never starts a link hover and ends any
        // mouse-driven link hover that was open before the touch landed.
        let next = if !self.pointer.hovers() {
            None
        } else if held {
            self.pointer.link_hover.as_deref().and_then(|cur| {
                let i = self.hover_live(&cur.path)?;
                if self.node_disabled(i) || !self.link_held_stays(i, cur) { return None; }
                let n = self.tree.node(i);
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
                let cold = self.tree.node(i).text_spec()?.cold.get()?;
                let handler = cold.on_link_hover.clone()?;
                if cold.links.is_empty() { return None; }
                let k = self.link_at(i, x, y).filter(|&k| self.capture_allows_link(path, k))?;
                let id = self.tree.node(i).text_spec()?.cold.links.get(k)?.id.clone();
                Some((i, k, id, handler, Some((x, y))))
            })
        };

        let same = match (&self.pointer.link_hover, &next) {
            (Some(cur), Some((i, k, id, _, _))) => {
                cur.path == self.tree.node(*i).path
                    && cur.node_id == self.tree.node(*i).id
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
            return false;
        }

        let prev = self.pointer.link_hover.take();
        if let Some(old) = prev
            && next.as_ref().is_none_or(|(i, _, _, _, _)| old.path != self.tree.node(*i).path)
        {
            self.pointer.push_link_hover_gone(old.path.clone(), old.handler);
            self.frame.queue.push(Action::LinkHover(old.path, None, None, pressing));
        }
        if let Some((i, k, id, handler, at)) = next {
            let (new_path, new_node_id) = (self.tree.node(i).path.clone(), self.tree.node(i).id);
            let rect = self.link_drawn_rect(i, k, at);
            self.frame.queue.push(Action::LinkHover(new_path.clone(), Some(id.clone()), rect, pressing));
            self.pointer.link_hover = Some(Box::new(capture::HoveredLink { path: new_path, node_id: new_node_id, link_index: k, link_id: id, handler }));
        }
        true
    }

    /// Updates `El::on_hover_offset` state against the current hovered glyph byte and queues
    /// `Action::TextHoverOffset` only on transitions.
    #[doc(hidden)] pub fn refresh_text_hover(&mut self, held: bool) {
        let _ = self.refresh_text_hover_inner(held);
    }

    fn refresh_text_hover_inner(&mut self, held: bool) -> bool {
        if !self.tree.has_text_hover_offset && self.pointer.text_hover.active.is_none() {
            return false;
        }
        let pressing = self.pointer.any_button_down();
        // Touch, active drags, and held pointer buttons/captures never start or update
        // `on_hover_offset` and clear any previously reported hover offset.
        let suppressed = !self.pointer.hovers()
            || pressing
            || self.pointer_captured()
            || self.hover_captured_path().is_some()
            || self.pointer.long_press.has_active_drag()
            || self.edit.text_drag.is_active()
            || crate::app_drag::is_globally_active();
        let next = if suppressed {
            None
        } else if held {
            self.pointer.text_hover.active.as_deref().and_then(|cur| {
                let i = self.hover_live(&cur.path)?;
                if self.node_disabled(i) || !self.text_hover_held_stays(i, cur) {
                    return None;
                }
                let n = self.tree.node(i);
                if n.id != cur.node_id {
                    return None;
                }
                let handler = n.text_spec()?.cold.get()?.on_hover_offset.clone()?;
                Some((i, cur.offset, handler))
            })
        } else {
            self.pointer.pos.and_then(|(x, y)| {
                let path = self.pointer.hover_hit.as_deref()?;
                let i = self.live_index(path)?;
                if !self.allowed(i) || self.node_disabled(i) {
                    return None;
                }
                let handler = self.tree.node(i).text_spec()?.cold.get()?.on_hover_offset.clone()?;
                let offset = self.node_glyph_offset_at(i, x, y)?;
                Some((i, offset, handler))
            })
        };

        let same = match (&self.pointer.text_hover.active, &next) {
            (Some(cur), Some((i, offset, _))) => {
                cur.path == self.tree.node(*i).path
                    && cur.node_id == self.tree.node(*i).id
                    && cur.offset == *offset
            }
            (None, None) => true,
            _ => false,
        };
        if same {
            if let (Some(cur), Some((_, _, handler))) = (&mut self.pointer.text_hover.active, next) {
                cur.handler = handler;
            }
            return false;
        }

        let prev = self.pointer.text_hover.active.take();
        if let Some(old) = prev
            && next.as_ref().is_none_or(|(i, _, _)| old.path != self.tree.node(*i).path)
        {
            self.pointer.text_hover.push_gone(old.path.clone(), old.handler);
            self.frame.queue.push(Action::TextHoverOffset(old.path, None, pressing));
        }
        if let Some((i, offset, handler)) = next {
            let (new_path, new_node_id) = (self.tree.node(i).path.clone(), self.tree.node(i).id);
            self.frame.queue.push(Action::TextHoverOffset(new_path.clone(), Some(offset), pressing));
            self.pointer.text_hover.active = Some(Box::new(hold::HoveredTextOffset {
                path: new_path,
                node_id: new_node_id,
                offset,
                handler,
            }));
        }
        true
    }

    #[doc(hidden)] pub fn hover_pruned(&mut self, n: &Node) {
        if self.pointer.prune_hover(n) {
            let queued = self.frame.queue.len();
            self.frame.queue.push(Action::HoverChange(n.path.clone(), false));
            self.frame.queue.observe_since(queued);
        }
        if let Some(old) = self.pointer.prune_link_hover(n) {
            let queued = self.frame.queue.len();
            let pressing = self.pointer.any_button_down();
            self.pointer.push_link_hover_gone(old.path.clone(), old.handler);
            self.frame.queue.push(Action::LinkHover(old.path, None, None, pressing));
            self.frame.queue.observe_since(queued);
        }
        if let Some(old) = self.pointer.text_hover.prune(n) {
            let queued = self.frame.queue.len();
            let pressing = self.pointer.any_button_down();
            self.pointer.text_hover.push_gone(old.path.clone(), old.handler);
            self.frame.queue.push(Action::TextHoverOffset(old.path, None, pressing));
            self.frame.queue.observe_since(queued);
        }
    }

    /// The pointer moved or pressed, or keys / a hand glide scrolled: hover follows the pointer
    /// through the layout moving now, until it settles.
    #[doc(hidden)] pub fn release_hover_hold(&mut self) {
        let moving = !self.pointer.hover_hold.released() && self.layout_moving();
        self.pointer.release_hover_hold(|| moving);
    }

    /// While moving layout holds hover, the hovered element, as the cursor and tooltips see it.
    #[doc(hidden)] pub fn held_hover(&self) -> Option<Option<usize>> {
        (self.pointer.hover_hold.held() && !self.pointer.captured())
            .then(|| self.pointer.hovered.as_deref().and_then(|p| self.hover_live(p)))
    }

    /// The element at `path`, while it's in the tree, not leaving it, and not inert.
    #[doc(hidden)] pub fn hover_live(&self, path: &str) -> Option<usize> {
        self.tree.find_path(path, |i| !self.subtree_exiting(i) && !self.subtree_unmounted(i)).filter(|&i| self.allowed(i))
    }
}
