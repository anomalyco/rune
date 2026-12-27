//! Wayland `wl_pointer` button mapping and per-frame axis accumulation, matching winit's
//! Wayland backend (`vendor/winit/src/platform_impl/linux/wayland/seat/pointer/mod.rs`) and
//! Rune's Linux wheel path (`input/host_events.rs`, `runtime/scroll/x.rs`).

use crate::input::host_events::{CompactOptF32, WheelInput, WheelSourceKind};
use crate::machine::Effects;

/// Window points per logical wheel detent on Linux (matches `runtime::scroll::x::LINE_POINTS`
/// on Linux, Chromium `kWheelDelta`).
#[doc(hidden)] pub const WHEEL_LINE_POINTS: f32 = 120.0;
/// Window points per Wayland `wl_pointer.axis` surface unit for finger/continuous scrolling
/// (matches `rune-window`'s Wayland `seat/axis.rs`, GTK4's `MAGIC_SCROLL_FACTOR`, and Chromium's
/// `WaylandUnscaledTouchpadScrolling`).
#[doc(hidden)] pub const FINGER_POINTS_PER_AXIS_UNIT: f64 = 2.5;

/// Rescales a non-precise layer-shell [`WheelInput`] (`axis_value120` / `axis_discrete`) from
/// [`WHEEL_LINE_POINTS`] to `wheel_line`, leaving touchpad / continuous (`precise == true`)
/// deltas untouched.
#[cfg_attr(not(any(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")), test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn apply_wheel_line(mut wheel: WheelInput, wheel_line: Option<f32>) -> WheelInput {
    if !wheel.precise && let Some(line) = wheel_line {
        if wheel.dx != 0.0 {
            wheel.dx = (wheel.dx / WHEEL_LINE_POINTS) * line;
        }
        if wheel.dy != 0.0 {
            wheel.dy = (wheel.dy / WHEEL_LINE_POINTS) * line;
        }
        if let Some(dy) = wheel.unrouted_dy {
            let scaled = (dy / WHEEL_LINE_POINTS) * line;
            wheel.unrouted_dy = (scaled != 0.0).then_some(scaled);
        }
    }
    wheel
}

/// Maps a Linux `input-event-codes.h` pointer button code to Rune's [`crate::PointerButton`],
/// matching winit's `wayland_button_to_winit` and `window::pointer_button`.
#[doc(hidden)] pub fn button_from_linux(code: u32) -> crate::PointerButton {
    const BTN_LEFT: u32 = 0x110;
    const BTN_RIGHT: u32 = 0x111;
    const BTN_MIDDLE: u32 = 0x112;
    const BTN_SIDE: u32 = 0x113;
    const BTN_EXTRA: u32 = 0x114;
    const BTN_FORWARD: u32 = 0x115;
    const BTN_BACK: u32 = 0x116;

    match code {
        BTN_LEFT => crate::PointerButton::Primary,
        BTN_RIGHT => crate::PointerButton::Secondary,
        BTN_MIDDLE => crate::PointerButton::Middle,
        BTN_SIDE | BTN_BACK => crate::PointerButton::Back,
        BTN_EXTRA | BTN_FORWARD => crate::PointerButton::Forward,
        other => crate::PointerButton::Other(other as u16),
    }
}

/// The most a wire coordinate or scroll delta may move something: a million points, far past any
/// display, so a hostile or broken compositor's huge value can't reach a transform.
#[doc(hidden)] pub const CLEAN_WIRE_LIMIT: f32 = 1e6;

/// A Wayland wire `f64` (surface coordinate, touch position, or axis delta) as a finite `f32`
/// bounded by [`CLEAN_WIRE_LIMIT`]: `NaN` and infinities become `0.0`, so nothing downstream is
/// poisoned by a value the protocol allows and no display can show.
#[doc(hidden)] pub fn clean_wire(value: f64) -> f32 {
    if value.is_finite() { (value as f32).clamp(-CLEAN_WIRE_LIMIT, CLEAN_WIRE_LIMIT) } else { 0.0 }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Axis { Vertical, Horizontal }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum AxisSource { Wheel, Finger, Continuous, WheelTilt }

#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct AxisAccum { absolute: f64, #[doc(hidden)] pub value120: i32, #[doc(hidden)] pub discrete: i32, #[doc(hidden)] pub stop: bool }

impl AxisAccum {
    fn has_motion(self) -> bool { self.value120 != 0 || self.discrete != 0 || self.absolute != 0.0 }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct PendingFrame { #[doc(hidden)] pub horizontal: AxisAccum, #[doc(hidden)] pub vertical: AxisAccum, #[doc(hidden)] pub source: Option<AxisSource> }

impl PendingFrame {
    fn axis_mut(&mut self, axis: Axis) -> &mut AxisAccum {
        match axis { Axis::Horizontal => &mut self.horizontal, Axis::Vertical => &mut self.vertical }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum State {
    /// No continuous scroll gesture is active.
    Idle { pending: Option<PendingFrame> },
    /// A continuous scroll gesture (touchpad / continuous) has begun and not yet stopped.
    Active { pending: Option<PendingFrame> },
}

impl Default for State {
    fn default() -> Self { Self::Idle { pending: None } }
}

impl State {
    fn pending_mut(&mut self) -> &mut PendingFrame {
        match self { Self::Idle { pending } | Self::Active { pending } => pending.get_or_insert_with(PendingFrame::default) }
    }
    fn take_pending(&mut self) -> Option<PendingFrame> {
        match self { Self::Idle { pending } | Self::Active { pending } => pending.take() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum Event {
    Axis { axis: Axis, value: f64 },
    AxisSource(AxisSource),
    AxisDiscrete { axis: Axis, discrete: i32 },
    AxisValue120 { axis: Axis, value120: i32 },
    AxisStop { axis: Axis },
    /// End of a `wl_pointer` frame (`wl_pointer.frame` for v5+, or synthetic per-axis for < v5).
    Frame { mods: crate::Mods, framed: bool },
    /// Pointer entered/left, seat lost pointer capability, or surface drained while hidden.
    Reset,
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum Effect {
    Wheel(WheelInput),
}

#[doc(hidden)] pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match event {
        Event::Reset => {
            *state = State::Idle { pending: None };
            return Effects::none();
        }
        Event::Axis { axis, value } => {
            // Sanitized per event so a NaN or 1e300 can never reach the frame's delta.
            state.pending_mut().axis_mut(axis).absolute += f64::from(clean_wire(value));
            return Effects::none();
        }
        Event::AxisSource(source) => {
            state.pending_mut().source = Some(source);
            return Effects::none();
        }
        Event::AxisDiscrete { axis, discrete } => {
            let slot = state.pending_mut().axis_mut(axis);
            slot.discrete = slot.discrete.saturating_add(discrete);
            return Effects::none();
        }
        Event::AxisValue120 { axis, value120 } => {
            let slot = state.pending_mut().axis_mut(axis);
            slot.value120 = slot.value120.saturating_add(value120);
            return Effects::none();
        }
        Event::AxisStop { axis } => {
            state.pending_mut().axis_mut(axis).stop = true;
            return Effects::none();
        }
        Event::Frame { .. } => {}
    }

    let Event::Frame { mods, framed } = event else { unreachable!() };
    let Some(frame) = state.take_pending() else {
        return Effects::none();
    };
    let active = matches!(*state, State::Active { .. });
    let (h, v) = (frame.horizontal, frame.vertical);
    let has_value120 = h.value120 != 0 || v.value120 != 0;
    let has_discrete = h.discrete != 0 || v.discrete != 0;
    let any_stop = h.stop || v.stop;
    let all_moving_stopped = any_stop && (!h.has_motion() || h.stop) && (!v.has_motion() || v.stop);

    // Negate Wayland signs: positive Wayland axis moves the viewport down/right, while Rune
    // (matching winit) uses positive deltas to move content down/right.
    let (raw_dx, raw_dy, raw_ticks_x, raw_ticks, precise, notch) = if has_value120 {
        (
            -(h.value120 as f32) * (WHEEL_LINE_POINTS / 120.0),
            -(v.value120 as f32) * (WHEEL_LINE_POINTS / 120.0),
            Some(-(h.value120 as f32) / 120.0),
            Some(-(v.value120 as f32) / 120.0),
            false,
            !matches!(frame.source, Some(AxisSource::Finger | AxisSource::Continuous)),
        )
    } else if has_discrete {
        (
            -(h.discrete as f32) * WHEEL_LINE_POINTS,
            -(v.discrete as f32) * WHEEL_LINE_POINTS,
            Some(-(h.discrete as f32)),
            Some(-(v.discrete as f32)),
            false,
            !matches!(frame.source, Some(AxisSource::Finger | AxisSource::Continuous)),
        )
    } else {
        let gain = match frame.source {
            Some(AxisSource::Finger | AxisSource::Continuous) => FINGER_POINTS_PER_AXIS_UNIT,
            _ => 1.0,
        };
        ((-h.absolute * gain) as f32, (-v.absolute * gain) as f32, None, None, true, false)
    };

    let moved = raw_dx != 0.0 || raw_dy != 0.0;
    if !moved && (!all_moving_stopped || !active) {
        if all_moving_stopped {
            *state = State::Idle { pending: None };
        }
        return Effects::none();
    }

    let phased = framed
        && !has_value120
        && !has_discrete
        && !matches!(frame.source, Some(AxisSource::Wheel | AxisSource::WheelTilt));

    let phase = if all_moving_stopped {
        *state = State::Idle { pending: None };
        crate::GesturePhase::Ended
    } else if !phased {
        *state = State::Idle { pending: None };
        crate::GesturePhase::Moved
    } else if active {
        crate::GesturePhase::Moved
    } else {
        *state = State::Active { pending: None };
        crate::GesturePhase::Began
    };

    let clean = |v: f32| if v == 0.0 { 0.0 } else { v };
    // Shift turns unphased mouse-wheel frames horizontal; phased finger and continuous scrolls
    // keep their axes in `on_wheel` (unhandled deltas still go through `shift_scroll_delta`).
    let shift_turn = mods.shift && !mods.ctrl && raw_dx == 0.0 && !phased;
    let (dx, dy, unrouted_dy) = if shift_turn {
        let d = clean(raw_dy);
        (d, 0.0, (d != 0.0).then_some(d))
    } else {
        (clean(raw_dx), clean(raw_dy), None)
    };
    let ticks = CompactOptF32::from_option(raw_ticks.map(clean));
    let ticks_x = CompactOptF32::from_option(raw_ticks_x.map(clean));

    Effects::one(Effect::Wheel(WheelInput {
        dx,
        dy,
        ticks,
        ticks_x,
        unrouted_dy,
        page: false,
        mods,
        phase,
        cancelled: false,
        precise,
        notch,
        pinch: true,
        source: if has_value120 && !matches!(frame.source, Some(AxisSource::Finger | AxisSource::Continuous)) {
            WheelSourceKind::HiResWheel
        } else if has_value120 || has_discrete || frame.source.is_some() {
            WheelSourceKind::Known
        } else {
            WheelSourceKind::Unknown
        },
    }))
}
