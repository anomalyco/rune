//! Per-seat Wayland `wl_touch` contact tracking and wire event routing for `xdg_popup` surfaces.

use rune_wayland::Proxy;
use rune_wayland::protocol::wl_touch::{self, WlTouch};

use super::super::dispatch::QueueState;
use super::super::types::{WirePopupEvent, WirePopupKey, WirePopupPhase};
use crate::runtime::TouchPhase;
use crate::platform::layer_shell_machine::pointer::clean_wire;

/// Maximum simultaneous active touch contacts tracked per Wayland `wl_seat`.
#[doc(hidden)] pub const MAX_ACTIVE_TOUCH_POINTS: usize = 16;

/// One active `wl_touch` contact currently owned by a popup surface.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct ActiveTouchPoint {
    pub id: i32,
    pub key: WirePopupKey,
    pub x: f32,
    pub y: f32,
}

/// Bounded per-seat active touch contacts on popup surfaces (zero heap allocation until touch
/// input arrives on a popup).
#[derive(Default)]
#[doc(hidden)] pub struct SeatTouchPoints {
    entries: Vec<ActiveTouchPoint>,
}

impl SeatTouchPoints {
    #[doc(hidden)] pub fn has_contact_for_host(&self, host_id: u64) -> bool {
        self.entries.iter().any(|p| p.key.host_id == host_id)
    }

    #[doc(hidden)] pub fn insert(
        &mut self,
        id: i32,
        key: WirePopupKey,
        x: f32,
        y: f32,
    ) -> (Option<ActiveTouchPoint>, bool) {
        let replaced = self
            .entries
            .iter()
            .position(|p| p.id == id)
            .map(|idx| self.entries.swap_remove(idx));
        if self.entries.len() >= MAX_ACTIVE_TOUCH_POINTS {
            return (replaced, false);
        }
        self.entries.push(ActiveTouchPoint { id, key, x, y });
        (replaced, true)
    }

    #[doc(hidden)] pub fn update(&mut self, id: i32, x: f32, y: f32) -> Option<WirePopupKey> {
        let slot = self.entries.iter_mut().find(|p| p.id == id)?;
        slot.x = x;
        slot.y = y;
        Some(slot.key)
    }

    #[doc(hidden)] pub fn remove(&mut self, id: i32) -> Option<ActiveTouchPoint> {
        let idx = self.entries.iter().position(|p| p.id == id)?;
        Some(self.entries.swap_remove(idx))
    }

    #[doc(hidden)] pub fn retain(&mut self, mut pred: impl FnMut(&ActiveTouchPoint) -> bool) {
        self.entries.retain(|p| pred(p));
    }

    #[doc(hidden)] pub fn clear_popup(&mut self, dead: WirePopupKey) {
        self.entries.retain(|p| p.key != dead);
    }

    #[doc(hidden)] pub fn take_all(&mut self) -> Vec<ActiveTouchPoint> {
        std::mem::take(&mut self.entries)
    }
}

/// Combines a Wayland `wl_seat` global name and seat-local `wl_touch` contact id into a
/// collision-free runtime touch identifier.
#[doc(hidden)] pub const fn seat_touch_id(seat: u32, id: i32) -> u64 {
    ((seat as u64) << 32) | (id as u32 as u64)
}

fn is_popup_done(state: &QueueState, key: WirePopupKey) -> bool {
    state
        .staged
        .get(&key)
        .is_some_and(|s| s.phase == WirePopupPhase::Done)
}

fn sync_touch_mods(state: &mut QueueState, seat: u32, key: WirePopupKey) {
    let sync = state.seats.get_mut(&seat).and_then(|entry| {
        if !entry.input.keymap.has_mod_state() {
            return None;
        }
        let snap = entry.input.keymap.current_mods();
        entry.input.note_pointer_mods_sent(key, snap);
        Some(snap)
    });
    if let Some((mods, modifier_state)) = sync {
        state.push_event(
            key.host_id,
            WirePopupEvent::KeyboardModifiers {
                id: key.popup_id,
                mods,
                modifier_state,
            },
        );
    }
}

/// Clears all tracked touch contacts on `seat`, emitting `TouchPhase::Cancelled` for each still-
/// live popup contact when `emit_cancel` is `true` (seat/capability loss or `wl_touch.cancel`).
#[doc(hidden)] pub fn apply_touch_reset(state: &mut QueueState, seat: u32, emit_cancel: bool) {
    let drained = state
        .seats
        .get_mut(&seat)
        .map(|entry| entry.input.touch_points.take_all())
        .unwrap_or_default();
    if !emit_cancel {
        return;
    }
    for pt in drained {
        if !is_popup_done(state, pt.key) {
            state.push_event(
                pt.key.host_id,
                WirePopupEvent::Touch {
                    id: pt.key.popup_id,
                    seat,
                    serial: 0,
                    touch_id: seat_touch_id(seat, pt.id),
                    phase: TouchPhase::Cancelled,
                    x: pt.x,
                    y: pt.y,
                },
            );
        }
    }
}

/// Drops tracked touch contacts owned by destroyed popup `key` on `seat`.
#[doc(hidden)] pub fn clear_touch_for_popup(state: &mut QueueState, seat: u32, key: WirePopupKey) {
    if let Some(entry) = state.seats.get_mut(&seat) {
        entry.input.touch_points.clear_popup(key);
    }
}

#[doc(hidden)] pub fn handle_touch_event(
    state: &mut QueueState,
    wl_touch: &WlTouch,
    seat: u32,
    event: wl_touch::Event,
) {
    if !state
        .seats
        .get(&seat)
        .is_some_and(|s| s.touch.as_ref() == Some(wl_touch))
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
            let (x, y) = (clean_wire(x), clean_wire(y));
            // Drop lingering contacts owned by popups that already received `xdg_popup.popup_done`.
            let staged = &state.staged;
            if let Some(entry) = state.seats.get_mut(&seat) {
                entry.input.touch_points.retain(|pt| {
                    !staged
                        .get(&pt.key)
                        .is_some_and(|s| s.phase == WirePopupPhase::Done)
                });
                entry.input.keymap.reset_compose();
            }
            let sid = surface.id().protocol_id();
            if let Some(&key) = state.surface_to_popup.get(&sid) {
                if !is_popup_done(state, key) {
                    let (replaced, tracked) = state
                        .seats
                        .get_mut(&seat)
                        .map(|entry| entry.input.touch_points.insert(id, key, x, y))
                        .unwrap_or((None, false));
                    if let Some(stale) = replaced
                        && !is_popup_done(state, stale.key)
                    {
                        state.push_event(
                            stale.key.host_id,
                            WirePopupEvent::Touch {
                                id: stale.key.popup_id,
                                seat,
                                serial: 0,
                                touch_id: seat_touch_id(seat, stale.id),
                                phase: TouchPhase::Cancelled,
                                x: stale.x,
                                y: stale.y,
                            },
                        );
                    }
                    if tracked {
                        sync_touch_mods(state, seat, key);
                        state.push_event(
                            key.host_id,
                            WirePopupEvent::Touch {
                                id: key.popup_id,
                                seat,
                                serial,
                                touch_id: seat_touch_id(seat, id),
                                phase: TouchPhase::Started,
                                x,
                                y,
                            },
                        );
                    }
                }
                state.broadcast_event_except(key.host_id, WirePopupEvent::OutsidePointerPress);
            } else {
                let targets: Vec<u64> = state
                    .active_hosts
                    .keys()
                    .copied()
                    .filter(|&host_id| {
                        !state
                            .seats
                            .get(&seat)
                            .is_some_and(|e| e.input.touch_points.has_contact_for_host(host_id))
                    })
                    .collect();
                for host_id in targets {
                    state.push_event(host_id, WirePopupEvent::OutsidePointerPress);
                }
            }
        }
        wl_touch::Event::Motion { id, x, y, .. } => {
            let (x, y) = (clean_wire(x), clean_wire(y));
            let Some(key) = state
                .seats
                .get_mut(&seat)
                .and_then(|entry| entry.input.touch_points.update(id, x, y))
            else {
                return;
            };
            if is_popup_done(state, key) {
                if let Some(entry) = state.seats.get_mut(&seat) {
                    entry.input.touch_points.remove(id);
                }
                return;
            }
            state.push_event(
                key.host_id,
                WirePopupEvent::Touch {
                    id: key.popup_id,
                    seat,
                    serial: 0,
                    touch_id: seat_touch_id(seat, id),
                    phase: TouchPhase::Moved,
                    x,
                    y,
                },
            );
        }
        wl_touch::Event::Up { serial, id, .. } => {
            let Some(pt) = state
                .seats
                .get_mut(&seat)
                .and_then(|entry| entry.input.touch_points.remove(id))
            else {
                return;
            };
            if is_popup_done(state, pt.key) {
                return;
            }
            state.push_event(
                pt.key.host_id,
                WirePopupEvent::Touch {
                    id: pt.key.popup_id,
                    seat,
                    serial,
                    touch_id: seat_touch_id(seat, id),
                    phase: TouchPhase::Ended,
                    x: pt.x,
                    y: pt.y,
                },
            );
        }
        wl_touch::Event::Cancel => apply_touch_reset(state, seat, true),
        _ => {}
    }
}
