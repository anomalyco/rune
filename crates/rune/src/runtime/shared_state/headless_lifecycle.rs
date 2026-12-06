//! Main-window close and application-quit request hooks for [`App::headless_runtime`](crate::App::headless_runtime).
//!
//! Keeps [`App::on_close_request`](crate::App::on_close_request),
//! [`App::on_quit_request`](crate::App::on_quit_request),
//! [`App::on_quit_request_with_reason`](crate::App::on_quit_request_with_reason),
//! [`App::on_close`](crate::App::on_close), and [`App::on_quit`](crate::App::on_quit) behind an
//! optional cold box on [`RuntimeHooks<S>`](crate::runtime::RuntimeHooks) so native windows and
//! standalone runtimes pay zero heap allocation while headless tests can exercise the real close
//! and quit paths in-process.

use crate::app::QuitRequestHook;
use crate::el::Shell;
use crate::quit::{ScopedQuit, with_scoped_quit};
use crate::runtime::{Runtime, Tx};
use crate::{CloseResponse, QuitReason, QuitResponse};

/// Cold attachment on [`RuntimeHooks<S>`](crate::runtime::RuntimeHooks) storing the main window's
/// close/quit hooks, optional first-frame `on_ready` hook, and accepted close/quit state for
/// headless [`Runtime<S>`]s.
pub(crate) struct HeadlessLifecycle<S: 'static> {
    pub(crate) on_close_request: Option<fn(&mut S, &mut Tx) -> CloseResponse>,
    pub(crate) on_quit_request: Option<QuitRequestHook<S>>,
    pub(crate) on_close: Option<fn(&mut S, &mut Tx)>,
    pub(crate) on_quit: Option<fn(&mut S, &mut Tx)>,
    pub(crate) on_ready: Option<crate::app::OnWindow>,
    pub(crate) closed: bool,
    pub(crate) quit_reason: Option<QuitReason>,
}

impl<S: 'static> Default for HeadlessLifecycle<S> {
    fn default() -> Self {
        Self {
            on_close_request: None,
            on_quit_request: None,
            on_close: None,
            on_quit: None,
            on_ready: None,
            closed: false,
            quit_reason: None,
        }
    }
}

impl<S: 'static> Runtime<S> {
    /// Attaches the main window's close and quit hooks captured by
    /// [`App::headless_runtime`](crate::App::headless_runtime).
    pub(crate) fn attach_headless_lifecycle(&mut self, lifecycle: HeadlessLifecycle<S>) {
        self.hooks.headless_lifecycle = Some(Box::new(lifecycle));
    }

    /// Whether the main window's close has been accepted via [`Self::request_close`] (or closed as
    /// part of an accepted [`Self::request_quit`]).
    ///
    /// Returns `false` before close is accepted and while close requests are deferred with
    /// [`CloseResponse::Defer`].
    pub fn window_closed(&self) -> bool {
        self.hooks.headless_lifecycle.as_deref().is_some_and(|l| l.closed)
    }

    /// Whether an application quit has been accepted via [`Self::request_quit`].
    ///
    /// Returns `false` before quit is accepted and while quit requests are deferred with
    /// [`QuitResponse::Defer`].
    pub fn quitted(&self) -> bool {
        self.hooks.headless_lifecycle.as_deref().is_some_and(|l| l.quit_reason.is_some())
    }

    /// The [`QuitReason`] accepted by [`Self::request_quit`], or `None` while the app is still
    /// running (including after deferred quit requests).
    pub fn quit_reason(&self) -> Option<QuitReason> {
        self.hooks.headless_lifecycle.as_deref().and_then(|l| l.quit_reason)
    }

    /// Requests closing the main window in-process as if the user clicked its close button or
    /// triggered an unhandled close shortcut.
    ///
    /// Runs [`App::on_close_request`](crate::App::on_close_request) inside a normal update
    /// transaction (so [`Tx::window_key`] reports `Some("main")`, state mutations mark the view
    /// dirty for the next [`Self::frame`], and shared-state peers sync). When allowed—or when no
    /// close-request hook is registered, or when the hook itself calls [`Tx::close_window`]—runs
    /// [`App::on_close`](crate::App::on_close), winds down the main window, records
    /// [`Self::window_closed`] as `true`, and returns [`CloseResponse::Close`]. When vetoed with
    /// [`CloseResponse::Defer`], skips `on_close`, leaves [`Self::window_closed`] `false`, and
    /// returns [`CloseResponse::Defer`].
    ///
    /// Calling `request_close` after the main window is already closed returns
    /// [`CloseResponse::Close`] without running `on_close_request` or `on_close` again. For
    /// secondary shared windows, call [`Self::request_close_window`] on the primary runtime
    /// instead; calling `request_close` on a secondary runtime lent to [`Self::with_window`] is a
    /// no-op returning [`CloseResponse::Defer`].
    pub fn request_close(&mut self) -> CloseResponse {
        if self.is_lent_secondary_window() {
            return CloseResponse::Defer;
        }
        self.drain_headless_shared_windows();
        if self.window_closed() {
            return CloseResponse::Close;
        }
        let on_close_request = self.hooks.headless_lifecycle.as_deref().and_then(|l| l.on_close_request);
        let mut decision = CloseResponse::Close;
        if let Some(f) = on_close_request {
            let prev_shell = self.shell_request.take();
            self.update(|s, tx| {
                decision = f(s, tx);
            });
            let hook_shell = self.shell_request;
            if decision == CloseResponse::Defer && hook_shell == Some(Shell::Close) {
                self.shell_request = prev_shell;
                decision = CloseResponse::Close;
            } else {
                self.shell_request = prev_shell.max(hook_shell);
            }
        }
        if decision == CloseResponse::Defer {
            return CloseResponse::Defer;
        }
        self.complete_headless_main_close();
        self.drain_headless_shared_windows();
        CloseResponse::Close
    }

    /// Requests quitting the application in-process with `reason`, as if the OS delivered an
    /// application-level quit request (Dock Quit, ⌘Q, or logout/shutdown with
    /// [`QuitReason::SessionEnd`]).
    ///
    /// Runs [`App::on_quit_request`](crate::App::on_quit_request) or
    /// [`App::on_quit_request_with_reason`](crate::App::on_quit_request_with_reason) inside a
    /// normal update transaction with [`crate::quit_reason`] set to `Some(reason)`,
    /// [`crate::session_ending`] set to `reason.is_session_end()`, and [`crate::quitting`]
    /// `false`. When vetoed with [`QuitResponse::Defer`] (and the hook did not call
    /// [`Tx::quit`] or [`Tx::relaunch`]), skips `on_quit` and `on_close`, keeps open secondary
    /// windows open, leaves [`Self::quitted`] `false` and [`Self::quit_reason`] `None`, and
    /// returns [`QuitResponse::Defer`].
    ///
    /// When allowed—or when no quit-request hook is registered, or when the hook itself calls
    /// [`Tx::quit`] or [`Tx::relaunch`]—records [`Self::quitted`] as `true` and
    /// [`Self::quit_reason`] as `Some(reason)`, then runs [`App::on_quit`](crate::App::on_quit),
    /// closes the main window if still open (running [`App::on_close`](crate::App::on_close) and
    /// bypassing `on_close_request`), and closes any open secondary shared windows (running their
    /// `on_close` and bypassing their `on_close_request`), all with [`crate::quitting`] `true`
    /// and [`crate::quit_reason`] `Some(reason)`.
    ///
    /// Calling `request_quit` after a quit has already been accepted returns
    /// [`QuitResponse::Quit`] without running quit or close hooks again. Calling `request_quit`
    /// on a secondary runtime lent to [`Self::with_window`] is a no-op returning
    /// [`QuitResponse::Defer`].
    pub fn request_quit(&mut self, reason: QuitReason) -> QuitResponse {
        if self.is_lent_secondary_window() {
            return QuitResponse::Defer;
        }
        self.drain_headless_shared_windows();
        if self.quitted() {
            return QuitResponse::Quit;
        }
        let on_quit_request = self.hooks.headless_lifecycle.as_deref().and_then(|l| l.on_quit_request);
        let mut decision = QuitResponse::Quit;
        if let Some(hook) = on_quit_request {
            let prev_shell = self.shell_request.take();
            with_scoped_quit(ScopedQuit::Request(reason), || {
                self.update(|s, tx| {
                    decision = hook.call(s, reason, tx);
                });
            });
            let hook_shell = self.shell_request;
            if decision == QuitResponse::Defer && matches!(hook_shell, Some(Shell::Quit | Shell::Relaunch)) {
                self.shell_request = prev_shell;
                decision = QuitResponse::Quit;
            } else {
                self.shell_request = prev_shell.max(hook_shell);
            }
        }
        if decision == QuitResponse::Defer {
            return QuitResponse::Defer;
        }
        let lifecycle = self.headless_lifecycle_mut();
        lifecycle.quit_reason = Some(reason);
        let on_quit = lifecycle.on_quit;
        with_scoped_quit(ScopedQuit::Quitting(reason), || {
            if let Some(f) = on_quit {
                self.update(f);
            }
            if !self.window_closed() {
                self.complete_headless_main_close();
            }
            self.close_all_secondary_windows();
        });
        QuitResponse::Quit
    }

    fn is_lent_secondary_window(&self) -> bool {
        self.hooks.shared_windows.as_deref().is_some_and(super::HeadlessSharedState::is_secondary)
    }

    fn headless_lifecycle_mut(&mut self) -> &mut HeadlessLifecycle<S> {
        self.hooks.headless_lifecycle.get_or_insert_with(Box::default)
    }

    /// Fast inline guard running [`App::on_ready`](crate::App::on_ready) once after the first
    /// frame on runtimes built with
    /// [`App::headless_runtime_with_on_ready`](crate::App::headless_runtime_with_on_ready).
    /// Zero-cost when no `on_ready` hook is pending.
    #[inline(always)]
    pub(crate) fn run_headless_on_ready(&mut self) {
        if self.hooks.headless_lifecycle.as_deref().is_some_and(|l| l.on_ready.is_some()) {
            self.run_headless_on_ready_cold();
        }
    }

    #[cold]
    #[inline(never)]
    fn run_headless_on_ready_cold(&mut self) {
        let Some(lifecycle) = self.hooks.headless_lifecycle.as_deref_mut() else {
            return;
        };
        let Some(mut ready) = lifecycle.on_ready.take() else {
            return;
        };
        if lifecycle.closed || lifecycle.quit_reason.is_some() {
            return;
        }
        let handle = crate::WindowHandle::new(self.core().window_key().unwrap_or("main"));
        if self.core().panic_recovery_enabled() {
            if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                ready(&handle);
            })) {
                let mut caught = Some(payload);
                self.with_scoped_driver(|core, app| {
                    if let Some(payload) = caught.take() {
                        core.handle_caught_panic(app, crate::PanicPhase::Update, payload);
                    }
                });
            }
        } else {
            ready(&handle);
        }
        self.drain_headless_shared_windows();
    }

    fn complete_headless_main_close(&mut self) {
        let on_close = {
            let lifecycle = self.headless_lifecycle_mut();
            lifecycle.closed = true;
            lifecycle.on_ready = None;
            lifecycle.on_close
        };
        if let Some(f) = on_close {
            self.update(f);
        }
        self.in_turn_scope(|rt| {
            rt.keys_lost();
            rt.cancel_popups();
            rt.cancel_file_dialogs();
            rt.cancel_shares();
            rt.cancel_pointer();
            rt.set_live_visible(false);
        });
    }
}

#[cfg(test)]
#[path = "headless_on_ready_tests.rs"]
mod on_ready_tests;
#[cfg(test)]
#[path = "headless_lifecycle_tests.rs"]
mod tests;