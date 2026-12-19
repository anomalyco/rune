//! Promised-file drop feedback correlation (`position_gen`) and bounded `AwaitingPromisedFeedback`
//! timeout handling for the Wayland `wl_data_device` wire driver.
//!
//! Kept in a dedicated submodule so `wire.rs` stays under the 800-line file-size limit.

use super::super::machine::{self, Event, HoverPayload, State, SurfaceId, WindowToken};
use super::super::types::{PROMISED_FEEDBACK_TIMEOUT, SeatKeys};
use super::{CONTROLLERS, QueueState, has_any_controller, with_window_seats};
use crate::machine::Attempt;
use crate::time::Instant;

impl QueueState {
    pub(super) fn step_seat(&mut self, seat_name: u32, event: Event) {
        if matches!(event, Event::Enter { offer: Some(_), .. }) {
            self.next_offer_seq = self.next_offer_seq.wrapping_add(1).max(1);
            if let Some(seat_dev) = self.seats.get_mut(&seat_name) {
                seat_dev.offer_seq = self.next_offer_seq;
            }
        }
        let Some(seat_dev) = self.seats.get_mut(&seat_name) else { return };
        let effects = machine::step(&mut self.seq, &mut seat_dev.state, event);
        self.sync_promised_after_step(seat_name);
        self.apply_effects(seat_name, effects);
    }

    pub(super) fn sync_promised_after_step(&mut self, seat_name: u32) {
        let Some(seat_dev) = self.seats.get_mut(&seat_name) else { return };
        match &seat_dev.state {
            State::Hovering { active, payload: HoverPayload::Promised { .. } } => {
                self.windows.note_promised_position(
                    active.surface,
                    active.token,
                    seat_dev.offer_seq,
                    active.position_gen,
                );
                seat_dev.feedback_deadline = None;
            }
            State::AwaitingPromisedFeedback { active, attempt, .. } => {
                self.windows.note_promised_position(
                    active.surface,
                    active.token,
                    seat_dev.offer_seq,
                    active.position_gen,
                );
                if !seat_dev.feedback_deadline.is_some_and(|(a, _)| a == *attempt) {
                    seat_dev.feedback_deadline =
                        Some((*attempt, crate::time::now() + PROMISED_FEEDBACK_TIMEOUT));
                }
            }
            _ => {
                seat_dev.feedback_deadline = None;
            }
        }
    }

    fn taken_position_gen(&self, seat: u32, surface: SurfaceId, token: WindowToken) -> u64 {
        let Some(seat_dev) = self.seats.get(&seat) else { return 0 };
        let (taken_seq, taken_gen) = self.windows.taken_promised(surface, token);
        if taken_seq == seat_dev.offer_seq { taken_gen } else { 0 }
    }

    pub(super) fn apply_feedback(
        &mut self,
        seat: u32,
        surface: SurfaceId,
        token: WindowToken,
        feedback: Option<&crate::DropFeedback>,
    ) {
        let awaiting = self.seats.get(&seat).is_some_and(|s| {
            matches!(
                &s.state,
                State::AwaitingPromisedFeedback { active, .. }
                    if active.surface == surface && active.token == token
            )
        });
        let (accepted, actions, preferred) = match feedback {
            Some(fb) => {
                let (actions, preferred) = machine::wayland_actions_from_feedback(fb);
                (!fb.accepted_operations().is_empty(), actions, preferred)
            }
            // Reject an awaiting promised drop if the runtime evaluated its latest step and has no
            // active drop feedback (stale calls before `take()` are filtered by `position_gen`).
            None if awaiting => (false, 0, 0),
            None => return,
        };
        let position_gen = self.taken_position_gen(seat, surface, token);
        self.step_seat(
            seat,
            Event::SetFeedback { surface, token, accepted, actions, preferred, position_gen },
        );
    }

    pub(super) fn reject_awaiting_promised_for_surface(
        &mut self,
        surface: SurfaceId,
        token: WindowToken,
    ) {
        for &seat in SeatKeys::from_map(&self.seats).as_slice() {
            let awaiting_gen = self.seats.get(&seat).and_then(|s| match &s.state {
                State::AwaitingPromisedFeedback { active, .. }
                    if active.surface == surface && active.token == token =>
                {
                    Some(active.position_gen)
                }
                _ => None,
            });
            if let Some(position_gen) = awaiting_gen {
                self.step_seat(
                    seat,
                    Event::SetFeedback {
                        surface,
                        token,
                        accepted: false,
                        actions: 0,
                        preferred: 0,
                        position_gen,
                    },
                );
            }
        }
    }

    pub(super) fn surface_has_pending_promised_feedback(
        &self,
        surface: SurfaceId,
        token: WindowToken,
    ) -> bool {
        self.seats.values().any(|s| {
            matches!(
                &s.state,
                State::Hovering { active, payload: HoverPayload::Promised { feedback_ready: false, .. } }
                    | State::AwaitingPromisedFeedback { active, .. }
                    if active.surface == surface && active.token == token
            )
        })
    }

    pub(super) fn next_feedback_deadline(&self) -> Option<Instant> {
        self.seats.values().filter_map(|s| s.feedback_deadline.map(|(_, dl)| dl)).min()
    }

    pub(super) fn poll_feedback_timeouts(&mut self, now: Instant) -> bool {
        let mut due: Vec<(u32, Attempt)> = Vec::new();
        for (&seat, seat_dev) in &self.seats {
            if let Some((attempt, deadline)) = seat_dev.feedback_deadline
                && now >= deadline
            {
                due.push((seat, attempt));
            }
        }
        if due.is_empty() {
            return false;
        }
        for (seat, attempt) in due {
            self.step_seat(seat, Event::FeedbackTimeout { attempt });
        }
        self.wakers.wake();
        true
    }
}

/// Syncs `window`'s hovered [`crate::DropFeedback`] to `wl_data_offer.accept` / `set_actions`.
#[doc(hidden)]
pub fn set_feedback(window: &winit::window::Window, feedback: Option<&crate::DropFeedback>) {
    if !has_any_controller() {
        return;
    }
    with_window_seats(window, |state, seat, surface, token| {
        state.apply_feedback(seat, surface, token, feedback);
    });
}

/// True when `window` has an active promised-file drag awaiting feedback for its latest position.
#[doc(hidden)]
pub fn has_pending_promised_feedback(window: &winit::window::Window) -> bool {
    if !has_any_controller() {
        return false;
    }
    let Some((display_ptr, surface_id)) = super::super::watch::wayland_ids(window) else {
        return false;
    };
    CONTROLLERS
        .try_with(|map| {
            let map = map.borrow();
            let Some(c) = map.get(&display_ptr).filter(|c| !c.is_dead()) else { return false };
            let Some(token) = c.state.windows.token(surface_id) else { return false };
            c.state.surface_has_pending_promised_feedback(surface_id, token)
        })
        .unwrap_or(false)
}

/// Earliest `AwaitingPromisedFeedback` timeout deadline across all live Wayland controllers.
#[doc(hidden)]
pub fn next_feedback_deadline() -> Option<Instant> {
    if !has_any_controller() {
        return None;
    }
    CONTROLLERS
        .try_with(|map| {
            map.borrow()
                .values()
                .filter(|c| !c.is_dead())
                .filter_map(|c| c.state.next_feedback_deadline())
                .min()
        })
        .ok()
        .flatten()
}

/// Fires `Event::FeedbackTimeout` for any expired `AwaitingPromisedFeedback` seat across all live
/// Wayland controllers, flushing resulting `DestroyOffer` requests.
#[doc(hidden)]
pub fn poll_feedback_timeouts(now: Instant) {
    if !has_any_controller() {
        return;
    }
    CONTROLLERS
        .try_with(|map| {
            let Ok(mut map) = map.try_borrow_mut() else { return };
            for c in map.values_mut() {
                if !c.is_dead() && c.state.poll_feedback_timeouts(now) {
                    let _ = c.flush_queue();
                }
            }
        })
        .ok();
}
