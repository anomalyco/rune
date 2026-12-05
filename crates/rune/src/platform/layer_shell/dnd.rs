//! Wayland `wl_data_device` file drops and `wl_data_source` drag-out for layer-shell overlays.
//!
//! Each interactive `LayerSurface` binds a `wl_data_device` on its private `wl_seat` from the
//! shared `wl_data_device_manager`, reusing `platform::wayland::drop::machine` for incoming file
//! drops and `platform::wayland::drag_source::machine` for outgoing drags. Pipe reads and writes
//! run on bounded, cancellable worker threads so the event loop never blocks, and `wl_shm` is
//! bound lazily only when an outgoing drag renders an icon surface.

use std::collections::HashMap;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::DndAction;
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::wl_data_source::{self, WlDataSource};
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum};

use super::super::layer_shell_machine::dnd::{
    self as dnd_machine, DataDeviceSync, DragSerial, DragSerialEvent, EnterRouting,
};
use super::{Input, LayerSurface, State, destroy_proxy};
use crate::drag_out::{DragImage, DragOutStart, DragOutcome};
use crate::machine::{Attempt, Seq};
use crate::platform::wayland::drag_source::icon::PreparedIcon;
use crate::platform::wayland::drag_source::icon::prepare_icon_with_viewport;
use crate::platform::wayland::drag_source::icon::shm::{
    DragIconSurface, build_icon_surface_with_viewport,
};
use crate::platform::wayland::drag_source::machine::{
    self as src_machine, DragId, Effect as SrcEffect, Event as SrcEvent, FdId,
};
use crate::platform::wayland::drag_source::mime::{OfferedMime, dnd_action_mask, offers_from_item};
use crate::platform::wayland::drag_source::report_done;
use std::borrow::Cow;

use crate::platform::wayland::drop::machine::{
    self as drop_machine, Effect as DropEffect, Event as DropEvent, OfferId,
    OfferSet, ReadOutcome, ReadPhase, SelectedAction, State as DropState, SurfaceId,
    WindowToken,
};
use crate::platform::wayland::pipe::unix::{ActiveReader, CancelToken, make_pipe};
use crate::platform::wayland::pipe_write::unix::ActiveWriter;
use crate::platform::wayland::pipe_write::{MAX_PIPE_WRITE_BYTES, PIPE_WRITE_TIMEOUT};
use crate::runtime::Waker;
use crate::window::FileStep;

const LAYER_SURFACE_TOKEN: WindowToken = 1;
const LAYER_SEAT_ID: u32 = 0;

pub(super) type Done = Box<dyn FnOnce(DragOutcome)>;

/// User data tag distinguishing a drag icon's `wl_surface` from the overlay's own surface so
/// `wl_surface.enter` / `leave` / `preferred_buffer_scale` on the icon never mutate overlay state.
pub(super) struct DragIconSurfaceTag;

impl Dispatch<WlSurface, DragIconSurfaceTag> for State {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: wl_surface::Event,
        _: &DragIconSurfaceTag,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

struct ReadReply {
    attempt: Attempt,
    outcome: ReadOutcome,
}

struct LiveSource {
    source: WlDataSource,
    icon: Option<DragIconSurface>,
    writers: Vec<ActiveWriter>,
}

/// Per-`LayerSurface` Wayland drag-and-drop state embedded in `layer_shell::State`.
pub(super) struct DndState {
    device: Option<WlDataDevice>,
    drag_serial: DragSerial,
    drop_state: DropState,
    pending_offers: OfferSet,
    offers: HashMap<OfferId, WlDataOffer>,
    /// Offer received on `wl_data_device.enter` for a foreign surface (another window/overlay or
    /// the outside catcher). Destroyed on `leave`/replacement without calling `accept(None)`.
    foreign_offer: Option<OfferId>,
    drop_seq: Seq,
    readers: HashMap<Attempt, ActiveReader>,
    read_reply_tx: mpsc::Sender<ReadReply>,
    read_reply_rx: mpsc::Receiver<ReadReply>,
    source_state: src_machine::State,
    next_drag_id: DragId,
    next_fd_id: FdId,
    pending_fds: HashMap<FdId, OwnedFd>,
    pending_done: HashMap<DragId, Done>,
    sources: HashMap<DragId, LiveSource>,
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
            offers: HashMap::new(),
            foreign_offer: None,
            drop_seq: Seq::default(),
            readers: HashMap::new(),
            read_reply_tx,
            read_reply_rx,
            source_state: src_machine::State::Idle,
            next_drag_id: 1,
            next_fd_id: 1,
            pending_fds: HashMap::new(),
            pending_done: HashMap::new(),
            sources: HashMap::new(),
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
    pub(super) fn set_wake(&mut self, wake: Waker) {
        self.wake = Some(wake);
    }

    pub(super) fn has_pending_replies(&self) -> bool {
        self.reply_pending.load(Ordering::Acquire)
    }

    pub(super) fn record_pointer_button(&mut self, serial: u32, inside_overlay: bool, pressed: bool) {
        self.drag_serial.step(DragSerialEvent::PointerButton { serial, inside_overlay, pressed });
    }

    pub(super) fn record_touch_down(&mut self, serial: u32, inside_overlay: bool) {
        self.drag_serial.step(DragSerialEvent::TouchDown { serial, inside_overlay });
    }

    pub(super) fn reset_serial(&mut self) {
        self.drag_serial.step(DragSerialEvent::Reset);
    }

    fn mutes_drop_in(&self) -> bool {
        self.source_state.active_seat_within_app() == Some((LAYER_SEAT_ID, false))
    }

    fn destroy_offer(&mut self, offer_id: OfferId) {
        if self.foreign_offer == Some(offer_id) {
            self.foreign_offer = None;
        }
        if let Some(offer) = self.offers.remove(&offer_id) {
            offer.destroy();
            self.needs_flush = true;
        }
    }

    fn clear_foreign_offer(&mut self) {
        if let Some(offer_id) = self.foreign_offer.take() {
            self.destroy_offer(offer_id);
        }
    }

    fn wake(&self) {
        if let Some(wake) = &self.wake {
            wake();
        }
    }

    fn start_read(
        &mut self,
        offer: OfferId,
        mime: Cow<'static, str>,
        max_bytes: usize,
        attempt: Attempt,
        phase: ReadPhase,
    ) {
        let Some(wl_offer) = self.offers.get(&offer) else {
            self.read_reply_tx.send(ReadReply { attempt, outcome: ReadOutcome::Error }).ok();
            self.reply_pending.store(true, Ordering::Release);
            self.wake();
            return;
        };
        let (Some((read_fd, write_fd)), Some(cancel)) = (make_pipe(), CancelToken::new()) else {
            self.read_reply_tx.send(ReadReply { attempt, outcome: ReadOutcome::Error }).ok();
            self.reply_pending.store(true, Ordering::Release);
            self.wake();
            return;
        };
        wl_offer.receive(mime.into_owned(), write_fd.as_fd());
        drop(write_fd);
        self.needs_flush = true;

        let cancel = Arc::new(cancel);
        let reply_tx = self.read_reply_tx.clone();
        let reply_pending = self.reply_pending.clone();
        let wake = self.wake.clone();
        if let Some(reader) = ActiveReader::spawn(
            "rune-layer-drop-read",
            read_fd,
            cancel,
            max_bytes,
            phase.timeout(),
            move |outcome| {
                if reply_tx.send(ReadReply { attempt, outcome }).is_ok() {
                    reply_pending.store(true, Ordering::Release);
                    if let Some(wake) = wake {
                        wake();
                    }
                }
            },
        ) {
            self.readers.insert(attempt, reader);
        } else {
            self.read_reply_tx.send(ReadReply { attempt, outcome: ReadOutcome::Error }).ok();
            self.reply_pending.store(true, Ordering::Release);
            self.wake();
        }
    }

    fn apply_source_effect(&mut self, effect: SrcEffect) {
        match effect {
            SrcEffect::StartDrag { .. } => {}
            SrcEffect::WritePipe { drag_id, fd_id, payload } => {
                let Some(fd) = self.pending_fds.remove(&fd_id) else { return };
                let done_tx = self.writer_done_tx.clone();
                let reply_pending = self.reply_pending.clone();
                let wake = self.wake.clone();
                if let Some(writer) = ActiveWriter::spawn(
                    "rune-layer-drag-write",
                    fd,
                    payload,
                    MAX_PIPE_WRITE_BYTES,
                    PIPE_WRITE_TIMEOUT,
                    move || {
                        done_tx.send(drag_id).ok();
                        reply_pending.store(true, Ordering::Release);
                        if let Some(wake) = wake {
                            wake();
                        }
                    },
                ) {
                    if let Some(live) = self.sources.get_mut(&drag_id) {
                        live.writers.push(writer);
                    } else {
                        writer.cancel_and_join();
                    }
                } else {
                    self.writer_done_tx.send(drag_id).ok();
                    self.reply_pending.store(true, Ordering::Release);
                    self.wake();
                }
            }
            SrcEffect::CloseFd { fd_id } => {
                let _ = self.pending_fds.remove(&fd_id);
            }
            SrcEffect::CancelWriters { drag_id } => {
                if let Some(live) = self.sources.get_mut(&drag_id) {
                    ActiveWriter::cancel_and_join_all(&mut live.writers);
                }
            }
            SrcEffect::DestroySource { drag_id } => {
                if let Some(mut live) = self.sources.remove(&drag_id) {
                    ActiveWriter::cancel_and_join_all(&mut live.writers);
                    drop(live.icon);
                    live.source.destroy();
                }
            }
            SrcEffect::Complete { drag_id, outcome } => {
                if let Some(done) = self.pending_done.remove(&drag_id) {
                    report_done(done, outcome);
                }
            }
            SrcEffect::Flush => {
                self.needs_flush = true;
            }
        }
    }

    fn on_source_event(&mut self, drag_id: DragId, event: wl_data_source::Event) {
        if self.tearing_down {
            return;
        }
        let ev = match event {
            wl_data_source::Event::Target { mime_type } => SrcEvent::Target { drag_id, mime: mime_type },
            wl_data_source::Event::Action { dnd_action } => {
                let mask = match dnd_action {
                    WEnum::Value(a) => a.bits(),
                    WEnum::Unknown(v) => v,
                };
                SrcEvent::Action { drag_id, mask }
            }
            wl_data_source::Event::Send { mime_type, fd } => {
                let fd_id = self.next_fd_id;
                self.next_fd_id = self.next_fd_id.wrapping_add(1).max(1);
                self.pending_fds.insert(fd_id, fd);
                SrcEvent::Send { drag_id, mime: mime_type, fd_id }
            }
            wl_data_source::Event::DndDropPerformed => SrcEvent::DropPerformed { drag_id },
            wl_data_source::Event::DndFinished => SrcEvent::Finished { drag_id },
            wl_data_source::Event::Cancelled => SrcEvent::Cancelled { drag_id },
            _ => return,
        };
        let effects = src_machine::step(&mut self.source_state, ev);
        for effect in effects {
            self.apply_source_effect(effect);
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
        self.foreign_offer = None;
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
    pub(super) fn abandon_dead_display(&mut self) {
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
        self.foreign_offer = None;
        for _ in self.pending_offers.drain_ids() {}
        for (_, offer) in self.offers.drain() {
            std::mem::forget(offer);
        }
        std::mem::forget(self.device.take());
        while self.read_reply_rx.try_recv().is_ok() {}
        while self.writer_done_rx.try_recv().is_ok() {}
    }
}

impl State {
    fn push_file_step(&mut self, mut step: FileStep) {
        let live_mods = self.xkb.as_ref().map(|xkb| super::key_mods(xkb, self.xkb_mod_masks)).unwrap_or_default();
        match &mut step {
            FileStep::EnterWith { mods, .. }
            | FileStep::EnterTextWith { mods, .. }
            | FileStep::EnterFilesAndTextWith { mods, .. }
            | FileStep::MoveWith { mods, .. }
            | FileStep::DropWith { mods, .. }
            | FileStep::DropTextWith { mods, .. }
            | FileStep::DropFilesAndTextWith { mods, .. }
                if *mods == crate::Mods::default() => { *mods = live_mods; }
            _ => {}
        }
        match (&step, self.input.last_mut()) {
            (FileStep::Move(pos), Some(Input::FileDrop(FileStep::Move(prev)))) => { *prev = *pos; return; }
            (FileStep::MoveWith { .. }, Some(Input::FileDrop(prev @ FileStep::MoveWith { .. }))) => { *prev = step; return; }
            _ => {}
        }
        self.input.push(Input::FileDrop(step));
    }

    fn step_drop(&mut self, event: DropEvent) {
        let effects = drop_machine::step(&mut self.dnd.drop_seq, &mut self.dnd.drop_state, event);
        for effect in effects {
            match effect {
                DropEffect::AcceptOffer { offer, serial, mime } => {
                    if let Some(wl_offer) = self.dnd.offers.get(&offer) {
                        wl_offer.accept(serial, mime.map(Cow::into_owned));
                    }
                }
                DropEffect::SetActions { offer, actions, preferred } => {
                    if let Some(wl_offer) = self.dnd.offers.get(&offer)
                        && wl_offer.version() >= 3
                    {
                        wl_offer.set_actions(DndAction::from_bits_truncate(actions), DndAction::from_bits_truncate(preferred));
                    }
                }
                DropEffect::StartRead { offer, mime, max_bytes, attempt, phase } => {
                    if !self.dnd.tearing_down {
                        self.dnd.start_read(offer, mime, max_bytes, attempt, phase);
                    }
                }
                DropEffect::CancelRead(attempt) => {
                    if let Some(reader) = self.dnd.readers.remove(&attempt) {
                        reader.cancel_and_join();
                    }
                }
                DropEffect::FinishOffer(offer) => {
                    if let Some(wl_offer) = self.dnd.offers.get(&offer)
                        && wl_offer.version() >= 3
                    {
                        wl_offer.finish();
                    }
                }
                DropEffect::DestroyOffer(offer) => {
                    self.dnd.destroy_offer(offer);
                }
                DropEffect::Flush => {
                    self.dnd.needs_flush = true;
                }
                DropEffect::EnqueueStep { step, .. } => {
                    if !self.dnd.tearing_down {
                        self.push_file_step(step);
                    }
                }
            }
        }
    }
}

impl Dispatch<WlDataDevice, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.dnd.tearing_down {
            if let wl_data_device::Event::DataOffer { id } = event {
                id.destroy();
            }
            return;
        }
        match event {
            wl_data_device::Event::DataOffer { id: offer } => {
                let offer_id = offer.id().protocol_id();
                let version = offer.version();
                state.dnd.offers.insert(offer_id, offer);
                if let Some(evicted) = state.dnd.pending_offers.insert(offer_id, version) {
                    state.dnd.destroy_offer(evicted);
                }
            }
            wl_data_device::Event::Enter { serial, surface, x, y, id } => {
                let surface_id: SurfaceId = surface.id().protocol_id();
                let is_own = state.surface.as_ref() == Some(&surface);
                let routing = dnd_machine::classify_enter(
                    is_own,
                    state.want_overlay_pointer,
                    state.dnd.mutes_drop_in(),
                );
                let offer_id = id.as_ref().map(|o| o.id().protocol_id());
                let offer_info = offer_id.and_then(|oid| state.dnd.pending_offers.take(oid));
                match routing {
                    EnterRouting::ForeignSurface => {
                        state.dnd.clear_foreign_offer();
                        state.step_drop(DropEvent::Leave);
                        if let Some(oid) = offer_id {
                            state.dnd.foreign_offer = Some(oid);
                        }
                    }
                    EnterRouting::RejectOwnSurface | EnterRouting::AcceptOwnSurface => {
                        state.dnd.clear_foreign_offer();
                        let target = (routing == EnterRouting::AcceptOwnSurface)
                            .then_some(LAYER_SURFACE_TOKEN);
                        state.step_drop(DropEvent::Enter {
                            serial,
                            surface: surface_id,
                            target,
                            x: x as f32,
                            y: y as f32,
                            offer: offer_info,
                        });
                    }
                }
            }
            wl_data_device::Event::Motion { x, y, .. } => {
                state.step_drop(DropEvent::Motion { x: x as f32, y: y as f32 });
            }
            wl_data_device::Event::Leave => {
                state.dnd.clear_foreign_offer();
                state.step_drop(DropEvent::Leave);
            }
            wl_data_device::Event::Drop => {
                state.dnd.clear_foreign_offer();
                state.step_drop(DropEvent::Drop);
            }
            wl_data_device::Event::Selection { id } => {
                if let Some(offer) = id {
                    let offer_id = offer.id().protocol_id();
                    let _ = state.dnd.pending_offers.take(offer_id);
                    if state.dnd.offers.contains_key(&offer_id) {
                        state.dnd.destroy_offer(offer_id);
                    } else {
                        offer.destroy();
                        state.dnd.needs_flush = true;
                    }
                }
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(State, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
}

impl Dispatch<WlDataOffer, ()> for State {
    fn event(
        state: &mut Self,
        offer: &WlDataOffer,
        event: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.dnd.tearing_down {
            return;
        }
        let offer_id = offer.id().protocol_id();
        match event {
            wl_data_offer::Event::Offer { mime_type } => {
                state.dnd.pending_offers.add_mime(offer_id, &mime_type);
            }
            wl_data_offer::Event::Action { dnd_action } => {
                let action = match dnd_action {
                    WEnum::Value(a) => SelectedAction::from_wayland_mask(a.bits()),
                    WEnum::Unknown(_) => SelectedAction::None,
                };
                state.dnd.pending_offers.set_action(offer_id, action);
                state.step_drop(DropEvent::OfferAction { offer: offer_id, action });
            }
            wl_data_offer::Event::SourceActions { source_actions } => {
                let bits = match source_actions {
                    WEnum::Value(a) => a.bits(),
                    WEnum::Unknown(v) => v,
                };
                let actions = drop_machine::drag_operations_from_wayland_mask(bits);
                state.dnd.pending_offers.set_source_actions(offer_id, actions);
                state.step_drop(DropEvent::OfferSourceActions { offer: offer_id, actions });
            }
            _ => {}
        }
    }
}

impl Dispatch<WlDataSource, DragId> for State {
    fn event(
        state: &mut Self,
        _: &WlDataSource,
        event: wl_data_source::Event,
        drag_id: &DragId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.dnd.on_source_event(*drag_id, event);
    }
}

impl LayerSurface {
    /// Creates or tears down this layer surface's `wl_data_device` to match its input policy and
    /// live seat.
    pub(super) fn sync_data_device(&mut self) {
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
    pub(super) fn pump_dnd(&mut self) {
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

    /// Syncs this layer surface's hovered [`crate::DropFeedback`] to `wl_data_offer.accept` / `set_actions`.
    pub(crate) fn set_drop_feedback(&mut self, feedback: Option<&crate::DropFeedback>) {
        let Some(fb) = feedback else { return };
        let (actions, preferred) = drop_machine::wayland_actions_from_feedback(fb);
        let accepted = !fb.accepted_operations().is_empty();
        let surface = self.surface.id().protocol_id();
        self.state.step_drop(DropEvent::SetFeedback { surface, token: LAYER_SURFACE_TOKEN, accepted, actions, preferred });
        if self.state.dnd.needs_flush { self.state.dnd.needs_flush = false; self.flush_checked(); }
    }

    /// Resolves or cancels a pending Wayland v3 `Ask` drop on this layer surface (`Tx::finish_drop`).
    pub(crate) fn finish_drop(&mut self, action: Option<crate::DragOperation>) {
        let surface = self.surface.id().protocol_id();
        self.state.step_drop(DropEvent::FinishAsk { surface, token: LAYER_SURFACE_TOKEN, action });
        if self.state.dnd.needs_flush { self.state.dnd.needs_flush = false; self.flush_checked(); }
    }

    /// Cancels all active DnD resources (called on connection failure and `Drop`).
    pub(super) fn teardown_dnd(&mut self, connection_live: bool) {
        self.state.dnd.teardown(connection_live);
    }

    /// Starts an outgoing Wayland `wl_data_source` drag from this layer-shell surface.
    ///
    /// Invokes `done(DragOutcome::Cancelled)` immediately when the surface is closing, no
    /// `wl_data_device` or press/touch serial is available, or the item offers no MIME data.
    pub fn begin_drag(
        &mut self,
        start: DragOutStart,
        snapshot: Option<DragImage>,
        scale: f32,
        done: Done,
    ) {
        if self.state.readiness.closed() || self.state.readiness.closing() {
            report_done(done, DragOutcome::Cancelled);
            return;
        }
        let Some(serial) = self.state.dnd.drag_serial.get() else {
            report_done(done, DragOutcome::Cancelled);
            return;
        };
        let Some(manager) = self.globals.data_device_manager() else {
            report_done(done, DragOutcome::Cancelled);
            return;
        };
        let Some(device) = self.state.dnd.device.clone() else {
            report_done(done, DragOutcome::Cancelled);
            return;
        };
        let offers: Vec<OfferedMime> = offers_from_item(&start.item);
        let actions_mask = dnd_action_mask(start.item.operations());
        let picture = crate::drag_out::picture(&start.item, snapshot);
        let has_viewporter = self.globals.has_viewporter();
        let mut prepared_icon: Option<PreparedIcon> = picture.as_ref().and_then(|img| {
            prepare_icon_with_viewport(img, start.bounds, start.press, scale, has_viewporter)
        });
        let drag_id = self.state.dnd.next_drag_id;
        self.state.dnd.next_drag_id = self.state.dnd.next_drag_id.wrapping_add(1).max(1);
        self.state.dnd.pending_done.insert(drag_id, done);
        let version = manager.version();
        let with_icon = prepared_icon.is_some();
        let origin_surface = self.surface.id().protocol_id();
        let effects = src_machine::step(&mut self.state.dnd.source_state, SrcEvent::Start {
            drag_id,
            seat: LAYER_SEAT_ID,
            origin_surface,
            serial,
            version,
            within_app: start.item.drops_within_app(),
            offers,
            actions_mask,
            with_icon,
        });
        let qh = self.queue.handle();
        for effect in effects {
            match effect {
                SrcEffect::StartDrag { drag_id, serial, mimes, actions_mask, with_icon, .. } => {
                    let source = manager.create_data_source(&qh, drag_id);
                    for mime in mimes {
                        source.offer(mime);
                    }
                    if let Some(mask) = actions_mask {
                        source.set_actions(DndAction::from_bits_truncate(mask));
                    }
                    let icon_surface = if with_icon
                        && let Some(prep) = prepared_icon.take()
                        && let Some(shm) = self.globals.shm()
                    {
                        let vp = prep.viewport_size.and_then(|_| self.globals.viewporter());
                        build_icon_surface_with_viewport(
                            self.globals.compositor(),
                            &shm,
                            vp.as_ref(),
                            &qh,
                            &prep,
                            DragIconSurfaceTag,
                        )
                    } else {
                        None
                    };
                    device.start_drag(
                        Some(&source),
                        &self.surface,
                        icon_surface.as_ref().map(|i| &i.surface),
                        serial,
                    );
                    self.state.dnd.sources.insert(drag_id, LiveSource {
                        source,
                        icon: icon_surface,
                        writers: Vec::new(),
                    });
                }
                other => self.state.dnd.apply_source_effect(other),
            }
        }
        if self.state.dnd.needs_flush {
            self.state.dnd.needs_flush = false;
            self.flush_checked();
        }
    }
}

