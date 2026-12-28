//! First-class long-press gesture lifecycle (`El::on_long_press`, `El::on_long_press_drag`,
//! `El::long_press_delay`, `El::long_press_pointer_kinds`), decoupled from `on_secondary_press`
//! and in-app payload drags.
//!
//! All timing runs on Rune's runtime clock (`now_clock()` / `self.clock` exposed through
//! `poll_wake_deadline` -> `Runtime::next_wake()`) with zero `Instant::now` calls. Touch holds
//! piggyback on `touch.rs`'s `HoldState` sub-machine (overriding web `HostContextMenu` to
//! `ConfirmingTimer` whenever an explicit long-press target owns the hold), while primary
//! mouse/pen holds arm [`ArmedMouse`] directly inside [`LongPressState`].

use crate::runtime::types::TreeState;

use super::pointer::velocity::DragVelocity;
use super::touch::{HoldEvent, TouchHoldPolicy};
use super::*;

struct ArmedMouse {
    path: types::NodePath,
    origin: (f32, f32),
    pos: (f32, f32),
    due: f64,
    slop: Option<f32>,
    press_mods: crate::Mods,
    activation: Option<crate::PressActivation>,
    telemetry: crate::el::PointerTelemetry,
}

struct ArmedTouch {
    path: types::NodePath,
    /// `true` unless a strict descendant owns a pending `drag_payload` / `on_drag_payload`
    /// source that gets first shot at touch hold lifting.
    owns_timer: bool,
    down_time: f64,
    down_clock: f64,
}

struct ActiveLongPressDrag {
    path: types::NodePath,
    origin: (f32, f32),
    pos: (f32, f32),
    #[doc(hidden)] pub touch: bool,
    left: bool,
    activation: Option<crate::PressActivation>,
    last_drag: Drag,
    vel: Box<DragVelocity>,
    handler: crate::el::DragFn,
}

/// Per-window long-press state stored on [`capture::PointerState`].
#[derive(Default)]
#[doc(hidden)] pub struct LongPressState {
    mouse_armed: Option<ArmedMouse>,
    touch_armed: Option<ArmedTouch>,
    active_drag: Option<ActiveLongPressDrag>,
    /// Fallback handlers for cancelled `Action::LongPressDrag` `Phase::Up` events whose element
    /// left the tree, became inert/disabled, or dropped `on_long_press_drag`.
    gone: Vec<(types::NodePath, crate::el::DragFn)>,
    drag_data: f32,
    drag_data_xy: [f32; 2],
    drag_data_rect: [f32; 4],
}

impl LongPressState {
    #[inline]
    #[doc(hidden)] pub fn disarm_mouse(&mut self) {
        self.mouse_armed = None;
    }

    #[inline]
    #[doc(hidden)] pub fn disarm_touch(&mut self) {
        self.touch_armed = None;
    }

    #[inline]
    #[doc(hidden)] pub fn has_active_drag(&self) -> bool {
        self.active_drag.is_some()
    }

    #[inline]
    #[doc(hidden)] pub fn active_drag_path(&self) -> Option<&str> {
        self.active_drag.as_ref().map(|a| a.path.as_str())
    }

    #[cfg_attr(not(any(target_os = "macos", target_os = "windows", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn active_drag_velocity(&self) -> Option<&DragVelocity> {
        self.active_drag.as_ref().map(|a| a.vel.as_ref())
    }

    #[inline]
    #[doc(hidden)] pub fn is_active(&self) -> bool {
        self.mouse_armed.is_some() || self.active_drag.is_some()
    }

    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn has_touch_armed(&self) -> bool {
        self.touch_armed.is_some()
    }

    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn touch_uses_rune_timer(&self) -> bool {
        self.touch_armed.as_ref().is_some_and(|a| a.owns_timer)
    }

    #[inline]
    #[doc(hidden)] pub fn active_left(&self) -> bool {
        self.active_drag.as_ref().is_some_and(|a| a.left)
    }

    #[inline]
    #[doc(hidden)] pub fn set_active_left(&mut self, out: bool) {
        if let Some(active) = self.active_drag.as_mut() {
            active.left = out;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn window_moved(&mut self, dx: f32, dy: f32) {
        if let Some(armed) = self.mouse_armed.as_mut() {
            armed.origin = (armed.origin.0 - dx, armed.origin.1 - dy);
            armed.pos = (armed.pos.0 - dx, armed.pos.1 - dy);
        }
        if let Some(active) = self.active_drag.as_mut() {
            active.origin = (active.origin.0 - dx, active.origin.1 - dy);
            active.pos = (active.pos.0 - dx, active.pos.1 - dy);
        }
    }

    #[doc(hidden)] pub fn rebind_path(&mut self, old: &str, next: &str) {
        if let Some(armed) = self.mouse_armed.as_mut().filter(|a| a.path == old) {
            armed.path = types::NodePath::from(next);
        }
        if let Some(armed) = self.touch_armed.as_mut().filter(|a| a.path == old) {
            armed.path = types::NodePath::from(next);
        }
        if let Some(active) = self.active_drag.as_mut().filter(|a| a.path == old) {
            active.path = types::NodePath::from(next);
        }
    }

    #[doc(hidden)] pub fn cancel_if_inside(&mut self, tree: &TreeState, scroll_id: NodeId) {
        let Some(path) = self.mouse_armed.as_ref().map(|a| a.path.as_str()) else { return };
        let Some(i) = tree.find_path(path, |_| true) else { return };
        if std::iter::successors(tree.parent_of(i), |&p| tree.parent_of(p)).any(|p| tree.node(p).id == scroll_id) {
            self.mouse_armed = None;
        }
    }

    #[doc(hidden)] pub fn clear(&mut self) {
        self.mouse_armed = None;
        self.touch_armed = None;
        self.active_drag = None;
        self.gone.clear();
        self.drag_data = 0.0;
        self.drag_data_xy = [0.0; 2];
        self.drag_data_rect = [0.0; 4];
    }

    #[inline]
    fn take_gone(&mut self, path: &str) -> Option<crate::el::DragFn> {
        self.gone.iter().position(|g| g.0 == path).map(|i| self.gone.remove(i).1)
    }
}

impl capture::PointerState {
    /// Next wake deadline on the runtime clock for an armed mouse/pen primary long press.
    #[inline]
    #[doc(hidden)] pub fn mouse_long_press_deadline(&self) -> Option<f64> {
        self.long_press.mouse_armed.as_ref().map(|a| a.due)
    }
}

#[inline]
fn is_strict_descendant(child: &str, ancestor: &str) -> bool {
    if ancestor.is_empty() {
        return !child.is_empty();
    }
    child.strip_prefix(ancestor).is_some_and(|rest| rest.starts_with('/'))
}

impl RuntimeCore {
    #[inline]
    fn live_long_press_index(&self, path: &str, kind: crate::PointerKind) -> Option<usize> {
        let i = self.live_index(path)?;
        (self.allowed(i)
            && !self.node_disabled(i)
            && self.tree.node(i)
                .handlers
                .long_press
                .as_deref()
                .is_some_and(|s| s.has_handler() && s.allows_pointer_kind(kind)))
        .then_some(i)
    }

    #[inline]
    fn live_long_press_drag_index(&self, path: &str) -> Option<usize> {
        let i = self.live_index(path)?;
        (self.allowed(i)
            && !self.node_disabled(i)
            && self.tree.node(i).handlers.long_press.as_deref().is_some_and(|s| s.on_drag.is_some()))
        .then_some(i)
    }

    /// Innermost live, allowed, enabled node on the hit chain at `(x, y)` that declares
    /// `El::on_long_press` or `El::on_long_press_drag`, plus its optional per-element delay override.
    ///
    /// Stops at the innermost live, enabled long-press handler even when `kind` is excluded by its
    /// `El::long_press_pointer_kinds` mask, returning `None` without bubbling to ancestor
    /// long-press handlers so a disallowed pointer kind stays an ordinary click or drag.
    #[doc(hidden)] pub fn long_press_target(
        &self,
        x: f32,
        y: f32,
        kind: crate::PointerKind,
    ) -> Option<(types::NodePath, Option<f64>)> {
        if self.modal_blocking_point(x, y).is_some() {
            return None;
        }
        let id = self.top_hit_id_at(x, y)?;
        let mut at = Some(self.tree.slot_of_id(id)?);
        while let Some(i) = at {
            if self.subtree_exiting(i) || !self.allowed(i) {
                break;
            }
            let n = self.tree.node(i);
            if let Some(spec) = n.handlers.long_press.as_deref()
                && spec.has_handler()
                && !self.node_disabled(i)
            {
                return spec.allows_pointer_kind(kind).then(|| (n.path.clone(), spec.delay));
            }
            at = n.parent();
        }
        None
    }

    /// Whether a `Mode::Pending` touch at `(x, y)` should arm the hold timer: an explicit
    /// long-press target always arms even on `on_drag` elements without `on_secondary_press`.
    #[doc(hidden)] pub fn touch_should_arm_hold(&self, x: f32, y: f32) -> bool {
        self.long_press_target(x, y, crate::PointerKind::Touch).is_some()
            || !self.press_suppresses_hold()
    }

    /// Updates touch long-press state on `touch_down` and builds the [`HoldEvent`] for `step_hold`.
    /// When an explicit `on_long_press` / `on_long_press_drag` target owns the hold, web
    /// `HostContextMenu` is downgraded to `ConfirmingTimer` so Rune's own clock enforces `delay`.
    #[doc(hidden)] pub fn prepare_touch_hold(
        &mut self,
        start_hold: bool,
        allow_long_press: bool,
        origin: (f32, f32),
        now: f64,
        event_time: f64,
        policy: TouchHoldPolicy,
    ) -> HoldEvent {
        self.pointer.long_press.disarm_touch();
        if !start_hold {
            return HoldEvent::Cancel;
        }
        let mut effective_policy = policy;
        let mut delay = self.touch_long_press();
        if allow_long_press
            && let Some((path, custom_delay)) =
                self.long_press_target(origin.0, origin.1, crate::PointerKind::Touch)
        {
            let inner_payload = self
                .pointer
                .app_drag
                .pending_path()
                .is_some_and(|pending| is_strict_descendant(pending, &path));
            let owns_timer = !inner_payload;
            if owns_timer {
                if let Some(d) = custom_delay {
                    delay = d;
                }
                if effective_policy == TouchHoldPolicy::HostContextMenu {
                    effective_policy = TouchHoldPolicy::ConfirmingTimer;
                }
            }
            self.pointer.long_press.touch_armed = Some(ArmedTouch {
                path,
                owns_timer,
                down_time: event_time,
                down_clock: self.input_clock(),
            });
        }
        HoldEvent::Start { now, event_time, policy: effective_policy, delay }
    }

    /// Resolves a fired touch hold at `pending` (`Some(pos)` for `Mode::Pending`, `None` for
    /// `Mode::WindowDragPending`). Returns `(lift_drag, secondary)` for `TouchInput::HoldFired`.
    #[doc(hidden)] pub fn resolve_touch_hold(&mut self, app: &dyn ViewDriver, pending: Option<(f32, f32)>) -> (bool, bool) {
        let armed = self.pointer.long_press.touch_armed.take();
        let Some(pos) = pending else {
            return (false, true);
        };
        if let Some(armed) = armed {
            if !armed.owns_timer && self.try_lift_touch_app_drag(app, pos) {
                return (true, false);
            }
            if let Some(started_drag) = self.fire_long_press_target(
                &armed.path,
                pos,
                true,
                crate::PointerKind::Touch,
                self.pointer.touch.down_mods,
                None,
                Some((armed.down_time, armed.down_clock)),
            ) {
                return (started_drag, false);
            }
            if armed.owns_timer {
                return (false, false);
            }
        }
        let lift_drag = self.try_lift_touch_app_drag(app, pos);
        (lift_drag, !lift_drag)
    }

    /// Arms a primary mouse/pen long-press timer when `(x, y)` hits a live `on_long_press` or
    /// `on_long_press_drag` target.
    #[doc(hidden)] pub fn arm_mouse_long_press(
        &mut self,
        origin: (f32, f32),
        now: f64,
        activation: Option<crate::PressActivation>,
    ) {
        self.pointer.long_press.disarm_mouse();
        if self.pointer_position_locked() {
            return;
        }
        let telemetry = self.pointer.current_telemetry_with_touch(false);
        let Some((path, custom_delay)) =
            self.long_press_target(origin.0, origin.1, telemetry.kind)
        else {
            return;
        };
        let delay = custom_delay.unwrap_or_else(|| self.touch_long_press());
        let slop = self.live(&path).and_then(|i| self.tree.node(i).handlers.click_slop);
        self.pointer.long_press.mouse_armed = Some(ArmedMouse {
            path,
            origin,
            pos: origin,
            due: now + delay,
            slop,
            press_mods: self.kbd.held_mods,
            activation,
            telemetry,
        });
    }

    /// Tracks pointer drift for an armed mouse/pen hold, cancelling permanently past the element's
    /// `El::click_slop` (or `CLICK_SLOP` when unset).
    ///
    /// Preserves the originating pointer kind and `pointer_id` via `drag_telemetry` so a stray
    /// mouse move or second pointer within slop never overwrites an armed pen hold's telemetry.
    #[doc(hidden)] pub fn step_mouse_long_press_move(&mut self, x: f32, y: f32) {
        let Some(prev) = self.pointer.long_press.mouse_armed.as_ref().map(|a| a.telemetry) else {
            return;
        };
        let mut telemetry = self.pointer.drag_telemetry(prev);
        if telemetry.id == 0 {
            telemetry.id = prev.id;
        }
        let Some(armed) = self.pointer.long_press.mouse_armed.as_mut() else { return };
        if press_run::within_drag_slop_of(armed.origin, (x, y), false, armed.slop) {
            armed.pos = (x, y);
            armed.telemetry = telemetry;
        } else {
            self.pointer.long_press.mouse_armed = None;
        }
    }

    /// Fires a due mouse/pen long press on the runtime frame clock (`self.clock`).
    #[doc(hidden)] pub fn fire_mouse_long_press(&mut self) {
        if !self.pointer.long_press.mouse_armed.as_ref().is_some_and(|a| self.clock >= a.due) {
            return;
        }
        let Some(armed) = self.pointer.long_press.mouse_armed.take() else { return };
        self.with_pointer_telemetry(armed.telemetry, |rt| {
            let _ = rt.fire_long_press_target(
                &armed.path,
                armed.pos,
                false,
                armed.telemetry.kind,
                armed.press_mods,
                armed.activation,
                None,
            );
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn build_long_press_drag(
        &self,
        i: usize,
        phase: Phase,
        origin: (f32, f32),
        (x, y): (f32, f32),
        touch: bool,
        cancelled: bool,
        escaped: bool,
        press_mods: crate::Mods,
        velocity: [f32; 2],
        time: f64,
        telemetry: crate::el::PointerTelemetry,
    ) -> Drag {
        let n = self.tree.node(i);
        let r = self.node_target(i);
        let [lx, ly] = self.to_local(i, x, y);
        let [sx, sy] = self.to_local(i, origin.0, origin.1);
        Drag {
            phase,
            x: lx,
            y: ly,
            w: (r[2] - r[0]).max(0.0),
            h: (r[3] - r[1]).max(0.0),
            start_x: sx,
            start_y: sy,
            dx: x - origin.0,
            dy: y - origin.1,
            data: 0.0,
            data_xy: [0.0; 2],
            data_rect: [0.0; 4],
            clicks: 1,
            cancelled,
            escaped,
            rtl: n.flow() == crate::el::Flow::Rtl,
            touch,
            window: [x, y],
            screen: self.screen_at(x, y),
            edge: None,
            press_mods,
            velocity,
            time,
            frame_id: self.frame.active_frame_id(),
            telemetry,
        }
    }

    /// Fires `on_long_press` and/or begins `on_long_press_drag` on `path`. Returns `Some(true)` if
    /// an `on_long_press_drag` stream started, `Some(false)` if only `on_long_press` fired, or
    /// `None` if `path` is no longer a live, enabled long-press target.
    #[allow(clippy::too_many_arguments)]
    fn fire_long_press_target(
        &mut self,
        path: &str,
        pos: (f32, f32),
        touch: bool,
        kind: crate::PointerKind,
        press_mods: crate::Mods,
        activation: Option<crate::PressActivation>,
        touch_anchor: Option<(f64, f64)>,
    ) -> Option<bool> {
        let i = self.live_long_press_index(path, kind)?;
        let spec = self.tree.node(i).handlers.long_press.as_deref()?;
        let has_press = spec.on_press.is_some();
        let drag_handler = spec.on_drag.clone();
        if !has_press && drag_handler.is_none() {
            return None;
        }
        let target_path = self.tree.node(i).path.clone();
        let point = has_press.then(|| self.pointer_event(i, pos.0, pos.1).with_touch(touch));

        let _ = self.cancel_app_drag_with(false);
        self.drop_drag_out_request();
        self.edit.clear_input_click();
        if !self.cancel_drag() {
            self.drop_press();
        }
        self.pointer.clear_press_clicks();
        self.pointer.press.take_first();

        if let Some(ev) = point {
            self.frame.queue.push_press(Action::LongPress(target_path.clone(), ev, false), activation);
        }

        if let Some(handler) = drag_handler {
            let runtime_now = self.input_clock();
            let (vel, down_time) = match touch_anchor {
                Some((t_down, rt_down)) if t_down.is_finite() => {
                    let start = if runtime_now.is_finite() && rt_down.is_finite() {
                        t_down + (runtime_now - rt_down).max(0.0)
                    } else {
                        t_down
                    };
                    (Box::new(DragVelocity::new(start, runtime_now, true)), start)
                }
                _ => {
                    let start = if runtime_now.is_finite() { runtime_now } else { 0.0 };
                    (Box::new(DragVelocity::new(start, start, false)), start)
                }
            };
            let d = self.build_long_press_drag(
                i,
                Phase::Down,
                pos,
                pos,
                touch,
                false,
                false,
                press_mods,
                [0.0; 2],
                down_time,
                self.pointer.current_telemetry_with_touch(touch),
            );
            self.pointer.long_press.active_drag = Some(ActiveLongPressDrag {
                path: target_path.clone(),
                origin: pos,
                pos,
                touch,
                left: false,
                activation,
                last_drag: d,
                vel,
                handler,
            });
            self.pointer.hover_dirty = true;
            self.frame.queue.push_press(Action::LongPressDrag(target_path, d), activation);
            return Some(true);
        }

        Some(false)
    }

    /// Emits `Phase::Move` for an active `on_long_press_drag` stream when `(x, y)` or stylus/touch
    /// telemetry metrics changed.
    #[doc(hidden)] pub fn step_long_press_drag_move(&mut self, x: f32, y: f32) {
        let Some((path, origin, prev_pos, touch, press_mods, activation, prev_telemetry)) =
            self.pointer.long_press.active_drag.as_ref().map(|a| {
                (
                    a.path.clone(),
                    a.origin,
                    a.pos,
                    a.touch,
                    a.last_drag.press_mods,
                    a.activation,
                    a.last_drag.telemetry,
                )
            })
        else {
            return;
        };
        let telemetry = self.pointer.drag_telemetry(prev_telemetry);
        let telemetry_changed =
            telemetry.metrics.is_some() && telemetry.metrics != prev_telemetry.metrics;
        if prev_pos == (x, y) && !telemetry_changed {
            return;
        }
        let Some(i) = self.live_long_press_drag_index(&path) else {
            self.cancel_long_press_drag_with(false);
            return;
        };
        let (event_time, runtime_now) = (self.pointer.touch.event_time.filter(|_| touch), self.input_clock());
        let (velocity, time) = if let Some(active) = self.pointer.long_press.active_drag.as_mut() {
            active.vel.record(event_time, runtime_now, x - origin.0, y - origin.1);
            (active.vel.velocity(event_time, runtime_now), active.vel.clock_for(event_time, runtime_now))
        } else {
            ([0.0; 2], self.event_time_for(touch))
        };
        let d = self.build_long_press_drag(
            i,
            Phase::Move,
            origin,
            (x, y),
            touch,
            false,
            false,
            press_mods,
            velocity,
            time,
            telemetry,
        );
        if let Some(active) = self.pointer.long_press.active_drag.as_mut() {
            active.pos = (x, y);
            active.last_drag = d;
        }
        self.frame.queue.push_press(Action::LongPressDrag(path, d), activation);
    }

    /// Completes an active `on_long_press_drag` on primary release at `(x, y)`. Returns
    /// `Some(was_left)` when a drag was active and finished, or `None` when idle.
    #[doc(hidden)] pub fn finish_long_press_drag_on_up(&mut self, x: f32, y: f32) -> Option<bool> {
        let mut active = self.pointer.long_press.active_drag.take()?;
        let live = self.live_long_press_drag_index(&active.path);
        let (event_time, runtime_now) = (self.pointer.touch.event_time.filter(|_| active.touch), self.input_clock());
        let time = active.vel.clock_for(event_time, runtime_now);
        let telemetry = self.pointer.drag_telemetry(active.last_drag.telemetry);
        let d = match live {
            Some(i) => {
                active.vel.record(event_time, runtime_now, x - active.origin.0, y - active.origin.1);
                let velocity = active.vel.velocity(event_time, runtime_now);
                self.build_long_press_drag(
                    i,
                    Phase::Up,
                    active.origin,
                    (x, y),
                    active.touch,
                    false,
                    false,
                    active.last_drag.press_mods,
                    velocity,
                    time,
                    telemetry,
                )
            }
            None => {
                let (dx, dy) = (x - active.origin.0, y - active.origin.1);
                self.pointer.long_press.gone.push((active.path.clone(), active.handler));
                Drag {
                    phase: Phase::Up,
                    x: active.last_drag.start_x + dx,
                    y: active.last_drag.start_y + dy,
                    dx,
                    dy,
                    cancelled: true,
                    escaped: false,
                    window: [x, y],
                    screen: self.screen_at(x, y),
                    velocity: [0.0; 2],
                    time,
                    frame_id: self.frame.active_frame_id(),
                    telemetry,
                    ..active.last_drag
                }
            }
        };
        self.pointer.hover_dirty = true;
        self.frame.queue.push_press(Action::LongPressDrag(active.path, d), active.activation);
        Some(active.left)
    }

    /// Disarms any pending mouse/touch long press and cancels any active `on_long_press_drag`.
    #[doc(hidden)] pub fn cancel_long_press(&mut self) -> bool {
        self.pointer.long_press.disarm_mouse();
        self.pointer.long_press.disarm_touch();
        self.cancel_long_press_drag_with(false)
    }

    /// Cancels an active `on_long_press_drag`, queuing a cancelled `Phase::Up` (`escaped` true for
    /// Escape key cancellations) via its live or fallback handler.
    #[doc(hidden)] pub fn cancel_long_press_drag_with(&mut self, escaped: bool) -> bool {
        let Some(active) = self.pointer.long_press.active_drag.take() else { return false };
        let live = self.live_long_press_drag_index(&active.path);
        let handler = live
            .and_then(|i| self.tree.node(i).handlers.long_press.as_deref()?.on_drag.clone())
            .unwrap_or(active.handler);
        let pos = active.pos;
        let event_time = self.pointer.touch.event_time.filter(|_| active.touch);
        let time = active.vel.clock_for(event_time, self.input_clock());
        let telemetry = self.pointer.drag_telemetry(active.last_drag.telemetry);
        let d = match live {
            Some(i) if self.tree.built || self.tree.built_id_at(i) == Some(self.tree.node(i).id) => {
                self.build_long_press_drag(
                    i,
                    Phase::Up,
                    active.origin,
                    pos,
                    active.touch,
                    true,
                    escaped,
                    active.last_drag.press_mods,
                    [0.0; 2],
                    time,
                    telemetry,
                )
            }
            _ => {
                let (dx, dy) = (pos.0 - active.origin.0, pos.1 - active.origin.1);
                Drag {
                    phase: Phase::Up,
                    x: active.last_drag.start_x + dx,
                    y: active.last_drag.start_y + dy,
                    dx,
                    dy,
                    cancelled: true,
                    escaped,
                    window: [pos.0, pos.1],
                    screen: self.screen_at(pos.0, pos.1),
                    velocity: [0.0; 2],
                    time,
                    frame_id: self.frame.active_frame_id(),
                    telemetry,
                    ..active.last_drag
                }
            }
        };
        self.pointer.hover_dirty = true;
        self.pointer.long_press.gone.push((active.path.clone(), handler));
        self.frame.queue.push_press(Action::LongPressDrag(active.path, d), active.activation);
        true
    }

    /// After a commit: disarms any armed hold whose element left, started exiting, turned
    /// inert/disabled, dropped its long-press handlers, or narrowed `long_press_pointer_kinds` to
    /// exclude the held pointer; cancels an active `on_long_press_drag` under the same liveness
    /// conditions or refreshes its fallback handler when still live.
    #[doc(hidden)] pub fn sync_long_press(&mut self) {
        if let Some((path, kind)) = self
            .pointer
            .long_press
            .mouse_armed
            .as_ref()
            .map(|a| (a.path.clone(), a.telemetry.kind))
            && self.live_long_press_index(&path, kind).is_none()
        {
            self.pointer.long_press.disarm_mouse();
        }
        if let Some((path, owns_timer)) =
            self.pointer.long_press.touch_armed.as_ref().map(|a| (a.path.clone(), a.owns_timer))
            && self.live_long_press_index(&path, crate::PointerKind::Touch).is_none()
        {
            self.pointer.long_press.disarm_touch();
            if owns_timer {
                self.cancel_touch_hold();
            }
        }
        let Some(path) = self.pointer.long_press.active_drag.as_ref().map(|a| a.path.clone()) else {
            return;
        };
        if let Some(i) = self.live_long_press_drag_index(&path)
            && let Some(fresh) = self.tree.node(i).handlers.long_press.as_deref().and_then(|s| s.on_drag.clone())
        {
            if let Some(active) = self.pointer.long_press.active_drag.as_mut() {
                active.handler = fresh;
            }
            return;
        }
        self.cancel_long_press_drag_with(false);
    }

    #[doc(hidden)] pub fn run_long_press(&mut self, app: &mut dyn AppDriver, path: &str, point: PointerEvent, by_keys: bool, one: &mut Tx) -> bool {
        let Some(i) = (if by_keys {
            self.live_index(path).filter(|&i| self.allowed(i) && !self.node_disabled(i) && !self.node_press_disabled(i))
        } else {
            self.live_long_press_index(path, point.pointer_kind())
        }) else { return false };
        let Some(f) = self.tree.node(i).handlers.long_press.as_deref().and_then(|s| s.on_press.clone()) else {
            return false;
        };
        log_event!(self, "long press {path}");
        if by_keys { one.by_keys = true; }
        one.touch_tap = !by_keys && point.touch();
        one.press_point = Some(Box::new(point));
        f(app.states(), point, one);
        true
    }

    #[doc(hidden)] pub fn run_long_press_drag(&mut self, app: &mut dyn AppDriver, path: &str, mut d: Drag, one: &mut Tx) -> bool {
        let gone = (d.phase == Phase::Up && d.cancelled)
            .then(|| self.pointer.long_press.take_gone(path))
            .flatten();
        let Some(f) = gone.or_else(|| {
            self.node(path).and_then(|n| n.handlers.long_press.as_deref()?.on_drag.clone())
        }) else {
            return false;
        };
        if d.phase == Phase::Move {
            one.commit = one.commit.instant();
        }
        d.frame_id = one.frame_id;
        d.data = if d.phase == Phase::Down { 0.0 } else { self.pointer.long_press.drag_data };
        d.data_xy = if d.phase == Phase::Down { [0.0; 2] } else { self.pointer.long_press.drag_data_xy };
        d.data_rect = if d.phase == Phase::Down { [0.0; 4] } else { self.pointer.long_press.drag_data_rect };
        f(app.states(), &mut d, one);
        self.pointer.long_press.drag_data = d.data;
        self.pointer.long_press.drag_data_xy = d.data_xy;
        self.pointer.long_press.drag_data_rect = d.data_rect;
        if d.phase != Phase::Move {
            log_event!(self, "long press drag {:?} {path}", d.phase);
        }
        true
    }
}
