//! `Tx::fling`: releases a keyed scroll viewport into per-viewport, touch-parity decaying
//! momentum on one or both axes (`ScrollState::coast_elastic`), with elastic overscroll/rebound,
//! `OverscrollBehavior::None` flush clamping, CSS Scroll Snap target landing, and mouse-press
//! interruption.
use super::*;

/// Maximum pointer/content velocity magnitude (logical pt/s) accepted by `Tx::fling`, matching
/// touchscreen fling clamping (`scroll/touch.rs`).
const MAX_FLING_VEL: f32 = 8000.0;

/// Normalizes a single pointer/content fling velocity component: non-finite values become `0.0`,
/// and finite values clamp to `±MAX_FLING_VEL`.
#[inline]
pub(in crate::runtime) fn sanitize_fling_velocity(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(-MAX_FLING_VEL, MAX_FLING_VEL)
    } else {
        0.0
    }
}

/// Resolved deceleration mode for one `Tx::fling` / `Tx::fling_with` request.
#[derive(Clone, Copy)]
enum FlingCurve {
    Touch,
    Constant(f32),
    StopOnly,
}

/// Braking law for one axis of an elastic `Tx::fling` / `Tx::fling_with` coast.
#[derive(Clone, Copy)]
pub(in crate::runtime) enum CoastBrake {
    Touch,
    Linear { decel: f32, shared_t_stop: Option<f64> },
}

impl CoastBrake {
    #[inline]
    pub(in crate::runtime) fn from_decel(decel: f32, shared_t_stop: Option<f64>) -> Self {
        if decel.is_finite() && decel > 0.0 {
            Self::Linear { decel, shared_t_stop }
        } else {
            Self::Touch
        }
    }
}

/// Shared remaining stop time (seconds) for a 2D `scroll_xy` linear-deceleration coast when both
/// axes are actively moving in-bounds, so both axes step with the identical velocity decay ratio
/// and reach `v == 0.0` on the exact same frame despite `f32` rounding.
#[inline]
pub(in crate::runtime) fn shared_linear_t_stop(
    st: &ScrollState,
    axes: crate::el::ScrollAxes,
) -> Option<f64> {
    if !(axes.x() && axes.y() && st.coast_elastic[0] && st.coast_elastic[1]) {
        return None;
    }
    let (dx, dy) = (st.coast_decel[0], st.coast_decel[1]);
    let (vx, vy) = (st.x.coast(), st.coast());
    if dx.is_finite()
        && dx > 0.0
        && dy.is_finite()
        && dy > 0.0
        && vx.is_finite()
        && vx != 0.0
        && vy.is_finite()
        && vy != 0.0
        && st.x.offset >= 0.0
        && st.x.offset <= st.x.max
        && st.offset >= 0.0
        && st.offset <= st.max
    {
        let tx = f64::from(vx).abs() / f64::from(dx);
        let ty = f64::from(vy).abs() / f64::from(dy);
        Some(tx.max(ty))
    } else {
        None
    }
}

/// Maximum number of analytic boundary-crossing sub-steps executed within one frame so a tiny
/// scrollable range (`max`) can cross out of overscroll and bounce off the opposite wall once
/// without ever looping indefinitely.
const MAX_BOUNDARY_SPLITS: u8 = 2;

#[inline]
fn is_coast_stopped(v: f32, stop_vel: f32) -> bool {
    if stop_vel > scroll_touch::DEFAULT_END_COAST_VEL {
        v.abs() < stop_vel
    } else {
        v.abs() <= stop_vel
    }
}

#[inline]
fn linear_t_stop(v64: f64, decel: f32, shared_t_stop: Option<f64>) -> f64 {
    let t = shared_t_stop.unwrap_or_else(|| {
        let d = f64::from(decel);
        if d.is_finite() && d > 0.0 { v64.abs() / d } else { 0.0 }
    });
    if t.is_finite() && t > 0.0 { t } else { 0.0 }
}

#[inline]
fn step_coast_unbounded(pos: f64, v: f32, dt64: f64, brake: CoastBrake) -> (f64, f32) {
    match brake {
        CoastBrake::Linear { decel, shared_t_stop } => {
            if v == 0.0 {
                return (pos, 0.0);
            }
            let v64 = f64::from(v);
            let t_stop = linear_t_stop(v64, decel, shared_t_stop);
            if t_stop <= 0.0 {
                (pos, 0.0)
            } else if dt64 >= t_stop {
                (pos + 0.5 * v64 * t_stop, 0.0)
            } else {
                let rem = ((t_stop - dt64) / t_stop).max(0.0);
                let delta = 0.5 * v64 * (1.0 + rem) * dt64;
                let nv = (v64 * rem) as f32;
                let nv = if nv.signum() == v.signum() && nv != 0.0 { nv } else { 0.0 };
                (pos + delta, nv)
            }
        }
        CoastBrake::Touch => {
            let decay = (-SCROLL_DECAY * dt64 as f32).exp();
            let next = pos + f64::from(v * (1.0 - decay) / SCROLL_DECAY);
            (next, v * decay)
        }
    }
}

#[inline]
fn wall_impact(pos: f64, target: f64, v: f32, dt64: f64, brake: CoastBrake) -> (f64, f32) {
    let dist = target - pos;
    let v64 = f64::from(v);
    if dist == 0.0 || v64 == 0.0 || dt64 <= 0.0 {
        return (0.0, v);
    }
    match brake {
        CoastBrake::Touch => {
            let decay_rate = f64::from(SCROLL_DECAY);
            let ratio = (1.0 - (decay_rate * dist) / v64).clamp(1e-12, 1.0);
            let t_hit = (-ratio.ln() / decay_rate).clamp(0.0, dt64);
            (t_hit, (v64 * ratio) as f32)
        }
        CoastBrake::Linear { decel, shared_t_stop } => {
            let t_stop = linear_t_stop(v64, decel, shared_t_stop);
            if t_stop <= 0.0 {
                return (0.0, 0.0);
            }
            let q = (2.0 * dist) / (v64 * t_stop);
            let root = (1.0 - q).max(0.0).sqrt();
            let (u, t_hit) = if q >= 1.0 {
                (1.0, t_stop.clamp(0.0, dt64))
            } else {
                let denom = 1.0 + root;
                ((q / denom).clamp(0.0, 1.0), ((2.0 * dist) / (v64 * denom)).clamp(0.0, dt64))
            };
            (t_hit, (v64 * (1.0 - u)) as f32)
        }
    }
}

/// Steps one axis of an elastic `Tx::fling` / `Tx::fling_with` or touch coast by `dt` seconds
/// with analytic sub-frame boundary splitting at `0.0` and `max`, using either constant linear
/// deceleration (`CoastBrake::Linear`, exact finite-time rest at `v == 0.0`) or touch-parity
/// exponential decay (`SCROLL_DECAY` with `stop_vel` cutoff), plus `scroll_touch::rebound` edge
/// return.
///
/// Returns `(next_v, moving, source, moved)`.
pub(in crate::runtime) fn step_elastic_coast_with_stop(
    offset: &mut f64,
    v0: f32,
    max: f64,
    dt: f32,
    allow_rubber: bool,
    instant: bool,
    brake: CoastBrake,
    stop_vel: f32,
) -> (f32, bool, crate::ScrollSource, bool) {
    let max = super::snap::clamp_max(max);
    if !offset.is_finite() {
        *offset = scroll_offset::clamp_axis_offset(*offset, max);
    }
    let before = *offset;
    let start_edge = before.clamp(0.0, max);
    let mut v = if v0.is_finite() { v0 } else { 0.0 };
    let dt64 = if dt.is_finite() { f64::from(dt).max(0.0) } else { 0.0 };
    let stop_vel = if stop_vel.is_finite() && stop_vel > 0.0 {
        stop_vel
    } else {
        scroll_touch::DEFAULT_END_COAST_VEL
    };
    let linear = matches!(brake, CoastBrake::Linear { .. });
    let source = if instant {
        *offset = start_edge;
        v = 0.0;
        if (*offset - before).abs() > 1e-6 {
            crate::ScrollSource::EdgeReturn
        } else {
            crate::ScrollSource::None
        }
    } else if !allow_rubber && before != start_edge {
        *offset = start_edge;
        v = 0.0;
        if dt64 > 0.0 || (*offset - before).abs() > 1e-6 {
            crate::ScrollSource::EdgeReturn
        } else {
            crate::ScrollSource::None
        }
    } else if dt64 == 0.0 {
        if before != start_edge {
            if (before - start_edge).abs() < 0.1 && v.abs() < 1.0 {
                *offset = start_edge;
                v = 0.0;
            }
            if (*offset - before).abs() > 1e-6 {
                crate::ScrollSource::EdgeReturn
            } else {
                crate::ScrollSource::None
            }
        } else {
            let outward = (before == 0.0 && v < 0.0) || (before == max && v > 0.0);
            let halt = if outward {
                !allow_rubber || v.abs() < 1.0
            } else {
                !linear && is_coast_stopped(v, stop_vel)
            };
            if halt {
                v = 0.0;
            }
            crate::ScrollSource::None
        }
    } else {
        let mut pos = before;
        let mut rem = dt64;
        let mut active_brake = brake;
        let mut saw_momentum = false;
        let mut saw_edge_return = false;
        let mut splits = 0u8;
        while rem > 0.0 && splits < MAX_BOUNDARY_SPLITS {
            splits += 1;
            let seg_start = pos;
            let edge = pos.clamp(0.0, max);
            if pos != edge {
                let prev_disp = pos - edge;
                let omega = scroll_touch::TOUCH_REBOUND_OMEGA;
                let b = f64::from(v) + omega * prev_disp;
                let (next_pos, next_v) = scroll_touch::rebound(pos, v, edge, rem as f32);
                let next_disp = next_pos - edge;
                saw_edge_return = true;
                if max > 0.0 && prev_disp * next_disp <= 0.0 && prev_disp * b < 0.0 {
                    let t_cross = (-prev_disp / b).clamp(0.0, rem);
                    pos = edge;
                    v = (b * (-omega * t_cross).exp()) as f32;
                    rem = (rem - t_cross).max(0.0);
                    if let CoastBrake::Linear { shared_t_stop, .. } = &mut active_brake {
                        *shared_t_stop = None;
                    }
                    if rem == 0.0 && !linear && is_coast_stopped(v, stop_vel) {
                        v = 0.0;
                    }
                } else {
                    pos = next_pos;
                    v = next_v;
                    if (pos - edge).abs() < 0.1 && v.abs() < 1.0 {
                        pos = edge;
                        v = 0.0;
                    }
                    rem = 0.0;
                }
            } else {
                let (next, next_v) = step_coast_unbounded(pos, v, rem, active_brake);
                let hit = if v < 0.0 && next <= 0.0 {
                    Some(0.0)
                } else if v > 0.0 && next >= max {
                    Some(max)
                } else {
                    None
                };
                if let Some(target) = hit {
                    if !allow_rubber {
                        pos = target;
                        v = 0.0;
                        if (pos - seg_start).abs() > 1e-6 {
                            saw_momentum = true;
                        }
                    } else {
                        let (t_hit, v_hit) = wall_impact(pos, target, v, rem, active_brake);
                        if t_hit > 0.0 || pos != target {
                            saw_momentum = true;
                        }
                        let post_dt = (rem - t_hit).max(0.0) as f32;
                        if post_dt > 0.0 {
                            (pos, v) = scroll_touch::rebound(target, v_hit, target, post_dt);
                            if (pos - target).abs() < 0.1 && v.abs() < 1.0 {
                                pos = target;
                                v = 0.0;
                            }
                            saw_edge_return = true;
                        } else {
                            pos = target;
                            v = if v_hit.abs() < 1.0 { 0.0 } else { v_hit };
                        }
                    }
                } else {
                    pos = next;
                    v = next_v;
                    if !linear && is_coast_stopped(v, stop_vel) {
                        v = 0.0;
                    }
                    if (pos - seg_start).abs() > 1e-6 {
                        saw_momentum = true;
                    }
                }
                rem = 0.0;
            }
        }
        *offset = if pos.is_finite() { pos } else { scroll_offset::clamp_axis_offset(pos, max) };
        if !v.is_finite() { v = 0.0; }
        if saw_momentum && before == start_edge {
            crate::ScrollSource::Momentum
        } else if before != start_edge || saw_edge_return {
            crate::ScrollSource::EdgeReturn
        } else {
            crate::ScrollSource::None
        }
    };
    let moved = (*offset - before).abs() > 1e-6;
    let vel_active = if linear { v != 0.0 } else { v.abs() >= 1.0 };
    let moving = vel_active || *offset < 0.0 || *offset > max;
    (v, moving, source, moved)
}

/// Steps one axis of an elastic `Tx::fling` / `Tx::fling_with` coast
/// (`coast_elastic[axis] == true`) by `dt` seconds with `TOUCH_END_COAST_VEL` stop cutoff.
///
/// Returns `(next_v, moving, source, moved)`.
#[inline]
pub(in crate::runtime) fn step_elastic_coast(
    offset: &mut f64,
    v0: f32,
    max: f64,
    dt: f32,
    allow_rubber: bool,
    instant: bool,
    brake: CoastBrake,
) -> (f32, bool, crate::ScrollSource, bool) {
    step_elastic_coast_with_stop(
        offset,
        v0,
        max,
        dt,
        allow_rubber,
        instant,
        brake,
        scroll_touch::TOUCH_END_COAST_VEL,
    )
}

impl RuntimeCore {
    /// Applies queued `Tx::fling` / `Tx::fling_with` requests in call order, releasing each
    /// resolved viewport's scrolled axes into touch-parity exponential or constant-deceleration
    /// momentum (or immediate snap/clamp when `snaps`, `reduced_motion`, or `settled`).
    pub(in crate::runtime) fn apply_scroll_flings(
        &mut self,
        flings: Vec<(String, [f32; 2], crate::el::ScrollFling)>,
        snaps: bool,
    ) {
        let track_hand = self.tracks_hand_scroll_hover();
        let now = self.now_clock();
        for (key, velocity, options) in flings {
            let keep_reduced = options.keeps_under_reduced_motion();
            let instant = snaps || (self.reduced_motion && !keep_reduced) || self.settled;
            let curve = match options.constant_deceleration() {
                None => FlingCurve::Touch,
                Some(a) if a.is_finite() && a > 0.0 => FlingCurve::Constant(a),
                Some(_) => FlingCurve::StopOnly,
            };
            let vx = sanitize_fling_velocity(velocity[0]);
            let vy = sanitize_fling_velocity(velocity[1]);
            let (want_x, want_y) = if vx != 0.0 || vy != 0.0 {
                (vx != 0.0, vy != 0.0)
            } else {
                (true, true)
            };
            let Some(i) = self.scroll_viewport_on(&key, want_x, want_y) else {
                continue;
            };
            if self.tree.nodes[i].hidden() || self.subtree_exiting(i) {
                continue;
            }
            let id = self.tree.nodes[i].id;
            let axes = self.tree.nodes[i].scroll_axes;
            let stick = self.tree.nodes[i].scroll.is_some_and(|s| s.stick_bottom);
            let fresh_x = axes.x().then(|| self.scroll_overflow_x(i));
            let fresh_y = axes.y().then(|| self.scroll_overflow(i));
            if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                if let Some(ov) = fresh_x {
                    st.x.max = super::snap::clamp_max(ov);
                }
                if let Some(ov) = fresh_y {
                    st.max = super::snap::clamp_max(st.fold_overflow(ov, &self.motion.grows));
                }
            }
            if instant {
                let prev_settled = self.settled;
                self.settled |= snaps;
                for h in [true, false] {
                    if !axes.has(h) {
                        continue;
                    }
                    self.interrupt_scroll_coast(Some((id, h)));
                    if !h {
                        self.cancel_glide_reveal_for(id);
                    }
                    if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                        let axis = if h { 0 } else { 1 };
                        st.clear_fling_axis(axis);
                        if h {
                            let before = st.x.offset;
                            st.x.offset = st.x.offset.clamp(0.0, st.x.max);
                            st.x.motion = XMotion::Rest;
                            if (st.x.offset - before).abs() > 1e-6 {
                                st.note_source(crate::ScrollSource::EdgeReturn);
                            }
                        } else {
                            st.fold_slack();
                            let before = st.offset;
                            st.offset = st.offset.clamp(0.0, st.max);
                            st.land(stick);
                            if (st.offset - before).abs() > 1e-6 {
                                st.note_source(crate::ScrollSource::EdgeReturn);
                            }
                        }
                    }
                    self.snap_at_rest(id, h);
                }
                self.settled = prev_settled;
                continue;
            }
            let axis_decel = match curve {
                FlingCurve::Constant(a) => {
                    let (ox, oy) = self.scroll.scrolls.get(&id).map_or((0.0, 0.0), |st| {
                        let ox = if axes.x() { st.x.toward(f64::from(vx)) as f32 } else { 0.0 };
                        let oy = if axes.y() { -vy } else { 0.0 };
                        (ox, oy)
                    });
                    if ox != 0.0 && oy != 0.0 {
                        let speed = f64::from(ox).hypot(f64::from(oy));
                        let ax = (f64::from(a) * f64::from(ox).abs() / speed) as f32;
                        let ay = (f64::from(a) * f64::from(oy).abs() / speed) as f32;
                        [ax, ay]
                    } else {
                        [if ox != 0.0 { a } else { 0.0 }, if oy != 0.0 { a } else { 0.0 }]
                    }
                }
                FlingCurve::Touch | FlingCurve::StopOnly => [0.0, 0.0],
            };
            let mut any_started = false;
            for h in [true, false] {
                if !axes.has(h) {
                    continue;
                }
                let axis = if h { 0 } else { 1 };
                let decel = axis_decel[axis];
                let raw_v = if matches!(curve, FlingCurve::StopOnly) {
                    0.0
                } else if h {
                    vx
                } else {
                    vy
                };
                let Some(offset_vel) = self.scroll.scrolls.get(&id).map(|st| {
                    if h {
                        st.x.toward(f64::from(raw_v)) as f32
                    } else {
                        -raw_v
                    }
                }) else {
                    continue;
                };
                let allow_rubber = self.allows_rubber_band(id, h);
                let prior_overscroll = allow_rubber
                    .then(|| {
                        self.scroll.scrolls.get(&id).and_then(|st| {
                            let (off, max) =
                                if h { (st.x.offset, st.x.max) } else { (st.offset, st.max) };
                            (off < 0.0 || off > max).then_some(off)
                        })
                    })
                    .flatten();
                self.interrupt_scroll_coast(Some((id, h)));
                if let Some(ov) = prior_overscroll
                    && let Some(st) = self.scroll.scrolls.get_mut(&id)
                {
                    if h {
                        st.x.offset = ov;
                    } else {
                        st.offset = ov;
                    }
                }
                if !h {
                    self.cancel_glide_reveal_for(id);
                    if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                        st.fold_slack();
                    }
                }
                let Some((off, max)) = self.scroll.scrolls.get(&id).map(|st| {
                    if h {
                        (st.x.offset, st.x.max)
                    } else {
                        (st.offset, st.max)
                    }
                }) else {
                    continue;
                };
                let overscrolled = off < 0.0 || off > max;
                let at_wall = !allow_rubber
                    && ((off <= 0.0 && offset_vel < 0.0) || (off >= max && offset_vel > 0.0));
                if at_wall {
                    if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                        st.clear_fling_axis(axis);
                        if h {
                            st.x.offset = st.x.offset.clamp(0.0, st.x.max);
                            st.x.motion = XMotion::Rest;
                        } else {
                            st.offset = st.offset.clamp(0.0, st.max);
                            st.land(stick);
                        }
                    }
                    self.snap_at_rest(id, h);
                    continue;
                }
                let starts_coast = match curve {
                    FlingCurve::Touch => offset_vel.abs() >= scroll_touch::TOUCH_END_COAST_VEL,
                    FlingCurve::Constant(_) => offset_vel != 0.0 && decel > 0.0,
                    FlingCurve::StopOnly => false,
                };
                let snapped = match curve {
                    FlingCurve::Constant(_) if decel > 0.0 => {
                        self.start_snap_fling_with_decel(id, h, offset_vel, decel, keep_reduced)
                    }
                    _ => self.start_snap_fling_with_stop(
                        id,
                        h,
                        offset_vel,
                        scroll_touch::TOUCH_END_COAST_VEL,
                        keep_reduced,
                    ),
                };
                if snapped {
                    if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                        st.coast_elastic[axis] = false;
                        st.coast_decel[axis] = 0.0;
                        st.coast_keep_reduced[axis] = false;
                        let gliding = if h {
                            matches!(st.x.motion, XMotion::Glide { snap: true, .. })
                        } else {
                            matches!(st.mode, ScrollMode::Glide { to: GlideTo::Snap(_), .. })
                        };
                        st.fling_snap[axis] = gliding;
                    }
                    any_started |= starts_coast;
                    continue;
                }
                if starts_coast || overscrolled {
                    if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                        let v = if starts_coast { offset_vel } else { 0.0 };
                        if h {
                            st.x.motion = if v != 0.0 {
                                XMotion::Momentum(v)
                            } else {
                                XMotion::Rest
                            };
                        } else if v != 0.0 {
                            st.mode = st.mode.to_momentum(v);
                        } else {
                            st.halt();
                        }
                        st.coast_elastic[axis] = true;
                        st.coast_decel[axis] = if starts_coast { decel } else { 0.0 };
                        st.coast_keep_reduced[axis] = keep_reduced;
                        st.fling_snap[axis] = false;
                    }
                    any_started = true;
                } else if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                    st.clear_fling_axis(axis);
                    if h {
                        st.x.motion = XMotion::Rest;
                    } else {
                        st.land(stick);
                    }
                }
            }
            if any_started {
                if let Some(bridge) = self.paint.present.as_deref_mut()
                    && bridge
                        .pose_state()
                        .armed_or_pending()
                        .is_some_and(|armed| armed.root_node != id)
                {
                    bridge.clear_lazy_pose_arm();
                    let _ = bridge.invalidate_pose(
                        crate::present::PoseRejectReason::ScrollChainHandoff,
                        None,
                        rune_motion::Vec2::ZERO,
                    );
                }
                if track_hand {
                    self.note_hand_scroll_step(id, now);
                }
                self.scroll_cancels_press(id);
            }
        }
    }
}

#[cfg(test)]
#[path = "fling_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "fling_decel_tests.rs"]
mod decel_tests;
