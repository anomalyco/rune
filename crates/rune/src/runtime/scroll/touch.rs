//! Touch scrolling: a finger pans the scroll viewport under it, rubber-bands past its ends,
//! and flings it on with momentum, on every platform that reports touches (`runtime/input/touch.rs`
//! turns touches into presses, drags and these pans).
use super::*;
use crate::machine::Effects;
use crate::runtime::scroll_mode::{self as mode, Event as ModeEvent};

/// Rubber-band resistance coefficient and asymptote dimension shared by touch pans,
/// trackpad pans and anchor-shift alignment.
pub(in crate::runtime) const RUBBER_COEFF: f64 = 0.55;
pub(in crate::runtime) const RUBBER_DIM: f64 = 300.0;
/// Elastic stretch divisor for macOS host-momentum trackpad overscroll (`over / 20.0`).
pub(in crate::runtime) const HOST_TRACKPAD_STRETCH_DIV: f64 = 20.0;
/// Critically damped rebound angular frequency (rad/s) for touch and synthesized trackpad pans.
pub(in crate::runtime) const TOUCH_REBOUND_OMEGA: f64 = 14.0;
/// Critically damped rebound angular frequency (rad/s) for macOS host-momentum trackpad bounces.
pub(in crate::runtime) const HOST_REBOUND_OMEGA: f64 = 12.5;
/// Minimum coast velocity (logical pt/s) at which a touch-down catches a scrolling viewport
/// instead of pressing the content beneath it. Slower tail settling stays tappable so users
/// never hit dead taps as a list finishes coasting.
pub(in crate::runtime) const CATCH_MOMENTUM_VEL: f32 = 120.0;
/// Minimum distance past `[0.0, max]` (logical pt) that counts as actively overscrolled or
/// rebounding when catching a viewport on touch-down.
const CATCH_OVERSCROLL_EPS: f64 = 0.5;
/// Default in-bounds momentum coast stop threshold (logical pt/s) for programmatic flings and
/// synthesized trackpad momentum.
pub(in crate::runtime) const DEFAULT_END_COAST_VEL: f32 = 1.0;
/// Minimum in-bounds coast velocity (logical pt/s) below which touchscreen momentum scrolling
/// stops, matching iOS `UIScrollView`'s ~10 pt/s cutoff and eliminating sub-pixel tail creep.
/// Overscroll edge returns still settle flush to the edge (`< 0.1 pt` and `< 1.0 pt/s`).
pub(in crate::runtime) const TOUCH_END_COAST_VEL: f32 = 10.0;

/// Returns the in-bounds coast stop threshold (logical pt/s) for a coast initiated by touchscreen
/// (`true`) or phased trackpad (`false`).
#[inline]
pub(in crate::runtime) const fn coast_stop_vel(touch_origin: bool) -> f32 {
    if touch_origin { TOUCH_END_COAST_VEL } else { DEFAULT_END_COAST_VEL }
}

/// Whether in-bounds coast velocity `v` has reached the stop threshold for `touch_origin`.
#[inline]
pub(in crate::runtime) fn coast_vel_stopped(v: f32, touch_origin: bool) -> bool {
    if touch_origin {
        v.abs() < TOUCH_END_COAST_VEL
    } else {
        v.abs() <= DEFAULT_END_COAST_VEL
    }
}

/// A scroll viewport that was actively coasting or rebounding when a finger landed on it,
/// captured before `TouchEvent::Down` halts its motion.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) struct CaughtScroll {
    pub(in crate::runtime) id: NodeId,
    pub(in crate::runtime) horizontal: bool,
    /// Signed offset velocity (logical pt/s) right before halting momentum.
    pub(in crate::runtime) velocity: f32,
}

/// Result of [`RuntimeCore::touch_scroll_start`]: the vertical viewport under the finger (if
/// any) plus any viewport caught mid-coast or mid-rebound.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) struct TouchScrollStart {
    pub(in crate::runtime) vertical: Option<NodeId>,
    pub(in crate::runtime) caught: Option<CaughtScroll>,
}

#[inline]
fn clamp_max(max: f64) -> f64 {
    if max.is_finite() && max > 0.0 { max } else { 0.0 }
}

#[inline]
fn sanitize_axis(st: &mut ScrollState, horizontal: bool) -> (f64, f64) {
    let (offset, max) = if horizontal { (&mut st.x.offset, &mut st.x.max) } else { (&mut st.offset, &mut st.max) };
    *max = clamp_max(*max);
    if !offset.is_finite() { *offset = 0.0; }
    (*offset, *max)
}

#[inline]
fn non_finite_stretched(value: f64, hi: f64) -> f64 {
    if value.is_nan() { 0.0 } else if value.is_sign_positive() { hi + RUBBER_DIM } else { -RUBBER_DIM }
}

#[inline]
fn non_finite_unbanded(value: f64, hi: f64) -> f64 {
    if value.is_nan() || value.is_sign_negative() { 0.0 } else { hi }
}

/// Applies the elastic rubber-band curve to raw target offset `to` against `[0.0, max]`.
pub(in crate::runtime) fn rubber_band(to: f64, max: f64) -> f64 {
    let hi = clamp_max(max);
    if !to.is_finite() {
        return non_finite_stretched(to, hi);
    }
    let edge = to.clamp(0.0, hi);
    let over = to - edge;
    edge + over * RUBBER_COEFF / (1.0 + over.abs() * RUBBER_COEFF / RUBBER_DIM)
}

/// Inverse of [`rubber_band`], recovering the unbanded target offset from a visual offset
/// against `[0.0, max]` so catching an overscrolled viewport or shifting a virtual-list anchor
/// stays aligned with zero jump.
pub(in crate::runtime) fn inv_rubber_band(offset: f64, max: f64) -> f64 {
    let hi = clamp_max(max);
    if !offset.is_finite() {
        return non_finite_unbanded(offset, hi);
    }
    let edge = offset.clamp(0.0, hi);
    let pulled = offset - edge;
    if pulled == 0.0 {
        return offset;
    }
    let abs_p = pulled.abs().min(RUBBER_DIM * 0.99);
    let over = abs_p / (RUBBER_COEFF * (1.0 - abs_p / RUBBER_DIM));
    edge + pulled.signum() * over
}

/// Elastic overscroll stretch curve and edge-return spring parameters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::runtime) enum StretchCurve {
    /// Touch and Linux/BSD synthesized trackpad rubber-band (`RUBBER_COEFF` / `RUBBER_DIM`).
    #[default]
    Touch,
    /// Host-momentum desktop trackpad (macOS AppKit) elastic stretch (`over / 20.0`).
    HostTrackpad,
}

impl StretchCurve {
    /// Applies this curve to raw target offset `to` against `[0.0, max]`.
    #[inline]
    pub(in crate::runtime) fn stretch(self, to: f64, max: f64) -> f64 {
        match self {
            Self::Touch => rubber_band(to, max),
            Self::HostTrackpad => {
                let hi = clamp_max(max);
                if !to.is_finite() {
                    return non_finite_stretched(to, hi);
                }
                let edge = to.clamp(0.0, hi);
                edge + (to - edge) / HOST_TRACKPAD_STRETCH_DIV
            }
        }
    }

    /// Inverse of [`Self::stretch`], recovering the unbanded raw target offset from `offset`.
    #[inline]
    pub(in crate::runtime) fn inv_stretch(self, offset: f64, max: f64) -> f64 {
        match self {
            Self::Touch => inv_rubber_band(offset, max),
            Self::HostTrackpad => {
                let hi = clamp_max(max);
                if !offset.is_finite() {
                    return non_finite_unbanded(offset, hi);
                }
                let edge = offset.clamp(0.0, hi);
                let pulled = offset - edge;
                if pulled == 0.0 { offset } else { edge + pulled * HOST_TRACKPAD_STRETCH_DIV }
            }
        }
    }

    /// Natural angular frequency `omega` (rad/s) for [`rebound_with`].
    #[inline]
    pub(in crate::runtime) const fn rebound_omega(self) -> f64 {
        match self {
            Self::Touch => TOUCH_REBOUND_OMEGA,
            Self::HostTrackpad => HOST_REBOUND_OMEGA,
        }
    }
}

/// How an active [`TouchScroll`] owns a viewport axis during a virtual-list anchor shift.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runtime) enum TouchHold {
    /// No touch or phased trackpad pan owns this viewport and axis.
    None,
    /// A finger or trackpad holds or drags this viewport and axis (`Held` / `Dragging`).
    Active(StretchCurve),
    /// The finger lifted and this viewport and axis is coasting or rebounding (`Coasting`).
    Coasting,
}

/// What a touch holds: the viewport its finger went down on, one it pans, or one it let go
/// that is still settling.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) enum TouchScroll {
    /// The finger is down on this viewport, before its pan picks an axis. `origin` is the
    /// offset it holds it at.
    Held { id: NodeId, origin: f64, horizontal: bool, curve: StretchCurve },
    /// The finger pans this viewport from `origin`, the offset it caught it at.
    Dragging { id: NodeId, origin: f64, horizontal: bool, curve: StretchCurve },
    /// The finger let go; the viewport settles on its own momentum or edge return.
    /// `touch_origin` is `true` for touchscreen lifts (`TOUCH_END_COAST_VEL = 10.0 pt/s`) and
    /// `false` for phased trackpad coasts/rebounds (`DEFAULT_END_COAST_VEL = 1.0 pt/s`).
    Coasting { id: NodeId, horizontal: bool, touch_origin: bool, curve: StretchCurve },
}

impl TouchScroll {
    /// The viewport it holds.
    pub(in crate::runtime) fn id(self) -> NodeId {
        match self {
            Self::Held { id, .. } | Self::Dragging { id, .. } | Self::Coasting { id, .. } => id,
        }
    }

    /// Whether it moves the viewport's horizontal axis (`El::scroll_x`).
    pub(in crate::runtime) fn horizontal(self) -> bool {
        match self {
            Self::Held { horizontal, .. } | Self::Dragging { horizontal, .. } | Self::Coasting { horizontal, .. } => horizontal,
        }
    }

    /// Elastic overscroll curve governing this hold, drag, or rebound.
    pub(in crate::runtime) fn curve(self) -> StretchCurve {
        match self {
            Self::Held { curve, .. } | Self::Dragging { curve, .. } | Self::Coasting { curve, .. } => curve,
        }
    }

    /// The offset the finger holds or caught the viewport at, while it has it.
    fn origin(self) -> Option<f64> {
        match self {
            Self::Held { origin, .. } | Self::Dragging { origin, .. } => Some(origin),
            Self::Coasting { .. } => None,
        }
    }

    /// Whether the finger has let go and the viewport settles on its own.
    pub(in crate::runtime) fn coasting(self) -> bool {
        matches!(self, Self::Coasting { .. })
    }

    /// How `touch` currently owns viewport `id` on `horizontal`.
    pub(in crate::runtime) fn hold_for(touch: Option<Self>, id: NodeId, horizontal: bool) -> TouchHold {
        match touch {
            Some(Self::Held { id: tid, horizontal: th, curve, .. } | Self::Dragging { id: tid, horizontal: th, curve, .. })
                if tid == id && th == horizontal =>
            {
                TouchHold::Active(curve)
            }
            Some(Self::Coasting { id: tid, horizontal: th, .. }) if tid == id && th == horizontal => {
                TouchHold::Coasting
            }
            _ => TouchHold::None,
        }
    }
}

/// What happens to a touch's pan.
#[derive(Clone, Copy, Debug)]
pub(in crate::runtime) enum TouchEvent {
    /// A finger went down: `across` is the horizontal viewport under it and `vertical` the
    /// vertical one, each with its current offset.
    Down { across: Option<(NodeId, f64)>, vertical: Option<(NodeId, f64)> },
    /// The finger started panning, mostly horizontally or not.
    Pan { horizontal: bool, across: Option<(NodeId, f64)>, vertical: Option<(NodeId, f64)> },
    /// The finger lifted from `id` with `velocity` along its axis.
    Up { id: Option<NodeId>, velocity: f32, touch_origin: bool },
    /// The finger moved `d` points from the offset it caught the viewport at.
    Move { id: NodeId, d: f32 },
    /// A frame for the viewport's panned axis: its overflow bounds and the frame's time.
    Tick { id: NodeId, horizontal: bool, overflow: f64, dt: f32 },
    /// A settling viewport is still moving (`true`) or has come to rest (`false`).
    Settled { moving: bool },
    /// A virtual list shifted viewport `id`'s anchor on `horizontal` by `delta` points while
    /// a finger held or dragged it, so `origin` shifts by the same amount.
    AnchorShift { id: NodeId, horizontal: bool, delta: f64 },
}

/// What carrying out a transition does to the scroll viewports.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) enum TouchEffect {
    /// Stop this viewport's momentum.
    Halt(NodeId),
    /// Stop this viewport's horizontal momentum: a touch landed across it.
    StopAcross(NodeId),
    /// Give this viewport the lifted finger's velocity along its axis.
    Fling { id: NodeId, horizontal: bool, velocity: f32, touch_origin: bool },
    /// Move this viewport `d` points from the offset the finger caught it at.
    Pan { id: NodeId, origin: f64, horizontal: bool, d: f32 },
    /// A frame while the finger holds this viewport: set its pane's bounds to `overflow`.
    Hold { id: NodeId, horizontal: bool, overflow: f64 },
    /// A frame while the viewport coasts: step its momentum and edge return by `dt`.
    Coast { id: NodeId, horizontal: bool, overflow: f64, dt: f32, touch_origin: bool },
}

/// The pan's next state, and what to do to the viewports. A finger holds the viewport it
/// went down on until its pan picks an axis, drags it from the offset it caught it at, then
/// lets it coast until it comes to rest.
pub(in crate::runtime) fn step(state: &mut Option<TouchScroll>, event: TouchEvent) -> Effects<TouchEffect> {
    match (*state, event) {
        (current, TouchEvent::Down { across, vertical }) => {
            let caught = matches!((current, across), (Some(t), Some((id, _))) if t.horizontal() && t.id() == id);
            if caught {
                *state = across.map(|(id, at)| TouchScroll::Held { id, origin: at, horizontal: true, curve: StretchCurve::Touch });
            } else if let Some((id, at)) = vertical {
                *state = Some(TouchScroll::Held { id, origin: at, horizontal: false, curve: StretchCurve::Touch });
            }
            let mut effects = Effects::none();
            if let Some((id, _)) = across {
                effects.push(TouchEffect::StopAcross(id));
            }
            if let Some((id, _)) = vertical {
                effects.push(TouchEffect::Halt(id));
            }
            effects
        }
        (_, TouchEvent::Pan { horizontal: true, across: Some((id, at)), .. }) => {
            *state = Some(TouchScroll::Dragging { id, origin: at, horizontal: true, curve: StretchCurve::Touch });
            Effects::none()
        }
        (current, TouchEvent::Pan { vertical: Some((id, at)), .. }) => {
            // A horizontal viewport the touch caught lets go, and the vertical one takes the pan.
            // Also recover if `state` was cleared mid-slop (e.g. `stop_scroll`) and never reuse
            // another viewport's origin when the vertical target differs.
            let origin = match current {
                Some(t) if !t.horizontal() && t.id() == id => t.origin().unwrap_or(at),
                _ => at,
            };
            *state = Some(TouchScroll::Dragging { id, origin, horizontal: false, curve: StretchCurve::Touch });
            Effects::none()
        }
        (Some(t), TouchEvent::Pan { .. }) if t.horizontal() => {
            *state = Some(TouchScroll::Coasting { id: t.id(), horizontal: true, touch_origin: true, curve: t.curve() });
            Effects::none()
        }
        (_, TouchEvent::Pan { .. }) => Effects::none(),
        (Some(t), TouchEvent::Up { id, velocity, touch_origin }) => {
            *state = Some(TouchScroll::Coasting { id: t.id(), horizontal: t.horizontal(), touch_origin, curve: t.curve() });
            if Some(t.id()) == id {
                Effects::one(TouchEffect::Fling { id: t.id(), horizontal: t.horizontal(), velocity, touch_origin })
            } else {
                Effects::none()
            }
        }
        (Some(TouchScroll::Dragging { id: held, origin, horizontal, .. }), TouchEvent::Move { id, d }) if held == id => {
            Effects::one(TouchEffect::Pan { id, origin, horizontal, d })
        }
        (Some(t), TouchEvent::Tick { id, horizontal, overflow, dt }) if t.id() == id && t.horizontal() == horizontal => {
            if let TouchScroll::Coasting { touch_origin, .. } = t {
                Effects::one(TouchEffect::Coast { id, horizontal, overflow, dt, touch_origin })
            } else {
                Effects::one(TouchEffect::Hold { id, horizontal, overflow })
            }
        }
        (Some(t), TouchEvent::Settled { moving: false }) if t.coasting() => {
            *state = None;
            Effects::none()
        }
        (Some(TouchScroll::Held { id: held, origin, horizontal: h, curve }), TouchEvent::AnchorShift { id, horizontal, delta })
            if held == id && h == horizontal =>
        {
            *state = Some(TouchScroll::Held { id: held, origin: origin + delta, horizontal: h, curve });
            Effects::none()
        }
        (Some(TouchScroll::Dragging { id: held, origin, horizontal: h, curve }), TouchEvent::AnchorShift { id, horizontal, delta })
            if held == id && h == horizontal =>
        {
            *state = Some(TouchScroll::Dragging { id: held, origin: origin + delta, horizontal: h, curve });
            Effects::none()
        }
        (_, _) => Effects::none(),
    }
}

/// A critically damped edge return with angular frequency `omega` (rad/s), integrated exactly for
/// variable frame times.
pub(in crate::runtime) fn rebound_with(offset: f64, velocity: f32, target: f64, dt: f32, omega: f64) -> (f64, f32) {
    let dt = f64::from(dt);
    let displacement = offset - target;
    let b = f64::from(velocity) + omega * displacement;
    let decay = (-omega * dt).exp();
    (target + (displacement + b * dt) * decay, ((f64::from(velocity) - omega * b * dt) * decay) as f32)
}

/// Critically damped edge return at `TOUCH_REBOUND_OMEGA` (14.0 rad/s).
pub(in crate::runtime) fn rebound(offset: f64, velocity: f32, target: f64, dt: f32) -> (f64, f32) {
    rebound_with(offset, velocity, target, dt, TOUCH_REBOUND_OMEGA)
}

impl RuntimeCore {
    /// Returns `Some(CaughtScroll)` when viewport `id` on axis `horizontal` is actively coasting
    /// (`|v| >= CATCH_MOMENTUM_VEL`) or overscrolled/rebounding past `[0.0, max]`.
    fn caught_scroll_on(&self, id: NodeId, horizontal: bool) -> Option<CaughtScroll> {
        let st = self.scroll.scrolls.get(&id)?;
        let (v, offset, max) = if horizontal {
            let v = match st.x.motion {
                XMotion::Glide { v, snap: true, .. } => v,
                _ => st.x.coast(),
            };
            (v, st.x.offset, clamp_max(st.x.max))
        } else {
            let v = match st.mode {
                ScrollMode::Glide { v, to: GlideTo::Snap(_), .. } => v,
                _ => st.coast(),
            };
            (v, st.offset, clamp_max(st.max))
        };
        let velocity = if v.is_finite() { v } else { 0.0 };
        let overscrolled = offset.is_finite() && (offset < -CATCH_OVERSCROLL_EPS || offset > max + CATCH_OVERSCROLL_EPS);
        (velocity.abs() >= CATCH_MOMENTUM_VEL || overscrolled)
            .then_some(CaughtScroll { id, horizontal, velocity })
    }

    /// Converts a caught viewport's logical offset velocity (pt/s) into finger-coordinate
    /// velocity (screen `+x` right, `+y` down), matching `VelocityTrack` and `TouchEffect::Fling`
    /// across vertical, horizontal LTR, and horizontal RTL (`AxisScroll::toward`) viewports.
    pub(in crate::runtime) fn caught_finger_velocity(&self, caught: CaughtScroll) -> f32 {
        if !caught.velocity.is_finite() {
            return 0.0;
        }
        if caught.horizontal {
            self.scroll.scrolls.get(&caught.id)
                .map_or(-caught.velocity, |st| st.x.toward(f64::from(caught.velocity)) as f32)
        } else {
            -caught.velocity
        }
    }

    /// Unbanded pan origin for viewport `id` on axis `horizontal`, inverting `rubber_band` when
    /// overscrolled so resuming a caught rebound continues monotonically with zero backward snap.
    fn touch_pan_origin(&self, id: NodeId, horizontal: bool) -> Option<f64> {
        let rubber = self.allows_rubber_band(id, horizontal);
        self.scroll.scrolls.get(&id).map(|st| {
            let (offset, max) = if horizontal { (st.x.offset, st.x.max) } else { (st.offset, st.max) };
            if rubber { inv_rubber_band(offset, max) } else { offset }
        })
    }

    /// The innermost scroll viewport at `(x, y)` on `horizontal` eligible for a touch drag:
    /// either its content overflows (`max > 0.0`), or it opted into [`crate::El::always_bounce`]
    /// on that axis and its [`crate::OverscrollBehavior`] permits local rubber-banding.
    pub(in crate::runtime) fn touch_scroll_at_axis(
        &self,
        x: f32,
        y: f32,
        horizontal: bool,
    ) -> Option<NodeId> {
        let at = self.chain_start(x, y);
        self.scroll_in_chain(at, horizontal, |i, st| {
            let max = if horizontal { st.x.max } else { st.max };
            if max > 0.0 {
                return true;
            }
            let edges = &self.tree.nodes[i].scroll_edges;
            edges.always_bounce(horizontal) && edges.overscroll(horizontal).allows_rubber_band()
        })
    }

    /// A touch went down: it stops the momentum of the viewports under it and holds the
    /// vertical one until the pan picks its axis (`touch_scroll_pan`). A horizontal one still
    /// settling from an earlier touch (momentum or its edge return) holds where the finger
    /// caught it instead. Returns both the vertical viewport and any viewport caught mid-coast
    /// or mid-rebound before its motion is halted.
    pub(in crate::runtime) fn touch_scroll_start(&mut self, x: f32, y: f32) -> TouchScrollStart {
        let prev = self.pointer.touch_scroll();
        let across = self.touch_scroll_at_axis(x, y, true).and_then(|id| self.touch_pan_origin(id, true).map(|o| (id, o)));
        let vertical = self.touch_scroll_at_axis(x, y, false);
        if let Some(id) = vertical && let Some(st) = self.scroll.scrolls.get_mut(&id) {
            st.fold_slack();
        }
        let across_caught = across.and_then(|(id, _)| self.caught_scroll_on(id, true));
        let vertical_caught = vertical.and_then(|id| self.caught_scroll_on(id, false));
        let active_horizontal = matches!(
            (prev, across),
            (Some(t), Some((id, _))) if t.horizontal() && t.id() == id
        );
        let caught = if active_horizontal {
            across_caught.or(vertical_caught)
        } else {
            vertical_caught.or(across_caught)
        };
        if let Some(c) = caught && c.horizontal != active_horizontal {
            *self.pointer.touch_scroll_mut() = Some(TouchScroll::Coasting {
                id: c.id, horizontal: c.horizontal, touch_origin: true, curve: StretchCurve::Touch,
            });
        }
        let held = vertical.and_then(|id| self.touch_pan_origin(id, false).map(|o| (id, o)));
        self.step_touch(TouchEvent::Down { across, vertical: held });
        self.release_superseded_touch_scroll(prev);
        TouchScrollStart { vertical, caught }
    }

    /// The touch that went down at (x, y) started panning, mostly horizontally or not: a
    /// horizontal pan takes the innermost horizontal viewport there, and any other pan stays
    /// with the vertical one. Returns the viewport and whether it moves horizontally.
    pub(in crate::runtime) fn touch_scroll_pan(&mut self, x: f32, y: f32, horizontal: bool, vertical: Option<NodeId>) -> (Option<NodeId>, bool) {
        let prev = self.pointer.touch_scroll();
        let across = horizontal
            .then(|| self.touch_scroll_at_axis(x, y, true))
            .flatten()
            .and_then(|id| self.touch_pan_origin(id, true).map(|o| (id, o)));
        let held = vertical.and_then(|id| self.touch_pan_origin(id, false).map(|o| (id, o)));
        self.step_touch(TouchEvent::Pan { horizontal, across, vertical: held });
        self.release_superseded_touch_scroll(prev);
        match across {
            Some((id, _)) => (Some(id), true),
            None => (vertical, false),
        }
    }

    /// Clamps and halts a previously owned `TouchScroll` axis when a newer touch or axis lock
    /// replaces it so it is never left stranded overscrolled or coasting unmanaged.
    fn release_superseded_touch_scroll(&mut self, prev: Option<TouchScroll>) {
        let Some(p) = prev else { return };
        if self.pointer.touch_scroll().is_some_and(|c| c.id() == p.id() && c.horizontal() == p.horizontal()) {
            return;
        }
        let stick = !p.horizontal()
            && self.tree.node_index.get(&p.id())
                .and_then(|&i| self.tree.nodes[i].scroll)
                .is_some_and(|s| s.stick_bottom);
        if let Some(st) = self.scroll.scrolls.get_mut(&p.id()) {
            let (offset, max) = st.axis(p.horizontal());
            let hi = clamp_max(max);
            let before = *offset;
            let next = if before.is_finite() { before.clamp(0.0, hi) } else { 0.0 };
            let moved = !before.is_finite() || (next - before).abs() > 1e-6;
            *offset = next;
            if p.horizontal() {
                st.x.max = hi;
                st.x.motion = XMotion::Rest;
            } else {
                st.max = hi;
                st.land(stick);
            }
            st.clear_fling_axis(if p.horizontal() { 0 } else { 1 });
            if moved {
                st.note_source(crate::ScrollSource::EdgeReturn);
            }
        }
        self.snap_at_rest(p.id(), p.horizontal());
    }

    /// The pan moved `d` points along its axis from where the touch went down.
    pub(in crate::runtime) fn touch_scroll_move(&mut self, id: NodeId, d: f32) {
        self.step_touch(TouchEvent::Move { id, d });
    }

    /// The touch lifted from viewport `id` (None when it held none) with `velocity` along its
    /// axis. Whatever it held lets go, a viewport it caught without panning included.
    pub(in crate::runtime) fn touch_scroll_end(&mut self, id: Option<NodeId>, velocity: f32) {
        self.step_touch(TouchEvent::Up { id, velocity, touch_origin: true });
    }

    /// Phased trackpad fingers lifted from viewport `id` with `velocity` along its axis, using the
    /// default `1.0 pt/s` coast stop and snap-projection threshold instead of touchscreen `10.0 pt/s`.
    pub(in crate::runtime) fn trackpad_scroll_end(&mut self, id: Option<NodeId>, velocity: f32) {
        self.step_touch(TouchEvent::Up { id, velocity, touch_origin: false });
    }

    #[inline]
    fn is_touch_viewport_hidden(&self, id: NodeId) -> bool {
        self.tree.node_index.get(&id).is_some_and(|&i| self.tree.nodes[i].hidden())
    }

    /// Own the touched viewport's panned axis through momentum and its edge return. Other
    /// viewports use the native wheel path, including native clamping and stick-to-bottom.
    pub(in crate::runtime) fn step_touch_scroll(&mut self, id: NodeId, overflow: f64, dt: f32, horizontal: bool) -> Option<bool> {
        if self.is_touch_viewport_hidden(id) {
            return None;
        }
        let effects = step(self.pointer.touch_scroll_mut(), TouchEvent::Tick { id, horizontal, overflow, dt });
        self.apply_touch(effects)
    }

    /// Step the pan and carry out what the transition asked for.
    fn step_touch(&mut self, event: TouchEvent) {
        let effects = step(self.pointer.touch_scroll_mut(), event);
        let _ = self.apply_touch(effects);
    }

    /// Carry out what a touch transition asked for on the scroll viewports: the drag's and the
    /// coast's math lives here, and a coast reports whether its viewport is still moving.
    fn apply_touch(&mut self, effects: Effects<TouchEffect>) -> Option<bool> {
        let mut active = None;
        'effects: for effect in effects {
            match effect {
                TouchEffect::Halt(id) => {
                    let was_snap = self.scroll.scrolls.get_mut(&id).is_some_and(|st| {
                        let was_snap = matches!(st.mode, ScrollMode::Glide { to: GlideTo::Snap(_), .. });
                        if was_snap { sanitize_axis(st, false); }
                        st.halt();
                        st.clear_fling_axis(1);
                        was_snap
                    });
                    self.cancel_glide_reveal_for(id);
                    if was_snap && !self.pointer.touch_scroll().is_some_and(|t| t.id() == id && !t.horizontal()) {
                        self.snap_at_rest(id, false);
                    }
                }
                TouchEffect::StopAcross(id) => {
                    let was_snap = if let Some(st) = self.scroll.scrolls.get_mut(&id)
                        && (matches!(st.x.motion, XMotion::Momentum(_) | XMotion::Wheel(_) | XMotion::Glide { snap: true, .. })
                            || st.coast_elastic[0]
                            || st.fling_snap[0])
                    {
                        let was_snap = matches!(st.x.motion, XMotion::Glide { snap: true, .. });
                        if was_snap { sanitize_axis(st, true); }
                        st.x.motion = XMotion::Rest;
                        st.clear_fling_axis(0);
                        was_snap
                    } else {
                        false
                    };
                    if was_snap && !self.pointer.touch_scroll().is_some_and(|t| t.id() == id && t.horizontal()) {
                        self.snap_at_rest(id, true);
                    }
                }
                TouchEffect::Fling { id, horizontal, velocity, touch_origin } => {
                    if self.is_touch_viewport_hidden(id) { continue; }
                    let clean_v = if velocity.is_finite() { velocity.clamp(-8000.0, 8000.0) } else { 0.0 };
                    let clamped = f64::from(clean_v);
                    let Some((offset_vel, off, max)) = self.scroll.scrolls.get_mut(&id).map(|st| {
                        let (off, max) = sanitize_axis(st, horizontal);
                        (if horizontal { st.x.toward(clamped) as f32 } else { -clamped as f32 }, off, max)
                    }) else { continue };
                    let at_wall = !self.allows_rubber_band(id, horizontal)
                        && ((off <= 0.0 && offset_vel < 0.0) || (off >= max && offset_vel > 0.0));
                    if at_wall {
                        if !horizontal {
                            let stick = self.tree.node_index.get(&id)
                                .and_then(|&i| self.tree.nodes[i].scroll)
                                .is_some_and(|s| s.stick_bottom);
                            if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                                st.land(stick);
                            }
                        } else if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                            st.x.motion = XMotion::Rest;
                        }
                        *self.pointer.touch_scroll_mut() = None;
                        self.snap_at_rest(id, horizontal);
                        continue;
                    }
                    if self.start_snap_fling_with_stop(id, horizontal, offset_vel, coast_stop_vel(touch_origin), false) {
                        *self.pointer.touch_scroll_mut() = None;
                        continue;
                    }
                    if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                        if horizontal { st.x.set_coast(offset_vel) } else { st.mode = st.mode.to_momentum(offset_vel) }
                    }
                }
                TouchEffect::Pan { id, origin, horizontal, d } => {
                    if self.is_touch_viewport_hidden(id) || !d.is_finite() || !origin.is_finite() { continue; }
                    let curve = self.pointer.touch_scroll().map_or(StretchCurve::Touch, TouchScroll::curve);
                    let allow_rubber = self.allows_rubber_band(id, horizontal);
                    let (track_hand, now) = (self.tracks_hand_scroll_hover(), self.now_clock());
                    let Some(st) = self.scroll.scrolls.get_mut(&id) else { continue };
                    let toward = if horizontal { st.x.toward(f64::from(d)) } else { -f64::from(d) };
                    let (offset, max) = st.axis(horizontal);
                    let max = clamp_max(max);
                    let before = *offset;
                    let raw = origin + toward;
                    let clamped = raw.clamp(0.0, max);
                    *offset = if allow_rubber { curve.stretch(raw, max) } else { clamped };
                    let moved = !before.is_finite() || (*offset - before).abs() > 1e-6;
                    let axis = if horizontal { 0 } else { 1 };
                    st.clear_fling_axis(axis);
                    if !horizontal { st.mode = st.mode.to_rest(); }
                    st.moved();
                    if moved {
                        st.note_source(crate::ScrollSource::Direct);
                    }
                    if moved && track_hand {
                        self.note_hand_scroll_step(id, now);
                    }
                    if !horizontal { self.cancel_glide_reveal_for(id); }
                    self.scroll_cancels_press(id);
                    if !allow_rubber && (clamped - raw).abs() > 1e-6 {
                        self.step_touch(TouchEvent::AnchorShift { id, horizontal, delta: clamped - raw });
                    }
                }
                TouchEffect::Hold { id, horizontal, overflow } => {
                    if self.is_touch_viewport_hidden(id) { continue; }
                    let curve = self.pointer.touch_scroll().map_or(StretchCurve::Touch, TouchScroll::curve);
                    let allow_rubber = self.allows_rubber_band(id, horizontal);
                    let trackpad_hold = self.scroll.trackpad_state().holds_viewport(id, horizontal, self.pointer.touch_scroll());
                    let correction = {
                        let Some(st) = self.scroll.scrolls.get_mut(&id) else { continue };
                        let (offset, old_max) = st.axis(horizontal);
                        let old_max = clamp_max(old_max);
                        let max = clamp_max(overflow);
                        if !offset.is_finite() {
                            *offset = 0.0;
                        }
                        let old_raw = curve.inv_stretch(*offset, old_max);
                        // Direct finger drag stays rubber-banded under reduced motion so
                        // pull-to-refresh still sees overscroll; trackpad holds, per-viewport
                        // `OverscrollBehavior::None`, and deliberate settle cuts clamp while held.
                        if self.settled || !allow_rubber || (self.reduced_motion && trackpad_hold) {
                            *offset = offset.clamp(0.0, max);
                        }
                        // Bounds can expand or shrink past the elastic edge mid-drag. Rebase the
                        // raw pan origin so the next move continues from the held offset.
                        let correction = curve.inv_stretch(*offset, max) - old_raw;
                        if horizontal { st.x.max = max; } else { st.max = max; }
                        let _ = mode::step(&mut st.mode, ModeEvent::Hold);
                        correction
                    };
                    if correction.is_finite() && correction.abs() > 1e-6 {
                        self.step_touch(TouchEvent::AnchorShift { id, horizontal, delta: correction });
                    }
                    active = Some(false);
                }
                TouchEffect::Coast { id, horizontal, overflow, dt, touch_origin } => {
                    if self.is_touch_viewport_hidden(id) { continue; }
                    let curve = self.pointer.touch_scroll().map_or(StretchCurve::Touch, TouchScroll::curve);
                    let allow_rubber = self.allows_rubber_band(id, horizontal);
                    let (track_hand, now) = (self.tracks_hand_scroll_hover(), self.clock);
                    let (moving, hand_stepped) = 'coast: {
                        let Some(st) = self.scroll.scrolls.get_mut(&id) else { continue 'effects };
                        let max = clamp_max(overflow);
                        if horizontal { st.x.max = max; } else { st.max = max; }
                        let raw_v = if horizontal { st.x.coast() } else { st.coast() };
                        let mut v = if raw_v.is_finite() { raw_v } else { 0.0 };
                        let v0 = v;
                        let (offset, _) = st.axis(horizontal);
                        if !offset.is_finite() {
                            *offset = 0.0;
                        }
                        let before = *offset;
                        let edge = offset.clamp(0.0, max);
                        if curve != StretchCurve::HostTrackpad {
                            let (v, moving, source, moved) = scroll_fling::step_elastic_coast_with_stop(
                                offset,
                                v0,
                                max,
                                dt,
                                allow_rubber,
                                self.reduced_motion || self.settled,
                                scroll_fling::CoastBrake::Touch,
                                coast_stop_vel(touch_origin),
                            );
                            let was_moving = v0.abs() > 1.0 || before != edge || moving;
                            let _ = mode::step(&mut st.mode, ModeEvent::Coast { moving: was_moving, source });
                            if horizontal { st.x.set_coast(v); } else if v != 0.0 { st.mode = st.mode.to_momentum(v); } else { st.halt(); }
                            break 'coast (moving, moved && track_hand && dt > 0.0);
                        }
                        let host_impact = curve == StretchCurve::HostTrackpad
                            && ((*offset == 0.0 && v < 0.0) || (*offset == max && v > 0.0));
                        let source = if self.reduced_motion || self.settled {
                            *offset = edge;
                            v = 0.0;
                            if (*offset - before).abs() > 1e-6 { crate::ScrollSource::EdgeReturn } else { crate::ScrollSource::None }
                        } else if *offset != edge || host_impact {
                            if allow_rubber {
                                let prev_disp = *offset - edge;
                                (*offset, v) = rebound_with(*offset, v, edge, dt, curve.rebound_omega());
                                let disp = *offset - edge;
                                let settled = match curve {
                                    StretchCurve::Touch => disp.abs() < 0.1 && v.abs() < 1.0,
                                    StretchCurve::HostTrackpad => {
                                        (prev_disp != 0.0 && prev_disp * disp <= 0.0)
                                            || (disp.abs() < 0.1
                                                && disp * f64::from(v) <= 0.0
                                                && !(host_impact && dt == 0.0))
                                    }
                                };
                                if settled { *offset = edge; v = 0.0; }
                            } else {
                                *offset = edge;
                                v = 0.0;
                            }
                            if dt > 0.0 || (*offset - before).abs() > 1e-6 || host_impact {
                                crate::ScrollSource::EdgeReturn
                            } else {
                                crate::ScrollSource::None
                            }
                        } else {
                            v = 0.0;
                            crate::ScrollSource::None
                        };
                        let moved = (*offset - before).abs() > 1e-6;
                        let moving = v.abs() > 1.0 || *offset < 0.0 || *offset > max || (host_impact && v != 0.0);
                        let _ = mode::step(&mut st.mode, ModeEvent::Coast { moving: v0.abs() > 1.0 || before != edge || (host_impact && v0 != 0.0), source });
                        if horizontal { st.x.set_coast(v); } else if v != 0.0 { st.mode = st.mode.to_momentum(v); } else { st.halt(); }
                        (moving, moved && track_hand && dt > 0.0)
                    };
                    if hand_stepped {
                        self.note_hand_scroll_frame(id, now);
                    }
                    self.step_touch(TouchEvent::Settled { moving });
                    if moving && self.paint.has_active_retained_layers() {
                        self.request_lazy_pose_arm_for_touch_coast(id);
                    }
                    active = Some(moving);
                }
            }
        }
        active
    }
}

#[cfg(test)]
#[path = "touch_tests.rs"]
mod tests;
