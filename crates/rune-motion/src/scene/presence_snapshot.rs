//! Self-contained, `Send + Sync` analytic snapshots of active `Scene` presence transitions.
//!
//! Used by off-thread stall redraw to evaluate in-flight `prop::PRESENCE` and
//! `prop::PRESENCE_OPACITY` tracks (opacity, scale, and offset) with the exact same
//! `sample_fx_split` math as `Scene::compute`, without holding any reference to `Scene`.

use super::*;
use crate::store::TrackSnapshot;

/// Sampled presence-transition contribution at a single store-clock timestamp.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PresencePoseSample {
    /// Presence opacity factor (multiplied by the node's own `prop::OPACITY`).
    pub opacity: f32,
    /// Presence uniform scale factor (multiplied by the node's own `prop::SCALE`).
    pub scale: f32,
    /// Presence translation offset in points (`[dx, dy]`, added to `prop::OFFSET`).
    pub offset: [f32; 2],
}

/// Immutable, allocation-free analytic snapshot of one node's active presence transition.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PresenceMotionSnapshot {
    at0: phase::Fx,
    at1: phase::Fx,
    size: [f32; 2],
    base_p: f32,
    base_p_fx: f32,
    has_separate_fx: bool,
    reduced: bool,
    p_track: Option<TrackSnapshot<1>>,
    p_fx_track: Option<TrackSnapshot<1>>,
}

#[inline]
fn fx_has_unsupported_lanes(at0: &phase::Fx, at1: &phase::Fx) -> bool {
    at0[6] != 0.0
        || at1[6] != 0.0
        || at0[7] != 0.0
        || at1[7] != 0.0
        || (at0[8] - 1.0).abs() > 1e-5
        || (at1[8] - 1.0).abs() > 1e-5
}

#[inline]
fn fx_is_unit_scale(at0: &phase::Fx, at1: &phase::Fx) -> bool {
    (at0[1] - 1.0).abs() <= 1e-5 && (at1[1] - 1.0).abs() <= 1e-5
}

#[inline]
fn fx_offset(s: &phase::Fx, size: [f32; 2]) -> [f32; 2] {
    [s[2] + s[4] * size[0], s[3] + s[5] * size[1]]
}

impl PresenceMotionSnapshot {
    /// Returns `true` when this transition only modulates opacity (no offset or scale).
    #[inline]
    pub fn is_pure_opacity(&self) -> bool {
        self.reduced
            || (fx_is_unit_scale(&self.at0, &self.at1)
                && self.at0[2] == 0.0
                && self.at0[3] == 0.0
                && self.at0[4] == 0.0
                && self.at0[5] == 0.0
                && self.at1[2] == 0.0
                && self.at1[3] == 0.0
                && self.at1[4] == 0.0
                && self.at1[5] == 0.0)
    }

    /// Returns `true` when this transition only translates at full opacity and unit scale.
    #[inline]
    pub fn is_pure_offset(&self) -> bool {
        !self.reduced
            && self.at0[0] >= 1.0
            && self.at1[0] >= 1.0
            && fx_is_unit_scale(&self.at0, &self.at1)
    }

    /// Evaluates `(sample, settled)` at `store_now`, returning `None` if a delayed pending segment
    /// comes due or any output lane is non-finite.
    pub fn sample_at(&self, store_now: f64) -> Option<(PresencePoseSample, bool)> {
        let mut settled = true;
        let p_spatial = match &self.p_track {
            Some(track) => {
                let ([v], done) = track.sample_at(store_now)?;
                settled &= done;
                v
            }
            None => self.base_p,
        };
        let p_fx = if self.has_separate_fx {
            match &self.p_fx_track {
                Some(track) => {
                    let ([v], done) = track.sample_at(store_now)?;
                    settled &= done;
                    v
                }
                None => self.base_p_fx,
            }
        } else {
            p_spatial
        };
        let s = sample_fx_split(&self.at0, &self.at1, p_spatial, p_fx, self.reduced);
        let offset = fx_offset(&s, self.size);
        let opacity = s[0];
        let scale = s[1];
        if !(opacity.is_finite()
            && scale.is_finite()
            && offset[0].is_finite()
            && offset[1].is_finite())
        {
            return None;
        }
        Some((PresencePoseSample { opacity, scale, offset }, settled))
    }
}

impl Scene {
    /// Captures an analytic snapshot of `id`'s active presence transition when it uses only
    /// opacity, scale, and offset (no blur, reveal wipe, or shape-draw lanes).
    #[doc(hidden)]
    pub fn snapshot_presence_motion(&self, id: NodeId) -> Option<PresenceMotionSnapshot> {
        let SlotRef::Active(i) = self.slot_ref(id)? else {
            return None;
        };
        let (at0, at1) = self.presence_pair(i);
        let reduced = self.store.reduced_motion();
        if !reduced && fx_has_unsupported_lanes(&at0, &at1) {
            return None;
        }
        let world = self.nodes[i].world;
        let size = [world.w, world.h];
        if !(size[0].is_finite() && size[1].is_finite()) {
            return None;
        }
        let base_p = self.values(i, prop::PRESENCE.id).map_or(1.0, |v| v[0]);
        let has_separate_fx = self.presence_opacity_track(i).is_some();
        let base_p_fx = self.presence_opacity_value(i, base_p);
        let p_track = self.store.snapshot_moving_f32(id, prop::PRESENCE);
        let p_fx_track = if has_separate_fx {
            self.store.snapshot_moving_f32(id, prop::PRESENCE_OPACITY)
        } else {
            None
        };
        if p_track.is_none() && p_fx_track.is_none() {
            return None;
        }
        Some(PresenceMotionSnapshot {
            at0,
            at1,
            size,
            base_p,
            base_p_fx,
            has_separate_fx,
            reduced,
            p_track,
            p_fx_track,
        })
    }

    /// Returns `(current, target, origin, is_animating)` in points when `id` has an active or
    /// non-zero presence transition that only translates at full opacity and unit scale (such as
    /// an entering `Transition::offset` or `Transition::move_edge`).
    #[doc(hidden)]
    pub fn active_pure_presence_offset(&self, id: NodeId) -> Option<(Vec2, Vec2, Vec2, bool)> {
        if self.store.reduced_motion() {
            return None;
        }
        let SlotRef::Active(i) = self.slot_ref(id)? else {
            return None;
        };
        let (at0, at1) = self.presence_pair(i);
        if at0[0] < 1.0
            || at1[0] < 1.0
            || !fx_is_unit_scale(&at0, &at1)
            || fx_has_unsupported_lanes(&at0, &at1)
        {
            return None;
        }
        let world = self.nodes[i].world;
        let size = [world.w, world.h];
        if !(size[0].is_finite() && size[1].is_finite()) {
            return None;
        }
        let p = self.values(i, prop::PRESENCE.id).map_or(1.0, |v| v[0]);
        let anim = self.store.is_animating(id, prop::PRESENCE);
        let off_at = |pv: f32| {
            let s = sample_fx_split(&at0, &at1, pv, pv, false);
            let o = fx_offset(&s, size);
            Vec2::new(o[0], o[1])
        };
        let cur = off_at(p);
        if !anim && cur.x == 0.0 && cur.y == 0.0 {
            return None;
        }
        let tgt = off_at(self.store.target(id, prop::PRESENCE).unwrap_or(p));
        let orig = off_at(self.store.origin(id, prop::PRESENCE).unwrap_or(p));
        if cur == Vec2::ZERO && tgt == Vec2::ZERO && orig == Vec2::ZERO {
            return None;
        }
        if !(cur.x.is_finite()
            && cur.y.is_finite()
            && tgt.x.is_finite()
            && tgt.y.is_finite()
            && orig.x.is_finite()
            && orig.y.is_finite())
        {
            return None;
        }
        Some((cur, tgt, orig, anim))
    }

    /// Returns `id`'s current presence-transition translation offset in points (`Vec2::ZERO` when
    /// resting or under Reduce Motion).
    #[doc(hidden)]
    pub fn current_presence_offset(&self, id: NodeId) -> Vec2 {
        let reduced = self.store.reduced_motion();
        if reduced {
            return Vec2::ZERO;
        }
        let Some(SlotRef::Active(i)) = self.slot_ref(id) else {
            return Vec2::ZERO;
        };
        let p = self.values(i, prop::PRESENCE.id).map_or(1.0, |v| v[0]);
        let p_fx = self.presence_opacity_value(i, p);
        let s = self.sample_presence_fx(i, p, p_fx, false);
        let world = self.nodes[i].world;
        let o = fx_offset(&s, [world.w, world.h]);
        if o[0].is_finite() && o[1].is_finite() {
            Vec2::new(o[0], o[1])
        } else {
            Vec2::ZERO
        }
    }
}
