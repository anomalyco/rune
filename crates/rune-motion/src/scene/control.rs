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
            || self.has_unparked_pending_resting_frames()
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

    /// Caps how many full [`Presented`] snapshots [`Scene::changed`] retains per frame when no
    /// motion trace is attached. `None` (default) retains every snapshot; `Some(limit)` records
    /// every emitted [`NodeId`] in [`Scene::changed_ids`] in order and skips building further
    /// [`Presented`] snapshots once `changed().len() >= limit` (setting
    /// [`Scene::changed_snapshots_truncated`]). `Some(0)` skips all snapshots while still
    /// populating [`Scene::changed_ids`]; `changed().is_empty()` only implies no changes when
    /// `limit` is `None` or `Some(n)` with `n > 0`. Attaching a [`MotionTrace`] bypasses the cap
    /// while still recording [`Scene::changed_ids`].
    #[inline]
    #[doc(hidden)]
    pub fn set_changed_snapshot_limit(&mut self, limit: Option<usize>) {
        if limit.is_none() {
            if !self.changed_snapshots_truncated {
                self.changed_ids.clear();
            }
        } else if self.changed_snapshot_limit.is_none()
            && !self.changed_snapshots_truncated
            && !self.out.is_empty()
        {
            self.changed_ids.clear();
            self.changed_ids.extend(self.out.iter().map(|p| p.node));
        }
        self.changed_snapshot_limit = limit;
    }

    /// Whether [`Scene::changed`] omitted one or more [`Presented`] snapshots on the current frame
    /// because [`Self::set_changed_snapshot_limit`] was reached.
    #[inline]
    #[doc(hidden)]
    pub fn changed_snapshots_truncated(&self) -> bool {
        self.changed_snapshots_truncated
    }

    /// Every [`NodeId`] emitted by [`Self::frame`] and any [`Self::present`] since, in emission
    /// order. Populated while `changed_snapshot_limit` is `Some(_)` or while the current frame is
    /// `changed_snapshots_truncated`; empty otherwise.
    #[inline]
    #[doc(hidden)]
    pub fn changed_ids(&self) -> &[NodeId] {
        &self.changed_ids
    }

    #[inline]
    pub(super) fn wants_changed_snapshot(&self) -> bool {
        self.trace.is_some()
            || self.changed_snapshot_limit.is_none_or(|limit| self.out.len() < limit)
    }

    #[inline]
    pub(super) fn reserve_changed(&mut self, additional: usize) {
        if additional == 0 {
            return;
        }
        if let Some(limit) = self.changed_snapshot_limit {
            self.changed_ids.reserve(additional);
            if self.trace.is_some() {
                self.out.reserve(additional);
            } else {
                let need = additional.min(limit.saturating_sub(self.out.len()));
                if need > 0 {
                    let total = self.out.len().saturating_add(need);
                    if self.out.capacity() < total {
                        let target = total
                            .checked_next_power_of_two()
                            .map_or(limit, |pow2| pow2.min(limit))
                            .max(total);
                        self.out.reserve_exact(target - self.out.len());
                    }
                }
            }
        } else {
            if self.changed_snapshots_truncated {
                self.changed_ids.reserve(additional);
            }
            self.out.reserve(additional);
        }
    }

    #[inline]
    pub(super) fn push_changed_snapshot(&mut self, p: Presented) {
        if self.changed_snapshot_limit.is_some() || self.changed_snapshots_truncated {
            self.changed_ids.push(p.node);
        }
        if let Some(limit) = self.changed_snapshot_limit
            && self.trace.is_none()
        {
            if self.out.len() >= limit {
                self.changed_snapshots_truncated = true;
                return;
            }
            if self.out.len() == self.out.capacity() {
                let total = self.out.len() + 1;
                let target = total.saturating_mul(2).max(4).min(limit).max(total);
                self.out.reserve_exact(target - self.out.len());
            }
        }
        self.out.push(p);
    }

    #[inline]
    pub(super) fn record_changed_id_only(&mut self, id: NodeId) {
        debug_assert!(self.trace.is_none() && self.changed_snapshot_limit.is_some());
        self.changed_ids.push(id);
        self.changed_snapshots_truncated = true;
    }

    pub(super) fn drain_late_into_out(&mut self) {
        if self.late.is_empty() {
            return;
        }
        self.paint_changed.extend(self.late.iter().map(|p| p.node));
        if self.changed_snapshot_limit.is_some() || self.changed_snapshots_truncated {
            self.changed_ids.extend(self.late.iter().map(|p| p.node));
        }
        if self.trace.is_none()
            && let Some(limit) = self.changed_snapshot_limit
        {
            let keep = self.late.len().min(limit);
            let truncated = self.late.len() > limit;
            if self.out.capacity() < keep {
                let extra = keep - self.out.len();
                self.out.reserve_exact(extra);
            }
            if truncated {
                self.out.extend(self.late.drain(..).take(limit));
                self.changed_snapshots_truncated = true;
            } else {
                self.out.append(&mut self.late);
            }
        } else {
            self.out.append(&mut self.late);
        }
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
