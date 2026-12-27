//! Linux / BSD opt-in push clipboard watcher and active revision tracker:
//! 1. Wayland `ext_data_control_v1` / `zwlr_data_control_v1` selection events on a private
//!    `poll(2)` thread (works focused and unfocused, zero idle polling).
//! 2. Focused-only `wl_data_device.selection` events on Wayland compositors without data-control
//!    (such as GNOME), reusing winit's shared `wl_data_device` controller.
//! 3. X11 `XFixesSelectSelectionInput` on `CLIPBOARD` (`#[cfg(x11)]`) on a private `poll(2)`
//!    thread (zero idle polling).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use rune_wayland::ext::data_control::v1::client::ext_data_control_manager_v1::ExtDataControlManagerV1;
use rune_wayland::protocol::wl_registry::{self, WlRegistry};
use rune_wayland::protocol::wl_seat::WlSeat;
use rune_wayland::wlr::data_control::v1::client::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1;
use rune_wayland::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};

use super::{ClipboardChange, ClipboardOwner, EmitFn, LinuxRevisionGuard, SelectionTracker};
use crate::clipboard::lock;
use crate::clipboard::offer::SelectionKind;
use crate::clipboard::wayland::protocol::{
    DataControlDevice, DataControlHandler, DataControlManager, DataControlOffer,
    impl_data_control_dispatch, poll_queue, roundtrip_bounded,
};
use crate::pipe::drain_queue;
use crate::pipe::unix::{DoneFlag, SignalOnDrop, StopSignal, THREAD_JOIN_BOUND, join_bounded};

struct FocusedState {
    emit: EmitFn,
    revision: LinuxRevisionGuard,
    tracker: SelectionTracker,
}

static FOCUSED_ACTIVE: AtomicBool = AtomicBool::new(false);
static FOCUSED_STATE: Mutex<Option<FocusedState>> = Mutex::new(None);

#[inline]
pub(super) fn is_focused_active() -> bool {
    FOCUSED_ACTIVE.load(Ordering::Acquire)
}

pub(super) fn notify_focused_selection_detail(
    seat_id: u32,
    has_offer: bool,
    is_own: bool,
    formats: Vec<String>,
) {
    if !is_focused_active() {
        return;
    }
    let pending = {
        let mut guard = lock(&FOCUSED_STATE);
        let Some(state) = guard.as_mut() else {
            return;
        };
        if !state.tracker.step(seat_id, has_offer) {
            return;
        }
        let rev = state.revision.bump();
        (Arc::clone(&state.emit), rev)
    };
    if super::has_detail_subscribers() {
        let owner = if !has_offer {
            ClipboardOwner::Empty
        } else if is_own {
            ClipboardOwner::Own
        } else {
            ClipboardOwner::Foreign
        };
        super::stage_pending_detail(pending.1, ClipboardChange::new(owner, formats));
    }
    (pending.0)(Some(pending.1));
}

#[allow(dead_code)] // Variants hold RAII watchers for their Drop impls.
pub(super) enum LinuxClipboardWatch {
    WaylandDataControl(ThreadWatch),
    WaylandFocused(FocusedWatch),
    #[cfg(feature = "x11")]
    X11Fixes(ThreadWatch),
}

impl LinuxClipboardWatch {
    pub(super) fn start(emit: EmitFn) -> Option<(Self, u64)> {
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            match start_wayland(Arc::clone(&emit)) {
                WaylandAttempt::DataControl(w, rev) => {
                    return Some((Self::WaylandDataControl(w), rev));
                }
                WaylandAttempt::FocusedOnly => {
                    let (w, rev) = FocusedWatch::start(emit);
                    return Some((Self::WaylandFocused(w), rev));
                }
                WaylandAttempt::NotRunning => {}
            }
        }
        #[cfg(feature = "x11")]
        if std::env::var_os("DISPLAY").is_some()
            && let Some((w, rev)) = start_x11(emit)
        {
            return Some((Self::X11Fixes(w), rev));
        }
        None
    }
}

pub(super) struct FocusedWatch {
    revision: LinuxRevisionGuard,
}

impl FocusedWatch {
    fn start(emit: EmitFn) -> (Self, u64) {
        let (revision, initial) = LinuxRevisionGuard::acquire();
        *lock(&FOCUSED_STATE) = Some(FocusedState {
            emit,
            revision: revision.clone(),
            tracker: SelectionTracker::default(),
        });
        FOCUSED_ACTIVE.store(true, Ordering::Release);
        (Self { revision }, initial)
    }
}

impl Drop for FocusedWatch {
    fn drop(&mut self) {
        FOCUSED_ACTIVE.store(false, Ordering::Release);
        let prev = lock(&FOCUSED_STATE).take();
        drop(prev);
        self.revision.deactivate_now();
    }
}

pub(super) struct ThreadWatch {
    stop: Arc<AtomicBool>,
    wake: Arc<StopSignal>,
    done: DoneFlag,
    revision: LinuxRevisionGuard,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for ThreadWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.wake.signal();
        self.revision.deactivate_now();
        if let Some(thread) = self.thread.take()
            && thread.thread().id() != std::thread::current().id()
        {
            let _ = join_bounded(thread, &self.done, THREAD_JOIN_BOUND);
        }
    }
}

// ---------------------------------------------------------------------------
// Wayland ext_data_control_v1 / zwlr_data_control_v1
// ---------------------------------------------------------------------------

enum WaylandAttempt {
    DataControl(ThreadWatch, u64),
    FocusedOnly,
    NotRunning,
}

struct WlWatchState {
    manager: Option<DataControlManager>,
    ext_manager: Option<(u32, u32)>,
    zwlr_manager: Option<(u32, u32)>,
    pending_seats: Vec<(u32, u32)>,
    seats: HashMap<u32, (WlSeat, DataControlDevice)>,
    pending_offers: HashMap<u32, DataControlOffer>,
    pending_mimes: HashMap<u32, Vec<String>>,
    tracker: SelectionTracker,
    ready: bool,
    emit: EmitFn,
    revision: Option<LinuxRevisionGuard>,
}

impl WlWatchState {
    fn new(emit: EmitFn) -> Self {
        Self {
            manager: None,
            ext_manager: None,
            zwlr_manager: None,
            pending_seats: Vec::new(),
            seats: HashMap::new(),
            pending_offers: HashMap::new(),
            pending_mimes: HashMap::new(),
            tracker: SelectionTracker::default(),
            ready: false,
            emit,
            revision: None,
        }
    }

    fn bind_initial(&mut self, registry: &WlRegistry, qh: &QueueHandle<Self>) -> bool {
        let manager = if let Some((name, _)) = self.ext_manager.take() {
            DataControlManager::Ext(registry.bind::<ExtDataControlManagerV1, (), _>(name, 1, qh, ()))
        } else if let Some((name, version)) = self.zwlr_manager.take() {
            DataControlManager::Zwlr(registry.bind::<ZwlrDataControlManagerV1, (), _>(
                name,
                version.min(2),
                qh,
                (),
            ))
        } else {
            self.pending_seats.clear();
            return false;
        };
        self.zwlr_manager = None;
        self.manager = Some(manager);
        let seats = std::mem::take(&mut self.pending_seats);
        for (name, version) in seats {
            let seat = registry.bind::<WlSeat, u32, _>(name, version.min(5), qh, name);
            self.add_seat(name, seat, qh);
        }
        true
    }

    fn consume_offer(&mut self, offer: Option<DataControlOffer>) -> (bool, Vec<String>) {
        let Some(offer) = offer else {
            return (false, Vec::new());
        };
        let pid = offer.protocol_id();
        self.pending_offers.remove(&pid);
        let mimes = self.pending_mimes.remove(&pid).unwrap_or_default();
        offer.destroy();
        (true, mimes)
    }

    fn on_clipboard_selection(&mut self, seat_id: u32, offer: Option<DataControlOffer>) {
        let (has_offer, mimes) = self.consume_offer(offer);
        let changed = self.tracker.step(seat_id, has_offer);
        if self.ready
            && changed
            && let Some(revision) = &self.revision
        {
            let rev = revision.bump();
            if super::has_detail_subscribers() {
                let change = if !has_offer {
                    ClipboardChange::new(ClipboardOwner::Empty, Vec::new())
                } else {
                    let is_own = crate::clipboard::wayland::owns_clipboard()
                        || super::is_own_wayland_data_control();
                    let owner = if is_own { ClipboardOwner::Own } else { ClipboardOwner::Foreign };
                    ClipboardChange::new(owner, crate::clipboard::normalize_offered_types(mimes))
                };
                super::stage_pending_detail(rev, change);
            }
            (self.emit)(Some(rev));
        }
    }

    fn on_primary_selection(&mut self, offer: Option<DataControlOffer>) {
        let _ = self.consume_offer(offer);
    }

    fn teardown(&mut self) {
        self.tracker.clear();
        self.pending_mimes.clear();
        let mut pending: Vec<_> = self.pending_offers.drain().collect();
        pending.sort_unstable_by_key(|(pid, _)| *pid);
        for (_, offer) in pending {
            offer.destroy();
        }
        let mut seats: Vec<_> = self.seats.drain().collect();
        seats.sort_unstable_by_key(|(seat_id, _)| *seat_id);
        for (_, (seat, dev)) in seats {
            dev.destroy();
            if seat.version() >= 5 {
                seat.release();
            }
        }
        if let Some(manager) = self.manager.take() {
            manager.destroy();
        }
    }
}

impl DataControlHandler for WlWatchState {
    fn add_seat(&mut self, seat_id: u32, seat: WlSeat, qh: &QueueHandle<Self>) {
        let Some(manager) = &self.manager else {
            if seat.version() >= 5 {
                seat.release();
            }
            return;
        };
        let device = manager.get_device(&seat, qh, seat_id);
        if let Some((old_seat, old_dev)) = self.seats.insert(seat_id, (seat, device)) {
            old_dev.destroy();
            if old_seat.version() >= 5 {
                old_seat.release();
            }
        }
    }

    fn has_seat(&self, seat_id: u32) -> bool {
        self.seats.contains_key(&seat_id)
    }

    fn remove_seat(&mut self, seat_id: u32) {
        self.tracker.remove_seat(seat_id);
        if let Some((seat, dev)) = self.seats.remove(&seat_id) {
            dev.destroy();
            if seat.version() >= 5 {
                seat.release();
            }
        }
    }

    fn on_data_offer(&mut self, offer: DataControlOffer) {
        self.pending_offers.insert(offer.protocol_id(), offer);
    }

    fn on_offer_mime(&mut self, offer_id: u32, mime_type: String) {
        if super::has_detail_subscribers() {
            self.pending_mimes.entry(offer_id).or_default().push(mime_type);
        }
    }

    fn on_selection(&mut self, seat_id: u32, kind: SelectionKind, offer: Option<DataControlOffer>) {
        match kind {
            SelectionKind::Clipboard => self.on_clipboard_selection(seat_id, offer),
            SelectionKind::Primary => self.on_primary_selection(offer),
        }
    }
}

impl Dispatch<WlRegistry, ()> for WlWatchState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global { name, interface, version } => {
                if state.manager.is_some() {
                    if interface == WlSeat::interface().name {
                        let seat = registry.bind::<WlSeat, u32, _>(name, version.min(5), qh, name);
                        DataControlHandler::add_seat(state, name, seat, qh);
                    }
                } else if interface == ExtDataControlManagerV1::interface().name && version >= 1 {
                    state.ext_manager.get_or_insert((name, version));
                } else if interface == ZwlrDataControlManagerV1::interface().name && version >= 1 {
                    state.zwlr_manager.get_or_insert((name, version));
                } else if interface == WlSeat::interface().name {
                    state.pending_seats.push((name, version));
                }
            }
            wl_registry::Event::GlobalRemove { name } => {
                if state.manager.is_some() {
                    if DataControlHandler::has_seat(state, name) {
                        DataControlHandler::remove_seat(state, name);
                    }
                } else {
                    if state.ext_manager.is_some_and(|(n, _)| n == name) {
                        state.ext_manager = None;
                    }
                    if state.zwlr_manager.is_some_and(|(n, _)| n == name) {
                        state.zwlr_manager = None;
                    }
                    state.pending_seats.retain(|&(n, _)| n != name);
                }
            }
            _ => {}
        }
    }
}

impl_data_control_dispatch!(WlWatchState);

enum WlReady {
    DataControl(LinuxRevisionGuard, u64),
    FocusedOnly,
    NotRunning,
}

fn start_wayland(emit: EmitFn) -> WaylandAttempt {
    start_wayland_with(emit, || Connection::connect_to_env().ok(), Duration::from_secs(2))
}

fn start_wayland_with(
    emit: EmitFn,
    connect: impl FnOnce() -> Option<Connection> + Send + 'static,
    roundtrip_timeout: Duration,
) -> WaylandAttempt {
    let Some(wake) = StopSignal::new().map(Arc::new) else {
        return WaylandAttempt::NotRunning;
    };
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::channel();
    let (done_wait, done_signal) = DoneFlag::new();
    let stop_bg = Arc::clone(&stop);
    let wake_bg = Arc::clone(&wake);
    let Ok(thread) = std::thread::Builder::new()
        .name("rune-wl-clip-watch".into())
        .spawn(move || {
            let _signal = SignalOnDrop(done_signal);
            let Some(conn) = connect() else {
                ready_tx.send(WlReady::NotRunning).ok();
                return;
            };
            let mut queue = conn.new_event_queue::<WlWatchState>();
            let qh = queue.handle();
            let registry = conn.display().get_registry(&qh, ());
            let mut state = WlWatchState::new(emit);
            let deadline = rune_core::time::now() + roundtrip_timeout;
            if !roundtrip_bounded(&conn, &mut queue, &mut state, roundtrip_timeout) {
                ready_tx.send(WlReady::NotRunning).ok();
                return;
            }
            if !state.bind_initial(&registry, &qh) {
                ready_tx.send(WlReady::FocusedOnly).ok();
                return;
            }
            let remaining = deadline.saturating_duration_since(rune_core::time::now());
            if remaining.is_zero() || !roundtrip_bounded(&conn, &mut queue, &mut state, remaining) {
                state.teardown();
                queue.flush().ok();
                ready_tx.send(WlReady::NotRunning).ok();
                return;
            }
            let (revision, initial) = LinuxRevisionGuard::acquire();
            state.revision = Some(revision.clone());
            state.ready = true;
            ready_tx.send(WlReady::DataControl(revision, initial)).ok();
            run_wayland_loop(&conn, &registry, &mut queue, &mut state, &stop_bg, &wake_bg);
            state.teardown();
            queue.flush().ok();
        })
    else {
        return WaylandAttempt::NotRunning;
    };
    match ready_rx.recv_timeout(roundtrip_timeout) {
        Ok(WlReady::DataControl(revision, initial)) => WaylandAttempt::DataControl(
            ThreadWatch {
                stop,
                wake,
                done: done_wait,
                revision,
                thread: Some(thread),
            },
            initial,
        ),
        Ok(WlReady::FocusedOnly) => {
            let _ = join_bounded(thread, &done_wait, THREAD_JOIN_BOUND);
            WaylandAttempt::FocusedOnly
        }
        _ => {
            stop.store(true, Ordering::Release);
            wake.signal();
            let _ = join_bounded(thread, &done_wait, THREAD_JOIN_BOUND);
            WaylandAttempt::NotRunning
        }
    }
}

fn run_wayland_loop(
    _conn: &Connection,
    _registry: &WlRegistry,
    queue: &mut EventQueue<WlWatchState>,
    state: &mut WlWatchState,
    stop: &AtomicBool,
    wake: &StopSignal,
) {
    while !stop.load(Ordering::Acquire) {
        if !drain_queue(queue, state) {
            break;
        }
        if stop.load(Ordering::Acquire) || queue.flush().is_err() || !poll_queue(queue, wake) {
            break;
        }
    }
}

// ---------------------------------------------------------------------------
// X11 XFixesSelectSelectionInput
// ---------------------------------------------------------------------------

#[cfg(feature = "x11")]
#[allow(unsafe_code)]
fn start_x11(emit: EmitFn) -> Option<(ThreadWatch, u64)> {
    use std::os::fd::AsRawFd;

    use rune_x11::{
        Event as XEvent, XcbConn,
        xfixes::SelectionEventMask,
        xproto::{CreateWindowAux, WindowClass},
    };

    let wake = Arc::new(StopSignal::new()?);
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::channel();
    let (done_wait, done_signal) = DoneFlag::new();
    let stop_bg = Arc::clone(&stop);
    let wake_bg = Arc::clone(&wake);
    let thread = std::thread::Builder::new()
        .name("rune-x11-clip-watch".into())
        .spawn(move || {
            let _signal = SignalOnDrop(done_signal);
            let setup = (|| -> Option<(XcbConn, u32, u32, bool)> {
                let (conn, screen_num) = XcbConn::connect(None).ok()?;
                let version = conn.xfixes_query_version(5, 0).ok()?.reply().ok()?;
                if version.major_version < 1 {
                    return None;
                }
                let screen = conn.setup().roots.get(screen_num)?;
                let window = conn.generate_id().ok()?;
                conn.create_window(
                    0,
                    window,
                    screen.root,
                    0,
                    0,
                    1,
                    1,
                    0,
                    WindowClass::INPUT_ONLY,
                    0,
                    &CreateWindowAux::new(),
                )
                .ok()?;
                let clipboard = conn
                    .intern_atom(false, b"CLIPBOARD")
                    .ok()?
                    .reply()
                    .ok()?
                    .atom;
                let had_owner = conn
                    .get_selection_owner(clipboard)
                    .ok()?
                    .reply()
                    .ok()
                    .is_some_and(|r| r.owner != 0);
                let mask = SelectionEventMask::SET_SELECTION_OWNER
                    | SelectionEventMask::SELECTION_WINDOW_DESTROY
                    | SelectionEventMask::SELECTION_CLIENT_CLOSE;
                if conn
                    .xfixes_select_selection_input(window, clipboard, mask)
                    .ok()?
                    .check()
                    .is_err()
                {
                    conn.destroy_window(window).ok();
                    conn.flush().ok();
                    return None;
                }
                conn.flush().ok();
                Some((conn, window, clipboard, had_owner))
            })();
            let Some((conn, window, clipboard, mut had_owner)) = setup else {
                ready_tx.send(None).ok();
                return;
            };
            let (revision, initial) = LinuxRevisionGuard::acquire();
            let thread_rev = revision.clone();
            ready_tx.send(Some((revision, initial))).ok();

            let xfd = conn.as_raw_fd();
            let wfd = wake_bg.poll_fd();
            while !stop_bg.load(Ordering::Acquire) {
                let mut disconnected = false;
                loop {
                    match conn.poll_for_event() {
                        Ok(Some(XEvent::XfixesSelectionNotify(sn))) => {
                            if super::step_xfixes_selection(
                                &mut had_owner,
                                sn.selection,
                                clipboard,
                                sn.owner,
                            ) {
                                let rev = thread_rev.bump();
                                if super::has_detail_subscribers() {
                                    let change = if sn.owner == 0 {
                                        ClipboardChange::new(ClipboardOwner::Empty, Vec::new())
                                    } else if super::is_own_x11_window(sn.owner) {
                                        ClipboardChange::new(ClipboardOwner::Own, super::own_formats())
                                    } else {
                                        ClipboardChange::new(
                                            ClipboardOwner::Foreign,
                                            crate::clipboard::native::clipboard_available_formats(),
                                        )
                                    };
                                    super::stage_pending_detail(rev, change);
                                }
                                emit(Some(rev));
                            }
                        }
                        Ok(Some(_)) => {}
                        Ok(None) => break,
                        Err(_) => {
                            disconnected = true;
                            break;
                        }
                    }
                }
                if disconnected || stop_bg.load(Ordering::Acquire) {
                    break;
                }
                let mut pfds = [
                    libc::pollfd {
                        fd: xfd,
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: wfd,
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                // SAFETY: both descriptors remain open for the lifetime of this loop.
                let ret = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
                if ret < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if pfds[1].revents != 0 {
                    wake_bg.drain();
                }
                if pfds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                    break;
                }
            }
            drop(thread_rev);
            conn.destroy_window(window).ok();
            conn.flush().ok();
        })
        .ok()?;
    let Some((revision, initial)) = ready_rx.recv_timeout(Duration::from_secs(2)).ok().flatten()
    else {
        stop.store(true, Ordering::Release);
        wake.signal();
        let _ = join_bounded(thread, &done_wait, THREAD_JOIN_BOUND);
        return None;
    };
    Some((
        ThreadWatch {
            stop,
            wake,
            done: done_wait,
            revision,
            thread: Some(thread),
        },
        initial,
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::io::{ErrorKind, Read, Write};
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;
    use std::time::Duration;

    use rune_wayland::Connection;
    use rune_wayland::protocol::wl_seat::WlSeat;

    use super::{WaylandAttempt, WlWatchState, start_wayland_with};
    use crate::clipboard::wayland::protocol::{DataControlHandler, roundtrip_bounded};

    fn push_u32(buf: &mut Vec<u8>, v: u32) {
        buf.extend_from_slice(&v.to_ne_bytes());
    }

    fn push_str(buf: &mut Vec<u8>, s: &str) {
        let bytes = s.as_bytes();
        push_u32(buf, (bytes.len() + 1) as u32);
        buf.extend_from_slice(bytes);
        buf.push(0);
        while !buf.len().is_multiple_of(4) {
            buf.push(0);
        }
    }

    fn send_msg(stream: &mut UnixStream, sender_id: u32, opcode: u16, payload: &[u8]) {
        let total = 8 + payload.len();
        let mut msg = Vec::with_capacity(total);
        push_u32(&mut msg, sender_id);
        push_u32(&mut msg, ((total as u32) << 16) | u32::from(opcode));
        msg.extend_from_slice(payload);
        stream.write_all(&msg).ok();
    }

    fn u32_at(buf: &[u8], offset: usize) -> u32 {
        u32::from_ne_bytes([buf[offset], buf[offset + 1], buf[offset + 2], buf[offset + 3]])
    }

    fn str_at(buf: &[u8], offset: usize) -> Option<(String, usize)> {
        let len = u32_at(buf, offset) as usize;
        let start = offset + 4;
        let padded = (len + 3) & !3;
        if len == 0 || start + padded > buf.len() {
            return None;
        }
        Some((String::from_utf8_lossy(&buf[start..start + len - 1]).into_owned(), start + padded))
    }

    fn spawn_mock_compositor(
        seat_version: u32,
        max_sync_replies: Option<usize>,
    ) -> Option<(Connection, std::thread::JoinHandle<(usize, usize, bool)>)> {
        let (client, mut server) = UnixStream::pair().ok()?;
        let conn = Connection::from_socket(client).ok()?;
        server.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
        let handle = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let mut registries = HashSet::new();
            let mut seats = HashSet::new();
            let mut seat_releases = 0usize;
            let mut syncs = 0usize;
            let mut disconnected = false;
            loop {
                match server.read(&mut tmp) {
                    Ok(0) => {
                        disconnected = true;
                        break;
                    }
                    Ok(n) => buf.extend_from_slice(&tmp[..n]),
                    Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
                let mut pos = 0;
                while buf.len() - pos >= 8 {
                    let sender = u32_at(&buf, pos);
                    let word1 = u32_at(&buf, pos + 4);
                    let size = (word1 >> 16) as usize;
                    let opcode = (word1 & 0xffff) as u16;
                    if size < 8 || buf.len() - pos < size {
                        break;
                    }
                    let payload = &buf[pos + 8..pos + size];
                    pos += size;
                    if sender == 1 && opcode == 1 && payload.len() >= 4 {
                        let reg_id = u32_at(payload, 0);
                        registries.insert(reg_id);
                        for (name, iface, ver) in [
                            (1u32, "ext_data_control_manager_v1", 1u32),
                            (2u32, "wl_seat", seat_version),
                        ] {
                            let mut p = Vec::new();
                            push_u32(&mut p, name);
                            push_str(&mut p, iface);
                            push_u32(&mut p, ver);
                            send_msg(&mut server, reg_id, 0, &p);
                        }
                    } else if sender == 1 && opcode == 0 && payload.len() >= 4 {
                        syncs += 1;
                        if max_sync_replies.is_none_or(|limit| syncs <= limit) {
                            let cb_id = u32_at(payload, 0);
                            send_msg(&mut server, cb_id, 0, &0u32.to_ne_bytes());
                            send_msg(&mut server, 1, 1, &cb_id.to_ne_bytes());
                        }
                    } else if registries.contains(&sender)
                        && opcode == 0
                        && payload.len() >= 8
                        && let Some((iface, after_str)) = str_at(payload, 4)
                        && payload.len() >= after_str + 8
                        && iface == "wl_seat"
                    {
                        seats.insert(u32_at(payload, after_str + 4));
                    } else if seats.contains(&sender) && opcode == 3 {
                        seat_releases += 1;
                    }
                }
                if pos > 0 {
                    buf.drain(..pos);
                }
            }
            (seat_releases, syncs, disconnected)
        });
        Some((conn, handle))
    }

    #[test]
    fn wl_watch_state_guards_seat_release_by_version() {
        for (version, expected_releases) in [(4u32, 0usize), (5u32, 3usize)] {
            let Some((conn, server)) = spawn_mock_compositor(version, None) else {
                return;
            };
            let mut queue = conn.new_event_queue::<WlWatchState>();
            let qh = queue.handle();
            let registry = conn.display().get_registry(&qh, ());
            let mut state = WlWatchState::new(Arc::new(|_| {}));
            assert!(roundtrip_bounded(&conn, &mut queue, &mut state, Duration::from_secs(1)));
            assert!(state.bind_initial(&registry, &qh));
            assert!(roundtrip_bounded(&conn, &mut queue, &mut state, Duration::from_secs(1)));
            let replacement = registry.bind::<WlSeat, u32, _>(2, version.min(5), &qh, 2);
            state.add_seat(2, replacement, &qh);
            state.remove_seat(2);
            let final_seat = registry.bind::<WlSeat, u32, _>(2, version.min(5), &qh, 2);
            state.add_seat(2, final_seat, &qh);
            state.teardown();
            queue.flush().ok();
            drop((state, registry, queue, conn));
            let (seat_releases, _, disconnected) = server.join().unwrap();
            assert!(disconnected);
            assert_eq!(seat_releases, expected_releases, "wl_seat v{version}");
        }
    }

    #[test]
    fn start_wayland_bounds_stalled_startup_roundtrip_and_joins() {
        for (max_sync_replies, min_syncs) in [(Some(0), 1usize), (Some(1), 2usize)] {
            let Some((conn, server)) = spawn_mock_compositor(4, max_sync_replies) else {
                return;
            };
            let started = rune_core::time::now();
            let attempt =
                start_wayland_with(Arc::new(|_| {}), move || Some(conn), Duration::from_millis(80));
            let elapsed = started.elapsed();
            assert!(matches!(attempt, WaylandAttempt::NotRunning));
            assert!(
                elapsed < Duration::from_secs(1),
                "stalled startup roundtrip ({max_sync_replies:?}) took {elapsed:?}",
            );
            let (seat_releases, syncs, disconnected) = server.join().unwrap();
            assert!(disconnected, "watcher thread should exit and close its Wayland socket");
            assert!(syncs >= min_syncs, "expected >= {min_syncs} syncs, got {syncs}");
            assert_eq!(seat_releases, 0, "wl_seat v4 teardown must not emit opcode-3 release");
        }
    }
}
