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

/// Steps one axis of an elastic `Tx::fling` / `Tx::fling_with` coast
/// (`coast_elastic[axis] == true`) by `dt` seconds, using either constant linear deceleration
/// (`CoastBrake::Linear`, exact finite-time rest at `v == 0.0`) or touch-parity exponential decay
/// (`SCROLL_DECAY` with `TOUCH_END_COAST_VEL` stop cutoff), plus `scroll_touch::rebound` edge
/// return.
///
/// Returns `(next_v, moving, source, moved)`.
pub(in crate::runtime) fn step_elastic_coast(
    offset: &mut f64,
    v0: f32,
    max: f64,
    dt: f32,
    allow_rubber: bool,
    instant: bool,
    brake: CoastBrake,
) -> (f32, bool, crate::ScrollSource, bool) {
    let before = *offset;
    let edge = before.clamp(0.0, max);
    let mut v = if v0.is_finite() { v0 } else { 0.0 };
    let linear = matches!(brake, CoastBrake::Linear { .. });
    let source = if instant {
        *offset = edge;
        v = 0.0;
        if (*offset - before).abs() > 1e-6 {
            crate::ScrollSource::EdgeReturn
        } else {
            crate::ScrollSource::None
        }
    } else if before != edge {
        if allow_rubber {
            (*offset, v) = scroll_touch::rebound(before, v, edge, dt);
            if (*offset - edge).abs() < 0.1 && v.abs() < 1.0 {
                *offset = edge;
                v = 0.0;
            }
        } else {
            *offset = edge;
            v = 0.0;
        }
        if dt > 0.0 || (*offset - before).abs() > 1e-6 {
            crate::ScrollSource::EdgeReturn
        } else {
            crate::ScrollSource::None
        }
    } else {
        let (next, next_v) = match brake {
            CoastBrake::Linear { decel, shared_t_stop } => {
                if v == 0.0 {
                    (before, 0.0)
                } else {
                    let v64 = f64::from(v);
                    let dt64 = f64::from(dt.max(0.0));
                    let t_stop = shared_t_stop.unwrap_or_else(|| v64.abs() / f64::from(decel));
                    if dt64 >= t_stop {
                        (before + 0.5 * v64 * t_stop, 0.0)
                    } else {
                        let rem = ((t_stop - dt64) / t_stop).max(0.0);
                        let delta = 0.5 * v64 * (1.0 + rem) * dt64;
                        let nv = (v64 * rem) as f32;
                        let nv = if nv.signum() == v.signum() && nv != 0.0 { nv } else { 0.0 };
                        (before + delta, nv)
                    }
                }
            }
            CoastBrake::Touch => {
                let decay = (-SCROLL_DECAY * dt).exp();
                let next = before + f64::from(v * (1.0 - decay) / SCROLL_DECAY);
                (next, v * decay)
            }
        };
        if !allow_rubber && (next < 0.0 || next > max) {
            *offset = next.clamp(0.0, max);
            v = 0.0;
        } else {
            *offset = next;
            v = next_v;
            if !linear && *offset >= 0.0 && *offset <= max && scroll_touch::coast_vel_stopped(v, true) {
                v = 0.0;
            }
        }
        if (*offset - before).abs() > 1e-6 {
            crate::ScrollSource::Momentum
        } else {
            crate::ScrollSource::None
        }
    };
    let moved = (*offset - before).abs() > 1e-6;
    let vel_active = if linear { v != 0.0 } else { v.abs() > 1.0 };
    let moving = vel_active || *offset < 0.0 || *offset > max;
    (v, moving, source, moved)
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
        let instant = snaps || self.reduced_motion || self.settled;
        let track_hand = self.tracks_hand_scroll_hover();
        let now = self.now_clock();
        for (key, velocity, options) in flings {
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
                        st.coast_elastic[axis] = false;
                        st.coast_decel[axis] = 0.0;
                        st.fling_snap[axis] = false;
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
                        st.coast_elastic[axis] = false;
                        st.coast_decel[axis] = 0.0;
                        st.fling_snap[axis] = false;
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
                        self.start_snap_fling_with_decel(id, h, offset_vel, decel)
                    }
                    _ => self.start_snap_fling_with_stop(
                        id,
                        h,
                        offset_vel,
                        scroll_touch::TOUCH_END_COAST_VEL,
                    ),
                };
                if snapped {
                    if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                        st.coast_elastic[axis] = false;
                        st.coast_decel[axis] = 0.0;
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
                        st.fling_snap[axis] = false;
                    }
                    any_started = true;
                } else if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                    st.coast_elastic[axis] = false;
                    st.coast_decel[axis] = 0.0;
                    st.fling_snap[axis] = false;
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
