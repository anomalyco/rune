//! Live scroll velocity, [`ScrollPhase`], projected coast target, and [`El::on_scroll_end`]
//! settle tracking for [`super`].

use super::super::touch::{DEFAULT_END_COAST_VEL, TOUCH_END_COAST_VEL, TouchScroll};
use super::super::trackpad::{self, host::HostOverscroll};
use super::super::{NodeId, RuntimeCore, SCROLL_DECAY, ScrollMode, ScrollState, XMotion};
use crate::ScrollPhase;

/// Shared, borrow-free gesture context sampled once per scroll-watch pass.
#[derive(Clone, Copy)]
pub(super) struct MotionCtx {
    pub(super) touch: Option<TouchScroll>,
    pub(super) trackpad: trackpad::State,
    pub(super) physics_active: Option<(NodeId, bool)>,
    pub(super) now: f64,
}

impl MotionCtx {
    #[inline]
    pub(super) fn of(rt: &RuntimeCore) -> Self {
        Self {
            touch: rt.pointer.touch_scroll(),
            trackpad: rt.scroll.trackpad_state(),
            physics_active: rt.scroll.physics.active_key(),
            now: rt.clock,
        }
    }
}

/// Sampled motion metadata attached to [`crate::ScrollPos`].
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct MotionSnapshot {
    pub(super) velocity: [f32; 2],
    pub(super) phase: ScrollPhase,
    pub(super) target: Option<[f32; 2]>,
}

#[inline]
fn clean_vel(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

#[inline]
fn phase_rank(p: ScrollPhase) -> u8 {
    match p {
        ScrollPhase::Rest => 0,
        ScrollPhase::Gliding => 1,
        ScrollPhase::Coasting => 2,
        ScrollPhase::Returning => 3,
        ScrollPhase::Tracking => 4,
        _ => 0,
    }
}

#[inline]
fn merge_phase(a: ScrollPhase, b: ScrollPhase) -> ScrollPhase {
    if phase_rank(b) > phase_rank(a) { b } else { a }
}

#[inline]
fn is_overscrolled(offset: f64, max: f64) -> bool {
    let hi = if max.is_finite() && max > 0.0 { max } else { 0.0 };
    offset < -1e-3 || offset > hi + 1e-3
}

/// Projects the rest offset (clamped to `[0, max]`) of a Rune-owned coast or edge return.
fn project_coast(offset: f64, max: f64, v: f32, decel: f32, stop_vel: f32) -> f64 {
    let hi = if max.is_finite() && max > 0.0 { max } else { 0.0 };
    if !offset.is_finite() {
        return 0.0;
    }
    if is_overscrolled(offset, hi) {
        return offset.clamp(0.0, hi);
    }
    if !v.is_finite() || v == 0.0 {
        return offset.clamp(0.0, hi);
    }
    let v64 = f64::from(v);
    let travel = if decel.is_finite() && decel > 0.0 {
        v64.signum() * (v64 * v64) / (2.0 * f64::from(decel))
    } else {
        let rem = (v64.abs() - f64::from(stop_vel.max(0.0))).max(0.0);
        v64.signum() * rem / f64::from(SCROLL_DECAY)
    };
    let end = offset + travel;
    if end.is_finite() { end.clamp(0.0, hi) } else { offset.clamp(0.0, hi) }
}

/// Computes `(velocity, phase, projected_coast_target)` for one axis of viewport `id`.
fn axis_motion(
    id: NodeId,
    st: &ScrollState,
    horizontal: bool,
    ctx: MotionCtx,
) -> (f32, ScrollPhase, Option<f64>) {
    let axis = usize::from(!horizontal);
    let (offset, max) = if horizontal { (st.x.offset, st.x.max) } else { (st.offset, st.max) };
    let custom_physics = ctx.physics_active == Some((id, horizontal));

    // Active touch / synthesized-trackpad / mouse-drag ownership.
    if let Some(t) = ctx.touch
        && t.id() == id
        && t.horizontal() == horizontal
    {
        match t {
            TouchScroll::Held { .. } | TouchScroll::Dragging { .. } => {
                let v = ctx
                    .trackpad
                    .pan_velocity(id, horizontal, ctx.now)
                    .map_or(0.0, |pv| {
                        if horizontal { st.x.toward(f64::from(pv)) as f32 } else { -pv }
                    });
                return (clean_vel(v), ScrollPhase::Tracking, None);
            }
            TouchScroll::Coasting { touch_origin, .. } => {
                let v = clean_vel(if horizontal { st.x.coast() } else { st.coast() });
                let phase = if is_overscrolled(offset, max) {
                    ScrollPhase::Returning
                } else {
                    ScrollPhase::Coasting
                };
                let proj = (!custom_physics).then(|| {
                    let stop = if touch_origin { TOUCH_END_COAST_VEL } else { DEFAULT_END_COAST_VEL };
                    project_coast(offset, max, v, 0.0, stop)
                });
                return (v, phase, proj);
            }
        }
    }

    // Host-momentum trackpad (macOS AppKit) ownership.
    match ctx.trackpad.host_state() {
        HostOverscroll::Panning { id: hid, horizontal: hh, vel, .. }
            if hid == id && hh == horizontal =>
        {
            return (clean_vel(vel.release_velocity(ctx.now)), ScrollPhase::Tracking, None);
        }
        HostOverscroll::Momentum { id: hid, horizontal: hh, velocity, .. }
            if hid == id && hh == horizontal =>
        {
            // AppKit drives 1:1 momentum deltas, so the landing offset cannot be projected.
            return (clean_vel(velocity), ScrollPhase::Coasting, None);
        }
        _ => {}
    }

    // Viewport-owned motion (`XMotion` / `ScrollMode`).
    let (v, phase, is_coast) = if horizontal {
        match st.x.motion {
            XMotion::Glide { v, .. } => (v, ScrollPhase::Gliding, false),
            XMotion::Wheel(c) if !c.done() => (c.velocity() as f32, ScrollPhase::Gliding, false),
            XMotion::Momentum(v) => {
                if is_overscrolled(offset, max) {
                    (v, ScrollPhase::Returning, true)
                } else if v != 0.0 {
                    (v, ScrollPhase::Coasting, true)
                } else {
                    (0.0, ScrollPhase::Rest, false)
                }
            }
            XMotion::Wheel(_) | XMotion::Rest => {
                if st.coast_elastic[0] && is_overscrolled(offset, max) {
                    (0.0, ScrollPhase::Returning, true)
                } else {
                    (0.0, ScrollPhase::Rest, false)
                }
            }
        }
    } else {
        match st.mode {
            ScrollMode::Glide { v, .. } => (v, ScrollPhase::Gliding, false),
            ScrollMode::Wheel { curve, .. } if !curve.done() => {
                (curve.velocity() as f32, ScrollPhase::Gliding, false)
            }
            ScrollMode::Momentum { v, .. } => {
                if is_overscrolled(offset, max) {
                    (v, ScrollPhase::Returning, true)
                } else if v != 0.0 {
                    (v, ScrollPhase::Coasting, true)
                } else {
                    (0.0, ScrollPhase::Rest, false)
                }
            }
            ScrollMode::Wheel { .. } | ScrollMode::Rest(_) | ScrollMode::Pinned(_) => {
                if st.coast_elastic[1] && is_overscrolled(offset, max) {
                    (0.0, ScrollPhase::Returning, true)
                } else {
                    (0.0, ScrollPhase::Rest, false)
                }
            }
        }
    };
    let v = clean_vel(v);
    let proj = (is_coast && !custom_physics).then(|| {
        let stop = if st.coast_elastic[axis] { TOUCH_END_COAST_VEL } else { DEFAULT_END_COAST_VEL };
        project_coast(offset, max, v, st.coast_decel[axis], stop)
    });
    (v, phase, proj)
}

/// Samples velocity, combined phase, and exact or projected target for viewport `id`.
pub(super) fn snapshot(id: NodeId, st: &ScrollState, ctx: MotionCtx) -> MotionSnapshot {
    let (vx, px, proj_x) = axis_motion(id, st, true, ctx);
    let (vy, py, proj_y) = axis_motion(id, st, false, ctx);
    let phase = merge_phase(px, py);
    let target = st.active_target().or_else(|| {
        if proj_x.is_none() && proj_y.is_none() {
            return None;
        }
        Some([
            proj_x.unwrap_or(st.x.offset) as f32,
            proj_y.unwrap_or(st.offset + f64::from(st.slack.height())) as f32,
        ])
    });
    MotionSnapshot { velocity: [vx, vy], phase, target }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum EndPhase {
    #[default]
    Idle,
    Active,
}

/// Explicit settle state machine for `El::on_scroll_end` / `El::on_scroll_end_state` /
/// `El::on_scroll_end_handler`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct EndWatch {
    phase: EndPhase,
    last_offset: Option<[f32; 2]>,
}

impl EndWatch {
    #[inline]
    pub(super) fn is_armed(&self) -> bool {
        self.phase == EndPhase::Active || self.last_offset.is_some()
    }

    #[inline]
    pub(super) fn is_active(&self) -> bool {
        self.phase == EndPhase::Active
    }

    #[inline]
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    /// Advances the settle state machine with the frame's resting/live `at` and whether explicit
    /// scroll motion occurred this frame. Returns `true` once when the viewport settles at rest.
    pub(super) fn step(&mut self, at: crate::ScrollPos, frame_scroll_motion: bool) -> bool {
        let first = self.last_offset.is_none();
        let moved = self.last_offset.is_some_and(|prev| {
            (prev[0] - at.offset[0]).abs() > 1e-4 || (prev[1] - at.offset[1]).abs() > 1e-4
        });
        self.last_offset = Some(at.offset);
        match (self.phase, at.phase) {
            (EndPhase::Idle, ScrollPhase::Rest) => !first && frame_scroll_motion && moved,
            (EndPhase::Idle, ScrollPhase::Tracking) => {
                if moved {
                    self.phase = EndPhase::Active;
                }
                false
            }
            (EndPhase::Idle, _) => {
                self.phase = EndPhase::Active;
                false
            }
            (EndPhase::Active, ScrollPhase::Rest) => {
                self.phase = EndPhase::Idle;
                true
            }
            (EndPhase::Active, _) => false,
        }
    }
}

impl RuntimeCore {
    /// Returns `true` when an armed `on_scroll_end` observer may need to fire on this frame
    /// (for example after a stationary finger lift or a zero-delta settle), so the idle-build
    /// skip does not bypass `report_scroll_offset_tx`.
    #[inline]
    pub(crate) fn has_pending_scroll_end(&self) -> bool {
        if !self.scroll.has_tx_watch {
            return false;
        }
        let ctx = MotionCtx::of(self);
        self.scroll.scrolls.iter().any(|(&id, st)| {
            st.tx_watch.told_held().is_some_and(|h| h != self.scroll.requests.has_hold_id(id))
                || (st.tx_watch.end_is_armed()
                    && (st.frame_scroll_motion
                        || (st.tx_watch.end_is_active()
                            && snapshot(id, st, ctx).phase == ScrollPhase::Rest)))
        })
    }
}
