//! SwiftUI `KeyframeAnimator`-style keyframe tracks: linear, cubic (Catmull-Rom, C¹), spring and
//! move keyframes, played back as scheduled segments on a store track.

use crate::curve::{Blend, Curve};
use crate::easing::Easing;
use crate::props::Prop;
use crate::spring::Spring;
use crate::store::{AnimationStore, TrackId};
use crate::value::{Animatable, lanes};

/// One keyframe: where to be at the end of its slot and how to get there.
#[derive(Clone, Copy, Debug)]
pub enum Keyframe<T> {
    /// `LinearKeyframe`: interpolate from the previous value with `easing` (linear by default).
    Linear { value: T, duration: f32, easing: Easing },
    /// `SpringKeyframe`: spring toward `value` for `duration` seconds, then hand the exact
    /// position and velocity to the next keyframe (it needn't have arrived).
    Spring { value: T, duration: f32, spring: Spring },
    /// `CubicKeyframe`: a Catmull-Rom spline through consecutive cubic keyframes. Velocity is
    /// continuous across keyframes.
    Cubic { value: T, duration: f32 },
    /// `MoveKeyframe`: jump to `value` with no duration.
    Move { value: T },
}

/// Maximum number of keyframe segments scheduled by one [`AnimationStore::play_keyframes`] call
/// via repeat expansion (tracks longer than this still execute one full pass).
const MAX_SCHEDULED_KEYFRAMES: usize = 4_096;

/// An ordered keyframe track for one property (`KeyframeTrack`).
#[derive(Clone, Debug)]
pub struct Keyframes<T> {
    frames: Vec<Keyframe<T>>,
    delay: f32,
    repeat: u32,
}

impl<T: Animatable> Default for Keyframes<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Animatable> Keyframes<T> {
    /// Starts from the property's current value.
    pub fn new() -> Self {
        Keyframes { frames: Vec::new(), delay: 0.0, repeat: 1 }
    }
    pub fn linear(mut self, value: T, duration: f32) -> Self {
        self.frames.push(Keyframe::Linear { value, duration, easing: Easing::Linear });
        self
    }
    pub fn eased(mut self, value: T, duration: f32, easing: Easing) -> Self {
        self.frames.push(Keyframe::Linear { value, duration, easing });
        self
    }
    /// A spring keyframe lasting the spring's own duration.
    pub fn spring(mut self, value: T, spring: Spring) -> Self {
        self.frames.push(Keyframe::Spring { value, duration: spring.duration, spring });
        self
    }
    pub fn spring_for(mut self, value: T, duration: f32, spring: Spring) -> Self {
        self.frames.push(Keyframe::Spring { value, duration, spring });
        self
    }
    pub fn cubic(mut self, value: T, duration: f32) -> Self {
        self.frames.push(Keyframe::Cubic { value, duration });
        self
    }
    pub fn move_to(mut self, value: T) -> Self {
        self.frames.push(Keyframe::Move { value });
        self
    }
    pub fn delay(mut self, seconds: f32) -> Self {
        self.delay = seconds;
        self
    }
    /// Plays the whole track `times` times (≥ 1). Endless loops belong to [`crate::PhaseAnimator`].
    /// [`AnimationStore::play_keyframes`] caps repeated segments at 4,096 per call (always running
    /// at least one full pass).
    pub fn repeat(mut self, times: u32) -> Self {
        self.repeat = times.max(1);
        self
    }
    /// One pass, in seconds.
    pub fn duration(&self) -> f32 {
        self.frames.iter().map(Keyframe::duration).sum()
    }
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }
    pub fn frames(&self) -> &[Keyframe<T>] {
        &self.frames
    }
    fn last_value(&self) -> Option<T> {
        self.frames.last().map(Keyframe::value)
    }
}

impl<T: Animatable> Keyframe<T> {
    pub fn value(&self) -> T {
        match *self {
            Keyframe::Linear { value, .. }
            | Keyframe::Spring { value, .. }
            | Keyframe::Cubic { value, .. }
            | Keyframe::Move { value } => value,
        }
    }
    pub fn duration(&self) -> f32 {
        match *self {
            Keyframe::Linear { duration, .. } | Keyframe::Spring { duration, .. } | Keyframe::Cubic { duration, .. } => {
                if duration.is_finite() && duration > 0.0 { duration } else { 0.0 }
            }
            Keyframe::Move { .. } => 0.0,
        }
    }
}

impl AnimationStore {
    /// Plays `keyframes` on a property from its current value (cancels anything scheduled on it).
    /// Returns `None` without creating or modifying a track when `kf` is empty.
    /// Under Reduce Motion, spatial tracks jump to the final value and fades take the short fade.
    pub fn play_keyframes<T: Animatable>(&mut self, node: crate::NodeId, prop: Prop<T>, kf: &Keyframes<T>) -> Option<TrackId> {
        let last = kf.last_value()?;
        let first = kf.frames[0].value();
        let start = if self.has(node, prop) { self.sample(node, prop).unwrap() } else { first };
        let init = lanes(&start);
        let (t, created) = self.ensure(node, prop.id, prop.class, &init[..T::LANES]);
        let t = t as usize;
        let n = T::LANES;
        let frames = &kf.frames;
        let max_reps = (MAX_SCHEDULED_KEYFRAMES / frames.len().max(1)).max(1) as u32;
        let reps = kf.repeat.clamp(1, max_reps);
        let delay = if kf.delay.is_finite() { kf.delay.max(0.0) } else { 0.0 };
        if self.reduced_motion() && prop.class.reduce(Curve::Spring(Spring::SMOOTH)) != Curve::Spring(Spring::SMOOTH) {
            let target = lanes(&last);
            let has_spring = frames.iter().any(|f| matches!(*f, Keyframe::Spring { spring, .. } if spring != Spring::NONE));
            let curve = if has_spring {
                Curve::Spring(Spring::SMOOTH)
            } else {
                let timed: f32 = frames.iter().map(|f| match *f {
                    Keyframe::Linear { .. } | Keyframe::Cubic { .. } => f.duration(),
                    Keyframe::Spring { .. } | Keyframe::Move { .. } => 0.0,
                }).sum();
                let total = timed * reps as f32;
                if total.is_finite() && total > 0.0 { Curve::ease_in_out(total) } else { Curve::Instant }
            };
            let anim = crate::Anim { delay, ..crate::Anim::new(curve) };
            let changed = self.animate_raw(t, &target[..n], anim, None);
            if created && !changed {
                self.mark_set_touched(t);
            }
            let id = self.id_of(t);
            self.set_scene_owned(id, false);
            return Some(id);
        }
        self.cancel_track_pending(t);
        let mut at = self.time_of(t) + f64::from(delay);
        let mut prev = init;
        for rep in 0..reps {
            for (k, frame) in frames.iter().enumerate() {
                let v = lanes(&frame.value());
                let dur = frame.duration();
                // Catmull-Rom: the next keyframe's lanes and duration when this one and the next are
                // both cubic. Wrap only across non-final repeats so intermediate joins stay C¹ while
                // the final pass ends at velocity 0. Resolved once per keyframe, not once per lane.
                let next_cubic = match *frame {
                    Keyframe::Cubic { .. } => {
                        match frames.get(k + 1).or_else(|| if rep + 1 < reps { frames.first() } else { None }) {
                            Some(next @ Keyframe::Cubic { value, .. }) => Some((lanes(value), next.duration())),
                            _ => None,
                        }
                    }
                    _ => None,
                };
                for i in 0..n {
                    let (curve, vel) = match *frame {
                        Keyframe::Linear { easing, .. } => (Curve::Tween { duration: dur, easing }, Some(0.0)),
                        Keyframe::Spring { spring, .. } => (Curve::Spring(spring), None),
                        Keyframe::Move { .. } => (Curve::Instant, None),
                        Keyframe::Cubic { .. } => {
                            // Catmull-Rom tangent at this keyframe's end, if the next one is cubic too.
                            let m = next_cubic.as_ref().map_or(0.0, |(nv, d2)| (nv[i] - prev[i]) / (dur + d2).max(1e-6));
                            (Curve::Hermite { duration: dur, end_velocity: m }, None)
                        }
                    };
                    self.schedule(t, i, at, v[i], curve, Blend::Merge, vel);
                }
                at += dur as f64;
                prev = v;
            }
        }
        // Final segment: a spring keyframe may not have arrived when its slot ends; let it finish.
        self.commit_scheduled(t, at, 0);
        let id = self.id_of(t);
        self.set_scene_owned(id, false);
        Some(id)
    }
}
