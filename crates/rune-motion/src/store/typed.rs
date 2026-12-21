//! The typed API: set, animate, release and read one property of one node.
use super::*;

enum ReleaseRaw {
    Spring { target: [f32; MAX_LANES], spring: Spring },
    Decay(Decay),
    DecayClamped { decay: Decay, min: [f32; MAX_LANES], max: [f32; MAX_LANES], spring: Spring },
}

impl AnimationStore {
    /// Sets a value immediately: direct manipulation, no animation, cancels anything running.
    /// The first `set` or `animate` of a property creates its track.
    #[inline]
    pub fn set<T: Animatable>(&mut self, node: NodeId, prop: Prop<T>, value: T) -> TrackId {
        let v = lanes(&value);
        self.set_lanes(node, prop.id, prop.class, &v[..T::LANES])
    }

    #[inline(never)]
    fn set_lanes(&mut self, node: NodeId, prop: PropId, class: PropClass, v: &[f32]) -> TrackId {
        let id = self.set_changed_lanes(node, prop, class, v).0;
        self.set_scene_owned(id, false);
        id
    }

    /// [`set`](Self::set) over encoded lanes, and whether it changed anything: setting a track
    /// already at rest on `v` leaves it, and what it last presented, as they are.
    #[inline(never)]
    pub(crate) fn set_changed_lanes(
        &mut self,
        node: NodeId,
        prop: PropId,
        class: PropClass,
        v: &[f32],
    ) -> (TrackId, bool) {
        if !self.index.is_empty()
            && let Some(&t) = self.index.get(&(node.0, prop.0))
        {
            self.check_lanes(t as usize, v.len());
            if self.at_rest_on(t as usize, v) {
                return (self.id_of(t as usize), false);
            }
        }
        let (t, _) = self.ensure(node, prop, class, v);
        self.set_raw(t, v);
        (self.id_of(t as usize), true)
    }

    /// Track `t` is settled exactly on `v`: nothing running, scheduled or stacked on any lane.
    fn at_rest_on(&self, t: usize, v: &[f32]) -> bool {
        let l0 = self.t_lane0[t] as usize;
        self.t_slot[t] == NONE && self.t_meta[t].token == 0 && v.iter().enumerate().all(|(i, &x)| {
            let l = l0 + i;
            self.l_target[l] == x && self.l_value[l] == x && self.l_vel[l] == 0.0
                && self.l_pending[l] == NONE && self.l_more[l] == NONE && self.l_layer[l].kind == Kind::Rest
        })
    }

    /// True when `id` is live, dormant, holds no completion token, and every lane's target and
    /// presented value match `base` bit-for-bit with zero velocity and no extra/pending layers.
    pub(crate) fn is_track_at_rest_on_bits(&self, id: TrackId, base: &[f32]) -> bool {
        if !self.contains(id) {
            return false;
        }
        let t = id.index as usize;
        if self.t_slot[t] != NONE || self.t_meta[t].token != 0 || self.t_n[t] as usize != base.len() {
            return false;
        }
        let l0 = self.t_lane0[t] as usize;
        base.iter().enumerate().all(|(i, &x)| {
            let l = l0 + i;
            self.l_target[l].to_bits() == x.to_bits()
                && self.l_value[l].to_bits() == x.to_bits()
                && self.l_vel[l] == 0.0
                && self.l_pending[l] == NONE
                && self.l_more[l] == NONE
                && self.l_layer[l].kind == Kind::Rest
        })
    }

    /// Removes a live track directly by its generational [`TrackId`].
    pub(crate) fn remove_track_id(&mut self, id: TrackId) {
        if !self.contains(id) {
            return;
        }
        let t = id.index;
        let node = self.t_meta[t as usize].node;
        self.unlink_node(node, t);
        self.free_track(t as usize);
    }

    /// Animates a property to `target`. Retargets from the exact current position and velocity.
    /// The first time a property is seen it is *set* instead: nothing animates on first mount.
    /// An unchanged target is a no-op (the running trajectory is kept).
    #[inline]
    pub fn animate<T: Animatable>(
        &mut self,
        node: NodeId,
        prop: Prop<T>,
        target: T,
        anim: impl Into<Anim>,
    ) -> TrackId {
        let anim = anim.into();
        let v = lanes(&target);
        self.animate_lanes(node, prop.id, prop.class, &v[..T::LANES], anim)
    }

    #[inline(never)]
    fn animate_lanes(&mut self, node: NodeId, prop: PropId, class: PropClass, v: &[f32], anim: Anim) -> TrackId {
        let id = self.animate_changed_lanes(node, prop, class, v, anim).0;
        self.set_scene_owned(id, false);
        id
    }

    /// Pulses a property toward `active` with `enter`, then schedules `rest` with `leave`.
    ///
    /// Due delayed segments are applied first; any still-future pending segments (such as a prior
    /// pulse's delayed return to `rest`) are cancelled before `enter` runs, so re-pulsing while
    /// already moving toward or holding `active` preserves the in-flight `enter` trajectory
    /// instead of restarting it.
    pub fn pulse<T: Animatable>(
        &mut self,
        node: NodeId,
        prop: Prop<T>,
        active: T,
        enter: impl Into<Anim>,
        rest: T,
        leave: impl Into<Anim>,
    ) -> TrackId {
        self.cancel_pending_for_raw(node, prop.id, T::LANES);
        let enter = enter.into();
        let active = lanes(&active);
        self.animate_lanes(node, prop.id, prop.class, &active[..T::LANES], enter);
        let leave = leave.into();
        let rest = lanes(&rest);
        self.animate_lanes(node, prop.id, prop.class, &rest[..T::LANES], leave)
    }

    /// Flushes due delayed segments on `(node, prop)`, then cancels remaining future pending
    /// segments while preserving running trajectories and scene-owned status.
    #[inline(never)]
    pub(crate) fn cancel_pending_for_raw(&mut self, node: NodeId, prop: PropId, n: usize) {
        if self.index.is_empty() {
            return;
        }
        let Some(&t) = self.index.get(&(node.0, prop.0)) else {
            return;
        };
        let t = t as usize;
        self.check_lanes(t, n);
        let now = self.time_of(t);
        if self.t_next_due[t] <= now {
            self.apply_due(t, now);
        }
        let l0 = self.t_lane0[t] as usize;
        if !(l0..l0 + self.t_n[t] as usize).any(|l| self.l_pending[l] != NONE) {
            return;
        }
        self.cancel_track_pending(t);
        self.take_token(t, false);
        self.t_meta[t].epoch = self.t_meta[t].epoch.wrapping_add(1);
        self.recompute(t);
        self.t_meta[t].logical_at = self.t_settle_at[t].max(now);
    }

    /// [`animate`](Self::animate) over encoded lanes, and whether it changed anything (an
    /// unchanged target doesn't).
    #[inline(never)]
    pub(crate) fn animate_changed_lanes(
        &mut self,
        node: NodeId,
        prop: PropId,
        class: PropClass,
        v: &[f32],
        anim: Anim,
    ) -> (TrackId, bool) {
        if self.index.is_empty() {
            return self.set_changed_lanes(node, prop, class, v);
        }
        match self.index.get(&(node.0, prop.0)).copied() {
            None => self.set_changed_lanes(node, prop, class, v),
            Some(t) => {
                self.check_lanes(t as usize, v.len());
                let changed = self.animate_raw(t as usize, v, anim, None);
                (self.id_of(t as usize), changed)
            }
        }
    }

    /// Animates with an explicit per-lane starting velocity (gesture handoff).
    #[inline]
    pub fn animate_with_velocity<T: Animatable>(
        &mut self,
        node: NodeId,
        prop: Prop<T>,
        target: T,
        velocity: T,
        anim: impl Into<Anim>,
    ) -> TrackId {
        let v = lanes(&target);
        let vel = lanes(&velocity);
        let (t, created) = self.ensure(node, prop.id, prop.class, &v[..T::LANES]);
        self.finish_animate_with_velocity(t, created, &v[..T::LANES], &vel[..T::LANES], anim.into())
    }

    #[inline(never)]
    pub(crate) fn animate_with_velocity_lanes(
        &mut self,
        node: NodeId,
        prop: PropId,
        class: PropClass,
        target: &[f32],
        velocity: &[f32],
        anim: Anim,
    ) -> TrackId {
        let (t, created) = self.ensure(node, prop, class, target);
        self.finish_animate_with_velocity(t, created, target, velocity, anim)
    }

    #[inline(never)]
    fn finish_animate_with_velocity(
        &mut self,
        t: u32,
        created: bool,
        target: &[f32],
        velocity: &[f32],
        anim: Anim,
    ) -> TrackId {
        let t = t as usize;
        let changed = self.animate_raw(t, target, anim, Some(velocity));
        if created && !changed {
            self.mark_set_touched(t);
        }
        let id = self.id_of(t);
        self.set_scene_owned(id, false);
        id
    }

    /// Hands a released gesture to physics, from its current value and the given velocity.
    pub fn release<T: Animatable>(&mut self, node: NodeId, prop: Prop<T>, velocity: T, how: Release<T>) -> TrackId {
        let t = self.prepare_release(node, prop.id, T::LANES);
        let vel = lanes(&velocity);
        let cur = lanes(&self.sample(node, prop).expect("release: set the value before releasing it"));
        let raw = match how {
            Release::Spring { target, spring } => ReleaseRaw::Spring { target: lanes(&target), spring },
            Release::Decay(d) => ReleaseRaw::Decay(d),
            Release::DecayClamped { decay, min, max, spring } => {
                ReleaseRaw::DecayClamped { decay, min: lanes(&min), max: lanes(&max), spring }
            }
        };
        self.finish_release(t, &cur[..T::LANES], &vel[..T::LANES], raw)
    }

    #[inline(never)]
    fn prepare_release(&mut self, node: NodeId, prop: PropId, n: usize) -> usize {
        let t = *self.index.get(&(node.0, prop.0)).expect("release: set the value before releasing it") as usize;
        self.check_lanes(t, n);
        let now = self.time_of(t);
        if self.t_next_due[t] <= now {
            self.apply_due(t, now);
        }
        t
    }

    #[inline(never)]
    fn finish_release(&mut self, t: usize, cur: &[f32], vel: &[f32], how: ReleaseRaw) -> TrackId {
        let n = vel.len();
        match how {
            ReleaseRaw::Spring { target, spring } => {
                self.animate_raw(t, &target[..n], Anim::new(Curve::Spring(spring)), Some(vel));
            }
            ReleaseRaw::Decay(d) => {
                // The decay's target is computed per lane from (x, v); pass the current values.
                self.animate_raw(t, cur, Anim::new(Curve::Decay(d)), Some(vel));
            }
            ReleaseRaw::DecayClamped { decay, min, max, spring } => {
                let (lo, hi) = (min, max);
                let now = self.time_of(t);
                let k = decay.k();
                let l0 = self.t_lane0[t] as usize;
                let eps = self.t_meta[t].class.eps(self.pixel_scale);
                let spring_dur = f64::from(Curve::Spring(spring).logical_duration());
                let mut max_end = now;
                for i in 0..n {
                    let l = l0 + i;
                    let x = cur[i];
                    let v = if vel[i].is_finite() { vel[i] } else { 0.0 };
                    // Non-finite bounds stay unbounded on their side; swapped finite bounds still order cleanly.
                    let (lo, hi) = (
                        if lo[i].is_finite() { lo[i] } else { f32::NEG_INFINITY },
                        if hi[i].is_finite() { hi[i] } else { f32::INFINITY },
                    );
                    let (lo, hi) = if lo <= hi { (lo, hi) } else { (hi, lo) };
                    self.cancel_pending(l);
                    if x < lo || x > hi {
                        let bound = x.max(lo).min(hi);
                        let dur = self.start_lane(l, now, bound, Curve::Spring(spring), Blend::Merge, Some(v), eps);
                        max_end = max_end.max(now + f64::from(dur));
                        continue;
                    }
                    let proj = x + v / k;
                    if !proj.is_finite() {
                        let target = if v > 0.0 && hi.is_finite() {
                            hi
                        } else if v < 0.0 && lo.is_finite() {
                            lo
                        } else {
                            x
                        };
                        let dur = self.start_lane(l, now, target, Curve::Spring(spring), Blend::Merge, Some(v), eps);
                        max_end = max_end.max(now + f64::from(dur));
                        continue;
                    }
                    let dur = self.start_lane(l, now, x, Curve::Decay(decay), Blend::Merge, Some(v), eps);
                    let bound = if proj > hi { Some(hi) } else if proj < lo { Some(lo) } else { None };
                    if let Some(b) = bound {
                        let tau = decay_reaches(x, v, b, k, eps.pos);
                        let at = now + tau;
                        self.push_pending(l, Pending {
                            at,
                            target: b,
                            velocity: f32::NAN,
                            curve: Curve::Spring(spring),
                            blend: Blend::Merge,
                            rest_within: None,
                            next: NONE,
                        });
                        max_end = max_end.max(at + spring_dur);
                    } else {
                        max_end = max_end.max(now + f64::from(dur));
                    }
                }
                self.commit_scheduled(t, max_end, 0);
            }
        }
        let id = self.id_of(t);
        self.set_scene_owned(id, false);
        id
    }

    #[inline]
    fn get_lanes(&self, node: NodeId, prop: PropId, n: usize) -> Option<&[f32]> {
        if !self.has_prop_bucket(prop) {
            return None;
        }
        let t = *self.index.get(&(node.0, prop.0))? as usize;
        self.check_lanes(t, n);
        let l0 = self.t_lane0[t] as usize;
        Some(&self.l_value[l0..l0 + n])
    }

    /// The value presented at the last `tick` (what's on screen).
    #[inline]
    pub fn get<T: Animatable>(&self, node: NodeId, prop: Prop<T>) -> Option<T> {
        self.get_lanes(node, prop.id, T::LANES).map(T::read_lanes)
    }

    #[inline]
    fn velocity_lanes(&self, node: NodeId, prop: PropId, n: usize) -> Option<&[f32]> {
        if !self.has_prop_bucket(prop) {
            return None;
        }
        let t = *self.index.get(&(node.0, prop.0))? as usize;
        self.check_lanes(t, n);
        let l0 = self.t_lane0[t] as usize;
        Some(&self.l_vel[l0..l0 + n])
    }

    /// The velocity at the last `tick`, in units per second.
    #[inline]
    pub fn velocity<T: Animatable>(&self, node: NodeId, prop: Prop<T>) -> Option<T> {
        self.velocity_lanes(node, prop.id, T::LANES).map(T::read_lanes)
    }

    /// Samples `prop` on `node` at future store time `store_now` (on the track's own clock)
    /// without mutating the store, returning `None` when absent, inactive, frozen, waiting on a
    /// delayed segment, due for a delayed segment at or before `next_now`, or settling at or
    /// before `next_now`. Matches `tick`'s exact lane-summation order bit-for-bit.
    pub fn sample_if_moving_at<T: Animatable>(&self, node: NodeId, prop: Prop<T>, store_now: f64) -> Option<T> {
        let mut out = [0.0; MAX_LANES];
        self.sample_lanes_if_moving_at(node, prop.id, T::LANES, store_now, &mut out)
            .then(|| T::read_lanes(&out[..T::LANES]))
    }

    #[inline(never)]
    fn sample_lanes_if_moving_at(
        &self,
        node: NodeId,
        prop: PropId,
        n: usize,
        store_now: f64,
        out: &mut [f32; MAX_LANES],
    ) -> bool {
        if self.active.is_empty() {
            return false;
        }
        let Some(&t) = self.index.get(&(node.0, prop.0)) else {
            return false;
        };
        let t = t as usize;
        self.check_lanes(t, n);
        if self.t_slot[t] == NONE || self.frozen(t) { return false; }
        let c = self.t_clock[t];
        let next_now = if c == 0 { store_now } else { self.time_of(t) + (store_now - self.now) * f64::from(self.clock_scale(c)) };
        if !next_now.is_finite() || self.t_next_due[t] <= next_now || next_now >= self.t_settle_at[t] {
            return false;
        }
        let l0 = self.t_lane0[t] as usize;
        for (i, slot) in out.iter_mut().enumerate().take(n) {
            let l = l0 + i;
            let mut val = self.l_target[l] + self.l_layer[l].sample(next_now).0;
            let mut m = self.l_more[l];
            if m != NONE {
                let mut o2 = 0.0f32;
                while m != NONE {
                    let e = &self.extra[m as usize];
                    if next_now < e.layer.end { o2 += e.layer.sample(next_now).0; }
                    m = e.next;
                }
                val += o2;
            }
            *slot = val;
        }
        true
    }

    /// True when `set` touched at least one track that the next `tick` has not yet drained.
    #[inline]
    pub fn has_pending_sets(&self) -> bool { !self.set_touched.is_empty() }

    /// True when at least one track was started or retargeted since the last `tick`.
    #[inline]
    #[doc(hidden)]
    pub fn has_pending_starts(&self) -> bool { !self.starts.is_empty() }

    /// Monotonic counter incremented whenever a live track is freed.
    #[inline]
    #[doc(hidden)]
    pub fn track_remove_gen(&self) -> u64 { self.track_remove_gen }

    /// True when `set_touched` still holds at least one live track (ignoring tracks of nodes that
    /// were unmounted before the next `tick`).
    #[inline]
    pub(crate) fn has_live_pending_sets(&self) -> bool {
        self.set_touched.iter().any(|&id| self.contains(id))
    }

    /// Emits an immediate `MotionEvent::Completed { finished: true }` for a no-op animation that
    /// already rests at its target without allocating a track.
    #[inline]
    pub(crate) fn push_completed(&mut self, node: NodeId, prop: PropId, token: u64) {
        self.events.push(MotionEvent::Completed { token, node, prop, finished: true });
    }

    #[inline(never)]
    fn sample_lanes_raw(
        &self,
        node: NodeId,
        prop: PropId,
        n: usize,
        velocity: bool,
        out: &mut [f32; MAX_LANES],
    ) -> bool {
        if self.index.is_empty() {
            return false;
        }
        let Some(&t) = self.index.get(&(node.0, prop.0)) else {
            return false;
        };
        let t = t as usize;
        self.check_lanes(t, n);
        let l0 = self.t_lane0[t] as usize;
        let now = self.time_of(t);
        for (i, slot) in out.iter_mut().enumerate().take(n) {
            let (val, vel) = self.sample_lane(l0 + i, now);
            *slot = if velocity { vel } else { val };
        }
        true
    }

    /// The exact value at the current `now()` (may be between ticks).
    pub fn sample<T: Animatable>(&self, node: NodeId, prop: Prop<T>) -> Option<T> {
        let mut out = [0.0; MAX_LANES];
        self.sample_lanes_raw(node, prop.id, T::LANES, false, &mut out)
            .then(|| T::read_lanes(&out[..T::LANES]))
    }

    /// The exact velocity at the current `now()`.
    pub fn sample_velocity<T: Animatable>(&self, node: NodeId, prop: Prop<T>) -> Option<T> {
        let mut out = [0.0; MAX_LANES];
        self.sample_lanes_raw(node, prop.id, T::LANES, true, &mut out)
            .then(|| T::read_lanes(&out[..T::LANES]))
    }

    #[inline]
    fn origin_lanes(&self, node: NodeId, prop: PropId, n: usize) -> Option<&[f32]> {
        if self.index.is_empty() {
            return None;
        }
        let t = *self.index.get(&(node.0, prop.0))? as usize;
        self.check_lanes(t, n);
        let l0 = self.t_lane0[t] as usize;
        Some(&self.l_origin[l0..l0 + n])
    }

    /// Where the property's current segment started (`l_origin`).
    #[inline]
    pub fn origin<T: Animatable>(&self, node: NodeId, prop: Prop<T>) -> Option<T> {
        self.origin_lanes(node, prop.id, T::LANES).map(T::read_lanes)
    }

    fn target_lanes(&self, node: NodeId, prop: PropId, n: usize, out: &mut [f32; MAX_LANES]) -> bool {
        if !self.has_prop_bucket(prop) {
            return false;
        }
        let Some(&t) = self.index.get(&(node.0, prop.0)) else {
            return false;
        };
        let t = t as usize;
        self.check_lanes(t, n);
        let l0 = self.t_lane0[t] as usize;
        for (i, slot) in out.iter_mut().enumerate().take(n) {
            *slot = self.final_target(l0 + i);
        }
        true
    }

    /// Where the property is going (the latest target, including delayed ones).
    #[inline]
    pub fn target<T: Animatable>(&self, node: NodeId, prop: Prop<T>) -> Option<T> {
        let mut out = [0.0; MAX_LANES];
        self.target_lanes(node, prop.id, T::LANES, &mut out)
            .then(|| T::read_lanes(&out[..T::LANES]))
    }

    #[inline]
    pub fn has<T>(&self, node: NodeId, prop: Prop<T>) -> bool {
        !self.index.is_empty() && self.index.contains_key(&(node.0, prop.id.0))
    }

    #[inline]
    pub fn is_animating<T>(&self, node: NodeId, prop: Prop<T>) -> bool {
        !self.active.is_empty()
            && self.has_prop_bucket(prop.id)
            && self.index.get(&(node.0, prop.id.0)).is_some_and(|&t| self.t_slot[t as usize] != NONE)
    }

    /// True when `prop` on `node` is actively moving now (not settled, frozen on a stopped clock,
    /// or waiting on a delayed start).
    #[inline]
    pub fn is_moving<T>(&self, node: NodeId, prop: Prop<T>) -> bool {
        !self.active.is_empty()
            && self.has_prop_bucket(prop.id)
            && self.index.get(&(node.0, prop.id.0)).is_some_and(|&t| {
                let t = t as usize;
                self.t_slot[t] != NONE && matches!(self.mode(t), tracks::Mode::Moving | tracks::Mode::Due)
            })
    }

    /// True when lane `lane` of `prop` on `node` is currently animating (running, stacked or
    /// waiting on a delayed start). Out-of-range lanes return `false`.
    #[inline]
    pub fn is_lane_animating<T>(&self, node: NodeId, prop: Prop<T>, lane: usize) -> bool {
        self.is_lane_animating_raw(node, prop.id, lane)
    }

    #[inline(never)]
    fn is_lane_animating_raw(&self, node: NodeId, prop: PropId, lane: usize) -> bool {
        if self.active.is_empty() {
            return false;
        }
        let Some(&t) = self.index.get(&(node.0, prop.0)) else { return false };
        let t = t as usize;
        if self.t_slot[t] == NONE || lane >= self.t_n[t] as usize {
            return false;
        }
        let l = self.t_lane0[t] as usize + lane;
        if self.l_pending[l] != NONE {
            return true;
        }
        let now = self.time_of(t);
        if self.l_layer[l].kind != Kind::Rest && self.l_layer[l].end > now {
            return true;
        }
        let mut m = self.l_more[l];
        while m != NONE {
            if self.extra[m as usize].layer.end > now {
                return true;
            }
            m = self.extra[m as usize].next;
        }
        false
    }

    /// True when any property track on `node` is currently active.
    #[inline]
    pub fn is_node_animating(&self, node: NodeId) -> bool {
        if self.active.is_empty() {
            return false;
        }
        if self.active.len() <= 4 {
            return self.active.iter().any(|&t| self.t_meta[t as usize].node == node);
        }
        let mut t = self.node_head.get(&node.0).copied().unwrap_or(NONE);
        while t != NONE {
            if self.t_slot[t as usize] != NONE {
                return true;
            }
            t = self.t_meta[t as usize].node_next;
        }
        false
    }

    #[inline]
    pub(crate) fn track_id_raw(&self, node: NodeId, prop: PropId) -> Option<TrackId> {
        if self.index.is_empty() {
            return None;
        }
        self.index.get(&(node.0, prop.0)).map(|&t| self.id_of(t as usize))
    }

    #[inline]
    pub fn track_id<T>(&self, node: NodeId, prop: Prop<T>) -> Option<TrackId> {
        self.track_id_raw(node, prop.id)
    }

    /// Is this exact track (not a reused slot) alive?
    pub fn contains(&self, id: TrackId) -> bool {
        self.t_meta.get(id.index as usize).is_some_and(|m| m.is_alive() && m.generation == id.generation)
    }

    /// True once the track is at rest (or gone).
    pub fn is_settled(&self, id: TrackId) -> bool {
        !self.contains(id) || self.t_slot[id.index as usize] == NONE
    }

    /// Bumps every time the track gets a new animation; choreography uses it to tell whether a
    /// track it started was taken over by something else.
    pub fn epoch(&self, id: TrackId) -> Option<u32> {
        self.contains(id).then(|| self.t_meta[id.index as usize].epoch)
    }

    /// When the track's latest animation logically completes (SwiftUI `.logicallyComplete`), in
    /// the store's time. On a scaled clock it's projected at the clock's current scale; a stopped
    /// clock never gets there.
    pub fn logical_end(&self, id: TrackId) -> Option<f64> {
        let t = id.index as usize;
        self.contains(id).then(|| {
            let at = self.t_meta[t].logical_at;
            if self.t_clock[t] == 0 {
                return at;
            }
            let rem = at - self.time_of(t);
            let scale = self.clocks[self.t_clock[t] as usize].scale as f64;
            if rem <= 0.0 { self.now + rem } else if scale == 0.0 { f64::INFINITY } else { self.now + rem / scale }
        })
    }

    /// The node and property a track belongs to.
    pub fn owner(&self, id: TrackId) -> Option<(NodeId, PropId)> {
        self.contains(id).then(|| {
            let m = &self.t_meta[id.index as usize];
            (m.node, m.prop)
        })
    }

    /// Removes one property's track.
    #[inline]
    pub fn remove<T>(&mut self, node: NodeId, prop: Prop<T>) {
        self.remove_raw(node, prop.id);
    }

    #[inline(never)]
    fn remove_raw(&mut self, node: NodeId, prop: PropId) {
        if self.index.is_empty() {
            return;
        }
        if let Some(t) = self.index.get(&(node.0, prop.0)).copied() {
            self.unlink_node(node, t);
            self.free_track(t as usize);
        }
    }

    /// Removes every track of a node.
    pub fn remove_node(&mut self, node: NodeId) {
        if !self.node_clock.is_empty()
            && let Some(c) = self.node_clock.remove(&node.0)
        {
            self.release_clock(c);
        }
        if self.node_head.is_empty() {
            return;
        }
        let mut t = self.node_head.remove(&node.0).unwrap_or(NONE);
        while t != NONE {
            let next = self.t_meta[t as usize].node_next;
            self.free_track(t as usize);
            t = next;
        }
    }

    /// Live tuning: every lane currently springing on `old` re-springs on `new` from where it is,
    /// at the same target (research 06 §2.6). Smooth because the swap keeps `(x, v)`.
    pub fn retune(&mut self, old: Spring, new: Spring) {
        for i in 0..self.active.len() {
            let t = self.active[i] as usize;
            let now = self.time_of(t);
            let (l0, n) = (self.t_lane0[t] as usize, self.t_n[t] as usize);
            let eps = self.t_meta[t].class.eps(self.pixel_scale);
            let mut hit = false;
            for l in l0..l0 + n {
                if self.l_curve[l] == Curve::Spring(old) {
                    let target = self.l_target[l];
                    self.start_lane(l, now, target, Curve::Spring(new), Blend::Merge, None, eps);
                    hit = true;
                }
            }
            if hit {
                self.recompute(t);
            }
        }
    }
}

/// When a decay from `x` at `v` (rate `k`) reaches `b`, short of where it stops:
/// x + (v/k)(1 − e^{−kτ}) = b, so τ = −ln(1 − (b − x)k/v) / k. With `b` within rounding of the stop,
/// f32 can leave the log nothing finite or a remainder of noise; the decay hands over by the time
/// it settles within `eps` of the stop, ln(|v| / (k·eps)) / k, which is then within `eps` of `b`.
/// Always finite and not negative.
fn decay_reaches(x: f32, v: f32, b: f32, k: f32, eps: f32) -> f64 {
    let settles = (v.abs() as f64 / (k as f64 * eps as f64)).ln() / k as f64;
    let arg = 1.0 - (b - x) * k / v;
    let reaches = if arg > 0.0 && arg.is_finite() { -(arg as f64).ln() / k as f64 } else { f64::INFINITY };
    let tau = reaches.min(settles);
    if tau.is_finite() { tau.max(0.0) } else { 0.0 }
}

#[cfg(test)]
#[path = "typed_tests.rs"]
mod tests;
