//! The eased zoom: scale and offsets on springs of one shape (`@opencode/ui` `motion/spring.ts`,
//! an exact analytic step), so the point under the pointer stays put while they glide and a new
//! target mid-glide keeps the velocity it has.

use super::math::{ZoomBounds, ZoomView, axis_range_f64, non_neg_f64, sanitize_max_scale};

/// `FLIGHT_SPRING` (`image-flight.ts`): 0.3 s, no bounce.
const DURATION: f64 = 0.3;
const POS_EPS: f64 = 0.005;
const VEL_EPS: f64 = 0.02;
const REL_POS_EPS: f64 = 1.0e-4;
const REL_VEL_EPS: f64 = 4.0e-4;
const STALL_REL_EPS: f64 = 1.0e-3;

fn finite_or(v: f64, fallback: f64) -> f64 {
    if v.is_finite() { v } else { fallback }
}

fn tolerances(value: f64, target: f64) -> (f64, f64) {
    let scale = value.abs().max(target.abs()).max(1.0);
    (POS_EPS.max(scale * REL_POS_EPS), VEL_EPS.max(scale * REL_VEL_EPS))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Spring {
    pub value: f64,
    pub target: f64,
    pub velocity: f64,
}

impl Spring {
    pub(super) fn at(value: f64) -> Spring {
        let value = finite_or(value, 0.0);
        Spring { value, target: value, velocity: 0.0 }
    }

    fn resting(&self) -> bool {
        let (pos_tol, vel_tol) = tolerances(self.value, self.target);
        (self.value - self.target).abs() < pos_tol && self.velocity.abs() < vel_tol
    }

    pub(super) fn step(&mut self, dt: f64, fallback: f64) {
        if !self.value.is_finite() || !self.target.is_finite() || !self.velocity.is_finite() {
            *self = Spring::at(finite_or(self.target, fallback));
            return;
        }
        if self.resting() {
            *self = Spring::at(self.target);
            return;
        }
        if !dt.is_finite() || dt <= 0.0 { return; }
        let (prev, x0, v0) = (self.value, self.value - self.target, self.velocity);
        if !x0.is_finite() {
            *self = Spring::at(self.target);
            return;
        }
        let t = dt.min(0.1);
        // Critically damped: omega = 2π / duration, zeta = 1.
        let w = std::f64::consts::TAU / DURATION;
        let e = (-w * t).exp();
        let d = e * (1.0 + w * t) * x0 + e * t * v0;
        let velocity = -e * w * w * t * x0 + e * (1.0 - w * t) * v0;
        let next = self.target + d;
        let (pos_tol, vel_tol) = tolerances(next, self.target);
        let scale = prev.abs().max(self.target.abs()).max(1.0);
        let settled = (next - self.target).abs() < pos_tol && velocity.abs() < vel_tol;
        let stalled = next == prev
            && (self.target - prev).abs() <= POS_EPS.max(scale * STALL_REL_EPS)
            && velocity.abs() <= vel_tol;
        if !next.is_finite() || !velocity.is_finite() || settled || stalled {
            *self = Spring::at(self.target);
            return;
        }
        self.value = next;
        self.velocity = velocity;
    }
}

/// The view as three springs: what shows is their values, where an eased zoom heads their
/// targets, so repeated steps build on the destination rather than the frame in flight.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Glide {
    pub scale: Spring,
    pub x: Spring,
    pub y: Spring,
}

impl Default for Glide {
    fn default() -> Glide { Glide::snap(super::math::FIT_VIEW) }
}

impl Glide {
    /// Pinch, wheel and drag follow the hand directly.
    pub fn snap(view: ZoomView) -> Glide {
        Glide {
            scale: Spring::at(finite_or(f64::from(view.scale), 1.0)),
            x: Spring::at(finite_or(f64::from(view.x), 0.0)),
            y: Spring::at(finite_or(f64::from(view.y), 0.0)),
        }
    }

    pub fn shown(&self) -> ZoomView {
        ZoomView { scale: self.scale.value as f32, x: self.x.value as f32, y: self.y.value as f32 }
    }

    pub fn goal(&self) -> ZoomView {
        ZoomView { scale: self.scale.target as f32, x: self.x.target as f32, y: self.y.target as f32 }
    }

    pub fn set(&mut self, to: ZoomView) {
        self.scale.target = finite_or(f64::from(to.scale), 1.0);
        self.x.target = finite_or(f64::from(to.x), 0.0);
        self.y.target = finite_or(f64::from(to.y), 0.0);
    }

    /// Steps `dt` seconds; true while any spring still moves.
    pub fn step(&mut self, dt: f64) -> bool {
        self.scale.step(dt, 1.0);
        self.x.step(dt, 0.0);
        self.y.step(dt, 0.0);
        !(self.scale.resting() && self.x.resting() && self.y.resting())
    }

    /// Clamps scale (both displayed value and target) to `[1.0, bounds.max_scale]` and re-clamps
    /// pan offsets to the new viewport bounds without disturbing in-bounds springs.
    pub fn clamp(&mut self, bounds: &ZoomBounds) {
        let max = sanitize_max_scale(bounds.max_scale);
        clamp_spring(&mut self.scale, (1.0, max), (1.0, max), 1.0);
        let (shown_scale, goal_scale) = (self.scale.value, self.scale.target);
        let (w, vw) = (non_neg_f64(bounds.width), non_neg_f64(bounds.viewport_width));
        let (h, vh) = (non_neg_f64(bounds.height), non_neg_f64(bounds.viewport_height));
        clamp_spring(
            &mut self.x,
            axis_range_f64(w * shown_scale, vw, bounds.fit_bias[0]),
            axis_range_f64(w * goal_scale, vw, bounds.fit_bias[0]),
            0.0,
        );
        clamp_spring(
            &mut self.y,
            axis_range_f64(h * shown_scale, vh, bounds.fit_bias[1]),
            axis_range_f64(h * goal_scale, vh, bounds.fit_bias[1]),
            0.0,
        );
    }
}

fn clamp_spring(s: &mut Spring, shown: (f64, f64), goal: (f64, f64), fallback: f64) {
    if !s.value.is_finite() || s.value < shown.0 || s.value > shown.1 {
        s.value = finite_or(s.value, fallback).clamp(shown.0, shown.1) + 0.0;
        s.velocity = 0.0;
    } else if !s.velocity.is_finite() {
        s.velocity = 0.0;
    }
    if !s.target.is_finite() || s.target < goal.0 || s.target > goal.1 {
        s.target = finite_or(s.target, fallback).clamp(goal.0, goal.1) + 0.0;
    }
}
