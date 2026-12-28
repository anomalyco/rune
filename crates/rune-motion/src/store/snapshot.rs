//! Self-contained, `Send + Sync` analytic snapshots of active [`AnimationStore`] tracks.
//!
//! Used by off-thread spatial-node redraw to sample in-flight position, opacity, and scale tracks
//! while the app thread is blocked, without holding any reference to [`AnimationStore`], `Scene`,
//! or application state.

use super::{AnimationStore, NONE};
use crate::layer::Layer;
use crate::props::{NodeId, Prop, PropId};
use crate::value::Vec2;

/// Maximum extra additive layers per lane (`MAX_ADDITIVE - 1`).
const MAX_EXTRA_LAYERS: usize = 7;

/// Analytic snapshot of one scalar lane (`target + primary + extra[..extra_len]`).
#[derive(Clone, Copy, Debug, PartialEq)]
struct LaneSnapshot {
    target: f32,
    primary: Layer,
    extra: [Layer; MAX_EXTRA_LAYERS],
    extra_len: u8,
}

impl LaneSnapshot {
    const REST: Self = Self {
        target: 0.0,
        primary: Layer::REST,
        extra: [Layer::REST; MAX_EXTRA_LAYERS],
        extra_len: 0,
    };

    /// Evaluates the lane at track-local time `t`, matching `AnimationStore::sample_lanes_if_moving_at`
    /// and `tick`'s summation order.
    #[inline]
    fn sample(&self, t: f64) -> f32 {
        let mut val = self.target + self.primary.sample(t).0;
        let n = usize::from(self.extra_len);
        if n > 0 {
            let mut o2 = 0.0f32;
            for layer in &self.extra[..n] {
                if t < layer.end {
                    o2 += layer.sample(t).0;
                }
            }
            val += o2;
        }
        val
    }
}

/// Immutable, allocation-free analytic snapshot of an active `N`-lane track on its own clock.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackSnapshot<const N: usize> {
    lanes: [LaneSnapshot; N],
    store_now: f64,
    track_now: f64,
    clock_scale: f64,
    settle_at: f64,
    next_due: f64,
}

impl<const N: usize> TrackSnapshot<N> {
    /// Store-clock timestamp at which this snapshot was captured.
    #[inline]
    pub const fn store_now(&self) -> f64 {
        self.store_now
    }

    /// Store-clock timestamp at which this track settles (ignoring any delayed pending segment).
    #[inline]
    pub fn settle_store_time(&self) -> f64 {
        self.store_now + (self.settle_at - self.track_now).max(0.0) / self.clock_scale
    }

    /// Samples the track at `store_now`, returning `Some((values, settled))`.
    ///
    /// Returns `None` when `store_now` maps to a non-finite track time or reaches a delayed
    /// pending segment (`next_due <= t`), signalling callers to stop replaying until the app
    /// thread applies the pending segment. Once `t >= settle_at`, returns the exact target lanes
    /// with `settled = true`.
    pub fn sample_at(&self, store_now: f64) -> Option<([f32; N], bool)> {
        let t = self.track_now + (store_now - self.store_now) * self.clock_scale;
        if !t.is_finite() || self.next_due <= t {
            return None;
        }
        let mut out = [0.0f32; N];
        if t >= self.settle_at {
            for (dst, lane) in out.iter_mut().zip(&self.lanes) {
                *dst = lane.target;
            }
            return Some((out, true));
        }
        for (dst, lane) in out.iter_mut().zip(&self.lanes) {
            let v = lane.sample(t);
            if !v.is_finite() {
                return None;
            }
            *dst = v;
        }
        Some((out, false))
    }
}

impl AnimationStore {
    /// Captures an analytic snapshot of a currently moving scalar (`f32`) track, or `None` when
    /// absent, inactive, frozen, waiting on a delayed start, or already settled.
    #[doc(hidden)]
    pub fn snapshot_moving_f32(&self, node: NodeId, prop: Prop<f32>) -> Option<TrackSnapshot<1>> {
        self.snapshot_moving_lanes::<1>(node, prop.id)
    }

    /// Captures an analytic snapshot of a currently moving `Vec2` track, or `None` when absent,
    /// inactive, frozen, waiting on a delayed start, or already settled.
    #[doc(hidden)]
    pub fn snapshot_moving_vec2(&self, node: NodeId, prop: Prop<Vec2>) -> Option<TrackSnapshot<2>> {
        self.snapshot_moving_lanes::<2>(node, prop.id)
    }

    #[inline(never)]
    fn snapshot_moving_lanes<const N: usize>(
        &self,
        node: NodeId,
        prop: PropId,
    ) -> Option<TrackSnapshot<N>> {
        if self.active.is_empty() {
            return None;
        }
        let &t = self.index.get(&(node.0, prop.0))?;
        let t = t as usize;
        self.check_lanes(t, N);
        if self.t_slot[t] == NONE || self.frozen(t) {
            return None;
        }
        let c = self.t_clock[t];
        let clock_scale = f64::from(self.clock_scale(c));
        let track_now = self.time_of(t);
        let settle_at = self.t_settle_at[t];
        let next_due = self.t_next_due[t];
        if !(clock_scale.is_finite()
            && clock_scale > 0.0
            && self.now.is_finite()
            && track_now.is_finite()
            && settle_at.is_finite()
            && settle_at > track_now
            && next_due > track_now)
        {
            return None;
        }
        let l0 = self.t_lane0[t] as usize;
        let mut lanes = [LaneSnapshot::REST; N];
        for (i, dst) in lanes.iter_mut().enumerate() {
            let l = l0 + i;
            let mut extra = [Layer::REST; MAX_EXTRA_LAYERS];
            let mut extra_len = 0usize;
            let mut m = self.l_more[l];
            while m != NONE {
                let e = &self.extra[m as usize];
                if e.layer.end > track_now {
                    if extra_len >= MAX_EXTRA_LAYERS {
                        return None;
                    }
                    extra[extra_len] = e.layer;
                    extra_len += 1;
                }
                m = e.next;
            }
            *dst = LaneSnapshot {
                target: self.l_target[l],
                primary: self.l_layer[l],
                extra,
                extra_len: extra_len as u8,
            };
        }
        Some(TrackSnapshot {
            lanes,
            store_now: self.now,
            track_now,
            clock_scale,
            settle_at,
            next_due,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::curve::{Anim, AnimExt};
    use crate::props::prop;
    use crate::spring::Spring;

    #[test]
    fn snapshot_matches_store_sampling_and_settles_at_target() {
        let mut store = AnimationStore::new();
        let id = NodeId(42);
        store.set(id, prop::OFFSET, Vec2::new(0.0, 10.0));
        store.animate(id, prop::OFFSET, Vec2::new(300.0, -20.0), Spring::new(0.5, 0.0));
        store.tick_at(0.05);

        let snap = store.snapshot_moving_vec2(id, prop::OFFSET).expect("moving track");
        for dt in [0.0, 0.016, 0.08, 0.15, 0.25] {
            let at = 0.05 + dt;
            let (vals, settled) = snap.sample_at(at).expect("sample");
            if let Some(expected) = store.sample_if_moving_at(id, prop::OFFSET, at) {
                assert!(!settled);
                assert_eq!(vals[0].to_bits(), expected.x.to_bits());
                assert_eq!(vals[1].to_bits(), expected.y.to_bits());
            }
        }
        let (end_vals, settled) = snap.sample_at(snap.settle_store_time() + 0.01).expect("settled");
        assert!(settled);
        assert_eq!(end_vals, [300.0, -20.0]);
    }

    #[test]
    fn snapshot_respects_subclock_scale_freeze_and_delayed_segment() {
        let mut store = AnimationStore::new();
        let id = NodeId(7);
        store.set(id, prop::OPACITY, 0.0);
        store.animate(id, prop::OPACITY, 1.0, Spring::new(0.4, 0.0));
        store.set_node_time_scale(id, 0.5);
        store.tick_at(0.04);

        let snap = store.snapshot_moving_f32(id, prop::OPACITY).expect("scaled track");
        let expected = store.sample_if_moving_at(id, prop::OPACITY, 0.14).expect("moving");
        let (got, settled) = snap.sample_at(0.14).expect("sample");
        assert!(!settled);
        assert_eq!(got[0].to_bits(), expected.to_bits());

        // Frozen track returns None.
        store.set_node_time_scale(id, 0.0);
        assert!(store.snapshot_moving_f32(id, prop::OPACITY).is_none());

        // Delayed pending segment stops snapshot sampling once due.
        store.set_node_time_scale(id, 1.0);
        store.animate(id, prop::OPACITY, 0.2, Anim::from(Spring::new(0.3, 0.0)).delay(0.1));
        let delayed = store.snapshot_moving_f32(id, prop::OPACITY).expect("before delay");
        assert!(delayed.sample_at(0.04 + 0.05).is_some());
        assert!(delayed.sample_at(0.04 + 0.12).is_none());
    }
}
