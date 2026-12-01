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
}

static WORKER: OnceLock<mpsc::Sender<Request>> = OnceLock::new();

fn worker() -> &'static mpsc::Sender<Request> {
    if cfg!(test) {
        panic!("unit test reached the OS primary selection; install a test clipboard (`rt.use_clipboard` or `Client::use_memory`)");
    }
    WORKER.get_or_init(|| {
        let (sender, requests) = mpsc::channel();
        std::thread::Builder::new().name("rune-primary".into()).spawn(move || run(requests)).ok();
        sender
    })
}

fn run(requests: mpsc::Receiver<Request>) {
    let mut board: Option<Board> = None;
    for request in requests {
        if board.is_none() { board = open(); }
        let Some(cb) = board.as_mut() else { continue };
        match request {
            Request::Write(text) => write(cb, text),
            Request::Read { target, reply, wake } => {
                let text = read(cb);
                let answer = Purpose::Paste(Some(target), Forms::Text).reply(text.map(|t| ClipboardContent::from(Zeroizing::new(t))));
                if let Some(answer) = answer && reply.send(answer).is_ok() { wake(); }
            }
        }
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
                None if !text.is_empty() => { worker().send(Request::Write(text)).ok(); }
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
                    worker().send(Request::Read { target, reply: self.sender.clone(), wake: self.wake.clone() }).ok();
                }
            }
        }
    }
}
