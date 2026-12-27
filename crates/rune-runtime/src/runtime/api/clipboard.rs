//! Clipboard write, interactive paste, and general clipboard read request forwarders on
//! [`Runtime`].

use super::*;

#[allow(dead_code)]
impl<S: 'static> Runtime<S> {
    /// Takes and clears the pending clipboard write requested by a focused field or handler
    /// (`Tx::copy`, `Tx::copy_then`, `Tx::copy_rich`, `Tx::copy_formats`, `Tx::copy_image`, or
    /// `Tx::copy_secret`), leaving `copy_request` empty.
    ///
    /// Custom and headless hosts without a built-in clipboard backend should drain this request
    /// after each [`Self::frame`] or [`Self::update`]. When
    /// [`ClipboardWrite::id`](crate::ClipboardWrite::id) returns `Some(id)`, settle its callback
    /// with [`Self::complete_copy`] once the host finishes or rejects the write; native
    /// desktop/web hosts and [`Self::use_clipboard`] drain and settle writes automatically.
    ///
    /// ```
    /// use rune::{Env, Runtime, el};
    ///
    /// let mut rt = Runtime::new((), |_, _| el(), (40.0, 40.0), Env::default());
    /// rt.update(|_, tx| tx.copy("hello"));
    /// assert_eq!(rt.take_copy_request().as_deref(), Some("hello"));
    /// assert!(rt.take_copy_request().is_none());
    /// ```
    #[inline(always)]
    pub fn take_copy_request(&mut self) -> Option<crate::ClipboardWrite> {
        self.core_mut().take_copy_request()
    }

    /// Sets whether `Shift+Insert` triggers Rune's built-in paste request (and its async paste
    /// ordering barrier) off macOS. Defaults to `true`.
    ///
    /// Terminal/TUI hosts that handle `Shift+Insert` themselves can pass `false` so the key
    /// passes through without queueing a paste request, leaving [`KeyEvent::edit_command`]
    /// unchanged.
    #[inline]
    pub fn set_shift_insert_pastes(&mut self, on: bool) {
        self.core_mut().kbd.shift_insert_pastes = on;
    }

    /// Returns whether `Shift+Insert` triggers Rune's built-in paste request off macOS.
    #[inline]
    pub fn shift_insert_pastes(&self) -> bool {
        self.core().kbd.shift_insert_pastes
    }

    /// Resolves a callback-bearing [`ClipboardWrite`](crate::ClipboardWrite) drained from
    /// [`Self::take_copy_request`], queueing its [`Tx::copy_then`](crate::Tx::copy_then),
    /// [`Tx::copy_rich_then`](crate::Tx::copy_rich_then),
    /// [`Tx::copy_formats_then`](crate::Tx::copy_formats_then), or
    /// [`Tx::copy_image_then`](crate::Tx::copy_image_then) callback (and their `*_erased`
    /// variants) for the next [`Self::frame`].
    ///
    /// Pass `Ok(())` when the host clipboard accepted the write, or `Err(CopyError)` (for example
    /// [`CopyError::Failed`](crate::CopyError::Failed) when OSC 52 or the host backend is
    /// unavailable, or [`CopyError::Superseded`](crate::CopyError::Superseded) when a newer write
    /// replaced it). Unknown, already-settled, superseded, or not-yet-taken `id`s are safely
    /// ignored and return `false`. Returns `true` when a pending callback was queued for the next
    /// [`Self::frame`].
    ///
    /// ```
    /// use rune::{CopyError, Env, Runtime, el};
    ///
    /// let mut rt = Runtime::new(
    ///     Vec::<Result<(), CopyError>>::new(),
    ///     |_: &Vec<Result<(), CopyError>>, _| el(),
    ///     (40.0, 40.0),
    ///     Env::default(),
    /// );
    /// rt.frame(0.0);
    /// rt.update(|_, tx| {
    ///     tx.copy_then("hello", |s: &mut Vec<Result<(), CopyError>>, res, _| s.push(res));
    /// });
    /// let write = rt.take_copy_request().unwrap();
    /// assert_eq!(write.content().text(), "hello");
    /// assert!(rt.complete_copy(write.id().unwrap(), Ok(())));
    /// assert!(!rt.complete_copy(write.id().unwrap(), Ok(())));
    /// rt.frame(0.0);
    /// assert_eq!(rt.state, vec![Ok(())]);
    /// ```
    #[inline(always)]
    pub fn complete_copy(&mut self, id: u64, result: Result<(), crate::CopyError>) -> bool {
        self.core_mut().complete_copy(id, result)
    }

    /// Takes and clears outbound interactive clipboard paste requests queued by `Cmd/Ctrl+V`,
    /// `Shift+Insert` (off macOS), platform edit-menu paste, or
    /// [`Tx::request_paste`](crate::Tx::request_paste), in FIFO order.
    ///
    /// Custom and headless hosts without a built-in clipboard backend should drain these requests
    /// after each [`Self::frame`] or [`Self::update`] and answer each one with
    /// [`Self::complete_paste`]; native desktop/web hosts and [`Self::use_clipboard`] drain them
    /// automatically.
    ///
    /// ```
    /// use rune::{ClipboardContent, Env, Runtime, el};
    ///
    /// let mut rt = Runtime::new(
    ///     String::new(),
    ///     |_: &String, _| el().on_paste(|s: &mut String, text, _| *s = text.to_owned()),
    ///     (40.0, 40.0),
    ///     Env::default(),
    /// );
    /// rt.frame(0.0);
    /// rt.update(|_, tx| tx.request_paste());
    /// let reqs = rt.take_paste_requests();
    /// assert_eq!(reqs.len(), 1);
    /// assert!(rt.take_paste_requests().is_empty());
    /// assert!(rt.complete_paste(reqs[0].id, Some(ClipboardContent::new("hello"))));
    /// rt.frame(0.0);
    /// assert_eq!(rt.state, "hello");
    /// ```
    #[inline(always)]
    pub fn take_paste_requests(&mut self) -> Vec<PasteRequest> {
        self.core_mut().take_paste_requests()
    }

    /// Resolves an outbound [`PasteRequest`] drained from [`Self::take_paste_requests`],
    /// delivering `content` (when `Some`) and flushing any buffered keyboard or IME input in FIFO
    /// order ahead of later queued actions.
    ///
    /// Passing `None` cancels the wait immediately (for example when the clipboard is empty or
    /// access is denied) and releases the keystroke ordering barrier without waiting for the
    /// timeout. Any HTML in `content` is sanitised as external clipboard data, matching
    /// [`Self::paste_content`]. Unknown, cancelled, evicted, or duplicate `id`s are safely
    /// ignored. Returns `true` when any paste or buffered input was queued for the next
    /// [`Self::frame`]. Use [`Self::try_complete_paste`] to distinguish an unmatched `id` from a
    /// matched empty reply or a reply waiting behind an earlier pending paste.
    #[inline(always)]
    pub fn complete_paste(&mut self, id: u64, content: Option<crate::ClipboardContent>) -> bool {
        self.core_mut().complete_paste(id, content)
    }

    /// Like [`Self::complete_paste`], returning a [`PasteCompletion`] that distinguishes an
    /// unknown, duplicate, cancelled, or evicted `id` ([`PasteCompletion::Unmatched`]) from a
    /// matched reply that queued no frame work ([`PasteCompletion::ResolvedIdle`]), a reply held
    /// behind an earlier unresolved paste ([`PasteCompletion::BufferedBehindBarrier`]), and a
    /// reply that queued paste or buffered input for the next [`Self::frame`]
    /// ([`PasteCompletion::Queued`]).
    #[inline(always)]
    pub fn try_complete_paste(
        &mut self,
        id: u64,
        content: Option<crate::ClipboardContent>,
    ) -> PasteCompletion {
        self.core_mut().try_complete_paste(id, content)
    }

    /// Whether any interactive paste request is still waiting for a clipboard reply behind the
    /// keystroke ordering barrier.
    ///
    /// While `true`, [`Self::wake_deadline`] and [`Self::next_wake`] include the pending paste's
    /// logical-clock timeout so custom hosts wake to release buffered keystrokes if a reply never
    /// arrives.
    #[inline(always)]
    pub fn has_pending_paste(&self) -> bool {
        self.core().has_pending_paste()
    }

    /// Takes and clears outbound general clipboard and Linux primary-selection read requests
    /// queued by [`Tx::read_clipboard`](crate::Tx::read_clipboard),
    /// [`Tx::clipboard_formats`](crate::Tx::clipboard_formats),
    /// [`Tx::read_clipboard_format`](crate::Tx::read_clipboard_format),
    /// [`Tx::read_primary_selection`](crate::Tx::read_primary_selection),
    /// [`Tx::read_primary_selection_format`](crate::Tx::read_primary_selection_format), and their
    /// `*_erased` variants, in FIFO order.
    ///
    /// Custom and headless hosts without a built-in clipboard backend should drain these requests
    /// after each [`Self::frame`] or [`Self::update`] and settle each `id` with the matching
    /// `complete_*` method (or [`Self::complete_clipboard_read_empty`] when unavailable or
    /// denied); native desktop/web hosts and [`Self::use_clipboard`] drain and settle them
    /// automatically.
    ///
    /// ```
    /// use rune::{ClipboardContent, ClipboardReadKind, Env, Runtime, el};
    ///
    /// let mut rt = Runtime::new(
    ///     String::new(),
    ///     |_: &String, _| el(),
    ///     (40.0, 40.0),
    ///     Env::default(),
    /// );
    /// rt.frame(0.0);
    /// rt.update(|_, tx| {
    ///     tx.read_clipboard(|s: &mut String, content, _| *s = content.text().to_owned());
    /// });
    /// let reqs = rt.take_clipboard_read_requests();
    /// assert_eq!(reqs.len(), 1);
    /// assert_eq!(reqs[0].kind, ClipboardReadKind::Content);
    /// assert!(rt.take_clipboard_read_requests().is_empty());
    /// assert!(rt.complete_clipboard_read(reqs[0].id, ClipboardContent::new("hello")));
    /// rt.frame(0.0);
    /// assert_eq!(rt.state, "hello");
    /// ```
    #[inline(always)]
    pub fn take_clipboard_read_requests(&mut self) -> Vec<crate::ClipboardReadRequest> {
        self.core_mut().take_clipboard_read_requests()
    }

    /// Resolves a drained
    /// [`ClipboardReadKind::Content`](crate::ClipboardReadKind::Content) request from
    /// [`Self::take_clipboard_read_requests`], queueing its
    /// [`Tx::read_clipboard`](crate::Tx::read_clipboard) or
    /// [`Tx::read_clipboard_erased`](crate::Tx::read_clipboard_erased) callback for the next
    /// [`Self::frame`].
    ///
    /// Any HTML in `content` is sanitised as untrusted external clipboard data via
    /// [`ClipboardContent::untrusted`](crate::ClipboardContent::untrusted). Unknown, wrong-kind,
    /// untaken, or duplicate `id`s are safely ignored and return `false`. Returns `true` when a
    /// pending callback was queued for the next [`Self::frame`].
    #[inline(always)]
    pub fn complete_clipboard_read(&mut self, id: u64, content: crate::ClipboardContent) -> bool {
        self.core_mut().complete_clipboard_read(id, content)
    }

    /// Resolves a drained
    /// [`ClipboardReadKind::Formats`](crate::ClipboardReadKind::Formats) request from
    /// [`Self::take_clipboard_read_requests`], queueing its
    /// [`Tx::clipboard_formats`](crate::Tx::clipboard_formats) or
    /// [`Tx::clipboard_formats_erased`](crate::Tx::clipboard_formats_erased) callback for the
    /// next [`Self::frame`].
    ///
    /// Unknown, wrong-kind, untaken, or duplicate `id`s are safely ignored and return `false`.
    /// Returns `true` when a pending callback was queued for the next [`Self::frame`].
    #[inline(always)]
    pub fn complete_clipboard_formats(&mut self, id: u64, formats: Vec<String>) -> bool {
        self.core_mut().complete_clipboard_formats(id, formats)
    }

    /// Resolves a drained
    /// [`ClipboardReadKind::Format`](crate::ClipboardReadKind::Format) or
    /// [`ClipboardReadKind::PrimarySelectionFormat`](crate::ClipboardReadKind::PrimarySelectionFormat)
    /// request from [`Self::take_clipboard_read_requests`], queueing its
    /// [`Tx::read_clipboard_format`](crate::Tx::read_clipboard_format) or
    /// [`Tx::read_primary_selection_format`](crate::Tx::read_primary_selection_format) callback
    /// (and their `*_erased` variants) for the next [`Self::frame`].
    ///
    /// Pass `None` when the requested MIME type is unavailable or denied. Unknown, wrong-kind,
    /// untaken, or duplicate `id`s are safely ignored and return `false`. Returns `true` when a
    /// pending callback was queued for the next [`Self::frame`].
    #[inline(always)]
    pub fn complete_clipboard_format_read(&mut self, id: u64, data: Option<Vec<u8>>) -> bool {
        self.core_mut().complete_clipboard_format_read(id, data)
    }

    /// Resolves a drained [`ClipboardReadKind::Format`](crate::ClipboardReadKind::Format) or
    /// [`ClipboardReadKind::PrimarySelectionFormat`](crate::ClipboardReadKind::PrimarySelectionFormat)
    /// request with a typed [`ClipboardReadError`](crate::ClipboardReadError) result (for
    /// [`Tx::read_clipboard_format_with`](crate::Tx::read_clipboard_format_with) and
    /// [`Tx::read_primary_selection_format_with`](crate::Tx::read_primary_selection_format_with)).
    pub fn complete_clipboard_format_result(
        &mut self,
        id: u64,
        result: Result<Vec<u8>, crate::ClipboardReadError>,
    ) -> bool {
        self.core_mut().format_read_result_typed(id, result)
    }

    /// Resolves a drained
    /// [`ClipboardReadKind::PrimarySelection`](crate::ClipboardReadKind::PrimarySelection)
    /// request from [`Self::take_clipboard_read_requests`], queueing its
    /// [`Tx::read_primary_selection`](crate::Tx::read_primary_selection) or
    /// [`Tx::read_primary_selection_erased`](crate::Tx::read_primary_selection_erased) callback
    /// for the next [`Self::frame`].
    ///
    /// Pass `None` when the primary selection is empty or unsupported on the host platform.
    /// Unknown, wrong-kind, untaken, or duplicate `id`s are safely ignored and return `false`.
    /// Returns `true` when a pending callback was queued for the next [`Self::frame`].
    #[inline(always)]
    pub fn complete_primary_selection_read(&mut self, id: u64, text: Option<String>) -> bool {
        self.core_mut().complete_primary_selection_read(id, text)
    }

    /// Resolves a drained [`ClipboardReadKind::Find`](crate::ClipboardReadKind::Find) request
    /// from [`Self::take_clipboard_read_requests`], queueing its
    /// [`Tx::read_find`](crate::Tx::read_find) or
    /// [`Tx::read_find_erased`](crate::Tx::read_find_erased) callback for the next [`Self::frame`].
    ///
    /// Pass `None` when the Find pasteboard is empty or unsupported on the host platform.
    #[inline(always)]
    pub fn complete_find_read(&mut self, id: u64, text: Option<String>) -> bool {
        self.core_mut().complete_primary_selection_read(id, text)
    }

    /// Resolves any drained [`ClipboardReadRequest`](crate::ClipboardReadRequest) by `id` with
    /// its empty/unavailable value (`ClipboardContent::default()` for `Content`, `Vec::new()` for
    /// `Formats`, and `None` for `Format`, `PrimarySelection`, and `PrimarySelectionFormat`).
    ///
    /// Useful for custom hosts whose clipboard backend cannot serve a read kind (for example
    /// primary selection on non-Linux hosts or a denied permission prompt). Unknown, untaken, or
    /// already-settled `id`s are safely ignored and return `false`. Returns `true` when a pending
    /// callback was queued for the next [`Self::frame`].
    #[inline(always)]
    pub fn complete_clipboard_read_empty(&mut self, id: u64) -> bool {
        self.core_mut().complete_clipboard_read_empty(id)
    }
}

/// Lazy in-memory clipboard flushing, registered directly by [`RuntimeCore::use_clipboard`] so a
/// [`rune_transfer::clipboard::MemoryClipboard`] created via `rune_transfer::clipboard::memory()`
/// still flushes without pulling in native OS clipboard hooks or pinning `MemoryClipboard` on
/// builds that never call `use_clipboard`.
#[doc(hidden)]
pub mod memory {
    use std::sync::{Arc, OnceLock, mpsc};

    use rune_el::clipboard::requests::ClipboardReadKind;
    use rune_transfer::clipboard::{CopyReply, MemoryClipboard, Purpose, Reply, Request, Route};

    use crate::runtime::{PasteRequest, RuntimeCore};

    static FLUSH_HOOK: OnceLock<fn(&mut RuntimeCore)> = OnceLock::new();

    #[inline]
    pub fn register() {
        if FLUSH_HOOK.get().is_none() {
            register_cold();
        }
    }

    #[cold]
    #[inline(never)]
    fn register_cold() {
        FLUSH_HOOK.set(flush_impl).ok();
    }

    #[inline(always)]
    pub fn is_registered() -> bool {
        FLUSH_HOOK.get().is_some()
    }

    #[inline]
    pub fn flush(rt: &mut RuntimeCore) {
        if let Some(flush) = FLUSH_HOOK.get() {
            flush(rt);
        }
    }

    pub fn paste_purpose(rt: &RuntimeCore, target: Option<String>) -> Purpose {
        let forms = rt.paste_forms(target.as_deref());
        Purpose::Paste(target, forms)
    }

    pub fn paste_queued_purpose(rt: &RuntimeCore, req: PasteRequest) -> Purpose {
        let forms = rt.paste_forms(req.target.as_deref());
        Purpose::PasteQueued { id: req.id, forms }
    }

    pub fn deliver(rt: &mut RuntimeCore, reply: Reply) -> bool {
        match reply {
            Reply::Content {
                purpose: Purpose::Paste(target, _),
                content,
            } => {
                rt.paste_result(target, content);
                true
            }
            Reply::Content {
                purpose: Purpose::PasteQueued { id, .. },
                content,
            } => rt.paste_result_queued(id, Some(content)),
            Reply::PasteEmpty { id } => rt.paste_result_queued(id, None),
            Reply::Content {
                purpose: Purpose::Read(id),
                content,
            } => rt.read_result(id, content),
            Reply::PrimaryText { id, text } => rt.primary_read_result(id, text),
            Reply::CopyImage { id, result } => rt.copy_image_result(id, result),
            Reply::Formats { id, formats } => rt.formats_result(id, formats),
            Reply::FormatData { id, data } => rt.format_read_result(id, data),
            Reply::FormatResult { id, result } => rt.format_read_result_typed(id, result),
        }
    }

    pub fn flush_impl(rt: &mut RuntimeCore) {
        let Some(m) = rt.memory_clipboard().cloned() else {
            return;
        };
        flush_to(rt, &m);
    }

    pub fn flush_to(rt: &mut RuntimeCore, m: &MemoryClipboard) {
        let pending = rt.take_clipboard_requests();
        if pending.clear_secret {
            m.handle(Request::Clear(None));
        }
        pending.clear_offer.for_each(|token| m.handle(Request::ClearOffer(token)));
        #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
        if let Some(offer) = rt.edit.primary.pending_offer.take() {
            m.set_primary_offer(offer);
        }
        if let Some(text) = pending.find_copy {
            m.set_find_text(&text);
        }
        if let Some(mut copy) = rt.copy_request.take() {
            copy.bind(Route::Memory(m.clone()));
            let copy_rx = copy.copy_image_id().map(|id| {
                let (tx, rx) = mpsc::channel();
                copy.attach_copy_reply(CopyReply {
                    id,
                    sender: tx,
                    wake: Arc::new(|| {}),
                });
                rx
            });
            m.handle(Request::Write(copy, None));
            if let Some(rx) = copy_rx {
                for reply in rx.try_iter() {
                    let _ = deliver(rt, reply);
                }
            }
        }
        for paste in pending.pastes {
            if let Some(reply) = m.answer(paste_queued_purpose(rt, paste)) {
                let _ = deliver(rt, reply);
            }
        }
        for req in pending.reads {
            match req.kind {
                ClipboardReadKind::Content => {
                    if let Some(reply) = m.answer(Purpose::Read(req.id)) {
                        let _ = deliver(rt, reply);
                    }
                }
                ClipboardReadKind::Formats => {
                    let _ = deliver(
                        rt,
                        Reply::Formats {
                            id: req.id,
                            formats: m.available_formats(),
                        },
                    );
                }
                ClipboardReadKind::Format { mime } => {
                    let reply = match req.options.as_ref() {
                        Some(opts) => Reply::FormatResult { id: req.id, result: m.read_format_with(&mime, opts) },
                        None => Reply::FormatData { id: req.id, data: m.read_format(&mime) },
                    };
                    let _ = deliver(rt, reply);
                }
                ClipboardReadKind::PrimarySelection => {
                    let _ = deliver(
                        rt,
                        Reply::PrimaryText {
                            id: req.id,
                            text: m.primary_text(),
                        },
                    );
                }
                ClipboardReadKind::PrimarySelectionFormat { mime } => {
                    let reply = match req.options.as_ref() {
                        Some(opts) => Reply::FormatResult { id: req.id, result: m.read_primary_format_with(&mime, opts) },
                        None => Reply::FormatData { id: req.id, data: m.read_primary_format(&mime) },
                    };
                    let _ = deliver(rt, reply);
                }
                ClipboardReadKind::Find => {
                    let _ = deliver(
                        rt,
                        Reply::PrimaryText {
                            id: req.id,
                            text: m.find_text(),
                        },
                    );
                }
                _ => {}
            }
        }
    }
}

impl crate::runtime::RuntimeCore {
    pub(crate) fn latch_clipboard_reads(
        &mut self,
        app: &mut dyn crate::runtime::AppDriver,
        tx: &mut crate::Tx,
    ) {
        #[cfg(not(any(target_os = "linux", any(test, feature = "test-helpers"))))]
        let _ = app;
        let clipboard_reads = tx.take_cold(|cold| &mut cold.clipboard_reads);
        if clipboard_reads.is_empty() {
            return;
        }
        #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
        let mut own_primary: Option<Option<Option<String>>> = None;
        #[cfg(not(any(target_os = "linux", any(test, feature = "test-helpers"))))]
        let own_primary: Option<Option<String>> = None;
        for pending in clipboard_reads {
            match pending {
                crate::el::PendingClipboardRead::Content(read) => {
                    if let Some(read) = read.take() {
                        self.edit.next_clipboard_read += 1;
                        let id = self.edit.next_clipboard_read;
                        self.edit.clipboard_reads.push((id, false, read));
                        self.edit.clipboard_read_requests.push(crate::ClipboardReadRequest::from_parts(id, crate::ClipboardReadKind::Content));
                    }
                }
                crate::el::PendingClipboardRead::Formats(read) => {
                    if let Some(read) = read.take() {
                        self.edit.next_clipboard_read += 1;
                        let id = self.edit.next_clipboard_read;
                        self.edit.clipboard_formats_reads.push((id, false, read));
                        self.edit.clipboard_read_requests.push(crate::ClipboardReadRequest::from_parts(id, crate::ClipboardReadKind::Formats));
                    }
                }
                crate::el::PendingClipboardRead::Format { mime, options, cb } => {
                    if let Some(read) = cb.take() {
                        self.edit.next_clipboard_read += 1;
                        let id = self.edit.next_clipboard_read;
                        self.edit.clipboard_format_reads.push((id, false, read));
                        self.edit.clipboard_read_requests.push(crate::ClipboardReadRequest::from_parts_with(id, crate::ClipboardReadKind::Format { mime }, options));
                    }
                }
                crate::el::PendingClipboardRead::PrimarySelection(read) => {
                    if let Some(read) = read.take() {
                        self.edit.next_clipboard_read += 1;
                        let id = self.edit.next_clipboard_read;
                        self.edit.primary_reads.push((id, false, read));
                        #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
                        let own = own_primary.get_or_insert_with(|| {
                            self.owns_in_process_primary().then(|| self.owned_primary_text(app))
                        });
                        #[cfg(not(any(target_os = "linux", any(test, feature = "test-helpers"))))]
                        let own = &own_primary;
                        if let Some(text) = own {
                            let _ = self.primary_read_result(id, text.clone());
                        } else {
                            self.edit.clipboard_read_requests.push(crate::ClipboardReadRequest::from_parts(id, crate::ClipboardReadKind::PrimarySelection));
                        }
                    }
                }
                crate::el::PendingClipboardRead::PrimarySelectionFormat { mime, options, cb } => {
                    if let Some(read) = cb.take() {
                        self.edit.next_clipboard_read += 1;
                        let id = self.edit.next_clipboard_read;
                        self.edit.clipboard_format_reads.push((id, false, read));
                        #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
                        let own = own_primary.get_or_insert_with(|| {
                            self.owns_in_process_primary().then(|| self.owned_primary_text(app))
                        });
                        #[cfg(not(any(target_os = "linux", any(test, feature = "test-helpers"))))]
                        let own = &own_primary;
                        if let Some(text) = own {
                            let bytes = (crate::clipboard::is_valid_mime(&mime)
                                && crate::clipboard::is_plain_text_mime(&mime))
                                .then(|| text.as_ref().map(|t| t.as_bytes().to_vec()))
                                .flatten();
                            let res = match options.as_ref() {
                                Some(opts) => opts.apply_to_bytes(bytes),
                                None => bytes.ok_or(crate::ClipboardReadError::Unavailable),
                            };
                            let _ = self.format_read_result_typed(id, res);
                        } else {
                            self.edit.clipboard_read_requests.push(crate::ClipboardReadRequest::from_parts_with(id, crate::ClipboardReadKind::PrimarySelectionFormat { mime }, options));
                        }
                    }
                }
                crate::el::PendingClipboardRead::Find(read) => {
                    if let Some(read) = read.take() {
                        self.edit.next_clipboard_read += 1;
                        let id = self.edit.next_clipboard_read;
                        self.edit.primary_reads.push((id, false, read));
                        self.edit.clipboard_read_requests.push(crate::ClipboardReadRequest::from_parts(id, crate::ClipboardReadKind::Find));
                    }
                }
            }
        }
    }
}
