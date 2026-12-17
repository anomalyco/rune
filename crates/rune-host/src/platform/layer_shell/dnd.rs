//! Wayland `wl_data_device` file drops and `wl_data_source` drag-out for layer-shell overlays.
//!
//! Each interactive `LayerSurface` binds a `wl_data_device` on its private `wl_seat` from the
//! shared `wl_data_device_manager`, reusing `platform::wayland::drop::machine` for incoming file
//! drops and `platform::wayland::drag_source::machine` for outgoing drags. Pipe reads and writes
//! run on bounded, cancellable worker threads so the event loop never blocks, and `wl_shm` is
//! bound lazily only when an outgoing drag renders an icon surface.

mod incoming;
mod outgoing;

use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use rune_core::fx::FxHashMap;
use rune_wayland::protocol::wl_data_device::WlDataDevice;
use rune_wayland::protocol::wl_data_offer::WlDataOffer;
use rune_wayland::protocol::wl_data_source::WlDataSource;
use rune_wayland::Proxy;

use super::super::layer_shell_machine::dnd::{
    self as dnd_machine, DataDeviceSync, DragSerial, DragSerialEvent,
};
use super::{LayerSurface, destroy_proxy};
use rune_transfer::drag_out::DragOutcome;
use crate::machine::{Attempt, Seq};
use crate::platform::wayland::drag_source::icon::shm::DragIconSurface;
use crate::platform::wayland::drag_source::machine::{self as src_machine, DragId, Event as SrcEvent, FdId};
use crate::platform::wayland::drag_source::report_done;
use crate::platform::wayland::drop::machine::{
    self as drop_machine, Event as DropEvent, OfferId, OfferSet, ReadOutcome, State as DropState,
};
use crate::platform::wayland::pipe::unix::ActiveReader;
use crate::platform::wayland::pipe_write::unix::ActiveWriter;
use crate::runtime::Waker;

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

/// Per-`LayerSurface` Wayland drag-and-drop state embedded in `layer_shell::State`.
#[doc(hidden)] pub struct DndState {
    device: Option<WlDataDevice>,
    drag_serial: DragSerial,
    drop_state: DropState,
    pending_offers: OfferSet,
    offers: FxHashMap<OfferId, WlDataOffer>,
    drop_seq: Seq,
    readers: FxHashMap<Attempt, ActiveReader>,
    read_reply_tx: mpsc::Sender<ReadReply>,
    read_reply_rx: mpsc::Receiver<ReadReply>,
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
        let (read_reply_tx, read_reply_rx) = mpsc::channel();
        let (writer_done_tx, writer_done_rx) = mpsc::channel();
        Self {
            device: None,
            drag_serial: DragSerial::default(),
            drop_state: DropState::Idle,
            pending_offers: OfferSet::default(),
            offers: FxHashMap::default(),
            drop_seq: Seq::default(),
            readers: FxHashMap::default(),
            read_reply_tx,
            read_reply_rx,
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

    fn wake(&self) {
        if let Some(wake) = &self.wake {
            wake();
        }
    }

    fn release_device(&mut self) {
        if let Some(device) = self.device.take() {
            if dnd_machine::uses_data_device_release(device.version()) {
                device.release();
            } else {
                destroy_proxy(&device);
            }
            self.needs_flush = true;
        }
    }

    /// Cancels every in-flight reader, writer, drag source, offer, and the `wl_data_device`.
    fn teardown(&mut self, connection_live: bool) {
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

        let _ = drop_machine::step(&mut self.drop_seq, &mut self.drop_state, DropEvent::Gone);
        ActiveReader::cancel_and_join_all(self.readers.drain().map(|(_, r)| r));
        for _ in self.pending_offers.drain_ids() {}
        for (_, offer) in self.offers.drain() {
            offer.destroy();
        }
        self.release_device();
        while self.read_reply_rx.try_recv().is_ok() {}
        while self.writer_done_rx.try_recv().is_ok() {}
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
        ActiveReader::cancel_and_join_all(self.readers.drain().map(|(_, r)| r));
        for _ in self.pending_offers.drain_ids() {}
        for (_, offer) in self.offers.drain() {
            std::mem::forget(offer);
        }
        std::mem::forget(self.device.take());
        while self.read_reply_rx.try_recv().is_ok() {}
        while self.writer_done_rx.try_recv().is_ok() {}
    }
}

impl LayerSurface {
    /// Creates or tears down this layer surface's `wl_data_device` to match its input policy and
    /// live seat.
    #[doc(hidden)] pub fn sync_data_device(&mut self) {
        let surface_live = !self.state.readiness.closed() && !self.state.readiness.closing();
        let has_device = self.state.dnd.device.is_some();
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
                if let (Some(mgr), Some(seat)) = (manager, &self.seat) {
                    self.state.dnd.tearing_down = false;
                    let qh = self.queue.handle();
                    self.state.dnd.device = Some(mgr.get_data_device(seat, &qh, ()));
                    self.state.dnd.needs_flush = true;
                }
            }
            DataDeviceSync::Destroy => {
                self.state.dnd.teardown(true);
                self.state.dnd.tearing_down = false;
            }
        }
    }

    /// Reaps finished background pipe readers and writers, stepping drop/drag-source state.
    #[doc(hidden)] pub fn pump_dnd(&mut self) {
        self.state.dnd.reply_pending.store(false, Ordering::Release);
        for _ in 0..64 {
            let Ok(reply) = self.state.dnd.read_reply_rx.try_recv() else {
                break;
            };
            if let Some(reader) = self.state.dnd.readers.remove(&reply.attempt) {
                reader.join();
            }
            self.state.step_drop(DropEvent::ReadComplete {
                attempt: reply.attempt,
                outcome: reply.outcome,
            });
        }
        for _ in 0..64 {
            let Ok(drag_id) = self.state.dnd.writer_done_rx.try_recv() else {
                break;
            };
            if let Some(live) = self.state.dnd.sources.get_mut(&drag_id) {
                ActiveWriter::reap_done(&mut live.writers);
            }
            let effects = src_machine::step(&mut self.state.dnd.source_state, SrcEvent::WriterFinished { drag_id });
            for effect in effects {
                self.state.dnd.apply_source_effect(effect);
            }
        }
        if self.state.dnd.needs_flush {
            self.state.dnd.needs_flush = false;
            self.flush_checked();
        }
    }

    /// Cancels all active DnD resources (called on connection failure and `Drop`).
    #[doc(hidden)] pub fn teardown_dnd(&mut self, connection_live: bool) {
        self.state.dnd.teardown(connection_live);
    }
}
