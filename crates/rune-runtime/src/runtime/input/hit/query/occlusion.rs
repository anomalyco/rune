//! Modal isolation and occlusion by anchored overlays during hit testing.

use super::{RuntimeCore, contains};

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
    #[inline]
    fn modal_geom_stamp(&self) -> Option<crate::runtime::focus::ModalGeomStamp> {
        let cap = self.tree.slot_cap();
        (self.tree.built
            && !self.paint.spatial.is_active()
            && self.paint.drawn.len() == cap
            && self.paint.inh_scratch.len() == cap
            && (self.paint.drawn_scale.is_empty() || self.paint.drawn_scale.len() == cap))
            .then_some(crate::runtime::focus::ModalGeomStamp {
                nodes_gen: self.tree.nodes_gen(),
                node_count: self.tree.live_len(),
                grid_seq: self.hit.grid_seq(),
                live_layout_gen: self.frame.live_layout_gen,
                scale_bits: self.env.scale.to_bits(),
                turn_len: self.paint.turn_scratch.len(),
            })
    }

    #[cold] #[inline(never)]
    fn collect_overflow_nodes(&self, nodes: &[usize], root_exact: Option<[f32; 4]>, out: &mut Vec<usize>) -> [f32; 4] {
        out.clear();
        let mut bbox: Option<[f32; 4]> = None;
        for &j in nodes {
            if !self.authored_opaque(j) { continue; }
            let Some((rj, _)) = self.node_conservative_screen_rect(j) else { continue };
            if root_exact.is_some_and(|rm| rect_inside(rj, rm)) { continue; }
            union_rect(&mut bbox, rj);
            out.push(j);
        }
        bbox.unwrap_or([0.0; 4])
    }

    #[cold] #[inline(never)]
    fn rebuild_surface_overflow(
        &self,
        layer: &crate::runtime::focus::ActiveModal,
        root_ok: bool,
        stamp: crate::runtime::focus::ModalGeomStamp,
    ) {
        let root_exact = root_ok
            .then(|| self.node_conservative_screen_rect(layer.index))
            .flatten()
            .and_then(|(r, exact)| exact.then_some(r));
        let mut cache = layer.geom_cache.borrow_mut();
        let bbox = self.collect_overflow_nodes(&layer.surface_nodes, root_exact, &mut cache.surface_overflow);
        cache.surface_overflow_bbox = bbox;
        cache.surface_root_covered = root_exact.is_some();
        cache.surface_stamp = Some(stamp);
        #[cfg(any(test, feature = "test-helpers"))]
        { cache.surface_rebuilds += 1; }
    }

    #[cold] #[inline(never)]
    fn rebuild_host_overflow(
        &self,
        layer: &crate::runtime::focus::ActiveModal,
        host: usize,
        host_opaque: bool,
        stamp: crate::runtime::focus::ModalGeomStamp,
    ) {
        let host_exact = host_opaque
            .then(|| self.node_conservative_screen_rect(host))
            .flatten()
            .and_then(|(r, exact)| exact.then_some(r));
        let mut cache = layer.geom_cache.borrow_mut();
        let bbox = self.collect_overflow_nodes(&layer.host_surface_nodes, host_exact, &mut cache.host_overflow);
        cache.host_overflow_bbox = bbox;
        cache.host_stamp = Some(stamp);
        #[cfg(any(test, feature = "test-helpers"))]
        { cache.host_rebuilds += 1; }
    }

    #[cold] #[inline(never)]
    fn point_in_modal_layer_stale(&self, layer: &crate::runtime::focus::ActiveModal, x: f32, y: f32) -> bool {
        self.tree.walk_nodes().any(|(j, n)| {
            layer.own.get(j).copied().unwrap_or(false)
                && self.allowed(j)
                && !self.subtree_exiting(j)
                && (j == layer.index || n.above.is_some()
                    || n.is_portal_surface()
                    || n.handlers.get().is_some_and(crate::el::Handlers::takes_hit)
                    || n.focus.get().is_some_and(|f| f.enabled))
                && self.authored_opaque(j)
                && self.node_contains(j, x, y)
        })
    }

    #[cold] #[inline(never)]
    fn point_in_host_stale(&self, host_nodes: &[bool], x: f32, y: f32) -> bool {
        self.tree.walk_nodes().any(|(j, n)| {
            host_nodes.get(j).copied().unwrap_or(false)
                && !self.subtree_exiting(j) && !n.above.as_ref().is_some_and(|a| a.backdrop)
                && self.authored_opaque(j)
                && self.node_contains(j, x, y)
        })
    }

    #[cold] #[inline(never)]
    fn top_allowed_hit(&self, x: f32, y: f32) -> Option<usize> {
        self.top_hit_where(x, y, |_| true)
    }

    /// Whether `(x, y)` lies inside modal layer `layer`'s own live surface (either a live hit
    /// target in `layer.own`, or the geometry of a live, authored-opaque member covering frame 0
    /// of a default opacity entrance fade).
    #[inline(never)]
    fn point_in_modal_layer(&self, layer: &crate::runtime::focus::ActiveModal, fresh_scope: bool, x: f32, y: f32) -> bool {
        let in_own = |j: usize| layer.own.get(j).copied().unwrap_or(false) && self.allowed(j);
        if self.top_hit_where(x, y, in_own).is_some() { return true; }
        if !fresh_scope { return self.point_in_modal_layer_stale(layer, x, y); }
        let root_ok = self.tree.is_alive(layer.index)
            && in_own(layer.index)
            && !self.subtree_exiting(layer.index)
            && self.authored_opaque(layer.index);
        if root_ok && self.node_contains(layer.index, x, y) { return true; }
        if layer.surface_nodes.is_empty() { return false; }
        let check = |j: usize| {
            in_own(j) && !self.subtree_exiting(j) && self.authored_opaque(j) && self.node_contains(j, x, y)
        };
        if let Some(stamp) = self.modal_geom_stamp() {
            let needs_rebuild = layer.geom_cache.borrow().surface_stamp != Some(stamp);
            if needs_rebuild { self.rebuild_surface_overflow(layer, root_ok, stamp); }
            let cache = layer.geom_cache.borrow();
            if !cache.surface_root_covered || root_ok {
                if cache.surface_overflow.is_empty() || !contains(cache.surface_overflow_bbox, x, y) { return false; }
                return cache.surface_overflow.iter().copied().any(check);
            }
        }
        layer.surface_nodes.iter().copied().any(check)
    }

    /// Whether `(x, y)` falls inside `layer`'s isolated host container (or an overflowing child or
    /// popover belonging to that host outside the modal).
    #[inline(never)]
    fn point_in_host(&self, layer: &crate::runtime::focus::ActiveModal, fresh_scope: bool, x: f32, y: f32) -> bool {
        let Some(host_nodes) = &layer.host_nodes else { return true; };
        let Some(h) = layer.host else { return true; };
        let host_opaque = self.tree.is_alive(h) && self.authored_opaque(h);
        if host_opaque && self.node_contains(h, x, y) { return true; }
        if !fresh_scope { return self.point_in_host_stale(host_nodes, x, y); }
        if layer.host_surface_nodes.is_empty() { return false; }
        let check = |j: usize| !self.subtree_exiting(j) && self.authored_opaque(j) && self.node_contains(j, x, y);
        if let Some(stamp) = self.modal_geom_stamp() {
            let needs_rebuild = layer.geom_cache.borrow().host_stamp != Some(stamp);
            if needs_rebuild { self.rebuild_host_overflow(layer, h, host_opaque, stamp); }
            let cache = layer.geom_cache.borrow();
            if cache.host_overflow.is_empty() || !contains(cache.host_overflow_bbox, x, y) { return false; }
            return cache.host_overflow.iter().copied().any(check);
        }
        layer.host_surface_nodes.iter().copied().any(check)
    }

    /// Whether `(x, y)` lies on a live hit target or authored-opaque interactive/drag surface
    /// inside any modal-exempt chrome subtree (built-in frame chrome or `El::modal_exempt`).
    #[cold] #[inline(never)]
    fn point_in_modal_exempt(
        &self,
        scope: &crate::runtime::focus::ModalScope,
        fresh_scope: bool,
        x: f32,
        y: f32,
    ) -> bool {
        let Some(exempt) = scope.exempt.as_deref() else { return false };
        let in_exempt = |j: usize| exempt.get(j).copied().unwrap_or(false) && self.allowed(j);
        if self.top_hit_where(x, y, in_exempt).is_some() {
            return true;
        }
        let check = |j: usize| {
            in_exempt(j) && !self.subtree_exiting(j) && self.authored_opaque(j) && self.node_contains(j, x, y)
        };
        if fresh_scope {
            scope.exempt_surface_nodes.iter().copied().any(check)
        } else {
            self.tree.walk_nodes().any(|(j, n)| {
                check(j) && crate::runtime::input::focus::is_modal_exempt_surface(n)
            })
        }
    }

    /// The innermost active modal whose isolation blocks `(x, y)`, if any: outside a whole-window
    /// modal, or inside a host-scoped modal's host container outside that modal's own surface.
    #[cold] #[inline(never)]
    #[doc(hidden)] pub fn modal_blocking_point(&self, x: f32, y: f32) -> Option<usize> {
        let scope = self.kbd.modal_scope.as_ref()?;
        let fresh = scope.nodes_gen == self.tree.nodes_gen() && scope.members.len() == self.tree.slot_cap();
        if scope.exempt.is_some() && self.point_in_modal_exempt(scope, fresh, x, y) {
            return None;
        }
        let mut top_allowed: Option<Option<usize>> = None;
        for layer in scope.layers.iter().rev() {
            if !self.tree.is_alive(layer.index) { continue; }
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
            let top = *top_allowed.get_or_insert_with(|| self.top_allowed_hit(x, y));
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

    /// Like [`Self::chain_start`], also letting outside wheels pass past active modals opted into
    /// [`crate::El::modal_wheel_through`] while keeping wheels over a modal's own surface inside it
    /// and respecting any outer modal that does not opt in.
    #[doc(hidden)] pub fn wheel_chain_start(&self, x: f32, y: f32) -> Option<usize> {
        if self.kbd.modal_scope.is_none() {
            return self.chain_start(x, y);
        }
        let Some(blocker) = self.modal_blocking_point(x, y) else {
            return self.chain_start(x, y);
        };
        if !self.is_wheel_through_modal(blocker) {
            return None;
        }
        self.find_wheel_hit_at(x, y, |id, r| {
            if !self.hit_contains(id, r, x, y) { return None; }
            let i = self.tree.slot_of_id(id)?;
            (!self.subtree_exiting(i) && self.wheel_allowed(i) && !self.tree.node(i).handlers.wheel_passes_below).then_some(i)
        })
    }

    /// Innermost active modal layer whose own surface contains `(x, y)`, if any.
    #[doc(hidden)] pub fn modal_at_point(&self, x: f32, y: f32) -> Option<usize> {
        let scope = self.kbd.modal_scope.as_ref()?;
        let fresh = scope.nodes_gen == self.tree.nodes_gen() && scope.members.len() == self.tree.slot_cap();
        scope.layers.iter().rfind(|l| self.tree.is_alive(l.index) && self.point_in_modal_layer(l, fresh, x, y)).map(|l| l.index)
    }

    /// Whether `(x, y)` lies inside any active modal's own live surface.
    #[doc(hidden)] pub fn point_in_any_modal(&self, x: f32, y: f32) -> bool {
        self.modal_at_point(x, y).is_some()
    }

    /// Whether `(x, y)` falls inside a live, allowed, authored-opaque anchored overlay painted
    /// after `i` (covering frame 0 of an opacity entrance fade before wheel hits register).
    #[doc(hidden)] pub fn covered_by_overlay_above(&self, i: usize, x: f32, y: f32) -> bool {
        let covers = |j: usize| {
            self.allowed(j)
                && !self.subtree_exiting(j)
                && !self.subtree_unmounted(j)
                && self.authored_opaque(j)
                && self.node_contains(j, x, y)
        };
        let order = self.paint.layer_paint_order();
        if let Some(indices) = self.tree.fresh_input_indices() {
            if indices.above_overlays.is_empty() {
                return false;
            }
            let painted_after = |j: usize| {
                if !order.is_empty() {
                    let (mut seen_i, mut seen_j) = (false, false);
                    for &raw in order {
                        let k = raw as usize;
                        if k == i {
                            if seen_j { return false; }
                            seen_i = true;
                        } else if k == j {
                            if seen_i { return true; }
                            seen_j = true;
                        }
                    }
                    if seen_i {
                        return false;
                    }
                }
                let mut seen_i = false;
                for (k, _) in self.tree.walk_nodes() {
                    if k == i {
                        seen_i = true;
                    } else if k == j {
                        return seen_i;
                    }
                }
                false
            };
            return indices
                .above_overlays
                .iter()
                .copied()
                .any(|j| j != i && covers(j) && painted_after(j));
        }
        let is_overlay = |j: usize| {
            self.tree
                .get_node(j)
                .is_some_and(|n| n.above.as_ref().is_some_and(|a| !a.backdrop))
        };
        if !order.is_empty()
            && let Some(pos) = order.iter().position(|&k| k as usize == i)
        {
            return order[pos + 1..].iter().any(|&k| {
                let j = k as usize;
                is_overlay(j) && covers(j)
            });
        }
        self.tree
            .walk_nodes()
            .skip_while(|&(j, _)| j != i)
            .skip(1)
            .any(|(j, n)| n.above.as_ref().is_some_and(|a| !a.backdrop) && covers(j))
    }

    /// Whether node `j` and every ancestor have authored `El::opacity` above the hit threshold
    /// (independent of presence entrance fades).
    fn authored_opaque(&self, j: usize) -> bool {
        self.tree.get_node(j).is_some() && crate::runtime::input::focus::ancestor_indices(&self.tree, Some(j)).all(|k| self.tree.node(k).vis.opacity > 0.001)
    }
}
