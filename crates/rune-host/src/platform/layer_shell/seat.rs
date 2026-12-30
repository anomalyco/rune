//! Shared per-display Wayland `wl_seat` router for layer-shell surfaces.
//!
//! Binds at most one `wl_seat` (v1..=8) per advertised compositor seat global on demand and keeps
//! at most one `wl_pointer`, `wl_touch`, `wl_keyboard`, `zwp_text_input_v3`,
//! `wp_cursor_shape_device_v1`, and `zwp_pointer_gesture_pinch_v1` per seat across all registered
//! [`super::LayerSurface`]s, routing events strictly by the entered surface in `O(1)`.
//!
//! All queued [`RoutedSeatEvent`]s are `Send + Sync`; `!Send` libxkbcommon state stays strictly on
//! each surface's UI thread.

mod dispatch;
mod reconcile;
mod tablet;
mod types;

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rune_core::fx::FxHashMap;
use rune_wayland::protocol::wl_seat::WlSeat;
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use rune_wayland::wp::pointer_gestures::zv1::client::zwp_pointer_gestures_v1::ZwpPointerGesturesV1;
use rune_wayland::wp::tablet::zv2::client::zwp_tablet_manager_v2::ZwpTabletManagerV2;
use rune_wayland::wp::text_input::zv3::client::zwp_text_input_manager_v3::ZwpTextInputManagerV3;
use rune_wayland::{Connection, DispatchError, EventQueue, Proxy};
use winit::platform::wayland::WaylandSerialEvent;

use crate::platform::layer_shell_machine::text_input as text_input_machine;
use super::{shape, text_input};
#[doc(hidden)] pub use reconcile::{flush_serial_events, forget_dead_registry_events};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use types::SeatDeviceIds;
#[doc(hidden)] pub use types::{
    KeyPressState, PointerTarget, RoutedSeatEvent, SeatGlobal, SeatManagers, SeatRegistryEvent,
    SurfaceToken,
};
use types::{SeatDemand, SeatSlot, SurfaceOwner, SurfaceSlot, SurfaceTarget, SurfaceTargetKind};

/// Dispatch state for [`SeatRouter`]'s shared `EventQueue`.
#[derive(Default)]
#[doc(hidden)] pub struct SeatRouterState {
    next_token: u64,
    pub(super) seats: FxHashMap<u32, SeatSlot>,
    pub(super) surfaces: FxHashMap<SurfaceToken, SurfaceSlot>,
    pub(super) surface_owners: FxHashMap<u32, SurfaceOwner>,
    pub(super) cursor_shapes: Option<WpCursorShapeManagerV1>,
    pub(super) pointer_gestures: Option<ZwpPointerGesturesV1>,
    pub(super) tablet_manager: Option<ZwpTabletManagerV2>,
    pub(super) text_input_manager: Option<ZwpTextInputManagerV3>,
    pub(super) serial_events: Vec<WaylandSerialEvent>,
    pub(super) needs_flush: bool,
}

impl SeatRouterState {
    pub(super) fn push_event(&mut self, token: SurfaceToken, event: RoutedSeatEvent) {
        if let Some(slot) = self.surfaces.get_mut(&token) {
            slot.push(event);
        }
    }

    pub(super) fn resolve_surface(&self, surface: &WlSurface) -> Option<SurfaceTarget> {
        let owner = self.surface_owners.get(&surface.id().protocol_id())?;
        (&owner.surface == surface).then_some(owner.target)
    }

    pub(super) fn wants_pointer(&self, target: SurfaceTarget) -> bool {
        self.surfaces.get(&target.token).is_some_and(|slot| match target.kind {
            SurfaceTargetKind::Overlay => slot.want_overlay_pointer,
            SurfaceTargetKind::Catcher(_) => slot.want_catcher_pointer,
        })
    }

    pub(super) fn overlay_pointer_focus(&self, seat_name: u32) -> Option<SurfaceToken> {
        match self.seats.get(&seat_name)?.pointer_focus {
            Some((SurfaceTarget { token, kind: SurfaceTargetKind::Overlay }, _)) => Some(token),
            _ => None,
        }
    }

    pub(super) fn demand(&self) -> SeatDemand {
        let mut out = SeatDemand { pointer: false, overlay_pointer: false, keys: false };
        for slot in self.surfaces.values() {
            out.overlay_pointer |= slot.want_overlay_pointer;
            out.pointer |= slot.need_pointer();
            out.keys |= slot.want_keys;
        }
        out
    }

    pub(super) fn has_any_pointer_or_touch(&self) -> bool {
        self.seats
            .values()
            .any(|s| s.pointer.is_some() || s.touch.is_some() || s.tablet_seat.is_some())
    }

    pub(super) fn has_any_keyboard(&self) -> bool {
        self.seats.values().any(|s| s.keyboard.is_some())
    }

    fn seed_keyboard_state(&mut self, token: SurfaceToken) {
        let mut seat_names: Vec<u32> = self.seats.keys().copied().collect();
        rune_core::sort::sort_u32(&mut seat_names);
        let mut seeds = Vec::new();
        for name in seat_names {
            let Some(seat) = self.seats.get(&name) else { continue };
            if let Some(km) = &seat.keymap_src {
                seeds.push(RoutedSeatEvent::KeyboardKeymap { seat: name, map: Arc::clone(km) });
            }
            if let Some(mods) = seat.mod_state {
                seeds.push(RoutedSeatEvent::KeyboardModifiers { seat: name, mods });
            }
            if let Some((rate, delay_ms)) = seat.repeat_info {
                seeds.push(RoutedSeatEvent::KeyboardRepeatInfo { seat: name, rate, delay_ms });
            }
        }
        if let Some(slot) = self.surfaces.get_mut(&token) {
            for ev in seeds {
                slot.push(ev);
            }
        }
    }
}

/// Per-display owner of the shared `wl_seat` `EventQueue` and routing tables.
#[doc(hidden)] pub struct SeatRouter {
    pub(super) queue: EventQueue<SeatRouterState>,
    pub(super) state: SeatRouterState,
}

impl SeatRouter {
    #[doc(hidden)] pub fn new(queue: EventQueue<SeatRouterState>) -> Self {
        Self { queue, state: SeatRouterState::default() }
    }

    pub(super) fn drain_queue(&mut self) -> (usize, Option<DispatchError>) {
        let mut total_moved = 0usize;
        loop {
            let (moved, res) = self.queue.dispatch_pending_with_moved(&mut self.state);
            total_moved += moved;
            match res {
                Ok(_) => return (total_moved, None),
                Err(DispatchError::BadMessage { .. }) => {}
                Err(err) => return (total_moved, Some(err)),
            }
        }
    }

    pub(super) fn flush_if_needed(&mut self) {
        if std::mem::take(&mut self.state.needs_flush) {
            self.queue.flush().ok();
        }
    }

    fn merge_managers(&mut self, managers: SeatManagers) {
        if let Some(m) = managers.cursor_shapes { self.state.cursor_shapes = Some(m); }
        if let Some(m) = managers.pointer_gestures { self.state.pointer_gestures = Some(m); }
        if let Some(m) = managers.tablet_manager { self.state.tablet_manager = Some(m); }
        if let Some(m) = managers.text_input { self.state.text_input_manager = Some(m); }
    }

    fn reconcile_all(&mut self, conn: &Connection) {
        let demand = self.state.demand();
        let qh = self.queue.handle();
        let names: Vec<u32> = self.state.seats.keys().copied().collect();
        for name in names {
            self.state.reconcile_seat(name, demand, conn, &qh);
        }
        self.flush_if_needed();
    }

    #[doc(hidden)] pub fn register_surface(
        &mut self,
        conn: &Connection,
        surface: WlSurface,
        want_overlay_pointer: bool,
        want_keys: bool,
        managers: SeatManagers,
    ) -> (SurfaceToken, Arc<AtomicBool>) {
        self.state.next_token = self.state.next_token.wrapping_add(1).max(1);
        let token = SurfaceToken(self.state.next_token);
        let main_id = surface.id().protocol_id();
        let pending = Arc::new(AtomicBool::new(false));
        self.state.surface_owners.insert(
            main_id,
            SurfaceOwner {
                surface: surface.clone(),
                target: SurfaceTarget { token, kind: SurfaceTargetKind::Overlay },
            },
        );
        self.state.surfaces.insert(
            token,
            SurfaceSlot {
                main_surface: surface,
                main_id,
                catchers: Vec::new(),
                want_overlay_pointer,
                want_catcher_pointer: false,
                want_keys,
                pending: Arc::clone(&pending),
                inbox: VecDeque::new(),
            },
        );
        self.merge_managers(managers);
        self.reconcile_all(conn);
        if want_keys {
            self.state.seed_keyboard_state(token);
        }
        (token, pending)
    }

    #[doc(hidden)] pub fn update_surface(
        &mut self,
        conn: &Connection,
        token: SurfaceToken,
        want_overlay_pointer: bool,
        want_catcher_pointer: bool,
        want_keys: bool,
        catchers: Option<Vec<(WlSurface, u32)>>,
        managers: SeatManagers,
    ) {
        let Some(slot) = self.state.surfaces.get_mut(&token) else { return };
        let lost_overlay = slot.want_overlay_pointer && !want_overlay_pointer;
        slot.want_overlay_pointer = want_overlay_pointer;
        slot.want_catcher_pointer = want_catcher_pointer;
        slot.want_keys = want_keys;
        if let Some(next_catchers) = catchers {
            for (cid, _, _) in slot.catchers.drain(..) {
                if self.state.surface_owners.get(&cid).is_some_and(|o| o.target.token == token) {
                    self.state.surface_owners.remove(&cid);
                }
            }
            for (surf, output_id) in next_catchers {
                let cid = surf.id().protocol_id();
                self.state.surface_owners.insert(
                    cid,
                    SurfaceOwner {
                        surface: surf.clone(),
                        target: SurfaceTarget { token, kind: SurfaceTargetKind::Catcher(output_id) },
                    },
                );
                slot.catchers.push((cid, surf, output_id));
            }
            let live_outputs: Vec<u32> = slot.catchers.iter().map(|(_, _, out)| *out).collect();
            for seat in self.state.seats.values_mut() {
                if matches!(seat.pointer_focus, Some((SurfaceTarget { token: t, kind: SurfaceTargetKind::Catcher(o) }, _)) if t == token && !live_outputs.contains(&o)) {
                    seat.pointer_focus = None;
                }
                seat.touch_owners.retain(|_, tgt| {
                    !(tgt.token == token && matches!(tgt.kind, SurfaceTargetKind::Catcher(o) if !live_outputs.contains(&o)))
                });
                if let Some(ts) = seat.tablet_seat.as_mut() {
                    ts.clear_focus_where(|tgt| {
                        tgt.token == token
                            && matches!(tgt.kind, SurfaceTargetKind::Catcher(o) if !live_outputs.contains(&o))
                    });
                }
            }
        }
        if lost_overlay {
            for seat in self.state.seats.values_mut() {
                if matches!(seat.pointer_focus, Some((SurfaceTarget { token: t, kind: SurfaceTargetKind::Overlay }, _)) if t == token) {
                    seat.pointer_focus = None;
                }
                if let Some(ts) = seat.tablet_seat.as_mut() {
                    ts.clear_focus_where(|tgt| {
                        tgt.token == token && tgt.kind == SurfaceTargetKind::Overlay
                    });
                }
                if seat.pinch_focus == Some(token) {
                    seat.pinch_focus = None;
                }
            }
        }
        self.merge_managers(managers);
        self.reconcile_all(conn);
    }

    fn detach_focus(&mut self, token: SurfaceToken, send_wire: bool) {
        for seat in self.state.seats.values_mut() {
            if seat.pointer_focus.is_some_and(|(t, _)| t.token == token) { seat.pointer_focus = None; }
            if seat.pinch_focus == Some(token) { seat.pinch_focus = None; }
            seat.touch_owners.retain(|_, t| t.token != token);
            if let Some(ts) = seat.tablet_seat.as_mut() {
                ts.clear_focus_where(|t| t.token == token);
            }
            if seat.keyboard_focus == Some(token) { seat.keyboard_focus = None; }
            seat.keyboard_notified.remove(&token);
            if seat.text_input_surface == Some(token) {
                seat.text_input_surface = None;
                if std::mem::take(&mut seat.text_input_enabled)
                    && send_wire
                    && let Some(ti) = &seat.text_input
                {
                    ti.disable();
                    ti.commit();
                    self.state.needs_flush = true;
                }
            }
        }
    }

    #[doc(hidden)] pub fn unregister_surface(&mut self, conn: &Connection, token: SurfaceToken) {
        let Some(slot) = self.state.surfaces.remove(&token) else { return };
        slot.pending.store(false, Ordering::Release);
        for cid in std::iter::once(slot.main_id).chain(slot.catchers.iter().map(|(id, _, _)| *id)) {
            if self.state.surface_owners.get(&cid).is_some_and(|o| o.target.token == token) {
                self.state.surface_owners.remove(&cid);
            }
        }
        self.detach_focus(token, true);
        self.reconcile_all(conn);
    }

    #[doc(hidden)] pub fn unregister_surface_dead(&mut self, token: SurfaceToken) {
        let Some(slot) = self.state.surfaces.remove(&token) else { return };
        slot.pending.store(false, Ordering::Release);
        if self.state.surface_owners.get(&slot.main_id).is_some_and(|o| o.target.token == token) {
            std::mem::forget(self.state.surface_owners.remove(&slot.main_id));
        }
        for (cid, surf, _) in slot.catchers {
            if self.state.surface_owners.get(&cid).is_some_and(|o| o.target.token == token) {
                std::mem::forget(self.state.surface_owners.remove(&cid));
            }
            std::mem::forget(surf);
        }
        std::mem::forget(slot.main_surface);
        self.detach_focus(token, false);
    }

    #[doc(hidden)] pub fn pump_and_take(
        &mut self,
        drain_wire: bool,
        token: SurfaceToken,
        serial_out: &mut Vec<WaylandSerialEvent>,
    ) -> (VecDeque<RoutedSeatEvent>, usize, Option<DispatchError>) {
        let (moved, err) = if drain_wire {
            let (moved, err) = self.drain_queue();
            if err.is_none() { self.flush_if_needed(); }
            (moved, err)
        } else {
            (0, None)
        };
        let mut inbox = VecDeque::new();
        if let Some(slot) = self.state.surfaces.get_mut(&token) {
            slot.pending.store(false, Ordering::Release);
            std::mem::swap(&mut inbox, &mut slot.inbox);
        }
        serial_out.append(&mut self.state.serial_events);
        (inbox, moved, err)
    }

    #[doc(hidden)] pub fn drain_wire_only(
        &mut self,
        serial_out: &mut Vec<WaylandSerialEvent>,
    ) -> (usize, Option<DispatchError>) {
        let (moved, err) = self.drain_queue();
        if err.is_none() { self.flush_if_needed(); }
        serial_out.append(&mut self.state.serial_events);
        (moved, err)
    }

    #[doc(hidden)] pub fn primary_seat(&self) -> Option<WlSeat> {
        self.state.seats.iter().min_by_key(|(name, _)| *name).map(|(_, s)| s.seat.clone())
    }

    #[doc(hidden)] pub fn seat_by_name(&self, name: u32) -> Option<WlSeat> {
        self.state.seats.get(&name).map(|s| s.seat.clone())
    }

    #[doc(hidden)] pub fn has_text_input(&self) -> bool {
        self.state.seats.values().any(|s| s.text_input.is_some())
    }

    #[doc(hidden)] pub fn set_pointer_cursor(
        &self,
        token: SurfaceToken,
        seat_name: u32,
        serial: u32,
        want: crate::el::Cursor,
    ) -> bool {
        let Some(seat) = self.state.seats.get(&seat_name) else { return false };
        let expected = SurfaceTarget { token, kind: SurfaceTargetKind::Overlay };
        if seat.pointer_focus == Some((expected, serial)) {
            let Some(pointer) = &seat.pointer else { return false };
            match (want, &seat.shape) {
                (crate::el::Cursor::Hidden, _) => pointer.set_cursor(serial, None, 0, 0),
                (want, Some(device)) => device.set_shape(serial, shape(want)),
                (_, None) => return false,
            }
            return true;
        }
        seat.tablet_seat.as_ref().is_some_and(|ts| ts.set_cursor(expected, serial, want))
    }

    #[doc(hidden)] pub fn apply_text_input_effects(
        &mut self,
        token: SurfaceToken,
        seat_name: u32,
        effects: &[text_input_machine::Effect],
    ) -> bool {
        let Some(seat) = self.state.seats.get_mut(&seat_name) else { return false };
        if seat.text_input_surface != Some(token) { return false; }
        let Some(ti) = &seat.text_input else { return false };
        let mut sent = false;
        for effect in effects {
            if text_input::apply_wire(ti, effect) {
                sent = true;
                match effect {
                    text_input_machine::Effect::Enable => seat.text_input_enabled = true,
                    text_input_machine::Effect::Disable => seat.text_input_enabled = false,
                    _ => {}
                }
            }
        }
        sent
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn primary_device_ids(&self) -> Option<SeatDeviceIds> {
        self.state.seats.iter().min_by_key(|(name, _)| *name).map(|(_, s)| s.device_ids())
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn seat_device_ids(&self, name: u32) -> Option<SeatDeviceIds> {
        self.state.seats.get(&name).map(SeatSlot::device_ids)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn append_object_data(
        &self,
        out: &mut Vec<(&'static str, std::sync::Weak<dyn rune_wayland::backend::ObjectData>)>,
    ) {
        for seat in self.state.seats.values() {
            if let Some(d) = seat.seat.object_data() {
                out.push(("wl_seat", Arc::downgrade(d)));
            }
        }
    }
}
