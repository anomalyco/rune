//! Per-seat Wayland `wl_touch` contact tracking and wire event routing for `xdg_popup` surfaces.

use rune_core::fx::FxHashMap;
use rune_wayland::protocol::wl_touch::{self, WlTouch};
use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle};

use super::super::dispatch::QueueState;
use super::super::types::{WirePopupEvent, WirePopupKey, WirePopupPhase};
use crate::TouchPhase;
use crate::platform::layer_shell_machine::pointer::clean_wire;

/// Upper bound on simultaneously tracked `wl_touch` contacts per seat.
#[doc(hidden)] pub const MAX_ACTIVE_TOUCHES: usize = 32;

/// One active `wl_touch` contact owned by a popup surface.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct TouchContact {
    #[doc(hidden)] pub key: WirePopupKey,
    #[doc(hidden)] pub x: f32,
    #[doc(hidden)] pub y: f32,
}

/// Bounded per-seat active `wl_touch` contact map (zero heap allocation until the first touch).
#[derive(Default)]
#[doc(hidden)] pub struct SeatTouchState {
    contacts: FxHashMap<i32, TouchContact>,
}

impl SeatTouchState {
    /// Records a `wl_touch.down` contact, returning `(inserted, replaced_previous)`.
    #[doc(hidden)] pub fn insert(
        &mut self,
        id: i32,
        contact: TouchContact,
    ) -> (bool, Option<TouchContact>) {
        if let Some(prev) = self.contacts.get_mut(&id) {
            let old = *prev;
            *prev = contact;
            return (true, Some(old));
        }
        if self.contacts.len() >= MAX_ACTIVE_TOUCHES {
            return (false, None);
        }
        self.contacts.insert(id, contact);
        (true, None)
    }

    /// Updates a tracked contact's surface-local position, returning its owning popup.
    #[doc(hidden)] pub fn update(&mut self, id: i32, x: f32, y: f32) -> Option<WirePopupKey> {
        let contact = self.contacts.get_mut(&id)?;
        contact.x = x;
        contact.y = y;
        Some(contact.key)
    }

    /// Removes and returns a tracked contact on `wl_touch.up`.
    #[doc(hidden)] pub fn remove(&mut self, id: i32) -> Option<TouchContact> {
        self.contacts.remove(&id)
    }

    /// Removes all contacts owned by a destroyed popup without emitting events.
    #[doc(hidden)] pub fn clear_popup(&mut self, dead: WirePopupKey) {
        self.contacts.retain(|_, c| c.key != dead);
    }

    /// Drains all tracked contacts sorted by Wayland touch ID for deterministic cancellation.
    #[doc(hidden)] pub fn drain_sorted(&mut self) -> Vec<(i32, TouchContact)> {
        if self.contacts.is_empty() {
            return Vec::new();
        }
        let mut out: Vec<(i32, TouchContact)> = self.contacts.drain().collect();
        out.sort_unstable_by_key(|&(id, _)| id);
        out
    }

    /// True when no touch contacts are currently tracked on this seat.
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.contacts.is_empty()
    }
}

/// Combines a Wayland seat global name and `wl_touch` slot `id` into a collision-free runtime ID.
#[doc(hidden)] pub const fn popup_touch_id(seat: u32, id: i32) -> u64 {
    ((seat as u64) << 32) | (id as u32 as u64)
}

fn is_popup_done(state: &QueueState, key: WirePopupKey) -> bool {
    state
        .staged
        .get(&key)
        .is_some_and(|s| s.phase == WirePopupPhase::Done)
}

/// Clears all active touch contacts on `seat`, optionally emitting `TouchPhase::Cancelled` for
/// each live popup owning a contact.
#[doc(hidden)] pub fn reset_seat_touches(state: &mut QueueState, seat: u32, emit_cancel: bool) {
    let drained = match state.seats.get_mut(&seat) {
        Some(entry) => entry.input.touch.drain_sorted(),
        None => return,
    };
    if !emit_cancel {
        return;
    }
    for (id, contact) in drained {
        if is_popup_done(state, contact.key) {
            continue;
        }
        state.push_event(
            contact.key.host_id,
            WirePopupEvent::Touch {
                id: contact.key.popup_id,
                touch_id: popup_touch_id(seat, id),
                seat,
                serial: 0,
                phase: TouchPhase::Cancelled,
                x: contact.x,
                y: contact.y,
            },
        );
    }
}

/// Drops tracked touch contacts on `seat` belonging to a destroyed popup `key`.
#[doc(hidden)] pub fn clear_touches_for_popup(
    state: &mut QueueState,
    seat: u32,
    key: WirePopupKey,
) {
    if let Some(entry) = state.seats.get_mut(&seat) {
        entry.input.touch.clear_popup(key);
    }
}

/// Routes one `wl_touch` wire event for `seat` to the owning popup host mailbox.
#[doc(hidden)] pub fn handle_touch_event(
    state: &mut QueueState,
    wl_touch: &WlTouch,
    seat: u32,
    event: wl_touch::Event,
) {
    if !state
        .seats
        .get(&seat)
        .is_some_and(|entry| entry.touch.as_ref() == Some(wl_touch))
    {
        return;
    }
    match event {
        wl_touch::Event::Down {
            serial,
            surface,
            id,
            x,
            y,
            ..
        } => {
            let sid = surface.id().protocol_id();
            let Some(key) = state.surface_to_popup.get(&sid).copied() else {
                state.broadcast_event(WirePopupEvent::OutsidePointerPress);
                return;
            };
            let (x, y) = (clean_wire(x), clean_wire(y));
            if !is_popup_done(state, key) {
                let (inserted, replaced) = state
                    .seats
                    .get_mut(&seat)
                    .map(|entry| entry.input.touch.insert(id, TouchContact { key, x, y }))
                    .unwrap_or((false, None));
                if let Some(prev) = replaced
                    && !is_popup_done(state, prev.key)
                {
                    state.push_event(
                        prev.key.host_id,
                        WirePopupEvent::Touch {
                            id: prev.key.popup_id,
                            touch_id: popup_touch_id(seat, id),
                            seat,
                            serial: 0,
                            phase: TouchPhase::Cancelled,
                            x: prev.x,
                            y: prev.y,
                        },
                    );
                }
                if inserted {
                    state.push_event(
                        key.host_id,
                        WirePopupEvent::Touch {
                            id: key.popup_id,
                            touch_id: popup_touch_id(seat, id),
                            seat,
                            serial,
                            phase: TouchPhase::Started,
                            x,
                            y,
                        },
                    );
                }
            }
            state.broadcast_event_except(key.host_id, WirePopupEvent::OutsidePointerPress);
        }
        wl_touch::Event::Motion { id, x, y, .. } => {
            let (x, y) = (clean_wire(x), clean_wire(y));
            let Some(key) = state
                .seats
                .get_mut(&seat)
                .and_then(|entry| entry.input.touch.update(id, x, y))
            else {
                return;
            };
            if !is_popup_done(state, key) {
                state.push_event(
                    key.host_id,
                    WirePopupEvent::Touch {
                        id: key.popup_id,
                        touch_id: popup_touch_id(seat, id),
                        seat,
                        serial: 0,
                        phase: TouchPhase::Moved,
                        x,
                        y,
                    },
                );
            }
        }
        wl_touch::Event::Up { serial, id, .. } => {
            let Some(contact) = state
                .seats
                .get_mut(&seat)
                .and_then(|entry| entry.input.touch.remove(id))
            else {
                return;
            };
            if !is_popup_done(state, contact.key) {
                state.push_event(
                    contact.key.host_id,
                    WirePopupEvent::Touch {
                        id: contact.key.popup_id,
                        touch_id: popup_touch_id(seat, id),
                        seat,
                        serial,
                        phase: TouchPhase::Ended,
                        x: contact.x,
                        y: contact.y,
                    },
                );
            }
        }
        wl_touch::Event::Cancel => reset_seat_touches(state, seat, true),
        _ => {}
    }
}

impl Dispatch<WlTouch, u32> for QueueState {
    fn event(
        state: &mut Self,
        wl_touch: &WlTouch,
        event: wl_touch::Event,
        seat_name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        handle_touch_event(state, wl_touch, *seat_name, event);
    }
}
