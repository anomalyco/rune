//! Wayland `wl_data_device` file drops and `wl_data_source` drag-out for layer-shell overlays.
//!
//! All interactive `LayerSurface`s on a `wl_display` share one `wl_data_device` hosted by
//! [`SharedDnd`] on [`SharedGlobals`], reusing `platform::wayland::drop::machine` and `WindowMap`
//! for incoming file/text drops while keeping `platform::wayland::drag_source::machine` per
//! surface for outgoing drags. Compositors such as Hyprland and KWin deliver drag-and-drop events
//! only to a client's first `wl_data_device` per seat, while wlroots compositors broadcast to
//! every bound device; sharing one device while at least one interactive overlay is live delivers
//! drops to every overlay exactly once, keeps the device alive when an earlier overlay closes, and
//! releases it once the last interactive overlay drops or disables pointer input. Pipe reads and
//! writes run on bounded, cancellable worker threads so the event loop never blocks, and `wl_shm`
//! is bound lazily only when an outgoing drag renders an icon surface.

mod incoming;
mod outgoing;

use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use rune_core::fx::FxHashMap;
use rune_wayland::protocol::wl_data_device::WlDataDevice;
use rune_wayland::protocol::wl_data_device_manager::WlDataDeviceManager;
use rune_wayland::protocol::wl_data_offer::WlDataOffer;
use rune_wayland::protocol::wl_data_source::WlDataSource;
use rune_wayland::protocol::wl_seat::WlSeat;
use rune_wayland::{EventQueue, Proxy};

use super::super::layer_shell_machine::dnd::{
    self as dnd_machine, DataDeviceSync, DragSerial, DragSerialEvent,
};
use super::globals::SharedGlobals;
use super::{LayerSurface, destroy_proxy};
use rune_transfer::drag_out::DragOutcome;
use crate::machine::{Attempt, Seq};
use crate::platform::wayland::drag_source::icon::shm::DragIconSurface;
use crate::platform::wayland::drag_source::machine::{self as src_machine, DragId, Event as SrcEvent, FdId};
use crate::platform::wayland::drag_source::report_done;
use crate::platform::wayland::drop::machine::{
    self as drop_machine, Event as DropEvent, OfferId, OfferSet, ReadOutcome, State as DropState,
    SurfaceId, WindowMap, WindowToken,
};
use crate::platform::wayland::drop::watch::WakePool;
use crate::platform::wayland::pipe::unix::ActiveReader;
use crate::platform::wayland::pipe_write::unix::ActiveWriter;
use crate::runtime::Waker;
use crate::window::FileStep;

const LAYER_SEAT_ID: u32 = 0;

#[doc(hidden)] pub type Done = Box<dyn FnOnce(DragOutcome)>;

/// User data tag distinguishing a drag icon's `wl_surface` from the overlay's own surface so
/// `wl_surface.enter` / `leave` / `preferred_buffer_scale` on the icon never mutate overlay state.
#[doc(hidden)] pub struct DragIconSurfaceTag;

#[doc(hidden)] pub struct ReadReply {
    attempt: Attempt,
    outcome: ReadOutcome,
}

#[doc(hidden)] pub struct LiveSource {
    source: WlDataSource,
    icon: Option<DragIconSurface>,
    writers: Vec<ActiveWriter>,
}

struct SurfaceFlags {
    step_pending: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
}

struct DndRegistration {
    surface: SurfaceId,
    token: WindowToken,
    device: WlDataDevice,
    step_pending: Arc<AtomicBool>,
    reply_pending: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
}

struct SharedDndState {
    drop_state: DropState,
    pending_offers: OfferSet,
    offers: FxHashMap<OfferId, WlDataOffer>,
    windows: WindowMap,
    surfaces: FxHashMap<WindowToken, SurfaceFlags>,
    drop_seq: Seq,
    readers: FxHashMap<Attempt, ActiveReader>,
    read_reply_tx: mpsc::Sender<ReadReply>,
    reply_pending: Arc<AtomicBool>,
    wakers: WakePool,
    needs_flush: bool,
    tearing_down: bool,
}

struct SharedDndActive {
    queue: EventQueue<SharedDndState>,
    seat: WlSeat,
    device: WlDataDevice,
    read_reply_rx: mpsc::Receiver<ReadReply>,
    state: SharedDndState,
}

fn release_seat(seat: WlSeat) {
    if seat.version() >= 5 {
        seat.release();
    } else {
        destroy_proxy(&seat);
    }
}

impl SharedDndActive {
    fn new(queue: EventQueue<SharedDndState>, seat: WlSeat, device: WlDataDevice) -> Self {
        let (read_reply_tx, read_reply_rx) = mpsc::channel();
        Self {
            queue,
            seat,
            device,
            read_reply_rx,
            state: SharedDndState {
                drop_state: DropState::Idle,
                pending_offers: OfferSet::default(),
                offers: FxHashMap::default(),
                windows: WindowMap::default(),
                surfaces: FxHashMap::default(),
                drop_seq: Seq::default(),
                readers: FxHashMap::default(),
                read_reply_tx,
                reply_pending: Arc::new(AtomicBool::new(false)),
                wakers: WakePool::default(),
                needs_flush: false,
                tearing_down: false,
            },
        }
    }

    fn register(&mut self, surface: SurfaceId, wake: Option<Waker>, muted: bool) -> DndRegistration {
        let token = self.state.windows.register(surface);
        let step_pending = Arc::new(AtomicBool::new(false));
        let muted = Arc::new(AtomicBool::new(muted));
        self.state.surfaces.insert(
            token,
            SurfaceFlags { step_pending: Arc::clone(&step_pending), muted: Arc::clone(&muted) },
        );
        if let Some(wake) = wake {
            self.state.wakers.remove(token);
            self.state.wakers.add(token, wake);
        }
        DndRegistration {
            surface,
            token,
            device: self.device.clone(),
            step_pending,
            reply_pending: Arc::clone(&self.state.reply_pending),
            muted,
        }
    }

    fn teardown_live(mut self) -> Vec<ActiveReader> {
        self.state.tearing_down = true;
        self.state.reply_pending.store(false, Ordering::Release);
        let _ = crate::platform::wayland::drain_queue(&mut self.queue, &mut self.state);
        let _ = drop_machine::step(&mut self.state.drop_seq, &mut self.state.drop_state, DropEvent::Gone);
        let readers: Vec<ActiveReader> = self.state.readers.drain().map(|(_, r)| r).collect();
        for _ in self.state.pending_offers.drain_ids() {}
        for (_, offer) in self.state.offers.drain() {
            offer.destroy();
        }
        if dnd_machine::uses_data_device_release(self.device.version()) {
            self.device.release();
        } else {
            destroy_proxy(&self.device);
        }
        release_seat(self.seat);
        let _ = crate::platform::wayland::drain_queue(&mut self.queue, &mut self.state);
        self.queue.flush().ok();
        while self.read_reply_rx.try_recv().is_ok() {}
        readers
    }

    fn abandon_dead(mut self) -> Vec<ActiveReader> {
        self.state.tearing_down = true;
        self.state.reply_pending.store(false, Ordering::Release);
        let readers: Vec<ActiveReader> = self.state.readers.drain().map(|(_, r)| r).collect();
        for _ in self.state.pending_offers.drain_ids() {}
        for (_, offer) in self.state.offers.drain() {
            std::mem::forget(offer);
        }
        std::mem::forget(self.device);
        std::mem::forget(self.seat);
        while self.read_reply_rx.try_recv().is_ok() {}
        readers
    }
}

/// Per-display shared Wayland `wl_data_device` owned by [`SharedGlobals`] and shared across every
/// interactive [`LayerSurface`] on that `wl_display`.
///
/// Lock ordering invariant: never lock `SharedGlobals::inner` while holding `self.inner`.
#[derive(Default)]
#[doc(hidden)] pub struct SharedDnd {
    has_active: AtomicBool,
    inner: Mutex<Option<SharedDndActive>>,
}

impl SharedDnd {
    fn register(
        &self,
        globals: &SharedGlobals,
        manager: &WlDataDeviceManager,
        surface: SurfaceId,
        wake: Option<Waker>,
        muted: bool,
    ) -> Option<DndRegistration> {
        if globals.is_dead() {
            return None;
        }
        if self.has_active.load(Ordering::Acquire) {
            let mut guard = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(active) = guard.as_mut() {
                return Some(active.register(surface, wake, muted));
            }
        }
        // Bind the shared seat before locking `self.inner` to preserve strict lock ordering.
        let queue = globals.conn().new_event_queue::<SharedDndState>();
        let qh = queue.handle();
        let seat = globals.bind_seat_on(&qh)?;
        if globals.is_dead() {
            std::mem::forget(seat);
            return None;
        }
        let mut guard = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if globals.is_dead() {
            drop(guard);
            std::mem::forget(seat);
            return None;
        }
        if let Some(active) = guard.as_mut() {
            let reg = active.register(surface, wake, muted);
            drop(guard);
            release_seat(seat);
            return Some(reg);
        }
        let device = manager.get_data_device(&seat, &qh, ());
        let mut active = SharedDndActive::new(queue, seat, device);
        let reg = active.register(surface, wake, muted);
        *guard = Some(active);
        self.has_active.store(true, Ordering::Release);
        Some(reg)
    }

    fn set_wake(&self, token: WindowToken, wake: Waker) {
        if !self.has_active.load(Ordering::Acquire) {
            return;
        }
        let guard = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(active) = guard.as_ref() && active.state.surfaces.contains_key(&token) {
            active.state.wakers.remove(token);
            active.state.wakers.add(token, wake);
        }
    }

    fn unregister(&self, reg: DndRegistration, live: bool) {
        if !live {
            std::mem::forget(reg.device);
            self.abandon_dead_display();
            return;
        }
        let mut readers = Vec::new();
        {
            let mut guard = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(active) = guard.as_mut() {
                active.state.wakers.remove(reg.token);
                active.state.surfaces.remove(&reg.token);
                if active.state.windows.unregister(reg.surface, reg.token) {
                    if active.state.windows.is_empty() {
                        if let Some(taken) = guard.take() {
                            self.has_active.store(false, Ordering::Release);
                            readers = taken.teardown_live();
                        }
                    } else {
                        active.state.step_drop(DropEvent::UnregisterWindow {
                            surface: reg.surface,
                            token: reg.token,
                        });
                        if std::mem::take(&mut active.state.needs_flush) {
                            active.queue.flush().ok();
                        }
                    }
                }
            }
        }
        drop(reg);
        if !readers.is_empty() {
            ActiveReader::cancel_and_join_all(readers);
        }
    }

    fn pump(&self, surface: SurfaceId, token: WindowToken, dead: bool) -> (Vec<FileStep>, bool) {
        if dead {
            self.abandon_dead_display();
            return (Vec::new(), false);
        }
        if !self.has_active.load(Ordering::Acquire) {
            return (Vec::new(), false);
        }
        let mut guard = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(active) = guard.as_mut() else {
            return (Vec::new(), false);
        };
        if !crate::platform::wayland::drain_queue(&mut active.queue, &mut active.state) {
            return (Vec::new(), false);
        }
        active.state.reply_pending.store(false, Ordering::Release);
        let mut reaped = 0usize;
        for _ in 0..64 {
            let Ok(reply) = active.read_reply_rx.try_recv() else {
                break;
            };
            reaped += 1;
            if let Some(reader) = active.state.readers.remove(&reply.attempt) {
                reader.join();
            }
            active.state.step_drop(DropEvent::ReadComplete {
                attempt: reply.attempt,
                outcome: reply.outcome,
            });
        }
        if reaped == 64 {
            active.state.reply_pending.store(true, Ordering::Release);
        }
        let steps = if active.state.windows.token(surface) == Some(token) {
            active.state.windows.take(surface)
        } else {
            Vec::new()
        };
        if let Some(flags) = active.state.surfaces.get(&token) {
            flags.step_pending.store(false, Ordering::Release);
        }
        let needs_flush = std::mem::take(&mut active.state.needs_flush);
        (steps, needs_flush)
    }

    fn step_surface(&self, event: DropEvent, dead: bool) -> bool {
        if dead || !self.has_active.load(Ordering::Acquire) {
            return false;
        }
        let mut guard = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(active) = guard.as_mut() else {
            return false;
        };
        active.state.step_drop(event);
        std::mem::take(&mut active.state.needs_flush)
    }

    /// Destroys any remaining shared DnD proxies and cancels active readers on a live display.
    #[doc(hidden)] pub fn teardown(&self) {
        if !self.has_active.load(Ordering::Acquire) {
            return;
        }
        let readers = {
            let mut guard = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            self.has_active.store(false, Ordering::Release);
            guard.take().map(SharedDndActive::teardown_live)
        };
        if let Some(readers) = readers && !readers.is_empty() {
            ActiveReader::cancel_and_join_all(readers);
        }
    }

    /// Cancels active reader threads and forgets shared Wayland proxies without calling into
    /// `libwayland-client`, used when tearing down on a dead or closed display.
    #[doc(hidden)] pub fn abandon_dead_display(&self) {
        if !self.has_active.load(Ordering::Acquire) {
            return;
        }
        let taken = {
            let mut guard = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            self.has_active.store(false, Ordering::Release);
            guard.take()
        };
        if let Some(active) = taken {
            let readers = active.abandon_dead();
            if !readers.is_empty() {
                ActiveReader::cancel_and_join_all(readers);
            }
        }
    }
}

/// Per-`LayerSurface` Wayland drag-and-drop state embedded in `layer_shell::State`.
#[doc(hidden)] pub struct DndState {
    reg: Option<DndRegistration>,
    drag_serial: DragSerial,
    source_state: src_machine::State,
    next_drag_id: DragId,
    next_fd_id: FdId,
    pending_fds: FxHashMap<FdId, OwnedFd>,
    pending_done: FxHashMap<DragId, Done>,
    sources: FxHashMap<DragId, LiveSource>,
    writer_done_tx: mpsc::Sender<DragId>,
    writer_done_rx: mpsc::Receiver<DragId>,
    reply_pending: Arc<AtomicBool>,
    wake: Option<Waker>,
    needs_flush: bool,
    tearing_down: bool,
}

impl Default for DndState {
    fn default() -> Self {
        let (writer_done_tx, writer_done_rx) = mpsc::channel();
        Self {
            reg: None,
            drag_serial: DragSerial::default(),
            source_state: src_machine::State::Idle,
            next_drag_id: 1,
            next_fd_id: 1,
            pending_fds: FxHashMap::default(),
            pending_done: FxHashMap::default(),
            sources: FxHashMap::default(),
            writer_done_tx,
            writer_done_rx,
            reply_pending: Arc::new(AtomicBool::new(false)),
            wake: None,
            needs_flush: false,
            tearing_down: false,
        }
    }
}

impl DndState {
    #[doc(hidden)] pub fn set_wake(&mut self, wake: Waker) {
        self.wake = Some(wake);
    }

    #[doc(hidden)] pub fn has_pending_replies(&self) -> bool {
        self.reply_pending.load(Ordering::Acquire)
            || self.reg.as_ref().is_some_and(|reg| {
                reg.step_pending.load(Ordering::Acquire) || reg.reply_pending.load(Ordering::Acquire)
            })
    }

    #[doc(hidden)] pub fn record_pointer_button(&mut self, serial: u32, inside_overlay: bool, pressed: bool) {
        self.drag_serial.step(DragSerialEvent::PointerButton { serial, inside_overlay, pressed });
    }

    #[doc(hidden)] pub fn record_touch_down(&mut self, serial: u32, inside_overlay: bool) {
        self.drag_serial.step(DragSerialEvent::TouchDown { serial, inside_overlay });
    }

    #[doc(hidden)] pub fn reset_serial(&mut self) {
        self.drag_serial.step(DragSerialEvent::Reset);
    }

    fn mutes_drop_in(&self) -> bool {
        self.source_state.active_seat_within_app() == Some((LAYER_SEAT_ID, false))
    }

    fn sync_muted(&self) {
        if let Some(reg) = &self.reg {
            reg.muted.store(self.mutes_drop_in(), Ordering::Release);
        }
    }

    fn device(&self) -> Option<WlDataDevice> {
        self.reg.as_ref().map(|reg| reg.device.clone())
    }

    fn wake(&self) {
        if let Some(wake) = &self.wake {
            wake();
        }
    }

    /// Cancels every in-flight writer, drag source, and returns the shared-device registration.
    fn teardown(&mut self, connection_live: bool) -> Option<DndRegistration> {
        self.tearing_down = true;
        self.drag_serial.step(DragSerialEvent::Reset);
        self.reply_pending.store(false, Ordering::Release);

        let src_ev = if connection_live { SrcEvent::Shutdown } else { SrcEvent::DisplayLost };
        for effect in src_machine::step(&mut self.source_state, src_ev) {
            self.apply_source_effect(effect);
        }
        self.pending_fds.clear();
        for (_, mut live) in self.sources.drain() {
            ActiveWriter::cancel_and_join_all(&mut live.writers);
            drop(live.icon);
            live.source.destroy();
        }
        for (_, done) in self.pending_done.drain() {
            report_done(done, DragOutcome::Cancelled);
        }
        let reg = self.reg.take();
        if let Some(reg) = &reg {
            reg.muted.store(false, Ordering::Release);
        }
        while self.writer_done_rx.try_recv().is_ok() {}
        reg
    }

    /// Stops local DnD worker threads and forgets every Wayland proxy without calling into
    /// `libwayland-client`, used when dropping a `LayerSurface` on a dead or closed display.
    #[doc(hidden)] pub fn abandon_dead_display(&mut self) {
        self.tearing_down = true;
        self.drag_serial.step(DragSerialEvent::Reset);
        self.reply_pending.store(false, Ordering::Release);
        self.pending_fds.clear();
        for (_, mut live) in self.sources.drain() {
            ActiveWriter::cancel_and_join_all(&mut live.writers);
            std::mem::forget(live.icon);
            std::mem::forget(live.source);
        }
        for (_, done) in self.pending_done.drain() {
            report_done(done, DragOutcome::Cancelled);
        }
        if let Some(reg) = self.reg.take() {
            reg.muted.store(false, Ordering::Release);
            std::mem::forget(reg.device);
        }
        while self.writer_done_rx.try_recv().is_ok() {}
    }
}

impl LayerSurface {
    /// Registers the event loop waker for both outgoing writers and the shared incoming reader pool.
    #[doc(hidden)] pub fn set_dnd_wake(&mut self, wake: Waker) {
        if let Some(reg) = &self.state.dnd.reg {
            self.globals.dnd.set_wake(reg.token, wake.clone());
        }
        self.state.dnd.set_wake(wake);
    }

    /// Registers or unregisters this layer surface with the display's shared `wl_data_device` to
    /// match its input policy and live seat.
    #[doc(hidden)] pub fn sync_data_device(&mut self) {
        let surface_live = !self.state.readiness.closed() && !self.state.readiness.closing();
        let has_device = self.state.dnd.reg.is_some();
        let manager = if !has_device && surface_live && self.state.want_overlay_pointer && self.seat.is_some() {
            self.globals.data_device_manager()
        } else {
            None
        };
        let has_manager = has_device || manager.is_some();
        match dnd_machine::sync_data_device(
            has_device,
            self.state.want_overlay_pointer,
            self.seat.is_some(),
            has_manager,
            surface_live,
        ) {
            DataDeviceSync::Keep => {}
            DataDeviceSync::Create => {
                if let Some(mgr) = manager {
                    self.state.dnd.tearing_down = false;
                    let surface = self.surface.id().protocol_id();
                    let wake = self.state.dnd.wake.clone();
                    let muted = self.state.dnd.mutes_drop_in();
                    if let Some(reg) = self.globals.dnd.register(&self.globals, &mgr, surface, wake, muted) {
                        self.state.dnd.reg = Some(reg);
                        self.state.dnd.needs_flush = true;
                    }
                }
            }
            DataDeviceSync::Destroy => {
                self.teardown_dnd(true);
                self.state.dnd.tearing_down = false;
            }
        }
    }

    /// Reaps finished background pipe writers, pumps the display's shared incoming `wl_data_device`
    /// queue and pipe readers, and delivers any `FileStep`s routed to this surface.
    #[doc(hidden)] pub fn pump_dnd(&mut self) {
        self.state.dnd.reply_pending.store(false, Ordering::Release);
        let mut reaped_writers = 0usize;
        for _ in 0..64 {
            let Ok(drag_id) = self.state.dnd.writer_done_rx.try_recv() else {
                break;
            };
            reaped_writers += 1;
            if let Some(live) = self.state.dnd.sources.get_mut(&drag_id) {
                ActiveWriter::reap_done(&mut live.writers);
            }
            let effects = src_machine::step(&mut self.state.dnd.source_state, SrcEvent::WriterFinished { drag_id });
            for effect in effects {
                self.state.dnd.apply_source_effect(effect);
            }
            self.state.dnd.sync_muted();
        }
        if reaped_writers == 64 {
            self.state.dnd.reply_pending.store(true, Ordering::Release);
        }
        if let Some((surface, token)) = self.state.dnd.reg.as_ref().map(|r| (r.surface, r.token)) {
            let (steps, shared_flush) = self.globals.dnd.pump(surface, token, self.globals.is_dead());
            for step in steps {
                self.state.push_file_step(step);
            }
            if shared_flush {
                self.state.dnd.needs_flush = true;
            }
        }
        if self.state.dnd.needs_flush {
            self.state.dnd.needs_flush = false;
            self.flush_checked();
        }
    }

    /// Cancels all active DnD resources and unregisters from the shared `wl_data_device`.
    #[doc(hidden)] pub fn teardown_dnd(&mut self, connection_live: bool) {
        if let Some(reg) = self.state.dnd.teardown(connection_live) {
            let live = connection_live && !self.globals.is_dead();
            self.globals.dnd.unregister(reg, live);
        }
    }
}
