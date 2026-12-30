//! Wayland wire driver bridging `rune::app_drag` across windows over the display's shared
//! `wl_data_device` using a private, process-scoped `wl_data_source` MIME offer.
//!
//! Rune-to-Rune drags use zero pipe I/O: incoming offers matching this controller's active private
//! MIME are accepted directly without `wl_data_offer.receive`. When the source element also carries
//! `El::drag_out`, its external MIME offers are advertised alongside the private token on the same
//! `wl_data_source` so drops onto external apps work both side-by-side and across `Alt+Tab`;
//! matching `wl_data_source.send` requests stream lazily off-thread, while private or unmatched
//! MIME requests immediately close the pipe descriptor with 0-byte EOF.

use std::os::fd::OwnedFd;
use std::sync::mpsc;

use rune_core::fx::FxHashMap;
use rune_wayland::backend::ObjectId;
use rune_wayland::protocol::wl_data_device_manager::DndAction;
use rune_wayland::protocol::wl_data_source::{self, WlDataSource};
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle, WEnum};

use super::super::app_drag::{
    self, AppDragStep, AppDragStepMap, Effect as AdEffect, Event as AdEvent, State as AdState,
    next_private_mime,
};
use super::super::machine::{Event, OfferId, OfferInfo, SelectedAction, SurfaceId, WindowToken};
use super::super::watch::{wayland_ids, wayland_surface_id};
use super::{CONTROLLERS, Controller, QueueState};
use rune_el::app_drag::AppDragId;
use crate::platform::wayland::drag_source::machine::MAX_CONCURRENT_WRITERS;
use crate::platform::wayland::drag_source::mime::OfferedMime;
use crate::platform::wayland::pipe_write::unix::ActiveWriter;
use crate::platform::wayland::serial;

/// User-data tag distinguishing a private `app_drag` `wl_data_source` from `drag_out` and
/// clipboard data sources on the same `QueueState`.
#[doc(hidden)] pub struct AppDragSource(AppDragId);

/// Dual `El::drag_out` MIME offers advertised alongside a private `app_drag` token.
#[doc(hidden)] pub struct ExternalAppDrag {
    #[doc(hidden)] pub offers: Vec<OfferedMime>,
    #[doc(hidden)] pub actions_mask: u32,
}

struct LiveExternalOffers {
    offers: Vec<OfferedMime>,
    writers: Vec<ActiveWriter>,
}

/// Per-display Wayland `app_drag` bridge state embedded inside `QueueState`.
#[doc(hidden)] pub struct AppDragWire {
    #[doc(hidden)] pub state: AdState,
    #[doc(hidden)] pub sources: FxHashMap<AppDragId, WlDataSource>,
    external: FxHashMap<AppDragId, LiveExternalOffers>,
    writer_done_tx: mpsc::Sender<(AppDragId, bool)>,
    writer_done_rx: mpsc::Receiver<(AppDragId, bool)>,
    #[doc(hidden)] pub steps: AppDragStepMap,
    /// Most recent `AppDragId` for which `start_drag` was attempted on this display so a cancelled
    /// or serial-less drag never retries on subsequent turns.
    last_attempted: Option<AppDragId>,
}

impl Default for AppDragWire {
    fn default() -> Self {
        let (writer_done_tx, writer_done_rx) = mpsc::channel();
        Self {
            state: AdState::default(),
            sources: FxHashMap::default(),
            external: FxHashMap::default(),
            writer_done_tx,
            writer_done_rx,
            steps: AppDragStepMap::default(),
            last_attempted: None,
        }
    }
}

impl AppDragWire {
    #[inline]
    #[doc(hidden)] pub fn is_active(&self) -> bool {
        self.state.is_active()
    }

    #[inline]
    #[doc(hidden)] pub fn has_pending_steps(&self) -> bool {
        self.steps.has_pending_steps()
    }

    #[inline]
    #[doc(hidden)] pub fn register(&mut self, surface: SurfaceId, token: WindowToken) {
        self.steps.register(surface, token);
    }

    #[inline]
    #[doc(hidden)] pub fn unregister_steps(&mut self, surface: SurfaceId, token: WindowToken) {
        let _ = self.steps.unregister(surface, token);
    }

    /// Forgets every live `WlDataSource` proxy without calling `libwayland-client` teardown
    /// after the foreign `wl_display` connection has failed or closed (#3776).
    #[doc(hidden)] pub fn abandon_dead_display(&mut self) {
        self.state = AdState::Idle;
        for (_, mut ext) in self.external.drain() {
            ActiveWriter::cancel_and_join_all(&mut ext.writers);
        }
        for (_, source) in self.sources.drain() {
            std::mem::forget(source);
        }
    }
}

/// Whether [`begin_app_drag`] is ready to start a fresh `wl_data_device.start_drag` for `drag_id`
/// on `window`, letting the caller evaluate a dual `El::drag_out` closure at most once per drag
/// without holding the per-display controller `RefCell` borrow across user code.
#[doc(hidden)] pub fn can_begin_app_drag(window: &winit::window::Window, drag_id: AppDragId) -> bool {
    let Some((display_ptr, surface_id)) = wayland_ids(window) else {
        return false;
    };
    let Some(captured) = serial::wire::latest_press(display_ptr, surface_id) else {
        return false;
    };
    CONTROLLERS
        .try_with(|map| {
            let map = map.borrow();
            let Some(c) = map.get(&display_ptr).filter(|c| !c.is_dead()) else {
                return false;
            };
            c.state.app_drag.last_attempted != Some(drag_id)
                && c.state.windows.token(surface_id).is_some()
                && !c.state.drag_source.is_active()
                && c.state.manager.is_some()
                && c.state.seats.contains_key(&captured.seat)
        })
        .unwrap_or(false)
}

/// Starts a Wayland `wl_data_source` drag for `drag_id` from `window` if not already attempted for
/// this `drag_id`, optionally advertising dual `El::drag_out` MIME offers alongside the private
/// in-process token. Silently falls back to same-window winit pointer events when off Wayland, no
/// controller/seat is bound, an OS `drag_out` is active, or no press/touch serial was captured for
/// `window`'s surface.
#[doc(hidden)] pub fn begin_app_drag(
    window: &winit::window::Window,
    drag_id: AppDragId,
    external: Option<ExternalAppDrag>,
) {
    let Some((display_ptr, surface_id, surface_obj_id)) = wayland_surface_id(window) else {
        return;
    };
    let _started = begin_app_drag_inner(display_ptr, surface_id, surface_obj_id, drag_id, external);
}

fn begin_app_drag_inner(
    display_ptr: usize,
    surface_id: SurfaceId,
    surface_obj_id: ObjectId,
    drag_id: AppDragId,
    external: Option<ExternalAppDrag>,
) -> bool {
    CONTROLLERS.with(|map| {
        let mut map = map.borrow_mut();
        let Some(controller) = map.get_mut(&display_ptr).filter(|c| !c.is_dead()) else {
            return false;
        };
        controller.begin_app_drag(display_ptr, surface_id, surface_obj_id, drag_id, external)
    })
}

/// Cancels any active private Wayland `app_drag` `wl_data_source` whose `AppDragId` no longer
/// matches the runtime's global `active_id` (e.g. cancelled locally via Escape or a modal).
#[doc(hidden)] pub fn sync_app_drag(window: &winit::window::Window, active_id: Option<AppDragId>) {
    let Some((display_ptr, _)) = wayland_ids(window) else {
        return;
    };
    sync_app_drag_inner(display_ptr, active_id);
}

fn sync_app_drag_inner(display_ptr: usize, active_id: Option<AppDragId>) {
    CONTROLLERS.with(|map| {
        let mut map = map.borrow_mut();
        let Some(controller) = map.get_mut(&display_ptr) else {
            return;
        };
        if controller.is_dead() {
            controller.state.on_app_drag_display_lost();
            return;
        }
        if active_id.is_none() {
            controller.state.app_drag.last_attempted = None;
        }
        controller.state.step_app_drag(AdEvent::CancelLocal { active_id });
        if !controller.flush_queue() {
            controller.mark_dead_and_abandon_clipboard(true);
            controller.state.on_app_drag_display_lost();
        }
    });
}

/// Drains pending Wayland-delivered [`AppDragStep`]s queued for `window` during `drop::take`.
#[doc(hidden)] pub fn take_app_drag(window: &winit::window::Window) -> Vec<AppDragStep> {
    let Some((display_ptr, surface_id)) = wayland_ids(window) else {
        return Vec::new();
    };
    CONTROLLERS.with(|map| {
        map.borrow_mut()
            .get_mut(&display_ptr)
            .map(|c| c.state.app_drag.steps.take(surface_id))
            .unwrap_or_default()
    })
}

/// Whether `window` is the origin surface of an active private Wayland `app_drag`
/// `wl_data_source` whose compositor DnD grab owns drop/cancel delivery.
#[doc(hidden)] pub fn owns_active_app_drag(window: &winit::window::Window) -> bool {
    if !super::has_any_controller() {
        return false;
    }
    let Some((display_ptr, surface_id)) = wayland_ids(window) else {
        return false;
    };
    owns_active_app_drag_inner(display_ptr, surface_id)
}

fn owns_active_app_drag_inner(display_ptr: usize, surface_id: SurfaceId) -> bool {
    CONTROLLERS
        .try_with(|map| {
            map.borrow()
                .get(&display_ptr)
                .filter(|c| !c.is_dead())
                .is_some_and(|c| c.state.app_drag.state.owns_active_origin(surface_id))
        })
        .unwrap_or(false)
}

/// Whether an active private Wayland `app_drag` offer is currently hovering `window`'s surface.
#[doc(hidden)] pub fn is_app_drag_hovering_window(window: &winit::window::Window) -> bool {
    if !super::has_any_controller() {
        return false;
    }
    let Some((display_ptr, surface_id)) = wayland_ids(window) else {
        return false;
    };
    is_app_drag_hovering_inner(display_ptr, surface_id)
}

fn is_app_drag_hovering_inner(display_ptr: usize, surface_id: SurfaceId) -> bool {
    CONTROLLERS
        .try_with(|map| {
            map.borrow()
                .get(&display_ptr)
                .filter(|c| !c.is_dead())
                .is_some_and(|c| c.state.app_drag.state.is_hovering_surface(surface_id))
        })
        .unwrap_or(false)
}

impl Controller {
    fn begin_app_drag(
        &mut self,
        display_ptr: usize,
        surface_id: SurfaceId,
        surface_obj_id: ObjectId,
        drag_id: AppDragId,
        external: Option<ExternalAppDrag>,
    ) -> bool {
        if self.state.app_drag.last_attempted == Some(drag_id) {
            return false;
        }
        let Some(origin_token) = self.state.windows.token(surface_id) else {
            return false;
        };
        self.state.app_drag.last_attempted = Some(drag_id);
        if self.state.drag_source.is_active() {
            return false;
        }
        let Some(captured) = serial::wire::latest_press(display_ptr, surface_id) else {
            return false;
        };
        let Ok(origin_wl_surface) = WlSurface::from_id(&self.conn, surface_obj_id) else {
            return false;
        };
        let Some(manager_version) = self.state.manager.as_ref().map(Proxy::version) else {
            return false;
        };
        if !self.state.seats.contains_key(&captured.seat) {
            return false;
        }
        let mut external = external.filter(|ext| !ext.offers.is_empty());
        let external_actions = external.as_ref().map(|ext| ext.actions_mask);
        let qh = self.queue.handle();
        let mime = next_private_mime(drag_id);
        let effects = app_drag::step(
            &mut self.state.app_drag.state,
            AdEvent::Start {
                drag_id,
                mime,
                seat: captured.seat,
                origin_surface: surface_id,
                origin_token,
                serial: captured.serial,
                manager_version,
                external_actions,
            },
        );
        for effect in effects {
            match effect {
                AdEffect::StartDrag { drag_id, seat, serial, mime, actions_mask, .. } => {
                    let (Some(manager), Some(seat_dev)) =
                        (&self.state.manager, self.state.seats.get(&seat))
                    else {
                        continue;
                    };
                    let source = manager.create_data_source(&qh, AppDragSource(drag_id));
                    source.offer(mime.clone());
                    if let Some(ext) = external.as_ref() {
                        for offer in &ext.offers {
                            if offer.mime != mime {
                                source.offer(offer.mime.clone());
                            }
                        }
                    }
                    if let Some(mask) = actions_mask {
                        source.set_actions(DndAction::from_bits_truncate(mask));
                    }
                    seat_dev.device.start_drag(Some(&source), &origin_wl_surface, None, serial);
                    self.state.app_drag.sources.insert(drag_id, source);
                    if let Some(ext) = external.take() {
                        self.state.app_drag.external.insert(
                            drag_id,
                            LiveExternalOffers { offers: ext.offers, writers: Vec::new() },
                        );
                    }
                }
                other => self.state.apply_app_drag_effect(other),
            }
        }
        if !self.flush_queue() {
            self.mark_dead_and_abandon_clipboard(true);
            self.state.on_app_drag_display_lost();
            return false;
        }
        true
    }
}

impl QueueState {
    #[doc(hidden)] pub fn try_app_drag_enter(
        &mut self,
        seat_name: u32,
        serial: u32,
        surface_id: SurfaceId,
        x: f32,
        y: f32,
        offer: &Option<OfferInfo>,
    ) -> bool {
        let matched = offer.as_ref().is_some_and(|info| {
            self.mimes
                .get(&info.id)
                .is_some_and(|mimes| self.app_drag.state.matches_offer(mimes))
        });
        if !matched {
            if self.app_drag.state.owns_seat_offer(seat_name) {
                self.step_app_drag(AdEvent::OfferReplaced { seat: seat_name });
            }
            return false;
        }
        // Clear any prior file/text drop offer on this seat before claiming the private offer.
        self.step_seat(
            seat_name,
            Event::Enter { serial, surface: surface_id, target: None, x, y, offer: None },
        );
        let Some(info) = offer.as_ref() else { return false };
        let target = self.app_drag.steps.entries.get(&surface_id).map(|&(token, _)| token);
        self.step_app_drag(AdEvent::OfferEnter {
            seat: seat_name,
            offer: info.id,
            version: info.version,
            serial,
            surface: surface_id,
            target,
            x,
            y,
            selected_action: info.selected_action,
        });
        true
    }

    #[doc(hidden)] pub fn try_app_drag_motion(&mut self, seat_name: u32, x: f32, y: f32) -> bool {
        if !self.app_drag.state.owns_seat_offer(seat_name) {
            return false;
        }
        self.step_app_drag(AdEvent::OfferMotion { seat: seat_name, x, y });
        true
    }

    #[doc(hidden)] pub fn try_app_drag_leave(&mut self, seat_name: u32) -> bool {
        if !self.app_drag.state.owns_seat_offer(seat_name) {
            return false;
        }
        self.step_app_drag(AdEvent::OfferLeave { seat: seat_name });
        true
    }

    #[doc(hidden)] pub fn try_app_drag_drop(&mut self, seat_name: u32) -> bool {
        if !self.app_drag.state.owns_seat_offer(seat_name) {
            return false;
        }
        self.step_app_drag(AdEvent::OfferDrop { seat: seat_name });
        true
    }

    #[doc(hidden)] pub fn on_app_drag_offer_action(&mut self, offer_id: OfferId, action: SelectedAction) {
        if self.app_drag.state.owns_offer(offer_id) {
            self.step_app_drag(AdEvent::OfferAction { offer: offer_id, action });
        }
    }

    #[doc(hidden)] pub fn on_app_drag_unregister(&mut self, surface: SurfaceId, token: WindowToken) {
        let dropped_ids = self.app_drag.steps.unregister(surface, token);
        for drag_id in dropped_ids {
            if let Some((orig_s, orig_t)) = self.app_drag.state.origin_for(drag_id)
                && (orig_s, orig_t) != (surface, token)
            {
                let _pushed = self.app_drag.steps.push(
                    orig_s,
                    orig_t,
                    AppDragStep::End { drag_id, outside: false },
                );
            }
        }
        self.step_app_drag(AdEvent::UnregisterWindow { surface, token });
    }

    #[doc(hidden)] pub fn on_app_drag_seat_removed(&mut self, seat: u32) {
        self.step_app_drag(AdEvent::SeatRemoved { seat });
    }

    #[doc(hidden)] pub fn cancel_app_drag_for_drag_out(&mut self) {
        self.step_app_drag(AdEvent::CancelLocal { active_id: None });
    }

    #[doc(hidden)] pub fn on_app_drag_display_lost(&mut self) {
        self.step_app_drag(AdEvent::DisplayLost);
        self.app_drag.abandon_dead_display();
    }

    #[doc(hidden)] pub fn on_app_drag_shutdown(&mut self) {
        self.step_app_drag(AdEvent::Shutdown);
        for (_, mut ext) in self.app_drag.external.drain() {
            ActiveWriter::cancel_and_join_all(&mut ext.writers);
        }
        for (_, source) in self.app_drag.sources.drain() {
            source.destroy();
            self.needs_flush = true;
        }
    }

    /// Reaps finished background pipe-writer threads serving dual `drag_out` MIME offers and
    /// records any producer/I/O failure before `wl_data_source.dnd_finished` resolves.
    #[doc(hidden)] pub fn pump_app_drag_writers(&mut self) {
        for _ in 0..64 {
            let Ok((drag_id, failed)) = self.app_drag.writer_done_rx.try_recv() else {
                break;
            };
            if let Some(ext) = self.app_drag.external.get_mut(&drag_id) {
                ActiveWriter::reap_done(&mut ext.writers);
            }
            if failed {
                self.step_app_drag(AdEvent::ExternalWriteFailed { drag_id });
            }
        }
    }

    fn send_app_drag_external(&mut self, drag_id: AppDragId, mime_type: &str, fd: OwnedFd) {
        // Private MIME payload stays in-process; close private, stale, or unmatched pipes with EOF.
        if !matches!(
            &self.app_drag.state,
            AdState::Active(s) if s.drag_id == drag_id && s.mime != mime_type
        ) {
            drop(fd);
            return;
        }
        let Some(ext) = self.app_drag.external.get_mut(&drag_id) else {
            drop(fd);
            return;
        };
        ActiveWriter::reap_done(&mut ext.writers);
        if ext.writers.len() >= MAX_CONCURRENT_WRITERS {
            drop(fd);
            return;
        }
        let Some(payload) = ext
            .offers
            .iter()
            .find(|o| o.mime == mime_type)
            .map(OfferedMime::to_payload)
        else {
            drop(fd);
            return;
        };
        let done_tx = self.app_drag.writer_done_tx.clone();
        let wake_pool = self.wakers.clone();
        if let Some(writer) = payload.spawn_writer(
            "rune-wayland-app-drag-write",
            fd,
            move |failed| {
                done_tx.send((drag_id, failed)).ok();
            },
            move || wake_pool.wake(),
        ) {
            ext.writers.push(writer);
        } else {
            self.app_drag.writer_done_tx.send((drag_id, true)).ok();
            self.wakers.wake();
        }
    }

    #[doc(hidden)] pub fn step_app_drag(&mut self, event: AdEvent) {
        let effects = app_drag::step(&mut self.app_drag.state, event);
        for effect in effects {
            self.apply_app_drag_effect(effect);
        }
    }

    fn apply_app_drag_effect(&mut self, effect: AdEffect) {
        match effect {
            AdEffect::StartDrag { .. } => {}
            AdEffect::AcceptOffer { offer, serial, mime } => {
                if let Some(wl_offer) = self.offers.get(&offer) {
                    wl_offer.accept(serial, mime);
                }
            }
            AdEffect::SetActions { offer, actions, preferred } => {
                if let Some(wl_offer) = self.offers.get(&offer)
                    && wl_offer.version() >= 3
                {
                    wl_offer.set_actions(
                        DndAction::from_bits_truncate(actions),
                        DndAction::from_bits_truncate(preferred),
                    );
                }
            }
            AdEffect::FinishOffer(offer) => {
                if let Some(wl_offer) = self.offers.get(&offer)
                    && wl_offer.version() >= 3
                {
                    wl_offer.finish();
                }
            }
            AdEffect::DestroyOffer(offer) => {
                self.destroy_offer(offer);
            }
            AdEffect::DestroySource(drag_id) => {
                if let Some(mut ext) = self.app_drag.external.remove(&drag_id) {
                    ActiveWriter::cancel_and_join_all(&mut ext.writers);
                }
                if let Some(source) = self.app_drag.sources.remove(&drag_id) {
                    source.destroy();
                    self.needs_flush = true;
                }
            }
            AdEffect::EnqueueStep { surface, token, step } => {
                if !self.tearing_down {
                    let _pushed = self.app_drag.steps.push(surface, token, step);
                }
            }
            AdEffect::Flush => {
                self.needs_flush = true;
            }
        }
    }
}

impl Dispatch<WlDataSource, AppDragSource> for QueueState {
    fn event(
        state: &mut Self,
        _: &WlDataSource,
        event: wl_data_source::Event,
        tag: &AppDragSource,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        match event {
            wl_data_source::Event::Action { dnd_action } => {
                let mask = match dnd_action {
                    WEnum::Value(a) => a.bits(),
                    WEnum::Unknown(v) => v,
                };
                state.step_app_drag(AdEvent::SourceAction { drag_id: tag.0, mask });
            }
            wl_data_source::Event::Send { mime_type, fd } => {
                state.send_app_drag_external(tag.0, &mime_type, fd);
            }
            wl_data_source::Event::DndFinished => {
                state.pump_app_drag_writers();
                state.step_app_drag(AdEvent::SourceFinished { drag_id: tag.0 });
            }
            wl_data_source::Event::Cancelled => {
                state.pump_app_drag_writers();
                state.step_app_drag(AdEvent::SourceCancelled { drag_id: tag.0 });
            }
            _ => {}
        }
    }
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn install_for_display_surface(
    display_ptr: usize,
    surface_id: SurfaceId,
    wake: crate::runtime::Waker,
) -> Option<super::DropTarget> {
    CONTROLLERS.with(|map| {
        use std::collections::hash_map::Entry;
        let mut map = map.borrow_mut();
        let controller = match map.entry(display_ptr) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                entry.insert(Controller::new(display_ptr as *mut std::ffi::c_void)?)
            }
        };
        let token = controller.register(surface_id, wake);
        Some(super::DropTarget { display: display_ptr, surface: surface_id, token })
    })
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn begin_app_drag_for_display(
    display_ptr: usize,
    surface_id: SurfaceId,
    surface_obj_id: ObjectId,
    drag_id: AppDragId,
) -> bool {
    begin_app_drag_inner(display_ptr, surface_id, surface_obj_id, drag_id, None)
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn sync_app_drag_for_display(display_ptr: usize, active_id: Option<AppDragId>) {
    sync_app_drag_inner(display_ptr, active_id);
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn pump_display(display_ptr: usize) -> bool {
    CONTROLLERS.with(|map| {
        let mut map = map.borrow_mut();
        map.get_mut(&display_ptr).is_some_and(Controller::pump)
    })
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn take_file_steps_for_display(
    display_ptr: usize,
    surface_id: SurfaceId,
) -> Vec<crate::window::FileStep> {
    CONTROLLERS.with(|map| {
        map.borrow_mut()
            .get_mut(&display_ptr)
            .map(|c| c.take(surface_id))
            .unwrap_or_default()
    })
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn take_app_drag_for_display(
    display_ptr: usize,
    surface_id: SurfaceId,
) -> Vec<AppDragStep> {
    CONTROLLERS.with(|map| {
        map.borrow_mut()
            .get_mut(&display_ptr)
            .map(|c| c.state.app_drag.steps.take(surface_id))
            .unwrap_or_default()
    })
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn has_active_app_drag_for_display(display_ptr: usize) -> bool {
    CONTROLLERS.with(|map| {
        map.borrow()
            .get(&display_ptr)
            .is_some_and(|c| c.state.app_drag.is_active())
    })
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn active_app_drag_mime_for_display(display_ptr: usize) -> Option<String> {
    CONTROLLERS.with(|map| {
        map.borrow()
            .get(&display_ptr)
            .and_then(|c| c.state.app_drag.state.active_mime().map(str::to_owned))
    })
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn owns_active_app_drag_for_display(
    display_ptr: usize,
    surface_id: SurfaceId,
) -> bool {
    owns_active_app_drag_inner(display_ptr, surface_id)
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn is_app_drag_hovering_for_display(
    display_ptr: usize,
    surface_id: SurfaceId,
) -> bool {
    is_app_drag_hovering_inner(display_ptr, surface_id)
}
