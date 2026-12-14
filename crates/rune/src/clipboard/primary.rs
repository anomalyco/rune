//! Linux's primary selection on the OS: native `zwp_primary_selection_v1` on Wayland when the
//! compositor advertises it (GNOME/Mutter, Flatpak, KDE, Sway, Hyprland), falling back to a
//! dedicated worker (`rune-primary`) over Wayland data-control (`clipboard::wayland`) or
//! `arboard` on X11 when the compositor lacks
//! `zwp_primary_selection_device_manager_v1` (data-control). Kept separate from the clipboard
//! worker so primary reads never wait behind clipboard reads and secret holds never see it.
//! What goes on it and where middle-click pastes live in `runtime/input/primary_selection.rs`.
use super::*;
use crate::platform::wayland::primary_selection::wire::{ClaimDispatch, ReadDispatch};

use std::sync::Mutex;
type Board = rune_transfer::clipboard::native::PrimaryBoard;
fn open() -> Option<Board> { Board::open() }
fn write(board: &mut Board, text: String) { board.write(text); }
fn read(board: &mut Board) -> Option<String> { board.read() }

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
    let due = rune_transfer::clipboard::keep_alive().and_then(|d| idle_since.checked_add(d))?;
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
    let mut was_owning = false;
    let mut idle_since = crate::time::now();
    let mut pending: Option<Request> = None;
    loop {
        let owns_primary = board.as_ref().is_some_and(Board::holds_selection);
        if was_owning && !owns_primary {
            idle_since = crate::time::now();
        }
        was_owning = owns_primary;
        let request = if let Some(req) = pending.take() {
            req
        } else {
            let retire_at = (!owns_primary)
                .then(|| rune_transfer::clipboard::keep_alive().and_then(|d| idle_since.checked_add(d)))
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
        if board.as_ref().is_none_or(|b| !b.is_alive()) {
            board = open();
            if let Some(cb) = board.as_mut() {
                cb.set_ownership_wake(std::sync::Arc::new(wake));
            }
        }
        let Some(cb) = board.as_mut() else {
            idle_since = crate::time::now();
            continue;
        };
        match request {
            Request::Write(text) => write(cb, text),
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
        let primary = rt.primary_selection_mut();
        if std::mem::take(&mut primary.claim) {
            primary.source = None;
            match wire::try_claim() {
                ClaimDispatch::Claimed(source) => primary.source = Some(source),
                ClaimDispatch::Skipped => {}
                // arboard takes the text up front: the host builds it on its next turn.
                ClaimDispatch::Fallback => {
                    primary.wanted = true;
                    self.fire_wake();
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
        if let Some(target) = primary.paste.take() {
            let reply_tx = self.inner().sender.clone();
            let wake_reply = self.wake_clone();
            let deliver = Box::new(move |target: String, text: String, wake_needed: bool| {
                if text.is_empty() { return; }
                let answer = Purpose::Paste(Some(target), Forms::Text)
                    .reply(Some(ClipboardContent::from(Zeroizing::new(text))));
                if let Some(answer) = answer && reply_tx.send(answer).is_ok() && wake_needed {
                    wake_reply();
                }
            });
            match crate::platform::wayland::primary_selection::wire::try_read(target, self.wake_clone(), deliver) {
                ReadDispatch::Handled => {}
                ReadDispatch::Fallback(target) => {
                    send(Request::Read { target, reply: self.inner().sender.clone(), wake: self.wake_clone() });
                }
            }
        }
    }
}
