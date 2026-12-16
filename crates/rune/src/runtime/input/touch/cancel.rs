//! Cancelling active touchscreen contacts without needing a live [`ViewDriver`].
//!
//! Shared by [`RuntimeCore::cancel_touch`], [`RuntimeCore::cancel_pointer`], and
//! `ModalEffect::CancelGestures`. When `drain_contacts` is `true`, still-down finger IDs move
//! into [`TouchState::Draining`] after cleanup effects are collected so pre-modal fingers neither
//! pan/click behind the modal nor leak compatibility mouse events until lifted.

use super::super::touch_machine::ExtraContacts;
use super::*;

fn snapshot_contacts(state: TouchState) -> ExtraContacts {
    match state {
        TouchState::Idle => ExtraContacts::default(),
        TouchState::Single(f) => {
            let mut extra = f.extra;
            extra.insert(f.id);
            extra
        }
        TouchState::TwoFinger(tf) => {
            let mut extra = ExtraContacts::default();
            extra.insert(tf.first.id);
            extra.insert(tf.second.id);
            extra
        }
        TouchState::PostPinch(c) => {
            let mut extra = ExtraContacts::default();
            extra.insert(c.id);
            extra
        }
        TouchState::Draining(extra) => extra,
    }
}

impl RuntimeCore {
    /// Cancels active [`TouchState`] gestures and any non-coasting [`scroll_touch::TouchScroll`].
    ///
    /// When `drain_contacts` is `false`, `TouchState` resets to [`TouchState::Idle`]. When `true`,
    /// any fingers currently down move into [`TouchState::Draining`] until lifted.
    ///
    /// Owned two-finger phased gestures (`touch_wheel`, `magnify`, `rotate`) take their
    /// [`capture::GestureOwner::Owned`] path and queue `Action::Gesture(vec![owner], ...)`
    /// directly so `gesture_owners` returns to `Idle` synchronously while guaranteeing delivery
    /// of the cancelled `GesturePhase::Ended` on the next `frame()`.
    pub(in crate::runtime) fn cancel_touch_contacts(&mut self, drain_contacts: bool) {
        if self.pointer.touch.state.is_active() {
            let drain = drain_contacts.then(|| snapshot_contacts(self.pointer.touch.state));
            let single_id = self.pointer.touch.state.single().map(|f| f.id);
            if single_id.is_some() {
                self.finish_touch_keyboard_dismiss(true);
            }
            let effects = self.pointer.touch.state.cancel_all();
            if let Some(extra) = drain
                && !extra.is_empty()
            {
                self.pointer.touch.state = TouchState::Draining(extra);
            }
            let prev = (self.pointer.touch.in_touch, self.pointer.touch.event_id);
            self.pointer.touch.in_touch = true;
            if single_id.is_some() {
                self.pointer.touch.event_id = single_id;
            }
            self.apply_cancel_touch_effects(effects);
            (self.pointer.touch.in_touch, self.pointer.touch.event_id) = prev;
            self.pointer.touch.down_telemetry = None;
            self.pointer.touch.hold_selected_text = false;
        }
        if let Some(ts) = self.pointer.touch.scroll
            && !ts.coasting()
        {
            self.touch_scroll_end(Some(ts.id()), 0.0);
        }
    }

    fn apply_cancel_touch_effects(&mut self, effects: Effects<TouchEffect>) {
        for effect in effects {
            match effect {
                TouchEffect::CancelHold => self.cancel_touch_hold(),
                TouchEffect::ClearTitlebar => self.host.titlebar.clear(),
                TouchEffect::EndScroll { scroll, velocity } => {
                    self.finish_touch_keyboard_dismiss(true);
                    self.touch_scroll_end(scroll, velocity);
                }
                TouchEffect::PointerLeave => self.pointer_leave(),
                TouchEffect::ReleaseWithoutClick => {
                    self.pointer.note_button_up(crate::PointerButton::Primary);
                    self.drop_press();
                    self.pointer_leave();
                }
                TouchEffect::CancelDrag => {
                    let _ = self.cancel_drag();
                }
                TouchEffect::CancelPointer => self.cancel_pointer_keep_raw_touches(),
                TouchEffect::EdgeDrag { phase: crate::Phase::Up, cancelled: true, .. } => {
                    let _ = self.cancel_edge_drag();
                }
                TouchEffect::EdgeDrag { node, edge, phase, origin, pos, cancelled } => {
                    self.queue_edge_drag(node, edge, phase, origin, pos, cancelled);
                }
                TouchEffect::EndHoldSelectionDrag { .. } => {
                    self.pointer.set_touch_hold_selected_text(false);
                    self.select_step(selectable::phase::Event::Release);
                    self.edit.bump_touch_selection_rev();
                }
                TouchEffect::EmitTouchWheel { dx, dy, mid, hit, phase, cancelled } => {
                    let ev = crate::WheelEvent::new(dx, dy)
                        .at(mid.0, mid.1)
                        .phase(phase)
                        .cancelled(cancelled)
                        .precise(true)
                        .touch(true);
                    match std::mem::take(&mut self.pointer.gesture_owners.touch_wheel) {
                        capture::GestureOwner::Owned(owner) => {
                            let ev = crate::WheelEvent { time: Some(self.event_time_for(true)), ..ev };
                            self.frame.queue.push(Action::Gesture(
                                vec![owner],
                                gesture_dispatch::Gesture::TouchWheel(ev),
                            ));
                        }
                        prev => {
                            self.pointer.gesture_owners.touch_wheel = prev;
                            self.touch_wheel_event_at(ev, hit);
                        }
                    }
                }
                TouchEffect::EmitMagnify { delta, mid, hit, phase, cancelled } => {
                    let ev = crate::MagnifyEvent::new(delta).at(mid.0, mid.1).phase(phase).cancelled(cancelled);
                    match std::mem::take(&mut self.pointer.gesture_owners.magnify) {
                        capture::GestureOwner::Owned(owner) => {
                            self.frame.queue.push(Action::Gesture(
                                vec![owner],
                                gesture_dispatch::Gesture::Magnify(ev),
                            ));
                        }
                        prev => {
                            self.pointer.gesture_owners.magnify = prev;
                            self.magnify_event_at(ev, hit);
                        }
                    }
                }
                TouchEffect::EmitRotate { degrees, mid, hit, phase, cancelled } => {
                    let ev = crate::RotateEvent::new(degrees).at(mid.0, mid.1).phase(phase).cancelled(cancelled);
                    match std::mem::take(&mut self.pointer.gesture_owners.rotate) {
                        capture::GestureOwner::Owned(owner) => {
                            self.frame.queue.push(Action::Gesture(
                                vec![owner],
                                gesture_dispatch::Gesture::Rotate(ev),
                            ));
                        }
                        prev => {
                            self.pointer.gesture_owners.rotate = prev;
                            self.rotate_event_at(ev, hit);
                        }
                    }
                }
                TouchEffect::StartWindowDrag
                | TouchEffect::BeginPan { .. }
                | TouchEffect::PanMove { .. }
                | TouchEffect::BeginTouchSelectionDrag { .. }
                | TouchEffect::CommitTap(_)
                | TouchEffect::CommitWindowDragTap { .. }
                | TouchEffect::PointerMove(_)
                | TouchEffect::PointerUp(_)
                | TouchEffect::ClaimDrag { .. }
                | TouchEffect::CommitHold { .. }
                | TouchEffect::BeginHoldSelectionDrag
                | TouchEffect::MoveHoldSelectionDrag(_) => {
                    debug_assert!(false, "unexpected TouchEffect from TouchState::cancel_all: {effect:?}");
                }
            }
        }
    }
}
