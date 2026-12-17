//! Screen travel: a node starts at a rect in root space and follows one straight path to its own
//! layout (matched geometry, launches).
use super::*;

impl Scene {
    /// Hands one node's presented geometry, corner radius and fill to another, which then morphs
    /// to its own layout (SwiftUI `matchedGeometryEffect`, Motion `layoutId`). `from` disappears
    /// at once; `to` starts exactly where `from` was seen, with its velocity, and travels a
    /// straight root-space path. Under Reduce Motion it's a crossfade in place.
    pub fn match_geometry(&mut self, from: NodeId, to: NodeId, anim: impl Into<LayoutAnim>) {
        self.match_geometry_offset(from, to, Vec2::ZERO, anim);
    }

    /// [`match_geometry`](Self::match_geometry) for a `from` that was seen `offset` away from its
    /// scene rect, measured in `to`'s root space: a scroll offset the renderer applies outside the
    /// scene, which differs between the two places.
    pub fn match_geometry_offset(&mut self, from: NodeId, to: NodeId, offset: Vec2, anim: impl Into<LayoutAnim>) {
        self.match_geometry_scaled(from, to, 1.0, Vec2::ZERO, Vec2::ZERO, offset, anim);
    }

    /// [`match_geometry`](Self::match_geometry) for a `from` drawn with `offset` added to its
    /// scene rect and scaled by `scale` about `anchor` (mapping `anchor` to `anchor_to`): a
    /// scroll offset and ancestor zoom the renderer applies outside the scene.
    #[allow(clippy::too_many_arguments)]
    pub fn match_geometry_scaled(
        &mut self,
        from: NodeId,
        to: NodeId,
        scale: f32,
        anchor: Vec2,
        anchor_to: Vec2,
        offset: Vec2,
        anim: impl Into<LayoutAnim>,
    ) {
        let Some(a) = self.active_or_promote(from) else { return };
        let (mut start, mut vel) = self.exact_shown(a);
        for k in 0..4 {
            let (off, anc, anc_to) = if k % 2 == 0 {
                (offset.x, anchor.x, anchor_to.x)
            } else {
                (offset.y, anchor.y, anchor_to.y)
            };
            start[k] = anc_to + (start[k] + off - anc) * scale;
            vel[k] *= scale;
        }
        self.finish_match(from, to, start, vel, scale, anim.into());
    }

    /// [`match_geometry`](Self::match_geometry) for a `from` that was mid-flight with renderer
    /// edge delta `delta` blended by its travel progress and drawn radius scale `radius_scale`.
    /// Samples `prop::TRAVEL` at `now()` alongside `exact_shown` so between-tick re-matches
    /// keep the path and renderer delta aligned.
    pub fn match_geometry_from_flight(
        &mut self,
        from: NodeId,
        to: NodeId,
        delta: [f32; 4],
        radius_scale: f32,
        anim: impl Into<LayoutAnim>,
    ) {
        let Some(a) = self.active_or_promote(from) else { return };
        let (mut start, mut vel) = self.exact_shown(a);
        let mut travel = [D::c(1.0); 2];
        self.lanes_dual(a, prop::TRAVEL.id, &mut travel);
        for k in 0..4 {
            start[k] += delta[k] * travel[k % 2].x;
            vel[k] += delta[k] * travel[k % 2].v;
        }
        self.finish_match(from, to, start, vel, radius_scale, anim.into());
    }

    fn finish_match(&mut self, from: NodeId, to: NodeId, start: [f32; 4], vel: [f32; 4], radius_scale: f32, anim: LayoutAnim) {
        let (Some(a), Some(b)) = (self.active_or_promote(from), self.active_or_promote(to)) else { return };
        if self.store.reduced_motion() && !anim.is_instant() {
            self.remove(from);
            let token = if anim.y.token != 0 { anim.y.token } else { anim.x.token };
            let sp_tid = self.store.track_id(to, prop::PRESENCE);
            let fx_tid = self.store.track_id(to, prop::PRESENCE_OPACITY);
            let sp_active = sp_tid.is_some_and(|t| self.store.is_active(t) && self.store.target(to, prop::PRESENCE) == Some(1.0));
            let fx_active = fx_tid.is_some_and(|t| self.store.is_active(t) && self.store.target(to, prop::PRESENCE_OPACITY) == Some(1.0));
            if self.presence_entering(b) && (sp_active || fx_active) {
                // Keep an already-active entrance fade intact so `Land(0.0)` never cancels its
                // completion token; only strip transient blur and bind `token` without duplicating.
                if let PresenceSlot::Active(idx) = self.nodes[b].presence
                    && let Presence::Entering { mut at0, mut at1 } = *self.presences.get(idx)
                    && (at0[6] != 0.0 || at1[6] != 0.0)
                {
                    at0[6] = 0.0;
                    at1[6] = 0.0;
                    self.presences.set(idx, Presence::Entering { at0, at1 });
                    self.mark_dirty(b);
                }
                self.bind_reduced_match_completion(to, token);
                return;
            }
            if !self.presence_entering(b) && self.node_transition(b).insertion == Effect::IDENTITY {
                if self.presence_exiting(b) {
                    let acts = self.phase_step(b, PhaseEvent::Appear);
                    self.apply(b, acts);
                }
                self.bind_reduced_match_completion(to, token);
                return;
            }
            let mut entrance = self.enter_anim(b);
            entrance.preserve_reduced_easing = false;
            let mut fx_entrance = self
                .enter_opacity_anim(b)
                .or_else(|| self.presence_opacity_track(b).map(|_| Anim { token: 0, ..entrance }))
                .map(|mut a| {
                    a.preserve_reduced_easing = false;
                    a
                });
            let mut emit_instant = false;
            if token != 0 {
                if entrance.token == token && fx_entrance.is_some_and(|fx| fx.token == token) {
                    entrance.token = 0;
                } else if entrance.token != token && fx_entrance.is_none_or(|fx| fx.token != token) {
                    if let Some(fx) = fx_entrance.as_mut().filter(|fx| fx.token == 0) {
                        fx.token = token;
                    } else if entrance.token == 0 {
                        entrance.token = token;
                    } else {
                        emit_instant = true;
                    }
                }
            }
            // Reduce Motion's `FadeIn` plays only an opacity fade and strips transient blur.
            let allow_blur = !self.store.reduced_motion();
            let acts = self.phase_step(b, PhaseEvent::FadeIn { entrance, fx_entrance, allow_blur });
            self.apply(b, acts);
            if emit_instant {
                self.track_set(b, prop::TRAVEL, Vec2::ZERO);
                self.track_animate(b, prop::TRAVEL, Vec2::new(1.0, 1.0), Anim { token, ..Anim::INSTANT });
            }
            return;
        }
        let (from_base_radius, from_base_fill) = self.node_visual(a);
        let radius = self.current::<Corners>(a, prop::RADIUS).unwrap_or(from_base_radius);
        let radius = if (radius_scale - 1.0).abs() > 1e-5 { Corners(radius.0.map(|r| r * radius_scale)) } else { radius };
        let fill = self.current::<Color>(a, prop::FILL).unwrap_or(from_base_fill);
        let from_rot = self.shown_rotation(a);
        let (to_radius, to_fill) = self.node_visual(b);
        // `to` is the one surface from now on: fully present, no presence effect.
        let acts = self.phase_step(b, PhaseEvent::Appear);
        self.apply(b, acts);
        self.start_path(b, start, vel, anim);
        if let Some(path) = self.node_path_mut(b) {
            path.start_rotation = Some(from_rot);
        }
        self.track_set(b, prop::RADIUS, radius);
        self.track_animate(b, prop::RADIUS, to_radius, Anim { token: 0, ..anim.x });
        self.track_set(b, prop::FILL, fill);
        self.track_animate(b, prop::FILL, to_fill, Anim { token: 0, ..anim.y });
        self.intent(to, Intent::POSITION | Intent::SIZE | Intent::SHAPE, anim.y.curve.logical_duration());
        let start_rect = Rect::from_edges(start[0], start[1], start[2], start[3]);
        let own = self.current::<Vec2>(b, prop::OFFSET).unwrap_or(Vec2::ZERO);
        let end_rect = self.nodes[b].frame.translated(self.parent_target_origin(b)).translated(own);
        self.handovers.push(Handover { from, to, start: start_rect, end: end_rect });
        self.remove_now(a);
    }

    /// Binds a matched-geometry completion `token` onto `to` under Reduce Motion: deduplicates
    /// split `PRESENCE` + `PRESENCE_OPACITY` tracks that both carry `token`, attaches `token` to
    /// an active untokened presence fade (`PRESENCE_OPACITY` then `PRESENCE`), or emits once via
    /// an instant zero-delay `prop::TRAVEL` animation when mounted instantly or already owning
    /// distinct tokens on every active presence track.
    #[doc(hidden)]
    pub fn bind_reduced_match_completion(&mut self, to: NodeId, token: u64) {
        if token == 0 {
            return;
        }
        let Some(b) = self.active_or_promote(to) else { return };
        if !self.presence_entering(b) && self.node_transition(b).insertion == Effect::IDENTITY {
            self.track_set(b, prop::TRAVEL, Vec2::ZERO);
            self.track_animate(b, prop::TRAVEL, Vec2::new(1.0, 1.0), Anim { token, ..Anim::INSTANT });
            return;
        }
        let sp_tid = self.store.track_id(to, prop::PRESENCE);
        let fx_tid = self.store.track_id(to, prop::PRESENCE_OPACITY);
        let sp_active = sp_tid.is_some_and(|t| self.store.is_active(t) && self.store.target(to, prop::PRESENCE) == Some(1.0));
        let fx_active = fx_tid.is_some_and(|t| self.store.is_active(t) && self.store.target(to, prop::PRESENCE_OPACITY) == Some(1.0));
        let sp_tok = if sp_active { sp_tid.map_or(0, |t| self.store.active_token(t)) } else { 0 };
        let fx_tok = if fx_active { fx_tid.map_or(0, |t| self.store.active_token(t)) } else { 0 };
        if sp_tok == token && fx_tok == token {
            self.store.clear_active_token(sp_tid.unwrap());
            return;
        }
        if sp_tok == token || fx_tok == token {
            return;
        }
        if fx_active && fx_tok == 0 {
            self.store.attach_active_token(fx_tid.unwrap(), token);
        } else if sp_active && sp_tok == 0 {
            self.store.attach_active_token(sp_tid.unwrap(), token);
        } else {
            self.track_set(b, prop::TRAVEL, Vec2::ZERO);
            self.track_animate(b, prop::TRAVEL, Vec2::new(1.0, 1.0), Anim { token, ..Anim::INSTANT });
        }
    }

    /// Drains the matched-geometry handovers completed since the last call.
    pub fn take_handovers(&mut self) -> Vec<Handover> {
        std::mem::take(&mut self.handovers)
    }

    /// Where node `id`'s screen path ends in scene root space (`end_local + parent_target_origin`),
    /// or `None` when `id` is not on a screen path.
    pub fn path_end(&self, id: NodeId) -> Option<Rect> {
        let i = self.slot(id)?;
        let path = self.node_path(i)?;
        Some(path.end_local.translated(self.parent_target_origin(i)))
    }

    /// Starts `id`, fully present, at `start` (root space) on one straight root-space path to
    /// its own layout: [`match_geometry`](Self::match_geometry) from a place no node was.
    /// Under Reduce Motion it keeps its own entrance.
    pub fn launch(&mut self, id: NodeId, start: Rect, anim: impl Into<LayoutAnim>) {
        let Some(i) = self.active_or_promote(id) else { return };
        if self.store.reduced_motion() { return; }
        let anim = anim.into();
        let acts = self.phase_step(i, PhaseEvent::Appear);
        self.apply(i, acts);
        self.start_path(i, start.edges(), [0.0; 4], anim);
        self.intent(id, Intent::POSITION, anim.y.curve.logical_duration());
    }

    /// [`set_frame`](Self::set_frame) with screen travel for a node the renderer draws `offset`
    /// away from its scene rect, moving `velocity` faster (root space), by offsets it applies
    /// outside the scene: the new path starts where the node is drawn, at the speed it's drawn
    /// moving, so a re-aim keeps its speed. The renderer then stops adding them.
    pub fn retarget_drawn(&mut self, id: NodeId, frame: Rect, anim: impl Into<LayoutAnim>, offset: Vec2, velocity: Vec2) {
        self.set_frame_drawn(id, frame, anim.into(), [offset, velocity]);
    }

    /// How far node `id`'s screen path draws its top-left corner from where its layout under
    /// its parent's presented origin would, and how much faster it moves it (root space). None
    /// without a path, or while the path still draws it at another size.
    pub fn path_lead(&self, id: NodeId) -> Option<[Vec2; 2]> {
        let i = self.slot(id)?;
        let path = self.node_path(i)?;
        let (on, mut laid) = (self.path_dual(i, path, path.origin), self.laid_dual(i));
        let mut off = [D::c(0.0); 2];
        self.lanes_dual(i, prop::OFFSET.id, &mut off);
        for k in 0..4 {
            laid[k] = laid[k].add(off[k % 2]);
        }
        // The presented snap step: 1/64 of a device pixel.
        let q = 1.0 / (64.0 * self.store.pixel_scale());
        let size = |e: [D; 4], k: usize| e[k + 2].x - e[k].x;
        if (0..2).any(|k| (size(on, k) - size(laid, k)).abs() > q) {
            return None;
        }
        if path.start_rotation.is_some() {
            let own_rot = self.current::<f32>(i, prop::ROTATION).unwrap_or(0.0);
            let cur_rot = self.shown_rotation(i);
            let rem = shortest_angle_delta(cur_rot, own_rot).abs();
            let radius = 0.5 * (laid[2].x - laid[0].x).hypot(laid[3].x - laid[1].x);
            if rem * radius.max(1.0) > q {
                return None;
            }
        }
        Some([Vec2::new(on[0].x - laid[0].x, on[1].x - laid[1].x), Vec2::new(on[0].v - laid[0].v, on[1].v - laid[1].v)])
    }

    /// Ends node `id`'s screen travel at its layout, as a path that has arrived ends: it then
    /// shows under its parent's presented origin.
    pub fn land_path(&mut self, id: NodeId) {
        let Some(i) = self.slot(id) else { return };
        let Some(path) = self.node_path(i) else { return };
        self.end_path(i);
        self.track_set(i, prop::FRAME, path.end_local);
        self.mark_dirty(i);
    }

    /// Node `i`'s root-space edges from its layout under its parent's presented origin, as if
    /// it had no screen path.
    pub(super) fn laid_dual(&self, i: usize) -> [D; 4] {
        let n = &self.nodes[i];
        let mut local = n.frame.edges().map(D::c);
        self.lanes_dual(i, prop::FRAME.id, &mut local);
        if n.parent == NONE {
            return local;
        }
        let mut o = self.origin_dual(n.parent as usize);
        o[0] = o[0].add(self.trail_dual(i));
        o[1] = o[1].add(self.trail_y_dual(i));
        core::array::from_fn(|k| local[k].add(o[k % 2]))
    }

    pub(super) fn start_path(&mut self, i: usize, start: [f32; 4], vel: [f32; 4], anim: LayoutAnim) {
        let end_local = self.nodes[i].frame;
        let po = self.parent_target_origin(i);
        let own = self.current::<Vec2>(i, prop::OFFSET).unwrap_or(Vec2::ZERO);
        let end = end_local.translated(po).translated(own).edges();
        // Project the current edge velocity onto each axis' path to keep it moving the same way.
        let px = axis_progress_velocity(start[0], start[2], end[0], end[2], vel[0], vel[2]);
        let py = axis_progress_velocity(start[1], start[3], end[1], end[3], vel[1], vel[3]);
        self.set_node_path(i, Path { start: Rect::from_edges(start[0], start[1], start[2], start[3]), end_local, origin: po, start_rotation: None });
        if !self.travelling.contains(&(i as u32)) {
            self.travelling.push(i as u32);
        }
        self.track_set(i, prop::TRAVEL, Vec2::ZERO);
        let t = self.node_track(i, prop::TRAVEL.id).unwrap().index_usize();
        self.store.animate_axes_2(t, [1.0, 1.0], [anim.x, anim.y], [px, py]);
        if self.node_track(i, prop::FRAME.id).is_some() {
            self.track_set(i, prop::FRAME, end_local);
        }
        self.mark_dirty(i);
    }

    pub(super) fn end_path(&mut self, i: usize) {
        self.clear_node_path(i);
        self.travelling.retain(|&x| x as usize != i);
        let id = self.nodes[i].id;
        self.store.remove(id, prop::TRAVEL);
        self.clear_node_track(i, prop::TRAVEL.id);
    }

    #[inline]
    pub(super) fn node_path(&self, i: usize) -> Option<Path> {
        if self.nodes[i].has_path() {
            self.paths.get(&(i as u32)).copied()
        } else {
            None
        }
    }

    #[inline]
    pub(super) fn node_path_mut(&mut self, i: usize) -> Option<&mut Path> {
        if self.nodes[i].has_path() {
            self.paths.get_mut(&(i as u32))
        } else {
            None
        }
    }

    #[inline]
    pub(super) fn set_node_path(&mut self, i: usize, path: Path) {
        self.nodes[i].set_has_path(true);
        self.paths.insert(i as u32, path);
    }

    #[inline]
    pub(super) fn clear_node_path(&mut self, i: usize) {
        if self.nodes[i].has_path() {
            self.nodes[i].set_has_path(false);
            self.paths.remove(&(i as u32));
        }
    }
}

impl Scene {
    /// Node `i`'s presented rotation (radians) at `now()`, including any active matched-flight blend.
    pub(super) fn shown_rotation(&self, i: usize) -> f32 {
        let own = self.current::<f32>(i, prop::ROTATION).unwrap_or(0.0);
        match self.node_path(i) {
            Some(Path { start_rotation: Some(sr), .. }) => {
                let p = self.current::<Vec2>(i, prop::TRAVEL).unwrap_or(Vec2::new(1.0, 1.0));
                blend_rotation(sr, own, 0.5 * (p.x + p.y))
            }
            _ => own,
        }
    }
}

#[inline]
fn shortest_angle_delta_f64(from: f64, to: f64) -> f64 {
    let pi = f64::from(core::f32::consts::PI);
    let tau = 2.0 * pi;
    let mut d = (to - from).rem_euclid(tau);
    if d > pi {
        d -= tau;
    }
    d
}

/// Signed shortest angular difference `to - from` in `(-PI, PI]`.
/// Returns `0.0` when either input is non-finite.
#[inline]
pub(super) fn shortest_angle_delta(from: f32, to: f32) -> f32 {
    if !from.is_finite() || !to.is_finite() {
        return 0.0;
    }
    let d = shortest_angle_delta_f64(f64::from(from), f64::from(to)) as f32;
    if d == -core::f32::consts::PI { core::f32::consts::PI } else { d }
}

/// Interpolates from `from` to `to` along the shortest angular arc, returning `from` at `t = 0`
/// and `to` at `t = 1`. Falls back to finite `to` / `from` (or `0.0`) on non-finite inputs.
#[inline]
pub(super) fn blend_rotation(from: f32, to: f32, t: f32) -> f32 {
    match (from.is_finite(), to.is_finite()) {
        (true, true) => {
            if !t.is_finite() {
                return if t == f32::NEG_INFINITY { from } else { to };
            }
            if from == to || t == 1.0 {
                return to;
            }
            if t == 0.0 {
                return from;
            }
            let (from64, to64) = (f64::from(from), f64::from(to));
            let delta = shortest_angle_delta_f64(from64, to64);
            let out = ((to64 - delta) + delta * f64::from(t)) as f32;
            if out.is_finite() { out } else if t < 0.0 { from } else { to }
        }
        (false, true) => to,
        (true, false) => from,
        (false, false) => 0.0,
    }
}

/// The progress velocity that best continues edge velocities `(v0, v1)` along the path from
/// `(s0, s1)` to `(e0, e1)`.
fn axis_progress_velocity(s0: f32, s1: f32, e0: f32, e1: f32, v0: f32, v1: f32) -> f32 {
    let (d0, d1) = (e0 - s0, e1 - s1);
    let len2 = d0 * d0 + d1 * d1;
    if len2 < 1e-6 { 0.0 } else { (v0 * d0 + v1 * d1) / len2 }
}

#[cfg(test)]
mod tests {
    use super::{blend_rotation, shortest_angle_delta};

    #[test]
    fn shortest_angle_delta_and_blend_rotation_guard_overflow_and_non_finite() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(shortest_angle_delta(bad, 0.5), 0.0);
            assert_eq!(shortest_angle_delta(0.5, bad), 0.0);
            assert_eq!(shortest_angle_delta(bad, bad), 0.0);
            assert_eq!(blend_rotation(bad, bad, 0.5), 0.0);
            assert_eq!(blend_rotation(bad, 1.2, 0.5), 1.2);
            assert_eq!(blend_rotation(0.4, bad, 0.5), 0.4);
        }
        assert_eq!(blend_rotation(f32::NAN, f32::INFINITY, 0.5), 0.0);
        assert_eq!(blend_rotation(0.4, 1.2, f32::NEG_INFINITY), 0.4);
        assert_eq!(blend_rotation(0.4, 1.2, f32::INFINITY), 1.2);
        assert_eq!(blend_rotation(0.4, 1.2, f32::NAN), 1.2);
        assert_eq!(blend_rotation(0.3, 0.9, 0.0), 0.3);
        assert_eq!(blend_rotation(0.3, 0.9, 1.0), 0.9);
        assert_eq!(shortest_angle_delta(0.0, core::f32::consts::PI), core::f32::consts::PI);
        assert_eq!(shortest_angle_delta(0.0, -core::f32::consts::PI), core::f32::consts::PI);
        assert_eq!(shortest_angle_delta(0.0, core::f32::consts::TAU), 0.0);

        for (from, to) in [(f32::MAX, -f32::MAX), (-f32::MAX, f32::MAX)] {
            let d = shortest_angle_delta(from, to);
            assert!(d.is_finite() && d > -core::f32::consts::PI && d <= core::f32::consts::PI, "d={d}");
            assert!(blend_rotation(from, to, 0.5).is_finite());
        }
        assert_eq!(blend_rotation(0.0, 2.0, f32::MAX), 2.0);
        assert_eq!(blend_rotation(0.0, 2.0, f32::MIN), 0.0);
    }
}
