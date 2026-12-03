//! Streaming C^2 jerk-limited climb parameters (`pace`), `Pace` state, and `GrowTrack::climb`.

use super::{GrowTrack, pace};

/// 1st-pole arrival-rate time constant (s); unit DC gain into `raw_rate`.
pub const TAU_RATE: f32 = 0.50;
/// 2nd-pole smoothing time constant (s) from `raw_rate` into `rate`.
pub const TAU_SMOOTH: f32 = 0.12;
/// Legacy alias kept for external readers.
pub const WINDOW: f32 = TAU_RATE;
/// Base rate-adaptive cushion (pt) at moderate-to-high token rates.
pub const C_BASE: f32 = 6.0;
/// Scale on the braking stopping-envelope cushion term.
pub const K_ENV: f32 = 0.52;
/// Half-saturation rate (pt/s) for the C_0(r) cushion (ensures C_0(0) = 0).
pub const R_0: f32 = 6.0;
/// Maximum steady-state cushion (pt).
pub const C_CAP: f32 = 28.8;
/// Proportional cushion gain while streaming (1/s).
pub const K_P_STREAM: f32 = 6.0;
/// Proportional landing gain once the stream ends (1/s).
pub const K_P_LAND: f32 = 90.0;
/// Smoothstep blend duration into landing gain once streaming ends (s).
pub const LAND_RAMP: f32 = 0.02;
/// Velocity-to-acceleration feedback gain (1/s).
pub const K_V: f32 = 25.0;
/// Acceleration limits (pt/s^2): upward pickup and downward braking.
pub const A_UP: f32 = 6000.0;
pub const A_BRAKE: f32 = 8000.0;
/// Jerk limits (pt/s^3): C^2 smooth pickup and responsive braking.
pub const J_UP: f32 = 300_000.0;
pub const J_BRAKE: f32 = 400_000.0;
/// Streaming velocity ceiling (pt/s; covers ~450 tok/s without saturation).
pub const V_MAX: f32 = 960.0;
/// Seconds without a new word that make the next one a restart rather than a steady creep.
pub const RESTART_AFTER: f32 = 0.4;
/// Legacy alias kept for internal restart bookkeeping.
pub const RESTART_DECAY: f32 = 0.25;
/// Legacy aliases kept for compatibility.
pub const TRAIL: f32 = 5.2;
pub const MIN: f32 = 10.0;
pub const STEADY: f32 = 3.0;
pub const LAND: f32 = 18.0;
pub const LAND_MIN: f32 = 8.0;
pub const MAX: f32 = 40.0;
pub const ACCEL: f32 = A_UP;

/// Whether a row climbs on its stream's [`pace`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Pace {
    /// Not on a stream: the capped spring, the whole glide or the fold.
    #[default]
    Rest,
    /// Climbing on the arrival rate: from a row's first streaming frame until it rests off the
    /// stream. `ended` counts the seconds since the stream stopped feeding it, and `restart`
    /// says this climb is the first word after a pause (see [`pace::RESTART_AFTER`]).
    Climbing { ended: f32, restart: f32 },
}

impl GrowTrack {
    /// One substep of the C^2 rate-adaptive cushion controller (`Pace::Climbing`).
    pub(super) fn climb(&mut self, dt: f32) {
        let Pace::Climbing { ended, restart } = &mut self.pace else { return };
        // 1. 2-pole arrival rate filter (unit DC gain, 0 pt/s step on retarget).
        self.raw_rate *= (-dt / pace::TAU_RATE).exp();
        self.rate += (self.raw_rate - self.rate) * (1.0 - (-dt / pace::TAU_SMOOTH).exp());
        // 2. C^1 smoothstep landing blend once streaming finishes.
        *ended = if self.streaming { 0.0 } else { *ended + dt };
        let boost = (*restart / pace::RESTART_DECAY).clamp(0.0, 1.0);
        *restart = (*restart - dt).max(0.0);
        let u = (*ended / pace::LAND_RAMP).clamp(0.0, 1.0);
        let lambda = u * u * (3.0 - 2.0 * u);
        // 3. Global jerk-limited stopping envelope s_env(v) & inverse v_stop(d).
        let beta = (pace::A_BRAKE * pace::A_BRAKE) / pace::J_BRAKE;
        let rc = self.rate.min(pace::V_MAX);
        let s_env = (rc * rc) / (2.0 * pace::A_BRAKE) + (rc * pace::A_BRAKE) / (2.0 * pace::J_BRAKE);
        // 4. Rate-adaptive cushion C_eff(r, lambda); C_0(0) = 0 on pauses & 1-line replies.
        let c0 = (pace::C_BASE * (rc / (rc + pace::R_0)) + pace::K_ENV * s_env).min(pace::C_CAP);
        let c_eff = c0 * (1.0 - lambda);
        let v_ff = rc * (1.0 - lambda);
        // 5. Lookahead zero-overshoot velocity reference.
        let h_z = if self.a > 0.0 {
            let t0 = self.a / pace::J_BRAKE;
            self.h + self.v * t0 + (self.a * self.a * self.a) / (6.0 * pace::J_BRAKE * pace::J_BRAKE)
        } else {
            self.h
        };
        let rem = (self.target - self.h).max(0.0);
        let d_stop = (self.target - h_z).max(0.0);
        let v_stop = ((beta * beta + 8.0 * pace::A_BRAKE * d_stop).sqrt() - beta) * 0.5;
        let k_floor = 2.0 + (pace::K_P_STREAM - 2.0) * boost;
        let k_stream = (rc / 3.0).clamp(k_floor, pace::K_P_STREAM);
        let v_track = if rem >= c_eff {
            let k_p = k_stream + (pace::K_P_LAND - k_stream) * lambda;
            v_ff + k_p * (rem - c_eff)
        } else {
            let creep = (v_ff / c_eff.max(1e-3)).clamp(k_floor, k_floor.max(3.6));
            let k_p = creep + (pace::K_P_LAND - creep) * lambda;
            k_p * rem
        };
        let v_ref = v_track.min(v_stop).min(pace::V_MAX);
        // 6. Jerk-limited C^2 integration (no post-integration velocity corners).
        let a_cmd = (pace::K_V * (v_ref - self.v)).clamp(-pace::A_BRAKE, pace::A_UP);
        self.a += (a_cmd - self.a).clamp(-pace::J_BRAKE * dt, pace::J_UP * dt);
        let v_next = self.v + self.a * dt;
        if v_next <= 0.0 {
            self.v = 0.0;
            self.a = 0.0;
        } else {
            self.v = v_next;
        }
        let next_h = self.h + self.v * dt;
        if next_h >= self.target {
            self.h = self.target;
            self.v = 0.0;
            self.a = 0.0;
        } else {
            self.h = next_h;
        }
        self.age += dt;
    }
}
