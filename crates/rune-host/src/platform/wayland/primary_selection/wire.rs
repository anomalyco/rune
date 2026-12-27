//! Wayland wire backend for `zwp_primary_selection_unstable_v1` on winit's shared `wl_display`.
//!
//! Lazily initialized once per `wl_display` strictly after frame 1, with zero background
//! reader threads: incoming `send` and `cancelled` events wake winit through
//! `window::wayland_wake` strictly while our own `zwp_primary_selection_source_v1` is owned.
//! Reuses the shared unwatched serial tracker (`platform::wayland::serial`), bounded pipe
//! reader (`platform::wayland::pipe`), and non-blocking pipe writer (`platform::wayland::pipe_write`).

use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::{Arc, mpsc};

#[cfg(any(test, feature = "test-hooks"))]
use raw_window_handle::RawDisplayHandle;
use rune_core::fx::FxHashMap;
use rune_wayland::backend::Backend;
use rune_wayland::globals::{GlobalList, GlobalListContents, registry_queue_init};
use rune_wayland::protocol::wl_registry::{self, WlRegistry};
use rune_wayland::protocol::wl_seat::{self, WlSeat};
use rune_wayland::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use rune_wayland::wp::primary_selection::zv1::client::zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1;
use rune_wayland::wp::primary_selection::zv1::client::zwp_primary_selection_device_v1::{
    self, ZwpPrimarySelectionDeviceV1,
};
use rune_wayland::wp::primary_selection::zv1::client::zwp_primary_selection_offer_v1::{
    self, ZwpPrimarySelectionOfferV1,
};
use rune_wayland::wp::primary_selection::zv1::client::zwp_primary_selection_source_v1::{
    self, ZwpPrimarySelectionSourceV1,
};

use super::machine::{
    self, Availability, Effect, Event, MAX_PRIMARY_BYTES, OFFERED_MIMES, OfferId,
    PRIMARY_READ_TIMEOUT, SeatId, SourceId, State, WriteFdId,
};
use crate::Waker;
use crate::machine::Attempt;
use crate::platform::wayland::drain_queue;
use crate::platform::wayland::drop::watch::{destroy_globals, seat_globals};
use crate::platform::wayland::pipe::ReadOutcome;
use crate::platform::wayland::pipe::unix::{ActiveReader, CancelToken, make_pipe};
use crate::platform::wayland::pipe_write::PIPE_WRITE_TIMEOUT;
use crate::platform::wayland::pipe_write::unix::ActiveWriter;
use crate::platform::wayland::serial::wire::{SerialGuard, attach as attach_serial, latest_input, latest_selection};

mod lazy;
#[doc(hidden)] pub use lazy::{ClaimDispatch, provide, take_wanted, try_claim, try_claim_offer};

/// Set once any display slot enters `CONTROLLERS` so event-loop polls skip TLS init when unused
/// and LTO can dead-strip primary selection when no selection hook is registered.
static HAS_CONTROLLER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[inline(always)]
#[doc(hidden)] pub fn has_any_controller() -> bool {
    HAS_CONTROLLER.load(std::sync::atomic::Ordering::Acquire)
}

fn register_teardown() {
    HAS_CONTROLLER.store(true, std::sync::atomic::Ordering::Release);
    crate::platform::wayland::teardown::register_display_dead_hook(
        crate::platform::wayland::teardown::DisplayDeadSlot::PrimarySelection,
        mark_display_dead,
    );
    crate::platform::wayland::teardown::register_shutdown_hook(
        crate::platform::wayland::teardown::ShutdownSlot::PrimarySelection,
        shutdown,
    );
}

thread_local! {
    /// One per-`wl_display` primary-selection slot on the UI thread, torn down before `wl_display` closes.
    static CONTROLLERS: RefCell<FxHashMap<usize, DisplaySlot>> = RefCell::new(FxHashMap::default());
}


/// Result of attempting a primary-selection read through `zwp_primary_selection_v1`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[doc(hidden)] pub enum ReadDispatch { Handled, Fallback(String) }

/// UI-thread delivery callback: `(target_field_path, text, wake_needed)`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[doc(hidden)] pub type DeliverFn = Box<dyn FnOnce(String, String, bool)>;

#[doc(hidden)] pub enum DisplaySlot {
    Unavailable,
    Live(Box<Controller>),
}

#[doc(hidden)] pub struct QueueState {
    machine: State,
    manager: Option<ZwpPrimarySelectionDeviceManagerV1>,
    manager_global_name: Option<u32>,
    seats: FxHashMap<SeatId, WlSeat>,
    devices: FxHashMap<SeatId, ZwpPrimarySelectionDeviceV1>,
    offers: FxHashMap<OfferId, ZwpPrimarySelectionOfferV1>,
    sources: FxHashMap<SourceId, ZwpPrimarySelectionSourceV1>,
    source_offers: FxHashMap<SourceId, rune_transfer::ClipboardOffer>,
    next_fd_id: WriteFdId,
    pending_fds: FxHashMap<WriteFdId, OwnedFd>,
    writers: Vec<ActiveWriter>,
    writer_done_tx: mpsc::Sender<()>,
    writer_done_rx: mpsc::Receiver<()>,
    reader: Option<(Attempt, ActiveReader)>,
    cancelled_readers: Vec<ActiveReader>,
    read_done_tx: mpsc::Sender<(Attempt, ReadOutcome)>,
    read_done_rx: mpsc::Receiver<(Attempt, ReadOutcome)>,
    pending_deliveries: FxHashMap<Attempt, DeliverFn>,
    /// Our own middle-click paste waiting for the lazy source's text.
    parked_delivery: Option<DeliverFn>,
    /// The lazy source whose text a peer (or our paste) asked for since the last `take_wanted`.
    wanted: Option<SourceId>,
    selection_lost: bool,
    needs_flush: bool,
    tearing_down: bool,
}

impl QueueState {
    fn new(manager: ZwpPrimarySelectionDeviceManagerV1, manager_global_name: u32) -> Self {
        let (writer_done_tx, writer_done_rx) = mpsc::channel();
        let (read_done_tx, read_done_rx) = mpsc::channel();
        Self {
            machine: State::new(Availability::Available),
            manager: Some(manager),
            manager_global_name: Some(manager_global_name),
            seats: FxHashMap::default(),
            devices: FxHashMap::default(),
            offers: FxHashMap::default(),
            sources: FxHashMap::default(),
            source_offers: FxHashMap::default(),
            next_fd_id: 1,
            pending_fds: FxHashMap::default(),
            writers: Vec::new(),
            writer_done_tx,
            writer_done_rx,
            reader: None,
            cancelled_readers: Vec::new(),
            read_done_tx,
            read_done_rx,
            pending_deliveries: FxHashMap::default(),
            parked_delivery: None,
            wanted: None,
            selection_lost: false,
            needs_flush: false,
            tearing_down: false,
        }
    }

    fn bind_seat(&mut self, registry: &WlRegistry, qh: &QueueHandle<Self>, name: u32, version: u32) {
        if self.tearing_down { return; }
        let Entry::Vacant(entry) = self.seats.entry(name) else { return };
        let seat = registry.bind::<WlSeat, _, _>(name, version.min(5), qh, name);
        entry.insert(seat);
        let effects = machine::step(&mut self.machine, Event::SeatAdded { seat: name });
        self.apply_effects(effects, qh, None, None, true);
        self.needs_flush = true;
    }

    fn remove_seat(&mut self, name: u32, conn: &Connection, qh: &QueueHandle<Self>) {
        let effects = machine::step(&mut self.machine, Event::SeatRemoved { seat: name });
        self.apply_effects(effects, qh, None, None, true);
        if let Some(seat) = self.seats.remove(&name) {
            if seat.version() >= 5 { seat.release(); } else { conn.backend().destroy_object(&seat.id()).ok(); }
            self.needs_flush = true;
        }
    }

    fn reap_finished_workers(&mut self) {
        while self.writer_done_rx.try_recv().is_ok() {
            let _ = machine::step(&mut self.machine, Event::WriterFinished);
        }
        ActiveWriter::reap_done(&mut self.writers);
        ActiveReader::reap_done(&mut self.cancelled_readers);
        if self.reader.as_ref().is_some_and(|(_, r)| r.is_done())
            && let Some((_, r)) = self.reader.take()
        {
            r.join();
        }
    }

    fn drain_completed_reads(&mut self, qh: &QueueHandle<Self>, wake_needed: bool) {
        self.reap_finished_workers();
        let finished: Vec<(Attempt, ReadOutcome)> = self.read_done_rx.try_iter().collect();
        for (attempt, outcome) in finished {
            let effects = machine::step(&mut self.machine, Event::ReadFinished { attempt, outcome });
            self.apply_effects(effects, qh, None, None, wake_needed);
            self.pending_deliveries.remove(&attempt);
        }
    }

    fn spawn_writer(&mut self, fd_id: WriteFdId, bytes: Arc<[u8]>) {
        let Some(fd) = self.pending_fds.remove(&fd_id) else {
            let _ = machine::step(&mut self.machine, Event::WriterFinished);
            return;
        };
        let done_tx = self.writer_done_tx.clone();
        if let Some(writer) = ActiveWriter::spawn(
            "rune-primary-write",
            fd,
            bytes,
            MAX_PRIMARY_BYTES,
            PIPE_WRITE_TIMEOUT,
            move || {
                done_tx.send(()).ok();
            },
        ) {
            self.writers.push(writer);
        } else {
            let _ = machine::step(&mut self.machine, Event::WriterFinished);
        }
    }

    fn start_read(
        &mut self,
        attempt: Attempt,
        offer_id: OfferId,
        mime: String,
        deliver: Option<DeliverFn>,
        wake: Option<Waker>,
    ) {
        let Some(offer) = self.offers.get(&offer_id) else {
            let _ = machine::step(&mut self.machine, Event::ReadFinished { attempt, outcome: ReadOutcome::Error });
            return;
        };
        let (Some((read_fd, write_fd)), Some(cancel)) = (make_pipe(), CancelToken::new().map(Arc::new)) else {
            let _ = machine::step(&mut self.machine, Event::ReadFinished { attempt, outcome: ReadOutcome::Error });
            return;
        };
        offer.receive(mime, write_fd.as_fd());
        drop(write_fd);
        self.needs_flush = true;
        if let Some(d) = deliver { self.pending_deliveries.insert(attempt, d); }
        let done_tx = self.read_done_tx.clone();
        if let Some(reader) = ActiveReader::spawn(
            "rune-primary-read",
            read_fd,
            cancel,
            MAX_PRIMARY_BYTES,
            PRIMARY_READ_TIMEOUT,
            move |outcome| {
                if done_tx.send((attempt, outcome)).is_ok()
                    && let Some(wake) = wake
                {
                    wake();
                }
            },
        ) {
            if let Some((_, prev)) = self.reader.replace((attempt, reader)) {
                prev.cancel();
                self.cancelled_readers.push(prev);
            }
        } else {
            self.pending_deliveries.remove(&attempt);
            let _ = machine::step(&mut self.machine, Event::ReadFinished { attempt, outcome: ReadOutcome::Error });
        }
    }

    fn apply_effects(
        &mut self,
        effects: Vec<Effect>,
        qh: &QueueHandle<Self>,
        mut immediate_deliver: Option<DeliverFn>,
        read_wake: Option<Waker>,
        wake_needed: bool,
    ) {
        for effect in effects {
            match effect {
                Effect::GetDevice { seat } => {
                    if !self.tearing_down
                        && let Some(manager) = self.manager.as_ref()
                        && let Some(wl_seat) = self.seats.get(&seat)
                        && let Entry::Vacant(entry) = self.devices.entry(seat)
                    {
                        entry.insert(manager.get_device(wl_seat, qh, seat));
                        self.needs_flush = true;
                    }
                }
                Effect::DestroyDevice { seat } => {
                    if let Some(dev) = self.devices.remove(&seat) { dev.destroy(); self.needs_flush = true; }
                }
                Effect::DestroyOffer { offer_id } => {
                    if let Some(offer) = self.offers.remove(&offer_id) { offer.destroy(); self.needs_flush = true; }
                }
                Effect::SetSelection { seat, source_id, serial } => {
                    if !self.tearing_down
                        && let Some(manager) = self.manager.as_ref()
                        && let Some(device) = self.devices.get(&seat)
                    {
                        let source = manager.create_source(qh, source_id);
                        lazy::advertise_source_mimes(&source, &self.source_offers, source_id);
                        device.set_selection(Some(&source), serial);
                        self.sources.insert(source_id, source);
                        self.needs_flush = true;
                    }
                }
                Effect::DestroySource { source_id } => {
                    if let Some(offer) = self.source_offers.remove(&source_id) { offer.fire_lost(); }
                    if let Some(src) = self.sources.remove(&source_id) { src.destroy(); self.needs_flush = true; }
                }
                Effect::SelectionLost => { self.selection_lost = true; }
                Effect::SpawnWriter { fd_id, bytes } => self.spawn_writer(fd_id, bytes),
                Effect::CloseFd { fd_id } => { let _ = self.pending_fds.remove(&fd_id); }
                Effect::StartRead { attempt, offer_id, mime } => {
                    self.start_read(attempt, offer_id, mime, immediate_deliver.take(), read_wake.clone());
                }
                Effect::CancelRead { attempt } => {
                    self.pending_deliveries.remove(&attempt);
                    if self.reader.as_ref().is_some_and(|(cur, _)| *cur == attempt)
                        && let Some((_, prev)) = self.reader.take()
                    {
                        prev.cancel();
                        self.cancelled_readers.push(prev);
                    }
                }
                Effect::DeliverText { attempt, target, text } => {
                    let deliver = match attempt {
                        None => immediate_deliver.take().or_else(|| self.parked_delivery.take()),
                        Some(att) => self.pending_deliveries.remove(&att),
                    };
                    if let Some(deliver) = deliver { deliver(target, text.to_string(), wake_needed); }
                }
                Effect::WantText { source_id } => { self.wanted = Some(source_id); }
            }
        }
        // A paste of our own lazy source waits for its text.
        if let Some(deliver) = immediate_deliver && self.machine.has_parked_read() {
            self.parked_delivery = Some(deliver);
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
                if interface == WlSeat::interface().name => state.bind_seat(registry, qh, name, version),
            wl_registry::Event::GlobalRemove { name } => {
                if state.manager_global_name == Some(name) {
                    state.manager_global_name = None;
                    let effects = machine::step(&mut state.machine, Event::DisplayLost);
                    state.apply_effects(effects, qh, None, None, true);
                } else if state.seats.contains_key(&name) {
                    state.remove_seat(name, conn, qh);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlSeat, u32> for QueueState {
    fn event(_: &mut Self, _: &WlSeat, _: wl_seat::Event, _: &u32, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwpPrimarySelectionDeviceManagerV1, ()> for QueueState {
    fn event(
        _: &mut Self,
        _: &ZwpPrimarySelectionDeviceManagerV1,
        _: <ZwpPrimarySelectionDeviceManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {}
}

impl Dispatch<ZwpPrimarySelectionDeviceV1, u32> for QueueState {
    fn event(
        state: &mut Self,
        _: &ZwpPrimarySelectionDeviceV1,
        event: zwp_primary_selection_device_v1::Event,
        seat_name: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            zwp_primary_selection_device_v1::Event::DataOffer { offer } => {
                if state.tearing_down {
                    offer.destroy();
                    state.needs_flush = true;
                    return;
                }
                let offer_id = offer.id().protocol_id();
                state.offers.insert(offer_id, offer);
                let effects = machine::step(&mut state.machine, Event::DataOffer { seat: *seat_name, offer_id });
                state.apply_effects(effects, qh, None, None, true);
            }
            zwp_primary_selection_device_v1::Event::Selection { id } => {
                if state.tearing_down {
                    if let Some(offer) = id { offer.destroy(); state.needs_flush = true; }
                    return;
                }
                let offer_id = id.map(|offer| {
                    let pid = offer.id().protocol_id();
                    state.offers.entry(pid).or_insert(offer);
                    pid
                });
                let effects = machine::step(&mut state.machine, Event::Selection { seat: *seat_name, offer_id });
                state.apply_effects(effects, qh, None, None, true);
            }
            _ => {}
        }
    }

    rune_wayland::event_created_child!(QueueState, ZwpPrimarySelectionDeviceV1, [
        zwp_primary_selection_device_v1::EVT_DATA_OFFER_OPCODE => (ZwpPrimarySelectionOfferV1, ()),
    ]);
}

impl Dispatch<ZwpPrimarySelectionOfferV1, ()> for QueueState {
    fn event(
        state: &mut Self,
        offer: &ZwpPrimarySelectionOfferV1,
        event: zwp_primary_selection_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down { return; }
        if let zwp_primary_selection_offer_v1::Event::Offer { mime_type } = event {
            let _ = machine::step(&mut state.machine, Event::OfferMime { offer_id: offer.id().protocol_id(), mime_type });
        }
    }
}

impl Dispatch<ZwpPrimarySelectionSourceV1, SourceId> for QueueState {
    fn event(
        state: &mut Self,
        _: &ZwpPrimarySelectionSourceV1,
        event: zwp_primary_selection_source_v1::Event,
        source_id: &SourceId,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if state.tearing_down { return; }
        match event {
            zwp_primary_selection_source_v1::Event::Send { mime_type, fd } => {
                state.reap_finished_workers();
                if let Some(offer) = state.source_offers.get(source_id).cloned() {
                    lazy::send_offer_mime(state, &offer, &mime_type, fd);
                    return;
                }
                let fd_id = state.next_fd_id;
                state.next_fd_id = state.next_fd_id.wrapping_add(1).max(1);
                state.pending_fds.insert(fd_id, fd);
                let effects = machine::step(&mut state.machine, Event::SourceSend {
                    source_id: *source_id,
                    mime_type,
                    fd_id,
                });
                state.apply_effects(effects, qh, None, None, true);
            }
            zwp_primary_selection_source_v1::Event::Cancelled => {
                let effects = machine::step(&mut state.machine, Event::SourceCancelled { source_id: *source_id });
                state.apply_effects(effects, qh, None, None, true);
            }
            _ => {}
        }
    }
}

#[doc(hidden)] pub struct Controller {
    display_ptr: usize,
    liveness: Arc<std::sync::atomic::AtomicBool>,
    conn: Connection,
    globals: Option<GlobalList>,
    queue: EventQueue<QueueState>,
    state: QueueState,
    _serial_guard: Option<SerialGuard>,
    dead: bool,
}

impl Controller {
    #[allow(unsafe_code)]
    fn open(display_ptr: usize) -> Option<DisplaySlot> {
        let liveness = crate::platform::wayland::teardown::display_liveness(display_ptr);
        // SAFETY: winit owns `wl_display` while the event loop runs, and `shutdown()` clears
        // every controller strictly before winit closes `wl_display`.
        let backend = unsafe { Backend::from_foreign_display((display_ptr as *mut std::ffi::c_void).cast()) };
        let conn = Connection::from_backend(backend);
        let (globals, mut queue) = registry_queue_init::<QueueState>(&conn).ok()?;
        let qh = queue.handle();

        let manager_global = globals.contents().with_list(|list| {
            list.iter()
                .find(|g| g.interface == ZwpPrimarySelectionDeviceManagerV1::interface().name)
                .map(|g| g.name)
        });
        let Some(manager_name) = manager_global else {
            destroy_globals(&conn, globals);
            queue.flush().ok();
            return Some(DisplaySlot::Unavailable);
        };
        let Ok(manager) = globals.bind::<ZwpPrimarySelectionDeviceManagerV1, _, _>(&qh, 1..=1, ()) else {
            destroy_globals(&conn, globals);
            queue.flush().ok();
            return Some(DisplaySlot::Unavailable);
        };

        let serial_guard = attach_serial(display_ptr);
        let mut state = QueueState::new(manager, manager_name);
        for (name, version) in seat_globals(&globals) {
            state.bind_seat(globals.registry(), &qh, name, version);
        }
        if queue.roundtrip(&mut state).is_err() {
            let effects = machine::step(&mut state.machine, Event::DisplayLost);
            state.apply_effects(effects, &qh, None, None, true);
        }
        state.needs_flush = false;
        queue.flush().ok();
        Some(DisplaySlot::Live(Box::new(Self {
            display_ptr,
            liveness,
            conn,
            globals: Some(globals),
            queue,
            state,
            _serial_guard: serial_guard,
            dead: false,
        })))
    }

    fn is_dead(&self) -> bool {
        self.dead
            || !self.liveness.load(std::sync::atomic::Ordering::Acquire)
            || crate::platform::wayland::foreign_connection_is_dead(&self.conn)
    }

    fn dispatch_pending(&mut self) {
        if self.is_dead() {
            self.dead = true;
            return;
        }
        if self.state.machine.availability() == Availability::Dead { return; }
        let ok = drain_queue(&mut self.queue, &mut self.state);
        if !ok || self.conn.backend().last_error().is_some() {
            let qh = self.queue.handle();
            let effects = machine::step(&mut self.state.machine, Event::DisplayLost);
            self.state.apply_effects(effects, &qh, None, None, true);
            return;
        }
        let qh = self.queue.handle();
        self.state.drain_completed_reads(&qh, true);
        if self.state.needs_flush {
            self.state.needs_flush = false;
            if self.queue.flush().is_err() || self.conn.backend().last_error().is_some() {
                let effects = machine::step(&mut self.state.machine, Event::DisplayLost);
                self.state.apply_effects(effects, &qh, None, None, true);
            }
        }
    }

    fn needs_wake_on_read(&self) -> bool {
        !self.is_dead() && self.state.machine.needs_wake_on_read()
    }

    fn has_pending_events(&self) -> bool {
        self.needs_wake_on_read() && self.queue.prepare_read().is_none()
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.state.tearing_down = true;
        self.state.pending_deliveries.clear();
        self.state.parked_delivery = None;
        self.state.pending_fds.clear();
        if let Some((_, reader)) = self.state.reader.take() { reader.cancel_and_join(); }
        ActiveReader::cancel_and_join_all(self.state.cancelled_readers.drain(..));
        ActiveWriter::cancel_and_join_all(&mut self.state.writers);
        if self.is_dead() {
            self.dead = true;
            crate::platform::wayland::forget_foreign_connection(&self.conn);
            return;
        }
        let _ = drain_queue(&mut self.queue, &mut self.state);
        let qh = self.queue.handle();
        let effects = machine::step(&mut self.state.machine, Event::Shutdown);
        self.state.apply_effects(effects, &qh, None, None, false);
        if let Some(manager) = self.state.manager.take() { manager.destroy(); }
        let backend = self.conn.backend();
        for (_, seat) in self.state.seats.drain() {
            if seat.version() >= 5 { seat.release(); } else { backend.destroy_object(&seat.id()).ok(); }
        }
        if let Some(globals) = self.globals.take() { destroy_globals(&self.conn, globals); }
        let _ = drain_queue(&mut self.queue, &mut self.state);
        self.queue.flush().ok();
    }
}

/// Lazily binds `zwp_primary_selection_device_manager_v1` for `window`'s `wl_display` after frame 1.
#[doc(hidden)] pub fn ensure_for_window(window: &winit::window::Window) {
    use winit::platform::wayland::WindowExtWayland;
    if let Some(ptr) = window.wayland_display_ptr() {
        ensure_for_display_ptr(ptr.as_ptr() as usize);
    }
}

/// Lazily binds `zwp_primary_selection_device_manager_v1` for `event_loop`'s `wl_display`
/// (for overlay-only apps after their first frame).
#[doc(hidden)] pub fn ensure_for_event_loop(event_loop: &winit::event_loop::ActiveEventLoop) {
    use winit::platform::wayland::ActiveEventLoopExtWayland;
    if let Some(ptr) = event_loop.wayland_display_ptr() {
        ensure_for_display_ptr(ptr.as_ptr() as usize);
    }
}

/// Lazily binds `zwp_primary_selection_device_manager_v1` for a raw Wayland display handle.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn ensure_for_display(display: RawDisplayHandle) {
    let RawDisplayHandle::Wayland(display) = display else { return };
    ensure_for_display_ptr(display.display.as_ptr() as usize);
}

#[doc(hidden)] pub fn ensure_for_display_ptr(display_ptr: usize) {
    CONTROLLERS.with(|map| {
        let mut map = map.borrow_mut();
        if let Entry::Vacant(entry) = map.entry(display_ptr)
            && let Some(slot) = Controller::open(display_ptr)
        {
            register_teardown();
            entry.insert(slot);
        }
    });
}

/// Reads the Wayland primary selection via `zwp_primary_selection_v1`, or returns `Fallback`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[doc(hidden)] pub fn try_read(target: String, wake: Waker, deliver: DeliverFn) -> ReadDispatch {
    if !has_any_controller() {
        return ReadDispatch::Fallback(target);
    }
    let mut args = Some((target, wake, deliver));
    let outcome = CONTROLLERS.try_with(|map| {
        let mut map = map.borrow_mut();
        let Some(DisplaySlot::Live(controller)) = map.values_mut().next() else {
            return None;
        };
        let (target, wake, deliver) = args.take()?;
        controller.dispatch_pending();
        if controller.is_dead() || controller.state.machine.availability() == Availability::Dead {
            return Some(ReadDispatch::Handled);
        }
        let preferred_seat = latest_input(controller.display_ptr).map(|c| c.seat);
        let qh = controller.queue.handle();
        let effects = machine::step(&mut controller.state.machine, Event::RequestRead {
            target,
            preferred_seat,
        });
        controller.state.apply_effects(effects, &qh, Some(deliver), Some(wake), true);
        if controller.state.needs_flush {
            controller.state.needs_flush = false;
            controller.queue.flush().ok();
        }
        Some(ReadDispatch::Handled)
    });
    match outcome {
        Ok(Some(dispatched)) => dispatched,
        Ok(None) | Err(_) => match args {
            Some((target, _, _)) => ReadDispatch::Fallback(target),
            None => ReadDispatch::Handled,
        },
    }
}

/// Drains completed off-thread pipe reads into `Client` reply channels on the UI thread.
#[inline]
#[doc(hidden)] pub fn drain_completed_reads(wake_needed: bool) {
    if !has_any_controller() { return; }
    CONTROLLERS.try_with(|map| {
        for slot in map.borrow_mut().values_mut() {
            if let DisplaySlot::Live(controller) = slot {
                let qh = controller.queue.handle();
                controller.state.drain_completed_reads(&qh, wake_needed);
            }
        }
    }).ok();
}

/// Dispatches already-read Wayland events and completed pipe workers on the UI thread.
/// Returns `true` if our owned primary-selection source was cancelled since the last check.
#[inline]
#[doc(hidden)] pub fn dispatch_pending() -> bool {
    if !has_any_controller() { return false; }
    CONTROLLERS.try_with(|map| {
        let mut lost = false;
        for slot in map.borrow_mut().values_mut() {
            if let DisplaySlot::Live(controller) = slot {
                controller.dispatch_pending();
                if std::mem::take(&mut controller.state.selection_lost) { lost = true; }
            }
        }
        lost
    }).unwrap_or(false)
}

/// True strictly while a live controller owns a `zwp_primary_selection_source_v1`.
#[inline]
#[doc(hidden)] pub fn needs_wake_on_read() -> bool {
    if !has_any_controller() { return false; }
    CONTROLLERS.try_with(|map| {
        map.borrow().values().any(|slot| matches!(slot, DisplaySlot::Live(c) if c.needs_wake_on_read()))
    }).unwrap_or(false)
}

/// Syscall-free check for whether an owned primary-selection queue has unread events.
#[inline]
#[doc(hidden)] pub fn has_pending_events() -> bool {
    if !has_any_controller() { return false; }
    CONTROLLERS.try_with(|map| {
        map.borrow().values().any(|slot| matches!(slot, DisplaySlot::Live(c) if c.has_pending_events()))
    }).unwrap_or(false)
}

/// Marks the primary-selection controller for `display_ptr` dead so `Drop` skips
/// `libwayland-client` teardown after a fatal display error or once winit closes `wl_display`.
#[doc(hidden)] pub fn mark_display_dead(display_ptr: usize) {
    if !has_any_controller() { return; }
    CONTROLLERS
        .try_with(|map| {
            if let Ok(mut map) = map.try_borrow_mut()
                && let Some(DisplaySlot::Live(controller)) = map.get_mut(&display_ptr)
            {
                controller.dead = true;
            }
        })
        .ok();
}

/// Tears down all primary-selection controllers strictly before winit closes `wl_display`.
#[doc(hidden)] pub fn shutdown() {
    if !has_any_controller() { return; }
    let drained = CONTROLLERS
        .try_with(|map| {
            map.try_borrow_mut().map(|mut m| std::mem::take(&mut *m)).unwrap_or_default()
        })
        .unwrap_or_default();
    drop(drained);
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn has_controller(display_ptr: usize) -> bool {
    CONTROLLERS.try_with(|map| map.borrow().contains_key(&display_ptr)).unwrap_or(false)
}
