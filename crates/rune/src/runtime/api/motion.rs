//! Motion, live values, timers, paint, clipboard, memo and URL request forwarders on `Runtime`.

use super::*;

#[allow(dead_code)]
impl<S: 'static> Runtime<S> {
    /// Events whose handler called [`Tx::live_only`](crate::Tx::live_only) and so didn't re-run
    /// the view, since the runtime started.
    #[inline(always)]
    pub fn live_only_events(&self) -> u64 { self.core().live_only_events() }

    /// Whether debug builds check [`Tx::live_only`](crate::Tx::live_only) handlers (on by
    /// default): a live-only event a quarter second or more after the last commit still commits,
    /// and Rune warns when the view built something else. A test counting
    /// [`FrameStats::commits`](crate::runtime::FrameStats::commits) turns it off; release builds never
    /// check.
    ///
    /// ```
    /// use rune::{Env, Runtime, el};
    ///
    /// let mut rt = Runtime::new((), |_: &(), _| el(), (200.0, 120.0), Env::new(true, 1.0));
    /// rt.check_live_only(false);
    /// rt.frame(0.0);
    /// assert_eq!(rt.live_only_warnings().len(), 0);
    /// ```
    #[inline(always)]
    pub fn check_live_only(&mut self, on: bool) { self.core_mut().check_live_only(on); }

    /// The stale-view warnings debug builds have printed for
    /// [`Tx::live_only`](crate::Tx::live_only) handlers, each naming the element and property
    /// that differed, so a test can assert there are none. Always empty in release builds.
    #[inline(always)]
    pub fn live_only_warnings(&self) -> &[String] { self.core().live_only_warnings() }

    /// Diagnostics recorded on the most recent commit for [`El::portal`](crate::El::portal)
    /// attachments whose [`OverlayTarget`](crate::OverlayTarget) was missing, empty, duplicated,
    /// cyclic, or exceeded the maximum nesting depth. Cleared automatically once resolved.
    #[inline(always)]
    pub fn portal_warnings(&self) -> &[String] { self.core().portal_warnings() }

    /// Duplicate sibling keys repaired during the most recent committing pass (including virtual
    /// rows, virtual items, retained regions, and portals).
    ///
    /// Recorded per runtime on every commit and never silenced by process-global stderr
    /// deduplication, so independent headless tests can assert `rt.duplicate_keys().is_empty()`.
    /// Cleared automatically on the next committing pass once resolved, or drained via
    /// [`Self::take_duplicate_keys`].
    ///
    /// ```
    /// use rune::{Env, Runtime, col, el};
    ///
    /// let mut rt = Runtime::new(
    ///     (),
    ///     |_: &(), _| col().key("list").children([el().key("item"), el().key("item")]),
    ///     (200.0, 120.0),
    ///     Env::default(),
    /// );
    /// rt.frame(0.0);
    /// assert_eq!(rt.duplicate_keys().len(), 1);
    /// assert_eq!(rt.duplicate_keys()[0].key, "item");
    /// assert_eq!(rt.duplicate_keys()[0].parent_path, "list");
    /// ```
    #[inline(always)]
    pub fn duplicate_keys(&self) -> &[DuplicateKey] { self.core().duplicate_keys() }

    /// Takes and clears the duplicate sibling keys recorded on this runtime.
    #[inline(always)]
    pub fn take_duplicate_keys(&mut self) -> Vec<DuplicateKey> { self.core_mut().take_duplicate_keys() }

    /// Enables full per-commit key warning collection (duplicate sibling keys, duplicate or
    /// unkeyed virtual rows, duplicate matched ids, and unkeyed sibling shifts), matching
    /// headless `--tree` output. Inspect the collected messages with [`Self::key_warnings`].
    #[inline(always)]
    pub fn enable_key_warnings(&mut self) { self.core_mut().enable_key_warnings(); }

    /// Key warnings collected during the most recent committing pass when
    /// [`Self::enable_key_warnings`] has been called, or `None` otherwise.
    #[inline(always)]
    pub fn key_warnings(&self) -> Option<&[String]> { self.core().key_warnings() }

    /// Builder that opts this runtime into (`true`) or out of (`false`) panicking when duplicate
    /// sibling keys are committed, matching [`App::strict_keys`](crate::App::strict_keys).
    ///
    /// Off by default (duplicate siblings warn once and repair to `key#dupN`); when unset,
    /// `RUNE_STRICT_KEYS=1` (or `RUNE_KEYS_STRICT=1`) enables strict mode from the environment.
    ///
    /// ```
    /// use rune::{Env, Runtime, col, el};
    ///
    /// let mut rt = Runtime::new(
    ///     (),
    ///     |_: &(), _| col().children([el().key("a"), el().key("b")]),
    ///     (200.0, 120.0),
    ///     Env::default(),
    /// )
    /// .strict_keys(true);
    /// rt.frame(0.0);
    /// assert!(rt.duplicate_keys().is_empty());
    /// ```
    #[inline(always)]
    pub fn strict_keys(mut self, strict: bool) -> Self {
        self.core_mut().set_strict_keys(strict);
        self
    }

    /// Opts this runtime into (`true`) or out of (`false`) panicking when duplicate sibling keys
    /// are committed (in-place counterpart to [`Self::strict_keys`]).
    #[inline(always)]
    pub fn set_strict_keys(&mut self, strict: bool) { self.core_mut().set_strict_keys(strict); }

    /// Whether committing duplicate sibling keys currently panics on this runtime (via
    /// [`Self::strict_keys`], [`Self::set_strict_keys`], [`App::strict_keys`](crate::App::strict_keys),
    /// or `RUNE_STRICT_KEYS=1`).
    #[inline(always)]
    pub fn is_strict_keys(&self) -> bool { self.core().is_strict_keys() }

    /// Debug builds: opt into panicking when `PaintKeep`'s self-check detects that a copied
    /// subtree would differ from a fresh paint (unshifted or scroll-shifted).
    ///
    /// Off by default in downstream debug runs (which log the mismatch to stderr and paint fresh);
    /// set `RUNE_PAINT_KEEP_STRICT=1` or call this method in tests to fail fast. No-op in release
    /// builds.
    ///
    /// ```
    /// use rune::{Env, Runtime, el};
    ///
    /// let mut rt = Runtime::new((), |_: &(), _| el(), (200.0, 120.0), Env::new(true, 1.0));
    /// rt.set_paint_keep_strict(true);
    /// rt.frame(0.0);
    /// assert_eq!(rt.paint_keep_mismatches(), 0);
    /// ```
    #[inline(always)]
    pub fn set_paint_keep_strict(&mut self, strict: bool) { self.core_mut().paint.set_paint_keep_strict(strict); }

    /// Debug builds: copy kept subtrees from the previous frame, matching release builds, instead
    /// of repainting every kept node to run the self-check (the debug default).
    ///
    /// Intended for downstream headless test suites that want release-like paint cost and frames;
    /// the self-check is skipped while enabled, so keep a separate pass with it off (optionally
    /// with `RUNE_PAINT_KEEP_STRICT=1` or [`Self::set_paint_keep_strict`]). No-op in release
    /// builds.
    ///
    /// ```
    /// use rune::{Env, Runtime, el};
    ///
    /// let mut rt = Runtime::new((), |_: &(), _| el(), (200.0, 120.0), Env::new(true, 1.0));
    /// rt.set_paint_keep_copies(true);
    /// rt.frame(0.0);
    /// rt.frame(1.0 / 60.0);
    /// assert_eq!(rt.paint_keep_mismatches(), 0);
    /// ```
    #[inline(always)]
    pub fn set_paint_keep_copies(&mut self, copies: bool) { self.core_mut().set_paint_keep_copies(copies); }

    /// Debug builds: total `PaintKeep` self-check mismatches observed on this runtime across both
    /// unshifted and scroll-shifted copies. Always `0` in release builds.
    #[inline(always)]
    pub fn paint_keep_mismatches(&self) -> usize { self.core().paint.keep_check_mismatches() }

    #[cfg(test)]
    pub(in crate::runtime) fn paint_keep_last_kept(&self) -> usize {
        self.core().paint.keep_last_kept()
    }

    #[inline(always)]
    pub(crate) fn live_wake(&self) -> &Arc<crate::live::Wake> { self.core().live_wake() }

    #[inline(always)]
    pub fn set_live_waker(&mut self, waker: Waker) { self.core_mut().set_live_waker(waker); }

    #[inline(always)]
    pub fn set_live_visible(&mut self, visible: bool) {
        self.with_scoped_driver(|core, app| core.set_live_visible(app, visible));
        self.drain_headless_shared_windows();
    }

    #[inline(always)]
    pub(crate) fn live_notifier(&self) -> impl FnOnce() + Send + 'static { self.core().live_notifier() }

    #[inline(always)]
    pub(crate) fn live_visible(&self) -> bool { self.core().live_visible() }

    #[inline(always)]
    pub fn live_pending(&self) -> bool { self.core().live_pending() }

    #[inline(always)]
    pub fn motion_elements(&self, out: &mut Vec<MotionElement>) { self.core().motion_elements(out); }

    /// Completed motion events ([`MotionEvent::Completed`](crate::MotionEvent::Completed)) drained
    /// since the last [`Self::take_motion_events`] call.
    #[inline(always)]
    pub fn motion_events(&self) -> &[rune_motion::MotionEvent] { self.core().motion_events() }

    /// Takes and clears the completed motion events
    /// ([`MotionEvent::Completed`](crate::MotionEvent::Completed)) drained since the last call.
    #[inline(always)]
    pub fn take_motion_events(&mut self) -> Vec<rune_motion::MotionEvent> { self.core_mut().take_motion_events() }

    #[inline(always)]
    pub fn element_path(&self, id: NodeId) -> Option<(&str, Option<&str>)> { self.core().element_path(id) }

    #[inline(always)]
    pub fn rewind(&self) -> Option<&crate::rewind::Rewind> { self.core().rewind() }

    #[inline(always)]
    pub(crate) fn poll_hidden(&mut self) -> bool {
        self.with_scoped_driver(|core, app| core.poll_hidden(app))
    }

    #[inline(always)]
    pub(crate) fn resting_wake(&mut self) -> Option<bool> {
        self.with_scoped_driver(|core, app| core.resting_wake(app))
    }

    #[inline(always)]
    pub(crate) fn resting_wake_frame(&mut self, frame: bool) { self.core_mut().resting_wake_frame(frame); }

    #[inline(always)]
    pub(crate) fn cancel_timer_frame(&mut self) { self.core_mut().cancel_timer_frame(); }

    #[inline(always)]
    pub(crate) fn rests(&self) -> bool { self.core().rests() }

    /// Releases state not needed to redraw the current view, as `window::rest` does after
    /// `REST_AFTER`.
    #[doc(hidden)]
    #[inline(always)]
    pub fn rest(&mut self) {
        let core = self.core_mut();
        if !core.live_visible() {
            core.drop_images();
        }
        core.rest();
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline(always)]
    pub(crate) fn cycle_paint(&self) -> (u64, Vec<u32>) { self.core().cycle_paint() }

    #[inline(always)]
    pub(crate) fn paint_count(&self) -> u64 { self.core().paint_count() }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline(always)]
    pub(crate) fn paint_cycle_tick(&mut self) -> bool { self.core_mut().paint_cycle_tick() }

    #[inline(always)]
    pub(crate) fn loop_step(&mut self, dt: f64) -> Result<Vec<u32>, &'static str> { self.core_mut().loop_step(dt) }

    /// Headless tests: one loop-only step on the virtual clock, checked against the ordinary
    /// frame of `dt` seconds that runs in its place (what `RUNE_LOOP_CHECK=1` does each frame).
    /// `Ok` is how many instances the two drew differently and the largest difference
    /// (`(0, 0.0)` when they agree). `Err` is why a step can't draw this frame; the ordinary
    /// frame has run either way. An app's test uses it to hold an indicator to the loop-only path.
    #[doc(hidden)]
    pub fn loop_step_checked_headless(&mut self, dt: f64) -> Result<(usize, f32), &'static str> {
        let asked = self.core_mut().loop_step_checked(dt);
        self.frame(dt);
        match (self.core_mut().loop_checked(), asked) {
            (Some(found), _) => Ok(found),
            (None, Err(why)) => Err(why),
            (None, Ok(_)) => Err("the step ran unchecked"),
        }
    }

    #[inline(always)]
    pub(crate) fn loop_check_on(&self) -> bool { self.core().loop_check_on() }

    #[inline(always)]
    pub(crate) fn loop_checked(&mut self) -> Option<(usize, f32)> { self.core_mut().loop_checked() }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn paints(&self) -> HashMap<(String, bool), crate::motion_gate::check::paint::Paint> { self.core().paints() }

    #[inline(always)]
    pub(crate) fn interaction_presented(&mut self, submitted: crate::time::Instant, presents_at: Option<crate::time::Instant>) {
        self.core_mut().interaction_presented(submitted, presents_at);
    }

    #[inline(always)]
    pub(crate) fn interaction_flush(&mut self) { self.core_mut().interaction_flush(); }

    /// Use a shared in-memory clipboard (`clipboard::memory()`) instead of the OS one.
    #[inline(always)]
    pub fn use_clipboard(&mut self, clipboard: &crate::clipboard::MemoryClipboard) {
        self.core_mut().use_clipboard(clipboard);
    }

    /// Drops this window's cached subtrees whose memo id starts with `prefix`, then re-runs the view.
    #[inline(always)]
    pub fn invalidate_memos_by_prefix(&mut self, prefix: &str) {
        self.core_mut().invalidate_memos_by_prefix(prefix);
    }

    /// Debug builds: configure stale-reuse verification for [`memo`](crate::memo) cache hits in
    /// this runtime.
    ///
    /// Off by default unless `RUNE_VERIFY_MEMO` (or `RUNE_MEMO_AUDIT`) is set. When enabled, a
    /// memo hit re-runs its closure in an isolated verification probe and compares the rebuilt
    /// element tree against the reused subtree (ignoring closure pointer identity). Always a
    /// no-op in release builds.
    #[inline(always)]
    pub fn verify_memos(&mut self, mode: crate::memo::MemoVerifyMode) {
        self.core_mut().commit.memo.set_verify_mode(mode);
    }

    /// Debug builds: stale-[`memo`](crate::memo) reuse diagnostics recorded by this runtime while
    /// memo verification is enabled. Always empty in release builds.
    #[inline(always)]
    pub fn stale_memo_reuses(&self) -> &[String] {
        self.core().commit.memo.stale_reuses()
    }

    /// Debug builds: clears stale-[`memo`](crate::memo) reuse diagnostics recorded by this
    /// runtime. No-op in release builds.
    #[inline(always)]
    pub fn clear_stale_memo_reuses(&mut self) {
        self.core_mut().commit.memo.clear_stale_reuses();
    }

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
    pub fn take_copy_request(&mut self) -> Option<crate::ClipboardWrite> { self.core_mut().take_copy_request() }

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
    pub fn take_paste_requests(&mut self) -> Vec<PasteRequest> { self.core_mut().take_paste_requests() }

    /// Resolves an outbound [`PasteRequest`] drained from [`Self::take_paste_requests`],
    /// delivering `content` (when `Some`) and flushing any buffered keyboard or IME input in FIFO
    /// order ahead of later queued actions.
    ///
    /// Passing `None` cancels the wait immediately (for example when the clipboard is empty or
    /// access is denied) and releases the keystroke ordering barrier without waiting for the
    /// timeout. Any HTML in `content` is sanitised as external clipboard data, matching
    /// [`Self::paste_content`]. Unknown, cancelled, evicted, or duplicate `id`s are safely
    /// ignored. Returns `true` when any paste or buffered input was queued for the next
    /// [`Self::frame`].
    #[inline(always)]
    pub fn complete_paste(&mut self, id: u64, content: Option<crate::ClipboardContent>) -> bool {
        self.core_mut().complete_paste(id, content)
    }

    /// Whether any interactive paste request is still waiting for a clipboard reply behind the
    /// keystroke ordering barrier.
    ///
    /// While `true`, [`Self::wake_deadline`] and [`Self::next_wake`] include the pending paste's
    /// logical-clock timeout so custom hosts wake to release buffered keystrokes if a reply never
    /// arrives.
    #[inline(always)]
    pub fn has_pending_paste(&self) -> bool { self.core().has_pending_paste() }

    /// Takes and clears the pending window-close, quit, or relaunch request
    /// ([`Tx::close_window`], [`Tx::quit`], [`Tx::relaunch`]), leaving `shell_request` empty.
    ///
    /// ```
    /// use rune::{Env, Runtime, Shell, el};
    ///
    /// let mut rt = Runtime::new((), |_, _| el(), (40.0, 40.0), Env::default());
    /// rt.update(|_, tx| tx.close_window());
    /// assert_eq!(rt.take_shell_request(), Some(Shell::Close));
    /// assert!(rt.take_shell_request().is_none());
    /// ```
    #[inline(always)]
    pub fn take_shell_request(&mut self) -> Option<Shell> { self.core_mut().take_shell_request() }

    /// Takes the links handlers asked to open that this runtime didn't open.
    #[inline(always)]
    pub fn take_url_requests(&mut self) -> Vec<String> { self.core_mut().host.take_url_requests() }

    /// Takes the browser history updates queued by [`Tx::push_url`] and [`Tx::replace_url`]
    /// that this runtime recorded in headless runs and tests.
    #[inline(always)]
    pub fn take_history_requests(&mut self) -> Vec<crate::HistoryRequest> {
        self.core_mut().host.take_history_requests()
    }

    /// Takes the schemes [`AppHandle::register_url_scheme`](crate::AppHandle::register_url_scheme)
    /// asked to claim that this runtime didn't claim with the system (lowercased, in order): all
    /// of them in headless runs and tests, none in a live window.
    #[inline(always)]
    pub fn take_url_scheme_requests(&mut self) -> Vec<String> { self.core_mut().host.take_url_scheme_requests() }

    /// Takes the local path open and reveal requests queued by [`Tx::open_path`] and
    /// [`Tx::reveal_path`] that this runtime didn't execute natively (all of them in headless runs
    /// and tests, none in a live desktop window).
    ///
    /// ```no_run
    /// use std::path::PathBuf;
    /// use rune::{Env, PathAction, PathRequest, Runtime, el};
    ///
    /// let mut rt = Runtime::new((), |_, _| el(), (40.0, 40.0), Env::new(true, 1.0));
    /// rt.update(|_, tx| { tx.reveal_path("/tmp/notes.txt").unwrap(); });
    /// assert_eq!(rt.take_path_requests(), [PathRequest { path: PathBuf::from("/tmp/notes.txt"), action: PathAction::Reveal }]);
    /// ```
    #[inline(always)]
    pub fn take_path_requests(&mut self) -> Vec<crate::PathRequest> { self.core_mut().host.take_path_requests() }

    /// Takes and clears system Look Up requests queued by [`Tx::look_up`](crate::Tx::look_up)
    /// (recorded in headless runs and tests, presented natively on macOS and iOS).
    #[inline(always)]
    pub fn take_look_up_requests(&mut self) -> Vec<crate::LookUpRequest> { self.core_mut().host.take_look_up_requests() }

    #[cfg(feature = "hot")]
    #[inline(always)]
    pub(crate) fn hot_scrolls(&self) -> Vec<(String, f64)> { self.core().hot_scrolls() }

    #[cfg(feature = "hot")]
    #[inline(always)]
    pub(crate) fn hot_motion(&self) -> Vec<(String, [f32; 4], [f32; 4])> { self.core().tree.hot_motion(&self.core().scene) }
}
