//! Touchscreen and pen input, as a browser handles it: the first finger is the primary
//! button. It presses where it lands, so a tap clicks; dragging an element that drags
//! (`El::on_drag`: a slider, a scroll bar) drags it; any other drag pans the scroll viewport
//! under the finger (`runtime/scroll/touch.rs`), flinging it on with momentum, and cancels
//! the press. A finger held still for [`LONG_PRESS`] is a secondary click there, as Chromium's
//! long press sends `contextmenu`: the press it began lets go without a click and the menu opens
//! under the finger, which then lifts on nothing. When a second finger lands with an
//! `El::on_magnify` handler under the fingers' midpoint, the first finger's pending press,
//! hold, drag or pan cancels cleanly without a click or fling, and two-finger pinches route to
//! `on_magnify` through [`touch_machine::step_touch`]; otherwise further fingers are ignored.
use crate::machine::{Attempt, Effects, Seq};

#[cfg(test)]
use super::touch_machine::Finger;
use super::touch_machine::{
    Mode, SlopResolution, TouchEffect, TouchInput, TouchState, TwoFingerTargets, step_touch,
};
mod raw;
pub(in crate::runtime) use raw::RawTouchAction;
use super::*;
/// A finger held still this long (seconds) opens the menu under it (Chromium's
/// `long_press_time_in_ms`).
const LONG_PRESS: f64 = 0.5;
/// Fallback hold deadline (seconds) behind the browser's live `contextmenu` event under
/// `TouchHoldPolicy::HostContextMenu`: clears Android's longest Touch & Hold accessibility delay
/// (1500 ms + 100 ms tap timeout) while still guaranteeing a long press if a browser never sends
/// `contextmenu` (spoofed UA, embedded WebView, or kiosk).
const HOST_HOLD_FALLBACK: f64 = 1.7;

/// A host's touch phase, as winit reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchPhase {
    Started,
    Moved,
    Ended,
    /// The system took the touch (a gesture of its own): nothing it pressed is clicked.
    Cancelled,
}

/// How a touch hold timer turns into a secondary press.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) enum TouchHoldPolicy {
    /// Fire the secondary press directly when `clock >= due` (native hosts and headless default).
    #[default]
    DirectTimer,
    /// When `clock >= due`, wait one low-priority host turn (`TouchHoldCommand::Confirm`) so any
    /// queued release or move drains before confirming the hold (web iOS/iPadOS, Windows, macOS).
    ConfirmingTimer,
    /// Trust the browser's live `contextmenu` event (`HoldEvent::HostHold`) while arming a
    /// `HOST_HOLD_FALLBACK` confirming timer behind it so a wrong platform guess still gets a
    /// long press and no hold ever fires twice (web Android, Linux, ChromeOS).
    HostContextMenu,
}

/// Host-side command emitted when a web touch hold enters or leaves confirmation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TouchHoldCommand {
    /// Schedule a low-priority confirmation turn for `attempt`.
    Confirm(Attempt),
    /// Cancel any pending confirmation turn.
    Cancel,
}

/// Long-press state for the active finger, stepped by [`step_hold`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::runtime) enum HoldState {
    /// No hold timer is armed (no finger down, or the finger moved to drag/pan/window-drag).
    #[default]
    Idle,
    /// Finger is still within `TOUCH_SLOP`; hold is due at `due` on the runtime clock.
    Armed { attempt: Attempt, due: f64 },
    /// Under `ConfirmingTimer`, `due` elapsed and the host is draining queued input on a
    /// low-priority turn before confirming `attempt`.
    Confirming { attempt: Attempt },
    /// A long press fired for this finger.
    Fired,
}

impl HoldState {
    /// Next wake deadline on the runtime clock while a hold timer is armed; `None` otherwise.
    #[inline]
    pub(in crate::runtime) fn deadline(self) -> Option<f64> {
        match self {
            HoldState::Armed { due, .. } => Some(due),
            HoldState::Idle | HoldState::Confirming { .. } | HoldState::Fired => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) enum HoldEvent {
    /// A hold-eligible touch began at runtime clock `now` with event timestamp `event_time` and
    /// configured long-press delay `delay` (seconds).
    Start { now: f64, event_time: f64, policy: TouchHoldPolicy, delay: f64 },
    /// A frame ticked at runtime clock `now`.
    Tick { now: f64, policy: TouchHoldPolicy },
    /// The host's low-priority confirmation turn ran for `attempt`.
    Confirm { attempt: Attempt },
    /// The browser dispatched a live touch `contextmenu` event for the active finger.
    HostHold,
    /// The finger moved past `TOUCH_SLOP`, lifted, or was cancelled.
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) enum HoldEffect {
    /// Schedule a wake at `due` on the runtime clock.
    WakeAt(f64),
    /// Ask the host to yield a low-priority turn and reply with `HoldEvent::Confirm { attempt }`.
    ConfirmHold(Attempt),
    /// Cancel any pending host confirmation turn.
    CancelConfirm,
    /// Fire the secondary press now.
    Fire,
}

/// Validates a host-supplied touch long-press delay in seconds: positive finite values override
/// [`LONG_PRESS`]; zero, negative, or non-finite values fall back to [`LONG_PRESS`].
#[inline]
fn sanitize_long_press(secs: f64) -> Option<f64> {
    (secs.is_finite() && secs > 0.0).then_some(secs)
}

/// Hold timeout duration for `policy` and host-configured `long_press` delay (`long_press` or
/// [`LONG_PRESS`] for direct/confirming timers, at least `HOST_HOLD_FALLBACK` behind the browser's
/// live `contextmenu` under `HostContextMenu`).
#[inline]
pub(in crate::runtime) fn hold_duration(policy: TouchHoldPolicy, long_press: f64) -> f64 {
    let base = sanitize_long_press(long_press).unwrap_or(LONG_PRESS);
    match policy {
        TouchHoldPolicy::DirectTimer | TouchHoldPolicy::ConfirmingTimer => base,
        TouchHoldPolicy::HostContextMenu => HOST_HOLD_FALLBACK.max(base),
    }
}

/// Computes the hold deadline on the runtime clock. Under web policies (`ConfirmingTimer` and
/// `HostContextMenu`), subtracts `event_processing_delay = now - event_time` only when
/// `0 < delay < timeout`, matching Chromium's `TimeoutGestureHandler::Start`
/// (`kCompensateGestureDetectorTimeouts` with `kCompensateGestureTimeoutsForLongDelayedSequences = false`):
/// a malformed/future timestamp or a press delayed by `>= timeout` arms a full `timeout` instead
/// of firing immediately.
pub(in crate::runtime) fn compensated_hold_due(now: f64, event_time: f64, policy: TouchHoldPolicy, long_press: f64) -> f64 {
    let timeout = hold_duration(policy, long_press);
    if policy == TouchHoldPolicy::DirectTimer || !event_time.is_finite() {
        return now + timeout;
    }
    let delay = now - event_time;
    if delay > 0.0 && delay < timeout {
        now + (timeout - delay)
    } else {
        now + timeout
    }
}

/// Pure transition function for touch long-press recognition.
pub(in crate::runtime) fn step_hold(seq: &mut Seq, state: &mut HoldState, event: HoldEvent) -> Effects<HoldEffect> {
    match event {
        HoldEvent::Start { now, event_time, policy, delay } => {
            let cancel = matches!(*state, HoldState::Confirming { .. });
            let attempt = seq.next();
            let due = compensated_hold_due(now, event_time, policy, delay);
            *state = HoldState::Armed { attempt, due };
            if cancel {
                Effects::two(HoldEffect::CancelConfirm, HoldEffect::WakeAt(due))
            } else {
                Effects::one(HoldEffect::WakeAt(due))
            }
        }
        HoldEvent::Tick { now, policy } => match *state {
            HoldState::Armed { attempt, due } if now >= due => match policy {
                TouchHoldPolicy::DirectTimer => {
                    *state = HoldState::Fired;
                    Effects::one(HoldEffect::Fire)
                }
                TouchHoldPolicy::ConfirmingTimer | TouchHoldPolicy::HostContextMenu => {
                    *state = HoldState::Confirming { attempt };
                    Effects::one(HoldEffect::ConfirmHold(attempt))
                }
            },
            _ => Effects::none(),
        },
        HoldEvent::Confirm { attempt } => match *state {
            HoldState::Confirming { attempt: expected } if expected == attempt => {
                *state = HoldState::Fired;
                Effects::one(HoldEffect::Fire)
            }
            _ => Effects::none(),
        },
        HoldEvent::HostHold => match *state {
            HoldState::Armed { .. } => {
                *state = HoldState::Fired;
                Effects::one(HoldEffect::Fire)
            }
            HoldState::Confirming { .. } => {
                *state = HoldState::Fired;
                Effects::two(HoldEffect::CancelConfirm, HoldEffect::Fire)
            }
            HoldState::Idle | HoldState::Fired => Effects::none(),
        },
        HoldEvent::Cancel => {
            let cancel = matches!(*state, HoldState::Confirming { .. });
            *state = HoldState::Idle;
            if cancel {
                Effects::one(HoldEffect::CancelConfirm)
            } else {
                Effects::none()
            }
        }
    }
}

/// What touches are doing: the touch contact state machine, its hold timer sub-machine, and
/// the viewport a touch holds or flung.
#[derive(Default)]
pub(in crate::runtime) struct Touch {
    pub(in crate::runtime) scroll: Option<scroll_touch::TouchScroll>,
    state: TouchState,
    /// True while inside `touch_down` or `touch_up`, so synthetic pointer position syncs and
    /// leaves emitted by touch handling never start a mouse hover or link hover.
    in_touch: bool,
    hold_seq: Seq,
    hold: HoldState,
    policy: TouchHoldPolicy,
    /// Host-supplied long-press delay in seconds (`None` uses [`LONG_PRESS`]).
    long_press: Option<f64>,
    hold_command: Option<TouchHoldCommand>,
    /// [`Drag::data`] kept across an `El::on_edge_drag` gesture's phases.
    pub(in crate::runtime) edge_data: f32,
    /// [`Drag::data_xy`] kept across an `El::on_edge_drag` gesture's phases.
    pub(in crate::runtime) edge_data_xy: [f32; 2],
    /// [`Drag::data_rect`] kept across an `El::on_edge_drag` gesture's phases.
    pub(in crate::runtime) edge_data_rect: [f32; 4],
    /// Keyboard modifiers held when the current single-finger touch started (`Drag::press_mods`
    /// for `El::on_edge_drag` swipes activated after crossing `TOUCH_SLOP`).
    pub(in crate::runtime) down_mods: crate::Mods,
    /// Finger identifier of the active touch callback (`Some` inside `touch_down`/`move`/`up`).
    pub(in crate::runtime) event_id: Option<u64>,
    /// Event timestamp of the active touch callback (`Some` inside `touch_down`/`move`/`up`).
    pub(in crate::runtime) event_time: Option<f64>,
    /// Event timestamp when the current single-finger touch started.
    pub(in crate::runtime) down_time: f64,
    /// Host-scoped pointer telemetry captured for the active single-finger touch so timer-fired
    /// holds (`on_long_press`, `on_long_press_drag`, long-press `on_secondary_press_local`) keep
    /// pressure and contact metrics.
    down_telemetry: Option<crate::el::PointerTelemetry>,
    /// Pre-slop velocity history handed across `CancelPointer` when a touch enters `Mode::Edge`.
    pub(in crate::runtime) pending_edge_vel: Option<Box<super::pointer::velocity::DragVelocity>>,
    /// Active `El::on_edge_drag` target and fallback handler, kept in lockstep with `Mode::Edge`.
    pub(in crate::runtime) active_edge: Option<edge_drag::ActiveEdge>,
    /// Fallback handlers for cancelled `Action::EdgeDrag` `Phase::Up` events whose element left.
    edge_gone: Vec<(String, crate::el::DragFn)>,
    pub(in crate::runtime) raw: raw::RawTouches,
}

impl Touch {
    /// Next wake deadline on the runtime clock for an armed touch hold, or `None` when idle.
    #[inline]
    pub(in crate::runtime) fn hold_deadline(&self) -> Option<f64> {
        self.hold.deadline()
    }

    #[inline]
    pub(super) fn state_mut(&mut self) -> &mut TouchState {
        &mut self.state
    }

    #[inline]
    pub(in crate::runtime) fn push_edge_gone(&mut self, path: String, f: crate::el::DragFn) {
        self.edge_gone.push((path, f));
    }

    #[inline]
    pub(in crate::runtime) fn take_edge_gone(&mut self, path: &str) -> Option<crate::el::DragFn> {
        self.edge_gone.iter().position(|g| g.0 == path).map(|i| self.edge_gone.remove(i).1)
    }

    pub(in crate::runtime) fn clear_edge_state(&mut self) {
        self.active_edge = None;
        self.pending_edge_vel = None;
        self.edge_gone.clear();
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn single(&self) -> Option<&Finger> {
        self.state.single()
    }

    #[inline]
    pub(super) fn state(&self) -> TouchState {
        self.state
    }
}

impl capture::PointerState {
    /// Whether any tracked finger is down: a host ignores the mouse events its system makes up from it.
    #[inline]
    pub(in crate::runtime) fn touching(&self) -> bool {
        self.touch.state.is_active() || self.touch.raw.has_down_contact() || self.gesture_arena.has_touch_contact()
    }

    /// Whether a touch finger is active or a touch down/up event is being processed now.
    #[inline]
    pub(in crate::runtime) fn is_touch_input(&self) -> bool {
        self.touching() || self.touch.in_touch
    }

    /// Next wake deadline on the runtime clock for an armed touch hold, or `None` when idle.
    #[inline]
    pub(in crate::runtime) fn touch_hold_deadline(&self) -> Option<f64> {
        self.touch.hold_deadline()
    }
}

impl RuntimeCore {
    /// Configures how touch holds turn into secondary presses (the web host selects
    /// `ConfirmingTimer`; native and headless keep `DirectTimer`).
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    #[inline]
    pub(crate) fn set_touch_hold_policy(&mut self, policy: TouchHoldPolicy) {
        self.pointer.touch.policy = policy;
    }

    /// Configures the touch long-press delay in seconds (for example from Android's
    /// `ViewConfiguration.getLongPressTimeout()`). Non-positive or non-finite values fall back
    /// to [`LONG_PRESS`] (0.5 s).
    #[inline]
    pub(crate) fn set_touch_long_press(&mut self, secs: f64) {
        self.pointer.touch.long_press = sanitize_long_press(secs);
    }

    /// Active touch long-press delay in seconds (defaults to [`LONG_PRESS`], 0.5 s).
    #[inline]
    pub(crate) fn touch_long_press(&self) -> f64 {
        self.pointer.touch.long_press.unwrap_or(LONG_PRESS)
    }

    /// Takes the latest host-side confirmation command produced by the touch hold state machine.
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    #[inline]
    pub(crate) fn take_touch_hold_command(&mut self) -> Option<TouchHoldCommand> {
        self.pointer.touch.hold_command.take()
    }

    /// One touch event at (x, y) in window points, `time` in seconds on any steady clock (on
    /// Web, mapped onto the runtime clock from `PointerEvent.timeStamp`). A host with touches
    /// calls this for every one; `id` tells fingers apart.
    pub(crate) fn touch(&mut self, app: &mut dyn AppDriver, id: u64, phase: TouchPhase, x: f32, y: f32, time: f64) {
        self.touch_with_pointer(app, id, phase, x, y, time, cx::PrimaryPointer::Touch);
    }

    /// Like [`Self::touch`], tagging the native pointer class (`Touch` for fingers, `Hover` for
    /// Windows `WM_POINTER*` pens that winit also forwards as `WindowEvent::Touch`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn touch_with_pointer(
        &mut self,
        app: &mut dyn AppDriver,
        id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
        time: f64,
        pointer: cx::PrimaryPointer,
    ) {
        if phase != TouchPhase::Cancelled {
            self.sync_primary_pointer(pointer);
        }
        if self.enqueue_raw_touch(id, phase, x, y, time, pointer) { return; }
        match phase {
            TouchPhase::Started => self.touch_down(app, id, x, y, time),
            TouchPhase::Moved => self.touch_move(app, id, x, y, time),
            TouchPhase::Ended | TouchPhase::Cancelled => self.touch_up(app, id, x, y, time, phase == TouchPhase::Cancelled),
        }
    }

    /// Whether a finger is down: a host ignores the mouse events its system makes up from it.
    #[inline]
    pub(crate) fn touching(&self) -> bool {
        self.pointer.touching()
    }

    /// Whether the active touch already entered `Mode::Menu` (long press), so lifting it does
    /// nothing and must not activate DOM focus.
    #[inline]
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn touch_in_menu(&self) -> bool {
        self.pointer.touch.state.in_menu()
    }

    fn apply_hold_effects(&mut self, effects: Effects<HoldEffect>) -> bool {
        let mut fire = false;
        for effect in effects {
            match effect {
                // `hold_deadline()` exposes `HoldState::Armed` directly to `wake_deadline()`,
                // so cancelling or lifting a finger leaves no stale wake behind.
                HoldEffect::WakeAt(_) => {}
                HoldEffect::ConfirmHold(attempt) => {
                    self.pointer.touch.hold_command = Some(TouchHoldCommand::Confirm(attempt));
                }
                HoldEffect::CancelConfirm => {
                    self.pointer.touch.hold_command = Some(TouchHoldCommand::Cancel);
                }
                HoldEffect::Fire => fire = true,
            }
        }
        fire
    }

    /// Cancels any armed hold timer or pending host confirmation without dropping an active
    /// `Mode::Menu` touch whose finger is still down.
    pub(in crate::runtime) fn cancel_touch_hold(&mut self) {
        self.pointer.long_press.disarm_touch();
        let effects = step_hold(&mut self.pointer.touch.hold_seq, &mut self.pointer.touch.hold, HoldEvent::Cancel);
        let _ = self.apply_hold_effects(effects);
    }

    fn touch_down(&mut self, app: &mut dyn AppDriver, id: u64, x: f32, y: f32, time: f64) {
        self.cancel_pending_keymap();
        self.pointer.touch.in_touch = true;
        self.pointer.touch.event_id = Some(id);
        self.pointer.touch.event_time = Some(time);
        self.touch_down_inner(app, id, x, y, time);
        self.pointer.touch.event_time = None;
        self.pointer.touch.event_id = None;
        self.pointer.touch.in_touch = false;
    }

    /// Queries which two-finger gesture channels have a live, allowed handler (`on_wheel`,
    /// `on_magnify`, or `on_rotate`) under window point `mid`. Plain scroll viewports without an
    /// `on_wheel` handler do not match, keeping two-finger touches ignored over scroll lists.
    fn two_finger_targets(&self, mid: (f32, f32)) -> TwoFingerTargets {
        let mut targets = TwoFingerTargets::default();
        let mut at = self.chain_start(mid.0, mid.1);
        while let Some(i) = at {
            if self.subtree_exiting(i) || !self.allowed(i) {
                break;
            }
            if let Some(g) = self.tree.nodes[i].handlers.gestures.as_deref() {
                targets.wheel |= g.wheel.is_some();
                targets.magnify |= g.magnify.is_some();
                targets.rotate |= g.rotate.is_some();
                if targets.wheel && targets.magnify && targets.rotate {
                    break;
                }
            }
            at = self.tree.nodes[i].parent();
        }
        targets
    }

    pub(super) fn apply_touch_effects(&mut self, app: &dyn ViewDriver, effects: Effects<TouchEffect>) {
        for effect in effects {
            match effect {
                TouchEffect::CancelHold => self.cancel_touch_hold(),
                TouchEffect::StartWindowDrag => {
                    self.host.titlebar.clear();
                    self.host.titlebar.action = Some(TitlebarAction::Drag);
                }
                TouchEffect::ClearTitlebar => self.host.titlebar.clear(),
                TouchEffect::BeginPan { origin, horizontal, vertical } => {
                    if self.touch_scroll_pan(origin.0, origin.1, horizontal, vertical).0.is_some()
                        && self.pointer.app_drag.is_pending()
                    {
                        self.cancel_app_drag_with(false);
                        if let Some(held) = self.pointer.press.held_mut() {
                            held.hit = held.hit.step(capture::HitEvent::Cancel);
                        }
                    }
                }
                TouchEffect::PanMove { scroll, along } => self.touch_scroll_move(scroll, along),
                TouchEffect::EndScroll { scroll, velocity } => self.touch_scroll_end(scroll, velocity),
                TouchEffect::BeginTouchSelectionDrag { origin: (x, y) } => self.begin_touch_selection_drag(x, y),
                TouchEffect::CommitTap((x, y)) => self.commit_touch_tap(app, x, y),
                TouchEffect::CommitWindowDragTap { origin: (x, y) } => {
                    if self.kbd.focus.path().is_some()
                        && !self.primary_target(x, y).is_some_and(|t| self.press_keeps_focus(t))
                    {
                        self.frame.queue.push(Action::Blur);
                    }
                }
                TouchEffect::PointerMove((x, y)) => self.pointer_move(app, x, y),
                TouchEffect::PointerUp((x, y)) => self.pointer_up(app, x, y),
                TouchEffect::PointerLeave => self.pointer_leave(),
                TouchEffect::ReleaseWithoutClick => {
                    self.pointer.note_button_up(crate::PointerButton::Primary);
                    self.pointer_leave();
                }
                TouchEffect::ClaimDrag { node, horizontal } => {
                    if self.claim_press_drag(node, horizontal) && let Some((x, y)) = self.pointer.pos {
                        self.refresh_hover(x, y);
                    }
                }
                TouchEffect::CancelDrag => { let _ = self.cancel_drag(); }
                TouchEffect::CancelPointer => self.cancel_pointer_keep_raw_touches(),
                TouchEffect::EdgeDrag { node, edge, phase, origin, pos, cancelled } => {
                    self.queue_edge_drag(node, edge, phase, origin, pos, cancelled);
                }
                TouchEffect::CommitHold { origin: (x, y) } => {
                    if !self.cancel_drag() { self.drop_press(); }
                    self.secondary_down_touch(x, y);
                    self.secondary_up(app, x, y);
                }
                TouchEffect::EmitTouchWheel { dx, dy, mid, hit, phase, cancelled } => {
                    self.touch_wheel_event_at(
                        crate::WheelEvent::new(dx, dy).at(mid.0, mid.1).phase(phase).cancelled(cancelled).precise(true).touch(true),
                        hit,
                    );
                }
                TouchEffect::EmitMagnify { delta, mid, hit, phase, cancelled } => {
                    self.magnify_event_at(
                        crate::MagnifyEvent::new(delta).at(mid.0, mid.1).phase(phase).cancelled(cancelled),
                        hit,
                    );
                }
                TouchEffect::EmitRotate { degrees, mid, hit, phase, cancelled } => {
                    self.rotate_event_at(
                        crate::RotateEvent::new(degrees).at(mid.0, mid.1).phase(phase).cancelled(cancelled),
                        hit,
                    );
                }
            }
        }
    }

    fn touch_down_inner(&mut self, app: &mut dyn AppDriver, id: u64, x: f32, y: f32, time: f64) {
        if self.arena_pointer_down(app, id, (x, y), time, true, None) { return; }
        if self.pointer.touch.state.is_active() {
            if let Some(mid) = self.pointer.touch.state.second_down_midpoint(id, (x, y)) {
                let targets = self.two_finger_targets(mid);
                let effects = step_touch(
                    &mut self.pointer.touch.state,
                    TouchInput::SecondDown { id, pos: (x, y), targets },
                );
                self.apply_touch_effects(app, effects);
            }
            return;
        }
        let edge = self.edge_drag_candidates(x, y);
        let has_edge = edge_drag::any_candidate(edge);
        let scroll = self.touch_scroll_start(x, y);
        if !self.pointer_position_locked() {
            self.release_hover_hold();
            self.pointer.pos = Some((x, y));
            if self.in_viewport(x, y) { self.pointer.set_left(false); }
            self.refresh_hover(x, y);
        }
        let tap_focus = self.press_down(app, x, y, true);
        let now = self.now_clock();
        let policy = self.pointer.touch.policy;
        let (mode, start_hold) = if self.host.titlebar.resize.is_some() {
            self.touch_scroll_end(scroll, 0.0);
            (Mode::WindowDragging, false)
        } else {
            match self.host.titlebar.action {
                Some(TitlebarAction::Drag) => {
                    // Hold the drag until the finger crosses `TOUCH_SLOP`, so taps, double-taps
                    // and long-press window menus on bare `.window_drag()` regions still work.
                    self.host.titlebar.action = None;
                    self.touch_scroll_end(scroll, 0.0);
                    (Mode::WindowDragPending, true)
                }
                Some(TitlebarAction::DoubleClick) => {
                    self.touch_scroll_end(scroll, 0.0);
                    (Mode::WindowDragging, false)
                }
                // `El::touch_drags_at_once`: a drag from the first move, and no long press to cut
                // it, unless an edge swipe or axis constraint needs to read the slop first.
                None if !has_edge && self.press_drags_at_once() && self.press_drag_axis().is_none() => {
                    self.touch_scroll_end(scroll, 0.0);
                    (Mode::Drag, false)
                }
                // `on_drag` without its own `on_secondary_press` (or any `touch_drags_at_once`)
                // suppresses long-press context menus so apps can time long-press pickup themselves.
                None => (Mode::Pending { scroll, edge, tap_focus }, self.touch_should_arm_hold(x, y)),
            }
        };
        let hold_event = self.prepare_touch_hold(start_hold, matches!(mode, Mode::Pending { .. }), (x, y), now, time, policy);
        let hold_effects = step_hold(&mut self.pointer.touch.hold_seq, &mut self.pointer.touch.hold, hold_event);
        let _ = self.apply_hold_effects(hold_effects);
        self.pointer.touch.down_mods = self.kbd.held_mods;
        self.pointer.touch.down_time = time;
        self.pointer.touch.down_telemetry = self.scoped_pointer_telemetry();
        let effects = step_touch(&mut self.pointer.touch.state, TouchInput::StartSingle { id, pos: (x, y), time, mode });
        self.apply_touch_effects(app, effects);
    }

    fn touch_move(&mut self, app: &dyn ViewDriver, id: u64, x: f32, y: f32, time: f64) {
        let runtime_now = self.input_clock();
        self.pointer.touch.event_id = Some(id);
        self.pointer.touch.event_time = Some(time);
        if self.pointer.gesture_arena.has_contact(id)
            && self.arena_pointer_move(app, id, (x, y), time, true)
        {
            self.pointer.touch.event_time = None;
            self.pointer.touch.event_id = None;
            return;
        }
        if self.pointer.touch.state.single().is_some_and(|f| f.id == id) {
            if let Some(telemetry) = self.scoped_pointer_telemetry() {
                self.pointer.touch.down_telemetry = Some(telemetry);
            }
            if let Some(held) = self.pointer.press.held_mut().filter(|h| h.touch) {
                let (dx, dy) = (x - held.at.0, y - held.at.1);
                held.vel.record(Some(time), runtime_now, dx, dy);
            }
        }
        let slop = self.pointer.touch.state.single_slop_query(id, (x, y)).map(|(origin, horizontal_bias, scroll)| {
            let (press_drags, drag_axis) = (self.press_drags(), self.press_drag_axis());
            let across = horizontal_bias.then(|| self.scroll_at_axis(origin.0, origin.1, true)).flatten();
            let same_axis_scroll = if horizontal_bias { across } else { scroll };
            let can_claim = !press_drags || drag_axis == Some(!horizontal_bias);
            SlopResolution {
                press_drags,
                drag_axis,
                across,
                claim: can_claim.then(|| self.touch_drag_claim(horizontal_bias, same_axis_scroll)).flatten(),
            }
        });
        let effects = step_touch(&mut self.pointer.touch.state, TouchInput::Move { id, pos: (x, y), time, slop });
        if self.pointer.touch.active_edge.is_none()
            && self.pointer.touch.state.single().is_some_and(|f| matches!(f.mode, Mode::Edge { .. }))
        {
            self.pointer.touch.pending_edge_vel = self.pointer.press.held().filter(|h| h.touch).map(|h| Box::new(h.vel));
        }
        self.apply_touch_effects(app, effects);
        self.pointer.touch.pending_edge_vel = None;
        self.pointer.touch.event_time = None;
        self.pointer.touch.event_id = None;
    }

    fn touch_up(&mut self, app: &dyn ViewDriver, id: u64, x: f32, y: f32, time: f64, cancelled: bool) {
        self.pointer.touch.in_touch = true;
        self.pointer.touch.event_id = Some(id);
        self.pointer.touch.event_time = Some(time);
        self.touch_up_inner(app, id, x, y, time, cancelled);
        self.pointer.touch.event_time = None;
        self.pointer.touch.event_id = None;
        self.pointer.touch.in_touch = false;
    }

    fn touch_up_inner(&mut self, app: &dyn ViewDriver, id: u64, x: f32, y: f32, time: f64, cancelled: bool) {
        if self.pointer.gesture_arena.has_contact(id)
            && self.arena_pointer_up(app, id, (x, y), time, true, cancelled)
        {
            return;
        }
        let effects = step_touch(&mut self.pointer.touch.state, TouchInput::End { id, pos: (x, y), time, cancelled });
        self.apply_touch_effects(app, effects);
        if !self.pointer.touch.state.is_active() {
            self.pointer.touch.down_telemetry = None;
        }
    }

    /// A finger still within the slop when its long press is due: under `DirectTimer` it fires
    /// now; under `ConfirmingTimer` it enters `Confirming` and asks the host to confirm once
    /// waiting input has drained.
    pub(in crate::runtime) fn fire_touch_hold(&mut self, app: &dyn ViewDriver) {
        if !self.pointer.touch.state.hold_eligible() {
            return;
        }
        let policy = self.pointer.touch.policy;
        let effects = step_hold(&mut self.pointer.touch.hold_seq, &mut self.pointer.touch.hold, HoldEvent::Tick { now: self.clock, policy });
        if self.apply_hold_effects(effects) {
            self.commit_touch_hold(app);
        }
    }

    /// Completes a pending `ConfirmingTimer` hold after the host drained queued input; stale or
    /// cancelled attempts do nothing and return `false`.
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn confirm_touch_hold(&mut self, app: &dyn ViewDriver, attempt: Attempt) -> bool {
        if !self.pointer.touch.state.hold_eligible() {
            let effects = step_hold(&mut self.pointer.touch.hold_seq, &mut self.pointer.touch.hold, HoldEvent::Cancel);
            let _ = self.apply_hold_effects(effects);
            return false;
        }
        let effects = step_hold(&mut self.pointer.touch.hold_seq, &mut self.pointer.touch.hold, HoldEvent::Confirm { attempt });
        self.apply_hold_effects(effects) && self.commit_touch_hold(app)
    }

    /// Handles a browser-dispatched live touch `contextmenu` event for finger `id`. Fires the
    /// hold once while the finger is still pending within `TOUCH_SLOP`, cancels any pending
    /// fallback timer/confirmation, and ignores duplicate or post-lift events.
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn host_touch_hold(&mut self, app: &dyn ViewDriver, id: u64) -> bool {
        if !self.pointer.touch.state.single().is_some_and(|f| f.id == id && f.mode.hold_eligible())
            || self.pointer.long_press.touch_uses_rune_timer()
            || (!self.pointer.long_press.has_touch_armed() && self.press_suppresses_hold())
        {
            return false;
        }
        let effects = step_hold(&mut self.pointer.touch.hold_seq, &mut self.pointer.touch.hold, HoldEvent::HostHold);
        self.apply_hold_effects(effects) && self.commit_touch_hold(app)
    }

    /// Turns a long-held pending touch into a lifted in-app payload drag when over a live
    /// `drag_payload` / `on_drag_payload` source that yields `Some(payload)` (with a medium
    /// impact haptic tick), an explicit `on_long_press` / `on_long_press_drag`, a window menu on a
    /// bare `.window_drag()` region, or a secondary click where the finger went down when
    /// something there takes one. Held where nothing takes a secondary click, leaves the finger
    /// pending so lifting still taps and moving still pans or drags, and returns `false`.
    fn commit_touch_hold(&mut self, app: &dyn ViewDriver) -> bool {
        let run = |rt: &mut Self| {
            let pending = rt
                .pointer
                .touch
                .state
                .single()
                .and_then(|f| matches!(f.mode, Mode::Pending { .. }).then_some((f.origin, f.pos)));
            let (lift_drag, secondary) = rt.resolve_touch_hold(app, pending.map(|(_, pos)| pos));
            // Held where nothing takes a secondary click (no element's or link's handler, no field
            // or image menu, no selectable text), the finger stays pending: lifted it still taps,
            // moved it still pans or drags. The hold sub-machine is already Fired, so it will not
            // fire again for this finger.
            if secondary
                && let Some((origin, _)) = pending
                && rt.secondary_target(origin.0, origin.1).is_none()
            {
                return false;
            }
            let effects = step_touch(&mut rt.pointer.touch.state, TouchInput::HoldFired { lift_drag, secondary });
            rt.apply_touch_effects(app, effects);
            true
        };
        if let Some(telemetry) = self.pointer.touch.down_telemetry {
            self.with_pointer_telemetry(telemetry, run)
        } else {
            run(self)
        }
    }

    /// Attempts to lift a pending in-app payload drag on touch long-press at `at`.
    pub(super) fn try_lift_touch_app_drag(&mut self, app: &dyn ViewDriver, at: (f32, f32)) -> bool {
        let Some(path) = self.pointer.app_drag.pending_path().map(str::to_owned) else {
            return false;
        };
        if !self.pointer.press.held().is_some_and(|h| h.hit != capture::Hit::Cancelled) {
            self.cancel_app_drag_with(false);
            return false;
        }
        if !self.pointer_position_locked() {
            self.pointer.pos = Some(at);
            if self.in_viewport(at.0, at.1) {
                self.pointer.set_left(false);
            }
        }
        if !self.try_start_app_drag(app, &path, at) {
            return false;
        }
        self.host
            .haptics
            .push_at([crate::Haptic::Impact(crate::ImpactStrength::Medium)], self.now_clock());
        true
    }

    fn press_drag_source(&self) -> Option<(&crate::el::Handlers, bool, bool)> {
        let path = self.pointer.press.path()?;
        let i = self.live_index(path)?;
        let n = &self.tree.nodes[i];
        let h = &*n.handlers;
        let app_drag = h.app_drag.as_ref().is_some_and(|s| s.payload.is_some());
        if self.drags_out(n) && !app_drag { return None; }
        let on_drag = !app_drag && !self.drags_out(n) && h.on_drag.is_some();
        Some((h, on_drag, app_drag))
    }

    /// Whether the held press is on an `El::touch_drags_at_once` element (`on_drag` or payload source).
    fn press_drags_at_once(&self) -> bool {
        self.press_drag_source().is_some_and(|(h, on_drag, app_drag)| h.touch_at_once && (on_drag || app_drag))
    }

    /// A non-scrollable finger crossed `TOUCH_SLOP` off any `on_drag` control: start selection
    /// dragging only if it landed on selectable text (cancelling a dragged press on a text input
    /// so it neither steals focus nor fires a press).
    fn begin_touch_selection_drag(&mut self, x: f32, y: f32) {
        if self.pointer.app_drag.is_pending() {
            return;
        }
        let target = self.primary_target(x, y);
        if target.and_then(|t| self.textbox_input(t)).is_some() {
            if let Some(held) = self.pointer.press.held_mut() {
                held.hit = held.hit.step(capture::HitEvent::Cancel);
            }
            return;
        }
        if !target.is_some_and(|t| self.press_keeps_selection(t))
            && (self.selectable_at(x, y).is_some() || self.marker_anchor_at(x, y).is_some())
        {
            self.press_selection(target, x, y);
        }
    }

    /// Finger lifted within `TOUCH_SLOP` as a tap: commit the focus, blur and selection changes
    /// that `press_down` deferred so pans, pinches, edge swipes and long presses keep the active
    /// field's focus and soft keyboard undisturbed.
    fn commit_touch_tap(&mut self, app: &dyn ViewDriver, x: f32, y: f32) {
        self.move_pointer(app, x, y, false, false);
        if self.pointer.press.held().is_some_and(|h| !h.inside()) {
            return;
        }
        let target = self.primary_target(x, y);
        if target.and_then(|t| self.textbox_input(t)).is_none() {
            self.edit.clear_input_click();
        }
        self.press_selection(target, x, y);
        if target.is_some_and(|t| self.tree.nodes[t].handlers.on_drag.is_some() || self.tree.nodes[t].handlers.drag_out.is_some() || self.tree.nodes[t].handlers.app_drag.is_some()) {
            self.select_step(selectable::phase::Event::Release);
        }
        let Some(ti) = target else {
            if self.kbd.focus.path().is_some() && !self.armed_marker_in_focused_caret_host() {
                self.frame.queue.push(Action::Blur);
            }
            return;
        };
        if let Some(ji) = self.textbox_input(ti) {
            self.input_tap_up(ji, (x, y), ji == ti);
            return;
        }
        let on_link = self.link_at(ti, x, y).filter(|_| !self.edit.selectable.phase.dragging()).is_some();
        self.apply_press_focus(ti, x, y, on_link);
    }

    /// Whether the held press suppresses touch long-press recognition: `El::touch_drags_at_once`
    /// (on `on_drag` or payload sources), or an `El::on_drag` element without its own
    /// `on_secondary_press`.
    pub(super) fn press_suppresses_hold(&self) -> bool {
        self.press_drag_source().is_some_and(|(h, on_drag, app_drag)| {
            (on_drag && (h.touch_at_once || h.on_secondary_press.is_none()))
                || (app_drag && h.touch_at_once)
        })
    }

    /// Touch drag axis constraint (`El::touch_drag_axis`) on the held drag or payload source.
    pub(super) fn press_drag_axis(&self) -> Option<bool> {
        let (h, on_drag, app_drag) = self.press_drag_source()?;
        (on_drag || app_drag).then_some(h.touch_drag_axis).flatten()
    }

    /// Whether the held press immediately claims touch moves past slop instead of panning scroll
    /// views: any `on_drag`, or a payload source opting into `touch_drags_at_once` or
    /// `touch_drag_axis`. Plain payload sources pan on quick swipe and lift on long press.
    fn press_drags(&self) -> bool {
        self.press_drag_source().is_some_and(|(h, on_drag, app_drag)| {
            on_drag || (app_drag && (h.touch_at_once || h.touch_drag_axis.is_some()))
        })
    }
}

#[cfg(test)]
#[path = "touch_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "touch_pinch_tests.rs"]
mod pinch_tests;

#[cfg(test)]
#[path = "touch_multi_tests.rs"]
mod multi_tests;

#[cfg(test)]
#[path = "touch_controls_tests.rs"]
mod controls_tests;

#[cfg(test)]
#[path = "touch_drag_axis_tests.rs"]
mod drag_axis_tests;

#[cfg(test)]
#[path = "touch_modality_tests.rs"]
mod modality_tests;

#[cfg(test)]
#[path = "touch_payload_drag_tests.rs"]
mod payload_drag_tests;

#[cfg(test)]
#[path = "touch_hold_tests.rs"]
mod hold_tests;
