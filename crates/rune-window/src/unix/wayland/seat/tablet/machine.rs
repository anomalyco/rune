//! Pure `tablet-v2` button mapping, wheel conversion, and per-tool frame-batching state machine.

use crate::dpi::LogicalPosition;
use crate::event::{MouseButton, MouseScrollDelta};
use crate::platform::stylus::{
    PendingStylusAxes, StylusTelemetry, StylusToolKind, TabletToolAxes,
};
use crate::window::WindowId;

use super::super::pointer::{
    record_pointer_button, take_held_pointer_buttons, wayland_button_to_mouse,
};

/// Linux `input-event-codes.h` primary pointer button (used for stylus tip contact).
pub(crate) const BTN_LEFT: u32 = 0x110;
/// Linux `input-event-codes.h` secondary pointer button.
pub(crate) const BTN_RIGHT: u32 = 0x111;
/// Linux `input-event-codes.h` middle pointer button.
pub(crate) const BTN_MIDDLE: u32 = 0x112;
/// Linux `input-event-codes.h` primary stylus barrel button.
pub(crate) const BTN_STYLUS: u32 = 0x14b;
/// Linux `input-event-codes.h` secondary stylus barrel button.
pub(crate) const BTN_STYLUS2: u32 = 0x14c;

/// Standard wheel degrees per discrete logical click.
const WHEEL_DEGREES_PER_CLICK: f64 = 15.0;

/// Normalizes a Linux stylus button code to its conventional pointer button code
/// (`BTN_STYLUS` -> `BTN_RIGHT`, `BTN_STYLUS2` -> `BTN_MIDDLE`), leaving other codes unchanged.
#[inline]
pub(crate) const fn tablet_button_to_linux_pointer(button: u32) -> u32 {
    match button {
        BTN_STYLUS => BTN_RIGHT,
        BTN_STYLUS2 => BTN_MIDDLE,
        other => other,
    }
}

/// Maps a Linux tablet-tool button code to [`MouseButton`].
#[inline]
pub(crate) const fn tablet_button_to_mouse(button: u32) -> MouseButton {
    wayland_button_to_mouse(tablet_button_to_linux_pointer(button))
}

/// Converts accumulated `zwp_tablet_tool_v2.wheel` deltas from one frame into a
/// [`MouseScrollDelta`], preferring discrete `clicks` over `degrees` per the protocol.
#[inline]
pub(crate) fn tablet_wheel_delta(degrees: f64, clicks: i32) -> Option<MouseScrollDelta> {
    if clicks != 0 {
        let lines = (-i64::from(clicks)) as f32;
        return Some(MouseScrollDelta::LineDelta(0.0, if lines == 0.0 { 0.0 } else { lines }));
    }
    if degrees.is_finite() && degrees != 0.0 {
        let lines = (-degrees / WHEEL_DEGREES_PER_CLICK) as f32;
        if lines.is_finite() && lines != 0.0 {
            return Some(MouseScrollDelta::LineDelta(0.0, lines));
        }
    }
    None
}

/// One action emitted when a `zwp_tablet_tool_v2.frame` batch flushes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ToolAction {
    Leave { window_id: WindowId, lost_capture: bool },
    Enter { window_id: WindowId, serial: u32 },
    Motion {
        window_id: WindowId,
        position: LogicalPosition<f64>,
        time_ms: u32,
        stylus: StylusTelemetry,
    },
    Button {
        window_id: WindowId,
        serial: Option<u32>,
        button: u32,
        pressed: bool,
        time_ms: u32,
        stylus: StylusTelemetry,
    },
    Wheel { window_id: WindowId, delta: MouseScrollDelta, time_ms: u32 },
}

#[derive(Clone, Debug, Default)]
struct PendingToolFrame {
    leave_before_enter: bool,
    proximity_in: Option<(u32, Option<WindowId>)>,
    motion: Option<(f64, f64)>,
    axes: PendingStylusAxes,
    /// `(serial, normalized_button, pressed, is_barrel)`.
    buttons: Vec<(Option<u32>, u32, bool, bool)>,
    wheel_degrees: f64,
    wheel_clicks: i32,
    proximity_out: bool,
}

/// Pure per-tool frame-batching state machine for `zwp_tablet_tool_v2`.
///
/// Buffers events until `frame(time)` so `proximity_in` (which carries no coordinates), `motion`,
/// and axis updates always resolve before `down`/`button` transitions, and `up`/release resolves
/// before `proximity_out` in the same hardware frame. Stationary axis changes (such as a pressure
/// or tilt ramp at a fixed coordinate) emit a `Motion` at the last known position so downstream
/// telemetry consumers observe every hardware frame in order.
#[derive(Clone, Debug, Default)]
pub(crate) struct TabletToolMachine {
    pointer_id: u64,
    focus: Option<(WindowId, u32)>,
    last_pos: Option<(f64, f64)>,
    axes: TabletToolAxes,
    held_buttons: Vec<u32>,
    pending: PendingToolFrame,
}

impl TabletToolMachine {
    pub(crate) fn with_pointer_id(pointer_id: u64) -> Self {
        Self { pointer_id, ..Self::default() }
    }

    pub(crate) fn on_tool_kind(&mut self, kind: StylusToolKind) {
        self.axes.set_tool_kind(kind);
    }

    pub(crate) fn on_proximity_in(&mut self, serial: u32, window_id: Option<WindowId>) {
        if self.pending.proximity_out {
            self.pending.leave_before_enter = true;
            self.pending.proximity_out = false;
        }
        self.pending.proximity_in = Some((serial, window_id));
    }

    pub(crate) fn on_proximity_out(&mut self) {
        self.pending.proximity_out = true;
    }

    pub(crate) fn on_motion(&mut self, x: f64, y: f64) {
        if x.is_finite() && y.is_finite() {
            self.pending.motion = Some((x, y));
        }
    }

    pub(crate) fn on_pressure(&mut self, pressure: u32) {
        self.pending.axes.set_pressure(pressure);
    }

    pub(crate) fn on_tilt(&mut self, tilt_x: f64, tilt_y: f64) {
        self.pending.axes.set_tilt(tilt_x, tilt_y);
    }

    pub(crate) fn on_rotation(&mut self, degrees: f64) {
        self.pending.axes.set_rotation(degrees);
    }

    pub(crate) fn on_slider(&mut self, position: i32) {
        self.pending.axes.set_slider(position);
    }

    pub(crate) fn on_down(&mut self, serial: u32) {
        self.pending.buttons.push((Some(serial), BTN_LEFT, true, false));
    }

    pub(crate) fn on_up(&mut self) {
        self.pending.buttons.push((None, BTN_LEFT, false, false));
    }

    pub(crate) fn on_button(&mut self, serial: u32, button: u32, pressed: bool) {
        self.pending.buttons.push((
            Some(serial),
            tablet_button_to_linux_pointer(button),
            pressed,
            button == BTN_STYLUS,
        ));
    }

    pub(crate) fn on_wheel(&mut self, degrees: f64, clicks: i32) {
        if degrees.is_finite() {
            self.pending.wheel_degrees += degrees;
        }
        self.pending.wheel_clicks = self.pending.wheel_clicks.saturating_add(clicks);
    }

    pub(crate) fn flush_frame(&mut self, time_ms: u32) -> Vec<ToolAction> {
        let pending = std::mem::take(&mut self.pending);
        let mut out = Vec::new();

        if pending.leave_before_enter
            && let Some((window_id, lost_capture)) = self.clear_focus()
        {
            out.push(ToolAction::Leave { window_id, lost_capture });
        }

        if let Some((serial, next_window)) = pending.proximity_in {
            if let Some((prev, _)) = self.focus
                && Some(prev) != next_window
                && let Some((window_id, lost_capture)) = self.clear_focus()
            {
                out.push(ToolAction::Leave { window_id, lost_capture });
            }
            if let Some(window_id) = next_window {
                self.focus = Some((window_id, serial));
                out.push(ToolAction::Enter { window_id, serial });
            } else {
                self.focus = None;
            }
        }

        if let Some((window_id, _)) = self.focus {
            let axes_changed = self.axes.apply(pending.axes);
            let move_pos = if let Some(pos) = pending.motion {
                self.last_pos = Some(pos);
                Some(pos)
            } else if axes_changed {
                self.last_pos
            } else {
                None
            };
            if let Some((x, y)) = move_pos {
                let position = LogicalPosition::new(x, y);
                let stylus = self.axes.snapshot(self.pointer_id);
                out.push(ToolAction::Motion { window_id, position, time_ms, stylus });
            }
            for (serial, button, pressed, is_barrel) in pending.buttons {
                if is_barrel {
                    self.axes.set_barrel(pressed);
                }
                if button == BTN_LEFT && !pressed {
                    self.axes.on_tip_up();
                }
                record_pointer_button(&mut self.held_buttons, button, pressed);
                let stylus = self.axes.snapshot(self.pointer_id);
                out.push(ToolAction::Button { window_id, serial, button, pressed, time_ms, stylus });
            }
            if let Some(delta) = tablet_wheel_delta(pending.wheel_degrees, pending.wheel_clicks) {
                out.push(ToolAction::Wheel { window_id, delta, time_ms });
            }
        }

        if pending.proximity_out
            && let Some((window_id, lost_capture)) = self.clear_focus()
        {
            out.push(ToolAction::Leave { window_id, lost_capture });
        }

        out
    }

    pub(crate) fn clear_focus(&mut self) -> Option<(WindowId, bool)> {
        let (window_id, _) = self.focus.take()?;
        self.last_pos = None;
        self.axes.reset_proximity();
        let lost_capture = take_held_pointer_buttons(&mut self.held_buttons);
        Some((window_id, lost_capture))
    }

    pub(crate) fn on_removed(&mut self) -> Option<(WindowId, bool)> {
        self.pending = PendingToolFrame::default();
        self.clear_focus()
    }

    pub(crate) fn on_window_closed(&mut self, window_id: WindowId) {
        if self.focus.is_some_and(|(wid, _)| wid == window_id) {
            self.clear_focus();
        }
        if let Some((_, ref mut target)) = self.pending.proximity_in
            && *target == Some(window_id)
        {
            *target = None;
        }
    }

    #[inline]
    pub(crate) fn focused_window(&self) -> Option<(WindowId, u32)> {
        self.focus
    }

    #[inline]
    pub(crate) fn has_held_buttons(&self) -> bool {
        !self.held_buttons.is_empty()
    }
}
