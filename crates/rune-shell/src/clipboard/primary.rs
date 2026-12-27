//! Linux's primary selection on the OS: native `zwp_primary_selection_v1` on Wayland when the
//! compositor advertises it (GNOME/Mutter, Flatpak, KDE, Sway, Hyprland), falling back to a
//! dedicated worker (`rune-primary`) over Wayland data-control (`clipboard::wayland`) or
//! `arboard` on X11 when the compositor lacks
//! `zwp_primary_selection_device_manager_v1` (data-control). Kept separate from the clipboard
//! worker so primary reads never wait behind clipboard reads and secret holds never see it.
//! What goes on it and where middle-click pastes live in `runtime/input/primary_selection.rs`.
use std::sync::OnceLock;

use rune_transfer::clipboard::retire::{ControlMsg, RetireContext, RetireOutcome, RetireSlot};

use super::*;
use crate::platform::wayland::primary_selection::wire::{ClaimDispatch, ReadDispatch};

type Board = rune_transfer::clipboard::native::PrimaryBoard;
fn open() -> Option<Board> { Board::open() }
fn write(board: &mut Board, text: String) { board.write(text); }
fn read(board: &mut Board) -> Option<String> { board.read() }

enum Request {
    Write(String),
    WriteOffer(ClipboardOffer),
    /// Paste it into field `target`: the answer comes back as that field's paste.
    Read { target: String, reply: mpsc::Sender<Reply>, wake: Waker },
    Wake,
    Shutdown,
}

fn classify_request(req: &Request) -> ControlMsg {
    match req {
        Request::Wake => ControlMsg::Wake,
        Request::Shutdown => ControlMsg::Shutdown,
        Request::Write(_) | Request::WriteOffer(_) | Request::Read { .. } => ControlMsg::Work,
    }
}

fn worker() -> &'static RetireSlot<Request> {
    static WORKER: OnceLock<RetireSlot<Request>> = OnceLock::new();
    WORKER.get_or_init(|| {
        RetireSlot::new(
            "rune-primary",
            cfg!(any(test, feature = "test-hooks")).then_some(
                "unit test reached the OS primary selection; install a test clipboard (`rt.use_clipboard` or `Client::use_memory`)",
            ),
            run,
        )
    })
}

fn send(request: Request) {
    match worker().send(request) {
        Err(Request::Read { target, reply, wake }) => {
            let answer = Purpose::Paste(Some(target), Forms::Text).reply(None);
            if let Some(answer) = answer && reply.send(answer).is_ok() {
                wake();
            }
        }
        Err(Request::WriteOffer(offer)) => offer.fire_lost(),
        _ => {}
    }
}

#[doc(hidden)] pub fn wake() {
    worker().send_if_running(Request::Wake);
}

#[doc(hidden)] pub fn shutdown() {
    worker().shutdown(Request::Shutdown);
}

fn run(requests: mpsc::Receiver<Request>, ctx: RetireContext<Request>) {
    let mut board: Option<Board> = None;
    let mut was_owning = false;
    let mut idle_since: Instant = crate::time::now();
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
            let keep_alive = rune_transfer::clipboard::keep_alive();
            let retire_at = (!owns_primary)
                .then(|| keep_alive.and_then(|d| idle_since.checked_add(d)))
                .flatten();
            if let Some(at) = retire_at && crate::time::now() >= at {
                match ctx.try_retire(
                    &requests,
                    idle_since,
                    |_| rune_transfer::clipboard::keep_alive(),
                    classify_request,
                ) {
                    RetireOutcome::Exit => break,
                    RetireOutcome::Request(req) => { pending = Some(req); continue; }
                    RetireOutcome::Stay => continue,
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
                let wake_tx = ctx.wake_sender();
                cb.set_ownership_wake(std::sync::Arc::new(move || { wake_tx.send(Request::Wake).ok(); }));
            }
        }
        let Some(cb) = board.as_mut() else {
            if let Request::WriteOffer(offer) = request { offer.fire_lost(); }
            idle_since = crate::time::now();
            continue;
        };
        match request {
            Request::Write(text) => write(cb, text),
            Request::WriteOffer(offer) => cb.write_offer(&offer),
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
    #[doc(hidden)] pub fn flush_primary(&self, rt: &mut crate::runtime::RuntimeCore) {
        use crate::platform::wayland::primary_selection::wire;
        let primary = rt.primary_selection_mut();
        if let Some(offer) = primary.pending_offer.take() {
            primary.source = None;
            primary.claim = false;
            match wire::try_claim_offer(offer) {
                Ok(ClaimDispatch::Claimed(source)) => primary.source = Some(source),
                Ok(ClaimDispatch::Skipped | ClaimDispatch::Fallback) => {}
                Err(offer) => send(Request::WriteOffer(offer)),
            }
        }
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
