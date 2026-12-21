//! Optional per-window pointer coordinate mapping from logical window points into logical view
//! points, allowing apps that render their UI through a custom presentation transform (such as a
//! tilted 3D plane in a compositor scene) to remap or drop pointer, wheel, and touch input before
//! hit testing.
//!
//! When no mapping callback is installed ([`App::map_pointer`](crate::App::map_pointer),
//! [`OverlaySpec::map_pointer`](crate::OverlaySpec::map_pointer), or
//! [`Runtime::set_pointer_map`]), coordinates divide directly by [`RuntimeCore::zoom`] /
//! [`RuntimeCore::input_scale`] with no extra callback overhead.
//!
//! [`RuntimeCore::to_window`] (used for IME rects, popup/window menu placement, share anchors,
//! and titlebar/overlay hit regions), wheel scroll deltas, and OS file-drop coordinates continue
//! to use [`RuntimeCore::zoom`] unless the app transforms them itself.

use super::*;

#[inline]
fn finite_pair(x: f32, y: f32) -> Option<(f32, f32)> {
    (x.is_finite() && y.is_finite()).then_some((x, y))
}

impl RuntimeCore {
    /// Whether the pointer has left the view or mapped off-plane while a press holds capture.
    #[inline]
    #[doc(hidden)] pub fn pointer_left(&self) -> bool {
        self.pointer.left()
    }

    /// Converts physical surface pixels into view points (dividing by [`Self::input_scale`] =
    /// scale × zoom).
    #[inline]
    #[doc(hidden)] pub fn physical_point(&self, x: f64, y: f64) -> (f32, f32) {
        let scale = self.input_scale();
        (x as f32 / scale, y as f32 / scale)
    }

    /// Converts logical window points (CSS pixels on web) into view points (dividing by
    /// [`Self::zoom`]).
    #[inline]
    #[doc(hidden)] pub fn window_point(&self, x: f32, y: f32) -> (f32, f32) {
        let zoom = self.zoom();
        (x / zoom, y / zoom)
    }

    /// Maps a logical window point `(x, y)` (before `Cx::zoom`) into a logical view point,
    /// returning `None` for non-finite inputs, off-plane/occluded results, or non-finite callback
    /// outputs. Falls back to dividing by [`Self::zoom`] when no pointer map is installed.
    #[inline]
    #[doc(hidden)] pub fn map_window_point(
        &self,
        app: &dyn ViewDriver,
        x: f32,
        y: f32,
    ) -> Option<(f32, f32)> {
        let pt = finite_pair(x, y)?;
        if app.has_pointer_map() {
            return app.map_pointer(pt).and_then(|(vx, vy)| finite_pair(vx, vy));
        }
        let zoom = self.zoom();
        if !zoom.is_finite() || zoom <= 0.0 {
            return None;
        }
        let (vx, vy) = self.window_point(pt.0, pt.1);
        finite_pair(vx, vy)
    }

    /// Maps a physical surface pixel point `(x, y)` into a logical view point, returning `None`
    /// for non-finite inputs, invalid scales, off-plane/occluded results, or non-finite callback
    /// outputs.
    ///
    /// When a pointer map is installed, physical pixels are divided by [`Self::window_scale`]
    /// (logical window points, independent of `Cx::zoom`) before invoking the callback. Otherwise
    /// physical pixels are divided directly by [`Self::input_scale`] (`window_scale * zoom`).
    #[inline]
    #[doc(hidden)] pub fn map_physical_point(
        &self,
        app: &dyn ViewDriver,
        x: f64,
        y: f64,
    ) -> Option<(f32, f32)> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        if app.has_pointer_map() {
            let scale = self.window_scale();
            if !scale.is_finite() || scale <= 0.0 {
                return None;
            }
            let (wx, wy) = finite_pair(x as f32 / scale, y as f32 / scale)?;
            return app.map_pointer((wx, wy)).and_then(|(vx, vy)| finite_pair(vx, vy));
        }
        let scale = self.input_scale();
        if !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        let (vx, vy) = self.physical_point(x, y);
        finite_pair(vx, vy)
    }

    /// Leaves pointer hover after a move mapped off-plane (`None`), returning `true` only when
    /// visible hover, active-press inside state, link hover, help, or dirty state changed.
    ///
    /// Repeated off-plane moves stay quiet (`false`) so moving a cursor across a 3D scene outside
    /// the UI does not schedule redundant redraws.
    #[doc(hidden)] pub fn observe_pointer_leave(&mut self) -> bool {
        if self.pointer_position_locked() {
            return false;
        }
        let had_pos = self.pointer.pos.is_some();
        let was_left = self.pointer.left();
        if !had_pos && self.pointer.hovered.is_none() && !self.pointer.app_drag.has_hover() {
            return false;
        }
        if self.pointer.captured()
            && was_left
            && self.pointer.hovered.is_none()
            && !self.pointer.app_drag.has_hover()
        {
            return false;
        }
        let was_dirty = self.commit.dirty;
        let queued = self.frame.queue.len();
        let capture_inside = self.pointer.press_inside();
        let prev_link = self.hovered_link();
        let prev_hovered = self.pointer.hovered.is_some();
        let prev_app_drag_hover = self.pointer.app_drag.has_hover();
        self.pointer_leave();
        (!was_dirty && self.commit.dirty)
            || self.frame.queue.len() != queued
            || self.pointer.press_inside() != capture_inside
            || self.hovered_link() != prev_link
            || prev_hovered
            || prev_app_drag_hover
            || self.pointer.left() != was_left
            || self.interaction_changes()
            || self.help_changes()
    }

    /// Maps a logical window pointer move and updates hover/drag state (or leaves hover when
    /// mapped to `None`). Returns `true` when the next frame has work to run or paint.
    #[inline]
    #[doc(hidden)] pub fn observe_window_pointer(
        &mut self,
        app: &dyn ViewDriver,
        x: f32,
        y: f32,
    ) -> bool {
        match self.map_window_point(app, x, y) {
            Some((vx, vy)) => self.observe_pointer(app, vx, vy),
            None => self.observe_pointer_leave(),
        }
    }

    /// Maps a physical surface pointer move and updates hover/drag state (or leaves hover when
    /// mapped to `None`). Returns `true` when the next frame has work to run or paint.
    #[inline]
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn observe_physical_pointer(
        &mut self,
        app: &dyn ViewDriver,
        x: f64,
        y: f64,
    ) -> bool {
        match self.map_physical_point(app, x, y) {
            Some((vx, vy)) => self.observe_pointer(app, vx, vy),
            None => self.observe_pointer_leave(),
        }
    }

    /// Releases a mouse button while the pointer is off-plane (`None`) so active press, drag,
    /// secondary, text-selection, autoscroll, or pointer-lock captures never stick, without
    /// firing a spurious `on_press` or `on_secondary_press` click.
    #[doc(hidden)] pub fn release_off_plane(
        &mut self,
        app: &dyn ViewDriver,
        button: crate::PointerButton,
    ) -> bool {
        if self.pointer_position_locked() {
            match button {
                crate::PointerButton::Primary => self.pointer_up(app, 0.0, 0.0),
                crate::PointerButton::Secondary => self.secondary_up(app, 0.0, 0.0),
                other => self.button_up(app, 0.0, 0.0, other),
            }
            return true;
        }
        let active = self.pointer_captured()
            || self.pointer.any_button_down()
            || self.pointer.autoscroll_armed();
        let prev_pos = self.pointer.pos;
        self.pointer_leave();
        if !active {
            return false;
        }
        if button == crate::PointerButton::Secondary {
            // Suppress a spurious `on_secondary_press` / context menu at the last on-plane point
            // while still allowing any held secondary drag to complete with `Phase::Up`.
            self.pointer.clear_secondary();
        }
        if !self.pointer.captured() && self.edit.selectable.phase.drag_active() {
            self.pointer.note_button_up(button);
            self.cancel_pointer();
            return true;
        }
        if let Some((lx, ly)) = self.pointer.pos.or(prev_pos) {
            self.pointer.pos = Some((lx, ly));
            match button {
                crate::PointerButton::Primary => self.pointer_up(app, lx, ly),
                crate::PointerButton::Secondary => self.secondary_up(app, lx, ly),
                other => self.button_up(app, lx, ly, other),
            }
            if !self.pointer.captured() {
                self.pointer_leave();
            }
        } else {
            self.pointer.note_button_up(button);
            if self.pointer_captured() || self.pointer.autoscroll_armed() {
                self.cancel_pointer();
            }
        }
        true
    }

    /// Maps a logical window-point button press or release and dispatches it.
    #[doc(hidden)] pub fn dispatch_window_button(
        &mut self,
        app: &mut dyn AppDriver,
        x: f32,
        y: f32,
        button: crate::PointerButton,
        pressed: bool,
    ) -> bool {
        let Some((vx, vy)) = self.map_window_point(app, x, y) else {
            if pressed {
                self.pointer_leave();
                return false;
            }
            return self.release_off_plane(app, button);
        };
        match (button, pressed) {
            (crate::PointerButton::Primary, true) => self.pointer_down(app, vx, vy),
            (crate::PointerButton::Primary, false) => self.pointer_up(app, vx, vy),
            (crate::PointerButton::Secondary, true) => self.secondary_down(vx, vy),
            (crate::PointerButton::Secondary, false) => self.secondary_up(app, vx, vy),
            (other, true) => self.button_down(app, vx, vy, other),
            (other, false) => self.button_up(app, vx, vy, other),
        }
        true
    }

    /// Maps a logical window-point wheel scroll `(x, y)` (position mapped, deltas divided by
    /// `zoom`) and dispatches it. Returns `false` when the position maps to `None` or deltas are
    /// non-finite.
    #[doc(hidden)] pub fn dispatch_window_wheel(
        &mut self,
        app: &dyn ViewDriver,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
    ) -> bool {
        if !dx.is_finite() || !dy.is_finite() {
            return false;
        }
        let Some((vx, vy)) = self.map_window_point(app, x, y) else {
            return false;
        };
        let zoom = self.zoom();
        if !zoom.is_finite() || zoom <= 0.0 {
            return false;
        }
        let (dx, dy) = (dx / zoom, dy / zoom);
        if dx == 0.0 && !self.hears_wheel() {
            self.wheel(vx, vy, dy);
        } else {
            self.wheel_xy(vx, vy, dx, dy);
        }
        true
    }

    /// Dispatches a touch event whose coordinates have already been mapped to `Option<(f32, f32)>`.
    ///
    /// Off-plane starts and moves are ignored (`false`). Off-plane ends or cancellations cancel
    /// that finger at its last mapped position when it is currently tracked so touch capture never
    /// sticks and never fires a spurious tap, while untracked off-plane lifts stay ignored.
    #[doc(hidden)] pub fn dispatch_mapped_touch(
        &mut self,
        app: &mut dyn AppDriver,
        id: u64,
        phase: TouchPhase,
        mapped: Option<(f32, f32)>,
        time: f64,
        pointer: cx::PrimaryPointer,
    ) -> bool {
        if let Some((vx, vy)) = mapped {
            self.touch_with_pointer(app, id, phase, vx, vy, time, pointer);
            return true;
        }
        if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            let raw_pos = self.pointer.touch.raw.last_window_pos(id);
            let tracked = raw_pos.is_some()
                || self.pointer.gesture_arena.has_contact(id)
                || self.pointer.touch.state().has_contact(id);
            if tracked {
                let (lx, ly) = raw_pos
                    .or_else(|| self.pointer.touch.state().contact_pos(id))
                    .or_else(|| self.pointer())
                    .unwrap_or((0.0, 0.0));
                self.touch_with_pointer(app, id, TouchPhase::Cancelled, lx, ly, time, pointer);
                return true;
            }
        }
        false
    }
}

#[allow(dead_code)]
impl<S: 'static> Runtime<S> {
    /// Installs a callback mapping logical window points `(x, y)` (physical pixels divided by
    /// [`Self::window_scale`], independent of `Cx::zoom`) to logical view points `(vx, vy)` for
    /// hit testing, or `None` when the pointer is off the UI (for example off a 3D plane or
    /// occluded).
    ///
    /// Non-finite inputs are rejected as `None` without calling `f`, and non-finite outputs from
    /// `f` are also treated as `None`. Call [`Self::clear_pointer_map`] to restore the default
    /// `Zoom` mapping.
    ///
    /// [`Self::to_window`], wheel scroll deltas, and OS file-drop coordinates continue to use
    /// [`Self::zoom`]; apps that place native popups or IME rects against a transformed surface
    /// transform those rects on their side.
    pub fn set_pointer_map(
        &mut self,
        f: impl Fn(&S, (f32, f32)) -> Option<(f32, f32)> + 'static,
    ) {
        self.hooks.map_pointer = Some(std::rc::Rc::new(f));
    }

    /// Clears any custom pointer mapping installed via [`App::map_pointer`](crate::App::map_pointer)
    /// or [`Self::set_pointer_map`], restoring the default [`Self::zoom`] division with zero
    /// callback overhead.
    #[inline]
    pub fn clear_pointer_map(&mut self) {
        self.hooks.map_pointer = None;
    }

    /// Whether a custom pointer mapping callback is currently installed on this runtime.
    #[inline]
    pub fn has_pointer_map(&self) -> bool {
        self.hooks.map_pointer.is_some()
    }

    /// Maps a logical window point `(x, y)` into logical view points using the installed pointer
    /// map, or divides by [`Self::zoom`] when no map is installed.
    #[inline]
    pub fn map_window_point(&self, x: f32, y: f32) -> Option<(f32, f32)> {
        let (core, app) = self.split();
        core.map_window_point(&app, x, y)
    }

    /// Maps physical surface pixels `(x, y)` into logical view points using the installed pointer
    /// map (first dividing by [`Self::window_scale`]), or divides by [`Self::input_scale`] when
    /// no map is installed.
    #[inline]
    pub fn map_physical_point(&self, x: f64, y: f64) -> Option<(f32, f32)> {
        let (core, app) = self.split();
        core.map_physical_point(&app, x, y)
    }

    /// Feeds a pointer move in logical window points through the installed pointer map (or
    /// default [`Self::zoom`]), leaving hover when mapped to `None`. Returns `true` when visible
    /// state changed and a frame should be rendered.
    pub fn window_pointer_move(&mut self, x: f32, y: f32) -> bool {
        let mut out = false;
        self.run_scoped_driver_dyn(&mut |core, app| {
            out = core.observe_window_pointer(app, x, y);
        });
        out
    }

    /// Feeds a primary pointer press in logical window points through the installed pointer map.
    /// Returns `false` and clears hover when the point maps to `None`.
    pub fn window_pointer_down(&mut self, x: f32, y: f32) -> bool {
        let mut out = false;
        self.run_scoped_driver_dyn(&mut |core, app| {
            out = core.dispatch_window_button(app, x, y, crate::PointerButton::Primary, true);
        });
        out
    }

    /// Feeds a primary pointer release in logical window points through the installed pointer map.
    /// When mapped to `None`, any active capture releases cleanly without sticking or firing a
    /// spurious click.
    pub fn window_pointer_up(&mut self, x: f32, y: f32) -> bool {
        let mut out = false;
        self.run_scoped_driver_dyn(&mut |core, app| {
            out = core.dispatch_window_button(app, x, y, crate::PointerButton::Primary, false);
        });
        out
    }

    /// Feeds a secondary pointer press in logical window points through the installed pointer map.
    pub fn window_secondary_down(&mut self, x: f32, y: f32) -> bool {
        let mut out = false;
        self.run_scoped_driver_dyn(&mut |core, app| {
            out = core.dispatch_window_button(app, x, y, crate::PointerButton::Secondary, true);
        });
        out
    }

    /// Feeds a secondary pointer release in logical window points through the installed pointer
    /// map. When mapped to `None`, suppresses spurious secondary clicks while ending any held
    /// secondary drag cleanly.
    pub fn window_secondary_up(&mut self, x: f32, y: f32) -> bool {
        let mut out = false;
        self.run_scoped_driver_dyn(&mut |core, app| {
            out = core.dispatch_window_button(app, x, y, crate::PointerButton::Secondary, false);
        });
        out
    }

    /// Feeds an arbitrary pointer button press in logical window points through the installed
    /// pointer map.
    pub fn window_button_down(&mut self, x: f32, y: f32, button: crate::PointerButton) -> bool {
        let mut out = false;
        self.run_scoped_driver_dyn(&mut |core, app| {
            out = core.dispatch_window_button(app, x, y, button, true);
        });
        out
    }

    /// Feeds an arbitrary pointer button release in logical window points through the installed
    /// pointer map.
    pub fn window_button_up(&mut self, x: f32, y: f32, button: crate::PointerButton) -> bool {
        let mut out = false;
        self.run_scoped_driver_dyn(&mut |core, app| {
            out = core.dispatch_window_button(app, x, y, button, false);
        });
        out
    }

    /// Feeds a vertical wheel scroll at logical window point `(x, y)` (delta in window points,
    /// divided by [`Self::zoom`]). Returns `false` when `(x, y)` maps to `None` or `dy` is
    /// non-finite.
    pub fn window_wheel(&mut self, x: f32, y: f32, dy: f32) -> bool {
        let mut out = false;
        self.run_scoped_driver_dyn(&mut |core, app| {
            out = core.dispatch_window_wheel(app, x, y, 0.0, dy);
        });
        out
    }

    /// Feeds a 2D wheel scroll at logical window point `(x, y)` (deltas in window points, divided
    /// by [`Self::zoom`]). Returns `false` when `(x, y)` maps to `None` or a delta is non-finite.
    pub fn window_wheel_xy(&mut self, x: f32, y: f32, dx: f32, dy: f32) -> bool {
        let mut out = false;
        self.run_scoped_driver_dyn(&mut |core, app| {
            out = core.dispatch_window_wheel(app, x, y, dx, dy);
        });
        out
    }

    /// Feeds a touch event in logical window points through the installed pointer map.
    /// Off-plane starts and moves are ignored; off-plane ends cancel any active touch cleanly.
    pub fn window_touch(
        &mut self,
        id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
        time: f64,
    ) -> bool {
        let mut out = false;
        self.run_scoped_driver_dyn(&mut |core, app| {
            let mapped = core.map_window_point(app, x, y);
            out = core.dispatch_mapped_touch(
                app,
                id,
                phase,
                mapped,
                time,
                cx::PrimaryPointer::Touch,
            );
        });
        out
    }
}
