//! Pure cross-platform state machine for application-level quit consent
//! (`App::on_quit_request`, `App::on_quit_request_with_reason`, `Tx::request_quit*`,
//! `AppHandle::request_quit*`, last-main-window `CloseRequested`, and macOS
//! `applicationShouldTerminate:` returning `NSTerminateLater`).
//!
//! Keeps pending hook dispatch, multi-window dirty deferral, pending relaunch/handoff latches,
//! the synchronously captured [`QuitReason`], queued macOS replies, re-entrancy deferral
//! (`Loop::Handling`), and programmatic-quit overrides in one explicit state enum so:
//! - AppKit receives `replyToApplicationShouldTerminate:` at most once, only when `MacReply::Open`,
//!   and never while a winit handler holds its mutable borrow;
//! - update handoff callbacks (`ConsentToken`) fire at most once, always outside locks;
//! - `rune::quit_reason()` returns `None` during normal rendering while deferred or waiting for
//!   the updater's final `quit()`; and
//! - OS `SessionEnd` never blocks shutdown and cancels any pending handoff callback with `false`.

#![forbid(unsafe_code)]

use super::{After, Loop, QuitReason};

#[cfg(not(target_arch = "wasm32"))]
mod desktop;
mod step;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use desktop::*;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use step::step_with_cleanup;
pub(crate) use step::step;

/// Consent-gated quit, relaunch, or cancellation asked from a handler or `poll` via [`Tx`](crate::Tx).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuitConsentTx {
    /// Ask live hosts' `App::on_quit_request` hooks before quitting or relaunching.
    Request { after: After, reason: QuitReason },
    /// Cancel a pending deferred quit or approved handoff (`Tx::cancel_quit`).
    Cancel,
}

impl QuitConsentTx {
    /// Folds a later handler's quit-consent request into this one: two `Request`s preserve the
    /// stronger `After` (`Relaunch > Exit`) and higher-priority [`QuitReason`]
    /// (`SessionEnd > Update > User > Unknown`); `Cancel` vs `Request` is last-call-wins.
    pub(crate) const fn merge(self, next: Self) -> Self {
        match (self, next) {
            (
                Self::Request { after: a1, reason: r1 },
                Self::Request { after: a2, reason: r2 },
            ) => {
                let after = match (a1, a2) {
                    (After::Relaunch, _) | (_, After::Relaunch) => After::Relaunch,
                    _ => After::Exit,
                };
                Self::Request { after, reason: r1.merge(r2) }
            }
            (_, other) => other,
        }
    }
}

/// Opaque handle referencing a one-shot `FnOnce(bool) + Send + 'static` decision callback stored
/// in the side-table registry (for [`AppHandle::request_quit_then`](crate::AppHandle::request_quit_then)).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ConsentToken(pub(crate) u64);

/// Whether macOS AppKit currently has an unanswered `NSTerminateLater` awaiting one
/// `replyToApplicationShouldTerminate:` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) enum MacReply {
    /// No AppKit `NSTerminateLater` reply is open (Windows, Linux, web, headless, or app-initiated
    /// requests on macOS).
    None,
    /// AppKit received `NSTerminateLater` and expects one `replyToApplicationShouldTerminate:`.
    Open,
}

/// Phase of a scheduled macOS `replyToApplicationShouldTerminate:` flush.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) enum MacFlushPhase {
    /// One common-mode main-run-loop block is queued to send the reply once the loop is idle.
    Queued,
    /// The queued block fired during `Loop::Handling`; the outermost `Handling` drop will
    /// re-schedule it.
    WaitingForIdle,
}

/// Whether a deferred or handoff-approved consent state still owes AppKit a `NO` reply so
/// AppKit exits `NSModalPanelRunLoopMode` and returns to `kCFRunLoopDefaultMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) enum PendingMacNo {
    /// No AppKit `NO` reply is owed.
    None,
    /// One common-mode block is queued to send `replyToApplicationShouldTerminate:NO` once idle.
    Queued,
    /// The queued `NO` block fired during `Loop::Handling`; `LoopIdle` will re-schedule it.
    WaitingForIdle,
}

impl PendingMacNo {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) const fn is_open(self) -> bool {
        !matches!(self, Self::None)
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) const fn as_mac_reply(self) -> MacReply {
        match self {
            Self::None => MacReply::None,
            Self::Queued | Self::WaitingForIdle => MacReply::Open,
        }
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) const fn phase(self) -> MacFlushPhase {
        match self {
            Self::None | Self::Queued => MacFlushPhase::Queued,
            Self::WaitingForIdle => MacFlushPhase::WaitingForIdle,
        }
    }
}

/// The reply decision scheduled for macOS `replyToApplicationShouldTerminate:`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) enum ReplyDecision {
    /// Reply YES and start quitting with the captured reason.
    Allow(QuitReason),
    /// Reply NO and keep the application running.
    Defer,
}

impl ReplyDecision {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) const fn reason(self) -> Option<QuitReason> {
        match self {
            Self::Allow(reason) => Some(reason),
            Self::Defer => None,
        }
    }
}

/// What happens once all live hosts approve an application-level quit request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConsentAction {
    /// Quit the app cleanly (`After::Exit`).
    Exit,
    /// Quit and relaunch the app (`After::Relaunch`).
    Relaunch,
    /// Close the last main window at `slot` (preserving `on_close` -> `on_quit` ->
    /// `on_quit_cleanup` ordering).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    CloseLastWindow { slot: usize },
    /// Keep windows live, transition to `HandoffApproved`, and invoke `on_decision(true)` so an
    /// in-app updater can apply its update and call `quit()` when ready.
    Handoff { token: ConsentToken },
}

impl ConsentAction {
    /// Converts a plain exit/relaunch target into a [`ConsentAction`].
    pub(crate) const fn from_after(after: After) -> Self {
        match after {
            After::Exit => Self::Exit,
            After::Relaunch => Self::Relaunch,
        }
    }

    /// Combines a previously deferred or active consent action with a follow-up quit/relaunch
    /// resume (`Tx::request_quit`, `Tx::quit`, `Tx::request_relaunch`, `Tx::relaunch`):
    /// - `Handoff { token }` stays `Handoff { token }`;
    /// - `Relaunch` outranks `Exit` and `CloseLastWindow` (`PendingRelaunch` latch);
    /// - `CloseLastWindow { slot }` is preserved across plain `After::Exit` resumes.
    pub(crate) const fn merge_resume(self, follow_up: After) -> Self {
        match (self, follow_up) {
            (Self::Handoff { token }, _) => Self::Handoff { token },
            (Self::Relaunch, _) | (_, After::Relaunch) => Self::Relaunch,
            (Self::CloseLastWindow { slot }, After::Exit) => Self::CloseLastWindow { slot },
            (Self::Exit, After::Exit) => Self::Exit,
        }
    }

    /// The [`After`] implied by this action when exiting.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) const fn after(self) -> After {
        match self {
            Self::Relaunch => After::Relaunch,
            Self::Exit | Self::CloseLastWindow { .. } | Self::Handoff { .. } => After::Exit,
        }
    }

    /// The attached [`ConsentToken`], if this action is an update handoff.
    pub(crate) const fn token(self) -> Option<ConsentToken> {
        match self {
            Self::Handoff { token } => Some(token),
            Self::Exit | Self::Relaunch | Self::CloseLastWindow { .. } => None,
        }
    }
}

/// Explicit cross-platform state machine for application-level quit consent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum QuitConsentState {
    /// No quit consent request is active.
    #[default]
    Idle,
    /// The event loop has been woken (`WakeEvent::QuitRequest`) to consult live hosts'
    /// `App::on_quit_request` hooks in registration order.
    Asking {
        reason: QuitReason,
        action: ConsentAction,
        mac: MacReply,
    },
    /// At least one host returned `QuitResponse::Defer` (for example showing an unsaved-changes
    /// dialog). `quit_reason()` returns `None` during normal rendering; pending `Handoff` /
    /// `Relaunch` intent is retained until hosts resume or cancel.
    Deferred {
        reason: QuitReason,
        action: ConsentAction,
        mac_no: PendingMacNo,
    },
    /// All hosts approved a `Handoff` (`AppHandle::request_quit_then`); `on_decision(true)` has
    /// fired and windows remain live until the updater calls `quit()` or `cancel_quit()`.
    HandoffApproved {
        reason: QuitReason,
        mac_no: PendingMacNo,
    },
    /// A final macOS `replyToApplicationShouldTerminate:` decision is queued or waiting for
    /// `Loop::Idle`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    MacReplying {
        decision: ReplyDecision,
        phase: MacFlushPhase,
    },
}

impl QuitConsentState {
    /// The active quit reason exposed through `rune::quit_reason()` while hooks are deciding or
    /// an approved macOS reply is flushing, or `None` during normal rendering (`Idle`, `Deferred`,
    /// `HandoffApproved`, and deferred `MacReplying`).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) const fn pending_reason(self) -> Option<QuitReason> {
        match self {
            Self::Asking { reason, .. } => Some(reason),
            Self::MacReplying { decision, .. } => decision.reason(),
            Self::Idle | Self::Deferred { .. } | Self::HandoffApproved { .. } => None,
        }
    }

    /// Returns `(reason, action, mac)` when currently in [`Self::Asking`].
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) const fn asking(self) -> Option<(QuitReason, ConsentAction, MacReply)> {
        match self {
            Self::Asking { reason, action, mac } => Some((reason, action, mac)),
            _ => None,
        }
    }
}

/// Inputs to the quit-consent state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) enum ConsentEvent {
    /// macOS AppKit invoked `applicationShouldTerminate:` with a synchronously captured reason.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    OsQuitRequested { has_hooks: bool, quitting: bool, reason: QuitReason },
    /// An OS-level session end arrived (Windows `WM_QUERYENDSESSION`/`WM_ENDSESSION`, etc.):
    /// never blocks OS shutdown and cancels any pending handoff token with `false`.
    OsSessionEnd,
    /// App code requested a consent-gated quit, relaunch, last-window close, or update handoff.
    AppQuitRequested {
        has_hooks: bool,
        quitting: bool,
        reason: QuitReason,
        action: ConsentAction,
    },
    /// Waking the event loop failed immediately after entering `Asking`.
    WakeFailed,
    /// Live hosts' `on_quit_request` hooks finished deciding (`true` = all allowed, `false` = a
    /// host deferred).
    Decided { allow: bool },
    /// App code cancelled a pending deferred quit or approved handoff (`Tx::cancel_quit` or
    /// `AppHandle::cancel_quit`).
    CancelQuit,
    /// An unconditional programmatic quit/relaunch (`Tx::quit`, `Tx::relaunch`, `AppHandle::quit`,
    /// `AppHandle::relaunch`) or last-window exit started.
    ProgrammaticQuit { after: After },
    /// The queued macOS common-mode main-run-loop block fired with the current loop state.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    FlushReply { loop_state: Loop },
    /// The outermost `Handling` guard dropped and returned `LOOP` to `Loop::Idle`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    LoopIdle,
    /// The event loop is exiting; reset state and cancel any unresolved handoff token with `false`.
    Reset,
}

/// Side effects the caller carries out for one transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) enum ConsentEffect {
    /// macOS `applicationShouldTerminate:`: return `NSTerminateNow` immediately.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    ReturnMacNow,
    /// macOS `applicationShouldTerminate:`: wake event loop with `WakeEvent::QuitRequest` and
    /// return `NSTerminateLater`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    WakeAndReturnMacLater,
    /// macOS `applicationShouldTerminate:`: coalesce duplicate request and return
    /// `NSTerminateLater`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    ReturnMacLater,
    /// Cross-platform: wake the event loop with `WakeEvent::QuitRequest`.
    WakeLoop,
    /// macOS: queue one common-mode `CFRunLoopPerformBlock` + `CFRunLoopWakeUp` on the main run
    /// loop.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    ScheduleMacReply,
    /// macOS: send `[NSApp replyToApplicationShouldTerminate:]` once outside any handler.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    SendMacReply { decision: ReplyDecision },
    /// Suppress a redundant `event_loop.exit()` (either AppKit is awaiting a YES reply, or a
    /// deferred `Handoff` resumed into `Asking` / entered `HandoffApproved`).
    SuppressExit,
    /// Resolve a `ConsentToken` callback (`on_decision(allow)`) outside the state lock.
    ResolveToken { token: ConsentToken, allow: bool },
    /// Proceed with an approved non-macOS-reply action (or carry merged `(reason, action)` for a
    /// programmatic quit).
    ExecuteAction { reason: QuitReason, action: ConsentAction },
}

#[cfg(test)]
#[path = "request_tests.rs"]
mod tests;