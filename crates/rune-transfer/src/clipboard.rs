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
#[cfg(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))))]
use std::sync::atomic::AtomicBool;
#[cfg(any(test, not(target_arch = "wasm32")))]
use std::sync::atomic::Ordering;
#[cfg(any(test, not(target_arch = "wasm32")))]
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
#[cfg(any(test, not(target_arch = "wasm32")))]
use std::sync::mpsc;
#[cfg(any(test, not(target_arch = "wasm32")))]
use std::time::Duration;
use rune_core::{machine::Seq, time::Instant};
#[cfg(any(test, target_os = "macos", target_os = "windows", target_os = "ios", target_os = "android"))]
use rune_core::zeroize::Zeroizing;

mod backend;
mod process;
mod read_options;
mod request;

#[cfg(any(target_os = "android", test))]
#[doc(hidden)]
pub mod android;
#[cfg(test)]
mod android_tests;
mod content;
pub(crate) mod html;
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
pub(crate) mod windows;
#[cfg(test)]
mod windows_tests;
#[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), test))]
mod x11;
#[cfg(target_os = "macos")]
pub(crate) mod macos;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub mod native;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub mod retire;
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
pub use offer::{ClipboardOffer, ClipboardOfferToken, MAX_FORMAT_BYTES, is_valid_mime};
pub use read_options::{ClipboardReadCancel, ClipboardReadError, ClipboardReadOptions};
#[doc(hidden)]
pub use offer::{ClearOfferRequest, is_plain_text_mime};
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[doc(hidden)]
pub use offer::{MIME_PASSWORD_HINT, match_mime, normalize_offered_types};
#[cfg(not(target_arch = "wasm32"))]
pub use native::{
    clipboard_available_formats, clipboard_clear_offer_if, clipboard_read_find,
    clipboard_read_format, clipboard_read_primary, clipboard_read_primary_format,
    clipboard_write_find, clipboard_write_formats, clipboard_write_formats_with_token, keep_alive,
    set_keep_alive,
};
#[cfg(target_os = "ios")]
#[doc(hidden)]
pub use native::{IosSyncPaste, try_read_ios_paste_sync};
pub use secret::{SecretCopy, SecretState};
pub use watch::{ClipboardChange, ClipboardOwner, ClipboardSubscription, on_changed, on_changed_detail};
pub use web_file::{MAX_WEB_FILES, WebFile};
pub use write::ClipboardWrite;
use offer::LostNotice;
use secret::{Alarm, Hold, HoldEffect, HoldEvent, Slot, step_hold};
use backend::Backend;
pub use request::{CopyReply, Forms, Notify, Purpose, Reply, Request, Route};
pub use process::{
    ClipboardHandoffOutcome, DEFAULT_HANDOFF_TIMEOUT, handoff_timeout, revision, save_targets,
    set_handoff_timeout,
};
#[cfg(target_os = "windows")]
pub use process::clear_secret_now;
#[cfg(not(target_arch = "wasm32"))]
pub use process::shutdown;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
pub use process::native_worker_started;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> { rune_core::sync::lock_unpoisoned(m) }

/// Extractor returning `(byte_range, pill_id)` pairs parsed from clipboard HTML.
pub type HtmlPillExtractor = fn(&str) -> Vec<(std::ops::Range<usize>, String)>;

static HTML_PILL_EXTRACTOR: OnceLock<HtmlPillExtractor> = OnceLock::new();

/// Registers the HTML pill extractor used to recognize Rune's own copied pills on round-trip
/// paste. Called lazily by `rune` when text editing is first used so apps without editable fields
/// never root `rune_edit::TextEdit::from_html` through `rune-transfer`.
#[inline]
pub fn register_html_pill_extractor(extractor: HtmlPillExtractor) {
    HTML_PILL_EXTRACTOR.set(extractor).ok();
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
///
/// When copied before `register_html_pill_extractor` has run, `html` keeps the copied markup so
/// pill ranges can be extracted lazily once text editing mounts (or compared via sanitized HTML
/// equality when `rune-transfer` is used standalone without `rune-edit`).
struct OwnPills {
    revision: Option<u64>,
    text_print: u64,
    html: String,
    pills: Option<Vec<(std::ops::Range<usize>, String)>>,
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
    last_offer_token: Option<ClipboardOfferToken>,
    active_lost: Option<(Option<u64>, LostNotice)>,
    #[cfg(not(target_arch = "wasm32"))]
    mutation_gen: u64,
}
impl Core {
    #[cfg(not(target_arch = "wasm32"))]
    fn with_mutation_gen(mutation_gen: u64) -> Self {
        Self { mutation_gen, ..Self::default() }
    }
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
            Request::Write(copy, notify) => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    self.mutation_gen = self.mutation_gen.wrapping_add(1);
                }
                self.write(cb, copy, notify, &RealTime);
            }
            #[cfg(not(target_arch = "wasm32"))]
            Request::WriteDirect { mut offer, token, reply } => {
                self.mutation_gen = self.mutation_gen.wrapping_add(1);
                match cb.write_offer(&offer, false) {
                    Ok(()) => {
                        let notice = (!cb.handles_own_lost_notice()).then(|| offer.take_lost_notice()).flatten();
                        self.fire_active_lost();
                        self.apply(cb, HoldEvent::Lost);
                        let rev = cb.revision();
                        self.last_own_revision = rev;
                        self.last_offer_token = Some(token);
                        self.own_pills = None;
                        if let Some(n) = notice { self.active_lost = Some((rev, n)); }
                        reply.send(Ok(())).ok();
                    }
                    Err(e) => {
                        offer.fire_lost();
                        reply.send(Err(CopyError::Failed(e))).ok();
                    }
                }
            }
            Request::Clear(which) => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    self.mutation_gen = self.mutation_gen.wrapping_add(1);
                }
                self.clear(cb, which.as_ref());
            }
            Request::ClearOffer(expected) => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    self.mutation_gen = self.mutation_gen.wrapping_add(1);
                }
                self.clear_offer(cb, expected);
            }
            #[cfg(not(target_arch = "wasm32"))]
            Request::SaveTargets { timeout, reply } => {
                reply.send(cb.save_targets(timeout)).ok();
            }
            #[cfg(not(target_arch = "wasm32"))]
            Request::Read { purpose, reply, wake } => {
                if let Some(answer) = self.answer(cb, purpose) && reply.send(answer).is_ok() { wake(); }
            }
            #[cfg(not(target_arch = "wasm32"))]
            Request::ReadPrefetched { purpose, content, revision, write_gen, reply, wake } => {
                if let Some(answer) = self.answer_prefetched(cb, purpose, content, revision, write_gen)
                    && reply.send(answer).is_ok()
                {
                    wake();
                }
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
            Request::ReadFormatWith { id, mime, options, reply, wake } => {
                if reply.send(Reply::FormatResult { id, result: cb.read_format_with(&mime, &options) }).is_ok() { wake(); }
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
            Request::ReadPrimaryFormatWith { id, mime, options, reply, wake } => {
                if reply.send(Reply::FormatResult { id, result: cb.read_primary_format_with(&mime, &options) }).is_ok() { wake(); }
            }
            #[cfg(any(target_os = "linux", test))]
            Request::ReadPrimaryFormatDirect { mime, reply } => { reply.send(cb.read_primary_format(&mime)).ok(); }
            #[cfg(any(target_os = "macos", test))]
            Request::ReadFind { id, reply, wake } => {
                if reply.send(Reply::PrimaryText { id, text: cb.find_text() }).is_ok() { wake(); }
            }
            #[cfg(any(target_os = "macos", test))]
            Request::ReadFindDirect { reply } => { reply.send(cb.find_text()).ok(); }
            #[cfg(any(target_os = "macos", test))]
            Request::WriteFind { text } => cb.write_find_text(&text),
            #[cfg(not(target_arch = "wasm32"))]
            Request::Shutdown => self.fire_active_lost(),
            #[cfg(not(target_arch = "wasm32"))]
            Request::Wake => {},
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
            Request::SupersedeWrite => {
                self.mutation_gen = self.mutation_gen.wrapping_add(1);
                self.fire_active_lost();
                self.apply(cb, HoldEvent::Lost);
                self.last_offer_token = None;
                self.own_pills = None;
            }
        }
    }

    fn mark_own_pills_if_matching(&mut self, reply: &mut Reply, revision: Option<u64>) {
        if let Reply::Content { content, .. } = reply && let Some(own) = &mut self.own_pills {
            let rev_ok = match (own.revision, revision) {
                (Some(a), Some(b)) => a == b,
                (None, None) => true,
                _ => false,
            };
            let html_ok = content.html().is_some_and(|h| {
                if let Some(extract) = HTML_PILL_EXTRACTOR.get() {
                    let expected = own.pills.get_or_insert_with(|| extract(&own.html));
                    if expected.is_empty() {
                        return false;
                    }
                    let pills = extract(h);
                    pills.len() == expected.len()
                        && pills.iter().zip(expected.iter()).all(|((r1, id1), (r2, id2))| r1 == r2 && id1 == id2)
                } else {
                    !own.html.is_empty() && html::sanitize_html(&own.html) == h
                }
            });
            if rev_ok && self.keys.hash_one(content.text()) == own.text_print && html_ok {
                content.mark_own_pills();
            }
        }
    }

    fn answer<B: Backend>(&mut self, cb: &mut B, purpose: Purpose) -> Option<Reply> {
        let mut reply = purpose.answer(cb)?;
        let rev = cb.revision();
        self.mark_own_pills_if_matching(&mut reply, rev);
        Some(reply)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn answer_prefetched<B: Backend>(
        &mut self,
        cb: &mut B,
        purpose: Purpose,
        content: Option<ClipboardContent>,
        revision: Option<u64>,
        write_gen: u64,
    ) -> Option<Reply> {
        if self.mutation_gen != write_gen {
            return self.answer(cb, purpose);
        }
        let mut reply = purpose.reply(content)?;
        self.mark_own_pills_if_matching(&mut reply, revision);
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
        let write_res = match copy.clipboard_offer() {
            Some(offer) => cb.write_offer(offer, copy.is_secret()),
            None => cb.write(&copy),
        };
        if let Err(error) = write_res {
            copy.fire_lost();
            if let Some(r) = copy_reply { r.send(Err(CopyImageError::Failed(error.clone()))); }
            if let Some(s) = &slot { s.set(SecretState::Failed(error)); }
            if let Some(n) = &notify { n.send(); }
            return;
        }
        let managed_lost = (!cb.handles_own_lost_notice())
            .then(|| copy.offer.as_mut().and_then(ClipboardOffer::take_lost_notice))
            .flatten();
        self.fire_active_lost();
        if let Some(r) = copy_reply { r.send(Ok(())); }
        self.apply(cb, HoldEvent::Lost);
        let rev = cb.revision();
        self.last_own_revision = rev;
        self.last_offer_token = (copy.clear_after.is_none() && copy.offer.is_some())
            .then_some(copy.offer_token)
            .flatten();
        if let Some(n) = managed_lost { self.active_lost = Some((rev, n)); }
        self.own_pills = copy
            .clear_after
            .is_none()
            .then(|| copy.content.html())
            .flatten()
            .filter(|h| h.contains("<span data-pill="))
            .and_then(|h| {
                let text_print = self.keys.hash_one(copy.content.text());
                if let Some(extract) = HTML_PILL_EXTRACTOR.get() {
                    let pills = extract(h);
                    (!pills.is_empty()).then(|| OwnPills {
                        revision: rev,
                        text_print,
                        html: String::new(),
                        pills: Some(pills),
                    })
                } else {
                    Some(OwnPills {
                        revision: rev,
                        text_print,
                        html: h.to_owned(),
                        pills: None,
                    })
                }
            });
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
                    self.last_offer_token = None;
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

    /// Whether a `ClearOffer(expected)` request matches the last non-secret offer written here.
    #[cfg(not(target_arch = "wasm32"))]
    fn matches_offer(&self, expected: Option<ClipboardOfferToken>) -> bool {
        match (self.last_offer_token, expected) {
            (Some(_), None) => true,
            (Some(current), Some(want)) => current == want,
            (None, _) => false,
        }
    }

    /// Withdraws the last non-secret [`ClipboardOffer`] written by this process only while the
    /// clipboard still holds it (and its token matches `expected`, when given), leaving newer
    /// in-app copies, secrets, and any peer's newer selection untouched.
    fn clear_offer<B: Backend>(&mut self, cb: &mut B, expected: Option<ClipboardOfferToken>) {
        let Some(current) = self.last_offer_token else { return; };
        if expected.is_some_and(|want| want != current) { return; }
        self.last_offer_token = None;
        if cb.handles_own_lost_notice() {
            if cb.clear_if_owned().unwrap_or(false) {
                self.last_own_revision = cb.revision();
                self.own_pills = None;
            }
            return;
        }
        let Some(rev) = self.last_own_revision else { return; };
        if cb.revision() != Some(rev) {
            self.fire_active_lost();
            return;
        }
        if cb.clear().is_ok() {
            self.last_own_revision = cb.revision();
            self.own_pills = None;
            self.fire_active_lost();
        }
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
