//! Analytic motion tracks for Phase 1 retained 2D layers: velocity-preserving spring translation,
//! isolated group opacity, and scroll momentum strictly clamped to [`PopulatedRange`] with
//! epoch-fenced commit reconciliation (no double-applied scroll deltas).

use rune_motion::{Decay, Spring, Vec2};

use super::geom::{ClampedEdges, PopulatedRange};
use super::patch::{ScrollCommitCorrection, ScrollCommitMode, ScrollReport};
use super::types::{RetainedLayerId, ScrollConfig, sanitize_opacity, sanitize_vec2};

/// Position settle threshold for 2D translation tracks (logical points).
const POS_EPS: f32 = 0.05;

/// Scalar settle threshold for isolated group opacity tracks.
const OPACITY_EPS: f32 = 0.001;

/// Velocity settle threshold for exponential scroll decay (logical points / second).
const SCROLL_VEL_EPS: f64 = 1.0;

/// Maximum lifetime of any single scroll decay segment (seconds).
const MAX_DECAY_SECS: f64 = 120.0;

#[inline]
fn decay_rate(decay: Decay) -> f64 {
    if decay.rate.is_finite() {
        f64::from(decay.rate.max(1e-3))
    } else {
        f64::from(Decay::IOS_NORMAL.rate)
    }
}

/// Closed-form single-lane spring track supporting velocity-preserving mid-motion retargeting.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ScalarTrack {
    AtRest {
        value: f32,
    },
    Spring {
        spring: Spring,
        start_s: f64,
        end_s: f64,
        x0: f32,
        v0: f32,
        target: f32,
    },
}

impl ScalarTrack {
    #[inline]
    pub(crate) fn at_rest(value: f32) -> Self {
        Self::AtRest {
            value: if value.is_finite() { value } else { 0.0 },
        }
    }

    #[inline]
    pub(crate) fn target(&self) -> f32 {
        match *self {
            Self::AtRest { value } => value,
            Self::Spring { target, .. } => target,
        }
    }

    /// Evaluates `(position, velocity, still_moving)` at monotonic timestamp `now_s`.
    pub(crate) fn sample(&self, now_s: f64) -> (f32, f32, bool) {
        match *self {
            Self::AtRest { value } => (value, 0.0, false),
            Self::Spring {
                spring,
                start_s,
                end_s,
                x0,
                v0,
                target,
            } => {
                if !now_s.is_finite() || now_s >= end_s {
                    return (target, 0.0, false);
                }
                let dt = (now_s - start_s).max(0.0) as f32;
                let (x, v) = spring.sample(x0, v0, target, dt);
                if x.is_finite() && v.is_finite() {
                    (x, v, true)
                } else {
                    (target, 0.0, false)
                }
            }
        }
    }

    /// Evaluates and collapses finished segments to `AtRest` so settled tracks carry zero work.
    pub(crate) fn sample_and_settle(&mut self, now_s: f64) -> (f32, f32, bool) {
        let (x, v, moving) = self.sample(now_s);
        if !moving {
            *self = Self::AtRest { value: x };
        }
        (x, v, moving)
    }

    #[inline]
    pub(crate) fn is_moving(&self, now_s: f64) -> bool {
        matches!(*self, Self::Spring { end_s, .. } if now_s.is_finite() && now_s < end_s)
    }

    /// Retargets to `new_target` from the exact `(x, v)` sampled at `now_s`.
    pub(crate) fn retarget(
        &mut self,
        now_s: f64,
        new_target: f32,
        spring: Option<Spring>,
        eps: f32,
    ) {
        let goal = if new_target.is_finite() {
            new_target
        } else {
            0.0
        };
        let Some(sp) = spring else {
            *self = Self::AtRest { value: goal };
            return;
        };
        if sp == Spring::NONE || !now_s.is_finite() {
            *self = Self::AtRest { value: goal };
            return;
        }
        let (x0, v0, _) = self.sample(now_s);
        if (x0 - goal).abs() <= eps && v0.abs() <= eps * 10.0 {
            *self = Self::AtRest { value: goal };
            return;
        }
        let dur = f64::from(sp.settling_duration_from(x0, v0, goal, eps));
        if !dur.is_finite() || dur <= 0.0 {
            *self = Self::AtRest { value: goal };
            return;
        }
        *self = Self::Spring {
            spring: sp,
            start_s: now_s,
            end_s: now_s + dur,
            x0,
            v0,
            target: goal,
        };
    }
}

/// 2D translation track composed of two independent closed-form [`ScalarTrack`] lanes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Vec2Track {
    x: ScalarTrack,
    y: ScalarTrack,
}

impl Vec2Track {
    #[inline]
    pub(crate) fn at_rest(value: Vec2) -> Self {
        let v = sanitize_vec2(value);
        Self {
            x: ScalarTrack::at_rest(v.x),
            y: ScalarTrack::at_rest(v.y),
        }
    }

    #[inline]
    pub(crate) fn target(&self) -> Vec2 {
        Vec2::new(self.x.target(), self.y.target())
    }

    #[inline]
    pub(crate) fn sample(&self, now_s: f64) -> (Vec2, Vec2, bool) {
        let (px, vx, mx) = self.x.sample(now_s);
        let (py, vy, my) = self.y.sample(now_s);
        (Vec2::new(px, py), Vec2::new(vx, vy), mx || my)
    }

    #[inline]
    pub(crate) fn sample_and_settle(&mut self, now_s: f64) -> (Vec2, Vec2, bool) {
        let (px, vx, mx) = self.x.sample_and_settle(now_s);
        let (py, vy, my) = self.y.sample_and_settle(now_s);
        (Vec2::new(px, py), Vec2::new(vx, vy), mx || my)
    }

    #[inline]
    pub(crate) fn is_moving(&self, now_s: f64) -> bool {
        self.x.is_moving(now_s) || self.y.is_moving(now_s)
    }

    pub(crate) fn retarget(&mut self, now_s: f64, target: Vec2, spring: Option<Spring>) {
        let goal = sanitize_vec2(target);
        self.x.retarget(now_s, goal.x, spring, POS_EPS);
        self.y.retarget(now_s, goal.y, spring, POS_EPS);
    }
}

/// Scalar opacity track clamped strictly to `[0.0, 1.0]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct OpacityTrack {
    inner: ScalarTrack,
}

impl OpacityTrack {
    #[inline]
    pub(crate) fn at_rest(opacity: f32) -> Self {
        Self {
            inner: ScalarTrack::at_rest(sanitize_opacity(opacity)),
        }
    }

    #[inline]
    pub(crate) fn target(&self) -> f32 {
        sanitize_opacity(self.inner.target())
    }

    #[inline]
    pub(crate) fn sample_and_settle(&mut self, now_s: f64) -> (f32, bool) {
        let (v, _, moving) = self.inner.sample_and_settle(now_s);
        (sanitize_opacity(v), moving)
    }

    #[inline]
    pub(crate) fn peek(&self, now_s: f64) -> f32 {
        let (v, _, _) = self.inner.sample(now_s);
        sanitize_opacity(v)
    }

    #[inline]
    pub(crate) fn is_moving(&self, now_s: f64) -> bool {
        self.inner.is_moving(now_s)
    }

    pub(crate) fn retarget(&mut self, now_s: f64, target: f32, spring: Option<Spring>) {
        self.inner
            .retarget(now_s, sanitize_opacity(target), spring, OPACITY_EPS);
    }
}

/// Exponential decay segment for a single scroll axis: `v(t) = v0 * exp(-k * t)`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum AxisMomentum {
    #[default]
    Rest,
    Coasting {
        start_s: f64,
        end_s: f64,
        origin: f64,
        v0: f64,
        k: f64,
    },
}

impl AxisMomentum {
    fn start(origin: f32, velocity: f32, decay: Decay, now_s: f64) -> Self {
        if !now_s.is_finite() || !velocity.is_finite() {
            return Self::Rest;
        }
        let v0 = f64::from(velocity);
        if v0.abs() <= SCROLL_VEL_EPS {
            return Self::Rest;
        }
        let k = decay_rate(decay);
        let dur = ((v0.abs() / SCROLL_VEL_EPS).ln() / k).clamp(0.0, MAX_DECAY_SECS);
        if !dur.is_finite() || dur <= 0.0 {
            return Self::Rest;
        }
        Self::Coasting {
            start_s: now_s,
            end_s: now_s + dur,
            origin: f64::from(origin),
            v0,
            k,
        }
    }

    fn sample(&self, now_s: f64, fallback_pos: f32) -> (f32, f32, bool) {
        match *self {
            Self::Rest => (fallback_pos, 0.0, false),
            Self::Coasting {
                start_s,
                end_s,
                origin,
                v0,
                k,
            } => {
                if !now_s.is_finite() {
                    return (fallback_pos, 0.0, false);
                }
                if now_s <= start_s {
                    return (origin as f32, v0 as f32, true);
                }
                let finished = now_s >= end_s;
                let dt = if finished {
                    end_s - start_s
                } else {
                    now_s - start_s
                };
                let factor = (-k * dt).exp();
                let pos = origin + (v0 / k) * (1.0 - factor);
                let vel = if finished { 0.0 } else { v0 * factor };
                if pos.is_finite() && vel.is_finite() {
                    (pos as f32, vel as f32, !finished)
                } else {
                    (fallback_pos, 0.0, false)
                }
            }
        }
    }

    fn shift_origin(&mut self, delta: f64) {
        if let Self::Coasting { origin, .. } = self {
            *origin += delta;
        }
    }

    #[inline]
    fn is_moving(&self, now_s: f64) -> bool {
        matches!(*self, Self::Coasting { end_s, .. } if now_s.is_finite() && now_s < end_s)
    }
}

/// Output of sampling a retained layer's [`ScrollTrack`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ScrollSample {
    pub(crate) offset: Vec2,
    pub(crate) velocity: Vec2,
    pub(crate) clamped_edges: ClampedEdges,
    pub(crate) still_moving: bool,
    pub(crate) moved: bool,
}

/// Result of reconciling an app [`ScrollCommitCorrection`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CommitCorrectionOutcome {
    pub(crate) accepted: bool,
    pub(crate) clamped_edges: ClampedEdges,
    pub(crate) emit_report: bool,
    pub(crate) velocity: Vec2,
}

/// Scroll offset, decay momentum, [`PopulatedRange`] clamp, epoch fence, and cumulative delta
/// tracking preventing double-application during commit reconciliation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ScrollTrack {
    offset: Vec2,
    populated: PopulatedRange,
    decay: Decay,
    momentum_x: AxisMomentum,
    momentum_y: AxisMomentum,
    presenter_delta_total: [f64; 2],
    scroll_epoch: u64,
    last_acked_seq: u64,
    report_seq: u64,
    last_clamped: ClampedEdges,
}

impl ScrollTrack {
    pub(crate) fn new(config: ScrollConfig, viewport: Vec2, scroll_epoch: u64) -> Self {
        let (offset, clamped) = config
            .populated
            .clamp_offset(config.initial_offset, viewport);
        Self {
            offset,
            populated: config.populated,
            decay: config.decay,
            momentum_x: AxisMomentum::Rest,
            momentum_y: AxisMomentum::Rest,
            presenter_delta_total: [0.0, 0.0],
            scroll_epoch,
            last_acked_seq: 0,
            report_seq: 0,
            last_clamped: clamped,
        }
    }

    #[inline]
    pub(crate) fn populated(&self) -> PopulatedRange {
        self.populated
    }

    #[inline]
    pub(crate) fn decay(&self) -> Decay {
        self.decay
    }

    #[inline]
    pub(crate) fn set_decay(&mut self, decay: Decay) {
        self.decay = decay;
    }

    #[inline]
    pub(crate) fn offset(&self) -> Vec2 {
        self.offset
    }

    #[inline]
    pub(crate) fn peek_offset(&self, now_s: f64, viewport: Vec2) -> Vec2 {
        let (rx, _, _) = self.momentum_x.sample(now_s, self.offset.x);
        let (ry, _, _) = self.momentum_y.sample(now_s, self.offset.y);
        self.populated.clamp_offset(Vec2::new(rx, ry), viewport).0
    }

    #[inline]
    pub(crate) fn is_moving(&self, now_s: f64) -> bool {
        self.momentum_x.is_moving(now_s) || self.momentum_y.is_moving(now_s)
    }

    /// Updates the contiguous populated range, re-clamps `offset`, and adjusts
    /// `presenter_delta_total` by `clamped - old` so later reconciliations stay exact.
    ///
    /// Returns `(offset_changed, clamped_edges)`.
    pub(crate) fn set_populated(
        &mut self,
        populated: PopulatedRange,
        viewport: Vec2,
    ) -> (bool, ClampedEdges) {
        self.populated = populated;
        let old = self.offset;
        let (clamped, edges) = self.populated.clamp_offset(old, viewport);
        let dx = f64::from(clamped.x) - f64::from(old.x);
        let dy = f64::from(clamped.y) - f64::from(old.y);
        self.offset = clamped;
        self.presenter_delta_total[0] += dx;
        self.presenter_delta_total[1] += dy;
        self.last_clamped = edges;
        if edges.left() || edges.right() {
            self.momentum_x = AxisMomentum::Rest;
        }
        if edges.top() || edges.bottom() {
            self.momentum_y = AxisMomentum::Rest;
        }
        (dx.abs() > 0.0 || dy.abs() > 0.0, edges)
    }

    /// Applies an interactive scroll delta strictly clamped to [`PopulatedRange`].
    ///
    /// Returns `(moved, clamped_edges)` where `moved` includes any momentum advancement sampled up
    /// to `now_s` before applying `delta` so cumulative `ScrollReport` delivery never misses motion.
    pub(crate) fn apply_delta(
        &mut self,
        delta: Vec2,
        now_s: f64,
        viewport: Vec2,
    ) -> (bool, ClampedEdges) {
        let pre = self.sample(now_s, viewport);
        let d = sanitize_vec2(delta);
        if d.x != 0.0 {
            self.momentum_x = AxisMomentum::Rest;
        }
        if d.y != 0.0 {
            self.momentum_y = AxisMomentum::Rest;
        }
        let old = self.offset;
        let raw = Vec2::new(old.x + d.x, old.y + d.y);
        let (clamped, edges) = self.populated.clamp_offset(raw, viewport);
        let actual_dx = f64::from(clamped.x) - f64::from(old.x);
        let actual_dy = f64::from(clamped.y) - f64::from(old.y);
        self.offset = clamped;
        self.presenter_delta_total[0] += actual_dx;
        self.presenter_delta_total[1] += actual_dy;
        self.last_clamped = edges;
        (
            pre.moved || actual_dx.abs() > 0.0 || actual_dy.abs() > 0.0,
            pre.clamped_edges.union(edges),
        )
    }

    /// Starts exponential scroll momentum from the current clamped offset.
    ///
    /// Velocity pushing past an already-reached populated boundary is immediately zeroed so
    /// the presenter never schedules useless wakeups pinned against an edge.
    /// Returns pre-sample movement, clamped edges, and post-clamp impulse velocity.
    pub(crate) fn start_momentum(
        &mut self,
        velocity: Vec2,
        decay: Option<Decay>,
        now_s: f64,
        viewport: Vec2,
    ) -> (bool, ClampedEdges, Vec2) {
        let pre = self.sample(now_s, viewport);
        if let Some(d) = decay {
            self.decay = d;
        }
        let v = sanitize_vec2(velocity);
        let (min, max) = self.populated.offset_bounds(viewport);
        let mut edges = ClampedEdges::NONE;

        let vx = if (v.x < 0.0 && self.offset.x <= min.x) || (v.x > 0.0 && self.offset.x >= max.x) {
            edges = edges.union(if v.x < 0.0 {
                ClampedEdges::LEFT
            } else {
                ClampedEdges::RIGHT
            });
            0.0
        } else {
            v.x
        };
        let vy = if (v.y < 0.0 && self.offset.y <= min.y) || (v.y > 0.0 && self.offset.y >= max.y) {
            edges = edges.union(if v.y < 0.0 {
                ClampedEdges::TOP
            } else {
                ClampedEdges::BOTTOM
            });
            0.0
        } else {
            v.y
        };

        self.momentum_x = AxisMomentum::start(self.offset.x, vx, self.decay, now_s);
        self.momentum_y = AxisMomentum::start(self.offset.y, vy, self.decay, now_s);
        self.last_clamped = edges;
        (pre.moved, pre.clamped_edges.union(edges), Vec2::new(vx, vy))
    }

    /// Cancels active momentum on both axes after sampling up to `now_s`, returning the final
    /// sampled delta so callers report any final movement to the app thread.
    pub(crate) fn stop_momentum(&mut self, now_s: f64, viewport: Vec2) -> ScrollSample {
        let mut sample = self.sample(now_s, viewport);
        self.momentum_x = AxisMomentum::Rest;
        self.momentum_y = AxisMomentum::Rest;
        sample.velocity = Vec2::ZERO;
        sample.still_moving = false;
        sample
    }

    /// Samples momentum at `now_s`, clamps strictly inside [`PopulatedRange`], records only
    /// post-clamp presenter delta, and stops any axis that hit its populated edge.
    pub(crate) fn sample(&mut self, now_s: f64, viewport: Vec2) -> ScrollSample {
        let old = self.offset;
        let (raw_x, mut vx, mut mx) = self.momentum_x.sample(now_s, old.x);
        let (raw_y, mut vy, mut my) = self.momentum_y.sample(now_s, old.y);
        let (clamped, edges) = self
            .populated
            .clamp_offset(Vec2::new(raw_x, raw_y), viewport);

        if edges.left() || edges.right() || !mx {
            self.momentum_x = AxisMomentum::Rest;
            vx = 0.0;
            mx = false;
        }
        if edges.top() || edges.bottom() || !my {
            self.momentum_y = AxisMomentum::Rest;
            vy = 0.0;
            my = false;
        }

        let actual_dx = f64::from(clamped.x) - f64::from(old.x);
        let actual_dy = f64::from(clamped.y) - f64::from(old.y);
        self.offset = clamped;
        self.presenter_delta_total[0] += actual_dx;
        self.presenter_delta_total[1] += actual_dy;
        self.last_clamped = edges;

        ScrollSample {
            offset: clamped,
            velocity: Vec2::new(vx, vy),
            clamped_edges: edges,
            still_moving: mx || my,
            moved: actual_dx.abs() > 0.0 || actual_dy.abs() > 0.0,
        }
    }

    /// Reconciles an app-side scroll commit without double-applying presenter scroll deltas.
    ///
    /// Pre-snapshot or pre-jump acknowledgements with a stale `scroll_epoch`, or strictly older
    /// `acked_seq < last_acked_seq`, are rejected.
    pub(crate) fn apply_commit_correction(
        &mut self,
        correction: ScrollCommitCorrection,
        now_s: f64,
        viewport: Vec2,
        next_epoch: impl FnOnce() -> u64,
    ) -> CommitCorrectionOutcome {
        let committed = sanitize_vec2(correction.committed_offset);
        match correction.mode {
            ScrollCommitMode::Reconcile => {
                if correction.scroll_epoch != self.scroll_epoch
                    || correction.acked_seq < self.last_acked_seq
                {
                    return CommitCorrectionOutcome {
                        accepted: false,
                        clamped_edges: ClampedEdges::NONE,
                        emit_report: false,
                        velocity: Vec2::ZERO,
                    };
                }
                let pre = self.sample(now_s, viewport);
                self.last_acked_seq = correction.acked_seq;

                let ack_x = if correction.acked_presenter_delta[0].is_finite() {
                    correction.acked_presenter_delta[0]
                } else {
                    0.0
                };
                let ack_y = if correction.acked_presenter_delta[1].is_finite() {
                    correction.acked_presenter_delta[1]
                } else {
                    0.0
                };
                let in_flight_x = self.presenter_delta_total[0] - ack_x;
                let in_flight_y = self.presenter_delta_total[1] - ack_y;
                let target_x = f64::from(committed.x) + in_flight_x;
                let target_y = f64::from(committed.y) + in_flight_y;
                let target = Vec2::new(target_x as f32, target_y as f32);
                let old = self.offset;
                let (clamped, edges) = self.populated.clamp_offset(target, viewport);

                // Account for any portion of unacked presenter delta removed by clamping so the
                // next ScrollReport reconciles back to `clamped` exactly.
                self.presenter_delta_total[0] += f64::from(clamped.x) - target_x;
                self.presenter_delta_total[1] += f64::from(clamped.y) - target_y;

                let shift_x = f64::from(clamped.x) - f64::from(old.x);
                let shift_y = f64::from(clamped.y) - f64::from(old.y);
                self.offset = clamped;
                self.last_clamped = edges;

                if edges.left() || edges.right() {
                    self.momentum_x = AxisMomentum::Rest;
                } else {
                    self.momentum_x.shift_origin(shift_x);
                }
                if edges.top() || edges.bottom() {
                    self.momentum_y = AxisMomentum::Rest;
                } else {
                    self.momentum_y.shift_origin(shift_y);
                }
                let reported_edges = pre.clamped_edges.union(edges);
                let vel = Vec2::new(
                    if edges.left() || edges.right() {
                        0.0
                    } else {
                        pre.velocity.x
                    },
                    if edges.top() || edges.bottom() {
                        0.0
                    } else {
                        pre.velocity.y
                    },
                );
                CommitCorrectionOutcome {
                    accepted: true,
                    clamped_edges: reported_edges,
                    emit_report: pre.moved || reported_edges.is_any(),
                    velocity: vel,
                }
            }
            ScrollCommitMode::AuthoritativeJump => {
                if correction.scroll_epoch != 0 && correction.scroll_epoch < self.scroll_epoch {
                    return CommitCorrectionOutcome {
                        accepted: false,
                        clamped_edges: ClampedEdges::NONE,
                        emit_report: false,
                        velocity: Vec2::ZERO,
                    };
                }
                self.momentum_x = AxisMomentum::Rest;
                self.momentum_y = AxisMomentum::Rest;
                let (clamped, edges) = self.populated.clamp_offset(committed, viewport);
                self.offset = clamped;
                self.presenter_delta_total = [0.0, 0.0];
                self.scroll_epoch = next_epoch();
                self.last_acked_seq = self.report_seq;
                self.last_clamped = edges;
                CommitCorrectionOutcome {
                    accepted: true,
                    clamped_edges: edges,
                    emit_report: true,
                    velocity: Vec2::ZERO,
                }
            }
        }
    }

    /// Emits a monotonic epoch-tagged [`ScrollReport`] for app-side reconciliation.
    pub(crate) fn make_report(&mut self, layer: RetainedLayerId, velocity: Vec2) -> ScrollReport {
        self.report_seq = self.report_seq.wrapping_add(1);
        ScrollReport {
            layer,
            scroll_epoch: self.scroll_epoch,
            seq: self.report_seq,
            presented_offset: self.offset,
            cumulative_presenter_delta: self.presenter_delta_total,
            velocity,
            clamped_edges: self.last_clamped,
        }
    }
}
