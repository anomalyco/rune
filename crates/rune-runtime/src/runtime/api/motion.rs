//! Motion, live values, timers, paint, memo and URL request forwarders on `Runtime`.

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
    pub fn set_paint_keep_copies(&mut self, copies: bool) { self.core_mut().paint.set_paint_keep_copies(copies); }

    /// Debug builds: total `PaintKeep` self-check mismatches observed on this runtime across both
    /// unshifted and scroll-shifted copies. Always `0` in release builds.
    #[inline(always)]
    pub fn paint_keep_mismatches(&self) -> usize { self.core().paint.keep_check_mismatches() }

    /// Per-frame memo and paint-keep hit/miss counts from the latest frame step.
    #[doc(hidden)]
    #[inline(always)]
    pub fn frame_cache_counts(&self) -> crate::FrameCacheCounts { self.core().cache_counts() }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn paint_keep_last_kept(&self) -> usize {
        self.core().paint.keep_last_kept()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn live_wake(&self) -> &Arc<crate::live::Wake> { self.core().live_wake() }

    #[inline(always)]
    pub fn set_live_waker(&mut self, waker: Waker) { self.core_mut().set_live_waker(waker); }

    #[inline(always)]
    pub fn set_live_visible(&mut self, visible: bool) {
        self.with_scoped_driver(|core, app| core.set_live_visible(app, visible));
        self.drain_headless_shared_windows();
    }

    #[inline(always)]
    #[doc(hidden)] pub fn live_notifier(&self) -> impl FnOnce() + Send + 'static { self.core().live_notifier() }

    #[inline(always)]
    #[doc(hidden)] pub fn live_visible(&self) -> bool { self.core().live_visible() }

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

    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    #[inline(always)]
    pub fn rewind(&self) -> Option<&crate::rewind::Rewind> { self.core().rewind() }

    #[inline(always)]
    #[doc(hidden)] pub fn poll_hidden(&mut self) -> bool {
        self.with_scoped_driver(|core, app| core.poll_hidden(app))
    }

    #[inline(always)]
    #[doc(hidden)] pub fn resting_wake(&mut self) -> Option<bool> {
        self.with_scoped_driver(|core, app| core.resting_wake(app))
    }

    #[inline(always)]
    #[doc(hidden)] pub fn resting_wake_frame(&mut self, frame: bool) { self.core_mut().resting_wake_frame(frame); }

    #[inline(always)]
    #[doc(hidden)] pub fn cancel_timer_frame(&mut self) { self.core_mut().cancel_timer_frame(); }

    #[inline(always)]
    #[doc(hidden)] pub fn rests(&self) -> bool { self.core().rests() }

    /// Releases state not needed to redraw the current view, as `window::rest` does after
    /// `REST_AFTER`.
    #[doc(hidden)]
    #[inline(always)]
    pub fn rest(&mut self) {
        self.core_mut().rest_with_visibility();
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline(always)]
    #[doc(hidden)] pub fn cycle_paint(&self) -> (u64, Vec<u32>) { hooks::paint::cycle_paint(self.core()) }

    #[inline(always)]
    #[doc(hidden)] pub fn paint_count(&self) -> u64 { hooks::paint::paint_count(self.core()) }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline(always)]
    #[doc(hidden)] pub fn paint_cycle_tick(&mut self) -> bool { hooks::paint::paint_cycle_tick(self.core_mut()) }

    #[inline(always)]
    #[doc(hidden)] pub fn loop_step(&mut self, dt: f64) -> Result<Vec<u32>, &'static str> { hooks::paint::loop_step(self.core_mut(), dt) }

    /// Headless tests: one loop-only step on the virtual clock, checked against the ordinary
    /// frame of `dt` seconds that runs in its place (what `RUNE_LOOP_CHECK=1` does each frame).
    /// `Ok` is how many instances the two drew differently and the largest difference
    /// (`(0, 0.0)` when they agree). `Err` is why a step can't draw this frame; the ordinary
    /// frame has run either way. An app's test uses it to hold an indicator to the loop-only path.
    #[doc(hidden)]
    #[inline]
    pub fn loop_step_checked_headless(&mut self, dt: f64) -> Result<(usize, f32), &'static str> {
        let asked = hooks::paint::loop_step_checked(self.core_mut(), dt);
        self.frame(dt);
        self.core_mut().finish_loop_step_checked_headless(asked)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn loop_check_on(&self) -> bool { hooks::paint::loop_check_on(self.core()) }

    #[inline(always)]
    #[doc(hidden)] pub fn loop_checked(&mut self) -> Option<(usize, f32)> { hooks::paint::loop_checked(self.core_mut()) }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn paints(&self) -> HashMap<(String, bool), rune_el::runtime_pods::motion_gate::Paint> { hooks::paint::paints(self.core()) }

    #[inline(always)]
    #[doc(hidden)] pub fn interaction_presented(&mut self, submitted: crate::time::Instant, presents_at: Option<crate::time::Instant>) {
        self.core_mut().interaction_presented(submitted, presents_at);
    }

    #[inline(always)]
    #[doc(hidden)] pub fn interaction_flush(&mut self) { self.core_mut().interaction_flush(); }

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

    /// Returns the active `(max_bytes, max_entries)` cold memo retention cap for offscreen
    /// `virtual_rows` entries (default `512 KiB` / `256` on desktop; `256 KiB` / `64` on
    /// `wasm32`, `ios`, and `android`), matching
    /// [`App::virtual_row_cold_budget`](crate::App::virtual_row_cold_budget).
    #[inline(always)]
    pub fn virtual_row_cold_budget(&self) -> (u64, usize) {
        self.core().virtual_row_cold_budget()
    }

    /// Sets the `(max_bytes, max_entries)` cold memo retention cap for offscreen `virtual_rows`
    /// entries, clamped to the platform's general cold memo ceiling (`16 MiB` / `8,192` on
    /// desktop; `2 MiB` / `256` on `wasm32`, `ios`, and `android`), matching
    /// [`App::virtual_row_cold_budget`](crate::App::virtual_row_cold_budget).
    ///
    /// Cold virtual-row memos remain isolated from the tab/view SLRU pool and ghost ring, evict
    /// immediately when their row is removed from its list (removals exceeding 1,024 distinct rows
    /// in a single commit flush all cold virtual rows while keeping live rows and tab/view memos
    /// intact), and are still drained to zero on idle
    /// rest and `Tx::request_cold_trim`. Passing `0` for either bound disables cold retention for
    /// virtual rows. Shrinking below currently retained cold virtual rows evicts oldest unpinned
    /// entries immediately and prunes matching reuse spans.
    #[inline(always)]
    pub fn set_virtual_row_cold_budget(&mut self, max_bytes: u64, max_entries: usize) {
        self.core_mut().set_virtual_row_cold_budget(max_bytes, max_entries);
    }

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

    /// Takes and clears the latest whole-app hide or unhide request queued via
    /// [`Tx::hide_app`](crate::Tx::hide_app), [`Tx::unhide_app`](crate::Tx::unhide_app),
    /// `AppHandle::hide_app`, or `AppHandle::unhide_app`.
    ///
    /// In headless runs (including `App::headless_runtime` after calling [`Self::frame`]) and
    /// tests, no OS hide occurs and this returns the latched request (last call wins). Live
    /// desktop hosts consume the request at the end of the turn (calling `[NSApp hide:nil]` /
    /// `[NSApp unhide:nil]` on macOS; no-op elsewhere).
    #[inline(always)]
    pub fn take_app_hide_request(&mut self) -> Option<crate::AppHideRequest> {
        self.core_mut().host.take_app_hide_request()
    }

    /// Takes the links handlers asked to open that this runtime didn't open.
    #[inline(always)]
    pub fn take_url_requests(&mut self) -> Vec<String> { self.core_mut().host.take_url_requests() }

    /// Takes the browser history updates queued by [`Tx::push_url`] and [`Tx::replace_url`]
    /// that this runtime recorded in headless runs and tests.
    #[inline(always)]
    pub fn take_history_requests(&mut self) -> Vec<crate::HistoryRequest> {
        self.core_mut().host.take_history_requests()
    }

    /// Takes the number of [`Tx::history_back`] calls recorded in headless runs and tests.
    #[inline(always)]
    pub fn take_history_back_requests(&mut self) -> usize {
        self.core_mut().host.take_history_back_requests()
    }

    /// Takes the schemes [`AppHandle::register_url_scheme`](crate::AppHandle::register_url_scheme)
    /// and [`AppHandle::claim_url_scheme`](crate::AppHandle::claim_url_scheme) asked to claim
    /// that this runtime didn't claim with the system (lowercased, in order): all of them in
    /// headless runs and tests, none in a live window.
    #[inline(always)]
    pub fn take_url_scheme_requests(&mut self) -> Vec<String> { self.core_mut().host.take_url_scheme_requests() }

    /// Takes the schemes [`AppHandle::restore_url_scheme`](crate::AppHandle::restore_url_scheme)
    /// and [`AppHandle::unregister_url_scheme`](crate::AppHandle::unregister_url_scheme) asked
    /// to restore or unregister in headless runs and tests (lowercased, in order).
    #[inline(always)]
    pub fn take_url_scheme_restore_requests(&mut self) -> Vec<String> {
        self.core_mut().host.take_url_scheme_restore_requests()
    }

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

    /// Takes the Quick Look preview requests queued by [`Tx::quick_look_path`] that this runtime
    /// didn't execute natively (all of them in headless runs and tests across every platform, none
    /// in a live window).
    ///
    /// ```no_run
    /// use std::path::PathBuf;
    /// use rune::{Env, Runtime, el};
    ///
    /// let mut rt = Runtime::new((), |_, _| el(), (40.0, 40.0), Env::new(true, 1.0));
    /// rt.update(|_, tx| { tx.quick_look_path("/tmp/notes.pdf").unwrap(); });
    /// assert_eq!(rt.take_quick_look_requests(), [PathBuf::from("/tmp/notes.pdf")]);
    /// ```
    #[inline(always)]
    pub fn take_quick_look_requests(&mut self) -> Vec<std::path::PathBuf> {
        self.core_mut().host.take_quick_look_requests()
    }

    /// Takes the open-with requests queued by [`Tx::open_paths_with`] that this runtime didn't
    /// execute natively (all of them in headless runs and tests, none in a live desktop window).
    ///
    /// ```no_run
    /// use rune::{Env, OpenWithRequest, Runtime, el};
    ///
    /// let mut rt = Runtime::new((), |_, _| el(), (40.0, 40.0), Env::new(true, 1.0));
    /// rt.update(|_, tx| { tx.open_paths_with("/usr/bin/code", ["/tmp/notes.txt"]).unwrap(); });
    /// assert_eq!(
    ///     rt.take_open_with_requests(),
    ///     [OpenWithRequest::new("/usr/bin/code", ["/tmp/notes.txt"])],
    /// );
    /// ```
    #[inline(always)]
    pub fn take_open_with_requests(&mut self) -> Vec<crate::OpenWithRequest> {
        self.core_mut().host.take_open_with_requests()
    }

    /// Configures a simulated launch failure for headless [`Tx::open_paths_with_then`] and
    /// [`Tx::open_with`] calls (default `None`, which reports `Ok(())`). Requests are still
    /// recorded in [`Self::take_open_with_requests`]; ignored on live native windows.
    #[inline(always)]
    pub fn set_headless_open_with_error(&mut self, error: Option<crate::OpenPathError>) {
        self.core_mut().host.set_headless_open_with_error(error);
    }

    /// Takes the trash requests queued by [`Tx::trash_paths`] that this runtime did not execute
    /// natively (all of them in headless runs and tests, none in a live desktop window).
    ///
    /// Settle each returned request's `id` with [`Self::complete_trash`] so its callback runs on
    /// the next frame.
    #[inline(always)]
    pub fn take_trash_requests(&mut self) -> Vec<crate::TrashRequest> {
        self.core_mut().host.trash.take_requests()
    }

    /// Resolves a [`TrashRequest`](crate::TrashRequest) previously drained from
    /// [`Self::take_trash_requests`], queueing its [`Tx::trash_paths`] callback for the next
    /// frame.
    ///
    /// Unknown, already-settled, or not-yet-taken `id`s are ignored and return `false`.
    #[inline(always)]
    pub fn complete_trash(&mut self, id: u64, result: Result<(), crate::TrashError>) -> bool {
        self.core_mut().complete_trash(id, result)
    }

    /// Takes and clears system Look Up requests queued by [`Tx::look_up`](crate::Tx::look_up)
    /// (recorded in headless runs and tests, presented natively on macOS and iOS).
    #[inline(always)]
    pub fn take_look_up_requests(&mut self) -> Vec<crate::LookUpRequest> { self.core_mut().host.take_look_up_requests() }

    /// Takes and clears foreground hand-off requests recorded on the current thread by
    /// [`allow_foreground`](crate::allow_foreground) and
    /// [`bring_window_to_front`](crate::bring_window_to_front) during headless runs and tests.
    #[inline(always)]
    pub fn take_foreground_requests(&mut self) -> Vec<crate::ForegroundRequest> {
        crate::runtime::host_hooks::take_foreground_requests()
    }

    #[cfg(feature = "hot")]
    #[inline(always)]
    #[doc(hidden)] pub fn hot_scrolls(&self) -> Vec<(String, f64)> { self.core().hot_scrolls() }

    #[cfg(feature = "hot")]
    #[inline(always)]
    #[doc(hidden)] pub fn hot_motion(&self) -> Vec<(String, [f32; 4], [f32; 4])> { self.core().tree.hot_motion(&self.core().scene) }
}

impl RuntimeCore {
    #[inline(never)]
    #[doc(hidden)] pub fn rest_with_visibility(&mut self) {
        if !self.live_visible() {
            self.drop_images();
        }
        self.rest();
    }

    #[inline(never)]
    #[doc(hidden)] pub fn finish_loop_step_checked_headless(
        &mut self,
        asked: Result<Vec<u32>, &'static str>,
    ) -> Result<(usize, f32), &'static str> {
        match (hooks::paint::loop_checked(self), asked) {
            (Some(found), _) => Ok(found),
            (None, Err(why)) => Err(why),
            (None, Ok(_)) => Err("the step ran unchecked"),
        }
    }
}
