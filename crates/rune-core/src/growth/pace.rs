//! Streaming C^2 jerk-limited climb parameters (`pace`), `Pace` state, and `GrowTrack::climb`.

use super::{FoldGlide, GrowTrack, Lift, Motion, Spring, Stage, StreamEdge, cadence::Cadence, pace};

/// 1st-pole arrival-rate time constant (s); unit DC gain into `raw_rate`.
pub const TAU_RATE: f32 = 0.50;
/// 2nd-pole smoothing time constant (s) from `raw_rate` into `rate`.
pub const TAU_SMOOTH: f32 = 0.14;
/// Legacy alias kept for external readers.
pub const WINDOW: f32 = TAU_RATE;
/// Base rate-adaptive cushion (pt) at moderate-to-high token rates when `edge.trail == 0`.
pub const C_BASE: f32 = 7.5;
/// Scale on the braking stopping-envelope cushion term.
pub const K_ENV: f32 = 0.48;
/// Half-saturation rate (pt/s) for the C_0(r) cushion (ensures C_0(0) = 0).
pub const R_0: f32 = 6.0;
/// Default maximum steady-state cushion (pt).
pub const C_CAP: f32 = 28.8;
/// Proportional cushion gain while streaming (1/s) when `edge.trail == 0`.
pub const K_P_STREAM: f32 = 4.8;
/// Proportional cushion gain while streaming with an explicit trailing cushion (`edge.trail > 0`).
pub const K_P_TRAIL: f32 = 3.2;
/// Proportional landing gain once the stream ends (1/s).
pub const K_P_LAND: f32 = 60.0;
/// Smoothstep blend duration into landing gain once streaming ends (s).
pub const LAND_RAMP: f32 = 0.03;
/// Velocity-to-acceleration feedback gain (1/s).
pub const K_V: f32 = 40.0;
/// Default acceleration limits (pt/s^2): upward pickup and downward braking.
pub const A_UP: f32 = 5200.0;
pub const A_BRAKE: f32 = 7200.0;
/// Default jerk limits (pt/s^3): C^2 smooth pickup and responsive braking.
pub const J_UP: f32 = 180_000.0;
pub const J_BRAKE: f32 = 320_000.0;
/// Streaming velocity ceiling (pt/s; covers ~450 tok/s without saturation).
pub const V_MAX: f32 = 960.0;
/// Seconds without a new word that make the next one a restart rather than a steady creep.
pub const RESTART_AFTER: f32 = 0.4;
/// Duration (s) over which post-pause restart boost decays.
pub const RESTART_DECAY: f32 = 0.25;

/// Smoothly tapers fresh-mount pickup boost across `h` in `[24.0, 48.0]` pt so acceleration
/// limits never step mid-climb across a hard height threshold.
#[inline]
pub fn mount_boost(h: f32, boost: f32) -> f32 {
    let u = ((h - 24.0) / (48.0 - 24.0)).clamp(0.0, 1.0);
    boost * (1.0 - u * u * (3.0 - 2.0 * u))
}

/// Whether a row climbs on its stream's [`pace`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Pace {
    /// Not on a stream: the capped spring, the whole glide or the fold.
    #[default]
    Rest,
    /// Climbing on the arrival rate: from a row's first streaming frame until it rests off the
    /// stream. `ended` counts the seconds since the stream stopped feeding it, and `restart`
    /// says this climb is the first word after a pause (see [`pace::RESTART_AFTER`]).
    Climbing { ended: f32, restart: f32, active: f32, quiet: f32, superseded: bool, cadence: Cadence },
}

pub(super) fn rate_bias(active: f32) -> f32 {
    (1.0 - (-(active + 0.14) / pace::TAU_RATE).exp()).max(0.24)
}

impl GrowTrack {
    /// Whether it climbs on a stream's pace.
    #[doc(hidden)]
    pub fn paced(&self) -> bool { matches!(self.pace, Pace::Climbing { .. }) }

    /// Whether a finished streaming climb is handing off to a waiting zero-height row below it.
    #[doc(hidden)]
    pub fn superseded(&self) -> bool { matches!(self.pace, Pace::Climbing { superseded: true, .. }) }

    #[doc(hidden)]
    pub fn set_superseded(&mut self, superseded: bool) {
        if let Pace::Climbing { superseded: s, .. } = &mut self.pace {
            *s = !self.streaming && superseded;
        }
    }

    /// Current `(raw_rate, rate)` streaming arrival-rate filter values (pt/s).
    #[doc(hidden)]
    #[inline]
    pub fn arrival_rates(&self) -> (f32, f32) {
        (self.raw_rate, self.rate)
    }

    pub(super) fn reset_pace(&mut self) {
        self.pace = Pace::Rest;
        self.rate = 0.0;
        self.raw_rate = 0.0;
        self.a = 0.0;
        self.rest_age = 0.0;
        self.rested_at = None;
    }

    pub(super) fn begin_pace(&mut self) {
        // `paced |= streaming`: a row already off its stream climbs again from where it was.
        match &mut self.pace {
            Pace::Rest => {
                let restart = if self.h <= 1e-4 { pace::RESTART_DECAY } else { 0.0 };
                self.pace = Pace::Climbing {
                    ended: 0.0,
                    restart,
                    active: 0.0,
                    quiet: 0.0,
                    superseded: false,
                    cadence: Cadence::Off,
                };
            }
            Pace::Climbing { superseded, .. } => *superseded = false,
        }
    }

    pub(super) fn is_deferred_stage(&self) -> bool {
        self.streaming && self.stage.is_set() && matches!(self.motion, Motion::Fold { shut: false, .. })
    }

    pub(super) fn activate_deferred_stream(&mut self) {
        self.begin_pace();
        self.motion = Motion::Spring;
    }

    /// The same row kind, restarted at `h` with nothing else carried over.
    #[doc(hidden)]
    pub fn restarted(&self, h: f32) -> GrowTrack {
        GrowTrack {
            streaming: self.streaming,
            whole: self.whole,
            motion: if self.streaming {
                Motion::Spring
            } else {
                match self.motion {
                    Motion::Fold { spring, feather, limit, .. } => Motion::Fold { spring, feather, limit, shut: false },
                    other => other,
                }
            },
            ..GrowTrack::settled(h)
        }
    }

    /// Lands an active staged stop once it reaches `stage_eps`: the remainder past the stop lands
    /// at once, any lifted contents transfer to `restore`, and a deferred stream activates.
    pub(super) fn land_stage(&mut self, target64: f64) {
        self.restore += self.lift();
        self.lift = Lift::None;
        self.lift_cap = None;
        self.set_exact_h(target64);
        self.v = 0.0;
        self.a = 0.0;
        self.rest_age = 0.0;
        self.stage = Stage::Free;
        self.stage_lift_start = None;
        if self.streaming && matches!(self.motion, Motion::Fold { .. }) {
            self.mask = 0.0;
            self.activate_deferred_stream();
        }
    }

    /// Snaps a settled track onto `target64`, transferring any remaining staged lift to `restore`,
    /// activating a deferred stream, or clearing `Pace::Climbing` once off the stream.
    pub(super) fn finish_at_rest(&mut self, target64: f64) {
        let landed_stage = self.stage.is_set();
        if landed_stage {
            self.restore += self.lift();
            self.lift = Lift::None;
            self.lift_cap = None;
            self.stage = Stage::Free;
            self.stage_lift_start = None;
        }
        self.set_exact_h(target64);
        self.v = 0.0;
        self.a = 0.0;
        // A glide that shut keeps its contents lifted until what it folded away has left.
        if !self.shut() {
            self.lift = Lift::None;
            self.lift_cap = None;
        }
        if landed_stage && self.streaming && matches!(self.motion, Motion::Fold { .. }) {
            self.activate_deferred_stream();
        } else if !self.streaming {
            self.reset_pace();
        }
    }

    /// Leaves a staged stop (`StopAt`/`RideTo`) for [`Stage::Free`] without having landed at
    /// `target`, re-interpolating any [`Lift::Easing`] that does not converge to `0.0` at
    /// `target` so positive-slope `RideTo` lifts never extrapolate past their stop.
    pub(crate) fn set_stage_free(&mut self) {
        if !self.stage.is_set() {
            return;
        }
        self.stage = Stage::Free;
        self.stage_lift_start = None;
        if let Lift::Easing { a, b } = self.lift {
            let at_target = a + b * self.target;
            if !at_target.is_finite() || at_target.abs() > 1e-4 {
                let lift = self.lift();
                let d = self.target - self.h;
                let next = (lift > 1e-4 && d.abs() >= 1e-4)
                    .then(|| Lift::Easing { a: lift * self.target / d, b: -lift / d })
                    .filter(|l| matches!(l, Lift::Easing { a, b } if a.is_finite() && b.is_finite()));
                self.lift = next.unwrap_or(Lift::None);
                self.lift_cap = (next.is_some() && d < 0.0).then_some(lift);
            }
        }
    }

    /// Keeps an opening fold's active [`Stage`] intact when a deferred-streaming row retargets
    /// without crossing below its stop, re-aiming any [`Lift::Easing`] so `lift(aim)` matches the
    /// new remainder `target - aim` continuously from `self.h` while keeping any explicit
    /// `stage_lift_start` unlifted prefix (`lift == 0` for `h <= stage_lift_start`).
    pub(super) fn retarget_deferred_stage(&mut self, target: f32, lift: f32) -> bool {
        let Some(aim) = self.stop_at() else {
            return false;
        };
        if target < aim || self.h > aim {
            return false;
        }
        let lift_anchor = if let Some(base_start) = self.stage_lift_start {
            Some(if self.h < base_start && lift <= 1.0 / 64.0 {
                (base_start.min(aim), 0.0)
            } else {
                (self.h, lift)
            })
        } else if matches!(self.lift, Lift::Easing { .. }) {
            Some((self.h, lift))
        } else {
            None
        };
        let next_lift = if let Some((lift_start, start_lift)) = lift_anchor {
            let end = (target - aim).max(0.0);
            let lift_d = aim - lift_start;
            if end <= 1e-4 && start_lift <= 1e-4 {
                Some(Lift::None)
            } else if lift_d > 1e-4 {
                let next_b = (end - start_lift) / lift_d;
                Some(Lift::Easing { a: start_lift - next_b * lift_start, b: next_b })
            } else if (end - start_lift).abs() <= 1e-4 {
                Some(Lift::Easing { a: end, b: 0.0 })
            } else {
                // Zero-length ramp (e.g. an opening that fit entirely inside `spare`, so
                // `lift_start == aim`, or `h == aim`): release the stage before mutating `target`
                // so `retarget` activates streaming without jumping `lift` from `start_lift` to `end`.
                return false;
            }
        } else {
            None
        };
        self.target = target;
        if let Some(lift_expr) = next_lift {
            self.lift = lift_expr;
            self.lift_cap = None;
        }
        true
    }

    /// The row's `El::streaming`, `El::arrives_whole` and `El::fold_glide` (which streaming
    /// overrides once any active opening fold stage lands) with the height at which its bottom
    /// leaves the window.
    #[doc(hidden)]
    pub fn set_kind(&mut self, streaming: bool, whole: bool, glide: Option<(FoldGlide, f32)>) {
        self.streaming = streaming;
        self.whole = whole;
        // Let an active opening fold stage land before switching to `Pace::Climbing` so its
        // positive-slope `Lift::Easing` never extrapolates past its stop.
        if !self.paced() && self.is_deferred_stage() {
            return;
        }
        if streaming {
            self.begin_pace();
        }
        let glide = glide.filter(|_| !streaming);
        let shut = self.shut();
        self.motion = match glide {
            Some((g, limit)) => Motion::Fold { spring: g.spring, feather: g.feather, limit, shut },
            None => {
                // A glide's stop at the window's edge goes with it: the row it hands over to
                // carries on from where it is, rather than landing the rest at once.
                self.set_stage_free();
                Motion::Spring
            }
        };
    }

    pub(super) fn decay_rest_step(&mut self, dt: f32) {
        if !self.paced() {
            return;
        }
        self.rest_age += dt;
        if let Pace::Climbing { quiet, cadence, .. } = &mut self.pace {
            *quiet = (*quiet + dt).min(10.0);
            if matches!(cadence, Cadence::Following { .. }) && *quiet > 0.335 {
                *cadence = Cadence::Off;
            }
        }
        self.raw_rate *= (-dt / pace::TAU_RATE).exp();
        let unbiased_raw = match self.pace {
            Pace::Climbing { active, .. } => {
                self.raw_rate / rate_bias(active)
            }
            Pace::Rest => self.raw_rate,
        };
        self.rate += (unbiased_raw - self.rate) * (1.0 - (-dt / pace::TAU_SMOOTH).exp());
    }

    /// Advances `rest_age` and resting `raw_rate`/`rate` decay across `idle_dt` seconds of 0-Hz
    /// sleep, stepping fixed `SUBSTEP`s up to 4 s so 0-Hz pauses match stepped 120 Hz frames.
    #[doc(hidden)]
    pub fn advance_rest(&mut self, idle_dt: f32) {
        if !self.paced() || self.moving() || !idle_dt.is_finite() || idle_dt <= 0.0 {
            return;
        }
        let stepped = idle_dt.min(4.0);
        let whole = (stepped / super::SUBSTEP + 1e-4).floor();
        let rem = stepped - whole * super::SUBSTEP;
        for _ in 0..(whole as u32) {
            self.decay_rest_step(super::SUBSTEP);
        }
        if rem > 1e-6 {
            self.decay_rest_step(rem);
        }
        if idle_dt > 4.0 {
            self.decay_rest_step(idle_dt - 4.0);
        }
    }

    /// Prepares a removed growth row (`stack.closing`) to collapse to zero on a bounded,
    /// critically damped spring instead of streaming `brake_rewrap`, static `caps::*` speed
    /// limits, or `WHOLE_REACH` `sqrt(span)` duration scaling.
    ///
    /// When `above > 0.0`, cuts the off-screen portion hidden above a pinned viewport's top
    /// edge (returning the points cut so the caller can drop the scroll offset to match) and
    /// lifts any fading exiting contents so their visible bottom stays fixed on screen.
    #[doc(hidden)]
    pub fn prepare_close(&mut self, fallback_spring: Spring, hold: bool, above: f32) -> f32 {
        let (glide, limit) = match self.motion {
            Motion::Fold { spring, feather, limit, .. } => (FoldGlide { spring, feather }, limit),
            Motion::Spring => {
                let spring = if fallback_spring == Spring::NONE {
                    Spring::NONE
                } else {
                    Spring::try_new(fallback_spring.duration, 0.0).unwrap_or(fallback_spring)
                };
                (FoldGlide { spring, feather: Some(0.0) }, f32::INFINITY)
            }
        };
        let was_riding = matches!(self.lift, Lift::Riding { .. });
        self.streaming = false;
        self.whole = false;
        self.reset_pace();
        self.stage = Stage::Free;
        self.stage_lift_start = None;
        self.give = None;
        // Never carry upward streaming or opening momentum into a removed row's collapse.
        self.v = if hold { 0.0 } else { self.v.min(0.0) };
        let cut = if above.is_finite() && above > 0.0 && self.h > 0.0 {
            let pinned = self.lift() + self.h;
            let cut = above.min(self.h).max(0.0);
            self.set_exact_h((self.exact_h() - f64::from(cut)).max(0.0));
            self.lift = Lift::Riding { pinned };
            self.lift_cap = None;
            cut
        } else {
            0.0
        };
        self.motion = Motion::Fold {
            spring: glide.spring,
            feather: glide.feather,
            limit,
            shut: !hold || cut > 0.0 || was_riding,
        };
        self.target = self.h;
        if hold {
            self.span = 0.0;
            self.age = 0.0;
        } else {
            self.retarget(0.0);
            if cut > 0.0 || was_riding {
                self.hide_above(0.0);
            }
        }
        cut
    }

    /// Window-wider rewrap shrank target below `h`: ramp streaming acceleration toward `0` with
    /// `J_BRAKE` rather than snapping `a` in one substep, then ease toward the nearer target on
    /// the critically damped spring (uncapped, so large shrinks do not crawl at a fixed pt/s).
    pub(super) fn brake_rewrap(&mut self, dt: f32, spring: Spring, h64: f64, target64: f64) {
        self.rest_age = 0.0;
        let rem_t = target64 - h64;
        let spring = if spring == Spring::NONE || spring.bounce <= 0.0 {
            spring
        } else {
            Spring::try_new(spring.duration, 0.0).unwrap_or(spring)
        };
        let (o, v) = spring.sample((-rem_t) as f32, self.v, 0.0, dt);
        let next64 = target64 + f64::from(o);
        let landed = next64 <= target64;
        self.set_exact_h(if landed { target64 } else { next64 });
        self.v = if landed { 0.0 } else { v };
        self.a = if landed {
            0.0
        } else {
            self.a + (-self.a).clamp(-pace::J_BRAKE * dt, pace::J_BRAKE * dt)
        };
        self.age += dt;
    }

    /// One substep of the C^2 rate-adaptive cushion controller (`Pace::Climbing`).
    pub(super) fn climb(&mut self, dt: f32, edge: &StreamEdge, superseded: bool) {
        if let Pace::Climbing { cadence, active, .. } = &mut self.pace
            && let Cadence::Following { lead, .. } = *cadence
        {
            if !superseded { return self.follow_text(dt, edge); }
            *cadence = Cadence::Draining { bottom: (self.h + lead).min(self.target) };
            self.raw_rate = self.rate * rate_bias(*active);
        }
        let Pace::Climbing { ended, restart, active, quiet, superseded: sup, .. } = &mut self.pace else { return };
        // 1. Startup-unbiased 2-pole arrival rate filter (unit DC gain, 0 pt/s step on retarget).
        if self.streaming {
            *active = (*active + dt).min(10.0);
            *quiet = (*quiet + dt).min(10.0);
        }
        self.raw_rate *= (-dt / pace::TAU_RATE).exp();
        let unbiased_raw = self.raw_rate / rate_bias(*active);
        self.rate += (unbiased_raw - self.rate) * (1.0 - (-dt / pace::TAU_SMOOTH).exp());
        // 2. C^1 smoothstep landing blend once streaming finishes; hand off faster when a newly
        // mounted zero-height successor row is waiting below this one (`superseded`).
        *ended = if self.streaming { 0.0 } else { *ended + dt };
        let boost = (*restart / pace::RESTART_DECAY).clamp(0.0, 1.0);
        *restart = (*restart - dt).max(0.0);
        let superseded = !self.streaming && superseded;
        *sup = superseded;
        let ramp = if superseded { 0.016 } else { pace::LAND_RAMP };
        let u = (*ended / ramp).clamp(0.0, 1.0);
        let lambda = u * u * (3.0 - 2.0 * u);
        // 3. Honor per-edge acceleration & jerk bounds (`StreamEdge::accel`, or continuous full-line
        // reveal defaults when `!edge.line_lag && edge.clip && edge.mask_max > 0.0`), lift fresh-mount
        // pickup smoothly across leading top margin, and leave braking headroom (`0.72 * a_brake`)
        // + overdamped terminal slope `k_app` so landing eases to 0 pt/s.
        let full_line_feather = !edge.line_lag && edge.clip && edge.mask_max > 0.0;
        let edge_trail = if edge.trail > 0.0 {
            edge.trail
        } else if full_line_feather {
            (edge.mask_max * 0.75).clamp(7.5, 24.0)
        } else {
            0.0
        };
        let edge_accel = if edge.accel > 0.0 {
            edge.accel
        } else if full_line_feather {
            1100.0
        } else {
            0.0
        };
        let mount_boost = pace::mount_boost(self.h, boost);
        let a_up = if !superseded && edge_accel > 0.0 {
            edge_accel + (3200.0 - edge_accel).max(0.0) * mount_boost
        } else {
            pace::A_UP
        };
        let a_brake = if !superseded && edge_accel > 0.0 { (a_up * 1.6).max(2200.0) } else { pace::A_BRAKE };
        let j_up = if !superseded && edge_accel > 0.0 { (a_up * 24.0).min(pace::J_UP) } else { pace::J_UP };
        let j_brake = if !superseded && edge_accel > 0.0 { (a_brake * 36.0).min(pace::J_BRAKE) } else { pace::J_BRAKE };
        let a_stop = a_brake * 0.72;
        let beta = (a_stop * a_stop) / j_brake;
        let rc = self.rate.min(pace::V_MAX);
        let s_env = (rc * rc) / (2.0 * a_stop) + (rc * a_stop) / (2.0 * j_brake);
        // 4. Rate-adaptive cushion C_eff(r, lambda); honors `edge_trail`, with C_0(0) = 0, and
        // caps trailing lag on short 1-line blocks (`< 24 pt`) while preserving `18–24 pt` on 2+ lines.
        let c_base = if edge_trail > 0.0 { edge_trail } else { pace::C_BASE };
        let c_cap = pace::C_CAP.max(c_base * 1.6);
        // Without an explicit trailing cushion (`edge_trail == 0`), only engage pause/short
        // reveal pulls once no new height has arrived for > 0.305 s so steady slow streams
        // keep creeping smoothly between words instead of draining to rest.
        let paused = ((*quiet - 0.305) / 0.04).clamp(0.0, 1.0);
        let use_short = if edge_trail > 0.0 { 1.0 } else { paused };
        let short_cap = (self.target - 16.0).max(self.target * 0.25);
        let raw_c0 = (c_base * (rc / (rc + pace::R_0)) + pace::K_ENV * s_env).min(c_cap);
        let c0 = raw_c0 + (raw_c0.min(short_cap) - raw_c0) * use_short;
        let c_eff = c0 * (1.0 - lambda);
        let v_ff = rc * (1.0 - lambda);
        // 5. Lookahead zero-overshoot velocity reference with overdamped terminal approach.
        let h_z = if self.a > 0.0 {
            let t0 = self.a / j_brake;
            self.h + self.v * t0 + (self.a * self.a * self.a) / (6.0 * j_brake * j_brake)
        } else {
            self.h
        };
        let rem = (f64::from(self.target) - self.exact_h()).max(0.0) as f32;
        let d_stop = (self.target - h_z).max(0.0);
        let v_parab = ((beta * beta + 8.0 * a_stop * d_stop).sqrt() - beta) * 0.5;
        let k_app = if superseded {
            20.0
        } else if edge_accel > 0.0 {
            13.5
        } else {
            16.0 + 24.0 * lambda
        };
        let v_stop = if d_stop < (2.0 * a_stop / (k_app * k_app)) {
            v_parab.min(k_app * d_stop + 0.5)
        } else {
            v_parab
        };
        let short_pull = (1.0 - ((self.target - 22.0) / 18.0).clamp(0.0, 1.0)) * use_short;
        let k_p_max = if edge_trail > 0.0 { pace::K_P_TRAIL } else { pace::K_P_STREAM };
        let k_floor = 2.0 + (k_p_max - 2.0) * boost.max(short_pull);
        let idle_pull = (1.0 - (rc / 18.0).clamp(0.0, 1.0)) * use_short;
        let short_gain = if edge_trail > 0.0 { 3.0 } else { 14.0 };
        let creep_floor = (1.45 + (k_p_max - 1.45) * boost) + 4.2 * idle_pull * idle_pull + short_gain * short_pull;
        let k_stream = (rc / 5.0).clamp(k_floor, k_p_max);
        // Both branches meet at `v_c` on `rem == c_eff`: the reference is C^0-continuous and
        // strictly monotone across the cushion edge, so a 1-line block wrapping past `22..40 pt`
        // (or a steady 45-100 pt/s climb) never slides along a clamped slope and chatters.
        let v_c = v_ff.max(creep_floor * c_eff);
        let v_stream = if rem >= c_eff {
            v_c + k_stream * (rem - c_eff)
        } else if c_eff > 1e-5 {
            v_c * (rem / c_eff)
        } else {
            0.0
        };
        let v_land = if superseded {
            (26.0 * rem).max(rc.max(self.v))
        } else if edge_accel > 0.0 {
            (15.0 * rem).min(rc.max(self.v).max(9.5 * rem))
        } else {
            pace::K_P_LAND * rem
        };
        let v_track = v_stream * (1.0 - lambda) + v_land * lambda;
        let v_ref = v_track.min(v_stop).min(pace::V_MAX);
        // 6. Jerk-limited C^2 integration (no post-integration velocity corners).
        let a_cmd = (pace::K_V * (v_ref - self.v)).clamp(-a_brake, a_up);
        self.a += (a_cmd - self.a).clamp(-j_brake * dt, j_up * dt);
        let v_next = self.v + self.a * dt;
        if v_next <= 0.0 {
            self.v = 0.0;
            self.a = 0.0;
        } else {
            self.v = v_next;
        }
        let next_h = self.exact_h() + f64::from(self.v) * f64::from(dt);
        if next_h >= f64::from(self.target) {
            self.set_exact_h(f64::from(self.target));
            self.v = 0.0;
            self.a = 0.0;
        } else {
            self.set_exact_h(next_h);
        }
        self.age += dt;
    }
}