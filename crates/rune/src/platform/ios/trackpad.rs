//! Pure iOS indirect trackpad scroll, pinch, and rotation state machine and runtime dispatch
//! (iPhone Mirroring and iPadOS trackpad / mouse wheel).
//!
//! UIKit delivers indirect two-finger scroll via `UIPanGestureRecognizer` (split into continuous
//! and discrete masks) and indirect pinch/rotation via `UIPinchGestureRecognizer` and
//! `UIRotationGestureRecognizer`. All four report cumulative values over the life of a gesture, so
//! [`TrackpadState`] converts cumulative translations, scales, and clockwise radians into
//! incremental Rune `WheelEvent`, `MagnifyEvent`, and `RotateEvent` deltas with telescoping
//! precision, clean overlapping-`Began` cancellation, and lifecycle teardown cancellation.
//!
//! Compiled on every test target so event-type gating, cumulative-to-incremental math, zoom and
//! `map_pointer` translation, discrete `WheelEase` / `wheel_line` / `Shift` horizontal routing,
//! and synthesized trackpad momentum are verified off-device without a Mac or simulator.

use crate::el::PointerTelemetry;
use crate::machine::Effects;
use crate::runtime::{RuntimeCore, ViewDriver};
use crate::{GesturePhase, MagnifyEvent, Mods, RotateEvent, WheelEvent};

use super::hover::{
    UI_GESTURE_STATE_BEGAN, UI_GESTURE_STATE_CANCELLED, UI_GESTURE_STATE_CHANGED,
    UI_GESTURE_STATE_ENDED,
};
use super::keys;
use super::touch;

/// `UIEventTypeScroll` (10, iOS 13.4+): indirect trackpad or mouse-wheel scroll event.
pub(crate) const UI_EVENT_TYPE_SCROLL: isize = 10;
/// `UIEventTypeTransform` (14, iOS 13.4+): indirect trackpad pinch or rotation transform event.
pub(crate) const UI_EVENT_TYPE_TRANSFORM: isize = 14;
/// `UIScrollTypeMaskDiscrete` (`1 << 0`, `NS_OPTIONS(NSInteger, UIScrollTypeMask)`).
pub(crate) const UI_SCROLL_TYPE_MASK_DISCRETE: isize = 1;
/// `UIScrollTypeMaskContinuous` (`1 << 1`, `NS_OPTIONS(NSInteger, UIScrollTypeMask)`).
pub(crate) const UI_SCROLL_TYPE_MASK_CONTINUOUS: isize = 2;
/// Logical points per discrete mouse-wheel notch on Apple platforms (matches macOS/Web 40 pt).
pub(crate) const LINE_POINTS: f32 = 40.0;

/// Which indirect UIKit event family a trackpad gesture recognizer belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrackpadRecognizerKind {
    /// `UIPanGestureRecognizer` restricted via `allowedScrollTypesMask` (continuous or discrete).
    Scroll,
    /// `UIPinchGestureRecognizer` or `UIRotationGestureRecognizer` (indirect transform events).
    Transform,
}

/// Returns whether a trackpad recognizer delegate should accept a UIKit `UIEvent` with raw
/// `UIEvent.type` integer `raw_event_type`.
///
/// Rejects touches (`0`), motion (`1`), remote control (`2`), presses (`3`), and hover (`11`) so
/// direct finger touches stay on `RuneView`'s `touches*` callbacks and hardware keys stay on
/// `presses*`.
#[inline]
pub(crate) const fn should_receive_event_type(
    kind: TrackpadRecognizerKind,
    raw_event_type: isize,
) -> bool {
    match kind {
        TrackpadRecognizerKind::Scroll => raw_event_type == UI_EVENT_TYPE_SCROLL,
        TrackpadRecognizerKind::Transform => raw_event_type == UI_EVENT_TYPE_TRANSFORM,
    }
}

/// Raw snapshot captured from a UIKit indirect trackpad gesture recognizer callback on the main
/// thread (in `RuneView` logical window points).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum RawTrackpadEvent {
    /// `UIPanGestureRecognizer` with `UIScrollTypeMaskContinuous` (`translationInView:` cumulative).
    ContinuousScroll {
        raw_state: isize,
        x: f32,
        y: f32,
        translation_x: f64,
        translation_y: f64,
        modifier_flags: Option<isize>,
    },
    /// `UIPanGestureRecognizer` with `UIScrollTypeMaskDiscrete` (`translationInView:` cumulative).
    DiscreteScroll {
        raw_state: isize,
        x: f32,
        y: f32,
        translation_x: f64,
        translation_y: f64,
        modifier_flags: Option<isize>,
    },
    /// `UIPinchGestureRecognizer` (`scale` cumulative starting at `1.0`).
    Pinch { raw_state: isize, x: f32, y: f32, scale: f64 },
    /// `UIRotationGestureRecognizer` (`rotation` cumulative clockwise radians).
    Rotate { raw_state: isize, x: f32, y: f32, rotation_rad: f64 },
}

/// Incremental, sanitized trackpad gesture output ready for [`apply_trackpad_output`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TrackpadOutput {
    /// Phased, pixel-precise trackpad scroll delta in logical window points.
    ContinuousScroll {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        phase: GesturePhase,
        cancelled: bool,
        mods: Option<Mods>,
    },
    /// Unphased discrete mouse-wheel notch delta in logical window points (always non-zero).
    DiscreteScroll { x: f32, y: f32, dx: f32, dy: f32, mods: Option<Mods> },
    /// Phased incremental magnification delta (`scale / prev_scale - 1.0`).
    Pinch { x: f32, y: f32, delta: f32, phase: GesturePhase, cancelled: bool },
    /// Phased incremental rotation delta in counterclockwise degrees.
    Rotate { x: f32, y: f32, degrees: f32, phase: GesturePhase, cancelled: bool },
}

#[inline]
fn clean_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

#[inline]
fn finite_delta_f32(delta: f64) -> Option<f32> {
    if !delta.is_finite() {
        return None;
    }
    let out = clean_zero(delta as f32);
    out.is_finite().then_some(out)
}

#[inline]
fn finite_pair_delta(dx: f64, dy: f64) -> Option<(f32, f32)> {
    Some((finite_delta_f32(dx)?, finite_delta_f32(dy)?))
}

#[inline]
fn mods_from_opt(flags: Option<isize>) -> Option<Mods> {
    flags.map(keys::map_mods)
}

#[inline]
fn safe_zoom(core: &RuntimeCore) -> f32 {
    let zoom = core.zoom();
    if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ActiveScroll {
    last_x: f64,
    last_y: f64,
    last_pos: (f32, f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ActivePinch {
    last_scale: f64,
    last_pos: (f32, f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ActiveRotate {
    last_rad: f64,
    last_pos: (f32, f32),
}

/// Pure cumulative-to-incremental state tracker for UIKit indirect scroll, pinch, and rotation
/// gesture recognizers.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TrackpadState {
    continuous_scroll: Option<ActiveScroll>,
    discrete_scroll: Option<ActiveScroll>,
    pinch: Option<ActivePinch>,
    rotate: Option<ActiveRotate>,
}

impl TrackpadState {
    /// Advances the tracker by one [`RawTrackpadEvent`] and returns zero or more ordered
    /// [`TrackpadOutput`]s.
    pub(crate) fn step(&mut self, event: RawTrackpadEvent) -> Effects<TrackpadOutput> {
        match event {
            RawTrackpadEvent::ContinuousScroll {
                raw_state, x, y, translation_x, translation_y, modifier_flags,
            } => self.step_continuous_scroll(raw_state, x, y, translation_x, translation_y, mods_from_opt(modifier_flags)),
            RawTrackpadEvent::DiscreteScroll {
                raw_state, x, y, translation_x, translation_y, modifier_flags,
            } => self.step_discrete_scroll(raw_state, x, y, translation_x, translation_y, mods_from_opt(modifier_flags)),
            RawTrackpadEvent::Pinch { raw_state, x, y, scale } => self.step_pinch(raw_state, x, y, scale),
            RawTrackpadEvent::Rotate { raw_state, x, y, rotation_rad } => self.step_rotate(raw_state, x, y, rotation_rad),
        }
    }

    /// Cancels all in-flight phased gestures (on window detach, backgrounding, or view destroy)
    /// and resets discrete tracking.
    pub(crate) fn cancel_all(&mut self) -> Effects<TrackpadOutput> {
        let mut out = Effects::none();
        self.discrete_scroll = None;
        if let Some(a) = self.continuous_scroll.take() {
            out.push(TrackpadOutput::ContinuousScroll {
                x: a.last_pos.0, y: a.last_pos.1, dx: 0.0, dy: 0.0,
                phase: GesturePhase::Ended, cancelled: true, mods: None,
            });
        }
        if let Some(a) = self.pinch.take() {
            out.push(TrackpadOutput::Pinch {
                x: a.last_pos.0, y: a.last_pos.1, delta: 0.0, phase: GesturePhase::Ended, cancelled: true,
            });
        }
        if let Some(a) = self.rotate.take() {
            out.push(TrackpadOutput::Rotate {
                x: a.last_pos.0, y: a.last_pos.1, degrees: 0.0, phase: GesturePhase::Ended, cancelled: true,
            });
        }
        out
    }

    fn step_continuous_scroll(
        &mut self, raw_state: isize, x: f32, y: f32, tx: f64, ty: f64, mods: Option<Mods>,
    ) -> Effects<TrackpadOutput> {
        let mut out = Effects::none();
        match raw_state {
            UI_GESTURE_STATE_BEGAN => {
                if let Some(prev) = self.continuous_scroll.take() {
                    out.push(TrackpadOutput::ContinuousScroll {
                        x: prev.last_pos.0, y: prev.last_pos.1, dx: 0.0, dy: 0.0,
                        phase: GesturePhase::Ended, cancelled: true, mods: None,
                    });
                }
                let (Some((x, y)), Some((dx, dy))) = (touch::sanitize_point(x, y), finite_pair_delta(tx, ty)) else {
                    return out;
                };
                self.continuous_scroll = Some(ActiveScroll { last_x: tx, last_y: ty, last_pos: (x, y) });
                out.push(TrackpadOutput::ContinuousScroll {
                    x, y, dx: 0.0, dy: 0.0, phase: GesturePhase::Began, cancelled: false, mods,
                });
                if dx != 0.0 || dy != 0.0 {
                    out.push(TrackpadOutput::ContinuousScroll {
                        x, y, dx, dy, phase: GesturePhase::Moved, cancelled: false, mods,
                    });
                }
            }
            UI_GESTURE_STATE_CHANGED => {
                let Some(active) = self.continuous_scroll.as_mut() else { return out };
                let (Some((x, y)), Some((dx, dy))) = (
                    touch::sanitize_point(x, y),
                    (tx.is_finite() && ty.is_finite())
                        .then(|| finite_pair_delta(tx - active.last_x, ty - active.last_y))
                        .flatten(),
                ) else { return out };
                active.last_x = tx;
                active.last_y = ty;
                active.last_pos = (x, y);
                if dx != 0.0 || dy != 0.0 {
                    out.push(TrackpadOutput::ContinuousScroll {
                        x, y, dx, dy, phase: GesturePhase::Moved, cancelled: false, mods,
                    });
                }
            }
            UI_GESTURE_STATE_ENDED | UI_GESTURE_STATE_CANCELLED => {
                let Some(active) = self.continuous_scroll.take() else { return out };
                let cancelled = raw_state == UI_GESTURE_STATE_CANCELLED;
                let (x, y) = touch::sanitize_point(x, y).unwrap_or(active.last_pos);
                if !cancelled
                    && tx.is_finite()
                    && ty.is_finite()
                    && let Some((dx, dy)) = finite_pair_delta(tx - active.last_x, ty - active.last_y)
                    && (dx != 0.0 || dy != 0.0)
                {
                    out.push(TrackpadOutput::ContinuousScroll {
                        x, y, dx, dy, phase: GesturePhase::Moved, cancelled: false, mods,
                    });
                }
                out.push(TrackpadOutput::ContinuousScroll {
                    x, y, dx: 0.0, dy: 0.0, phase: GesturePhase::Ended, cancelled, mods,
                });
            }
            _ => {}
        }
        out
    }

    fn step_discrete_scroll(
        &mut self, raw_state: isize, x: f32, y: f32, tx: f64, ty: f64, mods: Option<Mods>,
    ) -> Effects<TrackpadOutput> {
        let mut out = Effects::none();
        match raw_state {
            UI_GESTURE_STATE_BEGAN => {
                self.discrete_scroll = None;
                let (Some((x, y)), Some((dx, dy))) = (touch::sanitize_point(x, y), finite_pair_delta(tx, ty)) else {
                    return out;
                };
                self.discrete_scroll = Some(ActiveScroll { last_x: tx, last_y: ty, last_pos: (x, y) });
                if dx != 0.0 || dy != 0.0 {
                    out.push(TrackpadOutput::DiscreteScroll { x, y, dx, dy, mods });
                }
            }
            UI_GESTURE_STATE_CHANGED => {
                let Some(active) = self.discrete_scroll.as_mut() else { return out };
                let (Some((x, y)), Some((dx, dy))) = (
                    touch::sanitize_point(x, y),
                    (tx.is_finite() && ty.is_finite())
                        .then(|| finite_pair_delta(tx - active.last_x, ty - active.last_y))
                        .flatten(),
                ) else { return out };
                active.last_x = tx;
                active.last_y = ty;
                active.last_pos = (x, y);
                if dx != 0.0 || dy != 0.0 {
                    out.push(TrackpadOutput::DiscreteScroll { x, y, dx, dy, mods });
                }
            }
            UI_GESTURE_STATE_ENDED | UI_GESTURE_STATE_CANCELLED => {
                let Some(active) = self.discrete_scroll.take() else { return out };
                if raw_state != UI_GESTURE_STATE_CANCELLED
                    && tx.is_finite()
                    && ty.is_finite()
                    && let Some((dx, dy)) = finite_pair_delta(tx - active.last_x, ty - active.last_y)
                    && (dx != 0.0 || dy != 0.0)
                {
                    let (x, y) = touch::sanitize_point(x, y).unwrap_or(active.last_pos);
                    out.push(TrackpadOutput::DiscreteScroll { x, y, dx, dy, mods });
                }
            }
            _ => {}
        }
        out
    }

    fn step_pinch(&mut self, raw_state: isize, x: f32, y: f32, scale: f64) -> Effects<TrackpadOutput> {
        let mut out = Effects::none();
        match raw_state {
            UI_GESTURE_STATE_BEGAN => {
                if let Some(prev) = self.pinch.take() {
                    out.push(TrackpadOutput::Pinch {
                        x: prev.last_pos.0, y: prev.last_pos.1, delta: 0.0,
                        phase: GesturePhase::Ended, cancelled: true,
                    });
                }
                let Some((x, y)) = touch::sanitize_point(x, y) else { return out };
                if !scale.is_finite() || scale <= 0.0 { return out; }
                let Some(delta) = finite_delta_f32(scale - 1.0) else { return out };
                self.pinch = Some(ActivePinch { last_scale: scale, last_pos: (x, y) });
                out.push(TrackpadOutput::Pinch { x, y, delta: 0.0, phase: GesturePhase::Began, cancelled: false });
                if delta != 0.0 {
                    out.push(TrackpadOutput::Pinch { x, y, delta, phase: GesturePhase::Moved, cancelled: false });
                }
            }
            UI_GESTURE_STATE_CHANGED => {
                let Some(active) = self.pinch.as_mut() else { return out };
                let Some((x, y)) = touch::sanitize_point(x, y) else { return out };
                if !scale.is_finite() || scale <= 0.0 { return out; }
                let Some(delta) = finite_delta_f32(scale / active.last_scale - 1.0) else { return out };
                active.last_scale = scale;
                active.last_pos = (x, y);
                if delta != 0.0 {
                    out.push(TrackpadOutput::Pinch { x, y, delta, phase: GesturePhase::Moved, cancelled: false });
                }
            }
            UI_GESTURE_STATE_ENDED | UI_GESTURE_STATE_CANCELLED => {
                let Some(active) = self.pinch.take() else { return out };
                let cancelled = raw_state == UI_GESTURE_STATE_CANCELLED;
                let (x, y) = touch::sanitize_point(x, y).unwrap_or(active.last_pos);
                if !cancelled
                    && scale.is_finite()
                    && scale > 0.0
                    && let Some(delta) = finite_delta_f32(scale / active.last_scale - 1.0)
                    && delta != 0.0
                {
                    out.push(TrackpadOutput::Pinch { x, y, delta, phase: GesturePhase::Moved, cancelled: false });
                }
                out.push(TrackpadOutput::Pinch { x, y, delta: 0.0, phase: GesturePhase::Ended, cancelled });
            }
            _ => {}
        }
        out
    }

    fn step_rotate(
        &mut self, raw_state: isize, x: f32, y: f32, rotation_rad: f64,
    ) -> Effects<TrackpadOutput> {
        let mut out = Effects::none();
        match raw_state {
            UI_GESTURE_STATE_BEGAN => {
                if let Some(prev) = self.rotate.take() {
                    out.push(TrackpadOutput::Rotate {
                        x: prev.last_pos.0, y: prev.last_pos.1, degrees: 0.0,
                        phase: GesturePhase::Ended, cancelled: true,
                    });
                }
                let Some((x, y)) = touch::sanitize_point(x, y) else { return out };
                let Some(degrees) = finite_delta_f32(-rotation_rad.to_degrees()) else { return out };
                self.rotate = Some(ActiveRotate { last_rad: rotation_rad, last_pos: (x, y) });
                out.push(TrackpadOutput::Rotate { x, y, degrees: 0.0, phase: GesturePhase::Began, cancelled: false });
                if degrees != 0.0 {
                    out.push(TrackpadOutput::Rotate { x, y, degrees, phase: GesturePhase::Moved, cancelled: false });
                }
            }
            UI_GESTURE_STATE_CHANGED => {
                let Some(active) = self.rotate.as_mut() else { return out };
                let Some((x, y)) = touch::sanitize_point(x, y) else { return out };
                if !rotation_rad.is_finite() { return out; }
                let Some(degrees) = finite_delta_f32(-(rotation_rad - active.last_rad).to_degrees()) else { return out };
                active.last_rad = rotation_rad;
                active.last_pos = (x, y);
                if degrees != 0.0 {
                    out.push(TrackpadOutput::Rotate { x, y, degrees, phase: GesturePhase::Moved, cancelled: false });
                }
            }
            UI_GESTURE_STATE_ENDED | UI_GESTURE_STATE_CANCELLED => {
                let Some(active) = self.rotate.take() else { return out };
                let cancelled = raw_state == UI_GESTURE_STATE_CANCELLED;
                let (x, y) = touch::sanitize_point(x, y).unwrap_or(active.last_pos);
                if !cancelled
                    && rotation_rad.is_finite()
                    && let Some(degrees) = finite_delta_f32(-(rotation_rad - active.last_rad).to_degrees())
                    && degrees != 0.0
                {
                    out.push(TrackpadOutput::Rotate { x, y, degrees, phase: GesturePhase::Moved, cancelled: false });
                }
                out.push(TrackpadOutput::Rotate { x, y, degrees: 0.0, phase: GesturePhase::Ended, cancelled });
            }
            _ => {}
        }
        out
    }
}

#[inline]
fn sync_hover_if_idle(core: &mut RuntimeCore, app: &dyn ViewDriver, vx: f32, vy: f32) {
    if !core.any_button_down() && core.pointer() != Some((vx, vy)) {
        core.with_pointer_telemetry(PointerTelemetry::mouse(), |rt| {
            rt.pointer_move(app, vx, vy);
        });
    }
}

/// Tracks the last on-plane mapped view point and active gesture deliveries across
/// [`apply_trackpad_output`] calls so an active wheel, pinch, or rotation handler always receives
/// its terminal `Ended` / `Cancelled` event even when `map_window_point` later returns `None`,
/// without emitting orphan `Ended` events for gestures that never began on-plane.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct TrackpadDispatchState {
    last_mapped_pos: Option<(f32, f32)>,
    wheel_delivered: bool,
    pinch_delivered: bool,
    rotate_delivered: bool,
}

/// Applies one decoded [`TrackpadOutput`] to `core`, mapping `locationInView:` through
/// `core.map_window_point`, syncing hover when no pointer button is held (except on cancelled
/// terminal events or off-plane fallback endings), and dividing wheel deltas by `core.zoom()`.
pub(crate) fn apply_trackpad_output(
    core: &mut RuntimeCore,
    app: &dyn ViewDriver,
    output: TrackpadOutput,
    fallback_mods: Mods,
    dispatch: &mut TrackpadDispatchState,
) {
    match output {
        TrackpadOutput::ContinuousScroll { x, y, dx, dy, phase, cancelled, mods } => {
            let effective_mods = mods.unwrap_or(fallback_mods);
            let mapped = core.map_window_point(app, x, y);
            let (vx, vy, sync_hover) = match mapped {
                Some(pos) => {
                    dispatch.last_mapped_pos = Some(pos);
                    dispatch.wheel_delivered = phase != GesturePhase::Ended;
                    (pos.0, pos.1, !cancelled)
                }
                None => {
                    if phase != GesturePhase::Ended || !dispatch.wheel_delivered {
                        return;
                    }
                    dispatch.wheel_delivered = false;
                    let (fx, fy) = dispatch.last_mapped_pos.unwrap_or((0.0, 0.0));
                    (fx, fy, false)
                }
            };
            if sync_hover {
                sync_hover_if_idle(core, app, vx, vy);
            }
            let zoom = safe_zoom(core);
            let (zdx, zdy) = (clean_zero(dx / zoom), clean_zero(dy / zoom));
            if !zdx.is_finite() || !zdy.is_finite() { return; }
            core.wheel_event(
                WheelEvent::new(zdx, zdy)
                    .at(vx, vy)
                    .mods(effective_mods)
                    .phase(phase)
                    .cancelled(cancelled)
                    .momentum(false)
                    .precise(true)
                    .notch(false),
            );
        }
        TrackpadOutput::DiscreteScroll { x, y, dx, dy, mods } => {
            if dx == 0.0 && dy == 0.0 { return; }
            let Some((vx, vy)) = core.map_window_point(app, x, y) else { return };
            dispatch.last_mapped_pos = Some((vx, vy));
            sync_hover_if_idle(core, app, vx, vy);
            let effective_mods = mods.unwrap_or(fallback_mods);
            let (raw_ticks_x, raw_ticks_y) = (clean_zero(dx / LINE_POINTS), clean_zero(dy / LINE_POINTS));
            let (scaled_dx, scaled_dy) = match core.wheel_line() {
                Some(line) => (clean_zero(raw_ticks_x * line), clean_zero(raw_ticks_y * line)),
                None => (clean_zero(dx), clean_zero(dy)),
            };
            if !scaled_dx.is_finite() || !scaled_dy.is_finite() { return; }
            let shift_turn =
                effective_mods.shift && !effective_mods.ctrl && scaled_dx == 0.0 && scaled_dy != 0.0;
            let (final_dx, final_dy, unrouted_dy) = if shift_turn {
                (scaled_dy, 0.0, Some(scaled_dy))
            } else {
                (scaled_dx, scaled_dy, None)
            };
            let zoom = safe_zoom(core);
            let (zdx, zdy) = (clean_zero(final_dx / zoom), clean_zero(final_dy / zoom));
            if !zdx.is_finite() || !zdy.is_finite() { return; }
            core.wheel_event(
                WheelEvent::new(zdx, zdy)
                    .at(vx, vy)
                    .mods(effective_mods)
                    .phase(GesturePhase::Moved)
                    .cancelled(false)
                    .momentum(false)
                    .precise(false)
                    .notch(true)
                    .ticks(Some(raw_ticks_y))
                    .ticks_x(Some(raw_ticks_x))
                    .unrouted_dy(unrouted_dy.map(|d| clean_zero(d / zoom))),
            );
        }
        TrackpadOutput::Pinch { x, y, delta, phase, cancelled } => {
            let mapped = core.map_window_point(app, x, y);
            let (vx, vy, sync_hover) = match mapped {
                Some(pos) => {
                    dispatch.last_mapped_pos = Some(pos);
                    dispatch.pinch_delivered = phase != GesturePhase::Ended;
                    (pos.0, pos.1, !cancelled)
                }
                None => {
                    if phase != GesturePhase::Ended || !dispatch.pinch_delivered {
                        return;
                    }
                    dispatch.pinch_delivered = false;
                    let (fx, fy) = dispatch.last_mapped_pos.unwrap_or((0.0, 0.0));
                    (fx, fy, false)
                }
            };
            if sync_hover {
                sync_hover_if_idle(core, app, vx, vy);
            }
            core.magnify_event(MagnifyEvent::new(delta).at(vx, vy).phase(phase).cancelled(cancelled));
        }
        TrackpadOutput::Rotate { x, y, degrees, phase, cancelled } => {
            let mapped = core.map_window_point(app, x, y);
            let (vx, vy, sync_hover) = match mapped {
                Some(pos) => {
                    dispatch.last_mapped_pos = Some(pos);
                    dispatch.rotate_delivered = phase != GesturePhase::Ended;
                    (pos.0, pos.1, !cancelled)
                }
                None => {
                    if phase != GesturePhase::Ended || !dispatch.rotate_delivered {
                        return;
                    }
                    dispatch.rotate_delivered = false;
                    let (fx, fy) = dispatch.last_mapped_pos.unwrap_or((0.0, 0.0));
                    (fx, fy, false)
                }
            };
            if sync_hover {
                sync_hover_if_idle(core, app, vx, vy);
            }
            core.rotate_event(RotateEvent::new(degrees).at(vx, vy).phase(phase).cancelled(cancelled));
        }
    }
}