//! Linux's primary selection on the OS: native `zwp_primary_selection_v1` on Wayland when the
//! compositor advertises it (GNOME/Mutter, Flatpak, KDE, Sway, Hyprland), falling back to a
//! dedicated worker (`rune-primary`) over arboard (wl-clipboard-rs without the `x11` feature,
//! `clipboard::wayland`) on X11 or Wayland compositors without
//! `zwp_primary_selection_device_manager_v1` (data-control). Kept separate from the clipboard
//! worker so primary reads never wait behind clipboard reads and secret holds never see it.
//! What goes on it and where middle-click pastes live in `runtime/input/primary_selection.rs`.
use super::*;
use crate::platform::wayland::primary_selection::wire::{ClaimDispatch, ReadDispatch};

#[cfg(not(wayland_only))]
type Board = arboard::Clipboard;
#[cfg(wayland_only)]
type Board = super::wayland::Clipboard;

#[cfg(not(wayland_only))]
fn open() -> Option<Board> { arboard::Clipboard::new().ok() }
#[cfg(wayland_only)]
fn open() -> Option<Board> { Board::open() }

#[cfg(not(wayland_only))]
fn write(board: &mut Board, text: String) {
    use arboard::{LinuxClipboardKind, SetExtLinux};
    board.set().clipboard(LinuxClipboardKind::Primary).text(text).ok();
}
#[cfg(wayland_only)]
fn write(board: &mut Board, text: String) { board.write_primary(text); }

#[cfg(not(wayland_only))]
fn read(board: &mut Board) -> Option<String> {
    use arboard::{GetExtLinux, LinuxClipboardKind};
    board.get().clipboard(LinuxClipboardKind::Primary).text().ok().filter(|t| !t.is_empty())
}
#[cfg(wayland_only)]
fn read(board: &mut Board) -> Option<String> { board.read_primary() }

enum Request {
    Write(String),
    /// Paste it into field `target`: the answer comes back as that field's paste.
    Read { target: String, reply: mpsc::Sender<Reply>, wake: Waker },
    Wake,
    Shutdown,
}

struct PrimaryWorker {
    id: u64,
    sender: mpsc::Sender<Request>,
    handle: std::thread::JoinHandle<()>,
    completed: mpsc::Receiver<()>,
}

struct PrimarySlot {
    worker: Option<PrimaryWorker>,
    next_id: u64,
}

static WORKER: Mutex<PrimarySlot> = Mutex::new(PrimarySlot { worker: None, next_id: 1 });

fn send(request: Request) {
    if cfg!(test) {
        panic!("unit test reached the OS primary selection; install a test clipboard (`rt.use_clipboard` or `Client::use_memory`)");
    }
    let mut slot = lock(&WORKER);
    if slot.worker.is_none() {
        let id = slot.next_id;
        slot.next_id = slot.next_id.wrapping_add(1).max(1);
        let (sender, requests) = mpsc::channel();
        let (done, completed) = mpsc::channel();
        if let Ok(handle) = std::thread::Builder::new().name("rune-primary".into()).spawn(move || {
            run(id, requests);
            done.send(()).ok();
        }) {
            slot.worker = Some(PrimaryWorker { id, sender, handle, completed });
        }
    }
    if let Some(worker) = &slot.worker {
        worker.sender.send(request).ok();
    }
}

pub(super) fn wake() {
    let slot = lock(&WORKER);
    if let Some(worker) = &slot.worker {
        worker.sender.send(Request::Wake).ok();
    }
}

pub(super) fn shutdown() {
    let worker = lock(&WORKER).worker.take();
    if let Some(worker) = worker {
        worker.sender.send(Request::Shutdown).ok();
        if worker.completed.recv_timeout(Duration::from_millis(250)).is_ok() {
            worker.handle.join().ok();
        }
    }
}

fn try_retire(id: u64, requests: &mpsc::Receiver<Request>, idle_since: Instant) -> Option<Option<Request>> {
    let mut slot = lock(&WORKER);
    loop {
        match requests.try_recv() {
            Ok(Request::Wake) => continue,
            Ok(Request::Shutdown) | Err(mpsc::TryRecvError::Disconnected) => return Some(None),
            Ok(req) => return Some(Some(req)),
            Err(mpsc::TryRecvError::Empty) => break,
        }
    }
    if slot.worker.as_ref().is_none_or(|w| w.id != id) {
        return Some(None);
    }
    let due = super::native::keep_alive().and_then(|d| idle_since.checked_add(d))?;
    if crate::time::now() < due {
        return None;
    }
    let retired = slot.worker.take();
    drop(slot);
    drop(retired);
    Some(None)
}

fn run(id: u64, requests: mpsc::Receiver<Request>) {
    let mut board: Option<Board> = None;
    #[cfg_attr(wayland_only, allow(unused_mut))]
    let mut owns_primary = false;
    let mut idle_since = crate::time::now();
    let mut pending: Option<Request> = None;
    loop {
        let request = if let Some(req) = pending.take() {
            req
        } else {
            let retire_at = (!owns_primary)
                .then(|| super::native::keep_alive().and_then(|d| idle_since.checked_add(d)))
                .flatten();
            if let Some(at) = retire_at && crate::time::now() >= at {
                match try_retire(id, &requests, idle_since) {
                    Some(None) => break,
                    Some(Some(req)) => { pending = Some(req); continue; }
                    None => continue,
                }
            }
            let received = match retire_at {
                Some(at) => requests.recv_timeout(at.saturating_duration_since(crate::time::now())),
                None => requests.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            };
            match received {
                Ok(Request::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Ok(Request::Wake) | Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Ok(req) => req,
            }
        };
        if matches!(request, Request::Shutdown) { break; }
        if matches!(request, Request::Wake) { continue; }
        if board.is_none() { board = open(); }
        let Some(cb) = board.as_mut() else {
            idle_since = crate::time::now();
            continue;
        };
        match request {
            Request::Write(text) => {
                write(cb, text);
                // On X11, `arboard::Clipboard` owns the selection while alive; keep it.
                #[cfg(not(wayland_only))]
                { owns_primary = true; }
            }
            Request::Read { target, reply, wake } => {
                let text = read(cb);
                let answer = Purpose::Paste(Some(target), Forms::Text).reply(text.map(|t| ClipboardContent::from(Zeroizing::new(t))));
                if let Some(answer) = answer && reply.send(answer).is_ok() { wake(); }
            }
            Request::Wake | Request::Shutdown => {}
        }
        idle_since = crate::time::now();
    }
}

impl Client {
    /// Hands the Wayland `zwp_primary_selection_v1` backend (or arboard fallback worker) what
    /// the runtime asked of the primary selection: a claim without the text, and the text once
    /// it was asked for and built.
    pub(super) fn flush_primary(&self, rt: &mut crate::runtime::RuntimeCore) {
        use crate::platform::wayland::primary_selection::wire;
        let primary = &mut rt.edit.primary;
        if std::mem::take(&mut primary.claim) {
            primary.source = None;
            match wire::try_claim() {
                ClaimDispatch::Claimed(source) => primary.source = Some(source),
                ClaimDispatch::Skipped => {}
                // arboard takes the text up front: the host builds it on its next turn.
                ClaimDispatch::Fallback => {
                    primary.wanted = true;
                    (self.wake)();
                }
            }
        }
        if let Some(text) = primary.served.take() {
            match primary.source {
                Some(source) => wire::provide(source, Some(text).filter(|t| !t.is_empty())),
                None if !text.is_empty() => { send(Request::Write(text)); }
                None => {}
            }
        }
        if let Some(target) = rt.edit.primary.paste.take() {
            let reply_tx = self.sender.clone();
            let wake_reply = self.wake.clone();
            let deliver = Box::new(move |target: String, text: String, wake_needed: bool| {
                if text.is_empty() { return; }
                let answer = Purpose::Paste(Some(target), Forms::Text)
                    .reply(Some(ClipboardContent::from(Zeroizing::new(text))));
                if let Some(answer) = answer && reply_tx.send(answer).is_ok() && wake_needed {
                    wake_reply();
                }
            });
            match crate::platform::wayland::primary_selection::wire::try_read(target, self.wake.clone(), deliver) {
                ReadDispatch::Handled => {}
                ReadDispatch::Fallback(target) => {
                    send(Request::Read { target, reply: self.sender.clone(), wake: self.wake.clone() });
                }
            }
        }
    }
}
