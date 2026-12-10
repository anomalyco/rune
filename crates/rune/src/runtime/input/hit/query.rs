//! Hit-test coordinate mapping, target resolution, modal isolation, overlay occlusion and cursor
//! hit testing.
use std::ops::ControlFlow;

use super::grid::conservative_turned_bbox;
use super::*;

#[inline]
fn union_rect(acc: &mut Option<[f32; 4]>, r: [f32; 4]) {
    *acc = Some(match *acc {
        None => r,
        Some(a) => [a[0].min(r[0]), a[1].min(r[1]), a[2].max(r[2]), a[3].max(r[3])],
    });
}

#[inline]
fn rect_inside(inner: [f32; 4], outer: [f32; 4]) -> bool {
    inner.iter().all(|v| v.is_finite())
        && inner[0] >= outer[0]
        && inner[1] >= outer[1]
        && inner[2] <= outer[2]
        && inner[3] <= outer[3]
}

impl RuntimeCore {
    /// Node `i`'s edges as drawn this frame (points, x0 y0 x1 y1), or its layout box before
    /// it draws.
    pub(in crate::runtime) fn drawn_edges(&self, i: usize) -> [f32; 4] {
        self.offset_rect_for_presented(i, self.paint.drawn.get(i).map_or_else(|| self.target_box_in_window(i), |d| [d[0], d[1], d[0] + d[2], d[1] + d[3]]))
    }

    /// Window point (x, y) as node `i`'s handlers see it.
    pub(crate) fn pointer_event(&self, i: usize, x: f32, y: f32) -> PointerEvent {
        let r = self.tree.nodes[i].target;
        let [lx, ly] = self.to_local(i, x, y);
        PointerEvent {
            x: lx,
            y: ly,
            w: (r[2] - r[0]).max(0.0),
            h: (r[3] - r[1]).max(0.0),
            window_x: x,
            window_y: y,
            pressing: self.pointer.any_button_down(),
            telemetry: self.pointer.current_telemetry(),
        }
    }

    /// Window point (x, y) in node `i`'s own layout points: from its top-left as drawn, divided
    /// by the scale it draws at, so it follows scrolling, `live_offset`, `live_scale`,
    /// `El::scale` and `El::rotate`. From its layout box before it draws.
    pub(crate) fn to_local(&self, i: usize, x: f32, y: f32) -> [f32; 2] {
        let Some(d) = self.paint.drawn.get(i) else {
            let t = self.target_box_in_window(i);
            return [x - t[0], y - t[1]];
        };
        let k = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4);
        if self.paint.turn_scratch.is_empty() || self.turn_of(i).is_none() {
            let [ox, oy] = self.presented_origin_for(i, d[0], d[1]); return [(x - ox) / k, (y - oy) / k];
        }
        let (b, ux, uy) = self.unturned_box_and_point(i, x, y);
        [(ux - b[0]) / k, (uy - b[1]) / k]
    }

    /// The turn node `i` draws inside (`Inh::turn` is 1-based, 0 for none).
    pub(in crate::runtime) fn turn_of(&self, i: usize) -> Option<Turn> {
        self.paint.inh_scratch.get(i).and_then(|h| h.turn.checked_sub(1)).and_then(|k| self.paint.turn_scratch.get(k as usize)).copied()
    }

    /// Node `i`'s unturned border box (points, x0 y0 x1 y1) and window point (x, y) unturned into
    /// that layer's points.
    pub(in crate::runtime) fn unturned_box_and_point(&self, i: usize, x: f32, y: f32) -> ([f32; 4], f32, f32) {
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
    pub(in crate::runtime) fn hit_contains(&self, id: NodeId, r: [f32; 4], x: f32, y: f32) -> bool {
        if self.paint.turn_scratch.is_empty() {
            return contains(r, x, y)
                && self.tree.node_index.get(&id).is_none_or(|&i| self.slant_contains_node(i, x, y));
        }
        self.hit_contains_turned(id, r, x, y)
    }

    #[cold]
    #[inline(never)]
    fn hit_contains_turned(&self, id: NodeId, r: [f32; 4], x: f32, y: f32) -> bool {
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

    pub(in crate::runtime) fn hit_screen_rect(&self, id: NodeId, r: [f32; 4]) -> [f32; 4] {
        if self.paint.turn_scratch.is_empty() {
            return r;
        }
        let Some(&i) = self.tree.node_index.get(&id) else { return r };
        let Some(t) = self.turn_of(i) else {
            return r;
        };
        if t.is_singular() { return [0.0; 4]; }
        let s = self.env.scale;
        let b = t.bbox(r.map(|v| v * s)).map(|v| v / s);
        let c = t.outer_clip.map(|v| v / s);
        intersect(b, c)
    }

    pub(in crate::runtime) fn node_contains(&self, i: usize, x: f32, y: f32) -> bool {
        if !self.paint.turn_scratch.is_empty()
            && let Some(turn_k) = self.paint.inh_scratch.get(i).map(|h| h.turn).filter(|&k| k != 0)
            && let Some(&t) = self.paint.turn_scratch.get(turn_k as usize - 1)
            && let Some(&(b, _)) = self.paint.unturned_drawn.get(i)
        {
            let s = self.env.scale;
            if !contains(t.outer_clip.map(|v| v / s), x, y) {
                return false;
            }
            let lc = self.tree.nodes[i].parent()
                .filter(|&p| self.paint.inh_scratch.get(p).is_some_and(|h| h.turn == turn_k))
                .and_then(|p| self.paint.unturned_drawn.get(p))
                .map_or(NO_CLIP, |u| u.1)
                .map(|v| v / s);
            let b = if self.tree.has_hover_scale || self.tree.has_group_scale {
                self.unscale_hover_rect_from(Some(i), b, turn_k)
            } else { b };
            let shown = intersect(b, lc);
            let Some([ux, uy]) = t.unturn([x * s, y * s]).map(|p| p.map(|v| v / s)) else { return false };
            return contains(shown, ux, uy) && slant_contains(b, self.tree.nodes[i].vis.slant, ux, uy);
        }
        let k = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4);
        let s = self.env.scale;
        let edges = if self.tree.has_hover_scale || self.tree.has_group_scale {
            self.unscale_hover_rect_from(Some(i), self.drawn_edges(i), 0)
        } else { self.drawn_edges(i) };
        let r = crate::runtime::paint::content::clip::expand_text_line_layout_x(&self.tree.nodes[i], self.tree.tables.node_inset(&self.tree.nodes[i]), edges.map(|v| v * s), k, s).map(|v| v / s);
        let c = self.presented_clip_for(i, self.tree.nodes[i].parent().and_then(|p| self.paint.inh_scratch.get(p)).map_or(NO_CLIP, |h| h.clip).map(|v| v / s), false);
        let shown = intersect(r, c);
        contains(shown, x, y) && slant_contains(r, self.tree.nodes[i].vis.slant, x, y)
    }

    /// Conservative upright screen-space bounding rect of node `i`, plus whether the rect matches
    /// [`Self::node_contains`] exactly (unturned, unslanted, finite). `None` when empty or `NaN`.
    pub(in crate::runtime) fn node_conservative_screen_rect(&self, i: usize) -> Option<([f32; 4], bool)> {
        let s = self.env.scale;
        if !self.paint.turn_scratch.is_empty()
            && let Some(turn_k) = self.paint.inh_scratch.get(i).map(|h| h.turn).filter(|&k| k != 0)
            && let Some(&t) = self.paint.turn_scratch.get(turn_k as usize - 1)
            && let Some(&(b, _)) = self.paint.unturned_drawn.get(i)
        {
            let lc = self.tree.nodes[i].parent()
                .filter(|&p| self.paint.inh_scratch.get(p).is_some_and(|h| h.turn == turn_k))
                .and_then(|p| self.paint.unturned_drawn.get(p))
                .map_or(NO_CLIP, |u| u.1)
                .map(|v| v / s);
            let b = if self.tree.has_hover_scale || self.tree.has_group_scale {
                self.unscale_hover_rect_from(Some(i), b, turn_k)
            } else { b };
            let shown = intersect(b, lc);
            let r = conservative_turned_bbox(t, shown, s);
            return (r[0] < r[2] && r[1] < r[3]).then_some((r, false));
        }
        let k = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4);
        let edges = if self.tree.has_hover_scale || self.tree.has_group_scale {
            self.unscale_hover_rect_from(Some(i), self.drawn_edges(i), 0)
        } else { self.drawn_edges(i) };
        let r = crate::runtime::paint::content::clip::expand_text_line_layout_x(&self.tree.nodes[i], self.tree.tables.node_inset(&self.tree.nodes[i]), edges.map(|v| v * s), k, s).map(|v| v / s);
        let c = self.presented_clip_for(i, self.tree.nodes[i].parent().and_then(|p| self.paint.inh_scratch.get(p)).map_or(NO_CLIP, |h| h.clip).map(|v| v / s), false);
        let shown = intersect(r, c);
        if !(shown[0] < shown[2] && shown[1] < shown[3]) {
            return None;
        }
        let exact = self.tree.nodes[i].vis.slant == 0.0 && shown.iter().all(|v| v.is_finite());
        Some((shown, exact))
    }

    #[inline]
    fn modal_geom_stamp(&self) -> Option<crate::runtime::focus::ModalGeomStamp> {
        let n = self.tree.nodes.len();
        (self.tree.built
            && self.paint.drawn.len() == n
            && self.paint.inh_scratch.len() == n
            && (self.paint.drawn_scale.is_empty() || self.paint.drawn_scale.len() == n))
            .then_some(crate::runtime::focus::ModalGeomStamp {
                nodes_gen: self.tree.nodes_gen(),
                node_count: n,
                grid_seq: self.hit.grid_seq(),
                live_layout_gen: self.frame.live_layout_gen,
                scale_bits: self.env.scale.to_bits(),
                turn_len: self.paint.turn_scratch.len(),
            })
    }

    pub(in crate::runtime) fn screen_clip_of_parent(&self, parent: Option<usize>) -> [f32; 4] {
        screen_clip_of(parent, &self.paint.inh_scratch, &self.paint.turn_scratch)
    }

    /// Unmounted in this commit (an instant removal), though still listed until the next.
    pub(in crate::runtime) fn subtree_unmounted(&self, mut i: usize) -> bool {
        loop {
            if !self.scene.contains(self.tree.nodes[i].id) { return true; }
            let Some(parent) = self.tree.nodes[i].parent() else { return false };
            i = parent;
        }
    }

    #[inline]
    pub(crate) fn is_exiting(&self, id: NodeId) -> bool {
        !self.scene.exiting().is_empty() && matches!(self.scene.phase(id), Some(PresencePhase::Exiting { .. }))
    }

    /// The single reachable editor in a textbox. Only resolve descendants on presses;
    /// hover hit testing and cursor updates use the container's role directly.
    pub(in crate::runtime) fn textbox_input(&self, i: usize) -> Option<usize> {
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
    pub(in crate::runtime) fn top_hit(&self, x: f32, y: f32) -> Option<usize> {
        if self.modal_blocking_point(x, y).is_some() { return None; }
        self.top_hit_where(x, y, |_| true)
    }

    /// Queues `Action::PointerMove` for every allowed ancestor of `top` (including `top`) whose
    /// hit rect contains `(x, y)` and carries `El::on_pointer_move`, in ascending paint order.
    pub(in crate::runtime) fn queue_pointer_move_hits(&mut self, x: f32, y: f32, top: usize) {
        if self.tree.fresh_input_indices().is_some_and(|idx| !idx.has_pointer_move) {
            return;
        }
        let mut matched = Vec::new();
        self.for_each_hit_at(x, y, |id, rect| {
            if self.hit_contains(id, rect, x, y)
                && let Some(&i) = self.tree.node_index.get(&id)
                && self.allowed(i)
                && self.tree.nodes[i].handlers.get().is_some_and(|h| h.on_pointer_move.is_some())
                && self.node_holds(i, top)
            {
                matched.push(i);
            }
        });
        for i in matched {
            let point = self.pointer_event(i, x, y);
            self.frame.queue.push(Action::PointerMove(self.tree.nodes[i].path.to_string(), point));
        }
    }

    /// Whether a `Ctrl` + primary press at view point `(x, y)` stays a primary press on macOS
    /// ([`crate::El::control_click_presses`]): true when the topmost live, allowed hit target at
    /// `(x, y)` or an ancestor up to an enclosing modal opted in.
    pub(crate) fn control_click_presses_at(&self, x: f32, y: f32) -> bool {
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
    pub(in crate::runtime) fn top_hover_hit(&self, x: f32, y: f32) -> Option<usize> {
        if self.modal_blocking_point(x, y).is_some() { return None; }
        self.top_hit_where(x, y, |i| !self.tree.nodes[i].focus.hover_below)
    }

    /// [`Self::top_hit`] taking only elements `accept` allows (without checking modal backdrop
    /// occlusion; used internally by modal point queries).
    #[inline]
    fn top_hit_where(&self, x: f32, y: f32, accept: impl Fn(usize) -> bool) -> Option<usize> {
        self.find_hit_at(x, y, |id, r| {
            if !self.hit_contains(id, r, x, y) { return None; }
            let i = *self.tree.node_index.get(&id)?;
            (!self.subtree_exiting(i) && self.allowed(i) && accept(i)).then_some(i)
        })
    }

    /// Whether `(x, y)` lies inside modal layer `layer`'s own live surface (either a live hit
    /// target in `layer.own`, or the geometry of a live, authored-opaque member covering frame 0
    /// of a default opacity entrance fade).
    fn point_in_modal_layer(&self, layer: &crate::runtime::focus::ActiveModal, fresh_scope: bool, x: f32, y: f32) -> bool {
        let in_own = |j: usize| layer.own.get(j).copied().unwrap_or(false) && self.allowed(j);
        if self.top_hit_where(x, y, in_own).is_some() {
            return true;
        }
        if !fresh_scope {
            return (0..self.tree.nodes.len()).any(|j| {
                in_own(j)
                    && !self.subtree_exiting(j)
                    && (j == layer.index || self.tree.nodes[j].above.is_some()
                        || self.tree.nodes[j].is_portal_surface()
                        || self.tree.nodes[j].handlers.get().is_some_and(crate::el::Handlers::takes_hit)
                        || self.tree.nodes[j].focus.get().is_some_and(|f| f.enabled))
                    && self.authored_opaque(j)
                    && self.node_contains(j, x, y)
            });
        }
        let root_ok = layer.index < self.tree.nodes.len()
            && in_own(layer.index)
            && !self.subtree_exiting(layer.index)
            && self.authored_opaque(layer.index);
        if root_ok && self.node_contains(layer.index, x, y) {
            return true;
        }
        if layer.surface_nodes.is_empty() {
            return false;
        }
        let check = |j: usize| {
            in_own(j) && !self.subtree_exiting(j) && self.authored_opaque(j) && self.node_contains(j, x, y)
        };
        if let Some(stamp) = self.modal_geom_stamp() {
            let needs_rebuild = layer.geom_cache.borrow().surface_stamp != Some(stamp);
            if needs_rebuild {
                let root_exact = root_ok
                    .then(|| self.node_conservative_screen_rect(layer.index))
                    .flatten()
                    .and_then(|(r, exact)| exact.then_some(r));
                let mut cache = layer.geom_cache.borrow_mut();
                cache.surface_overflow.clear();
                let mut bbox: Option<[f32; 4]> = None;
                for &j in &layer.surface_nodes {
                    if !self.authored_opaque(j) { continue; }
                    let Some((rj, _)) = self.node_conservative_screen_rect(j) else { continue };
                    if root_exact.is_some_and(|rm| rect_inside(rj, rm)) { continue; }
                    union_rect(&mut bbox, rj);
                    cache.surface_overflow.push(j);
                }
                cache.surface_overflow_bbox = bbox.unwrap_or([0.0; 4]);
                cache.surface_root_covered = root_exact.is_some();
                cache.surface_stamp = Some(stamp);
                #[cfg(test)]
                { cache.surface_rebuilds += 1; }
            }
            let cache = layer.geom_cache.borrow();
            if !cache.surface_root_covered || root_ok {
                if cache.surface_overflow.is_empty() || !contains(cache.surface_overflow_bbox, x, y) {
                    return false;
                }
                return cache.surface_overflow.iter().copied().any(check);
            }
        }
        layer.surface_nodes.iter().copied().any(check)
    }

    /// Whether `(x, y)` falls inside `layer`'s isolated host container (or an overflowing child or
    /// popover belonging to that host outside the modal).
    fn point_in_host(&self, layer: &crate::runtime::focus::ActiveModal, fresh_scope: bool, x: f32, y: f32) -> bool {
        let Some(host_nodes) = &layer.host_nodes else { return true; };
        let Some(h) = layer.host else { return true; };
        let host_opaque = h < self.tree.nodes.len() && self.authored_opaque(h);
        if host_opaque && self.node_contains(h, x, y) {
            return true;
        }
        if !fresh_scope {
            return (0..self.tree.nodes.len()).any(|j| {
                host_nodes.get(j).copied().unwrap_or(false)
                    && !self.subtree_exiting(j) && !self.tree.nodes[j].above.as_ref().is_some_and(|a| a.backdrop)
                    && self.authored_opaque(j)
                    && self.node_contains(j, x, y)
            });
        }
        if layer.host_surface_nodes.is_empty() {
            return false;
        }
        let check = |j: usize| !self.subtree_exiting(j) && self.authored_opaque(j) && self.node_contains(j, x, y);
        if let Some(stamp) = self.modal_geom_stamp() {
            let needs_rebuild = layer.geom_cache.borrow().host_stamp != Some(stamp);
            if needs_rebuild {
                let host_exact = host_opaque
                    .then(|| self.node_conservative_screen_rect(h))
                    .flatten()
                    .and_then(|(r, exact)| exact.then_some(r));
                let mut cache = layer.geom_cache.borrow_mut();
                cache.host_overflow.clear();
                let mut bbox: Option<[f32; 4]> = None;
                for &j in &layer.host_surface_nodes {
                    if !self.authored_opaque(j) { continue; }
                    let Some((rj, _)) = self.node_conservative_screen_rect(j) else { continue };
                    if host_exact.is_some_and(|rh| rect_inside(rj, rh)) { continue; }
                    union_rect(&mut bbox, rj);
                    cache.host_overflow.push(j);
                }
                cache.host_overflow_bbox = bbox.unwrap_or([0.0; 4]);
                cache.host_stamp = Some(stamp);
                #[cfg(test)]
                { cache.host_rebuilds += 1; }
            }
            let cache = layer.geom_cache.borrow();
            if cache.host_overflow.is_empty() || !contains(cache.host_overflow_bbox, x, y) {
                return false;
            }
            return cache.host_overflow.iter().copied().any(check);
        }
        layer.host_surface_nodes.iter().copied().any(check)
    }

    /// The innermost active modal whose isolation blocks `(x, y)`, if any: outside a whole-window
    /// modal, or inside a host-scoped modal's host container outside that modal's own surface.
    pub(in crate::runtime) fn modal_blocking_point(&self, x: f32, y: f32) -> Option<usize> {
        let scope = self.kbd.modal_scope.as_ref()?;
        let len = self.tree.nodes.len();
        let fresh = scope.nodes_gen == self.tree.nodes_gen() && scope.members.len() == len;
        let mut top_allowed: Option<Option<usize>> = None;
        for layer in scope.layers.iter().rev() {
            if layer.index >= len { continue; }
            if let Some(Some(t)) = top_allowed
                && layer.own.get(t).copied().unwrap_or(false)
            {
                return None;
            }
            if self.point_in_modal_layer(layer, fresh, x, y) {
                return None;
            }
            let Some(host) = layer.host else {
                return Some(layer.index);
            };
            // A live element painted above `host` (neither inside `host` nor an ancestor behind
            // `host`, e.g. a global overlay overlapping the pane) is not blocked by `host`'s modal.
            let top = *top_allowed.get_or_insert_with(|| self.top_hit_where(x, y, |_| true));
            if let Some(t) = top
                && !layer.host_nodes.as_ref().is_some_and(|hn| hn.get(t).copied().unwrap_or(false))
                && !self.node_holds(t, host)
            {
                continue;
            }
            if self.point_in_host(layer, fresh, x, y) {
                return Some(layer.index);
            }
        }
        None
    }

    /// Innermost active modal layer whose own surface contains `(x, y)`, if any.
    pub(in crate::runtime) fn modal_at_point(&self, x: f32, y: f32) -> Option<usize> {
        let scope = self.kbd.modal_scope.as_ref()?;
        let len = self.tree.nodes.len();
        let fresh = scope.nodes_gen == self.tree.nodes_gen() && scope.members.len() == len;
        scope.layers.iter().rev().find(|l| l.index < len && self.point_in_modal_layer(l, fresh, x, y)).map(|l| l.index)
    }

    /// Whether `(x, y)` lies inside any active modal's own live surface.
    pub(in crate::runtime) fn point_in_any_modal(&self, x: f32, y: f32) -> bool {
        self.modal_at_point(x, y).is_some()
    }

    /// Whether `(x, y)` falls inside a live, allowed, authored-opaque anchored overlay painted
    /// after `i` (covering frame 0 of an opacity entrance fade before wheel hits register).
    pub(in crate::runtime::input) fn covered_by_overlay_above(&self, i: usize, x: f32, y: f32) -> bool {
        let covers = |j: usize| {
            self.allowed(j)
                && !self.subtree_exiting(j)
                && !self.subtree_unmounted(j)
                && self.authored_opaque(j)
                && self.node_contains(j, x, y)
        };
        if let Some(indices) = self.tree.fresh_input_indices() {
            let start = indices.above_overlays.partition_point(|&j| j <= i);
            return indices.above_overlays[start..].iter().copied().any(covers);
        }
        (i + 1..self.tree.nodes.len()).any(|j| {
            self.tree.nodes[j].above.as_ref().is_some_and(|a| !a.backdrop) && covers(j)
        })
    }

    /// Whether node `j` and every ancestor have authored `El::opacity` above the hit threshold
    /// (independent of presence entrance fades).
    fn authored_opaque(&self, j: usize) -> bool {
        let nodes = &self.tree.nodes;
        j < nodes.len() && crate::runtime::input::focus::ancestor_indices(nodes, Some(j)).all(|k| nodes[k].vis.opacity > 0.001)
    }

    /// Whether node `i` is `target` or an ancestor of it.
    pub(in crate::runtime) fn node_holds(&self, i: usize, target: usize) -> bool {
        crate::runtime::input::focus::ancestor_indices(&self.tree.nodes, Some(target)).any(|p| p == i)
    }

    /// Whether node `i` is a direct [`El::line_widget`] child of a text field: presses in the
    /// widget gap belong to the widget (or its interactive descendants), never falling through to
    /// the enclosing text field's caret.
    #[inline]
    pub(in crate::runtime) fn is_line_widget_child(&self, i: usize) -> bool {
        self.tree.nodes[i].parent().is_some_and(|p| {
            self.tree.nodes[p].text().is_some_and(|t| !t.cold.line_widgets.is_empty())
        })
    }

    /// Whether node `i` is a live, allowed primary input target (selectable text included).
    fn is_primary_target(&self, i: usize) -> bool {
        let n = &self.tree.nodes[i];
        // A secondary-only child must not obscure primary input or background blur.
        !self.subtree_exiting(i) && self.allowed(i) && (n.has_primary_handler() || n.input.is_some() || n.role() == "textbox"
            || (n.role() == "button" && n.vis_flags.hit()) || n.window_drag() != crate::el::WindowDrag::None || n.focus.enabled || n.handlers.modal.is_some()
            || self.is_selectable(i)
            || self.is_line_widget_child(i)
            || (n.text().is_some_and(|t| !t.cold.links.is_empty()) && !self.node_disabled(i)))
    }

    #[inline]
    fn top_target_unblocked(&self, x: f32, y: f32) -> Option<usize> {
        self.find_hit_at(x, y, |id, r| {
            if !self.hit_contains(id, r, x, y) { return None; }
            let i = *self.tree.node_index.get(&id)?;
            self.is_primary_target(i).then_some(i)
        })
    }

    /// The topmost element under (x, y) that takes primary input, selectable text included.
    pub(in crate::runtime) fn top_target(&self, x: f32, y: f32) -> Option<usize> {
        if self.modal_blocking_point(x, y).is_some() { return None; }
        self.top_target_unblocked(x, y)
    }

    /// The element under (x, y) that chooses the pointer's cursor: the topmost live, allowed hit
    /// target painted above any primary target that sets a cursor (itself or on an ancestor not
    /// also enclosing the primary target), else the topmost primary target—overridden in paint
    /// order by a live, visible disabled control (when [`Cx::disabled_cursor`] applies or the
    /// control sets an explicit [`El::cursor`]) or, when a hit target lies beneath `(x, y)`, by an
    /// enabled handler-less element with an explicit [`El::cursor`] painted above it.
    pub(in crate::runtime) fn cursor_target(&self, x: f32, y: f32) -> Option<usize> {
        if self.modal_blocking_point(x, y).is_some() { return None; }
        let primary = self.top_target_unblocked(x, y);
        let shared_ancestor = |a: usize| primary.is_some_and(|p| self.node_holds(a, p));
        let mut hit_target = primary;
        let mut base_hit: Option<usize> = None;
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
                    && !cache.entries.iter().all(|&(k, i, _)| order.get(k as usize).copied() == Some(i as usize)))
        };
        if needs_rebuild {
            let mut cache = self.hit.disabled_cursor_cache.borrow_mut();
            cache.entries.clear();
            let count = if order.is_empty() { self.tree.nodes.len() } else { order.len() };
            for k in 0..count {
                let i = if order.is_empty() { k } else { order[k] };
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
            #[cfg(test)]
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
                    let rank = *ht_rank.get_or_insert_with(|| order.iter().rposition(|&idx| idx == ht));
                    if rank.is_some_and(|r| k <= r) {
                        break;
                    }
                }
                if !is_disabled
                    && hit_target.is_none()
                    && let Some(base) = base_hit
                    && !order.is_empty()
                {
                    let rank = *base_rank.get_or_insert_with(|| order.iter().rposition(|&idx| idx == base));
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
            if h.hit_opacity <= 0.001 {
                return false;
            }
            let c = self.paint.inh_cold_of(h);
            if c.group_hidden && !contains(c.group_rect, x, y) {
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

    pub(in crate::runtime) fn primary_target(&self, x: f32, y: f32) -> Option<usize> {
        let i = self.top_target(x, y)?;
        Some(self.resolve_selectable_target(i, x, y))
    }

    /// The hovered primary target at `(x, y)` (for `on_hover` and `focus_highlight`), gated
    /// against `top_hover_hit` to match CSS `:hover` occlusion: any overlying `.hit()` cover
    /// blocks targets beneath it, while layers marked `El::hover_passes_below` let hover pass.
    /// `top` is the `top_hover_hit` at `(x, y)`.
    pub(in crate::runtime) fn hover_target(&self, top: Option<usize>, x: f32, y: f32) -> Option<usize> {
        let top = top?;
        let i = self.find_hit_at(x, y, |id, r| {
            if !self.hit_contains(id, r, x, y) { return None; }
            let i = *self.tree.node_index.get(&id)?;
            (!self.tree.nodes[i].focus.hover_below && self.is_primary_target(i)).then_some(i)
        })?;
        let h = self.resolve_selectable_target(i, x, y);
        (self.node_holds(h, top) || self.node_holds(top, h)).then_some(h)
    }

    /// A focusable scroll region, which a press on plain content inside it focuses, as a web
    /// page focuses a `tabIndex` scroller.
    pub(in crate::runtime) fn focuses_on_click(&self, i: usize) -> bool {
        self.tree.nodes[i].scroll.is_some()
            && self.tree.nodes[i].focus.enabled
            && self.allows_press_focus(&self.tree.nodes[i])
    }

    /// The focusable scroll region a press at (x, y) lands in beneath `layer`
    /// (`El::press_focuses_below`): the topmost element there outside the layer, or the nearest
    /// region holding it.
    pub(in crate::runtime) fn scroll_region_below(&self, layer: usize, x: f32, y: f32) -> Option<usize> {
        let in_layer = |i: usize| std::iter::successors(Some(i), |&p| self.tree.nodes[p].parent()).any(|p| p == layer);
        let under = self.find_hit_at(x, y, |id, r| {
            if !self.hit_contains(id, r, x, y) { return None; }
            let i = *self.tree.node_index.get(&id)?;
            (!in_layer(i) && !self.subtree_exiting(i) && self.allowed(i)).then_some(i)
        })?;
        std::iter::successors(Some(under), |&p| self.tree.nodes[p].parent()).find(|&p| self.focuses_on_click(p) && self.can_focus(p))
    }

    /// The selectable text under (x, y), if it's the topmost thing there that takes input.
    pub(in crate::runtime) fn selectable_at(&self, x: f32, y: f32) -> Option<usize> {
        self.top_target(x, y).filter(|&i| self.is_selectable(i))
    }

    /// The node at `path`, unless it is on its way out.
    pub(crate) fn live_index(&self, path: &str) -> Option<usize> {
        self.tree.find_path(path, |i| !self.subtree_exiting(i))
    }

    pub(in crate::runtime) fn in_viewport(&self, x: f32, y: f32) -> bool {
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
