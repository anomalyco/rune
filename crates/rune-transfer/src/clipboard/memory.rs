#![forbid(unsafe_code)]

//! In-memory synchronous clipboard ([`MemoryClipboard`]) for headless tests.

use std::sync::{Arc, Mutex};

use rune_core::zeroize::Zeroizing;

use super::watch::{Callback, ClipboardChange, ClipboardOwner, ClipboardSubscription, DetailCallback, fan_out, fan_out_detail};
use super::{Backend, ClipboardContent, ClipboardOffer, ClipboardWrite, Core, Purpose, Reply, Request, lock};

/// An in-memory clipboard for tests, shared by its clones and by every runtime given it with
/// `Runtime::use_clipboard`. It behaves like the OS clipboard, synchronously.
#[derive(Clone)]
pub struct MemoryClipboard(pub(super) Arc<Mutex<Memory>>);
pub(super) struct Memory {
    core: Core,
    board: Board,
    next_sub_id: u64,
    subscribers: Vec<(u64, Callback)>,
    detail_subscribers: Vec<(u64, DetailCallback)>,
    notifying: bool,
    pending_notify: bool,
}
impl Memory {
    /// Marks a notification pending when `board.revision` moved since `before` and subscribers
    /// exist. Returns `true` when the caller owns draining notifications (`notifying: false -> true`),
    /// preventing synchronous re-entrancy when a callback reads/ticks or writes this clipboard.
    fn arm_notify(&mut self, before: u64) -> bool {
        if self.board.revision == before || (self.subscribers.is_empty() && self.detail_subscribers.is_empty()) {
            return false;
        }
        self.pending_notify = true;
        if self.notifying {
            return false;
        }
        self.notifying = true;
        true
    }
}
struct NotifyGuard<'a> {
    mutex: &'a Mutex<Memory>,
    disarmed: bool,
}
impl Drop for NotifyGuard<'_> {
    fn drop(&mut self) {
        if !self.disarmed {
            lock(self.mutex).notifying = false;
        }
    }
}
#[derive(Default)]
pub(super) struct Board {
    pub(super) content: Option<ClipboardContent>,
    pub(super) offer: Option<ClipboardOffer>,
    pub(super) primary_offer: Option<ClipboardOffer>,
    pub(super) find_text: Option<String>,
    pub(super) revision: u64,
    pub(super) own: bool,
    pub(super) fail: Option<String>,
}

pub fn memory() -> MemoryClipboard {
    MemoryClipboard(Arc::new(Mutex::new(Memory {
        core: Core::default(),
        board: Board::default(),
        next_sub_id: 1,
        subscribers: Vec::new(),
        detail_subscribers: Vec::new(),
        notifying: false,
        pending_notify: false,
    })))
}
impl MemoryClipboard {
    /// Returns `true` when both handles point to the same underlying in-memory clipboard store.
    #[doc(hidden)]
    #[inline]
    pub fn same_store(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
    pub fn text(&self) -> Option<Zeroizing<String>> {
        self.content()
            .filter(ClipboardContent::has_plain)
            .map(|mut c| Zeroizing::new(std::mem::take(&mut c.text.0)))
    }
    /// Every form on the clipboard, as written: pastes from it are sanitised, this isn't.
    pub fn content(&self) -> Option<ClipboardContent> {
        self.ticked(|_, board| board.content.clone())
    }
    /// Current monotonic revision counter, incremented on every write, clear, or secret expiry.
    ///
    /// Starts at `0` on a fresh [`memory()`] clipboard and advances by `1` for each change.
    /// Failed writes (while [`fail_writes`](Self::fail_writes) is set) leave the revision
    /// unchanged.
    ///
    /// ```
    /// let board = rune_transfer::clipboard::memory();
    /// assert_eq!(board.revision(), 0);
    /// board.set_text("hello");
    /// assert_eq!(board.revision(), 1);
    /// ```
    pub fn revision(&self) -> u64 {
        self.ticked(|_, board| board.revision)
    }
    /// Subscribes to revision-advancing changes on this in-memory clipboard.
    ///
    /// Fires synchronously outside the internal lock after any write, clear, external
    /// [`set_text`](Self::set_text) / [`set_content`](Self::set_content) /
    /// [`set_offer`](Self::set_offer), or secret expiry that advances [`revision`](Self::revision).
    /// Failed writes and idempotent clears do not trigger callbacks. Dropping the returned
    /// [`ClipboardSubscription`] unregisters the listener immediately (even from inside the
    /// callback itself).
    #[must_use = "dropping the subscription stops watching clipboard changes"]
    pub fn on_changed(&self, f: impl Fn() + Send + Sync + 'static) -> ClipboardSubscription {
        let cb: Callback = Arc::new(f);
        let id = {
            let mut m = lock(&self.0);
            let id = m.next_sub_id;
            m.next_sub_id = m.next_sub_id.wrapping_add(1);
            m.subscribers.push((id, cb));
            id
        };
        let state = Arc::clone(&self.0);
        ClipboardSubscription::new(move || {
            lock(&state).subscribers.retain(|(entry_id, _)| *entry_id != id);
        })
    }
    /// Like [`on_changed`](Self::on_changed), delivering a [`ClipboardChange`] with ownership
    /// (`Own` for writes via Rune's backend, `Foreign` for `set_text`/`set_content`/`set_offer`,
    /// `Empty` when cleared) and offered format names.
    #[must_use = "dropping the subscription stops watching clipboard changes"]
    pub fn on_changed_detail(&self, f: impl Fn(&ClipboardChange) + Send + Sync + 'static) -> ClipboardSubscription {
        let cb: DetailCallback = Arc::new(f);
        let id = {
            let mut m = lock(&self.0);
            let id = m.next_sub_id;
            m.next_sub_id = m.next_sub_id.wrapping_add(1);
            m.detail_subscribers.push((id, cb));
            id
        };
        let state = Arc::clone(&self.0);
        ClipboardSubscription::new(move || {
            lock(&state).detail_subscribers.retain(|(entry_id, _)| *entry_id != id);
        })
    }
    /// Changes the clipboard as another app would.
    pub fn set_text(&self, text: &str) {
        self.set_content(ClipboardContent::new(text));
    }
    /// Puts several forms on the clipboard as another app would, e.g. HTML from a browser or
    /// RTF alone from a word processor.
    pub fn set_content(&self, content: ClipboardContent) {
        let should_flush = {
            let mut m = lock(&self.0);
            let before = m.board.revision;
            let Memory { core, board, .. } = &mut *m;
            board.offer = None;
            board.content = Some(content);
            board.own = false;
            board.revision += 1;
            core.tick(board);
            m.arm_notify(before)
        };
        if should_flush {
            self.flush_notifications();
        }
    }
    /// Sets a multi-format offer on the memory clipboard as another app would.
    pub fn set_offer(&self, offer: ClipboardOffer) {
        let should_flush = {
            let mut m = lock(&self.0);
            let before = m.board.revision;
            let Memory { core, board, .. } = &mut *m;
            board.content = Some(offer.to_content());
            board.offer = Some(offer);
            board.own = false;
            board.revision += 1;
            core.tick(board);
            m.arm_notify(before)
        };
        if should_flush {
            self.flush_notifications();
        }
    }
    /// Sets the Linux PRIMARY selection text on this memory clipboard as another app would.
    pub fn set_primary_text(&self, text: &str) {
        let prev = {
            let mut m = lock(&self.0);
            let next = (!text.is_empty()).then(|| ClipboardOffer::new().text(text));
            std::mem::replace(&mut m.board.primary_offer, next)
        };
        if let Some(prev) = prev { prev.fire_lost(); }
    }
    /// Sets a multi-format Linux PRIMARY selection offer on this memory clipboard as another app would.
    pub fn set_primary_offer(&self, offer: ClipboardOffer) {
        let prev = {
            let mut m = lock(&self.0);
            let next = (!offer.is_empty()).then_some(offer);
            std::mem::replace(&mut m.board.primary_offer, next)
        };
        if let Some(prev) = prev { prev.fire_lost(); }
    }
    /// Plain text currently held on this memory clipboard's Linux PRIMARY selection.
    pub fn primary_text(&self) -> Option<String> {
        self.ticked(|_, board| board.primary_text())
    }
    /// Raw bytes for `mime` on this memory clipboard's Linux PRIMARY selection.
    pub fn read_primary_format(&self, mime: &str) -> Option<Vec<u8>> {
        self.ticked(|_, board| board.read_primary_format(mime))
    }
    /// Sets the macOS Find pasteboard text on this memory clipboard as another app would.
    /// Does not advance [`revision`](Self::revision) or affect the standard clipboard.
    pub fn set_find_text(&self, text: &str) {
        let mut m = lock(&self.0);
        m.board.find_text = (!text.is_empty()).then(|| text.to_owned());
    }
    /// Plain text currently held on this memory clipboard's Find pasteboard.
    pub fn find_text(&self) -> Option<String> {
        self.ticked(|_, board| board.find_text())
    }
    /// MIME formats currently advertised on this memory clipboard.
    pub fn available_formats(&self) -> Vec<String> {
        self.ticked(|_, board| board.available_formats())
    }
    /// Raw bytes for `mime` on this memory clipboard, evaluating lazy providers if present.
    pub fn read_format(&self, mime: &str) -> Option<Vec<u8>> {
        self.ticked(|_, board| board.read_format(mime))
    }
    /// Bounded raw-bytes read for `mime` on this memory clipboard.
    pub fn read_format_with(&self, mime: &str, opts: &super::ClipboardReadOptions) -> Result<Vec<u8>, super::ClipboardReadError> {
        self.ticked(|_, board| board.read_format_with(mime, opts))
    }
    /// Bounded raw-bytes read for `mime` on this memory clipboard's Linux PRIMARY selection.
    pub fn read_primary_format_with(&self, mime: &str, opts: &super::ClipboardReadOptions) -> Result<Vec<u8>, super::ClipboardReadError> {
        self.ticked(|_, board| board.read_primary_format_with(mime, opts))
    }
    /// Makes later writes fail with `error`, or succeed again with `None`.
    pub fn fail_writes(&self, error: Option<&str>) {
        lock(&self.0).board.fail = error.map(Into::into);
    }
    pub(super) fn tick(&self) {
        self.ticked(|_, _| ());
    }
    #[doc(hidden)]
    pub fn answer(&self, purpose: Purpose) -> Option<Reply> {
        self.ticked(|core, board| core.answer(board, purpose))
    }
    #[doc(hidden)]
    pub fn handle(&self, request: Request) {
        self.ticked(|core, board| core.handle(board, request));
    }
    /// Lets a held secret expire or notice a change first, as the OS worker does per request,
    /// then notifies active subscribers outside the lock (iteratively, never re-entrantly) if the
    /// revision changed.
    fn ticked<R>(&self, f: impl FnOnce(&mut Core, &mut Board) -> R) -> R {
        let (result, should_flush) = {
            let mut m = lock(&self.0);
            let before = m.board.revision;
            let Memory { core, board, .. } = &mut *m;
            core.tick(board);
            let result = f(core, board);
            let should_flush = m.arm_notify(before);
            (result, should_flush)
        };
        if should_flush {
            self.flush_notifications();
        }
        result
    }
    /// Drains queued change notifications outside `self.0`'s mutex, one snapshot per iteration, so
    /// re-entrant reads (including secret expiry) or writes inside a callback serialize without
    /// recursion or caller-mutex deadlocks.
    fn flush_notifications(&self) {
        let mut guard = NotifyGuard { mutex: &self.0, disarmed: false };
        loop {
            let (cbs, detail_cbs, detail) = {
                let mut m = lock(&self.0);
                if !m.pending_notify {
                    m.notifying = false;
                    guard.disarmed = true;
                    return;
                }
                m.pending_notify = false;
                let cbs = m.subscribers.iter().map(|(_, cb)| Arc::clone(cb)).collect::<Vec<_>>();
                let detail_cbs = m.detail_subscribers.iter().map(|(_, cb)| Arc::clone(cb)).collect::<Vec<_>>();
                let detail = (!detail_cbs.is_empty()).then(|| {
                    if m.board.content.is_none() && m.board.offer.is_none() {
                        ClipboardChange::new(ClipboardOwner::Empty, Vec::new())
                    } else {
                        let owner = if m.board.own { ClipboardOwner::Own } else { ClipboardOwner::Foreign };
                        ClipboardChange::new(owner, m.board.available_formats())
                    }
                });
                (cbs, detail_cbs, detail)
            };
            fan_out(&cbs);
            if let Some(change) = &detail {
                fan_out_detail(&detail_cbs, change);
            }
        }
    }
}
impl std::fmt::Debug for MemoryClipboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryClipboard").finish_non_exhaustive()
    }
}
impl Backend for Board {
    fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
        if let Some(error) = &self.fail { return Err(error.clone()); }
        self.offer.clone_from(&copy.offer);
        self.content = Some(copy.content.clone());
        self.own = true;
        self.revision += 1;
        Ok(())
    }
    fn write_offer(&mut self, offer: &ClipboardOffer, _secret: bool) -> Result<(), String> {
        if let Some(error) = &self.fail { return Err(error.clone()); }
        self.content = Some(offer.to_content());
        self.offer = Some(offer.clone());
        self.own = true;
        self.revision += 1;
        Ok(())
    }
    fn text(&mut self) -> Option<Zeroizing<String>> {
        self.content.as_ref().filter(|c| c.has_plain()).map(|c| Zeroizing::new(c.text.0.clone()))
    }
    fn content(&mut self, all: bool) -> Option<ClipboardContent> {
        let mut content = self.content.clone().and_then(|c| if all { Some(c) } else { c.text_forms() })?;
        if all && content.offered_types().is_empty() {
            content = content.with_offered_types(self.available_formats());
        }
        Some(content)
    }
    fn available_formats(&mut self) -> Vec<String> {
        if let Some(offer) = &self.offer { return offer.format_names(); }
        self.content.as_ref().map(|c| ClipboardOffer::from_content(c).format_names()).unwrap_or_default()
    }
    fn read_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        if let Some(offer) = &self.offer { return offer.resolve(mime); }
        let content = self.content.as_ref()?;
        ClipboardOffer::from_content(content).resolve(mime)
    }
    fn primary_text(&mut self) -> Option<String> {
        self.primary_offer.as_ref().and_then(ClipboardOffer::resolve_text).filter(|t| !t.is_empty())
    }
    fn read_primary_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        if !super::is_valid_mime(mime) { return None; }
        self.primary_offer.as_ref().and_then(|o| o.resolve(mime))
    }
    fn find_text(&mut self) -> Option<String> {
        self.find_text.clone()
    }
    fn write_find_text(&mut self, text: &str) {
        self.find_text = (!text.is_empty()).then(|| text.to_owned());
    }
    fn revision(&self) -> Option<u64> { Some(self.revision) }
    fn clear(&mut self) -> Result<(), String> { self.content = None; self.offer = None; self.own = false; self.revision += 1; Ok(()) }
}
