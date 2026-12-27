//! Pure touchscreen contact state machine (`rune::machine`): tracks single-finger
//! tap/drag/pan/window-drag/long-press alongside two-finger pinch recognition and quiescent
//! post-pinch handling.
//!
//! `step_touch` is plain data in and `Effects<TouchEffect>` out; `runtime/input/touch.rs`
//! queries read-only hit-test facts, feeds `TouchInput`, and carries out the returned effects.
//! Thresholds follow Chromium `ScaleGestureDetector` / Android `ViewConfiguration`
//! (`SPAN_SLOP = 2 * TOUCH_SLOP = 16 pt`, `MIN_SPAN = 16 pt`) with slop subtracted on activation
//! so the first `Moved` delta has no initial jump.
use rune_motion::NodeId;

use crate::GesturePhase;
use crate::machine::Effects;

#[doc(hidden)] pub mod two_finger;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use two_finger::PinchChannel;
#[doc(hidden)] pub use two_finger::{TwoFinger, TwoFingerTargets};
use two_finger::{step_post_pinch_move, step_two_finger_cancel, step_two_finger_end, step_two_finger_move};

/// How far (points) a single finger travels before its touch is a drag or a pan, not a tap.
#[doc(hidden)] pub const TOUCH_SLOP: f32 = 8.0;
/// Midpoint travel (points) before a two-finger pan emits `Began` (subtracted on activation).
#[doc(hidden)] pub const PAN_SLOP: f32 = TOUCH_SLOP;
/// Span change (points) two fingers travel before a pinch emits `Began` (Chromium/Android
/// `span_slop = 2 * touch_slop`). Subtracted on activation so the first `Moved` does not jump.
#[doc(hidden)] pub const SPAN_SLOP: f32 = TOUCH_SLOP * 2.0;
/// Safety floor (points) for active pinch span ratios and minimum span for touch rotation so
/// coincident or collapsing fingers never divide by zero or produce spurious angles.
#[doc(hidden)] pub const MIN_SPAN: f32 = 16.0;
/// Angular turn (degrees) before two-finger rotation emits `Began` (subtracted on activation).
#[doc(hidden)] pub const ROTATE_SLOP_DEG: f32 = 8.0;
/// Minimum finger release velocity (pt/s) required to launch momentum coasting on touch lift,
/// matching iOS `UIScrollView`'s ~250 pt/s deliberate-fling floor so slow positioning drags stop
/// cleanly where the finger lifts.
#[doc(hidden)] pub const TOUCH_MIN_FLING_VEL: f32 = 250.0;
/// Minimum deliberate fling velocity (pt/s) needed to chain momentum from a caught coasting
/// viewport onto a subsequent same-direction fling. Slow drags stay unboosted.
#[doc(hidden)] pub const FLING_BOOST_MIN_VEL: f32 = TOUCH_MIN_FLING_VEL;
/// Maximum elapsed time (seconds) from catching a coasting viewport to lifting the finger for
/// sequential fling momentum chaining to apply.
#[doc(hidden)] pub const FLING_BOOST_WINDOW_SECS: f64 = 0.45;
/// Fraction of the caught viewport's velocity added to a rapid same-direction fling.
#[doc(hidden)] pub const FLING_BOOST_FACTOR: f32 = 0.5;
/// Maximum fling velocity (pt/s), matching `TouchEffect::Fling` and `VelocityTrack`.
#[doc(hidden)] pub const MAX_FLING_VELOCITY: f32 = 8000.0;

/// Momentum carried from a `Mode::Caught` touch into a same-viewport, same-axis `Mode::Pan` so
/// rapid sequential same-direction flings chain velocity like iOS `UIScrollView`.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct FlingBoost {
    /// Caught viewport's signed velocity in finger coordinates (`+x` right, `+y` down).
    #[doc(hidden)] pub vel: f32,
    /// Event timestamp (`origin_time`) when the finger caught the viewport.
    #[doc(hidden)] pub at: f64,
}

/// How a `Mode::Pan` began, encoding both whether `press_down` ran and any momentum carried from
/// a caught coasting viewport so illegal `(pressed, boost)` combinations cannot be represented.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum PanOrigin {
    /// Entered from `Mode::Pending`: `press_down` ran and must be released on lift.
    Pressed,
    /// Entered from `Mode::Caught` or `Mode::MultiPending`: no active press remains, so lift
    /// emits `PointerLeave` (never `PointerUp` or `note_button_up`) and applies `FlingBoost` on
    /// rapid same-axis flings when carried from `Mode::Caught`.
    Caught(Option<FlingBoost>),
}

/// One active finger on a touchscreen: its platform id and latest window-point position.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct Contact {
    #[doc(hidden)] pub id: u64,
    #[doc(hidden)] pub pos: (f32, f32),
}

const MAX_EXTRA_CONTACTS: usize = 12;

/// Inline set of additional active touch finger IDs beyond the tracked primary finger so
/// multi-touch suppression and `touching()` stay active until every finger lifts. One reserved
/// slot (`MAX_EXTRA_CONTACTS + 1`) keeps a snapshotted primary distinct alongside 12 extras, and
/// `overflow` stores exact IDs beyond that so stray lifts cannot exit [`TouchState::Draining`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct ExtraContacts {
    ids: [u64; MAX_EXTRA_CONTACTS + 1],
    len: u8,
    #[allow(clippy::box_collection, reason = "8-byte cold spill avoids widening ExtraContacts for <= 13 contacts")]
    overflow: Option<Box<Vec<u64>>>,
}

impl ExtraContacts {
    #[inline]
    #[doc(hidden)] pub fn is_empty(&self) -> bool { self.len == 0 && self.overflow.is_none() }

    #[inline]
    #[doc(hidden)] pub fn insert(&mut self, id: u64) { self.insert_within(id, MAX_EXTRA_CONTACTS); }

    /// Inserts into full inline capacity (including the slot reserved for a snapshotted primary).
    #[inline]
    #[doc(hidden)] pub fn insert_draining(&mut self, id: u64) { self.insert_within(id, MAX_EXTRA_CONTACTS + 1); }

    #[inline]
    fn insert_within(&mut self, id: u64, cap: usize) {
        let len = usize::from(self.len);
        if self.ids[..len].contains(&id) || self.overflow.as_deref().is_some_and(|v| v.contains(&id)) { return; }
        if len < cap { self.ids[len] = id; self.len += 1; return; }
        self.overflow.get_or_insert_default().push(id);
    }

    #[inline]
    #[doc(hidden)] pub fn remove(&mut self, id: u64) -> bool {
        let len = usize::from(self.len);
        if let Some(pos) = self.ids[..len].iter().position(|&x| x == id) {
            let last = len - 1;
            self.ids[pos] = self.ids[last];
            self.ids[last] = 0;
            self.len -= 1;
            return true;
        }
        let Some(ov) = self.overflow.as_deref_mut() else { return false };
        let Some(pos) = ov.iter().position(|&x| x == id) else { return false };
        ov.swap_remove(pos);
        if ov.is_empty() { self.overflow = None; }
        true
    }
}

/// Phase of a single active finger.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum Mode {
    /// Still within `TOUCH_SLOP`: lifting here is a tap. `scroll` is the vertical viewport
    /// under the finger, held until the pan picks its axis; `edge` holds the innermost matching
    /// `El::on_edge_drag` claimant for each physical edge whose zone the finger landed in;
    /// `tap_focus` records whether lifting as a tap should commit deferred focus and selection.
    Pending { scroll: Option<NodeId>, edge: super::edge_drag::EdgeCandidates, tap_focus: bool },
    /// A second finger landed while `Mode::Pending` with no two-finger gesture handler under the
    /// midpoint: single-finger press, tap, edge-swipe candidate, and long-press hold were
    /// cancelled, while `scroll` stays alive so moving past `TOUCH_SLOP` still pans a scroll
    /// viewport without firing a tap, context menu, drag claim, or text selection.
    MultiPending { scroll: Option<NodeId> },
    /// Landed on an actively coasting or rebounding viewport and halted it without pressing the
    /// content underneath: lifting within `TOUCH_SLOP` settles the viewport with zero click or
    /// focus change, while moving past `TOUCH_SLOP` resolves edge swipes, perpendicular
    /// `claims_drag_axis` ancestors, or pans (carrying `caught_vel` for rapid fling chaining).
    Caught {
        scroll: Option<NodeId>,
        edge: super::edge_drag::EdgeCandidates,
        caught_id: NodeId,
        caught_horizontal: bool,
        /// Caught viewport's signed velocity at touch-down in finger coordinates (`+x` right,
        /// `+y` down), matching `VelocityTrack` and `TouchEffect::Fling`.
        caught_vel: f32,
    },
    /// Landed on a bare `.window_drag()` region and still within `TOUCH_SLOP`: holds the drag
    /// until the finger moves past the slop, so taps, double-taps and long presses still work.
    WindowDragPending,
    /// Crossed `TOUCH_SLOP` on a bare `.window_drag()` region and emitted `TitlebarAction::Drag`
    /// (or immediately triggered `TitlebarAction::DoubleClick`): moves and release do nothing.
    WindowDragging,
    /// It drags the element it pressed (or a claiming `claims_drag_axis` ancestor).
    Drag,
    /// An `El::on_edge_drag` element claimed it: any press under it was already let go.
    Edge { node: NodeId, edge: crate::SwipeEdge },
    /// An active edge drag or axis-constrained press was cancelled mid-touch (Escape, unmount,
    /// focus loss, modal, or `cancel_pointer`): moves emit nothing and release returns to `Idle`.
    Cancelled,
    /// A `Mode::Caught` touch crossed `TOUCH_SLOP` onto an axis with no scroll target or drag
    /// claim: moves emit nothing and release emits `PointerLeave` without touching button state.
    Absorbed,
    /// It pans viewport `scroll` along one axis. `origin` records whether `press_down` ran or
    /// the pan resumed from `Mode::Caught` (with optional `FlingBoost`).
    Pan { scroll: NodeId, horizontal: bool, origin: PanOrigin },
    /// A long press opened the menu under it: it lifts on nothing unless the finger drags past
    /// `TOUCH_SLOP` after selecting text, transitioning into `Mode::SelectDrag`.
    Menu,
    /// A long press selected text and the finger kept dragging past `TOUCH_SLOP` to widen or
    /// narrow the selection across words, lines, and selection groups.
    SelectDrag,
}

impl Mode {
    /// The viewport the touch holds: the one it pans, caught, or while pending the one under it.
    #[doc(hidden)] pub fn scroll(self) -> Option<NodeId> {
        match self {
            Mode::Pending { scroll, .. } | Mode::MultiPending { scroll } => scroll,
            Mode::Caught { caught_id, .. } => Some(caught_id),
            Mode::Pan { scroll, .. } => Some(scroll),
            Mode::WindowDragPending
            | Mode::WindowDragging
            | Mode::Drag
            | Mode::Edge { .. }
            | Mode::Cancelled
            | Mode::Absorbed
            | Mode::Menu
            | Mode::SelectDrag => None,
        }
    }

    #[doc(hidden)] pub fn horizontal(self) -> bool {
        matches!(self, Mode::Pan { horizontal: true, .. } | Mode::Caught { caught_horizontal: true, .. })
    }

    #[doc(hidden)] pub fn hold_eligible(self) -> bool { matches!(self, Mode::Pending { .. } | Mode::WindowDragPending) }

    /// Whether this touch called `press_down` (or started a paired primary drag via `ClaimDrag`),
    /// so exit/cancel must release or cancel primary button/press state rather than only leaving.
    #[doc(hidden)] pub fn has_press(self) -> bool {
        !matches!(
            self,
            Mode::MultiPending { .. }
                | Mode::Caught { .. }
                | Mode::Pan { origin: PanOrigin::Caught(_), .. }
                | Mode::Absorbed
        )
    }

    /// Whether a second finger landing may hand this touch off into a two-finger gesture.
    /// Active (or cancelled/absorbed) edge swipes ignore a second finger so a stray contact cannot
    /// abort a back/drawer drag; an unclaimed `Pending`/`Caught` edge candidate is discarded on pinch.
    #[doc(hidden)] pub fn pinch_eligible(self) -> bool {
        !matches!(
            self,
            Mode::WindowDragging | Mode::Edge { .. } | Mode::Cancelled | Mode::Absorbed | Mode::Menu | Mode::SelectDrag
        )
    }
}

/// A single tracked finger and its pan-velocity history.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct Finger {
    #[doc(hidden)] pub id: u64,
    #[doc(hidden)] pub origin: (f32, f32),
    /// Event timestamp when the finger went down (`StartSingle`).
    #[doc(hidden)] pub origin_time: f64,
    /// Latest window-point position, used as the anchor if a second finger joins.
    #[doc(hidden)] pub pos: (f32, f32),
    /// Timestamp of the latest down or move event.
    #[doc(hidden)] pub at: f64,
    /// Rolling window of `(time, travel)` along the pan's axis (vertical until a pan picks horizontal).
    #[doc(hidden)] pub vel: crate::runtime::scroll_trackpad::VelocityTrack,
    #[doc(hidden)] pub mode: Mode,
    /// Additional active finger IDs currently down alongside this primary finger.
    #[doc(hidden)] pub extra: ExtraContacts,
}

/// Whole touchscreen contact lifecycle, stepped by [`step_touch`].
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum TouchState {
    #[default]
    Idle,
    Single(Finger),
    TwoFinger(TwoFinger),
    /// One finger remaining down after a two-finger gesture ended: keeps `touching()` true,
    /// emits no tap/drag/pan/fling on moves or release, and allows a returning second finger to
    /// begin a fresh two-finger gesture (pinch-ratcheting).
    PostPinch(Contact),
    /// Extra finger(s) still down after the primary finger lifted first: keeps `touching()` and
    /// `suppresses_activation()` true and absorbs further touches until every finger lifts.
    Draining(ExtraContacts),
}

impl TouchState {
    #[inline]
    #[doc(hidden)] pub fn is_active(&self) -> bool { !matches!(self, Self::Idle) }

    #[inline]
    #[doc(hidden)] pub fn single(&self) -> Option<&Finger> {
        match self {
            Self::Single(f) => Some(f),
            Self::Idle | Self::TwoFinger(_) | Self::PostPinch(_) | Self::Draining(_) => None,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn in_menu(&self) -> bool { matches!(self, Self::Single(f) if f.mode == Mode::Menu) }

    #[inline]
    #[doc(hidden)] pub fn in_select_drag(&self) -> bool { matches!(self, Self::Single(f) if f.mode == Mode::SelectDrag) }

    /// Whether a touch gesture has crossed `TOUCH_SLOP` into active scrolling pan, drag,
    /// edge-swipe, text-selection drag, or two-finger pinch/pan (false while pending within slop).
    #[cfg_attr(not(any(target_os = "android", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn is_active_gesture(&self) -> bool {
        match self {
            Self::Single(f) => matches!(
                f.mode,
                Mode::Pan { .. } | Mode::Drag | Mode::Edge { .. } | Mode::SelectDrag
            ),
            Self::TwoFinger(_) => true,
            Self::Idle | Self::PostPinch(_) | Self::Draining(_) => false,
        }
    }

    /// Whether lifting the current touch must suppress web DOM focus activation: a long-press
    /// menu (`Mode::Menu`), a hold-drag text selection (`Mode::SelectDrag`), a touch that caught
    /// a coasting/rebounding viewport without pressing, a pending press cancelled by a second
    /// finger, or remaining fingers draining after multi-touch.
    #[inline]
    #[doc(hidden)] pub fn suppresses_activation(&self) -> bool {
        matches!(
            self,
            Self::Single(f) if matches!(f.mode, Mode::Menu | Mode::SelectDrag) || !f.mode.has_press()
        ) || matches!(self, Self::Draining(_) | Self::PostPinch(_))
    }

    #[inline]
    #[doc(hidden)] pub fn hold_eligible(&self) -> bool { matches!(self, Self::Single(f) if f.mode.hold_eligible()) }

    #[doc(hidden)] pub fn cancel_all(&mut self) -> Effects<TouchEffect> {
        match std::mem::take(self) {
            Self::Single(f) => { let (pos, at) = (f.pos, f.at); step_single_end(f, pos, at, true) }
            Self::TwoFinger(tf) => step_two_finger_cancel(tf),
            Self::Idle | Self::PostPinch(_) | Self::Draining(_) => Effects::none(),
        }
    }

    /// If a newly landed finger `id` at `pos` is eligible to enter a two-finger gesture from
    /// this state, returns the initial midpoint to query handlers at.
    #[inline]
    #[doc(hidden)] pub fn second_down_midpoint(&self, id: u64, pos: (f32, f32)) -> Option<(f32, f32)> {
        match self {
            Self::Single(f) if f.id != id && f.mode.pinch_eligible() => Some(midpoint(f.pos, pos)),
            Self::PostPinch(c) if c.id != id => Some(midpoint(c.pos, pos)),
            Self::Idle | Self::Single(_) | Self::TwoFinger(_) | Self::PostPinch(_) | Self::Draining(_) => None,
        }
    }

    /// If a move of finger `id` to `pos` crosses `TOUCH_SLOP` out of `Mode::Pending`,
    /// `Mode::MultiPending`, or `Mode::Caught`, returns `(origin, horizontal_bias, vertical_scroll)`
    /// so the caller can supply read-only `SlopResolution` facts to `TouchInput::Move`.
    #[inline]
    #[doc(hidden)] pub fn single_slop_query(&self, id: u64, pos: (f32, f32)) -> Option<((f32, f32), bool, Option<NodeId>)> {
        let Self::Single(f) = self else { return None };
        if f.id != id { return None; }
        let (scroll, edge) = match f.mode {
            Mode::Pending { scroll, edge, .. } | Mode::Caught { scroll, edge, .. } => (scroll, edge),
            Mode::MultiPending { scroll } => (scroll, [None; 4]),
            _ => return None,
        };
        let (dx, dy) = (pos.0 - f.origin.0, pos.1 - f.origin.1);
        if dx.hypot(dy) <= TOUCH_SLOP { return None; }
        if super::edge_drag::moves_away_edge(dx, dy).is_some_and(|e| edge[e.index()].is_some()) {
            return None;
        }
        Some((f.origin, dx.abs() > dy.abs(), scroll))
    }

    /// Whether finger `id` is in `Mode::Menu` and has moved past `TOUCH_SLOP` from its hold
    /// origin so `touch.rs` can supply `SlopResolution::select_drag`.
    #[inline]
    #[doc(hidden)] pub fn single_menu_select_query(&self, id: u64, pos: (f32, f32)) -> bool {
        let Self::Single(f) = self else { return false };
        f.id == id && f.mode == Mode::Menu && (pos.0 - f.origin.0).hypot(pos.1 - f.origin.1) > TOUCH_SLOP
    }
}

/// Read-only facts queried by `touch.rs` when a finger crosses `TOUCH_SLOP`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct SlopResolution {
    #[doc(hidden)] pub press_drags: bool,
    #[doc(hidden)] pub drag_axis: Option<bool>,
    #[doc(hidden)] pub across: Option<NodeId>,
    #[doc(hidden)] pub claim: Option<NodeId>,
    #[doc(hidden)] pub select_drag: bool,
}

/// Events fed into [`step_touch`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum TouchInput {
    StartSingle { id: u64, pos: (f32, f32), time: f64, mode: Mode },
    SecondDown { id: u64, pos: (f32, f32), targets: TwoFingerTargets },
    Move { id: u64, pos: (f32, f32), time: f64, slop: Option<SlopResolution> },
    End { id: u64, pos: (f32, f32), time: f64, cancelled: bool },
    HoldFired { lift_drag: bool, secondary: bool },
    CancelEdge,
}

/// Side effects requested by [`step_touch`] and executed by `touch.rs` in order.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum TouchEffect {
    CancelHold,
    StartWindowDrag,
    ClearTitlebar,
    BeginPan { origin: (f32, f32), horizontal: bool, vertical: Option<NodeId> },
    PanMove { scroll: NodeId, along: f32 },
    EndScroll { scroll: Option<NodeId>, velocity: f32 },
    BeginTouchSelectionDrag { origin: (f32, f32) },
    CommitTap((f32, f32)),
    CommitWindowDragTap { origin: (f32, f32) },
    PointerMove((f32, f32)),
    PointerUp((f32, f32)),
    PointerLeave,
    ReleaseWithoutClick,
    ClaimDrag { node: NodeId, horizontal: bool, origin: (f32, f32) },
    CancelDrag,
    CancelPointer,
    EdgeDrag { node: NodeId, edge: crate::SwipeEdge, phase: crate::Phase, origin: (f32, f32), pos: (f32, f32), cancelled: bool },
    CommitHold { origin: (f32, f32) },
    BeginHoldSelectionDrag,
    MoveHoldSelectionDrag((f32, f32)),
    EndHoldSelectionDrag { pos: (f32, f32), cancelled: bool },
    EmitTouchWheel { dx: f32, dy: f32, mid: (f32, f32), hit: (f32, f32), phase: GesturePhase, cancelled: bool },
    EmitMagnify { delta: f32, mid: (f32, f32), hit: (f32, f32), phase: GesturePhase, cancelled: bool },
    EmitRotate { degrees: f32, mid: (f32, f32), hit: (f32, f32), phase: GesturePhase, cancelled: bool },
}

#[inline]
#[doc(hidden)] pub fn midpoint(a: (f32, f32), b: (f32, f32)) -> (f32, f32) {
    ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5)
}

#[inline]
#[doc(hidden)] pub fn span(a: (f32, f32), b: (f32, f32)) -> f32 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

/// Angle of the vector from `a` to `b` in degrees, positive counterclockwise in screen
/// coordinates (`+x` right, `+y` down).
#[inline]
#[doc(hidden)] pub fn finger_angle_deg(a: (f32, f32), b: (f32, f32)) -> f32 {
    (-(b.1 - a.1)).atan2(b.0 - a.0).to_degrees()
}

/// Wraps an angular delta in degrees into `(-180.0, 180.0]`.
#[inline]
#[doc(hidden)] pub fn wrap_deg(deg: f32) -> f32 {
    if !deg.is_finite() { return 0.0; }
    let r = (deg + 180.0).rem_euclid(360.0) - 180.0;
    if r == -180.0 { 180.0 } else { r }
}

/// Pure transition function for touchscreen contact state.
#[doc(hidden)] pub fn step_touch(state: &mut TouchState, input: TouchInput) -> Effects<TouchEffect> {
    match (std::mem::take(state), input) {
        (TouchState::Idle, TouchInput::StartSingle { id, pos, time, mode }) => {
            let vel = crate::runtime::scroll_trackpad::VelocityTrack::new(time, 0.0);
            *state = TouchState::Single(Finger {
                id,
                origin: pos,
                origin_time: time,
                pos,
                at: time,
                vel,
                mode,
                extra: ExtraContacts::default(),
            });
            Effects::none()
        }
        (TouchState::Single(f), TouchInput::SecondDown { id, pos, targets })
            if f.id != id && f.mode.pinch_eligible() && targets.any() =>
        {
            *state = TouchState::TwoFinger(TwoFinger::new(Contact { id: f.id, pos: f.pos }, Contact { id, pos }, targets));
            let mut effects = Effects::none();
            effects.push(TouchEffect::CancelHold);
            effects.push(TouchEffect::EndScroll { scroll: f.mode.scroll(), velocity: 0.0 });
            effects.push(if f.mode.has_press() { TouchEffect::CancelPointer } else { TouchEffect::PointerLeave });
            effects
        }
        (TouchState::Single(mut f), TouchInput::SecondDown { id, targets, .. })
            if f.id != id && (!f.mode.pinch_eligible() || !targets.any()) =>
        {
            f.extra.insert(id);
            match f.mode {
                Mode::Pending { scroll, .. } => {
                    f.mode = Mode::MultiPending { scroll };
                    *state = TouchState::Single(f);
                    Effects::two(TouchEffect::CancelHold, TouchEffect::CancelPointer)
                }
                Mode::WindowDragPending => {
                    f.mode = Mode::Absorbed;
                    *state = TouchState::Single(f);
                    let mut effects = Effects::two(TouchEffect::CancelHold, TouchEffect::ClearTitlebar);
                    effects.push(TouchEffect::CancelPointer);
                    effects
                }
                Mode::MultiPending { .. }
                | Mode::Caught { .. }
                | Mode::WindowDragging
                | Mode::Drag
                | Mode::Edge { .. }
                | Mode::Cancelled
                | Mode::Absorbed
                | Mode::Pan { .. }
                | Mode::Menu
                | Mode::SelectDrag => {
                    *state = TouchState::Single(f);
                    Effects::none()
                }
            }
        }
        (TouchState::PostPinch(c), TouchInput::SecondDown { id, pos, targets })
            if c.id != id && targets.any() =>
        {
            *state = TouchState::TwoFinger(TwoFinger::new(c, Contact { id, pos }, targets));
            Effects::none()
        }
        (TouchState::Draining(mut extra), TouchInput::SecondDown { id, .. }) => {
            extra.insert_draining(id);
            *state = TouchState::Draining(extra);
            Effects::none()
        }
        (TouchState::Single(mut f), TouchInput::Move { id, pos, time, slop }) if f.id == id => {
            let effects = step_single_move(&mut f, pos, time, slop);
            *state = TouchState::Single(f);
            effects
        }
        (TouchState::TwoFinger(mut tf), TouchInput::Move { id, pos, time, .. }) => {
            let effects = step_two_finger_move(&mut tf, id, pos, time);
            *state = TouchState::TwoFinger(tf);
            effects
        }
        (TouchState::PostPinch(mut c), TouchInput::Move { id, pos, .. }) => {
            let effects = step_post_pinch_move(&mut c, id, pos);
            *state = TouchState::PostPinch(c);
            effects
        }
        (TouchState::Single(mut f), TouchInput::End { id, pos, time, cancelled }) if f.id == id => {
            *state = if f.extra.is_empty() { TouchState::Idle } else { TouchState::Draining(std::mem::take(&mut f.extra)) };
            step_single_end(f, pos, time, cancelled)
        }
        (TouchState::Single(mut f), TouchInput::End { id, .. }) if f.id != id => {
            f.extra.remove(id);
            *state = TouchState::Single(f);
            Effects::none()
        }
        (TouchState::TwoFinger(tf), TouchInput::End { id, pos, time, cancelled }) => {
            if let Some((remaining, effects)) = step_two_finger_end(tf, id, pos, time, cancelled) {
                *state = TouchState::PostPinch(remaining);
                effects
            } else {
                *state = TouchState::TwoFinger(tf);
                Effects::none()
            }
        }
        (TouchState::PostPinch(c), TouchInput::End { id, .. }) if c.id == id => {
            *state = TouchState::Idle;
            Effects::none()
        }
        (TouchState::Draining(mut extra), TouchInput::End { id, .. }) => {
            extra.remove(id);
            *state = if extra.is_empty() { TouchState::Idle } else { TouchState::Draining(extra) };
            Effects::none()
        }
        (TouchState::Single(mut f), TouchInput::HoldFired { lift_drag, secondary }) if f.mode.hold_eligible() => {
            let (origin, scroll, was_window_drag) =
                (f.origin, f.mode.scroll(), f.mode == Mode::WindowDragPending);
            f.mode = if lift_drag { Mode::Drag } else { Mode::Menu };
            *state = TouchState::Single(f);
            let mut effects = Effects::none();
            effects.push(TouchEffect::EndScroll { scroll, velocity: 0.0 });
            if was_window_drag { effects.push(TouchEffect::ClearTitlebar); }
            if secondary { effects.push(TouchEffect::CommitHold { origin }); }
            effects
        }
        (TouchState::Single(mut f), TouchInput::CancelEdge) if matches!(f.mode, Mode::Edge { .. }) => {
            f.mode = Mode::Cancelled;
            *state = TouchState::Single(f);
            Effects::none()
        }
        (prev, _) => { *state = prev; Effects::none() }
    }
}

#[inline]
fn edge_drag(
    node: NodeId,
    edge: crate::SwipeEdge,
    phase: crate::Phase,
    origin: (f32, f32),
    pos: (f32, f32),
    cancelled: bool,
) -> TouchEffect {
    TouchEffect::EdgeDrag { node, edge, phase, origin, pos, cancelled }
}

fn step_single_move(
    f: &mut Finger,
    pos: (f32, f32),
    time: f64,
    slop: Option<SlopResolution>,
) -> Effects<TouchEffect> {
    let (prev_pos, prev_at, was_horizontal) = (f.pos, f.at, f.mode.horizontal());
    f.pos = pos;
    let (dx, dy) = (pos.0 - f.origin.0, pos.1 - f.origin.1);
    let past_slop = dx.hypot(dy) > TOUCH_SLOP;
    let mut effects = Effects::none();
    if past_slop && f.mode == Mode::WindowDragPending {
        f.mode = Mode::WindowDragging;
        effects.push(TouchEffect::StartWindowDrag);
        effects.push(TouchEffect::CancelHold);
    } else if past_slop
        && let Mode::Pending { edge, .. } | Mode::Caught { edge, .. } = f.mode
        && let Some((node, swipe_edge)) = super::edge_drag::moves_away_edge(dx, dy)
            .and_then(|e| edge[e.index()].map(|node| (node, e)))
    {
        let scroll = f.mode.scroll();
        let had_press = f.mode.has_press();
        f.mode = Mode::Edge { node, edge: swipe_edge };
        effects.push(TouchEffect::CancelHold);
        effects.push(TouchEffect::EndScroll { scroll, velocity: 0.0 });
        effects.push(if had_press { TouchEffect::CancelPointer } else { TouchEffect::PointerLeave });
        effects.push(edge_drag(node, swipe_edge, crate::Phase::Down, f.origin, f.origin, false));
    } else if past_slop && let Mode::Pending { scroll, tap_focus, .. } = f.mode {
        let horizontal_bias = dx.abs() > dy.abs();
        let res = slop.unwrap_or_default();
        if res.press_drags && res.drag_axis.is_none_or(|want_x| want_x == horizontal_bias) {
            effects.push(TouchEffect::EndScroll { scroll, velocity: 0.0 });
            f.mode = Mode::Drag;
        } else if let Some(node) = res.claim {
            effects.push(TouchEffect::EndScroll { scroll, velocity: 0.0 });
            effects.push(TouchEffect::ClaimDrag { node, horizontal: horizontal_bias, origin: f.origin });
            f.mode = Mode::Drag;
        } else if res.press_drags {
            effects.push(TouchEffect::CancelDrag);
            let pan = if horizontal_bias { res.across.map(|id| (id, true)).or_else(|| (dy != 0.0).then_some(scroll).flatten().map(|id| (id, false))) } else { scroll.map(|id| (id, false)) };
            if let Some((id, horizontal)) = pan {
                effects.push(TouchEffect::BeginPan { origin: f.origin, horizontal, vertical: scroll });
                f.mode = Mode::Pan { scroll: id, horizontal, origin: PanOrigin::Pressed };
            } else {
                effects.push(TouchEffect::EndScroll { scroll, velocity: 0.0 });
                f.mode = Mode::Cancelled;
            }
        } else {
            effects.push(TouchEffect::BeginPan { origin: f.origin, horizontal: horizontal_bias, vertical: scroll });
            f.mode = match (horizontal_bias.then_some(res.across).flatten(), scroll) {
                (Some(id), _) => Mode::Pan { scroll: id, horizontal: true, origin: PanOrigin::Pressed },
                (None, Some(id)) => Mode::Pan { scroll: id, horizontal: false, origin: PanOrigin::Pressed },
                (None, None) if horizontal_bias => {
                    if tap_focus { effects.push(TouchEffect::BeginTouchSelectionDrag { origin: f.origin }); }
                    Mode::Drag
                }
                (None, None) => Mode::Cancelled,
            };
        }
        effects.push(TouchEffect::CancelHold);
    } else if past_slop && let Mode::Caught { scroll, caught_id, caught_horizontal, caught_vel, .. } = f.mode {
        let horizontal_bias = dx.abs() > dy.abs();
        if horizontal_bias != caught_horizontal
            && let Some(node) = slop.and_then(|res| res.claim)
        {
            effects.push(TouchEffect::EndScroll { scroll: Some(caught_id), velocity: 0.0 });
            effects.push(TouchEffect::ClaimDrag { node, horizontal: horizontal_bias, origin: f.origin });
            f.mode = Mode::Drag;
        } else {
            let across = slop.and_then(|res| horizontal_bias.then_some(res.across).flatten());
            let pan = match (across, scroll) {
                (Some(id), _) => Some((id, true)),
                (None, Some(id)) => Some((id, false)),
                (None, None) => None,
            };
            if let Some((id, horizontal)) = pan {
                effects.push(TouchEffect::BeginPan { origin: f.origin, horizontal: horizontal_bias, vertical: scroll });
                let boost = (id == caught_id
                    && horizontal == caught_horizontal
                    && horizontal_bias == caught_horizontal
                    && caught_vel != 0.0)
                    .then_some(FlingBoost { vel: caught_vel, at: f.origin_time });
                f.mode = Mode::Pan { scroll: id, horizontal, origin: PanOrigin::Caught(boost) };
            } else {
                effects.push(TouchEffect::EndScroll { scroll: Some(caught_id), velocity: 0.0 });
                f.mode = Mode::Absorbed;
            }
        }
        effects.push(TouchEffect::CancelHold);
    } else if past_slop && let Mode::MultiPending { scroll } = f.mode {
        let horizontal_bias = dx.abs() > dy.abs();
        let across = slop.and_then(|res| horizontal_bias.then_some(res.across).flatten());
        let pan = match (across, scroll) {
            (Some(id), _) => Some((id, true)),
            (None, Some(id)) => Some((id, false)),
            (None, None) => None,
        };
        if let Some((id, horizontal)) = pan {
            effects.push(TouchEffect::BeginPan { origin: f.origin, horizontal: horizontal_bias, vertical: scroll });
            f.mode = Mode::Pan { scroll: id, horizontal, origin: PanOrigin::Caught(None) };
        } else {
            effects.push(TouchEffect::EndScroll { scroll, velocity: 0.0 });
            f.mode = Mode::Absorbed;
        }
    } else if past_slop && f.mode == Mode::Menu && slop.is_some_and(|res| res.select_drag) {
        f.mode = Mode::SelectDrag;
        effects.push(TouchEffect::BeginHoldSelectionDrag);
    }
    // Keep cumulative travel from `f.origin` without subtracting `TOUCH_SLOP` so direct finger
    // panning preserves exact 1:1 offset and rubber-band alignment (`offset == origin - dy`).
    let horizontal = f.mode.horizontal();
    let along = if horizontal { dx } else { dy };
    let prev_along = if horizontal { prev_pos.0 - f.origin.0 } else { prev_pos.1 - f.origin.1 };
    if horizontal != was_horizontal {
        f.vel = crate::runtime::scroll_trackpad::VelocityTrack::new(prev_at, prev_along);
    }
    f.vel.record(time, along - prev_along, along);
    if time >= f.at { f.at = time; }
    match f.mode {
        Mode::Pan { scroll, .. } => effects.push(TouchEffect::PanMove { scroll, along }),
        Mode::Drag => effects.push(TouchEffect::PointerMove(pos)),
        Mode::Edge { node, edge } => effects.push(edge_drag(node, edge, crate::Phase::Move, f.origin, pos, false)),
        Mode::SelectDrag => effects.push(TouchEffect::MoveHoldSelectionDrag(pos)),
        Mode::Pending { .. }
        | Mode::MultiPending { .. }
        | Mode::Caught { .. }
        | Mode::WindowDragPending
        | Mode::WindowDragging
        | Mode::Cancelled
        | Mode::Absorbed
        | Mode::Menu => {}
    }
    effects
}

/// Chains momentum from a caught coasting scroll onto a rapid same-direction fling (matching iOS
/// `UIScrollView` sequential fling acceleration). Both `release_vel` and `boost.vel` are in finger
/// coordinates (`+x` right, `+y` down), so matching signs mean the same scroll direction across
/// vertical, horizontal LTR, and horizontal RTL viewports.
fn apply_fling_boost(release_vel: f32, boost: Option<FlingBoost>, lift_time: f64) -> f32 {
    let Some(boost) = boost else { return release_vel };
    if !release_vel.is_finite() || !boost.vel.is_finite() || !lift_time.is_finite() || !boost.at.is_finite() {
        return release_vel;
    }
    let dt = lift_time - boost.at;
    if dt < 0.0 || dt > FLING_BOOST_WINDOW_SECS || release_vel.abs() < FLING_BOOST_MIN_VEL {
        return release_vel;
    }
    if boost.vel == 0.0 || release_vel.signum() != boost.vel.signum() {
        return release_vel;
    }
    (release_vel + boost.vel * FLING_BOOST_FACTOR).clamp(-MAX_FLING_VELOCITY, MAX_FLING_VELOCITY)
}

/// Clamps non-finite or sub-threshold finger release velocity to `0.0` so slow positioning drags
/// stop crisply on touch lift rather than coasting.
#[inline]
fn clamp_touch_fling_velocity(v: f32) -> f32 {
    if !v.is_finite() || v.abs() < TOUCH_MIN_FLING_VEL { 0.0 } else { v }
}

fn step_single_end(
    f: Finger,
    pos: (f32, f32),
    time: f64,
    cancelled: bool,
) -> Effects<TouchEffect> {
    let mut effects = Effects::none();
    effects.push(TouchEffect::CancelHold);
    let velocity = match f.mode {
        Mode::Pan { origin: PanOrigin::Caught(boost), .. } if !cancelled => {
            let release = clamp_touch_fling_velocity(f.vel.touch_fling_velocity(time));
            apply_fling_boost(release, boost, time)
        }
        Mode::Pan { origin: PanOrigin::Pressed, .. } if !cancelled => {
            clamp_touch_fling_velocity(f.vel.touch_fling_velocity(time))
        }
        _ => 0.0,
    };
    effects.push(TouchEffect::EndScroll { scroll: f.mode.scroll(), velocity });
    if let Mode::Edge { node, edge } = f.mode {
        effects.push(edge_drag(node, edge, crate::Phase::Up, f.origin, pos, cancelled));
        effects.push(TouchEffect::PointerLeave);
        return effects;
    }
    if !f.mode.has_press() {
        effects.push(TouchEffect::PointerLeave);
        return effects;
    }
    if f.mode == Mode::SelectDrag {
        effects.push(TouchEffect::EndHoldSelectionDrag { pos, cancelled });
        effects.push(if cancelled { TouchEffect::CancelPointer } else { TouchEffect::ReleaseWithoutClick });
        return effects;
    }
    if cancelled || f.mode == Mode::WindowDragging {
        effects.push(TouchEffect::CancelPointer);
        return effects;
    }
    if f.mode == Mode::WindowDragPending {
        effects.push(TouchEffect::CommitWindowDragTap { origin: f.origin });
        effects.push(TouchEffect::ReleaseWithoutClick);
        return effects;
    }
    if matches!(f.mode, Mode::Menu | Mode::Cancelled) {
        effects.push(TouchEffect::ReleaseWithoutClick);
        return effects;
    }
    // A pan cancelled the press, so its release clicks nothing.
    let pan = matches!(f.mode, Mode::Pan { .. });
    let release_pos = if pan { f.origin } else { pos };
    if matches!(f.mode, Mode::Pending { tap_focus: true, .. }) {
        effects.push(TouchEffect::CommitTap(release_pos));
    }
    if f.mode == Mode::Drag && release_pos != f.pos {
        effects.push(TouchEffect::PointerMove(release_pos));
    }
    effects.push(TouchEffect::PointerUp(release_pos));
    effects.push(TouchEffect::PointerLeave);
    effects
}
