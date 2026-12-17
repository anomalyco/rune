//! Per-gesture 2D pointer velocity tracker backed by [`VelocityTrack`] (logical window pt/s).

use crate::runtime::RuntimeCore;
use crate::runtime::scroll_trackpad::VelocityTrack;

/// Fixed-capacity 2D rolling velocity history for one active drag gesture (`El::on_drag` or
/// `El::on_edge_drag`). Coordinates are cumulative travel `(dx, dy)` in logical window points
/// from the press origin, so moving the dragged element or the host window does not distort
/// reported velocity.
///
/// Tracks the latest `(sample_time, runtime_clock)` anchor when fed external hardware timestamps
/// (touch input), so timer-driven callbacks without an incoming touch timestamp
/// (`Tx::drag_repeat_after`, drag-edge auto-scroll) extrapolate on the same steady epoch and
/// decay cleanly when the finger stays still.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct DragVelocity {
    x: VelocityTrack,
    y: VelocityTrack,
    #[doc(hidden)] pub last: (f32, f32),
    sync: (f64, f64),
    external_clock: bool,
}

impl DragVelocity {
    /// Starts a velocity history anchored at zero travel at `at` (runtime clock `runtime_at`).
    #[doc(hidden)] pub fn new(at: f64, runtime_at: f64, external_clock: bool) -> Self {
        let at = if at.is_finite() { at } else { 0.0 };
        let runtime_at = if runtime_at.is_finite() { runtime_at } else { 0.0 };
        Self {
            x: VelocityTrack::new(at, 0.0),
            y: VelocityTrack::new(at, 0.0),
            last: (0.0, 0.0),
            sync: (at, runtime_at),
            external_clock,
        }
    }

    /// Resolves the sample timestamp on this tracker's clock domain.
    #[inline]
    #[doc(hidden)] pub fn clock_for(&self, event_time: Option<f64>, runtime_now: f64) -> f64 {
        if self.external_clock {
            match event_time {
                Some(t) if t.is_finite() => t,
                _ if runtime_now.is_finite() => self.sync.0 + (runtime_now - self.sync.1).max(0.0),
                _ => self.sync.0,
            }
        } else if runtime_now.is_finite() {
            runtime_now
        } else {
            self.sync.0
        }
    }

    /// Records cumulative travel `(dx, dy)` in logical window points if the pointer moved.
    /// Repeated identical positions are skipped so the last movement timestamp ages out cleanly
    /// across `VelocityTrack`'s hold window without diluting quick release velocity.
    #[doc(hidden)] pub fn record(&mut self, event_time: Option<f64>, runtime_now: f64, dx: f32, dy: f32) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        let at = self.clock_for(event_time, runtime_now);
        if !at.is_finite() || (dx, dy) == self.last {
            return;
        }
        let (step_x, step_y) = (dx - self.last.0, dy - self.last.1);
        self.x.record(at, step_x, dx);
        self.y.record(at, step_y, dy);
        self.last = (dx, dy);
        if at >= self.sync.0 {
            let sync_rt = if runtime_now.is_finite() { runtime_now } else { self.sync.1 };
            self.sync = (at, sync_rt);
        }
    }

    /// Returns `[vx, vy]` in logical window points per second at `event_time` / `runtime_now`.
    #[doc(hidden)] pub fn velocity(&self, event_time: Option<f64>, runtime_now: f64) -> [f32; 2] {
        let now = self.clock_for(event_time, runtime_now);
        if !now.is_finite() {
            return [0.0, 0.0];
        }
        [self.x.release_velocity(now), self.y.release_velocity(now)]
    }

    /// Whether the most recent recorded drag sample falls within `idle_window` seconds of
    /// `runtime_now` on the runtime clock.
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn active_within(&self, runtime_now: f64, idle_window: f64) -> bool {
        runtime_now.is_finite()
            && self.sync.1.is_finite()
            && runtime_now + idle_window >= self.sync.1
            && runtime_now < self.sync.1 + idle_window
    }
}

/// Stationary duration (seconds) before a held pointer drag stops keeping display pacing active.
#[cfg_attr(not(any(target_os = "macos", target_os = "windows", any(test, feature = "test-helpers"))), allow(dead_code))]
#[doc(hidden)] pub const ACTIVE_DRAG_GESTURE_IDLE: f64 = 0.2;

impl RuntimeCore {
    /// Starts a 2D drag velocity tracker on the active input clock (touch event timestamp when
    /// inside a touch dispatch, otherwise [`Self::input_clock`]).
    #[doc(hidden)] pub fn start_drag_velocity(&self, touch: bool) -> DragVelocity {
        let runtime_now = self.input_clock();
        match self.pointer.touch.event_time.filter(|t| touch && t.is_finite()) {
            Some(at) => DragVelocity::new(at, runtime_now, true),
            None => DragVelocity::new(runtime_now, runtime_now, false),
        }
    }

    /// Evaluates `vel` at the active touch event timestamp or runtime input clock.
    #[inline]
    #[doc(hidden)] pub fn sample_drag_velocity(&self, vel: &DragVelocity) -> [f32; 2] {
        vel.velocity(self.pointer.touch.event_time, self.input_clock())
    }

    /// Resolves the timestamp (seconds) for an active drag event on `vel`'s steady clock epoch.
    #[inline]
    #[doc(hidden)] pub fn sample_drag_time(&self, vel: &DragVelocity) -> f64 {
        vel.clock_for(self.pointer.touch.event_time, self.input_clock())
    }

    /// Resolves the timestamp (seconds) for an incoming press or wheel event: the active finite
    /// touch timestamp when `touch` is true, otherwise [`Self::input_clock`].
    #[inline]
    #[doc(hidden)] pub fn event_time_for(&self, touch: bool) -> f64 {
        if touch && let Some(t) = self.pointer.touch.event_time.filter(|t| t.is_finite()) {
            return t;
        }
        let now = self.input_clock();
        if now.is_finite() { now } else { 0.0 }
    }

    /// Whether a held pointer drag (`on_drag`, `on_long_press_drag`, or `on_edge_drag`) recorded
    /// movement within [`ACTIVE_DRAG_GESTURE_IDLE`] on the runtime clock.
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn pointer_drag_gesture_active(&self) -> bool {
        let vel = self
            .pointer
            .press_held()
            .filter(|h| {
                h.drag_handler.is_some()
                    && !self.edit.selectable.phase.dragging()
                    && !self.edit.input_click.captured()
            })
            .map(|h| &h.vel)
            .or_else(|| self.pointer.long_press.active_drag_velocity())
            .or_else(|| self.pointer.touch.active_edge.as_ref().map(|e| e.vel.as_ref()));
        let Some(vel) = vel else { return false; };
        vel.active_within(self.now_clock(), ACTIVE_DRAG_GESTURE_IDLE)
    }

    /// Whether a phased trackpad scroll/momentum gesture or an active pointer drag is in flight.
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn input_gesture_active(&self) -> bool {
        self.wheel_gesture_active() || self.pointer_drag_gesture_active()
    }
}
