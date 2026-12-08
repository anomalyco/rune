//! Linux / BSD opt-in push clipboard watcher and active revision tracker:
//! 1. Wayland `ext_data_control_v1` / `zwlr_data_control_v1` selection events on a private
//!    `poll(2)` thread (works focused and unfocused, zero idle polling).
//! 2. Focused-only `wl_data_device.selection` events on Wayland compositors without data-control
//!    (such as GNOME), reusing winit's shared `wl_data_device` controller.
//! 3. X11 `XFixesSelectSelectionInput` on `CLIPBOARD` (`#[cfg(x11)]`) on a private `poll(2)`
//!    thread (zero idle polling).

#![allow(unsafe_code)]

use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, event_created_child};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
};

use super::{EmitFn, LinuxRevisionGuard, SelectionTracker};
use crate::clipboard::lock;
use crate::platform::wayland::drain_queue;
use crate::platform::wayland::pipe::unix::{
    DoneFlag, SignalOnDrop, StopSignal, THREAD_JOIN_BOUND, join_bounded,
};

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

pub(super) fn notify_focused_selection(seat_id: u32, has_offer: bool) {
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
    (pending.0)(Some(pending.1));
}

#[allow(dead_code)] // Variants hold RAII watchers for their Drop impls.
pub(super) enum LinuxClipboardWatch {
    WaylandDataControl(ThreadWatch),
    WaylandFocused(FocusedWatch),
    #[cfg(x11)]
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
        #[cfg(x11)]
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

enum Manager {
    Ext(ExtDataControlManagerV1),
    Zwlr(ZwlrDataControlManagerV1),
}

impl Manager {
    fn get_device(&self, seat: &WlSeat, qh: &QueueHandle<WlWatchState>, seat_id: u32) -> Device {
        match self {
            Self::Ext(m) => Device::Ext(m.get_data_device(seat, qh, seat_id)),
            Self::Zwlr(m) => Device::Zwlr(m.get_data_device(seat, qh, seat_id)),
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
    fn destroy(&self) {
        match self {
            Self::Ext(d) => d.destroy(),
            Self::Zwlr(d) => d.destroy(),
        }
    }
}

enum Offer {
    Ext(ExtDataControlOfferV1),
    Zwlr(ZwlrDataControlOfferV1),
}

impl Offer {
    fn id(&self) -> u32 {
        match self {
            Self::Ext(o) => o.id().protocol_id(),
            Self::Zwlr(o) => o.id().protocol_id(),
        }
    }

    fn destroy(&self) {
        match self {
            Self::Ext(o) => o.destroy(),
            Self::Zwlr(o) => o.destroy(),
        }
    }
}

struct WlWatchState {
    manager: Manager,
    seats: HashMap<u32, (WlSeat, Device)>,
    pending_offers: HashMap<u32, Offer>,
    tracker: SelectionTracker,
    ready: bool,
    emit: EmitFn,
    revision: Option<LinuxRevisionGuard>,
}

impl WlWatchState {
    fn add_seat(&mut self, seat_id: u32, seat: WlSeat, qh: &QueueHandle<Self>) {
        let device = self.manager.get_device(&seat, qh, seat_id);
        if let Some((old_seat, old_dev)) = self.seats.insert(seat_id, (seat, device)) {
            old_dev.destroy();
            old_seat.release();
        }
    }

    fn remove_seat(&mut self, seat_id: u32) {
        self.tracker.remove_seat(seat_id);
        if let Some((seat, dev)) = self.seats.remove(&seat_id) {
            dev.destroy();
            seat.release();
        }
    }

    fn register_offer(&mut self, offer: Offer) {
        self.pending_offers.insert(offer.id(), offer);
    }

    fn consume_offer(&mut self, offer: Option<Offer>) -> bool {
        let Some(offer) = offer else {
            return false;
        };
        let pid = offer.id();
        self.pending_offers.remove(&pid);
        offer.destroy();
        true
    }

    fn on_clipboard_selection(&mut self, seat_id: u32, offer: Option<Offer>) {
        let has_offer = self.consume_offer(offer);
        let changed = self.tracker.step(seat_id, has_offer);
        if self.ready
            && changed
            && let Some(revision) = &self.revision
        {
            let rev = revision.bump();
            (self.emit)(Some(rev));
        }
    }

    fn on_primary_selection(&mut self, offer: Option<Offer>) {
        let _ = self.consume_offer(offer);
    }

    fn teardown(&mut self) {
        self.tracker.clear();
        for (_, offer) in self.pending_offers.drain() {
            offer.destroy();
        }
        for (_, (seat, dev)) in self.seats.drain() {
            dev.destroy();
            seat.release();
        }
        self.manager.destroy();
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for WlWatchState {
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

impl Dispatch<WlSeat, u32> for WlWatchState {
    fn event(_: &mut Self, _: &WlSeat, _: wl_seat::Event, _: &u32, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ExtDataControlManagerV1, ()> for WlWatchState {
    fn event(
        _: &mut Self,
        _: &ExtDataControlManagerV1,
        _: <ExtDataControlManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {}
}

impl Dispatch<ZwlrDataControlManagerV1, ()> for WlWatchState {
    fn event(
        _: &mut Self,
        _: &ZwlrDataControlManagerV1,
        _: <ZwlrDataControlManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {}
}

impl Dispatch<ExtDataControlDeviceV1, u32> for WlWatchState {
    fn event(
        state: &mut Self,
        _: &ExtDataControlDeviceV1,
        event: ext_data_control_device_v1::Event,
        seat_id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_device_v1::Event::DataOffer { id } => {
                state.register_offer(Offer::Ext(id));
            }
            ext_data_control_device_v1::Event::Selection { id } => {
                state.on_clipboard_selection(*seat_id, id.map(Offer::Ext));
            }
            ext_data_control_device_v1::Event::PrimarySelection { id } => {
                state.on_primary_selection(id.map(Offer::Ext));
            }
            ext_data_control_device_v1::Event::Finished => state.remove_seat(*seat_id),
            _ => {}
        }
    }

    event_created_child!(WlWatchState, ExtDataControlDeviceV1, [
        ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ZwlrDataControlDeviceV1, u32> for WlWatchState {
    fn event(
        state: &mut Self,
        _: &ZwlrDataControlDeviceV1,
        event: zwlr_data_control_device_v1::Event,
        seat_id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_device_v1::Event::DataOffer { id } => {
                state.register_offer(Offer::Zwlr(id));
            }
            zwlr_data_control_device_v1::Event::Selection { id } => {
                state.on_clipboard_selection(*seat_id, id.map(Offer::Zwlr));
            }
            zwlr_data_control_device_v1::Event::PrimarySelection { id } => {
                state.on_primary_selection(id.map(Offer::Zwlr));
            }
            zwlr_data_control_device_v1::Event::Finished => state.remove_seat(*seat_id),
            _ => {}
        }
    }

    event_created_child!(WlWatchState, ZwlrDataControlDeviceV1, [
        zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ExtDataControlOfferV1, ()> for WlWatchState {
    fn event(
        _: &mut Self,
        _: &ExtDataControlOfferV1,
        _: ext_data_control_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {}
}

impl Dispatch<ZwlrDataControlOfferV1, ()> for WlWatchState {
    fn event(
        _: &mut Self,
        _: &ZwlrDataControlOfferV1,
        _: zwlr_data_control_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {}
}

enum WlReady {
    DataControl(LinuxRevisionGuard, u64),
    FocusedOnly,
    NotRunning,
}

fn start_wayland(emit: EmitFn) -> WaylandAttempt {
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
            let Ok(conn) = Connection::connect_to_env() else {
                ready_tx.send(WlReady::NotRunning).ok();
                return;
            };
            let Ok((globals, mut queue)) = registry_queue_init::<WlWatchState>(&conn) else {
                ready_tx.send(WlReady::NotRunning).ok();
                return;
            };
            let qh = queue.handle();
            let Ok(manager) = globals
                .bind::<ExtDataControlManagerV1, _, _>(&qh, 1..=1, ())
                .map(Manager::Ext)
                .or_else(|_| {
                    globals
                        .bind::<ZwlrDataControlManagerV1, _, _>(&qh, 1..=2, ())
                        .map(Manager::Zwlr)
                })
            else {
                ready_tx.send(WlReady::FocusedOnly).ok();
                return;
            };
            let mut state = WlWatchState {
                manager,
                seats: HashMap::new(),
                pending_offers: HashMap::new(),
                tracker: SelectionTracker::default(),
                ready: false,
                emit,
                revision: None,
            };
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
            if queue.roundtrip(&mut state).is_err() {
                state.teardown();
                ready_tx.send(WlReady::NotRunning).ok();
                return;
            }
            let (revision, initial) = LinuxRevisionGuard::acquire();
            state.revision = Some(revision.clone());
            state.ready = true;
            ready_tx.send(WlReady::DataControl(revision, initial)).ok();
            run_wayland_loop(&conn, &globals, &mut queue, &mut state, &stop_bg, &wake_bg);
            state.teardown();
            queue.flush().ok();
        })
    else {
        return WaylandAttempt::NotRunning;
    };
    match ready_rx.recv_timeout(Duration::from_secs(2)) {
        Ok(WlReady::DataControl(revision, initial)) => WaylandAttempt::DataControl(
            ThreadWatch { stop, wake, done: done_wait, revision, thread: Some(thread) },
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
    _globals: &GlobalList,
    queue: &mut EventQueue<WlWatchState>,
    state: &mut WlWatchState,
    stop: &AtomicBool,
    wake: &StopSignal,
) {
    let wfd = wake.poll_fd();
    while !stop.load(Ordering::Acquire) {
        if !drain_queue(queue, state) {
            break;
        }
        if stop.load(Ordering::Acquire) || queue.flush().is_err() {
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
}

// ---------------------------------------------------------------------------
// X11 XFixesSelectSelectionInput
// ---------------------------------------------------------------------------

#[cfg(x11)]
fn start_x11(emit: EmitFn) -> Option<(ThreadWatch, u64)> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::Event as XEvent;
    use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
    use x11rb::protocol::xproto::{ConnectionExt as _, CreateWindowAux, WindowClass};
    use x11rb::rust_connection::RustConnection;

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
            let setup = (|| -> Option<(RustConnection, u32, u32, bool)> {
                let (conn, screen_num) = RustConnection::connect(None).ok()?;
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
                let clipboard = conn.intern_atom(false, b"CLIPBOARD").ok()?.reply().ok()?.atom;
                let had_owner = conn
                    .get_selection_owner(clipboard)
                    .ok()?
                    .reply()
                    .ok()
                    .is_some_and(|r| r.owner != 0);
                let mask = SelectionEventMask::SET_SELECTION_OWNER
                    | SelectionEventMask::SELECTION_WINDOW_DESTROY
                    | SelectionEventMask::SELECTION_CLIENT_CLOSE;
                if conn.xfixes_select_selection_input(window, clipboard, mask).ok()?.check().is_err() {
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

            let xfd = conn.stream().as_raw_fd();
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
                    libc::pollfd { fd: xfd, events: libc::POLLIN, revents: 0 },
                    libc::pollfd { fd: wfd, events: libc::POLLIN, revents: 0 },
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
    let Some((revision, initial)) = ready_rx.recv_timeout(Duration::from_secs(2)).ok().flatten() else {
        stop.store(true, Ordering::Release);
        wake.signal();
        let _ = join_bounded(thread, &done_wait, THREAD_JOIN_BOUND);
        return None;
    };
    Some((ThreadWatch { stop, wake, done: done_wait, revision, thread: Some(thread) }, initial))
}
