//! Touchscreen and pen input, as a browser handles it: the first finger is the primary
//! button. It presses where it lands, so a tap clicks; dragging an element that drags
//! (`El::on_drag`: a slider, a scroll bar) drags it; any other drag pans the scroll viewport
//! under the finger (`runtime/scroll/touch.rs`), flinging it on with momentum, and cancels
//! the press. A finger held still for [`LONG_PRESS`] is a secondary click there, as Chromium's
//! long press sends `contextmenu`: the press it began lets go without a click and the menu opens
//! under the finger, which then lifts on nothing. When a second finger lands with a two-finger
//! gesture handler (`on_wheel`, `on_magnify`, `on_rotate`) under the midpoint, the first finger's
//! pending press, hold, drag or pan cancels cleanly without a click or fling and hands off to
//! `TwoFinger`; otherwise a pending single-finger press/hold cancels cleanly while keeping scroll
//! panning alive, and active pans/drags/menus ignore extra contacts.
use crate::machine::{Attempt, Effects, Seq};

#[cfg(any(test, feature = "test-helpers"))]
use super::touch_machine::{Finger, PanOrigin};
use super::touch_machine::{
    Mode, SlopResolution, TouchEffect, TouchInput, TouchState, TwoFingerTargets, step_touch,
};
#[doc(hidden)] pub mod cancel;
#[doc(hidden)] pub mod hold;
#[doc(hidden)] pub mod press_delay;
#[doc(hidden)] pub mod raw;
mod two_finger;
#[cfg(any(test, feature = "test-helpers"))]
use hold::{HOST_HOLD_FALLBACK, compensated_hold_due, hold_duration};
use hold::{LONG_PRESS, sanitize_long_press};
#[doc(hidden)] pub use hold::{TouchHoldCommand, TouchHoldPolicy};
#[doc(hidden)] pub use hold::{HoldEffect, HoldEvent, HoldState, step_hold};
#[doc(hidden)] pub use raw::RawTouchAction;
use super::*;

/// Snapshot of visibly observable state an active single-finger scroll pan can mutate on
/// `TouchPhase::Moved`, letting web skip redundant redraws on zero-delta off-axis/clamped moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct TouchPanPose {
    #[doc(hidden)] pub scroll: NodeId,
    #[doc(hidden)] pub horizontal: bool,
    #[doc(hidden)] pub offset_bits: u64,
    #[doc(hidden)] pub has_press: bool,
    #[doc(hidden)] pub hover_dirty: bool,
    #[doc(hidden)] pub needs_commit: bool,
    #[doc(hidden)] pub keyboard_dismiss: bool,
    #[doc(hidden)] pub scroll_active: bool,
    #[doc(hidden)] pub pending_pose: bool,
    #[doc(hidden)] pub scene_mutation_gen: u64,
    #[doc(hidden)] pub touch_seq: u64,
    #[doc(hidden)] pub store_active_len: usize,
}

pub use rune_el::runtime::touch::TouchPhase;

/// What touches are doing: the touch contact state machine, its hold timer sub-machine, and
/// the viewport a touch holds or flung.
#[derive(Default)]
#[doc(hidden)] pub struct Touch {
    #[doc(hidden)] pub scroll: Option<scroll_touch::TouchScroll>,
    #[doc(hidden)] pub state: TouchState,
    /// True while inside `touch_down` or `touch_up`, so synthetic pointer position syncs and
    /// leaves emitted by touch handling never start a mouse hover or link hover.
    #[doc(hidden)] pub in_touch: bool,
    hold_seq: Seq,
    #[doc(hidden)] pub hold: HoldState,
    #[doc(hidden)] pub policy: TouchHoldPolicy,
    /// Host-supplied long-press delay in seconds (`None` uses [`LONG_PRESS`]).
    long_press: Option<f64>,
    hold_command: Option<TouchHoldCommand>,
    /// True when the active touch hold selected selectable text via `selection_menu`, allowing
    /// the still-held finger to widen the selection by dragging past `TOUCH_SLOP`.
    #[doc(hidden)] pub hold_selected_text: bool,
    /// [`Drag::data`] kept across an `El::on_edge_drag` gesture's phases.
    #[doc(hidden)] pub edge_data: f32,
    /// [`Drag::data_xy`] kept across an `El::on_edge_drag` gesture's phases.
    #[doc(hidden)] pub edge_data_xy: [f32; 2],
    /// [`Drag::data_rect`] kept across an `El::on_edge_drag` gesture's phases.
    #[doc(hidden)] pub edge_data_rect: [f32; 4],
    /// Keyboard modifiers held when the current single-finger touch started (`Drag::press_mods`
    /// for `El::on_edge_drag` swipes activated after crossing `TOUCH_SLOP`).
    #[doc(hidden)] pub down_mods: crate::Mods,
    /// Finger identifier of the active touch callback (`Some` inside `touch_down`/`move`/`up`).
    #[doc(hidden)] pub event_id: Option<u64>,
    /// Event timestamp of the active touch callback (`Some` inside `touch_down`/`move`/`up`).
    #[doc(hidden)] pub event_time: Option<f64>,
    /// Event timestamp when the current single-finger touch started.
    #[doc(hidden)] pub down_time: f64,
    /// Host-scoped pointer telemetry captured for the active single-finger touch so timer-fired
    /// holds (`on_long_press`, `on_long_press_drag`, long-press `on_secondary_press_local`) keep
    /// pressure and contact metrics.
    down_telemetry: Option<crate::el::PointerTelemetry>,
    /// Pre-slop velocity history handed across `CancelPointer` when a touch enters `Mode::Edge`.
    #[doc(hidden)] pub pending_edge_vel: Option<Box<super::pointer::velocity::DragVelocity>>,
    /// Active `El::on_edge_drag` target and fallback handler, kept in lockstep with `Mode::Edge`.
    #[doc(hidden)] pub active_edge: Option<edge_drag::ActiveEdge>,
    /// Fallback handlers for cancelled `Action::EdgeDrag` `Phase::Up` events whose element left.
    edge_gone: Vec<(String, crate::el::DragFn)>,
    #[doc(hidden)] pub raw: raw::RawTouches,
}

impl Touch {
    /// Next wake deadline on the runtime clock for an armed touch hold, or `None` when idle.
    #[inline]
    #[doc(hidden)] pub fn hold_deadline(&self) -> Option<f64> { self.hold.deadline() }

    #[inline]
    #[doc(hidden)] pub fn state_mut(&mut self) -> &mut TouchState { &mut self.state }

    #[inline]
    #[doc(hidden)] pub fn push_edge_gone(&mut self, path: String, f: crate::el::DragFn) { self.edge_gone.push((path, f)); }

    #[inline]
    #[doc(hidden)] pub fn take_edge_gone(&mut self, path: &str) -> Option<crate::el::DragFn> {
        self.edge_gone.iter().position(|g| g.0 == path).map(|i| self.edge_gone.remove(i).1)
    }

    #[doc(hidden)] pub fn clear_edge_state(&mut self) {
        self.active_edge = None;
        self.pending_edge_vel = None;
        self.edge_gone.clear();
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn single(&self) -> Option<&Finger> { self.state.single() }

    #[inline]
    #[doc(hidden)] pub fn state(&self) -> &TouchState { &self.state }

    /// Live window-point position of a single active finger still in `Mode::Pending`
    /// (within `TOUCH_SLOP`, before entering a pan, drag, edge swipe, long-press menu, or cancel).
    #[inline]
    #[doc(hidden)] pub fn pending_pos(&self) -> Option<(f32, f32)> {
        self.state.single().and_then(|f| matches!(f.mode, Mode::Pending { .. }).then_some(f.pos))
    }
}

impl capture::PointerState {
    /// Whether any tracked finger is down: a host ignores the mouse events its system makes up from it.
    #[inline]
    #[doc(hidden)] pub fn touching(&self) -> bool {
        self.touch.state.is_active() || self.touch.raw.has_down_contact() || self.gesture_arena.has_touch_contact()
    }

    /// Whether a touch finger is active or a touch down/up event is being processed now.
    #[inline]
    #[doc(hidden)] pub fn is_touch_input(&self) -> bool { self.touching() || self.touch.in_touch }

    /// Next wake deadline on the runtime clock for an armed touch hold, or `None` when idle.
    #[inline]
    #[doc(hidden)] pub fn touch_hold_deadline(&self) -> Option<f64> { self.touch.hold_deadline() }

    /// Live window-point position of a single pending touch finger, or `None` once it pans, drags,
    /// triggers long-press, cancels, or lifts.
    #[inline]
    #[cfg_attr(not(any(feature = "text-selection", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn touch_pending_pos(&self) -> Option<(f32, f32)> { self.touch.pending_pos() }

    #[inline]
    #[doc(hidden)] pub fn set_touch_hold_selected_text(&mut self, on: bool) { self.touch.hold_selected_text = on; }

    #[inline]
    #[doc(hidden)] pub fn touch_in_select_drag(&self) -> bool { self.touch.state.in_select_drag() }
}

impl RuntimeCore {
    /// Configures how touch holds turn into secondary presses (the web host selects
    /// `ConfirmingTimer`; native and headless keep `DirectTimer`).
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn set_touch_hold_policy(&mut self, policy: TouchHoldPolicy) { self.pointer.touch.policy = policy; }

    /// Configures the touch long-press delay in seconds (for example from Android's
    /// `ViewConfiguration.getLongPressTimeout()`). Non-positive or non-finite values fall back
    /// to [`LONG_PRESS`] (0.5 s).
    #[inline]
    #[doc(hidden)] pub fn set_touch_long_press(&mut self, secs: f64) { self.pointer.touch.long_press = sanitize_long_press(secs); }

    /// Active touch long-press delay in seconds (defaults to [`LONG_PRESS`], 0.5 s).
    #[inline]
    #[doc(hidden)] pub fn touch_long_press(&self) -> f64 { self.pointer.touch.long_press.unwrap_or(LONG_PRESS) }

    /// Takes the latest host-side confirmation command produced by the touch hold state machine.
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn take_touch_hold_command(&mut self) -> Option<TouchHoldCommand> { self.pointer.touch.hold_command.take() }

    /// One touch event at (x, y) in window points, `time` in seconds on any steady clock (on
    /// Web, mapped onto the runtime clock from `PointerEvent.timeStamp`). A host with touches
    /// calls this for every one; `id` tells fingers apart.
    #[doc(hidden)] pub fn touch(&mut self, app: &mut dyn AppDriver, id: u64, phase: TouchPhase, x: f32, y: f32, time: f64) {
        self.touch_with_pointer(app, id, phase, x, y, time, cx::PrimaryPointer::Touch);
    }

    /// Like [`Self::touch`], tagging the native pointer class (`Touch` for fingers, `Hover` for
    /// Windows `WM_POINTER*` pens that winit also forwards as `WindowEvent::Touch`).
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn touch_with_pointer(&mut self, app: &mut dyn AppDriver, id: u64, phase: TouchPhase, x: f32, y: f32, time: f64, pointer: cx::PrimaryPointer) {
        if phase != TouchPhase::Cancelled { self.sync_primary_pointer(pointer); }
        if self.enqueue_raw_touch(id, phase, x, y, time, pointer) { return; }
        match phase {
            TouchPhase::Started => self.observe_pointer_down(x, y, None, Some(id), |rt| rt.touch_down(app, id, x, y, time)),
            TouchPhase::Moved => self.observe_pointer_touch_move(x, y, |rt| rt.touch_move(app, id, x, y, time)),
            TouchPhase::Ended | TouchPhase::Cancelled => self.observe_pointer_up(x, y, None, Some(id), phase == TouchPhase::Cancelled, |rt| rt.touch_up(app, id, x, y, time, phase == TouchPhase::Cancelled)),
        }
    }

    /// Whether a finger is down: a host ignores the mouse events its system makes up from it.
    #[inline]
    #[doc(hidden)] pub fn touching(&self) -> bool { self.pointer.touching() }

    /// Whether a touch finger is active or a touch down/up event is being processed now.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn is_touch_input(&self) -> bool { self.pointer.is_touch_input() }

    /// Whether the runtime is strictly inside an active single-finger touch-scroll pan
    /// (`Mode::Pan` + `TouchScroll::Dragging` on the same viewport) with no drag, selection,
    /// edge-drag, pinch, raw touch contact, gesture arena contact, or uncancelled press capture.
    #[inline]
    #[doc(hidden)] pub fn touch_pan_active(&self) -> bool {
        self.touch_pan_viewport(None).is_some()
    }

    /// Like [`Self::touch_pan_active`], restricted to finger `id`.
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn touch_pan_active_for(&self, id: u64) -> bool {
        self.touch_pan_viewport(Some(id)).is_some()
    }

    #[inline]
    #[doc(hidden)] pub fn touch_pan_pose(&self, id: u64) -> Option<TouchPanPose> {
        let scroll = self.touch_pan_viewport(Some(id))?;
        let Mode::Pan { horizontal, .. } = self.pointer.touch.state.single()?.mode else { return None };
        let st = self.scroll.scrolls.get(&scroll)?;
        let offset = if horizontal { st.x.offset } else { st.offset };
        Some(TouchPanPose {
            scroll, horizontal, offset_bits: (offset + 0.0).to_bits(),
            has_press: self.pointer.press.path().is_some(), hover_dirty: self.pointer.hover_dirty,
            needs_commit: self.needs_commit(), keyboard_dismiss: self.keyboard_dismiss_requested(),
            scroll_active: !matches!(st.mode, ScrollMode::Rest(_)) || st.coast() != 0.0 || st.x.coast() != 0.0,
            pending_pose: false,
            scene_mutation_gen: self.scene.mutation_gen(),
            touch_seq: self.scene.store().touch_seq(), store_active_len: self.scene.store().active_len(),
        })
    }

    #[inline]
    fn touch_pan_viewport(&self, finger_id: Option<u64>) -> Option<NodeId> {
        let finger = self.pointer.touch.state.single()?;
        if finger_id.is_some_and(|want| finger.id != want) {
            return None;
        }
        let Mode::Pan { scroll, horizontal, .. } = finger.mode else {
            return None;
        };
        if !matches!(
            self.pointer.touch.scroll,
            Some(scroll_touch::TouchScroll::Dragging { id, horizontal: th, .. })
                if id == scroll && th == horizontal
        ) {
            return None;
        }
        if self.pointer.touch.raw.has_down_contact()
            || self.pointer.gesture_arena.has_touch_contact()
            || self.pointer.touch.active_edge.is_some()
            || self.pointer.has_non_pan_capture()
            || self.pointer.drags_open > 0
            || self.has_active_drag_out()
            || self.edit.selectable.phase.drag_active()
            || self.text_selection().is_some_and(|(_, r)| !r.is_empty())
            || self.has_pending_input()
        {
            return None;
        }
        Some(scroll)
    }

    /// Whether the active touch already entered `Mode::Menu` (long press), so lifting it does
    /// nothing and must not activate DOM focus.
    #[inline]
    #[doc(hidden)] pub fn touch_in_menu(&self) -> bool { self.pointer.touch.state.in_menu() }

    /// Whether the active touch is widening a long-press text selection (`Mode::SelectDrag`).
    #[inline]
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn touch_in_select_drag(&self) -> bool { self.pointer.touch.state.in_select_drag() }

    /// Whether lifting the active touch must suppress web DOM focus activation (a long-press menu,
    /// a touch that caught a coasting/rebounding viewport without pressing content, or a pending
    /// press cancelled by a second finger).
    #[inline]
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn touch_suppresses_activation(&self) -> bool { self.pointer.touch.state.suppresses_activation() }

    fn apply_hold_effects(&mut self, effects: Effects<HoldEffect>) -> bool {
        let mut fire = false;
        for effect in effects {
            match effect {
                // `hold_deadline()` exposes `HoldState::Armed` directly to `wake_deadline()`,
                // so cancelling or lifting a finger leaves no stale wake behind.
                HoldEffect::WakeAt(_) => {}
                HoldEffect::ConfirmHold(attempt) => self.pointer.touch.hold_command = Some(TouchHoldCommand::Confirm(attempt)),
                HoldEffect::CancelConfirm => self.pointer.touch.hold_command = Some(TouchHoldCommand::Cancel),
                HoldEffect::Fire => fire = true,
            }
        }
        fire
    }

    #[inline]
    fn step_touch_hold(&mut self, event: HoldEvent) -> bool {
        let effects = step_hold(&mut self.pointer.touch.hold_seq, &mut self.pointer.touch.hold, event);
        self.apply_hold_effects(effects)
    }

    #[inline]
    fn dispatch_touch(&mut self, app: &dyn ViewDriver, input: TouchInput) {
        let effects = step_touch(&mut self.pointer.touch.state, input);
        self.apply_touch_effects(app, effects);
    }

    #[inline]
    fn with_touch_scope(&mut self, id: u64, time: f64, in_touch: bool, f: impl FnOnce(&mut Self)) {
        if in_touch { self.pointer.touch.in_touch = true; }
        self.pointer.touch.event_id = Some(id);
        self.pointer.touch.event_time = Some(time);
        f(self);
        self.pointer.touch.event_time = None;
        self.pointer.touch.event_id = None;
        if in_touch { self.pointer.touch.in_touch = false; }
    }

    /// Cancels any armed hold timer or pending host confirmation without dropping an active
    /// `Mode::Menu` touch whose finger is still down.
    #[doc(hidden)] pub fn cancel_touch_hold(&mut self) {
        self.pointer.long_press.disarm_touch();
        let _ = self.step_touch_hold(HoldEvent::Cancel);
    }

    /// Cancels all active touchscreen contacts (`TouchState`, raw `on_touch` routes, and any
    /// active gesture arena) when an OS-level grab (window drag, resize, or system window menu)
    /// takes over and may swallow subsequent `TouchPhase::Ended` / `Cancelled` events.
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub fn cancel_touch(&mut self, _app: &dyn ViewDriver) {
        self.cancel_touch_contacts(false);
        self.cancel_raw_touches();
        self.cancel_gesture_arena();
    }

    fn touch_down(&mut self, app: &mut dyn AppDriver, id: u64, x: f32, y: f32, time: f64) {
        self.cancel_pending_keymap();
        self.with_touch_scope(id, time, true, |rt| rt.touch_down_inner(app, id, x, y, time));
    }

    /// Queries which two-finger gesture channels have a live, allowed handler (`on_wheel`,
    /// `on_magnify`, or `on_rotate`) under window point `mid`. Plain scroll viewports without an
    /// `on_wheel` handler do not match, so pending presses cancel while scroll panning stays alive.
    fn two_finger_targets(&self, mid: (f32, f32)) -> TwoFingerTargets {
        let mut targets = TwoFingerTargets::default();
        let mut at = self.chain_start(mid.0, mid.1);
        while let Some(i) = at {
            if self.subtree_exiting(i) || !self.allowed(i) { break; }
            if let Some(g) = self.tree.node(i).handlers.gestures.as_deref() {
                targets.wheel |= g.wheel.is_some();
                targets.magnify |= g.magnify.is_some();
                targets.rotate |= g.rotate.is_some();
                if targets.wheel && targets.magnify && targets.rotate { break; }
            }
            at = self.tree.node(i).parent();
        }
        targets
    }

    #[doc(hidden)] pub fn apply_touch_effects(&mut self, app: &dyn ViewDriver, effects: Effects<TouchEffect>) {
        for effect in effects {
            match effect {
                TouchEffect::CancelHold => self.cancel_touch_hold(),
                TouchEffect::StartWindowDrag => {
                    self.host.titlebar.clear();
                    self.host.titlebar.action = Some(TitlebarAction::Drag);
                }
                TouchEffect::ClearTitlebar => self.host.titlebar.clear(),
                TouchEffect::BeginPan { origin, horizontal, vertical } => {
                    let pan_id = self.touch_scroll_pan(origin.0, origin.1, horizontal, vertical).0;
                    if pan_id.is_some() && self.pointer.app_drag.is_pending() {
                        self.cancel_app_drag_with(false);
                        if let Some(held) = self.pointer.press.held_mut() {
                            held.hit = held.hit.step(capture::HitEvent::Cancel);
                        }
                        self.sync_pressing_observer(false);
                    }
                    self.begin_touch_keyboard_dismiss(origin, horizontal, pan_id, self.pointer.touch.down_time);
                }
                TouchEffect::PanMove { scroll, along } => {
                    self.touch_scroll_move(scroll, along);
                }
                TouchEffect::EndScroll { scroll, velocity } => {
                    self.finish_touch_keyboard_dismiss(true);
                    self.touch_scroll_end(scroll, velocity);
                }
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
                TouchEffect::PointerUp((x, y)) => {
                    self.flash_delayed_touch_press(x, y);
                    self.pointer_up(app, x, y);
                }
                TouchEffect::PointerLeave => self.pointer_leave(),
                TouchEffect::ReleaseWithoutClick => {
                    self.pointer.note_primary_up(true);
                    self.drop_press();
                    self.pointer_leave();
                }
                TouchEffect::ClaimDrag { node, horizontal, origin } => {
                    if self.claim_press_drag_at(node, horizontal, Some(origin)) && let Some((x, y)) = self.pointer.pos {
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
                    self.pointer.touch.hold_selected_text = false;
                    self.secondary_down_touch(x, y);
                    self.secondary_up_touch(app, x, y);
                }
                TouchEffect::BeginHoldSelectionDrag => self.begin_hold_selection_drag(),
                TouchEffect::MoveHoldSelectionDrag((x, y)) => self.move_hold_selection_drag(x, y),
                TouchEffect::EndHoldSelectionDrag { pos: (x, y), cancelled } => {
                    self.end_hold_selection_drag(app, x, y, cancelled);
                }
                TouchEffect::EmitTouchWheel { .. }
                | TouchEffect::EmitMagnify { .. }
                | TouchEffect::EmitRotate { .. } => self.emit_two_finger_effect(effect),
            }
        }
    }

    fn touch_down_inner(&mut self, app: &mut dyn AppDriver, id: u64, x: f32, y: f32, time: f64) {
        if self.front_is_text_menu() { self.dismiss_front_text_menu(); }
        let starts_arena_press = !self.pointer.touch.state.is_active()
            && !self.pointer.gesture_arena.has_touch_contact()
            && !self.pointer.any_button_down() && !self.pointer.captured() && !self.pointer.autoscroll_active();
        let q_before = self.frame.queue.len();
        if self.arena_pointer_down(app, id, (x, y), time, true, None) {
            if starts_arena_press {
                if self.tree.has_any_press {
                    let tail = self.frame.queue.split_off(q_before);
                    let (px, py) = self.locked_point(x, y);
                    self.queue_any_press(crate::PointerButton::Primary, px, py, true, None);
                    for q in tail { self.frame.queue.push_queued(q); }
                }
                self.dismiss_help();
            }
            let _ = self.disarm_space_for_pointer(None); return;
        }
        if self.pointer.touch.state.is_active() {
            let _ = self.disarm_space_for_pointer(None);
            let targets = self.pointer.touch.state.second_down_midpoint(id, (x, y))
                .map_or_else(TwoFingerTargets::default, |mid| self.two_finger_targets(mid));
            self.dispatch_touch(app, TouchInput::SecondDown { id, pos: (x, y), targets });
            return;
        }
        let edge = self.edge_drag_candidates(x, y);
        let has_edge = edge_drag::any_candidate(edge);
        let start = self.touch_scroll_start(x, y);
        let scroll = start.vertical;
        if !self.pointer_position_locked() {
            self.release_hover_hold();
            self.pointer.pos = Some((x, y));
            if self.in_viewport(x, y) { self.pointer.set_left(false); }
            self.refresh_hover(x, y);
        }
        let now = self.now_clock();
        let policy = self.pointer.touch.policy;
        let target = self.primary_target(x, y);
        let bypass_catch = self.pointer.autoscroll_active()
            || self.pointer.captured()
            || self.pointer.any_button_down()
            || self.edit.selectable.phase.drag_active()
            || self.edit.input_click.captured()
            || self.modal_blocking_point(x, y).is_some()
            || match (target, start.caught) {
                (None, _) => self.host.titlebar.in_native_band(y),
                (Some(ti), Some(caught)) => self.touch_target_bypasses_catch(ti, caught.id, caught.horizontal),
                (Some(_), None) => false,
            };
        let (mode, start_hold) = if let Some(caught) = start.caught && !bypass_catch {
            // Landed on an actively coasting or rebounding viewport: skip `press_down` so flying
            // content neither flashes pressed highlight nor steals/blurs focus, and never arm a hold,
            // while still notifying passive `on_any_press` observers and dismissing open tooltips.
            self.kbd.access_keys.disarm_alt_tap();
            self.pointer.clear_press_clicks(); let _ = self.disarm_space_for_pointer(None);
            let _ = self.pointer.press.take_first();
            self.host.titlebar.other_press();
            self.pointer.telemetry.last_metrics = self.pointer.telemetry.active.and_then(|t| t.metrics);
            let (px, py) = self.locked_point(x, y);
            self.queue_any_press(crate::PointerButton::Primary, px, py, true, None);
            self.dismiss_help(); self.pointer.press_hover_delays();
            let caught_vel = self.caught_finger_velocity(caught);
            (Mode::Caught { scroll, edge, caught_id: caught.id, caught_horizontal: caught.horizontal, caught_vel }, false)
        } else {
            let tap_focus = self.press_down(app, x, y, true);
            if self.host.titlebar.resize.is_some() {
                (Mode::WindowDragging, false)
            } else {
                match self.host.titlebar.action {
                    Some(TitlebarAction::Drag) => {
                        // Hold the drag until the finger crosses `TOUCH_SLOP`, so taps, double-taps
                        // and long-press window menus on bare `.window_drag()` regions still work.
                        self.host.titlebar.action = None;
                        (Mode::WindowDragPending, true)
                    }
                    Some(TitlebarAction::DoubleClick) => (Mode::WindowDragging, false),
                    // `El::touch_drags_at_once`: a drag from the first move, and no long press to cut
                    // it, unless an edge swipe or axis constraint needs to read the slop first.
                    None if !has_edge && self.press_drags_at_once() && self.press_drag_axis().is_none() => (Mode::Drag, false),
                    // `on_drag` without its own `on_secondary_press` (or any `touch_drags_at_once`)
                    // suppresses long-press context menus so apps can time long-press pickup themselves.
                    None => (Mode::Pending { scroll, edge, tap_focus }, self.touch_should_arm_hold(x, y)),
                }
            }
        };
        let pending = matches!(mode, Mode::Pending { .. });
        let holds_scroll = pending || matches!(mode, Mode::Caught { .. });
        if !holds_scroll { self.touch_scroll_end(scroll, 0.0); }
        self.arm_touch_press_delay(pending, now, time, policy);
        let hold_event = self.prepare_touch_hold(start_hold, pending, (x, y), now, time, policy);
        let _ = self.step_touch_hold(hold_event);
        self.pointer.touch.hold_selected_text = false;
        self.pointer.touch.down_mods = self.kbd.held_mods;
        self.pointer.touch.down_time = time;
        self.pointer.touch.down_telemetry = self.scoped_pointer_telemetry();
        self.dispatch_touch(app, TouchInput::StartSingle { id, pos: (x, y), time, mode });
    }

    fn touch_move(&mut self, app: &dyn ViewDriver, id: u64, x: f32, y: f32, time: f64) {
        let runtime_now = self.input_clock();
        self.with_touch_scope(id, time, false, |rt| {
            if rt.pointer.gesture_arena.has_contact(id) && rt.arena_pointer_move(app, id, (x, y), time, true) {
                return;
            }
            if rt.pointer.touch.state.single().is_some_and(|f| f.id == id) {
                if let Some(telemetry) = rt.scoped_pointer_telemetry() {
                    rt.pointer.touch.down_telemetry = Some(telemetry);
                }
                if let Some(held) = rt.pointer.press.held_mut().filter(|h| h.touch) {
                    held.vel.record(Some(time), runtime_now, x - held.at.0, y - held.at.1);
                }
            }
            let caught_axis = match rt.pointer.touch.state.single().map(|f| f.mode) {
                Some(Mode::Caught { caught_horizontal, .. }) => Some(caught_horizontal),
                _ => None,
            };
            let slop = if rt.pointer.touch.state.single_menu_select_query(id, (x, y)) {
                let select_drag = rt.pointer.touch.hold_selected_text
                    && rt.edit.selectable.phase.selection().is_some();
                Some(SlopResolution { select_drag, ..SlopResolution::default() })
            } else {
                rt.pointer.touch.state.single_slop_query(id, (x, y)).map(|(origin, horizontal_bias, scroll)| {
                    let across = horizontal_bias.then(|| rt.touch_scroll_at_axis(origin.0, origin.1, true)).flatten();
                    let same_axis_scroll = if horizontal_bias { across } else { scroll };
                    let delta = (x - origin.0, y - origin.1);
                    let (press_drags, drag_axis) = (rt.press_drags(), rt.effective_touch_drag_axis(horizontal_bias, same_axis_scroll, delta));
                    let claim = match caught_axis {
                        Some(caught_h) => (horizontal_bias != caught_h)
                            .then(|| rt.touch_drag_claim_at(origin, horizontal_bias, same_axis_scroll, delta))
                            .flatten(),
                        None => {
                            let can_claim = !press_drags || drag_axis == Some(!horizontal_bias);
                            can_claim.then(|| rt.touch_drag_claim(horizontal_bias, same_axis_scroll, delta)).flatten()
                        }
                    };
                    SlopResolution { press_drags, drag_axis, across, claim, select_drag: false }
                })
            };
            rt.flush_two_finger_before_move(id, time);
            let effects = step_touch(&mut rt.pointer.touch.state, TouchInput::Move { id, pos: (x, y), time, slop });
            if rt.pointer.touch.active_edge.is_none()
                && rt.pointer.touch.state.single().is_some_and(|f| matches!(f.mode, Mode::Edge { .. }))
            {
                rt.pointer.touch.pending_edge_vel = rt.pointer.press.held().filter(|h| h.touch).map(|h| Box::new(h.vel));
            }
            rt.apply_touch_effects(app, effects);
            if rt.pointer.touch.state.single().is_some_and(|f| f.id == id) {
                rt.update_touch_keyboard_dismiss(y, time);
            }
            rt.pointer.touch.pending_edge_vel = None;
        });
    }

    fn touch_up(&mut self, app: &dyn ViewDriver, id: u64, x: f32, y: f32, time: f64, cancelled: bool) {
        self.with_touch_scope(id, time, true, |rt| {
            if rt.pointer.gesture_arena.has_contact(id) && rt.arena_pointer_up(app, id, (x, y), time, true, cancelled) {
                return;
            }
            if rt.pointer.touch.state.single().is_some_and(|f| f.id == id) {
                if !cancelled {
                    rt.update_touch_keyboard_dismiss(y, time);
                }
                rt.finish_touch_keyboard_dismiss(cancelled);
            }
            rt.flush_two_finger_before_end(id, (x, y), time, cancelled);
            rt.dispatch_touch(app, TouchInput::End { id, pos: (x, y), time, cancelled });
            if !rt.pointer.touch.state.is_active() {
                rt.pointer.touch.down_telemetry = None;
                rt.pointer.touch.hold_selected_text = false;
            }
        });
    }

    /// A finger still within the slop when its long press is due: under `DirectTimer` it fires
    /// now; under `ConfirmingTimer` it enters `Confirming` and asks the host to confirm once
    /// waiting input has drained.
    #[doc(hidden)] pub fn fire_touch_hold(&mut self, app: &dyn ViewDriver) {
        if !self.pointer.touch.state.hold_eligible() { return; }
        let policy = self.pointer.touch.policy;
        if self.step_touch_hold(HoldEvent::Tick { now: self.clock, policy }) { self.commit_touch_hold(app); }
    }

    /// Completes a pending `ConfirmingTimer` hold after the host drained queued input; stale or
    /// cancelled attempts do nothing and return `false`.
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn confirm_touch_hold(&mut self, app: &dyn ViewDriver, attempt: Attempt) -> bool {
        if !self.pointer.touch.state.hold_eligible() || self.has_queued_raw_touch() {
            let _ = self.step_touch_hold(HoldEvent::Cancel);
            return false;
        }
        self.step_touch_hold(HoldEvent::Confirm { attempt }) && self.commit_touch_hold(app)
    }

    /// Handles a browser-dispatched live touch `contextmenu` event for finger `id`. Fires the
    /// hold once while the finger is still pending within `TOUCH_SLOP`, cancels any pending
    /// fallback timer/confirmation, and ignores duplicate or post-lift events.
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn host_touch_hold(&mut self, app: &dyn ViewDriver, id: u64) -> bool {
        if !self.pointer.touch.state.single().is_some_and(|f| f.id == id && f.mode.hold_eligible())
            || self.has_queued_raw_touch()
            || self.pointer.long_press.touch_uses_rune_timer()
            || (!self.pointer.long_press.has_touch_armed() && self.press_suppresses_hold())
        {
            return false;
        }
        self.step_touch_hold(HoldEvent::HostHold) && self.commit_touch_hold(app)
    }

    /// Turns a long-held pending touch into a lifted in-app payload drag when over a live
    /// `drag_payload` / `on_drag_payload` source that yields `Some(payload)` (with a medium
    /// impact haptic tick), an explicit `on_long_press` / `on_long_press_drag`, a window menu on a
    /// bare `.window_drag()` region, or a secondary click where the finger went down when
    /// something there takes one. Held where nothing takes a secondary click, leaves the finger
    /// pending so lifting still taps and moving still pans or drags, and returns `false`.
    fn commit_touch_hold(&mut self, app: &dyn ViewDriver) -> bool {
        let run = |rt: &mut Self| {
            let pending = rt.pointer.touch.state.single()
                .and_then(|f| matches!(f.mode, Mode::Pending { .. }).then_some((f.origin, f.pos)));
            let (lift_drag, secondary) = rt.resolve_touch_hold(app, pending.map(|(_, pos)| pos));
            // Held where nothing takes a secondary click (no element's or link's handler, no field
            // or image menu, no selectable text), the finger stays pending: lifted it still taps,
            // moved it still pans or drags. The hold sub-machine is already Fired, so it will not
            // fire again for this finger.
            if secondary && let Some((origin, _)) = pending && rt.secondary_target_for(origin.0, origin.1, true).is_none() {
                return false;
            }
            rt.dispatch_touch(app, TouchInput::HoldFired { lift_drag, secondary });
            true
        };
        if let Some(telemetry) = self.pointer.touch.down_telemetry {
            self.with_pointer_telemetry(telemetry, run)
        } else {
            run(self)
        }
    }

    /// Attempts to lift a pending in-app payload drag on touch long-press at `at`.
    #[doc(hidden)] pub fn try_lift_touch_app_drag(&mut self, app: &dyn ViewDriver, at: (f32, f32)) -> bool {
        let Some(path) = self.pointer.app_drag.pending_path().map(str::to_owned) else { return false };
        if !self.pointer.press.held().is_some_and(|h| h.hit != capture::Hit::Cancelled) {
            self.cancel_app_drag_with(false);
            return false;
        }
        if !self.pointer_position_locked() {
            self.pointer.pos = Some(at);
            if self.in_viewport(at.0, at.1) { self.pointer.set_left(false); }
        }
        if !self.try_start_app_drag(app, &path, at) { return false; }
        self.host.haptics.push_at([crate::Haptic::Impact(crate::ImpactStrength::Medium)], self.now_clock());
        true
    }

    /// Whether `ti` (or an enclosing control strictly inside `caught_idx`) is a direct
    /// `on_drag` or `El::touch_drags_at_once` control that should bypass `Mode::Caught`.
    pub(crate) fn has_direct_drag_in_subtree(&self, ti: usize, caught_idx: usize, horizontal: bool) -> bool {
        focus::ancestor_indices(&self.tree, Some(ti))
            .take_while(|&p| p != caught_idx)
            .any(|p| {
                let n = self.tree.node(p);
                let h = &*n.handlers;
                let has_payload = h.app_drag.as_ref().is_some_and(|s| s.payload.is_some());
                let has_drag = !self.drags_out(n) && h.on_drag.is_some() && (h.touch_at_once || h.touch_drag_axis.is_none_or(|axis| axis == horizontal));
                has_drag || (h.touch_at_once && has_payload)
            })
    }

    /// Returns the held drag/payload source's handlers and whether it is an in-app payload source
    /// (`true`) vs a direct `on_drag` source (`false`).
    pub(crate) fn press_drag_source(&self) -> Option<(&crate::el::Handlers, bool)> {
        let n = self.tree.node(self.live_index(self.pointer.press.path()?)?);
        let h = &*n.handlers;
        if h.app_drag.as_ref().is_some_and(|s| s.payload.is_some()) { return Some((h, true)); }
        (!self.drags_out(n) && h.on_drag.is_some()).then_some((h, false))
    }

    /// Whether the held press is on an `El::touch_drags_at_once` element (`on_drag` or payload source).
    fn press_drags_at_once(&self) -> bool { self.press_drag_source().is_some_and(|(h, _)| h.touch_at_once) }

    /// A non-scrollable finger crossed `TOUCH_SLOP` off any `on_drag` control: start selection
    /// dragging only if it landed on selectable text (cancelling a dragged press on a text input
    /// so it neither steals focus nor fires a press).
    fn begin_touch_selection_drag(&mut self, x: f32, y: f32) {
        if self.pointer.app_drag.is_pending() { return; }
        let target = self.primary_target(x, y);
        if target.and_then(|t| self.textbox_input(t)).is_some() {
            if let Some(held) = self.pointer.press.held_mut() { held.hit = held.hit.step(capture::HitEvent::Cancel); }
            self.sync_pressing_observer(false);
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
        if self.pointer.press.held().is_some_and(|h| !h.inside() || h.modified_press.is_some()) { return; }
        let target = self.primary_target(x, y);
        if target.and_then(|t| self.textbox_input(t)).is_none() {
            self.edit.clear_input_click();
            self.queue_press_finish_ime();
        }
        self.press_selection(target, x, y);
        if target.is_some_and(|t| {
            let h = &self.tree.node(t).handlers;
            h.on_drag.is_some() || h.drag_out.is_some() || h.app_drag.is_some()
        }) {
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
        if !on_link { self.note_app_ime_tap(ti); }
    }

    /// Whether the held press suppresses touch long-press recognition: `El::touch_drags_at_once`
    /// (on `on_drag` or payload sources), or an `El::on_drag` element without its own
    /// `on_secondary_press`.
    #[doc(hidden)] pub fn press_suppresses_hold(&self) -> bool {
        self.press_drag_source()
            .is_some_and(|(h, app_drag)| h.touch_at_once || (!app_drag && h.on_secondary_press.is_none()))
    }

    /// Touch drag axis constraint (`El::touch_drag_axis`, or `El::claims_drag_axis` on direct
    /// `on_drag` sources) for the held drag or payload source.
    #[doc(hidden)] pub fn press_drag_axis(&self) -> Option<bool> {
        self.press_drag_source()
            .and_then(|(h, app_drag)| h.touch_drag_axis.or(h.claims_drag_axis.filter(|_| !app_drag)))
    }

    /// Whether the held press immediately claims touch moves past slop instead of panning scroll
    /// views: any `on_drag`, or a payload source opting into `touch_drags_at_once` or
    /// `touch_drag_axis`. Plain payload sources pan on quick swipe and lift on long press.
    #[doc(hidden)] pub fn press_drags(&self) -> bool {
        self.press_drag_source()
            .is_some_and(|(h, app_drag)| !app_drag || h.touch_at_once || h.touch_drag_axis.is_some())
    }
}
