//! Wayland `wl_data_offer` bounded MIME-offer read, cancel, interest, and finish entry points.
//! Kept in a sibling module so `wire.rs` stays under the 800-line file-size limit.

use std::borrow::Cow;
use std::os::fd::AsFd;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::super::machine::{Event, OfferId, ReadOutcome, ReadPhase, State};
use super::super::types::{DropInterest, HoverPayload, SeatKeys};
use super::super::watch::wayland_ids;
use super::{CONTROLLERS, QueueState, WorkerReply, has_any_controller, with_window_seats};
use crate::el::DropReadError;
use crate::machine::Attempt;
use crate::platform::wayland::pipe::unix::{ActiveReader, CancelToken, make_pipe};
use crate::window::FileStep;

/// Updates which incoming drop payload classes `window`'s registered surface inspects.
#[doc(hidden)]
pub fn set_interest(window: &winit::window::Window, interest: DropInterest) {
    if !has_any_controller() {
        return;
    }
    let Some((display_ptr, surface_id)) = wayland_ids(window) else { return };
    CONTROLLERS.with(|map| {
        if let Some(c) = map.borrow_mut().get_mut(&display_ptr) {
            c.state.windows.set_interest(surface_id, interest);
        }
    });
}

/// Resolves or cancels a pending Wayland v3 `Ask` or open MIME-offer drop on `window`
/// (`Tx::finish_drop`).
#[doc(hidden)]
pub fn finish_drop(
    window: &winit::window::Window,
    action: Option<rune_transfer::drag_out::DragOperation>,
) {
    with_window_seats(window, |state, seat, surface, token| {
        state.step_seat(seat, Event::FinishAsk { surface, token, action });
    });
}

/// Starts a bounded, idle-timed `wl_data_offer.receive` read for `mime` on `window`'s open drop
/// offer. If no seat holds an open offer for `window`, queues `DropReadError::Unavailable`.
#[doc(hidden)]
pub fn read_offer(window: &winit::window::Window, read_id: u64, mime: String, max_bytes: usize) -> bool {
    let Some((display_ptr, surface_id)) = wayland_ids(window) else { return false };
    CONTROLLERS.with(|map| {
        let mut map = map.borrow_mut();
        let Some(c) = map.get_mut(&display_ptr).filter(|c| !c.is_dead()) else { return false };
        let Some(token) = c.state.windows.token(surface_id) else { return false };
        let seats = SeatKeys::from_map(&c.state.seats);
        let owner_seat = seats
            .as_slice()
            .iter()
            .copied()
            .find(|seat| {
                matches!(
                    c.state.seats.get(seat).map(|s| &s.state),
                    Some(State::OpenOffer(open)) if open.surface == surface_id && open.token == token
                )
            })
            .or_else(|| {
                seats.as_slice().iter().copied().find(|seat| {
                    matches!(
                        c.state.seats.get(seat).map(|s| &s.state),
                        Some(State::Hovering { active, payload: HoverPayload::Offer(_) })
                            if active.surface == surface_id && active.token == token
                    )
                })
            });
        if let Some(seat) = owner_seat {
            c.state.step_seat(
                seat,
                Event::ReadOffer { surface: surface_id, token, read_id, mime, max_bytes },
            );
            c.flush_if_needed();
        } else {
            let _ = c.state.windows.push(
                surface_id,
                token,
                FileStep::DropReadResult { read_id, result: Err(DropReadError::Unavailable) },
            );
            c.state.wakers.wake();
        }
        true
    })
}

/// Cancels any in-flight `wl_data_offer.receive` MIME-offer read on `window`.
#[doc(hidden)]
pub fn cancel_offer_read(window: &winit::window::Window) {
    with_window_seats(window, |state, seat, surface, token| {
        state.step_seat(seat, Event::CancelOfferRead { surface, token });
    });
}

impl QueueState {
    pub(super) fn fail_read(&self, seat: u32, attempt: Attempt) {
        if self.reply_tx.send(WorkerReply { seat, attempt, outcome: ReadOutcome::Error }).is_ok() {
            self.reply_pending.store(true, Ordering::Release);
            self.wakers.wake();
        }
    }

    pub(super) fn start_read(
        &mut self,
        seat_name: u32,
        offer: OfferId,
        mime: Cow<'static, str>,
        max_bytes: usize,
        attempt: Attempt,
        phase: ReadPhase,
    ) {
        let Some(wl_offer) = self.offers.get(&offer) else {
            self.fail_read(seat_name, attempt);
            return;
        };
        let (Some((read_fd, write_fd)), Some(cancel)) = (make_pipe(), CancelToken::new()) else {
            self.fail_read(seat_name, attempt);
            return;
        };
        wl_offer.receive(mime.into_owned(), write_fd.as_fd());
        drop(write_fd);
        self.needs_flush = true;

        let cancel = Arc::new(cancel);
        let reply_tx = self.reply_tx.clone();
        let reply_pending = Arc::clone(&self.reply_pending);
        let wakers = self.wakers.clone();
        let on_complete = move |outcome| {
            if reply_tx.send(WorkerReply { seat: seat_name, attempt, outcome }).is_ok() {
                reply_pending.store(true, Ordering::Release);
                wakers.wake();
            }
        };
        let spawned = if phase.is_idle() {
            ActiveReader::spawn_idle(
                "rune-wayland-drop-read",
                read_fd,
                cancel,
                max_bytes,
                phase.timeout(),
                on_complete,
            )
        } else {
            ActiveReader::spawn(
                "rune-wayland-drop-read",
                read_fd,
                cancel,
                max_bytes,
                phase.timeout(),
                on_complete,
            )
        };
        if let Some(reader) = spawned {
            self.readers.insert(attempt, reader);
        } else {
            self.fail_read(seat_name, attempt);
        }
    }
}
