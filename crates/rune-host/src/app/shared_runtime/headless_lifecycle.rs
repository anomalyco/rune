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
use crate::app::{QuitCleanupHook, QuitKeyHook, QuitRequestHook};
use crate::el::Shell;
use crate::quit::cleanup::CleanupBarrier;
use crate::quit::{ScopedQuit, with_scoped_quit};
use crate::runtime::Runtime;
use crate::runtime::driver::HeadlessLifecycleDriver;
use crate::{CloseResponse, QuitCleanupStatus, QuitKeyEvent, QuitKeyResponse, QuitReason, QuitResponse, Tx};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum HeadlessCleanupOutcome {
    Completed,
    TimedOut,
    SessionEnd,
}

impl HeadlessCleanupOutcome {
    #[doc(hidden)] pub const fn status(self) -> QuitCleanupStatus {
        match self {
            Self::Completed => QuitCleanupStatus::Completed,
            Self::TimedOut => QuitCleanupStatus::TimedOut,
            Self::SessionEnd => QuitCleanupStatus::SessionEnd,
        }
    }
}

#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub enum HeadlessCleanupEvent {
    Poll { now: f64 },
    SessionEnd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum HeadlessCleanupEffect {
    FinishExit,
}

/// Explicit state machine tracking an active or finished headless [`App::on_quit_cleanup`] phase.
#[derive(Default)]
#[doc(hidden)] pub enum HeadlessQuitCleanup {
    #[default]
    Idle,
    Waiting {
        barrier: Arc<CleanupBarrier>,
        deadline: f64,
    },
    Done(HeadlessCleanupOutcome),
}

impl HeadlessQuitCleanup {
    #[doc(hidden)] pub fn status(&self) -> QuitCleanupStatus {
        match self {
            Self::Idle => QuitCleanupStatus::Idle,
            Self::Waiting { .. } => QuitCleanupStatus::Waiting,
            Self::Done(outcome) => outcome.status(),
        }
    }

    fn is_waiting(&self) -> bool {
        matches!(self, Self::Waiting { .. })
    }

    #[doc(hidden)] pub fn deadline(&self) -> Option<f64> {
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
#[doc(hidden)] pub struct HeadlessLifecycle<S: 'static> {
    #[doc(hidden)] pub on_close_request: Option<fn(&mut S, &mut Tx) -> CloseResponse>,
    #[doc(hidden)] pub on_quit_request: Option<QuitRequestHook<S>>,
    #[doc(hidden)] pub on_quit_key: Option<QuitKeyHook<S>>,
    #[doc(hidden)] pub on_close: Option<fn(&mut S, &mut Tx)>,
    #[doc(hidden)] pub on_quit: Option<fn(&mut S, &mut Tx)>,
    #[doc(hidden)] pub on_quit_cleanup: Option<QuitCleanupHook<S>>,
    #[doc(hidden)] pub keep_visible_during_quit_cleanup: bool,
    #[doc(hidden)] pub cleanup_wake: Option<Arc<dyn Fn() + Send + Sync>>,
    #[doc(hidden)] pub on_ready: Option<crate::app::OnWindow>,
    #[doc(hidden)] pub closed: bool,
    #[doc(hidden)] pub quit_reason: Option<QuitReason>,
    #[doc(hidden)] pub quit_cleanup: HeadlessQuitCleanup,
}

impl<S: 'static> Default for HeadlessLifecycle<S> {
    fn default() -> Self {
        Self {
            on_close_request: None,
            on_quit_request: None,
            on_quit_key: None,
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

impl<S: 'static> HeadlessLifecycleDriver<S> for HeadlessLifecycle<S> {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn window_closed(&self) -> bool {
        self.closed
    }

    fn quitted(&self) -> bool {
        self.quit_reason.is_some()
    }

    fn quit_reason(&self) -> Option<QuitReason> {
        self.quit_reason
    }

    fn quit_cleanup_status(&self) -> QuitCleanupStatus {
        self.quit_cleanup.status()
    }

    fn has_on_ready(&self) -> bool {
        self.on_ready.is_some()
    }

    fn quit_cleanup_deadline(&self) -> Option<f64> {
        self.quit_cleanup.deadline()
    }

    fn request_close(self: Box<Self>, rt: &mut Runtime<S>) -> CloseResponse {
        rt.hooks.headless_lifecycle = Some(self);
        HeadlessLifecycleExt::request_close(rt)
    }

    fn request_quit(self: Box<Self>, rt: &mut Runtime<S>, reason: QuitReason) -> QuitResponse {
        rt.hooks.headless_lifecycle = Some(self);
        HeadlessLifecycleExt::request_quit(rt, reason)
    }

    fn quit_key(self: Box<Self>, rt: &mut Runtime<S>, event: QuitKeyEvent) -> QuitKeyResponse {
        rt.hooks.headless_lifecycle = Some(self);
        HeadlessLifecycleExt::quit_key(rt, event)
    }

    fn poll_quit_cleanup(self: Box<Self>, rt: &mut Runtime<S>) {
        let waiting = self.quit_cleanup.is_waiting();
        rt.hooks.headless_lifecycle = Some(self);
        if waiting {
            rt.poll_headless_quit_cleanup_cold();
        }
    }

    fn run_on_ready(self: Box<Self>, rt: &mut Runtime<S>) {
        let has_ready = self.on_ready.is_some();
        rt.hooks.headless_lifecycle = Some(self);
        if has_ready {
            rt.run_headless_on_ready_cold();
        }
    }
}

/// Host-side implementation of headless close/quit/ready lifecycle operations, dispatched through
/// [`HeadlessLifecycleDriver<S>`] from `crate::runtime::api::host_ext`.
#[doc(hidden)] pub trait HeadlessLifecycleExt<S: 'static> {
    fn request_close(&mut self) -> CloseResponse;
    fn request_quit(&mut self, reason: QuitReason) -> QuitResponse;
    fn quit_key(&mut self, event: QuitKeyEvent) -> QuitKeyResponse;
}

#[doc(hidden)] pub trait HeadlessLifecyclePriv<S: 'static> {
    fn is_lent_secondary_window(&self) -> bool;
    fn is_headless_quit_cleanup_waiting(&self) -> bool;
    fn lifecycle_ref(&self) -> Option<&HeadlessLifecycle<S>>;
    fn lifecycle_mut(&mut self) -> Option<&mut HeadlessLifecycle<S>>;
    fn headless_lifecycle_mut(&mut self) -> &mut HeadlessLifecycle<S>;
    fn poll_headless_quit_cleanup_cold(&mut self);
    fn abort_headless_quit_cleanup_for_session_end(&mut self);
    fn run_headless_on_ready_cold(&mut self);
    fn finish_headless_quit_close_unscoped(&mut self);
    fn complete_headless_main_close(&mut self);
}

impl<S: 'static> HeadlessLifecycleExt<S> for Runtime<S> {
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
        let on_close_request = self.lifecycle_ref().and_then(|l| l.on_close_request);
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
    fn quit_key(&mut self, event: QuitKeyEvent) -> QuitKeyResponse {
        if self.is_lent_secondary_window() || self.quitted() {
            return QuitKeyResponse::PassThrough;
        }
        let Some(hook) = self.lifecycle_ref().and_then(|l| l.on_quit_key) else {
            return QuitKeyResponse::PassThrough;
        };
        let mut decision = QuitKeyResponse::PassThrough;
        self.update(|s, tx| {
            decision = hook(s, event, tx);
        });
        self.schedule_pending_wakes();
        decision
    }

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
        let on_quit_request = self.lifecycle_ref().and_then(|l| l.on_quit_request);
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
}

impl<S: 'static> HeadlessLifecyclePriv<S> for Runtime<S> {
    fn is_lent_secondary_window(&self) -> bool {
        self.hooks.shared_windows.as_deref().is_some_and(|s| s.is_secondary())
    }

    fn is_headless_quit_cleanup_waiting(&self) -> bool {
        self.lifecycle_ref().is_some_and(|l| l.quit_cleanup.is_waiting())
    }

    fn lifecycle_ref(&self) -> Option<&HeadlessLifecycle<S>> {
        self.hooks
            .headless_lifecycle
            .as_deref()
            .and_then(|d| d.as_any().downcast_ref::<HeadlessLifecycle<S>>())
    }

    fn lifecycle_mut(&mut self) -> Option<&mut HeadlessLifecycle<S>> {
        self.hooks
            .headless_lifecycle
            .as_deref_mut()
            .and_then(|d| d.as_any_mut().downcast_mut::<HeadlessLifecycle<S>>())
    }

    fn headless_lifecycle_mut(&mut self) -> &mut HeadlessLifecycle<S> {
        if self.hooks.headless_lifecycle.is_none() {
            self.hooks.headless_lifecycle = Some(Box::<HeadlessLifecycle<S>>::default());
        }
        self.lifecycle_mut().expect("HeadlessLifecycle driver mismatch")
    }

    #[cold]
    #[inline(never)]
    fn poll_headless_quit_cleanup_cold(&mut self) {
        let now = self.core().now_clock();
        let finish_reason = {
            let Some(lifecycle) = self.lifecycle_mut() else {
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
            let Some(lifecycle) = self.lifecycle_mut() else {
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
        let Some(lifecycle) = self.lifecycle_mut() else {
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
