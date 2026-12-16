//! Main-window close and application-quit request hooks for [`App::headless_runtime`](crate::App::headless_runtime).
//!
//! Keeps [`App::on_close_request`](crate::App::on_close_request),
//! [`App::on_quit_request`](crate::App::on_quit_request),
//! [`App::on_quit_request_with_reason`](crate::App::on_quit_request_with_reason),
//! [`App::on_close`](crate::App::on_close), [`App::on_quit`](crate::App::on_quit), and
//! [`App::on_quit_cleanup`](crate::App::on_quit_cleanup) behind an optional cold box on
//! [`RuntimeHooks<S>`](crate::runtime::RuntimeHooks) so native windows and standalone runtimes pay
//! zero heap allocation while headless tests can exercise the real close, quit, and bounded quit
//! cleanup paths in-process.

use std::sync::Arc;

use super::headless::{HeadlessSecondaryOps, HeadlessSharedExt};
use crate::app::{QuitCleanupHook, QuitRequestHook};
use crate::el::Shell;
use crate::quit::cleanup::CleanupBarrier;
use crate::quit::{ScopedQuit, with_scoped_quit};
use crate::runtime::Runtime;
use crate::{CloseResponse, QuitCleanupStatus, QuitReason, QuitResponse, Tx};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HeadlessCleanupOutcome {
    Completed,
    TimedOut,
    SessionEnd,
}

impl HeadlessCleanupOutcome {
    const fn status(self) -> QuitCleanupStatus {
        match self {
            Self::Completed => QuitCleanupStatus::Completed,
            Self::TimedOut => QuitCleanupStatus::TimedOut,
            Self::SessionEnd => QuitCleanupStatus::SessionEnd,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum HeadlessCleanupEvent {
    Poll { now: f64 },
    SessionEnd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeadlessCleanupEffect {
    FinishExit,
}

/// Explicit state machine tracking an active or finished headless [`App::on_quit_cleanup`] phase.
#[derive(Default)]
pub(crate) enum HeadlessQuitCleanup {
    #[default]
    Idle,
    Waiting {
        barrier: Arc<CleanupBarrier>,
        deadline: f64,
    },
    Done(HeadlessCleanupOutcome),
}

impl HeadlessQuitCleanup {
    fn status(&self) -> QuitCleanupStatus {
        match self {
            Self::Idle => QuitCleanupStatus::Idle,
            Self::Waiting { .. } => QuitCleanupStatus::Waiting,
            Self::Done(outcome) => outcome.status(),
        }
    }

    fn is_waiting(&self) -> bool {
        matches!(self, Self::Waiting { .. })
    }

    fn deadline(&self) -> Option<f64> {
        match self {
            Self::Waiting { deadline, .. } => Some(*deadline),
            Self::Idle | Self::Done(_) => None,
        }
    }

    fn close_barrier(&mut self) {
        if let Self::Waiting { barrier, .. } = self {
            barrier.close();
        }
    }

    fn step(&mut self, event: HeadlessCleanupEvent) -> Option<HeadlessCleanupEffect> {
        match (&*self, event) {
            (Self::Waiting { barrier, deadline }, HeadlessCleanupEvent::Poll { now }) => {
                let outcome = if barrier.remaining() == 0 {
                    HeadlessCleanupOutcome::Completed
                } else if now >= *deadline {
                    HeadlessCleanupOutcome::TimedOut
                } else {
                    return None;
                };
                barrier.close();
                *self = Self::Done(outcome);
                Some(HeadlessCleanupEffect::FinishExit)
            }
            (Self::Waiting { barrier, .. }, HeadlessCleanupEvent::SessionEnd) => {
                barrier.close();
                *self = Self::Done(HeadlessCleanupOutcome::SessionEnd);
                Some(HeadlessCleanupEffect::FinishExit)
            }
            (Self::Idle | Self::Done(_), _) => None,
        }
    }
}

/// Cold attachment on [`RuntimeHooks<S>`](crate::runtime::RuntimeHooks) storing the main window's
/// close/quit hooks, bounded `on_quit_cleanup` state, optional first-frame `on_ready` hook, and
/// accepted close/quit state for headless [`Runtime<S>`]s.
pub(crate) struct HeadlessLifecycle<S: 'static> {
    pub(crate) on_close_request: Option<fn(&mut S, &mut Tx) -> CloseResponse>,
    pub(crate) on_quit_request: Option<QuitRequestHook<S>>,
    pub(crate) on_close: Option<fn(&mut S, &mut Tx)>,
    pub(crate) on_quit: Option<fn(&mut S, &mut Tx)>,
    pub(crate) on_quit_cleanup: Option<QuitCleanupHook<S>>,
    pub(crate) keep_visible_during_quit_cleanup: bool,
    pub(crate) cleanup_wake: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(crate) on_ready: Option<crate::app::OnWindow>,
    pub(crate) closed: bool,
    pub(crate) quit_reason: Option<QuitReason>,
    pub(crate) quit_cleanup: HeadlessQuitCleanup,
}

impl<S: 'static> Default for HeadlessLifecycle<S> {
    fn default() -> Self {
        Self {
            on_close_request: None,
            on_quit_request: None,
            on_close: None,
            on_quit: None,
            on_quit_cleanup: None,
            keep_visible_during_quit_cleanup: false,
            cleanup_wake: None,
            on_ready: None,
            closed: false,
            quit_reason: None,
            quit_cleanup: HeadlessQuitCleanup::Idle,
        }
    }
}

impl<S: 'static> Drop for HeadlessLifecycle<S> {
    fn drop(&mut self) {
        // Never run `on_quit_cleanup` on drop without an accepted quit; if a cleanup phase was
        // still active, close its barrier so late worker completions remain silent no-ops.
        self.quit_cleanup.close_barrier();
    }
}

/// Host-side implementation of headless close/quit/ready lifecycle operations, forwarded from
/// inherent `Runtime<S>` methods in `crate::runtime::api::host_ext`.
pub(crate) trait HeadlessLifecycleExt<S: 'static> {
    fn attach_headless_lifecycle(&mut self, lifecycle: HeadlessLifecycle<S>);
    fn window_closed(&self) -> bool;
    fn quitted(&self) -> bool;
    fn quit_reason(&self) -> Option<QuitReason>;
    fn quit_cleanup_status(&self) -> QuitCleanupStatus;
    fn request_close(&mut self) -> CloseResponse;
    fn request_quit(&mut self, reason: QuitReason) -> QuitResponse;
    fn headless_quit_cleanup_deadline(&self) -> Option<f64>;
    fn poll_headless_quit_cleanup(&mut self);
    fn run_headless_on_ready(&mut self);
}

trait HeadlessLifecyclePriv<S: 'static> {
    fn is_lent_secondary_window(&self) -> bool;
    fn is_headless_quit_cleanup_waiting(&self) -> bool;
    fn headless_lifecycle_mut(&mut self) -> &mut HeadlessLifecycle<S>;
    fn poll_headless_quit_cleanup_cold(&mut self);
    fn abort_headless_quit_cleanup_for_session_end(&mut self);
    fn run_headless_on_ready_cold(&mut self);
    fn finish_headless_quit_close_unscoped(&mut self);
    fn complete_headless_main_close(&mut self);
}

impl<S: 'static> HeadlessLifecycleExt<S> for Runtime<S> {
    /// Attaches the main window's close and quit hooks captured by
    /// [`App::headless_runtime`](crate::App::headless_runtime).
    fn attach_headless_lifecycle(&mut self, lifecycle: HeadlessLifecycle<S>) {
        self.hooks.headless_lifecycle = Some(Box::new(lifecycle));
    }

    /// Whether the main window's close has been accepted via [`Self::request_close`] (or closed as
    /// part of an accepted [`Self::request_quit`]).
    ///
    /// Returns `false` before close is accepted, while close requests are deferred with
    /// [`CloseResponse::Defer`], and while an accepted interactive quit is still waiting on
    /// [`App::on_quit_cleanup`](crate::App::on_quit_cleanup).
    fn window_closed(&self) -> bool {
        self.hooks.headless_lifecycle.as_deref().is_some_and(|l| l.closed)
    }

    /// Whether an application quit has been accepted via [`Self::request_quit`].
    ///
    /// Returns `false` before quit is accepted and while quit requests are deferred with
    /// [`QuitResponse::Defer`].
    fn quitted(&self) -> bool {
        self.hooks.headless_lifecycle.as_deref().is_some_and(|l| l.quit_reason.is_some())
    }

    /// The [`QuitReason`] accepted by [`Self::request_quit`], or `None` while the app is still
    /// running (including after deferred quit requests).
    fn quit_reason(&self) -> Option<QuitReason> {
        self.hooks.headless_lifecycle.as_deref().and_then(|l| l.quit_reason)
    }

    /// Current phase of [`App::on_quit_cleanup`](crate::App::on_quit_cleanup) on this headless
    /// runtime.
    ///
    /// Returns [`QuitCleanupStatus::Idle`] before an accepted interactive quit, after deferred
    /// quit requests, when no `on_quit_cleanup` hook is registered, or when
    /// [`QuitReason::SessionEnd`] skipped cleanup up front. Updated during [`Self::request_quit`]
    /// and on each [`Self::frame`] step against the virtual runtime clock.
    fn quit_cleanup_status(&self) -> QuitCleanupStatus {
        self.hooks
            .headless_lifecycle
            .as_deref()
            .map_or(QuitCleanupStatus::Idle, |l| l.quit_cleanup.status())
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
    /// Calling `request_close` after the main window is already closed—or while an accepted
    /// interactive [`App::on_quit_cleanup`](crate::App::on_quit_cleanup) phase is already
    /// waiting—returns [`CloseResponse::Close`] without running `on_close_request` or duplicating
    /// `on_close`. For secondary shared windows, call [`Self::request_close_window`] on the
    /// primary runtime instead; calling `request_close` on a secondary runtime lent to
    /// [`Self::with_window`] is a no-op returning [`CloseResponse::Defer`].
    fn request_close(&mut self) -> CloseResponse {
        if self.is_lent_secondary_window() {
            return CloseResponse::Defer;
        }
        self.drain_headless_shared_windows();
        if self.window_closed() || self.is_headless_quit_cleanup_waiting() {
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
    /// [`Tx::quit`] or [`Tx::relaunch`]), skips `on_quit`, `on_quit_cleanup`, and `on_close`,
    /// keeps open secondary windows open, leaves [`Self::quitted`] `false` and
    /// [`Self::quit_reason`] `None`, and returns [`QuitResponse::Defer`].
    ///
    /// When allowed—or when no quit-request hook is registered, or when the hook itself calls
    /// [`Tx::quit`] or [`Tx::relaunch`]—records [`Self::quitted`] as `true` and
    /// [`Self::quit_reason`] as `Some(reason)`, then runs [`App::on_quit`](crate::App::on_quit).
    /// When [`App::on_quit_cleanup`](crate::App::on_quit_cleanup) is registered and `reason` is
    /// not [`QuitReason::SessionEnd`], hides the main window unless
    /// [`App::keep_visible_during_quit_cleanup`](crate::App::keep_visible_during_quit_cleanup) is
    /// set, runs `on_quit_cleanup` once with a [`QuitCleanup`](crate::QuitCleanup) completion
    /// token, and tracks its timeout on the virtual runtime clock across [`Self::frame`] steps
    /// (observable via [`Self::quit_cleanup_status`] and [`Self::wake_deadline`]). Main and
    /// secondary window closes (`on_close`, bypassing `on_close_request`) run immediately if the
    /// token finishes synchronously, the timeout is zero, no cleanup hook is registered, or
    /// `reason` is [`QuitReason::SessionEnd`]; otherwise they wait until the token completes, the
    /// timeout expires, or a follow-up `request_quit(QuitReason::SessionEnd)` cuts cleanup short.
    ///
    /// Calling `request_quit` after a quit has already been accepted returns
    /// [`QuitResponse::Quit`] without re-running hooks or extending an active cleanup deadline
    /// (except [`QuitReason::SessionEnd`] arriving during an active wait, which cuts cleanup short
    /// and closes remaining windows immediately). Calling `request_quit` on a secondary runtime
    /// lent to [`Self::with_window`] is a no-op returning [`QuitResponse::Defer`].
    fn request_quit(&mut self, reason: QuitReason) -> QuitResponse {
        if self.is_lent_secondary_window() {
            return QuitResponse::Defer;
        }
        self.drain_headless_shared_windows();
        if self.quitted() {
            if reason.is_session_end() {
                self.abort_headless_quit_cleanup_for_session_end();
            }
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
        let (on_quit, cleanup_hook, keep_visible, cleanup_wake) = {
            let lifecycle = self.headless_lifecycle_mut();
            lifecycle.quit_reason = Some(reason);
            lifecycle.on_ready = None;
            let hook = lifecycle.on_quit_cleanup.take();
            (
                lifecycle.on_quit,
                if reason.is_session_end() { None } else { hook },
                lifecycle.keep_visible_during_quit_cleanup,
                lifecycle.cleanup_wake.clone(),
            )
        };
        self.close_headless_shared_window_queue();
        let Some(cleanup_hook) = cleanup_hook else {
            with_scoped_quit(ScopedQuit::Quitting(reason), || {
                if let Some(f) = on_quit {
                    self.update(f);
                }
                self.finish_headless_quit_close_unscoped();
            });
            return QuitResponse::Quit;
        };
        if !keep_visible && !self.window_closed() {
            self.in_turn_scope(|rt| {
                rt.cancel_popups();
                rt.set_live_visible(false);
            });
        }
        with_scoped_quit(ScopedQuit::Quitting(reason), || {
            if let Some(f) = on_quit {
                self.update(f);
            }
            let barrier = CleanupBarrier::new(1, cleanup_wake);
            let mut token = barrier.tokens(1).into_iter().next();
            let deadline = self.core().now_clock() + cleanup_hook.timeout.as_secs_f64();
            self.headless_lifecycle_mut().quit_cleanup = HeadlessQuitCleanup::Waiting {
                barrier,
                deadline,
            };
            self.update(|s, tx| {
                if let Some(cleanup) = token.take() {
                    (cleanup_hook.f)(s, cleanup, tx);
                }
            });
            let now = self.core().now_clock();
            if self
                .headless_lifecycle_mut()
                .quit_cleanup
                .step(HeadlessCleanupEvent::Poll { now })
                == Some(HeadlessCleanupEffect::FinishExit)
            {
                self.finish_headless_quit_close_unscoped();
            }
        });
        QuitResponse::Quit
    }

    /// Returns the active virtual-clock deadline for an in-progress headless
    /// [`App::on_quit_cleanup`](crate::App::on_quit_cleanup) phase, or `None` when idle/done.
    #[inline(always)]
    fn headless_quit_cleanup_deadline(&self) -> Option<f64> {
        self.hooks
            .headless_lifecycle
            .as_deref()
            .and_then(|l| l.quit_cleanup.deadline())
    }

    /// Fast inline guard polling an active headless
    /// [`App::on_quit_cleanup`](crate::App::on_quit_cleanup) barrier and virtual-clock timeout
    /// after each frame. Zero-cost when no cleanup wait is active.
    #[inline(always)]
    fn poll_headless_quit_cleanup(&mut self) {
        if self.is_headless_quit_cleanup_waiting() {
            self.poll_headless_quit_cleanup_cold();
        }
    }

    /// Fast inline guard running [`App::on_ready`](crate::App::on_ready) once after the first
    /// frame on runtimes built with
    /// [`App::headless_runtime_with_on_ready`](crate::App::headless_runtime_with_on_ready).
    /// Zero-cost when no `on_ready` hook is pending.
    #[inline(always)]
    fn run_headless_on_ready(&mut self) {
        if self.hooks.headless_lifecycle.as_deref().is_some_and(|l| l.on_ready.is_some()) {
            self.run_headless_on_ready_cold();
        }
    }
}

impl<S: 'static> HeadlessLifecyclePriv<S> for Runtime<S> {
    fn is_lent_secondary_window(&self) -> bool {
        self.hooks.shared_windows.as_deref().is_some_and(super::HeadlessSharedState::is_secondary)
    }

    fn is_headless_quit_cleanup_waiting(&self) -> bool {
        self.hooks
            .headless_lifecycle
            .as_deref()
            .is_some_and(|l| l.quit_cleanup.is_waiting())
    }

    fn headless_lifecycle_mut(&mut self) -> &mut HeadlessLifecycle<S> {
        self.hooks.headless_lifecycle.get_or_insert_with(Box::default)
    }

    #[cold]
    #[inline(never)]
    fn poll_headless_quit_cleanup_cold(&mut self) {
        let now = self.core().now_clock();
        let finish_reason = {
            let Some(lifecycle) = self.hooks.headless_lifecycle.as_deref_mut() else {
                return;
            };
            match lifecycle.quit_cleanup.step(HeadlessCleanupEvent::Poll { now }) {
                Some(HeadlessCleanupEffect::FinishExit) => {
                    Some(lifecycle.quit_reason.unwrap_or(QuitReason::User))
                }
                None => None,
            }
        };
        if let Some(reason) = finish_reason {
            with_scoped_quit(ScopedQuit::Quitting(reason), || {
                self.finish_headless_quit_close_unscoped();
            });
        }
    }

    #[cold]
    #[inline(never)]
    fn abort_headless_quit_cleanup_for_session_end(&mut self) {
        let aborted = {
            let Some(lifecycle) = self.hooks.headless_lifecycle.as_deref_mut() else {
                return;
            };
            if lifecycle.quit_cleanup.step(HeadlessCleanupEvent::SessionEnd)
                == Some(HeadlessCleanupEffect::FinishExit)
            {
                lifecycle.quit_reason = Some(QuitReason::SessionEnd);
                true
            } else {
                false
            }
        };
        if aborted {
            with_scoped_quit(ScopedQuit::Quitting(QuitReason::SessionEnd), || {
                self.finish_headless_quit_close_unscoped();
            });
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
            let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(self.core().panic_location_capture_enabled());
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

    fn finish_headless_quit_close_unscoped(&mut self) {
        if !self.window_closed() {
            self.complete_headless_main_close();
        }
        self.close_all_secondary_windows();
    }

    fn complete_headless_main_close(&mut self) {
        let on_close = {
            let lifecycle = self.headless_lifecycle_mut();
            lifecycle.closed = true;
            lifecycle.on_ready = None;
            lifecycle.on_close
        };
        self.close_headless_shared_window_queue();
        if let Some(f) = on_close {
            self.update(f);
        }
        self.in_turn_scope(|rt| {
            rt.keys_lost();
            rt.cancel_popups();
            rt.cancel_file_dialogs();
            rt.cancel_shares();
            rt.cancel_user_presence();
            rt.cancel_pointer();
            rt.set_live_visible(false);
        });
    }
}

#[cfg(test)]
#[path = "headless_on_ready_tests.rs"]
mod on_ready_tests;
#[cfg(test)]
#[path = "headless_quit_cleanup_tests.rs"]
mod quit_cleanup_tests;
