//! Cancelling active touchscreen contacts without needing a live [`ViewDriver`].
//!
//! Shared by [`RuntimeCore::cancel_touch`], [`RuntimeCore::cancel_pointer`], and
//! `ModalEffect::CancelGestures`. When `drain_contacts` is `true`, still-down finger IDs move
//! into [`TouchState::Draining`] after cleanup effects are collected so pre-modal fingers neither
//! pan/click behind the modal nor leak compatibility mouse events until lifted.

use super::super::gesture::{PhasedChannel, QueuedPhased};
use super::super::touch_machine::ExtraContacts;
use super::*;

fn snapshot_contacts(state: &TouchState) -> ExtraContacts {
    match state {
        TouchState::Idle => ExtraContacts::default(),
        TouchState::Single(f) => {
            let mut extra = f.extra.clone();
            extra.insert_draining(f.id);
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
        TouchState::Draining(extra) => extra.clone(),
    }
}

impl RuntimeCore {
    /// Cancels active [`TouchState`] gestures and any non-coasting [`scroll_touch::TouchScroll`].
    ///
    /// When `drain_contacts` is `false`, `TouchState` resets to [`TouchState::Idle`]. When `true`
    /// (modal cancellation), any fingers currently down move into [`TouchState::Draining`] until
    /// lifted and independently held mouse buttons plus `pointer.pos` stay intact.
    ///
    /// Owned two-finger phased gestures (`touch_wheel`, `magnify`, `rotate`) take their
    /// [`capture::GestureOwner::Owned`] path and queue `Action::Gesture(vec![owner], ...)`
    /// directly so `gesture_owners` returns to `Idle` synchronously while guaranteeing delivery
    /// of the cancelled `GesturePhase::Ended` on the next `frame()`. When no owner is set and no
    /// matching `Began` remains in `self.frame.queue` (for example because it already moved into
    /// `pending_actions` ahead of a reentrant `Tx::cancel_pointer()`), no orphan `Ended` is queued.
    #[doc(hidden)] pub fn cancel_touch_contacts(&mut self, drain_contacts: bool) {
        self.cancel_touch_contacts_inner(drain_contacts, false);
    }

    /// Like [`Self::cancel_touch_contacts`]`(false)`, preserving an active in-app payload drag
    /// owned by this window (and its hover/preview) when Wayland's `wl_data_device.start_drag`
    /// triggers `wl_keyboard.leave` or `wl_touch.cancel`.
    #[doc(hidden)] pub fn cancel_touch_contacts_keep_app_drag(&mut self) {
        self.cancel_touch_contacts_inner(false, true);
    }

    fn cancel_touch_contacts_inner(&mut self, drain_contacts: bool, keep_app_drag: bool) {
        if self.pointer.touch.state.is_active() {
            let drain = drain_contacts.then(|| snapshot_contacts(&self.pointer.touch.state));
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
            self.apply_cancel_touch_effects(effects, drain_contacts, keep_app_drag);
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

    fn cancel_phased_touch_gesture(
        &mut self,
        channel: PhasedChannel,
        gesture: gesture_dispatch::Gesture,
    ) {
        match std::mem::take(self.gesture_owner_mut(channel)) {
            capture::GestureOwner::Owned(owner) => {
                self.frame.queue.push(Action::Gesture(vec![owner], gesture));
            }
            prev => {
                *self.gesture_owner_mut(channel) = prev;
                let (queued_state, has_queued_phased) = self.queued_phased_state(channel);
                if queued_state == QueuedPhased::Active
                    || (queued_state == QueuedPhased::Declined && has_queued_phased)
                {
                    self.frame.queue.push(Action::Gesture(Vec::new(), gesture));
                } else {
                    *self.gesture_owner_mut(channel) = capture::GestureOwner::Idle;
                }
            }
        }
    }

    fn apply_cancel_touch_effects(
        &mut self,
        effects: Effects<TouchEffect>,
        preserve_pointer: bool,
        keep_app_drag: bool,
    ) {
        for effect in effects {
            match effect {
                TouchEffect::CancelHold => self.cancel_touch_hold(),
                TouchEffect::ClearTitlebar => self.host.titlebar.clear(),
                TouchEffect::EndScroll { scroll, velocity } => {
                    self.finish_touch_keyboard_dismiss(true);
                    self.touch_scroll_end(scroll, velocity);
                }
                TouchEffect::PointerLeave => {
                    if !preserve_pointer && !keep_app_drag {
                        self.pointer_leave();
                    }
                }
                TouchEffect::ReleaseWithoutClick => {
                    self.pointer.note_primary_up(true);
                    self.drop_press();
                    if !preserve_pointer && !keep_app_drag {
                        self.pointer_leave();
                    }
                }
                TouchEffect::CancelDrag => {
                    let _ = self.cancel_drag_inner(false, keep_app_drag);
                }
                TouchEffect::CancelPointer if keep_app_drag => {
                    self.cancel_pointer_gestures_inner(true);
                    self.pointer.note_primary_up(true);
                }
                TouchEffect::CancelPointer if preserve_pointer => {
                    self.cancel_pointer_gestures();
                    self.pointer.note_primary_up(true);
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
                TouchEffect::EmitTouchWheel { dx, dy, mid, hit: _, phase, cancelled } => {
                    let ev = crate::WheelEvent::new(dx, dy)
                        .at(mid.0, mid.1)
                        .phase(phase)
                        .cancelled(cancelled)
                        .precise(true)
                        .touch(true);
                    let ev = { let mut _ev = ev; _ev.time = Some(self.event_time_for(true)); _ev };
                    self.cancel_phased_touch_gesture(
                        PhasedChannel::TouchWheel,
                        gesture_dispatch::Gesture::TouchWheel(ev),
                    );
                }
                TouchEffect::EmitMagnify { delta, mid, hit: _, phase, cancelled } => {
                    let ev = crate::MagnifyEvent::new(delta).at(mid.0, mid.1).phase(phase).cancelled(cancelled);
                    self.cancel_phased_touch_gesture(
                        PhasedChannel::Magnify,
                        gesture_dispatch::Gesture::Magnify(ev),
                    );
                }
                TouchEffect::EmitRotate { degrees, mid, hit: _, phase, cancelled } => {
                    let ev = crate::RotateEvent::new(degrees).at(mid.0, mid.1).phase(phase).cancelled(cancelled);
                    self.cancel_phased_touch_gesture(
                        PhasedChannel::Rotate,
                        gesture_dispatch::Gesture::Rotate(ev),
                    );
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
