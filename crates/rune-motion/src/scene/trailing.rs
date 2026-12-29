//! Nodes that keep their place against the parent's trailing edge while its width moves: a
//! right-aligned counter's digits hold still whichever spring the parent's edges move on.
use super::*;

impl Scene {
    /// While its parent's width animates, `id` keeps its place against the parent's trailing
    /// (right) edge instead of its leading one. Its frame is still given in parent space; when the
    /// parent's width changes, a child that kept its distance from that edge doesn't move at all,
    /// and one that moved relative to it travels only that difference, on its own curve. Exiting
    /// children hold their distance too.
    pub fn set_ride_trailing(&mut self, id: NodeId, on: bool) {
        let Some(slot) = self.slot_ref(id) else { return };
        let i = match slot {
            SlotRef::Active(i) => i,
            SlotRef::Resting(_) if !on => return,
            SlotRef::Resting(r) => self.promote_resting(r),
        };
        if self.nodes[i].ride_trailing() != on {
            self.nodes[i].set_ride_trailing(on);
            self.mark_dirty(i);
        }
    }

    /// Node `i`'s width target changed by `dw`. Its children that ride the trailing edge are
    /// drawn `drawn width − target width` right of the leading origin, so the change would move
    /// them; their local x (target, value and anything scheduled) moves by `dw` to cancel it.
    pub(super) fn rebase_trailing(&mut self, i: usize, dw: f32) {
        let mut c = self.nodes[i].first_child;
        while c != NONE {
            let k = c as usize;
            if self.nodes[k].ride_trailing() {
                let frame_track = self.sync_node_track(k, prop::FRAME);
                self.nodes[k].frame.x += dw;
                if let Some(path) = self.node_path_mut(k) {
                    path.end_local.x += dw;
                }
                if let Some(t) = frame_track {
                    self.store.translate(t.index_usize(), &[dw, 0.0, dw, 0.0]);
                }
                self.mark_dirty(k);
            }
            c = self.nodes[k].next_sibling;
        }
    }

    /// While its parent's height animates, `id` keeps its place against the parent's anchored
    /// vertical edge (`factor`: `0.0` = top, `0.5` = centre, `1.0` = bottom). Its frame is still
    /// given in parent space; when the parent's height changes, a child that kept its distance
    /// from that edge doesn't move at all, and one that moved relative to it travels only that
    /// difference, on its own curve. Exiting children hold their distance too.
    pub fn set_ride_vertical(&mut self, id: NodeId, factor: f32) {
        let factor = if factor.is_finite() { factor.clamp(0.0, 1.0) } else { 0.0 };
        let Some(slot) = self.slot_ref(id) else { return };
        let i = match slot {
            SlotRef::Active(i) => i,
            SlotRef::Resting(_) if factor == 0.0 => return,
            SlotRef::Resting(r) => self.promote_resting(r),
        };
        if self.node_ride_vertical(i) != factor {
            self.set_node_ride_vertical(i, factor);
            self.mark_dirty(i);
        }
    }

    /// Vertical edge ride factor set on `id` (`0.0` when unset or absent).
    pub fn ride_vertical(&self, id: NodeId) -> f32 {
        self.slot(id).map_or(0.0, |i| self.node_ride_vertical(i))
    }

    /// Shifts `id`'s stored frame and active `prop::FRAME` track horizontally by `dx` in parent
    /// space, preserving in-flight velocity and curve state (used to keep a clamped horizontal
    /// spring inside a rapidly shrinking parent during in-place live resize).
    #[doc(hidden)]
    pub fn translate_frame_x(&mut self, id: NodeId, dx: f32) {
        if dx == 0.0 || !dx.is_finite() {
            return;
        }
        let Some(i) = self.active_or_promote(id) else { return };
        let frame_track = self.sync_node_track(i, prop::FRAME);
        self.nodes[i].frame.x += dx;
        self.bump_frame_land_gen();
        if let Some(path) = self.node_path_mut(i) {
            path.end_local.x += dx;
        }
        if let Some(t) = frame_track {
            self.store.translate(t.index_usize(), &[dx, 0.0, dx, 0.0]);
        } else {
            let f = self.nodes[i].frame;
            self.nodes[i].set_edge_frame(!rect_edges_roundtrip_exact(f));
        }
        self.mark_dirty(i);
    }

    /// Shifts a root node's stored frame and any active frame track vertically by `dy` (without
    /// rebasing children) and shifts any in-flight screen paths' root-space starts by the same
    /// `dy`, so a sudden change in the renderer's root viewport offset leaves drawn positions and
    /// velocities continuous.
    pub fn translate_root_y(&mut self, id: NodeId, dy: f32) {
        if dy == 0.0 || !dy.is_finite() {
            return;
        }
        if let Some(i) = self.active_or_promote(id) {
            let frame_track = self.sync_node_track(i, prop::FRAME);
            self.nodes[i].frame.y += dy;
            self.bump_frame_land_gen();
            if let Some(path) = self.node_path_mut(i) {
                path.end_local.y += dy;
            }
            if let Some(t) = frame_track {
                self.store.translate(t.index_usize(), &[0.0, dy, 0.0, dy]);
            }
            self.mark_dirty(i);
        }
        for k in 0..self.travelling.len() {
            let slot = self.travelling[k] as usize;
            if let Some(path) = self.node_path_mut(slot) {
                path.start.y += dy;
            } else {
                continue;
            }
            self.mark_dirty(slot);
        }
    }

    /// Node `i`'s height target changed by `dh`. Its children that ride a vertical edge are
    /// drawn `(drawn height − target height) * ride_vertical` below the top origin, so the change
    /// would move them; their local y (target, value and anything scheduled) moves by
    /// `dh * ride_vertical` to cancel it.
    pub(super) fn rebase_vertical(&mut self, i: usize, dh: f32) {
        let mut c = self.nodes[i].first_child;
        while c != NONE {
            let k = c as usize;
            let factor = self.node_ride_vertical(k);
            if factor != 0.0 {
                let dy = dh * factor;
                let frame_track = self.sync_node_track(k, prop::FRAME);
                self.nodes[k].frame.y += dy;
                if let Some(path) = self.node_path_mut(k) {
                    path.end_local.y += dy;
                }
                if let Some(t) = frame_track {
                    self.store.translate(t.index_usize(), &[0.0, dy, 0.0, dy]);
                }
                self.mark_dirty(k);
            }
            c = self.nodes[k].next_sibling;
        }
    }

    /// How far right of its parent's leading origin node `i` rides now, with its velocity: the
    /// parent's drawn width less its target width, for a node riding the trailing edge.
    pub(super) fn trail_dual(&self, i: usize) -> D {
        let n = &self.nodes[i];
        if !n.ride_trailing() || n.parent == NONE {
            return D::c(0.0);
        }
        let p = n.parent as usize;
        let w = self.world_dual(p);
        w[2].sub(w[0]).sub(D::c(self.nodes[p].frame.w))
    }

    /// How far below its parent's top origin node `i` rides now, with its velocity: the parent's
    /// drawn height less its target height, scaled by `ride_vertical`.
    pub(super) fn trail_y_dual(&self, i: usize) -> D {
        let n = &self.nodes[i];
        if !n.has_ride_vertical() || n.parent == NONE {
            return D::c(0.0);
        }
        let p = n.parent as usize;
        let w = self.world_dual(p);
        w[3].sub(w[1]).sub(D::c(self.nodes[p].frame.h)).mul(D::c(self.node_ride_vertical(i)))
    }
}
