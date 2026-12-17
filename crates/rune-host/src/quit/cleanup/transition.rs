//! Pure state machine of the interactive quit cleanup phase: [`CleanupState`] stepped by
//! [`CleanupEvent`] into [`CleanupEffect`]s.

use std::time::Duration;

use crate::machine::{Attempt, Effects, Seq};
use crate::quit::{After, QuitReason};
use crate::time::Instant;

/// Upper-bound fallback when `now.checked_add(timeout)` overflows (for example `Duration::MAX`).
const MAX_FALLBACK_TIMEOUT: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// Computes a monotonic deadline without panicking or expiring early on extreme durations.
#[doc(hidden)] pub fn compute_deadline(now: Instant, timeout: Duration) -> Instant {
    now.checked_add(timeout)
        .or_else(|| now.checked_add(MAX_FALLBACK_TIMEOUT))
        .unwrap_or(now)
}

/// How an interactive quit cleanup phase concluded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum CleanupOutcome {
    /// Every registered cleanup token finished or dropped before the deadline.
    Completed,
    /// The shared cleanup deadline expired with at least one token still outstanding.
    TimedOut,
    /// An OS session end (`QuitReason::SessionEnd`) or loop teardown cut cleanup short.
    SessionEnd,
}

/// Explicit phase of the quit cleanup state machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum CleanupState {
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
    #[doc(hidden)] pub const fn is_active(self) -> bool {
        matches!(self, Self::Starting { .. } | Self::Waiting { .. })
    }

    /// The active shared deadline while in [`Self::Waiting`], or `None` otherwise.
    #[doc(hidden)] pub const fn deadline(self) -> Option<Instant> {
        match self {
            Self::Waiting { deadline, .. } => Some(deadline),
            Self::Idle | Self::Starting { .. } | Self::Done { .. } => None,
        }
    }

    /// Final outcome once the cleanup phase has ended.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub const fn outcome(self) -> Option<CleanupOutcome> {
        match self {
            Self::Done { outcome, .. } => Some(outcome),
            Self::Idle | Self::Starting { .. } | Self::Waiting { .. } => None,
        }
    }
}

/// Inputs to [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum CleanupEvent {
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
#[doc(hidden)] pub enum CleanupEffect {
    /// Run `on_quit` once (if owed) and each registered `on_quit_cleanup` hook once with its
    /// [`QuitCleanup`](crate::QuitCleanup) token for `attempt`.
    DispatchHooks { attempt: Attempt },
    /// Keep the event loop awake at least until `deadline` (`ControlFlow::WaitUntil`).
    ArmDeadline { deadline: Instant },
    /// Close the active [`CleanupBarrier`](super::CleanupBarrier) so late token completions become silent no-ops.
    CloseBarrier,
    /// Hide any kept-visible windows, optionally terminate remaining open windows, and exit.
    ExitNow { after: After, terminate_open: bool },
}

/// Pure transition function for the interactive quit cleanup phase.
#[doc(hidden)] pub fn step(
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
                after: prev_after, ..
            }
            | Waiting {
                after: prev_after, ..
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
                return finish(state, CleanupOutcome::SessionEnd, merged_after, true);
            }
            // Re-entrant quit: keep the phase, attempt and deadline; merge `after` and
            // `terminate_open`.
            if let Starting {
                after: a,
                terminate_open: t,
                ..
            }
            | Waiting {
                after: a,
                terminate_open: t,
                ..
            } = state
            {
                *a = merged_after;
                *t |= terminate_open;
            }
            Effects::none()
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
                finish(state, CleanupOutcome::Completed, after, terminate_open)
            } else if now >= deadline {
                finish(state, CleanupOutcome::TimedOut, after, terminate_open)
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
        ) => finish(state, CleanupOutcome::Completed, after, terminate_open),
        (_, CheckTokens { .. }) => Effects::none(),
        (
            Waiting {
                deadline,
                after,
                terminate_open,
                ..
            },
            Tick { now },
        ) if now >= deadline => finish(state, CleanupOutcome::TimedOut, after, terminate_open),
        (_, Tick { .. }) => Effects::none(),
        (Starting { after, .. } | Waiting { after, .. }, SessionEnd) => {
            finish(state, CleanupOutcome::SessionEnd, after, true)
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

/// Ends the cleanup phase with `outcome`: closes the barrier and exits.
fn finish(
    state: &mut CleanupState,
    outcome: CleanupOutcome,
    after: After,
    terminate_open: bool,
) -> Effects<CleanupEffect> {
    *state = CleanupState::Done { outcome, after };
    Effects::two(
        CleanupEffect::CloseBarrier,
        CleanupEffect::ExitNow {
            after,
            terminate_open,
        },
    )
}
