//! Pure state machine for a pending OS-initiated application quit request (macOS
//! `applicationShouldTerminate:` returning `NSTerminateLater`).
//!
//! Keeps pending hook dispatch, the synchronously captured [`QuitReason`], queued replies,
//! re-entrancy deferral (`Loop::Handling`), and programmatic-quit overrides in one explicit state
//! enum so the native reply is sent at most once and never while a winit handler holds its
//! mutable borrow.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::machine::Effects;
use super::{Loop, QuitReason};

/// The reply decision scheduled for `replyToApplicationShouldTerminate:`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReplyDecision {
    /// Reply YES and start quitting with the captured reason.
    Allow(QuitReason),
    /// Reply NO and keep the application running.
    Defer,
}

impl ReplyDecision {
    pub(crate) const fn reason(self) -> Option<QuitReason> {
        match self {
            Self::Allow(reason) => Some(reason),
            Self::Defer => None,
        }
    }
}

/// Where a pending OS application-level quit request stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RequestState {
    /// No OS quit request is awaiting a reply.
    #[default]
    Idle,
    /// `applicationShouldTerminate:` returned `NSTerminateLater` and woke the event loop to
    /// consult live hosts' `App::on_quit_request` hooks.
    Asking { reason: QuitReason },
    /// A decision has been reached and one common-mode main-run-loop block is queued to send
    /// `replyToApplicationShouldTerminate:` once the loop is idle.
    ReplyQueued { decision: ReplyDecision },
    /// The queued block fired while `Loop::Handling` was active; the outermost `Handling` drop
    /// will re-schedule the common-mode block once `LOOP` returns to `Loop::Idle`.
    WaitingForIdle { decision: ReplyDecision },
}

impl RequestState {
    /// The active quit reason for this pending request, or `None` when idle or deferred.
    pub(crate) const fn pending_reason(self) -> Option<QuitReason> {
        match self {
            Self::Idle => None,
            Self::Asking { reason } => Some(reason),
            Self::ReplyQueued { decision } | Self::WaitingForIdle { decision } => decision.reason(),
        }
    }
}

/// Inputs to the quit-request state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) enum RequestEvent {
    /// AppKit invoked `applicationShouldTerminate:` with a synchronously captured reason.
    OsQuitRequested { has_hooks: bool, quitting: bool, reason: QuitReason },
    /// Waking the event loop from `applicationShouldTerminate:` failed.
    WakeFailed,
    /// Live hosts' `on_quit_request` hooks finished deciding (`true` = allow quit, `false` = defer).
    Decided { allow: bool },
    /// A programmatic quit/relaunch (`Tx::quit`, `AppHandle::quit`, `Tx::relaunch`,
    /// `AppHandle::relaunch`) or last-main-window exit started while an OS quit may be pending.
    ProgrammaticQuit,
    /// The queued common-mode main-run-loop block fired with the current loop state.
    FlushReply { loop_state: Loop },
    /// The outermost `Handling` guard dropped and returned `LOOP` to `Loop::Idle`.
    LoopIdle,
}

/// Side effects the caller carries out for one transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) enum RequestEffect {
    /// Return `NSTerminateNow` immediately from `applicationShouldTerminate:`.
    ReturnNow,
    /// Wake the event loop with `WakeEvent::QuitRequest` and return `NSTerminateLater`.
    WakeAndReturnLater,
    /// Coalesce a duplicate `applicationShouldTerminate:` and return `NSTerminateLater`.
    ReturnLater,
    /// Queue one common-mode `CFRunLoopPerformBlock` + `CFRunLoopWakeUp` on the main run loop.
    ScheduleReply,
    /// Send `[NSApp replyToApplicationShouldTerminate:]` exactly once outside any handler.
    SendReply { decision: ReplyDecision },
    /// Suppress a redundant `event_loop.exit()` because AppKit is awaiting the pending reply.
    SuppressExit,
}

/// The single transition function for OS quit requests.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn step(state: &mut RequestState, event: RequestEvent) -> Effects<RequestEffect> {
    use ReplyDecision::{Allow, Defer};
    use RequestEffect::*;
    use RequestEvent::*;
    use RequestState::*;

    match (*state, event) {
        (Idle, OsQuitRequested { has_hooks: false, .. })
        | (Idle, OsQuitRequested { quitting: true, .. }) => Effects::one(ReturnNow),
        (Idle, OsQuitRequested { has_hooks: true, quitting: false, reason }) => {
            *state = Asking { reason };
            Effects::one(WakeAndReturnLater)
        }
        (Asking { reason: prev }, OsQuitRequested { reason, .. }) => {
            *state = Asking { reason: prev.merge(reason) };
            Effects::one(ReturnLater)
        }
        (ReplyQueued { decision: Allow(prev) }, OsQuitRequested { reason, .. }) => {
            *state = ReplyQueued { decision: Allow(prev.merge(reason)) };
            Effects::one(ReturnLater)
        }
        (WaitingForIdle { decision: Allow(prev) }, OsQuitRequested { reason, .. }) => {
            *state = WaitingForIdle { decision: Allow(prev.merge(reason)) };
            Effects::one(ReturnLater)
        }
        (ReplyQueued { decision: Defer } | WaitingForIdle { decision: Defer }, OsQuitRequested { .. }) => {
            Effects::one(ReturnLater)
        }
        (Asking { .. }, WakeFailed) => {
            *state = Idle;
            Effects::one(ReturnNow)
        }
        (_, WakeFailed) => Effects::none(),
        (Asking { reason }, Decided { allow }) => {
            let decision = if allow { Allow(reason) } else { Defer };
            *state = ReplyQueued { decision };
            Effects::one(ScheduleReply)
        }
        (Idle | ReplyQueued { .. } | WaitingForIdle { .. }, Decided { .. }) => Effects::none(),
        (Idle, ProgrammaticQuit) => Effects::none(),
        (Asking { reason }, ProgrammaticQuit) => {
            *state = ReplyQueued { decision: Allow(reason) };
            Effects::two(ScheduleReply, SuppressExit)
        }
        (ReplyQueued { decision }, ProgrammaticQuit) => {
            let reason = decision.reason().unwrap_or(QuitReason::User);
            *state = ReplyQueued { decision: Allow(reason) };
            Effects::one(SuppressExit)
        }
        (WaitingForIdle { decision }, ProgrammaticQuit) => {
            let reason = decision.reason().unwrap_or(QuitReason::User);
            *state = WaitingForIdle { decision: Allow(reason) };
            Effects::one(SuppressExit)
        }
        (ReplyQueued { decision }, FlushReply { loop_state: Loop::Idle }) => {
            *state = Idle;
            Effects::one(SendReply { decision })
        }
        (ReplyQueued { decision }, FlushReply { loop_state: Loop::Handling }) => {
            *state = WaitingForIdle { decision };
            Effects::none()
        }
        (Idle | Asking { .. } | WaitingForIdle { .. }, FlushReply { .. }) => Effects::none(),
        (WaitingForIdle { decision }, LoopIdle) => {
            *state = ReplyQueued { decision };
            Effects::one(ScheduleReply)
        }
        (Idle | Asking { .. } | ReplyQueued { .. }, LoopIdle) => Effects::none(),
    }
}

static REQUEST: Mutex<RequestState> = Mutex::new(RequestState::Idle);
static HAS_HOOKS: AtomicBool = AtomicBool::new(false);

pub(crate) fn set_has_hooks(any: bool) {
    HAS_HOOKS.store(any, Ordering::Release);
}

/// Like [`step`], additionally accounting for registered `App::on_quit_cleanup` hooks and an
/// already-active interactive cleanup phase so macOS `applicationShouldTerminate:` can:
/// - enter `Asking` on interactive quits when only `on_quit_cleanup` hooks are registered (while
///   returning `NSTerminateNow` immediately on `QuitReason::SessionEnd`),
/// - coalesce repeated interactive quits during active cleanup via `Asking` -> reply `NO` instead
///   of synchronously terminating the app, and
/// - interrupt active cleanup immediately when `QuitReason::SessionEnd` arrives (including
///   upgrading an un-flushed `Defer` reply to `Allow(SessionEnd)`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn step_with_cleanup(
    state: &mut RequestState,
    event: RequestEvent,
    has_request_hooks: bool,
    has_cleanup_hooks: bool,
    cleanup_active: bool,
) -> Effects<RequestEffect> {
    use ReplyDecision::{Allow, Defer};
    use RequestEffect::*;
    use RequestEvent::OsQuitRequested;
    use RequestState::*;

    match event {
        OsQuitRequested { quitting, reason, .. } if cleanup_active => {
            if reason.is_session_end() {
                match *state {
                    Idle => Effects::one(ReturnNow),
                    Asking { reason: prev } => {
                        *state = Asking { reason: prev.merge(reason) };
                        Effects::one(ReturnLater)
                    }
                    ReplyQueued { decision: Defer | Allow(_) } => {
                        *state = ReplyQueued { decision: Allow(QuitReason::SessionEnd) };
                        Effects::one(ReturnLater)
                    }
                    WaitingForIdle { decision: Defer | Allow(_) } => {
                        *state = WaitingForIdle { decision: Allow(QuitReason::SessionEnd) };
                        Effects::one(ReturnLater)
                    }
                }
            } else {
                match *state {
                    Idle => {
                        *state = Asking { reason };
                        Effects::one(WakeAndReturnLater)
                    }
                    _ => step(state, OsQuitRequested { has_hooks: true, quitting, reason }),
                }
            }
        }
        OsQuitRequested { quitting, reason, .. } => {
            let effective = has_request_hooks || (has_cleanup_hooks && !reason.is_session_end());
            step(state, OsQuitRequested { has_hooks: effective, quitting, reason })
        }
        other => step(state, other),
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn has_hooks() -> bool {
    HAS_HOOKS.load(Ordering::Acquire) || super::cleanup::has_hooks()
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn asking_reason() -> Option<QuitReason> {
    match *REQUEST.lock().unwrap_or_else(|e| e.into_inner()) {
        RequestState::Asking { reason } => Some(reason),
        _ => None,
    }
}

pub(crate) fn pending_reason() -> Option<QuitReason> {
    REQUEST.lock().unwrap_or_else(|e| e.into_inner()).pending_reason()
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn send(event: RequestEvent) -> Effects<RequestEffect> {
    let mut state = REQUEST.lock().unwrap_or_else(|e| e.into_inner());
    step_with_cleanup(
        &mut state,
        event,
        HAS_HOOKS.load(Ordering::Acquire),
        super::cleanup::has_hooks(),
        super::cleanup::is_active(),
    )
}

#[cfg(test)]
#[path = "request_tests.rs"]
mod tests;
