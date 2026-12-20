//! Animation-store controls, sampling and motion tracing for a scene.

use super::*;

impl Scene {
    /// While on, landing a property ([`Scene::set`], or [`Scene::set_frame`] with
    /// [`LayoutAnim::INSTANT`]) on the value it's already moving to leaves that motion running:
    /// an instant change lands what it changes, not what an earlier change set going. Off, a
    /// landing ends any motion, as settling needs.
    pub fn keep_flights(&mut self, on: bool) {
        self.keep = on;
    }

    /// `prop` is moving and its target is `value`, so a landing under `keep_flights` leaves it.
    pub(super) fn in_flight_to<T: Animatable>(&self, id: NodeId, prop: Prop<T>, value: T) -> bool {
        if !self.keep || !self.store.is_animating(id, prop) {
            return false;
        }
        let Some(to) = self.store.target(id, prop) else { return false };
        let (mut a, mut b) = ([0.0; MAX_LANES], [0.0; MAX_LANES]);
        to.write_lanes(&mut a[..T::LANES]);
        value.write_lanes(&mut b[..T::LANES]);
        a.iter().zip(&b).all(|(x, y)| (x - y).abs() <= 1e-3)
    }

    pub fn store(&self) -> &AnimationStore {
        &self.store
    }

    /// True when any node or store track mutation awaits the next [`Scene::frame`] or [`Scene::present`].
    #[inline]
    #[doc(hidden)]
    pub fn has_pending_present(&self) -> bool {
        self.dirty_all
            || !self.dirty_slots.is_empty()
            || self.resting.has_pending_frames()
            || self.store.has_pending_sets()
            || self.store.has_pending_starts()
    }
    /// Monotonic counter incremented on every [`Scene::store_mut`] call.
    #[inline]
    #[doc(hidden)]
    pub fn store_mut_gen(&self) -> u64 {
        self.store_mut_gen
    }

    /// For choreography and custom properties. Tracks of scene nodes are picked up automatically.
    pub fn store_mut(&mut self) -> &mut AnimationStore {
        self.store_mut_gen = self.store_mut_gen.wrapping_add(1);
        &mut self.store
    }

    pub fn set_time(&mut self, t: f64) {
        self.store.set_time(t);
    }
    /// Runs the node's animations at `scale` times the scene's speed; see
    /// [`AnimationStore::set_node_time_scale`].
    pub fn set_time_scale(&mut self, id: NodeId, scale: f32) {
        self.store.set_node_time_scale(id, scale);
    }
    pub fn now(&self) -> f64 {
        self.store.now()
    }

    /// Lane values and velocities of track `t`, sampled exactly at `now()`.
    pub(super) fn sample(&self, t: TrackId) -> Option<([f32; MAX_LANES], [f32; MAX_LANES])> {
        let mut x = [0.0; MAX_LANES];
        let mut v = [0.0; MAX_LANES];
        self.store.sample_exact(t, &mut x, &mut v).then_some((x, v))
    }

    pub fn set_pixel_scale(&mut self, s: f32) {
        let previous = self.store.pixel_scale();
        self.store.set_pixel_scale(s);
        if self.store.pixel_scale() != previous {
            self.mark_all_dirty();
        }
    }
    pub fn set_reduced_motion(&mut self, on: bool) {
        self.store.set_reduced_motion(on);
        self.mark_all_dirty();
    }

    /// Records every frame as motion-lint JSONL.
    pub fn set_trace(&mut self, trace: Option<MotionTrace>) {
        let enabling = trace.is_some();
        self.trace = trace;
        if enabling && self.resting.live_len() > 0 {
            self.materialize_all_resting();
        }
        self.mark_all_dirty();
    }
    pub fn tracing(&self) -> bool { self.trace.is_some() }
    pub fn trace_mut(&mut self) -> Option<&mut MotionTrace> { self.trace.as_mut() }
    /// Updates metadata even if the node's geometry has not changed.
    pub fn trace_name(&mut self, id: NodeId, name: Option<&'static str>) {
        if self.trace.as_mut().is_some_and(|trace| trace.name(id, name))
            && let Some(i) = self.active_or_promote(id)
        {
            self.mark_dirty(i);
        }
    }
    pub fn trace_namespace(&mut self, id: NodeId, namespace: Option<(&'static str, &'static str)>) {
        if self.trace.as_mut().is_some_and(|trace| trace.namespace(id, namespace))
            && let Some(i) = self.active_or_promote(id)
        {
            self.mark_dirty(i);
        }
    }
    pub fn take_trace(&mut self) -> Option<MotionTrace> {
        self.trace.take()
    }
}
