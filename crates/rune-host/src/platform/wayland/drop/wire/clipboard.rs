//! The clipboard over the display's shared `wl_data_device`, serving two roles:
//!
//! 1. **Focused clipboard writes on every Wayland compositor** (`ensure_clipboard_for_window`,
//!    `ensure_clipboard_for_event_loop`, `try_write_focused`): owns a `wl_data_source` directly
//!    on winit's `wl_display` with zero persistent threads and no second connection, driven by
//!    `window::wayland_wake` strictly while a source is owned, and outliving closing overlays or
//!    windows until another client replaces the selection or the app exits.
//! 2. **Full clipboard fallback without data-control (GNOME)** (`hold_clipboard`,
//!    `ClipboardCmd`): keeps the device linked for the clipboard worker's peer reads and writes.

use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::Duration;

#[cfg(any(test, feature = "test-hooks"))]
use raw_window_handle::RawDisplayHandle;
use rune_core::fx::{FxHashMap, FxHashSet};
use rune_wayland::backend::{Backend, WaylandError};
use rune_wayland::globals::{GlobalListContents, registry_queue_init};
use rune_wayland::protocol::wl_data_offer::WlDataOffer;
use rune_wayland::protocol::wl_data_source::{self, WlDataSource};
use rune_wayland::protocol::wl_registry::{self, WlRegistry};
use rune_wayland::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};

use super::super::machine::WindowToken;
use super::super::watch::{WakePool, destroy_globals, wayland_ids};
use super::{CONTROLLERS, Controller, QueueState};
use rune_transfer::clipboard::{ClipboardOffer, ClipboardReadError, ClipboardReadOptions, MIME_PASSWORD_HINT, match_mime, normalize_offered_types};
use crate::platform::wayland::{drain_queue, foreign_connection_is_dead, forget_foreign_connection};
use crate::platform::wayland::pipe::unix::{CancelToken, DoneFlag, SignalOnDrop, THREAD_JOIN_BOUND, join_bounded, make_pipe, read_fd_bounded};
use crate::platform::wayland::pipe_write::{MAX_PIPE_WRITE_BYTES, PIPE_WRITE_TIMEOUT};
use crate::platform::wayland::pipe_write::unix::{WriteCancel, write_fd_bounded};
use crate::platform::wayland::serial::{self, CapturedSerial};
use crate::runtime::Waker;

thread_local! {
    /// Whether each display offers data-control, where the clipboard worker reads on its own connection.
    static DATA_CONTROL: RefCell<FxHashMap<usize, bool>> = RefCell::new(FxHashMap::default());
    /// Displays where `wl_data_device_manager` binding failed, avoiding repeated roundtrips.
    static UNAVAILABLE_CLIPBOARD: RefCell<FxHashSet<usize>> = RefCell::new(FxHashSet::default());
}

#[doc(hidden)] pub fn clear_probe_caches() {
    DATA_CONTROL
        .try_with(|m| {
            if let Ok(mut map) = m.try_borrow_mut() {
                map.clear();
            }
        })
        .ok();
    UNAVAILABLE_CLIPBOARD
        .try_with(|m| {
            if let Ok(mut set) = m.try_borrow_mut() {
                set.clear();
            }
        })
        .ok();
}

/// The clipboard worker's way to the data device a window holds for the clipboard: the display,
/// the commands' channel, and the windows to wake to run them.
static CLIPBOARD: Mutex<Option<(usize, mpsc::Sender<ClipboardCmd>, WakePool)>> = Mutex::new(None);

/// A read's own time, under the clipboard worker's 2 s wait for its answer.
const CLIPBOARD_READ_TIMEOUT: Duration = Duration::from_millis(1500);

/// What the clipboard worker (`clipboard::wayland`) asks of the data device on compositors
/// without data-control (GNOME); the UI thread answers in `take`.
#[doc(hidden)] pub use rune_transfer::clipboard::wayland::WaylandClipboardCmd as ClipboardCmd;

/// Hands `cmd` to the data device a window holds for the clipboard and wakes the UI thread to
/// run it; `false` when no window holds one.
#[doc(hidden)] pub fn send_clipboard(cmd: ClipboardCmd) -> bool {
    let link = clipboard_link();
    let Some((_, tx, wakers)) = link.as_ref() else { return false };
    let sent = tx.send(cmd).is_ok();
    if sent { wakers.wake(); }
    sent
}

fn clipboard_link() -> MutexGuard<'static, Option<(usize, mpsc::Sender<ClipboardCmd>, WakePool)>> {
    CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether a window holds its display's data device for the clipboard.
#[doc(hidden)] pub fn has_clipboard() -> bool {
    clipboard_link().is_some()
}

/// Keeps a display's data device bound for the clipboard while its window lives.
#[doc(hidden)] pub struct ClipboardHold {
    display: usize,
    token: WindowToken,
}

impl Drop for ClipboardHold {
    fn drop(&mut self) {
        CONTROLLERS.try_with(|map| {
            let mut map = map.borrow_mut();
            // One probe: release through the entry and remove it in place once empty.
            if let Entry::Occupied(mut entry) = map.entry(self.display) {
                entry.get_mut().release_clipboard(self.token);
                if entry.get().is_empty() {
                    entry.remove();
                }
            }
        }).ok();
    }
}

/// Binds `window`'s display data device for the clipboard when the compositor offers no
/// data-control protocol (GNOME), where the clipboard has no other Wayland way in. Bound before
/// the window is focused: the compositor sends a device the selection when focus arrives. `None`
/// off Wayland, with data-control, or without `wl_data_device_manager`.
#[doc(hidden)] pub fn hold_clipboard(window: &winit::window::Window, wake: Waker) -> Option<ClipboardHold> {
    let (display_ptr, _) = wayland_ids(window)?;
    if has_data_control(display_ptr)? {
        return None;
    }
    CONTROLLERS.with(|map| {
        let mut map = map.borrow_mut();
        let controller = match map.entry(display_ptr) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(Controller::new(display_ptr as *mut std::ffi::c_void)?),
        };
        let token = controller.hold_clipboard(wake);
        Some(ClipboardHold { display: display_ptr, token })
    })
}

/// Whether `display_ptr`'s compositor offers data-control: its globals, read once per display
/// without binding a device, so compositors with data-control get none from the clipboard.
#[allow(unsafe_code)]
fn has_data_control(display_ptr: usize) -> Option<bool> {
    if let Some(known) = DATA_CONTROL.with(|known| known.borrow().get(&display_ptr).copied()) {
        return Some(known);
    }
    // SAFETY: winit owns `wl_display` while the window asking lives; this connection's queue and
    // registry are gone before the function returns.
    let backend = unsafe { Backend::from_foreign_display((display_ptr as *mut std::ffi::c_void).cast()) };
    let conn = Connection::from_backend(backend);
    let Ok((globals, queue)) = registry_queue_init::<Globals>(&conn) else {
        if foreign_connection_is_dead(&conn) {
            forget_foreign_connection(&conn);
        }
        return None;
    };
    let found = globals.contents().with_list(|list| {
        list.iter().any(|g| g.interface == "ext_data_control_manager_v1" || g.interface == "zwlr_data_control_manager_v1")
    });
    if foreign_connection_is_dead(&conn) {
        std::mem::forget(globals);
        forget_foreign_connection(&conn);
        return None;
    }
    destroy_globals(&conn, globals);
    queue.flush().ok();
    super::register_shutdown();
    DATA_CONTROL.with(|known| known.borrow_mut().insert(display_ptr, found));
    Some(found)
}

/// Lazily binds the display's shared `wl_data_device` for focused clipboard writes on `window`'s
/// `wl_display`.
#[doc(hidden)] pub fn ensure_clipboard_for_window(window: &winit::window::Window) {
    use winit::platform::wayland::WindowExtWayland;
    if let Some(ptr) = window.wayland_display_ptr() {
        ensure_clipboard_for_display_ptr(ptr.as_ptr() as usize);
    }
}

/// Lazily binds the display's shared `wl_data_device` for focused clipboard writes on
/// `event_loop`'s `wl_display` (covering layer-shell-only apps with no regular window).
#[doc(hidden)] pub fn ensure_clipboard_for_event_loop(event_loop: &winit::event_loop::ActiveEventLoop) {
    use winit::platform::wayland::ActiveEventLoopExtWayland;
    if let Some(ptr) = event_loop.wayland_display_ptr() {
        ensure_clipboard_for_display_ptr(ptr.as_ptr() as usize);
    }
}

/// Lazily binds the display's shared `wl_data_device` for a raw Wayland display handle.
/// Idempotent with zero syscalls after the first call per display.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn ensure_clipboard_for_display(display: RawDisplayHandle) {
    let RawDisplayHandle::Wayland(display) = display else { return };
    ensure_clipboard_for_display_ptr(display.display.as_ptr() as usize);
}

#[doc(hidden)] pub fn ensure_clipboard_for_display_ptr(display_ptr: usize) {
    if UNAVAILABLE_CLIPBOARD.with(|set| set.borrow().contains(&display_ptr)) {
        return;
    }
    CONTROLLERS.with(|map| {
        let mut map = map.borrow_mut();
        match map.entry(display_ptr) {
            Entry::Occupied(mut entry) => {
                let controller = entry.get_mut();
                controller.display_clipboard = true;
                if controller.clipboard_serial.is_none() && !controller.is_dead() {
                    controller.clipboard_serial = serial::wire::attach(display_ptr);
                }
            }
            Entry::Vacant(entry) => {
                let Some(mut controller) = Controller::new(display_ptr as *mut std::ffi::c_void) else {
                    super::register_shutdown();
                    UNAVAILABLE_CLIPBOARD.with(|set| { set.borrow_mut().insert(display_ptr); });
                    return;
                };
                controller.display_clipboard = true;
                controller.clipboard_serial = serial::wire::attach(display_ptr);
                entry.insert(controller);
            }
        }
    });
}

/// Attempts to own the Wayland clipboard selection on winit's shared display connection using the
/// latest live seat input serial (keyboard, pointer, or touch). Returns `true` on success without
/// spawning the clipboard worker, or `false` (leaving `offer`'s `on_lost` notice armed) so the
/// caller falls back to the clipboard worker when off Wayland, unfocused, or on a dead display.
#[doc(hidden)] pub fn try_write_focused(offer: &ClipboardOffer, secret: bool) -> bool {
    crate::overlay::runtime_hooks::shell_presenters::clipboard_ensure_host_hooks();
    CONTROLLERS.try_with(|map| {
        let Ok(mut map) = map.try_borrow_mut() else { return false };
        for controller in map.values_mut() {
            if controller.is_dead() {
                controller.mark_dead_and_abandon_clipboard(true);
                continue;
            }
            if !drain_queue(&mut controller.queue, &mut controller.state)
                || foreign_connection_is_dead(&controller.conn)
            {
                controller.mark_dead_and_abandon_clipboard(true);
                continue;
            }
            let Some(input) = serial::wire::latest_selection(controller.display_ptr) else {
                continue;
            };
            if controller.state.manager.is_none() || !controller.state.seats.contains_key(&input.seat) {
                continue;
            }
            if controller.write_clipboard_focused(offer.clone(), secret, input) {
                return true;
            }
        }
        false
    }).unwrap_or(false)
}

/// Non-blocking dispatch of all shared Wayland data-device controllers on the UI thread, called at
/// the end of each Wayland event-loop turn from `window::wayland_wake::dispatch_pending_queues`.
/// Serves `wl_data_source.send` and `cancelled` even after the originating overlay/window closes.
#[doc(hidden)] pub fn dispatch_pending_clipboard() {
    if !super::has_any_controller() { return; }
    CONTROLLERS.try_with(|map| {
        if let Ok(mut map) = map.try_borrow_mut() {
            for controller in map.values_mut() {
                let _ = controller.pump();
            }
        }
    }).ok();
}

/// True while any live data-device controller on this thread has registered drop targets, an
/// active outgoing or in-app drag, an owned clipboard `wl_data_source`, or an active focused
/// clipboard watch, so `window::wayland_wake` arms `wake_on_wayland_read`.
#[doc(hidden)] pub fn needs_wayland_wake() -> bool {
    if !super::has_any_controller() { return false; }
    CONTROLLERS.try_with(|map| {
        map.borrow().values().any(Controller::needs_wayland_wake)
    }).unwrap_or(false)
}

/// Syscall-free check for already-read Wayland events on a live watched controller, or queued
/// drop/`app_drag` steps (including terminal `AppDragStep::End` after display loss) waiting to
/// drain.
#[doc(hidden)] pub fn has_pending_wayland_events() -> bool {
    if !super::has_any_controller() { return false; }
    CONTROLLERS.try_with(|map| {
        map.borrow().values().any(Controller::has_pending_wayland_events)
    }).unwrap_or(false)
}

/// Whether a live controller on this thread currently owns the Wayland clipboard selection.
#[doc(hidden)] pub fn owns_clipboard() -> bool {
    if !super::has_any_controller() { return false; }
    CONTROLLERS.try_with(|map| {
        map.borrow().values().any(|c| !c.is_dead() && c.state.clipboard.is_some())
    }).unwrap_or(false)
}

/// Marks the controller for `display_ptr` dead so teardown skips all `libwayland-client` calls
/// after a fatal display error or once winit closes `wl_display`, unlinking and draining the
/// clipboard before notifying callers outside `CONTROLLERS`.
#[doc(hidden)] pub fn mark_display_dead(display_ptr: usize) {
    if !super::has_any_controller() { return; }
    let abandoned = CONTROLLERS
        .try_with(|map| {
            let mut map = map.try_borrow_mut().ok()?;
            Some(map.get_mut(&display_ptr)?.detach_dead_clipboard(true))
        })
        .ok()
        .flatten();
    if let Some(abandoned) = abandoned {
        abandoned.notify();
    }
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn has_controller(display_ptr: usize) -> bool {
    CONTROLLERS.try_with(|map| map.borrow().contains_key(&display_ptr)).unwrap_or(false)
}

/// Performs a single non-blocking socket read into libwayland's event queues, used for
/// synchronous UI-thread clipboard calls (`direct_wait`) and GNOME worker read commands woken by
/// a user event rather than a Wayland fd read.
#[allow(unsafe_code)]
fn read_socket_nonblocking(queue: &EventQueue<QueueState>) {
    let Some(guard) = queue.prepare_read() else { return };
    let mut pfd = libc::pollfd {
        fd: guard.connection_fd().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `pfd.fd` is the live Wayland display socket borrowed by `guard`.
    let ret = unsafe { libc::poll(&mut pfd, 1, 0) };
    if ret > 0 && (pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
        guard.read().ok();
    } else {
        drop(guard);
    }
}

/// The data-control lookup's registry queue.
struct Globals;

impl Dispatch<WlRegistry, GlobalListContents> for Globals {
    fn event(_: &mut Self, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

/// Runs clipboard commands and answers `wl_data_source.send` on the UI thread's data devices while
/// a synchronous clipboard call (`clipboard_read_format` and kin) waits on the clipboard worker.
#[doc(hidden)] pub fn pump_clipboard() {
    if !super::has_any_controller() { return; }
    CONTROLLERS.try_with(|map| {
        if let Ok(mut map) = map.try_borrow_mut() {
            for controller in map.values_mut().filter(|c| c.clipboard_rx.is_some() || c.state.clipboard.is_some()) {
                if !controller.is_dead() {
                    read_socket_nonblocking(&controller.queue);
                }
                let _ = controller.pump();
            }
        }
    }).ok();
}

/// A thread writing the selection to a peer or reading a peer's selection.
#[doc(hidden)] pub struct ClipboardWorker {
    cancel: Box<dyn Fn() + Send>,
    done: DoneFlag,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ClipboardWorker {
    fn spawn(name: &str, cancel: Box<dyn Fn() + Send>, work: impl FnOnce() + Send + 'static) -> Option<Self> {
        let (done, signal_done) = DoneFlag::new();
        let thread = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let _signal = SignalOnDrop(signal_done);
                work();
            })
            .ok()?;
        Some(Self { cancel, done, thread: Some(thread) })
    }

    #[doc(hidden)] pub fn cancel(&self) {
        (self.cancel)();
    }

    #[doc(hidden)] pub fn cancel_and_join(mut self) {
        (self.cancel)();
        if let Some(thread) = self.thread.take() {
            let _ = join_bounded(thread, &self.done, THREAD_JOIN_BOUND);
        }
    }
}

/// The selection this client set: its formats and the source peers ask for them.
#[doc(hidden)] pub struct OwnedClipboard {
    #[doc(hidden)] pub offer: ClipboardOffer,
    #[doc(hidden)] pub secret: bool,
    #[doc(hidden)] pub source: WlDataSource,
    /// No selection event since it was set. After one, the compositor's offer is the clipboard:
    /// it may be ours, or another's if the compositor refused ours (unfocused), with no `cancelled`.
    newest: bool,
}

/// User data of the clipboard's `wl_data_source` (a drag's is its `DragId`).
#[doc(hidden)] pub struct ClipboardSource;

impl QueueState {
    #[doc(hidden)] pub fn drop_clipboard(&mut self, lost: bool) {
        if let Some(owned) = self.clipboard.take() {
            owned.source.destroy();
            self.needs_flush = true;
            if lost {
                owned.offer.fire_lost();
            }
        }
    }

    #[doc(hidden)] pub fn reap_clipboard_workers(&mut self) {
        let (done, running) = std::mem::take(&mut self.clipboard_workers).into_iter().partition(|w| w.done.is_done());
        self.clipboard_workers = running;
        for worker in done {
            worker.cancel_and_join();
        }
    }

    /// A seat's selection changed: keeps its offer (`None`: empty), destroying the one before.
    #[doc(hidden)] pub fn on_selection(&mut self, seat_name: u32, offer: Option<WlDataOffer>) {
        if let Some(owned) = &mut self.clipboard {
            owned.newest = false;
        }
        let offer_id = offer.map(|offer| {
            let offer_id = offer.id().protocol_id();
            if let Some(seat_dev) = self.seats.get_mut(&seat_name) {
                seat_dev.pending.take(offer_id);
            }
            self.offers.entry(offer_id).or_insert(offer);
            offer_id
        });
        let has_offer = offer_id.is_some();
        let old = match offer_id {
            Some(offer_id) => self.selection.insert(seat_name, offer_id),
            None => self.selection.remove(&seat_name),
        };
        if let Some(old) = old.filter(|old| Some(*old) != offer_id) {
            self.destroy_offer(old);
        }
        if self.clipboard.is_none() {
            rune_transfer::clipboard::wayland::notify_external_selection(has_offer);
        }
        if rune_transfer::clipboard::watch::is_wayland_focused_active() {
            let fmts = if has_offer && rune_transfer::clipboard::watch::has_detail_subscribers() { self.clipboard_formats() } else { Vec::new() };
            rune_transfer::clipboard::watch::notify_wayland_focused_selection_detail(seat_name, has_offer, self.clipboard.is_some(), fmts);
        }
    }

    /// A peer asked for the selection we own in `mime`: resolved and written on a worker thread,
    /// as a lazy format may take a while.
    fn send_clipboard(&mut self, source: &WlDataSource, mime: String, fd: OwnedFd) {
        self.reap_clipboard_workers();
        let Some(owned) = self.clipboard.as_ref().filter(|owned| owned.source == *source) else {
            return;
        };
        let (offer, secret) = (owned.offer.clone(), owned.secret);
        let Some(cancel) = WriteCancel::new().map(Arc::new) else {
            return;
        };
        let worker_cancel = cancel.clone();
        let write = move || {
            let bytes = if secret && mime == MIME_PASSWORD_HINT { Some(b"secret".to_vec()) } else { offer.resolve(&mime) };
            if let Some(bytes) = bytes {
                let _ = write_fd_bounded(fd, &bytes, &worker_cancel, MAX_PIPE_WRITE_BYTES, PIPE_WRITE_TIMEOUT);
            }
        };
        if let Some(worker) = ClipboardWorker::spawn("rune-wayland-clip-write", Box::new(move || cancel.cancel()), write) {
            self.clipboard_workers.push(worker);
        }
    }

    fn selection_offer(&self) -> Option<(&WlDataOffer, &[String])> {
        self.selection.values().find_map(|id| Some((self.offers.get(id)?, self.mimes.get(id).map_or(&[][..], Vec::as_slice))))
    }

    /// Our selection, while the compositor has said nothing since (or never sent one at all).
    fn own_selection(&self) -> Option<&OwnedClipboard> {
        self.clipboard.as_ref().filter(|owned| owned.newest || self.selection.is_empty())
    }

    fn clipboard_formats(&self) -> Vec<String> {
        match self.own_selection() {
            Some(owned) => owned.offer.format_names(),
            None => self.selection_offer().map(|(_, mimes)| normalize_offered_types(mimes.iter().cloned())).unwrap_or_default(),
        }
    }

    fn read_clipboard_with(&mut self, mime: &str, opts: ClipboardReadOptions, send: impl FnOnce(Result<Vec<u8>, ClipboardReadError>) + Send + 'static) {
        if opts.is_cancelled() { send(Err(ClipboardReadError::Cancelled)); return; }
        if let Some(owned) = self.own_selection() {
            let (offer, mime) = (owned.offer.clone(), mime.to_owned());
            let resolve = move || send(opts.apply_to_bytes(offer.resolve(&mime)));
            if let Some(worker) = ClipboardWorker::spawn("rune-wayland-clip-read", Box::new(|| {}), resolve) {
                self.clipboard_workers.push(worker);
            }
            return;
        }
        let Some((offer, matched)) = self.selection_offer().and_then(|(offer, mimes)| Some((offer, match_mime(mimes, mime)?))) else { send(Err(ClipboardReadError::Unavailable)); return; };
        let (Some((read_fd, write_fd)), Some(cancel)) = (make_pipe(), CancelToken::new().map(Arc::new)) else { send(Err(ClipboardReadError::Failed)); return; };
        offer.receive(matched.to_owned(), write_fd.as_fd());
        drop(write_fd);
        self.needs_flush = true;
        let worker_cancel = cancel.clone();
        let read = move || {
            let max_bytes = opts.effective_max_bytes();
            let outcome = if opts.idle_timeout.is_some() || opts.cancel_flag().is_some() {
                rune_transfer::pipe::unix::read_fd_bounded_idle(read_fd, &worker_cancel, max_bytes, opts.idle_timeout.unwrap_or(CLIPBOARD_READ_TIMEOUT), opts.cancel_flag())
            } else {
                read_fd_bounded(read_fd, &worker_cancel, max_bytes, CLIPBOARD_READ_TIMEOUT)
            };
            send(ClipboardReadError::from_pipe_outcome(outcome));
        };
        if let Some(worker) = ClipboardWorker::spawn("rune-wayland-clip-read", Box::new(move || cancel.cancel()), read) {
            self.clipboard_workers.push(worker);
        }
    }
}

impl Dispatch<WlDataSource, ClipboardSource> for QueueState {
    fn event(
        state: &mut Self,
        source: &WlDataSource,
        event: wl_data_source::Event,
        _: &ClipboardSource,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        match event {
            wl_data_source::Event::Send { mime_type, fd } => state.send_clipboard(source, mime_type, fd),
            wl_data_source::Event::Cancelled if state.clipboard.as_ref().is_some_and(|owned| owned.source == *source) => {
                state.drop_clipboard(true);
            }
            _ => {}
        }
    }
}

/// Detached owned offer and queued commands notified after releasing `CONTROLLERS` and `CLIPBOARD`.
struct AbandonedClipboard {
    owned_offer: Option<ClipboardOffer>,
    queued: Vec<ClipboardCmd>,
}

impl AbandonedClipboard {
    fn notify(self) {
        if let Some(offer) = self.owned_offer {
            offer.fire_lost();
        }
        for cmd in self.queued {
            if let ClipboardCmd::Write { offer, cancelled, reply, .. } = cmd
                && !cancelled.swap(true, Ordering::AcqRel)
            {
                offer.fire_lost();
                reply.send(Err("Wayland display connection lost".into())).ok();
            }
        }
    }
}

impl Controller {
    #[doc(hidden)] pub fn hold_clipboard(&mut self, wake: Waker) -> WindowToken {
        self.clipboard_token += 1;
        let token = self.clipboard_token;
        self.state.wakers.add(token, wake);
        self.clipboard_holds.push(token);
        if !self.is_dead() && self.clipboard_rx.is_none() {
            let (tx, rx) = mpsc::channel();
            self.clipboard_rx = Some(rx);
            *clipboard_link() = Some((self.display_ptr, tx, self.state.wakers.clone()));
        }
        token
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn set_test_clipboard(&mut self, offer: ClipboardOffer) {
        let mgr = self.state.manager.as_ref().expect("manager");
        let source = mgr.create_data_source(&self.queue.handle(), ClipboardSource);
        self.state.clipboard = Some(OwnedClipboard { offer, secret: false, source, newest: true });
    }

    #[doc(hidden)] pub fn is_dead(&self) -> bool {
        self.dead
            || !self.liveness.load(Ordering::Acquire)
            || foreign_connection_is_dead(&self.conn)
    }

    #[doc(hidden)] pub fn needs_wayland_wake(&self) -> bool {
        !self.is_dead()
            && (!self.state.windows.is_empty()
                || self.state.drag_source.is_active()
                || self.state.app_drag.is_active()
                || self.state.clipboard.is_some()
                || (!self.clipboard_holds.is_empty()
                    && rune_transfer::clipboard::watch::is_wayland_focused_active()))
    }

    #[doc(hidden)] pub fn has_pending_wayland_events(&self) -> bool {
        self.state.windows.has_pending_steps()
            || self.state.app_drag.has_pending_steps()
            || (self.needs_wayland_wake() && self.queue.prepare_read().is_none())
    }

    /// Flushes queued requests if `needs_flush` is set; returns `false` on fatal display errors.
    #[doc(hidden)] pub fn flush_queue(&mut self) -> bool {
        if !self.state.needs_flush {
            return true;
        }
        self.state.needs_flush = false;
        match self.queue.flush() {
            Ok(()) => true,
            Err(WaylandError::Io(err)) if err.kind() == std::io::ErrorKind::WouldBlock => {
                self.state.needs_flush = true;
                true
            }
            Err(_) => false,
        }
    }

    /// Marks this controller dead, unlinks `CLIPBOARD`, and detaches owned/queued clipboard state
    /// without touching `libwayland-client` or invoking callbacks while locks/borrows are held.
    fn detach_dead_clipboard(&mut self, fire_lost: bool) -> AbandonedClipboard {
        self.dead = true;
        self.state.needs_flush = false;
        let owned_offer = self.state.clipboard.take().and_then(|owned| {
            std::mem::forget(owned.source);
            fire_lost.then_some(owned.offer)
        });
        let rx = self.clipboard_rx.take();
        self.unlink_clipboard();
        let queued = rx.map(|rx| rx.try_iter().collect()).unwrap_or_default();
        AbandonedClipboard { owned_offer, queued }
    }

    /// Marks this controller dead and abandons any owned or queued clipboard state without
    /// touching `libwayland-client` (`wl_data_source.destroy`).
    #[doc(hidden)] pub fn mark_dead_and_abandon_clipboard(&mut self, fire_lost: bool) {
        self.detach_dead_clipboard(fire_lost).notify();
    }

    /// Forgets every remaining foreign-display proxy and retains the dead backend handle so
    /// `Drop` never invokes `libwayland-client` teardown against a freed `wl_display`.
    #[doc(hidden)] pub fn abandon_dead_proxies(&mut self) {
        for (_, seat_dev) in self.state.seats.drain() {
            std::mem::forget(seat_dev.device);
            std::mem::forget(seat_dev.seat);
        }
        for (_, offer) in self.state.offers.drain() {
            std::mem::forget(offer);
        }
        self.state.offer_seat.clear();
        self.state.selection.clear();
        self.state.mimes.clear();
        std::mem::forget(self.state.manager.take());
        std::mem::forget(self.globals.take());
        serial::wire::mark_display_dead(self.display_ptr);
        forget_foreign_connection(&self.conn);
    }

    /// Drains up to 64 pending worker `ClipboardCmd`s, doing a non-blocking socket read first for
    /// peer reads/format queries. Returns `true` on error.
    #[doc(hidden)] pub fn pump_clipboard_cmds(&mut self) -> bool {
        let cmds: Vec<ClipboardCmd> = self
            .clipboard_rx
            .as_ref()
            .map(|rx| rx.try_iter().take(64).collect())
            .unwrap_or_default();
        if cmds.is_empty() {
            return false;
        }
        let needs_read = cmds
            .iter()
            .any(|c| matches!(c, ClipboardCmd::Formats { .. } | ClipboardCmd::Read { .. } | ClipboardCmd::ReadWith { .. }));
        if needs_read {
            read_socket_nonblocking(&self.queue);
            if !drain_queue(&mut self.queue, &mut self.state) || foreign_connection_is_dead(&self.conn) {
                let mut abandoned = self.detach_dead_clipboard(true);
                let tail = std::mem::replace(&mut abandoned.queued, cmds);
                abandoned.queued.extend(tail);
                abandoned.notify();
                return true;
            }
        }
        for cmd in cmds {
            self.run_clipboard(cmd);
        }
        false
    }

    fn release_clipboard(&mut self, token: WindowToken) {
        self.state.wakers.remove(token);
        self.clipboard_holds.retain(|t| *t != token);
        if self.clipboard_holds.is_empty() {
            if self.is_dead() {
                self.mark_dead_and_abandon_clipboard(true);
                return;
            }
            self.unlink_clipboard();
            if !self.display_clipboard {
                self.state.drop_clipboard(true);
                let _ = self.flush_queue();
            }
        }
    }

    #[doc(hidden)] pub fn unlink_clipboard(&mut self) {
        let rx = self.clipboard_rx.take();
        let removed = {
            let mut link = clipboard_link();
            link.take_if(|(display, _, _)| *display == self.display_ptr)
        };
        drop((removed, rx));
    }

    fn install_clipboard_source(&mut self, offer: ClipboardOffer, secret: bool, input: CapturedSerial) -> bool {
        let (Some(manager), Some(seat_dev)) = (&self.state.manager, self.state.seats.get(&input.seat)) else {
            return false;
        };
        let source = manager.create_data_source(&self.queue.handle(), ClipboardSource);
        if let Some(old) = self.state.clipboard.take() {
            old.source.destroy();
            old.offer.fire_lost();
        }
        let mimes = offer.format_names();
        for mime in &mimes {
            source.offer(mime.clone());
        }
        if secret && !mimes.iter().any(|m| m == MIME_PASSWORD_HINT) {
            source.offer(MIME_PASSWORD_HINT.to_owned());
        }
        seat_dev.device.set_selection(Some(&source), input.serial);
        self.state.clipboard = Some(OwnedClipboard { offer, secret, source, newest: true });
        self.state.needs_flush = true;
        true
    }

    fn write_clipboard_focused(&mut self, offer: ClipboardOffer, secret: bool, input: CapturedSerial) -> bool {
        if !self.install_clipboard_source(offer, secret, input) {
            return false;
        }
        if !self.flush_queue() || foreign_connection_is_dead(&self.conn) {
            // Keep `offer`'s `on_lost` notice armed so the caller's worker fallback owns it.
            self.mark_dead_and_abandon_clipboard(false);
            return false;
        }
        true
    }

    /// Owns the selection on the seat of the latest input, whose serial the compositor asks for.
    fn write_clipboard(&mut self, offer: ClipboardOffer, secret: bool) -> Result<(), String> {
        let input = serial::wire::latest_selection(self.display_ptr);
        let Some(input) = input.filter(|_| self.state.manager.is_some()) else {
            offer.fire_lost();
            return Err("no Wayland input to own the clipboard with yet".into());
        };
        if !self.state.seats.contains_key(&input.seat) {
            offer.fire_lost();
            return Err("no Wayland data device for the input's seat".into());
        }
        if !self.install_clipboard_source(offer.clone(), secret, input) {
            offer.fire_lost();
            return Err("no Wayland data device for the input's seat".into());
        }
        Ok(())
    }

    #[doc(hidden)] pub fn run_clipboard(&mut self, cmd: ClipboardCmd) {
        match cmd {
            ClipboardCmd::Write { offer, secret, cancelled, reply } => {
                if cancelled.swap(true, Ordering::AcqRel) {
                    return;
                }
                let result = self.write_clipboard(offer, secret);
                reply.send(result).ok();
            }
            ClipboardCmd::Formats { reply } => {
                reply.send(self.state.clipboard_formats()).ok();
            }
            ClipboardCmd::Read { mime, max_bytes, reply } => self.state.read_clipboard_with(&mime, ClipboardReadOptions::new().max_bytes(max_bytes), move |r| { reply.send(r.ok()).ok(); }),
            ClipboardCmd::ReadWith { mime, options, reply } => self.state.read_clipboard_with(&mime, options, move |r| { reply.send(r).ok(); }),
            ClipboardCmd::Clear { reply } => {
                self.state.drop_clipboard(true);
                reply.send(Ok(())).ok();
            }
            ClipboardCmd::ClearIfOwned { reply } => {
                let ok = self.state.clipboard.as_ref().is_some_and(|o| !o.secret);
                if ok { self.state.drop_clipboard(true); }
                reply.send(Ok(ok)).ok();
            }
        }
    }
}
