//! Spring envelopes and easing curves the gags run on, plus the flush drain's pose track.

use std::f32::consts::{PI, TAU};

use rune_fx::{Pose, Rect};

use super::{FLUSH_REVEAL, FLUSH_SECONDS};

// ---------------------------------------------------------------- envelopes

/// Step response of a spring with Rune's (duration, bounce) parameters.
pub(super) fn step(u: f32, dur: f32, bounce: f32) -> f32 {
    if u <= 0.0 {
        return 0.0;
    }
    let w = TAU / dur.max(1e-3);
    if bounce <= 1e-3 {
        1.0 - (1.0 + w * u) * (-w * u).exp()
    } else {
        let z = 1.0 - bounce.min(0.95);
        let wd = w * (1.0 - z * z).sqrt();
        let (s, c) = (wd * u).sin_cos();
        1.0 - (-z * w * u).exp() * (c + z * w / wd * s)
    }
}

pub(super) fn smooth(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub(super) fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// A switched envelope: 0 off, 1 on, sprung from wherever it was when the switch flipped.
#[derive(Clone, Copy, Debug)]
pub struct Env {
    on: Option<bool>,
    pub(super) t0: f32,
    pub(super) from: f32,
    up: (f32, f32),
    down: f32,
    delay: f32,
    reduced: bool,
}

impl Env {
    pub(super) fn new(up: f32, bounce: f32, down: f32) -> Env {
        Env { on: None, t0: -1e3, from: 0.0, up: (up, bounce), down, delay: 0.0, reduced: false }
    }
    pub(super) fn delay(mut self, d: f32) -> Env {
        self.delay = d;
        self
    }
    /// The first sight is the resting state, not a transition.
    pub(super) fn set(&mut self, on: bool, t: f32, reduced: bool) -> bool {
        match self.on {
            None => {
                self.on = Some(on);
                self.from = on as u8 as f32;
                false
            }
            Some(o) if o != on => {
                self.from = self.at(t);
                self.on = Some(on);
                self.t0 = t;
                self.reduced = reduced;
                true
            }
            _ => false,
        }
    }
    pub(super) fn is_on(&self) -> bool {
        self.on == Some(true)
    }
    pub(super) fn since(&self, t: f32) -> f32 {
        t - self.t0
    }
    fn shape(&self) -> (f32, f32, f32) {
        if self.reduced {
            return (0.18, 0.0, 0.0);
        }
        if self.is_on() { (self.up.0, self.up.1, self.delay) } else { (self.down, 0.0, 0.0) }
    }
    pub(super) fn at(&self, t: f32) -> f32 {
        let target = if self.is_on() { 1.0 } else { 0.0 };
        let (dur, bounce, delay) = self.shape();
        self.from + (target - self.from) * step(t - self.t0 - delay, dur, bounce)
    }
    pub(super) fn moving(&self, t: f32) -> bool {
        let (dur, bounce, delay) = self.shape();
        self.since(t) < delay + dur * (1.3 + 2.5 * bounce)
    }
}

/// The drain: a wind-up, then an accelerating spiral that shrinks into the plughole; then the
/// emptied card fades back in where it was.
pub(super) fn flush_pose(u: f32, rest: Rect, cc: [f32; 2], drain: [f32; 2], rm: bool) -> Pose {
    let _ = rest;
    if u <= 0.0 {
        return Pose::default();
    }
    if u >= FLUSH_SECONDS {
        let k = smooth(0.0, FLUSH_REVEAL, u - FLUSH_SECONDS);
        return Pose { opacity: k, ..Default::default() };
    }
    if rm {
        return Pose { opacity: 1.0 - smooth(0.0, FLUSH_SECONDS * 0.6, u), ..Default::default() };
    }
    let wind = 0.2;
    if u < wind {
        let w = (PI * u / wind).sin();
        return Pose { rotation: -0.035 * w, scale: 1.0 + 0.02 * w, y: -3.0 * w, ..Default::default() };
    }
    let v = ((u - wind) / (FLUSH_SECONDS - wind)).clamp(0.0, 1.0);
    let k = v.powf(2.2);
    let r0 = (cc[1] - drain[1]).abs();
    let ang = -PI * 0.5 + k * TAU * 1.1;
    let r = r0 * (1.0 - k);
    let (sin, cos) = ang.sin_cos();
    let x = drain[0] + r * cos;
    let y = drain[1] + r * sin;
    Pose {
        x: x - cc[0],
        y: y - cc[1],
        rotation: k * TAU * 1.35,
        scale: mix(1.0, 0.03, k.powf(0.75)),
        opacity: 1.0 - smooth(0.8, 1.0, v),
    }
}
