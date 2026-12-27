//! Node properties: animating and setting one property of a scene node, and the tracks it keeps.
use super::*;
use crate::props::PropClass;

#[derive(Clone, Copy)]
enum TargetSlot {
    Active(usize),
    Resting { idx: usize, at_base: bool },
}

fn roundtrip_builtin_base(p: PropId, l: &mut [f32; MAX_LANES]) {
    if p == prop::FRAME.id {
        let edges = Rect::read_lanes(&l[..4]).edges();
        l[..4].copy_from_slice(&edges);
    } else if p == prop::FILL.id {
        let color = Color::read_lanes(&l[..4]);
        *l = lanes(&color);
    }
}

impl Scene {
    /// Animates one of the node's properties (`prop::OPACITY`, `prop::RADIUS`, …, or a custom one).
    /// The first animation starts from the node's base value, so `.opacity(1)` → `animate(0)`
    /// fades.
    pub fn animate<T: Animatable>(&mut self, id: NodeId, prop: Prop<T>, target: T, anim: impl Into<Anim>) {
        let Some(slot) = self.resolve_target_slot(id, prop, target) else { return };
        let anim = anim.into();
        let v = lanes(&target);
        self.animate_slot(id, slot, prop.id, prop.class, &v[..T::LANES], anim);
    }

    #[inline]
    fn resolve_target_slot<T: Animatable>(&self, id: NodeId, prop: Prop<T>, value: T) -> Option<TargetSlot> {
        Some(match self.slot_ref(id)? {
            SlotRef::Active(i) => TargetSlot::Active(i),
            SlotRef::Resting(idx) => {
                TargetSlot::Resting { idx, at_base: self.resting_at_base(idx, prop, value) }
            }
        })
    }

    #[inline(never)]
    fn animate_slot(
        &mut self,
        id: NodeId,
        slot: TargetSlot,
        prop: PropId,
        class: PropClass,
        target: &[f32],
        anim: Anim,
    ) {
        let extra_motion = matches!(anim.velocity, crate::curve::Velocity::Uniform(_))
            || matches!(anim.curve, Curve::Decay(_));
        match slot {
            TargetSlot::Active(i) => {
                let has_live = self.sync_node_track_raw(i, prop).is_some();
                let needs_track = has_live || !self.is_base_lanes(i, prop, target) || extra_motion;
                if needs_track {
                    if !has_live {
                        self.ensure_prop_raw(i, prop, class, target.len());
                    }
                    self.track_animate_lanes(i, prop, class, target, anim);
                } else if anim.token != 0 {
                    self.store.push_completed(id, prop, anim.token);
                }
            }
            TargetSlot::Resting { idx, at_base } => {
                if !at_base || extra_motion {
                    let i = self.promote_resting(idx);
                    self.ensure_prop_raw(i, prop, class, target.len());
                    self.track_animate_lanes(i, prop, class, target, anim);
                } else if anim.token != 0 {
                    self.store.push_completed(id, prop, anim.token);
                }
            }
        }
        self.intent(id, Intent::for_prop(prop), anim.curve.logical_duration());
    }

    /// Pulses one of the node's properties toward `active` with `enter`, then schedules `rest`
    /// with `leave`.
    ///
    /// Due delayed segments are applied first; any still-future pending segments (such as a prior
    /// pulse's delayed return to `rest`) are cancelled before `enter` runs, so re-pulsing while
    /// already moving toward or holding `active` preserves the in-flight `enter` trajectory
    /// instead of restarting it.
    pub fn pulse<T: Animatable>(
        &mut self,
        id: NodeId,
        prop: Prop<T>,
        active: T,
        enter: impl Into<Anim>,
        rest: T,
        leave: impl Into<Anim>,
    ) {
        if self.slot_ref(id).is_none() {
            return;
        }
        self.store.cancel_pending_for_raw(id, prop.id, T::LANES);
        self.animate(id, prop, active, enter);
        self.animate(id, prop, rest, leave);
    }

    /// [`Self::animate`] from the property's current value at `velocity` (units per second)
    /// rather than the velocity it has.
    pub fn animate_with_velocity<T: Animatable>(&mut self, id: NodeId, prop: Prop<T>, target: T, velocity: T, anim: impl Into<Anim>) {
        let Some(i) = self.active_or_promote(id) else { return };
        let anim = anim.into();
        let v = lanes(&target);
        let vel = lanes(&velocity);
        self.animate_with_velocity_lanes(i, prop.id, prop.class, &v[..T::LANES], &vel[..T::LANES], anim);
    }

    #[inline(never)]
    fn animate_with_velocity_lanes(
        &mut self,
        i: usize,
        prop: PropId,
        class: PropClass,
        target: &[f32],
        velocity: &[f32],
        anim: Anim,
    ) {
        let id = self.nodes[i].id;
        self.ensure_prop_raw(i, prop, class, target.len());
        let t = self.store.animate_with_velocity_lanes(id, prop, class, target, velocity, anim);
        self.record_track(i, prop, t, true);
        self.intent(id, Intent::for_prop(prop), anim.curve.logical_duration());
    }

    /// Retarget the two offset lanes independently, keeping each component's velocity.
    pub fn animate_offset_axes(&mut self, id: NodeId, to: Vec2, [x, y]: [Spring; 2]) {
        let Some(i) = self.active_or_promote(id) else { return };
        let tid = match self.sync_node_track_raw(i, prop::OFFSET.id) {
            Some(tid) => tid,
            None => {
                self.track_set(i, prop::OFFSET, Vec2::ZERO);
                self.node_track(i, prop::OFFSET.id).unwrap()
            }
        };
        self.store.set_scene_owned(tid, true);
        self.store.flush_due_track(tid);
        let v = self.store.sample_velocity(id, prop::OFFSET).unwrap_or(Vec2::ZERO);
        self.store.animate_axes_2(tid.index_usize(), [to.x, to.y], [x.into(), y.into()], [v.x, v.y]);
        self.mark_dirty(i);
        self.intent(id, Intent::POSITION, x.duration.max(y.duration));
    }

    /// Puts the node at `frame` now, ending any motion toward another: a frame a live value
    /// drives, set after this frame stepped, still draws in it.
    pub fn land_frame(&mut self, id: NodeId, frame: Rect) {
        let Some(slot) = self.slot_ref(id) else { return };
        self.land_frame_slot(slot, id, frame);
    }

    /// Direct-index [`Self::land_frame`] via an [`ExternalSlot`], skipping `SceneIndex`.
    #[inline]
    pub fn land_frame_by_slot(&mut self, slot: ExternalSlot, frame: Rect) {
        let Some(slot_ref) = self.slot_ref_by_ext(slot) else { return };
        let id = self.node_id_of_slot_ref(slot_ref);
        self.land_frame_slot(slot_ref, id, frame);
    }

    fn land_frame_slot(&mut self, slot: SlotRef, id: NodeId, frame: Rect) {
        let has_store_frame = self.store.track_len() > 0 && self.store.has(id, prop::FRAME);
        let i = match slot {
            SlotRef::Active(i) => i,
            SlotRef::Resting(r) => {
                if self.resting.target_frame(r) == frame && !has_store_frame {
                    return;
                }
                if !has_store_frame {
                    if self.resting.is_presented(&self.resting.nodes[r]) {
                        self.resting.queue_pending_frame(r, frame);
                    } else {
                        self.resting.nodes[r].frame = frame;
                        self.resting.nodes[r].set_edge_frame(!rect_edges_roundtrip_exact(frame));
                    }
                    self.bump_frame_land_gen();
                    return;
                }
                self.promote_resting(r)
            }
        };
        let old = self.nodes[i].frame;
        let pending_store_diff =
            has_store_frame && self.store.get(id, prop::FRAME).is_some_and(|v| v != frame);
        if old == frame
            && !pending_store_diff
            && !self.nodes[i].has_path()
            && !self.store.is_animating(id, prop::FRAME)
        {
            return;
        }
        if frame.w != old.w { self.rebase_trailing(i, frame.w - old.w); }
        if frame.h != old.h { self.rebase_vertical(i, frame.h - old.h); }
        if self.nodes[i].has_path() {
            self.end_path(i);
        }
        self.nodes[i].frame = frame;
        self.bump_frame_land_gen();
        if has_store_frame || self.node_track(i, prop::FRAME.id).is_some() {
            self.nodes[i].set_edge_frame(false);
            self.track_set(i, prop::FRAME, frame);
        } else {
            self.nodes[i].set_edge_frame(!rect_edges_roundtrip_exact(frame));
        }
        self.mark_dirty(i);
    }

    /// Sets a property immediately (direct manipulation).
    pub fn set<T: Animatable>(&mut self, id: NodeId, prop: Prop<T>, value: T) {
        if self.in_flight_to(id, prop, value) {
            return;
        }
        self.snap(id, prop, value);
    }

    /// Sets a property immediately, cancelling any in-flight motion even when it is already
    /// heading toward `value` (unlike [`Self::set`], which lets an in-flight track finish).
    pub fn snap<T: Animatable>(&mut self, id: NodeId, prop: Prop<T>, value: T) {
        let Some(slot) = self.resolve_target_slot(id, prop, value) else { return };
        let v = lanes(&value);
        self.snap_slot(slot, prop.id, prop.class, &v[..T::LANES]);
    }

    #[inline(never)]
    fn snap_slot(&mut self, slot: TargetSlot, prop: PropId, class: PropClass, value: &[f32]) {
        match slot {
            TargetSlot::Active(i) => {
                let has_live = self.sync_node_track_raw(i, prop).is_some();
                if has_live {
                    self.track_set_lanes(i, prop, class, value);
                } else if !self.is_base_lanes(i, prop, value)
                    && !self.try_set_base_lanes(i, prop, class, value)
                {
                    self.track_set_lanes(i, prop, class, value);
                }
            }
            TargetSlot::Resting { idx, at_base } => {
                if !at_base {
                    let id = self.resting.nodes[idx].id;
                    if !self.resting.is_presented(&self.resting.nodes[idx])
                        && !self.store.has_raw(id, prop)
                        && self.try_set_resting_base_lanes(idx, prop, class, value)
                    {
                        return;
                    }
                    let i = self.promote_resting(idx);
                    if self.sync_node_track_raw(i, prop).is_some()
                        || !self.try_set_base_lanes(i, prop, class, value)
                    {
                        self.track_set_lanes(i, prop, class, value);
                    }
                }
            }
        }
    }

    /// Writes `OPACITY`, `RADIUS`, or `FILL` directly to active node `i`'s base storage without
    /// allocating an `AnimationStore` track. Snapshots any already-presented base visual so
    /// `presented()` stays isolated until the next `frame_at` and `paint_changed` still fires.
    fn try_set_base_lanes(&mut self, i: usize, prop: PropId, class: PropClass, value: &[f32]) -> bool {
        if prop == prop::OPACITY.id {
            let id = self.nodes[i].id;
            self.nodes[i].opacity = value[0];
            self.mark_changed(i, prop);
            self.store.record_touch(id, prop, class);
            return true;
        }
        if prop == prop::RADIUS.id || prop == prop::FILL.id {
            let (cur_radius, cur_fill) = self.node_visual(i);
            let (next_radius, next_fill) = if prop == prop::RADIUS.id {
                (Corners::read_lanes(&value[..4]), cur_fill)
            } else {
                (cur_radius, Color::read_lanes(&value[..4]))
            };
            self.snapshot_visual_before_change(i, next_radius, next_fill);
            let id = self.nodes[i].id;
            let old_vis = self.nodes[i].visual;
            let new_vis = self.visuals.intern(id, next_radius, next_fill);
            if old_vis != new_vis {
                self.visuals.release(old_vis, id);
                self.nodes[i].visual = new_vis;
            }
            self.mark_changed(i, prop);
            self.store.record_touch(id, prop, class);
            return true;
        }
        false
    }

    fn try_set_resting_base_lanes(&mut self, idx: usize, prop: PropId, class: PropClass, value: &[f32]) -> bool {
        if prop == prop::OPACITY.id {
            let id = self.resting.nodes[idx].id;
            self.resting.nodes[idx].opacity = value[0];
            self.store.record_touch(id, prop, class);
            return true;
        }
        if prop == prop::RADIUS.id || prop == prop::FILL.id {
            let id = self.resting.nodes[idx].id;
            let old_vis = self.resting.nodes[idx].visual;
            let (cur_radius, cur_fill) = self.visuals.get(old_vis, id);
            let (next_radius, next_fill) = if prop == prop::RADIUS.id {
                (Corners::read_lanes(&value[..4]), cur_fill)
            } else {
                (cur_radius, Color::read_lanes(&value[..4]))
            };
            let new_vis = self.visuals.intern(id, next_radius, next_fill);
            if old_vis != new_vis {
                self.visuals.release(old_vis, id);
                self.resting.nodes[idx].visual = new_vis;
            }
            self.store.record_touch(id, prop, class);
            return true;
        }
        false
    }

    /// Allocates a scene-owned `AnimationStore` track directly, bypassing the base-write fast path
    /// in [`Self::snap`] for tests that exercise track storage and compaction.
    #[cfg(test)]
    pub(crate) fn seed_track<T: Animatable>(&mut self, id: NodeId, prop: Prop<T>, value: T) {
        if let Some(i) = self.active_or_promote(id) {
            self.track_set(i, prop, value);
        }
    }

    /// The property's presented value (last frame), falling back to the node's base value.
    #[inline]
    pub fn get<T: Animatable>(&self, id: NodeId, prop: Prop<T>) -> Option<T> {
        self.get_slot(self.slot_ref(id)?, prop)
    }

    /// Direct-index [`Self::get`] via an [`ExternalSlot`], skipping `SceneIndex`.
    #[inline]
    pub fn get_by_slot<T: Animatable>(&self, slot: ExternalSlot, prop: Prop<T>) -> Option<T> {
        self.get_slot(self.slot_ref_by_ext(slot)?, prop)
    }

    #[inline]
    fn get_slot<T: Animatable>(&self, slot: SlotRef, prop: Prop<T>) -> Option<T> {
        match slot {
            SlotRef::Active(i) => self.store.get(self.nodes[i].id, prop).or_else(|| self.base::<T>(i, prop.id)),
            SlotRef::Resting(r) => {
                self.store.get(self.resting.nodes[r].id, prop).or_else(|| self.resting_base::<T>(r, prop.id))
            }
        }
    }

    /// True when `id` is [`Phase::Present`] at `frame` with no screen-space path and no active track.
    #[inline]
    pub fn is_resting_at(&self, id: NodeId, frame: Rect) -> bool {
        self.slot_ref(id).is_some_and(|slot| self.is_resting_at_slot(slot, frame))
    }

    /// Direct-index [`Self::is_resting_at`] via an [`ExternalSlot`], skipping `SceneIndex`.
    #[inline]
    pub fn is_resting_at_by_slot(&self, slot: ExternalSlot, frame: Rect) -> bool {
        self.slot_ref_by_ext(slot).is_some_and(|s| self.is_resting_at_slot(s, frame))
    }

    #[inline]
    fn is_resting_at_slot(&self, slot: SlotRef, frame: Rect) -> bool {
        match slot {
            SlotRef::Active(i) => {
                let n = &self.nodes[i];
                self.presence_resting(i)
                    && !n.has_path()
                    && self
                        .values(i, prop::FRAME.id)
                        .map_or_else(|| n.display_frame(), Rect::read_lanes)
                        == frame
                    && (self.store.active_len() == 0 || !self.store.is_node_animating(n.id))
            }
            SlotRef::Resting(r) => {
                let rn = &self.resting.nodes[r];
                let cur = if rn.has_pending_frame() {
                    Rect::read_lanes(&self.resting.target_frame(r).edges())
                } else {
                    rn.display_frame()
                };
                cur == frame
                    && (self.store.active_len() == 0 || !self.store.is_node_animating(rn.id))
            }
        }
    }

    /// Active-tier check shared by [`Self::is_pose_settled`] and
    /// [`Self::presented_stationary_top_down`].
    #[inline]
    pub(in crate::scene) fn is_active_pose_settled(&self, i: usize, id: NodeId) -> bool {
        let n = &self.nodes[i];
        let r = &self.rests[i];
        n.last.is_presented()
            && !n.is_dirty()
            && !n.is_retiring()
            && !n.has_path()
            && !n.ride_trailing()
            && !n.has_ride_vertical()
            && self.presence_resting(i)
            && !r.moving
            && r.origin_x == r.rest_x
            && r.origin_y == r.rest_y
            && (self.store.active_len() == 0 || !self.store.is_node_animating(id))
    }

    /// True when `id` is present and its last-presented pose is at rest: either in the lazy
    /// resting tier, or in an active slot that is presented, clean, not retiring, not following a
    /// path, not riding a parent's trailing or vertical edge, presence-resting, stationary at its
    /// exact resting origin/frame, and has no animating store tracks.
    ///
    /// Unlike [`Self::is_resting`], this returns `true` for settled active-tier nodes (which may
    /// still carry static transforms or blur), so callers that assume zero transforms/blur must
    /// keep calling [`Self::is_resting`]. Evaluates `id`'s own last-presented state; call after
    /// [`Self::frame_at`] so ancestor mutations have cascaded.
    #[inline]
    pub fn is_pose_settled(&self, id: NodeId) -> bool {
        self.slot_ref(id).is_some_and(|slot| self.is_pose_settled_slot(slot))
    }

    /// Direct-index [`Self::is_pose_settled`] via an [`ExternalSlot`], skipping `SceneIndex`.
    #[inline]
    pub fn is_pose_settled_by_slot(&self, slot: ExternalSlot) -> bool {
        self.slot_ref_by_ext(slot).is_some_and(|s| self.is_pose_settled_slot(s))
    }

    #[inline]
    fn is_pose_settled_slot(&self, slot: SlotRef) -> bool {
        match slot {
            SlotRef::Resting(_) => true,
            SlotRef::Active(i) => self.is_active_pose_settled(i, self.nodes[i].id),
        }
    }

    #[inline]
    pub(super) fn ensure_prop<T: Animatable>(&mut self, i: usize, p: Prop<T>) {
        self.ensure_prop_raw(i, p.id, p.class, T::LANES);
    }

    fn ensure_prop_raw(&mut self, i: usize, p: PropId, class: PropClass, n: usize) {
        if !self.has_track_raw(i, p)
            && let Some(mut base) = self.base_raw(i, p)
        {
            roundtrip_builtin_base(p, &mut base);
            self.track_set_lanes(i, p, class, &base[..n]);
        }
    }

    #[inline]
    pub(super) fn has_track<T: Animatable>(&self, i: usize, p: Prop<T>) -> bool {
        self.has_track_raw(i, p.id)
    }

    fn has_track_raw(&self, i: usize, p: PropId) -> bool {
        let id = self.nodes[i].id;
        let owner = Some((id, p));
        self.node_track(i, p).is_some_and(|t| self.store.owner(t) == owner)
            || (p == prop::PRESENCE_OPACITY.id
                && !self.presence_opacity_tracks.is_empty()
                && self
                    .presence_opacity_tracks
                    .get(&id.0)
                    .copied()
                    .is_some_and(|t| self.store.owner(t) == owner))
            || self.store.has_raw(id, p)
    }

    /// Returns the live cached [`TrackId`] for `(i, p)`, clearing any stale or mismatched cache
    /// entry (marking `i` changed so it re-presents) and re-binding from `self.store` when the
    /// track was created directly via `store_mut()`.
    #[inline]
    pub(super) fn sync_node_track<T>(&mut self, i: usize, p: Prop<T>) -> Option<TrackId> {
        self.sync_node_track_raw(i, p.id)
    }

    #[inline(never)]
    fn sync_node_track_raw(&mut self, i: usize, p: PropId) -> Option<TrackId> {
        let id = self.nodes[i].id;
        let owner = Some((id, p));
        let mut had_stale_cache = false;
        if (p.0 as usize) < B {
            if let Some(tid) = self.node_track(i, p) {
                if self.store.owner(tid) == owner {
                    return Some(tid);
                }
                self.clear_node_track(i, p);
                had_stale_cache = true;
            }
        } else if p == prop::PRESENCE_OPACITY.id
            && !self.presence_opacity_tracks.is_empty()
            && let Some(tid) = self.presence_opacity_tracks.get(&id.0).copied()
        {
            if self.store.owner(tid) == owner {
                return Some(tid);
            }
            self.presence_opacity_tracks.remove(&id.0);
            had_stale_cache = true;
        }
        let Some(tid) = self.store.track_id_raw(id, p) else {
            if had_stale_cache {
                self.mark_changed(i, p);
            }
            return None;
        };
        if (p.0 as usize) < B {
            self.set_node_track(i, p, tid);
        } else if p == prop::PRESENCE_OPACITY.id {
            self.presence_opacity_tracks.insert(id.0, tid);
        }
        if had_stale_cache {
            self.mark_changed(i, p);
        }
        Some(tid)
    }

    /// Binds any pre-existing live tracks for active node `i` from `self.store` into the node's
    /// track cache and marks `i` changed according to each track's property scope.
    pub(super) fn bind_existing_store_tracks(&mut self, i: usize) {
        let id = self.nodes[i].id;
        if !self.store.has_node_tracks(id) {
            return;
        }
        let nodes = &mut self.nodes;
        let hot_tracks = &mut self.hot_tracks;
        let cold_tracks = &mut self.cold_tracks;
        let presence_opacity_tracks = &mut self.presence_opacity_tracks;
        let dirty_slots = &mut self.dirty_slots;
        let dirty_all = self.dirty_all;
        self.store.for_each_node_track(id, |p, tid| {
            if (p.0 as usize) < B {
                Self::set_node_track_parts(nodes, hot_tracks, cold_tracks, i, p, tid);
            } else if p == prop::PRESENCE_OPACITY.id {
                presence_opacity_tracks.insert(id.0, tid);
            }
            Self::push_changed(nodes, dirty_slots, dirty_all, i, p);
        });
    }

    fn is_base_lanes(&self, i: usize, p: PropId, value: &[f32]) -> bool {
        self.base_raw(i, p).is_some_and(|mut b| {
            roundtrip_builtin_base(p, &mut b);
            &b[..value.len()] == value
        })
    }

    /// The property has no track and `value` is its base value: it shows `value` already, and
    /// a node that never moves keeps no track for it.
    #[inline]
    pub(super) fn at_base<T: Animatable>(&self, i: usize, p: Prop<T>, value: T) -> bool {
        let v = lanes(&value);
        !self.has_track_raw(i, p.id) && self.is_base_lanes(i, p.id, &v[..T::LANES])
    }

    #[inline]
    pub(super) fn base<T: Animatable>(&self, i: usize, p: PropId) -> Option<T> {
        self.base_raw(i, p).map(|l| T::read_lanes(&l[..T::LANES]))
    }

    #[inline(never)]
    fn base_raw(&self, i: usize, p: PropId) -> Option<[f32; MAX_LANES]> {
        let n = &self.nodes[i];
        let mut l = [0.0; MAX_LANES];
        match p {
            x if x == prop::OPACITY.id => l[0] = n.opacity,
            x if x == prop::SCALE.id || x == prop::PRESENCE.id || x == prop::PRESENCE_OPACITY.id => l[0] = 1.0,
            x if x == prop::FRAME.id => l[..4].copy_from_slice(&n.frame.edges()),
            x if x == prop::RADIUS.id => l[..4].copy_from_slice(&self.node_visual(i).0.0),
            x if x == prop::FILL.id => l = lanes(&self.node_visual(i).1),
            x if x == prop::OFFSET.id || x == prop::ROTATION.id || x == prop::BLUR.id || x == prop::MASK.id => {}
            _ => return None,
        }
        Some(l)
    }

    pub(super) fn current<T: Animatable>(&self, i: usize, p: Prop<T>) -> Option<T> {
        let t = self.node_track(i, p.id)?;
        self.sample(t).map(|(x, _)| T::read_lanes(&x[..T::LANES]))
    }

    #[inline]
    pub(super) fn track_set<T: Animatable>(&mut self, i: usize, p: Prop<T>, value: T) {
        let v = lanes(&value);
        self.track_set_lanes(i, p.id, p.class, &v[..T::LANES]);
    }

    fn track_set_lanes(&mut self, i: usize, p: PropId, class: PropClass, value: &[f32]) {
        let (id, changed) = self.store.set_changed_lanes(self.nodes[i].id, p, class, value);
        self.record_track(i, p, id, changed);
    }

    #[inline]
    pub(super) fn track_animate<T: Animatable>(&mut self, i: usize, p: Prop<T>, target: T, anim: Anim) {
        let v = lanes(&target);
        self.track_animate_lanes(i, p.id, p.class, &v[..T::LANES], anim);
    }

    fn track_animate_lanes(&mut self, i: usize, p: PropId, class: PropClass, target: &[f32], anim: Anim) {
        let (id, changed) = self.store.animate_changed_lanes(self.nodes[i].id, p, class, target, anim);
        self.record_track(i, p, id, changed);
    }

    /// Remembers built-in props' tracks on the node (custom props live only in the store), and
    /// marks it to present again if the track changed.
    fn record_track(&mut self, i: usize, p: PropId, id: TrackId, changed: bool) {
        self.store.set_scene_owned(id, true);
        if (p.0 as usize) < B {
            self.set_node_track(i, p, id);
        } else if p == prop::PRESENCE_OPACITY.id {
            self.presence_opacity_tracks.insert(self.nodes[i].id.0, id);
        }
        if changed {
            self.mark_changed(i, p);
        }
    }

    pub(super) fn intent(&mut self, id: NodeId, bits: u32, seconds: f32) {
        if self.trace.is_some() {
            self.intents.push((id, bits, seconds));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snap_visual_props_updates_base_without_allocating_tracks() {
        let mut s = Scene::new();
        let id = NodeId(10);
        let rest_id = NodeId(11);
        let r = Rect::new(0.0, 0.0, 40.0, 20.0);
        s.insert(id, NodeSpec::new(r), Mount::Initial);
        s.insert_lazy_resting(rest_id, None, None, r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0);

        // Unpresented resting node updates in place without promoting or creating a track.
        s.snap(rest_id, prop::OPACITY, 0.6);
        s.snap(rest_id, prop::RADIUS, Corners::all(6.0));
        s.snap(rest_id, prop::FILL, Color::rgba(0.2, 0.4, 0.8, 1.0));
        assert!(s.is_resting(rest_id));
        assert_eq!(s.store().track_len(), 0);

        s.frame_at(0.0);
        let before = s.presented(id).unwrap();
        let red = Color::rgba(0.9, 0.1, 0.2, 1.0);
        s.snap(id, prop::OPACITY, 0.5);
        s.snap(id, prop::RADIUS, Corners::all(8.0));
        s.snap(id, prop::FILL, red);
        assert_eq!(s.store().track_len(), 0);
        // Pre-frame `presented()` remains isolated at the prior snapshot.
        assert_eq!(s.presented(id).unwrap().fill, before.fill);
        assert_eq!(s.presented(id).unwrap().radius, before.radius);
        assert_eq!(s.presented(id).unwrap().opacity, before.opacity);

        let out = s.frame_at(1.0 / 60.0);
        assert!(out.changed.iter().any(|p| p.node == id));
        let after = s.presented(id).unwrap();
        assert!((after.opacity - 0.5).abs() < 1e-6);
        assert_eq!(after.radius, Corners::all(8.0));
        assert_eq!(after.fill, Color::read_lanes(&lanes(&red)[..4]));
        assert_eq!(s.store().track_len(), 0);

        // Subsequent animation starts from the updated base value and allocates a track.
        s.animate(id, prop::OPACITY, 0.1, Spring::SMOOTH);
        assert_eq!(s.store().track_len(), 1);
        s.frame_at(2.0 / 60.0);
        let mid = s.presented(id).unwrap().opacity;
        assert!(mid < 0.5 && mid > 0.1, "expected fade from 0.5 toward 0.1, got {mid}");
    }

    #[test]
    fn is_resting_at_tracks_presence_frame_and_active_animations() {
        let mut s = Scene::new();
        let id = NodeId(1);
        let r0 = Rect::new(0.0, 0.0, 40.0, 20.0);
        let r1 = Rect::new(10.0, 0.0, 40.0, 20.0);
        assert!(!s.is_resting_at(id, r0));

        s.insert(id, NodeSpec::new(r0), Mount::Initial);
        assert!(s.is_resting_at(id, r0));
        assert!(!s.is_resting_at(id, r1));

        s.set_frame(id, r1, Spring::SMOOTH);
        assert!(!s.is_resting_at(id, r0));
        assert!(!s.is_resting_at(id, r1), "still springing toward r1");
        s.frame_at(5.0);
        assert!(s.is_resting_at(id, r1));

        s.animate(id, prop::OPACITY, 0.5, Spring::SMOOTH);
        assert!(!s.is_resting_at(id, r1), "active property track blocks resting fast path");
        s.frame_at(10.0);
        assert!(s.is_resting_at(id, r1));

        s.remove(id);
        assert!(!s.is_resting_at(id, r1), "exiting node is not resting");
    }

    #[test]
    fn is_pose_settled_distinguishes_settled_active_from_moving_or_riding() {
        let mut s = Scene::new();
        let rest_id = NodeId(1);
        let id = NodeId(2);
        let r0 = Rect::new(0.0, 0.0, 40.0, 20.0);
        let r1 = Rect::new(10.0, 0.0, 40.0, 20.0);

        assert!(!s.is_pose_settled(id), "missing node is not pose-settled");

        s.insert_lazy_resting(rest_id, None, None, r0, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0);
        assert!(s.is_resting(rest_id));
        assert!(s.is_pose_settled(rest_id));

        s.insert(id, NodeSpec::new(r0), Mount::Initial);
        assert!(!s.is_resting(id));
        assert!(!s.is_pose_settled(id), "unpresented active node is not pose-settled");

        s.frame_at(0.0);
        assert!(!s.is_resting(id), "active tier remains unchanged");
        assert!(s.is_pose_settled(id), "presented stationary active node is pose-settled");

        s.set_frame(id, r1, Spring::SMOOTH);
        assert!(!s.is_pose_settled(id), "dirty active node before frame_at");
        s.frame_at(1.0 / 60.0);
        assert!(!s.is_pose_settled(id), "still springing toward r1");
        assert!(s.is_pose_settled(rest_id), "unrelated resting node stays pose-settled");

        s.frame_at(5.0);
        assert!(!s.is_resting(id), "settled active node remains in active tier");
        assert!(s.is_pose_settled(id), "settled active node is pose-settled");

        // Static non-zero offset is dirty until stepped, then settled again.
        s.set(id, prop::OFFSET, Vec2::new(12.0, -4.0));
        assert!(!s.is_pose_settled(id), "offset update marks active node dirty before frame_at");
        s.frame_at(6.0);
        assert!(s.is_pose_settled(id), "static offset is pose-settled once presented");

        // Active node riding a parent's trailing or vertical edge stays excluded.
        s.set_ride_trailing(id, true);
        s.frame_at(7.0);
        assert!(!s.is_pose_settled(id), "ride_trailing node must not be pose-settled");
        s.set_ride_trailing(id, false);
        s.frame_at(8.0);
        assert!(s.is_pose_settled(id));

        s.set_ride_vertical(id, 1.0);
        s.frame_at(9.0);
        assert!(!s.is_pose_settled(id), "ride_vertical node must not be pose-settled");
        s.set_ride_vertical(id, 0.0);
        s.frame_at(10.0);
        assert!(s.is_pose_settled(id));

        // Active property track and retiring flag both block pose-settled.
        s.animate(id, prop::OPACITY, 0.5, Spring::SMOOTH);
        assert!(!s.is_pose_settled(id), "active property track blocks pose-settled");
        s.frame_at(15.0);
        assert!(s.is_pose_settled(id));

        let Some(SlotRef::Active(slot)) = s.slot_ref(id) else {
            panic!("expected active slot");
        };
        s.nodes[slot].set_retiring(true);
        assert!(!s.is_pose_settled(id), "retiring node must not be pose-settled");
        s.nodes[slot].set_retiring(false);

        s.remove(id);
        assert!(!s.is_pose_settled(id), "removed node is not pose-settled");
    }
}
