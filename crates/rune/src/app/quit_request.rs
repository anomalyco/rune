//! Application-level quit consent (`QuitResponse`, `App::on_quit_request`, and
//! `App::on_quit_request_with_reason`).

use std::time::Duration;

use crate::{QuitCleanup, QuitReason};
use crate::el::Tx;
use super::App;

/// Decision returned by [`App::on_quit_request`], [`App::on_quit_request_with_reason`],
/// [`WindowSpec::on_quit_request`](crate::WindowSpec::on_quit_request), and
/// [`WindowSpec::on_quit_request_with_reason`](crate::WindowSpec::on_quit_request_with_reason)
/// when macOS asks whether the application should terminate (Dock Quit, the default Quit menu
/// item / unhandled ⌘Q, logout, restart, or shutdown).
///
/// ```no_run
/// use rune::{App, AppSpec, QuitResponse, el};
///
/// App::new(AppSpec::new("Notes", (480.0, 320.0), || (true, false), |_, _| el()))
///     .on_quit_request(|(dirty, confirm), _| {
///         if *dirty { *confirm = true; QuitResponse::Defer } else { QuitResponse::Quit }
///     })
///     .run();
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuitResponse {
    /// Allow the application quit to proceed (running [`App::on_quit`] and [`App::on_close`]
    /// as usual, and letting a macOS logout or shutdown continue).
    Quit,
    /// Cancel this quit request, keep the app running, and commit any state or [`Tx`] changes
    /// made in the hook (for example showing an unsaved-changes confirmation dialog). Resume
    /// later with [`Tx::request_quit`] / [`Tx::quit`] or cancel with [`Tx::cancel_quit`].
    Defer,
}

impl QuitResponse {
    /// Alias for [`QuitResponse::Quit`] expressing consent to proceed with a quit, relaunch,
    /// last-window close, or update handoff.
    #[allow(non_upper_case_globals)]
    pub const Allow: Self = Self::Quit;
}

/// Stored callback for [`App::on_quit_request`] or [`App::on_quit_request_with_reason`].
pub(crate) enum QuitRequestHook<S> {
    Simple(fn(&mut S, &mut Tx) -> QuitResponse),
    WithReason(fn(&mut S, QuitReason, &mut Tx) -> QuitResponse),
}

impl<S> Clone for QuitRequestHook<S> {
    fn clone(&self) -> Self { *self }
}

impl<S> Copy for QuitRequestHook<S> {}

impl<S> QuitRequestHook<S> {
    pub(crate) fn call(self, state: &mut S, reason: QuitReason, tx: &mut Tx) -> QuitResponse {
        match self {
            Self::Simple(f) => f(state, tx),
            Self::WithReason(f) => f(state, reason, tx),
        }
    }
}

/// Stored callback and bounded timeout for [`App::on_quit_cleanup`].
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct QuitCleanupHook<S> {
    pub(crate) timeout: Duration,
    pub(crate) f: fn(&mut S, QuitCleanup, &mut Tx),
}

impl<S> Clone for QuitCleanupHook<S> {
    fn clone(&self) -> Self { *self }
}

impl<S> Copy for QuitCleanupHook<S> {}

impl<S: 'static> App<S> {
    /// Intercepts an application-level quit request across macOS, Windows, Linux, web, and
    /// headless runs (macOS Dock Quit / Quit menu item / unhandled ⌘Q / logout / restart /
    /// shutdown, closing the last main window on any desktop OS, [`Tx::request_quit`],
    /// [`Tx::request_relaunch`], [`AppHandle::request_quit`](crate::AppHandle::request_quit),
    /// [`AppHandle::request_relaunch`](crate::AppHandle::request_relaunch), and
    /// [`AppHandle::request_quit_then`](crate::AppHandle::request_quit_then)) before
    /// [`quitting`](crate::quitting) becomes `true` or [`App::on_quit`] runs.
    ///
    /// Runs inside a normal update transaction on each live non-finished host (including hidden
    /// [`App::keep_running`] and [`App::windowless`] hosts; overlays and finished hosts are
    /// skipped) in registration order until one returns [`QuitResponse::Defer`] or all return
    /// [`QuitResponse::Quit`]. Returning [`QuitResponse::Defer`] keeps the app running, commits
    /// any state or [`Tx`] changes, and requests a redraw so the app's confirmation UI can appear
    /// normally; on macOS this cancels an in-progress logout or shutdown (macOS shows its
    /// standard system notice). Returning [`QuitResponse::Quit`] lets the quit proceed through
    /// [`App::on_quit`] and [`App::on_close`].
    ///
    /// Call [`quit_reason`](crate::quit_reason) or [`session_ending`](crate::session_ending)
    /// inside the hook—or register [`App::on_quit_request_with_reason`]—to distinguish an
    /// interactive user quit from an OS logout, restart, or shutdown.
    ///
    /// Unconditional programmatic quit or relaunch when idle ([`Tx::quit`],
    /// [`AppHandle::quit`](crate::AppHandle::quit), [`Tx::relaunch`],
    /// [`AppHandle::relaunch`](crate::AppHandle::relaunch)), teardown, startup/display errors,
    /// panics, and Force Quit bypass this hook. Closing the last main window runs
    /// [`App::on_close_request`] first and, if allowed while any live window registers
    /// `on_quit_request`, consults `on_quit_request` before closing (preserving `on_close` ->
    /// `on_quit` -> `on_quit_cleanup`). Closing one of multiple main windows skips
    /// `on_quit_request`. On Windows, OS session shutdown (`WM_QUERYENDSESSION` / `WM_ENDSESSION`)
    /// never blocks shutdown and cancels any pending [`AppHandle::request_quit_then`](crate::AppHandle::request_quit_then)
    /// callback with `false`. On macOS, `NSSupportsSuddenTermination` or
    /// `NSSupportsAutomaticTermination` in `Info.plist` may let the system terminate an idle app
    /// without calling `applicationShouldTerminate:`. Apps that do not register this hook keep
    /// the existing behaviour (`NSTerminateNow` immediately).
    ///
    /// On web, `Tx::request_quit*`, `Tx::request_relaunch*`, `Tx::cancel_quit`, and
    /// `AppHandle::request_quit*` consult `on_quit_request` identically; for the browser's native
    /// "Leave site?" prompt while dirty, opt in with
    /// [`Tx::set_confirm_leave`](crate::Tx::set_confirm_leave) or
    /// [`App::confirm_leave`](crate::App::confirm_leave), and flush synchronously on `pagehide`
    /// with [`App::on_quit`](crate::App::on_quit). Headless scripts deliver it with
    /// `{"quit_request": true}` or `{"quit_request": "user" | "update" | "session_end" | "unknown"}`.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, QuitResponse, el};
    ///
    /// App::new(AppSpec::new("Notes", (480.0, 320.0), || (true, false), |_, _| el()))
    ///     .on_quit_request(|(dirty, confirm), _| {
    ///         if *dirty { *confirm = true; QuitResponse::Defer } else { QuitResponse::Quit }
    ///     })
    ///     .run();
    /// ```
    pub fn on_quit_request(mut self, f: fn(&mut S, &mut Tx) -> QuitResponse) -> Self {
        self.on_quit_request = Some(QuitRequestHook::Simple(f));
        self
    }

    /// Like [`App::on_quit_request`], but passes the synchronously captured [`QuitReason`] so the
    /// hook can immediately distinguish interactive user quits ([`QuitReason::User`]) from OS
    /// logout, restart, or shutdown ([`QuitReason::SessionEnd`]).
    ///
    /// During the callback, [`quit_reason`](crate::quit_reason) returns `Some(reason)`,
    /// [`session_ending`](crate::session_ending) returns `reason.is_session_end()`, and
    /// [`quitting`](crate::quitting) remains `false`. Replaces any earlier
    /// [`App::on_quit_request`] or [`App::on_quit_request_with_reason`] on this app.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, QuitReason, QuitResponse, el};
    ///
    /// App::new(AppSpec::new("Notes", (480.0, 320.0), || (true, false), |_, _| el()))
    ///     .on_quit_request_with_reason(|(dirty, confirm), reason, _| {
    ///         if reason == QuitReason::SessionEnd {
    ///             return QuitResponse::Quit;
    ///         }
    ///         if *dirty { *confirm = true; QuitResponse::Defer } else { QuitResponse::Quit }
    ///     })
    ///     .run();
    /// ```
    pub fn on_quit_request_with_reason(mut self, f: fn(&mut S, QuitReason, &mut Tx) -> QuitResponse) -> Self {
        self.on_quit_request = Some(QuitRequestHook::WithReason(f));
        self
    }

    /// Registers a bounded background cleanup hook that runs once after an accepted interactive
    /// quit begins ([`Tx::quit`], [`AppHandle::quit`](crate::AppHandle::quit),
    /// [`Tx::relaunch`], [`AppHandle::relaunch`](crate::AppHandle::relaunch), an accepted
    /// [`App::on_quit_request`], macOS ⌘Q / Dock Quit, or an accepted close of the last main
    /// window without [`App::keep_running`]).
    ///
    /// Hook ordering:
    /// - Accepted close of the last main window that quits the app: `on_close` → `on_quit` →
    ///   `on_quit_cleanup`.
    /// - [`Tx::quit`], [`AppHandle::quit`](crate::AppHandle::quit), or accepted quit request:
    ///   `on_quit` → `on_quit_cleanup`.
    ///
    /// Move the handed [`QuitCleanup`] token onto a worker thread performing shutdown work and
    /// call [`QuitCleanup::finish`] (or drop the token) when done. When multiple windows register
    /// `on_quit_cleanup`, all tokens share one barrier and one deadline computed from the maximum
    /// registered `timeout` when cleanup starts; the event loop stays alive until every token
    /// completes or that deadline expires, then exits cleanly. Repeated quit or close requests
    /// while cleanup is active join the same quit without re-running hooks or extending the
    /// deadline. Reopen (`App::on_reopen`) and single-instance activation are suppressed while
    /// cleanup runs.
    ///
    /// Skipped on [`QuitReason::SessionEnd`] (OS logout, restart, or shutdown). If a session end
    /// arrives during an active interactive cleanup phase, Rune stops waiting immediately and
    /// proceeds with OS session end. Late completion of a [`QuitCleanup`] token after expiry or
    /// session end is a safe no-op.
    ///
    /// Windows hide by default when cleanup starts; call
    /// [`Self::keep_visible_during_quit_cleanup`] to keep an existing window on screen so it can
    /// render cleanup progress. Apps without any registered `on_quit_cleanup` hook exit
    /// synchronously with zero delay. In headless tests ([`App::headless_runtime`]), accepted
    /// non-`SessionEnd` [`Runtime::request_quit`](crate::Runtime::request_quit) calls run this
    /// hook once and advance its timeout on the virtual runtime clock across
    /// [`Runtime::frame`](crate::Runtime::frame) steps (inspect with
    /// [`Runtime::quit_cleanup_status`](crate::Runtime::quit_cleanup_status)). Replaces any
    /// earlier `on_quit_cleanup` on this app. Skipped on Android final Activity destruction
    /// (`Activity.onDestroy()` runs synchronous [`App::on_quit`] only so it never blocks the UI
    /// thread; persist state earlier in `on_focus(false)`, `on_visibility(false)`,
    /// `on_save_state`, or synchronously inside `on_quit`). Compiles as a no-op on the web.
    ///
    /// ```no_run
    /// use std::time::Duration;
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Recorder", (480.0, 320.0), || (), |_, _| el()))
    ///     .on_quit_cleanup(Duration::from_secs(5), |_, cleanup, _| {
    ///         std::thread::spawn(move || {
    ///             // Flush recordings / sign out off the UI thread.
    ///             cleanup.finish();
    ///         });
    ///     })
    ///     .run();
    /// ```
    pub fn on_quit_cleanup(
        mut self,
        timeout: Duration,
        f: fn(&mut S, QuitCleanup, &mut Tx),
    ) -> Self {
        self.on_quit_cleanup = Some(QuitCleanupHook { timeout, f });
        self
    }

    /// Controls whether this window stays visible during an active [`Self::on_quit_cleanup`]
    /// phase so the app can render cleanup progress UI (default `false`: all windows hide when
    /// cleanup begins).
    ///
    /// When `true` and at least one live window has `on_quit_cleanup` registered, an interactive
    /// quit leaves this window on screen (including deferring hide/destroy when closing this
    /// window as the last main window) until every cleanup token finishes, the shared deadline
    /// expires, or [`QuitReason::SessionEnd`] cuts cleanup short. The app owns its progress UI
    /// and disables actions that would start new work. Reopen and single-instance activation stay
    /// suppressed either way. Has no effect when no `on_quit_cleanup` hook is registered or on
    /// `QuitReason::SessionEnd`.
    pub fn keep_visible_during_quit_cleanup(mut self, keep: bool) -> Self {
        self.keep_visible_during_quit_cleanup = keep;
        self
    }
}
