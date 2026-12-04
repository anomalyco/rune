//! Wayland clipboard backend over `ext_data_control_v1` / `zwlr_data_control_v1` (compiled on
//! all Linux/BSD builds, both default and `wayland_only`).
//!
//! Owns a private Wayland connection on a dedicated `poll(2)` worker thread (zero idle polling):
//! offers arbitrary custom and standard MIME types in one atomic selection, evaluates lazy
//! providers on `send`, fires `ClipboardOffer::on_lost` immediately on `cancelled`, enumerates
//! advertised MIME types, and reads any MIME type with bounded non-blocking pipe I/O.

use std::collections::HashMap;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, event_created_child};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
    zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
};

use super::super::native::SelectionOwnership;
use super::super::offer::{
    ClipboardOffer, MIME_PASSWORD_HINT, SelectionKind, match_mime, normalize_offered_types,
};
use crate::platform::wayland::drain_queue;
use crate::platform::wayland::pipe::ReadOutcome;
use crate::platform::wayland::pipe::unix::{
    CancelToken, DoneFlag, SignalOnDrop, StopSignal, THREAD_JOIN_BOUND, join_bounded, make_pipe,
    read_fd_bounded,
};
use crate::platform::wayland::pipe_write::{MAX_PIPE_WRITE_BYTES, PIPE_WRITE_TIMEOUT};
use crate::platform::wayland::pipe_write::unix::{WriteCancel, write_fd_bounded};

pub(super) const READ_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone)]
enum Manager {
    Ext(ExtDataControlManagerV1),
    Zwlr(ZwlrDataControlManagerV1),
}

impl Manager {
    fn get_device(&self, seat: &WlSeat, qh: &QueueHandle<WlState>, seat_id: u32) -> Device {
        match self {
            Self::Ext(m) => Device::Ext(m.get_data_device(seat, qh, seat_id)),
            Self::Zwlr(m) => Device::Zwlr(m.get_data_device(seat, qh, seat_id)),
        }
    }

    fn create_source(&self, qh: &QueueHandle<WlState>, source_id: u64) -> Source {
        match self {
            Self::Ext(m) => Source::Ext(m.create_data_source(qh, source_id)),
            Self::Zwlr(m) => Source::Zwlr(m.create_data_source(qh, source_id)),
        }
    }

    fn destroy(&self) {
        match self {
            Self::Ext(m) => m.destroy(),
            Self::Zwlr(m) => m.destroy(),
        }
    }
}

enum Device {
    Ext(ExtDataControlDeviceV1),
    Zwlr(ZwlrDataControlDeviceV1),
}

impl Device {
    fn set_selection(&self, source: Option<&Source>) {
        match (self, source) {
            (Self::Ext(d), Some(Source::Ext(s))) => d.set_selection(Some(s)),
            (Self::Ext(d), None) => d.set_selection(None),
            (Self::Zwlr(d), Some(Source::Zwlr(s))) => d.set_selection(Some(s)),
            (Self::Zwlr(d), None) => d.set_selection(None),
            _ => {}
        }
    }

    fn destroy(&self) {
        match self {
            Self::Ext(d) => d.destroy(),
            Self::Zwlr(d) => d.destroy(),
        }
    }
}

enum Source {
    Ext(ExtDataControlSourceV1),
    Zwlr(ZwlrDataControlSourceV1),
}

impl Source {
    fn offer(&self, mime: String) {
        match self {
            Self::Ext(s) => s.offer(mime),
            Self::Zwlr(s) => s.offer(mime),
        }
    }

    fn destroy(&self) {
        match self {
            Self::Ext(s) => s.destroy(),
            Self::Zwlr(s) => s.destroy(),
        }
    }
}

enum Offer {
    Ext(ExtDataControlOfferV1),
    Zwlr(ZwlrDataControlOfferV1),
}

impl Offer {
    fn protocol_id(&self) -> u32 {
        match self {
            Self::Ext(o) => o.id().protocol_id(),
            Self::Zwlr(o) => o.id().protocol_id(),
        }
    }

    fn receive(&self, mime: String, fd: BorrowedFd<'_>) {
        match self {
            Self::Ext(o) => o.receive(mime, fd),
            Self::Zwlr(o) => o.receive(mime, fd),
        }
    }

    fn destroy(&self) {
        match self {
            Self::Ext(o) => o.destroy(),
            Self::Zwlr(o) => o.destroy(),
        }
    }
}

struct WakeOnDrop(Arc<StopSignal>);
impl Drop for WakeOnDrop {
    fn drop(&mut self) { self.0.signal(); }
}

struct ActiveWriter {
    cancel: Arc<WriteCancel>,
    done: DoneFlag,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ActiveWriter {
    fn cancel_and_join(mut self) {
        self.cancel.cancel();
        if let Some(thread) = self.thread.take() {
            let _ = join_bounded(thread, &self.done, THREAD_JOIN_BOUND);
        }
    }
}

/// Tracks clipboard and primary-selection offers per seat, returning offers to destroy only
/// once no seat references them in either slot.
pub(super) struct OfferTable<O> {
    seats: HashMap<u32, (Option<u32>, Option<u32>)>,
    seat_order: Vec<u32>,
    offers: HashMap<u32, (O, Vec<String>)>,
}

impl<O> OfferTable<O> {
    pub(super) fn new() -> Self {
        Self { seats: HashMap::new(), seat_order: Vec::new(), offers: HashMap::new() }
    }

    pub(super) fn add_seat(&mut self, seat_id: u32) {
        if self.seats.contains_key(&seat_id) {
            return;
        }
        self.seats.insert(seat_id, (None, None));
        self.seat_order.push(seat_id);
    }

    fn referenced(&self, pid: u32) -> bool {
        self.seats.values().any(|&(sel, pri)| sel == Some(pid) || pri == Some(pid))
    }

    pub(super) fn remove_seat(&mut self, seat_id: u32) -> Vec<O> {
        self.seat_order.retain(|&id| id != seat_id);
        let mut destroyed = Vec::new();
        if let Some((sel, pri)) = self.seats.remove(&seat_id) {
            for pid in [sel, pri].into_iter().flatten() {
                if !self.referenced(pid)
                    && let Some((offer, _)) = self.offers.remove(&pid)
                {
                    destroyed.push(offer);
                }
            }
        }
        destroyed
    }

    pub(super) fn register_offer(&mut self, pid: u32, offer: O) {
        self.offers.insert(pid, (offer, Vec::new()));
    }

    pub(super) fn offer_mime(&mut self, pid: u32, mime: String) {
        if let Some((_, mimes)) = self.offers.get_mut(&pid) {
            mimes.push(mime);
        }
    }

    pub(super) fn set_seat_offer(
        &mut self,
        seat_id: u32,
        kind: SelectionKind,
        offer: Option<(u32, O)>,
    ) -> Vec<O> {
        let mut destroyed = Vec::new();
        let new_pid = offer.map(|(pid, o)| {
            self.offers.entry(pid).or_insert_with(|| (o, Vec::new()));
            pid
        });
        let old_pid = self.seats.get_mut(&seat_id).and_then(|slot| match kind {
            SelectionKind::Clipboard => std::mem::replace(&mut slot.0, new_pid),
            SelectionKind::Primary => std::mem::replace(&mut slot.1, new_pid),
        });
        if let Some(old) = old_pid
            && Some(old) != new_pid
            && !self.referenced(old)
            && let Some((old_offer, _)) = self.offers.remove(&old)
        {
            destroyed.push(old_offer);
        }
        if let Some(pid) = new_pid
            && !self.referenced(pid)
            && let Some((unused, _)) = self.offers.remove(&pid)
        {
            destroyed.push(unused);
        }
        destroyed
    }

    pub(super) fn current_offer(&self, kind: SelectionKind) -> Option<(&O, &[String])> {
        for &seat_id in &self.seat_order {
            let pid = self.seats.get(&seat_id).and_then(|&(sel, pri)| match kind {
                SelectionKind::Clipboard => sel,
                SelectionKind::Primary => pri,
            });
            if let Some(pid) = pid
                && let Some((offer, mimes)) = self.offers.get(&pid)
            {
                return Some((offer, mimes.as_slice()));
            }
        }
        None
    }

    pub(super) fn drain_offers(&mut self) -> Vec<O> {
        self.seats.clear();
        self.seat_order.clear();
        self.offers.drain().map(|(_, (o, _))| o).collect()
    }
}

struct SeatEntry {
    seat: WlSeat,
    device: Device,
}

struct OwnedSelection {
    offer: ClipboardOffer,
    secret: bool,
    sources: HashMap<u64, Source>,
}

pub(super) struct WlState {
    manager: Manager,
    seats: HashMap<u32, SeatEntry>,
    table: OfferTable<Offer>,
    owned: Option<OwnedSelection>,
    next_source_id: u64,
    writers: Vec<ActiveWriter>,
    ownership: Arc<SelectionOwnership>,
    loop_wake: Arc<StopSignal>,
}

impl WlState {
    fn new(manager: Manager, ownership: Arc<SelectionOwnership>, loop_wake: Arc<StopSignal>) -> Self {
        Self {
            manager,
            seats: HashMap::new(),
            table: OfferTable::new(),
            owned: None,
            next_source_id: 1,
            writers: Vec::new(),
            ownership,
            loop_wake,
        }
    }

    fn sync_ownership(&self) {
        self.ownership.set_active(self.owned.is_some() || !self.writers.is_empty());
    }

    fn add_seat(&mut self, seat_id: u32, seat: WlSeat, qh: &QueueHandle<Self>) {
        if self.seats.contains_key(&seat_id) {
            return;
        }
        let device = self.manager.get_device(&seat, qh, seat_id);
        self.seats.insert(seat_id, SeatEntry { seat, device });
        self.table.add_seat(seat_id);
    }

    fn remove_seat(&mut self, seat_id: u32) {
        for offer in self.table.remove_seat(seat_id) {
            offer.destroy();
        }
        if let Some(entry) = self.seats.remove(&seat_id) {
            entry.device.destroy();
            if entry.seat.version() >= 5 {
                entry.seat.release();
            }
        }
    }

    fn reap_writers(&mut self) {
        let mut i = 0;
        while i < self.writers.len() {
            if self.writers[i].done.is_done() {
                if let Some(thread) = self.writers.swap_remove(i).thread {
                    thread.join().ok();
                }
            } else {
                i += 1;
            }
        }
        self.sync_ownership();
    }

    fn drop_owned(&mut self, fire_lost: bool) {
        if let Some(owned) = self.owned.take() {
            for (_, src) in owned.sources {
                src.destroy();
            }
            if fire_lost {
                owned.offer.fire_lost();
            }
        }
        self.sync_ownership();
    }

    fn write_offer(&mut self, offer: ClipboardOffer, secret: bool, qh: &QueueHandle<Self>) -> Result<(), String> {
        self.reap_writers();
        self.drop_owned(true);
        if self.table.seat_order.is_empty() {
            offer.fire_lost();
            return Err("no Wayland seats available".into());
        }
        let mut sources = HashMap::new();
        let mimes = offer.format_names();
        for &seat_id in &self.table.seat_order {
            let Some(entry) = self.seats.get(&seat_id) else { continue };
            let sid = self.next_source_id;
            self.next_source_id = self.next_source_id.wrapping_add(1).max(1);
            let source = self.manager.create_source(qh, sid);
            for mime in &mimes {
                source.offer(mime.clone());
            }
            if secret && !mimes.iter().any(|m| m == MIME_PASSWORD_HINT) {
                source.offer(MIME_PASSWORD_HINT.to_owned());
            }
            entry.device.set_selection(Some(&source));
            sources.insert(sid, source);
        }
        if sources.is_empty() {
            offer.fire_lost();
            return Err("no Wayland data-control devices available".into());
        }
        self.owned = Some(OwnedSelection { offer, secret, sources });
        self.sync_ownership();
        Ok(())
    }

    fn clear(&mut self) {
        self.drop_owned(true);
        for &seat_id in &self.table.seat_order {
            if let Some(entry) = self.seats.get(&seat_id) {
                entry.device.set_selection(None);
            }
        }
    }

    fn handle_send(&mut self, source_id: u64, mime_type: String, fd: OwnedFd) {
        self.reap_writers();
        let bytes = {
            let Some(owned) = &self.owned else { return };
            if !owned.sources.contains_key(&source_id) {
                return;
            }
            if mime_type == MIME_PASSWORD_HINT && owned.secret {
                Some(b"secret".to_vec())
            } else {
                owned.offer.resolve(&mime_type)
            }
        };
        let Some(bytes) = bytes else { return };
        let Some(cancel) = WriteCancel::new().map(Arc::new) else { return };
        let (done_wait, done_signal) = DoneFlag::new();
        let worker_cancel = Arc::clone(&cancel);
        let wake_on_done = Arc::clone(&self.loop_wake);
        if let Ok(thread) = std::thread::Builder::new()
            .name("rune-wl-clip-write".into())
            .spawn(move || {
                // `_signal` drops before `_wake` so `reap_writers` sees `done.is_done()` immediately.
                let _wake = WakeOnDrop(wake_on_done);
                let _signal = SignalOnDrop(done_signal);
                let _ = write_fd_bounded(fd, &bytes, &worker_cancel, MAX_PIPE_WRITE_BYTES, PIPE_WRITE_TIMEOUT);
            })
        {
            self.writers.push(ActiveWriter { cancel, done: done_wait, thread: Some(thread) });
            self.sync_ownership();
        }
    }

    fn handle_cancelled(&mut self, source_id: u64) {
        let lost_all = if let Some(owned) = &mut self.owned {
            if let Some(src) = owned.sources.remove(&source_id) {
                src.destroy();
            }
            owned.sources.is_empty()
        } else {
            false
        };
        if lost_all {
            self.drop_owned(true);
        }
    }

    fn register_offer(&mut self, offer: Offer) {
        self.table.register_offer(offer.protocol_id(), offer);
    }

    fn offer_mime(&mut self, pid: u32, mime: String) {
        self.table.offer_mime(pid, mime);
    }

    fn set_seat_offer(&mut self, seat_id: u32, kind: SelectionKind, offer: Option<Offer>) {
        let entry = offer.map(|o| (o.protocol_id(), o));
        for old in self.table.set_seat_offer(seat_id, kind, entry) {
            old.destroy();
        }
    }

    fn current_offer(&self, kind: SelectionKind) -> Option<(&Offer, &[String])> {
        self.table.current_offer(kind)
    }

    fn teardown(&mut self) {
        for writer in self.writers.drain(..) {
            writer.cancel_and_join();
        }
        self.drop_owned(false);
        for offer in self.table.drain_offers() {
            offer.destroy();
        }
        for (_, entry) in self.seats.drain() {
            entry.device.destroy();
            if entry.seat.version() >= 5 {
                entry.seat.release();
            }
        }
        self.manager.destroy();
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for WlState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global { name, interface, version }
                if interface == WlSeat::interface().name =>
            {
                let seat = registry.bind::<WlSeat, _, _>(name, version.min(5), qh, name);
                state.add_seat(name, seat, qh);
            }
            wl_registry::Event::GlobalRemove { name } if state.seats.contains_key(&name) => {
                state.remove_seat(name);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlSeat, u32> for WlState {
    fn event(_: &mut Self, _: &WlSeat, _: wl_seat::Event, _: &u32, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ExtDataControlManagerV1, ()> for WlState {
    fn event(_: &mut Self, _: &ExtDataControlManagerV1, _: <ExtDataControlManagerV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwlrDataControlManagerV1, ()> for WlState {
    fn event(_: &mut Self, _: &ZwlrDataControlManagerV1, _: <ZwlrDataControlManagerV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ExtDataControlDeviceV1, u32> for WlState {
    fn event(
        state: &mut Self,
        _: &ExtDataControlDeviceV1,
        event: ext_data_control_device_v1::Event,
        seat_id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_device_v1::Event::DataOffer { id } => state.register_offer(Offer::Ext(id)),
            ext_data_control_device_v1::Event::Selection { id } => state.set_seat_offer(*seat_id, SelectionKind::Clipboard, id.map(Offer::Ext)),
            ext_data_control_device_v1::Event::PrimarySelection { id } => state.set_seat_offer(*seat_id, SelectionKind::Primary, id.map(Offer::Ext)),
            ext_data_control_device_v1::Event::Finished => state.remove_seat(*seat_id),
            _ => {}
        }
    }
    event_created_child!(WlState, ExtDataControlDeviceV1, [
        ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ZwlrDataControlDeviceV1, u32> for WlState {
    fn event(
        state: &mut Self,
        _: &ZwlrDataControlDeviceV1,
        event: zwlr_data_control_device_v1::Event,
        seat_id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_device_v1::Event::DataOffer { id } => state.register_offer(Offer::Zwlr(id)),
            zwlr_data_control_device_v1::Event::Selection { id } => state.set_seat_offer(*seat_id, SelectionKind::Clipboard, id.map(Offer::Zwlr)),
            zwlr_data_control_device_v1::Event::PrimarySelection { id } => state.set_seat_offer(*seat_id, SelectionKind::Primary, id.map(Offer::Zwlr)),
            zwlr_data_control_device_v1::Event::Finished => state.remove_seat(*seat_id),
            _ => {}
        }
    }
    event_created_child!(WlState, ZwlrDataControlDeviceV1, [
        zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ExtDataControlOfferV1, ()> for WlState {
    fn event(state: &mut Self, offer: &ExtDataControlOfferV1, event: ext_data_control_offer_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let ext_data_control_offer_v1::Event::Offer { mime_type } = event {
            state.offer_mime(offer.id().protocol_id(), mime_type);
        }
    }
}

impl Dispatch<ZwlrDataControlOfferV1, ()> for WlState {
    fn event(state: &mut Self, offer: &ZwlrDataControlOfferV1, event: zwlr_data_control_offer_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let zwlr_data_control_offer_v1::Event::Offer { mime_type } = event {
            state.offer_mime(offer.id().protocol_id(), mime_type);
        }
    }
}

impl Dispatch<ExtDataControlSourceV1, u64> for WlState {
    fn event(state: &mut Self, _: &ExtDataControlSourceV1, event: ext_data_control_source_v1::Event, source_id: &u64, _: &Connection, _: &QueueHandle<Self>) {
        match event {
            ext_data_control_source_v1::Event::Send { mime_type, fd } => state.handle_send(*source_id, mime_type, fd),
            ext_data_control_source_v1::Event::Cancelled => state.handle_cancelled(*source_id),
            _ => {}
        }
    }
}

impl Dispatch<ZwlrDataControlSourceV1, u64> for WlState {
    fn event(state: &mut Self, _: &ZwlrDataControlSourceV1, event: zwlr_data_control_source_v1::Event, source_id: &u64, _: &Connection, _: &QueueHandle<Self>) {
        match event {
            zwlr_data_control_source_v1::Event::Send { mime_type, fd } => state.handle_send(*source_id, mime_type, fd),
            zwlr_data_control_source_v1::Event::Cancelled => state.handle_cancelled(*source_id),
            _ => {}
        }
    }
}

pub(super) enum Cmd {
    WriteOffer { offer: ClipboardOffer, secret: bool, reply: mpsc::Sender<Result<(), String>> },
    AvailableFormats { reply: mpsc::Sender<Vec<String>> },
    ReadFormat { kind: SelectionKind, mime: String, max_bytes: usize, reply: mpsc::Sender<Option<Vec<u8>>> },
    Clear { reply: mpsc::Sender<Result<(), String>> },
    Shutdown,
}

pub(super) fn connect_data_control(
    ownership: Arc<SelectionOwnership>,
    loop_wake: Arc<StopSignal>,
) -> Option<(Connection, GlobalList, EventQueue<WlState>, WlState)> {
    let conn = Connection::connect_to_env().ok()?;
    connect_data_control_on(conn, ownership, loop_wake)
}

pub(super) fn connect_data_control_on(
    conn: Connection,
    ownership: Arc<SelectionOwnership>,
    loop_wake: Arc<StopSignal>,
) -> Option<(Connection, GlobalList, EventQueue<WlState>, WlState)> {
    let (globals, mut queue) = registry_queue_init::<WlState>(&conn).ok()?;
    let qh = queue.handle();
    let manager = globals
        .bind::<ExtDataControlManagerV1, _, _>(&qh, 1..=1, ())
        .map(Manager::Ext)
        .or_else(|_| globals.bind::<ZwlrDataControlManagerV1, _, _>(&qh, 1..=2, ()).map(Manager::Zwlr))
        .ok()?;
    let mut state = WlState::new(manager, ownership, loop_wake);
    let seats: Vec<(u32, u32)> = globals.contents().with_list(|list| {
        list.iter()
            .filter(|g| g.interface == WlSeat::interface().name)
            .map(|g| (g.name, g.version))
            .collect()
    });
    for (name, version) in seats {
        let seat = globals.registry().bind::<WlSeat, _, _>(name, version.min(5), &qh, name);
        state.add_seat(name, seat, &qh);
    }
    queue.roundtrip(&mut state).ok()?;
    Some((conn, globals, queue, state))
}

fn read_offer_bytes(
    queue: &mut EventQueue<WlState>,
    state: &mut WlState,
    kind: SelectionKind,
    mime: &str,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    if kind == SelectionKind::Clipboard
        && let Some(owned) = &state.owned
    {
        return owned.offer.resolve(mime).filter(|b| b.len() <= max_bytes);
    }
    queue.roundtrip(state).ok();
    let (read_fd, write_fd) = make_pipe()?;
    {
        let (offer, mimes) = state.current_offer(kind)?;
        let matched = match_mime(mimes, mime)?;
        offer.receive(matched.to_owned(), write_fd.as_fd());
    }
    drop(write_fd);
    queue.flush().ok()?;
    let cancel = CancelToken::new()?;
    match read_fd_bounded(read_fd, &cancel, max_bytes, READ_TIMEOUT) {
        Some(ReadOutcome::Bytes(bytes)) => Some(bytes),
        _ => None,
    }
}

#[allow(unsafe_code)]
pub(super) fn run_loop(
    _conn: Connection,
    _globals: GlobalList,
    mut queue: EventQueue<WlState>,
    mut state: WlState,
    rx: mpsc::Receiver<Cmd>,
    wake: Arc<StopSignal>,
) {
    let qh = queue.handle();
    let wfd = wake.poll_fd();
    loop {
        if !drain_queue(&mut queue, &mut state) {
            break;
        }
        let mut should_exit = false;
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                Cmd::WriteOffer { offer, secret, reply } => {
                    let res = state.write_offer(offer, secret, &qh);
                    queue.flush().ok();
                    reply.send(res).ok();
                }
                Cmd::AvailableFormats { reply } => {
                    let formats = if let Some(owned) = &state.owned {
                        owned.offer.format_names()
                    } else {
                        queue.roundtrip(&mut state).ok();
                        state
                            .current_offer(SelectionKind::Clipboard)
                            .map(|(_, m)| normalize_offered_types(m.iter().cloned()))
                            .unwrap_or_default()
                    };
                    reply.send(formats).ok();
                }
                Cmd::ReadFormat { kind, mime, max_bytes, reply } => {
                    let bytes = read_offer_bytes(&mut queue, &mut state, kind, &mime, max_bytes);
                    reply.send(bytes).ok();
                }
                Cmd::Clear { reply } => {
                    state.clear();
                    queue.flush().ok();
                    reply.send(Ok(())).ok();
                }
                Cmd::Shutdown => {
                    should_exit = true;
                    break;
                }
            }
        }
        if should_exit {
            break;
        }
        state.reap_writers();
        if queue.flush().is_err() {
            break;
        }
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let wl_fd = guard.connection_fd().as_raw_fd();
        let mut pfds = [
            libc::pollfd { fd: wl_fd, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: wfd, events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: `wl_fd` is guarded by `guard` and `wfd` is owned by `wake`.
        let ret = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
        if ret < 0 {
            drop(guard);
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if pfds[1].revents != 0 {
            wake.drain();
        }
        if pfds[0].revents & libc::POLLIN != 0 {
            if let Err(err) = guard.read() {
                let would_block = matches!(
                    &err,
                    wayland_client::backend::WaylandError::Io(io_err)
                        if io_err.kind() == std::io::ErrorKind::WouldBlock
                );
                if !would_block {
                    break;
                }
            }
        } else {
            drop(guard);
        }
        if pfds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            break;
        }
    }
    state.teardown();
    queue.flush().ok();
}

