//! Shared `wl_seat` lazy binding, registration, and dispatch bridge methods on [`SharedGlobals`].

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rune_wayland::DispatchError;
use rune_wayland::protocol::wl_seat::WlSeat;
use rune_wayland::protocol::wl_surface::WlSurface;

use crate::platform::layer_shell_machine::text_input as text_input_machine;
use super::super::seat::{
    self, RoutedSeatEvent, SeatGlobal, SeatManagers, SeatRegistryEvent, SurfaceToken,
};
use super::SharedGlobals;

impl SharedGlobals {
    fn fetch_seat_managers(
        &self,
        want_overlay_pointer: bool,
        want_catcher_pointer: bool,
        want_keys: bool,
    ) -> SeatManagers {
        if self.is_dead() {
            return SeatManagers::default();
        }
        SeatManagers {
            cursor_shapes: want_overlay_pointer.then(|| self.cursor_shape_manager()).flatten(),
            pointer_gestures: want_overlay_pointer.then(|| self.pointer_gestures()).flatten(),
            tablet_manager: (want_overlay_pointer || want_catcher_pointer)
                .then(|| self.tablet_manager())
                .flatten(),
            text_input: want_keys.then(|| self.text_input_manager()).flatten(),
        }
    }

    /// Lazily binds every currently advertised `wl_seat` global (up to v8) onto the shared
    /// `SeatRouter` queue and enables auto-binding of seats announced later.
    fn ensure_seats_bound(&self) {
        if self.is_dead() {
            return;
        }
        let mut serials = Vec::new();
        {
            let mut guard = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let inner = &mut *guard;
            self.drain_globals_queue(inner);
            if !self.is_dead() && !inner.state.bind_all_seats {
                inner.state.bind_all_seats = true;
                if let Some(globals) = inner.globals.as_ref() {
                    let missing: Vec<(u32, u32)> = globals.contents().with_list(|list| {
                        list.iter()
                            .filter(|g| {
                                g.interface == "wl_seat"
                                    && g.version >= 1
                                    && !inner.state.bound_seat_names.contains(&g.name)
                            })
                            .map(|g| (g.name, g.version.min(8)))
                            .collect()
                    });
                    let mut bound_any = false;
                    for (name, version) in missing {
                        let seat = globals.registry().bind::<WlSeat, _, _>(
                            name,
                            version,
                            &self.seat_qh,
                            SeatGlobal(name),
                        );
                        inner.state.bound_seat_names.insert(name);
                        inner.state.pending_seat_events.push(SeatRegistryEvent::Bound { name, seat });
                        bound_any = true;
                    }
                    if bound_any {
                        inner.queue.flush().ok();
                    }
                }
            }
            let pending = std::mem::take(&mut inner.state.pending_seat_events);
            self.seat_registry_dirty.store(false, Ordering::Release);
            if !pending.is_empty() {
                if self.is_dead() {
                    seat::forget_dead_registry_events(pending);
                    return;
                }
                let mut router = self.seats.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                router.apply_registry_events(&self.conn, pending, &mut serials);
            }
        }
        seat::flush_serial_events(self.display, serials);
    }

    /// Returns the shared primary `wl_seat` (lowest registry global name), binding seats lazily
    /// on first demand.
    #[doc(hidden)] pub fn primary_seat(&self) -> Option<WlSeat> {
        self.ensure_seats_bound();
        self.seats.lock().unwrap_or_else(std::sync::PoisonError::into_inner).primary_seat()
    }

    /// Returns the already-bound primary `wl_seat` without triggering a lazy bind.
    #[doc(hidden)] pub fn bound_primary_seat(&self) -> Option<WlSeat> {
        self.flush_globals_queue();
        self.seats.lock().unwrap_or_else(std::sync::PoisonError::into_inner).primary_seat()
    }

    /// Returns the shared `wl_seat` for registry `global_name`, if currently bound.
    #[doc(hidden)] pub fn seat_by_name(&self, name: u32) -> Option<WlSeat> {
        self.sync_seat_registry();
        self.seats.lock().unwrap_or_else(std::sync::PoisonError::into_inner).seat_by_name(name)
    }

    /// Registers one `LayerSurface` with the shared `SeatRouter`, binding seats only when it
    /// demands pointer or keyboard input.
    #[doc(hidden)] pub fn register_seat_surface(
        &self,
        surface: WlSurface,
        want_overlay_pointer: bool,
        want_keys: bool,
    ) -> (SurfaceToken, Arc<AtomicBool>) {
        if self.is_dead() {
            return (SurfaceToken(0), Arc::new(AtomicBool::new(false)));
        }
        let managers = self.fetch_seat_managers(want_overlay_pointer, false, want_keys);
        if want_overlay_pointer || want_keys {
            self.ensure_seats_bound();
        } else {
            self.sync_seat_registry();
        }
        if self.is_dead() {
            return (SurfaceToken(0), Arc::new(AtomicBool::new(false)));
        }
        let mut router = self.seats.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        router.register_surface(&self.conn, surface, want_overlay_pointer, want_keys, managers)
    }

    /// Updates a registered `LayerSurface`'s demand flags and optional catcher surface list.
    #[doc(hidden)] pub fn update_seat_surface(
        &self,
        token: SurfaceToken,
        want_overlay_pointer: bool,
        want_catcher_pointer: bool,
        want_keys: bool,
        catchers: Option<Vec<(WlSurface, u32)>>,
    ) {
        if token.0 == 0 || self.is_dead() {
            return;
        }
        let managers =
            self.fetch_seat_managers(want_overlay_pointer, want_catcher_pointer, want_keys);
        if want_overlay_pointer || want_catcher_pointer || want_keys {
            self.ensure_seats_bound();
        } else {
            self.sync_seat_registry();
        }
        if self.is_dead() {
            return;
        }
        let mut router = self.seats.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        router.update_surface(
            &self.conn,
            token,
            want_overlay_pointer,
            want_catcher_pointer,
            want_keys,
            catchers,
            managers,
        );
    }

    /// Unregisters a `LayerSurface`, clearing focus/IME state and releasing shared child devices
    /// whose aggregate refcount dropped to zero.
    #[doc(hidden)] pub fn unregister_seat_surface(&self, token: SurfaceToken) {
        if token.0 == 0 {
            return;
        }
        if self.is_dead() {
            self.seats
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .unregister_surface_dead(token);
            return;
        }
        self.sync_seat_registry();
        self.seats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .unregister_surface(&self.conn, token);
    }

    /// Dispatches the shared seat queue when dirty and takes `token`'s pending routed inbox.
    #[doc(hidden)] pub fn pump_seat_events(
        &self,
        token: SurfaceToken,
        pending: &AtomicBool,
    ) -> (VecDeque<RoutedSeatEvent>, Option<DispatchError>) {
        if self.is_dead() {
            pending.store(false, Ordering::Release);
            return (VecDeque::new(), None);
        }
        self.sync_seat_registry();
        if !self.seat_dirty.load(Ordering::Acquire) && !pending.load(Ordering::Acquire) {
            return (VecDeque::new(), None);
        }
        let mut serials = Vec::new();
        let (inbox, moved, err) = {
            let mut router = self.seats.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            // Clear `seat_dirty` strictly under `seats` right before dispatching so a concurrent
            // peer drain occurring during `dispatch_pending` stays `true` for the next poll.
            let drain_wire = self.seat_dirty.swap(false, Ordering::AcqRel);
            router.pump_and_take(drain_wire, token, &mut serials)
        };
        if moved > 0 {
            self.globals_dirty.store(true, Ordering::Release);
            self.drain_tracker.note_inner_drain(moved);
        }
        seat::flush_serial_events(self.display, serials);
        (inbox, err)
    }

    /// Drains the shared seat queue without consuming any surface's inbox (used before teardown so
    /// queued `wl_keyboard.keymap` fds are always read and closed).
    #[doc(hidden)] pub fn drain_seat_queue(&self) {
        if self.is_dead() {
            return;
        }
        let mut serials = Vec::new();
        let (moved, _err) = {
            let mut router = self.seats.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = self.seat_dirty.swap(false, Ordering::AcqRel);
            router.drain_wire_only(&mut serials)
        };
        if moved > 0 {
            self.globals_dirty.store(true, Ordering::Release);
            self.drain_tracker.note_inner_drain(moved);
        }
        seat::flush_serial_events(self.display, serials);
    }

    /// Sets the pointer cursor iff `seat_name`'s pointer focus still matches `(token, serial)`.
    #[doc(hidden)] pub fn set_pointer_cursor(
        &self,
        token: SurfaceToken,
        seat_name: u32,
        serial: u32,
        want: crate::el::Cursor,
    ) -> bool {
        if self.is_dead() {
            return false;
        }
        self.seats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_pointer_cursor(token, seat_name, serial, want)
    }

    /// True while at least one shared seat holds a bound `zwp_text_input_v3`.
    #[doc(hidden)] pub fn has_text_input(&self) -> bool {
        self.seats.lock().unwrap_or_else(std::sync::PoisonError::into_inner).has_text_input()
    }

    /// Applies `zwp_text_input_v3` wire effects iff `seat_name`'s text-input surface is `token`.
    #[doc(hidden)] pub fn apply_text_input_effects(
        &self,
        token: SurfaceToken,
        seat_name: u32,
        effects: &[text_input_machine::Effect],
    ) -> bool {
        if self.is_dead() {
            return false;
        }
        self.seats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .apply_text_input_effects(token, seat_name, effects)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn primary_seat_device_ids(&self) -> Option<seat::SeatDeviceIds> {
        self.seats.lock().unwrap_or_else(std::sync::PoisonError::into_inner).primary_device_ids()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn seat_device_ids(&self, name: u32) -> Option<seat::SeatDeviceIds> {
        self.seats.lock().unwrap_or_else(std::sync::PoisonError::into_inner).seat_device_ids(name)
    }
}
