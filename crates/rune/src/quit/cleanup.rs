//! Bounded background cleanup phase for accepted interactive quits
//! (`App::on_quit_cleanup`, `WindowSpec::on_quit_cleanup`, [`QuitCleanup`]).
//!
//! When an interactive quit begins (`Tx::quit`, `AppHandle::quit`, an accepted
//! `App::on_quit_request`, or closing the last main window without `keep_running`), Rune runs
//! synchronous `on_quit` hooks first and then hands each registered `on_quit_cleanup` hook a
//! [`QuitCleanup`] completion token backed by one shared [`CleanupBarrier`]. The event loop stays
//! alive until every token completes (via [`QuitCleanup::finish`] or `Drop`), the single shared
//! deadline expires, or an OS session end (`QuitReason::SessionEnd`) cuts the wait short.
//!
//! When no `on_quit_cleanup` hooks are registered—or the quit is `QuitReason::SessionEnd`—quit
//! stays synchronous with zero delay.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Shared barrier tracking outstanding [`QuitCleanup`] tokens for a single quit attempt.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct CleanupBarrier {
    remaining: AtomicUsize,
    closed: AtomicBool,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl CleanupBarrier {
    /// Creates a barrier expecting `count` token completions, firing `wake` once when the last
    /// token finishes before [`Self::close`] is called.
    pub(crate) fn new(count: usize, wake: Option<Arc<dyn Fn() + Send + Sync>>) -> Arc<Self> {
        Arc::new(Self {
            remaining: AtomicUsize::new(count),
            closed: AtomicBool::new(count == 0),
            wake,
        })
    }

    /// Creates `count` linear [`QuitCleanup`] tokens attached to this barrier.
    pub(crate) fn tokens(self: &Arc<Self>, count: usize) -> Vec<QuitCleanup> {
        (0..count)
            .map(|_| QuitCleanup {
                inner: Some(Arc::clone(self)),
            })
            .collect()
    }

    /// Records one token completion, invoking the event-loop waker once if it was the last
    /// outstanding token and the barrier has not been closed by deadline expiry or session end.
    pub(crate) fn complete_one(&self) {
        let prev = self.remaining.fetch_sub(1, Ordering::AcqRel);
        debug_assert!(prev > 0, "QuitCleanup token completed more than once");
        if prev == 1
            && !self.closed.swap(true, Ordering::AcqRel)
            && let Some(wake) = &self.wake
        {
            wake();
        }
    }

    /// Closes the barrier so any subsequent late token completions become silent no-ops.
    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }

    /// Number of [`QuitCleanup`] tokens not yet finished or dropped.
    pub(crate) fn remaining(&self) -> usize {
        self.remaining.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

/// Completion token handed to [`App::on_quit_cleanup`](crate::App::on_quit_cleanup) and
/// [`WindowSpec::on_quit_cleanup`](crate::WindowSpec::on_quit_cleanup).
///
/// Move this token onto a worker thread or background task performing shutdown work (finishing
/// recordings, cancelling transfers, signing out of remote sessions). Call [`Self::finish`] or
/// drop the token (including on early return or during a worker panic unwind) when the work is
/// done; once every registered cleanup hook's token has completed, Rune wakes the event loop
/// immediately and exits without waiting for the remaining timeout.
///
/// Completing or dropping a token after the cleanup deadline has expired or after an OS session
/// end (`QuitReason::SessionEnd`) has cut cleanup short is a safe no-op.
pub struct QuitCleanup {
    inner: Option<Arc<CleanupBarrier>>,
}

impl QuitCleanup {
    /// Signals that this hook's background quit cleanup work has finished.
    ///
    /// Equivalent to dropping the token, and explicit at call sites. Safe to call from any thread;
    /// a harmless no-op if the cleanup deadline already expired or an OS session end already ended
    /// the wait.
    pub fn finish(mut self) {
        self.complete();
    }

    fn complete(&mut self) {
        if let Some(barrier) = self.inner.take() {
            barrier.complete_one();
        }
    }
}

impl Drop for QuitCleanup {
    fn drop(&mut self) {
        self.complete();
    }
}

impl fmt::Debug for QuitCleanup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuitCleanup")
            .field("pending", &self.inner.is_some())
            .finish()
    }
}

/// Phase of [`App::on_quit_cleanup`](crate::App::on_quit_cleanup) observed on a headless
/// [`Runtime`](crate::Runtime) via
/// [`Runtime::quit_cleanup_status`](crate::Runtime::quit_cleanup_status).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum QuitCleanupStatus {
    /// No quit cleanup phase has started (the app is still running, quit was deferred, no
    /// `on_quit_cleanup` hook was registered, or
    /// [`QuitReason::SessionEnd`](crate::QuitReason::SessionEnd) skipped cleanup up front).
    #[default]
    Idle,
    /// `on_quit_cleanup` ran and its [`QuitCleanup`] token is still outstanding before the
    /// configured timeout expires on the runtime clock.
    Waiting,
    /// The [`QuitCleanup`] token finished (via [`QuitCleanup::finish`] or `Drop`) before the
    /// timeout expired.
    Completed,
    /// The configured `on_quit_cleanup` timeout expired on the runtime clock before the
    /// [`QuitCleanup`] token completed.
    TimedOut,
    /// An in-progress interactive cleanup phase was cut short by
    /// [`QuitReason::SessionEnd`](crate::QuitReason::SessionEnd).
    SessionEnd,
}

#[cfg(not(target_arch = "wasm32"))]
mod desktop {
    use std::sync::{Arc, Mutex};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    use crate::machine::{Attempt, Effects, Seq};
    use crate::time::Instant;
    use super::super::{After, QuitReason};
    use super::CleanupBarrier;

    /// Upper-bound fallback when `now.checked_add(timeout)` overflows (for example `Duration::MAX`).
    const MAX_FALLBACK_TIMEOUT: Duration = Duration::from_secs(365 * 24 * 60 * 60);

    /// Computes a monotonic deadline without panicking or expiring early on extreme durations.
    pub(crate) fn compute_deadline(now: Instant, timeout: Duration) -> Instant {
        now.checked_add(timeout)
            .or_else(|| now.checked_add(MAX_FALLBACK_TIMEOUT))
            .unwrap_or(now)
    }

    /// How an interactive quit cleanup phase concluded.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum CleanupOutcome {
        /// Every registered cleanup token finished or dropped before the deadline.
        Completed,
        /// The shared cleanup deadline expired with at least one token still outstanding.
        TimedOut,
        /// An OS session end (`QuitReason::SessionEnd`) or loop teardown cut cleanup short.
        SessionEnd,
    }

    /// Explicit phase of the quit cleanup state machine.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) enum CleanupState {
        /// No interactive quit cleanup phase has started.
        #[default]
        Idle,
        /// Synchronous `on_quit` and `on_quit_cleanup` dispatch is in progress for `attempt`.
        /// Re-entrant quit requests merge `after` without re-running hooks or shifting `deadline`.
        Starting {
            attempt: Attempt,
            deadline: Instant,
            after: After,
            terminate_open: bool,
        },
        /// All cleanup hooks ran once; waiting for remaining tokens, `deadline`, or `SessionEnd`.
        Waiting {
            attempt: Attempt,
            deadline: Instant,
            after: After,
            terminate_open: bool,
        },
        /// Cleanup ended; exit is in progress. Late events and duplicate quits are no-ops.
        Done {
            outcome: CleanupOutcome,
            after: After,
        },
    }

    impl CleanupState {
        /// `true` while hooks are dispatching or the event loop is waiting on cleanup tokens.
        pub(crate) const fn is_active(self) -> bool {
            matches!(self, Self::Starting { .. } | Self::Waiting { .. })
        }

        /// The active shared deadline while in [`Self::Waiting`], or `None` otherwise.
        pub(crate) const fn deadline(self) -> Option<Instant> {
            match self {
                Self::Waiting { deadline, .. } => Some(deadline),
                Self::Idle | Self::Starting { .. } | Self::Done { .. } => None,
            }
        }

        /// Final outcome once the cleanup phase has ended.
        #[cfg(test)]
        pub(crate) const fn outcome(self) -> Option<CleanupOutcome> {
            match self {
                Self::Done { outcome, .. } => Some(outcome),
                Self::Idle | Self::Starting { .. } | Self::Waiting { .. } => None,
            }
        }
    }

    /// Inputs to [`step`].
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum CleanupEvent {
        /// Request to enter the cleanup phase for an accepted quit.
        Start {
            hook_count: usize,
            timeout: Duration,
            reason: QuitReason,
            after: After,
            terminate_open: bool,
            now: Instant,
        },
        /// All registered `on_quit_cleanup` hooks finished running synchronously for `attempt`.
        HooksDispatched {
            attempt: Attempt,
            remaining: usize,
            now: Instant,
        },
        /// Re-check the barrier's remaining token count after a wake.
        CheckTokens { remaining: usize },
        /// Event loop clock reached `now`.
        Tick { now: Instant },
        /// OS session end (`QuitReason::SessionEnd`) arrived.
        SessionEnd,
        /// Event loop entered `Windows::exiting`.
        Exiting,
    }

    /// Side effects returned by [`step`].
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum CleanupEffect {
        /// Run `on_quit` once (if owed) and each registered `on_quit_cleanup` hook once with its
        /// [`super::QuitCleanup`] token for `attempt`.
        DispatchHooks { attempt: Attempt },
        /// Keep the event loop awake at least until `deadline` (`ControlFlow::WaitUntil`).
        ArmDeadline { deadline: Instant },
        /// Close the active [`CleanupBarrier`] so late token completions become silent no-ops.
        CloseBarrier,
        /// Hide any kept-visible windows, optionally terminate remaining open windows, and exit.
        ExitNow { after: After, terminate_open: bool },
    }

    /// Pure transition function for the interactive quit cleanup phase.
    pub(crate) fn step(
        state: &mut CleanupState,
        attempts: &mut Seq,
        event: CleanupEvent,
    ) -> Effects<CleanupEffect> {
        use CleanupEffect::*;
        use CleanupEvent::*;
        use CleanupState::*;

        match (*state, event) {
            (
                Idle,
                Start {
                    hook_count,
                    timeout,
                    reason,
                    after,
                    terminate_open,
                    now,
                },
            ) => {
                if hook_count == 0 || reason.is_session_end() {
                    return Effects::one(ExitNow {
                        after,
                        terminate_open,
                    });
                }
                let attempt = attempts.next();
                let deadline = compute_deadline(now, timeout);
                *state = Starting {
                    attempt,
                    deadline,
                    after,
                    terminate_open,
                };
                Effects::one(DispatchHooks { attempt })
            }
            (
                Starting {
                    attempt,
                    deadline,
                    after: prev_after,
                    terminate_open: prev_term,
                },
                Start {
                    reason,
                    after,
                    terminate_open,
                    ..
                },
            ) => {
                let merged_after = prev_after.max(after);
                if reason.is_session_end() {
                    *state = Done {
                        outcome: CleanupOutcome::SessionEnd,
                        after: merged_after,
                    };
                    Effects::two(
                        CloseBarrier,
                        ExitNow {
                            after: merged_after,
                            terminate_open: true,
                        },
                    )
                } else {
                    *state = Starting {
                        attempt,
                        deadline,
                        after: merged_after,
                        terminate_open: prev_term || terminate_open,
                    };
                    Effects::none()
                }
            }
            (
                Waiting {
                    attempt,
                    deadline,
                    after: prev_after,
                    terminate_open: prev_term,
                },
                Start {
                    reason,
                    after,
                    terminate_open,
                    ..
                },
            ) => {
                let merged_after = prev_after.max(after);
                if reason.is_session_end() {
                    *state = Done {
                        outcome: CleanupOutcome::SessionEnd,
                        after: merged_after,
                    };
                    Effects::two(
                        CloseBarrier,
                        ExitNow {
                            after: merged_after,
                            terminate_open: true,
                        },
                    )
                } else {
                    *state = Waiting {
                        attempt,
                        deadline,
                        after: merged_after,
                        terminate_open: prev_term || terminate_open,
                    };
                    Effects::none()
                }
            }
            (
                Done {
                    outcome,
                    after: prev_after,
                },
                Start { after, .. },
            ) => {
                *state = Done {
                    outcome,
                    after: prev_after.max(after),
                };
                Effects::none()
            }
            (
                Starting {
                    attempt,
                    deadline,
                    after,
                    terminate_open,
                },
                HooksDispatched {
                    attempt: got,
                    remaining,
                    now,
                },
            ) if got == attempt => {
                if remaining == 0 {
                    *state = Done {
                        outcome: CleanupOutcome::Completed,
                        after,
                    };
                    Effects::two(
                        CloseBarrier,
                        ExitNow {
                            after,
                            terminate_open,
                        },
                    )
                } else if now >= deadline {
                    *state = Done {
                        outcome: CleanupOutcome::TimedOut,
                        after,
                    };
                    Effects::two(
                        CloseBarrier,
                        ExitNow {
                            after,
                            terminate_open,
                        },
                    )
                } else {
                    *state = Waiting {
                        attempt,
                        deadline,
                        after,
                        terminate_open,
                    };
                    Effects::one(ArmDeadline { deadline })
                }
            }
            (_, HooksDispatched { .. }) => Effects::none(),
            (
                Waiting {
                    after,
                    terminate_open,
                    ..
                },
                CheckTokens { remaining: 0 },
            ) => {
                *state = Done {
                    outcome: CleanupOutcome::Completed,
                    after,
                };
                Effects::two(
                    CloseBarrier,
                    ExitNow {
                        after,
                        terminate_open,
                    },
                )
            }
            (_, CheckTokens { .. }) => Effects::none(),
            (
                Waiting {
                    deadline,
                    after,
                    terminate_open,
                    ..
                },
                Tick { now },
            ) if now >= deadline => {
                *state = Done {
                    outcome: CleanupOutcome::TimedOut,
                    after,
                };
                Effects::two(
                    CloseBarrier,
                    ExitNow {
                        after,
                        terminate_open,
                    },
                )
            }
            (_, Tick { .. }) => Effects::none(),
            (Starting { after, .. } | Waiting { after, .. }, SessionEnd) => {
                *state = Done {
                    outcome: CleanupOutcome::SessionEnd,
                    after,
                };
                Effects::two(
                    CloseBarrier,
                    ExitNow {
                        after,
                        terminate_open: true,
                    },
                )
            }
            (Idle | Done { .. }, SessionEnd) => Effects::none(),
            (Starting { after, .. } | Waiting { after, .. }, Exiting) => {
                *state = Done {
                    outcome: CleanupOutcome::SessionEnd,
                    after,
                };
                Effects::one(CloseBarrier)
            }
            (Idle | Done { .. }, Exiting) => Effects::none(),
        }
    }

    /// Per-event-loop owner pairing [`CleanupState`] with its attempt sequence and active
    /// [`CleanupBarrier`].
    #[derive(Default)]
    pub(crate) struct CleanupDriver {
        pub(crate) state: CleanupState,
        attempts: Seq,
        barrier: Option<Arc<CleanupBarrier>>,
        sync_global: bool,
    }

    impl CleanupDriver {
        /// Creates a driver bound to the process-wide `ACTIVE` atomic used by `Host` and
        /// `quit::request`. Tests construct `CleanupDriver::default()` to remain isolated.
        pub(crate) fn for_process() -> Self {
            Self {
                state: CleanupState::Idle,
                attempts: Seq::default(),
                barrier: None,
                sync_global: true,
            }
        }

        pub(crate) fn is_active(&self) -> bool {
            self.state.is_active()
        }

        pub(crate) fn deadline(&self) -> Option<Instant> {
            self.state.deadline()
        }

        pub(crate) fn remaining(&self) -> usize {
            self.barrier.as_ref().map_or(0, |b| b.remaining())
        }

        pub(crate) fn set_barrier(&mut self, barrier: Arc<CleanupBarrier>) {
            self.barrier = Some(barrier);
        }

        pub(crate) fn close_barrier(&mut self) {
            if let Some(barrier) = self.barrier.take() {
                barrier.close();
            }
        }

        pub(crate) fn send(&mut self, event: CleanupEvent) -> Effects<CleanupEffect> {
            let effects = step(&mut self.state, &mut self.attempts, event);
            if self.sync_global {
                ACTIVE.store(self.state.is_active(), Ordering::Release);
            }
            effects
        }

        /// Polls both token completion and deadline expiration at `now`.
        pub(crate) fn poll(&mut self, now: Instant) -> Effects<CleanupEffect> {
            if !self.state.is_active() {
                return Effects::none();
            }
            let remaining = self.remaining();
            let effects = self.send(CleanupEvent::CheckTokens { remaining });
            if !effects.is_empty() {
                return effects;
            }
            self.send(CleanupEvent::Tick { now })
        }

        /// Cuts an in-progress cleanup phase short because `Windows::exiting` began.
        pub(crate) fn on_exiting(&mut self) {
            for effect in self.send(CleanupEvent::Exiting) {
                if effect == CleanupEffect::CloseBarrier {
                    self.close_barrier();
                }
            }
            if self.sync_global {
                reset_globals();
            }
        }
    }

    impl Drop for CleanupDriver {
        fn drop(&mut self) {
            self.close_barrier();
            if self.sync_global {
                ACTIVE.store(false, Ordering::Release);
            }
        }
    }

    /// Pending interactive quit queued by a single `Host` or overlay to be processed across all
    /// hosts by `Windows::cleanup` (or `Windows::quit_request`) in the same turn.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) struct PendingQuit {
        pub(crate) after: After,
        pub(crate) reason: QuitReason,
        pub(crate) terminate_open: bool,
    }

    static HAS_HOOKS: AtomicBool = AtomicBool::new(false);
    static LIVE_MAIN_HOSTS: AtomicUsize = AtomicUsize::new(0);
    static ACTIVE: AtomicBool = AtomicBool::new(false);
    static HAS_PENDING_QUIT: AtomicBool = AtomicBool::new(false);
    static PENDING_QUIT: Mutex<Option<PendingQuit>> = Mutex::new(None);

    /// Updates cached global hook presence and live main-host count from `Windows`.
    pub(crate) fn set_hook_state(has_cleanup_hooks: bool, live_main_hosts: usize) {
        HAS_HOOKS.store(has_cleanup_hooks, Ordering::Release);
        LIVE_MAIN_HOSTS.store(live_main_hosts, Ordering::Release);
    }

    /// Decrements the cached live main-host count immediately when a `keeps_loop` host finishes
    /// mid-turn so a second close in the same turn sees whether it is now the last main window.
    pub(crate) fn on_main_host_finished() {
        let mut cur = LIVE_MAIN_HOSTS.load(Ordering::Acquire);
        while cur > 0 {
            match LIVE_MAIN_HOSTS.compare_exchange_weak(
                cur,
                cur - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(next) => cur = next,
            }
        }
    }

    /// `true` when at least one live non-finished host has `App::on_quit_cleanup` registered.
    pub(crate) fn has_hooks() -> bool {
        HAS_HOOKS.load(Ordering::Acquire)
    }

    /// `true` while an interactive quit cleanup phase is dispatching or waiting for tokens.
    pub(crate) fn is_active() -> bool {
        ACTIVE.load(Ordering::Acquire)
    }

    /// `true` when closing a single live main window now will end the app with cleanup hooks
    /// registered, so an opted-in window should defer hiding/destroying itself.
    pub(crate) fn should_hold_last_window_visible() -> bool {
        has_hooks() && LIVE_MAIN_HOSTS.load(Ordering::Acquire) == 1
    }

    /// Records a pending interactive quit to be started across all hosts in the same loop turn.
    pub(crate) fn queue_pending_quit(after: After, reason: QuitReason, terminate_open: bool) {
        let mut slot = PENDING_QUIT.lock().unwrap_or_else(|e| e.into_inner());
        *slot = Some(match *slot {
            Some(prev) => PendingQuit {
                after: prev.after.max(after),
                reason: prev.reason.merge(reason),
                terminate_open: prev.terminate_open || terminate_open,
            },
            None => PendingQuit {
                after,
                reason,
                terminate_open,
            },
        });
        HAS_PENDING_QUIT.store(true, Ordering::Release);
    }

    /// Lock-free check for whether a host or overlay queued an interactive quit this turn.
    pub(crate) fn has_pending_quit() -> bool {
        HAS_PENDING_QUIT.load(Ordering::Acquire)
    }

    /// Takes and clears the pending interactive quit, if any.
    pub(crate) fn take_pending_quit() -> Option<PendingQuit> {
        if !HAS_PENDING_QUIT.swap(false, Ordering::AcqRel) {
            return None;
        }
        PENDING_QUIT.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// Clears all process-wide cleanup coordination state on exit.
    pub(crate) fn reset_globals() {
        HAS_HOOKS.store(false, Ordering::Release);
        LIVE_MAIN_HOSTS.store(0, Ordering::Release);
        ACTIVE.store(false, Ordering::Release);
        HAS_PENDING_QUIT.store(false, Ordering::Release);
        *PENDING_QUIT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use desktop::*;

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "cleanup_tests.rs"]
mod tests;