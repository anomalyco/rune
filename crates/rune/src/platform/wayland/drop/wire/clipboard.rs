//! The clipboard over the display's shared `wl_data_device`, for compositors without
//! data-control (GNOME): a window holds the device from its creation (`hold_clipboard`) so the
//! compositor's focus-time `selection` reaches it, the clipboard worker (`clipboard::wayland`)
//! sends `ClipboardCmd`s, and the UI thread answers them in `Controller::pump`, owning the selection
//! with a `wl_data_source` and reading peers' offers on bounded worker threads.

use std::cell::RefCell;
use std::collections::HashSet;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::Duration;

use wayland_client::protocol::wl_data_offer::WlDataOffer;
use wayland_client::protocol::wl_data_source::{self, WlDataSource};
use wayland_client::{Connection, Dispatch, QueueHandle};

use super::super::machine::{ReadOutcome, WindowToken};
use super::super::watch::{WakePool, wayland_ids};
use super::{CONTROLLERS, Controller, QueueState};
use crate::ClipboardOffer;
use crate::clipboard::{MIME_PASSWORD_HINT, match_mime, normalize_offered_types};
use crate::platform::wayland::pipe::unix::{CancelToken, DoneFlag, SignalOnDrop, THREAD_JOIN_BOUND, join_bounded, make_pipe, read_fd_bounded};
use crate::platform::wayland::pipe_write::{MAX_PIPE_WRITE_BYTES, PIPE_WRITE_TIMEOUT};
use crate::platform::wayland::pipe_write::unix::{WriteCancel, write_fd_bounded};
use crate::platform::wayland::serial;
use crate::runtime::Waker;

thread_local! {
    /// Displays found to offer data-control, where the clipboard has its own connection.
    static DATA_CONTROL: RefCell<HashSet<usize>> = RefCell::new(HashSet::new());
}

/// The clipboard worker's way to the data device a window holds for the clipboard: the display,
/// the commands' channel, and the windows to wake to run them.
static CLIPBOARD: Mutex<Option<(usize, mpsc::Sender<ClipboardCmd>, WakePool)>> = Mutex::new(None);

/// A read's own time, under the clipboard worker's 2 s wait for its answer.
const CLIPBOARD_READ_TIMEOUT: Duration = Duration::from_millis(1500);

/// What the clipboard worker (`clipboard::wayland`) asks of the data device on compositors
/// without data-control (GNOME); the UI thread answers in `take`.
pub(crate) enum ClipboardCmd {
    /// Owns the selection with these formats, served on request.
    Write { offer: ClipboardOffer, secret: bool, reply: mpsc::Sender<Result<(), String>> },
    /// The selection's formats.
    Formats { reply: mpsc::Sender<Vec<String>> },
    /// The selection in `mime`, read on a worker thread.
    Read { mime: String, max_bytes: usize, reply: mpsc::Sender<Option<Vec<u8>>> },
    /// Gives up the selection (a secret's time ran out).
    Clear { reply: mpsc::Sender<Result<(), String>> },
}

/// Hands `cmd` to the data device a window holds for the clipboard and wakes the UI thread to
/// run it; `false` when no window holds one.
pub(crate) fn send_clipboard(cmd: ClipboardCmd) -> bool {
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
pub(crate) fn has_clipboard() -> bool {
    clipboard_link().is_some()
}

/// Keeps a display's data device bound for the clipboard while its window lives.
pub(crate) struct ClipboardHold {
    display: usize,
    token: WindowToken,
}

impl Drop for ClipboardHold {
    fn drop(&mut self) {
        CONTROLLERS.try_with(|map| {
            let mut map = map.borrow_mut();
            let remove = map.get_mut(&self.display).is_some_and(|controller| {
                controller.release_clipboard(self.token);
                controller.is_empty()
            });
            if remove {
                map.remove(&self.display);
            }
        }).ok();
    }
}

/// Binds `window`'s display data device for the clipboard when the compositor offers no
/// data-control protocol (GNOME), where the clipboard has no other Wayland way in. Bound before
/// the window is focused: the compositor sends a device the selection when focus arrives. `None`
/// off Wayland, with data-control, or without `wl_data_device_manager`.
pub(crate) fn hold_clipboard(window: &winit::window::Window, wake: Waker) -> Option<ClipboardHold> {
    let (display_ptr, _) = wayland_ids(window)?;
    if DATA_CONTROL.with(|known| known.borrow().contains(&display_ptr)) {
        return None;
    }
    CONTROLLERS.with(|map| {
        use std::collections::hash_map::Entry;
        let mut map = map.borrow_mut();
        let controller = match map.entry(display_ptr) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(Controller::new(display_ptr as *mut std::ffi::c_void)?),
        };
        if controller.has_data_control() {
            DATA_CONTROL.with(|known| known.borrow_mut().insert(display_ptr));
            if controller.is_empty() {
                map.remove(&display_ptr);
            }
            return None;
        }
        let token = controller.hold_clipboard(wake);
        Some(ClipboardHold { display: display_ptr, token })
    })
}

/// A thread writing the selection to a peer or reading a peer's selection.
pub(super) struct ClipboardWorker {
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

    pub(super) fn cancel_and_join(mut self) {
        (self.cancel)();
        if let Some(thread) = self.thread.take() {
            let _ = join_bounded(thread, &self.done, THREAD_JOIN_BOUND);
        }
    }
}

/// The selection this client owns: its formats and the source peers ask for them.
pub(super) struct OwnedClipboard {
    pub(super) offer: ClipboardOffer,
    pub(super) secret: bool,
    pub(super) source: WlDataSource,
}

/// User data of the clipboard's `wl_data_source` (a drag's is its `DragId`).
struct ClipboardSource;

impl QueueState {
    pub(super) fn drop_clipboard(&mut self, lost: bool) {
        if let Some(owned) = self.clipboard.take() {
            owned.source.destroy();
            self.needs_flush = true;
            if lost {
                owned.offer.fire_lost();
            }
        }
    }

    pub(super) fn reap_clipboard_workers(&mut self) {
        let (done, running) = std::mem::take(&mut self.clipboard_workers).into_iter().partition(|w| w.done.is_done());
        self.clipboard_workers = running;
        for worker in done {
            worker.cancel_and_join();
        }
    }

    /// A peer asked for the selection we own in `mime`.
    fn send_clipboard(&mut self, source: &WlDataSource, mime: String, fd: OwnedFd) {
        self.reap_clipboard_workers();
        let Some(owned) = self.clipboard.as_ref().filter(|owned| owned.source == *source) else {
            return;
        };
        let bytes = if owned.secret && mime == MIME_PASSWORD_HINT { Some(b"secret".to_vec()) } else { owned.offer.resolve(&mime) };
        let (Some(bytes), Some(cancel)) = (bytes, WriteCancel::new().map(Arc::new)) else {
            return;
        };
        let worker_cancel = cancel.clone();
        let write = move || {
            let _ = write_fd_bounded(fd, &bytes, &worker_cancel, MAX_PIPE_WRITE_BYTES, PIPE_WRITE_TIMEOUT);
        };
        if let Some(worker) = ClipboardWorker::spawn("rune-wayland-clip-write", Box::new(move || cancel.cancel()), write) {
            self.clipboard_workers.push(worker);
        }
    }

    fn selection_offer(&self) -> Option<(&WlDataOffer, &[String])> {
        self.selection.values().find_map(|id| Some((self.offers.get(id)?, self.mimes.get(id).map_or(&[][..], Vec::as_slice))))
    }

    fn clipboard_formats(&self) -> Vec<String> {
        match &self.clipboard {
            Some(owned) => owned.offer.format_names(),
            None => self.selection_offer().map(|(_, mimes)| normalize_offered_types(mimes.iter().cloned())).unwrap_or_default(),
        }
    }

    fn read_clipboard(&mut self, mime: &str, max_bytes: usize, reply: mpsc::Sender<Option<Vec<u8>>>) {
        if let Some(owned) = &self.clipboard {
            reply.send(owned.offer.resolve(mime).filter(|bytes| bytes.len() <= max_bytes)).ok();
            return;
        }
        let (Some((read_fd, write_fd)), Some(cancel)) = (make_pipe(), CancelToken::new().map(Arc::new)) else {
            reply.send(None).ok();
            return;
        };
        let Some((offer, mimes)) = self.selection_offer() else {
            reply.send(None).ok();
            return;
        };
        let Some(matched) = match_mime(mimes, mime) else {
            reply.send(None).ok();
            return;
        };
        offer.receive(matched.to_owned(), write_fd.as_fd());
        drop(write_fd);
        self.needs_flush = true;
        let worker_cancel = cancel.clone();
        let read = move || {
                let bytes = match read_fd_bounded(read_fd, &worker_cancel, max_bytes, CLIPBOARD_READ_TIMEOUT) {
                Some(ReadOutcome::Bytes(bytes)) => Some(bytes),
                _ => None,
            };
            reply.send(bytes).ok();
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

impl Controller {
    pub(super) fn has_data_control(&self) -> bool {
        self.globals.as_ref().is_some_and(|globals| {
            globals.contents().with_list(|list| {
                list.iter().any(|g| g.interface == "ext_data_control_manager_v1" || g.interface == "zwlr_data_control_manager_v1")
            })
        })
    }

    fn hold_clipboard(&mut self, wake: Waker) -> WindowToken {
        self.clipboard_token += 1;
        let token = self.clipboard_token;
        self.state.wakers.add(token, wake);
        self.clipboard_holds.push(token);
        if self.clipboard_rx.is_none() {
            let (tx, rx) = mpsc::channel();
            self.clipboard_rx = Some(rx);
            *clipboard_link() = Some((self.display_ptr, tx, self.state.wakers.clone()));
        }
        token
    }

    fn release_clipboard(&mut self, token: WindowToken) {
        self.state.wakers.remove(token);
        self.clipboard_holds.retain(|t| *t != token);
        if self.clipboard_holds.is_empty() {
            self.unlink_clipboard();
            self.state.drop_clipboard(true);
            if self.state.needs_flush {
                self.state.needs_flush = false;
                self.queue.flush().ok();
            }
        }
    }

    pub(super) fn unlink_clipboard(&mut self) {
        self.clipboard_rx = None;
        let mut link = clipboard_link();
        if link.as_ref().is_some_and(|(display, _, _)| *display == self.display_ptr) {
            *link = None;
        }
    }

    /// Owns the selection on the seat of the latest input, whose serial the compositor asks for.
    fn write_clipboard(&mut self, offer: ClipboardOffer, secret: bool) -> Result<(), String> {
        self.state.drop_clipboard(true);
        let input = serial::wire::latest_input(self.display_ptr);
        let (Some(manager), Some(input)) = (&self.state.manager, input) else {
            offer.fire_lost();
            return Err("no Wayland input to own the clipboard with yet".into());
        };
        let Some(seat_dev) = self.state.seats.get(&input.seat) else {
            offer.fire_lost();
            return Err("no Wayland data device for the input's seat".into());
        };
        let source = manager.create_data_source(&self.queue.handle(), ClipboardSource);
        let mimes = offer.format_names();
        for mime in &mimes {
            source.offer(mime.clone());
        }
        if secret && !mimes.iter().any(|m| m == MIME_PASSWORD_HINT) {
            source.offer(MIME_PASSWORD_HINT.to_owned());
        }
        seat_dev.device.set_selection(Some(&source), input.serial);
        self.state.clipboard = Some(OwnedClipboard { offer, secret, source });
        self.state.needs_flush = true;
        Ok(())
    }

    pub(super) fn run_clipboard(&mut self, cmd: ClipboardCmd) {
        match cmd {
            ClipboardCmd::Write { offer, secret, reply } => {
                let result = self.write_clipboard(offer, secret);
                reply.send(result).ok();
            }
            ClipboardCmd::Formats { reply } => {
                reply.send(self.state.clipboard_formats()).ok();
            }
            ClipboardCmd::Read { mime, max_bytes, reply } => self.state.read_clipboard(&mime, max_bytes, reply),
            ClipboardCmd::Clear { reply } => {
                self.state.drop_clipboard(true);
                reply.send(Ok(())).ok();
            }
        }
    }
}
