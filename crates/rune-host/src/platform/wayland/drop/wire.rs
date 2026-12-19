//! Native Wayland `wl_data_device` / `wl_data_offer` drop target and `wl_data_source` drag
//! source on winit's display connection.
//!
//! One shared controller per `wl_display` binds a single `wl_data_device` per `wl_seat` across all
//! windows (KWin only delivers drags to a client's first data device per seat) and drives drop
//! targets, outgoing drags, private `app_drag` sessions, and owned clipboard `wl_data_source`s
//! through `window::wayland_wake` with zero persistent reader threads. Destroys every live proxy
//! before exit.

use std::cell::RefCell;
use std::os::fd::AsFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use rune_core::fx::FxHashMap;

use rune_wayland::backend::Backend;
use rune_wayland::globals::{GlobalList, GlobalListContents, registry_queue_init};
use rune_wayland::protocol::wl_buffer::{self, WlBuffer};
use rune_wayland::protocol::wl_compositor::{self, WlCompositor};
use rune_wayland::protocol::wl_data_device::{self, WlDataDevice};
use rune_wayland::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use rune_wayland::protocol::wl_data_offer::{self, WlDataOffer};
use rune_wayland::protocol::wl_data_source::{self, WlDataSource};
use rune_wayland::protocol::wl_registry::{self, WlRegistry};
use rune_wayland::protocol::wl_seat::{self, WlSeat};
use rune_wayland::protocol::wl_shm::{self, WlShm};
use rune_wayland::protocol::wl_shm_pool::{self, WlShmPool};
use rune_wayland::protocol::wl_surface::{self, WlSurface};
use rune_wayland::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use rune_wayland::wp::viewporter::client::wp_viewport::WpViewport;
use rune_wayland::wp::viewporter::client::wp_viewporter::WpViewporter;

use std::borrow::Cow;

use super::machine::{
    self, Effect, Event, OfferId, OfferSet, ReadOutcome, ReadPhase,
    SelectedAction, State, SurfaceId, WindowMap, WindowToken,
};
use crate::platform::wayland::drain_queue;
use crate::platform::wayland::pipe::unix::{ActiveReader, CancelToken, make_pipe};
use super::watch::{
    WakePool, destroy_globals, has_viewporter_global, seat_globals, wayland_ids,
    wayland_surface_id,
};
use rune_transfer::drag_out::DragOutcome;
use crate::machine::{Attempt, Seq};
use crate::platform::wayland::drag_source::icon::PreparedIcon;
use crate::platform::wayland::drag_source::machine::DragId;
use crate::platform::wayland::drag_source::mime::OfferedMime;
use crate::platform::wayland::drag_source::report_done;
use crate::platform::wayland::serial;
use crate::platform::wayland::drag_source::wire::{Done, DragSourceWire};
use crate::runtime::Waker;
use crate::window::FileStep;

#[doc(hidden)] pub mod app_drag;
#[doc(hidden)] pub mod clipboard;
#[doc(hidden)] pub mod overlay;
use app_drag::AppDragWire;
#[doc(hidden)] pub use app_drag::{begin_app_drag, sync_app_drag, take_app_drag};
use clipboard::{ClipboardWorker, OwnedClipboard};
#[doc(hidden)] pub use clipboard::{
    ClipboardCmd, ClipboardHold, dispatch_pending_clipboard, ensure_clipboard_for_display_ptr, ensure_clipboard_for_event_loop,
    ensure_clipboard_for_window, has_clipboard, has_pending_wayland_events, hold_clipboard,
    mark_display_dead, needs_wayland_wake, owns_clipboard, pump_clipboard, send_clipboard,
    try_write_focused,
};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use clipboard::{ensure_clipboard_for_display, has_controller};

/// Set once any controller enters `CONTROLLERS` so read-only poll/drain calls skip TLS init when
/// unused and LTO can dead-strip the controller when no drop target or clipboard holder is reached.
static HAS_CONTROLLER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[inline(always)]
#[doc(hidden)] pub fn has_any_controller() -> bool {
    HAS_CONTROLLER.load(std::sync::atomic::Ordering::Acquire)
}

#[doc(hidden)] pub fn register_shutdown() {
    crate::platform::wayland::teardown::register_shutdown_hook(
        crate::platform::wayland::teardown::ShutdownSlot::Drop,
        shutdown,
    );
}

#[doc(hidden)] pub fn register_teardown() {
    HAS_CONTROLLER.store(true, std::sync::atomic::Ordering::Release);
    crate::platform::wayland::teardown::register_display_dead_hook(
        crate::platform::wayland::teardown::DisplayDeadSlot::Drop,
        mark_display_dead,
    );
    register_shutdown();
}

thread_local! {
    /// One shared Wayland data-device controller per `wl_display` pointer, always touched on the UI thread.
    #[doc(hidden)] pub static CONTROLLERS: RefCell<FxHashMap<usize, Controller>> = RefCell::new(FxHashMap::default());
}

/// Removes a window's surface from the shared display controller on drop, tearing down the
/// controller and its Wayland proxies when the last window on that display closes.
#[doc(hidden)] pub struct DropTarget {
    #[doc(hidden)] pub display: usize,
    #[doc(hidden)] pub surface: SurfaceId,
    #[doc(hidden)] pub token: WindowToken,
}

impl Drop for DropTarget {
    fn drop(&mut self) {
        CONTROLLERS.try_with(|map| {
            let mut map = map.borrow_mut();
            let remove = map.get_mut(&self.display).is_some_and(|c| {
                c.unregister(self.surface, self.token);
                c.is_empty()
            });
            if remove { map.remove(&self.display); }
        }).ok();
    }
}

/// Registers `window`'s `wl_surface` with the shared data-device controller for its `wl_display`,
/// starting the controller on the first Wayland window. Returns `None` off Wayland or when the
/// compositor lacks `wl_data_device_manager`.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn install(window: &winit::window::Window, wake: Waker) -> Option<DropTarget> {
    let (display_ptr, surface_id) = wayland_ids(window)?;
    CONTROLLERS.with(|map| {
        use std::collections::hash_map::Entry;
        let mut map = map.borrow_mut();
        let controller = match map.entry(display_ptr) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(Controller::new(display_ptr as *mut std::ffi::c_void)?),
        };
        let token = controller.register(surface_id, wake);
        Some(DropTarget { display: display_ptr, surface: surface_id, token })
    })
}

/// Starts an outgoing Wayland `wl_data_source` drag sharing this display's `wl_data_device`.
/// Invokes `done` with `DragOutcome::Cancelled` immediately if off Wayland, no controller/seat
/// is bound, or no press/touch serial was captured for `window`'s surface.
#[doc(hidden)] pub fn begin_drag(
    window: &winit::window::Window,
    within_app: bool,
    offers: Vec<OfferedMime>,
    actions_mask: u32,
    icon: Option<PreparedIcon>,
    done: Done,
) {
    let Some((display_ptr, surface_id, surface_obj_id)) = wayland_surface_id(window) else {
        report_done(done, DragOutcome::Cancelled);
        return;
    };
    let Some(captured) = serial::wire::latest_press(display_ptr, surface_id) else {
        report_done(done, DragOutcome::Cancelled);
        return;
    };
    let mut done_opt = Some(done);
    CONTROLLERS.with(|map| {
        let mut map = map.borrow_mut();
        let Some(controller) = map.get_mut(&display_ptr).filter(|c| !c.is_dead()) else { return };
        if let Some(done) = done_opt.take() {
            controller.begin_drag(captured.seat, captured.serial, surface_id, surface_obj_id, within_app, offers, actions_mask, icon, done);
        }
    });
    if let Some(done) = done_opt { report_done(done, DragOutcome::Cancelled); }
}

/// Whether `window`'s display controller currently has an outgoing Wayland drag in flight.
#[doc(hidden)] pub fn has_active_drag(window: &winit::window::Window) -> bool {
    if !has_any_controller() { return false; }
    let Some((display_ptr, _)) = wayland_ids(window) else { return false };
    CONTROLLERS.try_with(|map| {
        map.borrow().get(&display_ptr).is_some_and(|c| c.state.drag_source.is_active() || c.state.app_drag.is_active())
    }).unwrap_or(false)
}

/// Whether `window`'s live display controller currently advertises `wp_viewporter`.
#[doc(hidden)] pub fn has_viewporter(window: &winit::window::Window) -> bool {
    if !has_any_controller() { return false; }
    let Some((display_ptr, _)) = wayland_ids(window) else { return false };
    CONTROLLERS.try_with(|map| {
        map.borrow()
            .get(&display_ptr)
            .filter(|c| !c.is_dead())
            .and_then(|c| c.globals.as_ref())
            .is_some_and(has_viewporter_global)
    }).unwrap_or(false)
}

fn with_window_seats(window: &winit::window::Window, mut f: impl FnMut(&mut QueueState, u32, SurfaceId, WindowToken)) {
    let Some((display_ptr, surface_id)) = wayland_ids(window) else { return };
    CONTROLLERS.with(|map| {
        let mut map = map.borrow_mut();
        let Some(c) = map.get_mut(&display_ptr).filter(|c| !c.is_dead()) else { return };
        let Some(token) = c.state.windows.token(surface_id) else { return };
        for &seat in super::types::SeatKeys::from_map(&c.state.seats).as_slice() {
            f(&mut c.state, seat, surface_id, token);
        }
        c.flush_if_needed();
    });
}

/// Updates which incoming drop payload classes `window`'s registered surface inspects.
#[doc(hidden)] pub fn set_interest(window: &winit::window::Window, interest: super::types::DropInterest) {
    if !has_any_controller() { return; }
    let Some((display_ptr, surface_id)) = wayland_ids(window) else { return };
    CONTROLLERS.with(|map| {
        if let Some(c) = map.borrow_mut().get_mut(&display_ptr) {
            c.state.windows.set_interest(surface_id, interest);
        }
    });
}

/// Syncs `window`'s hovered [`crate::DropFeedback`] to `wl_data_offer.accept` / `set_actions`.
#[doc(hidden)] pub fn set_feedback(window: &winit::window::Window, feedback: Option<&crate::DropFeedback>) {
    let Some(fb) = feedback else { return };
    let (actions, preferred) = machine::wayland_actions_from_feedback(fb);
    let accepted = !fb.accepted_operations().is_empty();
    with_window_seats(window, |state, seat, surface, token| {
        state.step_seat(seat, Event::SetFeedback { surface, token, accepted, actions, preferred });
    });
}

/// Resolves or cancels a pending Wayland v3 `Ask` drop on `window` (`Tx::finish_drop`).
#[doc(hidden)] pub fn finish_drop(window: &winit::window::Window, action: Option<rune_transfer::drag_out::DragOperation>) {
    with_window_seats(window, |state, seat, surface, token| {
        state.step_seat(seat, Event::FinishAsk { surface, token, action });
    });
}

/// Pumps the display's shared Wayland data-device queue and worker replies, then drains any
/// `FileStep`s queued for `window`, plus whether the display connection failed. Returns empty off
/// Wayland or when no controller is bound.
#[doc(hidden)] pub fn take(window: &winit::window::Window) -> (Vec<FileStep>, bool) {
    let Some((display_ptr, surface_id)) = wayland_ids(window) else { return (Vec::new(), false) };
    CONTROLLERS.with(|map| {
        let mut map = map.borrow_mut();
        let Some(controller) = map.get_mut(&display_ptr) else { return (Vec::new(), false) };
        let lost = controller.pump();
        let steps = controller.take(surface_id);
        (steps, lost || controller.is_dead())
    })
}

/// Tears down any remaining Wayland data-device controllers and serial listeners before exit.
#[doc(hidden)] pub fn shutdown() {
    if has_any_controller() {
        let drained = CONTROLLERS
            .try_with(|map| map.try_borrow_mut().map(|mut m| std::mem::take(&mut *m)).unwrap_or_default())
            .unwrap_or_default();
        drop(drained);
    }
    clipboard::clear_probe_caches();
    serial::wire::shutdown();
}

#[doc(hidden)] pub struct WorkerReply { #[doc(hidden)] pub seat: u32, attempt: Attempt, #[doc(hidden)] pub outcome: ReadOutcome }

#[doc(hidden)] pub struct SeatDevice {
    #[doc(hidden)] pub seat: WlSeat,
    #[doc(hidden)] pub device: WlDataDevice,
    #[doc(hidden)] pub pending: OfferSet,
    #[doc(hidden)] pub state: State,
}

#[doc(hidden)] pub struct QueueState {
    #[doc(hidden)] pub manager: Option<WlDataDeviceManager>,
    #[doc(hidden)] pub seats: FxHashMap<u32, SeatDevice>,
    #[doc(hidden)] pub offers: FxHashMap<OfferId, WlDataOffer>,
    #[doc(hidden)] pub offer_seat: FxHashMap<OfferId, u32>,
    #[doc(hidden)] pub windows: WindowMap,
    #[doc(hidden)] pub overlays: FxHashMap<WindowToken, overlay::OverlayFlags>,
    #[doc(hidden)] pub pending_finishes: Vec<(WindowToken, OfferId)>,
    #[doc(hidden)] pub seq: Seq,
    #[doc(hidden)] pub readers: FxHashMap<Attempt, ActiveReader>,
    #[doc(hidden)] pub reply_tx: mpsc::Sender<WorkerReply>,
    #[doc(hidden)] pub reply_pending: Arc<AtomicBool>,
    #[doc(hidden)] pub wakers: WakePool,
    #[doc(hidden)] pub drag_source: DragSourceWire,
    #[doc(hidden)] pub app_drag: AppDragWire,
    /// Every live offer's MIME types, for clipboard reads and private app_drag matching.
    #[doc(hidden)] pub mimes: FxHashMap<OfferId, Vec<String>>,
    /// Each seat's current selection offer.
    #[doc(hidden)] pub selection: FxHashMap<u32, OfferId>,
    #[doc(hidden)] pub clipboard: Option<OwnedClipboard>,
    #[doc(hidden)] pub clipboard_workers: Vec<ClipboardWorker>,
    #[doc(hidden)] pub needs_flush: bool,
    #[doc(hidden)] pub tearing_down: bool,
}

fn release_or_destroy<P: Proxy>(backend: &Backend, proxy: &P, min_ver: u32, release: fn(&P)) {
    if proxy.version() >= min_ver { release(proxy); } else { backend.destroy_object(&proxy.id()).ok(); }
}

impl QueueState {
    #[doc(hidden)] pub fn new(reply_tx: mpsc::Sender<WorkerReply>, wakers: WakePool) -> Self {
        Self {
            manager: None, seats: FxHashMap::default(), offers: FxHashMap::default(),
            offer_seat: FxHashMap::default(), windows: WindowMap::default(), overlays: FxHashMap::default(),
            pending_finishes: Vec::new(), seq: Seq::default(), readers: FxHashMap::default(), reply_tx,
            reply_pending: Arc::new(AtomicBool::new(false)), wakers, drag_source: DragSourceWire::new(),
            app_drag: AppDragWire::default(), mimes: FxHashMap::default(), selection: FxHashMap::default(),
            clipboard: None, clipboard_workers: Vec::new(), needs_flush: false, tearing_down: false,
        }
    }

    fn bind_seat(&mut self, registry: &WlRegistry, qh: &QueueHandle<Self>, name: u32, version: u32) {
        if self.tearing_down || self.seats.contains_key(&name) { return; }
        let Some(manager) = &self.manager else { return };
        let seat = registry.bind::<WlSeat, _, _>(name, version.min(5), qh, name);
        let device = manager.get_data_device(&seat, qh, name);
        self.seats.insert(name, SeatDevice { seat, device, pending: OfferSet::default(), state: State::Idle });
        self.needs_flush = true;
    }

    fn remove_seat(&mut self, name: u32, conn: &Connection) {
        let Some(mut seat_dev) = self.seats.remove(&name) else { return };
        self.on_app_drag_seat_removed(name);
        self.cancel_seat_pending_finishes(name);
        let effects = machine::step(&mut self.seq, &mut seat_dev.state, Event::Gone);
        self.apply_effects(name, effects);
        for offer_id in seat_dev.pending.drain_ids() { self.destroy_offer(offer_id); }
        if let Some(offer_id) = self.selection.remove(&name) { self.destroy_offer(offer_id); }
        let backend = conn.backend();
        release_or_destroy(&backend, &seat_dev.device, 2, WlDataDevice::release);
        release_or_destroy(&backend, &seat_dev.seat, 5, WlSeat::release);
        self.needs_flush = true;
    }

    fn step_seat(&mut self, seat_name: u32, event: Event) {
        let Some(seat_dev) = self.seats.get_mut(&seat_name) else { return };
        let effects = machine::step(&mut self.seq, &mut seat_dev.state, event);
        self.apply_effects(seat_name, effects);
    }

    fn destroy_offer(&mut self, offer_id: OfferId) {
        self.offer_seat.remove(&offer_id);
        self.mimes.remove(&offer_id);
        self.pending_finishes.retain(|&(_, id)| id != offer_id);
        if let Some(offer) = self.offers.remove(&offer_id) {
            offer.destroy();
            self.needs_flush = true;
        }
    }

    fn apply_effects(&mut self, seat_name: u32, effects: crate::machine::Effects<Effect>) {
        let mut drop_delivery = overlay::DropDelivery::None;
        for effect in effects {
            match effect {
                Effect::AcceptOffer { offer, serial, mime } => {
                    if let Some(wl_offer) = self.offers.get(&offer) { wl_offer.accept(serial, mime.map(Cow::into_owned)); }
                }
                Effect::SetActions { offer, actions, preferred } => {
                    if let Some(wl_offer) = self.offers.get(&offer) && wl_offer.version() >= 3 {
                        wl_offer.set_actions(DndAction::from_bits_truncate(actions), DndAction::from_bits_truncate(preferred));
                    }
                }
                Effect::StartRead { offer, mime, max_bytes, attempt, phase } => {
                    if !self.tearing_down { self.start_read(seat_name, offer, mime, max_bytes, attempt, phase); }
                }
                Effect::CancelRead(attempt) => {
                    if let Some(reader) = self.readers.remove(&attempt) { reader.cancel_and_join(); }
                }
                Effect::FinishOffer(offer) => self.finish_or_defer_offer(offer, drop_delivery),
                Effect::DestroyOffer(offer) => {
                    if !self.is_deferred_finish(offer) { self.destroy_offer(offer); }
                }
                Effect::Flush => self.needs_flush = true,
                Effect::EnqueueStep { surface, token, step } => {
                    drop_delivery = self.enqueue_step(surface, token, step, drop_delivery);
                }
            }
        }
    }

    fn fail_read(&self, seat: u32, attempt: Attempt) {
        if self.reply_tx.send(WorkerReply { seat, attempt, outcome: ReadOutcome::Error }).is_ok() {
            self.reply_pending.store(true, Ordering::Release);
            self.wakers.wake();
        }
    }

    fn start_read(&mut self, seat_name: u32, offer: OfferId, mime: Cow<'static, str>, max_bytes: usize, attempt: Attempt, phase: ReadPhase) {
        let Some(wl_offer) = self.offers.get(&offer) else { self.fail_read(seat_name, attempt); return };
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
        if let Some(reader) = ActiveReader::spawn(
            "rune-wayland-drop-read", read_fd, cancel, max_bytes, phase.timeout(),
            move |outcome| {
                if reply_tx.send(WorkerReply { seat: seat_name, attempt, outcome }).is_ok() {
                    reply_pending.store(true, Ordering::Release);
                    wakers.wake();
                }
            },
        ) {
            self.readers.insert(attempt, reader);
        } else {
            self.fail_read(seat_name, attempt);
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for QueueState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global { name, interface, version }
                if interface == WlSeat::interface().name =>
            {
                state.bind_seat(registry, qh, name, version);
            }
            wl_registry::Event::GlobalRemove { name } => {
                state.remove_seat(name, conn);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlDataDeviceManager, ()> for QueueState { fn event(_: &mut Self, _: &WlDataDeviceManager, _: <WlDataDeviceManager as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {} }
impl Dispatch<WlSeat, u32> for QueueState { fn event(_: &mut Self, _: &WlSeat, _: wl_seat::Event, _: &u32, _: &Connection, _: &QueueHandle<Self>) {} }
impl Dispatch<WlCompositor, ()> for QueueState { fn event(_: &mut Self, _: &WlCompositor, _: wl_compositor::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {} }
impl Dispatch<WlShm, ()> for QueueState { fn event(_: &mut Self, _: &WlShm, _: wl_shm::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {} }
impl Dispatch<WlShmPool, ()> for QueueState { fn event(_: &mut Self, _: &WlShmPool, _: wl_shm_pool::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {} }
impl Dispatch<WlBuffer, ()> for QueueState { fn event(_: &mut Self, _: &WlBuffer, _: wl_buffer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {} }
impl Dispatch<WlSurface, ()> for QueueState { fn event(_: &mut Self, _: &WlSurface, _: wl_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {} }
impl Dispatch<WpViewporter, ()> for QueueState { fn event(_: &mut Self, _: &WpViewporter, _: <WpViewporter as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {} }
impl Dispatch<WpViewport, ()> for QueueState { fn event(_: &mut Self, _: &WpViewport, _: <WpViewport as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {} }

impl Dispatch<WlDataSource, DragId> for QueueState {
    fn event(
        state: &mut Self,
        _: &WlDataSource,
        event: wl_data_source::Event,
        drag_id: &DragId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        state.drag_source.on_source_event(*drag_id, event, &state.wakers, &mut state.needs_flush);
    }
}

impl Dispatch<WlDataDevice, u32> for QueueState {
    fn event(
        state: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        seat_name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            if let wl_data_device::Event::DataOffer { id } = event {
                id.destroy();
            }
            return;
        }
        let seat_name = *seat_name;
        match event {
            wl_data_device::Event::DataOffer { id: offer } => {
                let offer_id = offer.id().protocol_id();
                let version = offer.version();
                state.offers.insert(offer_id, offer);
                state.offer_seat.insert(offer_id, seat_name);
                let evicted = state.seats.get_mut(&seat_name).and_then(|s| s.pending.insert(offer_id, version));
                if let Some(old_id) = evicted {
                    state.destroy_offer(old_id);
                }
            }
            wl_data_device::Event::Enter { serial, surface, x, y, id } => {
                let (surface_id, x, y) = (surface.id().protocol_id(), x as f32, y as f32);
                let offer = id.and_then(|o| state.seats.get_mut(&seat_name).and_then(|s| s.pending.take(o.id().protocol_id())));
                if state.try_app_drag_enter(seat_name, serial, surface_id, x, y, &offer) { return; }
                // Unowned surfaces (and unmuted surfaces whose DropInterest does not match) may
                // belong to a sibling `wl_data_device`: never send accept/set_actions.
                let ev = machine::route_enter(
                    serial,
                    surface_id,
                    (x, y),
                    state.windows.entry_info(surface_id),
                    state.drag_source.mutes_drop_in(seat_name) || state.overlay_mutes_drop_in(),
                    offer,
                );
                state.step_seat(seat_name, ev);
            }
            wl_data_device::Event::Motion { x, y, .. } => {
                if !state.try_app_drag_motion(seat_name, x as f32, y as f32) {
                    state.step_seat(seat_name, Event::Motion { x: x as f32, y: y as f32 });
                }
            }
            wl_data_device::Event::Leave => {
                if !state.try_app_drag_leave(seat_name) { state.step_seat(seat_name, Event::Leave); }
            }
            wl_data_device::Event::Drop => {
                if !state.try_app_drag_drop(seat_name) { state.step_seat(seat_name, Event::Drop); }
            }
            wl_data_device::Event::Selection { id } => state.on_selection(seat_name, id),
            _ => {}
        }
    }

    rune_wayland::event_created_child!(QueueState, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
}

impl Dispatch<WlDataOffer, ()> for QueueState {
    fn event(
        state: &mut Self,
        offer: &WlDataOffer,
        event: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        let offer_id = offer.id().protocol_id();
        let Some(&seat_name) = state.offer_seat.get(&offer_id) else {
            return;
        };
        match event {
            wl_data_offer::Event::Offer { mime_type } => {
                if let Some(seat_dev) = state.seats.get_mut(&seat_name) {
                    seat_dev.pending.add_mime(offer_id, &mime_type);
                }
                state.mimes.entry(offer_id).or_default().push(mime_type);
            }
            wl_data_offer::Event::Action { dnd_action } => {
                let action = match dnd_action {
                    WEnum::Value(a) => SelectedAction::from_wayland_mask(a.bits()),
                    WEnum::Unknown(_) => SelectedAction::None,
                };
                if let Some(seat_dev) = state.seats.get_mut(&seat_name) {
                    seat_dev.pending.set_action(offer_id, action);
                }
                state.on_app_drag_offer_action(offer_id, action);
                state.step_seat(seat_name, Event::OfferAction { offer: offer_id, action });
            }
            wl_data_offer::Event::SourceActions { source_actions } => {
                let bits = match source_actions {
                    WEnum::Value(a) => a.bits(),
                    WEnum::Unknown(v) => v,
                };
                let actions = machine::drag_operations_from_wayland_mask(bits);
                if let Some(seat_dev) = state.seats.get_mut(&seat_name) {
                    seat_dev.pending.set_source_actions(offer_id, actions);
                }
                state.step_seat(seat_name, Event::OfferSourceActions { offer: offer_id, actions });
            }
            _ => {}
        }
    }
}

#[doc(hidden)] pub struct Controller {
    #[doc(hidden)] pub display_ptr: usize,
    #[doc(hidden)] pub liveness: Arc<std::sync::atomic::AtomicBool>,
    #[doc(hidden)] pub conn: Connection,
    #[doc(hidden)] pub globals: Option<GlobalList>,
    #[doc(hidden)] pub queue: EventQueue<QueueState>,
    #[doc(hidden)] pub state: QueueState,
    #[doc(hidden)] pub reply_rx: mpsc::Receiver<WorkerReply>,
    /// Windows holding the device for the clipboard, by their wake tokens.
    #[doc(hidden)] pub clipboard_holds: Vec<WindowToken>,
    /// The last hold's token, above `WindowMap`'s, which count up from 1.
    #[doc(hidden)] pub clipboard_token: WindowToken,
    #[doc(hidden)] pub clipboard_rx: Option<mpsc::Receiver<ClipboardCmd>>,
    /// Display-lifetime binding for focused clipboard writes (survives window/overlay close).
    #[doc(hidden)] pub display_clipboard: bool,
    #[doc(hidden)] pub clipboard_serial: Option<serial::wire::SerialGuard>,
    #[doc(hidden)] pub dead: bool,
}

impl Controller {
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn new(display_ptr: *mut std::ffi::c_void) -> Option<Self> {
        let liveness = crate::platform::wayland::teardown::display_liveness(display_ptr as usize);
        // SAFETY: winit owns `wl_display` for the life of the event loop, and this controller is
        // removed and dropped before `wl_display` closes (or marked dead on display teardown).
        let backend = unsafe { Backend::from_foreign_display(display_ptr.cast()) };
        let conn = Connection::from_backend(backend);
        let Ok((globals, mut queue)) = registry_queue_init::<QueueState>(&conn) else {
            if crate::platform::wayland::foreign_connection_is_dead(&conn) {
                crate::platform::wayland::forget_foreign_connection(&conn);
            }
            return None;
        };
        let qh = queue.handle();
        let (reply_tx, reply_rx) = mpsc::channel();
        let wakers = WakePool::default();
        let mut state = QueueState::new(reply_tx, wakers);
        let Ok(manager) = globals.bind::<WlDataDeviceManager, _, _>(&qh, 1..=3, ()) else {
            if crate::platform::wayland::foreign_connection_is_dead(&conn) {
                std::mem::forget(globals);
                crate::platform::wayland::forget_foreign_connection(&conn);
            } else {
                destroy_globals(&conn, globals);
                state.tearing_down = true;
                drain_queue(&mut queue, &mut state);
            }
            return None;
        };
        state.manager = Some(manager);
        for (name, version) in seat_globals(&globals) {
            state.bind_seat(globals.registry(), &qh, name, version);
        }
        state.needs_flush = false;
        queue.flush().ok();
        register_teardown();
        Some(Self {
            display_ptr: display_ptr as usize, liveness, conn, globals: Some(globals), queue, state,
            reply_rx, clipboard_holds: Vec::new(), clipboard_token: 1 << 63,
            clipboard_rx: None, display_clipboard: false, clipboard_serial: None, dead: false,
        })
    }

    #[doc(hidden)] pub fn register(&mut self, surface: SurfaceId, wake: Waker) -> WindowToken {
        self.replace_surface_token(surface);
        let token = self.state.windows.register(surface);
        self.state.app_drag.register(surface, token);
        self.state.wakers.add(token, wake);
        token
    }

    fn unregister(&mut self, surface: SurfaceId, token: WindowToken) {
        self.state.wakers.remove(token);
        self.state.overlays.remove(&token);
        let removed = self.state.windows.unregister(surface, token);
        if self.is_dead() {
            self.state.pending_finishes.retain(|&(t, _)| t != token);
            if !removed { return; }
            self.mark_dead_and_abandon_clipboard(true);
            self.state.drag_source.abandon_dead_display();
            self.state.on_app_drag_display_lost();
            self.state.app_drag.unregister_steps(surface, token);
            return;
        }
        self.state.cancel_pending_finishes(token);
        if !removed {
            let _ = self.flush_queue();
            return;
        }
        self.state.drag_source.on_window_closed(surface, &self.state.wakers, &mut self.state.needs_flush);
        self.state.on_app_drag_unregister(surface, token);
        for &seat_name in super::types::SeatKeys::from_map(&self.state.seats).as_slice() {
            self.state.step_seat(seat_name, Event::UnregisterWindow { surface, token });
        }
        let _ = self.flush_queue();
    }

    fn flush_if_needed(&mut self) {
        if self.state.needs_flush {
            self.state.needs_flush = false;
            self.queue.flush().ok();
        }
    }

    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.state.windows.is_empty() && self.clipboard_holds.is_empty()
            && !self.display_clipboard && self.state.clipboard.is_none()
    }

    #[allow(clippy::too_many_arguments)]
    fn begin_drag(
        &mut self,
        seat: u32,
        serial: u32,
        origin_surface: SurfaceId,
        origin_obj_id: rune_wayland::backend::ObjectId,
        within_app: bool,
        offers: Vec<OfferedMime>,
        actions_mask: u32,
        icon: Option<PreparedIcon>,
        done: Done,
    ) {
        let Ok(origin_wl_surface) = WlSurface::from_id(&self.conn, origin_obj_id) else {
            report_done(done, DragOutcome::Cancelled);
            return;
        };
        if self.state.manager.is_none() || !self.state.seats.contains_key(&seat) {
            report_done(done, DragOutcome::Cancelled);
            return;
        }
        self.state.cancel_app_drag_for_drag_out();
        let (Some(manager), Some(seat_dev)) = (&self.state.manager, self.state.seats.get(&seat)) else {
            report_done(done, DragOutcome::Cancelled);
            return;
        };
        let qh = self.queue.handle();
        self.state.drag_source.start_drag(
            manager, self.globals.as_ref(), &seat_dev.device, &origin_wl_surface,
            origin_surface, seat, serial, within_app, offers, actions_mask, icon, done,
            &qh, &self.state.wakers, &mut self.state.needs_flush,
        );
        self.flush_if_needed();
    }

    /// Pumps Wayland events and worker replies; returns `true` if the display connection failed.
    #[doc(hidden)] pub fn pump(&mut self) -> bool {
        if self.is_dead() {
            self.state.reply_pending.store(false, Ordering::Release);
            self.mark_dead_and_abandon_clipboard(true);
            self.state.drag_source.abandon_dead_display();
            self.state.on_app_drag_display_lost();
            return true;
        }
        let dispatch_err = self.queue.dispatch_pending(&mut self.state).is_err();
        self.state.drag_source.pump_writers(&self.state.wakers, &mut self.state.needs_flush);
        self.state.reply_pending.store(false, Ordering::Release);
        let mut reaped = 0usize;
        for _ in 0..64 {
            let Ok(reply) = self.reply_rx.try_recv() else { break };
            reaped += 1;
            if let Some(reader) = self.state.readers.remove(&reply.attempt) { reader.join(); }
            self.state.step_seat(reply.seat, Event::ReadComplete { attempt: reply.attempt, outcome: reply.outcome });
        }
        if reaped == 64 {
            self.state.reply_pending.store(true, Ordering::Release);
        }
        self.state.reap_clipboard_workers();
        let cmds_err = self.pump_clipboard_cmds();
        let flush_err = !self.flush_queue();
        let lost = dispatch_err || cmds_err || flush_err || crate::platform::wayland::foreign_connection_is_dead(&self.conn);
        if lost {
            self.state.reply_pending.store(false, Ordering::Release);
            self.mark_dead_and_abandon_clipboard(true);
            self.state.drag_source.on_display_lost();
            self.state.on_app_drag_display_lost();
        }
        lost
    }

    #[doc(hidden)] pub fn take(&mut self, surface: SurfaceId) -> Vec<FileStep> { self.take_surface(surface) }
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.state.tearing_down = true;
        self.state.reply_pending.store(false, Ordering::Release);
        self.state.pending_finishes.clear();
        let dead = self.is_dead();
        self.unlink_clipboard();
        if dead {
            if let Some(owned) = self.state.clipboard.take() { std::mem::forget(owned.source); }
        } else {
            self.state.drop_clipboard(false);
        }
        let workers = std::mem::take(&mut self.state.clipboard_workers);
        workers.iter().for_each(ClipboardWorker::cancel);
        workers.into_iter().for_each(ClipboardWorker::cancel_and_join);
        if dead {
            self.state.drag_source.abandon_dead_display();
            self.state.app_drag.abandon_dead_display();
        } else {
            self.state.drag_source.on_shutdown(&self.conn, &self.state.wakers, &mut self.state.needs_flush);
            self.state.on_app_drag_shutdown();
        }
        ActiveReader::cancel_and_join_all(self.state.readers.drain().map(|(_, r)| r));
        if dead { self.abandon_dead_proxies(); return; }
        drain_queue(&mut self.queue, &mut self.state);
        for &seat_name in super::types::SeatKeys::from_map(&self.state.seats).as_slice() {
            self.state.remove_seat(seat_name, &self.conn);
        }
        for (_, offer) in self.state.offers.drain() { offer.destroy(); }
        self.state.offer_seat.clear();
        self.state.selection.clear();
        self.state.mimes.clear();
        let backend = self.conn.backend();
        if let Some(manager) = self.state.manager.take() { backend.destroy_object(&manager.id()).ok(); }
        if let Some(globals) = self.globals.take() { destroy_globals(&self.conn, globals); }
        drain_queue(&mut self.queue, &mut self.state);
        self.queue.flush().ok();
    }
}
