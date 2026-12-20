//! Timeline growth: rows of a growth stack ease their heights on one spring with speed limits
//! per second, and positions are derived from the presented heights above (so rows never
//! overlap or open gaps). Streaming rows reveal through a feathered bottom edge.
//!
//! Desktop's constants (research/18, `row-growth.ts @ 39eb86d`) are per frame at 60 fps; here
//! every cap is per second and the integrator runs fixed 1/240 s substeps, so 30, 60 and 120 Hz
//! sample the same curve (guarantee 1). Retargets keep height and velocity (guarantee 2).

use rune_motion::Spring;

/// One streaming-edge variant (research/18 §1). Desktop's per-frame values × 60.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StreamEdge {
    pub name: &'static str,
    /// Largest feather height (points).
    pub mask_max: f32,
    /// Smallest feather height while growing (points).
    pub floor: f32,
    /// How fast the feather shrinks back (points per second).
    pub shrink: f32,
    /// Multiplier on the near-target slowdown cap.
    pub catch_up: f32,
    /// Multiplier on the growth spring's duration.
    pub duration: f32,
    /// Clip the row at its presented height (else content overflows while it grows).
    pub clip: bool,
    /// A streaming row, and its catch-up once the stream ends, draws past its presented height,
    /// unclipped and unmasked, into space the app keeps below it; other rows still clip.
    pub overflow: bool,
    /// Word fade-in duration in seconds (0 = words appear at once).
    pub word_fade: f32,
    /// Hold back the unfilled fraction of the final wrapped line (`stream_height_lag`).
    /// Disable when `clip` is true and you want slow-streaming lines full-height once opened
    /// rather than clipped through their descenders while filling left-to-right.
    pub line_lag: bool,
    /// Optional override for `pace::C_BASE` (steady trailing cushion in points; 0 = default).
    pub trail: f32,
    /// Optional acceleration cap while streaming (pt/s^2; 0 = `pace::A_UP`). Bounds velocity
    /// lurches when a tall block (table row, code card) mounts in one frame.
    pub accel: f32,
}

#[path = "growth/edge.rs"]
pub mod edge;

/// `timeline.growth`: 0.32 s, bounce 0 (`row-growth.ts:6-14 @ 39eb86d`).
pub const GROWTH: Spring = Spring::new(0.32, 0.0);

/// The farthest a whole row (`El::arrives_whole`) glides in the spring's own duration. A
/// critically damped spring opens with an acceleration of its distance over its duration squared,
/// so a farther glide lengthens with the square root of its distance and opens no harder than one
/// this long: a pinned viewport following a tall insert doesn't lurch as it starts.
pub const WHOLE_REACH: f32 = 300.0;

/// Speed limits in points per second (Desktop's per-frame caps × 60).
pub mod caps {
    pub const START: f32 = 1.875 * 60.0;
    /// Ramp factor per second. Desktop ramps 2.2× per 60 fps frame; Rune ramps 1.6× so a
    /// growth starting from rest doesn't read as a velocity snap.
    pub const RAMP_PER_S: f32 = 28.2; // ln(1.6) * 60
    pub const MAX: f32 = 11.5 * 60.0;
    pub const MAX_LONG: f32 = 16.0 * 60.0;
    pub const LONG_DISTANCE: f32 = 240.0;
    pub const CARRYING_TAIL: f32 = 7.5 * 60.0;
    pub const NEAR: f32 = 36.0;
    /// Feather growth limit.
    pub const MASK_GROW: f32 = 5.0 * 60.0;
    /// Hardest braking when a cap drops, in points per second squared (Rune's addition: Desktop
    /// switches caps between frames, which motion-lint reads as a velocity snap).
    pub const MAX_DECEL: f32 = 1800.0;
    /// Speed ceiling near the target: APPROACH × points left (per second) plus APPROACH_MIN, so
    /// every row decays into its target (Rune's addition, for the same reason).
    pub const APPROACH: f32 = 14.0;
    pub const APPROACH_MIN: f32 = 3.0;
}

mod cadence;
#[path = "growth/pace.rs"]
mod pace_mod;

/// A streaming row's C^2 jerk-limited climb (`El::streaming`): a 3-state (h, v, a) plant with
/// a 2-pole arrival rate estimator, rate-adaptive cushion C_0(r) (C_0(0) = 0 on pauses and
/// 1-line replies), and a lookahead jerk-limited zero-overshoot braking barrier v_stop(d_stop).
pub mod pace {
    pub use super::pace_mod::*;
}

pub const SUBSTEP: f32 = 1.0 / 240.0;

/// The steps that advance growth by `dt` seconds: whole `SUBSTEP`s, then what is left, so a
/// frame shows the motion at its own time rather than at the last whole substep before it (at
/// 144 or 165 Hz a frame would otherwise advance one substep or two, unevenly). At most a second.
#[doc(hidden)]
pub fn substeps(dt: f32) -> Substeps {
    let dt = if dt.is_finite() { dt.clamp(0.0, 1.0) } else { 0.0 };
    let whole = (dt / SUBSTEP + 1e-4).floor();
    let left = dt - whole * SUBSTEP;
    Substeps { whole: whole as u32, left: if left > 1e-6 { left } else { 0.0 } }
}

/// [`substeps`]: a frame's growth steps, copied to each track that takes them.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct Substeps {
    whole: u32,
    left: f32,
}

/// `n` whole substeps.
impl From<usize> for Substeps {
    fn from(n: usize) -> Substeps { Substeps { whole: n as u32, left: 0.0 } }
}

impl Iterator for Substeps {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        if self.whole > 0 {
            self.whole -= 1;
            Some(SUBSTEP)
        } else if self.left > 0.0 {
            Some(std::mem::take(&mut self.left))
        } else {
            None
        }
    }
}

/// How fast a fold's feather deepens once its edge starts moving (points per second): 28 pt in
/// under 50 ms, so the edge softens as the spring picks up rather than in its first frame.
const FOLD_FEATHER_GROW: f32 = 600.0;

/// `El::fold_glide` and `El::fold_feather`: a fold's own spring and the depth of its moving
/// edge's feather (the stack's `StreamEdge::mask_max` when `None`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FoldGlide {
    /// The fold's own spring, used in place of the stack's spring. Opening from rest at a pinned
    /// stack end floors its duration at `GROWTH.duration * sqrt(span / WHOLE_REACH)` (see
    /// [`GROWTH`] and [`WHOLE_REACH`]) to bound opening acceleration. Fully visible folds settle
    /// smoothly down to within `1/16 pt` (`SETTLE`) before coming to rest, while partially
    /// visible pinned glides land their off-screen remainder using a `0.5 pt` base scaled by
    /// lift.
    pub spring: Spring,
    pub feather: Option<f32>,
}

/// The glide a row has of its own, in place of the stack's spring.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Motion {
    /// The stack's spring (or, for a [`GrowTrack::whole`] row, the spring alone).
    #[default]
    Spring,
    /// `El::fold_glide`: this row's own spring for its own time, in place of the stack's; its
    /// moving edge feathered `feather` deep (the stack edge's when `None`), and its bottom
    /// leaving the window at `limit`.
    Fold {
        spring: Spring,
        feather: Option<f32>,
        limit: f32,
        /// Retargeted shut: landed, it still lifts and clips what it folded away until that has
        /// gone (`Runtime::place_growth_rows`).
        shut: bool,
    },
}

pub(crate) use pace_mod::Pace;

/// Where a glide's spring stops.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Stage {
    /// At the target.
    #[default]
    Free,
    /// `at` points in: the rest of a fold opening past its window's edge lands at once, out of
    /// sight, and contents still lifted come back above it.
    StopAt(f32),
    /// `at` points in, opening from rest at a pinned end with a finite sweep cap: bounds opening
    /// acceleration like [`WHOLE_REACH`] so long glides into spare room never lurch.
    RideTo(f32),
}

impl Stage {
    fn aim(self, target: f32) -> f32 {
        match self {
            Stage::Free => target,
            Stage::StopAt(at) | Stage::RideTo(at) => at,
        }
    }

    fn is_set(self) -> bool {
        !matches!(self, Stage::Free)
    }
}

/// How a growth row's contents draw against its height: `a + b × h` points up from their layout.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Lift {
    /// At their layout.
    #[default]
    None,
    /// A fold shutting under a header held stuck to its viewport's top: contents ride its bottom
    /// edge from the height `pinned` they were cut at, so what shows slides up under the header
    /// on the fold's spring rather than racing past. Nothing to feather. Only
    /// [`GrowTrack::hide_above`] cuts a fold to this; a slope computed from a lift and a distance
    /// is [`Lift::Easing`] however it lands.
    Riding { pinned: f32 },
    /// Easing back to their layout over what is left of the glide, `a + b × h` points up.
    Easing { a: f32, b: f32 },
}

#[derive(Clone, Copy, Debug, Default)]
pub struct GrowTrack {
    pub h: f32,
    pub v: f32,
    pub target: f32,
    /// Seconds since this growth began (drives the cap ramp).
    pub age: f32,
    /// Presented feather height (points).
    pub mask: f32,
    /// A live tail takes its full growth feather at once instead of ramping `mask` from zero.
    #[doc(hidden)]
    pub linear_edge: bool,
    /// `El::streaming`: this row climbs on its stream's pace, which overrides its whole or fold
    /// kind until it rests off the stream.
    pub streaming: bool,
    /// `El::arrives_whole`, or a caller's own: no speed limits, only the spring, however far, so
    /// a pinned viewport follows one glide (its [`WHOLE_REACH`] duration comes from `span`). A
    /// fold's own spring takes precedence while the row is a fold.
    pub whole: bool,
    /// Commit spring duration floor (`Tx::motion`), so a slower transaction (`REFLOW`) slows the row too.
    #[doc(hidden)]
    pub duration: f32,
    /// Points between the presented height and the target when it was last set (see [`WHOLE_REACH`]).
    pub(crate) span: f32,
    /// What moves the height.
    pub(crate) motion: Motion,
    /// Where the glide stops, when it stops short of the target.
    pub(crate) stage: Stage,
    /// Height where a `ride_up_within` lift ramp begins (`h + spare`), kept across deferred
    /// streaming retargets even when the slope is tiny or `target` briefly equals `stage`.
    pub(crate) stage_lift_start: Option<f32>,
    /// How the contents draw against the height.
    pub(crate) lift: Lift,
    /// Upper bound on `Lift::Easing` after a shrinking retarget (`d < 0`) so braking momentum past
    /// the starting height does not push lifted contents further upward.
    pub(crate) lift_cap: Option<f32>,
    /// Points of lifted contents put back above the row as its glide landed whole, for its
    /// viewport's offset to take up (`Runtime::restore_above`).
    #[doc(hidden)]
    pub restore: f32,
    /// The share of each point it shuts by that a header held over it comes down, when the
    /// viewport's end will stop its bottom short (`Runtime::give_way`).
    #[doc(hidden)]
    pub give: Option<f32>,
    /// Whether it climbs on its stream's pace.
    pub(crate) pace: Pace,
    /// Points per second the target has been rising at (2nd-pole smoothed rate r_hat).
    pub(crate) rate: f32,
    /// 1st-pole arrival-rate impulse accumulator q (pt/s).
    pub(crate) raw_rate: f32,
    /// Current vertical acceleration a (pt/s^2) for C^2 jerk-limited streaming climbs.
    pub(crate) a: f32,
    /// Consecutive seconds spent resting at target while `paced()` (drives `pace::RESTART_AFTER`).
    pub(crate) rest_age: f32,
    /// Last runtime clock instant at which a resting `paced()` track was stepped, for 0-Hz sleep decay.
    #[doc(hidden)]
    pub rested_at: Option<f64>,
    /// Whether this track was moving on the previous frame (for `El::on_growth_settled` edge detection).
    #[doc(hidden)]
    pub was_moving: bool,
    /// Full-precision height mirroring `h` so sub-ULP spring steps never stall at large coordinates.
    pub(crate) h_exact: f64,
}

/// A row within this many points of its height, moving slower than `SETTLE_V` points a second,
/// lands there: its last creep moves it under a hundredth of a point a frame, which no pixel shows,
/// and would keep the window drawing frames that change nothing.
const SETTLE: f32 = 1.0 / 16.0;
const SETTLE_V: f32 = 1.5;

fn with_safe_duration(spring: Spring, dur: f32) -> Spring {
    Spring::try_new(dur, spring.bounce).unwrap_or(spring)
}

impl GrowTrack {
    pub fn settled(h: f32) -> GrowTrack {
        let h = if h.is_finite() { h } else { 0.0 };
        GrowTrack { h, v: 0.0, target: h, age: 0.0, mask: 0.0, linear_edge: false, streaming: false, whole: false, duration: 0.0, span: 0.0, motion: Motion::Spring, stage: Stage::Free, stage_lift_start: None, lift: Lift::None, lift_cap: None, restore: 0.0, give: None, pace: Pace::Rest, rate: 0.0, raw_rate: 0.0, a: 0.0, rest_age: 0.0, rested_at: None, was_moving: false, h_exact: f64::from(h) }
    }

    #[inline] #[doc(hidden)]
    pub fn exact_h(&self) -> f64 {
        if self.h_exact as f32 == self.h { self.h_exact } else { f64::from(self.h) }
    }

    #[inline] #[doc(hidden)]
    pub fn set_exact_h(&mut self, h: f64) {
        self.h_exact = h;
        self.h = h as f32;
    }

    #[doc(hidden)]
    pub fn with_duration(mut self, duration: f32) -> GrowTrack {
        self.duration = duration;
        self
    }

    pub fn moving(&self) -> bool {
        !self.at_rest((f64::from(self.target) - self.exact_h()) as f32) || self.mask > 0.01
    }

    /// Whether [`Self::step_by`] is a bit-exact no-op (for finite `dt > 0` and `edge.shrink >= 0`).
    #[inline]
    pub fn is_fully_idle(&self) -> bool {
        let zero_bits = self.v.to_bits() | self.a.to_bits() | self.mask.to_bits()
            | self.raw_rate.to_bits() | self.rate.to_bits() | self.rest_age.to_bits();
        self.target.is_finite() && self.h.to_bits() == self.target.to_bits()
            && self.h_exact.to_bits() == f64::from(self.target).to_bits()
            && self.age.is_finite() && self.age >= 0.0 && zero_bits == 0
            && self.rested_at.is_none() && !self.paced() && !self.stage.is_set()
            && (self.shut() || (matches!(self.lift, Lift::None) && self.lift_cap.is_none()))
    }

    fn at_rest(&self, remaining: f32) -> bool {
        if self.paced() {
            return if self.streaming {
                remaining.abs() <= SETTLE && self.v.abs() <= SETTLE_V && self.a.abs() <= 10.0
            } else {
                remaining.abs() <= 1.0 / 32.0 && self.v.abs() <= 0.75 && self.a.abs() <= 25.0
            };
        }
        // Closing slack under a pinned stack and rows on a reflow override position the
        // viewport: their last step remains visible. A fold glide lands as other rows do:
        // its spring's tail under a sixteenth of a point creeps in steps the pixel snap
        // holds and lets go, which reads as the row stopping and setting off again.
        let (distance, speed) = if self.duration > 0.0 || self.target == 0.0 {
            (1.0 / 128.0, 0.5)
        } else { (SETTLE, SETTLE_V) };
        remaining.abs() <= distance && self.v.abs() <= speed
    }

    /// Move this fold's height coordinates by a change in its children's
    /// unrevealed height. They own that motion; our spring keeps its distance
    /// to the landing point and our contents keep their lift.
    #[doc(hidden)]
    pub fn shift_nested_height(&mut self, delta: f64) {
        if !delta.is_finite() { return; }
        // A child can shrink by more than the parent has revealed. Only
        // the presented height (h minus the child's deficit) clamps at zero.
        let shift = |h: f32| (f64::from(h) + delta) as f32;
        let old_h = self.h;
        self.set_exact_h(self.exact_h() + delta);
        if let Motion::Fold { limit, .. } = &mut self.motion { *limit = shift(*limit); }
        self.target = shift(self.target);
        match &mut self.stage {
            Stage::Free => {}
            Stage::StopAt(at) | Stage::RideTo(at) => *at = shift(*at),
        }
        if let Some(start) = &mut self.stage_lift_start {
            *start = shift(*start);
        }
        let dy = self.h - old_h;
        match &mut self.lift {
            Lift::None => {}
            Lift::Riding { pinned } => *pinned += dy,
            Lift::Easing { a, b } => *a -= *b * dy,
        }
    }

    pub fn retarget(&mut self, target: f32) {
        if !target.is_finite() {
            return;
        }
        if (target - self.target).abs() > 1e-4 {
            let lift = self.lift();
            // `rest_age` counts only resting substeps (never active climb time): a word after a
            // real pause gets the restart floor; one right after a long burst keeps creeping.
            let moving = self.moving();
            let restart = self.streaming && !moving && self.rest_age > pace::RESTART_AFTER;
            self.rest_age = 0.0;
            self.rested_at = None;
            if !moving {
                self.age = 0.0;
            }
            if self.streaming {
                let dt_h = (target - self.target).max(0.0);
                if dt_h > 1e-4 {
                    let fresh_mount = self.h <= 1e-4 && self.rate <= 1e-4;
                    self.raw_rate += dt_h / pace::TAU_RATE;
                    if fresh_mount {
                        self.rate = self.raw_rate.min(220.0);
                    }
                    if let Pace::Climbing { quiet, .. } = &mut self.pace {
                        *quiet = 0.0;
                    }
                }
                if restart && let Pace::Climbing { restart: r, active, .. } = &mut self.pace {
                    *r = pace::RESTART_DECAY;
                    *active = 0.0;
                }
            }
            let was_deferred = self.is_deferred_stage();
            if was_deferred && self.retarget_deferred_stage(target, lift) {
                return;
            }
            if was_deferred {
                self.activate_deferred_stream();
            }
            self.target = target;
            self.span = (target - self.h).abs();
            self.stage = Stage::Free;
            self.stage_lift_start = None;
            self.give = None;
            let fold_limit = match &mut self.motion {
                Motion::Fold { limit, shut, .. } => { *shut = target < self.h; Some(*limit) }
                Motion::Spring => None,
            };
            if let Some(limit) = fold_limit {
                // Only what shows of a long fold moves: shutting, the part below the window goes
                // first; opening, it lands once the spring has carried the row to the window's edge.
                if target < self.h {
                    // Collapsing a fold supersedes a trailing streaming climb so `step_by` runs the
                    // fold's own spring instead of throttling collapse through `brake_rewrap`.
                    if !self.streaming && self.paced() {
                        self.reset_pace();
                    }
                    if self.h > limit {
                        self.set_exact_h(f64::from(limit.max(target)));
                    }
                } else if target > self.h && target > limit {
                    self.stage = Stage::StopAt(limit.max(self.h));
                }
                self.span = (target - self.h).abs();
            }
            // Lifted contents ease back to their layout over what's left of the glide. A fold cut
            // by N points and reopened by exactly N draws on its bottom edge by arithmetic, with
            // a slope of exactly -1.0: that's still an easing, and its edge still feathers.
            let d = target - self.h;
            if lift > 1.0 / 64.0 && d.abs() > 1.0 / 64.0 {
                self.lift = Lift::Easing { a: lift * target / d, b: -lift / d };
                self.lift_cap = (d < 0.0).then_some(lift);
            } else {
                self.lift = Lift::None;
                self.lift_cap = None;
            }
        }
    }

    /// How far up from their layout the row's contents draw.
    #[doc(hidden)]
    pub fn lift(&self) -> f32 {
        match self.lift {
            Lift::None => 0.0,
            Lift::Riding { pinned } => (pinned - self.h).max(0.0),
            Lift::Easing { a, b } => {
                let raw = (a + b * self.h).max(0.0);
                self.lift_cap.map_or(raw, |cap| raw.min(cap))
            }
        }
    }

    /// Whether this row lifts its contents now or before reaching its current glide aim.
    #[doc(hidden)]
    pub fn has_lift(&self) -> bool {
        match self.lift {
            Lift::None => false,
            Lift::Riding { pinned } => pinned > self.h.min(self.target) + 1e-4,
            Lift::Easing { a, b } => {
                let aim = self.stage.aim(self.target);
                (a + b * self.h).max(a + b * aim) > 1e-4
            }
        }
    }

    /// A fold shutting under a header held stuck to its viewport's top, with `above` points of
    /// it hidden above that header: those go at once, out of sight, and its contents ride its
    /// bottom edge from here, so what shows slides up under the header on the fold's spring
    /// rather than racing past. Returns the points cut, which the viewport's offset drops by so
    /// nothing on screen moves.
    #[doc(hidden)]
    pub fn hide_above(&mut self, above: f32) -> f32 {
        let pinned = self.lift() + self.h;
        let cut = above.min(self.h - self.target).max(0.0);
        self.set_exact_h(self.exact_h() - f64::from(cut));
        self.span = (self.target - self.h).abs();
        self.lift = Lift::Riding { pinned };
        self.lift_cap = None;
        cut
    }

    /// Cuts `cut` points off a shutting fold without lifting its own contents (a nested fold
    /// inside it already cut and lifted `cut` points above its held header).
    #[doc(hidden)]
    pub fn cut_nested_above(&mut self, cut: f32) -> f32 {
        let cut = cut.min(self.h - self.target).max(0.0);
        self.set_exact_h((self.exact_h() - f64::from(cut)).max(f64::from(self.target)));
        self.span = (self.target - self.h).abs();
        self.lift = Lift::None;
        self.lift_cap = None;
        cut
    }

    /// A fold opening again while its contents draw lifted, its viewport pinned to its end so
    /// it grows from its bottom: its spring stops `rise` points on, where its header has risen
    /// back to the top and what its contents hid below has shown, its contents easing up as
    /// much on the way; the rest then lands at once, all of it lifted, which the end takes up.
    #[doc(hidden)]
    pub fn ride_up(&mut self, rise: f32) {
        self.ride_up_within(rise, f32::INFINITY, 0.0);
    }

    /// [`Self::ride_up`], with the spring's travel capped at `spare + sweep` points: the first
    /// `spare` points grow downward into empty room below the content without scrolling the
    /// viewport up (keeping contents unlifted there), and only travel past `spare` sweeps the
    /// viewport up; any remainder past `spare + sweep` lands at once out of view
    /// ([`Stage::StopAt`]). Expects `rise >= target - h` whenever `spare > 0` and `from == 0`.
    #[doc(hidden)]
    pub fn ride_up_within(&mut self, rise: f32, sweep: f32, spare: f32) {
        let (from, h) = (self.lift(), self.h);
        let sweep = sweep.max(0.0);
        let spare = if from > 1.0 / 64.0 || sweep <= 1.0 / 64.0 { 0.0 } else { spare.max(0.0) };
        let full = rise.max(0.0);
        let cap = spare + sweep;
        let travel = if full > cap { cap } else { full };
        let stage = (h + travel).min(self.target);
        let (d, end) = (stage - h, self.target - stage);
        let lift_start = h + spare.min(d.max(0.0));
        let lift_d = stage - lift_start;
        let b = if lift_d > 1.0 / 64.0 { (end - from) / lift_d } else { 0.0 };
        self.lift = Lift::Easing { a: if lift_d > 1.0 / 64.0 { from - b * lift_start } else { end }, b };
        self.lift_cap = None;
        self.stage_lift_start = Some(lift_start);
        self.stage = if from <= 1.0 / 64.0 && sweep.is_finite() {
            Stage::RideTo(stage)
        } else {
            Stage::StopAt(stage)
        };
        self.span = d;
    }

    /// A fold shutting over what it held, which its clip folds away (`El::fold_glide`).
    #[doc(hidden)]
    pub fn shutting_fold(&self) -> bool { matches!(self.motion, Motion::Fold { .. }) && self.h > self.target + 0.01 }

    /// Whether a glide last retargeted shut: landed, it still lifts and clips what it folded
    /// away until that has gone.
    #[doc(hidden)]
    pub fn shut(&self) -> bool { matches!(self.motion, Motion::Fold { shut: true, .. }) }

    /// What a shut fold held has left: let go of its lift and of the shut flag that kept it.
    #[doc(hidden)]
    pub fn forget_folded(&mut self) {
        self.lift = Lift::None;
        self.lift_cap = None;
        if let Motion::Fold { shut, .. } = &mut self.motion {
            *shut = false;
        }
    }

    /// The fold's own spring, when this row is a fold.
    #[doc(hidden)]
    pub fn glide(&self) -> Option<Spring> {
        match self.motion {
            Motion::Fold { spring, .. } => Some(spring),
            Motion::Spring => None,
        }
    }

    /// The fold's own edge depth, when it sets one.
    #[doc(hidden)]
    pub fn feather(&self) -> Option<f32> {
        match self.motion {
            Motion::Fold { feather, .. } => feather,
            Motion::Spring => None,
        }
    }

    /// Whether the glide has stopped `Stage::StopAt` short of its target, still to land whole.
    #[doc(hidden)]
    pub fn staged(&self) -> bool {
        self.stage.is_set()
    }

    /// Where the glide stops when it stops short of its target (`Stage::StopAt`).
    #[doc(hidden)]
    pub fn stop_at(&self) -> Option<f32> {
        match self.stage {
            Stage::Free => None,
            Stage::StopAt(at) | Stage::RideTo(at) => Some(at),
        }
    }

    /// Advance one fixed substep.
    pub fn step(&mut self, spring: Spring, edge: &StreamEdge, carrying_tail: bool) {
        self.step_by(SUBSTEP, spring, edge, carrying_tail, false);
    }

    /// [`Self::step`] for `dt` seconds, at most a `SUBSTEP`.
    #[doc(hidden)]
    pub fn step_by(&mut self, dt: f32, spring: Spring, edge: &StreamEdge, carrying_tail: bool, superseded: bool) {
        if !dt.is_finite()
            || dt <= 0.0
            || (self.is_fully_idle() && (edge.shrink >= 0.0 || edge.shrink.is_nan()))
        {
            return;
        }
        if !self.target.is_finite() {
            self.target = if self.h.is_finite() { self.h } else { 0.0 };
        }
        if !self.h.is_finite() || !self.h_exact.is_finite() {
            self.set_exact_h(f64::from(self.target));
        }
        if !self.v.is_finite() {
            self.v = 0.0;
        }
        if !self.age.is_finite() || self.age < 0.0 {
            self.age = 0.0;
        }
        let prev_h = self.h;
        self.set_superseded(superseded);
        let snap = spring == Spring::NONE && edge.mask_max == 0.0 && !self.streaming;
        let base_dur = if self.duration.is_finite() { spring.duration.max(self.duration) } else { spring.duration };
        let dur_mul = if edge.duration.is_finite() { edge.duration.max(0.05) } else { 1.0 };
        let spring = with_safe_duration(spring, base_dur * dur_mul);
        let aim = self.stage.aim(self.target);
        let (h64, aim64, target64) = (self.exact_h(), f64::from(aim), f64::from(self.target));
        let rem64 = aim64 - h64;
        let rem = rem64 as f32;
        // `RideTo` lifts visible contents at slope `b`, so landing at `rem` steps their screen `y`
        // by `(1 + b) × rem`: scale the landing threshold by `1 + |b|` so the final frame never
        // lurches visible rows on screen when `restore` hands `lift` off to the pinned scroll.
        // When `aim == target` (the entire glide fits on screen), wait until `SETTLE` rather than
        // snapping the final 0.5–1.0 pt early.
        let stage_eps = match (self.stage, self.lift) {
            (Stage::RideTo(_), Lift::Easing { b, .. }) => {
                let base = if (self.target - aim).abs() <= 1e-4 { SETTLE } else { 0.5 };
                (base / (1.0 + b.abs())).max(1.0 / 128.0)
            }
            // The final fraction up to the lower clip edge still shows. Only the
            // distance beyond that edge is safe to land in one step.
            (Stage::StopAt(_), _) => SETTLE,
            _ => if (self.target - aim).abs() <= 1e-4 { SETTLE } else { 1.0 },
        };
        if self.stage.is_set() && rem.abs() < stage_eps {
            self.land_stage(target64);
        } else if !self.stage.is_set() && self.at_rest(rem) {
            self.set_exact_h(target64);
            (self.v, self.a) = (0.0, 0.0);
            if snap { self.mask = 0.0; }
            // Time still passes while a paced row rests, so a word after a pause can tell the
            // pause from a steady stream's next word and cool the arrival-rate filter.
            self.decay_rest_step(dt);
        } else if matches!(self.pace, Pace::Climbing { .. }) && rem > 0.0 {
            self.rest_age = 0.0;
            self.climb(dt, edge, superseded);
        } else if matches!(self.pace, Pace::Climbing { .. })
            && rem <= 0.0
            && !(!self.streaming && matches!(self.motion, Motion::Fold { .. }))
        {
            self.brake_rewrap(dt, spring, h64, target64);
        } else if (!self.streaming || self.stage.is_set())
            && let Motion::Fold { spring: own, .. } = self.motion
        {
            if !self.streaming && self.paced() && rem <= 0.0 {
                self.reset_pace();
            }
            // A fold: its own spring for its own time, however far, from the velocity it has.
            // Opening from rest at a pinned end (`Stage::RideTo`) bounds opening acceleration to
            // `WHOLE_REACH` so long glides into spare room never lurch. Sample displacement from
            // `aim` and integrate in `f64` so large coordinates never stall short of `SETTLE`.
            let own = if matches!(self.stage, Stage::RideTo(_)) {
                with_safe_duration(own, own.duration.max(GROWTH.duration * (self.span / WHOLE_REACH).sqrt()))
            } else {
                own
            };
            let (o, v) = own.sample((-rem64) as f32, self.v, 0.0, dt);
            let next64 = aim64 + f64::from(o);
            let landed = (rem64 >= 0.0 && next64 >= aim64) || (rem64 <= 0.0 && next64 <= aim64);
            self.rest_age = 0.0;
            self.set_exact_h(if landed { aim64 } else { next64 });
            self.v = if landed { 0.0 } else { v };
            self.age += dt;
        } else if snap {
            // `Spring::NONE` + unfeathered edge lands in one step instead of ramping from `caps::START`.
            self.set_exact_h(target64);
            (self.v, self.mask, self.rest_age) = (0.0, 0.0, 0.0);
            self.age += dt;
        } else if self.whole {
            // Content that arrived complete has nothing to read as it opens: one critically
            // damped glide on the spring, however far, which a pinned viewport follows.
            self.rest_age = 0.0;
            let spring = with_safe_duration(spring, spring.duration * (self.span / WHOLE_REACH).sqrt().max(1.0));
            let rem_t = target64 - h64;
            let (o, v) = spring.sample((-rem_t) as f32, self.v, 0.0, dt);
            let next64 = target64 + f64::from(o);
            let landed = (rem_t >= 0.0 && next64 >= target64) || (rem_t <= 0.0 && next64 <= target64);
            self.set_exact_h(if landed { target64 } else { next64 });
            self.v = if landed { 0.0 } else { v };
            self.age += dt;
        } else {
            let rem_t = target64 - h64;
            let (o, _v) = spring.sample((-rem_t) as f32, self.v, 0.0, dt);
            let mut cap = if rem.abs() > caps::LONG_DISTANCE { caps::MAX_LONG } else { caps::MAX };
            if carrying_tail {
                cap = cap.min(caps::CARRYING_TAIL);
            }
            cap = cap.min(caps::START * (caps::RAMP_PER_S * self.age).exp());
            if self.streaming && rem > 0.0 && rem < caps::NEAR {
                // Desktop's near-target slowdown, with its 0.65 px floor tapering over the last
                // 4 points so the row settles instead of stopping dead.
                let catch_up = if edge.catch_up.is_finite() { edge.catch_up.max(0.0) } else { 1.0 };
                cap = cap.min((0.085 * rem + 0.65 * (rem / 4.0).min(1.0)) * 60.0 * catch_up);
            }
            // A cap that drops (near the target, carrying the tail) brakes at most MAX_DECEL, and
            // never faster than lets the row still stop exactly at its target.
            let braking = (2.0 * caps::MAX_DECEL * rem.abs()).sqrt();
            cap = cap.max((self.v.abs() - caps::MAX_DECEL * dt).min(braking));
            // The last points ease out exponentially, so a lagging row never arrives at speed.
            cap = cap.min(caps::APPROACH * rem.abs() + caps::APPROACH_MIN);
            let mut d = target64 + f64::from(o) - h64;
            let lim = f64::from(cap.max(0.0) * dt);
            let lim = if lim.is_finite() && lim >= 0.0 { lim } else { 0.0 };
            d = d.clamp(-lim, lim);
            // A growth bent toward a nearer target lands there instead of overshooting.
            let landed = (rem_t >= 0.0 && d >= rem_t) || (rem_t <= 0.0 && d <= rem_t);
            if landed {
                d = rem_t;
            }
            self.rest_age = 0.0;
            self.set_exact_h(h64 + d);
            self.v = if landed { 0.0 } else { (d / f64::from(dt)) as f32 };
            self.age += dt;
        }
        // Feather: aims for min(max, max(floor, 1.5 × left to grow)); grows ≤ MASK_GROW/s.
        let left = (self.target - self.h).max(0.0);
        let aim = if self.streaming || self.paced() {
            // Continuous zero-tail feather: covers incoming wraps smoothly and reaches 0.00 pt
            // on the exact frame h lands (so card bottom borders hit 100% alpha immediately).
            if left > 1.0 / 32.0 { edge.mask_max.min(2.0 * left) } else { 0.0 }
        } else if left > 0.25 {
            edge.mask_max.min(edge.floor.max(1.5 * left))
        } else {
            0.0
        };
        if (!self.streaming || self.stage.is_set())
            && let Motion::Fold { feather, .. } = self.motion
        {
            // A fold's edge feathers both ways, opening and shutting: it softens as the spring
            // picks up (at most FOLD_FEATHER_GROW/s), holds through a reversal, and goes crisp
            // as the glide lands. A live-tail row entering or adding a line (`linear_edge`)
            // takes its deeper (2.5 × left) feather at once, so short rows and single lines
            // visibly dissolve in. Contents riding the bottom edge (`hide_above`) aren't cut by
            // it: nothing to soften. Riding is the state that says so, not a slope that happens
            // to land on -1.0.
            let left = (self.target - self.h).abs();
            let riding = matches!(self.lift, Lift::Riding { .. });
            let depth = if self.linear_edge { 2.5 * left } else { 1.5 * left };
            let aim = if left > 0.25 && !riding { feather.unwrap_or(edge.mask_max).min(depth) } else { 0.0 };
            self.mask = if aim <= self.mask || self.linear_edge { aim } else { (self.mask + FOLD_FEATHER_GROW * dt).min(aim) };
        } else if aim > self.mask {
            if self.streaming || self.paced() {
                // Monotonic-alpha law: growing the bottom feather by at most dh = (h - prev_h)
                // guarantees (h - mask) never moves upward, so already-visible text never flashes
                // or dims when a new line wraps below it.
                let dh = (self.h - prev_h).max(0.0);
                self.mask = (self.mask + dh.min(caps::MASK_GROW * dt)).min(aim);
            } else {
                self.mask = if self.linear_edge { aim } else { (self.mask + caps::MASK_GROW * dt).min(aim) };
            }
        } else {
            let shrink = if self.streaming && left > 0.5 { edge.shrink * 0.4 } else { edge.shrink };
            self.mask = (self.mask - shrink * dt).max(aim);
        }
        if !matches!(self.pace, Pace::Climbing { .. })
            && (self.raw_rate.to_bits() | self.rate.to_bits()) != 0
        {
            self.raw_rate *= (-dt / pace::TAU_RATE).exp();
            self.rate += (self.raw_rate - self.rate) * (1.0 - (-dt / pace::TAU_SMOOTH).exp());
        }
        if !self.moving() {
            self.finish_at_rest(target64);
        }
    }
}

#[cfg(test)]
mod cadence_tests;
#[cfg(test)]
mod handoff_tests;
#[cfg(test)]
mod nested_tests;
#[cfg(test)]
mod snap_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod walk;
