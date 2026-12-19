//! Hit-test coordinate mapping, target resolution, modal isolation, overlay occlusion and cursor
//! hit testing.
use std::ops::ControlFlow;

use super::grid::conservative_turned_bbox;
use super::packed::{
    HIT_CHECK_CURSOR, HIT_EXPLICIT_CURSOR, HIT_HAS_SLANT, HIT_HAS_SPATIAL, HIT_HAS_TURN,
    HIT_HOVER_BELOW, HIT_LINK_ONLY_PRIMARY, HIT_LIVE_ALLOWED, HIT_MAY_BE_SELECTABLE,
    HIT_PRIMARY_TARGET, HitEntry,
};
use super::*;

#[doc(hidden)] pub mod occlusion;

impl RuntimeCore {
    /// Node `i`'s edges as drawn this frame (points, x0 y0 x1 y1), or its layout box before
    /// it draws.
    #[doc(hidden)] pub fn drawn_edges(&self, i: usize) -> [f32; 4] {
        self.offset_rect_for_presented(i, self.paint.drawn.get(i).map_or_else(|| self.target_box_in_window(i), |d| [d[0], d[1], d[0] + d[2], d[1] + d[3]]))
    }

    /// Window point (x, y) as node `i`'s handlers see it.
    #[doc(hidden)] pub fn pointer_event(&self, i: usize, x: f32, y: f32) -> PointerEvent {
        let r = self.node_target(i);
        let [lx, ly] = self.to_local(i, x, y);
        PointerEvent::from_parts(lx, ly, (r[2] - r[0]).max(0.0), (r[3] - r[1]).max(0.0), x, y, self.pointer.any_button_down(), self.pointer.current_telemetry())
    }

    /// Window point (x, y) in node `i`'s own layout points: from its top-left as drawn, divided
    /// by the scale it draws at, so it follows scrolling, `live_offset`, `live_scale`,
    /// `El::scale` and `El::rotate`. From its layout box before it draws.
    #[doc(hidden)] pub fn to_local(&self, i: usize, x: f32, y: f32) -> [f32; 2] {
        let Some(d) = self.paint.drawn.get(i) else {
            let t = self.target_box_in_window(i);
            return [x - t[0], y - t[1]];
        };
        let k = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4);
        if self.paint.turn_scratch.is_empty() || self.turn_of(i).is_none() {
            let [ox, oy] = self.presented_origin_for(i, d[0], d[1]);
            return if k == 1.0 { [x - ox, y - oy] } else { [(x - ox) / k, (y - oy) / k] };
        }
        let (b, ux, uy) = self.unturned_box_and_point(i, x, y);
        [(ux - b[0]) / k, (uy - b[1]) / k]
    }

    /// The turn node `i` draws inside (`Inh::turn` is 1-based, 0 for none).
    #[doc(hidden)] pub fn turn_of(&self, i: usize) -> Option<Turn> {
        self.paint.inh_scratch.get(i).and_then(|h| self.paint.inh_mod_of(h).turn.checked_sub(1)).and_then(|k| self.paint.turn_scratch.get(k as usize)).copied()
    }

    /// Node `i`'s unturned border box (points, x0 y0 x1 y1) and window point (x, y) unturned into
    /// that layer's points.
    #[doc(hidden)] pub fn unturned_box_and_point(&self, i: usize, x: f32, y: f32) -> ([f32; 4], f32, f32) {
        if let Some(t) = self.turn_of(i)
            && let Some(&(b, _)) = self.paint.unturned_drawn.get(i)
        {
            let s = self.env.scale;
            let Some([ux, uy]) = t.unturn([x * s, y * s]).map(|p| p.map(|v| v / s)) else {
                return ([0.0; 4], 0.0, 0.0);
            };
            return (b, ux, uy);
        }
        (self.drawn_box(i), x, y)
    }

    #[inline]
    fn slant_contains_node(&self, i: usize, x: f32, y: f32) -> bool {
        let Some(cold) = self.tree.nodes[i].vis.cold.get() else { return true };
        cold.slant == 0.0 || slant_contains(self.drawn_edges(i), cold.slant, x, y)
    }

    #[inline]
    pub(super) fn slant_contains_local_node(&self, i: usize, lx: f32, ly: f32) -> bool {
        let Some(cold) = self.tree.nodes.get(i).and_then(|n| n.vis.cold.get()) else { return true };
        cold.slant == 0.0 || self.paint.drawn.get(i).is_none_or(|d| slant_contains([d[0], d[1], d[0] + d[2], d[1] + d[3]], cold.slant, lx, ly))
    }

    /// Fast point containment over a packed `24 B` [`HitEntry`]: on the upright unslanted fast
    /// path, executes 4 float comparisons with zero `NodeIndex`, `Node`, or `Cold` dereferences.
    #[inline(always)]
    #[doc(hidden)] pub fn hit_entry_contains(&self, e: HitEntry, x: f32, y: f32) -> bool {
        if (e.flags & (HIT_HAS_TURN | HIT_HAS_SLANT)) == 0 {
            return contains(e.rect, x, y);
        }
        self.hit_entry_contains_slow(e, x, y)
    }

    #[cold]
    #[inline(never)]
    fn hit_entry_contains_slow(&self, e: HitEntry, x: f32, y: f32) -> bool {
        let i = e.node_idx as usize;
        if (e.flags & HIT_HAS_SPATIAL) != 0 { return contains(e.rect, x, y) && self.slant_contains_local_node(i, x, y); }
        if (e.flags & HIT_HAS_TURN) != 0 {
            let turn = if e.turn_plus_one < u16::MAX {
                self.paint
                    .turn_scratch
                    .get(e.turn_plus_one as usize - 1)
                    .copied()
            } else {
                self.turn_of(i)
            };
            let Some(t) = turn else {
                return contains(e.rect, x, y)
                    && ((e.flags & HIT_HAS_SLANT) == 0 || self.slant_contains_node(i, x, y));
            };
            let s = self.env.scale;
            if !contains(t.outer_clip.map(|v| v / s), x, y) {
                return false;
            }
            let Some([ux, uy]) = t.unturn([x * s, y * s]).map(|p| p.map(|v| v / s)) else {
                return false;
            };
            if !contains(e.rect, ux, uy) {
                return false;
            }
            if (e.flags & HIT_HAS_SLANT) == 0 {
                return true;
            }
            let slant = self.tree.nodes[i].vis.slant;
            let b = self
                .paint
                .unturned_drawn
                .get(i)
                .map_or_else(|| self.drawn_edges(i), |&(b, _)| b);
            return slant_contains(b, slant, ux, uy);
        }
        contains(e.rect, x, y) && self.slant_contains_node(i, x, y)
    }

    #[inline]
    #[doc(hidden)] pub fn hit_contains(&self, id: NodeId, r: [f32; 4], x: f32, y: f32) -> bool {
        if self.paint.turn_scratch.is_empty() && !self.paint.spatial.is_active() {
            return contains(r, x, y)
                && self.tree.node_index.get(&id).is_none_or(|&i| self.slant_contains_node(i, x, y));
        }
        self.hit_contains_turned(id, r, x, y)
    }

    #[cold]
    #[inline(never)]
    fn hit_contains_turned(&self, id: NodeId, r: [f32; 4], x: f32, y: f32) -> bool {
        if let Some(hit) = self.spatial_hit_contains(id, r, x, y) { return hit; }
        let Some(&i) = self.tree.node_index.get(&id) else { return contains(r, x, y) };
        let Some(t) = self.turn_of(i) else {
            return contains(r, x, y) && self.slant_contains_node(i, x, y);
        };
        let s = self.env.scale;
        if !contains(t.outer_clip.map(|v| v / s), x, y) {
            return false;
        }
        let Some([ux, uy]) = t.unturn([x * s, y * s]).map(|p| p.map(|v| v / s)) else {
            return false;
        };
        if !contains(r, ux, uy) {
            return false;
        }
        let slant = self.tree.nodes[i].vis.slant;
        if slant == 0.0 { return true; }
        let b = self.paint.unturned_drawn.get(i).map_or_else(|| self.drawn_edges(i), |&(b, _)| b);
        slant_contains(b, slant, ux, uy)
    }

    #[doc(hidden)] pub fn hit_screen_rect(&self, id: NodeId, r: [f32; 4]) -> [f32; 4] {
        if self.paint.turn_scratch.is_empty() && !self.paint.spatial.is_active() {
            return r;
        }
        let Some(&i) = self.tree.node_index.get(&id) else { return r };
        if let Some(win) = self.spatial_rect_to_window(i, r) { return win; }
        let Some(t) = self.turn_of(i) else {
            return r;
        };
        if t.is_singular() { return [0.0; 4]; }
        let s = self.env.scale;
        let b = t.bbox(r.map(|v| v * s)).map(|v| v / s);
        let c = t.outer_clip.map(|v| v / s);
        intersect(b, c)
    }

    #[inline]
    fn unscaled_drawn_edges(&self, i: usize) -> [f32; 4] {
        if !(self.tree.has_hover_scale || self.tree.has_group_scale) { return self.drawn_edges(i); }
        let raw = self.paint.drawn.get(i).map_or_else(|| self.target_box_in_window(i), |d| [d[0], d[1], d[0] + d[2], d[1] + d[3]]);
        self.offset_rect_for_presented(i, self.unscale_hover_rect_from(Some(i), raw, 0))
    }

    #[doc(hidden)] pub fn node_contains(&self, i: usize, x: f32, y: f32) -> bool {
        if !self.paint.turn_scratch.is_empty()
            && let Some(turn_k) = self.paint.inh_scratch.get(i).map(|h| self.paint.inh_mod_of(h).turn).filter(|&k| k != 0)
            && let Some(&t) = self.paint.turn_scratch.get(turn_k as usize - 1)
            && let Some(&(b, _)) = self.paint.unturned_drawn.get(i)
        {
            let s = self.env.scale;
            if !contains(t.outer_clip.map(|v| v / s), x, y) {
                return false;
            }
            let lc = self.tree.nodes[i].parent()
                .filter(|&p| self.paint.inh_scratch.get(p).is_some_and(|h| self.paint.inh_mod_of(h).turn == turn_k))
                .and_then(|p| self.paint.unturned_drawn.get(p))
                .map_or(NO_CLIP, |u| u.1)
                .map(|v| v / s);
            let b = if self.tree.has_hover_scale || self.tree.has_group_scale {
                self.unscale_hover_rect_from(Some(i), b, turn_k)
            } else { b };
            let b = self.unscale_press_xy_rect(i, b);
            let shown = intersect(b, lc);
            let Some([ux, uy]) = t.unturn([x * s, y * s]).map(|p| p.map(|v| v / s)) else { return false };
            return contains(shown, ux, uy) && slant_contains(b, self.tree.nodes[i].vis.slant, ux, uy);
        }
        let k = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4);
        let s = self.env.scale;
        let edges = self.unscaled_drawn_edges(i);
        let r = crate::runtime::paint::state::expand_text_line_layout_x(&self.tree.nodes[i], self.node_inset(&self.tree.nodes[i]), edges.map(|v| v * s), k, s).map(|v| v / s);
        let c = self.presented_clip_for(i, self.tree.nodes[i].parent().and_then(|p| self.paint.inh_scratch.get(p)).map_or(NO_CLIP, |h| self.paint.inh_clip_of(h)).map(|v| v / s), false);
        let shown = intersect(r, c);
        contains(shown, x, y) && slant_contains(r, self.tree.nodes[i].vis.slant, x, y)
    }

    /// Conservative upright screen-space bounding rect of node `i`, plus whether the rect matches
    /// [`Self::node_contains`] exactly (unturned, unslanted, finite). `None` when empty or `NaN`.
    #[doc(hidden)] pub fn node_conservative_screen_rect(&self, i: usize) -> Option<([f32; 4], bool)> {
        let s = self.env.scale;
        if !self.paint.turn_scratch.is_empty()
            && let Some(turn_k) = self.paint.inh_scratch.get(i).map(|h| self.paint.inh_mod_of(h).turn).filter(|&k| k != 0)
            && let Some(&t) = self.paint.turn_scratch.get(turn_k as usize - 1)
            && let Some(&(b, _)) = self.paint.unturned_drawn.get(i)
        {
            let lc = self.tree.nodes[i].parent()
                .filter(|&p| self.paint.inh_scratch.get(p).is_some_and(|h| self.paint.inh_mod_of(h).turn == turn_k))
                .and_then(|p| self.paint.unturned_drawn.get(p))
                .map_or(NO_CLIP, |u| u.1)
                .map(|v| v / s);
            let b = if self.tree.has_hover_scale || self.tree.has_group_scale {
                self.unscale_hover_rect_from(Some(i), b, turn_k)
            } else { b };
            let b = self.unscale_press_xy_rect(i, b);
            let shown = intersect(b, lc);
            let r = conservative_turned_bbox(t, shown, s);
            return (r[0] < r[2] && r[1] < r[3]).then_some((r, false));
        }
        let k = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4);
        let edges = self.unscaled_drawn_edges(i);
        let r = crate::runtime::paint::state::expand_text_line_layout_x(&self.tree.nodes[i], self.node_inset(&self.tree.nodes[i]), edges.map(|v| v * s), k, s).map(|v| v / s);
        let c = self.presented_clip_for(i, self.tree.nodes[i].parent().and_then(|p| self.paint.inh_scratch.get(p)).map_or(NO_CLIP, |h| self.paint.inh_clip_of(h)).map(|v| v / s), false);
        let shown = intersect(r, c);
        if !(shown[0] < shown[2] && shown[1] < shown[3]) {
            return None;
        }
        let exact = self.tree.nodes[i].vis.slant == 0.0 && shown.iter().all(|v| v.is_finite());
        Some((shown, exact))
    }

    #[doc(hidden)] pub fn screen_clip_of_parent(&self, parent: Option<usize>) -> [f32; 4] {
        screen_clip_of(parent, &self.paint.inh_scratch, &self.paint.inh_mods, &self.paint.inh_clips, &self.paint.inh_cold, &self.paint.turn_scratch)
    }

    /// Unmounted in this commit (an instant removal), though still listed until the next.
    #[doc(hidden)] pub fn subtree_unmounted(&self, mut i: usize) -> bool {
        loop {
            if !self.scene.contains(self.tree.nodes[i].id) { return true; }
            let Some(parent) = self.tree.nodes[i].parent() else { return false };
            i = parent;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn is_exiting(&self, id: NodeId) -> bool {
        !self.scene.exiting().is_empty() && matches!(self.scene.phase(id), Some(PresencePhase::Exiting { .. }))
    }

    /// The single reachable editor in a textbox. Only resolve descendants on presses;
    /// hover hit testing and cursor updates use the container's role directly.
    #[doc(hidden)] pub fn textbox_input(&self, i: usize) -> Option<usize> {
        if self.tree.nodes[i].input.is_some() { return self.can_focus(i).then_some(i); }
        if self.tree.nodes[i].role() != "textbox" { return None; }
        let matches = |j: usize| {
            self.tree.nodes[j].input.is_some()
                && self.can_focus(j)
                && std::iter::successors(self.tree.nodes[j].parent(), |&p| self.tree.nodes[p].parent()).any(|p| p == i)
        };
        if let Some(indices) = self.tree.fresh_input_indices() {
            let start = if indices.preorder { indices.inputs.partition_point(|&j| j <= i) } else { 0 };
            let mut inputs = indices.inputs[start..].iter().copied().filter(|&j| matches(j));
            let first = inputs.next()?;
            return inputs.next().is_none().then_some(first);
        }
        let mut inputs = (0..self.tree.nodes.len()).filter(|&j| matches(j));
        let first = inputs.next()?;
        inputs.next().is_none().then_some(first)
    }

    /// The topmost live, allowed element in `hits` under (x, y), in paint order, excluding points
    /// occluded by an active modal's isolation backdrop.
    #[inline]
    #[doc(hidden)] pub fn top_hit(&self, x: f32, y: f32) -> Option<usize> {
        if self.kbd.modal_scope.is_some() && self.modal_blocking_point(x, y).is_some() {
            return None;
        }
        self.top_hit_where(x, y, |_| true)
    }

    /// Whether a `Ctrl` + primary press at view point `(x, y)` stays a primary press on macOS
    /// ([`crate::El::control_click_presses`]): true when the topmost live, allowed hit target at
    /// `(x, y)` or an ancestor up to an enclosing modal opted in.
    #[doc(hidden)] pub fn control_click_presses_at(&self, x: f32, y: f32) -> bool {
        let (x, y) = self.locked_point(x, y);
        let Some(mut index) = self.top_hit(x, y) else { return false };
        loop {
            let n = &self.tree.nodes[index];
            if self.subtree_exiting(index) || !self.allowed(index) { return false; }
            if n.handlers.control_click_presses { return true; }
            if n.handlers.modal.is_some() { return false; }
            let Some(p) = n.parent() else { return false };
            index = p;
        }
    }

    /// [`Self::top_hit`] for hover: a layer that hover passes through (`El::hover_passes_below`)
    /// doesn't count, so what lies under it hovers as with no layer there.
    #[inline]
    #[doc(hidden)] pub fn top_hover_hit(&self, x: f32, y: f32) -> Option<usize> {
        if self.kbd.modal_scope.is_some() && self.modal_blocking_point(x, y).is_some() {
            return None;
        }
        if !self.paint.has_active_retained_layers() {
            return self.find_packed_flags_hit_at(x, y, HIT_LIVE_ALLOWED | HIT_HOVER_BELOW, HIT_LIVE_ALLOWED);
        }
        self.top_hit_where(x, y, |i| !self.tree.nodes[i].focus.hover_below)
    }

    /// Fast packed-hit query matching `(entry.flags & mask) == want` with zero `NodeIndex` or
    /// `Node` reads on the upright unslanted non-modal non-exiting fast path.
    #[inline]
    fn find_packed_flags_hit_at(&self, x: f32, y: f32, mask: u16, want: u16) -> Option<usize> {
        let check_exit = !self.scene.exiting().is_empty();
        let check_modal = self.kbd.modal_scope.is_some();
        self.find_packed_hit_at(x, y, |e, qx, qy| {
            if (e.flags & mask) != want
                || e.node_idx == u32::MAX
                || !self.hit_entry_contains(e, qx, qy)
            {
                return None;
            }
            let i = e.node_idx as usize;
            if check_exit && self.subtree_exiting(i) {
                return None;
            }
            if check_modal && !self.kbd.modal_member(i) {
                return None;
            }
            Some(i)
        })
    }

    /// [`Self::top_hit`] taking only elements `accept` allows (without checking modal backdrop
    /// occlusion; used internally by modal point queries).
    #[inline]
    fn top_hit_where(&self, x: f32, y: f32, accept: impl Fn(usize) -> bool) -> Option<usize> {
        if !self.paint.has_active_retained_layers() {
            let check_exit = !self.scene.exiting().is_empty();
            let check_modal = self.kbd.modal_scope.is_some();
            return self.find_packed_hit_at(x, y, |e, qx, qy| {
                if (e.flags & HIT_LIVE_ALLOWED) == 0
                    || e.node_idx == u32::MAX
                    || !self.hit_entry_contains(e, qx, qy)
                {
                    return None;
                }
                let i = e.node_idx as usize;
                if check_exit && self.subtree_exiting(i) {
                    return None;
                }
                if check_modal && !self.kbd.modal_member(i) {
                    return None;
                }
                accept(i).then_some(i)
            });
        }
        self.find_hit_at(x, y, |id, r| {
            if !self.hit_contains(id, r, x, y) { return None; }
            let i = *self.tree.node_index.get(&id)?;
            (!self.subtree_exiting(i) && self.allowed(i) && accept(i)).then_some(i)
        })
    }

    /// Whether node `i` is `target` or an ancestor of it.
    #[doc(hidden)] pub fn node_holds(&self, i: usize, target: usize) -> bool {
        crate::runtime::input::focus::ancestor_indices(&self.tree.nodes, Some(target)).any(|p| p == i)
    }

    /// Whether node `i` is a direct [`El::line_widget`] child of a text field: presses in the
    /// widget gap belong to the widget (or its interactive descendants), never falling through to
    /// the enclosing text field's caret.
    #[inline]
    #[doc(hidden)] pub fn is_line_widget_child(&self, i: usize) -> bool {
        self.tree.nodes[i].parent().is_some_and(|p| {
            self.tree.nodes[p].text().is_some_and(|t| !t.cold.line_widgets.is_empty())
        })
    }

    /// Unconditional primary-target predicate for node `i` excluding dynamic `is_selectable(i)`,
    /// baked into [`HIT_PRIMARY_TARGET`].
    #[inline]
    #[doc(hidden)] pub fn is_primary_target_without_selectable(&self, i: usize) -> bool {
        let n = &self.tree.nodes[i];
        // A secondary-only child must not obscure primary input or background blur.
        n.has_primary_handler() || (!n.is_delegated_text_provider() && (n.input.is_some() || n.role() == "textbox"))
            || (n.role() == "button" && n.vis_flags.hit()) || n.window_drag() != crate::el::WindowDrag::None || n.focus.enabled || n.handlers.modal.is_some()
            || self.is_line_widget_child(i)
            || (n.text().is_some_and(|t| !t.cold.links.is_empty()) && !self.node_disabled(i))
    }

    /// Whether node `i` is a live, allowed primary input target at `(x, y)`.
    #[inline]
    fn is_primary_target_at(&self, i: usize, x: f32, y: f32) -> bool {
        if self.subtree_exiting(i) || !self.allowed(i) { return false; }
        if self.is_link_only_primary_text(i) {
            return !self.node_disabled(i) && self.link_at(i, x, y).is_some();
        }
        self.is_primary_target_without_selectable(i) || self.is_selectable(i)
    }

    /// Fast packed primary-target query: skips `is_selectable` and `link_at` on regular primary
    /// nodes and rechecks them live only for `HIT_MAY_BE_SELECTABLE` / `HIT_LINK_ONLY_PRIMARY`.
    #[inline]
    fn find_packed_primary_hit_at(&self, x: f32, y: f32, reject_hover_below: bool) -> Option<usize> {
        let check_exit = !self.scene.exiting().is_empty();
        let check_modal = self.kbd.modal_scope.is_some();
        let forbid = if reject_hover_below { HIT_HOVER_BELOW } else { 0 };
        const PRIMARY_MASK: u16 = HIT_PRIMARY_TARGET | HIT_MAY_BE_SELECTABLE | HIT_LINK_ONLY_PRIMARY;
        self.find_packed_hit_at(x, y, |e, qx, qy| {
            if (e.flags & HIT_LIVE_ALLOWED) == 0
                || (e.flags & forbid) != 0
                || (e.flags & PRIMARY_MASK) == 0
                || e.node_idx == u32::MAX
                || !self.hit_entry_contains(e, qx, qy)
            {
                return None;
            }
            let i = e.node_idx as usize;
            if check_exit && self.subtree_exiting(i) { return None; }
            if check_modal && !self.kbd.modal_member(i) { return None; }
            if (e.flags & HIT_PRIMARY_TARGET) == 0 {
                if (e.flags & HIT_LINK_ONLY_PRIMARY) != 0 {
                    self.link_at(i, x, y)?;
                } else if !self.is_selectable(i) {
                    return None;
                }
            }
            Some(i)
        })
    }

    #[inline]
    fn top_target_unblocked(&self, x: f32, y: f32) -> Option<usize> {
        if !self.paint.has_active_retained_layers() {
            return self.find_packed_primary_hit_at(x, y, false);
        }
        self.find_hit_at(x, y, |id, r| {
            if !self.hit_contains(id, r, x, y) { return None; }
            let i = *self.tree.node_index.get(&id)?;
            self.is_primary_target_at(i, x, y).then_some(i)
        })
    }

    /// The topmost element under (x, y) that takes primary input, selectable text included.
    #[doc(hidden)] pub fn top_target(&self, x: f32, y: f32) -> Option<usize> {
        if self.kbd.modal_scope.is_some() && self.modal_blocking_point(x, y).is_some() {
            return None;
        }
        self.top_target_unblocked(x, y)
    }

    /// The element under (x, y) that chooses the pointer's cursor: the topmost live, allowed hit
    /// target painted above any primary target that sets a cursor (itself or on an ancestor not
    /// also enclosing the primary target), else the topmost primary target—overridden in paint
    /// order by a live, visible disabled control (when [`Cx::disabled_cursor`] applies or the
    /// control sets an explicit [`El::cursor`]) or, when a hit target lies beneath `(x, y)`, by an
    /// enabled handler-less element with an explicit [`El::cursor`] painted above it.
    #[doc(hidden)] pub fn cursor_target(&self, x: f32, y: f32) -> Option<usize> {
        if self.kbd.modal_scope.is_some() && self.modal_blocking_point(x, y).is_some() {
            return None;
        }
        let primary = self.top_target_unblocked(x, y);
        let shared_ancestor = |a: usize| primary.is_some_and(|p| self.node_holds(a, p));
        let mut hit_target = primary;
        let mut base_hit: Option<usize> = None;
        if !self.paint.has_active_retained_layers() {
            let check_exit = !self.scene.exiting().is_empty();
            let check_modal = self.kbd.modal_scope.is_some();
            self.for_each_packed_hit_rev_at(x, y, |e, qx, qy| {
                if (e.flags & HIT_LIVE_ALLOWED) == 0
                    || e.node_idx == u32::MAX
                    || !self.hit_entry_contains(e, qx, qy)
                {
                    return ControlFlow::Continue(());
                }
                let i = e.node_idx as usize;
                if (check_exit && self.subtree_exiting(i))
                    || (check_modal && !self.kbd.modal_member(i))
                {
                    return ControlFlow::Continue(());
                }
                if Some(i) == primary {
                    hit_target = primary;
                    return ControlFlow::Break(());
                }
                if !shared_ancestor(i)
                    && ((e.flags & HIT_EXPLICIT_CURSOR) != 0
                        || ((e.flags & HIT_CHECK_CURSOR) != 0 && self.explicit_cursor(i).is_some())
                        || std::iter::successors(self.tree.nodes[i].parent(), |&k| self.tree.nodes[k].parent())
                            .take_while(|&k| !shared_ancestor(k))
                            .any(|k| self.explicit_cursor(k).is_some()))
                {
                    hit_target = Some(i);
                    return ControlFlow::Break(());
                }
                base_hit = Some(i);
                ControlFlow::Continue(())
            });
        } else {
            self.for_each_hit_rev_at(x, y, |id, r| {
                if !self.hit_contains(id, r, x, y) { return ControlFlow::Continue(()); }
                let Some(&i) = self.tree.node_index.get(&id) else { return ControlFlow::Continue(()); };
                if self.subtree_exiting(i) || !self.allowed(i) { return ControlFlow::Continue(()); }
                if Some(i) == primary {
                    hit_target = primary;
                    return ControlFlow::Break(());
                }
                if std::iter::successors(Some(i), |&k| self.tree.nodes[k].parent())
                    .take_while(|&k| !shared_ancestor(k))
                    .any(|k| self.explicit_cursor(k).is_some())
                {
                    hit_target = Some(i);
                    return ControlFlow::Break(());
                }
                base_hit = Some(i);
                ControlFlow::Continue(())
            });
        }
        let min_hit = hit_target.or(base_hit);
        if (!self.tree.has_disabled && (!self.tree.has_explicit_cursor || min_hit.is_none()))
            || !self.tree.built
            || self.paint.drawn.len() != self.tree.nodes.len()
            || self.paint.inh_scratch.len() != self.tree.nodes.len()
        {
            return hit_target;
        }
        let order = self.paint.layer_paint_order();
        let has_default = self.commit.defaults.disabled_cursor.is_some();
        let stamp = (self.tree.nodes_gen(), self.commit.commit_gen(), has_default, order.len());
        let needs_rebuild = {
            let cache = self.hit.disabled_cursor_cache.borrow();
            cache.stamp != Some(stamp)
                || (!order.is_empty()
                    && !cache.entries.iter().all(|&(k, i, _)| order.get(k as usize).copied() == Some(i)))
        };
        if needs_rebuild {
            let mut cache = self.hit.disabled_cursor_cache.borrow_mut();
            cache.entries.clear();
            let count = if order.is_empty() { self.tree.nodes.len() } else { order.len() };
            for k in 0..count {
                let i = if order.is_empty() { k } else { order[k] as usize };
                if self.tree.has_disabled && self.is_disabled_control(i) {
                    let wants_default = has_default && !self.disabled_cursor_suppressed(i);
                    let has_cursor = !wants_default
                        && std::iter::successors(Some(i), |&p| self.tree.nodes[p].parent())
                            .filter(|&p| p == i || self.is_disabled_control(p))
                            .any(|p| {
                                let n = &self.tree.nodes[p];
                                n.handlers.cursor.is_some()
                                    || n.text().is_some_and(|t| {
                                        t.selectable && !t.redacted && t.flags.has(crate::el::TextFlags::SELECTABLE_CURSOR)
                                    })
                            });
                    if wants_default || has_cursor {
                        cache.entries.push((k as u32, i as u32, true));
                    }
                } else if self.tree.has_explicit_cursor
                    && Self::is_handlerless_explicit_cursor(&self.tree.nodes[i])
                    && (!self.tree.has_disabled || !self.node_disabled(i))
                {
                    cache.entries.push((k as u32, i as u32, false));
                }
            }
            cache.stamp = Some(stamp);
            #[cfg(any(test, feature = "test-helpers"))]
            { cache.rebuilds += 1; }
        }
        let cache = self.hit.disabled_cursor_cache.borrow();
        let mut ht_rank: Option<Option<usize>> = None;
        let mut base_rank: Option<Option<usize>> = None;
        for &(k, i, is_disabled) in cache.entries.iter().rev() {
            let (k, i) = (k as usize, i as usize);
            if Some(i) == hit_target { break; }
            if order.is_empty() && hit_target.is_some_and(|ht| i <= ht) { break; }
            if !is_disabled {
                let Some(base) = min_hit else { continue };
                if i == base || (order.is_empty() && i <= base) { continue; }
            }
            if self.subtree_exiting(i) || !self.allowed(i) {
                continue;
            }
            if is_disabled {
                let wants_default = has_default && !self.disabled_cursor_suppressed(i);
                if !wants_default && self.disabled_control_explicit_cursor(i).is_none() {
                    continue;
                }
            } else if self.explicit_cursor(i).is_none() {
                continue;
            }
            if self.cursor_node_visible_at(i, x, y) {
                if let Some(ht) = hit_target && !order.is_empty() {
                    let rank = *ht_rank.get_or_insert_with(|| order.iter().rposition(|&idx| idx as usize == ht));
                    if rank.is_some_and(|r| k <= r) {
                        break;
                    }
                }
                if !is_disabled
                    && hit_target.is_none()
                    && let Some(base) = base_hit
                    && !order.is_empty()
                {
                    let rank = *base_rank.get_or_insert_with(|| order.iter().rposition(|&idx| idx as usize == base));
                    if rank.is_some_and(|r| k <= r) {
                        continue;
                    }
                }
                return Some(i);
            }
        }
        hit_target
    }

    /// Whether node `i` is drawn, visible (or hover-group-revealed at `(x, y)`), and contains
    /// window point `(x, y)` after ancestor clips and turned layers.
    fn cursor_node_visible_at(&self, i: usize, x: f32, y: f32) -> bool {
        let Some(h) = self.paint.inh_scratch.get(i) else { return false };
        if h.anchor_hidden() {
            return false;
        }
        if h.opacity <= 0.001 {
            if self.paint.inh_mod_of(h).hit_opacity <= 0.001 {
                return false;
            }
            let c = self.paint.inh_cold_of(h);
            if c.group_hidden && !contains(self.offset_rect_for_presented(i, c.group_rect), x, y) {
                return false;
            }
        }
        self.node_contains(i, x, y)
    }

    /// The element a press, hover or drag at (x, y) goes to. Selectable text passes them to the
    /// nearest ancestor that handles them (a clickable or draggable row), unless the text has
    /// its own handlers or the point is on one of its links; selecting goes on beside that
    /// (`selectable_at`).
    fn resolve_selectable_target(&self, i: usize, x: f32, y: f32) -> usize {
        let n = &self.tree.nodes[i];
        if !self.is_selectable(i) || n.has_primary_handler() || self.link_at(i, x, y).is_some() { return i; }
        let handles = |n: &Node| n.has_primary_handler() || n.focus.enabled;
        let mut p = n.parent();
        while let Some(a) = p {
            if self.subtree_exiting(a) || !self.allowed(a) || self.tree.nodes[a].handlers.modal.is_some() { break; }
            if handles(&self.tree.nodes[a]) {
                // A `claims_drag_axis` container leaves selectable text to select under a mouse
                // and only claims a finger past touch slop.
                if self.tree.nodes[a].handlers.claims_drag_axis.is_some()
                    && self.drags_with(a, crate::PointerButton::Primary)
                {
                    break;
                }
                return a;
            }
            p = self.tree.nodes[a].parent();
        }
        i
    }

    #[doc(hidden)] pub fn primary_target(&self, x: f32, y: f32) -> Option<usize> {
        let i = self.top_target(x, y)?;
        Some(self.resolve_selectable_target(i, x, y))
    }

    /// Whether node `i` owns primary clicks at `(x, y)` so a modified press over it must not fall
    /// through to an ancestor's [`crate::El::on_press_with`].
    fn owns_primary_press_at(&self, i: usize, x: f32, y: f32) -> bool {
        let n = &self.tree.nodes[i];
        n.handlers.get().is_some_and(|h| {
            h.on_press.is_some()
                || h.on_double_press.is_some()
                || h.on_drag.is_some()
                || h.drag_out.is_some()
                || h.app_drag.is_some()
                || h.pointer_lock.is_some()
                || h.has_long_press()
                || h.modal.is_some()
        }) || (!n.is_delegated_text_provider() && (n.input.is_some() || n.role() == "textbox"))
            || (n.role() == "button" && n.vis_flags.hit())
            || n.window_drag() != crate::el::WindowDrag::None
            || self.is_line_widget_child(i)
            || self.link_at(i, x, y).is_some()
    }

    /// The innermost live, enabled element under `(x, y)` whose [`crate::El::on_press_with`]
    /// matches the currently held modifiers, stopping at any intervening primary-press owner,
    /// modal boundary, exiting/disallowed node, or disabled control.
    #[doc(hidden)] pub fn modified_press_target(&self, x: f32, y: f32) -> Option<usize> {
        let held_mods = self.kbd.held_mods;
        let platform = self.kbd.key_platform;
        if crate::edit::held(held_mods, platform) == 0 {
            return None;
        }
        let mut cur = self.top_hit(x, y);
        while let Some(i) = cur {
            if self.subtree_exiting(i) || !self.allowed(i) || self.node_disabled(i) {
                return None;
            }
            let n = &self.tree.nodes[i];
            if n.handlers
                .get()
                .and_then(|h| h.matching_modified_press(held_mods, platform))
                .is_some()
            {
                return Some(i);
            }
            if self.owns_primary_press_at(i, x, y) {
                return None;
            }
            cur = n.parent();
        }
        None
    }

    /// The hovered primary target at `(x, y)` (for `on_hover` and `focus_highlight`), gated
    /// against `top_hover_hit` to match CSS `:hover` occlusion: any overlying `.hit()` cover
    /// blocks targets beneath it, while layers marked `El::hover_passes_below` let hover pass.
    /// `top` is the `top_hover_hit` at `(x, y)`.
    #[doc(hidden)] pub fn hover_target(&self, top: Option<usize>, x: f32, y: f32) -> Option<usize> {
        let top = top?;
        let i = if !self.tree.nodes[top].focus.hover_below && self.is_primary_target_at(top, x, y) {
            top
        } else if !self.paint.has_active_retained_layers() {
            self.find_packed_primary_hit_at(x, y, true)?
        } else {
            self.find_hit_at(x, y, |id, r| {
                if !self.hit_contains(id, r, x, y) { return None; }
                let i = *self.tree.node_index.get(&id)?;
                (!self.tree.nodes[i].focus.hover_below && self.is_primary_target_at(i, x, y)).then_some(i)
            })?
        };
        let h = self.resolve_selectable_target(i, x, y);
        (self.node_holds(h, top) || self.node_holds(top, h)).then_some(h)
    }

    /// A focusable scroll region, which a press on plain content inside it focuses, as a web
    /// page focuses a `tabIndex` scroller.
    #[doc(hidden)] pub fn focuses_on_click(&self, i: usize) -> bool {
        self.tree.nodes[i].scroll.is_some()
            && self.tree.nodes[i].focus.enabled
            && self.allows_press_focus(&self.tree.nodes[i])
    }

    /// The focusable scroll region a press at (x, y) lands in beneath `layer`
    /// (`El::press_focuses_below`): the topmost element there outside the layer, or the nearest
    /// region holding it.
    #[doc(hidden)] pub fn scroll_region_below(&self, layer: usize, x: f32, y: f32) -> Option<usize> {
        let in_layer = |i: usize| std::iter::successors(Some(i), |&p| self.tree.nodes[p].parent()).any(|p| p == layer);
        let under = self.top_hit_where(x, y, |i| !in_layer(i))?;
        std::iter::successors(Some(under), |&p| self.tree.nodes[p].parent()).find(|&p| self.focuses_on_click(p) && self.can_focus(p))
    }

    /// The selectable text under (x, y), if it's the topmost thing there that takes input.
    #[doc(hidden)] pub fn selectable_at(&self, x: f32, y: f32) -> Option<usize> {
        self.top_target(x, y).filter(|&i| self.is_selectable(i))
    }

    /// The node at `path`, unless it is on its way out.
    #[doc(hidden)] pub fn live_index(&self, path: &str) -> Option<usize> {
        self.tree.find_path(path, |i| !self.subtree_exiting(i))
    }

    #[doc(hidden)] pub fn in_viewport(&self, x: f32, y: f32) -> bool {
        contains([0.0, 0.0, self.viewport.0, self.viewport.1], x, y)
    }
}

/// Whether `(x, y)` lies inside the horizontal parallelogram inscribed in `box_edges`
/// (`[x0, y0, x1, y1]`) for `slant = tan(radians)` (positive leans top right; narrow boxes clamp
/// the lean to the box's width, matching `clip.wgsl` `sd_slanted`).
#[inline]
fn slant_contains(box_edges: [f32; 4], slant: f32, x: f32, y: f32) -> bool {
    if slant == 0.0 { return true; }
    let (hx, hy) = ((box_edges[2] - box_edges[0]) * 0.5, (box_edges[3] - box_edges[1]) * 0.5);
    if hx <= 0.0 || hy <= 0.0 { return false; }
    let t = slant.clamp(-(hx / hy), hx / hy);
    let inner_hx = (hx - t.abs() * hy).max(0.0);
    ((x - (box_edges[0] + hx)) + t * (y - (box_edges[1] + hy))).abs() <= inner_hx
}
