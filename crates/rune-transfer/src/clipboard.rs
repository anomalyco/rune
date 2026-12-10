//! One OS clipboard worker shared by windows and overlays. No OS reads on the event thread.
//!
//! A secret copy hands back a `SecretCopy` the app can ask about or clear. The worker keeps a
//! keyed fingerprint of the secret, never its text, and watches the clipboard's change count
//! while it holds one. Tests can give runtimes a shared `memory()` clipboard instead; without
//! one, headless runtimes never touch the OS clipboard.
//!
//! Copies and pastes can carry HTML and RTF beside the plain text ([`ClipboardContent`]).
//! HTML read from the clipboard passes through [`sanitize_html`] on the worker; on macOS an
//! RTF-only clipboard (TextEdit, Notes, Pages) is converted to HTML there too.
//!
//! On Android and on Wayland compositors without data-control (such as GNOME), the host (`rune`)
//! registers narrow JNI / `wl_data_device` callbacks so seat and bridge ownership remain host-side.
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(any(test, not(target_arch = "wasm32")))]
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
#[cfg(any(test, not(target_arch = "wasm32")))]
use std::sync::OnceLock;
#[cfg(any(test, not(target_arch = "wasm32")))]
use std::time::Duration;
use rune_core::{Waker, machine::Seq, time::Instant};
use zeroize::Zeroizing;

#[cfg(any(target_os = "android", test))]
#[doc(hidden)]
pub mod android;
#[cfg(test)]
mod android_tests;
mod content;
mod html;
#[cfg(any(target_os = "ios", test))]
mod ios;
#[cfg(test)]
mod ios_tests;
mod memory;
#[doc(hidden)]
pub mod mime;
mod offer;
mod secret;
#[cfg(test)]
mod secret_tests;
#[doc(hidden)]
pub mod uri_list;
#[doc(hidden)]
pub mod watch;
mod write;
#[cfg(any(target_os = "windows", test))]
mod windows;
#[cfg(test)]
mod windows_tests;
#[cfg(any(x11, test))]
mod x11;
#[cfg(target_os = "macos")]
pub(crate) mod macos;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub mod native;
#[cfg(not(target_arch = "wasm32"))]
mod worker;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[doc(hidden)]
pub mod wayland;
#[doc(hidden)]
pub mod web_file;
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub use macos::{file_path as macos_file_path, tiff_to_png};
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use windows::decode_utf16_nul;
pub use content::{ClipboardContent, ClipboardImage, CopyError, CopyImageError, MAX_IMAGE_BYTES};
#[allow(unused_imports)]
#[doc(hidden)]
pub use content::{ReadForms, valid_image_size};
pub use html::sanitize_html;
pub use memory::{MemoryClipboard, memory};
#[cfg(test)]
use memory::Board;
pub use offer::{ClipboardOffer, MAX_FORMAT_BYTES, is_valid_mime};
#[doc(hidden)]
pub use offer::is_plain_text_mime;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[doc(hidden)]
pub use offer::{MIME_PASSWORD_HINT, match_mime, normalize_offered_types};
#[cfg(not(target_arch = "wasm32"))]
pub use native::{
    clipboard_available_formats, clipboard_read_format, clipboard_read_primary,
    clipboard_read_primary_format, clipboard_write_formats, keep_alive, set_keep_alive,
};
pub use secret::{SecretCopy, SecretState};
pub use watch::{ClipboardSubscription, on_changed};
pub use web_file::{MAX_WEB_FILES, WebFile};
pub use write::ClipboardWrite;
use offer::LostNotice;
use secret::{Alarm, Hold, HoldEffect, HoldEvent, Slot, step_hold};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> { rune_core::sync::lock_unpoisoned(m) }



#[doc(hidden)]
#[derive(Clone)]
pub enum Route {
    #[cfg(not(target_arch = "wasm32"))]
    System(mpsc::Sender<Request>),
    Memory(MemoryClipboard),
}
impl Route {
    fn send(&self, request: Request) {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Route::System(worker) => { worker.send(request).ok(); }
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
    /// A rich [`TextEdit`](rune_edit::TextEdit) with no hook: text, HTML and RTF.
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
    fn send(&self) { self.changed.store(true, Ordering::SeqCst); (self.wake)(); }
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
    WriteDirect { offer: ClipboardOffer, reply: mpsc::Sender<Result<(), CopyError>> },
    /// Clear this secret, or whichever secret is held, if the clipboard still holds it.
    Clear(Option<Arc<Slot>>),
    #[cfg(not(target_arch = "wasm32"))]
    Read { purpose: Purpose, reply: mpsc::Sender<Reply>, wake: Waker },
    #[cfg(not(target_arch = "wasm32"))]
    Formats { id: u64, reply: mpsc::Sender<Reply>, wake: Waker },
    #[cfg(not(target_arch = "wasm32"))]
    FormatsDirect { reply: mpsc::Sender<Vec<String>> },
    #[cfg(not(target_arch = "wasm32"))]
    ReadFormat { id: u64, mime: String, reply: mpsc::Sender<Reply>, wake: Waker },
    #[cfg(not(target_arch = "wasm32"))]
    ReadFormatDirect { mime: String, reply: mpsc::Sender<Option<Vec<u8>>> },
    #[cfg(any(target_os = "linux", test))]
    ReadPrimary { id: u64, reply: mpsc::Sender<Reply>, wake: Waker },
    #[cfg(any(target_os = "linux", test))]
    ReadPrimaryDirect { reply: mpsc::Sender<Option<String>> },
    #[cfg(any(target_os = "linux", test))]
    ReadPrimaryFormat { id: u64, mime: String, reply: mpsc::Sender<Reply>, wake: Waker },
    #[cfg(any(target_os = "linux", test))]
    ReadPrimaryFormatDirect { mime: String, reply: mpsc::Sender<Option<Vec<u8>>> },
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
    fn answer<B: Backend>(self, cb: &mut B) -> Option<Reply> {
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

/// The OS clipboard's current change counter, when the platform exposes one without reading
/// the clipboard's contents.
///
/// Returns `Some(n)` on macOS (`NSPasteboard.changeCount`), iOS
/// (`UIPasteboard.generalPasteboard.changeCount`, metadata-only without triggering the iOS 16+
/// paste banner), Windows (`GetClipboardSequenceNumber`), Android (from
/// `OnPrimaryClipChangedListener` once a `RuneView` has initialized), and Linux/BSD while a
/// clipboard watcher ([`on_changed`], `App::on_clipboard_change`,
/// or `WindowSpec::on_clipboard_change`) is active
/// (focused-only on Wayland compositors without `ext_data_control_v1` / `zwlr_data_control_v1`,
/// such as GNOME). Returns `None` on Linux/BSD when no watcher is active, and on web.
///
/// Reading the counter never opens or reads the clipboard's contents and starts no background
/// work. Compare two readings for inequality (`!=`) rather than ordering, as the Windows
/// sequence number is a 32-bit counter that can wrap.
///
/// ```
/// if let Some(rev) = rune_transfer::clipboard::revision() {
///     // Compare against the last seen revision before requesting a read.
///     let _ = rev;
/// }
/// ```
pub fn revision() -> Option<u64> {
    #[cfg(not(target_arch = "wasm32"))]
    { native::revision() }
    #[cfg(target_arch = "wasm32")]
    { None }
}

/// Wipes the secret Rune copied last, if the clipboard still holds it, from outside any handler
/// (the session locking, `platform::win32::session_lock`). Nothing was copied yet: nothing to do.
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub fn clear_secret_now() {
    native::clear_secret_now();
}

/// Called by the shared event-loop exit path, including overlay-only applications.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn shutdown() {
    native::shutdown();
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[doc(hidden)]
pub fn native_worker_started() -> bool {
    native::worker_started()
}

trait Backend {
    fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String>;
    fn write_offer(&mut self, offer: &ClipboardOffer, _secret: bool) -> Result<(), String> {
        self.write(&ClipboardWrite::new(offer.to_content()))
    }
    fn text(&mut self) -> Option<Zeroizing<String>>;
    /// Every form a paste can use, unsanitised, and the image and files only when asked (`all`):
    /// decoding an image can take a while.
    fn content(&mut self, _all: bool) -> Option<ClipboardContent> { self.text().map(ClipboardContent::from) }
    fn available_formats(&mut self) -> Vec<String> {
        self.content(true).map(|c| ClipboardOffer::from_content(&c).format_names()).unwrap_or_default()
    }
    fn read_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        self.content(true).and_then(|c| ClipboardOffer::from_content(&c).resolve(mime))
    }
    fn primary_text(&mut self) -> Option<String> { None }
    fn read_primary_format(&mut self, _mime: &str) -> Option<Vec<u8>> { None }
    fn revision(&self) -> Option<u64>;
    fn clear(&mut self) -> Result<(), String>;
    /// True when `revision()` alone proves whether the clipboard still holds our last write
    /// without reading its contents back (iOS 16+, where background reads trigger the paste banner).
    fn revision_only_unchanged(&self) -> bool { false }
    /// True when the backend fires `ClipboardOffer::on_lost` directly from OS ownership-loss
    /// events (Wayland `cancelled`, X11 `SelectionClear`).
    fn handles_own_lost_notice(&self) -> bool { false }
    #[cfg(not(target_arch = "wasm32"))]
    fn holds_selection(&self) -> bool { false }
    #[cfg(not(target_arch = "wasm32"))]
    fn set_ownership_wake(&mut self, _wake: Arc<dyn Fn() + Send + Sync>) {}
    #[cfg(not(target_arch = "wasm32"))]
    fn is_alive(&self) -> bool { true }
}
/// How often the worker checks that a held secret is still on the clipboard. Where there is no
/// change count (Linux) it compares the text's fingerprint, so it checks less often.
#[cfg(not(target_arch = "wasm32"))]
const WATCH: Duration = if cfg!(any(target_os = "macos", target_os = "ios", target_os = "windows", target_os = "android")) {
    Duration::from_millis(250)
} else {
    Duration::from_secs(1)
};

/// The pill copy Rune wrote last, while the clipboard still holds that exact write.
struct OwnPills {
    revision: Option<u64>,
    text_print: u64,
    pills: Vec<(std::ops::Range<usize>, String)>,
}

/// The outside moments of a write, in the order it reaches them: encoding an image, starting a
/// secret's delay, then hashing a secret's text. Tests slow each one down.
trait WriteSteps {
    fn now(&self) -> Instant;
    fn encoding(&self) {}
    fn hashing(&self) {}
}
struct RealTime;
impl WriteSteps for RealTime {
    fn now(&self) -> Instant { rune_core::time::now() }
}

/// The clipboard owner's bookkeeping, shared by the OS worker and the memory clipboard.
#[derive(Default)]
struct Core {
    keys: RandomState,
    seq: Seq,
    hold: Hold,
    alarm: Option<Alarm>,
    own_pills: Option<OwnPills>,
    last_own_revision: Option<u64>,
    active_lost: Option<(Option<u64>, LostNotice)>,
}
impl Core {
    #[cfg(not(target_arch = "wasm32"))]
    fn is_idle(&self) -> bool { self.hold.is_free() && self.active_lost.is_none() }

    #[cfg(not(target_arch = "wasm32"))]
    fn next_check(&self) -> Option<Instant> {
        let watch = rune_core::time::now() + WATCH;
        let hold = self.hold.next_check(watch);
        let lost = self.active_lost.as_ref().and_then(|(rev, _)| rev.map(|_| watch));
        match (hold, lost) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn fire_active_lost(&mut self) {
        if let Some((_, notice)) = self.active_lost.take() { notice.fire(); }
    }

    fn handle<B: Backend>(&mut self, cb: &mut B, request: Request) {
        match request {
            Request::Write(copy, notify) => self.write(cb, copy, notify, &RealTime),
            #[cfg(not(target_arch = "wasm32"))]
            Request::WriteDirect { mut offer, reply } => {
                let notice = (!cb.handles_own_lost_notice()).then(|| offer.take_lost_notice()).flatten();
                self.fire_active_lost();
                match cb.write_offer(&offer, false) {
                    Ok(()) => {
                        self.apply(cb, HoldEvent::Lost);
                        let rev = cb.revision();
                        self.last_own_revision = rev;
                        self.own_pills = None;
                        if let Some(n) = notice { self.active_lost = Some((rev, n)); }
                        reply.send(Ok(())).ok();
                    }
                    Err(e) => {
                        if let Some(n) = notice { n.fire(); }
                        offer.fire_lost();
                        reply.send(Err(CopyError::Failed(e))).ok();
                    }
                }
            }
            Request::Clear(which) => self.clear(cb, which.as_ref()),
            #[cfg(not(target_arch = "wasm32"))]
            Request::Read { purpose, reply, wake } => {
                if let Some(answer) = self.answer(cb, purpose) && reply.send(answer).is_ok() { wake(); }
            }
            #[cfg(not(target_arch = "wasm32"))]
            Request::Formats { id, reply, wake } => {
                if reply.send(Reply::Formats { id, formats: cb.available_formats() }).is_ok() { wake(); }
            }
            #[cfg(not(target_arch = "wasm32"))]
            Request::FormatsDirect { reply } => { reply.send(cb.available_formats()).ok(); }
            #[cfg(not(target_arch = "wasm32"))]
            Request::ReadFormat { id, mime, reply, wake } => {
                if reply.send(Reply::FormatData { id, data: cb.read_format(&mime) }).is_ok() { wake(); }
            }
            #[cfg(not(target_arch = "wasm32"))]
            Request::ReadFormatDirect { mime, reply } => { reply.send(cb.read_format(&mime)).ok(); }
            #[cfg(any(target_os = "linux", test))]
            Request::ReadPrimary { id, reply, wake } => {
                if reply.send(Reply::PrimaryText { id, text: cb.primary_text() }).is_ok() { wake(); }
            }
            #[cfg(any(target_os = "linux", test))]
            Request::ReadPrimaryDirect { reply } => { reply.send(cb.primary_text()).ok(); }
            #[cfg(any(target_os = "linux", test))]
            Request::ReadPrimaryFormat { id, mime, reply, wake } => {
                if reply.send(Reply::FormatData { id, data: cb.read_primary_format(&mime) }).is_ok() { wake(); }
            }
            #[cfg(any(target_os = "linux", test))]
            Request::ReadPrimaryFormatDirect { mime, reply } => { reply.send(cb.read_primary_format(&mime)).ok(); }
            #[cfg(not(target_arch = "wasm32"))]
            Request::Shutdown => self.fire_active_lost(),
            #[cfg(not(target_arch = "wasm32"))]
            Request::Wake => {},
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
            Request::SupersedeWrite => {
                self.fire_active_lost();
                self.apply(cb, HoldEvent::Lost);
                self.own_pills = None;
            }
        }
    }

    fn answer<B: Backend>(&mut self, cb: &mut B, purpose: Purpose) -> Option<Reply> {
        let mut reply = purpose.answer(cb)?;
        if let Reply::Content { content, .. } = &mut reply && let Some(own) = &self.own_pills {
            let rev_ok = match (own.revision, cb.revision()) {
                (Some(a), Some(b)) => a == b,
                (None, None) => true,
                _ => false,
            };
            let html_ok = content.html().is_some_and(|h| {
                let frag = rune_edit::TextEdit::from_html(h);
                frag.pills().count() == own.pills.len()
                    && frag.pills().zip(&own.pills).all(|((r1, id1), (r2, id2))| r1 == *r2 && id1 == id2)
            });
            if rev_ok && self.keys.hash_one(content.text()) == own.text_print && html_ok {
                content.mark_own_pills();
            }
        }
        Some(reply)
    }

    fn write<B: Backend>(&mut self, cb: &mut B, mut copy: ClipboardWrite, notify: Option<Notify>, steps: &dyn WriteSteps) {
        let copy_reply = copy.copy_reply.take();
        if copy.stamp.as_ref().is_some_and(|s| s.superseded(cb.revision(), self.last_own_revision)) {
            copy.fire_lost();
            if let Some(r) = copy_reply { r.send(Err(CopyImageError::Superseded)); }
            return;
        }
        let rev_before_encode = cb.revision();
        let had_image = copy.image.is_some();
        if had_image {
            steps.encoding();
            if let Err(err) = copy.encode_image() {
                if let Some(r) = copy_reply { r.send(Err(err)); }
                return;
            }
            let changed_during_encode = rev_before_encode.is_some_and(|before| cb.revision().is_some_and(|now| now != before));
            if changed_during_encode || copy.stamp.as_ref().is_some_and(|s| s.superseded(cb.revision(), self.last_own_revision)) {
                if let Some(r) = copy_reply { r.send(Err(CopyImageError::Superseded)); }
                return;
            }
        }
        let slot = copy.slot().cloned();
        let notify = notify.filter(|_| slot.is_some());
        if slot.as_ref().is_some_and(|s| s.cancelled()) {
            if let Some(r) = copy_reply { r.send(Err(CopyImageError::Superseded)); }
            return; // `Unwritten` settles it as cleared.
        }
        let managed_lost = (!cb.handles_own_lost_notice())
            .then(|| copy.offer.as_mut().and_then(ClipboardOffer::take_lost_notice))
            .flatten();
        let write_res = match copy.clipboard_offer() {
            Some(offer) => cb.write_offer(offer, copy.is_secret()),
            None => cb.write(&copy),
        };
        if let Err(error) = write_res {
            if let Some(n) = managed_lost { n.fire(); }
            copy.fire_lost();
            if let Some(r) = copy_reply { r.send(Err(CopyImageError::Failed(error.clone()))); }
            if let Some(s) = &slot { s.set(SecretState::Failed(error)); }
            if let Some(n) = &notify { n.send(); }
            return;
        }
        self.fire_active_lost();
        if let Some(r) = copy_reply { r.send(Ok(())); }
        self.apply(cb, HoldEvent::Lost);
        let rev = cb.revision();
        self.last_own_revision = rev;
        if let Some(n) = managed_lost { self.active_lost = Some((rev, n)); }
        self.own_pills = copy
            .clear_after
            .is_none()
            .then(|| copy.content.html())
            .flatten()
            .filter(|h| h.contains("<span data-pill="))
            .map(|h| {
                let frag = rune_edit::TextEdit::from_html(h);
                OwnPills {
                    revision: rev,
                    text_print: self.keys.hash_one(copy.content.text()),
                    pills: frag.pills().map(|(r, id)| (r, id.to_owned())).collect(),
                }
            })
            .filter(|o| !o.pills.is_empty());
        if let (Some(delay), Some(slot)) = (copy.clear_after, slot) {
            slot.held();
            let due = steps.now().checked_add(delay);
            steps.hashing();
            let print = self.keys.hash_one(copy.content.text());
            self.apply(cb, HoldEvent::Written { slot: slot.clone(), notify, due, revision: rev, print });
            if slot.cancelled() { self.clear(cb, Some(&slot)); }
        }
    }

    /// Steps the hold and carries its effects out, in order.
    fn apply<B: Backend>(&mut self, cb: &mut B, event: HoldEvent) {
        let mut answer = None;
        for effect in step_hold(&mut self.seq, &mut self.hold, event) {
            match effect {
                HoldEffect::Wipe => {
                    let ok = cb.clear().is_ok();
                    if ok { self.last_own_revision = cb.revision(); }
                    self.own_pills = None;
                    answer = Some(HoldEvent::Swept { ok });
                }
                HoldEffect::Release(slot, report) => slot.released(report),
                HoldEffect::Notify(notify) => notify.send(),
                HoldEffect::Arm(alarm) => self.alarm = alarm,
            }
        }
        if let Some(answer) = answer { self.apply(cb, answer); }
    }

    fn unchanged<B: Backend>(&self, cb: &mut B) -> bool {
        let Hold::Holding { revision, print, .. } = &self.hold else { return false };
        if cb.revision_only_unchanged() { return revision.is_some() && *revision == cb.revision(); }
        *revision == cb.revision() && cb.text().is_some_and(|t| self.keys.hash_one(t.as_str()) == *print)
    }

    fn clear<B: Backend>(&mut self, cb: &mut B, which: Option<&Arc<Slot>>) {
        if !self.hold.answers(which) { return; }
        if which.is_some_and(|s| s.failed()) { return self.recover(cb); }
        let ours = self.unchanged(cb);
        self.apply(cb, HoldEvent::Clear { ours });
    }

    /// Clears what a failed replay left held. Anything short of a confirmed wipe keeps the hold,
    /// so its delay still clears the secret.
    fn recover<B: Backend>(&mut self, cb: &mut B) {
        if !self.unchanged(cb) || cb.clear().is_err() || self.unchanged(cb) { return; }
        self.own_pills = None;
        self.apply(cb, HoldEvent::Wiped);
    }

    /// Expire the held secret, or let it go if the clipboard changed under it.
    fn tick<B: Backend>(&mut self, cb: &mut B) { self.tick_at(cb, rune_core::time::now()); }

    fn tick_at<B: Backend>(&mut self, cb: &mut B, now: Instant) {
        if let Some((Some(rev), _)) = &self.active_lost
            && cb.revision() != Some(*rev)
        {
            self.fire_active_lost();
        }
        if let Some(own) = &self.own_pills
            && let Some(rev) = own.revision
            && cb.revision() != Some(rev)
        {
            self.own_pills = None;
        }
        if let Some(alarm) = self.alarm.filter(|a| now >= a.due) {
            self.alarm = None;
            if self.hold.armed(alarm.attempt) {
                let ours = self.unchanged(cb);
                return self.apply(cb, HoldEvent::Due { attempt: alarm.attempt, ours });
            }
        }
        let Hold::Holding { revision, .. } = &self.hold else { return };
        let changed = match *revision {
            Some(revision) => cb.revision() != Some(revision),
            None => !self.unchanged(cb),
        };
        if changed { self.apply(cb, HoldEvent::Lost); }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod keep_alive_tests;

#[cfg(test)]
mod offer_tests;
#[cfg(test)]
mod tests;
