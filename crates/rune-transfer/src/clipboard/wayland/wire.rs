//! Wayland clipboard backend over `ext_data_control_v1` / `zwlr_data_control_v1` (compiled on
//! all Linux/BSD builds, both default and `wayland_only`).
//!
//! Owns a private Wayland connection on a dedicated `poll(2)` worker thread (zero idle polling):
//! offers arbitrary custom and standard MIME types in one atomic selection, evaluates lazy
//! providers on `send`, fires `ClipboardOffer::on_lost` immediately on `cancelled`, enumerates
//! advertised MIME types, and reads any MIME type with bounded non-blocking pipe I/O.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use rune_wayland::globals::{GlobalList, registry_queue_init};
use rune_wayland::protocol::wl_seat::WlSeat;
use rune_wayland::{Connection, EventQueue, Proxy, QueueHandle};

use super::super::native::SelectionOwnership;
use super::super::offer::{
    ClipboardOffer, MIME_PASSWORD_HINT, SelectionKind, match_mime, normalize_offered_types,
};
use super::protocol::{
    DataControlDevice, DataControlHandler, DataControlManager, DataControlOffer, DataControlSource,
    bind_seats, impl_data_control_dispatch, poll_queue, roundtrip_bounded,
};
use crate::pipe::unix::{
    CancelToken, DoneFlag, SignalOnDrop, StopSignal, THREAD_JOIN_BOUND, join_bounded, make_pipe,
    read_fd_bounded, read_fd_bounded_idle,
};
use super::super::{ClipboardReadError, ClipboardReadOptions};
use crate::pipe::drain_queue;
use crate::pipe_write::unix::{WriteCancel, write_fd_bounded};
use crate::pipe_write::{MAX_PIPE_WRITE_BYTES, PIPE_WRITE_TIMEOUT};

pub(super) const READ_TIMEOUT: Duration = Duration::from_secs(2);

struct WakeOnDrop(Arc<StopSignal>);
impl Drop for WakeOnDrop {
    fn drop(&mut self) {
        self.0.signal();
    }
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
        Self {
            seats: HashMap::new(),
            seat_order: Vec::new(),
            offers: HashMap::new(),
        }
    }

    pub(super) fn add_seat(&mut self, seat_id: u32) {
        if let Entry::Vacant(entry) = self.seats.entry(seat_id) {
            entry.insert((None, None));
            self.seat_order.push(seat_id);
        }
    }

    fn referenced(&self, pid: u32) -> bool {
        self.seats
            .values()
            .any(|&(sel, pri)| sel == Some(pid) || pri == Some(pid))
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
        let mut drained: Vec<_> = self.offers.drain().collect();
        drained.sort_unstable_by_key(|(pid, _)| *pid);
        drained.into_iter().map(|(_, (o, _))| o).collect()
    }
}

struct SeatEntry {
    seat: WlSeat,
    device: DataControlDevice,
    primary_supported: bool,
}

struct OwnedSelection {
    offer: ClipboardOffer,
    secret: bool,
    sources: HashMap<u64, (u32, DataControlSource)>,
}

pub(super) struct WlState {
    manager: DataControlManager,
    seats: HashMap<u32, SeatEntry>,
    table: OfferTable<DataControlOffer>,
    owned: Option<OwnedSelection>,
    owned_primary: Option<OwnedSelection>,
    next_source_id: u64,
    writers: Vec<ActiveWriter>,
    ownership: Arc<SelectionOwnership>,
    loop_wake: Arc<StopSignal>,
}

impl WlState {
    fn new(
        manager: DataControlManager,
        ownership: Arc<SelectionOwnership>,
        loop_wake: Arc<StopSignal>,
    ) -> Self {
        Self {
            manager,
            seats: HashMap::new(),
            table: OfferTable::new(),
            owned: None,
            owned_primary: None,
            next_source_id: 1,
            writers: Vec::new(),
            ownership,
            loop_wake,
        }
    }

    #[cfg(any(target_os = "linux", test))]
    pub(super) fn supports_primary_selection(&self) -> bool {
        self.seats.values().any(|entry| entry.primary_supported)
    }

    fn owned_slot(&self, kind: SelectionKind) -> &Option<OwnedSelection> {
        match kind {
            SelectionKind::Clipboard => &self.owned,
            SelectionKind::Primary => &self.owned_primary,
        }
    }

    fn owned_slot_mut(&mut self, kind: SelectionKind) -> &mut Option<OwnedSelection> {
        match kind {
            SelectionKind::Clipboard => &mut self.owned,
            SelectionKind::Primary => &mut self.owned_primary,
        }
    }

    fn sync_ownership(&self) {
        crate::clipboard::watch::set_own_wayland_data_control(self.owned.is_some());
        self.ownership.set_active(
            self.owned.is_some() || self.owned_primary.is_some() || !self.writers.is_empty(),
        );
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

    fn drop_owned(&mut self, kind: SelectionKind, fire_lost: bool) {
        if let Some(owned) = self.owned_slot_mut(kind).take() {
            let mut sources: Vec<_> = owned.sources.into_iter().collect();
            sources.sort_unstable_by_key(|(sid, _)| *sid);
            for (_, (_, src)) in sources {
                src.destroy();
            }
            if fire_lost {
                owned.offer.fire_lost();
            }
        }
        self.sync_ownership();
    }

    fn write_offer(
        &mut self,
        kind: SelectionKind,
        offer: ClipboardOffer,
        secret: bool,
        qh: &QueueHandle<Self>,
    ) -> Result<(), String> {
        self.reap_writers();
        self.drop_owned(kind, true);
        if self.table.seat_order.is_empty() {
            offer.fire_lost();
            return Err("no Wayland seats available".into());
        }
        let mut sources = HashMap::with_capacity(self.table.seat_order.len());
        let mimes = offer.format_names();
        // Loop-invariant: scan the formats for the password hint once, not once per seat.
        let add_hint = secret && !mimes.iter().any(|m| m == MIME_PASSWORD_HINT);
        for &seat_id in &self.table.seat_order {
            let Some(entry) = self.seats.get(&seat_id) else {
                continue;
            };
            if kind == SelectionKind::Primary && !entry.primary_supported {
                continue;
            }
            let sid = self.next_source_id;
            self.next_source_id = self.next_source_id.wrapping_add(1).max(1);
            let source = self.manager.create_source(qh, sid);
            for mime in &mimes {
                source.offer(mime.clone());
            }
            if add_hint {
                source.offer(MIME_PASSWORD_HINT.to_owned());
            }
            match kind {
                SelectionKind::Clipboard => entry.device.set_selection(Some(&source)),
                SelectionKind::Primary => {
                    if !entry.device.set_primary_selection(Some(&source)) {
                        source.destroy();
                        continue;
                    }
                }
            }
            sources.insert(sid, (seat_id, source));
        }
        if sources.is_empty() {
            offer.fire_lost();
            return Err(match kind {
                SelectionKind::Clipboard => "no Wayland data-control devices available".into(),
                SelectionKind::Primary => {
                    "Wayland primary selection is not supported by data-control".into()
                }
            });
        }
        *self.owned_slot_mut(kind) = Some(OwnedSelection {
            offer,
            secret,
            sources,
        });
        self.sync_ownership();
        Ok(())
    }

    fn clear(&mut self) {
        self.drop_owned(SelectionKind::Clipboard, true);
        for &seat_id in &self.table.seat_order {
            if let Some(entry) = self.seats.get(&seat_id) {
                entry.device.set_selection(None);
            }
        }
    }

    /// Clears only seats whose non-secret clipboard source is still owned (not yet cancelled by
    /// the compositor), leaving any peer's selection untouched and firing `on_lost` once.
    fn clear_if_owned(&mut self) -> bool {
        if self.owned.as_ref().is_none_or(|o| o.secret) {
            return false;
        }
        let Some(owned) = self.owned.take() else {
            return false;
        };
        let mut sources: Vec<_> = owned.sources.into_iter().collect();
        sources.sort_unstable_by_key(|(sid, _)| *sid);
        for (_, (seat_id, src)) in sources {
            if let Some(entry) = self.seats.get(&seat_id) {
                entry.device.set_selection(None);
            }
            src.destroy();
        }
        owned.offer.fire_lost();
        self.sync_ownership();
        true
    }

    fn current_offer(&self, kind: SelectionKind) -> Option<(&DataControlOffer, &[String])> {
        self.table.current_offer(kind)
    }

    fn teardown(&mut self) {
        for writer in self.writers.drain(..) {
            writer.cancel_and_join();
        }
        self.drop_owned(SelectionKind::Clipboard, false);
        self.drop_owned(SelectionKind::Primary, false);
        for offer in self.table.drain_offers() {
            offer.destroy();
        }
        let mut seats: Vec<_> = self.seats.drain().collect();
        seats.sort_unstable_by_key(|(seat_id, _)| *seat_id);
        for (_, entry) in seats {
            entry.device.destroy();
            if entry.seat.version() >= 5 {
                entry.seat.release();
            }
        }
        self.manager.destroy();
    }
}

impl DataControlHandler for WlState {
    fn add_seat(&mut self, seat_id: u32, seat: WlSeat, qh: &QueueHandle<Self>) {
        let Entry::Vacant(entry) = self.seats.entry(seat_id) else {
            return;
        };
        let device = self.manager.get_device(&seat, qh, seat_id);
        entry.insert(SeatEntry {
            seat,
            device,
            primary_supported: false,
        });
        self.table.add_seat(seat_id);
    }

    fn has_seat(&self, seat_id: u32) -> bool {
        self.seats.contains_key(&seat_id)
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

    fn on_data_offer(&mut self, offer: DataControlOffer) {
        self.table.register_offer(offer.protocol_id(), offer);
    }

    fn on_selection(&mut self, seat_id: u32, kind: SelectionKind, offer: Option<DataControlOffer>) {
        if kind == SelectionKind::Primary
            && let Some(seat) = self.seats.get_mut(&seat_id)
            && seat.device.supports_primary_selection()
        {
            seat.primary_supported = true;
        }
        let entry = offer.map(|o| (o.protocol_id(), o));
        for old in self.table.set_seat_offer(seat_id, kind, entry) {
            old.destroy();
        }
    }

    fn on_offer_mime(&mut self, offer_id: u32, mime_type: String) {
        self.table.offer_mime(offer_id, mime_type);
    }

    fn on_source_send(&mut self, source_id: u64, mime_type: String, fd: OwnedFd) {
        self.reap_writers();
        let bytes = {
            let Some(owned) = [&self.owned, &self.owned_primary]
                .into_iter()
                .flatten()
                .find(|owned| owned.sources.contains_key(&source_id))
            else {
                return;
            };
            if mime_type == MIME_PASSWORD_HINT && owned.secret {
                Some(b"secret".to_vec())
            } else {
                owned.offer.resolve(&mime_type)
            }
        };
        let Some(bytes) = bytes else {
            return;
        };
        let Some(cancel) = WriteCancel::new().map(Arc::new) else {
            return;
        };
        let (done_wait, done_signal) = DoneFlag::new();
        let worker_cancel = Arc::clone(&cancel);
        let wake_on_done = Arc::clone(&self.loop_wake);
        if let Ok(thread) = std::thread::Builder::new()
            .name("rune-wl-clip-write".into())
            .spawn(move || {
                // `_signal` drops before `_wake` so `reap_writers` sees `done.is_done()` immediately.
                let _wake = WakeOnDrop(wake_on_done);
                let _signal = SignalOnDrop(done_signal);
                let _ = write_fd_bounded(
                    fd,
                    &bytes,
                    &worker_cancel,
                    MAX_PIPE_WRITE_BYTES,
                    PIPE_WRITE_TIMEOUT,
                );
            })
        {
            self.writers.push(ActiveWriter {
                cancel,
                done: done_wait,
                thread: Some(thread),
            });
            self.sync_ownership();
        }
    }

    fn on_source_cancelled(&mut self, source_id: u64) {
        for kind in [SelectionKind::Clipboard, SelectionKind::Primary] {
            let lost_all = if let Some(owned) = self.owned_slot_mut(kind) {
                if let Some((_, src)) = owned.sources.remove(&source_id) {
                    src.destroy();
                    owned.sources.is_empty()
                } else {
                    false
                }
            } else {
                false
            };
            if lost_all {
                self.drop_owned(kind, true);
            }
        }
    }
}

impl_data_control_dispatch!(WlState);

pub(super) enum Cmd {
    WriteOffer {
        kind: SelectionKind,
        offer: ClipboardOffer,
        secret: bool,
        cancelled: Arc<AtomicBool>,
        reply: mpsc::Sender<Result<(), String>>,
    },
    AvailableFormats {
        reply: mpsc::Sender<Vec<String>>,
    },
    ReadFormat {
        kind: SelectionKind,
        mime: String,
        options: ClipboardReadOptions,
        reply: mpsc::Sender<Result<Vec<u8>, ClipboardReadError>>,
    },
    Clear {
        reply: mpsc::Sender<Result<(), String>>,
    },
    ClearIfOwned {
        reply: mpsc::Sender<Result<bool, String>>,
    },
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
    let manager = DataControlManager::bind(&globals, &qh)?;
    let mut state = WlState::new(manager, ownership, loop_wake);
    bind_seats(&globals, &mut state, &qh);
    if !roundtrip_bounded(&conn, &mut queue, &mut state, READ_TIMEOUT) {
        state.teardown();
        queue.flush().ok();
        return None;
    }
    Some((conn, globals, queue, state))
}

fn read_offer_bytes(
    conn: &Connection,
    queue: &mut EventQueue<WlState>,
    state: &mut WlState,
    kind: SelectionKind,
    mime: &str,
    opts: &ClipboardReadOptions,
) -> Result<Vec<u8>, ClipboardReadError> {
    if opts.is_cancelled() {
        return Err(ClipboardReadError::Cancelled);
    }
    if let Some(owned) = state.owned_slot(kind) {
        return opts.apply_to_bytes(owned.offer.resolve(mime));
    }
    let rt_timeout = opts.idle_timeout.map_or(READ_TIMEOUT, |d| d.min(READ_TIMEOUT));
    if !roundtrip_bounded(conn, queue, state, rt_timeout) {
        return Err(ClipboardReadError::TimedOut);
    }
    let (read_fd, write_fd) = make_pipe().ok_or(ClipboardReadError::Failed)?;
    {
        let (offer, mimes) = state.current_offer(kind).ok_or(ClipboardReadError::Unavailable)?;
        let matched = match_mime(mimes, mime).ok_or(ClipboardReadError::Unavailable)?;
        offer.receive(matched.to_owned(), write_fd.as_fd());
    }
    drop(write_fd);
    queue.flush().map_err(|_| ClipboardReadError::Failed)?;
    let cancel = CancelToken::new().ok_or(ClipboardReadError::Failed)?;
    let max_bytes = opts.effective_max_bytes();
    let outcome = if opts.idle_timeout.is_some() || opts.cancel_flag().is_some() {
        read_fd_bounded_idle(read_fd, &cancel, max_bytes, opts.idle_timeout.unwrap_or(READ_TIMEOUT), opts.cancel_flag())
    } else {
        read_fd_bounded(read_fd, &cancel, max_bytes, READ_TIMEOUT)
    };
    ClipboardReadError::from_pipe_outcome(outcome)
}

pub(super) fn run_loop(
    conn: Connection,
    _globals: GlobalList,
    mut queue: EventQueue<WlState>,
    mut state: WlState,
    rx: mpsc::Receiver<Cmd>,
    wake: Arc<StopSignal>,
) {
    let qh = queue.handle();
    loop {
        if !drain_queue(&mut queue, &mut state) {
            break;
        }
        let mut should_exit = false;
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                Cmd::WriteOffer {
                    kind,
                    offer,
                    secret,
                    cancelled,
                    reply,
                } => {
                    if cancelled.swap(true, Ordering::AcqRel) {
                        continue;
                    }
                    let res = state.write_offer(kind, offer, secret, &qh);
                    queue.flush().ok();
                    reply.send(res).ok();
                }
                Cmd::AvailableFormats { reply } => {
                    let formats = if let Some(owned) = &state.owned {
                        owned.offer.format_names()
                    } else if roundtrip_bounded(&conn, &mut queue, &mut state, READ_TIMEOUT) {
                        state
                            .current_offer(SelectionKind::Clipboard)
                            .map(|(_, m)| normalize_offered_types(m.iter().cloned()))
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    reply.send(formats).ok();
                }
                Cmd::ReadFormat {
                    kind,
                    mime,
                    options,
                    reply,
                } => {
                    let res =
                        read_offer_bytes(&conn, &mut queue, &mut state, kind, &mime, &options);
                    reply.send(res).ok();
                }
                Cmd::Clear { reply } => {
                    state.clear();
                    queue.flush().ok();
                    reply.send(Ok(())).ok();
                }
                Cmd::ClearIfOwned { reply } => {
                    let cleared = state.clear_if_owned();
                    if cleared { queue.flush().ok(); }
                    reply.send(Ok(cleared)).ok();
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
        if queue.flush().is_err() || !poll_queue(&mut queue, &wake) {
            break;
        }
    }
    state.teardown();
    queue.flush().ok();
}
