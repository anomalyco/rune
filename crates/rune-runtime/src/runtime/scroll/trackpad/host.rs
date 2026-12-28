//! Host-momentum desktop trackpad elastic overscroll (macOS AppKit `momentumPhase`).
//!
//! In-bounds finger pans and AppKit `momentumPhase` deltas scroll 1:1 with no synthesized Rune
//! coast. At a viewport edge (`0.0` or `max`), a `10.0 pt` dead zone absorbs accidental edge
//! touches before applying `StretchCurve::HostTrackpad` (`over / 20.0`, inverse `20.0 * stretch`).
//! Lifting while stretched or hitting an edge during momentum launches a frame-rate-independent
//! bounce `(s0 + 0.31 * v * t) * e^(-12.5 * t)` and ignores the remaining AppKit momentum tail
//! until the momentum phase ends or the next finger `Began` arrives.

use super::*;
use crate::machine::Attempt;
use crate::runtime::scroll_touch::{HOST_REBOUND_OMEGA, StretchCurve, TouchScroll};

const DEAD_ZONE: f64 = 10.0;
const IMPACT_SCALE: f64 = 0.31;
const MIN_MOMENTUM_DT: f64 = 1e-3;

#[inline]
fn clamp_max(max: f64) -> f64 {
    if max.is_finite() && max > 0.0 { max } else { 0.0 }
}

#[inline]
fn clamp_0_max(v: f64, max: f64) -> f64 {
    let hi = clamp_max(max);
    if v.is_finite() { v.clamp(0.0, hi) } else { 0.0 }
}

#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum HostOverscroll {
    #[default]
    Idle,
    Armed { at: f64 },
    Panning {
        id: NodeId,
        horizontal: bool,
        travel: f32,
        vel: VelocityTrack,
        edge_excess: f64,
    },
    AwaitingMomentum {
        id: NodeId,
        horizontal: bool,
        lift_velocity: f32,
    },
    Momentum {
        id: NodeId,
        horizontal: bool,
        lift_velocity: f32,
        velocity: f32,
        last_at: Option<f64>,
        edge_excess: f64,
    },
    MomentumAnimated {
        id: NodeId,
        horizontal: bool,
    },
}

impl HostOverscroll {
    #[doc(hidden)] pub const IDLE: Self = Self::Idle;

    #[inline]
    #[doc(hidden)] pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Armed { .. }
                | Self::Panning { .. }
                | Self::Momentum { .. }
                | Self::MomentumAnimated { .. }
        )
    }

    #[inline]
    #[doc(hidden)] pub fn holds_viewport(&self, id: NodeId, horizontal: bool, touch: Option<TouchScroll>) -> bool {
        match *self {
            Self::Panning { id: hid, horizontal: hh, .. } => hid == id && hh == horizontal,
            Self::Armed { .. } => matches!(
                touch,
                Some(TouchScroll::Held { id: tid, horizontal: th, curve: StretchCurve::HostTrackpad, .. })
                    if tid == id && th == horizontal
            ),
            _ => false,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn active_pan(&self, horizontal: bool) -> Option<NodeId> {
        match *self {
            Self::Panning { id, horizontal: h, .. } if h == horizontal => Some(id),
            _ => None,
        }
    }

    #[inline]
    pub(super) fn active_id(&self) -> Option<NodeId> {
        match *self {
            Self::Panning { id, .. }
            | Self::Momentum { id, .. }
            | Self::MomentumAnimated { id, .. } => Some(id),
            Self::Idle | Self::Armed { .. } | Self::AwaitingMomentum { .. } => None,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn on_interrupted(&mut self, id: NodeId, horizontal: bool) {
        match *self {
            Self::Panning { id: hid, horizontal: hh, .. } if hid == id && hh == horizontal => {
                *self = Self::Idle;
            }
            Self::AwaitingMomentum { id: hid, horizontal: hh, .. }
            | Self::Momentum { id: hid, horizontal: hh, .. }
                if hid == id && hh == horizontal =>
            {
                *self = Self::MomentumAnimated { id, horizontal };
            }
            // Preserve MomentumAnimated so trailing AppKit momentum deltas stay suppressed until
            // the momentum phase ends or the next finger Began arrives.
            _ => {}
        }
    }

    fn on_finger_began(&mut self, now: f64) {
        *self = Self::Armed { at: now };
    }

    fn on_momentum_began(&mut self, now: f64) {
        match *self {
            Self::AwaitingMomentum { id, horizontal, lift_velocity } => {
                *self = Self::Momentum {
                    id,
                    horizontal,
                    lift_velocity,
                    velocity: lift_velocity,
                    last_at: Some(now),
                    edge_excess: 0.0,
                };
            }
            Self::MomentumAnimated { .. } => {}
            _ => *self = Self::Idle,
        }
    }
}

fn apply_pan_delta(
    offset: f64,
    max: f64,
    delta: f64,
    allow_rubber: bool,
    edge_excess: &mut f64,
    stretcher: &super::super::physics::Stretcher,
) -> (f64, f64) {
    let max = clamp_max(max);
    let dead_zone = stretcher.host_dead_zone(DEAD_ZONE);
    if !offset.is_finite() || !delta.is_finite() {
        *edge_excess = 0.0;
        let clamped = clamp_0_max(offset, max);
        return (clamped, clamped);
    }
    if !edge_excess.is_finite() {
        *edge_excess = 0.0;
    }
    if !allow_rubber {
        *edge_excess = 0.0;
        let clamped = clamp_0_max(offset + delta, max);
        return (clamped, clamped);
    }
    if offset < 0.0 || offset > max {
        *edge_excess = 0.0;
        let raw = stretcher.inv_stretch(offset, max) + delta;
        if raw < 0.0 {
            if offset < 0.0 || raw.abs() >= dead_zone {
                return (stretcher.stretch(raw, max), raw);
            }
            *edge_excess = raw;
            return (0.0, 0.0);
        }
        if raw > max {
            let over = raw - max;
            if offset > max || over >= dead_zone {
                return (stretcher.stretch(raw, max), raw);
            }
            *edge_excess = over;
            return (max, max);
        }
        return (raw, raw);
    }
    let candidate = offset + delta;
    if candidate < 0.0 {
        if *edge_excess > 0.0 { *edge_excess = 0.0; }
        *edge_excess += candidate;
        if edge_excess.abs() >= dead_zone {
            let raw = *edge_excess;
            *edge_excess = 0.0;
            (stretcher.stretch(raw, max), raw)
        } else {
            (0.0, 0.0)
        }
    } else if candidate > max {
        if *edge_excess < 0.0 { *edge_excess = 0.0; }
        *edge_excess += candidate - max;
        if *edge_excess >= dead_zone {
            let raw = max + *edge_excess;
            *edge_excess = 0.0;
            (stretcher.stretch(raw, max), raw)
        } else {
            (max, max)
        }
    } else {
        *edge_excess = 0.0;
        (candidate, candidate)
    }
}

fn momentum_impact_velocity(offset_delta: f64, dt: Option<f64>, lift_velocity: f32) -> f32 {
    let raw = if let Some(dt) = dt && dt.is_finite() && dt >= MIN_MOMENTUM_DT {
        offset_delta / dt
    } else if lift_velocity.is_finite()
        && lift_velocity != 0.0
        && f64::from(lift_velocity) * offset_delta > 0.0
    {
        f64::from(lift_velocity)
    } else {
        0.0
    };
    raw.clamp(-f64::from(MAX_COAST_VELOCITY), f64::from(MAX_COAST_VELOCITY)) as f32
}

fn advance_pan_state(
    host: &mut HostOverscroll,
    id: NodeId,
    horizontal: bool,
    offset_delta: f32,
    now: f64,
) -> f64 {
    if !offset_delta.is_finite() || !now.is_finite() {
        return match *host {
            HostOverscroll::Panning { id: cur, horizontal: cur_h, edge_excess, .. }
                if cur == id && cur_h == horizontal && edge_excess.is_finite() =>
            {
                edge_excess
            }
            _ => 0.0,
        };
    }
    match *host {
        HostOverscroll::Panning { id: cur, horizontal: cur_h, mut travel, mut vel, edge_excess }
            if cur == id && cur_h == horizontal =>
        {
            travel = add_travel(travel, offset_delta);
            vel.record(now, offset_delta, travel);
            *host = HostOverscroll::Panning { id, horizontal, travel, vel, edge_excess };
            edge_excess
        }
        HostOverscroll::Armed { at } => {
            let vel = if now - at > TIME_EPS {
                let mut v = VelocityTrack::new(at, 0.0);
                v.record(now, offset_delta, offset_delta);
                v
            } else {
                VelocityTrack::seeded(now, offset_delta)
            };
            *host = HostOverscroll::Panning { id, horizontal, travel: offset_delta, vel, edge_excess: 0.0 };
            0.0
        }
        _ => {
            let vel = VelocityTrack::seeded(now, offset_delta);
            *host = HostOverscroll::Panning { id, horizontal, travel: offset_delta, vel, edge_excess: 0.0 };
            0.0
        }
    }
}

impl RuntimeCore {
    #[doc(hidden)] pub fn host_trackpad_began(&mut self, now: f64, momentum: bool) {
        if momentum {
            self.scroll.trackpad_mut().host_mut().on_momentum_began(now);
            return;
        }
        if let Some(t) = self.pointer.touch_scroll()
            && matches!(t, TouchScroll::Coasting { .. } | TouchScroll::Dragging { curve: StretchCurve::HostTrackpad, .. })
        {
            let (id, horizontal, curve) = (t.id(), t.horizontal(), t.curve());
            let pointer_matches = self
                .pointer()
                .and_then(|(px, py)| self.scroll_at_axis(px, py, horizontal))
                == Some(id);
            if pointer_matches {
                self.catch_host_overscroll(id, horizontal, curve);
            }
        }
        self.scroll.trackpad_mut().host_mut().on_finger_began(now);
    }

    fn catch_host_overscroll(&mut self, id: NodeId, horizontal: bool, curve: StretchCurve) {
        self.scroll.physics.clear_for(id, horizontal);
        let stretcher = self.stretcher_for(id, horizontal, curve);
        if let Some(st) = self.scroll.scrolls.get_mut(&id) {
            let (offset, max) = if horizontal {
                st.x.motion = XMotion::Rest;
                (st.x.offset, st.x.max)
            } else {
                st.fold_slack();
                st.halt();
                (st.offset, st.max)
            };
            *self.pointer.touch_scroll_mut() = (offset < 0.0 || offset > max).then(|| {
                TouchScroll::Held { id, origin: stretcher.inv_stretch(offset, max), horizontal, curve }
            });
        } else {
            *self.pointer.touch_scroll_mut() = None;
        }
    }

    fn release_mismatched_host_hold(&mut self, target_id: NodeId, target_h: bool) {
        if let Some(TouchScroll::Held { id, horizontal, curve: StretchCurve::HostTrackpad, .. }) =
            self.pointer.touch_scroll()
            && (id != target_id || horizontal != target_h)
        {
            let (off, max, s0) = self.scroll.scrolls.get(&id).map_or((0.0, 0.0, 0.0), |st| {
                let (off, max) = if horizontal { (st.x.offset, st.x.max) } else { (st.offset, st.max) };
                (off, max, if off.is_finite() { off - clamp_0_max(off, max) } else { 0.0 })
            });
            if s0 != 0.0 && !self.reduced_motion && !self.settled && self.allows_rubber_band(id, horizontal) {
                if !self.try_launch_host_physics_rebound(id, horizontal, off, 0.0, max) {
                    self.launch_host_rebound(id, horizontal, (-HOST_REBOUND_OMEGA * s0) as f32);
                }
            } else {
                self.interrupt_scroll_coast(Some((id, horizontal)));
            }
        }
    }

    fn prepare_host_target(&mut self, id: NodeId, horizontal: bool, momentum: bool) {
        if !momentum {
            self.release_mismatched_host_hold(id, horizontal);
            if let Some(t) = self.pointer.touch_scroll()
                && t.id() == id
                && t.horizontal() == horizontal
                && t.coasting()
            {
                if t.curve() == StretchCurve::HostTrackpad {
                    self.catch_host_overscroll(id, horizontal, StretchCurve::HostTrackpad);
                } else {
                    self.interrupt_scroll_coast(Some((id, horizontal)));
                }
            }
        }
    }

    #[doc(hidden)] pub fn host_trackpad_ended(&mut self, now: f64, cancelled: bool, momentum: bool) {
        let state = *self.scroll.trackpad_state().host();
        if momentum {
            if matches!(state, HostOverscroll::Momentum { .. } | HostOverscroll::MomentumAnimated { .. }) {
                *self.scroll.trackpad_mut().host_mut() = HostOverscroll::Idle;
            }
            return;
        }
        match state {
            HostOverscroll::Panning { id, horizontal, vel, .. } => {
                let lift_velocity = if cancelled { 0.0 } else { vel.release_velocity(now) };
                self.finish_host_finger_phase(id, horizontal, lift_velocity, cancelled);
            }
            HostOverscroll::Armed { .. } => {
                if let Some(TouchScroll::Held { id, horizontal, curve: StretchCurve::HostTrackpad, .. }) =
                    self.pointer.touch_scroll()
                {
                    self.finish_host_finger_phase(id, horizontal, 0.0, cancelled);
                } else {
                    *self.scroll.trackpad_mut().host_mut() = HostOverscroll::Idle;
                }
            }
            _ => {}
        }
    }

    #[doc(hidden)] pub fn host_trackpad_lost(&mut self) {
        match *self.scroll.trackpad_state().host() {
            HostOverscroll::Panning { id, horizontal, .. } => {
                self.finish_host_finger_phase(id, horizontal, 0.0, true);
            }
            HostOverscroll::Armed { .. } => {
                if let Some(TouchScroll::Held { id, horizontal, curve: StretchCurve::HostTrackpad, .. }) =
                    self.pointer.touch_scroll()
                {
                    self.finish_host_finger_phase(id, horizontal, 0.0, true);
                } else {
                    *self.scroll.trackpad_mut().host_mut() = HostOverscroll::Idle;
                }
            }
            HostOverscroll::AwaitingMomentum { .. }
            | HostOverscroll::Momentum { .. }
            | HostOverscroll::MomentumAnimated { .. } => {
                *self.scroll.trackpad_mut().host_mut() = HostOverscroll::Idle;
            }
            HostOverscroll::Idle => {}
        }
    }

    #[doc(hidden)] pub fn cancel_host_trackpad_clamped(&mut self) {
        let state = *self.scroll.trackpad_state().host();
        *self.scroll.trackpad_mut().host_mut() = HostOverscroll::Idle;
        match state {
            HostOverscroll::Panning { id, horizontal, .. }
            | HostOverscroll::Momentum { id, horizontal, .. }
            | HostOverscroll::MomentumAnimated { id, horizontal } => {
                self.interrupt_scroll_coast(Some((id, horizontal)));
            }
            _ => {
                if let Some(t) = self.pointer.touch_scroll()
                    && t.curve() == StretchCurve::HostTrackpad
                {
                    self.interrupt_scroll_coast(Some((t.id(), t.horizontal())));
                }
            }
        }
    }

    fn finish_host_finger_phase(&mut self, id: NodeId, horizontal: bool, lift_velocity: f32, cancelled: bool) {
        let (off, max, s0) = self.scroll.scrolls.get(&id).map_or((0.0, 0.0, 0.0), |st| {
            let (off, max) = if horizontal { (st.x.offset, st.x.max) } else { (st.offset, st.max) };
            (off, max, if off.is_finite() { off - clamp_0_max(off, max) } else { 0.0 })
        });
        if s0 != 0.0 {
            if self.reduced_motion || self.settled || !self.allows_rubber_band(id, horizontal) {
                self.interrupt_scroll_coast(Some((id, horizontal)));
                *self.scroll.trackpad_mut().host_mut() = HostOverscroll::Idle;
                self.snap_at_rest(id, horizontal);
            } else {
                if !self.try_launch_host_physics_rebound(id, horizontal, off, lift_velocity, max) {
                    let v0 = (IMPACT_SCALE * f64::from(lift_velocity) - HOST_REBOUND_OMEGA * s0) as f32;
                    self.launch_host_rebound(id, horizontal, v0);
                }
                *self.scroll.trackpad_mut().host_mut() = if cancelled {
                    HostOverscroll::Idle
                } else {
                    HostOverscroll::MomentumAnimated { id, horizontal }
                };
            }
        } else {
            if self.pointer.touch_scroll().is_some_and(|t| t.id() == id && t.horizontal() == horizontal) {
                *self.pointer.touch_scroll_mut() = None;
            }
            *self.scroll.trackpad_mut().host_mut() = if cancelled {
                HostOverscroll::Idle
            } else {
                HostOverscroll::AwaitingMomentum { id, horizontal, lift_velocity }
            };
        }
    }

    fn launch_host_rebound(&mut self, id: NodeId, horizontal: bool, v0: f32) {
        if let Some(prev) = self.pointer.touch_scroll()
            && (prev.id() != id || prev.horizontal() != horizontal)
        {
            self.interrupt_scroll_coast(Some((prev.id(), prev.horizontal())));
        }
        if let Some(st) = self.scroll.scrolls.get_mut(&id) {
            if horizontal { st.x.set_coast(v0); } else { st.mode = st.mode.to_momentum(v0); }
            st.moved();
        }
        *self.pointer.touch_scroll_mut() = Some(TouchScroll::Coasting {
            id,
            horizontal,
            touch_origin: false,
            curve: StretchCurve::HostTrackpad,
        });
    }

    fn latched_host_pan(&self, horizontal: bool) -> Option<NodeId> {
        self.scroll
            .trackpad_state()
            .host()
            .active_pan(horizontal)
            .filter(|&id| self.tree.slot_of_id(id).is_some_and(|i| self.is_wheel_scroll_viewport(i, horizontal)))
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn host_trackpad_wheel_y(
        &mut self,
        x: f32,
        y: f32,
        dy: f32,
        mods: crate::Mods,
        momentum: bool,
        start: crate::runtime::gesture_dispatch::WheelStart,
    ) -> bool {
        if !x.is_finite() || !y.is_finite() || !dy.is_finite() {
            return true;
        }
        if self.reduced_motion || self.settled {
            self.cancel_host_trackpad_clamped();
            return false;
        }
        self.wheel_input_begins();
        if momentum && matches!(self.scroll.trackpad_state().host(), HostOverscroll::MomentumAnimated { .. }) {
            return true;
        }
        let (now, input_now) = (self.now_clock(), self.input_clock());
        if !now.is_finite() || !input_now.is_finite() {
            return true;
        }
        let (id, held) = if let Some(id) = (!momentum).then(|| self.latched_host_pan(false)).flatten() {
            (id, true)
        } else {
            let run = self
                .scroll
                .wheel_vertical_run(now, x, y, dy, mods, true)
                .filter(|&id| self.tree.slot_of_id(id).is_some_and(|i| self.is_wheel_scroll_viewport(i, false)));
            let Some((id, held)) = run
                .map(|id| (id, true))
                .or_else(|| self.wheel_target(x, y, dy, start).map(|id| (id, false)))
                .or_else(|| self.scroll_at_axis_from(x, y, false, start).map(|id| (id, false)))
            else {
                self.scroll.end_wheel_vertical();
                return true;
            };
            (id, held)
        };
        self.cancel_glide_reveal_for(id);
        let stick = self.tree.slot_of_id(id).and_then(|i| self.tree.node(i).scroll).is_some_and(|s| s.stick_bottom);
        let allow_rubber = self.allows_rubber_band(id, false);
        let track_hand = self.tracks_hand_scroll_hover();
        self.prepare_host_target(id, false, momentum);
        let Some((before_fold, before, max)) = self.scroll.scrolls.get_mut(&id).map(|st| {
            let bf = st.offset;
            st.fold_slack();
            (bf, st.offset, st.max)
        }) else {
            return true;
        };
        let offset_delta = -f64::from(dy);
        let (next_offset, bounced, stretched, raw) =
            self.step_host_axis(id, false, before, max, offset_delta, allow_rubber, momentum, input_now);
        let Some((moved, interrupted, new_offset)) = self.scroll.scrolls.get_mut(&id).map(|st| {
            st.offset = next_offset;
            let moved = st.offset != before || before != before_fold;
            if moved {
                st.moved();
                st.note_source(if momentum { crate::ScrollSource::Momentum } else { crate::ScrollSource::Direct });
            }
            let mode_settled = match st.mode {
                ScrollMode::Rest(_) => !(stick && st.offset >= st.max - 0.5),
                ScrollMode::Pinned(_) => stick && st.offset >= st.max - 0.5 && !st.let_down,
                _ => false,
            };
            let interrupted = !mode_settled;
            if !bounced {
                if stretched {
                    st.mode = st.mode.to_rest();
                } else if moved || interrupted {
                    if stick && dy > 0.0 && st.offset >= st.max - 0.5 {
                        st.land(false);
                        st.let_down = true;
                    } else {
                        st.land(stick);
                    }
                }
            }
            (moved, interrupted, rune_motion::Vec2::new(st.x.offset as f32, st.offset as f32))
        }) else {
            return true;
        };
        self.finish_host_delta(
            id, false, before, offset_delta, new_offset, rune_motion::Vec2::new(0.0, -dy),
            moved, interrupted, stretched, bounced, raw, track_hand, now,
        );
        log_event!(self, "wheel {dy:.1}");
        self.scroll.ran_wheel_vertical(id, now, x, y, dy, mods, true, moved, held);
        true
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn host_trackpad_wheel_x(
        &mut self,
        gesture: Attempt,
        x: f32,
        y: f32,
        dx: f32,
        momentum: bool,
        start: crate::runtime::gesture_dispatch::WheelStart,
    ) -> bool {
        if !x.is_finite() || !y.is_finite() || !dx.is_finite() {
            return true;
        }
        if self.reduced_motion || self.settled {
            self.cancel_host_trackpad_clamped();
            return false;
        }
        self.wheel_input_begins();
        if momentum && matches!(self.scroll.trackpad_state().host(), HostOverscroll::MomentumAnimated { .. }) {
            return true;
        }
        let (now, input_now) = (self.now_clock(), self.input_clock());
        if !now.is_finite() || !input_now.is_finite() {
            return true;
        }
        let latched_owner = match self.scroll.wheel_owner_of(gesture) {
            Some(scroll_x::WheelOwner::Horizontal(id))
                if self.tree.slot_of_id(*id).is_some_and(|i| self.is_wheel_scroll_viewport(i, true)) =>
            {
                Some(*id)
            }
            _ => None,
        };
        let Some(id) = (!momentum)
            .then(|| self.latched_host_pan(true))
            .flatten()
            .or(latched_owner)
            .or_else(|| self.scroll_at_axis_from(x, y, true, start))
        else {
            return true;
        };
        let allow_rubber = self.allows_rubber_band(id, true);
        let track_hand = self.tracks_hand_scroll_hover();
        self.prepare_host_target(id, true, momentum);
        let Some((before, max, offset_delta)) = self
            .scroll
            .scrolls
            .get(&id)
            .map(|st| (st.x.offset, st.x.max, st.x.toward(f64::from(dx))))
        else {
            return true;
        };
        let (next_offset, bounced, stretched, raw) =
            self.step_host_axis(id, true, before, max, offset_delta, allow_rubber, momentum, input_now);
        let Some((moved, interrupted, new_offset)) = self.scroll.scrolls.get_mut(&id).map(|st| {
            st.x.offset = next_offset;
            let moved = st.x.offset != before;
            let interrupted = !matches!(st.x.motion, XMotion::Rest);
            if !bounced && (moved || interrupted || stretched) {
                st.x.motion = XMotion::Rest;
            }
            if moved {
                st.moved();
                st.note_source(if momentum { crate::ScrollSource::Momentum } else { crate::ScrollSource::Direct });
            }
            (moved, interrupted, rune_motion::Vec2::new(st.x.offset as f32, st.offset as f32))
        }) else {
            return true;
        };
        self.finish_host_delta(
            id, true, before, offset_delta, new_offset, rune_motion::Vec2::new(offset_delta as f32, 0.0),
            moved, interrupted, stretched, bounced, raw, track_hand, now,
        );
        log_event!(self, "wheel-x {dx:.1}");
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn step_host_axis(
        &mut self,
        id: NodeId,
        horizontal: bool,
        before: f64,
        max: f64,
        offset_delta: f64,
        allow_rubber: bool,
        momentum: bool,
        input_now: f64,
    ) -> (f64, bool, bool, f64) {
        let max = clamp_max(max);
        if !before.is_finite() || !offset_delta.is_finite() {
            let edge = clamp_0_max(before, max);
            return (edge, false, false, edge);
        }
        let stretcher = self.stretcher_for(id, horizontal, StretchCurve::HostTrackpad);
        if !momentum {
            let mut edge_excess = advance_pan_state(
                self.scroll.trackpad_mut().host_mut(),
                id,
                horizontal,
                offset_delta as f32,
                input_now,
            );
            let (next, raw) = apply_pan_delta(before, max, offset_delta, allow_rubber, &mut edge_excess, &stretcher);
            if let HostOverscroll::Panning { edge_excess: slot, .. } = self.scroll.trackpad_mut().host_mut() {
                *slot = edge_excess;
            }
            return (next, false, next < 0.0 || next > max, raw);
        }
        let prev_host = *self.scroll.trackpad_state().host();
        let (lift_velocity, prev_at, mut edge_excess) = match prev_host {
            HostOverscroll::Momentum { id: mid, horizontal: mh, lift_velocity, last_at, edge_excess, .. }
                if mid == id && mh == horizontal =>
            {
                (lift_velocity, last_at, edge_excess)
            }
            HostOverscroll::AwaitingMomentum { id: aid, horizontal: ah, lift_velocity }
                if aid == id && ah == horizontal =>
            {
                (lift_velocity, None, 0.0)
            }
            _ => (0.0, None, 0.0),
        };
        let dt = prev_at.map(|prev| input_now - prev);
        let velocity = momentum_impact_velocity(offset_delta, dt, lift_velocity);
        let candidate = before + offset_delta;
        if candidate >= 0.0 && candidate <= max {
            *self.scroll.trackpad_mut().host_mut() =
                HostOverscroll::Momentum { id, horizontal, lift_velocity, velocity, last_at: Some(input_now), edge_excess: 0.0 };
            return (candidate, false, false, candidate);
        }
        let edge = clamp_0_max(candidate, max);
        if !allow_rubber {
            *self.scroll.trackpad_mut().host_mut() =
                HostOverscroll::Momentum { id, horizontal, lift_velocity, velocity: 0.0, last_at: Some(input_now), edge_excess: 0.0 };
            return (edge, false, false, edge);
        }
        let excess = candidate - edge;
        if excess * edge_excess < 0.0 { edge_excess = 0.0; }
        edge_excess += excess;
        if edge_excess.abs() >= stretcher.host_dead_zone(DEAD_ZONE) {
            let v_impact = momentum_impact_velocity(offset_delta, dt, lift_velocity);
            if v_impact != 0.0 {
                *self.scroll.trackpad_mut().host_mut() = HostOverscroll::MomentumAnimated { id, horizontal };
                if !self.try_launch_host_physics_rebound(id, horizontal, edge, v_impact, max) {
                    self.launch_host_rebound(id, horizontal, (IMPACT_SCALE * f64::from(v_impact)) as f32);
                }
                return (edge, true, false, edge);
            }
        }
        *self.scroll.trackpad_mut().host_mut() =
            HostOverscroll::Momentum { id, horizontal, lift_velocity, velocity, last_at: Some(input_now), edge_excess };
        (edge, false, false, edge)
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_host_delta(
        &mut self,
        id: NodeId,
        horizontal: bool,
        before: f64,
        offset_delta: f64,
        _new_offset: rune_motion::Vec2,
        _residual: rune_motion::Vec2,
        moved: bool,
        interrupted: bool,
        stretched: bool,
        bounced: bool,
        raw: f64,
        track_hand: bool,
        now: f64,
    ) {
        if !bounced {
            if stretched {
                if let Some(prev) = self.pointer.touch_scroll()
                    && (prev.id() != id || prev.horizontal() != horizontal)
                {
                    self.interrupt_scroll_coast(Some((prev.id(), prev.horizontal())));
                }
                *self.pointer.touch_scroll_mut() = Some(TouchScroll::Dragging {
                    id,
                    origin: raw,
                    horizontal,
                    curve: StretchCurve::HostTrackpad,
                });
            } else if self
                .pointer
                .touch_scroll()
                .is_some_and(|t| t.id() == id && t.horizontal() == horizontal && !t.coasting())
            {
                *self.pointer.touch_scroll_mut() = None;
            }
        }
        if moved && track_hand {
            self.note_hand_scroll_step(id, now);
        }
        if (moved || interrupted) && !stretched && !bounced {
            self.note_wheel_direct_snap(id, horizontal, before, offset_delta, true);
        }
        if moved {
            self.scroll_cancels_press(id);
        }
    }
}
