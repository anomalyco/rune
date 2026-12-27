//! The clipboard worker's request and reply messages, and how a paste purpose is answered.

use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, mpsc};

use rune_core::Waker;

#[cfg(not(target_arch = "wasm32"))]
use super::{ClipboardHandoffOutcome, ClipboardOffer, CopyError};
#[cfg(any(not(target_arch = "wasm32"), test))]
use super::ClipboardReadOptions;
use super::{Backend, ClipboardContent, ClipboardOfferToken, ClipboardReadError, ClipboardWrite, CopyImageError, MemoryClipboard, Slot};

/// RAII counter token for one queued or executing mutating clipboard request.
///
/// Increments `in_flight_writes` before enqueueing and decrements it exactly once on drop—whether
/// sending fails, the worker finishes handling the request, or the receiver is dropped with the
/// request still buffered during teardown.
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct InFlightWriteGuard(Arc<AtomicU64>);

#[cfg(not(target_arch = "wasm32"))]
impl InFlightWriteGuard {
    pub(super) fn acquire(counter: &Arc<AtomicU64>) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self(Arc::clone(counter))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for InFlightWriteGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Worker-channel envelope pairing a [`Request`] with its optional [`InFlightWriteGuard`].
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub struct TrackedRequest {
    pub(super) request: Request,
    pub(super) _guard: Option<InFlightWriteGuard>,
}

#[cfg(not(target_arch = "wasm32"))]
impl TrackedRequest {
    pub(super) fn untracked(request: Request) -> Self {
        Self { request, _guard: None }
    }

    pub(super) fn into_parts(self) -> (Request, Option<InFlightWriteGuard>) {
        (self.request, self._guard)
    }
}

#[doc(hidden)]
#[derive(Clone)]
pub enum Route {
    #[cfg(not(target_arch = "wasm32"))]
    System(mpsc::Sender<Request>),
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    SystemTracked {
        sender: mpsc::Sender<TrackedRequest>,
        in_flight_writes: Arc<AtomicU64>,
        mutation_gen: Arc<AtomicU64>,
    },
    Memory(MemoryClipboard),
}
impl Route {
    pub(super) fn send(&self, request: Request) {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Route::System(worker) => { worker.send(request).ok(); }
            #[cfg(not(target_arch = "wasm32"))]
            Route::SystemTracked { sender, in_flight_writes, mutation_gen } => {
                let guard = if request.is_mutating() {
                    mutation_gen.fetch_add(1, Ordering::AcqRel);
                    Some(InFlightWriteGuard::acquire(in_flight_writes))
                } else {
                    None
                };
                sender.send(TrackedRequest { request, _guard: guard }).ok();
            }
            Route::Memory(m) => m.handle(request),
        }
    }
}

/// Why the clipboard is read.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)]
pub enum Purpose {
    /// Primary-selection or untagged paste, for this focused field or (`None`) the app, and the
    /// forms that target takes.
    Paste(Option<String>, Forms),
    /// Ordered interactive paste (`Cmd/Ctrl+V`, `EditAction::Paste`, `Tx::request_paste`) with a
    /// monotonic request id. Always answers (`Reply::Content` or `Reply::PasteEmpty`) so the
    /// runtime can release buffered keystrokes immediately on an empty or failed clipboard read.
    PasteQueued { id: u64, forms: Forms },
    /// `Tx::read_clipboard`'s callback with this id. It always hears back, empty or not.
    Read(u64),
}

/// The forms a paste target takes, so a read fetches no more than it needs.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)]
pub enum Forms {
    /// A plain field or a plain `on_paste`.
    Text,
    /// A rich `TextEdit` with no hook: text, HTML and RTF.
    Rich,
    /// A hook (`on_input_paste`, `on_paste_content`): every form, images too.
    All,
}
#[doc(hidden)]
pub enum Reply {
    Content { purpose: Purpose, content: ClipboardContent },
    PasteEmpty { id: u64 },
    PrimaryText { id: u64, text: Option<String> },
    CopyImage { id: u64, result: Result<(), CopyImageError> },
    Formats { id: u64, formats: Vec<String> },
    FormatData { id: u64, data: Option<Vec<u8>> },
    FormatResult { id: u64, result: Result<Vec<u8>, ClipboardReadError> },
}
#[derive(Clone)]
#[doc(hidden)]
pub struct CopyReply { pub id: u64, pub sender: mpsc::Sender<Reply>, pub wake: Waker }
impl CopyReply {
    pub fn send(self, result: Result<(), CopyImageError>) {
        if self.sender.send(Reply::CopyImage { id: self.id, result }).is_ok() { (self.wake)(); }
    }
}
#[derive(Clone)]
#[doc(hidden)]
pub struct Notify { pub changed: Arc<AtomicBool>, pub wake: Waker }
impl Notify {
    pub(super) fn send(&self) { self.changed.store(true, Ordering::SeqCst); (self.wake)(); }
}
#[allow(clippy::large_enum_variant, reason = "one request at a time, made and consumed on the clipboard thread")]
#[doc(hidden)]
pub enum Request {
    #[cfg(not(target_arch = "wasm32"))]
    Shutdown,
    #[cfg(not(target_arch = "wasm32"))]
    Wake,
    /// A focused Wayland write ran directly on winit's connection; drop any worker hold/lost notice.
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    SupersedeWrite,
    Write(ClipboardWrite, Option<Notify>),
    #[cfg(not(target_arch = "wasm32"))]
    WriteDirect { offer: ClipboardOffer, token: ClipboardOfferToken, reply: mpsc::Sender<Result<(), CopyError>> },
    /// Clear this secret, or whichever secret is held, if the clipboard still holds it.
    Clear(Option<Arc<Slot>>),
    /// Withdraw the last non-secret [`ClipboardOffer`] written by this process if still owned,
    /// optionally requiring its [`ClipboardOfferToken`] to match.
    ClearOffer(Option<ClipboardOfferToken>),
    /// Hand the owned non-secret X11 `CLIPBOARD` offer to `CLIPBOARD_MANAGER` via `SAVE_TARGETS`.
    #[cfg(not(target_arch = "wasm32"))]
    SaveTargets { timeout: std::time::Duration, reply: mpsc::Sender<ClipboardHandoffOutcome> },
    #[cfg(not(target_arch = "wasm32"))]
    Read { purpose: Purpose, reply: mpsc::Sender<Reply>, wake: Waker },
    /// Paste content already read synchronously on the UIKit main thread (iOS 16+ silent paste),
    /// reconciled on the worker for `own_pills` without re-reading `UIPasteboard` off-thread
    /// unless a newer write (`write_gen`) ran before this request reached the worker.
    #[cfg(not(target_arch = "wasm32"))]
    ReadPrefetched {
        purpose: Purpose,
        content: Option<ClipboardContent>,
        revision: Option<u64>,
        write_gen: u64,
        reply: mpsc::Sender<Reply>,
        wake: Waker,
    },
    #[cfg(not(target_arch = "wasm32"))]
    Formats { id: u64, reply: mpsc::Sender<Reply>, wake: Waker },
    #[cfg(not(target_arch = "wasm32"))]
    FormatsDirect { reply: mpsc::Sender<Vec<String>> },
    #[cfg(not(target_arch = "wasm32"))]
    ReadFormat { id: u64, mime: String, reply: mpsc::Sender<Reply>, wake: Waker },
    #[cfg(not(target_arch = "wasm32"))]
    ReadFormatWith { id: u64, mime: String, options: ClipboardReadOptions, reply: mpsc::Sender<Reply>, wake: Waker },
    #[cfg(not(target_arch = "wasm32"))]
    ReadFormatDirect { mime: String, reply: mpsc::Sender<Option<Vec<u8>>> },
    #[cfg(any(target_os = "linux", test))]
    ReadPrimary { id: u64, reply: mpsc::Sender<Reply>, wake: Waker },
    #[cfg(any(target_os = "linux", test))]
    ReadPrimaryDirect { reply: mpsc::Sender<Option<String>> },
    #[cfg(any(target_os = "linux", test))]
    ReadPrimaryFormat { id: u64, mime: String, reply: mpsc::Sender<Reply>, wake: Waker },
    #[cfg(any(target_os = "linux", test))]
    ReadPrimaryFormatWith { id: u64, mime: String, options: ClipboardReadOptions, reply: mpsc::Sender<Reply>, wake: Waker },
    #[cfg(any(target_os = "linux", test))]
    ReadPrimaryFormatDirect { mime: String, reply: mpsc::Sender<Option<Vec<u8>>> },
    #[cfg(any(target_os = "macos", test))]
    ReadFind { id: u64, reply: mpsc::Sender<Reply>, wake: Waker },
    #[cfg(any(target_os = "macos", test))]
    ReadFindDirect { reply: mpsc::Sender<Option<String>> },
    #[cfg(any(target_os = "macos", test))]
    WriteFind { text: String },
}
impl Request {
    /// Whether this request mutates OS clipboard contents (`Write`, `WriteDirect`, or `Clear`)
    /// and therefore participates in `in_flight_writes` / `write_gen` FIFO ordering.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn is_mutating(&self) -> bool {
        matches!(self, Request::Write(..) | Request::WriteDirect { .. } | Request::Clear(_) | Request::ClearOffer(_))
    }
}

impl Purpose {
    pub fn forms(&self) -> Forms {
        match self {
            Purpose::Paste(_, forms) | Purpose::PasteQueued { forms, .. } => *forms,
            Purpose::Read(_) => Forms::All,
        }
    }
    /// Reads what this purpose needs from `cb` and what to send back: an untagged paste skips an
    /// empty clipboard; a queued paste answers with `Reply::PasteEmpty`.
    pub(super) fn answer<B: Backend>(self, cb: &mut B) -> Option<Reply> {
        let content = match self.forms() {
            Forms::Text => cb.text().map(ClipboardContent::from),
            forms => cb.content(forms == Forms::All),
        };
        self.reply(content)
    }
    pub fn reply(self, content: Option<ClipboardContent>) -> Option<Reply> {
        let content = match self {
            Purpose::Paste(..) => content?,
            Purpose::PasteQueued { id, .. } => match content {
                Some(content) => content,
                None => return Some(Reply::PasteEmpty { id }),
            },
            Purpose::Read(_) => content.unwrap_or_default(),
        };
        Some(Reply::Content { purpose: self, content: content.untrusted() })
    }
}
