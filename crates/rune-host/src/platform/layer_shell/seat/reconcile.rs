//! Per-seat child-device reconciliation, registry removal, and dead-display teardown for [`super::SeatRouter`].

use rune_wayland::protocol::wl_keyboard::WlKeyboard;
use rune_wayland::protocol::wl_pointer::WlPointer;
use rune_wayland::protocol::wl_seat::{Capability, WlSeat};
use rune_wayland::protocol::wl_touch::WlTouch;
use rune_wayland::{Connection, Proxy, QueueHandle};
use winit::platform::wayland::{self as rw_wayland, WaylandSerialEvent};

use super::tablet::TabletSeatSlot;
use super::types::{RoutedSeatEvent, SeatDemand, SeatGlobal, SeatRegistryEvent, SeatSlot};
use super::{SeatRouter, SeatRouterState};

impl SeatRouterState {
    pub(super) fn reconcile_seat(
        &mut self,
        seat_name: u32,
        demand: SeatDemand,
        conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let (released_pointer, released_touch, released_keyboard, reset_pinch, changed) = {
            let Some(seat) = self.seats.get_mut(&seat_name) else {
                return;
            };
            let tag = SeatGlobal(seat_name);
            let caps = seat.capabilities.unwrap_or_else(Capability::empty);
            let want_ptr = demand.pointer && caps.contains(Capability::Pointer);
            let want_touch = demand.pointer && caps.contains(Capability::Touch);
            let want_kbd = demand.keys && caps.contains(Capability::Keyboard);
            let mut changed = false;
            let mut reset_pinch = None;

            if want_ptr && seat.pointer.is_none() {
                let p = seat.seat.get_pointer(qh, tag);
                if demand.overlay_pointer {
                    seat.shape = self.cursor_shapes.as_ref().map(|m| m.get_pointer(&p, qh, tag));
                    seat.pinch_gesture =
                        self.pointer_gestures.as_ref().map(|m| m.get_pinch_gesture(&p, qh, tag));
                }
                seat.pointer = Some(p);
                changed = true;
            } else if want_ptr && demand.overlay_pointer {
                if let Some(p) = &seat.pointer {
                    if seat.shape.is_none()
                        && let Some(m) = &self.cursor_shapes
                    {
                        seat.shape = Some(m.get_pointer(p, qh, tag));
                        changed = true;
                    }
                    if seat.pinch_gesture.is_none()
                        && let Some(m) = &self.pointer_gestures
                    {
                        seat.pinch_gesture = Some(m.get_pinch_gesture(p, qh, tag));
                        changed = true;
                    }
                }
            } else if !demand.overlay_pointer {
                if let Some(s) = seat.shape.take() {
                    s.destroy();
                    changed = true;
                }
                if let Some(pg) = seat.pinch_gesture.take() {
                    pg.destroy();
                    reset_pinch = seat.pinch_focus.take();
                    changed = true;
                }
            }

            if want_touch && seat.touch.is_none() {
                seat.touch = Some(seat.seat.get_touch(qh, tag));
                changed = true;
            }
            if demand.pointer && seat.tablet_seat.is_none() {
                if let Some(mgr) = &self.tablet_manager {
                    seat.tablet_seat = Some(TabletSeatSlot::new(mgr.get_tablet_seat(&seat.seat, qh, tag)));
                    changed = true;
                }
            } else if demand.pointer
                && let Some(ts) = seat.tablet_seat.as_mut()
            {
                changed |= ts.sync_cursor_shapes(
                    demand.overlay_pointer,
                    self.cursor_shapes.as_ref(),
                    qh,
                    tag,
                );
            } else if !demand.pointer
                && let Some(ts) = seat.tablet_seat.take()
            {
                ts.destroy();
                changed = true;
            }
            if want_kbd && seat.keyboard.is_none() {
                seat.keyboard = Some(seat.seat.get_keyboard(qh, tag));
                changed = true;
            }
            if demand.keys && seat.text_input.is_none() {
                if let Some(mgr) = &self.text_input_manager {
                    seat.text_input = Some(mgr.get_text_input(&seat.seat, qh, tag));
                    changed = true;
                }
            } else if !demand.keys && let Some(ti) = seat.text_input.take() {
                ti.destroy();
                seat.text_input_surface = None;
                seat.text_input_enabled = false;
                changed = true;
            }

            let mut released_pointer = false;
            if !want_ptr && let Some(p) = seat.pointer.take() {
                if let Some(pg) = seat.pinch_gesture.take() { pg.destroy(); }
                if let Some(s) = seat.shape.take() { s.destroy(); }
                release_or_destroy(conn, p, 3, WlPointer::release);
                seat.pointer_focus = None;
                seat.pinch_focus = None;
                released_pointer = true;
                changed = true;
            }
            let mut released_touch = false;
            if !want_touch && let Some(t) = seat.touch.take() {
                release_or_destroy(conn, t, 3, WlTouch::release);
                seat.touch_owners.clear();
                released_touch = true;
                changed = true;
            }
            let mut released_keyboard = false;
            if !want_kbd && let Some(k) = seat.keyboard.take() {
                release_or_destroy(conn, k, 3, WlKeyboard::release);
                seat.keymap_src = None;
                seat.mod_state = None;
                seat.repeat_info = None;
                seat.keyboard_focus = None;
                seat.keyboard_notified.clear();
                released_keyboard = true;
                changed = true;
            }
            (released_pointer, released_touch, released_keyboard, reset_pinch, changed)
        };

        if changed {
            self.needs_flush = true;
        }
        if let Some(token) = reset_pinch {
            self.push_event(token, RoutedSeatEvent::PinchReset);
        }
        if (released_pointer || released_touch) && demand.pointer {
            let reset_dnd = !self.has_any_pointer_or_touch();
            for slot in self.surfaces.values_mut() {
                if !slot.need_pointer() { continue; }
                if released_pointer {
                    slot.push(RoutedSeatEvent::PointerGone { seat: seat_name, reset_dnd });
                }
                if released_touch {
                    slot.push(RoutedSeatEvent::TouchGone { seat: seat_name, reset_dnd });
                }
            }
        }
        if released_keyboard && demand.keys {
            let remaining_keyboard = self.has_any_keyboard();
            for slot in self.surfaces.values_mut() {
                if slot.want_keys {
                    slot.push(RoutedSeatEvent::KeyboardGone { seat: seat_name, remaining_keyboard });
                }
            }
        }
    }
}

impl SeatRouter {
    #[doc(hidden)] pub fn apply_registry_events(
        &mut self,
        conn: &Connection,
        events: Vec<SeatRegistryEvent>,
        serial_out: &mut Vec<WaylandSerialEvent>,
    ) {
        let qh = self.queue.handle();
        let demand = self.state.demand();
        for event in events {
            match event {
                SeatRegistryEvent::Bound { name, seat } => {
                    if let Some(old) = self.state.seats.insert(name, SeatSlot::new(seat)) {
                        release_seat_slot(conn, old);
                    }
                    self.state.serial_events.push(WaylandSerialEvent::SeatAdded { seat: name });
                    self.state.reconcile_seat(name, demand, conn, &qh);
                }
                SeatRegistryEvent::Removed { name } => self.remove_seat(conn, name),
                SeatRegistryEvent::ClearCursorShapes => self.state.cursor_shapes = None,
                SeatRegistryEvent::ClearPointerGestures => self.state.pointer_gestures = None,
                SeatRegistryEvent::ClearTabletManager => self.state.tablet_manager = None,
                SeatRegistryEvent::ClearTextInputManager => self.state.text_input_manager = None,
            }
        }
        self.flush_if_needed();
        serial_out.append(&mut self.state.serial_events);
    }

    fn remove_seat(&mut self, conn: &Connection, name: u32) {
        let Some(old) = self.state.seats.remove(&name) else {
            return;
        };
        let had_tablet_focus = old.tablet_seat.as_ref().is_some_and(TabletSeatSlot::has_any_focus);
        let (had_ptr, had_touch, had_kbd) = (
            old.pointer.is_some() || had_tablet_focus,
            old.touch.is_some(),
            old.keyboard.is_some(),
        );
        let ti_owner = old.text_input_surface;
        release_seat_slot(conn, old);
        self.state.needs_flush = true;
        self.state.serial_events.push(WaylandSerialEvent::SeatRemoved { seat: name });
        let reset_dnd = !self.state.has_any_pointer_or_touch();
        let remaining_keyboard = self.state.has_any_keyboard();
        for slot in self.state.surfaces.values_mut() {
            if slot.need_pointer() {
                if had_ptr {
                    slot.push(RoutedSeatEvent::PointerGone { seat: name, reset_dnd });
                }
                if had_touch {
                    slot.push(RoutedSeatEvent::TouchGone { seat: name, reset_dnd });
                }
            }
            if slot.want_keys && had_kbd {
                slot.push(RoutedSeatEvent::KeyboardGone { seat: name, remaining_keyboard });
            }
        }
        if let Some(owner) = ti_owner {
            self.state.push_event(owner, RoutedSeatEvent::TextInputGone { seat: name });
        }
    }

    #[doc(hidden)] pub fn release_all(&mut self, conn: &Connection) {
        let _ = self.drain_queue();
        let seats: Vec<SeatSlot> = self.state.seats.drain().map(|(_, s)| s).collect();
        for seat in seats {
            release_seat_slot(conn, seat);
        }
        self.state.surfaces.clear();
        self.state.surface_owners.clear();
        self.state.cursor_shapes = None;
        self.state.pointer_gestures = None;
        self.state.tablet_manager = None;
        self.state.text_input_manager = None;
        self.state.serial_events.clear();
        self.state.needs_flush = false;
        let _ = self.drain_queue();
        self.queue.flush().ok();
    }

    #[doc(hidden)] pub fn forget_dead(&mut self) {
        for (_, seat) in self.state.seats.drain() {
            std::mem::forget(seat.text_input);
            std::mem::forget(seat.pinch_gesture);
            std::mem::forget(seat.shape);
            std::mem::forget(seat.pointer);
            std::mem::forget(seat.touch);
            if let Some(ts) = seat.tablet_seat {
                ts.forget_dead();
            }
            std::mem::forget(seat.keyboard);
            std::mem::forget(seat.seat);
        }
        for (_, slot) in self.state.surfaces.drain() {
            std::mem::forget(slot.main_surface);
            for (_, surf, _) in slot.catchers {
                std::mem::forget(surf);
            }
        }
        for (_, owner) in self.state.surface_owners.drain() {
            std::mem::forget(owner.surface);
        }
        std::mem::forget(self.state.cursor_shapes.take());
        std::mem::forget(self.state.pointer_gestures.take());
        std::mem::forget(self.state.tablet_manager.take());
        std::mem::forget(self.state.text_input_manager.take());
        self.state.serial_events.clear();
    }
}

fn release_or_destroy<P: Proxy>(conn: &Connection, proxy: P, min_ver: u32, release: fn(&P)) {
    if proxy.version() >= min_ver {
        release(&proxy);
    } else {
        conn.backend().destroy_object(&proxy.id()).ok();
    }
}

fn release_seat_slot(conn: &Connection, mut seat: SeatSlot) {
    if let Some(ti) = seat.text_input.take() { ti.destroy(); }
    if let Some(pg) = seat.pinch_gesture.take() { pg.destroy(); }
    if let Some(s) = seat.shape.take() { s.destroy(); }
    if let Some(p) = seat.pointer.take() { release_or_destroy(conn, p, 3, WlPointer::release); }
    if let Some(ts) = seat.tablet_seat.take() { ts.destroy(); }
    if let Some(t) = seat.touch.take() { release_or_destroy(conn, t, 3, WlTouch::release); }
    if let Some(k) = seat.keyboard.take() { release_or_destroy(conn, k, 3, WlKeyboard::release); }
    release_or_destroy(conn, seat.seat, 5, WlSeat::release);
}

#[doc(hidden)] pub fn forget_dead_registry_events(events: Vec<SeatRegistryEvent>) {
    for ev in events {
        if let SeatRegistryEvent::Bound { seat, .. } = ev {
            std::mem::forget(seat);
        }
    }
}

#[doc(hidden)] pub fn flush_serial_events(display: usize, events: Vec<WaylandSerialEvent>) {
    if display == 0 {
        return;
    }
    for event in events {
        rw_wayland::record_live_serial_event(display, event);
    }
}
